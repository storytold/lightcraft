//! Luminance of the output showing one native viewport.

use super::RenderState;
use web_time::{Duration, Instant};

pub(crate) const PQ_REFERENCE_WHITE: u16 = 203;

pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct WindowHdr {
    last_read: Option<Instant>,
    pub(super) headroom: Option<f32>,
    /// SDR white in scRGB units, or in nits for a PQ surface.
    pub(super) white: f32,
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    wayland: Option<lightcraft_wincolor::wayland::OutputQuery>,
}

impl Default for WindowHdr {
    fn default() -> Self {
        Self {
            last_read: None,
            headroom: None,
            white: 1.0,
            #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
            wayland: Default::default(),
        }
    }
}

impl WindowHdr {
    pub(super) fn refresh(
        &mut self,
        _window: &std::sync::Arc<winit::window::Window>,
        _surface: &wgpu::Surface<'_>,
        _render: &RenderState,
        space: wgpu::SurfaceColorSpace,
    ) -> bool {
        if self
            .last_read
            .is_some_and(|t| t.elapsed() < REFRESH_INTERVAL)
        {
            return false;
        }
        self.last_read = Some(Instant::now());
        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
        let (headroom, white_nits, changed) = {
            let info = _surface.display_hdr_info(&_render.adapter);
            (
                info.tone_map_headroom(),
                info.luminance.and_then(|l| l.sdr_white_nits),
                false,
            )
        };
        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        let (headroom, white_nits, changed) = {
            use winit::platform::wayland::MonitorHandleExtWayland as _;
            let previous = self.wayland.as_ref().and_then(|query| query.levels());
            if self.wayland.is_none() {
                self.wayland = lightcraft_wincolor::wayland::OutputQuery::new(_window.clone());
            }
            let levels = self
                .wayland
                .as_mut()
                .and_then(|query| query.read(_window.current_monitor().map(|m| m.native_id())));
            (
                levels.and_then(|l| l.headroom()),
                levels.map(|l| l.white as f32),
                levels != previous,
            )
        };
        self.headroom = headroom;
        let white_nits = white_nits.filter(|n| n.is_finite() && *n > 0.0);
        self.white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
            white_nits.unwrap_or(f32::from(PQ_REFERENCE_WHITE))
        } else if cfg!(windows) && self.headroom.is_some_and(|h| h > 1.0) {
            white_nits.unwrap_or(80.0) / 80.0
        } else {
            1.0
        };
        changed
    }

    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    pub(super) fn levels(&self) -> Option<lightcraft_wincolor::wayland::Luminance> {
        self.wayland.as_ref().and_then(|query| query.levels())
    }
}
