//! Software updates, background check at startup, and startup prompt modal.
//!
//! Nightly is updated by the ArtCraft Launcher, never by this app's stable release feed: every entry
//! point below returns early on [`crate::channel::is_nightly`], so no check runs, no result dialog
//! opens and a ready stable update is never installed under a Nightly build.

use serde_json::Value;

use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::Dialog;
#[cfg(not(target_arch = "wasm32"))]
use craft::ui::display::Spinner;
use craft::ui::display::Text;
#[cfg(not(target_arch = "wasm32"))]
use craft::ui::sections::{DialogRole, FooterButton};

use crate::LightcraftApp;

#[cfg(not(target_arch = "wasm32"))]
use craft::ui::dialog::DialogHost;
#[cfg(not(target_arch = "wasm32"))]
use craft_update::updater::{Action, Status, Updater};

/// The update windows' words in the interface language, for craft-update's startup prompt and for
/// the result dialog here. The English text is the catalog key, as for [`crate::i18n::tr`]; the
/// `{app}`-style placeholders are filled after the lookup, so a translation may put them anywhere
/// in its sentence.
#[cfg(not(target_arch = "wasm32"))]
fn translate(text: &str, args: &[(&str, &str)]) -> String {
    craft_update::translate::fill(crate::i18n::tr(text), args)
}

/// What the result dialog of a requested check answered.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckResultResponse {
    None,
    Close,
    CheckAgain,
    RestartToUpdate,
}

pub(crate) struct Runtime {
    #[cfg(not(target_arch = "wasm32"))]
    updater: Updater,
    /// Where the updater puts its startup prompt; it runs on frames with no other LightCraft modal open.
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

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Runtime {
    /// Tests: show the startup prompt for `release`, as a startup check that found it would.
    pub(crate) fn offer(&mut self, release: craft_update::Release) {
        self.updater.offer(release);
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            updater: Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_translator(translate),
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

/// The SDK host cannot see LightCraft's separate modal stack. Leave it idle while a LightCraft
/// dialog owns input rather than mounting two dialogs in the same stack position.
#[cfg(not(target_arch = "wasm32"))]
fn another_modal_open(app: &LightcraftApp) -> bool {
    app.ui.dialog.is_some() || crate::panels::library_problem::blocks_dialog_input(app) || crate::panels::notices::blocks_input(app)
}

/// Modal update prompts and results own the keyboard; the installed-version notice stays modeless.
pub(crate) fn blocks_input(app: &LightcraftApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !crate::channel::is_nightly()
            && !another_modal_open(app)
            && (app.updates_rt.updater.prompt_open() || !matches!(app.updates_rt.updater.status(), Status::Idle | Status::Updated(_)))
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
        app.updates_rt.status_message = Some(crate::i18n::tr("Update check is not supported in the web browser.").into());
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

/// Whether the result dialog shows: for every status but idle (a requested check, and the first
/// start after an update, which reports that it installed or why it failed), and never over the
/// startup prompt.
#[cfg(not(target_arch = "wasm32"))]
fn result_window_shows(status: &Status, prompt_open: bool) -> bool {
    !prompt_open && !matches!(status, Status::Idle)
}

/// The startup offer stays with craft-update. Only the app's requested-check result is adapted
/// here: retries queue a check for `tick`, and a restart still follows the updater's unsaved guard.
#[cfg(not(target_arch = "wasm32"))]
fn show_result(ctx: &egui::Context, status: &Status) -> CheckResultResponse {
    use craft::ui::contract::overlay::Outside;

    if matches!(status, Status::Idle) || craft::ui::runtime::measure::active(ctx) {
        return CheckResultResponse::None;
    }
    let choices = result_choices(status);
    let buttons = choices.iter().map(|(label, _, _)| FooterButton::new((*label).to_owned(), DialogRole::Other));
    let notice = matches!(status, Status::Updated(_));
    let mut answer = CheckResultResponse::None;
    crate::dialogs::host_ui(ctx, egui::Id::unique("lightcraft.updates.host"), |ui| {
        let (output, record) = craft::ui::runtime::inspect::record(ui, egui::Id::unique("lightcraft.updates.inspect"), |ui| {
            let dialog = Dialog::new(crate::i18n::tr("LightCraft Updates").to_owned())
                .id_salt("lightcraft.updates.result")
                .opened(Bind::given(true))
                .buttons(buttons)
                .overlay(|mut overlay| {
                    // The old result card dismissed on an outside click, except the modeless
                    // installed-version notice. No update operation is canceled by dismissing it.
                    overlay.dismiss = overlay.dismiss.outside(Outside::Keep);
                    overlay
                });
            let dialog = if notice { dialog.modeless() } else { dialog };
            let shown = dialog.show(ui, |ui, _| result_body(ui, status));
            if !ui.is_sizing_pass() {
                if let Some((_, _, choice)) = shown.output.picked.and_then(|at| choices.get(at)) {
                    answer = *choice;
                } else if shown.output.closed.is_some() || (!notice && outside_click(ui, &shown.output.response)) {
                    answer = CheckResultResponse::Close;
                }
                crate::widgets::register_response("dialog:updates", shown.output.response.rect, &shown.output.response);
            }
            shown.output
        });
        // Footer hit areas come from real SDK controls, including their clip and layer. They
        // are not invisible proxy widgets, and measurement publishes no automation targets.
        if !ui.is_sizing_pass()
            && let Some(record) = record
        {
            for element in &record.elements {
                let Some(facts) = &element.facts else {
                    continue;
                };
                if facts.role != "Button" {
                    continue;
                }
                let Some((_, id, _)) = choices.iter().find(|(label, _, _)| facts.name.as_deref() == Some(*label)) else {
                    continue;
                };
                let Some(hit) = record.hits.iter().find(|hit| hit.owner == element.id && hit.part == element.part) else {
                    continue;
                };
                let mut response = output.response.clone();
                response.id = element.id;
                response.rect = hit.rect;
                response.interact_rect = hit.rect;
                crate::widgets::register_response(*id, hit.rect, &response);
            }
        }
    });
    answer
}

/// A primary click outside the result dialog: pressed outside it (the framework's modal takes that press from the
/// window below and reports it to the dialog) and released in a later pass, as the old result card closed.
#[cfg(not(target_arch = "wasm32"))]
fn outside_click(ui: &egui::Ui, dialog: &egui::Response) -> bool {
    let key = egui::Id::unique("lightcraft.updates.outside-press");
    let rect = dialog.rect;
    let pressed = craft::ui::runtime::overlay::pressed_outside(ui.ctx(), dialog.id)
        || ui.input(|input| input.pointer.primary_pressed() && input.pointer.press_origin().is_some_and(|at| !rect.contains(at)));
    if pressed {
        ui.data_mut(|d| d.insert_temp(key, true));
    }
    let released = ui.input(|input| {
        input.events.iter().any(|event| matches!(event, egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, pos, .. } if !rect.contains(*pos)))
    });
    released && !pressed && ui.data_mut(|d| d.remove_temp::<bool>(key)).unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn result_choices(status: &Status) -> Vec<(&'static str, &'static str, CheckResultResponse)> {
    if matches!(status, Status::Checking | Status::Idle) {
        return Vec::new();
    }
    let mut choices = vec![(crate::i18n::tr("OK"), "button:updatesOk", CheckResultResponse::Close)];
    match status {
        Status::Failed(_) | Status::InstallFailed(_) => {
            choices.push((crate::i18n::tr("Check Again"), "button:updatesCheckAgain", CheckResultResponse::CheckAgain))
        }
        Status::Ready => choices.push((crate::i18n::tr("Restart to Update"), "button:updatesRestart", CheckResultResponse::RestartToUpdate)),
        _ => {}
    }
    choices
}

#[cfg(not(target_arch = "wasm32"))]
fn result_body(ui: &mut egui::Ui, status: &Status) {
    ui.set_width(400.0_f32.min(ui.ctx().content_rect().width() - 64.0).max(160.0));
    let (app, version) = (crate::UPDATE_APP.name, env!("CARGO_PKG_VERSION"));
    Text::new(format!("{app} v{version}")).show(ui);
    Text::new(translate("by {developer}", &[("developer", crate::UPDATE_APP.developer)])).show(ui);
    match status {
        Status::Checking | Status::Installing => {
            ui.horizontal(|ui| {
                Spinner::new().show(ui);
                Text::new(
                    crate::i18n::tr(if matches!(status, Status::Checking) { "Checking for updates…" } else { "Installing update…" }).to_owned(),
                )
                .show(ui);
            });
        }
        Status::Failed(error) | Status::InstallFailed(error) => {
            Text::new(
                crate::i18n::tr(if matches!(status, Status::Failed(_)) {
                    "Could not check for updates."
                } else {
                    "The update could not be installed:"
                })
                .to_owned(),
            )
            .show(ui);
            // Keep arbitrary service errors scrollable and copyable; a long error cannot push
            // retry or dismissal off screen. SelectableText is the SDK's read-only control.
            egui::ScrollArea::vertical().id_salt("updatesError").max_height(160.0).show(ui, |ui| {
                craft::ui::text::SelectableText::new("Update error", error).multiline().show(ui);
            });
            if matches!(status, Status::Failed(_)) {
                Text::new(translate("All releases are listed at {url}", &[("url", &crate::UPDATE_APP.releases_url())])).show(ui);
            }
        }
        Status::Ready => {
            Text::new(translate(craft_update::updater::READY_TEXT, &[("app", app)])).show(ui);
        }
        Status::Managed => {
            Text::new(translate(
                "{app} {version} follows the version chosen in the launcher, so it does not update itself.",
                &[("app", app), ("version", version)],
            ))
            .show(ui);
        }
        Status::Updated(updated) => {
            Text::new(translate("{app} updated to {version}.", &[("app", app), ("version", updated)])).show(ui);
        }
        Status::UpToDate => {
            Text::new(translate("{app} {version} is the newest version available.", &[("app", app), ("version", version)])).show(ui);
        }
        Status::RateLimited => {
            Text::new(crate::i18n::tr("Could not check for updates: GitHub's request limit was reached. Try again later.").to_owned()).show(ui);
        }
        _ => {}
    }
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
        // The background updater still ticks while another dialog owns the UI. Wait until it
        // clears before enqueuing an offer or consuming any input in the SDK host.
        if another_modal_open(app) {
            // A press outside the result dialog must not wait for a release across the modal.
            ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("lightcraft.updates.outside-press")));
            return;
        }
        // The close for a ready update waits until nothing is unsaved.
        let clean = app.session.unsaved().is_none();
        let rt = &mut app.updates_rt;
        match rt.updater.run(&mut rt.dialogs, clean) {
            Action::OpenUrl(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            Action::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
        crate::dialogs::host_ui(ctx, egui::Id::unique("lightcraft.updates.prompt"), |ui| rt.dialogs.run(ui));
        // A found update opens the startup prompt and leaves the status idle, which ends the result dialog.
        if result_window_shows(rt.updater.status(), rt.updater.prompt_open()) {
            match show_result(ctx, rt.updater.status()) {
                CheckResultResponse::None => {}
                // Closing the dialog dismisses the outcome it showed.
                CheckResultResponse::Close => rt.updater.dismiss_status(),
                CheckResultResponse::CheckAgain => rt.check_requested = true,
                // The next `run` asks the window to close once nothing is unsaved.
                CheckResultResponse::RestartToUpdate => rt.updater.restart_to_update(),
            }
        }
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

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "updates_external155_tests.rs"]
mod updates_external155_tests;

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
    fn startup_prompt_waits_for_the_app_dialog_to_close() {
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        let ctx = egui::Context::default();
        // as the app does before its first pass: the prompt is a framework window, whose commands this declares
        app.install_framework(&ctx);
        let release = craft_update::Release {
            tag: "v99.0.0".into(),
            version: craft_update::parse_version("99.0.0"),
            name: "LightCraft 99.0.0".into(),
            html_url: "https://github.com/storytold/lightcraft/releases/tag/v99.0.0".into(),
            ..Default::default()
        };
        // A missing pins file means stable releases, whatever the launcher on this machine chose.
        let no_pins = lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("no-launcher-pins.json");
        app.updates_rt.updater = Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_pins_path(no_pins);
        offer_and_wait(&mut app.updates_rt.updater, release);

        app.ui.dialog = Some(crate::state::Dialog::About);
        let mut blocked = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!blocks_input(&app), "the active LightCraft dialog owns input");
            show(&mut app, ui.ctx());
        });
        blocked.textures_delta.clear();
        assert!(blocked.shapes.is_empty(), "the pending offer cannot mount over About");
        assert!(app.updates_rt.updater.prompt_open(), "the offer is deferred, not discarded");

        app.ui.dialog = None;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(blocks_input(&app));
            show(&mut app, ui.ctx());
        });
        output.textures_delta.clear();
        assert!(app.updates_rt.updater.prompt_open());
        assert!(!output.shapes.is_empty(), "the pending offer opens after the app dialog closes");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_rate_limited_check_only_offers_dismissal() {
        let choices = result_choices(&Status::RateLimited);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].2, CheckResultResponse::Close);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn startup_prompt_keeps_cursor_visible_in_fullscreen_preview() {
        let lib = crate::tests::fixtures::SyntheticLibrary::with_photos("fullscreen-cursor-update", 1);
        let mut app = lib.app();
        app.ui.settings.gpu = false;
        app.services.local_places = Some(Vec::new());
        let no_pins = lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("no-launcher-pins.json");
        app.updates_rt.updater = Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_pins_path(no_pins);
        let release = craft_update::Release {
            tag: "v99.0.0".into(),
            version: craft_update::parse_version("99.0.0"),
            name: "LightCraft 99.0.0".into(),
            html_url: "https://github.com/storytold/lightcraft/releases/tag/v99.0.0".into(),
            ..Default::default()
        };
        offer_and_wait(&mut app.updates_rt.updater, release);
        app.ui.fullscreen = true;
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        for _ in 0..210 {
            h.step();
        }
        assert!(h.app.ui.fullscreen && h.app.updates_rt.updater.prompt_open());
        assert_ne!(h.last_cursor, egui::CursorIcon::None, "startup update prompt keeps cursor visible while idle");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn result_window_shows_every_status_but_idle() {
        let shown = [
            Status::Checking,
            Status::UpToDate,
            Status::Failed("no network".into()),
            Status::Installing,
            Status::Ready,
            Status::Managed,
            Status::Updated("0.2.0".into()),
            Status::InstallFailed("disk full".into()),
        ];
        for status in &shown {
            assert!(result_window_shows(status, false), "{status:?}");
            assert!(!result_window_shows(status, true), "{status:?} over the prompt");
        }
        assert!(!result_window_shows(&Status::Idle, false));
    }
}
