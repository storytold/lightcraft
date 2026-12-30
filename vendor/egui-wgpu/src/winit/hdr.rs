//! Luminance of the output showing one native viewport.

#[cfg(not(windows))]
use super::RenderState;
use web_time::Duration;
#[cfg(not(windows))]
use web_time::Instant;

#[cfg(not(windows))]
pub(crate) const PQ_REFERENCE_WHITE: u16 = 203;

const SCRGB_UNIT_NITS: f32 = 80.0;

pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct WindowHdr {
    #[cfg(not(windows))]
    pub(super) last_read: Option<Instant>,
    pub(super) headroom: Option<f32>,
    /// SDR white in scRGB units, or in nits for a PQ surface.
    pub(super) white: f32,
    /// The Wayland Vulkan driver is expected to use Windows-scRGB for its linear HDR surface.
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    pub(super) windows_scrgb: bool,
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    wayland: Option<lightcraft_wincolor::wayland::OutputQuery>,
}

impl Default for WindowHdr {
    fn default() -> Self {
        Self {
            #[cfg(not(windows))]
            last_read: None,
            headroom: None,
            white: 1.0,
            #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
            windows_scrgb: false,
            #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
            wayland: Default::default(),
        }
    }
}

impl WindowHdr {
    /// DWM surface selection and scRGB white must use the same DXGI observation.
    #[cfg(any(windows, test))]
    pub(super) fn update_windows(&mut self, info: &wgpu::DisplayHdrInfo) -> bool {
        self.headroom = info.tone_map_headroom();
        let hdr = self.headroom.is_some_and(|h| h > 1.0);
        self.white = if hdr {
            info.luminance
                .and_then(|l| l.sdr_white_nits)
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(SCRGB_UNIT_NITS)
                / SCRGB_UNIT_NITS
        } else {
            1.0
        };
        hdr
    }

    #[cfg(not(windows))]
    pub(super) fn refresh(
        &mut self,
        _window: &std::sync::Arc<winit::window::Window>,
        _surface: &wgpu::Surface<'_>,
        _render: &RenderState,
        space: Option<wgpu::SurfaceColorSpace>,
    ) -> bool {
        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
        let (headroom, white_nits, windows_scrgb, changed) = {
            if space.is_none()
                || self
                    .last_read
                    .is_some_and(|t| t.elapsed() < REFRESH_INTERVAL)
            {
                return false;
            }
            self.last_read = Some(Instant::now());
            let info = _surface.display_hdr_info(&_render.adapter);
            (
                info.tone_map_headroom(),
                info.luminance.and_then(|l| l.sdr_white_nits),
                false,
                false,
            )
        };
        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        let (headroom, white_nits, windows_scrgb, changed) = {
            if self.wayland.is_none() {
                if self
                    .last_read
                    .is_some_and(|t| t.elapsed() < REFRESH_INTERVAL)
                {
                    return false;
                }
                self.last_read = Some(Instant::now());
                self.wayland = lightcraft_wincolor::wayland::OutputQuery::new(_window.clone());
            }
            // Dispatch window feedback before every draw. No socket read blocks the UI.
            let previous = self.levels();
            let levels = self.wayland.as_mut().and_then(|query| query.read());
            let windows_scrgb = self
                .wayland
                .as_ref()
                .is_some_and(|query| query.supports_windows_scrgb())
                && mesa_uses_windows_scrgb(&_render.adapter.get_info());
            let changed = levels != previous
                || (space == Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear)
                    && self.windows_scrgb != windows_scrgb);
            self.windows_scrgb = windows_scrgb;
            (
                levels.and_then(|l| l.headroom()),
                levels.map(|l| l.white as f32),
                windows_scrgb,
                changed,
            )
        };
        self.headroom = headroom;
        self.white = output_white(space, white_nits, windows_scrgb);
        // SDR swapchains have no HDR metadata. Keep their new levels for the next HDR output.
        changed && space.is_some()
    }

    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    pub(super) fn levels(&self) -> Option<lightcraft_wincolor::wayland::Luminance> {
        self.wayland.as_ref().and_then(|query| query.levels())
    }
}

/// Vulkan exposes the swapchain color space but does not report the Wayland image description
/// selected by WSI. Use the Mesa version heuristic from AhmedKhan-GH/lightcraft#1.
#[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
fn mesa_uses_windows_scrgb(adapter: &wgpu::AdapterInfo) -> bool {
    adapter.backend == wgpu::Backend::Vulkan
        && adapter
            .driver_info
            .strip_prefix("Mesa ")
            .and_then(|version| version.split_once('.'))
            .and_then(|(major, _)| major.parse::<u32>().ok())
            .is_some_and(|major| major >= 27)
}

#[cfg(not(windows))]
fn output_white(
    space: Option<wgpu::SurfaceColorSpace>,
    white_nits: Option<f32>,
    windows_scrgb: bool,
) -> f32 {
    let nits = white_nits.filter(|n| n.is_finite() && *n > 0.0);
    match space {
        Some(wgpu::SurfaceColorSpace::Bt2100Pq) => nits.unwrap_or(f32::from(PQ_REFERENCE_WHITE)),
        // Wayland Windows-scRGB represents 80 nits per unit. Relative linear surfaces
        // (including Metal EDR) already place reference white at 1.0.
        Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear) if windows_scrgb => {
            nits.unwrap_or(SCRGB_UNIT_NITS) / SCRGB_UNIT_NITS
        }
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::WindowHdr;

    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    #[test]
    fn absolute_linear_encoding_requires_a_matching_vulkan_driver() {
        let mut adapter =
            wgpu::AdapterInfo::new(wgpu::DeviceType::IntegratedGpu, wgpu::Backend::Vulkan);
        for (version, expected) in [
            ("Mesa 26.3.2", false),
            ("Mesa 27.0.0-devel", true),
            ("595.71.05", false),
            ("Mesa 27", false),
        ] {
            adapter.driver_info = version.into();
            assert_eq!(
                super::mesa_uses_windows_scrgb(&adapter),
                expected,
                "{version}"
            );
        }
        adapter.driver_info = "Mesa 27.0.0-devel".into();
        adapter.backend = wgpu::Backend::Gl;
        assert!(!super::mesa_uses_windows_scrgb(&adapter));
    }

    #[cfg(not(windows))]
    #[test]
    fn reference_white_uses_the_units_of_each_surface() {
        use wgpu::SurfaceColorSpace::{Bt2100Pq, ExtendedSrgbLinear};
        let linear = Some(ExtendedSrgbLinear);
        let pq = Some(Bt2100Pq);
        assert_eq!(super::output_white(linear, Some(203.0), true) * 80.0, 203.0);
        assert_eq!(super::output_white(linear, Some(203.0), false), 1.0);
        assert_eq!(super::output_white(None, Some(203.0), true), 1.0);
        assert_eq!(super::output_white(pq, Some(100.0), true), 100.0);
        for missing in [None, Some(0.0), Some(f32::NAN)] {
            assert_eq!(super::output_white(linear, missing, true), 1.0);
            assert_eq!(super::output_white(pq, missing, true), 203.0);
        }
    }

    #[test]
    fn windows_uses_one_observation_for_hdr_and_reference_white() {
        let mut output = WindowHdr::default();
        let hdr = wgpu::DisplayHdrInfo {
            luminance: Some(wgpu::DisplayLuminance {
                max_nits: Some(1000.0),
                sdr_white_nits: Some(200.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(output.update_windows(&hdr));
        assert_eq!((output.headroom, output.white), (Some(5.0), 2.5));
        // A change to Windows SDR content brightness can leave the swapchain format intact.
        let brighter_white = wgpu::DisplayHdrInfo {
            luminance: Some(wgpu::DisplayLuminance {
                max_nits: Some(1000.0),
                sdr_white_nits: Some(280.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(output.update_windows(&brighter_white));
        assert_eq!((output.headroom, output.white), (Some(1000.0 / 280.0), 3.5));
        let sdr = wgpu::DisplayHdrInfo {
            coarse: Some(wgpu::DisplayCoarseRange {
                high_dynamic_range: Some(false),
                ..Default::default()
            }),
            ..hdr
        };
        assert!(!output.update_windows(&sdr));
        assert_eq!((output.headroom, output.white), (Some(1.0), 1.0));
        assert!(!output.update_windows(&Default::default()));
        assert_eq!((output.headroom, output.white), (None, 1.0));
    }
}
