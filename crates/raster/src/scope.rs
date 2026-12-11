//! Colour scopes of display-encoded (sRGB) images: what the scopes under the Histogram show.
//!
//! The vectorscope plots each pixel's chroma on the BT.709 Cb/Cr plane, as video scopes do: grey at
//! the centre, hue as the angle (Cb to the right, Cr up), saturation as the distance from the
//! centre. The waveform plots brightness (BT.709 luma) against position across the photo; it also
//! counts each of the red, green and blue channels' sRGB values the same way ([`ColumnGrid`]), for
//! a waveform of one channel or of all three. Each scope is made from the same small sRGB render
//! ([`Vectorscope::of_srgb8`], [`Waveform::of_srgb8`]).

use serde::Serialize;

use crate::Rgba8;

/// BT.709 luma of an sRGB-encoded colour (0..=255 per channel), 0..1: the brightness the waveform plots.
pub fn luma(rgb: [u8; 3]) -> f32 {
    let [r, g, b] = rgb.map(|c| f32::from(c) / 255.0);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// BT.709 Cb and Cr of an sRGB-encoded colour (0..=255 per channel), each in about -0.6..0.6.
pub fn chroma(rgb: [u8; 3]) -> [f32; 2] {
    let [r, _, b] = rgb.map(|c| f32::from(c) / 255.0);
    let y = luma(rgb);
    [(b - y) / 1.8556, (r - y) / 1.5748]
}

/// The stride between sampled pixels, across and down: every pixel up to about a million,
/// beyond that only as many as keep the samples to about a million (also for a thin image,
/// whose short side doesn't thin out).
fn sample_step(width: usize, height: usize) -> usize {
    const BUDGET: usize = 1_000_000;
    let samples = |s: usize| width.div_ceil(s).saturating_mul(height.div_ceil(s));
    let mut step = ((width as f64 * height as f64 / BUDGET as f64).sqrt().ceil() as usize).max(1);
    while samples(step) > BUDGET {
        step += 1;
    }
    step
}

/// Call `visit(x, y, pixel)` for the pixels the scopes sample (an even grid, [`sample_step`]).
fn for_each_sample(img: &Rgba8, mut visit: impl FnMut(usize, usize, [u8; 4])) {
    let step = sample_step(img.width, img.height);
    for (row, y) in (0..img.height).step_by(step).enumerate() {
        // each row starts one pixel further on, so a pattern repeating every `step` pixels
        // is not seen in one phase only
        for x in (row % step..img.width).step_by(step) {
            visit(x, y, img.get(x, y));
        }
    }
}

/// The mean of `count` pixels whose channels sum to `sum`; `None` for no pixels.
fn mean_of(count: u32, sum: [u32; 3]) -> Option<[u8; 3]> {
    (count > 0).then(|| sum.map(|s| ((s + count / 2) / count).min(255) as u8))
}

/// Chroma below this reads as grey: no hue to speak of.
pub const NEUTRAL: f32 = 0.02;

/// The angle of a chroma point in degrees, 0..360, counter-clockwise from +Cb. `None` for grey
/// (chroma up to [`NEUTRAL`], as the scope counts it) and for values that aren't numbers.
pub fn hue_degrees([cb, cr]: [f32; 2]) -> Option<f32> {
    if !(cb.is_finite() && cr.is_finite()) || cb.hypot(cr) <= NEUTRAL {
        return None;
    }
    let h = cr.atan2(cb).to_degrees().rem_euclid(360.0);
    // (a hair below 0° can round up to 360°)
    Some(if h >= 360.0 { 0.0 } else { h })
}

/// The range of hues human skin falls in on the plot, for every complexion: the hue band around
/// [`SkinTones::CENTER`], up to a moderate saturation (a saturated orange has a skin hue but isn't
/// skin).
pub struct SkinTones;

impl SkinTones {
    /// The middle of the band, in degrees counter-clockwise from +Cb (between red and yellow).
    pub const CENTER: f32 = 127.0;
    /// How far either side of [`Self::CENTER`] the band reaches, in degrees.
    pub const HALF_WIDTH: f32 = 12.0;
    /// Chroma below this is too near grey to call a skin tone (the palest and darkest skin sit
    /// well above it; a grey with a faint warm cast doesn't).
    pub const MIN_CHROMA: f32 = 0.04;
    /// Chroma above this is too saturated to be skin.
    pub const MAX_CHROMA: f32 = 0.3;

    /// Whether a chroma point is in the skin tone range.
    pub fn contains(c: [f32; 2]) -> bool {
        let r = c[0].hypot(c[1]);
        let Some(h) = hue_degrees(c) else { return false };
        (Self::MIN_CHROMA..=Self::MAX_CHROMA).contains(&r) && (h - Self::CENTER).abs() <= Self::HALF_WIDTH
    }
}

/// How many pixels fall in each cell of a square grid over the chroma plane.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Vectorscope {
    /// Cells per side; `counts` is `size * size`, row 0 at the top (+Cr).
    pub size: usize,
    pub counts: Vec<u32>,
    /// Pixels counted (every cell's count summed).
    pub total: u32,
    /// Pixels in the skin tone range ([`SkinTones::contains`]).
    pub skin: u32,
    /// Pixels with a hue at all (chroma above [`NEUTRAL`]).
    pub chromatic: u32,
    /// Each cell's pixels' sRGB values summed, per channel ([`Vectorscope::mean_color`]).
    #[serde(skip)]
    pub sums: Vec<[u32; 3]>,
    /// The chroma at the plot's edge: [`Self::REACH`], or less for a zoomed-in plot
    /// ([`Self::zoomed`]); points past it are counted at the rim.
    pub reach: f32,
    /// How far the photo's colours reach in each direction: per hue, [`Self::EXTENT_BINS`] of
    /// them counter-clockwise from +Cb, the highest chroma of any pixel with that hue (0 for a hue
    /// no pixel has). Measured on the pixels themselves, whatever the zoom.
    pub extents: Vec<f32>,
}

impl Vectorscope {
    /// Cells per side.
    pub const SIZE: usize = 160;
    /// The chroma at the plot's edge: every 100 % primary and secondary fits inside.
    pub const REACH: f32 = 0.6;

    /// Hue directions [`Self::extents`] measures.
    pub const EXTENT_BINS: usize = 72;

    /// The vectorscope of an sRGB image, sampling at most ~1 MP of it (an even grid). Transparent
    /// pixels aren't counted.
    pub fn of_srgb8(img: &Rgba8) -> Vectorscope {
        Self::measure(img, Self::REACH)
    }

    /// The vectorscope of an sRGB image with the plot magnified `zoom` times (1 or more): its
    /// edge is at [`Self::REACH`] / `zoom`, so the colours near grey spread over the whole grid.
    pub fn zoomed(img: &Rgba8, zoom: f32) -> Vectorscope {
        let zoom = if zoom.is_finite() { zoom.max(1.0) } else { 1.0 };
        Self::measure(img, Self::REACH / zoom)
    }

    fn measure(img: &Rgba8, reach: f32) -> Vectorscope {
        let n = Self::SIZE;
        let mut v = Vectorscope {
            size: n,
            counts: vec![0; n * n],
            total: 0,
            skin: 0,
            chromatic: 0,
            sums: vec![[0; 3]; n * n],
            reach,
            extents: vec![0.0; Self::EXTENT_BINS],
        };
        for_each_sample(img, |_, _, p| {
            if p[3] == 0 {
                return;
            }
            let c = chroma([p[0], p[1], p[2]]);
            let i = Self::cell(c, reach);
            if let (Some(n), Some(sum)) = (v.counts.get_mut(i), v.sums.get_mut(i)) {
                *n += 1;
                for (s, c) in sum.iter_mut().zip(p) {
                    *s += u32::from(c);
                }
            }
            v.total += 1;
            let r = c[0].hypot(c[1]);
            if r > NEUTRAL {
                v.chromatic += 1;
                let bin = hue_degrees(c).map_or(0, |h| (h / 360.0 * Self::EXTENT_BINS as f32) as usize % Self::EXTENT_BINS);
                if let Some(e) = v.extents.get_mut(bin) {
                    *e = e.max(r);
                }
            }
            v.skin += u32::from(SkinTones::contains(c));
        });
        v
    }

    /// The position of a chroma point on the plot, normalized: (0, 0) top left, (1, 1) bottom
    /// right, the centre (0.5, 0.5) grey. Points past [`Self::REACH`] are pulled in to the edge
    /// circle, so a saturated pixel still shows, at the rim.
    pub fn plot_position(c: [f32; 2]) -> [f32; 2] {
        Self::plot_position_within(c, Self::REACH)
    }

    /// [`Self::plot_position`] on a plot whose edge is at chroma `reach`.
    pub fn plot_position_within(c: [f32; 2], reach: f32) -> [f32; 2] {
        let [cb, cr] = if c[0].is_finite() && c[1].is_finite() { c.map(f64::from) } else { [0.0, 0.0] };
        let reach = f64::from(if reach.is_finite() && reach > 0.0 { reach } else { Self::REACH });
        // (in f64: a huge chroma's length or a tiny reach would overflow or vanish in f32)
        let r = cb.hypot(cr);
        let k = if r > reach { reach / r } else { 1.0 };
        [(0.5 + 0.5 * cb * k / reach) as f32, (0.5 - 0.5 * cr * k / reach) as f32]
    }

    /// The cell a chroma point falls in (index into `counts`) on a plot reaching `reach`.
    fn cell(c: [f32; 2], reach: f32) -> usize {
        let n = Self::SIZE;
        let [u, v] = Self::plot_position_within(c, reach);
        let col = ((u * n as f32) as usize).min(n - 1);
        let row = ((v * n as f32) as usize).min(n - 1);
        row * n + col
    }

    /// The mean sRGB colour of the pixels in cell `i`; `None` for an empty cell.
    pub fn mean_color(&self, i: usize) -> Option<[u8; 3]> {
        mean_of(*self.counts.get(i)?, *self.sums.get(i)?)
    }

    /// The highest count of any cell.
    pub fn peak(&self) -> u32 {
        self.counts.iter().copied().max().unwrap_or(0)
    }

    /// The share of the photo's colourful pixels that are skin tones, 0..1 (0 for a grey photo).
    pub fn skin_share(&self) -> f32 {
        if self.chromatic == 0 { 0.0 } else { self.skin as f32 / self.chromatic as f32 }
    }
}

/// How a measured value (luma, or one channel's sRGB value) is spread across the photo's width: for
/// each of [`Waveform::COLUMNS`] strips of columns, how many of its pixels have each level.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnGrid {
    /// Strips across the photo: [`Waveform::COLUMNS`], or one per pixel column of a narrower image.
    pub columns: usize,
    /// Levels, 0 % at the bottom to 100 % at the top: [`Waveform::LEVELS`].
    pub levels: usize,
    /// Pixel counts, `levels * columns`, row-major with row 0 at the top (100 %): `row * columns + column`.
    pub counts: Vec<u32>,
    /// Pixels counted in each column. They differ when the width isn't a multiple of `columns`, so
    /// a column is drawn against its own total ([`ColumnGrid::density`]).
    pub column_pixels: Vec<u32>,
    /// Pixels counted (every cell's count summed).
    pub total: u32,
    /// Pixels counted as clipped high: for luma all three channels at 255, for a channel that channel at 255.
    pub clipped_high: u32,
    /// Pixels counted as clipped low: for luma all three channels at 0, for a channel that channel at 0.
    pub clipped_low: u32,
    /// The lowest value in each column, 0..1; `None` for a column with no pixels counted.
    pub low: Vec<Option<f32>>,
    /// The highest value in each column, 0..1; `None` for a column with no pixels counted.
    pub high: Vec<Option<f32>>,
    /// Whether each column holds a pixel clipped high, and one clipped low.
    #[serde(skip)]
    pub high_columns: Vec<bool>,
    #[serde(skip)]
    pub low_columns: Vec<bool>,
    /// The share of a column that counts as a full-strength cell ([`ColumnGrid::density`]).
    #[serde(skip)]
    reference: f32,
}

impl ColumnGrid {
    fn new(columns: usize, levels: usize) -> ColumnGrid {
        ColumnGrid {
            columns,
            levels,
            counts: vec![0; levels * columns],
            column_pixels: vec![0; columns],
            total: 0,
            clipped_high: 0,
            clipped_low: 0,
            low: vec![None; columns],
            high: vec![None; columns],
            high_columns: vec![false; columns],
            low_columns: vec![false; columns],
            reference: 1.0,
        }
    }

    /// Count a pixel with value `v` (0..1) in column `col`, flagged clipped high and/or low by the
    /// caller. Returns the cell it fell in (index into `counts`).
    fn add(&mut self, col: usize, v: f32, clipped_high: bool, clipped_low: bool) -> usize {
        let level = ((v * self.levels as f32) as usize).min(self.levels - 1);
        let i = (self.levels - 1 - level) * self.columns + col;
        if let Some(n) = self.counts.get_mut(i) {
            *n += 1;
        }
        self.column_pixels[col] += 1;
        self.total += 1;
        let (low, high) = (&mut self.low[col], &mut self.high[col]);
        *low = Some(low.map_or(v, |l| l.min(v)));
        *high = Some(high.map_or(v, |h| h.max(v)));
        if clipped_high {
            self.clipped_high += 1;
            self.high_columns[col] = true;
        }
        if clipped_low {
            self.clipped_low += 1;
            self.low_columns[col] = true;
        }
        i
    }

    /// The share of its column a cell must hold to be drawn at full strength: the 98th percentile
    /// of the occupied cells' shares, so one hot spot doesn't dim everything else.
    fn reference_share(&self) -> f32 {
        let mut shares: Vec<f32> = (0..self.counts.len()).filter(|&i| self.counts[i] > 0).filter_map(|i| self.share(i)).collect();
        shares.sort_by(f32::total_cmp);
        let at = shares.len().saturating_sub(1) * 98 / 100;
        shares.get(at).copied().filter(|s| *s > 0.0).unwrap_or(1.0)
    }

    /// The share of its column's pixels in cell `i`, 0..1.
    fn share(&self, i: usize) -> Option<f32> {
        let count = *self.counts.get(i)?;
        let in_column = *self.column_pixels.get(i % self.columns.max(1))?;
        (in_column > 0).then(|| count as f32 / in_column as f32)
    }

    /// How strongly cell `i` is drawn, 0..=1: its share of its column against the reference share
    /// (so columns with unequal pixel counts compare), 0 for an empty cell.
    pub fn density(&self, i: usize) -> f32 {
        self.share(i).map_or(0.0, |s| (s / self.reference).clamp(0.0, 1.0))
    }

    /// The highest count of any cell.
    pub fn peak(&self) -> u32 {
        self.counts.iter().copied().max().unwrap_or(0)
    }

    /// Whether column `col` holds a pixel clipped high.
    pub fn clips_high(&self, col: usize) -> bool {
        self.high_columns.get(col).copied().unwrap_or(false)
    }

    /// Whether column `col` holds a pixel clipped low.
    pub fn clips_low(&self, col: usize) -> bool {
        self.low_columns.get(col).copied().unwrap_or(false)
    }

    /// The column a point `fx` (0..=1) across the photo falls in; `None` for an empty grid.
    pub fn column_at(&self, fx: f32) -> Option<usize> {
        (self.columns > 0 && fx.is_finite()).then(|| ((fx.clamp(0.0, 1.0) * self.columns as f32) as usize).min(self.columns - 1))
    }
}

/// How the photo's brightness and each colour channel are spread across its width: a [`ColumnGrid`]
/// of the BT.709 luma of the sRGB-encoded values, and one of each of the red, green and blue values.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waveform {
    /// The luma grid; its clipped high/low are pixels with all three channels at 255 / at 0.
    pub luma: ColumnGrid,
    /// Each luma cell's pixels' sRGB values summed, per channel ([`Waveform::mean_color`]).
    #[serde(skip)]
    pub sums: Vec<[u32; 3]>,
    /// The red channel's sRGB values; clipped high/low are pixels with red at 255 / at 0.
    pub red: ColumnGrid,
    /// The green channel's sRGB values.
    pub green: ColumnGrid,
    /// The blue channel's sRGB values.
    pub blue: ColumnGrid,
}

impl Waveform {
    /// The most columns the plot has.
    pub const COLUMNS: usize = 256;
    /// Levels.
    pub const LEVELS: usize = 256;

    /// The waveform of an sRGB image, sampling at most ~1 MP of it (as [`Vectorscope::of_srgb8`]).
    /// Transparent pixels aren't counted.
    pub fn of_srgb8(img: &Rgba8) -> Waveform {
        let (columns, levels) = (Self::COLUMNS.min(img.width), Self::LEVELS);
        let mut w = Waveform {
            luma: ColumnGrid::new(columns, levels),
            sums: vec![[0; 3]; levels * columns],
            red: ColumnGrid::new(columns, levels),
            green: ColumnGrid::new(columns, levels),
            blue: ColumnGrid::new(columns, levels),
        };
        for_each_sample(img, |x, _, p| w.add(x, img.width, p));
        for grid in [&mut w.luma, &mut w.red, &mut w.green, &mut w.blue] {
            grid.reference = grid.reference_share();
        }
        w
    }

    /// Count the pixel `p` at column `x` of an image `width` wide (a transparent pixel is skipped).
    fn add(&mut self, x: usize, width: usize, p: [u8; 4]) {
        if p[3] == 0 || width == 0 {
            return;
        }
        let rgb = [p[0], p[1], p[2]];
        let col = ((x as u64 * self.luma.columns as u64 / width as u64) as usize).min(self.luma.columns.saturating_sub(1));
        for (grid, c) in [&mut self.red, &mut self.green, &mut self.blue].into_iter().zip(rgb) {
            grid.add(col, f32::from(c) / 255.0, c == 255, c == 0);
        }
        let i = self.luma.add(col, luma(rgb), rgb == [255; 3], rgb == [0; 3]);
        if let Some(sum) = self.sums.get_mut(i) {
            for (s, c) in sum.iter_mut().zip(p) {
                *s += u32::from(c);
            }
        }
    }

    /// The mean sRGB colour of the pixels in luma cell `i`; `None` for an empty cell.
    pub fn mean_color(&self, i: usize) -> Option<[u8; 3]> {
        mean_of(*self.luma.counts.get(i)?, *self.sums.get(i)?)
    }
}

/// The colour of `img` at a point given as a fraction of its width and height (0..=1 each), as the
/// average of the 3 × 3 pixels around it: what the scopes mark for the point under the pointer.
/// `None` off the image, for an empty image, or where every pixel around it is transparent.
pub fn color_at(img: &Rgba8, [fx, fy]: [f32; 2]) -> Option<[u8; 3]> {
    if img.width == 0 || img.height == 0 || !(0.0..=1.0).contains(&fx) || !(0.0..=1.0).contains(&fy) {
        return None;
    }
    let cx = ((fx * img.width as f32) as usize).min(img.width - 1);
    let cy = ((fy * img.height as f32) as usize).min(img.height - 1);
    let (mut sum, mut n) = ([0u32; 3], 0u32);
    for y in cy.saturating_sub(1)..=(cy + 1).min(img.height - 1) {
        for x in cx.saturating_sub(1)..=(cx + 1).min(img.width - 1) {
            let p = img.get(x, y);
            if p[3] != 0 {
                for (s, c) in sum.iter_mut().zip(p) {
                    *s += u32::from(c);
                }
                n += 1;
            }
        }
    }
    (n > 0).then(|| sum.map(|s| ((s + n / 2) / n).min(255) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hue(rgb: [u8; 3]) -> f32 {
        hue_degrees(chroma(rgb)).unwrap_or(f32::NAN)
    }

    /// Greys sit at the centre: they have no hue and count in the middle cell.
    #[test]
    fn grays_land_in_the_center() {
        for g in [0u8, 40, 128, 200, 255] {
            let c = chroma([g, g, g]);
            assert!(c[0].abs() < 1e-6 && c[1].abs() < 1e-6, "{g}: {c:?}");
            assert_eq!(hue_degrees(c), None);
            let [u, v] = Vectorscope::plot_position(c);
            assert!((u - 0.5).abs() < 1e-6 && (v - 0.5).abs() < 1e-6);
        }
        // a near-grey the scope counts as grey has no hue either; a hair below 0° reads 0°, not 360°
        assert_eq!(hue_degrees(chroma([129, 128, 128])), None);
        assert!(hue_degrees([0.5, -1e-8]).is_some_and(|h| (0.0..360.0).contains(&h)));
        let img = Rgba8::from_fn(8, 8, |x, _| [(x * 30) as u8, (x * 30) as u8, (x * 30) as u8, 255]);
        let v = Vectorscope::of_srgb8(&img);
        assert_eq!(v.total, 64);
        assert_eq!(v.chromatic, 0);
        assert_eq!(v.skin_share(), 0.0);
        let mid = Vectorscope::SIZE / 2;
        let near_center: u32 = (mid - 1..=mid).flat_map(|r| (mid - 1..=mid).map(move |c| r * Vectorscope::SIZE + c)).map(|i| v.counts[i]).sum();
        assert_eq!(near_center, 64, "every gray pixel is at the center");
    }

    /// The primaries and secondaries go round the plot in the broadcast order: red, yellow, green,
    /// cyan, blue, magenta counter-clockwise, each complement opposite, all inside the plot.
    #[test]
    fn hues_go_round_in_broadcast_order() {
        let order = [[255, 0, 0], [255, 255, 0], [0, 255, 0], [0, 255, 255], [0, 0, 255], [255, 0, 255]].map(hue);
        let start = order[0];
        let turned: Vec<f32> = order.iter().map(|h| (h - start).rem_euclid(360.0)).collect();
        assert!(turned.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        for (a, b) in [(0, 3), (1, 4), (2, 5)] {
            let apart = (order[a] - order[b]).rem_euclid(360.0);
            assert!((apart - 180.0).abs() < 1.0, "{a} and {b} are {apart}° apart");
        }
        for rgb in [[255, 0, 0], [0, 255, 0], [255, 0, 255]] {
            let c = chroma(rgb);
            assert!(c[0].hypot(c[1]) <= Vectorscope::REACH, "{rgb:?} reaches past the plot");
        }
        // red is up and to the left of the centre, blue to the right
        let [u, v] = Vectorscope::plot_position(chroma([255, 0, 0]));
        assert!(u < 0.5 && v < 0.5, "{u} {v}");
        assert!(Vectorscope::plot_position(chroma([0, 0, 255]))[0] > 0.5);
    }

    /// A cell keeps the colour of the pixels in it: two shades of one hue that share a cell average,
    /// and an empty cell has none.
    #[test]
    fn a_cell_keeps_its_pixels_color() {
        let img = Rgba8::from_fn(2, 1, |x, _| if x == 0 { [200, 60, 60, 255] } else { [202, 62, 62, 255] });
        let v = Vectorscope::of_srgb8(&img);
        let cells: Vec<usize> = (0..v.counts.len()).filter(|&i| v.counts[i] > 0).collect();
        let colors: Vec<[u8; 3]> = cells.iter().filter_map(|&i| v.mean_color(i)).collect();
        // both shades in one cell, which keeps their mean
        assert_eq!(colors, [[201, 61, 61]]);
        let empty = (0..v.counts.len()).find(|&i| v.counts[i] == 0).unwrap_or(0);
        assert_eq!(v.mean_color(empty), None);
        assert_eq!(v.mean_color(usize::MAX), None);
    }

    /// Skin, from very light to very dark, is in the skin range; the primaries, secondaries, greys
    /// and a saturated orange aren't.
    #[test]
    fn skin_is_in_the_skin_range_and_other_colors_are_not() {
        for skin in [[250, 220, 200], [235, 190, 160], [210, 155, 120], [180, 125, 95], [140, 90, 50], [95, 62, 45], [70, 48, 38]] {
            assert!(SkinTones::contains(chroma(skin)), "{skin:?} at {}°", hue(skin));
        }
        for other in [
            [148, 137, 134],
            [255, 0, 0],
            [255, 255, 0],
            [0, 255, 0],
            [0, 255, 255],
            [0, 0, 255],
            [255, 0, 255],
            [128, 128, 128],
            [255, 120, 0],
            [60, 90, 160],
        ] {
            assert!(!SkinTones::contains(chroma(other)), "{other:?} at {}°", hue(other));
        }
        let img = Rgba8::from_fn(10, 1, |x, _| if x < 3 { [210, 155, 120, 255] } else { [40, 90, 200, 255] });
        let v = Vectorscope::of_srgb8(&img);
        assert!(v.skin_share() > 0.2 && v.skin_share() < 0.4, "{}", v.skin_share());
    }

    /// Zoomed in, the colours near grey spread out (a faint cast leaves the centre cells), and the
    /// extents say how far each hue reaches, whatever the zoom.
    #[test]
    fn zoom_spreads_the_center_and_extents_follow_the_pixels() {
        let img = Rgba8::from_fn(4, 1, |x, _| if x < 2 { [134, 128, 124, 255] } else { [40, 90, 200, 255] });
        let cast = chroma([134, 128, 124]);
        let center = |v: &Vectorscope| Vectorscope::plot_position_within(cast, v.reach);
        let (one, four) = (Vectorscope::of_srgb8(&img), Vectorscope::zoomed(&img, 4.0));
        let off = |p: [f32; 2]| (p[0] - 0.5).hypot(p[1] - 0.5);
        assert!(off(center(&four)) > off(center(&one)) * 3.0, "{:?} vs {:?}", center(&four), center(&one));
        assert_eq!(one.total, four.total);
        assert_eq!(one.extents, four.extents);
        let blue = chroma([40, 90, 200]);
        let at = (hue_degrees(blue).unwrap_or(0.0) / 360.0 * Vectorscope::EXTENT_BINS as f32) as usize;
        assert!((one.extents[at] - blue[0].hypot(blue[1])).abs() < 1e-6, "{:?}", one.extents);
        assert_eq!(one.extents.iter().filter(|&&e| e > 0.0).count(), 1, "the near-gray cast has no hue to reach in");
        assert_eq!(Vectorscope::zoomed(&img, f32::NAN).reach, Vectorscope::REACH);
    }

    /// The plot keeps every point on it: saturated or hostile values go to the rim or the centre,
    /// and transparent pixels aren't counted.
    #[test]
    fn every_point_stays_on_the_plot() {
        for c in [[5.0, -5.0], [f32::NAN, 0.1], [f32::INFINITY, f32::NEG_INFINITY], [-0.6, 0.6]] {
            // also on a zoomed plot, and one given a reach that is no number or no size
            for reach in [Vectorscope::REACH, 0.05, 0.0, f32::NAN] {
                let [u, v] = Vectorscope::plot_position_within(c, reach);
                assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v), "{c:?} at {reach} → {u} {v}");
                assert!(Vectorscope::cell(c, reach) < Vectorscope::SIZE * Vectorscope::SIZE, "{c:?} at {reach}");
            }
        }
        // a huge chroma still lands on the rim, not in the centre
        let [u, v] = Vectorscope::plot_position([3e38, 3e38]);
        assert!(((u - 0.5).hypot(v - 0.5) - 0.5).abs() < 1e-3, "{u} {v}");
        let img = Rgba8::from_fn(4, 4, |x, _| [255, 0, 0, if x < 2 { 0 } else { 255 }]);
        assert_eq!(Vectorscope::of_srgb8(&img).total, 8);
        assert_eq!(Vectorscope::of_srgb8(&Rgba8::from_fn(0, 0, |_, _| [0; 4])).peak(), 0);
    }

    /// A big image is sampled, not read whole: about a million pixels whatever its shape, and a
    /// pattern repeating at the sampling stride is seen in every phase.
    #[test]
    fn sampling_stays_in_budget_and_sees_every_phase() {
        for (w, h) in [(1, 100_000_000), (100_000_000, 1), (6000, 4000), (2048, 1024)] {
            let s = sample_step(w, h);
            assert!(w.div_ceil(s) * h.div_ceil(s) <= 1_000_000, "{w}×{h} at {s}");
        }
        assert_eq!(sample_step(1000, 1000), 1, "a small image is read whole");
        let img = Rgba8::from_fn(2048, 1024, |x, _| if x % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
        let v = Vectorscope::of_srgb8(&img);
        let [red, blue] = [[255, 0, 0], [0, 0, 255]].map(|c| v.counts[Vectorscope::cell(chroma(c), Vectorscope::REACH)]);
        assert!(red > 0 && blue > 0 && red.abs_diff(blue) <= red.max(blue) / 10, "red {red}, blue {blue}");
    }

    /// The point under the pointer reads the pixels there, not elsewhere; points off the image read
    /// nothing.
    #[test]
    fn color_at_reads_the_pixels_at_the_point() {
        let img = Rgba8::from_fn(20, 10, |x, _| if x < 10 { [200, 30, 30, 255] } else { [30, 30, 200, 255] });
        assert_eq!(color_at(&img, [0.2, 0.5]), Some([200, 30, 30]));
        assert_eq!(color_at(&img, [0.8, 0.5]), Some([30, 30, 200]));
        assert_eq!(color_at(&img, [1.0, 1.0]), Some([30, 30, 200]), "the far corner is on the image");
        for off in [[-0.1, 0.5], [0.5, 1.1], [f32::NAN, 0.5]] {
            assert_eq!(color_at(&img, off), None, "{off:?}");
        }
        assert_eq!(color_at(&Rgba8::from_fn(0, 0, |_, _| [0; 4]), [0.5, 0.5]), None);
    }

    /// A busiest-row helper: the row with the most pixels in `col`.
    fn busiest_row(w: &Waveform, col: usize) -> usize {
        (0..w.luma.levels).max_by_key(|&r| (w.luma.counts[r * w.luma.columns + col], std::cmp::Reverse(r))).unwrap_or(0)
    }

    /// A ramp from black to white across the photo rises across the plot: each column's busiest
    /// row is higher (a smaller row number) than the one to its left.
    #[test]
    fn a_ramp_rises_across_the_waveform() {
        let img = Rgba8::from_fn(64, 4, |x, _| [(x * 4) as u8, (x * 4) as u8, (x * 4) as u8, 255]);
        let w = Waveform::of_srgb8(&img);
        assert_eq!(w.luma.columns, img.width, "a narrow image has a column per pixel column");
        let rows: Vec<usize> = (0..w.luma.columns).map(|c| busiest_row(&w, c)).collect();
        assert!(rows.windows(2).all(|p| p[1] < p[0]), "{rows:?}");
        assert!(w.luma.low.iter().zip(&w.luma.high).all(|(l, h)| l == h), "one grey per column");
    }

    /// A flat grey is one row in every column, whatever the width, and every column is drawn at full
    /// strength although the columns hold unequal numbers of pixels.
    #[test]
    fn a_flat_grey_is_one_row_in_every_column() {
        let img = Rgba8::from_fn(300, 5, |_, _| [100, 100, 100, 255]);
        let w = Waveform::of_srgb8(&img);
        assert!(w.luma.columns < img.width, "a wide image is binned into fewer columns");
        assert!(w.luma.column_pixels.iter().any(|&n| n != w.luma.column_pixels[0]), "unequal columns: {:?}", w.luma.column_pixels);
        let row = busiest_row(&w, 0);
        for c in 0..w.luma.columns {
            assert_eq!(busiest_row(&w, c), row);
            assert_eq!(w.luma.counts[row * w.luma.columns + c], w.luma.column_pixels[c]);
            assert!((w.luma.density(row * w.luma.columns + c) - 1.0).abs() < 1e-6);
        }
        assert_eq!(w.luma.counts.iter().sum::<u32>(), w.luma.total);
        assert_eq!(w.luma.column_pixels.iter().sum::<u32>(), w.luma.total);
    }

    /// Pure white and pure black count as clipped, in their columns; a near-white doesn't.
    #[test]
    fn only_pure_white_and_black_are_clipped() {
        let img = Rgba8::from_fn(4, 1, |x, _| match x {
            0 => [255, 255, 255, 255],
            1 => [0, 0, 0, 255],
            2 => [254, 255, 255, 255],
            _ => [1, 0, 0, 255],
        });
        let w = Waveform::of_srgb8(&img);
        assert_eq!((w.luma.clipped_high, w.luma.clipped_low), (1, 1));
        assert!(w.luma.clips_high(0) && !w.luma.clips_high(2) && !w.luma.clips_high(3));
        assert!(w.luma.clips_low(1) && !w.luma.clips_low(3) && !w.luma.clips_low(0));
        assert!(!w.luma.clips_high(usize::MAX) && !w.luma.clips_low(usize::MAX));
    }

    /// Transparent pixels aren't counted, and a column of nothing but them has no range; a narrow
    /// image has a column per pixel.
    #[test]
    fn transparent_pixels_and_empty_columns_are_left_out() {
        let img = Rgba8::from_fn(5, 2, |x, _| [90, 90, 90, if x == 2 { 0 } else { 255 }]);
        let w = Waveform::of_srgb8(&img);
        assert_eq!(w.luma.columns, img.width);
        assert_eq!(w.luma.total, 8);
        assert_eq!((w.luma.low[2], w.luma.high[2]), (None, None));
        assert_eq!(w.luma.column_pixels[2], 0);
        assert!((0..w.luma.levels).all(|r| w.luma.density(r * w.luma.columns + 2) == 0.0), "an empty column has no density");
        assert!((0..w.luma.levels).any(|r| w.luma.density(r * w.luma.columns + 1) > 0.0), "an occupied column has");
        assert!(w.luma.low[1].is_some() && w.luma.high[1].is_some());
        let empty = Waveform::of_srgb8(&Rgba8::from_fn(0, 0, |_, _| [0; 4]));
        assert_eq!((empty.luma.columns, empty.luma.total, empty.luma.peak()), (0, 0, 0));
        assert_eq!(empty.luma.column_at(0.5), None);
    }

    /// A cell keeps the colour of its pixels, and a point across the photo reads its own column.
    #[test]
    fn cells_keep_their_color_and_points_find_their_column() {
        let img = Rgba8::from_fn(4, 1, |_, _| [200, 100, 50, 255]);
        let w = Waveform::of_srgb8(&img);
        let cell = w.luma.counts.iter().position(|&c| c > 0).unwrap_or(0);
        assert_eq!(w.mean_color(cell), Some([200, 100, 50]));
        assert_eq!(w.mean_color(usize::MAX), None);
        assert_eq!((w.luma.column_at(0.0), w.luma.column_at(1.0), w.luma.column_at(0.6)), (Some(0), Some(3), Some(2)));
    }

    /// A pure red ramp rises across the red grid, while green and blue stay at level 0 throughout.
    #[test]
    fn a_red_ramp_rises_across_the_red_grid_only() {
        let img = Rgba8::from_fn(64, 4, |x, _| [(x * 4) as u8, 0, 0, 255]);
        let w = Waveform::of_srgb8(&img);
        let highs: Vec<f32> = w.red.high.iter().map(|h| h.unwrap_or(f32::NAN)).collect();
        assert!(highs.windows(2).all(|p| p[1] > p[0]), "{highs:?}");
        for grid in [&w.green, &w.blue] {
            assert!(grid.high.iter().all(|h| *h == Some(0.0)), "{:?}", grid.high);
            // every pixel is in the bottom row
            assert_eq!(grid.counts[(grid.levels - 1) * grid.columns..].iter().sum::<u32>(), grid.total);
        }
    }

    /// A pixel clips in a channel on that channel alone: a red at 255 over lower green and blue clips
    /// red, and the luma waveform sees no white.
    #[test]
    fn a_channel_clips_on_its_own() {
        let img = Rgba8::from_fn(8, 2, |_, _| [255, 100, 100, 255]);
        let w = Waveform::of_srgb8(&img);
        assert!(w.red.clipped_high > 0 && w.red.clips_high(0));
        assert_eq!((w.green.clipped_high, w.blue.clipped_high), (0, 0));
        assert_eq!(w.luma.clipped_high, 0);
        assert_eq!((w.red.clipped_low, w.green.clipped_low, w.blue.clipped_low), (0, 0, 0));
    }

    /// Transparent pixels aren't counted in the channel grids either.
    #[test]
    fn transparent_pixels_are_left_out_of_the_channel_grids() {
        let img = Rgba8::from_fn(5, 2, |x, _| [90, 120, 150, if x == 2 { 0 } else { 255 }]);
        let w = Waveform::of_srgb8(&img);
        for grid in [&w.red, &w.green, &w.blue] {
            assert_eq!(grid.total, w.luma.total);
            assert_eq!(grid.column_pixels[2], 0);
            assert_eq!(grid.high[2], None);
            assert_eq!(grid.counts.iter().sum::<u32>(), grid.total);
        }
    }
}
