#![expect(clippy::missing_errors_doc)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{
    RendererOptions,
    capture::{CaptureState, CapturedScreenshot},
};
use core::num::NonZeroU32;
use egui::{Context, ViewportId, ViewportIdMap, ViewportIdSet, mutex::Mutex};
use std::sync::Arc;

pub(crate) mod hdr;

impl crate::DeviceLoss {
    // wgpu reports device loss to the callback, outside the error scopes in both
    // the ordinary and the Wayland configuration paths.
    fn configure_if_live<T>(
        &self,
        #[cfg(not(target_arch = "wasm32"))] device: &wgpu::Device,
        configure: impl FnOnce() -> Result<T, crate::WgpuError>,
    ) -> Result<T, crate::WgpuError> {
        if self.is_lost() {
            return Err(crate::WgpuError::DeviceLost);
        }
        let output = configure();
        // Native configure already waits for earlier submissions. Dispatch ready loss
        // callbacks without waiting for new work on the shared queue. wgpu 30 can panic on loss.
        #[cfg(not(target_arch = "wasm32"))]
        if !self.is_lost() {
            let poll = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                device.poll(wgpu::PollType::Poll)
            }));
            match poll {
                Ok(Ok(_)) => {}
                Ok(Err(err)) if !self.is_lost() => {
                    return Err(crate::WgpuError::PollSurfaceDevice(err));
                }
                // Poll also runs host callbacks. Preserve their panic on a live device.
                Err(payload) if !self.is_lost() => std::panic::resume_unwind(payload),
                Ok(Err(_)) | Err(_) => {}
            }
        }
        if self.is_lost() {
            return Err(crate::WgpuError::DeviceLost);
        }
        output
    }
}

struct SurfaceState {
    hdr: hdr::WindowHdr,
    output: Option<SurfaceOutput>,
    capture: Option<CaptureState>,
    pending_captures: Vec<(web_time::Instant, egui::ScreenshotCallback)>,
    #[cfg(not(target_arch = "wasm32"))]
    capture_wake: Option<Arc<web_time::Instant>>,
    checked_output: Option<web_time::Instant>,
    #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
    monitor: Option<winit::monitor::MonitorHandle>,
    fresh_ui_needed: bool,
    surface: wgpu::Surface<'static>,
    // The window `surface` holds on to, if it holds one (not with `set_window_unsafe`).
    window: Option<Arc<winit::window::Window>>,
    alpha_mode: wgpu::CompositeAlphaMode,

    /// Cached for SDR windows. HDR presentation refreshes capabilities as the display changes.
    capabilities: wgpu::SurfaceCapabilities,
    width: u32,
    height: u32,
    // `width` and `height` are the size the surface is configured at,
    // which `surface_fit` keeps within the device's `max_texture_dimension_2d`; these are the
    // window's own size, and `render_scale` is how much smaller the surface is drawn.
    window_width: u32,
    window_height: u32,
    render_scale: f32,
    resizing: bool,
    needs_reconfigure: bool,
    recreate_after: Option<web_time::Instant>,
}

// egui's one-shot callback does not expose cancellation. Expire each deferred request
// separately, so a new request cannot prolong the lifetime of an older one.
fn queue_captures(
    pending: &mut Vec<(web_time::Instant, egui::ScreenshotCallback)>,
    new: Vec<egui::ScreenshotCallback>,
    timeout: Option<web_time::Duration>,
    now: web_time::Instant,
) {
    if let Some(limit) = timeout {
        pending.retain(|(queued, _)| now.saturating_duration_since(*queued) < limit);
    }
    pending.extend(new.into_iter().map(|callback| (now, callback)));
}

impl SurfaceState {
    #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
    #[expect(unsafe_code, reason = "upstream Metal live-resize workaround")]
    fn apply_metal_resize_state(&self) -> bool {
        // SAFETY: the guard borrows the surface. We only set a property under the layer lock
        // and release the guard before configuring the swapchain.
        let Some(surface) = (unsafe { self.surface.as_hal::<wgpu::hal::api::Metal>() }) else {
            return false;
        };
        surface
            .render_layer()
            .lock()
            .setPresentsWithTransaction(self.resizing);
        true
    }

    fn request_next_paint(&mut self, ctx: &Context, viewport: ViewportId) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let now = web_time::Instant::now();
        if let Some(at) = self.recreate_after.filter(|at| *at > now) {
            ctx.request_repaint_after_for(at - now, viewport);
            // eframe consumes the screenshot action on the first paint. An ordinary timed
            // repaint of a hidden window only runs logic. Wake it with a paint action when due.
            #[cfg(not(target_arch = "wasm32"))]
            if !self.pending_captures.is_empty() && self.capture_wake.as_deref() != Some(&at) {
                let ticket = Arc::new(at);
                let weak = Arc::downgrade(&ticket);
                let wake_ctx = ctx.clone();
                match std::thread::Builder::new()
                    .name("egui screenshot retry".into())
                    .spawn(move || {
                        std::thread::sleep(at.saturating_duration_since(web_time::Instant::now()));
                        if weak.upgrade().is_some() {
                            Self::request_capture_paint(&wake_ctx, viewport);
                        }
                    }) {
                    Ok(_) => self.capture_wake = Some(ticket),
                    Err(err) => {
                        // Without a worker the host can wake for logic alone. Wait once for
                        // the existing deadline, then enqueue the hidden paint on this thread.
                        log::warn!("Could not start screenshot retry worker: {err}");
                        std::thread::sleep(at.saturating_duration_since(web_time::Instant::now()));
                        Self::request_capture_paint(ctx, viewport);
                    }
                }
            }
        } else if self.pending_captures.is_empty() {
            ctx.request_repaint_of(viewport);
        } else {
            Self::request_capture_paint(ctx, viewport);
        }
    }

    fn request_capture_paint(ctx: &Context, viewport: ViewportId) {
        ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::RequestPaintWhileHidden);
        if viewport != ViewportId::ROOT {
            // The root logic pass dispatches commands for hidden secondary viewports too.
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    fn select_output(
        &mut self,
        viewport: ViewportId,
        render: &RenderState,
    ) -> Option<SurfaceOutput> {
        if !render.hdr_scene {
            return self
                .capabilities
                .formats
                .contains(&render.target_format)
                .then_some(SurfaceOutput {
                    format: render.target_format,
                    space: None,
                });
        }
        #[cfg(windows)]
        let allow_hdr = self
            .hdr
            .update_windows(&self.surface.display_hdr_info(&render.adapter));
        #[cfg(not(windows))]
        let allow_hdr = true;
        SurfaceOutput::for_hdr_scene(&self.capabilities, viewport, allow_hdr)
    }

    fn display_output(&self) -> crate::DisplayOutput {
        let color_space = self.output.and_then(|output| output.space);
        crate::DisplayOutput {
            format: self.output.map(|output| output.format),
            color_space,
            headroom: color_space.and(self.hdr.headroom),
        }
    }
}

impl RenderState {
    fn publish_output(&self, current: crate::DisplayOutput) -> Result<bool, crate::WgpuError> {
        let mut previous = self.display_output.write();
        // Loss can arrive after configuration while we wait for a display reader.
        if self.is_device_lost() {
            *previous = Default::default();
            return Err(crate::WgpuError::DeviceLost);
        }
        // eframe may already have built the photo callback with the previous rendition or peak.
        let fresh_ui_needed = previous.color_space != current.color_space
            || previous.headroom.filter(|h| *h > 1.0) != current.headroom.filter(|h| *h > 1.0);
        *previous = current;
        Ok(fresh_ui_needed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SurfaceOutput {
    format: wgpu::TextureFormat,
    space: Option<wgpu::SurfaceColorSpace>,
}

impl SurfaceOutput {
    fn for_hdr_scene(
        caps: &wgpu::SurfaceCapabilities,
        viewport: ViewportId,
        allow_hdr: bool,
    ) -> Option<Self> {
        use wgpu::{SurfaceColorSpace as S, SurfaceColorSpaces as Cs, TextureFormat as F};
        if allow_hdr && viewport == ViewportId::ROOT {
            if let Some(format) = crate::preferred_hdr_framebuffer_format(caps) {
                return Some(Self {
                    format,
                    space: Some(S::ExtendedSrgbLinear),
                });
            }
            // PQ-only pairs need not appear in the list of formats that accept Auto.
            if cfg!(all(target_os = "linux", feature = "wayland-hdr"))
                && let Some(format) = [F::Rgba16Float, F::Rgb10a2Unorm]
                    .into_iter()
                    .find(|&f| caps.color_spaces(f).contains(Cs::BT2100_PQ))
            {
                return Some(Self {
                    format,
                    space: Some(S::Bt2100Pq),
                });
            }
        }
        let format = crate::preferred_framebuffer_format(&caps.formats).ok()?;
        Some(Self {
            format,
            space: None,
        })
    }
}

/// The size to configure a window's surface at, and the factor egui
/// draws it at, so that neither side exceeds `max_side` (the device's
/// `max_texture_dimension_2d`).
///
/// `Surface::configure` rejects a larger surface, and wgpu reports that as an uncaptured
/// validation error, which panics: a window bigger than the GPU's limit (restored at another
/// monitor's scale, stretched across monitors, …) closed the app before it opened. Both sides
/// shrink by the same factor and egui draws at that factor, so the whole window is drawn into
/// the surface. Where the swapchain is stretched over the window (DX12 uses
/// `DXGI_SCALING_STRETCH`) it fills the window and lines up with the pointer, only softer;
/// wgpu's GL backend copies it unscaled into a corner instead. Degraded either way, but not a
/// crash. A window within the limit is returned unchanged, with a factor of 1. The longer side
/// becomes exactly `max_side`, and a side that isn't zero never becomes zero (an empty surface
/// can't be configured either).
pub fn surface_fit(width: u32, height: u32, max_side: u32) -> (u32, u32, f32) {
    let max_side = max_side.max(1);
    if width <= max_side && height <= max_side {
        return (width, height, 1.0);
    }
    let longest = width.max(height);
    let scale = (f64::from(max_side) / f64::from(longest)).min(1.0);
    // `as` saturates and `scale` is finite and in (0, 1]: no overflow, NaN or panic. The longer
    // side is set rather than computed, so floating-point rounding can't leave it a pixel short.
    let fit = |side: u32| {
        if side == 0 {
            0
        } else if side == longest {
            max_side
        } else {
            ((f64::from(side) * scale).floor() as u32).clamp(1, max_side)
        }
    };
    (fit(width), fit(height), scale as f32)
}

/// Removes the entries of `surfaces` that `remove` selects and drops them, or, while
/// `device_lost`, passes them to `leak` for backend-specific cleanup.
///
/// When a frame is presented after its device was lost, wgpu keeps the frame in the surface,
/// and wgpu's Vulkan backend panics when that surface is dropped (`Trying to destroy a
/// SwapchainAcquireSemaphore that is still in use by a SurfaceTexture`,
/// <https://github.com/gfx-rs/wgpu/issues/9277>).
///
/// Remove the leak once the oldest `wgpu` release this crate supports includes the fix for
/// wgpu#9277 (wgpu 30.0.2 does not).
fn remove_surfaces<T>(
    surfaces: &mut ViewportIdMap<T>,
    mut remove: impl FnMut(ViewportId) -> bool,
    device_lost: bool,
    mut leak: impl FnMut(T),
) {
    let ids: Vec<ViewportId> = surfaces.keys().copied().filter(|id| remove(*id)).collect();
    for id in ids {
        let Some(surface) = surfaces.remove(&id) else {
            continue;
        };
        if device_lost {
            leak(surface);
        }
    }
}

/// Whether [`remove_surfaces`] leaks the surfaces it removes: only after the device was lost,
/// and only on Vulkan, the backend that panics when such a surface is dropped. On other
/// backends the surfaces are dropped and their windows released.
fn leaks_removed_surfaces(device_lost: bool, backend: wgpu::Backend) -> bool {
    device_lost && backend == wgpu::Backend::Vulkan
}

/// The longest [`Painter::wait_for_screenshots`] blocks for a new screenshot's submission, and
/// [`Painter::finish_screenshots`] for the submissions still running when the app closes.
const SCREENSHOT_WAIT_TIMEOUT: core::time::Duration = core::time::Duration::from_secs(1);

/// How long after a timed-out wait, or a check that found a readback still running,
/// [`Painter::wait_for_screenshots`] asks for the next pass, which checks again.
const SCREENSHOT_RECHECK_INTERVAL: core::time::Duration = core::time::Duration::from_millis(100);

/// A screenshot's submission that [`Painter::wait_for_screenshots`] has not finished waiting
/// for.
#[derive(Debug)]
enum PendingScreenshot {
    /// A new submission, waited for for at most [`SCREENSHOT_WAIT_TIMEOUT`].
    Wait(wgpu::SubmissionIndex),

    /// A submission whose wait timed out. The device is checked with [`wgpu::PollType::Poll`],
    /// which does not block, until no screenshot readback is running. A wait with a zero
    /// timeout would not block either, but wgpu's DX12 backend registers a fence event for each
    /// such wait.
    Recheck,
}

impl PendingScreenshot {
    fn poll_type(&self) -> wgpu::PollType {
        match self {
            Self::Wait(submission) => wgpu::PollType::Wait {
                submission_index: Some(submission.clone()),
                timeout: Some(SCREENSHOT_WAIT_TIMEOUT),
            },
            Self::Recheck => wgpu::PollType::Poll,
        }
    }

    /// What is still pending after a poll of this kind returned `result`, with
    /// `readbacks_running` telling whether a screenshot readback has not finished yet: a
    /// [`Self::Recheck`] after a timed-out wait or a successful check while a readback is
    /// running, otherwise nothing (the wait succeeded, no readback is running, or the poll
    /// failed).
    fn after(
        &self,
        result: &Result<wgpu::PollStatus, wgpu::PollError>,
        readbacks_running: bool,
    ) -> Option<Self> {
        match (self, result) {
            (Self::Wait(_), Err(wgpu::PollError::Timeout)) | (Self::Recheck, Ok(_))
                if readbacks_running =>
            {
                Some(Self::Recheck)
            }
            _ => None,
        }
    }
}

/// Runs `f` and returns an error it raises on `device`, instead of
/// handing it to wgpu's uncaptured-error handler, which panics by default.
///
/// eframe configures a window's surface before the app is created, so no app code can install
/// a handler in time, and a surface the device can't configure closed the app before its window
/// appeared: wgpu's GL backend on a 2015 Intel driver timed out waiting for the GPU to go idle
/// (`ConfigureSurfaceError::GpuWaitTimeout`). Returned as an error instead, eframe returns
/// `Error::Wgpu` and the app can fall back (for example to OpenGL).
///
/// Validation, out-of-memory and internal errors are caught, one scope each; each scope keeps
/// the first error of its kind, and a validation error is returned before an out-of-memory one,
/// which is returned before an internal one. Not caught: a lost device (wgpu reports that only
/// to the device-lost callback, so `f` seems to succeed), a panic inside `f`, and errors raised
/// on other threads (wgpu's error scopes belong to the calling thread).
pub async fn catch_errors<T>(
    device: &wgpu::Device,
    f: impl FnOnce() -> T,
) -> Result<T, wgpu::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    // Should `f` panic, the guards pop their scopes as they drop, innermost first.
    let value = f();
    // Popped innermost first, as wgpu requires; each pop takes effect at once.
    let internal = internal.pop();
    let out_of_memory = out_of_memory.pop();
    let validation = validation.pop();
    let (validation, out_of_memory, internal) =
        (validation.await, out_of_memory.await, internal.await);
    match validation.or(out_of_memory).or(internal) {
        Some(error) => Err(error),
        None => Ok(value),
    }
}

/// Everything you need to paint egui with [`wgpu`] on [`winit`].
///
/// Alternatively you can use [`crate::Renderer`] directly.
///
/// NOTE: all egui viewports share the same painter.
pub struct Painter {
    context: Context,
    config: WgpuConfiguration,
    options: RendererOptions,
    support_transparent_backbuffer: bool,

    /// Set once the transparency warning has been logged.
    warned_no_transparency: bool,

    /// The newest submission that takes a screenshot that [`Self::wait_for_screenshots`] has
    /// not finished waiting for.
    pending_screenshot: Option<PendingScreenshot>,

    /// Readbacks completed by wgpu, whose app callbacks run in [`Self::wait_for_screenshots`].
    completed_screenshots: Arc<Mutex<Vec<CapturedScreenshot>>>,

    /// Each running screenshot readback holds a clone until wgpu runs or drops its callback,
    /// so a strong count above 1 means a readback has not finished.
    running_readbacks: Arc<()>,

    instance: wgpu::Instance,
    render_state: Option<RenderState>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,

    /// Viewports whose transparency differs from `support_transparent_backbuffer`
    /// ([`Self::set_viewport_transparent`]).
    transparent: ViewportIdMap<bool>,
}

impl Painter {
    /// Manages [`wgpu`] state, including surface state, required to render egui.
    ///
    /// Only the [`wgpu::Instance`] is initialized here. Device selection and the initialization
    /// of render + surface state is deferred until the painter is given its first window target
    /// via [`set_window()`](Self::set_window). (Ensuring that a device that's compatible with the
    /// native window is chosen)
    ///
    /// Before calling [`paint_and_update_textures()`](Self::paint_and_update_textures) a
    /// [`wgpu::Surface`] must be initialized (and corresponding render state) by calling
    /// [`set_window()`](Self::set_window) once you have
    /// a [`winit::window::Window`] with a valid `.raw_window_handle()`
    /// associated.
    pub async fn new(
        context: Context,
        config: WgpuConfiguration,
        support_transparent_backbuffer: bool,
        options: RendererOptions,
    ) -> Self {
        let instance = config.wgpu_setup.new_instance().await;

        Self {
            context,
            config,
            options,
            support_transparent_backbuffer,
            warned_no_transparency: false,
            pending_screenshot: None,
            completed_screenshots: Default::default(),
            running_readbacks: Arc::new(()),

            instance,
            render_state: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),
            transparent: Default::default(),
        }
    }

    /// Sets whether the surface of `viewport_id` has a transparent backbuffer; `None` takes the
    /// painter's own setting (the `support_transparent_backbuffer` given to [`Self::new`]).
    ///
    /// Call it before [`set_window`](Self::set_window) to create the surface with it. A surface
    /// that exists already is reconfigured before its next paint when its alpha mode changes.
    pub fn set_viewport_transparent(&mut self, viewport_id: ViewportId, transparent: Option<bool>) {
        let was = self.viewport_transparent(viewport_id);
        match transparent {
            Some(transparent) if transparent != self.support_transparent_backbuffer => {
                self.transparent.insert(viewport_id, transparent);
            }
            _ => {
                self.transparent.remove(&viewport_id);
            }
        }
        let now = self.viewport_transparent(viewport_id);
        if was == now {
            return;
        }
        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        let supported = &surface_state.capabilities.alpha_modes;
        let alpha_mode = Self::alpha_mode(&mut self.warned_no_transparency, now, supported);
        if surface_state.alpha_mode != alpha_mode {
            surface_state.alpha_mode = alpha_mode;
            surface_state.needs_reconfigure = true;
        }
    }

    /// Whether `viewport_id` has a surface: a window without one shows nothing painted yet.
    pub fn has_surface(&self, viewport_id: ViewportId) -> bool {
        self.surfaces.contains_key(&viewport_id)
    }

    /// Whether the surface of `viewport_id` has a transparent backbuffer.
    pub fn viewport_transparent(&self, viewport_id: ViewportId) -> bool {
        self.transparent
            .get(&viewport_id)
            .copied()
            .unwrap_or(self.support_transparent_backbuffer)
    }

    /// The alpha mode of a surface that supports `supported`, logging the first time a
    /// transparent one has none with transparency.
    fn alpha_mode(
        warned_no_transparency: &mut bool,
        transparent: bool,
        supported: &[wgpu::CompositeAlphaMode],
    ) -> wgpu::CompositeAlphaMode {
        let alpha_mode = composite_alpha_mode(transparent, supported);
        if transparent && alpha_mode == wgpu::CompositeAlphaMode::Auto && !*warned_no_transparency {
            *warned_no_transparency = true;
            log::warn!(
                "Transparent window was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
            );
        }
        alpha_mode
    }

    /// Get the [`RenderState`].
    ///
    /// Will return [`None`] if the render state has not been initialized yet.
    pub fn render_state(&self) -> Option<RenderState> {
        self.render_state.clone()
    }

    /// The surface configuration (present mode, frame latency) the surfaces are configured with.
    pub fn surface_config(&self) -> SurfaceConfig {
        self.config.surface
    }

    /// Change the surface configuration (present mode, frame latency) at runtime.
    ///
    /// All surfaces are reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_surface_config(&mut self, surface_config: SurfaceConfig) {
        if self.config.surface == surface_config {
            return;
        }

        self.config.surface = surface_config;

        #[expect(clippy::iter_over_hash_type)]
        for surface in self.surfaces.values_mut() {
            surface.needs_reconfigure = true;
        }
    }

    fn configure_surface(
        viewport: ViewportId,
        state: &mut SurfaceState,
        render: &RenderState,
        config: &WgpuConfiguration,
    ) -> Result<(), crate::WgpuError> {
        // A resize can arrive before paint replaces a lost surface. The replacement
        // will use the latest dimensions and configuration.
        if state.recreate_after.is_some() {
            return Ok(());
        }
        let result = render.device_lost.configure_if_live(
            #[cfg(not(target_arch = "wasm32"))]
            &render.device,
            || Self::configure_output(viewport, state, render, &config.surface),
        );
        let next = result.as_ref().ok().copied().flatten();
        if state.output != next {
            // Windows measurements and Wayland surface feedback survive swapchain changes.
            #[cfg(not(any(windows, all(target_os = "linux", feature = "wayland-hdr"))))]
            {
                state.hdr = Default::default();
            }
            state.capture = None;
        }
        state.output = next;
        state.needs_reconfigure = false;
        if matches!(result, Err(crate::WgpuError::DeviceLost)) {
            // All viewports share the device, even when a secondary surface fails first.
            *render.display_output.write() = Default::default();
        } else if viewport == ViewportId::ROOT {
            state.fresh_ui_needed |= render
                .publish_output(state.display_output())
                .inspect_err(|_| state.output = None)?;
        }
        state.recreate_after = match &result {
            Ok(_) | Err(crate::WgpuError::DeviceLost) => None,
            Err(err) => {
                log::warn!("Cannot configure {viewport:?}: {err}");
                Some(web_time::Instant::now() + hdr::REFRESH_INTERVAL)
            }
        };
        result.map(|_| ())
    }

    fn configure_output(
        viewport: ViewportId,
        surface_state: &mut SurfaceState,
        render_state: &RenderState,
        config: &SurfaceConfig,
    ) -> Result<Option<SurfaceOutput>, crate::WgpuError> {
        profiling::function_scope!();

        let SurfaceConfig {
            present_mode,
            desired_maximum_frame_latency,
        } = *config;

        // Transaction presentation can hold a drawable during AppKit live resize. Keep the
        // configured low-latency path normally, but use three Metal drawables while resizing.
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        let desired_maximum_frame_latency = if surface_state.resizing {
            Some(desired_maximum_frame_latency.unwrap_or(2).max(2))
        } else {
            desired_maximum_frame_latency
        };

        let width = surface_state.width;
        let height = surface_state.height;

        if width == 0 || height == 0 {
            return Ok(None);
        }
        surface_state.checked_output = Some(web_time::Instant::now());
        if render_state.hdr_scene {
            surface_state.capabilities = surface_state
                .surface
                .get_capabilities(&render_state.adapter);
        }
        let output = surface_state
            .select_output(viewport, render_state)
            .ok_or(crate::WgpuError::NoSurfaceFormatsAvailable)?;
        let surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: output.format,
            color_space: output.space.unwrap_or_default(),
            width,
            height,
            present_mode,
            alpha_mode: if surface_state
                .capabilities
                .alpha_modes
                .contains(&surface_state.alpha_mode)
            {
                surface_state.alpha_mode
            } else {
                wgpu::CompositeAlphaMode::Auto
            },
            view_formats: vec![],
            desired_maximum_frame_latency: desired_maximum_frame_latency.unwrap_or(2),
        };

        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        {
            let levels = surface_state.hdr.levels();
            pollster::block_on(lightcraft_wincolor::vulkan::configure(
                &mut surface_state.surface,
                &render_state.device,
                &surf_config,
                levels,
                hdr::PQ_REFERENCE_WHITE,
                surface_state.hdr.windows_scrgb,
            ))
            .map_err(crate::WgpuError::ConfigureSurface)?;
        }
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(all(target_os = "linux", feature = "wayland-hdr"))
        ))]
        pollster::block_on(catch_errors(&render_state.device, || {
            surface_state
                .surface
                .configure(&render_state.device, &surf_config);
        }))
        .map_err(crate::WgpuError::ConfigureSurface)?;
        #[cfg(target_arch = "wasm32")]
        surface_state
            .surface
            .configure(&render_state.device, &surf_config);
        Ok(Some(output))
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`]
    ///
    /// This creates a [`wgpu::Surface`] for the given Window (as well as initializing render
    /// state if needed) that is used for egui rendering.
    ///
    /// This must be called before trying to render via
    /// [`paint_and_update_textures`](Self::paint_and_update_textures)
    ///
    /// # Portability
    ///
    /// _In particular it's important to note that on Android a it's only possible to create
    /// a window surface between `Resumed` and `Paused` lifecycle events, and Winit will panic on
    /// attempts to query the raw window handle while paused._
    ///
    /// On Android [`set_window`](Self::set_window) should be called with `Some(window)` for each
    /// `Resumed` event and `None` for each `Paused` event. Currently, on all other platforms
    /// [`set_window`](Self::set_window) may be called with `Some(window)` as soon as you have a
    /// valid [`winit::window::Window`].
    ///
    /// # Errors
    /// If the provided wgpu configuration does not match an available device.
    pub async fn set_window(
        &mut self,
        viewport_id: ViewportId,
        window: Option<Arc<winit::window::Window>>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = self.instance.create_surface(Arc::clone(&window))?;
                self.add_surface(surface, Some(window), viewport_id, size)
                    .await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
            self.clear_root_output();
        }
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`] without taking ownership of the window.
    ///
    /// Like [`set_window`](Self::set_window) except:
    ///
    /// # Safety
    /// The user is responsible for ensuring that the window is alive for as long as it is set.
    #[expect(unsafe_code, reason = "upstream borrowed-window API")]
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                // SAFETY: the caller keeps the window and its raw handles valid while this
                // surface is installed. This function never transfers ownership of the window.
                let surface = unsafe {
                    self.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(&window)?)?
                };
                self.add_surface(surface, None, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
            self.clear_root_output();
        }
        Ok(())
    }

    /// Creates the render state with no window, if it does not exist yet.
    ///
    /// No surface is created or installed. See [`RenderState::create_without_surface`].
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn init_render_state_without_surface(
        &mut self,
        target_format: fn(&wgpu::AdapterInfo) -> wgpu::TextureFormat,
    ) -> Result<(), crate::WgpuError> {
        if self.render_state.is_none() {
            self.render_state = Some(
                RenderState::create_without_surface(
                    &self.config,
                    &self.instance,
                    target_format,
                    self.options,
                )
                .await?,
            );
        }
        Ok(())
    }

    /// Like [`Self::set_window`], but checks a new surface against the existing render state first.
    ///
    /// For render state created by [`Self::init_render_state_without_surface`], whose adapter and
    /// target format were chosen before any window existed. If the adapter cannot present to the
    /// window at all, or not in the render state's target format, this returns an error and
    /// keeps nothing for `viewport_id`, where [`Self::set_window`] could panic while configuring
    /// the surface. Without render state it behaves exactly like [`Self::set_window`] with
    /// `Some(window)`, which picks an adapter compatible with this window.
    ///
    /// # Errors
    /// [`crate::WgpuError::NoSurfaceFormatsAvailable`] if the adapter cannot present the window
    /// in the target format; otherwise the errors of [`Self::set_window`].
    pub async fn set_window_checked(
        &mut self,
        viewport_id: ViewportId,
        window: Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_checked");
        if self.surfaces.contains_key(&viewport_id) {
            return Ok(());
        }
        let size = window.inner_size();
        let surface = self.instance.create_surface(Arc::clone(&window))?;
        if let Some(render_state) = &self.render_state
            && !render_state.hdr_scene
        {
            let formats = surface.get_capabilities(&render_state.adapter).formats;
            if !formats.contains(&render_state.target_format) {
                log::warn!(
                    "The adapter cannot present this window in {:?}; supported formats: {formats:?}",
                    render_state.target_format
                );
                return Err(crate::WgpuError::NoSurfaceFormatsAvailable);
            }
        }
        self.add_surface(surface, Some(window), viewport_id, size)
            .await
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Result<(), crate::WgpuError> {
        self.check_device()?;
        // The device is kept for `catch_errors` below.
        let render_state = match self.render_state.take() {
            Some(render_state) => render_state,
            None => {
                RenderState::create(&self.config, &self.instance, Some(&surface), self.options)
                    .await?
            }
        };
        let device = render_state.device.clone();
        self.render_state = Some(render_state);
        // A surface the device can't configure is returned as an error
        // instead of wgpu's default handler panicking; for the root window at start-up, eframe
        // returns it as `Error::Wgpu` before the app is created, and the app can fall back.
        // Nothing is kept for the window. A window whose size is zero here is first configured
        // later, on resize, outside this.
        let installed = catch_errors(&device, || {
            self.install_surface(surface, window, viewport_id, size.width, size.height, false)
        })
        .await
        .map_err(crate::WgpuError::ConfigureSurface)
        .and_then(|result| result);
        if let Err(error) = installed {
            self.remove_surfaces(|id| id == viewport_id);
            if viewport_id == ViewportId::ROOT {
                self.clear_root_output();
            }
            self.depth_texture_view.remove(&viewport_id);
            self.msaa_texture_view.remove(&viewport_id);
            return Err(error);
        }
        Ok(())
    }

    /// Inserts a freshly created surface into [`Self::surfaces`] and configures it.
    ///
    /// Render state must already be initialised before calling this.
    // NOTE: The same assumption is already required by `resize_and_generate_depth_texture_view_and_msaa_view`.
    fn install_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
    ) -> Result<(), crate::WgpuError> {
        let render_state = self
            .render_state
            .as_ref()
            .expect("install_surface called before render_state initialization");
        let capabilities = surface.get_capabilities(&render_state.adapter);
        let transparent = self.viewport_transparent(viewport_id);
        let alpha_mode = Self::alpha_mode(
            &mut self.warned_no_transparency,
            transparent,
            &capabilities.alpha_modes,
        );
        // Store the fitted size, so nothing configures the window's own.
        // `render_scale` starts at 1 so that the resize below, which sets it, logs the fit once.
        let (fit_width, fit_height, _) = surface_fit(width, height, self.max_surface_side());
        self.surfaces.insert(
            viewport_id,
            SurfaceState {
                hdr: Default::default(),
                output: None,
                capture: None,
                pending_captures: Vec::new(),
                #[cfg(not(target_arch = "wasm32"))]
                capture_wake: None,
                checked_output: None,
                #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
                monitor: None,
                fresh_ui_needed: false,
                surface,
                window,
                width: fit_width,
                height: fit_height,
                window_width: width,
                window_height: height,
                render_scale: 1.0,
                alpha_mode,
                capabilities,
                resizing,
                needs_reconfigure: false,
                recreate_after: None,
            },
        );
        let Some(width) = NonZeroU32::new(width) else {
            log::debug!("The window width was zero; skipping generate textures");
            return Ok(());
        };
        let Some(height) = NonZeroU32::new(height) else {
            log::debug!("The window height was zero; skipping generate textures");
            return Ok(());
        };
        self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height)
    }

    /// Returns the maximum texture dimension supported if known
    ///
    /// This API will only return a known dimension after `set_window()` has been called
    /// at least once, since the underlying device and render state are initialized lazily
    /// once we have a window (that may determine the choice of adapter/device).
    pub fn max_texture_side(&self) -> Option<usize> {
        self.render_state
            .as_ref()
            .map(|rs| rs.device.limits().max_texture_dimension_2d as usize)
    }

    /// The largest side a surface may be configured at, or no limit
    /// before the device exists (nothing is configured then).
    fn max_surface_side(&self) -> u32 {
        self.render_state
            .as_ref()
            .map_or(u32::MAX, |rs| rs.device.limits().max_texture_dimension_2d)
    }

    fn resize_and_generate_depth_texture_view_and_msaa_view(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        self.check_device()?;
        // Configure the surface, and size the depth and MSAA textures,
        // within the device's limit; `surface_fit` keeps a non-zero side non-zero.
        let max_side = self.max_surface_side();
        let (window_width, window_height) = (width_in_pixels.get(), height_in_pixels.get());
        let (width, height, render_scale) = surface_fit(window_width, window_height, max_side);

        let render_state = self.render_state.as_ref().unwrap();
        let surface_state = self.surfaces.get_mut(&viewport_id).unwrap();

        if render_scale < 1.0 && surface_state.render_scale >= 1.0 {
            log::warn!(
                "the window is {window_width} × {window_height} pixels, more than this GPU draws \
                 ({max_side} a side): drawing it at {width} × {height} and scaling it up"
            );
        }
        surface_state.width = width;
        surface_state.height = height;
        surface_state.window_width = window_width;
        surface_state.window_height = window_height;
        surface_state.render_scale = render_scale;

        if let Some(depth_format) = self.options.depth_stencil_format {
            self.depth_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_depth_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: depth_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[depth_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }

        if let Some(render_state) = (self.options.msaa_samples > 1)
            .then_some(self.render_state.as_ref())
            .flatten()
        {
            let texture_format = render_state.target_format;
            self.msaa_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_msaa_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[texture_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
        Self::configure_surface(viewport_id, surface_state, render_state, &self.config)
    }

    /// Handles changes of the resizing state.
    ///
    /// Should be called prior to the first [`Painter::on_window_resized`] call and after the last in
    /// the chain. Used to apply platform-specific logic, e.g. OSX Metal window resize jitter fix.
    pub fn on_window_resize_state_change(&mut self, viewport_id: ViewportId, resizing: bool) {
        profiling::function_scope!();

        if self.check_device().is_err() {
            return;
        }
        let Some(state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if state.resizing == resizing {
            if resizing {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call while resizing"
                );
            } else {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call after resizing"
                );
            }
            return;
        }

        // Set before reconfiguring so macOS live resize uses the temporary latency bump above.
        state.resizing = resizing;

        // Resizing is a bit tricky on macOS.
        // It requires enabling ["present_with_transaction"](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction)
        // flag to avoid jittering during the resize. Even though resize jittering on macOS
        // is common across rendering backends, the solution for wgpu/metal is known.
        //
        // See https://github.com/emilk/egui/issues/903
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        if let Some(render_state) = self.render_state.as_ref()
            && state.apply_metal_resize_state()
        {
            let _ = Self::configure_surface(viewport_id, state, render_state, &self.config);
        }
    }

    pub fn on_window_resized(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        if self.surfaces.contains_key(&viewport_id) {
            let _ = self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width_in_pixels,
                height_in_pixels,
            );
        } else {
            log::warn!(
                "Ignoring window resize notification with no surface created via Painter::set_window()"
            );
        }
    }

    /// Returns the approximate seconds spent waiting for vsync, or `None` when no frame
    /// was presented. An occluded window can still produce a screenshot.
    ///
    /// When a sized surface exists, screenshot callbacks are taken from `capture_data`
    /// and deferred if the surface is recovering. The painter drops expired requests during
    /// paint. Hosts that set [`crate::WgpuConfiguration::deferred_capture_timeout`]
    /// provide their own fallback. Without a sized surface the callbacks stay in `capture_data`.
    /// Completed readbacks are delivered by [`Self::wait_for_screenshots`].
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: &mut Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> Option<f32> {
        profiling::function_scope!();

        /// Guard to ensure that commands are always submitted to the renderer queue
        /// so that calls to [`write_buffer()`](https://docs.rs/wgpu/latest/wgpu/struct.Queue.html#method.write_buffer)
        /// are completed even if we take a codepath which doesn't submit commands and avoids
        /// internal buffers growing indefinitely.
        ///
        /// This may happen, for example, if no output frame is resolved.
        /// See <https://github.com/emilk/egui/pull/7928> for full context.
        struct RendererQueueGuard<'q> {
            render: &'q RenderState,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                if !self.commands_submitted
                    && !self.render.is_device_lost()
                    && !std::thread::panicking()
                {
                    self.render.queue.submit([]);
                }
                // Cover all exits, including loss during acquisition or submission.
                if self.render.is_device_lost() {
                    *self.render.display_output.write() = Default::default();
                }
            }
        }

        if self.check_device().is_err() {
            textures_delta.clear();
            return None;
        }
        let mut vsync_sec = 0.0;

        // The frame is drawn at the window's size now, even when its `Resized` event is still
        // queued: while macOS resizes a window, it asks for frames before winit delivers that
        // event, and a surface of the old size would be scaled to the new one.
        let size = window.inner_size();
        if let Some(surface_state) = self.surfaces.get(&viewport_id)
            && (surface_state.window_width, surface_state.window_height)
                != (size.width, size.height)
            && let (Some(width), Some(height)) =
                (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            let _ = self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width,
                height,
            );
        }

        if self.check_device().is_err() {
            textures_delta.clear();
            return None;
        }
        let render_state = self.render_state.as_ref()?;

        let mut render_queue_guard = RendererQueueGuard {
            render: render_state,
            commands_submitted: false,
        };

        let transparent = self.viewport_transparent(viewport_id);
        let surface_state = self.surfaces.get_mut(&viewport_id)?;
        // A surface without a size was never configured, so it has no frame to present or
        // capture. The screenshot callbacks stay in `capture_data`.
        if surface_state.width == 0 || surface_state.height == 0 {
            return None;
        }

        let tracks_hdr = render_state.hdr_scene && viewport_id == ViewportId::ROOT;

        // Keep the window dimensions and textures until the new swapchain is ready.
        if surface_state
            .recreate_after
            .is_some_and(|at| web_time::Instant::now() >= at)
        {
            match self.instance.create_surface(Arc::clone(window)) {
                Ok(surface) => {
                    // Keep the old swapchain available for Vulkan's loss cleanup.
                    if render_state.is_device_lost() {
                        textures_delta.clear();
                        return None;
                    }
                    surface_state.capabilities = surface.get_capabilities(&render_state.adapter);
                    surface_state.alpha_mode = Self::alpha_mode(
                        &mut self.warned_no_transparency,
                        transparent,
                        &surface_state.capabilities.alpha_modes,
                    );
                    if render_state.is_device_lost() {
                        textures_delta.clear();
                        return None;
                    }
                    surface_state.surface = surface;
                    #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
                    if surface_state.resizing {
                        surface_state.apply_metal_resize_state();
                    }
                    surface_state.output = None;
                    // The Wayland feedback object still belongs to this native window.
                    #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
                    {
                        surface_state.hdr = Default::default();
                    }
                    surface_state.capture = None;
                    surface_state.needs_reconfigure = true;
                    surface_state.recreate_after = None;
                }
                Err(err) => {
                    log::warn!("Cannot recreate {viewport_id:?}: {err}");
                    surface_state.recreate_after =
                        Some(web_time::Instant::now() + hdr::REFRESH_INTERVAL);
                }
            }
        }

        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });

        // Upload all resources for the GPU.
        // A surface fitted within the GPU's limit is drawn smaller.
        let screen_descriptor = renderer::ScreenDescriptor {
            size_in_pixels: [surface_state.width, surface_state.height],
            pixels_per_point: pixels_per_point * surface_state.render_scale,
        };

        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, image_deltas) in textures_delta.set.drain() {
                for image_delta in image_deltas {
                    renderer.update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &image_delta,
                    );
                }
            }
        }

        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
        if tracks_hdr {
            let monitor = window.current_monitor();
            if surface_state.monitor != monitor {
                surface_state.monitor = monitor;
                surface_state.checked_output = None;
                #[cfg(not(windows))]
                {
                    surface_state.hdr.last_read = None;
                }
            }
        }

        if surface_state.width > 0
            && surface_state.height > 0
            && surface_state.recreate_after.is_none()
            && !surface_state.needs_reconfigure
            && tracks_hdr
            && surface_state
                .checked_output
                .is_none_or(|last| last.elapsed() >= hdr::REFRESH_INTERVAL)
        {
            surface_state.checked_output = Some(web_time::Instant::now());
            surface_state.capabilities = surface_state
                .surface
                .get_capabilities(&render_state.adapter);
            surface_state.needs_reconfigure =
                surface_state.select_output(viewport_id, render_state) != surface_state.output;
        }
        if surface_state.needs_reconfigure && surface_state.recreate_after.is_none() {
            let _ = Self::configure_surface(viewport_id, surface_state, render_state, &self.config);
        }

        if render_state.is_device_lost() {
            textures_delta.clear();
            return None;
        }
        if !capture_data.is_empty() || !surface_state.pending_captures.is_empty() {
            queue_captures(
                &mut surface_state.pending_captures,
                core::mem::take(capture_data),
                self.config.deferred_capture_timeout,
                web_time::Instant::now(),
            );
            #[cfg(not(target_arch = "wasm32"))]
            if surface_state.pending_captures.is_empty() {
                surface_state.capture_wake = None;
            }
        }
        #[cfg(windows)]
        let new_levels = false;
        #[cfg(not(windows))]
        let new_levels = tracks_hdr
            && surface_state.output.is_some_and(|output| {
                surface_state.hdr.refresh(
                    window,
                    &surface_state.surface,
                    render_state,
                    output.space,
                )
            });
        if new_levels {
            // Keep the last frame visible until the next paint installs the matching metadata.
            surface_state.needs_reconfigure = true;
        } else if tracks_hdr {
            let Ok(refresh) = render_state.publish_output(surface_state.display_output()) else {
                surface_state.output = None;
                textures_delta.clear();
                return None;
            };
            surface_state.fresh_ui_needed |= refresh;
        }
        let mut skip_frame = || {
            if !render_state.is_device_lost() {
                render_state.queue.submit([]);
            }
            render_queue_guard.commands_submitted = true;
            let mut renderer = render_state.renderer.write();
            for id in textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        };
        let fresh_ui = std::mem::take(&mut surface_state.fresh_ui_needed);
        let Some(output) = surface_state.output.filter(|_| !new_levels && !fresh_ui) else {
            surface_state.request_next_paint(&self.context, viewport_id);
            skip_frame();
            return None;
        };
        let capture = !surface_state.pending_captures.is_empty();
        if tracks_hdr {
            self.context
                .request_repaint_after_for(hdr::REFRESH_INTERVAL, viewport_id);
        }
        let pq = output.space == Some(wgpu::SurfaceColorSpace::Bt2100Pq);
        let white = if output.space.is_some() {
            surface_state.hdr.white
        } else {
            1.0
        };
        let transform_output = pq || white != 1.0 || output.format != render_state.target_format;

        let output_frame = {
            profiling::scope!("get_current_texture");
            // This is what vsync-waiting happens on my Mac.
            let start = web_time::Instant::now();
            let output_frame = surface_state.surface.get_current_texture();
            vsync_sec += start.elapsed().as_secs_f32();
            output_frame
        };

        if render_state.is_device_lost() {
            textures_delta.clear();
            return None;
        }
        // Occluded windows can capture offscreen. A lost or outdated surface must first
        // select its output again so the UI uses the rendition for the current display.
        let output_frame = match output_frame {
            wgpu::CurrentSurfaceTexture::Success(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                surface_state.needs_reconfigure = true;
                self.context.request_repaint_of(viewport_id);
                Some(frame)
            }
            other => {
                let action = (*self.config.on_surface_status)(&other);
                match action {
                    SurfaceErrorAction::Reconfigure => {
                        surface_state.needs_reconfigure = true;
                        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
                        {
                            surface_state.hdr = Default::default();
                        }
                    }
                    SurfaceErrorAction::RecreateSurface => {
                        surface_state.output = None;
                        surface_state.recreate_after = Some(web_time::Instant::now());
                    }
                    SurfaceErrorAction::SkipFrame => {}
                }
                let recover = !matches!(action, SurfaceErrorAction::SkipFrame);
                if recover {
                    if viewport_id == ViewportId::ROOT {
                        *render_state.display_output.write() = Default::default();
                    }
                    surface_state.request_next_paint(&self.context, viewport_id);
                }
                if recover || !capture {
                    skip_frame();
                    return None;
                }
                None
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            surface_state.capture_wake = None;
        }
        let capture_data = std::mem::take(&mut surface_state.pending_captures)
            .into_iter()
            .map(|(_, callback)| callback)
            .collect();
        let user_cmd_bufs = render_state.renderer.write().update_buffers(
            &render_state.device,
            &render_state.queue,
            &mut encoder,
            clipped_primitives,
            &screen_descriptor,
        );

        let mut capture_buffer = None;
        {
            let renderer = render_state.renderer.read();

            let target_texture = if capture || transform_output {
                // The frame we would have presented decides the capture, when there is one.
                // Without it we have only the surface we configured, which is the same thing
                // as long as no resize is in flight.
                let size = output_frame.as_ref().map_or(
                    wgpu::Extent3d {
                        width: surface_state.width,
                        height: surface_state.height,
                        depth_or_array_layers: 1,
                    },
                    |frame| frame.texture.size(),
                );
                let capture_state = surface_state.capture.get_or_insert_with(|| {
                    CaptureState::for_output(
                        &render_state.device,
                        size,
                        render_state.target_format,
                        output.format,
                    )
                });
                capture_state.update(&render_state.device, size);
                capture_state.set_output(&render_state.queue, white, pq);

                &capture_state.texture
            } else if let Some(output_frame) = &output_frame {
                &output_frame.texture
            } else {
                // Unreachable: without a frame to present to, and with nothing to capture,
                // we returned above.
                return None;
            };
            let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

            let (view, resolve_target) = (self.options.msaa_samples > 1)
                .then_some(self.msaa_texture_view.get(&viewport_id))
                .flatten()
                .map_or((&target_view, None), |texture_view| {
                    (texture_view, Some(&target_view))
                });

            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: self.depth_texture_view.get(&viewport_id).map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_depth_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                // It is very unlikely that the depth buffer is needed after egui finished rendering
                                // so no need to store it. (this can improve performance on tiling GPUs like mobile chips or Apple Silicon)
                                store: wgpu::StoreOp::Discard,
                            }),
                        stencil_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_stencil_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0),
                                store: wgpu::StoreOp::Discard,
                            }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Forgetting the pass' lifetime means that we are no longer compile-time protected from
            // runtime errors caused by accessing the parent encoder before the render pass is dropped.
            // Since we don't pass it on to the renderer, we should be perfectly safe against this mistake here!
            renderer.render(
                &mut render_pass.forget_lifetime(),
                clipped_primitives,
                &screen_descriptor,
            );

            if capture && let Some(capture_state) = &mut surface_state.capture {
                capture_buffer = Some(capture_state.copy_textures(
                    &render_state.device,
                    output_frame.as_ref(),
                    &mut encoder,
                ));
            } else if transform_output
                && let Some(state) = &surface_state.capture
                && let Some(output) = &output_frame
            {
                state.present(&output.texture, &mut encoder);
            }
        }

        let encoded = {
            profiling::scope!("CommandEncoder::finish");
            encoder.finish()
        };

        if render_state.is_device_lost() {
            textures_delta.clear();
            return None;
        }
        // Submit the commands: both the main buffer and user-defined ones.
        let submission = {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            let submission = render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
            submission
        };

        // Ensure that the queue guard does not do unnecessary work when dropped
        render_queue_guard.commands_submitted = true;

        // Free textures marked for destruction **after** queue submit since they might still be used in the current frame.
        // Calling `wgpu::Texture::destroy` on a texture that is still in use would invalidate the command buffer(s) it is used in.
        // However, once we called `wgpu::Queue::submit`, it is up for wgpu to determine how long the underlying gpu resource has to live.
        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for id in textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        }

        if render_state.is_device_lost() {
            return None;
        }
        if let Some(capture_buffer) = capture_buffer {
            CaptureState::read_screen_rgba_queued(
                capture_buffer,
                capture_data,
                Arc::clone(&self.completed_screenshots),
                self.context.clone(),
                Arc::clone(&self.running_readbacks),
            );
            self.pending_screenshot = Some(PendingScreenshot::Wait(submission));
        }
        if !transform_output {
            // The submitted copy owns its readback buffers. Only output conversion
            // needs the intermediate texture on the next frame.
            surface_state.capture = None;
        }

        let output_frame = output_frame?;
        window.pre_present_notify();

        profiling::scope!("present");
        // wgpu doesn't document where vsync can happen. Maybe here?
        let start = web_time::Instant::now();
        render_state.queue.present(output_frame);
        vsync_sec += start.elapsed().as_secs_f32();
        Some(vsync_sec)
    }

    /// Waits until the GPU has run every paint that took a screenshot since the last call, and
    /// calls every queued screenshot callback, including readbacks finished by other submissions.
    ///
    /// wgpu finishes readbacks during a later poll or submission. This waits even for a window
    /// that is not painted again, and delivers queued images even without a pending submission.
    /// Call it after the app's logic or ui code returns on every pass, since it runs the callbacks.
    ///
    /// The wait for a new screenshot's submission gives up after one second and logs a warning.
    /// While a readback is still running, the screenshot then stays pending: a repaint is
    /// requested 100 ms later, and each later call checks the device without blocking until no
    /// readback is running, and delivers each image once its readback finishes.
    /// A lost device drops the pending screenshot without polling or requesting a recheck,
    /// but completed readbacks are still delivered.
    pub fn wait_for_screenshots(&mut self) {
        if let Some(pending) = self.pending_screenshot.take()
            && let Some(render_state) = &self.render_state
            && !render_state.is_device_lost()
        {
            let result = render_state.device.poll(pending.poll_type());
            if self.check_device().is_ok() {
                self.screenshot_poll_returned(&pending, &result);
            }
        } else if self.device_lost() {
            self.clear_root_output();
        }
        self.deliver_screenshots();
    }

    /// Keeps what is still pending after `pending`'s poll returned `result`, and asks for a
    /// pass [`SCREENSHOT_RECHECK_INTERVAL`] later to check it again. Logs a failed poll.
    fn screenshot_poll_returned(
        &mut self,
        pending: &PendingScreenshot,
        result: &Result<wgpu::PollStatus, wgpu::PollError>,
    ) {
        if let Err(err) = result {
            log::warn!("Failed to wait for a screenshot: {err}");
        }
        let readbacks_running = Arc::strong_count(&self.running_readbacks) > 1;
        self.pending_screenshot = pending.after(result, readbacks_running);
        if self.pending_screenshot.is_some() {
            self.context
                .request_repaint_after(SCREENSHOT_RECHECK_INTERVAL);
        }
    }

    /// Calls the callbacks of every finished readback, outside the queue's lock.
    fn deliver_screenshots(&self) {
        let completed = core::mem::take(&mut *self.completed_screenshots.lock());
        for CapturedScreenshot { image, callbacks } in completed {
            for callback in callbacks {
                callback.complete(Arc::clone(&image));
            }
        }
    }

    fn check_device(&self) -> Result<(), crate::WgpuError> {
        if self.device_lost()
            || self
                .config
                .device_lost
                .as_ref()
                .is_some_and(|loss| loss.is_lost())
        {
            self.clear_root_output();
            return Err(crate::WgpuError::DeviceLost);
        }
        Ok(())
    }

    fn clear_root_output(&self) {
        if let Some(render) = &self.render_state {
            *render.display_output.write() = Default::default();
        }
    }

    pub fn gc_viewports(&mut self, active_viewports: &ViewportIdSet) {
        if !active_viewports.contains(&ViewportId::ROOT) || self.device_lost() {
            self.clear_root_output();
        }
        self.remove_surfaces(|id| !active_viewports.contains(&id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.transparent
            .retain(|id, _| active_viewports.contains(id));
    }

    /// Whether the device has been lost; see [`RenderState::is_device_lost`].
    fn device_lost(&self) -> bool {
        self.render_state
            .as_ref()
            .is_some_and(RenderState::is_device_lost)
    }

    /// Removes the surfaces `remove` selects. On a lost Vulkan device they are leaked (see
    /// [`leaks_removed_surfaces`]), and their windows are hidden, since a leaked surface keeps
    /// its window open. Where winit can't hide a window (Wayland), it is minimized instead.
    fn remove_surfaces(&mut self, remove: impl FnMut(ViewportId) -> bool) {
        // `get_info` clones the adapter's strings, so it is only called on a lost device.
        let leak = self.render_state.as_ref().is_some_and(|render_state| {
            render_state.is_device_lost()
                && leaks_removed_surfaces(true, render_state.adapter.get_info().backend)
        });
        remove_surfaces(&mut self.surfaces, remove, leak, |state| {
            log::warn!("The graphics device was lost: leaking the surface of a closed window");
            #[expect(
                clippy::mem_forget,
                reason = "dropping the Vulkan surface panics on a lost device"
            )]
            core::mem::forget(state.surface);
            if let Some(window) = &state.window {
                window.set_visible(false);
                // `is_visible` returns `None` where `set_visible` is unsupported.
                if window.is_visible().is_none() {
                    window.set_minimized(true);
                }
            }
        });
    }

    /// Waits for pending screenshots and calls finished readbacks' callbacks when the app
    /// closes. eframe calls this at the start of closing, before document teardown
    /// notifications, the final save and `App::on_exit`. A screenshot still pending (its wait
    /// timed out) gets one more wait of at most one second for all running submissions, and
    /// every finished readback's callbacks are called. Callbacks of readbacks that finish later
    /// are not called. On a lost device it does not poll, and only completed readbacks are
    /// delivered.
    pub fn finish_screenshots(&mut self) {
        if self.pending_screenshot.take().is_some()
            && let Some(render_state) = &self.render_state
            && !render_state.is_device_lost()
            && let Err(err) = render_state.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(SCREENSHOT_WAIT_TIMEOUT),
            })
        {
            log::warn!("Failed to wait for a screenshot before closing: {err}");
        }
        self.deliver_screenshots();
    }

    /// Stop advertising the window's output even if the host retains the painter until later.
    #[expect(clippy::needless_pass_by_ref_mut)]
    pub fn destroy(&mut self) {
        self.clear_root_output();
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        self.destroy();
        self.remove_surfaces(|_| true);
    }
}

/// The alpha mode of a surface that supports `supported`: one with transparency when
/// `transparent` and the surface has one (pre-multiplied before post-multiplied), otherwise
/// [`wgpu::CompositeAlphaMode::Auto`].
fn composite_alpha_mode(
    transparent: bool,
    supported: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
    if !transparent {
        return wgpu::CompositeAlphaMode::Auto;
    }
    // Prefer pre multiplied over post multiplied!
    if supported.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else if supported.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else {
        wgpu::CompositeAlphaMode::Auto
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use egui::{ViewportId, ViewportIdMap};
    use wgpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

    use super::{composite_alpha_mode, leaks_removed_surfaces, remove_surfaces, surface_fit};

    #[test]
    fn only_a_lost_vulkan_device_leaks_removed_surfaces() {
        assert!(leaks_removed_surfaces(true, wgpu::Backend::Vulkan));
        assert!(!leaks_removed_surfaces(false, wgpu::Backend::Vulkan));
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Dx12,
            wgpu::Backend::Gl,
            wgpu::Backend::Noop,
        ] {
            assert!(
                !leaks_removed_surfaces(true, backend),
                "a lost {backend:?} device leaked its surfaces"
            );
        }
    }

    /// Counts its drops.
    struct Counted<'a>(&'a Cell<usize>);

    impl Drop for Counted<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    fn two_viewports(drops: &Cell<usize>) -> (ViewportIdMap<Counted<'_>>, ViewportId) {
        let closed = ViewportId::from_hash_of("closed");
        let mut surfaces = ViewportIdMap::default();
        surfaces.insert(ViewportId::ROOT, Counted(drops));
        surfaces.insert(closed, Counted(drops));
        (surfaces, closed)
    }

    #[test]
    fn removed_surfaces_are_dropped_while_the_device_works() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |surface: Counted<'_>| {
            leaks.set(leaks.get() + 1);
            #[expect(clippy::mem_forget, reason = "simulate leaking a lost Vulkan surface")]
            core::mem::forget(surface);
        };
        remove_surfaces(&mut surfaces, |id| id == closed, false, leak);
        assert_eq!(drops.get(), 1, "the closed surface was not dropped");
        assert_eq!(leaks.get(), 0, "a surface was leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");
    }

    #[test]
    fn removed_surfaces_of_a_lost_device_are_leaked() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |surface: Counted<'_>| {
            leaks.set(leaks.get() + 1);
            #[expect(clippy::mem_forget, reason = "simulate leaking a lost Vulkan surface")]
            core::mem::forget(surface);
        };
        remove_surfaces(&mut surfaces, |id| id == closed, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 1, "the closed surface was not leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");

        remove_surfaces(&mut surfaces, |_| true, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 2, "the remaining surface was not leaked");
        assert!(surfaces.is_empty(), "a surface was left behind");
    }

    #[test]
    fn a_transparent_surface_takes_an_alpha_mode_with_transparency() {
        assert_eq!(
            composite_alpha_mode(true, &[Opaque, PostMultiplied, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(
            composite_alpha_mode(true, &[Opaque, PostMultiplied]),
            PostMultiplied
        );
        // Nothing with transparency: the surface stays as an opaque one would be.
        assert_eq!(composite_alpha_mode(true, &[Opaque, Inherit]), Auto);
        assert_eq!(composite_alpha_mode(false, &[Opaque, PreMultiplied]), Auto);
    }

    /// A painter whose instance has no backends, so no driver is loaded.
    fn new_painter(support_transparent_backbuffer: bool) -> super::Painter {
        let mut config = crate::WgpuConfiguration::default();
        if let crate::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor.backends = wgpu::Backends::empty();
        }
        let mut future = core::pin::pin!(super::Painter::new(
            egui::Context::default(),
            config,
            support_transparent_backbuffer,
            crate::RendererOptions::default(),
        ));
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(painter) => painter,
            core::task::Poll::Pending => panic!("Painter::new did not finish at once"),
        }
    }

    /// A painter with the noop backend's device, and no surface.
    fn painter_with_noop_device() -> super::Painter {
        let mut config = crate::WgpuConfiguration::default();
        if let crate::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor = wgpu::InstanceDescriptor {
                backends: wgpu::Backends::NOOP,
                backend_options: wgpu::BackendOptions {
                    noop: wgpu::NoopBackendOptions::enabled(),
                    ..Default::default()
                },
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            };
        }
        let mut painter = pollster::block_on(super::Painter::new(
            egui::Context::default(),
            config,
            false,
            crate::RendererOptions::default(),
        ));
        pollster::block_on(
            painter.init_render_state_without_surface(|_| wgpu::TextureFormat::Rgba8Unorm),
        )
        .expect("the noop backend creates a render state");
        painter
    }

    #[test]
    fn shutdown_clears_hdr_for_readers_that_outlive_the_window() {
        for explicit in [false, true] {
            let mut painter = painter_with_noop_device();
            let render = painter.render_state().unwrap();
            let hdr = crate::DisplayOutput {
                format: Some(wgpu::TextureFormat::Rgba16Float),
                color_space: Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear),
                headroom: Some(2.0),
            };
            render.publish_output(hdr).unwrap();
            if explicit {
                painter.destroy();
            } else {
                drop(painter);
            }
            assert_eq!(
                *render.display_output.read(),
                crate::DisplayOutput::default()
            );
        }
    }

    /// Readbacks finished by the wait, by the recheck after a timed-out wait or by another
    /// submission request a repaint and deliver their images only when `wait_for_screenshots`
    /// runs outside the app's UI.
    #[test]
    fn waiting_for_screenshots_completes_their_readback() {
        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let mut capture = crate::capture::CaptureState::new(
            &render_state.device,
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Rgba8Unorm,
        );

        for (finish_elsewhere, recheck) in [(false, false), (false, true), (true, false)] {
            let repaint_requested = Arc::new(AtomicBool::new(false));
            let requested = Arc::clone(&repaint_requested);
            let completed = Arc::clone(&painter.completed_screenshots);
            painter.context.set_repaint_observer(move |_| {
                assert_eq!(
                    completed.lock().len(),
                    1,
                    "the image is queued before repaint"
                );
                requested.store(true, Ordering::Relaxed);
            });
            let mut encoder = render_state
                .device
                .create_command_encoder(&Default::default());
            let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
            let submission = render_state.queue.submit([encoder.finish()]);
            let called = Arc::new(AtomicBool::new(false));
            let set = Arc::clone(&called);
            let completed = Arc::clone(&painter.completed_screenshots);
            let callback = egui::ScreenshotCallback::new(move |image| {
                assert_eq!(image.size, [1, 1]);
                assert_eq!(image.pixels.len(), 1);
                assert!(
                    completed.lock().is_empty(),
                    "callbacks run without the queue lock"
                );
                set.store(true, Ordering::Relaxed);
            });
            crate::capture::CaptureState::read_screen_rgba_queued(
                buffer,
                vec![callback],
                Arc::clone(&painter.completed_screenshots),
                painter.context.clone(),
                Arc::clone(&painter.running_readbacks),
            );

            if finish_elsewhere {
                let later_submission = render_state.queue.submit([]);
                render_state
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: Some(later_submission),
                        timeout: None,
                    })
                    .expect("the later submission finishes the readback");
                assert_eq!(painter.completed_screenshots.lock().len(), 1);
                assert!(painter.pending_screenshot.is_none());
                assert!(
                    repaint_requested.load(Ordering::Relaxed),
                    "the finished readback did not request a repaint"
                );
            } else {
                painter.pending_screenshot = Some(if recheck {
                    super::PendingScreenshot::Recheck
                } else {
                    super::PendingScreenshot::Wait(submission)
                });
            }

            assert!(
                !called.load(Ordering::Relaxed),
                "the callback ran before the wait"
            );
            painter.wait_for_screenshots();
            assert!(
                repaint_requested.load(Ordering::Relaxed),
                "the finished readback did not request a repaint"
            );
            assert!(
                called.load(Ordering::Relaxed),
                "the callback was not completed"
            );
            assert!(painter.pending_screenshot.is_none(), "it waits only once");
            assert!(painter.completed_screenshots.lock().is_empty());
        }
    }

    /// A new screenshot's wait is bounded. After it times out, the screenshot stays pending, a
    /// later pass is requested, and that pass checks the device without blocking until no
    /// readback is running. A finished wait, a failed poll, or no running readback leaves
    /// nothing pending and requests no pass.
    #[test]
    fn a_timed_out_screenshot_wait_is_checked_again_on_a_later_pass() {
        use super::PendingScreenshot::{Recheck, Wait};

        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let delays = Arc::new(egui::mutex::Mutex::new(Vec::new()));
        let observed = Arc::clone(&delays);
        painter
            .context
            .set_repaint_observer(move |info| observed.lock().push(info.delay));

        let wait = Wait(render_state.queue.submit([]));
        assert!(
            matches!(
                wait.poll_type(),
                wgpu::PollType::Wait {
                    submission_index: Some(_),
                    timeout: Some(timeout),
                } if !timeout.is_zero()
            ),
            "a new screenshot's wait is not bounded: {:?}",
            wait.poll_type()
        );
        assert!(
            matches!(Recheck.poll_type(), wgpu::PollType::Poll),
            "a recheck blocks"
        );

        // A running readback holds a clone of `running_readbacks` until it finishes.
        let readback = Arc::clone(&painter.running_readbacks);
        for (pending, result) in [
            (&wait, Err(wgpu::PollError::Timeout)),
            (&Recheck, Ok(wgpu::PollStatus::Poll)),
            (&Recheck, Ok(wgpu::PollStatus::QueueEmpty)),
        ] {
            delays.lock().clear();
            painter.screenshot_poll_returned(pending, &result);
            assert!(
                matches!(painter.pending_screenshot, Some(Recheck)),
                "{pending:?} with {result:?} leaves {:?} pending",
                painter.pending_screenshot
            );
            assert!(
                delays.lock().iter().any(|delay| !delay.is_zero()),
                "{pending:?} with {result:?} requests no later pass: {:?}",
                delays.lock()
            );
        }

        drop(readback);
        for (readback_running, pending, result) in [
            (true, &wait, Ok(wgpu::PollStatus::WaitSucceeded)),
            (
                true,
                &wait,
                Err(wgpu::PollError::WrongSubmissionIndex(2, 1)),
            ),
            (
                true,
                &Recheck,
                Err(wgpu::PollError::WrongSubmissionIndex(2, 1)),
            ),
            (false, &wait, Err(wgpu::PollError::Timeout)),
            (false, &Recheck, Ok(wgpu::PollStatus::Poll)),
        ] {
            let running = readback_running.then(|| Arc::clone(&painter.running_readbacks));
            delays.lock().clear();
            painter.pending_screenshot = Some(Recheck);
            painter.screenshot_poll_returned(pending, &result);
            drop(running);
            assert!(
                painter.pending_screenshot.is_none(),
                "{pending:?} with {result:?} leaves {:?} pending",
                painter.pending_screenshot
            );
            assert!(
                delays.lock().is_empty(),
                "{pending:?} with {result:?} requests a pass"
            );
        }
    }

    /// A lost device skips polling unmapped readbacks while delivering already completed images.
    #[test]
    fn a_lost_device_drops_pending_screenshots_and_delivers_completed_readbacks() {
        for closing in [false, true] {
            let mut painter = painter_with_noop_device();
            let render_state = painter.render_state.clone().expect("created above");
            let delays = Arc::new(egui::mutex::Mutex::new(Vec::new()));
            let observed = Arc::clone(&delays);
            painter
                .context
                .set_repaint_observer(move |info| observed.lock().push(info.delay));

            let mut capture = crate::capture::CaptureState::new(
                &render_state.device,
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                wgpu::TextureFormat::Rgba8Unorm,
            );
            let mut encoder = render_state
                .device
                .create_command_encoder(&Default::default());
            let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
            render_state.queue.submit([encoder.finish()]);
            let unmapped_called = Arc::new(AtomicBool::new(false));
            let set_unmapped = Arc::clone(&unmapped_called);
            crate::capture::CaptureState::read_screen_rgba_queued(
                buffer,
                vec![egui::ScreenshotCallback::new(move |_| {
                    set_unmapped.store(true, Ordering::Relaxed);
                })],
                Arc::clone(&painter.completed_screenshots),
                painter.context.clone(),
                Arc::clone(&painter.running_readbacks),
            );

            let readback = Arc::clone(&painter.running_readbacks);
            painter.pending_screenshot = Some(super::PendingScreenshot::Recheck);
            render_state.device_lost.notify();

            let called = Arc::new(AtomicBool::new(false));
            let set = Arc::clone(&called);
            painter
                .completed_screenshots
                .lock()
                .push(crate::capture::CapturedScreenshot {
                    image: Arc::new(egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK])),
                    callbacks: vec![egui::ScreenshotCallback::new(move |_| {
                        set.store(true, Ordering::Relaxed);
                    })],
                });

            if closing {
                painter.finish_screenshots();
            } else {
                painter.wait_for_screenshots();
            }

            assert!(
                !unmapped_called.load(Ordering::Relaxed),
                "the lost device was polled and completed an unmapped readback"
            );
            assert!(painter.pending_screenshot.is_none());
            assert!(
                !delays.lock().iter().any(|delay| !delay.is_zero()),
                "a lost device requested a recheck"
            );
            assert!(called.load(Ordering::Relaxed));
            assert!(painter.completed_screenshots.lock().is_empty());
            drop(readback);
        }
    }

    /// Closing the painter while a screenshot whose wait timed out is pending waits for it once
    /// more and calls its callback.
    #[test]
    fn closing_delivers_a_pending_screenshot() {
        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let mut capture = crate::capture::CaptureState::new(
            &render_state.device,
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Rgba8Unorm,
        );
        let mut encoder = render_state
            .device
            .create_command_encoder(&Default::default());
        let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
        render_state.queue.submit([encoder.finish()]);
        let called = Arc::new(AtomicBool::new(false));
        let set = Arc::clone(&called);
        crate::capture::CaptureState::read_screen_rgba_queued(
            buffer,
            vec![egui::ScreenshotCallback::new(move |_| {
                set.store(true, Ordering::Relaxed);
            })],
            Arc::clone(&painter.completed_screenshots),
            painter.context.clone(),
            Arc::clone(&painter.running_readbacks),
        );
        painter.pending_screenshot = Some(super::PendingScreenshot::Recheck);
        assert_eq!(
            Arc::strong_count(&painter.running_readbacks),
            2,
            "the readback is not counted as running"
        );

        painter.finish_screenshots();
        assert!(
            called.load(Ordering::Relaxed),
            "the pending screenshot was dropped"
        );
        assert!(painter.pending_screenshot.is_none());
        assert_eq!(
            Arc::strong_count(&painter.running_readbacks),
            1,
            "the finished readback is still counted as running"
        );
    }

    #[test]
    fn one_viewport_is_transparent_while_the_others_are_not() {
        let popup = ViewportId::from_hash_of("popup");
        let other = ViewportId::from_hash_of("other");

        let mut painter = new_painter(false);
        painter.set_viewport_transparent(popup, Some(true));
        assert!(painter.viewport_transparent(popup));
        assert!(!painter.viewport_transparent(ViewportId::ROOT));
        assert!(!painter.viewport_transparent(other));
        painter.set_viewport_transparent(popup, None);
        assert!(!painter.viewport_transparent(popup));

        // And the other way round: an opaque window in a painter that is transparent.
        let mut painter = new_painter(true);
        painter.set_viewport_transparent(popup, Some(false));
        assert!(!painter.viewport_transparent(popup));
        assert!(painter.viewport_transparent(ViewportId::ROOT));

        // A viewport that is gone forgets its choice.
        painter.gc_viewports(&core::iter::once(ViewportId::ROOT).collect());
        assert!(painter.viewport_transparent(popup));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn test_gpu() -> Option<crate::WgpuSetupExisting> {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("No GPU available for device loss test");
            return None;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        Some(crate::WgpuSetupExisting {
            instance,
            adapter,
            device,
            queue,
        })
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn startup_rejects_a_reported_device_loss() {
        let Some(gpu) = test_gpu() else { return };
        let instance = gpu.instance.clone();
        let loss = std::sync::Arc::new(crate::DeviceLoss::default());
        loss.notify();
        let config = super::WgpuConfiguration {
            wgpu_setup: gpu.into(),
            device_lost: Some(loss),
            ..Default::default()
        };
        let result = pollster::block_on(crate::RenderState::create(
            &config,
            &instance,
            None,
            Default::default(),
        ));
        assert!(matches!(result, Err(crate::WgpuError::DeviceLost)));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_callback_panic_is_not_device_loss() {
        let Some(gpu) = test_gpu() else { return };
        let loss = Arc::new(crate::DeviceLoss::default());
        loss.set_device_callback(&gpu.device, |_, _| {});
        // Finish device initialization so the callback is ready for the first poll.
        let init = gpu.queue.submit([]);
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(init),
                timeout: Some(std::time::Duration::from_secs(60)),
            })
            .unwrap();
        gpu.queue.on_submitted_work_done(|| panic!("host callback"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loss.configure_if_live(&gpu.device, || Ok(()))
        }));
        assert!(!loss.is_lost());
        assert_eq!(
            result.unwrap_err().downcast_ref::<&str>(),
            Some(&"host callback")
        );
        loss.configure_if_live(&gpu.device, || Ok(())).unwrap();
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn loss_on_another_viewport_clears_the_shared_output() {
        let Some(gpu) = test_gpu() else { return };
        let loss = std::sync::Arc::new(crate::DeviceLoss::default());
        let config = super::WgpuConfiguration {
            wgpu_setup: gpu.into(),
            device_lost: Some(loss.clone()),
            ..Default::default()
        };
        let mut painter = pollster::block_on(super::Painter::new(
            Default::default(),
            config,
            false,
            Default::default(),
        ));
        let render = pollster::block_on(crate::RenderState::create(
            &painter.config,
            &painter.instance,
            None,
            painter.options,
        ))
        .unwrap();
        let hdr = crate::DisplayOutput {
            format: Some(wgpu::TextureFormat::Rgba16Float),
            color_space: Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear),
            headroom: Some(2.0),
        };
        assert!(render.publish_output(hdr).unwrap());
        assert_eq!(*render.display_output.read(), hdr);
        painter.render_state = Some(render.clone());
        loss.notify();
        let size = std::num::NonZeroU32::MIN;
        let result = painter.resize_and_generate_depth_texture_view_and_msaa_view(
            egui::ViewportId::from_hash_of("second"),
            size,
            size,
        );
        assert!(matches!(result, Err(crate::WgpuError::DeviceLost)));
        assert_eq!(
            *render.display_output.read(),
            crate::DisplayOutput::default()
        );
        // A root resize that already chose its output must not restore it after loss.
        assert!(matches!(
            render.publish_output(hdr),
            Err(crate::WgpuError::DeviceLost)
        ));
        assert_eq!(
            *render.display_output.read(),
            crate::DisplayOutput::default()
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_lost_device_cannot_publish_a_surface() {
        let Some(gpu) = test_gpu() else { return };
        let device = gpu.device;
        let loss = Arc::new(crate::DeviceLoss::default());
        loss.set_device_callback(&device, |_, _| {});
        assert!(!loss.is_lost());
        let format = wgpu::TextureFormat::Rgba16Float;
        assert_eq!(
            loss.configure_if_live(&device, || Ok(format)).unwrap(),
            format
        );
        let result = loss.configure_if_live(&device, || {
            device.destroy();
            Ok(format)
        });
        assert!(matches!(result, Err(crate::WgpuError::DeviceLost)));
        assert!(loss.is_lost());
        assert!(matches!(
            loss.configure_if_live::<()>(&device, || panic!("configured a lost device")),
            Err(crate::WgpuError::DeviceLost)
        ));
    }

    #[test]
    fn only_live_screenshots_survive_surface_recovery() {
        use super::queue_captures;
        use egui::ScreenshotCallback;
        use web_time::{Duration, Instant};

        let now = Instant::now();
        let limit = Duration::from_secs(2);
        let old = ScreenshotCallback::new(|_| {});
        let live = ScreenshotCallback::new(|_| {});
        let mut pending = Vec::new();
        queue_captures(
            &mut pending,
            vec![old, ScreenshotCallback::new(|_| {})],
            Some(limit),
            now,
        );
        queue_captures(
            &mut pending,
            vec![live.clone()],
            Some(limit),
            now + limit / 2,
        );
        assert_eq!(pending.len(), 3);
        queue_captures(&mut pending, vec![], Some(limit), now + limit);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1, live);
        queue_captures(&mut pending, vec![], Some(limit), now + limit * 2);
        assert!(pending.is_empty());
    }

    #[test]
    fn a_float_scene_follows_the_formats_of_each_monitor() {
        use super::{SurfaceOutput, ViewportId};
        use wgpu::{SurfaceColorSpace as S, SurfaceColorSpaces as Cs, TextureFormat as F};
        let mut caps = wgpu::SurfaceCapabilities {
            formats: vec![F::Bgra8Unorm],
            ..Default::default()
        };
        let sdr = Some(SurfaceOutput {
            format: F::Bgra8Unorm,
            space: None,
        });
        assert_eq!(
            SurfaceOutput::for_hdr_scene(&caps, ViewportId::ROOT, true),
            sdr
        );
        for format in [F::Rgb10a2Unorm, F::Rgba16Float] {
            caps.format_capabilities = vec![wgpu::SurfaceFormatCapabilities {
                format,
                color_spaces: Cs::BT2100_PQ,
            }];
            let expected = if cfg!(all(target_os = "linux", feature = "wayland-hdr")) {
                Some(SurfaceOutput {
                    format,
                    space: Some(S::Bt2100Pq),
                })
            } else {
                sdr
            };
            assert_eq!(
                SurfaceOutput::for_hdr_scene(&caps, ViewportId::ROOT, true),
                expected
            );
        }
        caps.format_capabilities
            .push(wgpu::SurfaceFormatCapabilities {
                format: F::Rgba16Float,
                color_spaces: Cs::EXTENDED_SRGB_LINEAR,
            });
        assert_eq!(
            SurfaceOutput::for_hdr_scene(&caps, ViewportId::ROOT, true),
            Some(SurfaceOutput {
                format: F::Rgba16Float,
                space: Some(S::ExtendedSrgbLinear)
            })
        );
        assert_eq!(
            SurfaceOutput::for_hdr_scene(&caps, ViewportId::ROOT, false),
            sdr
        );
        assert_eq!(
            SurfaceOutput::for_hdr_scene(&caps, ViewportId::from_hash_of("secondary"), true),
            sdr
        );
        caps.formats = vec![F::Rgb10a2Unorm];
        assert_eq!(
            SurfaceOutput::for_hdr_scene(&caps, ViewportId::ROOT, false),
            Some(SurfaceOutput {
                format: F::Rgb10a2Unorm,
                space: None
            })
        );
        assert!(
            SurfaceOutput::for_hdr_scene(&Default::default(), ViewportId::ROOT, true).is_none()
        );
    }

    #[test]
    fn surface_fit_keeps_windows_within_the_limit() {
        assert_eq!(surface_fit(1920, 1080, 8192), (1920, 1080, 1.0));
        assert_eq!(surface_fit(8192, 100, 8192), (8192, 100, 1.0));

        let (w, h, scale) = surface_fit(16384, 4000, 8192);
        assert_eq!((w, h), (8192, 2000));
        assert!((scale - 0.5).abs() < 1e-6);

        // A thin side never becomes zero, and an empty side stays empty.
        assert_eq!(surface_fit(100_000, 1, 8192).1, 1);
        assert_eq!(surface_fit(100_000, 0, 8192).1, 0);
        // A zero limit is treated as one pixel.
        assert_eq!(surface_fit(10, 10, 0), (1, 1, 0.1));
    }
}
