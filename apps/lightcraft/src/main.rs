//! LightCraft desktop app.
//!
//! Usage: `lightcraft [--library DIR | --memory] [--no-demo] [--no-update-check] [--control <port>] [files or folders…]`
//!
//! The library (catalog, presets, thumbnail cache) lives in `--library DIR`, else
//! `$LIGHTCRAFT_LIBRARY`, else — with Settings ▸ General ▸ At launch set to *Ask me*, or Alt/Option
//! held as the window appears — the one chosen in a list of the recent libraries, else the library
//! last opened, else `LightCraft Library` in the user's Pictures folder
//! ([`lightcraft_engine::library::default_dir`], [`lightcraft_ui_egui::panels::library_problem::launch_plan`]); a new library starts with the
//! procedural demo photos unless `--no-demo` or files are given. Files and folders on the command
//! line are imported (duplicates are skipped). `--memory` runs an in-memory session that writes
//! nothing (demo photos unless files are given; used by the README showcase scripts). A library
//! that can't be opened is never replaced silently: the window says why and asks what to do
//! (`lightcraft_ui_egui::panels::library_problem`).
//!
//! `--control <port>` (or `LIGHTCRAFT_CONTROL_PORT`) starts a localhost JSON-lines control server:
//! `{"id":1,"method":"ui.inspect","params":{}}` → `{"id":1,"ok":true,"result":…}`.
//! See `lightcraft_ui_egui::control` for the methods.
//!
//! On Windows, release builds are GUI-subsystem programs: launching the app opens no console
//! window (issue #7). Their `--help` / `--version` output and diagnostics then have no console to
//! go to; use `lightcraft-cli` (a console program) from a terminal, or a debug build.
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod alloc_release;
mod appearance;
#[cfg(any(target_os = "macos", test))]
mod appkit_defaults;
#[cfg(test)]
mod build_channel;
mod build_flavor;
#[cfg(target_os = "linux")]
mod colord;
mod control_server;
mod dialog_filter;
mod editors;
#[cfg(any(target_os = "macos", test))]
mod finder;
mod hdr_display;
#[cfg(target_os = "macos")]
mod keep_awake;
mod logging;
#[cfg(target_os = "macos")]
mod native_menu;
#[cfg(target_os = "macos")]
mod panel_menu;
#[cfg(any(target_os = "linux", windows))]
mod profile_file;
#[cfg(target_os = "macos")]
mod reduce_motion;
#[cfg(target_os = "macos")]
mod screen_profile;
#[cfg(windows)]
mod win_screen_profile;
#[cfg(all(unix, not(target_os = "macos")))]
mod window_backend;
// plain arithmetic: only macOS calls it, and its tests build and run on every platform
#[cfg(any(target_os = "macos", test))]
mod traffic_layout;
#[cfg(target_os = "macos")]
mod traffic_lights;
mod window_gpu;

use lightcraft_engine::Session;
use lightcraft_ui_egui::panels::library_problem::{Launch, LibraryProblem};
use lightcraft_ui_egui::panels::notices::{self as notices, Notice};
use lightcraft_ui_egui::{LightcraftApp, Services, UiState};

mod gpu_crash;
mod launch;
mod launch_profile;
mod nightly_session;
mod platform;
mod prefs;
mod process_identity;
mod profile_root;
mod session;
mod startup_stages;

use gpu_crash::{
    gpu_crash_check, gpu_lost_check_at, gpu_lost_marker_path, gpu_lost_reason, gpu_lost_restart_check, lost_again_too_soon, lost_device_panic,
    older_amd_start, record_gpu_lost, remember_incomplete_image, restart_after_gpu_lost, window_files,
};
#[cfg(test)]
use gpu_crash::{gpu_crash_check_at, gpu_crash_notice, restart_args, window_wgpu_options};
#[cfg(test)]
use launch::launch_imports_in;
use launch::{
    HELP, LaunchArgs, control_port_from, install_panic_hooks, launch_imports, launch_library_choice, log_dir, startup_failed, stopped_text,
    stopped_while_running,
};
#[cfg(test)]
use platform::{explorer_select_arg, explorer_select_command, file_uri, windows_open_url_command};
use prefs::{MAXIMIZE_LATER, PrefsWriter, as_remembered, load_prefs, prefs_path};
#[cfg(test)]
use prefs::{load_prefs_at, write_atomic};
use session::{open_session, services};

/// Reverse-DNS app id of the selected channel: Wayland app id, `.desktop` file and icon name
/// (see [`lightcraft_ui_egui::channel`]). Stable keeps `ai.storyteller.lightcraft` byte for byte.
fn app_id() -> &'static str {
    lightcraft_ui_egui::channel::app_id()
}

/// Agents in the open window: while the ArtCraft Launcher's switch (Settings › AI agents) names
/// LightCraft, the agent link serves the control channel for `lightcraft-cli mcp` and publishes
/// `agent-connection.json` in the settings folder (`lightcraft_ui_egui::agents`). `--control`
/// manages its own server for the whole run instead. Nightly is not the app the launcher's switch
/// names and has no control server, so it takes no agents this way.
fn agents(control_port: Option<u16>, ctx: &egui::Context) -> lightcraft_ui_egui::agents::Agents {
    use craft::automation::agents::{AgentLink, AgentSwitch, remove_stale_connection};
    use lightcraft_ui_egui::agents::{Agents, LAUNCHER_APP_ID};
    let settings_dir = lightcraft_engine::config::config_dir();
    // A file a crashed launch left behind names a port nothing serves.
    if let Some(dir) = &settings_dir {
        remove_stale_connection(dir);
    }
    let wake = ctx.clone();
    let switch = AgentSwitch::watch(LAUNCHER_APP_ID, move || wake.request_repaint());
    match control_port {
        Some(port) => Agents::managed_by_launch(port, switch, settings_dir),
        None => Agents::new(AgentLink::new(settings_dir.clone(), format!("LightCraft {}", env!("CARGO_PKG_VERSION"))), switch, settings_dir),
    }
}

/// The window, taskbar and Dock icon (assets/app-icon/, regenerated by packaging/icons.sh). macOS
/// gets the version with Apple's transparent margin so it sits right among the other Dock icons.
fn app_icon() -> egui::IconData {
    #[cfg(target_os = "macos")]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/lightcraft-macos-512.png");
    #[cfg(not(target_os = "macos"))]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.lightcraft.png");
    eframe::icon_data::from_png_bytes(png).unwrap_or_default()
}

struct App(LightcraftApp, PrefsWriter, Option<HostWindow>, NightlyExit, #[cfg(target_os = "macos")] Option<native_menu::NativeMenu>);

/// Host ownership, not a Context retained by its own plugin; the legacy `None` constructor remains valid.
struct HostWindow {
    ctx: egui::Context,
    textures: Option<WindowTextures>,
    #[cfg(target_os = "macos")]
    finder: finder::Finder,
    /// This start's stages (`None`: tests that build a window without one).
    startup: Option<std::sync::Arc<startup_stages::Journal>>,
}

/// What the exit path must finish: the Nightly session record (if this window owns it) and whether
/// the window ever showed its owner the interruption notice.
struct NightlyExit {
    session: nightly_session::Shared,
    notice_shown: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl NightlyExit {
    /// A window with no Nightly session to finish: Stable, a `--memory` session, and the tests that
    /// build an `App` without one.
    #[cfg(test)]
    fn none() -> Self {
        Self {
            session: std::sync::Arc::new(std::sync::Mutex::new(None)),
            notice_shown: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn finish(&self) {
        nightly_session::finish_once(&self.session, self.notice_shown.load(std::sync::atomic::Ordering::Relaxed));
    }
}

/// Draws renders that stayed on the GPU: registers their textures with the window's egui-wgpu
/// renderer (the GPU renderer runs on the window's device, see [`offer_window_device`]).
struct WindowTextures {
    device: eframe::wgpu::Device,
    queue: eframe::wgpu::Queue,
    renderer: std::sync::Arc<egui::mutex::RwLock<eframe::egui_wgpu::Renderer>>,
}

/// The window sampler for a GPU-resident view: the filters the renderer chose for the slot (nearest
/// magnification for a native-resolution photo past 100 %, #2643), edges clamped as for egui's own
/// textures.
fn view_sampler(options: egui::TextureOptions) -> eframe::wgpu::SamplerDescriptor<'static> {
    let filter = |f: egui::TextureFilter| match f {
        egui::TextureFilter::Nearest => eframe::wgpu::FilterMode::Nearest,
        egui::TextureFilter::Linear => eframe::wgpu::FilterMode::Linear,
    };
    eframe::wgpu::SamplerDescriptor {
        label: Some("lightcraft view"),
        mag_filter: filter(options.magnification),
        min_filter: filter(options.minification),
        ..Default::default()
    }
}

impl lightcraft_ui_egui::render::ScreenTextures for WindowTextures {
    fn show(
        &mut self,
        frame: &lightcraft_engine::media::ScreenFrame,
        id: Option<egui::TextureId>,
        options: egui::TextureOptions,
    ) -> Option<egui::TextureId> {
        let view = frame.texture.create_view(&Default::default());
        let mut r = self.renderer.write();
        let sampler = view_sampler(options);
        Some(match id {
            Some(id) => {
                r.update_egui_texture_from_wgpu_texture_with_sampler_options(&self.device, &view, sampler, id);
                id
            }
            None => r.register_native_texture_with_sampler_options(&self.device, &view, sampler),
        })
    }

    fn free(&mut self, id: egui::TextureId) {
        self.renderer.write().free_texture(&id);
    }

    fn read(&self, frame: &lightcraft_engine::media::ScreenFrame) -> Option<egui::ColorImage> {
        match lightcraft_engine::gpu::read_texture(&self.device, &self.queue, &frame.texture, frame.width, frame.height) {
            Ok(img) => Some(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], img.data.as_flattened())),
            Err(e) => {
                log::warn!("gpu: a view can't be read back for the screenshot: {e}");
                None
            }
        }
    }
}

/// Offer the window's device for the first photo GPU request, so the loupe can draw renders that
/// stay on it through [`WindowTextures`].
fn offer_window_device(rs: &eframe::egui_wgpu::RenderState, ctx: &egui::Context) -> WindowTextures {
    let ctx = ctx.clone();
    lightcraft_engine::gpu::offer_window_device(rs.device.clone(), rs.queue.clone(), rs.adapter.get_info(), move || ctx.request_repaint());
    WindowTextures { device: rs.device.clone(), queue: rs.queue.clone(), renderer: rs.renderer.clone() }
}

impl App {
    /// The app settings (`ui.json`) as the app quits: with what the session changed since the last logic pass, and the
    /// window's last size.
    fn save_settings_at_exit(&mut self) {
        self.0.sync_settings_at_exit();
        // (a size the window was just given is remembered too)
        self.0.ui.window = self.1.window_at_exit(self.0.ui.window);
        if let Err(e) = self.1.save(&mut self.0) {
            log::error!("{e}");
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The transparency-capable DirectComposition window is a presentation workaround;
        // translucent UI layers (disabled panels, modal dimming) must not reveal the desktop.
        egui::Color32::from_rgb(12, 12, 12).to_normalized_gamma_f32()
    }
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        remember_incomplete_image(MEMORY_SESSION.load(std::sync::atomic::Ordering::Relaxed), false);
        self.0.drain_ui_completions(ctx);
        #[cfg(target_os = "macos")]
        {
            let menu = self.4.as_mut().map(|menu| menu.update(&mut self.0, ctx)).unwrap_or_default();
            let menu_quit = menu.quit;
            let finder_quit = self.2.as_mut().is_some_and(|window| window.finder.update(&mut self.0, ctx, menu_quit));
            if (menu_quit || finder_quit) && self.0.may_close_after_saving_edits(ctx) {
                // AppKit may already be terminating. Save through the normal exit path
                // before ending the process instead of closing the viewport (#444).
                eframe::App::on_exit(self, None);
                std::process::exit(0);
            }
            // menu bar clicks and shortcuts never reach egui's input: they are the user working too
            if menu.chosen
                && let Some(startup) = self.2.as_ref().and_then(|window| window.startup.as_ref())
                && !startup.finished()
                && let Some(how) = startup_end(self.0.renderer.first_view_waiting(), true)
            {
                startup.finish(how);
            }
        }
        note_for_restart(self);
        self.0.logic(ctx);
        if let Some(startup) = self.2.as_ref().and_then(|window| window.startup.as_ref()) {
            note_startup_tick(startup, &self.0);
        }
        // AppKit lays the traffic lights out for its own 28 pt title bar and resets that on resize,
        // full screen and appearance changes: keep them centred on our taller top bar, at the
        // height it was drawn at last frame (egui points; AppKit's are `zoom_factor` times as many).
        // No bar drawn (the full-screen photo preview): AppKit's own layout, so the strip where a
        // drag moves the window stays 28 pt tall.
        #[cfg(target_os = "macos")]
        if self.0.integrated_titlebar {
            let bar = self.0.widgets.iter().find(|(id, _)| id == lightcraft_ui_egui::panels::topbar::TITLEBAR_REGION);
            traffic_lights::centre_on_bar(bar.map(|(_, bar)| bar.height() * ctx.zoom_factor()));
        }
        self.1.tick(&mut self.0, ctx);
    }
    /// Forwards the host's raw-input pass to the app's hook before egui processes it, keeping
    /// modal/prompt input barriers and queued synthetic or dropped input ahead of the panels.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.drain_ui_completions(ctx);
        match self.2.as_ref().and_then(|window| window.startup.as_ref()) {
            Some(startup) => note_startup_input(startup, &mut self.0, ctx, raw),
            None => self.0.raw_input_hook(ctx, raw),
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.0.perf.host_frame_ms = frame.info().cpu_usage.map(|s| f64::from(s) * 1000.0);
        // the GPU renderer adopted the window's device: its renders can be drawn as they are
        if lightcraft_engine::gpu::on_window_device()
            && let Some(t) = self.2.as_mut().and_then(|window| window.textures.take())
        {
            self.0.renderer.set_screen_textures(Box::new(t));
        }
        self.0.ui(ui);
        if let Some(startup) = self.2.as_ref().and_then(|window| window.startup.as_ref()) {
            note_startup_frame(startup, &self.0);
        }
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // a quit while still starting is an end LightCraft controls, not a start that died
        if let Some(startup) = self.2.as_ref().and_then(|window| window.startup.as_ref()) {
            startup.finish("LightCraft was quit before startup finished");
        }
        if let Some(window) = &self.2 {
            self.0.drain_ui_completions(&window.ctx);
        }
        self.0.finish_background_file_work_at_exit();
        self.save_settings_at_exit();
        if let Err(e) = self.0.session.close_library() {
            log::error!("saving the library failed: {e}");
        }
        // a default library whose catalog only the save above put on disk is remembered now
        if self.1.default_library.is_some()
            && let Err(e) = self.1.save(&mut self.0)
        {
            log::error!("{e}");
        }
        // last, with everything saved: no render may be inside the GPU driver when the process ends
        stop_background_work_at_exit(&mut self.0, EXIT_WAIT);
        // a render that finished during that wait may have come back incomplete: no frame follows
        remember_incomplete_image(MEMORY_SESSION.load(std::sync::atomic::Ordering::Relaxed), true);
        // macOS only: the process ends below without running destructors, and only the lock's
        // `Drop` removes `catalog.lock.owner` (the OS frees the lock, not the note), so let go of
        // the library's lock here, saved or not (we leave either way). Elsewhere eframe drops the
        // app after this and the session's last writes (face data) still go out under the lock.
        #[cfg(target_os = "macos")]
        self.0.session.release_library_lock();
        // macOS only: the process ends below without dropping the app, so a ready update's helper
        // starts here. Elsewhere dropping the app starts it.
        #[cfg(target_os = "macos")]
        self.0.start_pending_update();
        // Everything is saved and background work has stopped: a controlled quit is a clean exit.
        // (On macOS this must come before the `exit(0)` below, which never returns.)
        self.3.finish();
        // macOS (#1331): end the process here, before eframe tears the window down, as Quit from
        // the menu bar already does (PR #444). AccessKit's macOS adapter subclasses the window's
        // content view and restores its class on teardown; AppKit's Touch Bar support observes
        // that view (KVO), so in the next display cycle `-[_NSTouchBarFinderObservation
        // invalidate]` throws "not registered" and closing the window ends in a crash report.
        // Nothing after this is needed: settings and library are saved, background work has
        // stopped and the log file is unbuffered. `on_exit` only runs once the app exists, so a
        // renderer that fails to start still relaunches on the next one (`window_gpu`).
        #[cfg(target_os = "macos")]
        std::process::exit(0);
    }
}

/// The app's raw-input hook, during startup: startup has finished once the user pressed, typed or
/// scrolled (whatever happens after that is not startup; the pointer only moving over the window is
/// not input). Looked at before the hook, which takes some input out for the app's own shortcuts
/// (Shift+Tab, the mouse's back and forward buttons) or holds it back behind a prompt, and after
/// it, which adds the control channel's.
fn note_startup_input(startup: &startup_stages::Journal, app: &mut LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    let host = !startup.finished() && raw.events.iter().any(is_user_input);
    app.raw_input_hook(ctx, raw);
    if startup.finished() {
        return;
    }
    let worked = host || raw.events.iter().any(is_user_input);
    if let Some(how) = startup_end(app.renderer.first_view_waiting(), worked) {
        startup.finish(how);
    }
}

/// After a frame was drawn. Startup restores the last view once the photo view has been drawn
/// with part of it on screen (`Renderer::note_view_drawn`: before that, asking for nothing is not
/// needing nothing), and has finished once that view's own pictures are in (background work such
/// as thumbnails replacing camera previews or neighbours' prefetch doesn't count: see
/// `Renderer::first_view_waiting`); input ends it earlier (`note_startup_input`).
fn note_startup_frame(startup: &startup_stages::Journal, app: &LightcraftApp) {
    if startup.finished() {
        return;
    }
    let waiting = app.renderer.first_view_waiting();
    match startup_end(waiting, false) {
        Some(how) => startup.finish(how),
        // a frame with no view (the first one waits for its fonts) is quiet: every start has one
        None if waiting.is_none() => startup.reach_quietly(startup_stages::Stage::DrawingView),
        None => startup.reach(startup_stages::Stage::RestoringView),
    }
}

/// After the app's logic ran, with or without a frame: a hidden or minimized window gets no ui
/// pass, but its renders still arrive here, so startup ends once the view drawn earlier has its
/// pictures.
fn note_startup_tick(startup: &startup_stages::Journal, app: &LightcraftApp) {
    if startup.finished() {
        return;
    }
    if let Some(how) = startup_end(app.renderer.first_view_waiting(), false) {
        startup.finish(how);
    }
}

/// How startup ended, given how many of the view's own renders are still to come (`None`: the
/// photo view has not been drawn yet, so it has not said) and whether the user did something
/// this frame; `None`: still starting.
fn startup_end(view_waiting: Option<usize>, worked: bool) -> Option<&'static str> {
    match view_waiting {
        Some(0) => Some("finished"),
        _ if worked => Some("finished (the user started working while the view was still loading)"),
        _ => None,
    }
}

/// Input from the user: a key, text, a click or touch, scrolling or zooming, the clipboard, a
/// screen reader's action. The pointer only moving over the window, focus and theme changes and
/// the window's own events are not.
fn is_user_input(event: &egui::Event) -> bool {
    use egui::Event as E;
    match event {
        E::Key { pressed, .. } | E::PointerButton { pressed, .. } => *pressed,
        E::Text(_)
        | E::Copy
        | E::Cut
        | E::Paste(_)
        | E::PasteImage(_)
        | E::MiddleClickPaste { .. }
        | E::MouseWheel { .. }
        | E::Zoom(_)
        | E::Rotate(_)
        | E::Touch { .. }
        | E::Ime(egui::ImeEvent::Commit(_))
        | E::AccessKitActionRequest(_) => true,
        _ => false,
    }
}

/// How long quitting waits for renders that are running (issue #620). A GPU render takes well under
/// a second; anything slower gives way to quitting.
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn stop_background_work_at_exit(app: &mut LightcraftApp, render_wait: std::time::Duration) {
    if !app.shutdown(render_wait) {
        log::warn!("quit: background work was still running past the exit wait ({render_wait:?}; longer for a GPU device start-up)");
    }
}

/// Import files passed on the command line once the library is open. Preserve an explicit Detail
/// startup view; Grid and Last open the remembered grid (#6404).
fn start_launch_files(app: &mut LightcraftApp, files: Vec<String>) {
    if files.is_empty() {
        return;
    }
    if let Err(e) = lightcraft_ui_egui::import::start_paths(app, files) {
        log::warn!("import at launch: {e}");
    }
    if app.ui.settings.startup_view != lightcraft_ui_egui::state::StartupView::Detail {
        app.ui.view = app.ui.grid();
    }
}

/// The nightly Windows taskbar/Start identity, before any window or COM service exists.
fn initialize_nightly_process_identity() -> Result<(), process_identity::IdentityError> {
    process_identity::initialize(
        build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1,
        lightcraft_ui_egui::channel::id_for(lightcraft_ui_egui::channel::LaunchIdentity::NightlyV1),
    )
}

/// Whether a refusal may also open a native message box. Standard error always carries the reason;
/// this only adds a box where one renders without the app's event loop. Never on macOS: rfd's alert
/// there needs the AppKit run loop this start has not reached, so a refused nightly launch hung in
/// an invisible modal instead of exiting (GridCraft Mac smoke, 2026-11-26).
fn refusal_dialog(flavor: build_flavor::BuildFlavor, desktop_session: bool, macos: bool) -> bool {
    build_flavor::needs_native_error(flavor, desktop_session) && !macos
}

/// A launcher script has no terminal: say why it refused, in a native dialog on a Windows or
/// X11/Wayland desktop session. macOS gets the console line only (`refusal_dialog`).
fn report_launch_profile_error(error: &str) {
    eprintln!("LightCraft launch profile: {error}");
    let desktop_session = cfg!(windows)
        || cfg!(target_os = "macos")
        || (cfg!(target_os = "linux") && ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty())));
    if refusal_dialog(build_flavor::COMPILED, desktop_session, cfg!(target_os = "macos")) {
        if let Err(error) = initialize_nightly_process_identity() {
            eprintln!("LightCraft launch profile: {error}");
            return;
        }
        let _ = rfd::MessageDialog::new()
            .set_title(lightcraft_ui_egui::channel::name_for(lightcraft_ui_egui::channel::LaunchIdentity::NightlyV1))
            .set_description(error)
            .set_level(rfd::MessageLevel::Error)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

/// Convert a prepared launch's arguments for [`app_command`], keeping the Launcher's `--`
/// separator ahead of forwarded file arguments so names like `--library` or `--memory` stay paths.
fn launch_app_args(launch: &launch_profile::Launch) -> Vec<String> {
    launch.passthrough_args_with_launcher_separator().into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

/// Select the immutable launch profile and its data root before any startup service or side effect.
/// Returns the arguments the app itself parses (`None`: a version or help query answered; we are done).
fn prepare_launch(argv: Vec<std::ffi::OsString>) -> Option<Vec<String>> {
    let nightly_build = build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1;
    // The trusted Launcher protocol is decided before logger/crash/update/prefs access, so a
    // headless query never creates a folder, a log file, a window or a dialog.
    // The AppImage's AppRun and the FHS launchers hand `--help` / `-h` through without a profile, so
    // the help query is answered here: no profile, log file or dialog is created.
    if build_flavor::help_query(&argv) {
        print!("{HELP}");
        return None;
    }
    // A bare nightly version query needs no profile directory or home environment.
    if nightly_build && matches!(argv.as_slice(), [arg] if arg == "--version" || arg == "-V") {
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), "LightCraft {}", build_flavor::version(build_flavor::COMPILED, env!("LIGHTCRAFT_BUILT_VERSION")));
        return None;
    }
    let early = launch_profile::prepare(build_flavor::COMPILED, argv).unwrap_or_else(|error| {
        report_launch_profile_error(&error.to_string());
        std::process::exit(2)
    });
    if early.is_version_query() {
        use std::io::Write as _;
        if nightly_build {
            let _ = writeln!(std::io::stdout(), "LightCraft {}", build_flavor::version(build_flavor::COMPILED, env!("LIGHTCRAFT_BUILT_VERSION")));
        } else {
            let _ = writeln!(std::io::stdout(), "lightcraft {}", env!("CARGO_PKG_VERSION"));
        }
        return None;
    }
    if let Err(error) = initialize_nightly_process_identity() {
        report_launch_profile_error(&error.to_string());
        std::process::exit(2);
    }
    let nightly = early.profile.is_nightly();
    let identity = if nightly { lightcraft_ui_egui::channel::LaunchIdentity::NightlyV1 } else { lightcraft_ui_egui::channel::LaunchIdentity::Stable };
    let finish = lightcraft_ui_egui::channel::select_identity(identity)
        // The feed version and commit are what About and System Info report for this build.
        .and_then(|()| {
            // The source commit is Nightly's (Stable's packagers export a SHA too, and About must not
            // call a release a nightly build).
            lightcraft_ui_egui::channel::select_version(
                env!("LIGHTCRAFT_BUILT_VERSION").to_owned(),
                nightly.then(|| env!("LIGHTCRAFT_BUILD_COMMIT").to_owned()),
            )
        });
    // The settings folder, models, logs and the default library must all answer from the profile.
    let finish = finish.and_then(|()| match launch_profile::current().root() {
        Some(root) => lightcraft_engine::config::set_profile_root(root.to_path_buf()),
        None => Ok(()),
    });
    if let Err(error) = finish {
        report_launch_profile_error(&error);
        std::process::exit(2);
    }
    Some(launch_app_args(&early))
}

/// What the app's own arguments ask for, once the launch profile's tokens are gone.
#[derive(Debug, Default, PartialEq)]
struct AppOptions {
    files: Vec<String>,
    /// The raw `--control` value; Stable only (Nightly consumes and ignores it).
    control: Option<String>,
    library: Option<std::path::PathBuf>,
    seed_demo: bool,
    in_memory: bool,
    skip_update_check: bool,
}

/// The app's own arguments: start with these options, or answer one of the two queries.
#[derive(Debug, PartialEq)]
enum AppCommand {
    Start(AppOptions),
    Version,
    Help,
}

/// Parse the app's own arguments. Pure (no printing, no exit, no environment) so the loop — and the
/// launch profile's `--` hand-off — is testable. Launcher-forwarded Nightly arguments arrive as
/// `-- files…`, so the first `--` ends the options and every later word is a file, even one spelled
/// like an option.
fn app_command(args: &[String], nightly: bool) -> Result<AppCommand, String> {
    let mut options = AppOptions { seed_demo: true, ..AppOptions::default() };
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--control" => {
                let value = args.next().cloned().unwrap_or_default();
                if !nightly {
                    options.control = Some(value);
                }
            }
            "--library" => options.library = args.next().map(std::path::PathBuf::from),
            "--no-demo" => options.seed_demo = false,
            "--memory" | "--demo" => options.in_memory = true,
            "--no-update-check" => options.skip_update_check = true,
            "--" => {
                options.files.extend(args.by_ref().cloned());
                break;
            }
            "--version" => return Ok(AppCommand::Version),
            "-h" | "--help" => return Ok(AppCommand::Help),
            option if option.starts_with("--") => return Err(format!("unknown option `{option}`")),
            _ => options.files.push(argument.clone()),
        }
    }
    Ok(AppCommand::Start(options))
}

fn main() -> eframe::Result {
    let started_at = std::time::Instant::now();
    #[cfg(target_os = "macos")]
    let retry_paths = window_gpu::read_finder_retry_paths();
    let argv = std::env::args_os().skip(1).collect();
    let Some(args) = prepare_launch(argv) else { return Ok(()) };
    // Windows: the update helper is a copy of this program started with `--finish-update`.
    #[cfg(windows)]
    if !launch_profile::current().is_nightly()
        && let Some(result) = craft_update::self_update::finish(&lightcraft_ui_egui::UPDATE_APP, &std::env::args_os().skip(1).collect::<Vec<_>>())
    {
        std::process::exit(i32::from(result.is_err()));
    }
    // First, so every start-up record is kept for the log file (`logging`).
    let logger = logging::install();
    alloc_release::install();
    let nightly = launch_profile::current().is_nightly();
    // Nightly has no control server: an inherited port variable or flag must not open a socket the
    // Launcher did not agree to (the options are still accepted and ignored, so the CLI help stays true).
    let mut control_port = if nightly {
        None
    } else {
        control_port_from("LIGHTCRAFT_CONTROL_PORT", std::env::var("LIGHTCRAFT_CONTROL_PORT").ok().filter(|v| !v.is_empty()))
    };
    // The selected profile's arguments (Stable's are the same ones the process was started with).
    let (files, control, library_dir, seed_demo, in_memory, skip_update_check) = match app_command(&args, nightly) {
        Ok(AppCommand::Start(options)) => {
            (options.files, options.control, options.library, options.seed_demo, options.in_memory, options.skip_update_check)
        }
        Ok(AppCommand::Version) => {
            println!("lightcraft {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(AppCommand::Help) => {
            print!("{HELP}");
            return Ok(());
        }
        Err(problem) => {
            eprintln!("lightcraft: {problem}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    // Nightly has no control server: the option and its port are still consumed, and ignored.
    if !nightly && let Some(value) = control {
        control_port = control_port_from("--control", Some(value));
    }
    // Like the log file, after the arguments: `--version`, `--help` and a usage error create no
    // portable `LightCraftData` folder for the crash log (a panic until here still reaches
    // standard error).
    install_panic_hooks(logger, in_memory);
    MEMORY_SESSION.store(in_memory, std::sync::atomic::Ordering::Relaxed);
    // The log file: opened after the arguments, so `--version`, `--help` and a usage error leave
    // no file behind. Records logged until now are written to it first.
    let mut log_file = None;
    if let Some(logger) = logger {
        // a --memory session writes nothing (issue #164), a log file included
        match log_dir().filter(|_| !in_memory) {
            Some(dir) => match logger.attach_dir(&dir) {
                Ok(path) => {
                    log::info!("LightCraft {}, log file {}", env!("CARGO_PKG_VERSION"), path.display());
                    log_file = Some(path);
                }
                // The file sink has given up by now, so this goes to standard error only.
                Err(e) => log::warn!("no log file: {e}"),
            },
            None => logger.no_file(),
        }
    }
    // How far this start gets (issue #260), and what an earlier one that never finished got to.
    // Like the window marker, nothing is written by a --memory session or with LIGHTCRAFT_NO_PREFS.
    let startup = std::sync::Arc::new(startup_stages::Journal::begin(
        lightcraft_engine::config::config_dir().filter(|_| !in_memory && std::env::var_os("LIGHTCRAFT_NO_PREFS").is_none()),
        env!("CARGO_PKG_VERSION"),
        Box::new(move || started_at.elapsed()),
    ));
    startup.watch();
    startup.reach(startup_stages::Stage::Settings);
    let startup_app = startup.clone();
    // before the menu bar exists, after the arguments: AppKit reads these defaults when it builds
    // its menus, and `--version` / `--help` / a --memory session (issue #164) write nothing; a
    // --memory session only reads the domains above the app's own. The keys a launch argument or
    // an installed profile keeps on are told to the user once the window is up, in their language.
    #[cfg(target_os = "macos")]
    let appkit_rows_on = if in_memory { appkit_defaults::held_on_outside() } else { appkit_defaults::install() };
    // what the arguments name, resolved now: an empty or relative argument never becomes a drive
    // root, and a whole drive or home folder is not walked (issue #374)
    let LaunchArgs { files, library: launch_library, notices: launch_notices } = launch_imports(&files);
    // a library double-clicked (its catalog.snap or folder) is the one that opens, not the last one
    // used; --library and LIGHTCRAFT_LIBRARY still win
    let env_library: Option<std::path::PathBuf> = std::env::var_os("LIGHTCRAFT_LIBRARY").filter(|p| !p.is_empty()).map(Into::into);
    let (library_dir, opened_by_argument) = launch_library_choice(library_dir, env_library.as_ref(), launch_library);
    // the library a GPU-loss restart opens again (the environment's passes on by itself)
    let restart_library = library_dir.clone();
    if let Ok(mut l) = RESTART_LIBRARY.lock() {
        *l = restart_library.clone();
    }
    // "Auto" follows the system's preferred languages, as the web build follows the browser's:
    // installed before the settings load, since a library without saved settings starts in it.
    if let Some(language) = lightcraft_ui_egui::i18n::locale_from_tags(&sys_locale::get_locales().collect::<Vec<_>>()) {
        lightcraft_ui_egui::i18n::set_default_language(language);
    }
    let (prefs, prefs_warning, keep_prefs_file, migration) = load_prefs(in_memory);
    // the saved language from the start, so a failed start is reported in it too
    if let Some(ui) = &prefs {
        lightcraft_ui_egui::i18n::set_language(ui.language);
    }
    #[cfg(target_os = "macos")]
    let (mut retry_paths, launch_notices) = {
        let mut launch_notices = launch_notices;
        let paths = retry_paths.unwrap_or_else(|e| {
            log::error!("window: could not receive Finder opens from the previous launch: {e}");
            launch_notices.push(notices::Notice::new(
                notices::NOT_IMPORTED,
                lightcraft_ui_egui::i18n::tr("LightCraft could not recover the files opened in Finder. Try opening them again."),
            ));
            Vec::new()
        });
        (paths, launch_notices)
    };
    // --library, else LIGHTCRAFT_LIBRARY, else the list of recent libraries if Settings say Ask
    // me, else the library last opened from Settings, else the default location (looked for only
    // then: it can look in a folder on a share that doesn't answer)
    let launch = lightcraft_ui_egui::panels::library_problem::launch_plan(
        in_memory,
        library_dir,
        env_library,
        prefs.as_ref().map(|u| &u.settings),
        lightcraft_engine::library::default_dir,
    );
    // GPU compute: off if the preference says so, or if the last launch died creating the device
    // (issue #136) — before anything can create it
    let gpu_crash = gpu_crash_check(in_memory);
    // read even when the first is there: stopping mid-render can leave both, and one kept for later
    // would turn the GPU off again after the user turned it back on
    let gpu_lost = gpu_lost_check_at(gpu_lost_marker_path().as_deref(), in_memory);
    // started again after the window's GPU device was lost (read once into process state before
    // anything can spawn; spawned children strip these one-shot markers via `window_gpu::strip_relaunch_env`)
    let relaunch_env = window_gpu::init_relaunch_env();
    let restart_notice = gpu_lost_restart_check();
    let gpu_crash = gpu_crash.or(gpu_lost);
    // an older AMD card on macOS: the preference governs from here on, and its first start has the GPU off (#5813, #5951)
    lightcraft_engine::gpu::allow_older_amd(true);
    let gpu_preference = prefs.as_ref().is_none_or(|u| u.settings.gpu);
    let older_amd = older_amd_start(
        lightcraft_engine::gpu::env_off_reason().is_some(),
        lightcraft_engine::gpu::env_forced_on(),
        prefs.as_ref().is_some_and(|u| u.settings.older_amd_checked),
        gpu_preference,
        lightcraft_engine::gpu::backend::older_amd_card,
    );
    let crash_notice_shown = gpu_crash.is_some();
    let gpu_on = gpu_preference && gpu_crash.is_none() && older_amd.is_none();
    // `cpu_only` for a renderer retry: the GPU is off for a crash or loss marker removed above, or
    // because the relaunch that started this process set `LIGHTCRAFT_GPU=0` (children no longer
    // inherit it, so the retry has to set it again)
    let gpu_off_unsaved = gpu_crash.is_some() || older_amd.is_some() || relaunch_env.relaunch_set_gpu_off;
    lightcraft_engine::gpu::set_enabled(gpu_on);
    // the window's renderer: probed (Windows) and with a fallback chain, so a driver that can't
    // build egui's pipeline never kills the start-up
    let compose_window =
        prefs.as_ref().map_or_else(|| lightcraft_ui_egui::state::AppSettings::default().compose_window, |ui| ui.settings.compose_window)
            && std::env::var_os("WGPU_BACKEND").is_none();
    // before the start marker is armed: the X server is tried here, and an interruption must not
    // leave a marker that blames a renderer at the next start
    #[cfg(all(unix, not(target_os = "macos")))]
    let display = window_backend::choose();
    startup.reach(startup_stages::Stage::WindowRenderer);
    let win_files = std::sync::Arc::new(window_files(in_memory));
    let window_gpu::Chosen { renderer, wgpu_options, which: window_renderer, notice: window_notice } = window_gpu::choose(&win_files, compose_window);
    win_files.arm(window_renderer);
    let win_files_app = win_files.clone();
    // the window came up: a failure after this is LightCraft stopping, not a start that failed
    let came_up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let came_up_app = came_up.clone();
    // Nightly session health: after the profile is validated and before the window loop, so an
    // interruption is recorded from the first frame. Stable and a --memory session write nothing.
    let (nightly_session, session_broken) = match nightly_session::Session::begin_with_health(
        launch_profile::current().root().filter(|_| !in_memory),
        env!("LIGHTCRAFT_BUILT_VERSION"),
        Some(env!("LIGHTCRAFT_BUILD_COMMIT")),
    ) {
        Ok(state) => state,
        Err(error) => {
            log::warn!("Nightly session health is unavailable: {error}");
            (None, true)
        }
    };
    let previous_nightly_unclean = nightly_session.as_ref().is_some_and(nightly_session::Session::previous_unclean);
    let notice_shown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session_state: nightly_session::Shared = std::sync::Arc::new(std::sync::Mutex::new(nightly_session));
    let session_state_in_callback = session_state.clone();
    let notice_shown_in_callback = notice_shown.clone();
    // how the window was when the app was last used (checked: the settings file is a file)
    let opens_as = prefs.as_ref().and_then(|ui| ui.window).and_then(lightcraft_ui_egui::window_place::WindowPlace::checked);
    let options = eframe::NativeOptions {
        renderer,
        viewport: as_remembered(egui::ViewportBuilder::default().with_title(lightcraft_ui_egui::channel::name()), opens_as, MAXIMIZE_LATER)
            .with_min_inner_size(lightcraft_ui_egui::window_place::MIN_SIZE)
            .with_drag_and_drop(true)
            .with_transparent(window_gpu::composes_window(compose_window, window_renderer))
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_icon(app_icon())
            // Wayland matches the window to packaging/linux/ai.storyteller.lightcraft.desktop by this id
            .with_app_id(app_id()),
        wgpu_options,
        #[cfg(target_os = "macos")]
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            // AppKit's default Quit menu action must go through the viewport close checks.
            builder.with_close_requested_on_terminate(true);
        })),
        ..Default::default()
    };
    // the app's copy: `log_file` is still named in the message of a start that fails
    let app_log_file = log_file.clone();
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut options = options;
    // winit has no file drag-and-drop on Wayland (only on X11), so dropping files from the file
    // manager showed a "no" cursor. Run through XWayland when it's there; LIGHTCRAFT_WAYLAND=1
    // keeps the native Wayland backend.
    // An X server that can't be reached falls back to Wayland (`window_backend`).
    // eframe calls the window hook from inside the running event loop, just before it builds the
    // window: set, the loop ran, so an OS error from it is not a failed connection to the display
    #[cfg(all(unix, not(target_os = "macos")))]
    let event_loop_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let ran = event_loop_ran.clone();
        options.window_builder = Some(Box::new(move |b| {
            ran.store(true, std::sync::atomic::Ordering::Relaxed);
            b
        }));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if display == window_backend::WindowBackend::ForceX11 {
        options.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::x11::EventLoopBuilderExtX11;
            b.with_x11();
        }));
    }
    #[cfg(target_os = "macos")]
    let (mut finder, _finder_events) = finder::install();
    #[cfg(target_os = "macos")]
    let finder_intake = finder.intake.clone();
    let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Keep the batch available for another retry until eframe calls the app creator.
        #[cfg(target_os = "macos")]
        let retry_paths = &mut retry_paths;
        eframe::run_native(
            lightcraft_ui_egui::channel::name(),
            options,
            Box::new(move |cc| {
                // Outside Windows, eframe creates the device without our probe. Cover the first
                // frame and windows the compute renderer never adopts (#2826).
                if let Some(rs) = &cc.wgpu_render_state {
                    window_gpu::install_error_handler(&rs.device);
                }
                // the window's renderer is up (eframe calls this after creating it)
                win_files_app.started(window_renderer);
                came_up_app.store(true, std::sync::atomic::Ordering::Relaxed);
                // Register the window device before opening the session or starting any workers.
                // LIGHTCRAFT_GPU_WINDOW=0 keeps photo compute on a device of its own.
                let window_device = std::env::var_os("LIGHTCRAFT_GPU_WINDOW").is_none_or(|v| v != "0");
                let window_textures = cc
                    .wgpu_render_state
                    .as_ref()
                    .filter(|_| window_device && lightcraft_engine::gpu::enabled())
                    .map(|rs| offer_window_device(rs, &cc.egui_ctx));
                #[cfg(target_os = "macos")]
                let (files, launch_notices) = finder.launch(&cc.egui_ctx, files, launch_notices, std::mem::take(retry_paths));
                startup_app.reach(startup_stages::Stage::OpeningLibrary);
                let (mut session, mut problem) = open_session(in_memory, &launch, seed_demo && files.is_empty());
                startup_app.reach(startup_stages::Stage::SettingUpWindow);
                // AI masks: the SAM 3 checkpoint (facebook/sam3) in <config>/models/sam3, or LIGHTCRAFT_SAM3_DIR
                // (never required: without it, AI masks offer to download it; see docs/ai-masks.md)
                // and the user's own download locations, one base URL per line (LIGHTCRAFT_SAM3_MIRRORS too)
                session = session.with_default_sam3_model();
                // HDR display: SDR unless the surface, platform and display all allow HDR
                hdr_display::report(cc.wgpu_render_state.as_ref().map(|r| r.target_format));
                let mut app = LightcraftApp::new(session, services(cc, app_log_file.as_deref()));
                #[cfg(target_os = "macos")]
                {
                    // The SDK needs the same menu choice at install time as the desktop host uses below.
                    app.native_menu = std::env::var_os("LIGHTCRAFT_NO_NATIVE_MENU").is_none();
                }
                #[cfg(all(unix, not(target_os = "macos")))]
                {
                    app.window_backend = display.backend();
                }
                app.try_install_framework(&cc.egui_ctx)?;
                if let Some(ui) = prefs {
                    app.ui = ui;
                }
                // Nightly uses the Launcher for updates. On Stable the flag overrides the loaded preference for this run.
                app.set_startup_update_check(!nightly && !skip_update_check && app.ui.settings.check_for_updates_at_start);
                // the recent libraries to choose from (issue #1290), checked on a worker once shown
                if launch == Launch::Ask {
                    problem = Some(LibraryProblem::choose_later(&app.ui.settings));
                }
                app.alt_asks_for_library = matches!(launch, Launch::Open { alt_asks: true, .. });
                lightcraft_ui_egui::i18n::set_language(app.ui.language);
                app.integrated_titlebar = cfg!(target_os = "macos");
                app.notices.extend(prefs_warning.map(|text| Notice::new(notices::SETTINGS_FILE_PROBLEM, text)));
                app.notices.extend(launch_notices);
                app.notices.extend(window_notice.map(|text| Notice::new(notices::GRAPHICS_PROBLEM, text)));
                app.notices.extend(restart_notice.map(|text| Notice::new(notices::GRAPHICS_PROBLEM, text)));
                #[cfg(all(unix, not(target_os = "macos")))]
                app.notices.extend(display.notice());
                #[cfg(target_os = "macos")]
                app.notices.extend(appkit_defaults::still_on_notice(&appkit_rows_on).map(|text| Notice::new(notices::SYSTEM_MENU_ROW_SHOWN, text)));
                app.gpu_notice = true;
                app.disk_space_notice = true;
                if session_broken {
                    app.notices.push(Notice::new(
                        notices::CRASH_REPORTING_UNAVAILABLE,
                        "LightCraft Nightly could not record this session's exit, so an unexpected close will not be reported next time.",
                    ));
                }
                if previous_nightly_unclean {
                    app.notices.push(Notice::new(
                        notices::CLOSED_UNEXPECTEDLY,
                        "LightCraft Nightly closed unexpectedly last time. The library kept its recovery records, so reopen it to see what was saved.",
                    ));
                    notice_shown_in_callback.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                // an empty library opens where Import is offered (a grid, with the sidebar); before
                // the snapshot below, so this alone isn't written to the settings file
                if problem.is_none() && files.is_empty() {
                    lightcraft_ui_egui::panels::empty_library::open_on_empty_library(&mut app);
                }
                // what's on disk now: only changes are written
                let mut writer = PrefsWriter {
                    migration,
                    path: if in_memory { None } else { prefs_path() },
                    written: lightcraft_ui_egui::docking::encode_prefs(&app.ui).unwrap_or_default(),
                    library: app.ui.settings.library_path.clone(),
                    keep_file: keep_prefs_file,
                    start: Some(
                        lightcraft_ui_egui::window_place::StartPlace::new(MAXIMIZE_LATER && opens_as.is_some_and(|w| w.zoomed))
                            .remembered(opens_as.map(|w| w.size)),
                    ),
                    ..Default::default()
                };
                writer.finish_migration(&mut app, problem.as_ref().is_some_and(LibraryProblem::saves_nothing));
                // a library opened from its catalog file is the one in use from now on, as Open Library makes it
                // (after the snapshot above, so the writer saves it)
                if opened_by_argument
                    && problem.is_none()
                    && let Some(dir) = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.to_string_lossy().into_owned())
                {
                    let settings = &mut app.ui.settings;
                    if settings.library_path != dir && !settings.library_path.is_empty() {
                        let previous = settings.library_path.clone();
                        lightcraft_ui_egui::panels::settings::remember_library(&mut settings.recent_libraries, &previous);
                    }
                    lightcraft_ui_egui::panels::settings::remember_library(&mut settings.recent_libraries, &dir);
                    settings.library_path = dir;
                }
                // so is one opened from the default location, which follows the desktop's Pictures
                // folder and can name another one next time (issue #6044): now, or when the
                // writer saves the settings once its catalog is on disk. Not on Nightly, whose
                // library is the one in its profile, wherever the profile is, and not in portable
                // mode, whose settings go to other computers, each with a Pictures folder of its own
                use lightcraft_engine::config::{profile_root, settings_are_portable};
                if problem.is_none() && profile_root().is_none() && !settings_are_portable() {
                    writer.default_library = app.session.library.as_ref().map(|l| (launch.clone(), l.dir.clone()));
                    writer.remember_default(&mut app);
                }
                // after the snapshot above, so the writer saves the switched-off preference
                if let Some(notice) = gpu_crash {
                    app.ui.settings.gpu = false;
                    app.notices.push(Notice::new(notices::GRAPHICS_PROBLEM, notice));
                }
                // (a crash or loss notice shown above is the only one)
                if let Some(start) = older_amd {
                    app.ui.settings.gpu = false;
                    app.ui.settings.older_amd_checked = true;
                    if !crash_notice_shown {
                        app.notices.extend(start.notice.map(|text| Notice::new(notices::GRAPHICS_PROBLEM, text)));
                    }
                }
                if let Some(port) = control_port {
                    let rx = control_server::start(port, cc.egui_ctx.clone());
                    app = app.with_control(rx);
                }
                // (an in-memory session writes nothing to the settings folder, the agent files included)
                if !nightly && !in_memory {
                    app = app.with_agents(agents(control_port, &cc.egui_ctx));
                }
                if let Some(mut p) = problem {
                    // imported once the user has chosen where (into the library, or the temporary session)
                    LAUNCH_FILES_HELD.store(!files.is_empty(), std::sync::atomic::Ordering::Relaxed);
                    p.pending_import = files;
                    app.library_problem = Some(p);
                } else if !files.is_empty() {
                    // listed and read on the import worker once the window shows (issue #374: never
                    // here, before the first frame, where a large folder kept the window from
                    // appearing)
                    lightcraft_engine::gpu::warm_up();
                    start_launch_files(&mut app, files);
                }
                // native menu bar generated from the command registry (macOS; elsewhere the menus are
                // drawn in the window's top bar). LIGHTCRAFT_NO_NATIVE_MENU=1 keeps the in-window menus.
                #[cfg(target_os = "macos")]
                let menu = app.native_menu.then(|| native_menu::NativeMenu::install(&mut app, &cc.egui_ctx));
                startup_app.reach(startup_stages::Stage::FirstFrame);
                Ok(Box::new(App(
                    app,
                    writer,
                    Some(HostWindow {
                        ctx: cc.egui_ctx.clone(),
                        textures: window_textures,
                        #[cfg(target_os = "macos")]
                        finder,
                        startup: Some(startup_app),
                    }),
                    NightlyExit { session: session_state_in_callback, notice_shown: notice_shown_in_callback },
                    #[cfg(target_os = "macos")]
                    menu,
                )))
            }),
        )
    }));
    // The window is gone. Every way on from here (an error box, a restart, the next renderer, a
    // quit) is reported by LightCraft itself; the marker is for a start that died or hung.
    startup.finish(match &started {
        Ok(Ok(())) => "startup ended: the window closed before startup finished",
        Ok(Err(_)) => "startup ended: the window could not start (the error is reported below)",
        Err(_) => "startup ended: the window stopped with an error (the panic above has the cause)",
    });
    if came_up.load(std::sync::atomic::Ordering::Relaxed) {
        // the window was up: a panic that escaped it now is LightCraft stopping, typically the
        // window's renderer after the graphics driver reset the GPU (issue #1337: egui-wgpu panics
        // on the lost device). Not a failed start: no other renderer is tried, and the message
        // says what happened. The panic names a lost device when the window's own device was
        // lost, which the compute pipeline may never have seen. When the compute pipeline runs on
        // the window's device and saw it lost, any panic counts (issue #5566: egui-wgpu's
        // "Failed to create staging buffer" names no loss).
        let mut window_lost = None;
        let stopped = match started {
            Ok(r) => r,
            Err(payload) => {
                window_lost = lost_device_panic(payload.as_ref(), lightcraft_engine::gpu::window_device_lost());
                Err(eframe::Error::AppCreation("its window stopped drawing (the renderer panicked)".into()))
            }
        };
        if let Err(e) = &stopped {
            let lost = gpu_lost_reason().or(window_lost.clone());
            // recorded first: the next start (the restart below, or the user's) renders on the CPU
            let mut recorded = false;
            if let Some(reason) = &lost
                && !in_memory
            {
                recorded = record_gpu_lost(gpu_lost_marker_path().as_deref(), reason);
            }
            // the window is gone but the library is saved: start again rather than stop
            // (the Nightly record is finished first, so the new process owns its own session
            // instead of joining this one's doomed record as a secondary)
            let finish = || nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
            // Not while launch files wait for the library chooser: the restart would drop them, and
            // choosing a library afterwards would import nothing. Without a marker on disk
            // (`LIGHTCRAFT_NO_PREFS`, a failed write) the restart is told to use the CPU itself.
            let files_held = LAUNCH_FILES_HELD.load(std::sync::atomic::Ordering::Relaxed);
            let too_soon = lost_again_too_soon(relaunch_env.after_gpu_lost, started_at.elapsed());
            if window_lost.is_some() && too_soon {
                log::warn!("window: the GPU was lost again right after a restart; not restarting");
            }
            // the library open now, else the launch's choice
            let library = RESTART_LIBRARY.lock().map_or_else(|_| restart_library.clone(), |l| l.clone());
            // nor over a Finder open or a quit request the window had not taken yet
            #[cfg(target_os = "macos")]
            let finder_waiting = {
                let (paths, quit) = finder::collect_retry_paths(&finder_intake, retry_paths);
                quit || !paths.is_empty()
            };
            #[cfg(not(target_os = "macos"))]
            let finder_waiting = false;
            if window_lost.is_some()
                && !in_memory
                && !files_held
                && !finder_waiting
                && !too_soon
                && restart_after_gpu_lost(library.as_deref(), !recorded, finish)
            {
                return Ok(());
            }
            // (not "app creation error: …": the app had been created)
            let what = match e {
                eframe::Error::AppCreation(m) => m.to_string(),
                e => e.to_string(),
            };
            stopped_while_running(&stopped_text(&what, lost.as_deref()), log_file.as_deref());
        }
        nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
        return stopped;
    }
    // a panic that still escaped the renderer's start (the probe and error handler should
    // prevent it): an error like any other failed start
    let started = started.unwrap_or_else(|_| Err(eframe::Error::AppCreation("the window's renderer panicked while starting".into())));
    if let Err(e) = &started {
        #[cfg(all(unix, not(target_os = "macos")))]
        window_backend::forget_start_without_display(e, &win_files, event_loop_ran.load(std::sync::atomic::Ordering::Relaxed));
        // the renderer never came up: start again, which tries the next one in the chain. The
        // Nightly record is finished first (a clean hand-off), so the new process owns its own
        // session instead of joining this one's doomed record as a secondary.
        let finish = || nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        #[cfg(target_os = "macos")]
        let (finder_paths, quit_requested) = finder::collect_retry_paths(&finder_intake, retry_paths);
        #[cfg(not(target_os = "macos"))]
        let (finder_paths, quit_requested) = ([], false);
        // asked to quit while the renderer was starting: no other renderer and no error box
        if quit_requested {
            log::error!("LightCraft could not open its window with {}: {e}; quitting as requested", window_renderer.name());
            finish();
            return Ok(());
        }
        if window_gpu::relaunch_after_failure(&win_files, &args, &finder_paths, gpu_off_unsaved, finish) {
            log::error!("LightCraft could not open its window with {}: {e}; trying the next renderer", window_renderer.name());
            return Ok(());
        }
        startup_failed(&e.to_string(), log_file.as_deref());
    }
    nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
    started
}

/// This is a `--memory` session: it writes nothing to the settings folder.
static MEMORY_SESSION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Launch or Finder files are still waiting to be imported.
static LAUNCH_FILES_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The library a GPU-loss restart opens: the launch's choice until a library is open on disk,
/// then that one.
static RESTART_LIBRARY: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Keep [`LAUNCH_FILES_HELD`] and [`RESTART_LIBRARY`] current, for a restart after the window's
/// GPU device is lost (it is decided after the app is gone). While the chooser or a library
/// problem is up, the library stays as it was.
fn note_for_restart(host: &App) {
    let app = &host.0;
    let held = app.library_problem.as_ref().is_some_and(|p| !p.pending_import.is_empty());
    #[cfg(target_os = "macos")]
    let held = held || !app.waiting_import.files.is_empty() || app.host_import == notices::HostImport::Pending;
    LAUNCH_FILES_HELD.store(held, std::sync::atomic::Ordering::Relaxed);
    if app.library_problem.is_none() {
        let open = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.as_path());
        if let Ok(mut l) = RESTART_LIBRARY.lock()
            && l.as_deref() != open
        {
            *l = open.map(Into::into);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

/// Source-only regression declaration: the real exit seam must drain before save/shutdown.
#[cfg(all(test, not(target_os = "macos")))]
#[test]
fn native_exit_drains_the_final_owned_output_before_shutdown() {
    if std::env::var_os("LIGHTCRAFT_TEST_COMPLETION_EXIT").is_some() {
        let ctx = egui::Context::default();
        let inner = LightcraftApp::new(Session::new(), Services::default());
        inner.install_framework(&ctx);
        let mut app = App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, startup: None }), NightlyExit::none());
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                app.0.logic(ui.ctx());
                app.0.ui(ui);
            })
            .drop_without_applying_deltas();
        }
        app.0.widgets.clear(); // make the last pending publication observable at the actual exit seam
        eframe::App::on_exit(&mut app, None);
        assert!(!app.0.widgets.is_empty(), "exit failed to take the final body snapshot");
        return;
    }
    // Shutdown is process-global: isolate it just like the existing native on_exit tests.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "native_exit_drains_the_final_owned_output_before_shutdown", "--nocapture"])
        .env("LIGHTCRAFT_TEST_COMPLETION_EXIT", "1")
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

#[cfg(test)]
mod refusal_dialog_tests {
    use super::refusal_dialog;
    use crate::build_flavor::BuildFlavor;

    #[test]
    fn a_refusal_never_blocks_on_a_modal_before_the_event_loop_on_macos() {
        assert!(refusal_dialog(BuildFlavor::NightlyV1, true, false), "a desktop refusal still shows the box where one renders");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, true, true), "macOS has no run loop yet: the modal would hang");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, false, false), "a headless session has no box");
        assert!(!refusal_dialog(BuildFlavor::Stable, true, false), "only a nightly refusal explains itself in a box");
    }
}

#[cfg(test)]
mod startup_end_tests {
    use super::{LightcraftApp, is_user_input, note_startup_frame, note_startup_input, note_startup_tick, startup_end, startup_stages};

    /// Issue #260: a window hidden or minimized once its view was drawn gets no ui pass, only
    /// `logic`; startup still ends there when the view's pictures arrive, not when the window is
    /// shown again.
    #[test]
    fn a_hidden_window_finishes_startup_when_its_pictures_arrive() {
        let journal = startup_stages::Journal::begin(None, "test", Box::new(|| std::time::Duration::ZERO));
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), lightcraft_ui_egui::Services::default());
        let mut view = lightcraft_ui_egui::headless::HeadlessView::new();
        app.install_framework(&view.ctx);
        let size = egui::vec2(1200.0, 800.0);
        let mut time = 0.0;
        // shown: frames until the view is drawn (the first waits for its fonts)
        for _ in 0..4 {
            let raw = lightcraft_ui_egui::headless::HeadlessView::raw_input(size, 1.0, time, vec![]);
            view.run(raw, |ui| {
                app.logic(ui.ctx());
                note_startup_tick(&journal, &app);
                app.ui(ui);
                note_startup_frame(&journal, &app);
            });
            time += 1.0 / 60.0;
            if app.renderer.first_view_waiting().is_some() {
                break;
            }
        }
        let waiting = app.renderer.first_view_waiting();
        assert!(waiting.is_some_and(|n| n > 0) && !journal.finished(), "the grid was drawn and waits for its thumbnails: {waiting:?}");
        // hidden: logic only, as eframe runs it for a minimized window
        let t0 = std::time::Instant::now();
        while !journal.finished() && t0.elapsed() < std::time::Duration::from_secs(60) {
            app.logic(&view.ctx);
            note_startup_tick(&journal, &app);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(journal.finished(), "the pictures arrived while hidden: {:?} still waiting", app.renderer.first_view_waiting());
    }

    /// Issue #260: input the app's raw-input hook takes for its own shortcuts (Shift+Tab with
    /// nothing focused, the mouse's back and forward buttons) still ends startup; a pointer only
    /// moving does not.
    #[test]
    fn input_the_app_takes_for_itself_still_ends_startup() {
        let presses = [
            egui::Event::Key { key: egui::Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::SHIFT },
            egui::Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: egui::PointerButton::Extra1,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let start = |events: Vec<egui::Event>| {
            let journal = startup_stages::Journal::begin(None, "test", Box::new(|| std::time::Duration::ZERO));
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), lightcraft_ui_egui::Services::default());
            let view = lightcraft_ui_egui::headless::HeadlessView::new();
            app.install_framework(&view.ctx);
            let mut raw = lightcraft_ui_egui::headless::HeadlessView::raw_input(egui::vec2(1200.0, 800.0), 1.0, 0.0, events);
            note_startup_input(&journal, &mut app, &view.ctx, &mut raw);
            (journal.finished(), raw.events)
        };
        for press in presses {
            let (finished, left) = start(vec![press.clone()]);
            assert!(!left.contains(&press), "the app's hook took {press:?} for itself");
            assert!(finished, "and {press:?} still ended startup");
        }
        assert!(!start(vec![egui::Event::PointerMoved(egui::pos2(5.0, 5.0))]).0, "a pointer only moving does not");
    }

    /// Issue #260: background work pending (`first_view_waiting` leaves it out) never keeps a
    /// healthy start open; the view still waiting does, until the user does anything, a scroll
    /// included.
    #[test]
    fn startup_ends_with_the_view_or_any_input() {
        assert!(startup_end(Some(0), false).is_some(), "the view's pictures are in");
        assert!(startup_end(Some(3), false).is_none(), "the view is still loading");
        assert!(startup_end(Some(3), true).is_some_and(|how| how.contains("user")), "the user started working");
        assert!(startup_end(None, false).is_none(), "a view not drawn yet has not said what it needs");
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(is_user_input(&wheel), "scrolling is working");
        let key = |pressed| egui::Event::Key { key: egui::Key::A, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        assert!(is_user_input(&key(true)) && !is_user_input(&key(false)));
        assert!(!is_user_input(&egui::Event::PointerMoved(egui::pos2(1.0, 1.0))), "a pointer passing over the window is not");
        assert!(!is_user_input(&egui::Event::WindowFocused(true)));
    }
}
