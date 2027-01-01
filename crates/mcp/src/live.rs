//! `lightcraft-cli mcp` with the suite's `AI-MCP` flag: tools go to the open LightCraft window while
//! the ArtCraft Launcher's switch lets agents use it, found through the connection file the app
//! publishes in its settings folder, and otherwise to a session without a window, as `mcp` always
//! did (`--headless` forces that). The file is read again on every tool call, so the app may start,
//! quit or move to another port while the MCP client stays connected; the client's configuration
//! holds no port and no token.
//!
//! While agents may use the app but it is closed, Settings › AI Agents › When LightCraft is closed
//! (or `--when-closed`) decides: start the app and wait for it, work without a window, or an error
//! that says what to do. A session that went headless stays headless for the rest of the MCP
//! session, so the library doesn't change under the agent.
//!
//! The lookup is the framework's, shared by every Craft app (`craft_control::agents::Live`); this
//! module supplies LightCraft's parts: where its settings are, its window client
//! ([`crate::window`], the challenge sign-in: the token never crosses the wire) and its headless
//! session.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use craft_control::agents::{self, Consent, HeadlessFolders, LaunchFn, Route};
pub use craft_control::agents::{LAUNCH_TIMEOUT, WhenAppClosed, mcp_flag};
use lightcraft_engine::agent_settings;
use serde_json::{Value, json};

use crate::window::WindowConnection;
use crate::{Backend, Headless, ProgressHook};

/// The id the ArtCraft Launcher's app list names LightCraft by (its catalog id).
pub const LAUNCHER_APP_ID: &str = "lightcraft";
/// The app's name in the lookup's messages and in its default agent folder,
/// `Documents/ArtCraft/Agents/LightCraft`.
pub const APP_NAME: &str = "LightCraft";
/// The desktop app's file name beside the CLI (without `.exe`).
const APP_EXE: &str = "lightcraft";

/// Makes the session a headless call works in (the CLI's files, `--demo`, `--library`).
pub type OpenHeadlessFn = Box<dyn Fn() -> Result<Headless, String> + Send + Sync>;

/// Whether agents may use the open window now: with the suite's `AI-MCP` flag, the ArtCraft
/// Launcher's switch. LightCraft had no consent of its own before the switch, so without the flag
/// agents get no window.
pub fn agents_allowed_now() -> bool {
    agents::agents_allowed(agents::mcp_flag(), agents::launcher_allows(LAUNCHER_APP_ID), false)
}

/// How to start the desktop app that ships with the CLI at `cli` (detached, with no standard
/// streams: the CLI's carry the MCP protocol, and the app must outlive the MCP client).
pub fn launcher(cli: &Path) -> Option<LaunchFn> {
    agents::launcher(cli, APP_EXE)
}

/// The `agent_folders` tool's answer: Settings › AI Agents' folders in the settings folder `dir`,
/// the default agent folder for an empty one. LightCraft doesn't hold an agent to them yet, on any
/// path, and says so, so the agent keeps to them itself.
pub fn agent_folders(dir: Option<&Path>, default_folder: Option<&Path>) -> Value {
    let settings = dir.map(agent_settings::load).unwrap_or_default();
    let mut answer = agents::folders_answer(&settings.folders_with(default_folder));
    answer["confined"] = json!(false);
    answer["note"] =
        json!("LightCraft does not restrict agents to these folders yet: open files from read_folder and save to write_folder yourself.");
    answer
}

/// What plain `mcp` needs besides the request: where the app keeps its settings, the closed-app
/// override, how to start the app and the session for calls without the window.
pub struct LiveConfig {
    /// The app's settings folder: its connection file, token file and agent settings.
    pub config_dir: PathBuf,
    /// Overrides the app's closed-app choice (`--when-closed`).
    pub when_closed: Option<WhenAppClosed>,
    /// Starts the app; `None` when this install can't (no app beside the CLI).
    pub launch: Option<LaunchFn>,
    pub launch_timeout: std::time::Duration,
    /// Whether the person lets agents use the open app ([`agents_allowed_now`]); tests replace it.
    pub allowed: fn() -> bool,
    /// The session a headless call works in.
    pub open_headless: OpenHeadlessFn,
    /// The default agent folder for an empty folder setting; tests replace it.
    pub default_folder: Option<PathBuf>,
}

impl LiveConfig {
    pub fn new(config_dir: PathBuf, open_headless: OpenHeadlessFn) -> Self {
        LiveConfig {
            config_dir,
            when_closed: None,
            launch: None,
            launch_timeout: LAUNCH_TIMEOUT,
            allowed: agents_allowed_now,
            open_headless,
            default_folder: agents::default_folder(APP_NAME),
        }
    }
}

/// The open window: one signed-in connection, made again when the app closed it while idle.
pub struct WindowClient {
    addr: SocketAddr,
    token: String,
    conn: Mutex<Option<WindowConnection>>,
}

impl WindowClient {
    fn connect(addr: SocketAddr, token: String) -> Result<Self, String> {
        let conn = WindowConnection::sign_in(addr, &token)?;
        Ok(WindowClient { addr, token, conn: Mutex::new(Some(conn)) })
    }

    /// One method on the window. A connection the app closed (it was idle) is made again before
    /// anything is sent; one lost after sending is not replayed, as the method may have run.
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.with_client(|client| client.call(method, params))
    }

    fn with_client(&self, run: impl FnOnce(&mut WindowConnection) -> Result<Value, String>) -> Result<Value, String> {
        let mut conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        if !conn.as_ref().is_some_and(WindowConnection::is_usable) {
            *conn = None;
            *conn = Some(WindowConnection::sign_in(self.addr, &self.token)?);
        }
        let Some(client) = conn.as_mut() else { return Err("no connection to LightCraft".into()) };
        run(client)
    }
}

type Window = Arc<WindowClient>;
type Session = Arc<Mutex<Headless>>;

/// Plain `lightcraft-cli mcp`: each call goes where [`agents::Live`] says, the open window or a
/// headless session.
pub struct Live {
    shared: agents::Live<Window, Session>,
    config_dir: PathBuf,
    default_folder: Option<PathBuf>,
    allowed: fn() -> bool,
    /// The closed-app override (`--when-closed`); the saved setting decides without it.
    when_closed: Option<WhenAppClosed>,
    /// Answers the command listing (`tools/list`) while no call has picked a route yet and no
    /// window is open, so listing the tools never starts the app.
    lister: Option<Headless>,
    /// Progress for the next headless batch export ([`Backend::set_progress`]).
    progress: Option<ProgressHook>,
    /// Details from the route that handled the last call.
    error_details: Option<Value>,
}

impl Live {
    pub fn new(cfg: LiveConfig) -> Self {
        let LiveConfig { config_dir, when_closed, launch, launch_timeout, allowed, open_headless, default_folder } = cfg;
        let consent = move |dir: &Path| Consent::new(allowed(), agent_settings::load(dir));
        let connect = |w: &agents::Window| {
            let addr: SocketAddr = w.addr().parse().map_err(|e| format!("bad agent connection address {}: {e}", w.addr()))?;
            WindowClient::connect(addr, w.token.clone()).map(Arc::new)
        };
        // One session for the whole MCP session: the shared lookup asks again when the person turns
        // the switch off (a session made with the app's folders isn't kept then), and a new one
        // would drop what the agent imported and edited. LightCraft holds no session to folders yet.
        let session: Mutex<Option<Session>> = Mutex::new(None);
        let headless = move |_: &HeadlessFolders| {
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(s) = session.as_ref() {
                return Ok(Arc::clone(s));
            }
            let made = Arc::new(Mutex::new(open_headless()?));
            *session = Some(Arc::clone(&made));
            Ok(made)
        };
        let mut shared = agents::LiveConfig::new(APP_NAME, config_dir.clone(), consent, connect, headless);
        shared.when_closed = when_closed;
        shared.launch = launch;
        shared.launch_timeout = launch_timeout;
        shared.default_folder = default_folder.clone();
        Live {
            shared: agents::Live::new(shared),
            config_dir,
            default_folder,
            allowed,
            when_closed,
            lister: None,
            progress: None,
            error_details: None,
        }
    }

    /// The folders the `agent_folders` tool names for this session.
    pub fn agent_folders(&self) -> Value {
        agent_folders(Some(&self.config_dir), self.default_folder.as_deref())
    }

    /// Whether the person lets agents use the app now: the launcher's switch and Allow Agent
    /// Control, as the shared lookup reads them.
    fn agents_allowed(&self, settings: &agent_settings::AgentSettings) -> bool {
        (self.allowed)() && settings.allow_agent_control
    }

    /// The command listing from the open window, through the window route's connection when it is
    /// still that window, else a new one; `None` when no window takes agents or it went away.
    fn list_from_the_window(&self, params: &Value) -> Option<Value> {
        if !(self.allowed)() {
            return None;
        }
        let found = agents::find_window(&self.config_dir, APP_NAME).ok().flatten()?;
        let addr: SocketAddr = found.addr().parse().ok()?;
        if let Some(Route::Window(window)) = self.shared.current()
            && window.addr == addr
            && let Ok(listed) = window.call("engine.commands", params.clone())
        {
            return Some(listed);
        }
        WindowClient::connect(addr, found.token).ok()?.call("engine.commands", params.clone()).ok()
    }
}

impl Backend for Live {
    fn take_error_details(&mut self) -> Option<Value> {
        self.error_details.take()
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.error_details = None;
        // An MCP client lists the tools as it connects and again when told the list changed: that
        // alone must not start LightCraft (the closed-app choice is for the agent's work). Unless
        // the session already works without a window, the listing comes from the open window if
        // there is one, else from a session without one.
        // It never goes through the shared lookup, which starts the app when the window closed
        // after it was found here.
        if method == "engine.commands" && !matches!(self.shared.current(), Some(Route::Headless(_))) {
            if let Some(listed) = self.list_from_the_window(&params) {
                return Ok(listed);
            }
            return self.lister.get_or_insert_with(Headless::default).call(method, params);
        }
        match self.shared.resolve()? {
            Route::Window(window) => {
                // the app reports its own export progress
                self.progress = None;
                window.with_client(|client| {
                    let result = client.call(method, params);
                    self.error_details = client.take_error_details();
                    result
                })
            }
            Route::Headless(session) => {
                if crate::headless::needs_window(method) {
                    let app = APP_NAME;
                    return Err(if self.agents_allowed(&agent_settings::load(&self.config_dir)) {
                        format!(
                            "`{method}` needs the {app} window, and this MCP session works without one: a session that started without a window keeps working without one. Restart the MCP server once {app} is open."
                        )
                    } else if !agents::mcp_flag() {
                        format!("`{method}` needs the desktop app: start `lightcraft --control 7980` and run the MCP server with `--connect`")
                    } else {
                        format!(
                            "`{method}` needs the {app} window, and agents can't use it now: turn {app} on in ArtCraft Launcher › Settings › AI agents, open {app}, and then restart the MCP server: a session that started without a window keeps working without one."
                        )
                    });
                }
                let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
                // the tool call's hook stays with the session until its export takes it: an export
                // of one photo first selects it, a call that must not drop the hook
                if let Some(hook) = self.progress.take() {
                    session.set_progress(Some(hook));
                }
                let result = session.call(method, params);
                self.error_details = session.take_error_details();
                result
            }
        }
    }

    fn import_requiring(&mut self, option: &str, params: Value) -> Result<Value, String> {
        self.error_details = None;
        // Resolve once, without the side-effect-free listing fallback used
        // for tool discovery. The executing window must answer both requests.
        match self.shared.resolve()? {
            Route::Window(window) => {
                window.with_client(|client| crate::backend::checked_import(option, params, |method, args| client.call(method, args)))
            }
            Route::Headless(session) => session.lock().unwrap_or_else(PoisonError::into_inner).import_requiring(option, params),
        }
    }

    fn has_ui(&self) -> bool {
        // The window answers the UI tools; a session without one refuses them, so they aren't
        // listed while calls go there: the session went headless (it stays so), agents aren't
        // allowed, or no window is open and the closed-app choice is to work without one. Launch
        // (a UI call opens the app) and Error (its message says to open it) keep them listed.
        if matches!(self.shared.current(), Some(Route::Headless(_))) {
            return false;
        }
        let settings = agent_settings::load(&self.config_dir);
        if !self.agents_allowed(&settings) {
            return false;
        }
        let window_open = matches!(agents::find_window(&self.config_dir, APP_NAME), Ok(Some(_)));
        window_open || self.when_closed.unwrap_or(settings.when_app_closed) != WhenAppClosed::Headless
    }

    fn describe(&self) -> String {
        "the open LightCraft window while it accepts agents, otherwise headless".into()
    }

    fn set_progress(&mut self, hook: Option<ProgressHook>) {
        // the end of a tool call: a hook its export didn't take (it failed before) doesn't stay
        if hook.is_none()
            && let Some(Route::Headless(session)) = self.shared.current()
        {
            session.lock().unwrap_or_else(PoisonError::into_inner).set_progress(None);
        }
        self.progress = hook;
    }

    fn pump(&mut self) -> bool {
        // (the window starts what waits by itself)
        match self.shared.current() {
            Some(Route::Headless(session)) => session.lock().unwrap_or_else(PoisonError::into_inner).pump(),
            _ => false,
        }
    }

    fn runs_exports_here(&self) -> bool {
        // an export may go to a session without a window, which needs the hook to report progress
        // and to stop on `notifications/cancelled`; the window ignores it
        true
    }

    fn agent_folders(&self) -> Value {
        Live::agent_folders(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_automation::security::{AuthStep, ServerHandshake};
    use craft_control::agents::{Connection, TOKEN_FILE, write_connection};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lightcraft-live-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stand-in for the window's agent server (`craft_automation::server`): the challenge
    /// handshake with `token`, then every request answered `{"window": true}`. Returns the port and
    /// every line it read.
    fn agent_server(token: &'static str) -> (u16, Arc<Mutex<Vec<Value>>>) {
        agent_server_with_reply(token, |req| json!({"id": req["id"], "ok": true, "result": {"window": true}}))
    }

    fn agent_server_with_reply(token: &'static str, respond: fn(&Value) -> Value) -> (u16, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let log = Arc::clone(&log);
                std::thread::spawn(move || {
                    let mut out = conn.try_clone().unwrap();
                    let mut handshake = ServerHandshake::new();
                    let mut signed_in = false;
                    for line in BufReader::new(conn).lines() {
                        let Ok(line) = line else { return };
                        let req: Value = serde_json::from_str(&line).unwrap();
                        log.lock().unwrap().push(req.clone());
                        let reply = if signed_in {
                            respond(&req)
                        } else {
                            let (reply, step) = handshake.reply(&line, token);
                            signed_in = step == AuthStep::Authenticated;
                            if step == AuthStep::Rejected {
                                let _ = writeln!(out, "{reply}");
                                return;
                            }
                            reply
                        };
                        if writeln!(out, "{reply}").is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, seen)
    }

    /// Publish a window on `port` in `dir` with `token` in its token file, as the app's link does.
    fn publish(dir: &Path, port: u16, token: &str) {
        let token_file = dir.join(TOKEN_FILE);
        std::fs::write(&token_file, token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        write_connection(dir, &Connection::new(port, token_file, "LightCraft test")).unwrap();
    }

    fn live(dir: &Path, allowed: fn() -> bool, when_closed: Option<WhenAppClosed>) -> Live {
        let mut cfg = LiveConfig::new(dir.to_path_buf(), Box::new(|| Ok(Headless::default())));
        cfg.allowed = allowed;
        cfg.when_closed = when_closed;
        cfg.default_folder = Some(dir.join("Agents"));
        Live::new(cfg)
    }

    /// With the window published, calls (the tool listing too) go to it after the challenge
    /// handshake, and nothing sent carries the token.
    #[test]
    fn live_calls_go_to_the_open_window_while_the_switch_allows() {
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("window");
        let (port, seen) = agent_server(TOKEN);
        publish(&dir, port, TOKEN);
        let mut live = live(&dir, || true, None);
        assert_eq!(live.call("engine.commands", json!({})), Ok(json!({"window": true})));
        assert_eq!(live.call("ui.inspect", json!({})), Ok(json!({"window": true})));
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|req| req["method"] == "ui.inspect"), "{seen:?}");
        assert!(!serde_json::to_string(&*seen).unwrap().contains(TOKEN), "the token crossed the wire: {seen:?}");
        drop(seen);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_headless_keeps_face_error_details() {
        let dir = temp("headless-face-errors");
        let mut live = live(&dir, || false, None);
        let tool = crate::call_tool(&mut live, "cmd_faces_ignore", &json!({"faces": [{}]}));
        assert!(tool.is_error);
        assert_eq!(tool.structured.unwrap()["errorDetails"], json!({"code": "invalidInput", "field": "photo", "target": 0}));
        let request = json!({"command": "faces.ignore", "params": {"faces": [{}]}});
        assert!(live.call("engine.execute", request).is_err());
        assert!(live.call("ui.inspect", json!({})).is_err());
        assert!(live.take_error_details().is_none(), "a rejected window-only call cannot inherit headless details");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_window_keeps_face_error_details_for_tools_and_batches() {
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("window-face-errors");
        let (port, _) = agent_server_with_reply(TOKEN, |req| {
            let mut reply = json!({"id": req["id"], "ok": false, "error": "reload faces"});
            match req["params"]["command"].as_str() {
                Some("faces.ignore") => reply["errorDetails"] = json!({"code": "staleSelection", "field": "rect", "target": 0}),
                Some("faces.ignored") => reply["errorDetails"] = json!({"code": "invalidInput", "field": "limit"}),
                _ => {}
            }
            reply
        });
        publish(&dir, port, TOKEN);
        let mut live = live(&dir, || true, None);
        let ignore = json!({"faces": [{"photo": 1, "index": 0, "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.4}, "reviewToken": "reviewed"}]});
        let tool = crate::call_tool(&mut live, "cmd_faces_ignore", &ignore);
        assert!(tool.is_error);
        assert_eq!(tool.structured.unwrap()["errorDetails"], json!({"code": "staleSelection", "field": "rect", "target": 0}));
        let batch = crate::call_tool(
            &mut live,
            "command_batch",
            &json!({"stop_on_error": false, "steps": [{"id": "faces.ignored", "params": {"limit": 0}}, {"id": "no.such"}]}),
        );
        assert!(batch.is_error);
        let batch = batch.structured.unwrap();
        assert_eq!(batch["results"][0]["errorDetails"], json!({"code": "invalidInput", "field": "limit"}));
        assert!(batch["results"][1].get("errorDetails").is_none());
        assert!(live.take_error_details().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// While the launcher's switch doesn't let agents in (the app then publishes no window), calls
    /// work without a window, as plain `mcp` always did, and the closed-app choice doesn't apply:
    /// not even "error".
    #[test]
    fn live_without_the_switch_works_without_a_window() {
        let dir = temp("no-switch");
        let mut live = live(&dir, || false, Some(WhenAppClosed::Error));
        assert!(matches!(live.call("engine.commands", json!({})), Ok(Value::Array(_))));
        assert!(live.call("engine.execute", json!({"command": "library.select", "params": {"ids": []}})).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A connection file a crashed app left behind (nothing listens on its port) is not a window:
    /// the closed-app choice decides.
    #[test]
    fn live_with_the_app_closed_follows_the_closed_app_choice() {
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("closed");
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = gone.local_addr().unwrap().port();
        drop(gone);
        publish(&dir, port, TOKEN);

        let err = live(&dir, || true, Some(WhenAppClosed::Error)).call("ui.inspect", json!({})).unwrap_err();
        assert!(err.contains("LightCraft"), "{err}");

        let mut headless = live(&dir, || true, Some(WhenAppClosed::Headless));
        assert!(headless.call("engine.execute", json!({"command": "library.select", "params": {"ids": []}})).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// While the switch is off the session works without a window, so the window-only tools are not
    /// listed and calling one says how to get a window, not how to connect to one. With the
    /// switch on and a window open they are listed.
    #[test]
    fn without_the_switch_the_window_only_tools_are_not_offered() {
        let _serial = crate::serial_sockets_and_children();
        let names = |live: &mut Live| -> Vec<String> {
            let (tools, _) = crate::tools::tool_definitions(live, false);
            tools.iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect()
        };
        let dir = temp("no-switch-tools");
        let mut off = live(&dir, || false, None);
        let listed = names(&mut off);
        assert!(!listed.iter().any(|n| n == "click" || n == "ui_screenshot"), "{listed:?}");
        let err = off.call("ui.screenshot", json!({})).unwrap_err();
        assert_eq!(err.contains("ArtCraft Launcher"), agents::mcp_flag(), "{err}");
        assert_eq!(err.contains("--connect"), !agents::mcp_flag(), "{err}");
        let _ = std::fs::remove_dir_all(dir);

        let dir = temp("switch-tools");
        let (port, _seen) = agent_server(TOKEN);
        publish(&dir, port, TOKEN);
        let mut on = live(&dir, || true, None);
        let listed = names(&mut on);
        assert!(listed.iter().any(|n| n == "click") && listed.iter().any(|n| n == "ui_screenshot"), "{listed:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A session that went without a window stays so, so it stops offering the window-only tools,
    /// and refuses one with advice for this mode.
    #[test]
    fn a_session_that_went_headless_stops_offering_the_window_only_tools() {
        let dir = temp("went-headless");
        let mut live = live(&dir, || true, Some(WhenAppClosed::Headless));
        assert!(!live.has_ui(), "no window and the closed-app choice is to work without one");
        assert!(live.call("engine.execute", json!({"command": "library.select", "params": {"ids": []}})).is_ok());
        assert!(!live.has_ui());
        let err = live.call("ui.inspect", json!({})).unwrap_err();
        assert!(err.contains("Restart") && !err.contains("--connect") && !err.contains("--control"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Listing the tools, as an MCP client does when it connects, doesn't start LightCraft: only a
    /// tool call does, by the closed-app choice.
    #[test]
    fn listing_the_tools_does_not_start_the_app() {
        static LAUNCHED: AtomicBool = AtomicBool::new(false);
        let dir = temp("listing");
        let mut cfg = LiveConfig::new(dir.clone(), Box::new(|| Ok(Headless::default())));
        cfg.allowed = || true;
        cfg.when_closed = Some(WhenAppClosed::Launch);
        cfg.launch_timeout = std::time::Duration::ZERO;
        cfg.launch = Some(Box::new(|| {
            LAUNCHED.store(true, Ordering::SeqCst);
            Err("not in a test".into())
        }));
        let mut live = Live::new(cfg);
        assert!(matches!(live.call("engine.commands", json!({})), Ok(Value::Array(_))));
        assert!(!LAUNCHED.load(Ordering::SeqCst), "listing started the app");
        let _ = live.call("ui.inspect", json!({}));
        assert!(LAUNCHED.load(Ordering::SeqCst), "a tool call follows the closed-app choice");
        LAUNCHED.store(false, Ordering::SeqCst);
        assert!(live.import_requiring("event", json!({})).is_err());
        assert!(LAUNCHED.load(Ordering::SeqCst), "an import must check the executing app, even when it needs launching");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Listing again after the window went away (an MCP client does on `tools/list_changed`)
    /// doesn't start LightCraft either.
    #[test]
    fn listing_after_the_window_closed_does_not_start_the_app() {
        static LAUNCHED: AtomicBool = AtomicBool::new(false);
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("listing-again");
        let (port, _seen) = agent_server(TOKEN);
        publish(&dir, port, TOKEN);
        let mut cfg = LiveConfig::new(dir.clone(), Box::new(|| Ok(Headless::default())));
        cfg.allowed = || true;
        cfg.when_closed = Some(WhenAppClosed::Launch);
        cfg.launch_timeout = std::time::Duration::ZERO;
        cfg.launch = Some(Box::new(|| {
            LAUNCHED.store(true, Ordering::SeqCst);
            Err("not in a test".into())
        }));
        let mut live = Live::new(cfg);
        assert_eq!(live.call("ui.inspect", json!({})), Ok(json!({"window": true})));
        craft_control::agents::remove_connection(&dir, std::process::id());
        assert!(matches!(live.call("engine.commands", json!({})), Ok(Value::Array(_))));
        assert!(!LAUNCHED.load(Ordering::SeqCst), "listing started the app");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A window that goes away between being found and signing in (here: one that closes every
    /// connection) gives the listing from a session without one, and doesn't start LightCraft.
    #[test]
    fn listing_from_a_window_that_went_away_does_not_start_the_app() {
        static LAUNCHED: AtomicBool = AtomicBool::new(false);
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("listing-race");
        let closing = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closing.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in closing.incoming() {
                drop(conn);
            }
        });
        publish(&dir, port, TOKEN);
        let mut cfg = LiveConfig::new(dir.clone(), Box::new(|| Ok(Headless::default())));
        cfg.allowed = || true;
        cfg.when_closed = Some(WhenAppClosed::Launch);
        cfg.launch_timeout = std::time::Duration::ZERO;
        cfg.launch = Some(Box::new(|| {
            LAUNCHED.store(true, Ordering::SeqCst);
            Err("not in a test".into())
        }));
        let mut live = Live::new(cfg);
        assert!(matches!(live.call("engine.commands", json!({})), Ok(Value::Array(_))));
        assert!(!LAUNCHED.load(Ordering::SeqCst), "listing started the app");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The session without a window is the same for the whole MCP session, also when the person
    /// turns the launcher's switch off after it was made: what the agent imported stays.
    #[test]
    fn the_headless_session_outlives_a_switch_change() {
        static ALLOWED: AtomicBool = AtomicBool::new(true);
        static OPENED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = temp("headless-kept");
        let mut cfg = LiveConfig::new(
            dir.clone(),
            Box::new(|| {
                OPENED.fetch_add(1, Ordering::SeqCst);
                Ok(Headless::default())
            }),
        );
        cfg.allowed = || ALLOWED.load(Ordering::SeqCst);
        cfg.when_closed = Some(WhenAppClosed::Headless);
        let mut live = Live::new(cfg);
        assert!(live.call("engine.execute", json!({"command": "library.select", "params": {"ids": []}})).is_ok());
        ALLOWED.store(false, Ordering::SeqCst);
        assert!(live.call("engine.execute", json!({"command": "library.select", "params": {"ids": []}})).is_ok());
        assert_eq!(OPENED.load(Ordering::SeqCst), 1, "a second session replaced the first");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An export of one photo by `id` on the session without a window reports its progress: the
    /// tool first selects the photo, and that call must not drop the export's hook.
    #[test]
    fn an_export_by_id_keeps_its_progress_hook() {
        static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = temp("export-progress");
        let mut cfg = LiveConfig::new(dir.clone(), Box::new(|| Ok(Headless::demo())));
        cfg.allowed = || false;
        let mut live = Live::new(cfg);
        let photos = live.call("engine.execute", json!({"command": "catalog.query", "params": {"limit": 1}})).unwrap();
        let id = photos.pointer("/photos/0/id").or_else(|| photos.pointer("/0/id")).and_then(Value::as_u64);
        let id = id.unwrap_or_else(|| panic!("a demo photo: {photos}"));
        live.set_progress(Some(Box::new(|_, _, _| {
            REPORTS.fetch_add(1, Ordering::SeqCst);
            true
        })));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let r = crate::call_tool(&mut live, "export", &json!({"id": id, "dir": out.to_string_lossy(), "longEdge": 64})).to_value();
        assert_eq!(r["isError"], json!(false), "{r}");
        assert!(REPORTS.load(Ordering::SeqCst) > 0, "the export ran without its progress hook");
        live.set_progress(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A program on the published port that doesn't hold the token gets nothing from the client:
    /// it can't prove itself, so no request is sent.
    #[test]
    fn a_window_without_the_token_is_refused() {
        let _serial = crate::serial_sockets_and_children();
        let dir = temp("bad-token");
        let (port, seen) = agent_server(OTHER);
        publish(&dir, port, TOKEN);
        assert!(live(&dir, || true, Some(WhenAppClosed::Error)).call("ui.inspect", json!({})).is_err());
        assert!(seen.lock().unwrap().iter().all(|req| req["method"] != "ui.inspect"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `agent_folders` names the saved folders, the default for an empty one, and says that
    /// LightCraft doesn't hold the agent to them.
    #[test]
    fn agent_folders_names_the_saved_folders_and_that_they_are_not_enforced() {
        let dir = temp("folders");
        let mut settings = agent_settings::AgentSettings::default();
        settings.read_root = dir.join("in").to_string_lossy().into_owned();
        agent_settings::save(&dir, &settings).unwrap();
        let answer = agent_folders(Some(&dir), Some(&dir.join("Agents")));
        assert_eq!(answer["read_folder"], json!(dir.join("in").to_string_lossy()));
        assert_eq!(answer["write_folder"], json!(dir.join("Agents").to_string_lossy()));
        assert_eq!(answer["confined"], json!(false));
        let _ = std::fs::remove_dir_all(dir);
    }
}
