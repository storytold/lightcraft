//! The window's renderer and its fallback chain (crash report: on some Windows machines FXC fails
//! to compile egui's own shaders on DX12 — "The parameter is incorrect. (0x80070057)" in
//! `egui_pipeline` — and wgpu's default error handler panicked, killing the app at start-up).
//!
//! - **Windows:** each renderer of [`backend::window_renderer_order`] (DX12, Vulkan, GL, then
//!   eframe's glow) is *probed* before the window opens: a device is created with an error handler
//!   that logs instead of panicking, and egui's pipeline is built inside error scopes. The first
//!   that builds cleanly is handed to eframe as an existing device (so its error handler stays).
//! - **Everywhere:** a marker file names the renderer being started and is emptied once the
//!   window's renderer is up, armed again while the first frame is painted ([`WindowWatch`]).
//!   Left behind — the start died or panicked — the next launch tries that renderer last; [`relaunch_after_failure`] starts that next launch right away. The copy that
//!   starts holds an OS lock on the marker, so a second copy starting at the same time sees a live
//!   start, not a dead one, and leaves the marker alone; a crash or kill releases the lock. A copy
//!   whose start hangs without dying still holds it: end it to clear the way.
//! - The renderer that worked is remembered (`<config>/window-renderer`, Windows only) and tried
//!   first next time. `LIGHTCRAFT_GPU_BACKEND=dx12|vulkan|gl|glow` (or `WGPU_BACKEND`) forces one.

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupExisting};
use eframe::wgpu;
use lightcraft_engine::gpu::backend::{self, Backends, WindowRenderer};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Environment variable counting automatic relaunches after a failed start (bounds the chain).
const RETRY_VAR: &str = "LIGHTCRAFT_WINDOW_RETRY";
/// One-shot flag for a renderer retry whose stdin is a private pipe of pending Finder opens.
const FINDER_STDIN_VAR: &str = "LIGHTCRAFT_WINDOW_RETRY_FINDER_STDIN";
/// Never more relaunches than renderers to try.
const MAX_RETRIES: u32 = 4;

/// The window's renderer for this start.
pub struct Chosen {
    pub renderer: eframe::Renderer,
    pub wgpu_options: WgpuConfiguration,
    pub which: WindowRenderer,
    /// For the user: the last start failed with another renderer, or one failed now.
    pub notice: Option<String>,
}

/// Files under the settings folder (`None` dir: write nothing — `--memory`, `LIGHTCRAFT_NO_PREFS`).
pub struct Files {
    dir: Option<PathBuf>,
    /// The marker this copy armed, with its lock held: the lock says "a start is in flight here".
    held: Mutex<Option<File>>,
}

impl Files {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, held: Mutex::new(None) }
    }
    fn held(&self) -> MutexGuard<'_, Option<File>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn marker(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-init.marker"))
    }
    fn remembered(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-renderer"))
    }
    fn read(p: Option<PathBuf>) -> Option<WindowRenderer> {
        let p = p?;
        match std::fs::read_to_string(&p) {
            Ok(text) => WindowRenderer::parse(&text),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("window: could not read {}: {e}", p.display());
                }
                None
            }
        }
    }
    fn write(p: Option<PathBuf>, r: WindowRenderer) {
        let Some(p) = p else { return };
        if let Some(d) = p.parent()
            && let Err(e) = std::fs::create_dir_all(d)
        {
            log::warn!("window: could not create {}: {e}", d.display());
        }
        // on disk before the driver is touched: a driver fault can take the machine down with it
        let written = std::fs::File::create(&p).and_then(|mut f| {
            std::io::Write::write_all(&mut f, format!("{}\n", r.name()).as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = written {
            log::warn!("window: could not write {}: {e}", p.display());
        }
    }
    /// The renderer the last start died in (marker left behind), clearing the marker. A marker
    /// whose lock another running copy holds is that copy's start in flight: not a failure, not
    /// touched. A marker without a lock holder (a crash, an older version's) is a failed start.
    pub fn take_failed(&self) -> Option<WindowRenderer> {
        let m = self.marker()?;
        // a marker that can't be written is still read (and `clear` deletes it if it can't be emptied)
        let mut f = match OpenOptions::new().read(true).write(true).open(&m).or_else(|_| File::open(&m)) {
            Ok(f) => f,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("window: could not read {}: {e}", m.display());
                }
                return None;
            }
        };
        match f.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return None,
            // a file system without locks: read it as before
            Err(TryLockError::Error(e)) => log::warn!("window: can't lock {}: {e}", m.display()),
        }
        // through the locked handle: on Windows a lock refuses reads through any other
        let mut text = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut f, &mut text) {
            log::warn!("window: could not read {}: {e}", m.display());
        }
        if !text.is_empty() {
            Self::clear(&f, Some(m));
        }
        let _ = f.unlock();
        let text = text.trim();
        if text == "wgpu" {
            // Older markers used the same name for every set of backends.
            return Some(WindowRenderer::Wgpu(backend::default_window_backends(std::env::consts::OS)));
        }
        if let Some(bits) = text.strip_prefix("wgpu:") {
            return u32::from_str_radix(bits, 16).ok().and_then(Backends::from_bits).filter(|b| !b.is_empty()).map(WindowRenderer::Wgpu);
        }
        WindowRenderer::parse(text)
    }
    /// Empty the marker through its locked handle; only if that fails, delete it.
    fn clear(f: &File, path: Option<PathBuf>) {
        if f.set_len(0).is_err()
            && let Some(p) = path
            && let Err(e) = std::fs::remove_file(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("window: could not remove {}: {e}", p.display());
        }
    }
    /// Before the window opens: record what is being started, holding the marker's lock until
    /// the start finishes. Another copy's start in flight keeps its marker (this one writes none).
    pub fn arm(&self, r: WindowRenderer) {
        let Some(p) = self.marker() else { return };
        let mut held = self.held();
        if held.is_none() {
            if let Some(d) = p.parent()
                && let Err(e) = std::fs::create_dir_all(d)
            {
                log::warn!("window: could not create {}: {e}", d.display());
            }
            let f = match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p) {
                Ok(f) => f,
                Err(e) => return log::warn!("window: could not write {}: {e}", p.display()),
            };
            match f.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return log::info!("window: another copy is starting its window; no marker written"),
                Err(TryLockError::Error(e)) => log::warn!("window: can't lock {}: {e}", p.display()),
            }
            *held = Some(f);
        }
        let Some(f) = held.as_mut() else { return };
        // on disk before the driver is touched: a driver fault can take the machine down with it
        let line = match r {
            WindowRenderer::Wgpu(b) if r.name() == "wgpu" => format!("wgpu:{:x}\n", b.bits()),
            _ => format!("{}\n", r.name()),
        };
        let written = f.set_len(0).and_then(|()| f.rewind()).and_then(|()| f.write_all(line.as_bytes())).and_then(|()| f.sync_all());
        if let Err(e) = written {
            log::warn!("window: could not write {}: {e}", p.display());
        }
    }
    /// The window's renderer is up: empty the marker (it is never deleted, so every copy locks the
    /// same file; an empty one names no failed start) and (Windows) remember the renderer.
    pub fn started(&self, r: WindowRenderer) {
        self.disarm();
        if cfg!(windows) {
            Self::write(self.remembered(), r);
        }
    }
    /// Empty the marker this copy armed and unlock it, remembering no renderer: the next start
    /// reads no failed one.
    pub fn disarm(&self) {
        if let Some(f) = self.held().take() {
            Self::clear(&f, self.marker());
            let _ = f.unlock();
        }
    }
    /// Whether this copy armed the marker and the start has not come up.
    pub fn armed(&self) -> bool {
        self.held().is_some()
    }
    /// Hand the marker on: keep the file, drop the lock, so the copy started next reads it as the
    /// failed start (this copy is still alive, and would otherwise look like a start in flight).
    fn release_for_relaunch(&self) {
        if let Some(f) = self.held().take() {
            let _ = f.unlock();
        }
    }
}

/// The renderer for this start: see the module docs.
pub fn choose(files: &Files, compose_window: bool) -> Chosen {
    let forced =
        backend::forced_window_renderer(std::env::var("LIGHTCRAFT_GPU_BACKEND").ok().as_deref(), std::env::var("WGPU_BACKEND").ok().as_deref());
    choose_for_platform(files, compose_window, forced, backend::window_backends(), std::env::consts::OS)
}

fn choose_for_platform(files: &Files, compose_window: bool, forced: Option<WindowRenderer>, default: Backends, os: &str) -> Chosen {
    let failed = files.take_failed();
    let remembered = if os == "windows" { Files::read(files.remembered()) } else { None };
    let compiled = wgpu::Instance::enabled_backend_features();
    let order = backend::window_renderer_order(forced, remembered, failed, os, compiled, true);
    let mut problems = Vec::new();
    let chosen = if os == "windows" {
        pick_probed(files, &order, &mut problems, compose_window)
    } else if forced == Some(WindowRenderer::Glow) || (forced.is_none() && failed.is_some_and(|f| f != WindowRenderer::Glow)) {
        // elsewhere eframe's own wgpu set-up stays the default; glow after a failed start
        Some((WindowRenderer::Glow, None))
    } else {
        Some((WindowRenderer::Wgpu(default), None))
    };
    let (which, existing) = chosen.unwrap_or((WindowRenderer::Glow, None));
    let notice = user_notice(failed, forced, &problems, which);
    log::info!("window: renderer {} (order {:?})", which.name(), order.iter().map(|r| r.name()).collect::<Vec<_>>());
    let mut wgpu_options = base_options();
    let renderer = match (which, existing) {
        (WindowRenderer::Glow, _) => eframe::Renderer::Glow,
        (WindowRenderer::Wgpu(_), Some(e)) => {
            wgpu_options.wgpu_setup = WgpuSetup::Existing(e);
            eframe::Renderer::Wgpu
        }
        (WindowRenderer::Wgpu(b), None) => {
            if let WgpuSetup::CreateNew(n) = &mut wgpu_options.wgpu_setup {
                n.instance_descriptor.backends = b;
            }
            eframe::Renderer::Wgpu
        }
    };
    Chosen { renderer, wgpu_options, which, notice }
}

/// What to tell the user about the window's renderer. A renderer that failed its probe is skipped
/// silently (it is logged, and the one that worked is remembered): the app works, so a pop-up with
/// wgpu's error only alarms (#1624). Shown: the last start died, or the forced renderer failed.
fn user_notice(failed: Option<WindowRenderer>, forced: Option<WindowRenderer>, problems: &[String], which: WindowRenderer) -> Option<String> {
    let mut notice = failed.map(|f| format!("The window could not start with its {} renderer last time.", f.name()));
    if forced.is_some() && !problems.is_empty() {
        notice = Some(format!("{} {}", notice.unwrap_or_default(), problems.join(" ")).trim().to_string());
    }
    notice.map(|n| {
        format!(
            "{n} {app} now draws its window with {}. To choose another, start {app} with {var}=dx12, vulkan, gl or glow \
             (see docs/gpu-pipeline.md → Troubleshooting).",
            which.name(),
            app = "LightCraft",
            var = "LIGHTCRAFT_GPU_BACKEND",
        )
    })
}

/// eframe's defaults with the app's backends and DX12 shader compiler (issues #136, #471).
///
/// Taken from `NativeOptions::default()`, whose surface is egui-wgpu's `LOW_LATENCY` (one frame in
/// flight; two drawables on Metal). `WgpuConfiguration::default()` is `HIGH_THROUGHPUT` instead (two
/// frames queued, three drawables): every drag, slider and crop handle reached the screen a frame
/// later than eframe's default. Live window resizing still gets three drawables from egui-wgpu.
pub fn base_options() -> WgpuConfiguration {
    let mut c = eframe::NativeOptions::default().wgpu_options;
    if let WgpuSetup::CreateNew(n) = &mut c.wgpu_setup {
        n.instance_descriptor.backends = backend::window_backends();
        n.instance_descriptor.backend_options = backend::backend_options();
        // no indirect-call validation pipeline: Intel Metal fails to compile it and the window never opens (#250)
        n.instance_descriptor.flags = backend::instance_flags_from_env(n.instance_descriptor.flags);
        // the GPU renderer may run on this device (`adopt_window_device`): it needs the adapter's
        // buffer limits (a 24 MP photo is a 275 MiB buffer), not wgpu's defaults
        let default = n.device_descriptor.clone();
        n.device_descriptor = std::sync::Arc::new(move |adapter| {
            if adapter.get_info().backend == wgpu::Backend::Gl {
                return default(adapter);
            }
            wgpu::DeviceDescriptor { label: Some("lightcraft window"), required_limits: adapter.limits(), ..Default::default() }
        });
    }
    c
}

/// The first renderer of `order` that probes cleanly (glow is taken without a probe).
fn pick_probed(
    files: &Files,
    order: &[WindowRenderer],
    problems: &mut Vec<String>,
    compose_window: bool,
) -> Option<(WindowRenderer, Option<WgpuSetupExisting>)> {
    for &r in order {
        match r {
            WindowRenderer::Glow => return Some((r, None)),
            WindowRenderer::Wgpu(b) => {
                // name the renderer being probed before the crash-prone device
                // creation and egui pipeline compile: if the driver kills the
                // start, the marker survives so the next launch tries it last
                files.arm(r);
                let probed = std::panic::catch_unwind(|| probe(b, compose_window)).unwrap_or_else(|_| Err("panicked".into()));
                match probed {
                    Ok(e) => return Some((r, Some(e))),
                    Err(e) => {
                        log::error!("window: the {} renderer failed: {e}", r.name());
                        problems.push(format!("The {} renderer failed ({e}).", r.name()));
                    }
                }
            }
        }
    }
    None
}

/// Create a device on `backends` and build egui's pipeline on it; any wgpu error is returned.
fn probe(backends: Backends, compose_window: bool) -> Result<WgpuSetupExisting, String> {
    let desc = wgpu::InstanceDescriptor {
        backends,
        flags: backend::instance_flags_from_env(wgpu::InstanceFlags::from_build_config().with_env()),
        backend_options: presentation_options(backends, compose_window),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    };
    let (instance, adapter) = backend::instance_and_adapter(desc, |instance| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance),
            ..Default::default()
        }))
        .map_err(|e| format!("no adapter: {e}"))
    })?;
    // (not GL: the adapter's own limits, which the GPU renderer needs when it adopts this device)
    let base = if adapter.get_info().backend == wgpu::Backend::Gl { wgpu::Limits::downlevel_webgl2_defaults() } else { adapter.limits() };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("egui wgpu device"),
        // (GL takes the conservative defaults for everything else, whose 2048 is too small for a window)
        required_limits: wgpu::Limits { max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d, ..base },
        ..Default::default()
    }))
    .map_err(|e| format!("{}: no device: {e}", adapter.get_info().name))?;
    install_error_handler(&device);
    check_pipeline(&device, |d| {
        drop(eframe::egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Bgra8Unorm, eframe::egui_wgpu::RendererOptions::default()));
    })?;
    Ok(WgpuSetupExisting { instance, adapter, device, queue })
}

/// wgpu's default handler for errors outside an error scope panics ("Handling wgpu errors as
/// fatal by default"). Log them until the compute renderer adopts the device.
pub fn install_error_handler(device: &wgpu::Device) {
    device.on_uncaptured_error(std::sync::Arc::new(|e| log::error!("window: wgpu error: {e}")));
}

/// Watches the window's own device from its first frame on (issue #6901). wgpu counts an
/// out-of-memory error while it records a frame (DX12's `GraphicsCommandList::close`) as a lost
/// device; egui-wgpu then logs "Dropped frame with error: Validation" for every later frame and
/// nothing panics, so the window stayed blank, forever. The host asks [`Self::check`] each pass,
/// before the app's logic, and closes the window on a lost device; what happens next is
/// [`after_loss`]'s decision. It tells [`Self::painting`] about each pass that builds a frame, so
/// the start marker covers the first frame, and [`Self::handoff`] when a frame's last pass is built
/// and goes to the painter. Clones share one state.
#[derive(Clone, Default)]
pub struct WindowWatch(std::sync::Arc<WatchState>);

#[derive(Default)]
struct WatchState {
    lost: Mutex<Option<Lost>>,
    /// Passes that built a frame ([`WindowWatch::painting`]).
    painted: std::sync::atomic::AtomicU32,
    /// The thread that runs the passes and the painter (the first to call [`WindowWatch::painting`]).
    ui_thread: std::sync::OnceLock<std::thread::ThreadId>,
    /// The first frame was built, all its passes, and handed to the painter
    /// ([`WindowWatch::handoff`]): the one place that says so.
    handed: std::sync::atomic::AtomicBool,
    /// The first frame was handed to the painter and the painter returned from it on a working
    /// device: seen by the next check ([`WindowWatch::check`]).
    presented: std::sync::atomic::AtomicBool,
    /// [`Paint::FirstDrawn`] was told.
    drawn_told: std::sync::atomic::AtomicBool,
    lost_before_first_frame: std::sync::atomic::AtomicBool,
    closing: std::sync::atomic::AtomicBool,
    unsaved: Mutex<Unsaved>,
}

#[derive(Default)]
struct Unsaved {
    /// What the last library save on the way out left only in memory.
    last_save: Option<String>,
    /// The library save cannot recover text the edit commands refused.
    refused_edit: Option<String>,
    /// File work still in flight at the exit deadline, independently of the catalog save.
    unfinished_trash: Option<String>,
}

/// A recorded loss of the window's device.
struct Lost {
    reason: String,
    /// When it was heard: a loss soon after a GPU-loss restart is measured to here, not to the end
    /// of the exit work that follows it.
    at: Instant,
    /// Lost before the first frame was presented. Decided when the loss is heard: wgpu calls the
    /// lost callback on the thread whose submit failed. Before the first frame was handed to the
    /// painter ([`WindowWatch::handoff`]), while it is still built, a loss on any thread is a
    /// failed start. After that, one heard on the UI thread before the next check came from
    /// painting the first frame (the DX12 case), and one heard on another thread (the photo
    /// renderer's poll) came while the window waited with that frame.
    first_frame: bool,
}

/// What the host does in this pass, before the app's logic ([`WindowWatch::check`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Run the app as usual.
    Run,
    /// The device is lost: close the window (the app's own logic is not run; it could keep the
    /// window open behind a question nobody can see).
    Lost,
    /// Closing after a loss: nothing more to do.
    Closing,
}

/// A pass that builds a frame, as [`WindowWatch::painting`] counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    /// The first pass of the first frame: the start marker covers it from here.
    First,
    /// The first frame was painted on a device that still works: the start is done.
    FirstDrawn,
    /// Any later pass (which changes nothing).
    Later,
}

/// Why the window stopped when its device was lost: `first_frame`, before its first frame was
/// painted.
pub fn lost_window_stop(first_frame: bool) -> &'static str {
    if first_frame {
        "its window could not draw its first frame (the GPU device was lost)"
    } else {
        "its window stopped drawing (the GPU device was lost)"
    }
}

/// What is known when the window's device was lost, for [`after_loss`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Loss {
    /// Lost before the first frame was presented: the renderer failed to start.
    pub first_frame: bool,
    /// The person asked to quit and did not take it back ([`crate::quit_intent::QuitIntent`]),
    /// whether the window read it or not.
    pub quit: bool,
    /// Text edits were refused or changes remain unwritten after the final library save
    /// ([`WindowWatch::unsaved`]). Stop and show the unsaved changes.
    pub unsaved: bool,
    /// Lost again soon after a restart made for a lost GPU ([`crate::gpu_crash::lost_again_too_soon`],
    /// measured to when this loss was heard).
    pub too_soon: bool,
    /// A `--memory` session: nothing is recorded, and it is not restarted.
    pub in_memory: bool,
    /// Files wait to be imported (launch files at the library chooser, Finder opens): a restart,
    /// which opens a library and is handed no Finder opens, would drop them.
    pub held_for_restart: bool,
    /// Files wait that a renderer retry could not hand on either: it is handed the launch
    /// arguments and the Finder opens it is given, not files the app took from them already.
    pub held_for_retry: bool,
}

/// What happens after the window closed on a lost device. The one place that decides it, for
/// every platform and both ways out (the window closed, or the renderer panicked first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterLoss {
    /// Try the next renderer at once ([`relaunch_after_failure`]); when it is not started (too
    /// many tries), the steps below follow.
    pub next_renderer: bool,
    /// The person asked to quit and there are no unsaved changes to report.
    pub quiet: bool,
    /// Start again on the CPU ([`crate::gpu_crash::restart_after_gpu_lost`]); otherwise, or when
    /// that is not started, the "LightCraft stopped" message says why.
    pub restart: bool,
}

/// Decide what happens after the window's device was lost (issue #6901). A quit is obeyed before
/// anything else; a loss right after a GPU-loss restart starts nothing again (the device dies as
/// fast as it comes up, and the message is the better ending), whichever way it would start.
/// Changes that could not be saved start nothing either: a new copy would open the library
/// without them; the message says so, even after a quit (the close would have asked).
pub fn after_loss(loss: Loss) -> AfterLoss {
    let may_start = !loss.quit && !loss.too_soon && !loss.unsaved;
    AfterLoss {
        next_renderer: may_start && loss.first_frame && !loss.held_for_retry,
        quiet: loss.quit && !loss.unsaved,
        restart: may_start && !loss.in_memory && !loss.held_for_restart,
    }
}

impl WindowWatch {
    /// Record a loss of the window's device. Every reason counts: while the window is open,
    /// `Destroyed` can come from polling an already invalid device after its queue drained.
    pub fn record_loss(&self, reason: wgpu::DeviceLostReason, message: &str) {
        let off_ui_thread = self.0.ui_thread.get().is_some_and(|t| *t != std::thread::current().id());
        self.record(reason, message, off_ui_thread);
    }

    /// [`Self::record_loss`], heard on the UI thread or not.
    fn record(&self, reason: wgpu::DeviceLostReason, message: &str, off_ui_thread: bool) {
        self.record_before_report(reason, message, off_ui_thread, || {
            log::error!("window: the window's GPU device was lost ({reason:?}): {message}");
        });
    }

    fn record_before_report(&self, reason: wgpu::DeviceLostReason, message: &str, off_ui_thread: bool, report: impl FnOnce()) {
        use std::sync::atomic::Ordering::Relaxed;
        let at = Instant::now();
        let s = &self.0;
        let first_frame = !s.presented.load(Relaxed) && !(s.handed.load(Relaxed) && off_ui_thread);
        {
            let mut lost = s.lost.lock().unwrap_or_else(PoisonError::into_inner);
            if lost.is_none() {
                let reason = if message.is_empty() { format!("device lost ({reason:?})") } else { format!("device lost ({reason:?}): {message}") };
                *lost = Some(Lost { reason, at, first_frame });
            }
        }
        report();
    }

    /// Be told when the window's device is lost. The host owns the device's one lost callback:
    /// set through egui-wgpu, so its painter knows too (it then keeps the surfaces of the lost
    /// device instead of dropping them, which Vulkan can fault on), and passed on to the photo
    /// renderer, which sets none on the window's device when it adopts it. wgpu only stores a
    /// callback when it is set. Read egui-wgpu's flag after installing the callback so a loss
    /// recorded by the previous callback still counts. Otherwise poll once: wgpu can deliver
    /// `Destroyed` for an already lost, idle device, even one handed to egui-wgpu without a
    /// previous callback (the Windows probe). A later loss can also be found by the photo
    /// renderer's poll ([`Self::check`]).
    pub fn install(&self, rs: &eframe::egui_wgpu::RenderState, ctx: egui::Context) -> lightcraft_engine::gpu::WindowDeviceLoss {
        let watch = self.clone();
        let loss = lightcraft_engine::gpu::WindowDeviceLoss::default();
        let photo_device_loss = loss.clone();
        rs.set_device_lost_callback(move |reason, message| {
            let off_ui_thread = watch.0.ui_thread.get().is_some_and(|t| *t != std::thread::current().id());
            watch.record_before_report(reason, &message, off_ui_thread, || {
                photo_device_loss.record(&format!("{reason:?}"), &message);
                ctx.request_repaint();
                log::error!("window: the window's GPU device was lost ({reason:?}): {message}");
            });
        });
        if rs.is_device_lost() {
            self.record_loss(wgpu::DeviceLostReason::Unknown, "lost before the window's watch was set");
        } else if let Err(e) = rs.device.poll(wgpu::PollType::Poll) {
            log::warn!("window: could not poll the window's device: {e}");
        }
        loss
    }

    /// Called once per pass before the app's logic; `renderer_lost`: the photo renderer runs on
    /// the window's device and saw it lost (a failed poll, which no callback reports). A working
    /// device at any check after the first frame was handed to the painter (a later frame's) means
    /// the painter presented it.
    pub fn check(&self, renderer_lost: bool) -> Check {
        use std::sync::atomic::Ordering::Relaxed;
        let s = &self.0;
        if s.closing.load(Relaxed) {
            return Check::Closing;
        }
        // (the photo renderer's poll found it, on a thread of its own)
        if renderer_lost && s.lost.lock().unwrap_or_else(PoisonError::into_inner).is_none() {
            self.record(wgpu::DeviceLostReason::Unknown, "the photo renderer found the window's device lost", true);
        }
        if let Some(first_frame) = self.lost() {
            s.lost_before_first_frame.store(first_frame, Relaxed);
            s.closing.store(true, Relaxed);
            return Check::Lost;
        }
        if s.handed.load(Relaxed) {
            s.presented.store(true, Relaxed);
        }
        Check::Run
    }

    /// Called as each pass that builds a frame begins (not in the logic-only passes of a
    /// minimised window), after [`Self::check`]. The first starts the first frame; once a check
    /// found the first frame presented on a working device, the start came up.
    pub fn painting(&self) -> Paint {
        use std::sync::atomic::Ordering::Relaxed;
        let s = &self.0;
        let _ = s.ui_thread.set(std::thread::current().id());
        if s.painted.fetch_add(1, Relaxed) == 0 {
            Paint::First
        } else if s.presented.load(Relaxed) && !s.drawn_told.swap(true, Relaxed) {
            Paint::FirstDrawn
        } else {
            Paint::Later
        }
    }

    /// Called as each pass that builds a frame ends, its UI built; `discarded`: egui runs another
    /// pass of the same frame (`Context::will_discard`), so this one is not painted. Otherwise the
    /// frame goes to the painter: the one place that decides the first frame was handed over. A
    /// loss before then, while the frame is built, on any thread, is a failed start. The painter
    /// has not drawn it yet: a loss heard on another thread while it draws counts as a loss while
    /// running (the next start renders on the CPU, so it still comes up).
    pub fn handoff(&self, discarded: bool) {
        if !discarded {
            self.0.handed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The window was closed because its device was lost; `true` when no frame had been presented.
    pub fn closed_on_loss(&self) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        self.0.closing.load(Relaxed).then(|| self.0.lost_before_first_frame.load(Relaxed))
    }

    /// The window's device was lost: the window is closing on it ([`Self::closed_on_loss`]), or
    /// the loss was recorded and the renderer panicked before the next [`Self::check`] saw it.
    /// `true` when no frame had been presented when the loss was heard.
    pub fn lost(&self) -> Option<bool> {
        self.0.lost.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|l| l.first_frame)
    }

    /// A recognized lost-device panic on the UI thread can precede the callback. Until the
    /// first presentation is confirmed, that panic is a failed start, even after handoff.
    pub fn loss_on_panic(&self, reports_loss: bool) -> Option<bool> {
        self.lost().or_else(|| reports_loss.then(|| !self.0.presented.load(std::sync::atomic::Ordering::Relaxed)))
    }

    /// Why the device was lost, when the callback said.
    pub fn reason(&self) -> Option<String> {
        self.0.lost.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|l| l.reason.clone())
    }

    /// How long after `started` the loss was heard (`None`: no loss recorded).
    pub fn lost_after(&self, started: Instant) -> Option<Duration> {
        self.0.lost.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|l| l.at.saturating_duration_since(started))
    }

    /// What the last library save left only in memory (`None` when that save succeeded).
    /// The final catalog verdict replaces the earlier one. If the app panics during the save,
    /// the pending save counts as unsaved ([`Loss::unsaved`]).
    pub fn last_save(&self, unsaved: Option<String>) {
        self.0.unsaved.lock().unwrap_or_else(PoisonError::into_inner).last_save = unsaved;
    }

    /// A text save still running or refused is reported independently of the library save.
    pub fn text_save(&self, message: Option<String>) {
        self.0.unsaved.lock().unwrap_or_else(PoisonError::into_inner).refused_edit = message;
    }

    /// Keep unfinished Trash work visible even if the catalog's final save succeeds.
    pub fn unfinished_trash(&self, message: Option<String>) {
        self.0.unsaved.lock().unwrap_or_else(PoisonError::into_inner).unfinished_trash = message;
    }

    /// The changes and file work the app could not finish.
    pub fn unsaved(&self) -> Option<String> {
        let unsaved = self.0.unsaved.lock().unwrap_or_else(PoisonError::into_inner);
        [&unsaved.last_save, &unsaved.refused_edit, &unsaved.unfinished_trash]
            .into_iter()
            .filter_map(|message| message.clone())
            .reduce(|messages, message| format!("{messages}\n{message}"))
    }
}

/// Run `build` inside validation, internal and out-of-memory error scopes: the first error is
/// returned instead of reaching the uncaptured-error handler.
pub fn check_pipeline(device: &wgpu::Device, build: impl FnOnce(&wgpu::Device)) -> Result<(), String> {
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    build(device);
    let errors = [pollster::block_on(validation.pop()), pollster::block_on(internal.pop()), pollster::block_on(oom.pop())];
    match errors.into_iter().flatten().next() {
        Some(e) => Err(e.to_string()),
        None => Ok(()),
    }
}

/// The start failed (error or panic) before the window's renderer came up: start the app again,
/// which then tries the next renderer. `false`: not relaunched (it came up, nothing written to
/// disk, or the retries are used up). `before_spawn` runs once the decision to retry is made and
/// before the new process exists, so a resource the new process must own (the Nightly session
/// lease) is released first. `cpu_only` keeps GPU compute off in the new process: this start
/// turned it off for a crash or loss marker it removed, or a relaunch had set `LIGHTCRAFT_GPU=0`
/// for it (which this process's children no longer inherit, so the retry sets it again). The new
/// process gets `LIGHTCRAFT_GPU=0` unless the user's own off value is already in the environment,
/// which is left as it is. If this start was itself a GPU-loss restart, the retry carries that
/// marker forward so the window that comes up still shows the reset notice and keeps the
/// repeat-loss guard. `finder_paths` are transferred on stdin without changing `args`.
pub fn relaunch_after_failure(
    files: &Files,
    args: &[std::ffi::OsString],
    finder_paths: &[String],
    cpu_only: bool,
    before_spawn: impl FnOnce(),
) -> bool {
    if !files.armed() {
        return false;
    }
    // this start failed: the marker now belongs to the next one (relaunched, or started later while
    // this copy shows its error), and a lock still held here would hide it from that one
    files.release_for_relaunch();
    log::warn!("window: the renderer failed to start; starting again with the next one");
    respawn(args, RespawnReason::RendererFailure, finder_paths, cpu_only, before_spawn)
}

/// The window stopped on a lost GPU device (issue #1337): start the app again with `args`, which
/// renders on the CPU. Counts against the same bound as [`relaunch_after_failure`], so a device
/// that keeps dying ends in the dialog, not a loop. `false`: not relaunched.
/// `cpu_only` keeps GPU compute off in the new process (it gets `LIGHTCRAFT_GPU=0`, unless the
/// user's own off value is already set and is left as it is), for when the loss could not be
/// recorded in the settings folder.
pub fn relaunch_after_gpu_lost(args: Vec<std::ffi::OsString>, cpu_only: bool, before_spawn: impl FnOnce()) -> bool {
    log::warn!("window: the GPU device was lost; starting again");
    respawn(&args, RespawnReason::GpuLost, &[], cpu_only, before_spawn)
}

/// Set on the process [`relaunch_after_gpu_lost`] starts (and on a renderer retry of it), so it can
/// say why it restarted.
const GPU_LOST_VAR: &str = "LIGHTCRAFT_GPU_LOST_RESTART";
/// Set alongside `LIGHTCRAFT_GPU=0` when a relaunch turned GPU compute off itself, so child
/// processes drop the relaunch's `LIGHTCRAFT_GPU` while a user's own `LIGHTCRAFT_GPU=0` stays.
const RELAUNCH_CPU_ONLY_VAR: &str = "LIGHTCRAFT_GPU_RELAUNCH_CPU_ONLY";
/// Environment variable that disables GPU compute for the process (`lightcraft-gpu`).
const GPU_VAR: &str = "LIGHTCRAFT_GPU";

/// One-shot environment markers carried across an automatic relaunch, read once at start-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelaunchEnv {
    /// This start is part of a GPU-loss restart chain: made by [`relaunch_after_gpu_lost`], or by a
    /// renderer retry of such a start.
    pub after_gpu_lost: bool,
    /// The relaunch itself set `LIGHTCRAFT_GPU=0`, so children must not inherit it.
    pub relaunch_set_gpu_off: bool,
}

impl RelaunchEnv {
    /// Decide this start's relaunch state from the raw environment values.
    ///
    /// `LIGHTCRAFT_GPU` is marked for stripping only when [`RELAUNCH_CPU_ONLY_VAR`] says the
    /// relaunch set it, never when a user set `LIGHTCRAFT_GPU=0` themselves.
    pub fn from_env(gpu_lost: Option<&str>, relaunch_cpu_only: Option<&str>) -> Self {
        Self { after_gpu_lost: gpu_lost == Some("1"), relaunch_set_gpu_off: relaunch_cpu_only == Some("1") }
    }

    /// Environment variables this process must strip from child processes it spawns.
    pub fn vars_to_strip(self) -> &'static [&'static str] {
        if self.relaunch_set_gpu_off {
            &[GPU_LOST_VAR, RELAUNCH_CPU_ONLY_VAR, RETRY_VAR, FINDER_STDIN_VAR, GPU_VAR]
        } else {
            &[GPU_LOST_VAR, RELAUNCH_CPU_ONLY_VAR, RETRY_VAR, FINDER_STDIN_VAR]
        }
    }

    /// Strip one-shot relaunch variables from `cmd` before spawning a child process.
    pub fn strip_from(self, cmd: &mut std::process::Command) {
        for var in self.vars_to_strip() {
            cmd.env_remove(var);
        }
    }
}

static RELAUNCH_ENV: std::sync::OnceLock<RelaunchEnv> = std::sync::OnceLock::new();

/// Read the one-shot relaunch environment markers once at start-up and store them for the rest of
/// the process. Later queries and child-process sanitizers use this cached decision.
pub fn init_relaunch_env() -> RelaunchEnv {
    *RELAUNCH_ENV.get_or_init(|| {
        let gpu_lost = std::env::var(GPU_LOST_VAR).ok();
        let cpu_only = std::env::var(RELAUNCH_CPU_ONLY_VAR).ok();
        RelaunchEnv::from_env(gpu_lost.as_deref(), cpu_only.as_deref())
    })
}

/// The cached relaunch markers from start-up (initialising them on first use if
/// [`init_relaunch_env`] has not run yet, e.g. in tests).
pub fn relaunch_env() -> RelaunchEnv {
    init_relaunch_env()
}

/// This start is part of a GPU-loss restart chain (see [`RelaunchEnv::after_gpu_lost`]).
pub fn relaunched_after_gpu_lost() -> bool {
    relaunch_env().after_gpu_lost
}

/// Strip one-shot relaunch variables from `cmd` so spawned children do not inherit them.
pub fn strip_relaunch_env(cmd: &mut std::process::Command) {
    relaunch_env().strip_from(cmd);
}

/// Matches `lightcraft_gpu::env_disabled`'s accepted off values for `LIGHTCRAFT_GPU`.
fn is_gpu_disabled_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
}

/// Why LightCraft is relaunching itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RespawnReason {
    /// Pre-app renderer startup failed: try the next renderer, carrying [`GPU_LOST_VAR`] forward
    /// when this start was itself a GPU-loss restart.
    RendererFailure,
    /// The running window lost its GPU device: mark the restart with [`GPU_LOST_VAR`].
    GpuLost,
}

/// Build the relaunch command: strip inherited one-shot markers first, then set the retry counter
/// and any markers needed for the new launch. A pre-app renderer retry after a GPU-loss restart
/// keeps [`GPU_LOST_VAR`] so the window that opens still shows the reset notice and keeps the
/// repeat-loss guard; an ordinary renderer retry does not. When the user already disabled GPU
/// compute via `LIGHTCRAFT_GPU`, leave that variable alone without setting
/// [`RELAUNCH_CPU_ONLY_VAR`] so later children keep the user's setting.
fn build_respawn_command(
    exe: &std::path::Path,
    args: &[std::ffi::OsString],
    tries: u32,
    current: RelaunchEnv,
    current_gpu_var: Option<&str>,
    reason: RespawnReason,
    cpu_only: bool,
) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    current.strip_from(&mut command);
    command.args(args).env(RETRY_VAR, (tries + 1).to_string());
    if reason == RespawnReason::GpuLost || current.after_gpu_lost {
        command.env(GPU_LOST_VAR, "1");
    }
    if cpu_only {
        let user_disabled_gpu = !current.relaunch_set_gpu_off && is_gpu_disabled_value(current_gpu_var);
        if !user_disabled_gpu {
            command.env(GPU_VAR, "0").env(RELAUNCH_CPU_ONLY_VAR, "1");
        }
    }
    command
}

fn retries() -> u32 {
    std::env::var(RETRY_VAR).ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn read_finder_retry_paths() -> serde_json::Result<Vec<String>> {
    if (1..=MAX_RETRIES).contains(&retries()) && std::env::var_os(FINDER_STDIN_VAR).is_some_and(|flag| flag == "1") {
        serde_json::from_reader(std::io::stdin().lock())
    } else {
        Ok(Vec::new())
    }
}

/// How long a retry that did not take the Finder paths has to show that it exited.
const EXIT_GRACE: Duration = Duration::from_secs(1);

fn spawn_with_finder_paths(command: &mut Command, paths: &[String]) -> std::io::Result<Child> {
    if paths.is_empty() {
        return command.spawn();
    }
    let mut child = command.env(FINDER_STDIN_VAR, "1").stdin(Stdio::piped()).spawn()?;
    let sent = child.stdin.take().ok_or_else(|| std::io::Error::other("missing Finder retry pipe")).and_then(|stdin| {
        let mut writer = std::io::BufWriter::new(stdin);
        serde_json::to_writer(&mut writer, paths)?;
        writer.flush()
    });
    // Dropping the writer signals EOF, including after a failed write. A live child can still start.
    if let Err(e) = sent {
        log::error!("window: could not transfer Finder opens to the renderer retry: {e}");
        // The pipe can break just before an exiting child can be reaped: give it a moment.
        let until = Instant::now() + EXIT_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Err(std::io::Error::other(format!("the retry ended ({status}) before reading the Finder opens"))),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                Ok(None) | Err(_) => break,
            }
        }
    }
    Ok(child)
}

/// Start this program again with `args`, counting the relaunch. `before_spawn` runs once the
/// decision is made and before the new process exists, so a resource the new process must own (the
/// Nightly session lease) is released first.
fn respawn(args: &[std::ffi::OsString], reason: RespawnReason, finder_paths: &[String], cpu_only: bool, before_spawn: impl FnOnce()) -> bool {
    let tries = retries();
    if tries >= MAX_RETRIES {
        log::error!("window: relaunched {tries} times already; not again");
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    before_spawn();
    let current_gpu_var = std::env::var(GPU_VAR).ok();
    let mut command = build_respawn_command(&exe, args, tries, relaunch_env(), current_gpu_var.as_deref(), reason, cpu_only);
    spawn_with_finder_paths(&mut command, finder_paths).map_err(|e| log::error!("window: could not start again: {e}")).is_ok()
}

/// Only DX12 windows use the compositor; fallback renderers retain their normal presentation.
/// Adapted from kmnkv1's PhotoCraft PR: https://github.com/storytold/photocraft/pull/7035.
pub fn composes_window(enabled: bool, renderer: WindowRenderer) -> bool {
    cfg!(target_os = "windows") && enabled && renderer == WindowRenderer::Wgpu(Backends::DX12)
}

/// Select DirectComposition for opted-in Windows DX12 windows, preserving
/// the default presentation options for other renderers.
fn presentation_options(backends: Backends, enabled: bool) -> wgpu::BackendOptions {
    let mut options = backend::backend_options();
    if composes_window(enabled, WindowRenderer::Wgpu(backends)) {
        options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    options
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("app-window-gpu-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Bytes in the marker, `None` when the file is gone (metadata, not a read: on Windows a held
    /// lock refuses reads).
    fn marker_len(f: &Files) -> Option<u64> {
        std::fs::metadata(f.marker().unwrap()).ok().map(|m| m.len())
    }

    /// The marker names the renderer being started; left behind by a copy that is gone, the next
    /// start reads it as the failed one (and clears it); a good start clears it and remembers
    /// the renderer (Windows).
    #[test]
    fn marker_records_the_failed_renderer() {
        let d = dir("marker");
        let f = Files::new(Some(d.clone()));
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        f.arm(dx);
        assert!(f.armed() && marker_len(&f) > Some(0));
        // the start died: the OS releases its lock, the marker stays (unlocked by hand: a sibling
        // test spawning a process can hold a copy of our descriptor, and a flock lasts while one is open)
        f.release_for_relaunch();
        drop(f);
        let next = Files::new(Some(d.clone()));
        assert_eq!(next.take_failed(), Some(dx));
        assert_eq!(marker_len(&next), Some(0), "taken: the marker is emptied, not deleted");
        assert_eq!(next.take_failed(), None);
        next.arm(WindowRenderer::Glow);
        next.started(WindowRenderer::Glow);
        assert!(!next.armed() && marker_len(&next) == Some(0));
        assert_eq!(Files::read(next.remembered()), cfg!(windows).then_some(WindowRenderer::Glow));
        // nothing written without a settings folder
        let none = Files::new(None);
        none.arm(dx);
        assert!(!none.armed() && !relaunch_after_failure(&none, &[], &[], false, || {}));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A start that failed for no renderer's fault is not held against the renderer: the next
    /// start reads no failed one, and nothing is remembered.
    #[test]
    fn the_linux_default_renderer_marker_selects_glow() {
        let backends = backend::default_window_backends("linux");
        let renderer = WindowRenderer::Wgpu(backends);
        let d = dir("linux-default");
        let files = Files::new(Some(d.clone()));
        assert_eq!(choose_for_platform(&files, false, None, backends, "linux").which, renderer);
        files.arm(renderer);
        drop(files);
        let next = Files::new(Some(d.clone()));
        assert_eq!(next.take_failed(), Some(renderer));
        next.arm(renderer);
        drop(next);
        let retry = Files::new(Some(d.clone()));
        assert_eq!(choose_for_platform(&retry, false, None, backends, "linux").which, WindowRenderer::Glow);
        assert_eq!(retry.take_failed(), None);
        std::fs::write(retry.marker().unwrap(), "wgpu\n").unwrap();
        assert_eq!(choose_for_platform(&retry, false, None, backends, "linux").which, WindowRenderer::Glow, "legacy marker");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_lost_device_panic_can_classify_the_first_frame_without_a_callback() {
        let (result, _) = crate::gpu_crash::catch_window_panic(|| panic!("called unwrap on an `Err` value: Lost"));
        let panic = result.unwrap_err();
        let reports_loss = crate::gpu_crash::lost_device_panic(panic.as_ref(), false).is_some();
        assert!(reports_loss);
        let watch = WindowWatch::default();
        watch.painting();
        watch.handoff(false);
        assert_eq!(watch.loss_on_panic(false), None);
        assert_eq!(watch.loss_on_panic(reports_loss), Some(true), "the first paint is still in progress");
        assert_eq!(watch.check(false), Check::Run);
        assert_eq!(watch.loss_on_panic(reports_loss), Some(false), "a frame has been presented");
        assert_eq!(watch.lost(), None, "no loss callback ran");

        let watch = WindowWatch::default();
        watch.painting();
        watch.handoff(false);
        let callback = watch.clone();
        std::thread::spawn(move || callback.record_loss(wgpu::DeviceLostReason::Unknown, "driver reset")).join().unwrap();
        assert_eq!(watch.loss_on_panic(reports_loss), Some(false), "retain the callback's off-thread classification");
    }

    #[test]
    fn a_disarmed_start_is_not_a_failed_one() {
        let d = dir("disarm-marker");
        let f = Files::new(Some(d.clone()));
        f.arm(WindowRenderer::Glow);
        f.disarm();
        assert!(!f.armed());
        assert_eq!(Files::new(Some(d.clone())).take_failed(), None);
        assert_eq!(Files::read(f.remembered()), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A second copy started on the same settings folder while the first is still starting finds
    /// the first's marker: that is a start in flight, not a failure. It leaves the marker (and
    /// the first's later clean start) alone, and writes none of its own.
    #[test]
    fn a_marker_of_a_live_copy_is_not_a_failure() {
        let d = dir("live-marker");
        let first = Files::new(Some(d.clone()));
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        first.arm(dx);
        let second = Files::new(Some(d.clone()));
        assert_eq!(second.take_failed(), None, "the first copy is still starting");
        assert!(marker_len(&second) > Some(0), "its marker is not cleared");
        second.arm(WindowRenderer::Glow);
        assert!(!second.armed(), "the second copy does not take over the first's marker");
        second.started(WindowRenderer::Glow);
        assert!(marker_len(&second) > Some(0), "nor does its start clear it");
        first.started(dx);
        assert_eq!(marker_len(&first), Some(0));
        assert_eq!(Files::new(Some(d.clone())).take_failed(), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The relaunch after a failed start hands the marker on while the failed copy is still alive:
    /// the copy it starts reads the failed renderer from it.
    #[test]
    fn the_relaunched_copy_reads_the_marker_of_its_failed_parent() {
        let d = dir("relaunch-marker");
        let parent = Files::new(Some(d.clone()));
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        parent.arm(dx);
        parent.release_for_relaunch();
        assert!(!parent.armed());
        assert_eq!(Files::new(Some(d.clone())).take_failed(), Some(dx));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A marker that can be read but not written (its permissions changed, a settings folder
    /// copied from another account) still names the failed start: the next start does not retry
    /// the renderer that died.
    #[test]
    fn a_read_only_marker_still_names_the_failed_start() {
        let d = dir("read-only-marker");
        let first = Files::new(Some(d.clone()));
        let metal = WindowRenderer::Wgpu(Backends::METAL);
        first.arm(metal);
        first.release_for_relaunch();
        drop(first);
        let path = d.join("window-init.marker");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        assert_eq!(Files::new(Some(d.clone())).take_failed(), Some(metal));
        if let Ok(m) = std::fs::metadata(&path) {
            let mut perms = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&path, perms);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// #6901: a device lost before the first frame was presented is a failed start; one lost later
    /// is a loss while running. A `Destroyed` report (a device lost before its callback was set)
    /// is a loss too, and logic-only passes (a minimised window) paint no frame.
    #[test]
    fn a_lost_window_device_is_told_from_a_failed_start() {
        let first = WindowWatch::default();
        assert_eq!(first.check(false), Check::Run, "a logic-only pass");
        assert_eq!(first.check(false), Check::Run, "and another: nothing painted yet");
        assert_eq!(first.painting(), Paint::First);
        first.handoff(true);
        assert_eq!(first.check(false), Check::Run, "a second pass of the first frame");
        assert_eq!(first.painting(), Paint::Later, "not painted yet");
        first.record_loss(wgpu::DeviceLostReason::Unknown, "GraphicsCommandList::close failed: out of memory");
        assert_eq!(first.check(false), Check::Lost);
        assert_eq!(first.closed_on_loss(), Some(true), "no frame was presented");
        assert_eq!(first.check(false), Check::Closing, "the close is asked for once");
        assert!(first.reason().is_some_and(|r| r.contains("out of memory")));

        let later = WindowWatch::default();
        assert_eq!(later.painting(), Paint::First);
        later.handoff(false);
        assert_eq!(later.check(false), Check::Run);
        assert_eq!(later.painting(), Paint::FirstDrawn);
        later.handoff(false);
        assert_eq!(later.painting(), Paint::Later);
        assert_eq!(later.closed_on_loss(), None);
        // the photo renderer runs on the window's device and its poll found it lost
        assert_eq!(later.check(true), Check::Lost);
        assert_eq!(later.closed_on_loss(), Some(false), "a frame was presented");

        // lost while the first frame was painted, and the renderer panicked before the next check
        let unchecked = WindowWatch::default();
        assert_eq!(unchecked.painting(), Paint::First);
        unchecked.handoff(false);
        assert_eq!(unchecked.lost(), None, "nothing lost");
        unchecked.record_loss(wgpu::DeviceLostReason::Unknown, "out of memory");
        assert_eq!(unchecked.closed_on_loss(), None, "not checked yet");
        assert_eq!(unchecked.lost(), Some(true), "lost on the first frame");
        assert_eq!(later.lost(), later.closed_on_loss(), "a closing window keeps how it closed");
        assert_eq!(first.lost(), Some(true));

        let before_watch = WindowWatch::default();
        before_watch.record_loss(wgpu::DeviceLostReason::Destroyed, "");
        assert_eq!(before_watch.check(false), Check::Lost);
        assert_eq!(before_watch.closed_on_loss(), Some(true));
    }

    /// #6901: one frame presented, then the device lost while the window waits, before the next
    /// frame's first pass: heard on another thread (the photo renderer's poll, a driver reset),
    /// that is a loss while running, not a failed start. Heard on the UI thread before then, it
    /// came from painting the first frame.
    #[test]
    fn a_loss_after_one_presented_frame_is_not_a_failed_start() {
        for (heard_on_ui_thread, failed_start) in [(false, false), (true, true)] {
            let watch = WindowWatch::default();
            assert_eq!(watch.check(false), Check::Run);
            assert_eq!(watch.painting(), Paint::First);
            watch.handoff(false);
            if heard_on_ui_thread {
                watch.record_loss(wgpu::DeviceLostReason::Unknown, "out of memory");
            } else {
                let w = watch.clone();
                std::thread::spawn(move || w.record_loss(wgpu::DeviceLostReason::Unknown, "driver reset")).join().unwrap();
            }
            assert_eq!(watch.check(false), Check::Lost, "the next frame's first pass");
            assert_eq!(watch.closed_on_loss(), Some(failed_start), "heard on the UI thread: {heard_on_ui_thread}");
        }
        // the photo renderer's poll, seen through its flag on the UI thread
        let polled = WindowWatch::default();
        assert_eq!(polled.painting(), Paint::First);
        polled.handoff(false);
        assert_eq!(polled.check(true), Check::Lost);
        assert_eq!(polled.closed_on_loss(), Some(false));
    }

    /// #6901: until the first frame's last pass is built and handed to the painter, a loss is a
    /// failed start on any thread: while its UI is built, and between its passes (a pass asked to
    /// be discarded is not painted). Only the handoff makes another thread's loss a running one.
    #[test]
    fn a_loss_while_the_first_frame_is_built_is_a_failed_start() {
        let off_thread = |watch: &WindowWatch| {
            let w = watch.clone();
            std::thread::spawn(move || w.record_loss(wgpu::DeviceLostReason::Unknown, "driver reset")).join().unwrap();
        };
        // during the first pass's UI
        let building = WindowWatch::default();
        assert_eq!(building.check(false), Check::Run);
        assert_eq!(building.painting(), Paint::First);
        off_thread(&building);
        assert_eq!(building.lost(), Some(true), "lost while the UI was built");
        // after a discarded first pass, during the pass that is painted
        let second_pass = WindowWatch::default();
        assert_eq!(second_pass.painting(), Paint::First);
        second_pass.handoff(true);
        assert_eq!(second_pass.check(false), Check::Run);
        assert_eq!(second_pass.painting(), Paint::Later);
        off_thread(&second_pass);
        assert_eq!(second_pass.lost(), Some(true), "the frame was not handed over yet");
        // once handed over: a running loss
        let handed = WindowWatch::default();
        assert_eq!(handed.painting(), Paint::First);
        handed.handoff(true);
        assert_eq!(handed.painting(), Paint::Later);
        handed.handoff(false);
        off_thread(&handed);
        assert_eq!(handed.lost(), Some(false), "handed to the painter");
    }

    #[test]
    fn first_frame_loss_is_recorded_before_reporting_can_block() {
        let watch = WindowWatch::default();
        assert_eq!(watch.painting(), Paint::First);
        std::thread::scope(|scope| {
            let (reporting, entered) = std::sync::mpsc::channel();
            let (release, resume) = std::sync::mpsc::channel();
            let recording = watch.clone();
            scope.spawn(move || {
                recording.record_before_report(wgpu::DeviceLostReason::Unknown, "driver reset", true, || {
                    reporting.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(30)).unwrap();
                });
            });
            entered.recv_timeout(Duration::from_secs(30)).unwrap();
            let handoff_at = Instant::now();
            watch.handoff(false);
            let heard = watch.lost();
            let at = watch.0.lost.lock().unwrap().as_ref().map(|lost| lost.at);
            release.send(()).unwrap();
            assert_eq!(heard, Some(true));
            assert!(at.is_some_and(|at| at <= handoff_at));
        });
    }

    /// #6901: when the loss was heard, not when the exit work after it ended.
    #[test]
    fn a_loss_is_timed_when_it_is_heard() {
        let watch = WindowWatch::default();
        let started = Instant::now();
        assert_eq!(watch.lost_after(started), None);
        watch.record_loss(wgpu::DeviceLostReason::Unknown, "lost");
        let heard = watch.lost_after(started).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(watch.lost_after(started).unwrap() == heard, "fixed when heard");
        assert!(heard < started.elapsed(), "before the work after it");
    }

    /// #6901: what happens after a loss, case by case. A quit wins; a loss right after a GPU-loss
    /// restart starts nothing; a failed start tries the next renderer unless files would be lost.
    #[test]
    fn what_happens_after_a_loss() {
        let base = Loss::default();
        let first = Loss { first_frame: true, ..base };
        #[rustfmt::skip]
        let cases = [
            // (case, next renderer, quiet, restart)
            ("running", base, false, false, true),
            ("first frame", first, true, false, true),
            ("quit while running", Loss { quit: true, ..base }, false, true, false),
            ("quit on the first frame", Loss { quit: true, ..first }, false, true, false),
            ("too soon while running", Loss { too_soon: true, ..base }, false, false, false),
            ("too soon on the first frame", Loss { too_soon: true, ..first }, false, false, false),
            ("quit and too soon", Loss { quit: true, too_soon: true, ..first }, false, true, false),
            ("in memory", Loss { in_memory: true, ..base }, false, false, false),
            ("in memory, first frame", Loss { in_memory: true, ..first }, true, false, false),
            ("files at the chooser", Loss { held_for_restart: true, ..base }, false, false, false),
            ("files at the chooser, first frame", Loss { held_for_restart: true, ..first }, true, false, false),
            ("files the app took, first frame", Loss { held_for_restart: true, held_for_retry: true, ..first }, false, false, false),
            ("unsaved while running", Loss { unsaved: true, ..base }, false, false, false),
            ("unsaved on the first frame", Loss { unsaved: true, ..first }, false, false, false),
            ("unsaved and quit", Loss { unsaved: true, quit: true, ..base }, false, false, false),
        ];
        for (case, loss, next_renderer, quiet, restart) in cases {
            assert_eq!(after_loss(loss), AfterLoss { next_renderer, quiet, restart }, "{case}");
        }
    }

    /// #1624: a renderer skipped by the probe (DX12 → Vulkan) is no pop-up; a died start or a
    /// failed forced renderer still is.
    #[test]
    fn probe_fallback_is_silent() {
        let (dx, vk) = (WindowRenderer::Wgpu(Backends::DX12), WindowRenderer::Wgpu(Backends::VULKAN));
        let problems = vec!["The dx12 renderer failed (Validation Error).".to_string()];
        assert_eq!(user_notice(None, None, &problems, vk), None);
        assert_eq!(user_notice(None, None, &[], vk), None);
        let forced = user_notice(None, Some(dx), &problems, vk).unwrap();
        assert!(forced.starts_with("The dx12 renderer failed") && forced.contains("now draws its window with vulkan"), "{forced}");
        let died = user_notice(Some(dx), None, &problems, vk).unwrap();
        assert!(died.contains("last time") && !died.contains("Validation Error"), "{died}");
    }

    /// The window keeps eframe's low-latency surface: one frame queued (two Metal drawables), not
    /// the high-throughput `WgpuConfiguration::default()`, which held input a frame longer. The
    /// probed (Windows) and forced-backend configurations are built on the same options.
    #[test]
    fn window_surface_keeps_one_frame_in_flight() {
        let surface = base_options().surface;
        assert_eq!(surface, eframe::NativeOptions::default().wgpu_options.surface);
        assert_eq!(surface, eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY);
        assert_eq!(surface.desired_maximum_frame_latency, Some(1));
        assert_eq!(surface.present_mode, wgpu::PresentMode::AutoVsync);
        assert_ne!(surface, WgpuConfiguration::default().surface, "egui-wgpu's own default is the high-throughput one");
        // what `main` hands eframe (on Windows `choose` probes the adapters first; not here)
        if !cfg!(windows) {
            assert_eq!(choose(&Files::new(None), false).wgpu_options.surface, surface);
        }
    }

    /// The crash report: a pipeline that fails validation must come back as an error, never as
    /// wgpu's default panic. Needs an adapter; skipped where there is none (CI without a GPU).
    #[test]
    fn pipeline_errors_are_captured_not_panics() {
        let desc = wgpu::InstanceDescriptor { backends: backend::window_backends(), ..wgpu::InstanceDescriptor::new_without_display_handle() };
        let Ok((_instance, adapter)) = backend::instance_and_adapter(desc, |instance| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).map_err(|e| e.to_string())
        }) else {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let Ok((device, _queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            lightcraft_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        install_error_handler(&device);
        // a shader that does not validate, then a pipeline using it (like a failed FXC compile)
        let r = check_pipeline(&device, |d| {
            let m = d.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("broken"),
                source: wgpu::ShaderSource::Wgsl("@vertex fn vs_main() -> @builtin(position) vec4<f32> { return undefined_thing; }".into()),
            });
            let _ = d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("egui_pipeline"),
                layout: None,
                vertex: wgpu::VertexState { module: &m, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: None,
                multiview_mask: None,
                cache: None,
            });
        });
        assert!(r.is_err(), "{r:?}");
        // egui's own pipeline builds cleanly here
        check_pipeline(&device, |d| {
            drop(eframe::egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Bgra8Unorm, eframe::egui_wgpu::RendererOptions::default()));
        })
        .unwrap();
        // outside a scope: logged by our handler, not a panic
        let _ = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl("not wgsl".into()) });
    }

    #[test]
    fn the_watch_finds_a_probed_device_lost_before_installation() {
        let Ok(setup) = probe(backend::window_backends(), false) else {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let instance = setup.instance.clone();
        let config = WgpuConfiguration { wgpu_setup: WgpuSetup::Existing(setup), ..Default::default() };
        let rs = pollster::block_on(eframe::egui_wgpu::RenderState::create(&config, &instance, None, Default::default())).unwrap();
        rs.device.destroy();
        assert!(!rs.is_device_lost(), "the existing device has no egui-wgpu callback yet");

        let watch = WindowWatch::default();
        watch.install(&rs, egui::Context::default());
        assert!(rs.is_device_lost(), "the install poll delivered the loss to egui-wgpu");
        assert_eq!(watch.check(false), Check::Lost);
        assert_eq!(watch.closed_on_loss(), Some(true), "no frame was drawn on the lost device");
    }

    #[test]
    fn the_last_library_save_cannot_clear_a_refused_text_edit() {
        let watch = WindowWatch::default();
        let refused = "The text overlay changed while it was being typed in";
        watch.text_save(Some(refused.into()));
        watch.last_save(Some("Catalog changes are still in memory".into()));
        let both = watch.unsaved().unwrap();
        assert!(both.contains(refused) && both.contains("Catalog changes"), "{both}");
        watch.last_save(None);
        let unsaved = watch.unsaved();
        let after = after_loss(Loss { first_frame: true, unsaved: unsaved.is_some(), ..Loss::default() });
        assert!(!after.next_renderer && !after.restart, "the stop message must be shown");
        assert_eq!(unsaved.as_deref(), Some(refused));
    }

    /// The probed device keeps the adapter's own `max_texture_dimension_2d`, so a window
    /// ballooned past 8192 px can still configure its surface. Needs an adapter; skipped
    /// where there is none (CI without a GPU).
    #[test]
    fn probed_device_uses_adapter_max_texture_size() {
        let Ok(setup) = probe(backend::window_backends(), false) else {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        assert_eq!(
            setup.device.limits().max_texture_dimension_2d,
            setup.adapter.limits().max_texture_dimension_2d,
            "the probed device must use the adapter's own max_texture_dimension_2d, not a fixed 8192 cap",
        );
    }

    /// The workaround is opt-in and changes presentation only for Windows DX12.
    #[test]
    fn composition_only_changes_windows_dx12_presentation() {
        let legacy: lightcraft_ui_egui::state::AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!legacy.compose_window, "existing settings keep the workaround off until opted in");
        assert!(!lightcraft_ui_egui::state::AppSettings::default().compose_window);
        let enabled: lightcraft_ui_egui::state::AppSettings = serde_json::from_str(r#"{"composeWindow":true}"#).unwrap();
        let saved = serde_json::to_value(&enabled).unwrap();
        assert_eq!(saved["composeWindow"], true);
        for backend in [Backends::DX12, Backends::VULKAN, Backends::GL] {
            let wanted = cfg!(target_os = "windows") && backend == Backends::DX12;
            assert_eq!(composes_window(true, WindowRenderer::Wgpu(backend)), wanted);
            assert_eq!(presentation_options(backend, true).dx12.presentation_system == wgpu::Dx12SwapchainKind::DxgiFromVisual, wanted);
            assert!(!composes_window(false, WindowRenderer::Wgpu(backend)));
        }
        assert!(!composes_window(true, WindowRenderer::Glow));
    }

    /// The probe builds egui's pipeline on a live device before the window opens; a driver crash
    /// there must leave the window-init marker on disk so the next launch tries another renderer.
    #[cfg(windows)]
    #[test]
    fn the_window_marker_is_written_while_the_renderer_is_probed() {
        // glow is taken without a probe, so a forced glow arms nothing here
        let forced =
            backend::forced_window_renderer(std::env::var("LIGHTCRAFT_GPU_BACKEND").ok().as_deref(), std::env::var("WGPU_BACKEND").ok().as_deref());
        if forced == Some(WindowRenderer::Glow) {
            return;
        }
        let d = dir("probe-marker");
        let f = Files::new(Some(d.clone()));
        choose(&f, false);
        assert!(f.armed(), "the window-init marker must be written while the renderer is probed");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn cmd_env<'a>(cmd: &'a std::process::Command, key: &str) -> Option<Option<&'a std::ffi::OsStr>> {
        cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(key)).map(|(_, v)| v)
    }

    #[test]
    fn renderer_retry_transfers_a_large_finder_batch_without_changing_arguments() {
        const CHILD: &str = "LIGHTCRAFT_TEST_FINDER_RETRY_CHILD";
        let args = ["--exact", "window_gpu::tests::renderer_retry_transfers_a_large_finder_batch_without_changing_arguments", "--nocapture"];
        let stem = "réunion \"photos\"".repeat(12);
        let paths: Vec<_> = (0..4096).map(|n| format!("/photos/{stem}-{n}.dng")).collect();
        if std::env::var_os(CHILD).is_some() {
            assert!(std::env::args().skip(1).eq(args));
            assert!(read_finder_retry_paths().unwrap() == paths, "the whole batch should arrive through stdin");
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let mut command =
            build_respawn_command(&exe, &args.map(Into::into), 0, RelaunchEnv::from_env(None, None), None, RespawnReason::RendererFailure, false);
        command.env(CHILD, "1");
        let mut child = spawn_with_finder_paths(&mut command, &paths).unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn a_retry_that_exits_without_reading_the_finder_batch_is_a_failed_start() {
        const CHILD: &str = "LIGHTCRAFT_TEST_FINDER_RETRY_EXITING_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "window_gpu::tests::a_retry_that_exits_without_reading_the_finder_batch_is_a_failed_start"])
            .env(CHILD, "1")
            .stdout(Stdio::null());
        // far more than a pipe holds, so the write is still under way when the child exits
        let paths = vec!["/photos/a.dng".repeat(100); 4096];
        assert!(spawn_with_finder_paths(&mut command, &paths).is_err());
    }

    #[test]
    fn finder_retry_leaves_stdin_unread_without_both_markers() {
        use std::io::Read as _;

        const CHILD: &str = "LIGHTCRAFT_TEST_FINDER_RETRY_UNMARKED_CHILD";
        const INPUT: &str = "unrelated stdin";
        if std::env::var_os(CHILD).is_some() {
            assert!(read_finder_retry_paths().unwrap().is_empty());
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).unwrap();
            assert_eq!(input, INPUT);
            return;
        }
        for (present, absent) in [(RETRY_VAR, FINDER_STDIN_VAR), (FINDER_STDIN_VAR, RETRY_VAR)] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "window_gpu::tests::finder_retry_leaves_stdin_unread_without_both_markers", "--nocapture"])
                .env(CHILD, "1")
                .env(present, "1")
                .env_remove(absent)
                .stdin(Stdio::piped());
            let mut child = spawn_with_finder_paths(&mut command, &[]).unwrap();
            child.stdin.take().unwrap().write_all(INPUT.as_bytes()).unwrap();
            assert!(child.wait().unwrap().success());
        }
    }

    /// Issue #5513: one-shot relaunch markers are stripped from spawned children, while a user's
    /// own `LIGHTCRAFT_GPU=0` is never dropped.
    #[test]
    fn relaunch_env_strips_relaunch_markers_and_keeps_user_gpu_setting() {
        let plain = RelaunchEnv::from_env(None, None);
        assert!(!plain.after_gpu_lost && !plain.relaunch_set_gpu_off);
        assert!(!plain.vars_to_strip().contains(&GPU_VAR));

        let gpu_lost_only = RelaunchEnv::from_env(Some("1"), None);
        assert!(gpu_lost_only.after_gpu_lost && !gpu_lost_only.relaunch_set_gpu_off);
        let mut child = std::process::Command::new("child");
        gpu_lost_only.strip_from(&mut child);
        assert_eq!(cmd_env(&child, GPU_LOST_VAR), Some(None), "restart marker stripped");
        assert_eq!(cmd_env(&child, RELAUNCH_CPU_ONLY_VAR), Some(None), "cpu-only marker stripped");
        assert_eq!(cmd_env(&child, RETRY_VAR), Some(None), "retry counter stripped");
        assert_eq!(cmd_env(&child, FINDER_STDIN_VAR), Some(None), "Finder pipe flag stripped");
        assert_eq!(cmd_env(&child, GPU_VAR), None, "user's LIGHTCRAFT_GPU left untouched");

        let gpu_lost_cpu_only = RelaunchEnv::from_env(Some("1"), Some("1"));
        assert!(gpu_lost_cpu_only.after_gpu_lost && gpu_lost_cpu_only.relaunch_set_gpu_off);
        let mut child = std::process::Command::new("child");
        gpu_lost_cpu_only.strip_from(&mut child);
        assert_eq!(cmd_env(&child, GPU_LOST_VAR), Some(None));
        assert_eq!(cmd_env(&child, RELAUNCH_CPU_ONLY_VAR), Some(None));
        assert_eq!(cmd_env(&child, GPU_VAR), Some(None), "relaunch-set LIGHTCRAFT_GPU=0 stripped");

        let ignored = RelaunchEnv::from_env(Some("0"), Some(""));
        assert!(!ignored.after_gpu_lost && !ignored.relaunch_set_gpu_off);
    }

    /// Issue #5513: respawning strips stale markers first, sets the cpu-only marker only when the
    /// relaunch itself turned the GPU off, and never overwrites or marks a user's `LIGHTCRAFT_GPU=0`.
    #[test]
    fn respawn_command_strips_stale_markers_and_preserves_user_gpu_setting() {
        let exe = std::path::Path::new("lightcraft");
        let args = [std::ffi::OsString::from("--no-demo")];

        // GPU-loss relaunch when the loss could not be recorded and the user did not set LIGHTCRAFT_GPU.
        let cmd = build_respawn_command(exe, &args, 0, RelaunchEnv::from_env(None, None), None, RespawnReason::GpuLost, true);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));
        assert_eq!(cmd_env(&cmd, GPU_VAR), Some(Some(std::ffi::OsStr::new("0"))));
        assert_eq!(cmd_env(&cmd, RELAUNCH_CPU_ONLY_VAR), Some(Some(std::ffi::OsStr::new("1"))));
        assert_eq!(cmd_env(&cmd, RETRY_VAR), Some(Some(std::ffi::OsStr::new("1"))));

        // GPU-loss relaunch when the user already set LIGHTCRAFT_GPU=0: preserve the user's setting.
        let cmd = build_respawn_command(exe, &args, 0, RelaunchEnv::from_env(None, None), Some("0"), RespawnReason::GpuLost, true);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));
        assert_eq!(cmd_env(&cmd, RELAUNCH_CPU_ONLY_VAR), Some(None), "do not claim ownership of user's LIGHTCRAFT_GPU");
        assert_eq!(cmd_env(&cmd, GPU_VAR), None, "user's LIGHTCRAFT_GPU is inherited untouched");

        // Renderer-failure relaunch after a cpu_only GPU-loss restart with cpu_only=false strips
        // the cpu-only markers while preserving the GPU-loss restart marker.
        let inherited = RelaunchEnv::from_env(Some("1"), Some("1"));
        let cmd = build_respawn_command(exe, &args, 1, inherited, Some("0"), RespawnReason::RendererFailure, false);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));
        assert_eq!(cmd_env(&cmd, RELAUNCH_CPU_ONLY_VAR), Some(None));
        assert_eq!(cmd_env(&cmd, GPU_VAR), Some(None));

        // Renderer-failure relaunch with cpu_only=true keeps GPU off, keeps the cpu-only marker,
        // and preserves the GPU-loss restart marker.
        let cmd = build_respawn_command(exe, &args, 1, inherited, Some("0"), RespawnReason::RendererFailure, true);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));
        assert_eq!(cmd_env(&cmd, GPU_VAR), Some(Some(std::ffi::OsStr::new("0"))));
        assert_eq!(cmd_env(&cmd, RELAUNCH_CPU_ONLY_VAR), Some(Some(std::ffi::OsStr::new("1"))));
    }

    /// A pre-app renderer retry after a GPU-loss restart preserves `LIGHTCRAFT_GPU_LOST_RESTART`
    /// so the window that comes up still shows the reset notice and keeps the repeat-loss guard;
    /// an ordinary renderer retry or a spawned child process strips it.
    #[test]
    fn renderer_retry_keeps_gpu_loss_marker_only_after_loss_restart() {
        let exe = std::path::Path::new("lightcraft");
        let args = [std::ffi::OsString::from("--no-demo")];

        // Retry after a GPU-loss restart keeps the loss marker (both with and without cpu-only).
        let after_loss = RelaunchEnv::from_env(Some("1"), None);
        let cmd = build_respawn_command(exe, &args, 1, after_loss, None, RespawnReason::RendererFailure, true);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));

        let after_loss_cpu_only = RelaunchEnv::from_env(Some("1"), Some("1"));
        let cmd = build_respawn_command(exe, &args, 1, after_loss_cpu_only, Some("0"), RespawnReason::RendererFailure, true);
        assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(Some(std::ffi::OsStr::new("1"))));

        // An ordinary renderer retry does not set the loss marker (and strips any stale value).
        for ordinary in [RelaunchEnv::from_env(None, None), RelaunchEnv::from_env(Some("0"), None)] {
            let cmd = build_respawn_command(exe, &args, 0, ordinary, None, RespawnReason::RendererFailure, false);
            assert_eq!(cmd_env(&cmd, GPU_LOST_VAR), Some(None));
        }

        // Ordinary children spawned by a GPU-loss restart still strip the loss marker.
        let mut child = std::process::Command::new("editor");
        after_loss.strip_from(&mut child);
        assert_eq!(cmd_env(&child, GPU_LOST_VAR), Some(None));
    }
}
