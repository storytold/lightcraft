//! Output luminance from the Wayland connection that owns the window.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::{collections::HashMap, sync::Arc};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, delegate_noop,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_manager_v1::WpColorManagerV1,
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
}

/// A subscription on the display connection that owns a native window.
pub struct OutputQuery {
    state: State,
    queue: EventQueue<State>,
    // Drop the guest backend before the owner of its wl_display.
    _owner: Arc<dyn HasDisplayHandle + Send + Sync>,
}

impl OutputQuery {
    #[allow(unsafe_code, reason = "Wayland requires a live wl_display to attach a guest queue")]
    pub fn new(owner: Arc<dyn HasDisplayHandle + Send + Sync>) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = owner.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the owner supplies a valid wl_display and remains alive until after the
        // proxies and guest queue drop. The guest backend never disconnects the display.
        let backend = unsafe { wayland_client::backend::Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        Some(Self { state: State::default(), queue, _owner: owner })
    }

    /// The last complete description of the current output.
    pub fn levels(&self) -> Option<Luminance> {
        self.state.levels
    }

    /// Read luminance for a wl_output registry name. The window's event loop reads the display socket.
    pub fn read(&mut self, current: Option<u32>) -> Option<Luminance> {
        if self.state.monitor != current {
            self.state.clear_subscription();
            self.state.monitor = current;
        }
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.levels = None;
        } else {
            self.state.subscribe(&self.queue.handle());
        }
        self.state.levels
    }
}

#[derive(Default)]
struct State {
    outputs: HashMap<u32, wl_output::WlOutput>,
    manager: Option<(u32, WpColorManagerV1)>,
    monitor: Option<u32>,
    subscription: Option<WpColorManagementOutputV1>,
    description: Option<WpImageDescriptionV1>,
    info: Option<WpImageDescriptionInfoV1>,
    incoming: Luminance,
    levels: Option<Luminance>,
}

impl State {
    fn clear_subscription(&mut self) {
        if let Some(desc) = self.description.take() {
            desc.destroy();
        }
        if let Some(output) = self.subscription.take() {
            output.destroy();
        }
        self.info = None;
        self.levels = None;
    }

    fn subscribe(&mut self, qh: &QueueHandle<Self>) {
        if self.subscription.is_none()
            && let Some((_, manager)) = &self.manager
            && let Some(output) = self.monitor.and_then(|id| self.outputs.get(&id))
        {
            let subscription = manager.get_output(output, qh, ());
            self.description = Some(subscription.get_image_description(qh, ()));
            self.subscription = Some(subscription);
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.clear_subscription();
        for output in self.outputs.values() {
            if output.version() >= 3 {
                output.release();
            }
        }
        if let Some((_, manager)) = self.manager.take() {
            manager.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, reg: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            wl_registry::Event::Global { name, interface, version } => match interface.as_str() {
                "wl_output" => {
                    s.outputs.insert(name, reg.bind(name, version.min(4), qh, ()));
                }
                "wp_color_manager_v1" if s.manager.is_none() => s.manager = Some((name, reg.bind(name, version.min(2), qh, ()))),
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if s.monitor == Some(name) {
                    s.clear_subscription();
                }
                if let Some(output) = s.outputs.remove(&name)
                    && output.version() >= 3
                {
                    output.release();
                }
                if s.manager.as_ref().is_some_and(|(id, _)| *id == name) {
                    s.clear_subscription();
                    if let Some((_, manager)) = s.manager.take() {
                        manager.destroy();
                    }
                }
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore WpColorManagerV1);

impl Dispatch<WpColorManagementOutputV1, ()> for State {
    fn event(
        s: &mut Self,
        output: &WpColorManagementOutputV1,
        ev: wp_color_management_output_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(ev, wp_color_management_output_v1::Event::ImageDescriptionChanged) && s.subscription.as_ref() == Some(output) {
            if let Some(desc) = s.description.replace(output.get_image_description(qh, ())) {
                desc.destroy();
            }
            s.info = None;
            s.levels = None;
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
}
