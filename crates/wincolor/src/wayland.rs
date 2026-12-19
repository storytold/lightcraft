//! Output luminance from the Wayland connection that owns the window.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, WEnum,
    protocol::{wl_registry, wl_surface},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_manager_v1::{self, WpColorManagerV1},
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Luminance {
    pub white: u32,
    max: u32,
    target: Option<u32>,
}

impl Luminance {
    pub(super) fn peak_nits(self) -> Option<u32> {
        self.target.filter(|&n| n > 0).or_else(|| (self.max > 0).then_some(self.max))
    }

    pub fn headroom(self) -> Option<f32> {
        let peak = self.peak_nits()?;
        (self.white > 0).then(|| peak as f32 / self.white as f32)
    }

    /// The output's peak in the units of a relative linear surface, where 1.0 is the output's
    /// white and the protocol's default reference white for that 1.0 is `unit_nits`. The
    /// output's own nits would claim content brighter than the surface ever carries.
    #[cfg_attr(not(feature = "vulkan-hdr"), allow(dead_code))]
    pub(super) fn relative_peak(self, unit_nits: f32) -> Option<f32> {
        self.headroom().map(|h| (h * unit_nits).max(unit_nits))
    }
}

/// The compositor’s preferred color description for this window, on its own display connection.
pub struct OutputQuery {
    state: State,
    queue: EventQueue<State>,
    surface: wl_surface::WlSurface,
    // Drop the guest backend before the owner of its wl_display.
    _owner: Arc<dyn HasDisplayHandle + Send + Sync>,
}

impl OutputQuery {
    #[allow(unsafe_code, reason = "Wayland requires a live wl_display to attach a guest queue")]
    pub fn new<W: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static>(owner: Arc<W>) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = owner.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the owner supplies a valid wl_display and remains alive until after the
        // proxies and guest queue drop. The guest backend never disconnects the display.
        let backend = unsafe { wayland_client::backend::Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let RawWindowHandle::Wayland(window) = owner.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: The owner retains this wl_surface and its wl_display for the lifetime of the guest proxy.
        let id = unsafe { wayland_client::backend::ObjectId::from_ptr(wl_surface::WlSurface::interface(), window.surface.as_ptr().cast()) }.ok()?;
        let surface = wl_surface::WlSurface::from_id(&conn, id).ok()?;
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        Some(Self { state: State::default(), queue, surface, _owner: owner })
    }

    /// The last complete preferred image description for this window.
    pub fn levels(&self) -> Option<Luminance> {
        self.state.levels
    }

    /// Mesa uses the absolute Windows-scRGB encoding for an extended-linear surface when advertised.
    pub fn windows_scrgb(&self) -> bool {
        self.state.windows_scrgb
    }

    /// Dispatch pending feedback for this window on its own display connection.
    pub fn read(&mut self) -> Option<Luminance> {
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.levels = None;
        } else {
            self.state.subscribe(&self.surface, &self.queue.handle());
        }
        self.state.levels
    }
}

#[derive(Default)]
struct State {
    manager: Option<(u32, WpColorManagerV1)>,
    manager_ready: bool,
    parametric: bool,
    windows_scrgb: bool,
    subscription: Option<WpColorManagementSurfaceFeedbackV1>,
    retry_after: Option<Instant>,
    description: Option<WpImageDescriptionV1>,
    info: Option<WpImageDescriptionInfoV1>,
    incoming: Luminance,
    levels: Option<Luminance>,
}

impl State {
    fn clear_subscription(&mut self) {
        self.retry_after = None;
        if let Some(desc) = self.description.take() {
            desc.destroy();
        }
        if let Some(output) = self.subscription.take() {
            output.destroy();
        }
        self.info = None;
        self.levels = None;
    }

    fn subscribe(&mut self, surface: &wl_surface::WlSurface, qh: &QueueHandle<Self>) {
        if self.manager_ready
            && self.subscription.is_none()
            && self.retry_after.is_none_or(|at| Instant::now() >= at)
            && let Some((_, manager)) = &self.manager
        {
            self.retry_after = None;
            let subscription = manager.get_surface_feedback(surface, qh, ());
            self.request_preferred(&subscription, qh);
            self.subscription = Some(subscription);
        }
    }

    fn request_preferred(&mut self, feedback: &WpColorManagementSurfaceFeedbackV1, qh: &QueueHandle<Self>) {
        // An ICC-only description has no luminance events. Ask for numeric levels when supported.
        let next = if self.parametric { feedback.get_preferred_parametric(qh, ()) } else { feedback.get_preferred(qh, ()) };
        if let Some(previous) = self.description.replace(next) {
            previous.destroy();
        }
        self.info = None;
        self.levels = None;
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.clear_subscription();
        if let Some((_, manager)) = self.manager.take() {
            manager.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, reg: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            wl_registry::Event::Global { name, interface, version } if interface == "wp_color_manager_v1" && s.manager.is_none() => {
                s.manager = Some((name, reg.bind(name, version.min(2), qh, ())));
            }
            wl_registry::Event::GlobalRemove { name } if s.manager.as_ref().is_some_and(|(id, _)| *id == name) => {
                s.clear_subscription();
                s.manager_ready = false;
                s.parametric = false;
                s.windows_scrgb = false;
                if let Some((_, manager)) = s.manager.take() {
                    manager.destroy();
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<WpColorManagerV1, ()> for State {
    fn event(s: &mut Self, manager: &WpColorManagerV1, ev: wp_color_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if s.manager.as_ref().is_some_and(|(_, current)| current == manager) {
            match ev {
                wp_color_manager_v1::Event::SupportedFeature { feature: WEnum::Value(wp_color_manager_v1::Feature::Parametric) } => {
                    s.parametric = true
                }
                wp_color_manager_v1::Event::SupportedFeature { feature: WEnum::Value(wp_color_manager_v1::Feature::WindowsScrgb) } => {
                    s.windows_scrgb = true
                }
                wp_color_manager_v1::Event::Done => s.manager_ready = true,
                _ => {}
            }
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ()> for State {
    fn event(
        s: &mut Self,
        output: &WpColorManagementSurfaceFeedbackV1,
        ev: wp_color_management_surface_feedback_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(
            ev,
            wp_color_management_surface_feedback_v1::Event::PreferredChanged { .. }
                | wp_color_management_surface_feedback_v1::Event::PreferredChanged2 { .. }
        ) && s.subscription.as_ref() == Some(output)
        {
            s.request_preferred(output, qh);
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(s: &mut Self, desc: &WpImageDescriptionV1, ev: wp_image_description_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if s.description.as_ref() != Some(desc) {
            return;
        }
        match ev {
            wp_image_description_v1::Event::Ready { .. } | wp_image_description_v1::Event::Ready2 { .. } => {
                s.info = Some(desc.get_information(qh, ()));
                s.incoming = Luminance::default();
            }
            wp_image_description_v1::Event::Failed { cause, .. } => {
                s.levels = None;
                if cause == wayland_client::WEnum::Value(wp_image_description_v1::Cause::OperatingSystem)
                    && let Some(output) = s.subscription.take()
                {
                    output.destroy();
                    // Match the renderer's one-second display probe interval. The event queue
                    // continues to dispatch on each draw, including a replacement manager.
                    s.retry_after = Some(Instant::now() + Duration::from_secs(1));
                }
            }
            _ => return,
        }
        desc.destroy();
        s.description = None;
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn event(s: &mut Self, info: &WpImageDescriptionInfoV1, ev: wp_image_description_info_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wp_image_description_info_v1::Event;
        if s.info.as_ref() != Some(info) {
            return;
        }
        match ev {
            Event::Luminances { max_lum, reference_lum, .. } => {
                s.incoming.max = max_lum;
                s.incoming.white = reference_lum;
            }
            Event::TargetLuminance { max_lum, .. } => s.incoming.target = Some(max_lum),
            Event::Done => {
                s.levels = s.incoming.headroom().map(|_| s.incoming);
                s.info = None;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Luminance;

    #[test]
    fn peak_luminance_uses_absolute_nits() {
        let levels = Luminance { white: 200, max: 800, target: Some(1000) };
        assert_eq!(levels.peak_nits(), Some(1000));
        assert_eq!(levels.headroom(), Some(5.0));
        for target in [None, Some(0)] {
            assert_eq!(Luminance { target, ..levels }.peak_nits(), Some(800));
        }
        assert_eq!(Luminance::default().peak_nits(), None);
    }

    /// KWin compressed the highlights when the metadata of a relative surface named the panel's
    /// own nits: on the surface's 80-nit scale that is far above the headroom.
    #[test]
    fn a_relative_peak_is_the_headroom_on_the_surface_scale() {
        let levels = Luminance { white: 203, max: 617, target: Some(617) };
        let peak = levels.relative_peak(80.0).unwrap();
        assert!((peak / 80.0 - levels.headroom().unwrap()).abs() < 1e-3);
        let dim = Luminance { white: 300, max: 200, target: None };
        assert_eq!(dim.relative_peak(80.0), Some(80.0), "never below the surface's white");
        assert_eq!(Luminance::default().relative_peak(80.0), None);
    }
}
