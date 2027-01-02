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
// the native menu's queue and its Quit (issue #6901): only macOS has the menu, and its tests
// build and run on every platform
#[cfg(any(target_os = "macos", test))]
mod menu_queue;
#[cfg(target_os = "macos")]
mod native_menu;
#[cfg(target_os = "macos")]
mod panel_menu;
#[cfg(any(target_os = "linux", windows))]
mod profile_file;
mod quit_intent;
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

use gpu_crash::{
    gpu_crash_check, gpu_lost_check_at, gpu_lost_marker_path, gpu_lost_reason, gpu_lost_restart_check, lost_again_too_soon, lost_device_panic,
    older_amd_start, record_gpu_lost, remember_incomplete_image, restart_after_gpu_lost, window_files,
};
#[cfg(test)]
use gpu_crash::{gpu_crash_check_at, gpu_crash_notice, restart_args, window_wgpu_options};
#[cfg(test)]
use launch::launch_imports_in;
use launch::{
    HELP, LaunchArgs, StartupFailure, control_port_from, dialog_before_event_loop, install_panic_hooks, launch_imports, launch_library_choice,
    log_dir, startup_failed, stopped_text, stopped_while_running,
};
#[cfg(test)]
use lightcraft_engine::catalog::safe_file::write_atomic;
#[cfg(test)]
use platform::{explorer_select_arg, explorer_select_command, file_uri, windows_open_url_command};
#[cfg(test)]
use prefs::load_prefs_at;
use prefs::{MAXIMIZE_LATER, PrefsWriter, as_remembered, load_prefs, prefs_path};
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
    /// The window's renderer start, watched until the window closes (`None` in tests).
    start: Option<WindowStart>,
    #[cfg(target_os = "macos")]
    finder: finder::Finder,
}

/// The start marker and the watch on the window's device ([`window_gpu::WindowWatch`]).
struct WindowStart {
    watch: window_gpu::WindowWatch,
    files: std::sync::Arc<window_gpu::Files>,
    renderer: lightcraft_engine::gpu::backend::WindowRenderer,
    /// A renderer retry keeps the GPU off (`main`'s `gpu_off_unsaved`); macOS, whose
    /// `App::on_exit` starts the retry itself (`main` does elsewhere).
    #[cfg(target_os = "macos")]
    cpu_only: bool,
    /// Named in the message when the window stopped and did not start again (macOS).
    #[cfg(target_os = "macos")]
    log_file: Option<std::path::PathBuf>,
    /// When this process started: a loss soon after a GPU-loss restart is not restarted again
    /// ([`lost_again_too_soon`], macOS).
    #[cfg(target_os = "macos")]
    started_at: std::time::Instant,
    /// Whether the person asked to quit ([`quit_intent::QuitIntent`]; `main` reads the same one):
    /// the window notes what it is carrying out in it.
    quit: quit_intent::QuitIntent,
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
fn offer_window_device(rs: &eframe::egui_wgpu::RenderState, ctx: &egui::Context, loss: lightcraft_engine::gpu::WindowDeviceLoss) -> WindowTextures {
    let ctx = ctx.clone();
    lightcraft_engine::gpu::offer_window_device(rs.device.clone(), rs.queue.clone(), rs.adapter.get_info(), loss, move || ctx.request_repaint());
    WindowTextures { device: rs.device.clone(), queue: rs.queue.clone(), renderer: rs.renderer.clone() }
}

impl App {
    /// Each pass, before the app's logic (issue #6901): a lost window device closes the window
    /// instead of leaving it blank; `main` then starts again. `false`: closing on a lost device, so
    /// the app's logic is not run (it could hold the window open behind a question nobody can
    /// see), nor is any other input: what can carry a quit is read by
    /// [`Self::note_quit_while_closing`] and the rest is dropped. The host tries to save text
    /// being typed before saving the library by the close's own rule. A refused edit or unwritten
    /// library change stops the restart and is named in the stop message.
    fn watch_window(&mut self, ctx: &egui::Context) -> bool {
        let Some(start) = self.2.as_ref().and_then(|w| w.start.as_ref()) else { return true };
        match start.watch.check(lightcraft_engine::gpu::window_device_lost()) {
            window_gpu::Check::Run => true,
            window_gpu::Check::Lost => {
                mark_exit_save_pending(&start.watch);
                let watch = start.watch.clone();
                let files = start.files.clone();
                let renderer = start.renderer;
                // Accept and answer new control requests before the first potentially blocking save.
                self.begin_control_closing();
                let close_button = ctx.input(|i| i.viewport().close_requested());
                self.note_quit_while_closing(ctx, close_button);
                log::error!("window: the window's GPU device was lost; closing the window to start again");
                // lost before the first frame was painted, even before the first pass armed the
                // marker (a device lost as the window came up): the renderer failed to start
                if watch.closed_on_loss() == Some(true) {
                    files.arm(renderer);
                }
                use lightcraft_ui_egui::i18n::tr;
                watch.text_save(Some(tr("LightCraft stopped before it finished saving text edits").to_string()));
                let refused = self.0.save_unfinished_edits_on_loss(ctx).err().map(|error| {
                    let message = tr("The following text edits could not be saved.");
                    format!("{message}\n{error}")
                });
                watch.text_save(refused);
                // the close's own save, retried as the close button's is (nobody can answer the
                // close's question now). Not the verdict: the exit's last close replaces it
                // (`on_exit`); it stands only when the renderer panics before the exit runs
                let saved = lightcraft_ui_egui::panels::notices::save_for_close(&mut self.0);
                if let Err(unsaved) = &saved {
                    log::error!("window: closing on a lost GPU device: {}", unsaved.message());
                }
                watch.last_save(saved.err().map(|u| u.message()));
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                false
            }
            window_gpu::Check::Closing => {
                self.note_quit_while_closing(ctx, false);
                false
            }
        }
    }

    fn begin_control_closing(&mut self) {
        let Some(window) = &self.2 else { return };
        let Some(start) = &window.start else { return };
        start.quit.note_window(self.0.quitting());
        let quit = start.quit.clone();
        control_server::begin_closing(&window.ctx, quit.clone());
        self.0.begin_control_closing(move || quit.asked_while_closing());
    }

    fn finish_control_closing(&mut self) {
        let Some(window) = &self.2 else { return };
        let Some(start) = &window.start else { return };
        control_server::stop_intake(&window.ctx);
        self.0.finish_control_while_closing(|| start.quit.asked_while_closing());
    }

    /// Read the Quit binding and host queues in the loss pass, in later closing passes and at
    /// exit. Only the close button from the loss pass counts. Later viewport closes can be the
    /// host's own. On macOS the menu bar and Finder still supply Quit. Closing control intake
    /// records its Quit requests in the same [`quit_intent::QuitIntent`] before replying.
    fn note_quit_while_closing(&mut self, ctx: &egui::Context, close_button: bool) {
        let asked = self.0.quit_asked_while_closing(ctx) || close_button;
        #[cfg(target_os = "macos")]
        let asked = {
            // (a quit Finder sent counts in the record of quits once taken; its opens wait in the
            // record of Finder's opens, which every way out reads)
            if let Some(window) = self.2.as_ref() {
                window.finder.receive();
            }
            self.4.as_ref().is_some_and(native_menu::NativeMenu::take_quit) || asked
        };
        if asked && let Some(start) = self.2.as_ref().and_then(|w| w.start.as_ref()) {
            start.quit.asked_while_closing();
        }
    }

    /// As each pass that builds a frame begins: the start marker is armed again while the first
    /// frame is built and painted, and emptied once it was (issue #6901). Not the library open
    /// before it: a slow open ended by the person is not the renderer's failure.
    fn watch_painting(&self) {
        let Some(start) = self.2.as_ref().and_then(|w| w.start.as_ref()) else { return };
        match start.watch.painting() {
            window_gpu::Paint::First => start.files.arm(start.renderer),
            window_gpu::Paint::FirstDrawn => start.files.disarm(),
            window_gpu::Paint::Later => {}
        }
    }

    /// As each pass that builds a frame ends, its UI built: unless egui runs another pass of the
    /// frame, the frame goes to the painter ([`window_gpu::WindowWatch::handoff`]).
    fn watch_handoff(&self, ctx: &egui::Context) {
        if let Some(start) = self.2.as_ref().and_then(|w| w.start.as_ref()) {
            start.watch.handoff(ctx.will_discard());
        }
    }

    /// After each pass's logic and UI: whether the window is carrying out a quit, for a renderer
    /// that panics before the next pass ([`quit_intent::QuitIntent`]).
    fn note_quitting(&self) {
        if let Some(start) = self.2.as_ref().and_then(|w| w.start.as_ref()) {
            start.quit.note_window(self.0.quitting());
        }
    }

    fn settle_file_work_at_exit(&mut self, watch: Option<&window_gpu::WindowWatch>) {
        let unfinished = self.0.finish_background_file_work_at_exit();
        if let Some(watch) = watch {
            watch.unfinished_trash(unfinished);
        }
    }

    fn close_library_at_exit(&mut self, watch: Option<&window_gpu::WindowWatch>, unwinding: bool) {
        let closed = self.0.session.close_library();
        if let Err(e) = &closed {
            log::error!("saving the library failed: {e}");
        }
        if let Some(watch) = watch {
            // A loss can arrive during the save. Ordinary quits keep their existing flush count.
            let left = if unwinding || watch.lost().is_some() {
                lightcraft_ui_egui::panels::notices::unsaved_after_close(&mut self.0, closed).err().map(|u| u.message())
            } else {
                closed.err().map(|e| e.to_string())
            };
            watch.last_save(left);
        }
    }

    /// The window is closing on a lost device ([`Self::watch_window`]).
    fn closing_on_loss(&self) -> bool {
        self.2.as_ref().and_then(|w| w.start.as_ref()).is_some_and(|s| s.watch.closed_on_loss().is_some())
    }

    /// macOS, where [`eframe::App::on_exit`] ends the process: a window closed on a lost device
    /// starts again as `main` does elsewhere. Lost before the first frame, the next renderer is
    /// tried; later, the loss is recorded (the next start renders on the CPU) and the app restarts.
    /// When recovery stops, it says why, as `main` does elsewhere. A quit stays silent if there
    /// are no unsaved changes to report.
    #[cfg(target_os = "macos")]
    fn start_again_after_loss(&self) {
        let Some(window) = &self.2 else { return };
        let Some(start) = &window.start else { return };
        let Some(before_first_frame) = start.watch.closed_on_loss() else {
            // a clean exit, even one between the first frame's passes: not the renderer's failure
            start.files.disarm();
            return;
        };
        // (a quit asked for counts whether the window read it or not, until the person took it
        // back; Finder's opens the app was not handed are given to the retry, as `main` does)
        let (finder_paths, quit) = window.finder.record().for_retry(Vec::new());
        let app = &self.0;
        let in_memory = MEMORY_SESSION.load(std::sync::atomic::Ordering::Relaxed);
        // files the app holds already (at the library chooser, waiting to be imported, or handed
        // on and being imported), by the rule `note_for_restart` keeps
        let app_holds = launch_files_held(app, LAUNCH_FILES_HELD.load(std::sync::atomic::Ordering::Relaxed));
        let running_for = start.watch.lost_after(start.started_at).unwrap_or_default();
        let unsaved = start.watch.unsaved();
        let after = window_gpu::after_loss(window_gpu::Loss {
            first_frame: before_first_frame,
            quit,
            unsaved: unsaved.is_some(),
            too_soon: lost_again_too_soon(window_gpu::relaunched_after_gpu_lost(), running_for),
            in_memory,
            held_for_restart: app_holds || !finder_paths.is_empty(),
            held_for_retry: app_holds,
        });
        if after.next_renderer {
            let args: Vec<_> = std::env::args_os().skip(1).collect();
            if window_gpu::relaunch_after_failure(&start.files, &args, &finder_paths, start.cpu_only, || {}) {
                log::error!("LightCraft could not draw its window with {}: the GPU device was lost; trying the next renderer", start.renderer.name());
                return;
            }
        }
        start.files.disarm();
        let reason = gpu_lost_reason().or_else(|| start.watch.reason()).unwrap_or_else(|| "the window's GPU device was lost".into());
        // recorded first: the next start (the restart below, or the user's) renders on the CPU
        let recorded = !in_memory && record_gpu_lost(gpu_lost_marker_path().as_deref(), &reason);
        // the person asked to quit: they expect the window to go
        if after.quiet {
            return;
        }
        if !after.restart {
            log::warn!(
                "window: the GPU was lost; not restarting (changes not saved, lost again right after a restart, files waiting, or a memory session)"
            );
        } else {
            let library = RESTART_LIBRARY.lock().ok().and_then(|l| l.clone());
            if restart_after_gpu_lost(library.as_deref(), !recorded, || {}) {
                return;
            }
        }
        let what = with_unsaved(window_gpu::lost_window_stop(before_first_frame).into(), unsaved.as_deref());
        stopped_while_running(&stopped_text(&what, Some(&reason)), start.log_file.as_deref());
    }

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

fn mark_exit_save_pending(watch: &window_gpu::WindowWatch) {
    watch.last_save(Some(lightcraft_ui_egui::i18n::tr("LightCraft stopped before it finished saving the library").to_string()));
}

impl Drop for App {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let watch = self.2.as_ref().and_then(|w| w.start.as_ref()).map(|s| s.watch.clone());
        let Some(watch) = watch.as_ref() else { return };
        let device_lost = watch.lost().is_some() || gpu_crash::window_loss_panicking();
        if device_lost {
            self.begin_control_closing();
        }
        if self.0.trash_work_needs_exit() {
            // Keep the verdict for main, including if cleanup itself panics. The UI's Drop
            // will see the spent wait budget.
            mark_exit_save_pending(watch);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.settle_file_work_at_exit(Some(watch));
                self.close_library_at_exit(Some(watch), true);
            }));
        }
        if device_lost {
            self.finish_control_closing();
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
        if !self.watch_window(ctx) {
            return;
        }
        remember_incomplete_image(MEMORY_SESSION.load(std::sync::atomic::Ordering::Relaxed), false);
        self.0.drain_ui_completions(ctx);
        #[cfg(target_os = "macos")]
        {
            let menu_quit = self.4.as_mut().is_some_and(|menu| menu.update(&mut self.0, ctx));
            let finder_quit = self.2.as_mut().is_some_and(|window| window.finder.update(&mut self.0, ctx, menu_quit));
            if menu_quit || finder_quit {
                if self.0.may_close_after_saving_edits(ctx) {
                    // AppKit may already be terminating. Save through the normal exit path
                    // before ending the process instead of closing the viewport (#444).
                    eframe::App::on_exit(self, None);
                    std::process::exit(0);
                }
                // The close may have been refused before a prompt or Trash wait began.
                self.note_quitting();
            }
        }
        note_for_restart(self);
        self.0.logic(ctx);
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
        self.note_quitting();
    }
    /// Forwards the host's raw-input pass to the app's hook before egui processes it, keeping
    /// modal/prompt input barriers and queued synthetic or dropped input ahead of the panels.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.drain_ui_completions(ctx);
        self.0.raw_input_hook(ctx, raw);
    }
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.closing_on_loss() {
            return;
        }
        self.watch_painting();
        self.0.perf.host_frame_ms = frame.info().cpu_usage.map(|s| f64::from(s) * 1000.0);
        // the GPU renderer adopted the window's device: its renders can be drawn as they are
        if lightcraft_engine::gpu::on_window_device()
            && let Some(t) = self.2.as_mut().and_then(|window| window.textures.take())
        {
            self.0.renderer.set_screen_textures(Box::new(t));
        }
        self.0.ui(ui);
        sync_main_title_bar_logo(&mut self.0, ui.ctx(), || craft::window::native::NativeWindow::of_handle(frame));
        self.note_quitting();
        self.watch_handoff(ui.ctx());
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Whether anything is left only in memory is asked once, after the last step that can
        // change the catalog (below); until then a stop (a panic in this hook) counts as unsaved,
        // so neither way out starts a copy over a library that may lack a change (issue #6901).
        let watch = self.2.as_ref().and_then(|w| w.start.as_ref()).map(|s| s.watch.clone());
        if let Some(watch) = &watch {
            mark_exit_save_pending(watch);
        }
        let loss_exit = watch.as_ref().is_some_and(|watch| watch.lost().is_some());
        if loss_exit {
            self.begin_control_closing();
        }
        if let Some(window) = &self.2 {
            let ctx = window.ctx.clone();
            self.0.drain_ui_completions(&ctx);
            // closing on a lost device: a quit asked for since the last closing pass counts too,
            // before either way out decides (`start_again_after_loss`, `main`)
            if loss_exit {
                self.note_quit_while_closing(&ctx, false);
            }
        }
        // (Trash work is written to the catalog here; on a lost device, a Move Files to Trash run
        // is stopped after the file in hand, and it and the file work of an Undo or Redo are
        // waited for first, as an ordinary close waits for them)
        self.settle_file_work_at_exit(watch.as_ref());
        self.save_settings_at_exit();
        lightcraft_ui_egui::lightroom_import::drain_index_before_close(&mut self.0);
        self.close_library_at_exit(watch.as_ref(), false);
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
        if loss_exit {
            self.finish_control_closing();
        }
        // (macOS: before the process ends below; elsewhere `main` does this, issue #6901)
        #[cfg(target_os = "macos")]
        self.start_again_after_loss();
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

/// Applies the configured [`TitleBarLogoMode`](lightcraft_ui_egui::state::TitleBarLogoMode) to the
/// main window through `craft-window`'s cross-platform API whenever the mode or monitor DPI
/// changes, and refreshes active custom modes (`AstronomicalRed` and `Transparent`) if `eframe`'s
/// lazy `AppTitleIconSetter` overwrote `ICON_SMALL` after startup.
fn sync_main_title_bar_logo(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    native_window: impl FnOnce() -> Option<craft::window::native::NativeWindow>,
) {
    let mode = app.ui.settings.title_bar_logo_mode;
    let scale = ctx.native_pixels_per_point().unwrap_or_else(|| ctx.pixels_per_point());
    let want = (mode, scale.to_bits());
    if app.applied_title_bar_logo != Some(want) {
        if let Some(native) = native_window() {
            if lightcraft_ui_egui::title_bar_logo::apply_to_native_window(&native, mode) || !cfg!(windows) {
                app.applied_title_bar_logo = Some(want);
            }
        } else if !cfg!(windows) {
            // Platforms without a NativeWindow handle treat title-bar icon configuration as a clean no-op.
            app.applied_title_bar_logo = Some(want);
        }
    } else if mode != lightcraft_ui_egui::state::TitleBarLogoMode::FullColor
        && let Some(native) = native_window()
    {
        let _ = lightcraft_ui_egui::title_bar_logo::refresh_native_window(&native);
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
/// this only adds a box where one renders without the app's event loop ([`dialog_before_event_loop`]).
fn refusal_dialog(flavor: build_flavor::BuildFlavor, desktop_session: bool, macos: bool) -> bool {
    build_flavor::needs_native_error(flavor, desktop_session) && dialog_before_event_loop(macos)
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
    // before the menu bar exists, after the arguments: AppKit reads these defaults when it builds
    // its menus, and `--version` / `--help` / a --memory session (issue #164) write nothing; a
    // --memory session only reads the domains above the app's own. The keys a launch argument or
    // an installed profile keeps on are told to the user once the window is up, in their language.
    #[cfg(target_os = "macos")]
    let appkit_rows_on = if in_memory { appkit_defaults::held_on_outside() } else { appkit_defaults::install() };
    // After the arguments and before any rayon work, so the pool has `lc-rayon-N` names (#3071).
    let pool = lightcraft_engine::threads::name_global_pool();
    // A pool that can't start its threads leaves rayon unusable (every later use panics): stop
    // here, with the start-up error message, before any rayon work runs.
    if let Err(e) = pool {
        startup_failed(StartupFailure::WorkerPool, &e.to_string(), log_file.as_deref());
        std::process::exit(1);
    }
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
    let (prefs, prefs_warning, keep_prefs_file, migration) = load_prefs(in_memory);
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
    let win_files = std::sync::Arc::new(window_files(in_memory));
    let window_gpu::Chosen { renderer, wgpu_options, which: window_renderer, notice: window_notice } = window_gpu::choose(&win_files, compose_window);
    win_files.arm(window_renderer);
    let win_files_app = win_files.clone();
    // the window's device, watched from its first frame (issue #6901)
    let window_watch = window_gpu::WindowWatch::default();
    let window_watch_app = window_watch.clone();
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
    // what Finder sent that the app was not handed, which every way out reads (issue #6901)
    #[cfg(target_os = "macos")]
    let finder_record = finder.record();
    // whether the person asked to quit, still known after the window is gone (issue #6901): the
    // menu bar's Quit and Finder's count in it until the window carries them out, and the window
    // notes what it carries out
    #[cfg(target_os = "macos")]
    let quit_record = finder.quit_intent();
    #[cfg(not(target_os = "macos"))]
    let quit_record = quit_intent::QuitIntent::default();
    let quit_record_app = quit_record.clone();
    let (started, panic_at) = gpu_crash::catch_window_panic(|| {
        // Keep the batch available for another retry until eframe calls the app creator.
        #[cfg(target_os = "macos")]
        let retry_paths = &mut retry_paths;
        eframe::run_native(
            lightcraft_ui_egui::channel::name(),
            options,
            Box::new(move |cc| {
                // Outside Windows, eframe creates the device without our probe. Cover the first
                // frame and windows the compute renderer never adopts (#2826).
                let window_loss = cc.wgpu_render_state.as_ref().map(|rs| {
                    window_gpu::install_error_handler(&rs.device);
                    window_watch_app.install(rs, cc.egui_ctx.clone())
                });
                // the window's renderer is up (eframe calls this after creating it); the marker is
                // armed again while its first frame is painted (`App::watch_painting`)
                win_files_app.started(window_renderer);
                came_up_app.store(true, std::sync::atomic::Ordering::Relaxed);
                // Register the window device before opening the session or starting any workers.
                // LIGHTCRAFT_GPU_WINDOW=0 keeps photo compute on a device of its own.
                let window_device = std::env::var_os("LIGHTCRAFT_GPU_WINDOW").is_none_or(|v| v != "0");
                let window_textures = cc
                    .wgpu_render_state
                    .as_ref()
                    .filter(|_| window_device && window_watch_app.lost().is_none() && lightcraft_engine::gpu::enabled())
                    .zip(window_loss)
                    .map(|(rs, loss)| offer_window_device(rs, &cc.egui_ctx, loss));
                #[cfg(target_os = "macos")]
                let (files, launch_notices) = finder.launch(&cc.egui_ctx, files, launch_notices, std::mem::take(retry_paths));
                // held from here on, before the first pass notes it (`note_for_restart`), and
                // through their import: a renderer that panics before then must not start again
                // without them (issue #6901)
                LAUNCH_FILES_HELD.store(!files.is_empty(), std::sync::atomic::Ordering::Relaxed);
                let (mut session, mut problem) = open_session(in_memory, &launch, seed_demo && files.is_empty());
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
                sync_main_title_bar_logo(&mut app, &cc.egui_ctx, || craft::window::native::NativeWindow::of_handle(cc));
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
                let menu = app.native_menu.then(|| native_menu::NativeMenu::install(&mut app, &cc.egui_ctx, quit_record_app.clone()));
                Ok(Box::new(App(
                    app,
                    writer,
                    Some(HostWindow {
                        ctx: cc.egui_ctx.clone(),
                        textures: window_textures,
                        start: Some(WindowStart {
                            watch: window_watch_app,
                            files: win_files_app,
                            renderer: window_renderer,
                            #[cfg(target_os = "macos")]
                            cpu_only: gpu_off_unsaved,
                            #[cfg(target_os = "macos")]
                            log_file: app_log_file.clone(),
                            #[cfg(target_os = "macos")]
                            started_at,
                            quit: quit_record_app,
                        }),
                        #[cfg(target_os = "macos")]
                        finder,
                    }),
                    NightlyExit { session: session_state_in_callback, notice_shown: notice_shown_in_callback },
                    #[cfg(target_os = "macos")]
                    menu,
                )))
            }),
        )
    });
    let panic_loss = started.as_ref().err().and_then(|payload| lost_device_panic(payload.as_ref(), lightcraft_engine::gpu::window_device_lost()));
    // A callback or a panic during renderer setup can report a loss before the creator marks
    // the window up. Both use the shared recovery decision and its repeat-loss guard.
    let came_up = came_up.load(std::sync::atomic::Ordering::Relaxed);
    if came_up || window_watch.lost().is_some() || panic_loss.is_some() {
        // A panic that escaped the window is typically the renderer after the graphics driver
        // reset the GPU (issue #1337: egui-wgpu
        // panics on the lost device). The watch tells first-frame losses from running losses.
        // A panic can name a loss the compute pipeline never saw. When compute shares the
        // window's device and saw it lost, any panic counts (issue #5566: egui-wgpu's
        // "Failed to create staging buffer" names no loss).
        let mut window_lost = panic_loss;
        let panicked = started.is_err();
        let stopped = match started {
            Ok(r) => r,
            Err(_) => Err(eframe::Error::AppCreation("its window stopped drawing (the renderer panicked)".into())),
        };
        // closed on a lost window device (issue #6901: wgpu loses a DX12 device that runs out of
        // memory while it records a frame, and the window then stays blank without a panic), or
        // lost and the renderer panicked before the next pass closed the window. (A window closed
        // by the person as its device was lost is not started again.)
        let closed_on_loss = if panicked { window_watch.loss_on_panic(window_lost.is_some()) } else { window_watch.closed_on_loss() };
        let stopped = match (stopped, closed_on_loss) {
            (Ok(()), Some(first)) => Err(eframe::Error::AppCreation(window_gpu::lost_window_stop(first).into())),
            (stopped, _) => stopped,
        };
        if closed_on_loss.is_some() {
            window_lost = window_lost.or_else(|| window_watch.reason()).or_else(|| Some("the window's GPU device was lost".into()));
        }
        // Finder opens the app was not handed, taken by the window or not (the window and its
        // Finder may be gone: a renderer panic), and every quit asked for and not taken back:
        // chosen in the menu bar or sent by Finder and never read, or one the window was carrying
        // out
        #[cfg(target_os = "macos")]
        let (finder_paths, quit) = finder_record.for_retry(retry_paths);
        #[cfg(not(target_os = "macos"))]
        let (finder_paths, quit) = (Vec::<String>::new(), quit_record.asked());
        // Launch files waiting for the library chooser (and, on macOS, Finder opens handed to
        // the app): a restart would drop them, and choosing a library afterwards would import
        // nothing. A renderer retry is handed the launch arguments again, which hold them, except
        // on macOS, where the window that held them is gone.
        let files_held = LAUNCH_FILES_HELD.load(std::sync::atomic::Ordering::Relaxed);
        // measured to when the loss was heard, not to the end of the exit work after it
        let running_for = window_watch
            .lost_after(started_at)
            .into_iter()
            .chain(panic_at.filter(|_| window_lost.is_some() && panicked).map(|at| at.saturating_duration_since(started_at)))
            .min()
            .unwrap_or_default();
        let after = window_lost.is_some().then(|| {
            window_gpu::after_loss(window_gpu::Loss {
                first_frame: !came_up || closed_on_loss == Some(true),
                quit,
                unsaved: window_watch.unsaved().is_some(),
                too_soon: lost_again_too_soon(relaunch_env.after_gpu_lost, running_for),
                in_memory,
                held_for_restart: files_held || !finder_paths.is_empty(),
                held_for_retry: cfg!(target_os = "macos") && files_held,
            })
        });
        // lost before its first frame was presented: the renderer failed to start, so the next
        // one is tried, as for any start that fails. (macOS reaches this only when the renderer
        // panicked: a window that closes runs `App::on_exit`, which does this and ends the process.)
        if after.is_some_and(|a| a.next_renderer) {
            let finish = || nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
            let args: Vec<_> = std::env::args_os().skip(1).collect();
            // (a device lost before the first pass armed the marker)
            win_files.arm(window_renderer);
            if window_gpu::relaunch_after_failure(&win_files, &args, &finder_paths, gpu_off_unsaved, finish) {
                log::error!(
                    "LightCraft could not draw its window with {}: the GPU device was lost; trying the next renderer",
                    window_renderer.name()
                );
                return Ok(());
            }
        }
        // not the renderer's failure (or not retried): the next start does not blame it
        win_files.disarm();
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
            // the person asked to quit: they expect the window to go, without a message
            if after.is_some_and(|a| a.quiet) {
                log::error!("LightCraft stopped as it quit: {e}");
                finish();
                return Ok(());
            }
            if after.is_some_and(|a| !a.restart) {
                log::warn!(
                    "window: the GPU was lost; not restarting (changes not saved, lost again right after a restart, files waiting, or a memory session)"
                );
            }
            // the library open now, else the launch's choice
            let library = RESTART_LIBRARY.lock().map_or_else(|_| restart_library.clone(), |l| l.clone());
            // Without a marker on disk (`LIGHTCRAFT_NO_PREFS`, a failed write) the restart is told
            // to use the CPU itself.
            if after.is_some_and(|a| a.restart) && restart_after_gpu_lost(library.as_deref(), !recorded, finish) {
                return Ok(());
            }
            // (not "app creation error: …": the app had been created)
            let what = match e {
                eframe::Error::AppCreation(m) => m.to_string(),
                e => e.to_string(),
            };
            let what = with_unsaved(what, window_watch.unsaved().as_deref());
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
        let (finder_paths, quit_requested) = finder_record.for_retry(retry_paths);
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
        startup_failed(StartupFailure::Window, &e.to_string(), log_file.as_deref());
    }
    nightly_session::finish_once(&session_state, notice_shown.load(std::sync::atomic::Ordering::Relaxed));
    started
}

/// This is a `--memory` session: it writes nothing to the settings folder.
static MEMORY_SESSION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Launch files, or Finder opens handed to the app, are still waiting to be imported.
static LAUNCH_FILES_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The library a GPU-loss restart opens: the launch's choice until a library is open on disk,
/// then that one.
static RESTART_LIBRARY: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Launch (or Finder) files the app holds, which a restart would drop (issue #6901): waiting for
/// the library chooser, handed on and waiting for the importer, or, when they were held before
/// (`held_before`), accepted by the importer and not finished: the import's queues are then
/// empty, but reopening the library does not resume it.
fn launch_files_held(app: &LightcraftApp, held_before: bool) -> bool {
    app.library_problem.as_ref().is_some_and(|p| !p.pending_import.is_empty())
        || !app.waiting_import.files.is_empty()
        || (held_before && app.import.is_some())
}

/// How LightCraft stopped (`what`), and the changes the close could not save as the window
/// closed on a lost device ([`window_gpu::WindowWatch::unsaved`]): the stop message says both, as
/// the close would have asked about them.
fn with_unsaved(what: String, unsaved: Option<&str>) -> String {
    match unsaved {
        Some(unsaved) => format!("{what}. {unsaved}"),
        None => what,
    }
}

/// Keep [`LAUNCH_FILES_HELD`] and [`RESTART_LIBRARY`] current, for a restart after the window's
/// GPU device is lost (it is decided after the app is gone). While the chooser or a library
/// problem is up, the library stays as it was.
fn note_for_restart(host: &App) {
    let app = &host.0;
    // (not Finder's opens the app was not handed yet: their own record gives them to a retry)
    let held = launch_files_held(app, LAUNCH_FILES_HELD.load(std::sync::atomic::Ordering::Relaxed));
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
        let mut app = App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, start: None }), NightlyExit::none());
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
    use crate::launch::{StartupFailure, startup_dialog};

    #[test]
    fn a_refusal_never_blocks_on_a_modal_before_the_event_loop_on_macos() {
        assert!(refusal_dialog(BuildFlavor::NightlyV1, true, false), "a desktop refusal still shows the box where one renders");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, true, true), "macOS has no run loop yet: the modal would hang");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, false, false), "a headless session has no box");
        assert!(!refusal_dialog(BuildFlavor::Stable, true, false), "only a nightly refusal explains itself in a box");
    }

    /// A start that fails before the event loop (rayon's threads can't start) follows the same rule.
    #[test]
    fn a_failed_start_never_blocks_on_a_modal_before_the_event_loop_on_macos() {
        assert!(!startup_dialog(false, &StartupFailure::WorkerPool, true), "macOS: the log and standard error only");
        assert!(startup_dialog(false, &StartupFailure::WorkerPool, false), "a Windows app has no console: the box says why it didn't start");
        assert!(startup_dialog(false, &StartupFailure::Window, true), "a window that failed in the event loop still gets its box");
        assert!(!startup_dialog(true, &StartupFailure::WorkerPool, false), "no box to click away in a script");
    }
}
