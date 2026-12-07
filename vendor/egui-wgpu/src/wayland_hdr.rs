//! Wayland output luminance and Vulkan swapchain metadata.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

pub(super) use lightcraft_wincolor::wayland::{Luminance, OutputQuery};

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
