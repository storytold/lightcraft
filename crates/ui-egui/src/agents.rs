//! Agents in the open window. While the ArtCraft Launcher's switch (Settings › AI agents) lets agents
//! use LightCraft, the app serves its control channel on loopback for them, with a token kept in its
//! settings folder, and publishes where in `agent-connection.json` beside it; `lightcraft-cli mcp`
//! reads that file on every tool call. When the switch turns off, the server stops and the file goes,
//! without a restart. The link, the switch and the Settings page are the framework's
//! (`craft::automation::agents`, `craft::automation::ui::agents`); LightCraft runs the requests
//! through its own control methods ([`crate::control::handle`]), the same as `--control`.
//!
//! `lightcraft --control` manages its own server for the whole run instead; Settings › AI Agents
//! then says the launch options manage the connection.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use craft::automation::agents::{AgentLink, AgentLinkStatus, AgentSwitch};
use craft::ui::runtime::windows::WindowHost;
use lightcraft_engine::agent_settings::{self, AgentSettings};
use serde_json::{Value, json};

use crate::control::ControlRequest;

/// The id the ArtCraft Launcher's app list names LightCraft by (its catalog id).
pub const LAUNCHER_APP_ID: &str = "lightcraft";

/// The agent link, the switch it follows, the agent settings and the requests of the server it runs.
#[derive(Default)]
pub struct Agents {
    link: Option<AgentLink>,
    switch: Option<AgentSwitch>,
    requests: Option<Receiver<craft::automation::ControlRequest>>,
    /// `--control` runs a server of its own: the page names the launch options.
    launch_flags: Option<u16>,
    /// Where the agent settings are saved; `None`: nowhere (no settings folder).
    settings_dir: Option<PathBuf>,
    settings: AgentSettings,
    /// Control input reached Settings › AI Agents while Settings is open: the page saves nothing
    /// until Settings closes (`LightcraftApp::drain_control` clears it then).
    pub(crate) page_by_control: bool,
}

impl Agents {
    /// The link the app runs while `switch` lets agents in, with the agent settings saved in
    /// `settings_dir`.
    pub fn new(link: AgentLink, switch: AgentSwitch, settings_dir: Option<PathBuf>) -> Self {
        let settings = settings_dir.as_deref().map(agent_settings::load).unwrap_or_default();
        Agents { link: Some(link), switch: Some(switch), settings_dir, settings, ..Agents::default() }
    }

    /// `lightcraft --control <port>` serves the control channel for the whole run: no agent link.
    pub fn managed_by_launch(port: u16, switch: AgentSwitch, settings_dir: Option<PathBuf>) -> Self {
        let settings = settings_dir.as_deref().map(agent_settings::load).unwrap_or_default();
        Agents { switch: Some(switch), launch_flags: Some(port), settings_dir, settings, ..Agents::default() }
    }

    /// Where the link stands, for the Settings page and `ui.inspect`.
    pub fn status(&self) -> AgentLinkStatus {
        let mut status = self.link.as_ref().map(|link| link.status().clone()).unwrap_or_default();
        if let Some(port) = self.launch_flags {
            status.launch_flags = true;
            status.port = Some(port);
        }
        status
    }

    /// The suite's `AI-MCP` flag: the Settings page points to the launcher's switch.
    pub fn mcp_flag(&self) -> bool {
        self.switch.as_ref().is_some_and(AgentSwitch::mcp_flag)
    }

    /// Whether the launcher's switch lets agents use LightCraft now.
    pub fn allowed(&self) -> bool {
        // LightCraft had no agent consent of its own before the switch.
        self.switch.as_ref().is_some_and(|switch| switch.allows(false))
    }

    /// The agent settings of Settings › AI Agents.
    pub fn settings(&self) -> &AgentSettings {
        &self.settings
    }

    /// Settings › AI Agents changed: save the settings for `lightcraft-cli mcp` too. The next
    /// [`Self::sync`] applies them (another port). A save that fails changes nothing, so the app and
    /// the CLI never disagree. No command reaches this, so an agent can't change its own folders or
    /// port.
    pub fn set_settings(&mut self, settings: AgentSettings) -> Result<(), String> {
        match &self.settings_dir {
            Some(dir) => agent_settings::save(dir, &settings).map_err(|e| format!("couldn't save the agent settings: {e}"))?,
            None => return Err("couldn't save the agent settings: LightCraft has no settings folder".to_string()),
        }
        self.settings = settings;
        Ok(())
    }

    /// `ui.inspect`'s `agents`: the link's status, the flag and the switch.
    pub fn inspect(&self) -> Value {
        let mut v = serde_json::to_value(self.status()).unwrap_or_default();
        v["mcpFlag"] = json!(self.mcp_flag());
        v["allowed"] = json!(self.allowed());
        v
    }

    /// Once per frame: brings the link in line with the switch and Settings › AI Agents (start,
    /// move, stop, or nothing while neither changed), then hands over the requests its server
    /// received as the app's own control requests. A request whose client already gave up is dropped.
    pub(crate) fn sync(&mut self, ctx: &egui::Context) -> Vec<ControlRequest> {
        let allowed = self.allowed();
        let Some(link) = self.link.as_mut() else { return Vec::new() };
        let update = link.sync(allowed.then_some(&self.settings), &WindowHost::of(ctx));
        if update.stopped {
            self.requests = None;
        }
        if let Some(requests) = update.requests {
            self.requests = Some(requests);
        }
        let Some(requests) = &self.requests else { return Vec::new() };
        requests
            .try_iter()
            .filter(|req| req.dispatch.start())
            .map(|req| {
                let (mut own, _) = ControlRequest::new(req.method, req.params);
                own.reply = req.reply;
                own
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::automation::agents::{TOKEN_FILE, read_connection};
    use craft::automation::client::ControlClient;
    use std::time::{Duration, Instant};

    /// Held by the tests that start a link: on Windows its token-file check starts `whoami` and
    /// PowerShell, and two at once on a loaded machine could fail the check (no port, no retry).
    fn one_link_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lightcraft-agents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The link follows the launcher's switch without a restart: on, it listens and publishes the
    /// connection, and a signed-in client's request reaches the app as one of its own control
    /// requests, its reply going back to that client; off, it stops and the connection file goes.
    #[test]
    fn the_link_follows_the_switch_and_hands_requests_to_the_app() {
        let _one = one_link_at_a_time();
        let dir = temp("switch");
        let ctx = egui::Context::default();
        let link = AgentLink::new(Some(dir.clone()), "LightCraft test");
        let mut agents = Agents::new(link, AgentSwitch::fixed(true, true), Some(dir.clone()));
        assert!(agents.sync(&ctx).is_empty());
        let port = agents.status().port.unwrap_or_else(|| panic!("listening while the switch allows: {:?}", agents.status()));
        assert!(read_connection(&dir).unwrap().is_some_and(|c| c.port == port));

        let token = std::fs::read_to_string(dir.join(TOKEN_FILE)).unwrap().trim().to_string();
        let client = std::thread::spawn(move || {
            ControlClient::connect(([127, 0, 0, 1], port).into(), &token).map_err(|e| format!("{e:?}"))?.call("ui.inspect", json!({}))
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let req = loop {
            if let Some(req) = agents.sync(&ctx).pop() {
                break req;
            }
            assert!(Instant::now() < deadline, "the request never reached the app");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(req.method, "ui.inspect");
        req.reply.send(json!({"ok": true, "result": {"answered": true}})).unwrap();
        assert_eq!(client.join().unwrap(), Ok(json!({"answered": true})));

        agents.switch = Some(AgentSwitch::fixed(true, false));
        agents.sync(&ctx);
        assert_eq!(agents.status().port, None, "stopped when the switch turned off");
        assert!(read_connection(&dir).unwrap().is_none(), "and its connection file is gone");
        drop(agents);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn faces_people_can_page_a_large_list_through_the_live_window() {
        let _one = one_link_at_a_time();
        let mut session = lightcraft_engine::Session::with_demo();
        let photo = session.catalog.photos().next().unwrap();
        let id = photo.id;
        let mut meta = photo.meta.clone();
        // Escaped names make a full list exceed the wire limit without requiring a huge catalog.
        let suffix = "\"".repeat(60 * 1024);
        let oversized = format!("00{}", "a".repeat((7 << 20) - 2));
        meta.regions = (0..80)
            .map(|i| lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.3 },
                kind: lightcraft_meta::RegionKind::Face,
                name: Some(if i == 0 { oversized.clone() } else { format!("{i:02}{suffix}") }),
                description: None,
            })
            .collect();
        session.commit("Add named faces", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let ctx = egui::Context::default();
        let token = "0123456789abcdef".repeat(4);
        let (requests, server) = craft::automation::server::listen(0, token.clone(), WindowHost::of(&ctx)).unwrap();
        let addr = server.addr;
        let client = std::thread::spawn(move || {
            let mut client = ControlClient::connect(addr, &token).unwrap();
            let mut cursor = Value::Null;
            let mut cards = Vec::new();
            loop {
                let page = client.call("engine.execute", json!({"command": "faces.people", "params": {"cursor": cursor}})).unwrap();
                let rows = page["people"].as_array().unwrap();
                assert!(!rows.is_empty());
                for row in rows {
                    let mut name_cursor = row["nameCursor"].clone();
                    let mut assembled = String::new();
                    while !name_cursor.is_null() {
                        let part = client.call("engine.execute", json!({"command": "faces.people", "params": {"cursor": name_cursor}})).unwrap();
                        let text = part["namePart"].as_str().unwrap();
                        assert!(!text.is_empty());
                        assembled.push_str(text);
                        assert!(oversized.starts_with(&assembled));
                        name_cursor = part["nextCursor"].clone();
                    }
                    let name = if let Some(name) = row["name"].as_str() {
                        name
                    } else {
                        assert!(assembled == oversized, "the complete oversized name must fit across live replies");
                        &assembled
                    };
                    cards.push(name[..2].parse::<usize>().unwrap());
                }
                assert!(cards.len() <= 80, "the cursor must advance without repeating cards");
                cursor = page["nextCursor"].clone();
                if cursor.is_null() {
                    return cards;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !client.is_finished() {
            assert!(Instant::now() < deadline, "the client did not finish reading the pages");
            if let Ok(req) = requests.recv_timeout(Duration::from_millis(10)) {
                assert!(req.dispatch.start());
                let (request, _) = ControlRequest::new(req.method, req.params);
                let crate::control::Outcome::Done(reply) = crate::control::handle(&mut app, &ctx, &request) else {
                    panic!("faces.people should answer immediately");
                };
                req.reply.send(reply).unwrap();
            }
        }
        assert_eq!(client.join().unwrap(), (0..80).collect::<Vec<_>>());
    }

    /// The server refuses a client that signs in with the wrong token: nothing reaches the app.
    #[test]
    fn a_wrong_token_is_refused() {
        let _one = one_link_at_a_time();
        let dir = temp("token");
        let ctx = egui::Context::default();
        let mut agents = Agents::new(AgentLink::new(Some(dir.clone()), "LightCraft test"), AgentSwitch::fixed(true, true), Some(dir.clone()));
        agents.sync(&ctx);
        let port = agents.status().port.unwrap_or_else(|| panic!("listening while the switch allows: {:?}", agents.status()));
        let wrong = "0".repeat(64);
        assert!(ControlClient::connect(([127, 0, 0, 1], port).into(), &wrong).is_err());
        assert!(agents.sync(&ctx).is_empty(), "no request reached the app");
        drop(agents);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A save that fails changes nothing: the app keeps the settings the CLI reads.
    #[test]
    fn a_failed_save_keeps_the_settings() {
        let dir = temp("failed-save");
        let file = dir.join("not-a-folder");
        std::fs::write(&file, b"").unwrap();
        let mut agents = Agents { settings_dir: Some(file), ..Agents::default() };
        let mut wider = agents.settings().clone();
        wider.read_root = "/everything".into();
        assert!(agents.set_settings(wider).is_err());
        assert_eq!(agents.settings(), &AgentSettings::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Without the suite's `AI-MCP` flag LightCraft takes no agents this way: it had no consent of
    /// its own before the launcher's switch.
    #[test]
    fn without_the_flag_nothing_listens() {
        let dir = temp("no-flag");
        let mut agents = Agents::new(AgentLink::new(Some(dir.clone()), "LightCraft test"), AgentSwitch::fixed(false, true), Some(dir.clone()));
        agents.sync(&egui::Context::default());
        assert_eq!(agents.status().port, None);
        assert!(read_connection(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
