//! Startup preferences and diagnostics for the native HDR window.
//! egui negotiates the surface. The presenter checks the current headroom as the window moves.

use eframe::wgpu::{SurfaceColorSpace, TextureFormat};

/// Log the format and color space that egui actually selected.
pub fn report(wanted: bool, state: Option<&eframe::egui_wgpu::RenderState>) {
    let output = state.map(|s| (s.target_format, s.hdr_color_space));
    let headroom = state.and_then(|s| *s.display_headroom.read());
    let message = output_status(wanted, output, headroom);
    log::info!("display: {message} (surface {output:?}, headroom {headroom:?})");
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

/// Whether to ask for an HDR (scRGB) window surface (LR-VIEW-HDR-DISPLAY, taken when offered; see
/// lightcraft-hdr-display): `LIGHTCRAFT_HDR_DISPLAY` `0` / `1` (`env`) wins over the preference
/// (`setting`; off on Linux until turned on).
pub fn surface_wanted(env: Option<&str>, setting: bool) -> bool {
    match env {
        Some("0") => false,
        Some("1") => true,
        _ => setting,
    }
}

/// Whether to run through XWayland on a Wayland desktop (`display`: X11 is there). XWayland gives
/// file drag-and-drop from the file manager (winit has none on Wayland), but X11 windows get no HDR
/// surface: with HDR display on, native Wayland is kept. `LIGHTCRAFT_WAYLAND=1` forces native
/// Wayland, `=0` XWayland.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn use_xwayland(display: bool, wayland_env: Option<&str>, hdr_display: bool) -> bool {
    display
        && match wayland_env {
            Some("0") => true,
            Some(_) => false,
            None => !hdr_display,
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

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn hdr_display_keeps_native_wayland_unless_told_otherwise() {
        // no X11 to fall back to: native Wayland whatever is asked
        assert!(!use_xwayland(false, None, false));
        assert!(!use_xwayland(false, Some("0"), true));
        // HDR display on: native Wayland (only it gets an HDR surface); off: XWayland for drops
        assert!(!use_xwayland(true, None, true));
        assert!(use_xwayland(true, None, false));
        // LIGHTCRAFT_WAYLAND forces either way
        assert!(!use_xwayland(true, Some("1"), false));
        assert!(use_xwayland(true, Some("0"), true));
    }

    #[test]
    fn the_hdr_surface_follows_the_variable_then_the_setting() {
        assert!(!surface_wanted(Some("0"), true));
        assert!(surface_wanted(Some("1"), false));
        assert!(surface_wanted(None, true));
        assert!(!surface_wanted(Some("x"), false));
    }
}
