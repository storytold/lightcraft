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

mod colour;
mod fs;
mod load;
mod preview;
mod probe;

pub use colour::bin_factor;
pub(crate) use colour::clipped_white;
#[cfg(test)]
use fs::quick_image_srgb;
pub use fs::{fs_hooks, fs_pair_loader, fs_reduced_loader};
pub(crate) use load::{DngWhite, WbScaleOf, dng_tone_curve};
pub use load::{load_bytes, load_bytes_decoded, load_bytes_with, load_vec, load_vec_pair, load_vec_reduced};
#[cfg(test)]
use preview::PLAN_PREFIX;
pub(crate) use preview::decode_raw_preview;
pub use preview::{PreviewRead, embedded_preview_srgb, fs_preview_loader, load_embedded_preview, preview_window};
pub use probe::{embedded_lens, probe_bytes};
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
    pub bands: Option<&'a crate::camera_preview::ChromaBands>,
}

impl CameraColourModel<'_> {
    /// Rebuild sensor-clipped channels; fully clipped highlights become [`clipped_white`] of the matrix, so they
    /// come out of [`Self::apply_reconstructed`] neutral. Returns clipping bits to keep them out of chroma offsets.
    pub fn rebuild_highlights(&self, img: &mut Rgb32f) -> Vec<u64> {
        let clipped = self.offset_clip_mask(img, None);
        lightcraft_raw::highlight::reconstruct_with(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix));
        clipped
    }

    /// [`Self::rebuild_highlights`] for an image whose clipped channels `mask` tells: binned
    /// ([`lightcraft_raw::RawImage::develop_binned_masked`]) or demosaiced at full size
    /// ([`lightcraft_raw::RawImage::develop_balanced_masked`]).
    pub fn rebuild_highlights_masked(&self, img: &mut Rgb32f, mask: &[u8]) -> Vec<u64> {
        let clipped = self.offset_clip_mask(img, Some(mask));
        lightcraft_raw::highlight::reconstruct_masked(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), mask);
        clipped
    }

    /// Keep the reconstruction's clipping evidence before it changes the sensor values. Only offset looks need
    /// this temporary bit per pixel; binned masks and wrong-length masks follow reconstruction's own rules.
    fn offset_clip_mask(&self, img: &Rgb32f, mask: Option<&[u8]>) -> Vec<u64> {
        if self.bands.and_then(|b| b.offsets.as_ref()).is_none() {
            return Vec::new();
        }
        let mask = mask.filter(|m| m.len() == img.data.len());
        img.data
            .chunks(64)
            .enumerate()
            .map(|(chunk, pixels)| {
                pixels.iter().enumerate().fold(0, |bits, (i, p)| {
                    let clipped = p.iter().any(|v| *v >= HIGHLIGHT_CLIP) || mask.and_then(|m| m.get(chunk * 64 + i)).is_some_and(|m| m & 7 != 0);
                    bits | (u64::from(clipped) << i)
                })
            })
            .collect()
    }

    /// Apply the colour model after reconstruction, without adding a fitted cast to rebuilt highlights.
    /// Ordinary neutral tones still receive offsets, and rebuilt pixels retain the matrix and hue terms.
    pub fn apply_reconstructed(&self, img: &mut Rgb32f, clipped: &[u64]) {
        let Some(bands) = self.bands.filter(|_| !clipped.is_empty()) else { return self.apply(img) };
        let bands = crate::camera_preview::ChromaBands { offsets: None, ..bands.clone() };
        let without_offsets = CameraColourModel { bands: Some(&bands), ..*self };
        let m = self.matrix.to_f32();
        lightcraft_raster::par_rows(&mut img.data, img.width, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let i = y * img.width + x;
                let rebuilt = clipped.get(i / 64).is_some_and(|bits| bits & (1 << (i % 64)) != 0);
                *p = if rebuilt { without_offsets.pixel(&m, *p) } else { self.pixel(&m, *p) };
            }
        });
    }

    /// White balance, matrix, tables and baseline exposure, in place.
    pub fn apply(&self, img: &mut Rgb32f) {
        let (wb, m, gain) = (self.wb, self.matrix.to_f32(), self.gain);
        if let (None, Some(hue_sat), None) = (self.tables, self.hue_sat, self.bands) {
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
        let rgb = self.hue_sat.map_or(rgb, |h| h.apply(rgb));
        finite(self.bands.map_or(rgb, |b| b.apply(rgb)))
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
