//! Real files: probing (dimensions + metadata for import) and loading (decode → linear Rec.2020,
//! oriented, downscaled to the requested level). Standard formats go through `lightcraft-codecs`,
//! camera raws through `lightcraft-raw` (demosaic + DNG colour model).

use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Meta};
use lightcraft_color::cct::xy_to_temp_tint;
use lightcraft_geom::Orientation;
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;
use lightcraft_raster::resample::{Filter, fit};

use lightcraft_raw::dcp::DcpProfile;

use crate::media::{DenoiseSpec, FileLoader, FileProbe, PairLoader, PreviewLoader, ProbeInfo, ReducedLoader};

/// Top-level movie boxes may include many fragments; retained metadata still has its own size cap.
pub const MAX_VIDEO_TOP_LEVEL_BOXES: usize = 1_000_000;

/// Check a whole buffer against the platform's capacity and known physical RAM, never the cache
/// budget. Destination-backed video exports do not buffer the original.
pub fn check_buffered_original_size(size: u64) -> Result<(), String> {
    check_original_buffer_capacity(size, crate::memory::total_ram())
}

fn check_original_buffer_capacity(size: u64, ram: Option<u64>) -> Result<(), String> {
    if usize::try_from(size).map_or(true, |n| n > isize::MAX as usize) {
        return Err("original exceeds this platform's buffer capacity".into());
    }
    if let Some(ram) = ram
        && size > ram
    {
        return Err(format!(
            "this original buffer needs {} MiB, exceeding this computer's {} MiB of physical RAM; use destination-backed Original export",
            size.div_ceil(1 << 20),
            ram / (1 << 20)
        ));
    }
    Ok(())
}

mod colour;
mod frame;
mod fs;
mod load;
mod preview;
mod probe;

pub use colour::bin_factor;
pub(crate) use colour::clipped_white;
pub use frame::fs_frame_probe;
pub(crate) use fs::modified_stamp;
#[cfg(test)]
use fs::quick_image_srgb;
pub(crate) use fs::read_video_metadata_file;
#[cfg(test)]
pub(crate) use fs::read_video_metadata_from;
pub(crate) use fs::read_video_metadata_from_with_fragments;
#[cfg(test)]
use fs::{PARTIAL_MIN, probe_file, probe_partial};
pub use fs::{
    fs_header_probe, fs_hooks, fs_look_loader, fs_pair_loader, fs_reduced_loader, is_video_metadata_box, is_video_trailer,
    looks_like_video_container, video_box_header_len, video_box_info,
};
pub(crate) use load::{DngWhite, WbScaleOf, dng_tone_curve};
pub use load::{load_bytes, load_bytes_decoded, load_bytes_with, load_vec, load_vec_for_look, load_vec_pair, load_vec_reduced};
#[cfg(test)]
use preview::PLAN_PREFIX;
pub(crate) use preview::decode_raw_preview;
pub use preview::{PreviewRead, embedded_preview_srgb, fs_preview_loader, load_embedded_preview, preview_window};
pub(crate) use probe::embedded_packet;
pub use probe::{
    PreviewOnlyCause, RAW_SAMPLE_GUIDANCE, RAW_SAMPLE_URL, embedded_lens, preview_only_cause, preview_only_damage, preview_only_damaged, probe_bytes,
    raw_sample_offered, raw_sample_original_found, raw_sample_wanted,
};
#[cfg(test)]
use probe::{meta_of, preview_reason};

/// Sensor clip level (normalised) for highlight reconstruction.
const HIGHLIGHT_CLIP: f32 = 0.99;

/// How a raw's camera RGB becomes the linear Rec.2020 the pipeline takes.
pub(crate) struct CameraColourModel<'a> {
    /// White-balance multipliers (as shot).
    pub wb: [f32; 3],
    /// White-balanced camera RGB → linear Rec.2020: the camera matrix, or a look fitted to the camera's JPEG on top.
    pub matrix: lightcraft_color::Mat3,
    /// Baseline exposure, as a gain.
    pub gain: f32,
    /// A DNG profile's hue/saturation map and look table.
    pub tables: Option<&'a lightcraft_raw::profile::ProfileTables>,
    /// A fitted camera look's hue/saturation table.
    pub hue_sat: Option<&'a crate::camera_preview::HueSat<'a>>,
}

impl CameraColourModel<'_> {
    /// Rebuild sensor-clipped channels; fully clipped highlights become [`clipped_white`] of the matrix, so they
    /// come out of [`Self::apply`] neutral.
    pub fn rebuild_highlights(&self, img: &mut Rgb32f) {
        lightcraft_raw::highlight::reconstruct_with(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix));
    }

    /// [`Self::rebuild_highlights`] for an image whose clipped channels `mask` tells: binned
    /// ([`lightcraft_raw::RawImage::develop_binned_masked`]) or demosaiced at full size
    /// ([`lightcraft_raw::RawImage::develop_balanced_masked`]).
    pub fn rebuild_highlights_masked(&self, img: &mut Rgb32f, mask: &[u8]) {
        lightcraft_raw::highlight::reconstruct_masked(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), mask);
    }

    /// White balance, matrix, tables and baseline exposure, in place.
    pub fn apply(&self, img: &mut Rgb32f) {
        let (wb, m, gain) = (self.wb, self.matrix.to_f32(), self.gain);
        if let (None, Some(hue_sat)) = (self.tables, self.hue_sat) {
            // a fitted camera look: `pixel`, `LANES` pixels at a time so the table step vectorises (same bits)
            const LANES: usize = 16;
            lightcraft_raster::par_rows(&mut img.data, img.width, |_, row| {
                for chunk in row.chunks_mut(LANES) {
                    let mut rgb = [[0.0f32; LANES]; 3];
                    for (l, p) in chunk.iter().enumerate() {
                        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
                        for (i, rgb) in rgb.iter_mut().enumerate() {
                            rgb[l] = (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]) * gain;
                        }
                    }
                    let out = hue_sat.apply_lanes(rgb);
                    for (l, p) in chunk.iter_mut().enumerate() {
                        *p = finite([out[0][l], out[1][l], out[2][l]]);
                    }
                }
            });
            return;
        }
        img.map_in_place(|p| self.pixel(&m, p));
    }

    /// [`Self::apply`] to one pixel; `m` is the matrix as `f32`.
    fn pixel(&self, m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
        let (wb, gain) = (self.wb, self.gain);
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        let rgb = [
            m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
            m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
            m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
        ];
        let rgb = match self.tables {
            Some(tables) => tables.apply(rgb, gain),
            None => rgb.map(|v| v * gain),
        };
        finite(self.hue_sat.map_or(rgb, |h| h.apply(rgb)))
    }
}

/// `rgb` (linear Rec.2020) as decoding leaves it for the stages after: negative channels kept, non-finite ones zero.
/// Near black, negative channels are sensor noise through the colour matrix, and keeping them keeps the noise zero-mean
/// until noise reduction and the output's gamut mapping (which moves a colour toward its luminance until it is in
/// range) deal with it. Clamping each channel at zero here kept only the positive half of every channel's noise:
/// through a saturating camera matrix (red row 3.5, −2.4, −0.1 on a NIKON D780 profile) red and blue have the widest
/// noise, so pushed shadows and dark frames came out magenta (a black frame pushed 4 EV rendered at sRGB (64, 28, 65)
/// in its darkest 40%, (2, 4, 4) without the clamp). Moving each such colour toward its luminance instead still left
/// it pink, at (34, 14, 22): any per-pixel rule that treats pixels by the sign of their noise biases the mean.
fn finite(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Remove Hot Pixels leaves a raw alone when more than this share of its photosites would be replaced (Settings ▸
/// Performance ▸ Hot pixel limit, `app.hotPixelLimit`), as `f64` bits. Process-wide, like the GPU switch.
static HOT_PIXEL_LIMIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(lightcraft_raw::HOT_PIXEL_MAX_SHARE.to_bits());

/// The share of a raw's photosites Remove Hot Pixels may replace (0..1).
pub fn hot_pixel_limit() -> f64 {
    f64::from_bits(HOT_PIXEL_LIMIT.load(std::sync::atomic::Ordering::Relaxed))
}

/// Set [`hot_pixel_limit`]; false (nothing changed) unless `share` is a new value in 0..=1. Sources decoded before
/// keep the old limit: the caller forgets them ([`crate::media::MediaCache::clear_sources`]).
pub fn set_hot_pixel_limit(share: f64) -> bool {
    if !(0.0..=1.0).contains(&share) {
        return false;
    }
    HOT_PIXEL_LIMIT.swap(share.to_bits(), std::sync::atomic::Ordering::Relaxed) != share.to_bits()
}

/// What [`hot_pixel_limit`] adds to the render cache keys of `settings`: nothing at the default limit or when they
/// don't remove hot pixels, so those renders stay valid whatever the limit.
pub fn hot_pixel_key(settings: &lightcraft_develop::DevelopSettings) -> u64 {
    let limit = hot_pixel_limit();
    if !settings.removes_hot_pixels() || limit.to_bits() == lightcraft_raw::HOT_PIXEL_MAX_SHARE.to_bits() {
        return 0;
    }
    limit.to_bits().wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

#[cfg(test)]
pub(crate) mod tests;
