//! Startup preferences and diagnostics for the native HDR window.
//! egui negotiates the surface. The presenter checks the current headroom as the window moves.

use eframe::wgpu::{SurfaceColorSpace, TextureFormat};

/// Log the format and color space that egui actually selected.
pub fn report(wanted: bool, state: Option<&eframe::egui_wgpu::RenderState>) {
    let current = state.map(|s| *s.display_output.read()).unwrap_or_default();
    let output = state.map(|s| (s.target_format, current.color_space));
    let headroom = current.headroom;
    let message = output_status(wanted, output, headroom);
    log::info!(
        "display: {message} (scene {:?}, surface {:?}, color space {:?}, headroom {headroom:?})",
        state.map(|s| s.target_format),
        current.format,
        current.color_space
    );
}

fn output_status(wanted: bool, output: Option<(TextureFormat, Option<SurfaceColorSpace>)>, headroom: Option<f32>) -> &'static str {
    if !wanted {
        return "SDR (HDR display is switched off)";
    }
    match output {
        None => "SDR (the window renderer is not wgpu)",
        Some((format, space)) if lightcraft_hdr_display::HdrDisplay::supports(format, space) => match headroom {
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
pub fn unix_display(x11: bool, wayland: bool, preference: Option<&str>, renderer: eframe::Renderer, native_hdr: bool) -> UnixDisplay {
    match preference {
        Some("1") => UnixDisplay::Wayland,
        Some("0") if x11 => UnixDisplay::X11,
        None if x11 && wayland && native_hdr && renderer == eframe::Renderer::Wgpu => UnixDisplay::WaylandWithX11Fallback,
        None if x11 => UnixDisplay::X11,
        _ => UnixDisplay::Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextureFormat as F;

    #[test]
    fn eight_bit_surfaces_are_sdr() {
        for format in [F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba8Unorm] {
            assert!(output_status(true, Some((format, None)), Some(4.0)).starts_with("SDR"));
        }
    }

    #[test]
    fn hdr_needs_a_negotiated_window_and_current_headroom() {
        let hdr = Some((F::Rgba16Float, Some(SurfaceColorSpace::ExtendedSrgbLinear)));
        assert_eq!(output_status(true, hdr, Some(2.0)), "HDR");
        for headroom in [None, Some(1.0), Some(f32::NAN)] {
            assert!(output_status(true, hdr, headroom).starts_with("SDR"));
        }
        assert!(output_status(false, hdr, Some(4.0)).starts_with("SDR"));
        assert!(output_status(true, None, Some(4.0)).starts_with("SDR"));
    }

    #[test]
    fn both_hdr_color_spaces_require_the_negotiated_float_target() {
        for space in [SurfaceColorSpace::ExtendedSrgbLinear, SurfaceColorSpace::Bt2100Pq] {
            assert_eq!(output_status(true, Some((F::Rgba16Float, Some(space))), Some(2.0)), "HDR");
            assert!(output_status(true, Some((F::Rgb10a2Unorm, Some(space))), Some(2.0)).starts_with("SDR"));
        }
        assert!(output_status(true, Some((F::Rgba16Float, None)), Some(2.0)).starts_with("SDR"));
    }

    #[test]
    fn only_automatic_hdr_with_both_displays_can_retry_on_x11() {
        use UnixDisplay::{Default, Wayland, WaylandWithX11Fallback, X11};
        use eframe::Renderer::{Glow, Wgpu};
        assert_eq!(unix_display(true, true, None, Wgpu, true), WaylandWithX11Fallback);
        assert_eq!(unix_display(true, true, None, Glow, true), X11);
        assert_eq!(unix_display(true, true, None, Wgpu, false), X11);
        assert_eq!(unix_display(true, false, None, Wgpu, true), X11);
        assert_eq!(unix_display(false, true, None, Wgpu, true), Default);
        assert_eq!(unix_display(true, true, Some("1"), Glow, false), Wayland);
        assert_eq!(unix_display(true, true, Some("0"), Wgpu, true), X11);
        assert_eq!(unix_display(false, true, Some("0"), Wgpu, true), Default);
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
