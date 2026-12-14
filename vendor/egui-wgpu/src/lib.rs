//! This crates provides bindings between [`egui`](https://github.com/emilk/egui) and [wgpu](https://crates.io/crates/wgpu).
//!
//! If you're targeting WebGL you also need to turn on the
//! `webgl` feature of the `wgpu` crate:
//!
//! ```toml
//! # Enable both WebGL and WebGPU backends on web.
//! wgpu = { version = "*", features = ["webgpu", "webgl"] }
//! ```
//!
//! You can control whether WebGL or WebGPU will be picked at runtime by configuring
//! [`WgpuConfiguration::wgpu_setup`].
//! The default is to prefer WebGPU and fall back on WebGL.
//!
//! ## Feature flags
#![doc = document_features::document_features!()]
//!

pub use wgpu;

/// Low-level painting of [`egui`](https://github.com/emilk/egui) on [`wgpu`].
mod renderer;

mod setup;

pub use renderer::*;
pub use setup::{
    EguiDisplayHandle, NativeAdapterSelectorMethod, WgpuSetup, WgpuSetupCreateNew,
    WgpuSetupExisting,
};

/// Helpers for capturing screenshots of the UI.
#[cfg(feature = "capture")]
pub mod capture;

/// Module for painting [`egui`](https://github.com/emilk/egui) with [`wgpu`] on [`winit`].
#[cfg(feature = "winit")]
pub mod winit;

use std::sync::Arc;

use epaint::mutex::RwLock;

/// An error produced by egui-wgpu.
#[derive(thiserror::Error, Debug)]
pub enum WgpuError {
    #[error(transparent)]
    RequestAdapterError(#[from] wgpu::RequestAdapterError),

    #[error("Adapter selection failed: {0}")]
    CustomNativeAdapterSelectionError(String),

    #[error("The surface offers no supported framebuffer format.")]
    NoSurfaceFormatsAvailable,

    #[error(transparent)]
    RequestDeviceError(#[from] wgpu::RequestDeviceError),

    #[error(transparent)]
    CreateSurfaceError(#[from] wgpu::CreateSurfaceError),

    #[cfg(feature = "winit")]
    #[error(transparent)]
    HandleError(#[from] ::winit::raw_window_handle::HandleError),

    /// The device raised an error while a new window's surface was
    /// configured (see [`winit::catch_errors`]).
    #[cfg(feature = "winit")]
    #[error("The window's surface couldn't be configured: {0}")]
    ConfigureSurface(wgpu::Error),

    #[cfg(feature = "winit")]
    #[error("The window's GPU device was lost.")]
    DeviceLost,

    #[cfg(all(feature = "winit", not(target_arch = "wasm32")))]
    #[error("Could not confirm the window device after surface configuration: {0}")]
    PollSurfaceDevice(wgpu::PollError),

    /// The device rejected renderer resources before the app was created.
    #[cfg(feature = "winit")]
    #[error("The egui renderer couldn't be created: {0}")]
    CreateRenderer(wgpu::Error),
}

/// Runtime-mutable subset of [`WgpuConfiguration`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceConfig {
    /// Present mode used for the primary surface.
    pub present_mode: wgpu::PresentMode,

    /// Desired maximum number of frames that the presentation engine should queue in advance.
    ///
    /// Use `1` for low-latency, and `2` for high-throughput.
    ///
    /// See [`wgpu::SurfaceConfiguration::desired_maximum_frame_latency`] for details.
    ///
    /// `None` => Let `wgpu` pick a default (currently `2`).
    pub desired_maximum_frame_latency: Option<u32>,
}

impl SurfaceConfig {
    /// Good default for GUIs with very little (or no) extra GPU work.
    pub const LOW_LATENCY: Self = Self {
        present_mode: wgpu::PresentMode::AutoVsync,

        desired_maximum_frame_latency: if cfg!(target_os = "ios") {
            None // The default is good on iOS, while `Some(1)` cuts FPS in half
        } else {
            Some(1)
        },
    };

    /// Good default for GUIs with a lot of extra GPU work,
    /// or that want to prioritize smoothness over latency.
    pub const HIGH_THROUGHPUT: Self = Self {
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: Some(2), // High-throughput.
    };
}

/// The configured HDR color space and current headroom of the root viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayOutput {
    /// Configured presentation format, absent while the surface is unavailable.
    pub format: Option<wgpu::TextureFormat>,
    /// Absent for SDR or while the surface is unavailable.
    pub color_space: Option<wgpu::SurfaceColorSpace>,
    /// Peak relative to SDR white, if the display reports it.
    pub headroom: Option<f32>,
}

/// Access to the render state for egui.
#[derive(Clone)]
pub struct RenderState {
    /// Wgpu adapter used for rendering.
    pub adapter: wgpu::Adapter,

    /// All the available adapters.
    ///
    /// This is not available on web.
    /// On web, we always select WebGPU is available, then fall back to WebGL if not.
    #[cfg(not(target_arch = "wasm32"))]
    pub available_adapters: Vec<wgpu::Adapter>,

    /// Wgpu instance used for creating surfaces and adapters.
    pub instance: wgpu::Instance,

    /// Wgpu device used for rendering, created from the adapter.
    pub device: wgpu::Device,

    /// Wgpu queue used for rendering, created from the adapter.
    pub queue: wgpu::Queue,

    /// The scene render target format. The native painter may convert it for presentation.
    pub target_format: wgpu::TextureFormat,

    /// The scene uses linear HDR pixels and can present to either an HDR or an SDR surface.
    pub hdr_scene: bool,

    /// The native painter publishes output changes after surface configuration.
    pub display_output: Arc<RwLock<DisplayOutput>>,

    /// Egui renderer responsible for drawing the UI.
    pub renderer: Arc<RwLock<Renderer>>,
}

async fn request_adapter(
    instance: &wgpu::Instance,
    power_preference: wgpu::PowerPreference,
    compatible_surface: Option<&wgpu::Surface<'_>>,
    available_adapters: &[wgpu::Adapter],
) -> Result<wgpu::Adapter, WgpuError> {
    profiling::function_scope!();

    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference,
            compatible_surface,
            // We don't expose this as an option right now since it's fairly rarely useful:
            // * only has an effect on native
            // * fails if there's no software rasterizer available
            // * can achieve the same with `native_adapter_selector`
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
        .inspect_err(|_err| {
            if cfg!(target_arch = "wasm32") {
                // Nothing to add here
            } else if available_adapters.is_empty() {
                if std::env::var("DYLD_LIBRARY_PATH").is_ok() {
                    // DYLD_LIBRARY_PATH can sometimes lead to loading dylibs that cause
                    // us to find zero adapters. Very strange.
                    // I don't want to debug this again.
                    // See https://github.com/rerun-io/rerun/issues/11351 for more
                    log::warn!(
                        "No wgpu adapter found. This could be because DYLD_LIBRARY_PATH causes dylibs to be loaded that interfere with Metal device creation. Try restarting with DYLD_LIBRARY_PATH=''"
                    );
                } else {
                    log::info!("No wgpu adapter found");
                }
            } else if available_adapters.len() == 1 {
                log::info!(
                    "The only available wgpu adapter was not suitable: {}",
                    adapter_info_summary(&available_adapters[0].get_info())
                );
            } else {
                log::info!(
                    "No suitable wgpu adapter found out of the {} available ones: {}",
                    available_adapters.len(),
                    describe_adapters(available_adapters)
                );
            }
        })?;

    if 1 < available_adapters.len() {
        log::info!(
            "There are {} available wgpu adapters: {}",
            available_adapters.len(),
            describe_adapters(available_adapters)
        );
    }

    Ok(adapter)
}

impl RenderState {
    /// Creates a new [`RenderState`], containing everything needed for drawing egui with wgpu.
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn create(
        config: &WgpuConfiguration,
        instance: &wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'static>>,
        options: RendererOptions,
    ) -> Result<Self, WgpuError> {
        profiling::scope!("RenderState::create"); // async yield give bad names using `profile_function`

        // This is always an empty list on web.
        #[cfg(not(target_arch = "wasm32"))]
        let available_adapters = {
            let backends = if let WgpuSetup::CreateNew(create_new) = &config.wgpu_setup {
                create_new.instance_descriptor.backends
            } else {
                wgpu::Backends::all()
            };

            instance.enumerate_adapters(backends).await
        };

        let (instance, adapter, device, queue) = match config.wgpu_setup.clone() {
            WgpuSetup::CreateNew(WgpuSetupCreateNew {
                instance_descriptor: _,
                display_handle: _,
                power_preference,
                native_adapter_selector: _native_adapter_selector,
                device_descriptor,
            }) => {
                let adapter = {
                    #[cfg(target_arch = "wasm32")]
                    {
                        request_adapter(instance, power_preference, compatible_surface, &[]).await
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(native_adapter_selector) = _native_adapter_selector {
                        native_adapter_selector(&available_adapters, compatible_surface)
                            .map_err(WgpuError::CustomNativeAdapterSelectionError)
                    } else {
                        request_adapter(
                            instance,
                            power_preference,
                            compatible_surface,
                            &available_adapters,
                        )
                        .await
                    }
                }?;

                let (device, queue) = {
                    profiling::scope!("request_device");
                    let desc = (*device_descriptor)(&adapter);
                    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
                    let with_metadata = config
                        .prefer_hdr
                        .then(|| lightcraft_wincolor::vulkan::open_device(&adapter, &desc))
                        .flatten();
                    #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
                    let with_metadata = None;
                    match with_metadata {
                        Some(pair) => pair,
                        None => adapter.request_device(&desc).await?,
                    }
                };

                (instance.clone(), adapter, device, queue)
            }
            WgpuSetup::Existing(WgpuSetupExisting {
                instance,
                adapter,
                device,
                queue,
            }) => (instance, adapter, device, queue),
        };

        #[cfg(feature = "winit")]
        config.watch_device(&device);

        log_adapter_info(&adapter.get_info());

        let capabilities = {
            profiling::scope!("get_capabilities");
            compatible_surface.map(|s| s.get_capabilities(&adapter))
        };
        let surface_formats = capabilities.as_ref().map_or_else(
            || vec![wgpu::TextureFormat::Rgba8Unorm],
            |c| c.formats.clone(),
        );
        // The window can move to an HDR monitor after startup. Keep the scene format stable
        // across monitor changes, and select the presentation format for each surface separately.
        let hdr_scene = config.prefer_hdr
            && compatible_surface.is_some()
            && matches!(
                adapter.get_info().backend,
                wgpu::Backend::Metal | wgpu::Backend::Dx12 | wgpu::Backend::Vulkan
            )
            && {
                use wgpu::TextureFormatFeatureFlags as Flags;
                let format = wgpu::TextureFormat::Rgba16Float;
                let features = device.features();
                // Match wgpu's device validation for both WebGPU and downlevel adapters.
                let adapter_formats = features
                    .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
                    || !adapter
                        .get_downlevel_capabilities()
                        .flags
                        .contains(wgpu::DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT);
                let float = if adapter_formats {
                    adapter.get_texture_format_features(format)
                } else {
                    format.guaranteed_format_features(features)
                };
                let samples = options.msaa_samples.max(1);
                float.allowed_usages.contains(
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC
                        | wgpu::TextureUsages::COPY_DST,
                ) && float.flags.contains(Flags::BLENDABLE | Flags::FILTERABLE)
                    && float.flags.sample_count_supported(samples)
                    && (samples == 1 || float.flags.contains(Flags::MULTISAMPLE_RESOLVE))
            };
        let target_format = if hdr_scene {
            wgpu::TextureFormat::Rgba16Float
        } else {
            crate::preferred_framebuffer_format(&surface_formats)?
        };

        // Return startup pipeline errors so eframe's caller can retry with another renderer.
        #[cfg(feature = "winit")]
        let renderer =
            winit::catch_errors(&device, || Renderer::new(&device, target_format, options))
                .await
                .map_err(WgpuError::CreateRenderer)?;
        #[cfg(not(feature = "winit"))]
        let renderer = Renderer::new(&device, target_format, options);

        // Device loss reaches the callback, outside the renderer's error scopes.
        #[cfg(feature = "winit")]
        if config.device_is_lost() {
            return Err(WgpuError::DeviceLost);
        }

        // On wasm, depending on feature flags, wgpu objects may or may not implement sync.
        // It doesn't make sense to switch to Rc for that special usecase, so simply disable the lint.
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        Ok(Self {
            instance,
            adapter,
            #[cfg(not(target_arch = "wasm32"))]
            available_adapters,
            device,
            queue,
            target_format,
            hdr_scene,
            display_output: Default::default(),
            renderer: Arc::new(RwLock::new(renderer)),
        })
    }
}

fn describe_adapters(adapters: &[wgpu::Adapter]) -> String {
    if adapters.is_empty() {
        "(none)".to_owned()
    } else if adapters.len() == 1 {
        adapter_info_summary(&adapters[0].get_info())
    } else {
        adapters
            .iter()
            .map(|a| format!("{{{}}}", adapter_info_summary(&a.get_info())))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Specifies which action should be taken as consequence of a surface error.
pub enum SurfaceErrorAction {
    /// Do nothing and skip the current frame.
    SkipFrame,

    /// Reconfigure the existing surface, then skip the current frame.
    ///
    /// Calls [`wgpu::Surface::configure`] on the current surface object.
    /// Use for [`wgpu::CurrentSurfaceTexture::Outdated`].
    Reconfigure,

    /// Drop the surface, create a new one via [`wgpu::Instance::create_surface`], configure it,
    /// then skip the current frame.
    ///
    /// Use for [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the same surface
    /// object cannot recover.
    RecreateSurface,
}

/// A terminal signal for one window device. A lost surface alone does not set it.
#[derive(Debug, Default)]
pub struct DeviceLoss {
    lost: std::sync::atomic::AtomicBool,
    #[cfg(feature = "winit")]
    wake: std::sync::OnceLock<std::sync::Weak<egui::Context>>,
}

impl DeviceLoss {
    /// Wake the root even when the window is idle. The host owns the context.
    #[cfg(feature = "winit")]
    pub fn wake_on_loss(&self, ctx: &Arc<egui::Context>) {
        let _ = self.wake.set(Arc::downgrade(ctx));
        // Pair with notify: either this thread sees the loss or the callback sees the context.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        if self.is_lost() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    /// Forward a loss if a host replaces the painter's device callback.
    pub fn notify(&self) {
        if self.lost.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        #[cfg(feature = "winit")]
        {
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            if let Some(ctx) = self.wake.get().and_then(std::sync::Weak::upgrade) {
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        }
    }

    /// A lost device cannot accept any more work.
    pub fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Configuration for using wgpu with eframe or the egui-wgpu winit feature.
#[derive(Clone)]
pub struct WgpuConfiguration {
    /// Runtime-mutable configuration for the surface (present mode, frame latency).
    pub surface: SurfaceConfig,

    /// How to create the wgpu adapter & device
    pub wgpu_setup: WgpuSetup,

    /// Callback for surface status changes.
    ///
    /// Called with the [`wgpu::CurrentSurfaceTexture`] result whenever acquiring a frame
    /// does not return [`wgpu::CurrentSurfaceTexture::Success`]. For
    /// [`wgpu::CurrentSurfaceTexture::Suboptimal`], egui uses the frame as-is and
    /// defers surface reconfiguration to the next frame — the callback is not invoked
    /// in that case either.
    pub on_surface_status:
        Arc<dyn Fn(&wgpu::CurrentSurfaceTexture) -> SurfaceErrorAction + Send + Sync>,

    /// Prefer a floating-point HDR window when the surface supports it. The native
    /// painter uses extended linear sRGB or, with `wayland-hdr`, BT.2100 PQ.
    /// Windows uses HDR presentation only while the current monitor reports HDR headroom.
    /// Window screenshots use SDR sRGB and clip highlights above white.
    /// Defaults to `false`.
    pub prefer_hdr: bool,

    /// On each paint, drop deferred screenshot requests at least this old without a callback.
    /// If painting stops, requests stay queued until the next paint or surface removal.
    /// Set this to the host's fallback interval. By default, requests wait until recovery.
    pub deferred_capture_timeout: Option<web_time::Duration>,

    /// Opt into a device-lost callback for the native painter. Supply one signal per
    /// device. If the host replaces the callback it must also notify this signal.
    /// The default leaves any callback on a supplied device untouched.
    pub device_lost: Option<Arc<DeviceLoss>>,
}

// Compile-time check that `WgpuConfiguration` is `Send + Sync`.
// Deliberately not a `#[test]`: tests never run on wasm, but `cargo check` does.
// On wasm this only holds with `fragile-send-sync-non-atomic-wasm` and without threads;
// look at the feature flag for an explanation.
#[cfg(any(
    not(target_arch = "wasm32"),
    all(
        feature = "fragile-send-sync-non-atomic-wasm",
        not(target_feature = "atomics")
    ),
))]
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WgpuConfiguration>();
};

impl core::fmt::Debug for WgpuConfiguration {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Self {
            surface,
            wgpu_setup,
            on_surface_status: _,
            prefer_hdr,
            deferred_capture_timeout,
            device_lost,
        } = self;
        f.debug_struct("WgpuConfiguration")
            .field("surface", &surface)
            .field("wgpu_setup", &wgpu_setup)
            .field("prefer_hdr", &prefer_hdr)
            .field("deferred_capture_timeout", &deferred_capture_timeout)
            .field("device_lost", &device_lost)
            .finish_non_exhaustive()
    }
}

impl WgpuConfiguration {
    #[inline]
    pub fn with_surface_config(mut self, surface_config: SurfaceConfig) -> Self {
        self.surface = surface_config;
        self
    }
}

impl Default for WgpuConfiguration {
    fn default() -> Self {
        Self {
            surface: SurfaceConfig::HIGH_THROUGHPUT,

            // No display handle available at this point — callers should replace this with
            // `WgpuSetup::from_display_handle(...)` before creating the instance if one is available.
            wgpu_setup: WgpuSetup::without_display_handle(),
            on_surface_status: Arc::new(|status| match status {
                wgpu::CurrentSurfaceTexture::Outdated => {
                    // The compositor changed the surface (resize, scale, output, …). wgpu
                    // requires us to reconfigure before the next acquire. Skipping would mean
                    // we are stuck in `Outdated` forever.
                    log::trace!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::Reconfigure
                }
                wgpu::CurrentSurfaceTexture::Lost => {
                    // The underlying surface is gone and we need a fresh one from the `wgpu::Instance`.
                    log::debug!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::RecreateSurface
                }
                wgpu::CurrentSurfaceTexture::Occluded => {
                    // App is hidden (minimized / behind another window). Skip silently.
                    log::trace!("Skipping frame due to occlusion.");
                    SurfaceErrorAction::SkipFrame
                }
                _ => {
                    log::warn!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::SkipFrame
                }
            }),
            prefer_hdr: false,
            deferred_capture_timeout: None,
            device_lost: None,
        }
    }
}

/// Choose an SDR framebuffer. With automatic color space selection a float
/// format can enable extended-linear output even when HDR is disabled.
///
/// # Errors
/// Returns [`WgpuError::NoSurfaceFormatsAvailable`] if there is no supported SDR format.
pub fn preferred_framebuffer_format(
    formats: &[wgpu::TextureFormat],
) -> Result<wgpu::TextureFormat, WgpuError> {
    use wgpu::TextureFormat as F;
    let mut srgb = None;
    for &format in formats {
        match format {
            F::Bgra8Unorm | F::Rgba8Unorm => return Ok(format),
            F::Bgra8UnormSrgb | F::Rgba8UnormSrgb if srgb.is_none() => srgb = Some(format),
            _ => {}
        }
    }
    srgb.or_else(|| {
        formats
            .contains(&F::Rgb10a2Unorm)
            .then_some(F::Rgb10a2Unorm)
    })
    .ok_or(WgpuError::NoSurfaceFormatsAvailable)
}

/// The HDR framebuffer format a surface with these capabilities offers, if any.
///
/// That is [`wgpu::TextureFormat::Rgba16Float`] in the extended linear sRGB color space (scRGB,
/// where `1.0` is SDR white and larger values are brighter). With [`wgpu::SurfaceColorSpace::Auto`] (the default), wgpu configures an `Rgba16Float` surface
/// in exactly that color space when it is supported. See [`WgpuConfiguration::prefer_hdr`].
pub fn preferred_hdr_framebuffer_format(
    capabilities: &wgpu::SurfaceCapabilities,
) -> Option<wgpu::TextureFormat> {
    let format = wgpu::TextureFormat::Rgba16Float;
    capabilities
        .color_spaces(format)
        .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
        .then_some(format)
}

/// Take's epi's depth/stencil bits and returns the corresponding wgpu format.
pub fn depth_format_from_bits(depth_buffer: u8, stencil_buffer: u8) -> Option<wgpu::TextureFormat> {
    match (depth_buffer, stencil_buffer) {
        (0, 8) => Some(wgpu::TextureFormat::Stencil8),
        (16, 0) => Some(wgpu::TextureFormat::Depth16Unorm),
        (24, 0) => Some(wgpu::TextureFormat::Depth24Plus),
        (24, 8) => Some(wgpu::TextureFormat::Depth24PlusStencil8),
        (32, 0) => Some(wgpu::TextureFormat::Depth32Float),
        (32, 8) => Some(wgpu::TextureFormat::Depth32FloatStencil8),
        _ => None,
    }
}

// ---------------------------------------------------------------------------

fn log_adapter_info(info: &wgpu::AdapterInfo) {
    let summary = adapter_info_summary(info);

    let is_test = cfg!(test); // Software rasterizers are expected (and preferred) during testing!

    if info.device_type == wgpu::DeviceType::Cpu && !is_test {
        log::warn!("Software rasterizer detected - loss of performance expected. {summary}");
    } else {
        log::debug!("wgpu adapter: {summary}");
    }
}

/// A human-readable summary about an adapter
pub fn adapter_info_summary(info: &wgpu::AdapterInfo) -> String {
    let wgpu::AdapterInfo {
        name,
        vendor,
        device,
        device_type,
        driver,
        driver_info,
        backend,
        device_pci_bus_id,
        subgroup_min_size,
        subgroup_max_size,
        transient_saves_memory,
        limit_bucket,
    } = &info;

    // Example values:
    // > name: "llvmpipe (LLVM 16.0.6, 256 bits)", device_type: Cpu, backend: Vulkan, driver: "llvmpipe", driver_info: "Mesa 23.1.6-arch1.4 (LLVM 16.0.6)"
    // > name: "Apple M1 Pro", device_type: IntegratedGpu, backend: Metal, driver: "", driver_info: ""
    // > name: "ANGLE (Apple, Apple M1 Pro, OpenGL 4.1)", device_type: IntegratedGpu, backend: Gl, driver: "", driver_info: ""

    use core::fmt::Write as _;

    let mut summary = format!("backend: {backend:?}, device_type: {device_type:?}");

    if !name.is_empty() {
        write!(summary, ", name: {name:?}").ok();
    }
    if !driver.is_empty() {
        write!(summary, ", driver: {driver:?}").ok();
    }
    if !driver_info.is_empty() {
        write!(summary, ", driver_info: {driver_info:?}").ok();
    }
    if *vendor != 0 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            write!(
                summary,
                ", vendor: {} (0x{vendor:04X})",
                parse_vendor_id(*vendor)
            )
            .ok();
        }
        #[cfg(target_arch = "wasm32")]
        {
            write!(summary, ", vendor: 0x{vendor:04X}").ok();
        }
    }
    if *device != 0 {
        write!(summary, ", device: 0x{device:02X}").ok();
    }
    if !device_pci_bus_id.is_empty() {
        write!(summary, ", pci_bus_id: {device_pci_bus_id:?}").ok();
    }
    if *subgroup_min_size != 0 || *subgroup_max_size != 0 {
        write!(
            summary,
            ", subgroup_size: {subgroup_min_size}..={subgroup_max_size}"
        )
        .ok();
    }
    write!(
        summary,
        ", transient_saves_memory: {transient_saves_memory:?}"
    )
    .ok();
    write!(summary, ", limit_bucket: {limit_bucket:?}").ok();

    summary
}

/// Tries to parse the adapter's vendor ID to a human-readable string.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse_vendor_id(vendor_id: u32) -> &'static str {
    match vendor_id {
        wgpu::hal::auxil::db::amd::VENDOR => "AMD",
        wgpu::hal::auxil::db::apple::VENDOR => "Apple",
        wgpu::hal::auxil::db::arm::VENDOR => "ARM",
        wgpu::hal::auxil::db::broadcom::VENDOR => "Broadcom",
        wgpu::hal::auxil::db::imgtec::VENDOR => "Imagination Technologies",
        wgpu::hal::auxil::db::intel::VENDOR => "Intel",
        wgpu::hal::auxil::db::mesa::VENDOR => "Mesa",
        wgpu::hal::auxil::db::nvidia::VENDOR => "NVIDIA",
        wgpu::hal::auxil::db::qualcomm::VENDOR => "Qualcomm",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capabilities(
        formats: &[(wgpu::TextureFormat, wgpu::SurfaceColorSpaces)],
    ) -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats: formats.iter().map(|(f, _)| *f).collect(),
            format_capabilities: formats
                .iter()
                .map(|(format, color_spaces)| wgpu::SurfaceFormatCapabilities {
                    format: *format,
                    color_spaces: *color_spaces,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn sdr_selection_skips_float_surfaces_even_when_listed_first() {
        use wgpu::TextureFormat as F;
        for format in [F::Bgra8UnormSrgb, F::Rgba8UnormSrgb, F::Rgb10a2Unorm] {
            assert_eq!(
                preferred_framebuffer_format(&[F::Rgba16Float, format]).ok(),
                Some(format)
            );
        }
        assert!(preferred_framebuffer_format(&[F::Rgba16Float]).is_err());
    }

    #[test]
    fn hdr_format_needs_rgba16float_in_extended_linear_srgb() {
        use wgpu::{SurfaceColorSpaces as Cs, TextureFormat as F};
        let hdr = capabilities(&[
            (F::Bgra8Unorm, Cs::SRGB),
            (F::Rgba16Float, Cs::SRGB | Cs::EXTENDED_SRGB_LINEAR),
        ]);
        assert_eq!(preferred_hdr_framebuffer_format(&hdr), Some(F::Rgba16Float));
        // fp16 offered, but not as scRGB: no HDR
        let srgb_only = capabilities(&[(F::Bgra8Unorm, Cs::SRGB), (F::Rgba16Float, Cs::SRGB)]);
        assert_eq!(preferred_hdr_framebuffer_format(&srgb_only), None);
        // an SDR surface
        let sdr = capabilities(&[(F::Bgra8Unorm, Cs::SRGB)]);
        assert_eq!(preferred_hdr_framebuffer_format(&sdr), None);
        // the 8-bit choice is unchanged either way
        assert_eq!(
            preferred_framebuffer_format(&hdr.formats).ok(),
            Some(F::Bgra8Unorm)
        );
    }
}
