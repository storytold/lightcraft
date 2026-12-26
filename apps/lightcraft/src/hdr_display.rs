//! Startup preferences and diagnostics for the native HDR window.
//! egui negotiates the surface. The presenter checks the current headroom as the window moves.

use eframe::egui_wgpu::DisplayOutput;
use eframe::wgpu::TextureFormat;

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
