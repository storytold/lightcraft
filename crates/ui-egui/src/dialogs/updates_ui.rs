//! Software updates: the check at startup, craft-update's startup prompt (`UpdatePromptDialog`) and the result
//! of Help > Check for Updates (`UpdateCheckDialog`), both on a craft-ui `DialogHost` that runs every frame.
//!
//! Nightly is updated by the ArtCraft Launcher, never by this app's stable release feed: every entry
//! point below returns early on [`crate::channel::is_nightly`], so no check runs, no result dialog
//! opens and a ready stable update is never installed under a Nightly build.

use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
#[cfg(target_arch = "wasm32")]
use craft::ui::dialog::Dialog;
#[cfg(target_arch = "wasm32")]
use craft::ui::display::Text;

use crate::LightcraftApp;

#[cfg(not(target_arch = "wasm32"))]
use craft::ui::dialog::DialogHost;
#[cfg(not(target_arch = "wasm32"))]
use craft_update::stack_dialogs::{CheckChoice, UpdateCheckDialog};
#[cfg(not(target_arch = "wasm32"))]
use craft_update::updater::{Action, Status, Updater};

pub(crate) struct Runtime {
    #[cfg(not(target_arch = "wasm32"))]
    updater: Updater,
    /// The update dialogs: the updater's startup prompt and the check's result.
    #[cfg(not(target_arch = "wasm32"))]
    dialogs: DialogHost,
    /// The desktop app turns the check at start on; tests and the web build leave it off.
    #[cfg(not(target_arch = "wasm32"))]
    startup_check: bool,
    #[cfg(not(target_arch = "wasm32"))]
    check_requested: bool,
    /// The context of the last frame, to wake the UI when a check is queued from a menu callback.
    #[cfg(not(target_arch = "wasm32"))]
    repaint: Option<egui::Context>,
    /// A requested check's result dialog is showing.
    #[cfg(target_arch = "wasm32")]
    pub(crate) manual_window_open: bool,
    #[cfg(target_arch = "wasm32")]
    pub(crate) status_message: Option<String>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            updater: Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")),
            #[cfg(not(target_arch = "wasm32"))]
            dialogs: DialogHost::new(),
            #[cfg(not(target_arch = "wasm32"))]
            startup_check: false,
            #[cfg(not(target_arch = "wasm32"))]
            check_requested: false,
            #[cfg(not(target_arch = "wasm32"))]
            repaint: None,
            #[cfg(target_arch = "wasm32")]
            manual_window_open: false,
            #[cfg(target_arch = "wasm32")]
            status_message: None,
        }
    }
}

impl LightcraftApp {
    /// Whether the app asks for a newer release when it starts (off until the desktop app turns it on).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_startup_update_check(&mut self, on: bool) {
        self.updates_rt.startup_check = on;
    }

    /// Starts the helper of a ready update, which installs it once the process has exited. Call it
    /// in `on_exit` when the process ends there without dropping the app.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_pending_update(&mut self) {
        if crate::channel::is_nightly() {
            return;
        }
        self.updates_rt.updater.start_pending_update();
    }
}

/// The update prompt and a modal result own the keyboard; the installed-version notice stays modeless.
pub(crate) fn blocks_input(app: &LightcraftApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !crate::channel::is_nightly() && (app.updates_rt.updater.prompt_open() || app.updates_rt.dialogs.shows_modal())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
}

pub(crate) fn check(app: &mut LightcraftApp) -> Result<Value, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::channel::is_nightly() {
            // Also keeps a command-palette or shortcut invocation from asking the stable feed.
            return Err("LightCraft Nightly is updated by the ArtCraft Launcher".into());
        }
        app.updates_rt.check_requested = true;
        if let Some(ctx) = &app.updates_rt.repaint {
            ctx.request_repaint();
        }
        Ok(Value::Null)
    }
    #[cfg(target_arch = "wasm32")]
    {
        app.updates_rt.manual_window_open = true;
        app.updates_rt.status_message = Some("Update check is not supported in the web browser.".into());
        Ok(Value::Null)
    }
}

pub(crate) fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    if craft::ui::runtime::measure::active(ctx) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::channel::is_nightly() {
            return;
        }
        let rt = &mut app.updates_rt;
        rt.repaint = Some(ctx.clone());
        if std::mem::take(&mut rt.check_requested) {
            rt.updater.check_now();
        } else if rt.startup_check {
            rt.updater.check_at_start();
        }
        rt.updater.tick(ctx);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (app, ctx);
}

/// Feeds the check dialog the updater's status, and opens it for every status but idle (a requested check, and the
/// first start after an update, which reports that it installed or why it failed), never over the startup prompt;
/// carries out what it answered.
#[cfg(not(target_arch = "wasm32"))]
fn pump(rt: &mut Runtime) {
    let status = rt.updater.status().clone();
    if let Some(answer) = rt.dialogs.take::<UpdateCheckDialog>() {
        match answer.ok() {
            Some(CheckChoice::CheckAgain | CheckChoice::CheckNow) => {
                rt.check_requested = true;
                if let Some(ctx) = &rt.repaint {
                    ctx.request_repaint();
                }
            }
            // The next `run` asks the window to close once nothing is unsaved.
            Some(CheckChoice::RestartToUpdate) => rt.updater.restart_to_update(),
            // Closing the dialog dismisses the outcome it showed.
            Some(CheckChoice::Close) | None => rt.updater.dismiss_status(),
            // LightCraft never offers a release in the check dialog, so Update and Download do not arrive.
            Some(_) => {}
        }
    } else if let Some(dialog) = rt.dialogs.get_mut::<UpdateCheckDialog>() {
        dialog.set_status(status);
    } else if !rt.updater.prompt_open() && status != Status::Idle {
        let mut dialog = UpdateCheckDialog::new(env!("CARGO_PKG_VERSION"));
        dialog.set_status(status);
        rt.dialogs.open(dialog);
    }
}

/// Runs the update dialogs and registers their buttons for `ui.clickWidget` as `button:updates` and the button's
/// label without spaces (`button:updatesOK`, `button:updatesCheckAgain`, `button:updatesLater`).
#[cfg(not(target_arch = "wasm32"))]
fn run_dialogs(dialogs: &mut DialogHost, ctx: &egui::Context) {
    crate::dialogs::host_ui(ctx, egui::Id::unique("lightcraft.updates.host"), |ui| {
        let ((), record) = craft::ui::runtime::inspect::record(ui, egui::Id::unique("lightcraft.updates.inspect"), |ui| dialogs.run(ui));
        let Some(record) = record else { return };
        for element in &record.elements {
            let Some(facts) = &element.facts else { continue };
            let (true, Some(name)) = (facts.role == "Button", facts.name.as_deref()) else { continue };
            let Some(hit) = record.hits.iter().find(|hit| hit.owner == element.id && hit.part == element.part) else { continue };
            let Some(mut response) = ctx.read_response(element.id) else { continue };
            response.rect = hit.rect;
            response.interact_rect = hit.rect;
            let label: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
            crate::widgets::register_response(format!("button:updates{label}"), hit.rect, &response);
        }
    });
}

pub(crate) fn show(app: &mut LightcraftApp, ctx: &egui::Context) {
    // Measurement must not consume keys, dismiss outcomes, or start the retained updater's actions.
    if craft::ui::runtime::measure::active(ctx) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::channel::is_nightly() {
            return;
        }
        // An installation, and the close for a ready update, wait until nothing is unsaved.
        let clean = app.session.unsaved().is_none();
        let rt = &mut app.updates_rt;
        match rt.updater.run(&mut rt.dialogs, clean) {
            Action::OpenUrl(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            Action::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
        run_dialogs(&mut rt.dialogs, ctx);
        pump(rt);
    }

    #[cfg(target_arch = "wasm32")]
    if app.updates_rt.manual_window_open && show_web_result(ctx, app.updates_rt.status_message.as_deref()) {
        app.updates_rt.manual_window_open = false;
    }
}

/// The browser's answer to a requested check, in a modeless framework dialog with one OK: true once it is dismissed
/// (OK, Escape or Enter).
#[cfg(target_arch = "wasm32")]
fn show_web_result(ctx: &egui::Context, message: Option<&str>) -> bool {
    use std::cell::Cell;
    let dismissed = Cell::new(false);
    crate::dialogs::host_ui(ctx, egui::Id::unique("lightcraft.updates.host"), |ui| {
        let ok = [crate::dialogs::FooterSpec {
            label: crate::i18n::tr("OK").to_owned(),
            name: "button:updatesWebOk".into(),
            enabled: true,
            primary: true,
        }];
        let output = Dialog::new(crate::i18n::tr("LightCraft Updates").to_owned())
            .id_salt("lightcraft.updates.web")
            .opened(Bind::given(true))
            .footer(|ui, _| {
                if crate::dialogs::footer_buttons(ui, "lightcraft.updates.web", &ok).is_some() {
                    dismissed.set(true);
                }
            })
            .close_on_enter(true)
            // the rest of the application stays reachable, as before
            .modeless()
            .show(ui, |ui, _| {
                if let Some(message) = message {
                    Text::new(message.to_owned()).show(ui);
                }
            })
            .output;
        if !craft::ui::runtime::measure::active(ctx) && output.closed.is_some() {
            dismissed.set(true);
        }
    });
    dismissed.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::Session;

    #[test]
    fn default_runtime_is_idle() {
        let rt = Runtime::default();
        #[cfg(target_arch = "wasm32")]
        assert!(!rt.manual_window_open);
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert!(!rt.startup_check);
            assert!(!rt.updater.prompt_open());
            assert_eq!(rt.updater.status(), &Status::Idle);
        }
    }

    /// Offers `release` and returns once its prompt is open. The updater reads the installed
    /// files for an offer on a thread of its own, which only answers; `tick` polls for the
    /// answer, as each frame does. The test fails when the launcher manages this copy or when the
    /// answered offer opens no prompt.
    #[cfg(not(target_arch = "wasm32"))]
    fn offer_and_wait(updater: &mut Updater, release: craft_update::Release) {
        let ctx = egui::Context::default();
        updater.tick(&ctx);
        updater.offer(release);
        assert!(updater.managed().is_none(), "the launcher manages this copy, so it ignored the offer");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !updater.prompt_open() {
            assert!(std::time::Instant::now() < deadline, "the answered offer opened no prompt");
            std::thread::sleep(std::time::Duration::from_millis(5));
            updater.tick(&ctx);
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn startup_prompt_shows_and_closes() {
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        let ctx = egui::Context::default();
        // A missing pins file means stable releases, whatever the launcher on this machine chose.
        let no_pins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("no-launcher-pins.json");
        app.updates_rt.updater = Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_pins_path(no_pins);
        offer_and_wait(&mut app.updates_rt.updater, release_99());

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(&mut app, ui.ctx());
        });
        output.textures_delta.clear();
        assert!(app.updates_rt.updater.prompt_open());
    }

    /// A release newer than any LightCraft build.
    #[cfg(not(target_arch = "wasm32"))]
    fn release_99() -> craft_update::Release {
        craft_update::Release {
            tag: "v99.0.0".into(),
            version: craft_update::parse_version("99.0.0"),
            name: "LightCraft 99.0.0".into(),
            html_url: "https://github.com/storytold/lightcraft/releases/tag/v99.0.0".into(),
            ..Default::default()
        }
    }

    /// An updater for LightCraft's update app whose checks answer `source`, with its records and the launcher's pins
    /// (a file that does not exist: stable releases) under a folder of the test's own.
    #[cfg(not(target_arch = "wasm32"))]
    fn simulated(name: &str, source: craft_update::updater::CheckSource) -> Updater {
        let root = std::env::temp_dir().join(format!("lc-updates-{name}-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
        Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION"))
            .with_source(source)
            .with_paths(craft_update::Paths::under(&root))
            .with_pins_path(root.join("no-launcher-pins.json"))
    }

    /// A simulated update: the check at start finds a newer release, and the prompt opens on the app's dialog host with
    /// LightCraft's name and icon in its head, not the name's initial. In English the framework host carries no icon,
    /// so the icon is the one `UPDATE_APP` gives the updater.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_found_update_opens_the_shared_prompt_with_the_app_icon() {
        use craft_update::stack_dialogs::UpdatePromptDialog;
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        app.updates_rt.updater = simulated("prompt", std::sync::Arc::new(|| Ok(Some(release_99()))));
        app.set_startup_update_check(true);
        let mut h = crate::headless::Headless::new(app, [1300.0, 820.0], 1.0);
        let shown = h.step_until(std::time::Duration::from_secs(10), |h| {
            h.app.updates_rt.dialogs.is_open::<UpdatePromptDialog>() && h.painted_text().iter().any(|t| t.contains("99.0.0"))
        });
        assert!(shown, "the found release opened no prompt: {:?}", h.painted_text());
        assert!(blocks_input(&h.app), "the prompt owns the keyboard");
        let text = h.painted_text();
        assert!(text.iter().any(|t| t == "LightCraft"), "the head names the app: {text:?}");
        assert!(!text.iter().any(|t| t == "L" || t == "A"), "the icon takes the initial's place: {text:?}");
        let pictures = h
            .view
            .painted_shapes()
            .iter()
            .filter(|shape| matches!(shape, egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default()))
            .count();
        assert!(pictures > 0, "the head paints the icon");
    }

    /// Help > Check for Updates: a failed check shows the shared result dialog, Check Again runs the regular check
    /// again, and closing the dialog dismisses the outcome and gives the keyboard back.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn check_again_from_the_result_dialog_runs_another_check() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        app.updates_rt.updater =
            simulated("retry", std::sync::Arc::new(move || if count.fetch_add(1, Ordering::SeqCst) == 0 { Err("offline".into()) } else { Ok(None) }));
        let mut h = crate::headless::Headless::new(app, [1300.0, 820.0], 1.0);
        let limit = std::time::Duration::from_secs(10);
        check(&mut h.app).unwrap();
        let failed = |h: &crate::headless::Headless| {
            matches!(h.app.updates_rt.updater.status(), Status::Failed(_)) && h.app.updates_rt.dialogs.is_open::<UpdateCheckDialog>()
        };
        assert!(h.step_until(limit, failed), "the failed check shows no result");
        assert!(blocks_input(&h.app));
        let ctx = h.view.ctx.clone();
        let dialogs = &mut h.app.updates_rt.dialogs;
        dialogs.get_mut::<UpdateCheckDialog>().unwrap().set_choice(CheckChoice::CheckAgain);
        assert!(dialogs.confirm::<UpdateCheckDialog>(&ctx));
        assert!(h.step_until(limit, |h| matches!(h.app.updates_rt.updater.status(), Status::UpToDate)), "Check Again ran no check");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(h.step_until(limit, |h| h.app.widget_hits.iter().any(|(id, _)| id == "button:updatesOK")), "the result's OK is not registered");
        let answer = h.request("ui.clickWidget", serde_json::json!({"id": "button:updatesOK"}), limit);
        assert_eq!(answer["ok"], true, "{answer}");
        assert!(
            h.step_until(limit, |h| !blocks_input(&h.app) && h.app.updates_rt.updater.status() == &Status::Idle),
            "OK did not dismiss the result"
        );
    }
}
