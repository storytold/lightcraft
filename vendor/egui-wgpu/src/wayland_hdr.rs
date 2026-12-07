//! Wayland output luminance and Vulkan swapchain metadata.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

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
use winit::platform::wayland::MonitorHandleExtWayland as _;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Luminance {
    pub white: u32,
    max: u32,
    target: Option<u32>,
}

impl Luminance {
    pub fn headroom(self) -> Option<f32> {
        let max = self.target.unwrap_or(self.max);
        (self.white > 0 && max > 0).then(|| max as f32 / self.white as f32)
    }
}

#[derive(Default)]
pub(super) struct OutputQuery {
    session: Option<Session>,
    pub levels: Option<Luminance>,
}

impl OutputQuery {
    pub fn read(&mut self, window: &Arc<winit::window::Window>) -> Option<Luminance> {
        if self.session.is_none() {
            self.session = Session::new(window);
        }
        let session = self.session.as_mut()?;
        let current = window.current_monitor().map(|m| m.native_id());
        if session.state.monitor != current {
            session.state.clear_subscription();
            session.state.monitor = current;
        }
        // winit reads the display socket. Dispatch only events that already arrived on our queue.
        if session.queue.dispatch_pending(&mut session.state).is_err() {
            self.levels = None;
        } else {
            session.state.subscribe(&session.queue.handle());
            self.levels = session.state.levels;
        }
        self.levels
    }
}

struct Session {
    state: State,
    queue: EventQueue<State>,
    // Drop the guest backend before releasing the owner of its wl_display.
    _window: Arc<winit::window::Window>,
}

impl Session {
    #[expect(
        unsafe_code,
        reason = "winit exposes the Wayland display through a raw display handle"
    )]
    fn new(window: &Arc<winit::window::Window>) -> Option<Self> {
        use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
        let RawDisplayHandle::Wayland(handle) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: this is winit's live wl_display. Session retains the window until all guest
        // proxies and the queue are dropped. The guest backend never takes ownership of the display.
        let backend = unsafe {
            wayland_client::backend::Backend::from_foreign_display(handle.display.as_ptr().cast())
        };
        let conn = Connection::from_backend(backend);
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        Some(Self {
            state: State::default(),
            queue,
            _window: Arc::clone(window),
        })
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
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_output" => {
                    s.outputs
                        .insert(name, reg.bind(name, version.min(4), qh, ()));
                }
                "wp_color_manager_v1" if s.manager.is_none() => {
                    s.manager = Some((name, reg.bind(name, version.min(2), qh, ())))
                }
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
        if matches!(
            ev,
            wp_color_management_output_v1::Event::ImageDescriptionChanged
        ) && s.subscription.as_ref() == Some(output)
        {
            if let Some(desc) = s.description.replace(output.get_image_description(qh, ())) {
                desc.destroy();
            }
            s.info = None;
            s.levels = None;
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(
        s: &mut Self,
        desc: &WpImageDescriptionV1,
        ev: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if s.description.as_ref() != Some(desc) {
            return;
        }
        match ev {
            wp_image_description_v1::Event::Ready { .. }
            | wp_image_description_v1::Event::Ready2 { .. } => {
                s.info = Some(desc.get_information(qh, ()));
                s.incoming = Luminance::default();
            }
            wp_image_description_v1::Event::Failed { .. } => s.levels = None,
            _ => return,
        }
        desc.destroy();
        s.description = None;
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn event(
        s: &mut Self,
        info: &WpImageDescriptionInfoV1,
        ev: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_image_description_info_v1::Event;
        if s.info.as_ref() != Some(info) {
            return;
        }
        match ev {
            Event::Luminances {
                max_lum,
                reference_lum,
                ..
            } => {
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

/// Vulkan requires the device extension at device creation, before the first swapchain exists.
#[expect(
    unsafe_code,
    reason = "wgpu has no safe API for enabling a Vulkan device extension"
)]
pub(super) fn open_device(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    // SAFETY: The HAL adapter comes from this adapter. Only the advertised extension is
    // added, and the imported device uses the same features, limits and memory hints.
    unsafe {
        let hal = adapter.as_hal::<wgpu_hal::vulkan::Api>()?;
        if !hal
            .physical_device_capabilities()
            .supports_extension(ash::ext::hdr_metadata::NAME)
        {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    args.extensions.push(ash::ext::hdr_metadata::NAME)
                })),
            )
            .ok()?;
        drop(hal);
        adapter.create_device_from_hal(open, desc).ok()
    }
}

#[expect(unsafe_code, reason = "wgpu has no safe API for VK_EXT_hdr_metadata")]
pub(super) fn set_metadata(
    device: &wgpu::Device,
    surface: &wgpu::Surface<'_>,
    levels: Option<Luminance>,
    space: wgpu::SurfaceColorSpace,
) {
    // An output without brightness data must replace the previous swapchain metadata.
    let headroom = levels.and_then(Luminance::headroom).unwrap_or(1.0);
    let white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
        levels.map_or(crate::winit::hdr::PQ_REFERENCE_WHITE, |l| l.white as f32)
    } else {
        80.0
    };
    let peak = (headroom * white).clamp(1.0, 10_000.0);
    // SAFETY: The painter owns this configured surface and its device on this thread.
    // Keep both HAL guards alive across the extension call. Reconfiguration is serialized
    // with painting, and the swapchain belongs to this device.
    unsafe {
        let Some(dev) = device.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        if !dev
            .enabled_device_extensions()
            .contains(&ash::ext::hdr_metadata::NAME)
        {
            return;
        }
        let Some(surf) = surface.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        let Some(swap) = surf.raw_native_swapchain() else {
            return;
        };
        let ext = ash::ext::hdr_metadata::Device::new(
            dev.shared_instance().raw_instance(),
            dev.raw_device(),
        );
        let xy = |x, y| ash::vk::XYColorEXT { x, y };
        let metadata = ash::vk::HdrMetadataEXT::default()
            .display_primary_red(xy(0.64, 0.33))
            .display_primary_green(xy(0.30, 0.60))
            .display_primary_blue(xy(0.15, 0.06))
            .white_point(xy(0.3127, 0.3290))
            .min_luminance(0.0)
            .max_luminance(peak)
            .max_content_light_level(peak)
            .max_frame_average_light_level(peak);
        ext.set_hdr_metadata(&[swap], &[metadata]);
    }
}
