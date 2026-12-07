//! Luminance of the output showing one native viewport.

use super::RenderState;
use std::time::{Duration, Instant};

pub(crate) const PQ_REFERENCE_WHITE: f32 = 203.0;

pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct WindowHdr {
    last_read: Option<Instant>,
    pub(super) headroom: Option<f32>,
    /// SDR white in scRGB units, or in nits for a PQ surface.
    pub(super) white: f32,
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    wayland: Option<crate::wayland_hdr::OutputQuery>,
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
        surface: &wgpu::Surface<'_>,
        render: &RenderState,
        space: wgpu::SurfaceColorSpace,
    ) {
        if self
            .last_read
            .is_some_and(|t| t.elapsed() < REFRESH_INTERVAL)
        {
            return;
        }
        self.last_read = Some(Instant::now());
        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
        let (headroom, white_nits) = {
            let info = surface.display_hdr_info(&render.adapter);
            (
                info.tone_map_headroom(),
                info.luminance.and_then(|l| l.sdr_white_nits),
            )
        };
        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        let (headroom, white_nits) = {
            use winit::platform::wayland::MonitorHandleExtWayland as _;
            let previous = self.wayland.as_ref().and_then(|query| query.levels());
            if self.wayland.is_none() {
                self.wayland = crate::wayland_hdr::OutputQuery::new(_window.clone());
            }
            let levels = self.wayland.as_mut().and_then(|query| query.read(_window.current_monitor().map(|m| m.native_id())));
            if levels != previous {
                self.set_metadata(&render.device, surface, space);
            }
            (
                levels.and_then(|l| l.headroom()),
                levels.map(|l| l.white as f32),
            )
        };
        self.headroom = headroom;
        let white_nits = white_nits.filter(|n| n.is_finite() && *n > 0.0);
        self.white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
            white_nits.unwrap_or(PQ_REFERENCE_WHITE)
        } else if cfg!(windows) && self.headroom.is_some_and(|h| h > 1.0) {
            white_nits.unwrap_or(80.0) / 80.0
        } else {
            1.0
        };
    }

    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    pub(super) fn set_metadata(
        &self,
        device: &wgpu::Device,
        surface: &wgpu::Surface<'_>,
        space: wgpu::SurfaceColorSpace,
    ) {
        crate::wayland_hdr::set_metadata(device, surface, self.wayland.as_ref().and_then(|query| query.levels()), space);
    }
}
