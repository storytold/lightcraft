//! Process V57's Texture: each place is compared with the neighbours within reach, one by one, and what it stands out
//! by is strengthened or softened. A neighbour far off in brightness counts for little, so detail beside a strong edge
//! changes and the edge itself hardly does. `docs/texture.md` has the rule.
//!
//! The reach is a fixed number of pixels of the photo as shot, so an export of any size, a preview and a zoomed view
//! show the same Texture on the same detail. Up to V53 it was a share of the picture's long edge.
//!
//! The rule's numbers were tuned against single-slider measurements of Lightroom 10.1 (not Classic) recorded
//! in a behaviour specification; none of the measurements are in this repository.

use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::blur::{gauss_taps, gaussian_taps};
use lightcraft_raster::{Image, Plane, par_rows};

/// The reach: the sigma of the Gaussian that weighs the neighbours, in pixels of the photo as shot.
pub const SIGMA: f64 = 13.8;

/// The difference in brightness (stops) at which a neighbour counts for half of its difference. It counts for less
/// and less past it.
pub const ALIKE: f32 = 1.15;

/// The strength at a small `t` = slider / 100, and how much it eases off by ±100: `a · t / (1 + b · |t|)`, in stops per
/// stop a place stands out by.
pub const RAISED: [f32; 2] = [1.345, 0.72];
pub const LOWERED: [f32; 2] = [1.015, 0.522];

/// The brightnesses [`own`] is worked out at: [`LEVELS`] of them from [`LOWEST`] (stops from middle grey) up,
/// [`PER_STOP`] to a stop. Pixels between two of them read between their results, at most 0.01 stops off. Pixels
/// outside them count as the first or the last.
pub const LOWEST: f32 = -12.0;
pub const PER_STOP: f32 = 4.0;
pub const LEVELS: usize = 80;

/// Levels worked out in one pass over the picture.
const LANES: usize = 4;

/// The widest cell (px a side). A graphics card adds up each cell in one go, which has a time limit.
const WIDEST: usize = 64;

/// Whether `s` renders with this Texture.
pub fn active(s: &DevelopSettings) -> bool {
    s.process.process() >= Process::V57
}

/// The reach (output px) when `s` has Texture set, globally or on a mask that shows. `px_per_long`: output px along
/// the photo's long edge, which has `native_long` px in the photo as shot.
pub fn sigma(s: &DevelopSettings, px_per_long: f64, native_long: f64) -> Option<f32> {
    let local = || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.adjust.texture != 0.0);
    (active(s) && (s.effects.texture != 0.0 || local())).then(|| (SIGMA * px_per_long / native_long.max(1.0)) as f32)
}

/// Stops of gain per stop a place stands out by, at `t` = slider / 100: the photo's and its masks' added up and held
/// to ±1.
#[inline]
pub fn strength(t: f32) -> f32 {
    let t = t.clamp(-1.0, 1.0);
    let [a, b] = if t < 0.0 { LOWERED } else { RAISED };
    a * t / (1.0 + b * t.abs())
}

/// What a neighbour `d` stops darker adds to what a place stands out by, before its weight.
#[inline]
fn counted(d: f32) -> f32 {
    d / (1.0 + d * d * (1.0 / (ALIKE * ALIKE)))
}

/// The neighbours in a `w × h` picture are added up in cells of this many pixels a side, and those blurred with these
/// taps: the reach `sigma` px less what adding up into cells and reading between them already spread.
///
/// A crop a hair wide shown to fit asks for a reach of millions of pixels, infinite for a crop of no size. It is held to
/// twice the picture's long side, as the other blurs' are (`lightcraft_raster::blur::radii_for`), and [`gauss_taps`] holds
/// it to 64 of the widest cells, 4096 px. Only a part of the photo under 14 px wide, shown over 4096 px wide, asks for more.
pub fn cells(sigma: f32, w: usize, h: usize) -> (usize, Vec<f32>) {
    let sigma = sigma.min(2.0 * w.max(h) as f32);
    let s = ((sigma / 2.0) as usize).clamp(1, WIDEST);
    let spread = (s * s - 1) as f32 / 3.0;
    (s, gauss_taps((sigma * sigma - spread).max(0.0).sqrt() / s as f32))
}

/// What each pixel of log luminance `log_l` stands out by from its neighbours within `sigma` px (stops):
/// the sum of [`counted`] over all of them, by a Gaussian weight.
///
/// Adding them up for every pixel would take thousands of steps each. The sum depends on the pixel's own brightness
/// and on where it is, and changes slowly with both: so it is made for [`LEVELS`] brightnesses in turn, each a blur of
/// a small picture, and read between those. The GPU renderer does the same (`texture.wgsl`).
pub fn own(log_l: &Plane, sigma: f32) -> Plane {
    let (w, h) = (log_l.width, log_l.height);
    let mut out = Plane::new(w, h);
    if w == 0 || h == 0 {
        return out;
    }
    let (s, taps) = cells(sigma, w, h);
    let (cw, ch) = (w.div_ceil(s), h.div_ceil(s));
    let columns: Vec<Vec<(usize, f32)>> = (0..cw).map(|i| tent(i, s, w)).collect();
    let across: Vec<(usize, usize, f32)> = (0..w).map(|x| between(x, s, cw)).collect();
    // only the levels that some pixel lies beside
    let (lo, hi) = log_l.data.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &l| (lo.min(l), hi.max(l)));
    let last = (level(hi).0 + 1).min(LEVELS - 1);
    for first in (level(lo).0..=last).step_by(LANES) {
        let at: [f32; LANES] = std::array::from_fn(|k| LOWEST + (first + k) as f32 / PER_STOP);
        let mut cells = Image::<[f32; LANES]>::new(cw, ch);
        par_rows(&mut cells.data, cw, |j, row| {
            let mut line = vec![[0.0f32; LANES]; w];
            for (y, weight) in tent(j, s, h) {
                for (sum, l) in line.iter_mut().zip(&log_l.data[y * w..(y + 1) * w]) {
                    let l = shade(*l);
                    for (v, a) in sum.iter_mut().zip(&at) {
                        *v += weight * counted(a - l);
                    }
                }
            }
            for (cell, column) in row.iter_mut().zip(&columns) {
                for (x, weight) in column {
                    for (c, v) in cell.iter_mut().zip(&line[*x]) {
                        *c += weight * v;
                    }
                }
            }
        });
        let cells = gaussian_taps(&cells, &taps);
        par_rows(&mut out.data, w, |y, row| {
            let (j0, j1, fy) = between(y, s, ch);
            for ((o, l), (i0, i1, fx)) in row.iter_mut().zip(&log_l.data[y * w..(y + 1) * w]).zip(&across) {
                let (below, f) = level(*l);
                for (which, weight) in [(below, 1.0 - f), (below + 1, f)] {
                    let Some(k) = which.checked_sub(first).filter(|k| *k < LANES) else { continue };
                    let read = |j: usize| {
                        let (a, b) = (cells.data[j * cw + i0][k], cells.data[j * cw + i1][k]);
                        a + (b - a) * fx
                    };
                    let (a, b) = (read(j0), read(j1));
                    *o += weight * (a + (b - a) * fy);
                }
            }
        });
    }
    out
}

/// `l` held to the levels.
#[inline]
fn shade(l: f32) -> f32 {
    l.clamp(LOWEST, LOWEST + (LEVELS - 1) as f32 / PER_STOP)
}

/// The level at or below `l`, and how far `l` is on the way to the next.
#[inline]
fn level(l: f32) -> (usize, f32) {
    let p = (shade(l) - LOWEST) * PER_STOP;
    let i = p as usize;
    (i, p - i as f32)
}

/// The pixels, of `n`, that cell `i` of `s` px adds up along one axis, with their weights: a tent over the cell and
/// half of either neighbour, which adds up to 1.
fn tent(i: usize, s: usize, n: usize) -> Vec<(usize, f32)> {
    let (i, s) = (i as i64, s as i64);
    let from = ((2 * i - 1) * s + 1).div_euclid(2).max(0);
    let to = ((2 * i + 3) * s).div_euclid(2).min(n as i64);
    let weight = |x: i64| (2 * s - (2 * x + 1 - (2 * i + 1) * s).abs()) as f32;
    let sum: f32 = (from..to).map(weight).sum();
    (from..to).map(|x| (x as usize, weight(x) / sum)).collect()
}

/// The two cells, of `n`, that pixel `x` lies between along one axis, and how far it is on the way to the second.
fn between(x: usize, s: usize, n: usize) -> (usize, usize, f32) {
    let p = ((x as f32 + 0.5) / s as f32 - 0.5).max(0.0);
    let i = (p as usize).min(n - 1);
    (i, (i + 1).min(n - 1), p - i as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`own`] by its definition: every neighbour compared and weighed in turn.
    fn one_by_one(log_l: &Plane, sigma: f32, x: usize, y: usize) -> f32 {
        let taps = gauss_taps(sigma);
        let r = taps.len() / 2;
        let l = log_l.data[y * log_l.width + x];
        let mut sum = 0.0;
        for (j, wy) in taps.iter().enumerate() {
            let row = (y + j - r) * log_l.width;
            sum += taps.iter().enumerate().map(|(i, wx)| wy * wx * counted(l - log_l.data[row + x + i - r])).sum::<f32>();
        }
        sum
    }

    /// Working out the sum at a few brightnesses over cells gives what adding up every neighbour gives, on edges, fine
    /// stripes, noise and slopes, whatever the size of the cells.
    #[test]
    fn the_quick_sum_is_the_sum_over_every_neighbour() {
        let noise = |x: usize, y: usize| ((x * 7919 + y * 104_729) % 1000) as f32 / 500.0 - 1.0;
        type Picture<'a> = (&'a str, &'a dyn Fn(usize, usize) -> f32);
        let pictures: [Picture<'_>; 5] = [
            ("an edge", &|x, y| if 5 * x < 300 + y { -3.0 } else { 1.0 }),
            ("stripes", &|x, _| (x as f32 * 1.26).sin()),
            ("noise", &noise),
            ("a slope", &|x, _| x as f32 / 20.0 - 6.0),
            ("the brightest levels", &|x, _| if x < 60 { 7.0 } else { 7.6 }),
        ];
        for (name, picture) in pictures {
            let log_l = Plane::from_fn(120, 100, picture);
            for sigma in [1.3, 5.0, 9.0, 13.8] {
                let quick = own(&log_l, sigma);
                let margin = (3.0 * sigma).ceil() as usize;
                for (x, y) in [(60, 50), (62, 49), (64, 51), (71, 53)] {
                    assert!(x >= margin && x + margin < 120 && y >= margin && y + margin < 100, "sigma {sigma}");
                    let (a, b) = (quick.data[y * 120 + x], one_by_one(&log_l, sigma, x, y));
                    assert!((a - b).abs() < 0.012, "{name}, sigma {sigma}, at {x}, {y}: {a} against {b}");
                }
            }
        }
    }

    /// The same where the reach is wide enough for the widest cells: a small part of a photo shown large.
    #[test]
    fn the_quick_sum_holds_for_a_wide_reach() {
        let line = |x: usize| (x as f32 * 0.02).sin() + if x < 1000 { -3.0 } else { 1.0 };
        let log_l = Plane::from_fn(2000, 2, |x, _| line(x));
        for sigma in [130.0f32, 300.0] {
            assert_eq!(cells(sigma, 2000, 2).0, WIDEST);
            let quick = own(&log_l, sigma);
            for x in [920, 990, 1010, 1075] {
                let weigh = |i: usize| (-0.5 * ((i as f32 - x as f32) / sigma).powi(2)).exp();
                let (sum, total) = (0..2000).fold((0.0, 0.0), |(s, t), i| (s + weigh(i) * counted(line(x) - line(i)), t + weigh(i)));
                assert!((quick.data[x] - sum / total).abs() < 0.012, "sigma {sigma}, at {x}: {} against {}", quick.data[x], sum / total);
            }
        }
    }

    /// A reach past twice the picture's size, infinite too, counts as that.
    #[test]
    fn a_reach_far_past_the_picture_is_held() {
        let log_l = Plane::from_fn(120, 100, |x, y| ((x * 7919 + y * 104_729) % 1000) as f32 / 500.0 - 1.0);
        let held = own(&log_l, 240.0);
        assert!(held.data.iter().all(|v| v.is_finite()) && held.data.iter().any(|v| v.abs() > 0.1));
        for sigma in [1e9, f32::MAX, f32::INFINITY] {
            assert!(own(&log_l, sigma).data == held.data, "sigma {sigma}");
        }
    }
}
