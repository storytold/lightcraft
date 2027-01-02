//! Process V58 Dehaze judges the haze at a pixel by the light around it (issue #2369).
//!
//! The haze follows three levels: the pixel's own, the darkest light close by, and the average light of the wider area.
//! Haze adds light everywhere, so where a dark spot is close by there is little of it, however bright the pixel itself
//! is. Raising Dehaze subtracts the haze and stretches what is left. Lowering it adds the same haze back, so a tone gets
//! haze in proportion to its own light and black stays black.
//!
//! The darkest light close by ends at the photo's edges: the darkest of a small square, then the lightest of those (a
//! morphological opening), smoothed along edges by a guided filter. So the sky right beside a dark branch keeps the
//! sky's haze instead of showing a rim around the branch.
//!
//! The model of haze (`seen = scene · t + haze light · (1 − t)`) and the darkest light close by as its measure are
//! those of He, Sun and Tang, "Single Image Haze Removal Using Dark Channel Prior" (CVPR 2009), and the filter is their
//! "Guided Image Filtering" (ECCV 2010), sampled small as in the "Fast Guided Filter" (2015). The combination of the
//! three levels and the constants are LightCraft's own low-parameter model, tuned against single-slider measurements of
//! Lightroom 10.1 (not Classic) recorded in a behaviour specification; none of the measurements are in this repository.
//!
//! The levels come from the same whole-frame proxy as V30's ([`crate::haze`]), so a preview, a zoomed window and an
//! export share them, on the CPU and the GPU. Everything is relative to the photo's own levels: scaling the light
//! (Exposure) scales the result.

use lightcraft_raster::morph::{max_filter, min_filter};
use lightcraft_raster::resample::{Filter, resize};
use lightcraft_raster::{Rgb32f, blur::gaussian};

use crate::finish::{exposure_scale, mul3};
use crate::haze::{axis, min_channel, mix, positive};

/// Radius of "close by", as a share of the source's long edge: wide enough that gaps between bright things count as
/// dark, narrow enough that a sky keeps its haze between branches.
const CLOSE_RADIUS: f64 = 0.016;
/// Blur (σ) of the darkest light close by, as a share of the source's long edge.
const CLOSE_SIGMA: f64 = 0.0046;
/// Window (σ) in which the darkest light close by follows the photo's edges, as a share of the source's long edge.
const EDGE_SIGMA: f64 = 0.012;
/// Regularization of that filter, in stops²: a window whose light varies less than this has no edge to follow.
const EDGE_EPS: f32 = 0.05;
/// Blur (σ) of the wider area's light, as a share of the source's long edge.
const BROAD_SIGMA: f64 = 0.0446;
/// The frame's white: this percentile of the light in its lit pixels.
const WHITE_PERCENTILE: f32 = 0.99;

/// Light below this is black: it holds no haze.
pub const BLACK: f32 = 1e-7;
/// The darkest light the surroundings are measured at, relative to the frame's white.
pub const DARKEST: f32 = 1e-4;
/// The haze removed at a pixel is at most this many times its lowest channel. At 1 it flattens detail in haze, whose dark
/// parts have to darken more than the light ones beside them; much above it, a dark field darkens towards a bright sky.
pub const REMOVE_MAX: f32 = 1.1;
/// The haze added at a pixel is at most this many times its own light.
pub const ADD_MAX: f32 = 1.6;
/// What removing haze leaves of a pixel, at least.
pub const KEEP_MIN: f32 = 0.03;

/// How the haze follows its surroundings, for one direction of the slider.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    /// The haze's own light, relative to the frame's white or to the pixel's own light where that is brighter.
    pub light: f32,
    /// Powers of the darkest light close by and of the wider area's light (the pixel's own light has the rest of 1).
    pub close: f32,
    pub broad: f32,
    /// Share of the haze taken from (or added to) every channel alike; the rest scales the colour.
    pub even: f32,
}

/// Raising Dehaze.
pub const REMOVE: Shape = Shape { light: 1.23, close: 0.84, broad: 0.56, even: 0.82 };
/// Lowering Dehaze.
pub const ADD: Shape = Shape { light: 1.03, close: 0.60, broad: 0.56, even: 0.81 };
/// Strength of raising Dehaze to `k` (0..1): `REMOVE_RATE[0] · k − REMOVE_RATE[1] · k²`.
pub const REMOVE_RATE: [f32; 2] = [0.86, 0.13];
/// Strength of lowering it to `−k`: `ADD_RATE[0] · (exp(ADD_RATE[1] · k) − 1)`.
pub const ADD_RATE: [f32; 2] = [0.728, 1.981];

/// The light around a pixel, in linear light: the darkest close by, the wider area's, and the frame's white.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Around {
    close: f32,
    broad: f32,
    white: f32,
}

/// The light around every place of the whole output frame, white-balanced and before exposure, relative to its white.
#[derive(Clone, Debug, PartialEq)]
pub struct AroundMap {
    pub width: usize,
    pub height: usize,
    /// Row by row: the slope and offset that give the darkest light close by from the pixel's own (both in stops from
    /// white), and the wider area's light.
    pub cells: Vec<[f32; 3]>,
    /// The frame's white. 0 for a frame without light, which has no haze to change.
    pub white: f32,
}

impl AroundMap {
    /// The map of `img`, a render of the whole frame at `px_per_long` px per unit of the source's long edge.
    pub(crate) fn measure(img: &Rgb32f, px_per_long: f64) -> Self {
        let (w, h) = (img.width, img.height);
        let none = Self { width: 1, height: 1, cells: vec![[0.0; 3]], white: 0.0 };
        if w == 0 || h == 0 || img.data.len() != w.saturating_mul(h) {
            return none;
        }
        let light = img.map(|c| level_and_low(to_prophoto(c)).map(positive));
        let level = light.map(|c| c[0]);
        // (black pixels hold no haze, and a small lit area on a black background is still lit)
        let mut sorted: Vec<f32> = level.data.iter().copied().filter(|&v| v > BLACK).collect();
        if sorted.is_empty() {
            return none;
        }
        let at = ((WHITE_PERCENTILE * (sorted.len() - 1) as f32) as usize).min(sorted.len() - 1);
        let white = *sorted.select_nth_unstable_by(at, f32::total_cmp).1;
        let px = |share: f64| (share * px_per_long).max(0.5) as f32;
        let r = px(CLOSE_RADIUS).round() as usize;
        let close = gaussian(&max_filter(&min_filter(&light.map(|c| c[1]), r), r), px(CLOSE_SIGMA));
        let (slope, offset) =
            crate::masks::guided_cross_coeffs(&level.map(|v| stops(v, white)), &close.map(|v| stops(v, white)), px(EDGE_SIGMA), EDGE_EPS);
        let broad = gaussian(&level, px(BROAD_SIGMA)).map(|v| v / white);
        // (all three are smooth at the filter's window, so a few cells per window hold them)
        let step = crate::local::guided_fast_step(px(EDGE_SIGMA));
        let (width, height) = (w.div_ceil(step), h.div_ceil(step));
        let [slope, offset, broad] = [&slope, &offset, &broad].map(|p| resize(p, width, height, Filter::Box).data);
        let cells = slope.iter().zip(&offset).zip(&broad).map(|((&a, &b), &c)| [a, b, c.max(0.0)]).collect();
        Self { width, height, cells, white }
    }

    /// The light around a frame-normalised position for a pixel there of `level` after an exposure `gain`.
    fn around(&self, nx: f32, ny: f32, level: f32, gain: f32) -> Around {
        let (x0, x1, fx) = axis(nx, self.width);
        let (y0, y1, fy) = axis(ny, self.height);
        let cell = |x, y: usize| self.cells.get(y.saturating_mul(self.width).saturating_add(x)).copied().unwrap_or([0.0; 3]);
        let (a, b, c, d) = (cell(x0, y0), cell(x1, y0), cell(x0, y1), cell(x1, y1));
        let [slope, offset, broad] = std::array::from_fn(|i| mix(mix(a[i], c[i], fy), mix(b[i], d[i], fy), fx));
        let white = self.white * gain;
        Around { close: white * (slope * stops(level, white) + offset).exp2(), broad: white * broad, white }
    }
}

/// `v` in stops from `white`.
fn stops(v: f32, white: f32) -> f32 {
    (v / white).max(DARKEST).log2()
}

/// A ProPhoto colour's level (the mean of its channels) and its lowest channel.
fn level_and_low(c: [f32; 3]) -> [f32; 2] {
    [(c[0] + c[1] + c[2]) / 3.0, min_channel(c)]
}

/// The strength of Dehaze at `amount`: positive removes haze, negative adds it.
fn strength(amount: f32) -> f32 {
    let k = amount.abs().min(1.0);
    if amount >= 0.0 { k * (REMOVE_RATE[0] - REMOVE_RATE[1] * k) } else { -ADD_RATE[0] * ((ADD_RATE[1] * k).exp() - 1.0) }
}

/// Parameters shared by the pixels of one render.
pub(crate) struct Render<'a> {
    map: &'a AroundMap,
    gain: f32,
    knee: f32,
}

impl<'a> Render<'a> {
    pub(crate) fn new(map: &'a AroundMap, gain: f32, knee: f32) -> Self {
        Self { map, gain, knee }
    }

    /// Returns the pixel with haze removed. Negative amounts take and return compressed light, in surroundings
    /// compressed the same way.
    pub(crate) fn apply(&self, color: [f32; 3], k: f32, nx: f32, ny: f32, shoulder: f32) -> [f32; 3] {
        let mut around = self.map.around(nx, ny, level_and_low(to_prophoto(color))[0], self.gain);
        let mut input = color;
        if k < 0.0 {
            input = color.map(|v| v * shoulder);
            let Around { close, broad, white } = around;
            let [close, broad, white] = [close, broad, white].map(|v| v * exposure_scale([v; 3], self.gain, self.knee));
            around = Around { close, broad, white };
        }
        let out = dehaze(input, around, k);
        if out.iter().all(|v| v.is_finite()) { out } else { input }
    }
}

fn dehaze(c: [f32; 3], around: Around, amount: f32) -> [f32; 3] {
    let p = to_prophoto(c);
    let [level, low] = level_and_low(p);
    if !(level > BLACK && around.white > BLACK) {
        return c;
    }
    let shape = if amount > 0.0 { REMOVE } else { ADD };
    let omega = strength(amount);
    // the haze relative to the pixel's own light
    let haze = (around.close.max(BLACK) / level).powf(shape.close) * (around.broad.max(BLACK) / level).powf(shape.broad);
    let haze = haze.min(if amount > 0.0 { (REMOVE_MAX * low / level).max(0.0) } else { ADD_MAX });
    let scaled = (1.0 - omega * haze).max(KEEP_MIN);
    let taken = omega * haze * level;
    // A pixel brighter than the frame's white is its own white: a small bright area keeps its detail instead of being
    // stretched flat. At full strength this leaves the divisor above 0.34 (`REMOVE_MAX`, `REMOVE_RATE` and `REMOVE.light`).
    let stretch = 1.0 - taken / (shape.light * around.white.max(level));
    let out = p.map(|v| ((1.0 - shape.even) * v * scaled + shape.even * (v - taken)).max(KEEP_MIN * v) / stretch);
    from_prophoto(out).map(|v| v.max(0.0))
}

/// Linear Rec.2020 to linear ProPhoto and back, built once.
fn matrices() -> &'static ([[f32; 3]; 3], [[f32; 3]; 3]) {
    static M: std::sync::OnceLock<([[f32; 3]; 3], [[f32; 3]; 3])> = std::sync::OnceLock::new();
    M.get_or_init(crate::light_v3::prophoto_matrices)
}

fn to_prophoto(c: [f32; 3]) -> [f32; 3] {
    mul3(&matrices().0, c)
}

fn from_prophoto(c: [f32; 3]) -> [f32; 3] {
    mul3(&matrices().1, c)
}
