//! Process V46 Clarity: two operations that share a slider, both computed on the picture as it
//! renders at neutral sliders, before Exposure, and applied to the scene light as one gain for all three channels.
//!
//! - **Negative** blends each pixel in linear light towards a Gaussian blur of the picture, by an amount that depends
//!   on the pixel's own lightness.
//! - **Positive** adds edge-aware detail at every size (the local Laplacian filter: Paris, Hasinoff and Kautz,
//!   SIGGRAPH 2011; sampled reference tones as in Aubry et al., ACM TOG 2014), measured against the picture's tonal
//!   range; pushes tones away from the picture's mean; and takes off again what the detail did to its lightest and
//!   darkest places.
//!
//! Both need the whole, uncropped photo: its long edge sets every size, and its tones set the range and the mean. So
//! everything but the pixel's own tone comes from one [`ClarityMap`], measured on a small render of the uncropped
//! frame and read in the photo's coordinates. A crop, a zoomed window, a preview and an export read the same map, and
//! the CPU and the GPU both do. The rules and their numbers come from a behaviour specification written from
//! measurements of exported pictures.
//!
//! **How the finest detail gets full resolution.** Level 0 of a local Laplacian pyramid is `f(e − g) − blur(f(e − g))`
//! for a remapping `f` and the reference tone `g = e(p)`, the pixel's own. The blurred half is smooth in place and in
//! tone, so the map keeps it for [`TONES`] reference tones ("surrounds"), and each output pixel reads it at its own
//! full-resolution tone. Detail finer than the map is then strengthened like the finest level's.

use std::sync::{Arc, Mutex, Weak};

use lightcraft_develop::{DevelopSettings, Process, Spot};
use lightcraft_geom::{CropGeometry, Point};
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Plane, Rgb32f, par_join, par_rows};

use crate::geometry::Frame;
use crate::local::log_lum;
use crate::tone::GREY;
use crate::{SourceInfo, Src};

/// Long edge (px) of the whole-frame render the map is measured on. The pyramid's levels count from this size.
const EDGE: usize = 512;
/// Laplacian levels; what is coarser than the last adds nothing.
const LEVELS: usize = 8;
/// The finest levels, which only strengthen: the coarser ones also reduce large differences ([`BROAD`]).
const FINE_LEVELS: usize = 2;
/// Reference tones, evenly spaced from the darkest to the lightest pixel of the map.
pub const TONES: usize = 16;
/// Values per map pixel: the coarse levels' detail (stops of tone), the blurred rendered light, the surrounds.
pub const STRIDE: usize = TONES + 2;
/// Cells along the long edge whose means say what the lightest and the darkest place are.
const CELLS: usize = 64;
/// Smallest range of tones (stops) the rule divides by.
const MIN_ROOM: f32 = 0.05;
/// A picture whose tones span less than this (stops) has one tone: Clarity leaves it alone.
const ONE_TONE: f32 = 1e-3;

/// Strength of differences small against the picture's range.
pub const DETAIL: f32 = 0.82;
/// Width of "small", as a share of the range.
pub const WIDTH: f32 = 0.35;
/// How much the coarser levels reduce large differences.
pub const BROAD: f32 = 0.40;
/// A difference counts up to this share of the range.
pub const FAR: f32 = 0.8;
/// Push of the tones below the mean, as a share of their distance to it.
pub const DOWN: f32 = 0.28;
/// Push of the tones above the mean, strongest a quarter of the way to the lightest place.
pub const UP: f32 = 0.24;
/// Lift of all tones but the lightest, per stop of the tones' standard deviation.
pub const SPREAD: f32 = 0.13;
/// How far the light end is held by the result's lightest place, not the picture's.
const HOLD_RESULT: f32 = 0.41;
/// How close to the lightest and to the darkest place (share of the range) a cell counts as nearly as light or dark.
/// One cell alone would decide by chance between places that are almost equally dark.
const HOLD_NEAR: (f32, f32) = (0.01, 0.03);

/// Sigma of negative Clarity's blur, as a share of the long edge.
const BLUR: f32 = 0.0142;
/// Negative Clarity's weight at L* 0, 10, …, 100 of the pixel itself.
pub const WEIGHTS: [f32; 11] = [0.0, 0.01, 0.08, 0.23, 0.44, 0.70, 0.74, 0.76, 0.63, 0.51, 0.03];
/// Share of −100's change at −50. Between the measured −50 and −100 and 0 the amount follows the parabola through them.
const HALF: f32 = 0.58;
/// Bend of that parabola: `a · (1 + BEND · (1 − a))`.
pub const BEND: f32 = 4.0 * HALF - 2.0;

/// Tones are `log2(X / GREY + FLOOR)`: black sits at −9.
pub const FLOOR: f32 = 1.0 / 512.0;
/// Bend of the tone scale of a rendered picture: `X = −ln(1 − Y·(1 − e^−SHOULDER)) / SHOULDER`.
pub const SHOULDER: f32 = 3.0;
/// The tone scale of a developed raw: `X = RAW_TOE · Y / (1 − (1 − RAW_TOE) · Y)`.
pub const RAW_TOE: f32 = 0.1;
/// Largest gain in stops, either way: black keeps its order instead of collapsing to zero.
pub const MAX_STOPS: f32 = 4.0;

/// Entries of each curve table.
pub const CURVE_N: usize = 1024;
/// Scene log luminance (stops from middle grey, as [`log_lum`]) the tables cover.
pub const CURVE_EV: (f32, f32) = (-14.0, 10.0);
/// Least and largest slope of rendered light over scene light (stops per stop). The tone curve itself flattens where
/// it rolls off into white and drops where it reaches black; held to these slopes it can be turned round, so
/// highlights Exposure can still bring back, and deep shadows it can lift, keep their gradation.
const SLOPES: (f32, f32) = (0.1, 3.0);

/// The scene light of a pixel and the light it renders to at neutral sliders, both in stops from middle grey.
#[derive(Clone, Debug, PartialEq)]
pub struct NeutralCurve {
    /// Rendered light (log2, not relative to grey) over [`CURVE_EV`].
    pub light: Vec<f32>,
    /// Scene light (stops from grey), evenly spaced from the first to the last entry of `light`.
    pub scene: Vec<f32>,
    /// The picture is a developed raw: its tones are on the raws' scale ([`RAW_TOE`]).
    pub raw: bool,
}

impl NeutralCurve {
    /// The curve `s` and `info` render with, all sliders at 0. A rendered source (JPEG, PNG, TIFF) is its own picture.
    fn new(s: &DevelopSettings, info: &SourceInfo) -> Self {
        let neutral = DevelopSettings { process: s.process, ..Default::default() };
        if let Some(tone) = crate::proraw::active(s, info) {
            let map = crate::proraw::ProRawMap::new(tone, 0.0, 0.0, 0.0, 0.0, false, 1.0);
            return Self::of(true, |y| map.apply_context(y));
        }
        if !info.raw {
            return Self::of(false, |y| y);
        }
        let tone = crate::finish::base_tone(&neutral, info, 1.0);
        Self::of(true, |y| tone.apply(y))
    }

    fn of(raw: bool, tone: impl Fn(f32) -> f32) -> Self {
        let n = CURVE_N;
        let step = (CURVE_EV.1 - CURVE_EV.0) / (n - 1) as f32;
        let at = |i: usize| tone(GREY * (CURVE_EV.0 + step * i as f32).exp2()).max(1e-12).log2();
        // outwards from middle grey, so that the slope limits move only the ends
        let mid = ((-CURVE_EV.0 / step) as usize).min(n - 1);
        let mut light: Vec<f32> = (0..n).map(at).collect();
        let limit = |d: f32| d.clamp(SLOPES.0 * step, SLOPES.1 * step);
        let truth = light.clone();
        for i in mid + 1..n {
            light[i] = light[i - 1] + limit(truth[i] - truth[i - 1]);
        }
        for i in (0..mid).rev() {
            light[i] = light[i + 1] - limit(truth[i + 1] - truth[i]);
        }
        let (lo, hi) = (light[0], light[n - 1]);
        let mut j = 0;
        let scene = (0..n)
            .map(|k| {
                let v = lo + (hi - lo) * k as f32 / (n - 1) as f32;
                while j + 2 < n && light[j + 1] < v {
                    j += 1;
                }
                let f = ((v - light[j]) / (light[j + 1] - light[j])).clamp(0.0, 1.0);
                CURVE_EV.0 + step * (j as f32 + f)
            })
            .collect();
        Self { light, scene, raw }
    }

    /// Log2 of the light a pixel renders to, from its scene log luminance.
    fn light(&self, ev: f32) -> f32 {
        table(&self.light, CURVE_EV, ev)
    }

    /// The scene log luminance that renders to log2 light `light`.
    fn scene(&self, light: f32) -> f32 {
        table(&self.scene, self.range(), light)
    }

    /// The range of rendered light (log2) `scene` covers.
    pub fn range(&self) -> (f32, f32) {
        (self.light[0], self.light[CURVE_N - 1])
    }

    /// The tone (stops) of rendered light `y`, 0..1.
    fn tone(&self, y: f32) -> f32 {
        let x = if self.raw { RAW_TOE * y / (1.0 - (1.0 - RAW_TOE) * y) } else { -(1.0 - y * shoulder_top()).ln() / SHOULDER };
        (x / GREY + FLOOR).log2()
    }

    /// The rendered light of tone `e`; the inverse of [`Self::tone`], 0 for a tone below black.
    fn untone(&self, e: f32) -> f32 {
        let x = (GREY * (e.exp2() - FLOOR)).max(0.0);
        if self.raw { x / (RAW_TOE + (1.0 - RAW_TOE) * x) } else { (1.0 - (-SHOULDER * x).exp()) / shoulder_top() }
    }
}

/// `1 − e^−`[`SHOULDER`].
pub fn shoulder_top() -> f32 {
    1.0 - (-SHOULDER).exp()
}

fn table(t: &[f32], (lo, hi): (f32, f32), v: f32) -> f32 {
    let last = t.len() - 1;
    let f = ((v - lo) / (hi - lo)).clamp(0.0, 1.0) * last as f32;
    let i = (f as usize).min(last - 1);
    mix(t[i], t[i + 1], f - i as f32)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// What the remapping adds to a tone `d` stops from the reference tone, in a picture whose tones span `range`.
#[inline]
fn amplify(d: f32, range: f32, fine: bool) -> f32 {
    let q = (d.abs() / range).min(FAR);
    let n = (-(q / WIDTH) * (q / WIDTH)).exp();
    let k = if fine { DETAIL * n } else { DETAIL * n - BROAD * (1.0 - n) };
    // (`k` is negative for large differences of the coarser levels)
    k * (q * range).copysign(d)
}

/// The picture's tones, in stops of [`NeutralCurve::tone`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// The darkest and the lightest cell.
    pub dark: f32,
    pub light: f32,
    /// `light − dark`.
    pub range: f32,
    pub mean: f32,
    /// Standard deviation.
    pub spread: f32,
    /// `light − mean` and `mean − dark`.
    pub room_up: f32,
    pub room_down: f32,
    /// What the detail does to the lightest and the darkest place, taken off again there.
    pub hold_light: f32,
    pub hold_dark: f32,
}

impl Stats {
    /// The change of tone `e` that doesn't depend on its place.
    fn curve(&self, e: f32) -> f32 {
        let d = e - self.mean;
        let u = (d / self.room_up).clamp(0.0, 1.0);
        let w = (-d / self.room_down).clamp(0.0, 1.0);
        let x = ((e - self.dark) / self.range).clamp(0.0, 1.0);
        let v = 1.0 - u;
        DOWN * d.min(0.0) + UP * self.room_up * u * v * v * v + SPREAD * self.spread * (1.0 - x) - self.hold_light * u - self.hold_dark * w
    }
}

/// Everything Clarity needs besides a pixel's own tone, measured on the whole uncropped photo.
#[derive(Clone, Debug, PartialEq)]
pub struct ClarityMap {
    pub width: usize,
    pub height: usize,
    /// [`STRIDE`] values per pixel.
    pub cells: Vec<f32>,
    pub curve: NeutralCurve,
    pub stats: Stats,
    /// The first reference tone and the step between them.
    pub tone0: f32,
    pub tone_step: f32,
}

impl ClarityMap {
    /// Measure `ev`, the scene log luminance of the whole photo at [`EDGE`]. `valid`: the pixels that show the photo
    /// (a lens or perspective correction leaves blank corners), all when `None`. `None` for a picture of one tone.
    fn build(mut ev: Plane, valid: Option<&[bool]>, curve: NeutralCurve) -> Option<Self> {
        let (w, h) = (ev.width, ev.height);
        if w == 0 || h == 0 {
            return None;
        }
        if let Some(valid) = valid {
            if !valid.contains(&true) {
                return None;
            }
            fill(&mut ev, valid);
        }
        let shown = |i: usize| valid.is_none_or(|v| v[i]);
        let light = ev.map(|l| curve.light(l).exp2().min(1.0));
        let e = light.map(|y| curve.tone(y));

        let (mut lo, mut hi, mut sum, mut squares, mut count) = (f32::MAX, f32::MIN, 0.0f64, 0.0f64, 0.0f64);
        for (_, &v) in e.data.iter().enumerate().filter(|(i, _)| shown(*i)) {
            (lo, hi) = (lo.min(v), hi.max(v));
            sum += f64::from(v);
            squares += f64::from(v) * f64::from(v);
            count += 1.0;
        }
        if hi - lo < ONE_TONE {
            return None;
        }
        let mean = sum / count;
        let spread = (squares / count - mean * mean).max(0.0).sqrt() as f32;
        let mean = mean as f32;
        let tones = cell_means(&e, &shown);
        let (dark, light_cell) = tones.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        let range = (light_cell - dark).max(MIN_ROOM);
        let step = (hi - lo) / (TONES - 1) as f32;

        let ((coarse, surrounds), blurred) = par_join(|| laplacian(&e, range, lo, step), || blur_mirrored(&light, BLUR * w.max(h) as f32));

        let mut cells = vec![0.0; w * h * STRIDE];
        par_rows(&mut cells, w * STRIDE, |y, row| {
            for (x, cell) in row.as_chunks_mut::<STRIDE>().0.iter_mut().enumerate() {
                let i = y * w + x;
                cell[0] = coarse.data[i];
                cell[1] = blurred.data[i];
                for (v, s) in cell[2..].iter_mut().zip(&surrounds) {
                    *v = s.data[i];
                }
            }
        });
        let mut map = Self {
            width: w,
            height: h,
            cells,
            curve,
            stats: Stats {
                dark,
                light: light_cell,
                range,
                mean,
                spread,
                room_up: (light_cell - mean).max(MIN_ROOM),
                room_down: (mean - dark).max(MIN_ROOM),
                hold_light: 0.0,
                hold_dark: 0.0,
            },
            tone0: lo,
            tone_step: step,
        };
        let detail = Plane { width: w, height: h, data: (0..w * h).map(|i| map.detail(e.data[i], |k| map.cells[i * STRIDE + k])).collect() };
        let details = cell_means(&detail, &shown);
        // the detail's mean over the cells whose tone is near `end` (which itself weighs 1)
        let near = |end: f32, width: f32| {
            let (total, weights) = tones.iter().zip(&details).fold((0.0, 0.0), |(total, weights), (&tone, &d)| {
                let weight = (-(tone - end).abs() / (width * range)).exp();
                (total + weight * d, weights + weight)
            });
            total / weights
        };
        let top = tones.iter().zip(&details).fold(f32::MIN, |top, (&tone, &d)| top.max(tone + d));
        map.stats.hold_light = mix(near(light_cell, HOLD_NEAR.0), top - light_cell, HOLD_RESULT);
        map.stats.hold_dark = near(dark, HOLD_NEAR.1);
        Some(map)
    }

    /// The edge-aware detail (stops) of a pixel of tone `e`, from its place in the map (`cell`: value `k` there).
    #[inline]
    fn detail(&self, e: f32, cell: impl Fn(usize) -> f32) -> f32 {
        let f = ((e - self.tone0) / self.tone_step).clamp(0.0, (TONES - 1) as f32);
        let i = (f as usize).min(TONES - 2);
        let at = |i: usize| amplify(e - (self.tone0 + self.tone_step * i as f32), self.stats.range, true) - cell(2 + i);
        cell(0) + mix(at(i), at(i + 1), f - i as f32)
    }

    /// The gain in stops that `amount` (−1..1; more counts as that) gives a pixel of scene log luminance `ev` at `n`,
    /// its place in the uncropped photo (0..1).
    #[inline]
    pub fn stops(&self, ev: f32, n: (f32, f32), amount: f32) -> f32 {
        let amount = amount.clamp(-1.0, 1.0);
        if amount == 0.0 || !amount.is_finite() {
            return 0.0;
        }
        let (x0, x1, fx) = axis(n.0, self.width);
        let (y0, y1, fy) = axis(n.1, self.height);
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| (y * self.width + x) * STRIDE);
        let cell = |k: usize| {
            let at = |c: usize| self.cells[corners[c] + k];
            mix(mix(at(0), at(1), fx), mix(at(2), at(3), fx), fy)
        };
        let light = self.curve.light(ev);
        let y = light.exp2().min(1.0);
        let to = if amount > 0.0 {
            let e = self.curve.tone(y);
            self.curve.untone(e + amount * (self.detail(e, cell) + self.stats.curve(e)))
        } else {
            let a = -amount;
            y + a * (1.0 + BEND * (1.0 - a)) * weight(y) * (cell(1) - y)
        };
        let to = light + (to / y).max(1e-6).log2();
        // (both through the table, so its rounding cancels and no change is exactly none)
        (self.curve.scene(to) - self.curve.scene(light)).clamp(-MAX_STOPS, MAX_STOPS)
    }

    /// Bytes occupied by this map.
    fn bytes(&self) -> usize {
        (self.cells.len() + self.curve.light.len() + self.curve.scene.len()) * size_of::<f32>() + size_of::<Self>()
    }
}

/// How far negative Clarity blends a pixel of rendered light `y` (0..1) at −100.
fn weight(y: f32) -> f32 {
    let l = if y > 216.0 / 24389.0 { 116.0 * y.cbrt() - 16.0 } else { y * 24389.0 / 27.0 };
    table(&WEIGHTS, (0.0, 100.0), l)
}

/// The map pixels either side of place `n` (0..1) on an axis of `len` pixels, and how far it is between them.
fn axis(n: f32, len: usize) -> (usize, usize, f32) {
    let last = len - 1;
    let p = if n.is_finite() { (n * len as f32 - 0.5).clamp(0.0, last as f32) } else { 0.0 };
    let i = p as usize;
    (i, (i + 1).min(last), p - i as f32)
}

/// The mean of `p` over each square cell of 1/[`CELLS`] of the long edge, over its `shown` pixels.
/// Cells that show less than a quarter are left out, unless all do.
fn cell_means(p: &Plane, shown: &impl Fn(usize) -> bool) -> Vec<f32> {
    let side = p.width.max(p.height).div_ceil(CELLS);
    let (cw, ch) = (p.width.div_ceil(side), p.height.div_ceil(side));
    let mut sums = vec![(0usize, 0.0f64); cw * ch];
    for (i, &v) in p.data.iter().enumerate().filter(|(i, _)| shown(*i)) {
        let c = &mut sums[i / p.width / side * cw + i % p.width / side];
        c.0 += 1;
        c.1 += f64::from(v);
    }
    let least = if sums.iter().any(|c| c.0 * 4 >= side * side) { (side * side).div_ceil(4) } else { 1 };
    sums.into_iter().filter(|c| c.0 >= least).map(|(n, sum)| (sum / n as f64) as f32).collect()
}

/// `i` reflected into `0..n`, the edge repeated.
fn mirror(i: isize, n: usize) -> usize {
    let period = 2 * n as isize;
    let i = i.rem_euclid(period);
    (if i < n as isize { i } else { period - 1 - i }) as usize
}

/// A Gaussian blur with the picture mirrored at its edges.
fn blur_mirrored(p: &Plane, sigma: f32) -> Plane {
    let radius = (3.5 * sigma).ceil() as isize;
    let taps: Vec<f32> = (-radius..=radius).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let total: f32 = taps.iter().sum();
    let rows = |p: &Plane| {
        let mut out = Plane::new(p.width, p.height);
        par_rows(&mut out.data, p.width, |y, row| {
            let from = p.row(y);
            for (x, v) in row.iter_mut().enumerate() {
                let sum: f32 = taps.iter().zip(-radius..).map(|(t, i)| t * from[mirror(x as isize + i, from.len())]).sum();
                *v = sum / total;
            }
        });
        out
    };
    rows(&rows(p).transpose()).transpose()
}

/// Half the size: the 5-tap binomial, then every second pixel (Burt and Adelson, 1983).
fn down(p: &Plane) -> Plane {
    let rows = |p: &Plane| {
        Plane::from_fn(p.width.div_ceil(2), p.height, |x, y| {
            let row = p.row(y);
            let at = |i: isize| row[mirror(2 * x as isize + i, row.len())];
            (6.0 * at(0) + 4.0 * (at(-1) + at(1)) + at(-2) + at(2)) / 16.0
        })
    };
    rows(&rows(p).transpose()).transpose()
}

/// Twice the size, `w × h`: [`down`]'s counterpart.
fn up(p: &Plane, w: usize, h: usize) -> Plane {
    let rows = |p: &Plane, w: usize| {
        Plane::from_fn(w, p.height, |x, y| {
            let row = p.row(y);
            let at = |i: usize| row[i.min(row.len() - 1)];
            let i = x / 2;
            if x % 2 == 0 { (at(i.saturating_sub(1)) + 6.0 * at(i) + at(i + 1)) / 8.0 } else { (at(i) + at(i + 1)) / 2.0 }
        })
    };
    rows(&rows(p, w).transpose(), h).transpose()
}

/// Replace the pixels that show nothing by what surrounds them, coarse to fine.
fn fill(p: &mut Plane, valid: &[bool]) {
    let known = Plane { width: p.width, height: p.height, data: valid.iter().map(|v| f32::from(u8::from(*v))).collect() };
    let mut levels = vec![(p.zip_map(&known, |v, k| v * k), known)];
    while let Some((v, k)) = levels.last()
        && v.width.max(v.height) > 1
    {
        let next = (down(v), down(k));
        levels.push(next);
    }
    let mut from: Option<Plane> = None;
    for (v, k) in levels.iter().rev() {
        let below = from.map(|f| up(&f, v.width, v.height));
        let mut out = v.clone();
        for (i, (o, k)) in out.data.iter_mut().zip(&k.data).enumerate() {
            let around = below.as_ref().map_or(0.0, |b| b.data[i]);
            *o = if *k > 1e-4 { mix(around, *o / k, k.min(1.0)) } else { around };
        }
        from = Some(out);
    }
    if let Some(filled) = from {
        for ((v, f), _) in p.data.iter_mut().zip(filled.data).zip(valid).filter(|(_, valid)| !**valid) {
            *v = f;
        }
    }
}

/// The local Laplacian detail of tones `e`: its levels from the second on, collapsed at full size, and the finest
/// level's surround for each reference tone `lo + k · step` (see the module docs).
fn laplacian(e: &Plane, range: f32, lo: f32, step: f32) -> (Plane, Vec<Plane>) {
    let mut own = vec![e.clone()];
    for l in 0..LEVELS {
        let next = down(&own[l]);
        own.push(next);
    }
    // one reference tone's surround, and its share of each level (none for level 0)
    type Slice = (Plane, Vec<Plane>);
    let mut slices: Vec<Option<Slice>> = vec![None; TONES];
    par_rows(&mut slices, 1, |k, out| {
        let g = lo + step * k as f32;
        let near = |l: usize, i: usize| (1.0 - ((own[l].data[i] - g) / step).abs()).max(0.0);
        let mut surround = None;
        let mut levels = Vec::with_capacity(LEVELS - 1);
        let mut pyramid = |fine: bool, from: usize, to: usize| {
            let mut here = e.map(|v| amplify(v - g, range, fine));
            for l in 0..to {
                let below = down(&here);
                let wide = up(&below, here.width, here.height);
                if l == 0 && fine {
                    surround = Some(wide);
                } else if l >= from {
                    levels.push(Plane {
                        width: here.width,
                        height: here.height,
                        data: here.data.iter().zip(&wide.data).enumerate().map(|(i, (a, b))| (a - b) * near(l, i)).collect(),
                    });
                }
                here = below;
            }
        };
        pyramid(true, 1, FINE_LEVELS);
        pyramid(false, FINE_LEVELS, LEVELS);
        out[0] = surround.map(|s| (s, levels));
    });
    let slices: Vec<Slice> = slices.into_iter().flatten().collect();
    let mut coarse = Plane::new(own[LEVELS].width, own[LEVELS].height);
    for l in (1..LEVELS).rev() {
        coarse = up(&coarse, own[l].width, own[l].height);
        for (_, levels) in &slices {
            for (v, d) in coarse.data.iter_mut().zip(&levels[l - 1].data) {
                *v += d;
            }
        }
    }
    (up(&coarse, e.width, e.height), slices.into_iter().map(|(s, _)| s).collect())
}

/// Whether the settings select this Clarity (else each process's own, [`crate::local::PlaneSigmas::clarity`]).
pub(crate) fn active(s: &DevelopSettings) -> bool {
    s.process.process() >= Process::V46
}

/// Whether global or local Clarity needs a map.
pub(crate) fn wanted(s: &DevelopSettings) -> bool {
    let nonzero = |v: f64| v.is_finite() && v != 0.0;
    active(s)
        && ((s.section_enabled("effects") && nonzero(s.effects.clarity))
            || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && nonzero(m.adjust.clarity)))
}

/// Maximum number of maps kept by the cache.
const CACHE_KEEP: usize = 4;

struct CacheEntry {
    key: u64,
    /// The picture it was measured on. While this exists no other picture can have its address, and `Arc::make_mut`
    /// moves an edited one to a new address.
    source: Weak<Rgb32f>,
    local_tone: Option<Weak<crate::local_tone::LocalTone>>,
    map: Option<Arc<ClarityMap>>,
}

static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());

fn cache() -> std::sync::MutexGuard<'static, Vec<CacheEntry>> {
    CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Bytes occupied by cached maps.
pub fn cache_bytes() -> usize {
    cache().iter().filter_map(|e| e.map.as_ref()).map(|m| m.bytes()).sum()
}

/// Drop cached maps.
pub fn clear_cache() {
    cache().clear();
}

/// The map of the photo `frame` shows (part of), measured or reused. Slider amounts, Exposure and the crop are
/// independent of it; lens corrections, perspective, white balance, what runs before them, `spots` and the corrected eyes
/// are part of its key. `spots`: the photo's as saved, not with the sources a window picks, so that a window and the
/// whole picture share a map.
/// Only a shared source's map is reused: nothing tells whether a borrowed one was edited since.
pub(crate) fn for_frame(source: &Src<'_>, info: &SourceInfo, s: &DevelopSettings, spots: &[Spot], frame: &Frame) -> Option<Arc<ClarityMap>> {
    let src = source.image();
    if src.data.is_empty() || src.width == 0 || src.height == 0 {
        return None;
    }
    // The uncropped, unturned photo, whose pixels are the normalized coordinates `Frame::out_to_norm` gives. Plain
    // averages: overshoot at hard edges would be read as tones the picture doesn't have, and a wider filter softens them.
    let frame = Frame { crop: CropGeometry::default(), flip_h: false, flip_v: false, view: None, downscale: Filter::Box, ..frame.clone() };
    let (w, h) = frame.fit(EDGE, EDGE);
    let curve = NeutralCurve::new(s, info);
    let local_tone = info.local_tone.as_ref().filter(|_| crate::local_tone::enabled(info, s));
    let wb = crate::local::wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits)));
    let negative = crate::negative::enabled(s).then(|| format!("{:?}", s.negative));
    let tones: Vec<u32> = curve.light.iter().map(|v| v.to_bits()).collect();
    let repairs = (!spots.is_empty() || !s.red_eye.is_empty()).then(|| format!("{spots:?} {:?}", s.red_eye));
    let key = crate::hash_of((format!("{frame:?}"), (w, h), wb, negative, (tones, curve.raw), s.process.process(), repairs));
    let shared = source.shared();
    let find = |entries: &[CacheEntry], of: &Arc<Rgb32f>| {
        entries.iter().position(|e| {
            e.key == key && e.source.as_ptr() == Arc::as_ptr(of) && e.local_tone.as_ref().map(Weak::as_ptr) == local_tone.map(Arc::as_ptr)
        })
    };
    if let Some(of) = shared {
        let mut entries = cache();
        if let Some(i) = find(&entries, of) {
            let e = entries.remove(i);
            let map = e.map.clone();
            entries.push(e);
            return map;
        }
    }
    let map = crate::timed("clarity map", || {
        let mut proxy = crate::timed("clarity map sampling", || frame.sample(src, w, h));
        crate::negative::apply_in(&mut proxy, s, Some(&frame));
        crate::local_tone::apply_in(&mut proxy, info, s, &frame);
        crate::local::white_balance(&mut proxy, info, s);
        // what a repair removed must not come back through the blur
        let ppl = frame.px_per_long(w);
        crate::spots::apply(&mut proxy, spots, &frame, ppl, crate::spots::HealMethod::of(s));
        crate::redeye::apply(&mut proxy, &crate::redeye::resolve(src, s, &frame, w, h, ppl));
        let valid = shown(&frame, w, h);
        ClarityMap::build(proxy.map(log_lum), valid.as_deref(), curve).map(Arc::new)
    });
    let Some(of) = shared else { return map };
    let mut entries = cache();
    if let Some(i) = find(&entries, of) {
        entries.remove(i);
    }
    // (a picture that is gone can't be asked for again)
    entries.retain(|e| e.source.strong_count() > 0);
    entries.push(CacheEntry { key, source: Arc::downgrade(of), local_tone: local_tone.map(Arc::downgrade), map: map.clone() });
    if entries.len() > CACHE_KEEP {
        entries.remove(0);
    }
    map
}

/// Which pixels of the whole photo at `w × h` a lens or perspective correction fills from the source, a map pixel in
/// from its edges; `None` when it moves none.
fn shown(frame: &Frame, w: usize, h: usize) -> Option<Vec<bool>> {
    let warp = frame.warp.as_ref().filter(|w| w.moves_pixels())?;
    let to_oriented = frame.out_to_oriented(w, h);
    let margin = frame.ow.max(frame.oh) / w.max(h) as f64;
    Some(
        (0..w * h)
            .map(|i| {
                let p = warp.to_source(to_oriented.apply(Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5)), 1);
                (margin * 0.5..=frame.ow - margin * 0.5).contains(&p.x) && (margin * 0.5..=frame.oh - margin * 0.5).contains(&p.y)
            })
            .collect(),
    )
}
