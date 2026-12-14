//! Startup preferences and diagnostics for the native HDR window.
//! egui negotiates the surface. The presenter checks the current headroom as the window moves.

use eframe::egui_wgpu::DisplayOutput;
use eframe::wgpu::TextureFormat;
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
use lightcraft_engine::gpu::backend::{Backends, WindowRenderer};

/// Log the format and color space that egui actually selected.
pub fn report(wanted: bool, state: Option<&eframe::egui_wgpu::RenderState>) {
    let current = state.map(|s| *s.display_output.read()).unwrap_or_default();
    let scene = state.map(|s| s.target_format);
    let headroom = current.headroom;
    let message = output_status(wanted, scene, current);
    log::info!("display: {message} (scene {:?}, surface {:?}, color space {:?}, headroom {headroom:?})", scene, current.format, current.color_space);
}

fn output_status(wanted: bool, scene: Option<TextureFormat>, output: DisplayOutput) -> &'static str {
    if !wanted {
        return "SDR (HDR display is switched off)";
    }
    match scene {
        None => "SDR (the window renderer is not wgpu)",
        Some(format) if lightcraft_hdr_display::HdrDisplay::supports(format, output.color_space) => match output.headroom {
            Some(h) if h.is_finite() && h > 1.0 => "HDR",
            Some(h) if h.is_finite() && h >= 1.0 => "SDR (the HDR window has no available headroom)",
            _ => "SDR (the HDR window has unknown headroom)",
        },
        Some(_) => "SDR (the window has no HDR surface)",
    }
}

/// Read the optional HDR window preference from LIGHTCRAFT_HDR_DISPLAY.
pub fn surface_override(env: Option<&str>) -> Option<bool> {
    match env.map(str::trim) {
        Some(s) if ["0", "off", "false", "no"].iter().any(|v| s.eq_ignore_ascii_case(v)) => Some(false),
        Some(s) if ["1", "on", "true", "yes"].iter().any(|v| s.eq_ignore_ascii_case(v)) => Some(true),
        _ => None,
    }
}

/// X11 supports file drops. An HDR Wgpu window needs native Wayland on Linux.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnixDisplay {
    Default,
    X11,
    Wayland,
    WaylandWithX11Fallback,
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
pub fn unix_display(x11: bool, wayland: bool, preference: Option<&str>, renderer: WindowRenderer, native_hdr: bool) -> UnixDisplay {
    match preference {
        Some("1") => UnixDisplay::Wayland,
        Some("0") if x11 => UnixDisplay::X11,
        None if x11 && wayland && native_hdr && matches!(renderer, WindowRenderer::Wgpu(backends) if backends.contains(Backends::VULKAN)) => {
            UnixDisplay::WaylandWithX11Fallback
        }
        None if x11 => UnixDisplay::X11,
        _ => UnixDisplay::Default,
    }
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
impl UnixDisplay {
    pub fn configure_wgpu(self, options: &mut eframe::egui_wgpu::WgpuConfiguration, wayland_available: bool) {
        // An X11 window cannot move to native Wayland during its lifetime.
        options.prefer_hdr &= self != Self::X11 && wayland_available;
        // GL would open an SDR Wayland window without file drops. If Vulkan fails,
        // the X11 retry starts a new process with the original backends, including GL.
        if self == Self::WaylandWithX11Fallback
            && let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup
        {
            setup.instance_descriptor.backends &= Backends::VULKAN;
        }
    }

    pub fn retry_on_x11(self, error: &eframe::Error) -> bool {
        use eframe::egui_wgpu::WgpuError;
        if self != Self::WaylandWithX11Fallback {
            return false;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if matches!(error, eframe::Error::WinitEventLoop(winit::error::EventLoopError::Os(_))) {
            return true;
        }
        matches!(
            error,
            eframe::Error::Winit(_)
                | eframe::Error::Wgpu(
                    WgpuError::RequestAdapterError(_)
                        | WgpuError::CustomNativeAdapterSelectionError(_)
                        | WgpuError::RequestDeviceError(_)
                        | WgpuError::CreateRenderer(_)
                        | WgpuError::NoSurfaceFormatsAvailable
                        | WgpuError::CreateSurfaceError(_)
                        | WgpuError::ConfigureSurface(_)
                        | WgpuError::HandleError(_)
                )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextureFormat as F;

    use eframe::wgpu::SurfaceColorSpace;

    #[test]
    fn eight_bit_surfaces_are_sdr() {
        for format in [F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba8Unorm] {
            let output = DisplayOutput { format: Some(format), color_space: None, headroom: Some(4.0) };
            assert!(output_status(true, Some(format), output).starts_with("SDR"));
        }
    }

    #[test]
    fn hdr_needs_a_negotiated_window_and_current_headroom() {
        let scene = Some(F::Rgba16Float);
        let output = DisplayOutput { format: scene, color_space: Some(SurfaceColorSpace::ExtendedSrgbLinear), headroom: Some(2.0) };
        assert_eq!(output_status(true, scene, output), "HDR");
        for headroom in [None, Some(1.0), Some(f32::NAN)] {
            assert!(output_status(true, scene, DisplayOutput { headroom, ..output }).starts_with("SDR"));
        }
        assert!(output_status(false, scene, output).starts_with("SDR"));
        assert!(output_status(true, None, output).starts_with("SDR"));
    }

    #[test]
    fn a_float_scene_can_present_to_a_packed_pq_or_sdr_surface() {
        let scene = Some(F::Rgba16Float);
        let pq = DisplayOutput { format: Some(F::Rgb10a2Unorm), color_space: Some(SurfaceColorSpace::Bt2100Pq), headroom: Some(2.0) };
        assert_eq!(output_status(true, scene, pq), "HDR");
        assert!(output_status(true, pq.format, pq).starts_with("SDR"));
        let sdr = DisplayOutput { format: Some(F::Bgra8Unorm), color_space: None, ..pq };
        assert!(output_status(true, scene, sdr).starts_with("SDR"));
    }

    #[test]
    fn only_automatic_hdr_with_both_displays_can_retry_on_x11() {
        use UnixDisplay::{Default, Wayland, WaylandWithX11Fallback, X11};
        use WindowRenderer::{Glow, Wgpu};
        let vulkan = Wgpu(Backends::VULKAN);
        assert_eq!(unix_display(true, true, None, vulkan, true), WaylandWithX11Fallback);
        assert_eq!(unix_display(true, true, None, Glow, true), X11);
        assert_eq!(unix_display(true, true, None, Wgpu(Backends::GL), true), X11);
        assert_eq!(unix_display(true, true, Some("1"), Wgpu(Backends::GL), true), Wayland);
        assert_eq!(unix_display(true, true, None, vulkan, false), X11);
        assert_eq!(unix_display(true, false, None, vulkan, true), X11);
        assert_eq!(unix_display(false, true, None, vulkan, true), Default);
        assert_eq!(unix_display(true, true, Some("1"), Glow, false), Wayland);
        assert_eq!(unix_display(true, true, Some("0"), vulkan, true), X11);
        assert_eq!(unix_display(false, true, Some("0"), vulkan, true), Default);
    }

    #[test]
    fn only_the_automatic_wayland_attempt_requires_vulkan() {
        use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
        let both = Backends::VULKAN | Backends::GL;
        let launch = |x11, wayland, preference, hdr| {
            let display = unix_display(x11, wayland, preference, WindowRenderer::Wgpu(both), hdr);
            let mut options = WgpuConfiguration { prefer_hdr: hdr, ..Default::default() };
            if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
                setup.instance_descriptor.backends = both;
            }
            display.configure_wgpu(&mut options, wayland);
            let WgpuSetup::CreateNew(setup) = options.wgpu_setup else { return None };
            Some((options.prefer_hdr, setup.instance_descriptor.backends))
        };
        assert_eq!(launch(true, true, None, true), Some((true, Backends::VULKAN)));
        assert_eq!(launch(true, true, Some("0"), true), Some((false, both)), "X11 retry keeps GL");
        assert_eq!(launch(true, true, Some("1"), true), Some((true, both)), "explicit Wayland");
        assert_eq!(launch(false, true, None, true), Some((true, both)), "Wayland only");
        assert_eq!(launch(false, false, None, true), Some((false, both)));
        assert_eq!(launch(true, true, None, false), Some((false, both)));
    }

    #[test]
    fn automatic_wayland_retries_window_initialization_failures_on_x11() {
        use eframe::egui_wgpu::WgpuError;
        let no_surface = eframe::Error::Wgpu(WgpuError::NoSurfaceFormatsAvailable);
        assert!(UnixDisplay::WaylandWithX11Fallback.retry_on_x11(&no_surface));
        let no_adapter = eframe::Error::Wgpu(WgpuError::CustomNativeAdapterSelectionError("no compatible adapter".into()));
        assert!(UnixDisplay::WaylandWithX11Fallback.retry_on_x11(&no_adapter));
        let no_renderer = eframe::Error::Wgpu(WgpuError::CreateRenderer(eframe::wgpu::Error::Internal {
            source: "pipeline creation failed".into(),
            description: "window renderer".into(),
        }));
        assert!(UnixDisplay::WaylandWithX11Fallback.retry_on_x11(&no_renderer));
        for display in [UnixDisplay::Wayland, UnixDisplay::X11, UnixDisplay::Default] {
            assert!(!display.retry_on_x11(&no_surface));
            assert!(!display.retry_on_x11(&no_renderer));
        }
        assert!(!UnixDisplay::WaylandWithX11Fallback.retry_on_x11(&eframe::Error::AppCreation("library failed".into())));
    }

    #[test]
    fn the_environment_overrides_only_recognized_values() {
        for off in ["0 ", "off", "FALSE", " No"] {
            assert_eq!(surface_override(Some(off)), Some(false), "{off}");
        }
        for on in ["1 ", "ON", "true", " yes"] {
            assert_eq!(surface_override(Some(on)), Some(true), "{on}");
        }
        assert_eq!(surface_override(None), None);
        assert_eq!(surface_override(Some("x")), None);
    }
}
