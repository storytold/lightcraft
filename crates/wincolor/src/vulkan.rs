//! Vulkan device creation and HDR metadata for a configured Wayland surface.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use super::wayland::Luminance;

const SCRGB_UNIT_NITS: f32 = 80.0;

/// Vulkan requires the device extension at device creation, before the first swapchain exists.
#[allow(unsafe_code, reason = "wgpu has no safe API for enabling a Vulkan device extension")]
pub fn open_device(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)> {
    let features = desc.required_features;
    if !adapter.features().contains(features)
        || !desc.required_limits.check_limits(&adapter.limits())
        || (features.intersects(wgpu::Features::all_experimental_mask()) && !desc.experimental_features.is_enabled())
    {
        return None;
    }
    // SAFETY: The HAL adapter comes from this adapter. Only the advertised extension is
    // added, and the imported device uses the same features, limits and memory hints.
    unsafe {
        let hal = adapter.as_hal::<wgpu_hal::vulkan::Api>()?;
        if !hal.physical_device_capabilities().supports_extension(ash::ext::hdr_metadata::NAME) {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    if !args.extensions.contains(&ash::ext::hdr_metadata::NAME) {
                        args.extensions.push(ash::ext::hdr_metadata::NAME);
                    }
                })),
            )
            .inspect_err(|err| log::warn!("Cannot open Vulkan device with VK_EXT_hdr_metadata ({err}). Retrying without HDR peak metadata."))
            .ok()?;
        drop(hal);
        adapter
            .create_device_from_hal(open, desc)
            .inspect_err(|err| log::warn!("Cannot import Vulkan device with VK_EXT_hdr_metadata ({err}). Retrying without HDR peak metadata."))
            .ok()
    }
}

/// Configure the surface and apply the HDR metadata to that same swapchain.
/// An exclusive borrow prevents reconfiguration between the two operations.
/// `windows_scrgb` is the encoding selected for extended linear sRGB by the presenter.
pub async fn configure(
    surface: &mut wgpu::Surface<'_>,
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
    levels: Option<Luminance>,
    pq_reference_white: u16,
    windows_scrgb: bool,
) -> Result<(), wgpu::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    surface.configure(device, config);
    let (internal, memory, validation) = (internal.pop(), memory.pop(), validation.pop());
    if let Some(error) = validation.await.or(memory.await).or(internal.await) {
        return Err(error);
    }
    if let Some(peak) = metadata_peak(config.color_space, levels, pq_reference_white, windows_scrgb) {
        set_metadata(device, surface, peak);
    }
    Ok(())
}

pub(super) fn metadata_peak(space: wgpu::SurfaceColorSpace, levels: Option<Luminance>, pq_reference_white: u16, windows_scrgb: bool) -> Option<f32> {
    use wgpu::SurfaceColorSpace::{Bt2100Pq, ExtendedSrgbLinear};
    let absolute_peak = || levels.and_then(Luminance::peak_nits).map(|nits| nits as f32);
    let peak = match space {
        Bt2100Pq => absolute_peak().unwrap_or(f32::from(pq_reference_white)),
        ExtendedSrgbLinear if windows_scrgb => absolute_peak().unwrap_or(SCRGB_UNIT_NITS),
        // A parametric ext_linear description with default luminances anchors white at 80 nits.
        // Express the output headroom on that scale. See Wayland color-management-v1, set_luminances.
        ExtendedSrgbLinear => levels.and_then(Luminance::headroom).unwrap_or(1.0).max(1.0) * SCRGB_UNIT_NITS,
        _ => return None,
    };
    Some(peak.clamp(1.0, 10_000.0))
}

#[allow(unsafe_code, reason = "wgpu has no safe API for VK_EXT_hdr_metadata")]
fn set_metadata(device: &wgpu::Device, surface: &mut wgpu::Surface<'_>, peak: f32) {
    // SAFETY: configure created this swapchain on this device and still holds the exclusive
    // surface borrow. Both HAL guards stay alive for the extension call.
    unsafe {
        let Some(dev) = device.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        if !dev.enabled_device_extensions().contains(&ash::ext::hdr_metadata::NAME) {
            return;
        }
        let Some(surf) = surface.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        let Some(swap) = surf.raw_native_swapchain() else {
            return;
        };
        let ext = ash::ext::hdr_metadata::Device::new(dev.shared_instance().raw_instance(), dev.raw_device());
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
