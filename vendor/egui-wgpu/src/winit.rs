#![expect(clippy::missing_errors_doc)]
#![expect(clippy::undocumented_unsafe_blocks)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps
#![expect(unsafe_code)]

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{RendererOptions, capture::CaptureState};
use core::num::NonZeroU32;
use egui::{Context, ViewportId, ViewportIdMap, ViewportIdSet};
use std::sync::Arc;

pub(crate) mod hdr;

impl WgpuConfiguration {
    pub(super) fn device_is_lost(&self) -> bool {
        self.device_lost
            .as_ref()
            .is_some_and(|signal| signal.is_lost())
    }

    pub(crate) fn watch_device(&self, device: &wgpu::Device) {
        if let Some(lost) = self.device_lost.clone() {
            device.set_device_lost_callback(move |reason, message| {
                lost.notify();
                log::error!("Window device lost ({reason:?}): {message}");
            });
        }
    }

    // wgpu reports device loss to the callback, outside the error scopes in both
    // the ordinary and the Wayland configuration paths.
    fn configure_if_live<T>(
        &self,
        #[cfg(not(target_arch = "wasm32"))] device: &wgpu::Device,
        configure: impl FnOnce() -> Result<T, crate::WgpuError>,
    ) -> Result<T, crate::WgpuError> {
        let Some(lost) = &self.device_lost else {
            return configure();
        };
        if lost.is_lost() {
            return Err(crate::WgpuError::DeviceLost);
        }
        let output = configure();
        // Native configure already waits for earlier submissions. Dispatch ready loss
        // callbacks without waiting for new work on the shared queue. wgpu 30 can panic on loss.
        #[cfg(not(target_arch = "wasm32"))]
        if !lost.is_lost() {
            let poll = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                device.poll(wgpu::PollType::Poll)
            }));
            match poll {
                Ok(Ok(_)) => {}
                Ok(Err(err)) if !lost.is_lost() => {
                    return Err(crate::WgpuError::PollSurfaceDevice(err));
                }
                // Poll also runs host callbacks. Preserve their panic on a live device.
                Err(payload) if !lost.is_lost() => std::panic::resume_unwind(payload),
                Ok(Err(_)) | Err(_) => {}
            }
        }
        if lost.is_lost() {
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
    alpha_mode: wgpu::CompositeAlphaMode,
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
    fn apply_metal_resize_state(&self) -> bool {
        // SAFETY: the guard is scoped to this layer update, before swapchain configuration.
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
        caps: &wgpu::SurfaceCapabilities,
    ) -> Option<SurfaceOutput> {
        if !render.hdr_scene {
            return caps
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
        SurfaceOutput::for_hdr_scene(caps, viewport, allow_hdr)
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
    fn publish_output(
        &self,
        config: &WgpuConfiguration,
        current: crate::DisplayOutput,
    ) -> Result<bool, crate::WgpuError> {
        let mut previous = self.display_output.write();
        // Loss can arrive after configuration while we wait for a display reader.
        if config.device_is_lost() {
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

    instance: wgpu::Instance,
    render_state: Option<RenderState>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,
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

            instance,
            render_state: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),
        }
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
        let result = config.configure_if_live(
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
                .publish_output(config, state.display_output())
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
        let caps = surface_state
            .surface
            .get_capabilities(&render_state.adapter);
        let output = surface_state
            .select_output(viewport, render_state, &caps)
            .ok_or(crate::WgpuError::NoSurfaceFormatsAvailable)?;
        let surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: output.format,
            color_space: output.space.unwrap_or_default(),
            width,
            height,
            present_mode,
            alpha_mode: if caps.alpha_modes.contains(&surface_state.alpha_mode) {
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
                let surface = self.instance.create_surface(window)?;
                self.add_surface(surface, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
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
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = unsafe {
                    self.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(&window)?)?
                };
                self.add_surface(surface, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
            self.clear_root_output();
        }
        Ok(())
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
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
            self.install_surface(surface, viewport_id, size.width, size.height, false)
        })
        .await
        .map_err(crate::WgpuError::ConfigureSurface)
        .and_then(|result| result);
        if let Err(error) = installed {
            self.surfaces.remove(&viewport_id);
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
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
    ) -> Result<(), crate::WgpuError> {
        let alpha_mode = {
            // Panic: We use the same failure mode as `resize_and_generate_depth_texture_view_and_msaa_view`
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            if self.support_transparent_backbuffer {
                let supported_alpha_modes =
                    surface.get_capabilities(&render_state.adapter).alpha_modes;
                // Prefer pre multiplied over post multiplied!
                if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied)
                {
                    wgpu::CompositeAlphaMode::PostMultiplied
                } else {
                    log::warn!(
                        "Transparent window was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
                    );
                    wgpu::CompositeAlphaMode::Auto
                }
            } else {
                wgpu::CompositeAlphaMode::Auto
            }
        };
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
                width: fit_width,
                height: fit_height,
                window_width: width,
                window_height: height,
                render_scale: 1.0,
                alpha_mode,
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

    /// Returns the approximate number of seconds spent waiting for vsync.
    ///
    /// The painter defers screenshot callbacks during surface recovery. On each paint it
    /// drops expired requests without a callback. Hosts that set
    /// [`crate::WgpuConfiguration::deferred_capture_timeout`] must provide their own fallback.
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> f32 {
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
            config: &'q WgpuConfiguration,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                if !self.commands_submitted
                    && !self.config.device_is_lost()
                    && !std::thread::panicking()
                {
                    self.render.queue.submit([]);
                }
                // Cover all exits, including loss during acquisition or submission.
                if self.config.device_is_lost() {
                    *self.render.display_output.write() = Default::default();
                }
            }
        }

        if self.check_device().is_err() {
            textures_delta.clear();
            return 0.0;
        }
        let mut vsync_sec = 0.0;

        let Some(render_state) = self.render_state.as_ref() else {
            return vsync_sec;
        };

        let mut render_queue_guard = RendererQueueGuard {
            render: render_state,
            config: &self.config,
            commands_submitted: false,
        };

        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return vsync_sec;
        };

        let tracks_hdr = render_state.hdr_scene && viewport_id == ViewportId::ROOT;

        // Keep the window dimensions and textures until the new swapchain is ready.
        if surface_state
            .recreate_after
            .is_some_and(|at| web_time::Instant::now() >= at)
        {
            match self.instance.create_surface(Arc::clone(window)) {
                Ok(surface) => {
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
            let caps = surface_state
                .surface
                .get_capabilities(&render_state.adapter);
            surface_state.needs_reconfigure =
                surface_state.select_output(viewport_id, render_state, &caps)
                    != surface_state.output;
        }
        if surface_state.needs_reconfigure && surface_state.recreate_after.is_none() {
            let _ = Self::configure_surface(viewport_id, surface_state, render_state, &self.config);
        }

        if self.config.device_is_lost() {
            textures_delta.clear();
            return 0.0;
        }
        if !capture_data.is_empty() || !surface_state.pending_captures.is_empty() {
            queue_captures(
                &mut surface_state.pending_captures,
                capture_data,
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
            let Ok(refresh) =
                render_state.publish_output(&self.config, surface_state.display_output())
            else {
                surface_state.output = None;
                textures_delta.clear();
                return 0.0;
            };
            surface_state.fresh_ui_needed |= refresh;
        }
        let mut skip_frame = || {
            if !self.config.device_is_lost() {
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
            return vsync_sec;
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

        if self.config.device_is_lost() {
            textures_delta.clear();
            return 0.0;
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
                    return vsync_sec;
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
                return vsync_sec;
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

        if self.config.device_is_lost() {
            textures_delta.clear();
            return 0.0;
        }
        // Submit the commands: both the main buffer and user-defined ones.
        {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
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

        if let Some(capture_buffer) = capture_buffer
            && let Some(screen_capture_state) = &mut surface_state.capture
        {
            screen_capture_state.read_screen_rgba(capture_buffer, capture_data);
        }
        if !transform_output {
            // The submitted copy owns its readback buffers. Only output conversion
            // needs the intermediate texture on the next frame.
            surface_state.capture = None;
        }

        if let Some(output_frame) = output_frame {
            window.pre_present_notify();

            profiling::scope!("present");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state.queue.present(output_frame);
            vsync_sec += start.elapsed().as_secs_f32();
        }

        vsync_sec
    }

    fn check_device(&self) -> Result<(), crate::WgpuError> {
        if self.config.device_is_lost() {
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
        if !active_viewports.contains(&ViewportId::ROOT) {
            self.clear_root_output();
        }
        self.surfaces.retain(|id, _| active_viewports.contains(id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
    }

    #[expect(clippy::needless_pass_by_ref_mut, clippy::unused_self)]
    pub fn destroy(&mut self) {
        // TODO(emilk): something here?
    }
}

#[cfg(test)]
mod tests {
    use super::surface_fit;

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
        let config = super::WgpuConfiguration {
            device_lost: Some(Default::default()),
            ..Default::default()
        };
        config.watch_device(&gpu.device);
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
            config.configure_if_live(&gpu.device, || Ok(()))
        }));
        assert!(!config.device_is_lost());
        assert_eq!(
            result.unwrap_err().downcast_ref::<&str>(),
            Some(&"host callback")
        );
        config.configure_if_live(&gpu.device, || Ok(())).unwrap();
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
        assert!(render.publish_output(&painter.config, hdr).unwrap());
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
            render.publish_output(&painter.config, hdr),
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
        let config = super::WgpuConfiguration {
            device_lost: Some(Default::default()),
            ..Default::default()
        };
        config.watch_device(&device);
        assert!(!config.device_is_lost());
        let format = wgpu::TextureFormat::Rgba16Float;
        assert_eq!(
            config.configure_if_live(&device, || Ok(format)).unwrap(),
            format
        );
        let result = config.configure_if_live(&device, || {
            device.destroy();
            Ok(format)
        });
        assert!(matches!(result, Err(crate::WgpuError::DeviceLost)));
        assert!(config.device_is_lost());
        assert!(matches!(
            config.configure_if_live::<()>(&device, || panic!("configured a lost device")),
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
