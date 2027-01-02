//! The LightCraft develop pipeline on the GPU (wgpu compute, WGSL kernels).
//!
//! The CPU pipeline (`lightcraft-pipeline`) is the reference: every kernel here is a port of a CPU
//! stage, both read the same resolved parameters ([`lightcraft_pipeline::Plan`],
//! [`lightcraft_pipeline::finish::FinishParams`]), and the equivalence tests (`tests/`) render the
//! same settings on both and compare previews and native export samples. Stages without a kernel run on the
//! CPU inside the same render (per-stage hybrid); see `docs/gpu-pipeline.md`.
//!
//! Which backends wgpu may load (DX12 only on Windows; `LIGHTCRAFT_GPU_BACKEND`, `WGPU_BACKEND`) and
//! the crash sentinel around device creation: [`backend`] (issue #136). Device creation has a time
//! limit (`LIGHTCRAFT_GPU_INIT_TIMEOUT`, issue #3068, see `init.rs`).
//!
//! Use [`render`]: it returns `None` when the GPU is unavailable, disabled (`LIGHTCRAFT_GPU=0`,
//! `LIGHTCRAFT_GPU_BACKEND=off` or [`set_enabled`]), the render does not fit the device, or the device reported an error, ran out
//! of memory or returned an incomplete image — callers then render on the CPU. [`try_render`] is
//! the same call reporting why *this* render fell back ([`Fallback`]); [`unavailable_reason`] and
//! [`last_fallback`] (the latest fallback in the process) feed the status displays (`ui.inspect` →
//! `perf.gpuReason` / `perf.gpuFallback`).
//! In the browser the device and every readback are asynchronous: the calls here return the CPU
//! fallback on wasm32, and a caller that can wait (a render worker) uses `web` instead.
//!
//! Before the process ends: [`begin_shutdown`], then [`wait_idle`] (issue #620, see `exit.rs`).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lightcraft_develop::{DevelopSettings, Mask};
use lightcraft_pipeline::{RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_raster::Rgb32f;

#[cfg(not(target_arch = "wasm32"))]
pub mod backend;
#[cfg(all(feature = "denoise", not(target_arch = "wasm32")))]
pub mod bm3d;
mod ctx;
#[cfg(not(target_arch = "wasm32"))]
mod exit;
#[cfg(not(target_arch = "wasm32"))]
pub mod faces;
#[cfg(not(target_arch = "wasm32"))]
mod init;
#[cfg(all(feature = "denoise", not(target_arch = "wasm32")))]
pub mod nn;
mod params;
mod render;
#[cfg(all(feature = "sam", not(target_arch = "wasm32")))]
pub mod sam3;
#[cfg(not(target_arch = "wasm32"))]
mod vram;
/// A browser does not say how much device memory is free.
#[cfg(target_arch = "wasm32")]
mod vram {
    pub fn free_bytes(_: &wgpu::AdapterInfo) -> Option<u64> {
        None
    }
}
#[cfg(any(test, target_arch = "wasm32"))]
pub mod web;

#[cfg(not(target_arch = "wasm32"))]
use render::Presentation;
pub use render::{DisplayCorrection, DisplayFrame, GpuStages, Output};
/// The wgpu the renderer is built on (the same crate eframe uses: hosts hand over its device).
pub use wgpu;

/// Unit tests that create the device or swap the crash sentinel's path take turns.
#[cfg(test)]
pub(crate) static DEVICE_TEST_LOCK: Mutex<()> = Mutex::new(());

static ENABLED: AtomicBool = AtomicBool::new(true);
/// Set when a GPU render failed: the process stays on the CPU from then on.
static BROKEN: AtomicBool = AtomicBool::new(false);

/// Why the GPU stopped being used (the first fatal failure).
static BROKEN_REASON: Mutex<Option<String>> = Mutex::new(None);
/// The latest render that fell back to the CPU, and why.
static LAST_FALLBACK: Mutex<Option<String>> = Mutex::new(None);

/// Set once a real render came back with unwritten pixels ([`incomplete_image_reason`]).
static INCOMPLETE: AtomicBool = AtomicBool::new(false);
static INCOMPLETE_REASON: Mutex<Option<String>> = Mutex::new(None);

/// Why a render came back incomplete (pixels the GPU never wrote: a driver that dropped work, as
/// after a reset), when one did in this process; simulated failures ([`inject_fault`]) don't count.
/// Cheap: called every frame. The app records it so the next launch renders on the CPU.
pub fn incomplete_image_reason() -> Option<String> {
    if !INCOMPLETE.load(Ordering::Acquire) {
        return None;
    }
    INCOMPLETE_REASON.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn record_incomplete(reason: &str) {
    let mut r = INCOMPLETE_REASON.lock().unwrap_or_else(|e| e.into_inner());
    if r.is_none() {
        *r = Some(reason.to_string());
    }
    INCOMPLETE.store(true, Ordering::Release);
}

/// Stop using the GPU for the rest of the process (after a device error).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn mark_broken(reason: &str) {
    let mut r = BROKEN_REASON.lock().unwrap_or_else(|e| e.into_inner());
    if r.is_none() {
        *r = Some(reason.to_string());
    }
    BROKEN.store(true, Ordering::Relaxed);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn record_fallback(reason: String) {
    *LAST_FALLBACK.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
}

/// Why the GPU is not used again after a failure (real, or simulated on this thread), if it had one.
fn stopped_reason() -> Option<String> {
    let r = if BROKEN.load(Ordering::Relaxed) {
        BROKEN_REASON.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "device error".into())
    } else {
        broken_here()?
    };
    Some(format!("stopped after a GPU failure: {r}"))
}

/// Why renders do not use the GPU, or `None` when they do (or will, once the device is created).
/// E.g. "disabled by LIGHTCRAFT_GPU=0", "software adapter (llvmpipe …) skipped", "device lost …".
/// While the render device is turned away because another device's creation passed its time limit
/// ([`creation_refused`]), that creation's reason. Also set, for as long as that lasts, while the
/// device is still working on a render that timed out. Never blocks.
pub fn unavailable_reason() -> Option<String> {
    if let Some(why) = env_off_reason() {
        return Some(why.into());
    }
    if !ENABLED.load(Ordering::Relaxed) {
        return Some("disabled by the GPU rendering preference (app.gpu)".into());
    }
    if shutting_down() {
        return Some("LightCraft is closing".into());
    }
    if let Some(why) = stopped_reason() {
        return Some(why);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        match GPU.get() {
            Some(Err(e)) => Some(e.clone()),
            Some(Ok(g)) if g.behind() => Some("the GPU is still working on a render that timed out".into()),
            // asked again: `behind` may be what finds the device lost
            Some(Ok(_)) => stopped_reason(),
            // no render device yet: still to be created, or turned away for now ([`creation_refused`])
            None => init::refused(),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        Some("the page itself draws on the CPU; only its render workers can use the GPU".into())
    }
}

/// Why the render device is not being created now, when it does not exist yet: another device's
/// creation (faces, AI Denoise, SAM 3) passed its time limit and is still in the driver
/// ([`init::once`]). That is no outcome ([`ready`] stays `false`, and a later request creates the
/// device once that creation has left), but status displays show it instead of "starting", which it
/// would otherwise say for as long as the driver hangs. `None` once a device or failure is settled.
/// Never blocks.
pub fn creation_refused() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if GPU.get().is_some() { None } else { init::refused() }
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// The latest render in the process that fell back from the GPU to the CPU and why (device limit,
/// out of memory, device error, incomplete or blank result), if any. A diagnostic for status
/// displays (`ui.inspect` → `perf.gpuFallback`): renders on other threads overwrite it, so a caller
/// that wants the reason for *its own* render uses [`try_render`], which returns it.
pub fn last_fallback() -> Option<String> {
    LAST_FALLBACK.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Why [`try_render`] made no GPU image: the caller renders on the CPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// The GPU was not tried: it is unavailable, disabled or closing ([`unavailable_reason`]), or
    /// the request is one only the CPU renders (device proof, HDR range overlay).
    NotTried,
    /// The render was tried on the GPU and failed, for this reason (the same text
    /// [`last_fallback`] reports). The CPU renders it instead.
    Failed(String),
}

impl Fallback {
    /// The failure's reason; `None` when the GPU was not tried.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Fallback::NotTried => None,
            Fallback::Failed(r) => Some(r),
        }
    }
}

/// A simulated GPU failure for the next [`render`] on this thread (tests of the CPU fallback).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A command the device rejects (validation error).
    Validation,
    /// The per-pixel stage's work never runs (what a driver that silently drops or resets a
    /// submission looks like: the readback holds no image).
    DropWork,
    /// Only the first workgroup rows of the crop dispatch run. The finish pass still runs.
    PartialCrop,
    /// A storage-buffer limit of this many bytes for this render.
    Limit(u64),
}

thread_local! {
    static FAULT: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
    /// Why a simulated failure ([`inject_fault`]) stopped GPU use on this thread. A simulated
    /// fatal failure behaves like a real one for the thread that asked for it — [`render`] returns
    /// `None`, [`available`] is false, [`unavailable_reason`] says why — but leaves the rest of
    /// the process on the GPU: tests of the fallback run beside other tests rendering on it.
    static BROKEN_HERE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Make the next [`render`] on this thread fail with `f` (tests). A fatal `f` then stops GPU use
/// on this thread only, until [`reset_failures`].
#[doc(hidden)]
pub fn inject_fault(f: Fault) {
    FAULT.with(|c| c.set(Some(f)));
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn take_fault() -> Option<Fault> {
    FAULT.with(|c| c.take())
}

/// Stop using the GPU on this thread (a simulated fatal failure).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn mark_broken_here(reason: &str) {
    let _ = BROKEN_HERE.try_with(|b| {
        let mut b = b.borrow_mut();
        if b.is_none() {
            *b = Some(reason.to_string());
        }
    });
}

/// Why a simulated failure stopped GPU use on this thread, if one did.
fn broken_here() -> Option<String> {
    BROKEN_HERE.try_with(|b| b.borrow().clone()).ok().flatten()
}

/// Use the GPU again on this thread after a simulated failure ([`inject_fault`]; tests). Real
/// failures are not undone: the process stays on the CPU, and nothing another thread did changes.
#[doc(hidden)]
pub fn reset_failures() {
    let _ = BROKEN_HERE.try_with(|b| *b.borrow_mut() = None);
}

/// Allow or forbid GPU rendering at runtime (a preference). `LIGHTCRAFT_GPU=0` forbids it for the
/// whole process regardless.
pub fn set_enabled(on: bool) {
    // (SeqCst, as `warm_up`'s thread reads it after releasing its start: a switch back on is
    // never missed there)
    ENABLED.store(on, Ordering::SeqCst);
}

/// Whether GPU rendering is allowed (environment, preference, no earlier failure — real, or
/// simulated on this thread).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed) && !BROKEN.load(Ordering::Relaxed) && !gated_off() && broken_here().is_none()
}

/// The process is about to end: no GPU work starts from now on, on any thread. [`render`] returns
/// `None` (callers render on the CPU), the devices are not created and denoise tiles fail over to
/// the CPU. There is no way back. Follow it with [`wait_idle`].
pub fn begin_shutdown() {
    #[cfg(not(target_arch = "wasm32"))]
    exit::begin_shutdown();
}

/// Whether [`begin_shutdown`] was called.
pub fn shutting_down() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        exit::shutting_down()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Wait up to `timeout` for the GPU work in flight on every thread to end. `true`: none is left,
/// and after [`begin_shutdown`] none can start, so the process may end; `false`: the deadline
/// passed with a render (or a device being created) still inside the driver.
pub fn wait_idle(timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        exit::wait_idle(timeout)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        true
    }
}

/// Why GPU compute that has a device of its own (denoise, faces, SAM 3) is switched off by the user's settings, or
/// `None`: the environment switches and the rendering preference, but not a render-device failure (the devices are
/// separate).
#[cfg(not(target_arch = "wasm32"))]
pub fn switched_off() -> Option<String> {
    if let Some(why) = env_off_reason() {
        return Some(why.into());
    }
    (!ENABLED.load(Ordering::Relaxed)).then(|| "disabled by the GPU rendering preference (app.gpu)".into())
}

/// Why the environment (or an older AMD card on macOS, see [`allow_older_amd`]) switches the GPU off
/// for the whole process (`LIGHTCRAFT_GPU=0`, `LIGHTCRAFT_GPU_BACKEND=off`), or `None`. Code with a
/// GPU path of its own (the SAM 3 model on Metal) follows it too.
pub fn env_off_reason() -> Option<&'static str> {
    if !env_disabled() {
        return older_amd_block();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if backend::env_off() {
        return Some("disabled by LIGHTCRAFT_GPU_BACKEND=off");
    }
    Some("disabled by LIGHTCRAFT_GPU=0")
}

/// What [`older_amd_block`] says when the GPU is kept off.
#[cfg(not(target_arch = "wasm32"))]
const OLDER_AMD_OFF: &str = "off for older AMD graphics on macOS, where GPU rendering can freeze the Mac (LIGHTCRAFT_GPU=1 turns it on)";

/// The same in the desktop app, whose preference is off: ticking it is enough.
#[cfg(not(target_arch = "wasm32"))]
const OLDER_AMD_UNCHECKED: &str =
    "off for older AMD graphics on macOS while \"Use the GPU for rendering\" is unchecked (GPU rendering can freeze the Mac)";

/// The desktop app's preference governs older AMD cards ([`allow_older_amd`]).
static OLDER_AMD_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Let the GPU preference ([`set_enabled`]) decide on an older AMD card on macOS (`backend::is_older_amd`),
/// where GPU rendering has frozen Macs (#5813, #5951). Without it (the CLI, MCP, tests) such a card
/// keeps the GPU off, unless `LIGHTCRAFT_GPU=1`.
pub fn allow_older_amd(allowed: bool) {
    OLDER_AMD_ALLOWED.store(allowed, Ordering::SeqCst);
}

/// Whether an older AMD card keeps the GPU off: `card` is one, and neither `LIGHTCRAFT_GPU=1` nor
/// the app's preference (`allowed`, with GPU rendering `enabled`) lets it.
#[cfg(not(target_arch = "wasm32"))]
fn older_amd_blocked(card: Option<&str>, env_on: bool, allowed: bool, enabled: bool) -> bool {
    card.is_some() && !(env_on || (allowed && enabled))
}

/// `LIGHTCRAFT_GPU=1` (1, on, true, yes): the user asks for the GPU whatever the card.
pub fn env_forced_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LIGHTCRAFT_GPU").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes")))
}

/// Why an older AMD card on macOS keeps the GPU off now, or `None`. Not cached: turning the
/// preference on takes effect at once. The card is looked up (once) only when nothing allows it
/// already, and never when the environment switches the GPU off.
fn older_amd_block() -> Option<&'static str> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let env_on = env_forced_on();
        let allowed = OLDER_AMD_ALLOWED.load(Ordering::SeqCst);
        let enabled = ENABLED.load(Ordering::SeqCst);
        if env_on || (allowed && enabled) {
            return None;
        }
        let why = if allowed { OLDER_AMD_UNCHECKED } else { OLDER_AMD_OFF };
        older_amd_blocked(backend::older_amd_card(), env_on, allowed, enabled).then_some(why)
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// No GPU use now: the environment switches it off, or an older AMD card blocks it.
fn gated_off() -> bool {
    env_disabled() || older_amd_block().is_some()
}

/// `LIGHTCRAFT_GPU=0` (or `LIGHTCRAFT_GPU_BACKEND=off`): no GPU for the whole process.
fn env_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        let off = std::env::var("LIGHTCRAFT_GPU").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        #[cfg(not(target_arch = "wasm32"))]
        let off = off || backend::env_off();
        off
    })
}

static GPU: std::sync::OnceLock<Result<ctx::Gpu, String>> = std::sync::OnceLock::new();
/// Makes the callers that create [`GPU`] take turns (`init::once`).
#[cfg(not(target_arch = "wasm32"))]
static GPU_TURN: Mutex<()> = Mutex::new(());

/// A [`warm_up`] thread in flight. [`warm_up`] enters it before the thread exists, so
/// [`wait_warm_up`] sees the warm-up from the moment [`warm_up`] returns.
#[cfg(not(target_arch = "wasm32"))]
static WARM_UP: exit::Gate = exit::Gate::new();

/// Set while [`adopt_window_device`] is about to run or running: [`device`] and [`warm_up`] then
/// don't create a device of their own (review of PR #1065: the settings' warm-up raced the
/// adoption thread and could win, so the window's device went unused).
#[cfg(not(target_arch = "wasm32"))]
static WINDOW_PENDING: AtomicBool = AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
static WINDOW_OFFER: Mutex<Option<WindowDevice>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
struct WindowDevice {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    loss: WindowDeviceLoss,
    repaint: Box<dyn FnOnce() + Send>,
}

/// Offer the window's device before the first render or warm-up request. The warm-up thread tries
/// this device first and wakes the window when the attempt finishes.
#[cfg(not(target_arch = "wasm32"))]
pub fn offer_window_device(
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    loss: WindowDeviceLoss,
    repaint: impl FnOnce() + Send + 'static,
) {
    *WINDOW_OFFER.lock().unwrap_or_else(|e| e.into_inner()) = Some(WindowDevice { device, queue, info, loss, repaint: Box::new(repaint) });
}

/// Announce that [`adopt_window_device`] is about to run, or withdraw that (`false`). Until it has
/// finished, renders take the CPU path and [`warm_up`] does nothing. The warm-up thread sets it,
/// under the offer lock, when it takes the window's device ([`offer_window_device`]); a host that
/// calls [`adopt_window_device`] itself announces it first.
pub fn set_window_device_pending(pending: bool) {
    #[cfg(not(target_arch = "wasm32"))]
    WINDOW_PENDING.store(pending, Ordering::Release);
    #[cfg(target_arch = "wasm32")]
    let _ = pending;
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn device() -> Option<&'static ctx::Gpu> {
    // turned off (preference, environment, an older AMD card): don't even load the driver (issue #136)
    if gated_off() || !ENABLED.load(Ordering::Relaxed) {
        return existing_device();
    }
    if let Some(g) = GPU.get() {
        return g.as_ref().ok();
    }
    if WINDOW_OFFER.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        warm_up();
        return None;
    }
    // the window's device is being adopted: render on the CPU until it is, rather than create a
    // device of our own first (which would leave the window's unused)
    if WINDOW_PENDING.load(Ordering::Acquire) {
        return None;
    }
    create_device()
}

/// Create the device (once; later calls return the first outcome), or `None` when creating it
/// failed or the process is ending. Also `None`, without creating or remembering anything, while
/// another device's creation that was given up on is still in the driver ([`init::once`]).
#[cfg(not(target_arch = "wasm32"))]
fn create_device() -> Option<&'static ctx::Gpu> {
    // creating the device is a long call into the driver: not once the process is ending
    let _work = exit::enter()?;
    // (`init::once`: a creation refused because another device's, given up on, is still in the
    // driver is not remembered either; the render device may be created after it)
    let g = init::once(&GPU, &GPU_TURN, || {
        let Some(backends) = backend::compute_backends() else { return Ok(Err("disabled by LIGHTCRAFT_GPU_BACKEND=off".into())) };
        // on a thread of its own (under the crash sentinel, counted as GPU work), waited for at most
        // `init::limit()`: a driver or display server that never answers leaves the GPU unavailable
        // instead of every render waiting forever (#3068)
        let r = init::try_create(backends, move || ctx::Gpu::new(backends))?;
        if let Err(why) = &r {
            log::warn!("gpu: rendering on the CPU: {why}");
        }
        Ok(r)
    });
    match g {
        Ok(g) => g.as_ref().ok(),
        Err(why) => {
            log::debug!("gpu: not creating the render device now: {why}");
            None
        }
    }
}

/// The device if it has been created (never creates it).
pub(crate) fn existing_device() -> Option<&'static ctx::Gpu> {
    GPU.get().and_then(|g| g.as_ref().ok())
}

/// For tests (hidden, like [`inject_fault`]): the render device and its queue, so a test that needs
/// a device draws on this one instead of creating another. Creating another Vulkan instance while
/// this device is in use on another thread crashes Vulkan loaders before 1.4.345
/// (KhronosGroup/Vulkan-Loader#1863: `vkEnumeratePhysicalDevices` unloads drivers, and frees loader
/// state, that a device call on another thread is walking).
///
/// Unlike a render, this creates the device while GPU rendering is turned off by the preference
/// (which other tests switch: `app.gpu`), and waits while the window's device is being adopted. So
/// `None` means no render device can exist in this process any more: the environment switches the
/// GPU off, creating the device failed, or the process is ending. Only then may a test create a
/// device of its own without racing this one. (The exception is a creation given up on that is
/// still in the driver: that makes this `None` for now, and the device may exist later.)
///
/// What the caller does on the device is its own: [`wait_idle`] doesn't count it, and an error
/// outside the caller's error scopes stops GPU rendering for the whole process.
///
/// When the process is ending ([`shutting_down`]) a test must not create a device of its own either:
/// it would be created during teardown.
///
/// The wait for the window's device has a deadline (60 s): past it this panics rather than return
/// `None`, which would let the test create a device that races the window's.
///
/// Never call this from the app: it overrides the switch that keeps the GPU off, including after a
/// launch that crashed while creating the device (#136). So it exists only in this crate's tests and
/// with the `test-support` feature, which only dev-dependencies turn on.
#[doc(hidden)]
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
#[allow(clippy::panic, reason = "a window device that stays pending fails the test that waits for it")]
pub fn shared_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    if env_disabled() {
        return None;
    }
    // (the adoption clears it whatever the outcome, and the window's device may become this one;
    // it creates a device and builds the kernels, which can take a while on a slow or busy machine)
    const WAIT: std::time::Duration = std::time::Duration::from_secs(60);
    let deadline = std::time::Instant::now() + WAIT;
    while WINDOW_PENDING.load(Ordering::Acquire) && GPU.get().is_none() {
        if std::time::Instant::now() >= deadline {
            panic!(
                "gpu::shared_device: the window's device was still pending after {WAIT:?} \
                 (set_window_device_pending(true) without an adoption or set_window_device_pending(false))"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let g = match GPU.get() {
        Some(g) => g.as_ref().ok(),
        None => create_device(),
    };
    g.map(|g| (g.device.clone(), g.queue.clone()))
}

/// Create the device and compile the kernels on a background thread now, so the first render
/// doesn't wait ~0.3–0.4 s for it and the UI thread never does. When the window's device was
/// offered ([`offer_window_device`]), that thread takes it up first (it is the one place that
/// does) and only creates a device of its own when the window's doesn't suit. Does nothing while
/// GPU rendering is turned off. Repeated calls start one thread at most. A failed spawn is logged
/// and withdraws the offer, so renders create a device of their own.
pub fn warm_up() {
    #[cfg(not(target_arch = "wasm32"))]
    if ENABLED.load(Ordering::SeqCst) && !gated_off() && GPU.get().is_none() && !WINDOW_PENDING.load(Ordering::Acquire) {
        static STARTED: AtomicBool = AtomicBool::new(false);
        // In flight from here, before `STARTED` is set and before the thread exists: a host that ends
        // the process right after any `warm_up` returns (this one, or a concurrent call that finds
        // the thread starting) must find it with `wait_warm_up`. A closed gate starts nothing; a call
        // that starts nothing drops its token again, and a failed spawn drops it with the closure.
        let Some(in_flight) = WARM_UP.enter() else { return };
        if STARTED.swap(true, Ordering::SeqCst) {
            return;
        }
        let spawned = std::thread::Builder::new().name("lc-gpu-init".into()).spawn(move || {
            let _in_flight = in_flight;
            loop {
                let window = {
                    let mut offer = WINDOW_OFFER.lock().unwrap_or_else(|e| e.into_inner());
                    if offer.is_some() && ENABLED.load(Ordering::SeqCst) && !shutting_down() {
                        // A render that sees the offer gone must see the adoption pending, or see
                        // its finished outcome. Only the adoption may create a device in between.
                        set_window_device_pending(true);
                        offer.take()
                    } else {
                        None
                    }
                };
                if let Some(WindowDevice { device, queue, info, loss, repaint }) = window {
                    match adopt_window_device(device, queue, info, loss) {
                        Ok(()) => log::info!("gpu: rendering on the window's device"),
                        Err(e) => log::info!("gpu: renders come back as pixels: {e}"),
                    }
                    repaint();
                }
                let _ = device();
                match init::warm_up_next(GPU.get().is_some(), shutting_down(), env_disabled(), init::refused().is_some()) {
                    init::WarmUpNext::Done => break,
                    // another device's creation, given up on, is still in the driver: trying again
                    // now would only be refused again, without end. Renders create the device
                    // (`device()`) once that creation has left; a later `warm_up` starts a thread again.
                    init::WarmUpNext::GiveWay => {
                        STARTED.store(false, Ordering::SeqCst);
                        break;
                    }
                    init::WarmUpNext::Again => {}
                }
                // turned off before the thread ran (nothing created): a later call may start
                // again. Released first, then the preference read again: a call made while this
                // thread still held the flag (turned back on meanwhile) returned without starting
                // one, so this thread tries again itself rather than leave "starting" for good.
                // The window's device being adopted meanwhile: that creates the device, not this.
                STARTED.store(false, Ordering::SeqCst);
                // (blocked by an older AMD card: nothing to create until the preference allows it)
                if WINDOW_PENDING.load(Ordering::Acquire)
                    || !ENABLED.load(Ordering::SeqCst)
                    || older_amd_block().is_some()
                    || STARTED.swap(true, Ordering::SeqCst)
                {
                    break;
                }
            }
        });
        if let Err(e) = spawned {
            STARTED.store(false, Ordering::SeqCst);
            // nothing will adopt the offer: withdraw it, so `device` creates a device of its own
            log::warn!("gpu: {e}");
            WINDOW_OFFER.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

/// Has device creation finished (successfully or not)? Never blocks — for status displays.
pub fn ready() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        gated_off() || GPU.get().is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        true
    }
}

/// Wait up to `timeout` for a [`warm_up`] thread to finish (the device created, or given up).
/// `true`: none is running. That thread loads the driver, and a process that ends meanwhile crashes
/// inside it (issue #620): a host that ends the process without [`begin_shutdown`] and
/// [`wait_idle`] (a test, a headless run) waits for it first.
pub fn wait_warm_up(timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        WARM_UP.wait_idle(timeout)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        true
    }
}

/// The guard [`hold_warm_up_for_test`] returns: the substitute warm-up, held until it is dropped.
#[cfg(not(target_arch = "wasm32"))]
struct WarmUpHold(Option<exit::Work<'static>>);

/// A substitute device warm-up in flight, held until the returned guard is dropped — the same
/// gate the real [`warm_up`] enters, so a caller can prove a warm-up is pending and that a wait
/// waits for it, without a GPU, a device or a race. Test support for the tests of those waits,
/// `tests::gpu_warm_up::dropping_the_app_waits_for_a_warm_up_that_is_in_flight` in
/// lightcraft-ui-egui and `tests::quitting_waits_for_a_warm_up_past_the_exit_wait` in the
/// lightcraft app (a `#[cfg(test)]` helper here would not be visible to their test builds); not
/// for production code — a real warm-up is started with [`warm_up`]. `None` only when the process
/// is ending, when no warm-up can be in flight anyway.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn hold_warm_up_for_test() -> Option<impl Drop> {
    WARM_UP.enter().map(|work| WarmUpHold(Some(work)))
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WarmUpHold {
    fn drop(&mut self) {
        drop(self.0.take());
    }
}

/// Whether `gpu` can start a render now: not while it still works on one that timed out.
#[cfg(not(target_arch = "wasm32"))]
fn takes_renders(gpu: &ctx::Gpu) -> bool {
    // (`enabled` last: `behind` may be what finds the device lost)
    !gpu.behind() && enabled()
}

/// Whether a usable GPU adapter exists and GPU rendering is enabled (creates the device on first
/// use). `false` while the device is still working on a render that timed out.
pub fn available() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        enabled() && device().is_some_and(takes_renders)
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Whether the GPU is in use: as [`available`] (it too creates the device on first use), but also
/// `true` while the device is still working on a render that timed out. A caller that plans a longer
/// job (a batch export) asks this. It does not poll the device, so a late render that finishes
/// meanwhile cannot change the answer; asking [`available`] and then whether the GPU is only busy could
/// get `false` from both.
pub fn in_use() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        enabled() && device().is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// The adapter's name and backend, e.g. "Apple M4 Pro (Metal)".
pub fn adapter_name() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        device().map(|g| format!("{} ({:?})", g.info.name, g.info.backend))
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// Device buffers held by the renderer.
#[cfg(not(target_arch = "wasm32"))]
pub use ctx::GpuMemory;

/// Device buffers held by the renderer.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemory {
    pub allocated: u64,
    pub pooled: u64,
    pub retired: u64,
}

/// Device memory held by the renderer's buffers (zero without a device).
pub fn memory() -> GpuMemory {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ctx::memory()
    }
    #[cfg(target_arch = "wasm32")]
    {
        GpuMemory::default()
    }
}

/// Keep at most `bytes` of recycled buffers in the free pool from now on (trimming it now).
pub fn set_pool_limit(bytes: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ctx::POOL_LIMIT.store(bytes, Ordering::Relaxed);
        trim_pool(bytes);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = bytes;
}

/// Free recycled buffers until at most `keep` bytes stay pooled (e.g. when the app goes idle).
pub fn trim_pool(keep: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(g) = existing_device()
        && let Some(_work) = exit::enter()
    {
        if keep == 0 {
            render::release_shared_source();
        }
        g.trim(keep);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = keep;
}

/// Device bytes of the one big source (a zoom window's original) shared by every view of the photo.
pub fn shared_source_bytes() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        render::shared_source_bytes()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Big sources uploaded to the shared copy so far (a diagnostic: one big photo is uploaded once, not once per window).
pub fn source_uploads() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        render::source_uploads()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Device bytes held by a view's GPU stages (kept with its [`StageCache`]); 0 when it has none.
pub fn stage_bytes(stages: &StageCache) -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        stages.peek_extension::<GpuStages>().map(|g| g.bytes()).unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = stages;
        0
    }
}

/// Number of V30 haze coefficient uploads made by the view's GPU stages.
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub fn haze_uploads(stages: &StageCache) -> u64 {
    stages.peek_extension::<GpuStages>().map_or(0, |g| g.haze_uploads())
}

/// Number of strokes the view's GPU stages have rasterized for brushes without Auto Mask.
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub fn strokes_painted(stages: &StageCache) -> u64 {
    stages.peek_extension::<GpuStages>().map_or(0, |g| g.strokes_painted())
}

/// Render `src` with `s` on the GPU, reusing the device-resident stages kept with `stages` (the
/// view's CPU stage cache). `None`: render on the CPU instead. [`try_render`] also says why.
pub fn render(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>) -> Option<Rendered> {
    try_render(src, info, s, req, stages).ok()
}

/// Whether the GPU can attempt this request. It supports all output depths. Soft proofs against
/// an output-device profile use a CPU-side 3D table, and Visualize HDR draws a float render over
/// the 8-bit one on the CPU. [`try_render`] and the loupe's slider-drag drafts use the same check
/// (issue #330).
pub fn handles(_depth: lightcraft_pipeline::OutputDepth, device_proof: bool, overlay: lightcraft_pipeline::Overlay) -> bool {
    !device_proof && overlay != lightcraft_pipeline::Overlay::HdrRange
}

/// Whether the request soft-proofs against an output-device profile (a CPU-side 3D table).
fn uses_device_proof(req: &RenderRequest) -> bool {
    req.proof.is_some_and(|p| lightcraft_pipeline::proof_profile(p.profile).is_some())
}

/// Whether [`try_render`] would attempt this render on the GPU, for the request as given:
/// [`handles`] it. It does not look at whether a device exists ([`available`]) or whether the GPU
/// breaks later.
pub fn will_try(req: &RenderRequest) -> bool {
    handles(req.depth, uses_device_proof(req), req.overlay)
}

/// The settings the GPU renders `req` with, natively and in a browser, or [`Fallback::NotTried`] for a render only the
/// CPU does: a request [`will_try`] refuses, a measured look, or a source decoded for one (neither has a GPU stage,
/// `lightcraft_pipeline::looks`).
fn gpu_settings<'a>(s: &'a DevelopSettings, info: &SourceInfo, req: &RenderRequest) -> Result<std::borrow::Cow<'a, DevelopSettings>, Fallback> {
    if !will_try(req) {
        return Err(Fallback::NotTried);
    }
    let s = lightcraft_pipeline::settings_for(s, req);
    if lightcraft_pipeline::looks::needs_cpu(&s, info) { Err(Fallback::NotTried) } else { Ok(s) }
}

/// Most Point Color samples the masks of one render may carry together (the table `params::finish_block` puts in `aux`);
/// a render with more goes to the CPU.
const MAX_MASK_POINTS: usize = 128;

/// Whether the Point Color samples that `masks` (the ones a render of `s` evaluates) would put in the kernel's table
/// fit it. A mask with its Point Color eye off, a sample that shifts nothing and a black & white photo put none there.
fn mask_points_fit<'a>(s: &DevelopSettings, masks: impl Iterator<Item = &'a Mask>) -> bool {
    // (a black & white photo has no Point Color, in masks either)
    if lightcraft_pipeline::is_bw(s) {
        return true;
    }
    let samples: usize = masks
        .filter(|m| m.section_enabled("pointColor"))
        .map(|m| m.point_colors.iter().take(lightcraft_develop::MAX_POINT_COLORS).filter(|p| !p.is_neutral()).count())
        .sum();
    samples <= MAX_MASK_POINTS
}

/// Whether the GPU draws everything in `s` that its render would draw: false when the masks it applies carry more
/// Point Color samples of their own than the kernel's table holds (`MAX_MASK_POINTS`), which the CPU renders
/// instead. `limit` is how many masks the photo's renders apply ([`lightcraft_pipeline::masks::cap_for`] its original
/// size). The loupe sizes its slider-drag drafts by it together with [`handles`]; [`try_render`] makes the same check
/// on the masks its own render evaluates.
pub fn draws(s: &DevelopSettings, limit: usize) -> bool {
    mask_points_fit(s, lightcraft_pipeline::masks::evaluated_up_to(&s.masks, limit))
}

/// [`render`], reporting why this render made no GPU image: [`Fallback::NotTried`] when the GPU
/// was not used (callers can ask [`unavailable_reason`]), [`Fallback::Failed`] with the reason
/// when the GPU render failed and the CPU must render it. The reason belongs to this call, unlike
/// [`last_fallback`], which the latest render on any thread overwrites.
pub fn try_render(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
) -> Result<Rendered, Fallback> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match run(src, info, s, req, stages, Presentation::Pixels)? {
            render::Output::Image(r) => Ok(r),
            // (not asked for)
            render::Output::Display { .. } => Err(Fallback::NotTried),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (src, info, s, req, stages);
        Err(Fallback::NotTried)
    }
}

/// [`render`] for the window: when the device is the window's ([`adopt_window_device`]) and the
/// render allows it, the result stays on the device as a texture to draw ([`Output::Display`]);
/// otherwise pixels as from [`render`]. `None`: render on the CPU instead.
#[cfg(not(target_arch = "wasm32"))]
pub fn render_display(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>) -> Option<Output> {
    run(src, info, s, req, stages, Presentation::Unprofiled).ok()
}

/// Draft window render for a matrix/TRC display. A texture is device-encoded and carries an
/// sRGB histogram. When a texture cannot be used, the pixels are still in the proxy encoding
/// and require the caller's usual CPU display conversion.
#[cfg(not(target_arch = "wasm32"))]
pub fn render_profiled_display(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    display: DisplayCorrection<'_>,
) -> Result<Output, Fallback> {
    run(src, info, s, req, stages, Presentation::Profiled(display))
}

/// Whether renders run on the window's device (and so can be handed over as textures).
pub fn on_window_device() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        existing_device().is_some_and(|g| g.window)
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// The window's device was lost under the renderer: renders ran on it ([`adopt_window_device`])
/// and wgpu reported it lost (a driver reset). The window's own renderer fails on it too, with
/// whatever message its failing call gives (issue #5566).
pub fn window_device_lost() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        on_window_device() && ctx::device_lost()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// The loss callback and the adoption worker share one record for this particular window device.
/// Recording a loss on a declined offer leaves an independent render device alone.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
pub struct WindowDeviceLoss(Arc<Mutex<WindowDeviceState>>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct WindowDeviceState {
    reason: Option<String>,
    adopted: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowDeviceLoss {
    /// Called by the owner of the window device's lost callback.
    pub fn record(&self, reason: &str, message: &str) {
        self.record_with(format!("device lost ({reason}): {message}"), ctx::retire_lost_device);
    }

    fn record_with(&self, reason: String, retire: impl FnOnce(&str)) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.reason.is_none() {
            if state.adopted {
                retire(&reason);
            }
            state.reason = Some(reason);
        }
    }

    fn adopt_with(&self, retire: impl FnOnce(&str)) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reason) = &state.reason {
            retire(reason);
        }
        state.adopted = true;
    }
}

/// Render on the window's device (eframe's) instead of a device of its own, so finished views can
/// be drawn without reading them back ([`render_display`]). Builds the kernels on it (~0.4–2 s:
/// call it off the UI thread); the [`warm_up`] thread calls it for the device offered with
/// [`offer_window_device`]. When that fails, or the window's device
/// doesn't suit (a software adapter, too few storage buffers), a device of its own is created as
/// before; `Err` says why the window's wasn't used. When the kernel build passed the creation time
/// limit ([`init::limit`]) no device of its own is tried: that time-out is kept as the GPU's outcome
/// ([`unavailable_reason`]). Does nothing once a device exists.
/// The host forwards a loss through [`WindowDeviceLoss::record`]. Adoption reconciles that
/// record before publishing the device, including a loss while the kernels were being built.
#[cfg(not(target_arch = "wasm32"))]
pub fn adopt_window_device(device: wgpu::Device, queue: wgpu::Queue, info: wgpu::AdapterInfo, loss: WindowDeviceLoss) -> Result<(), String> {
    /// Whatever the outcome, renders may create or use a device again afterwards.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            WINDOW_PENDING.store(false, Ordering::Release);
        }
    }
    let _done = Done;
    if gated_off() || !ENABLED.load(Ordering::Relaxed) {
        return Err("GPU rendering is off".into());
    }
    let _work = exit::enter().ok_or("LightCraft is closing")?;
    let mut declined = None;
    // (`init::once`: refused while another device's creation, given up on, is still in the driver, so
    // that neither the window's device nor one of our own is tried now, and the refusal is not
    // remembered: renders may create the device once that creation has left)
    let g = init::once(&GPU, &GPU_TURN, || {
        let adopted = if info.device_type == wgpu::DeviceType::Cpu {
            Err(format!("software adapter ({}) skipped: the CPU pipeline is faster", info.name))
        } else if !backend::may_adopt_window_device(&info.name) {
            // (the photos render on the card LIGHTCRAFT_GPU_ADAPTER names, on a device of its own)
            Err(format!("LIGHTCRAFT_GPU_ADAPTER names another card than the window's ({})", info.name))
        } else {
            // (building the kernels is a long call into the driver: like a device of its own, on a
            // thread of its own, under the crash sentinel, with a time limit, #3068)
            init::try_create(wgpu::Backends::from(info.backend), move || ctx::Gpu::adopt(device, queue, info))?
        };
        match adopted {
            Ok(g) => {
                loss.adopt_with(ctx::retire_lost_device);
                Ok(Ok(g))
            }
            // the kernel build passed its limit and is still in the driver: no device of our own is
            // tried (it would only be refused), and the device stays unavailable with that reason
            Err(e) if init::timed_out(&e) => {
                declined = Some(e.clone());
                Ok(Err(e))
            }
            Err(e) => {
                log::warn!("gpu: not rendering on the window's device ({e}); creating one");
                declined = Some(e);
                let Some(backends) = backend::compute_backends() else { return Ok(Err("disabled by LIGHTCRAFT_GPU_BACKEND=off".into())) };
                init::try_create(backends, move || ctx::Gpu::new(backends))
            }
        }
    })?;
    match (g, declined) {
        (Ok(g), None) if g.window => Ok(()),
        (_, Some(e)) => Err(e),
        (Ok(_), None) => Err("a device of its own was created first".into()),
        (Err(e), None) => Err(e.clone()),
    }
}

/// The pixels of a texture on `device` (a [`DisplayFrame`]'s, or any `Rgba8Unorm` texture with
/// `COPY_SRC`): for a headless screenshot of a view drawn straight from the GPU, and for tests. The
/// app never needs them to draw. Waits for the GPU (at most a minute); `Err` when the copy or
/// the wait fails.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: usize,
    height: usize,
) -> Result<lightcraft_raster::Rgba8, String> {
    ctx::read_texture(device, queue, texture, width, height)
}

#[cfg(not(target_arch = "wasm32"))]
fn run(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    display: Presentation<'_>,
) -> Result<Output, Fallback> {
    {
        // sections switched off with their eye render as if at their defaults (issue #316)
        let effective = s.effective();
        let s: &DevelopSettings = &effective;
        if !enabled() {
            return Err(Fallback::NotTried);
        }
        let s = &*gpu_settings(s, info, req)?;
        // in flight until this returns; not tried once the process is ending (issue #620)
        let _work = exit::enter().ok_or(Fallback::NotTried)?;
        // An adoption can retire the device after this render's initial enabled check.
        let gpu = device().filter(|_| !ctx::device_lost()).ok_or(Fallback::NotTried)?;
        if !takes_renders(gpu) {
            return Err(Fallback::NotTried);
        }
        // marked on disk while the driver renders (until a first render succeeded, or one runs long)
        let mut marked = backend::render_guard();
        let ext = stages.map(|c| c.extension::<GpuStages>());
        let fault = take_fault();
        let _ = ctx::take_failure(); // nothing left over from an earlier render on this thread
        let mut declined = false;
        let (r, scoped) = {
            let _scope = ctx::RenderScope::new(gpu);
            let errors = ctx::ErrorScopes::push(gpu);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // (never pending: a readback blocks natively)
                pollster::block_on(render::render(gpu, src, info, s, req, ext.as_deref(), fault, display, &mut declined))
            }));
            (r, pollster::block_on(errors.pop()))
        };
        // a render only the CPU does, found out from its plan: nothing reached the device, so this is neither a failure
        // nor a successful render
        if declined {
            return Err(Fallback::NotTried);
        }
        let Ok(r) = r else {
            log::error!("gpu: render failed; using the CPU pipeline from now on");
            stop("a GPU render panicked", fault);
            let _ = ctx::take_failure();
            let reason = "a GPU render panicked; the GPU is not used again".to_string();
            record_fallback(reason.clone());
            return Err(Fallback::Failed(reason));
        };
        let r = conclude(gpu, r, scoped, ext.as_deref(), fault);
        if r.is_ok() {
            marked.succeeded();
        }
        r
    }
}

/// Stop using the GPU. A simulated failure does so on this thread only (see `BROKEN_HERE`).
fn stop(reason: &str, fault: Option<Fault>) {
    if fault.is_some() { mark_broken_here(reason) } else { mark_broken(reason) }
}

/// A render that ran: its output, or why the CPU must render it instead. `scoped` is what the
/// error scopes around it caught.
fn conclude(
    gpu: &ctx::Gpu,
    r: Option<Output>,
    scoped: Option<ctx::Failure>,
    ext: Option<&GpuStages>,
    fault: Option<Fault>,
) -> Result<Output, Fallback> {
    // An error the device raised explains the readback failures that follow it; a buffer
    // over the limit explains the errors its placeholder raises.
    let failure = match (ctx::take_failure(), scoped) {
        (Some(f), _) if f.kind == ctx::FailKind::Limit => Some(f),
        (f, scoped) => scoped.or(f),
    };
    let reason = match (r, failure) {
        (r, Some(f)) => {
            // the view's cached device stages may hold results of the failed passes
            if let Some(e) = ext {
                e.clear();
            }
            let what = match &r {
                Some(Output::Image(r)) => match &r.deep {
                    Some(deep) => format!("{}×{}", deep.width, deep.height),
                    None => format!("{}×{}", r.image.width, r.image.height),
                },
                Some(Output::Display { frame, .. }) => format!("{}×{}", frame.width, frame.height),
                None => "GPU render".into(),
            };
            let reason = match f.kind {
                ctx::FailKind::Fatal | ctx::FailKind::Incomplete => {
                    if f.kind == ctx::FailKind::Incomplete && fault.is_none() {
                        record_incomplete(&f.reason);
                    }
                    stop(&f.reason, fault);
                    format!("{what}: {}; the GPU is not used again", f.reason)
                }
                ctx::FailKind::OutOfMemory => {
                    // an upload that ran out of memory left a zeroed buffer; the shared source
                    // may be one, and the next render of the photo would reuse it
                    render::release_shared_source();
                    gpu.trim(0);
                    format!("{what}: {}", f.reason)
                }
                ctx::FailKind::Limit | ctx::FailKind::Blank | ctx::FailKind::Timeout => format!("{what}: {}", f.reason),
            };
            log::warn!("gpu: rendering on the CPU instead: {reason}");
            if render::profiling() {
                eprintln!("  gpu fallback to the CPU: {reason}");
            }
            reason
        }
        // a device error on another thread or a lost device during the render
        (Some(_), None) if BROKEN.load(Ordering::Relaxed) => {
            format!("device failure during the render: {}", unavailable_reason().unwrap_or_default())
        }
        (Some(r), None) => return Ok(r),
        // every path of `render::render` that gives up records a failure first; should one
        // not, the CPU renders it rather than nothing
        (None, None) => "GPU render: no image came back".to_string(),
    };
    record_fallback(reason.clone());
    Err(Fallback::Failed(reason))
}

/// Tests: parse and validate a WGSL module with naga, as wgpu does before it hands a shader to the driver. Needs no
/// GPU, so kernels that don't build (a duplicate definition after a merge, a type error) fail every test run, not only
/// the GPU ones.
#[cfg(test)]
pub(crate) fn validate_wgsl(name: &str, src: &str) -> Result<(), String> {
    use wgpu::naga;
    let module = naga::front::wgsl::parse_str(src).map_err(|e| format!("{name}: {}", e.emit_to_string(src)))?;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .map(|_| ())
        .map_err(|e| format!("{name}: {}", e.emit_to_string(src)))
}

#[cfg(test)]
mod tests {
    use lightcraft_pipeline::{OutputDepth, Overlay};

    /// The helper refuses what a driver would: a function defined twice (what an automatic merge of two branches
    /// touching the same kernel can leave).
    #[test]
    fn wgsl_validation_catches_a_duplicate_definition() {
        let ok = "fn f() -> f32 { return 1.0; }\n@compute @workgroup_size(1) fn main() { _ = f(); }\n";
        assert_eq!(super::validate_wgsl("ok", ok), Ok(()));
        let twice = format!("fn f() -> f32 {{ return 2.0; }}\n{ok}");
        assert!(super::validate_wgsl("twice", &twice).is_err());
    }

    #[test]
    fn all_depths_support_gpu_rendering_with_the_same_proof_and_hdr_range_exclusions() {
        for depth in [OutputDepth::U8, OutputDepth::U16, OutputDepth::F32Linear, OutputDepth::F32Hdr] {
            assert!(super::handles(depth, false, Overlay::None));
            assert!(!super::handles(depth, true, Overlay::None));
            assert!(!super::handles(depth, false, Overlay::HdrRange));
        }
        assert!(super::handles(OutputDepth::U8, false, Overlay::Spots(50)));
    }

    /// The GPU has no stage for a measured look or a source decoded for one: such a render goes to the CPU.
    #[test]
    fn a_measured_look_or_a_source_decoded_for_one_is_left_to_the_cpu() {
        use lightcraft_pipeline::looks::{Axis, CameraRgb, Look, LookLabel, register, unregister};
        let axis = |min, max| Axis { min, max, n: 2 };
        let label = LookLabel { id: "look:test/gpu", model: "X-T4", name: "Test", group: "Test", description: "" };
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        register(Look::new(label, identity, [1.0; 3], axis(0.0, 100.0), axis(-168.0, 168.0), vec![[0.5; 3]; 8]).unwrap());
        let decoded = |deferred| {
            let matrix = identity.map(|row| row.map(|v| v as f32));
            let camera = CameraRgb { model: "X-T4".into(), matrix, hue_sat: None, deferred, exposure: 1.0 };
            super::SourceInfo { raw: true, camera_rgb: Some(std::sync::Arc::new(camera)), ..Default::default() }
        };
        let req = super::RenderRequest::fit(8, 8);
        let plain = super::DevelopSettings::default();
        let mut look = plain.clone();
        look.profile.id = label.id.into();
        assert!(super::gpu_settings(&plain, &decoded(false), &req).is_ok());
        assert!(matches!(super::gpu_settings(&look, &decoded(false), &req), Err(super::Fallback::NotTried)));
        assert!(matches!(super::gpu_settings(&plain, &decoded(true), &req), Err(super::Fallback::NotTried)));
        unregister(label.id);
    }

    // An older AMD card keeps the GPU off unless the environment asks for it or the app's preference
    // (allowed, and on) governs; other cards are never held back
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_older_amd_card_is_blocked_unless_the_environment_or_the_preference_allows_it() {
        let card = Some("AMD Radeon Pro 560");
        assert!(super::older_amd_blocked(card, false, false, true), "the CLI: blocked");
        assert!(super::older_amd_blocked(card, false, true, false), "the app with the preference off: blocked");
        assert!(!super::older_amd_blocked(card, false, true, true), "the app with the preference on");
        assert!(!super::older_amd_blocked(card, true, false, false), "LIGHTCRAFT_GPU=1");
        assert!(!super::older_amd_blocked(None, false, false, true), "any other card");
    }
}
