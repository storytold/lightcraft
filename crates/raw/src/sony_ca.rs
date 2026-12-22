//! Sony lateral chromatic aberration from the file's own table, corrected in native camera coordinates.
//!
//! One general rule for every lens and body: the CA table holds red and blue relative radial shifts (2^21 = the
//! radius) at evenly spaced radii from the optical centre to the reference corner, and the samples are resampled by
//! them before demosaicing (Bayer) or before the colour transform (lossless M/S camera RGB). It is applied whatever
//! the camera's menu said, since Sony never shifts the stored samples. The app invokes `SonyCa::develop`; ordinary
//! `RawImage::develop` is unchanged, and the map is never applied to working-space RGB, already corrected data or a
//! denoised RGB product. A file this rule cannot read is left to the lens database (`from_info` is `None`).

use crate::lens_metadata::{SonyLensCorrections, SonyLensStatus, SonySettingMeaning};
use crate::{Cfa, Normalized, RawError, RawInfo, Rect, Result};
use rayon::prelude::*;

mod develop;
mod linear;

/// Largest table word: a 0.2 % radial shift, well beyond any lens's lateral colour.
const WORD_LIMIT: i16 = 4096;

/// A file's lateral-CA map. Green is the reference; no common image zoom is applied.
#[derive(Clone, Debug)]
pub struct SonyCa {
    width: usize,
    height: usize,
    cfa: Option<Cfa>,
    crop: Rect,
    /// The camera's optical reference rectangle where it differs from the output crop (an offset origin).
    optical_reference: Option<Rect>,
    knots: usize,
    curves: [[i16; 16]; 2],
}

impl SonyCa {
    /// The file's CA map, or `None` when it cannot be read generally ([`Self::refusal`] says why); the lens database
    /// then stands in.
    pub fn from_info(info: &RawInfo) -> Option<Self> {
        if Self::refusal(info).is_some() {
            return None;
        }
        let sony = info.lens_metadata.sony.as_ref()?;
        let ca = &sony.chromatic_aberration;
        let g = &sony.geometry;
        Some(Self {
            width: info.width,
            height: info.height,
            cfa: source_cfa(info, sony)?,
            crop: info.crop,
            optical_reference: Some(optical_reference(g)).filter(|&r| r != info.crop),
            knots: usize::from(ca.samples_per_channel?),
            curves: ca.table.value?,
        })
    }

    /// Why the file's CA table cannot be applied, or `None` when it can. A Sony raw is corrected by its own table
    /// whatever lens and body made it; these are the records and frames the general rule cannot read.
    pub fn refusal(info: &RawInfo) -> Option<&'static str> {
        let Some(sony) = info.lens_metadata.sony.as_ref() else { return Some("no Sony lens records") };
        let ca = &sony.chromatic_aberration;
        let (Some(count), Some(table)) = (ca.samples_per_channel.map(usize::from), ca.table.value) else { return Some("no CA table") };
        if !matches!(count, 11 | 16) {
            return Some("unexpected CA knot count");
        }
        if !ca.setting.value.is_some_and(|s| s.meaning != SonySettingMeaning::Unavailable) {
            return Some("the camera recorded no CA parameters");
        }
        if table.iter().flatten().all(|&v| v == 0) {
            return Some("empty CA table");
        }
        if !craft_raw::sony::accepted_copy(&ca.table) || !craft_raw::sony::accepted_copy(&ca.setting) {
            return Some("the CA table's copies disagree");
        }
        // storage padding beyond the recorded knot count must be empty
        let padded = |c: &[i16; 16]| c[count..].iter().any(|&v| v != 0);
        if table.iter().any(padded) || table.iter().flatten().any(|v| !(-WORD_LIMIT..=WORD_LIMIT).contains(v)) {
            return Some("CA table out of range");
        }
        frame_refusal(info, sony)
    }

    /// Source position for a destination sample, relative to the normalized stored frame. A positive table
    /// samples outward. The active knots span center to crop corner, including both endpoints.
    fn source(&self, x: usize, y: usize, channel: usize) -> (f64, f64) {
        self.source_at(x as f64, y as f64, channel)
    }

    /// Fractional sensor coordinates for composing a gain after binned/native CA development.
    /// Channel 0 is red, 1 is blue; green is the unchanged reference plane.
    pub(crate) fn source_at(&self, x: f64, y: f64, channel: usize) -> (f64, f64) {
        self.source_with_curve(x, y, &self.curves[channel])
    }

    fn source_with_curve(&self, x: f64, y: f64, curve: &[i16; 16]) -> (f64, f64) {
        let reference = self.optical_reference.unwrap_or(self.crop);
        let cx = reference.x as f64 + (reference.width - 1) as f64 * 0.5;
        let cy = reference.y as f64 + (reference.height - 1) as f64 * 0.5;
        let radius = ((reference.width - 1) as f64).hypot((reference.height - 1) as f64) * 0.5;
        let (dx, dy) = (x - cx, y - cy);
        let t = (dx.hypot(dy) / radius).min(1.0) * (self.knots - 1) as f64;
        let i = (t as usize).min(self.knots - 2);
        let v = f64::from(curve[i]) + (f64::from(curve[i + 1]) - f64::from(curve[i])) * (t - i as f64);
        let scale = v / 2_097_152.0;
        (x + dx * scale, y + dy * scale)
    }

    /// Correct an unmodified `RawImage::normalized()` buffer once, before the color transform.
    /// Bayer sampling stays on each R/B site's own two-pixel lattice before demosaicing. Lossless
    /// M/S samples its decoded camera-linear R/B channels on the pixel grid. Green stays bit-identical;
    /// edges extend the nearest same-channel sample. Original files and decoded integers are untouched.
    /// Use [`Self::apply_masked`] to retain clipping information, including before Bayer denoising.
    /// This operation alone does not establish DNG-round-trip or complete renderer parity.
    pub fn apply(&self, mosaic: &mut Normalized) -> Result<()> {
        self.validate_samples(mosaic)?;
        self.warp(mosaic, None, f32::INFINITY);
        Ok(())
    }

    /// Correct normalized samples and return one 0/1 clipping byte per input sample, in the same
    /// storage order: one per Bayer photosite, or three interleaved per M/S pixel. This is **not**
    /// an RGB channel-bit mask. A sample is marked if any same-channel source with positive
    /// interpolation weight reaches `clip`, even when interpolation lowers the output value.
    /// Use [`Self::develop`] to propagate/pack this through demosaicing, crop and binning before
    /// highlight recovery. M/S preserves only clipping visible after the camera's own resampling.
    /// Green and neutral channels retain their clipping state. `clip` must be finite and positive;
    /// errors leave the input unchanged. Apply only once within the measured scope.
    pub fn apply_masked(&self, mosaic: &mut Normalized, clip: f32) -> Result<Vec<u8>> {
        self.validate_samples(mosaic)?;
        if !clip.is_finite() || clip <= 0.0 {
            return Err(RawError::Corrupt("Sony CA clipping threshold must be finite and positive".into()));
        }
        let mut mask: Vec<u8> = mosaic.data.iter().map(|&v| u8::from(v >= clip)).collect();
        self.warp(mosaic, Some(&mut mask), clip);
        Ok(mask)
    }

    fn validate_samples(&self, mosaic: &Normalized) -> Result<()> {
        if mosaic.width != self.width
            || mosaic.height != self.height
            || mosaic.cpp != if self.cfa.is_some() { 1 } else { 3 }
            || mosaic.cfa != self.cfa
            || self.width.checked_mul(self.height).and_then(|n| n.checked_mul(mosaic.cpp)) != Some(mosaic.data.len())
        {
            return Err(RawError::Corrupt("Sony CA samples do not match their source geometry".into()));
        }
        Ok(())
    }

    fn warp(&self, mosaic: &mut Normalized, mask: Option<&mut [u8]>, clip: f32) {
        if self.curves.iter().flatten().all(|&v| v == 0) {
            return;
        }
        let Some(cfa) = &self.cfa else {
            self.warp_linear(mosaic, mask, clip);
            return;
        };
        let mut out = mosaic.data.clone();
        let [red, blue] = self.curves.each_ref().map(|c| c[..self.knots].iter().any(|&v| v != 0).then_some(c));
        let curves = [red, None, blue, None];
        let row = |y, row: &mut [f32], mut mask: Option<&mut [u8]>| {
            for (x, pixel) in row.iter_mut().enumerate() {
                let Some(Some(curve)) = curves.get(usize::from(cfa.color_at(x, y))) else {
                    continue;
                };
                let (sx, sy) = self.source_with_curve(x as f64, y as f64, curve);
                let (value, clipped) = sample_phase(mosaic, x % 2, y % 2, sx, sy, clip);
                *pixel = value;
                if let Some(mask) = &mut mask {
                    mask[x] = u8::from(clipped);
                }
            }
        };
        if let Some(mask) = mask {
            out.par_chunks_mut(self.width).zip(mask.par_chunks_mut(self.width)).enumerate().for_each(|(y, (pixels, mask))| {
                row(y, pixels, Some(mask));
            });
        } else {
            out.par_chunks_mut(self.width).enumerate().for_each(|(y, pixels)| row(y, pixels, None));
        }
        mosaic.data = out;
    }
}

/// Why the frame cannot carry the map: not one of Sony's storage codings, an in-camera crop mode (about two thirds of
/// the sensor) or an output crop outside the camera's optical reference rectangle (which the table's radius
/// addresses), samples other than Bayer, lossless M/S or pixel-shift camera RGB, or a recorded distortion the file does not
/// resolve as one warp shared by every colour (never one that already moves red and blue) from agreeing records. A
/// file that records no distortion at all passes: the lens database then supplies it, following its green plane.
fn frame_refusal(info: &RawInfo, sony: &SonyLensCorrections) -> Option<&'static str> {
    let g = &sony.geometry;
    let d = &sony.distortion;
    if !matches!(g.compression, 1 | 7 | 32766 | 32767) {
        return Some("unknown storage coding");
    }
    let r = optical_reference(g);
    // inside the reference, allowing the few pixels of an offset origin
    let margin = r.width / 100;
    let inside =
        |c: Rect| c.x + margin >= r.x && c.y + margin >= r.y && c.x + c.width <= r.x + r.width + margin && c.y + c.height <= r.y + r.height + margin;
    if r.width.saturating_mul(20) < g.storage_width.saturating_mul(17) || r.height.saturating_mul(20) < g.storage_height.saturating_mul(17) {
        return Some("in-camera crop or aspect mode without a full-sensor reference");
    }
    if !inside(g.image_crop) {
        return Some("the crop leaves the optical reference");
    }
    // Bayer, lossless M/S camera RGB, or a merged pixel-shift composite (full RGB at every photosite)
    let pixels = match (g.linear_ycbcr, info.cpp, info.cfa.as_ref()) {
        (true, 3, None) => g.compression == 7,
        (false, 3, None) => g.compression == 1,
        (false, 1, Some(cfa)) => cfa.is_bayer(),
        _ => false,
    };
    if !pixels || source_cfa(info, sony).is_none() {
        return Some("samples other than Bayer, lossless M/S or pixel shift");
    }
    let shared = |ops: &[crate::Opcode]| match ops {
        [crate::Opcode::WarpRectilinear { planes, .. }] => {
            planes.windows(2).all(|p| p[0] == p[1])
                && crate::opcodes::common_distortion_warp(&[crate::Opcode::WarpRectilinear { planes: planes[..1].to_vec(), center: [0.5; 2] }])
        }
        _ => crate::opcodes::common_distortion_warp(ops),
    };
    let shared_warp = if info.opcodes.list3.is_empty() {
        info.opcodes.fallback_warp.as_ref().is_some_and(|warp| shared(std::slice::from_ref(warp)))
    } else {
        shared(&info.opcodes.list3)
    };
    // an alternate record that is present but could not be read may own the curve, so a fallback legacy warp could be
    // the wrong one; a warp the decoder applied (the camera did) is its own decision
    // (a readable alternate record gets the general conversion: the fallback warp)
    let alternate_settled = d.status == SonyLensStatus::Applied
        || sony.extended_distortion.as_ref().is_none_or(|r| {
            let unmeasured =
                matches!(r.status, SonyLensStatus::NotValidatedMode | SonyLensStatus::NotValidatedModel | SonyLensStatus::NotValidatedComponent);
            r.status != SonyLensStatus::Rejected && (!unmeasured || info.opcodes.fallback_warp.is_some())
        });
    let records_agree = d.table.value.is_none() || craft_raw::sony::accepted_copy(&d.table) && craft_raw::sony::accepted_copy(&d.setting);
    // A file that records no distortion (no table, or an empty one: many bodies write none with the menu Off) leaves
    // it to the lens database, which then corrects only the green plane's geometry (`FileWithDatabaseGeometry`).
    let empty = |t: Option<&[i16]>| t.is_none_or(|t| t.iter().all(|&v| v == 0));
    let no_distortion = empty(d.table.value.as_ref().map(|t| &t[..]))
        && sony.extended_distortion.as_ref().is_none_or(|r| empty(r.table.value.as_ref().map(|t| &t[..])))
        && info.opcodes.list3.is_empty()
        && info.opcodes.fallback_warp.is_none();
    let resolved = no_distortion
        || if d.table.value.is_some() || sony.extended_distortion.is_some() {
            shared_warp || d.status == SonyLensStatus::Neutral
        } else {
            info.opcodes.list3.is_empty()
        };
    if !(alternate_settled && records_agree && resolved) {
        return Some("distortion not resolved by the file");
    }
    None
}

/// The rectangle the tables address: the file's reference, or, for an untagged 16:9 crop whose reference is the crop
/// itself while the stored frame still holds the whole 3:2 sensor (the A7 II), the 3:2 frame of the crop's width
/// centred on it, as the 16:9 modes that record their reference use (ZV-E10, A7R IIIA).
pub(crate) fn optical_reference(g: &crate::lens_metadata::SonyLensGeometry) -> Rect {
    let (r, c) = (g.reference, g.image_crop);
    let aspect = |r: Rect| r.width as f64 / r.height.max(1) as f64;
    if r != c || (aspect(c) / (16.0 / 9.0) - 1.0).abs() > 0.01 {
        return r;
    }
    let height = (c.width as f64 / 1.5).round() as usize;
    let Some(y) = (c.y + c.height / 2).checked_sub(height / 2) else { return r };
    if y + height > g.storage_height || c.x + c.width > g.storage_width {
        return r;
    }
    Rect::new(c.x, y, c.width, height)
}

/// The stored samples the map addresses, before default crop and orientation: Bayer CFA, or `None` for camera RGB
/// (lossless M/S, or a merged pixel-shift composite).
fn source_cfa(info: &RawInfo, sony: &SonyLensCorrections) -> Option<Option<Cfa>> {
    let g = &sony.geometry;
    if !matches!(info.format, crate::RawFormat::Arw | crate::RawFormat::Dng)
        || info.pixel_aspect != 1.0
        || info.active_area != Rect::new(0, 0, info.width, info.height)
        || (info.width, info.height) != (g.storage_width, g.storage_height)
        || info.crop != g.image_crop
        || info.crop.clipped(info.width, info.height) != info.crop
        || !info.opcodes.list1.is_empty()
        || !info.opcodes.list2.is_empty()
    {
        return None;
    }
    match (g.linear_ycbcr, info.cpp, info.cfa.as_ref()) {
        (true, 3, None) => Some(None),
        (false, 3, None) if g.compression == 1 => Some(None),
        (false, 1, Some(cfa)) if cfa.is_bayer() => Some(Some(cfa.clone())),
        _ => None,
    }
}

fn sample_phase(n: &Normalized, px: usize, py: usize, x: f64, y: f64, clip: f32) -> (f32, bool) {
    let max_x = (n.width - 1 - px) / 2;
    let max_y = (n.height - 1 - py) / 2;
    let fx = ((x - px as f64) * 0.5).clamp(0.0, max_x as f64);
    let fy = ((y - py as f64) * 0.5).clamp(0.0, max_y as f64);
    let (ix, iy) = (fx as usize, fy as usize);
    let (tx, ty) = ((fx - ix as f64) as f32, (fy - iy as f64) as f32);
    let at = |xx, yy| n.data[(py + 2 * yy) * n.width + px + 2 * xx];
    let (jx, jy) = ((ix + 1).min(max_x), (iy + 1).min(max_y));
    let values = [at(ix, iy), at(jx, iy), at(ix, jy), at(jx, jy)];
    let top = values[0] * (1.0 - tx) + values[1] * tx;
    let bottom = values[2] * (1.0 - tx) + values[3] * tx;
    // Exact lattice hits and clamped edges must not inherit clipping from zero-weight neighbours.
    let used = [tx < 1.0 && ty < 1.0, tx > 0.0 && ty < 1.0, tx < 1.0 && ty > 0.0, tx > 0.0 && ty > 0.0];
    let clipped = values.into_iter().zip(used).any(|(v, used)| used && v >= clip);
    (top * (1.0 - ty) + bottom * ty, clipped)
}

#[cfg(test)]
mod tests;
