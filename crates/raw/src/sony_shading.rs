//! Sony vignetting from the file's own records: one general rule for every lens and body.
//!
//! The shading table holds the camera's correction at evenly spaced radii: a word `w` is a gain of
//! `1 / (1 − w / 16384)` (an Auto capture's green capture gain restates it exactly at every other one of its 32
//! knots, [`crate::LensMetadata::sony_shading_matches_capture_gain`]). The camera multiplies the stored samples by
//! that capture gain when its shading menu is Auto or Low, and not when it is Off. What remains to correct is the
//! table's gain divided by the gain already applied, which LightCraft applies as the lens profile's vignetting (an
//! achromatic radial gain, so it commutes with the colour transform). Like the distortion and lateral-CA tables,
//! the knots run from the centre to the corner of the 3:2 optical reference (the full frame, or the APS-C / Super 35
//! frame in a crop mode); an aspect crop inside it (4:3, 1:1, 16:9) takes its part of the same field. A file this
//! rule cannot read is left to the lens database (`from_info` is `None`).
use crate::RawInfo;
use crate::lens_metadata::{SonyCameraSetting, SonySettingMeaning};

/// Largest table word: a gain of about 12, far beyond any lens's vignetting.
const WORD_LIMIT: i16 = 15000;

/// The remaining vignetting of one capture: a radial gain about the optical reference's centre.
#[derive(Clone, Debug, PartialEq)]
pub struct SonyShading {
    /// The remaining gain at the table's evenly spaced knots, from the centre (`r` 0) to the reference's corner (`r` 1),
    /// interpolated by a monotone cubic: it follows a sharp knee (a long lens's falloff starts late and steepens) and
    /// never overshoots between knots.
    knots: Vec<f64>,
    /// The reference's centre relative to the image crop's, in crop widths and heights.
    centre: [f64; 2],
    /// The reference's half-diagonal in the crop's half-diagonals (1 when the crop is the reference).
    corner: f64,
}

impl SonyShading {
    /// The capture's remaining vignetting, or `None` when nothing remains (the camera applied its correction) or the
    /// records cannot be read generally: no usable table (empty, "no correction parameters", disagreeing copies, not
    /// monotonic, out of range), a reference that is not 3:2 or a crop outside it, a camera menu that applied an
    /// unrecorded gain.
    pub fn from_info(info: &RawInfo) -> Option<Self> {
        let sony = info.lens_metadata.sony.as_ref()?;
        let shading = &sony.shading;
        let n = usize::from(shading.samples_per_channel?);
        let words = shading.table.value?;
        let words = words.get(..n)?;
        if !matches!(n, 11 | 16)
            || !shading.setting.value.is_some_and(|s| s.meaning != SonySettingMeaning::Unavailable)
            || !craft_raw::sony::accepted_copy(&shading.table)
            || words.windows(2).any(|pair| pair[1] < pair[0])
            || words.iter().any(|v| !(0..=WORD_LIMIT).contains(v))
            || words.iter().all(|&v| v == 0)
        {
            return None;
        }
        let applied = applied_gain(info, n)?;
        let remaining: Vec<f64> = words.iter().zip(&applied).map(|(&w, &g)| (1.0 / (1.0 - f64::from(w) / 16384.0) / g).max(1.0)).collect();
        if remaining.iter().all(|&g| g < 1.01) {
            return None;
        }
        let (centre, corner) = placement(crate::sony_ca::optical_reference(&sony.geometry), info.crop)?;
        Some(Self { knots: remaining, centre, corner })
    }

    /// The remaining gain at the table's knots, from the centre (`r` 0) to the reference's corner (`r` 1).
    pub fn knots(&self) -> &[f64] {
        &self.knots
    }

    /// The reference's centre relative to the image crop's, in crop widths and heights.
    pub fn centre(&self) -> [f64; 2] {
        self.centre
    }

    /// The reference's half-diagonal in the crop's half-diagonals.
    pub fn corner(&self) -> f64 {
        self.corner
    }

    /// The remaining gain at `r` (0 centre, 1 the reference's corner): a monotone cubic through the knots.
    pub fn gain(&self, r: f64) -> f64 {
        lightcraft_geom::monotone_cubic(&self.knots, r)
    }
}

/// Where the table's field lies in the image crop: the reference's centre relative to the crop's (in crop widths and
/// heights) and its half-diagonal in the crop's. The reference must be 3:2 (the sensor's frame, or the APS-C / Super
/// 35 frame of a crop mode) and contain the crop, allowing the few pixels of an offset origin.
fn placement(reference: crate::Rect, crop: crate::Rect) -> Option<([f64; 2], f64)> {
    let (rw, rh, cw, ch) = (reference.width as f64, reference.height as f64, crop.width as f64, crop.height as f64);
    if cw < 2.0 || ch < 2.0 || rh < 2.0 || (rw / rh / 1.5 - 1.0).abs() > 0.005 {
        return None;
    }
    let margin = rw / 100.0;
    let (rx, ry, cx, cy) = (reference.x as f64, reference.y as f64, crop.x as f64, crop.y as f64);
    if cx + margin < rx || cy + margin < ry || cx + cw > rx + rw + margin || cy + ch > ry + rh + margin {
        return None;
    }
    let centre = [((rx + rw * 0.5) - (cx + cw * 0.5)) / cw, ((ry + rh * 0.5) - (cy + ch * 0.5)) / ch];
    Some((centre, rw.hypot(rh) / cw.hypot(ch)))
}

/// The gain the camera already applied at each table knot: its capture-gain record at the same radii (green plane,
/// every other one of 32 knots), unity for a capture shot with shading Off and no record, `None` when the menu applied
/// a gain the file does not record.
fn applied_gain(info: &RawInfo, n: usize) -> Option<Vec<f64>> {
    let lens = &info.lens_metadata;
    let at = |plane: &[f64; 32]| (0..n).map(|k| plane.get(2 * k).copied().unwrap_or(1.0).max(1.0)).collect::<Vec<f64>>();
    if let Some(g) = lens.sony_capture_gains.as_ref() {
        return Some(at(&g.gains_q16[1].map(|v| f64::from(v) / 65536.0)));
    }
    if let Some(g) = lens.sony_capture_gains_q12.as_ref() {
        return Some(at(&g.gains_q12[1].map(|v| f64::from(v) / 4096.0)));
    }
    if let Some(g) = lens.sony_capture_gains_q11.as_ref() {
        return Some(at(&g.gains_q11[1].map(|v| f64::from(v) / 2048.0)));
    }
    (lens.sony_camera_settings.as_ref()?.shading == SonyCameraSetting::Off).then(|| vec![1.0; n])
}

#[cfg(test)]
mod tests;
