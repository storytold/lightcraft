//! Block-matching collaborative filtering straight on a repeating colour-filter mosaic (X-Trans), before the demosaic.
//!
//! The Bayer denoiser ([`crate::builtin`]) splits the mosaic into four regular planes, which X-Trans does not have.
//! Instead (the idea of Danielyan, Vehviläinen, Foi, Katkovnik and Egiazarian, "Cross-color BM3D filtering of noisy raw
//! data", 2009) blocks are taken from the mosaic itself and only compared at shifts that lay the filter pattern over
//! itself, so red always meets red. On X-Trans these are the shifts by (3, 3) and (6, 0) and their sums. The filter is
//! that of [`crate::bm3d`]: a hard-threshold pass, then a Wiener pass guided by its result, on data of unit noise.
//!
//! The step between the filter's colours would be detail to the block transform, so each colour's local mean is levelled
//! to green's before the filter and put back, unchanged, after it.

use crate::nlm::Stabiliser;
use crate::run::{Control, Error};
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Samples at or above this (white = 1) may be clipped: they are left as recorded.
const CLIPPED: f32 = 0.97;
/// The colour pattern's period.
const PERIOD: usize = 6;
/// Blocks start on this grid; every shift that keeps the pattern is a multiple of it, so matches stay on the grid.
const GRID: usize = 3;
/// Bound the work of enumerating and comparing candidate shifts, even on a large mosaic.
const MAX_SEARCH_POSITIONS: usize = 65_536;
/// Side of the area each task writes.
const CORE: usize = 384;
/// A photosite this many noise deviations outside every near one of its colour is a defect, not picture.
const OUTLIER: f32 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Side of a block, in photosites (4..=16).
    pub block: usize,
    /// How far a match is looked for, in photosites. Each axis is limited by how far two complete blocks can be apart.
    /// A search grid with more than 65,536 positions after that limit is rejected.
    pub search: usize,
    /// Most blocks in a group (a power of two, at most 32).
    pub group: usize,
    /// Largest mean squared difference of a match, in noise variances, in the first and the second pass.
    pub tau1: f32,
    pub tau2: f32,
    /// The first pass's threshold, in noise deviations.
    pub lambda: f32,
    /// The noise deviation as the filter takes it (1 = as measured), above 0.
    pub sigma: f32,
    /// Half the side of the window the colours' local means are levelled over before filtering (0 = not levelled).
    pub level: usize,
    /// The first pass's threshold for what the blocks of a group have in common, as a fraction of `lambda`.
    pub common: f32,
    /// Half the side of the window in which colour the filter took away is looked for in what it removed (0 = off), how
    /// many times its chance level it must reach, and how like (in noise deviations) the photosites compared must be.
    pub restore: usize,
    pub chance: f32,
    pub like: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            block: 8,
            search: 24,
            group: 16,
            tau1: 5.0,
            tau2: 1.0,
            lambda: 2.9,
            sigma: 1.05,
            level: 12,
            common: 0.5,
            restore: 7,
            chance: 3.0,
            like: 2.0,
        }
    }
}

/// The colour (0 red, 1 green, 2 blue) of each photosite of a 6 × 6 pattern anchored at the mosaic's first sample.
pub type Pattern = [[u8; PERIOD]; PERIOD];

/// The shifts within the bounded search distances that lay the pattern over itself (without the zero shift).
fn shifts(p: &Pattern, search_x: usize, search_y: usize) -> Result<Vec<(isize, isize)>, Error> {
    let (rx, ry) = (search_x / GRID, search_y / GRID);
    let positions = |r: usize| 2 * r + 1;
    if positions(rx).saturating_mul(positions(ry)) > MAX_SEARCH_POSITIONS {
        return Err(Error::Input("the X-Trans search grid exceeds 65,536 positions".into()));
    }
    let (rx, ry) = (rx as isize, ry as isize);
    let period = PERIOD as isize;
    let same = |dx: isize, dy: isize| {
        (0..period)
            .all(|y| (0..period).all(|x| p[y as usize][x as usize] == p[(y + dy).rem_euclid(period) as usize][(x + dx).rem_euclid(period) as usize]))
    };
    Ok((-ry..=ry)
        .flat_map(|j| (-rx..=rx).map(move |i| (i * GRID as isize, j * GRID as isize)))
        .filter(|&(dx, dy)| (dx, dy) != (0, 0) && same(dx, dy))
        .collect())
}

/// The noise as `(a, b)`, variance = `a · signal + b`, from the 2 × 2 clusters of green photosites: the mixed difference
/// of a cluster has no signal where the picture is flat or slopes. The quietest areas at each brightness are the noise.
/// When too few blocks are fully below 0.9, use blocks with at least half their clusters below the clipping threshold.
/// Correct each block's variance for the low quantile using its own cluster count. `None` when the pattern has no such
/// cluster or nothing could be measured.
pub fn measure_noise(m: &[f32], w: usize, h: usize, p: &Pattern) -> Option<(f32, f32)> {
    const SIDE: usize = 48;
    if w.checked_mul(h) != Some(m.len()) || w < 2 * SIDE || h < 2 * SIDE {
        return None;
    }
    let quads: Vec<(usize, usize)> = (0..PERIOD)
        .flat_map(|y| (0..PERIOD).map(move |x| (x, y)))
        .filter(|&(x, y)| [(0, 0), (1, 0), (0, 1), (1, 1)].iter().all(|&(i, j)| p[(y + j) % PERIOD][(x + i) % PERIOD] == 1))
        .collect();
    if quads.is_empty() {
        return None;
    }
    let per = quads.len() * (SIDE / PERIOD) * (SIDE / PERIOD);
    let at = |x: usize, y: usize| m.get(y * w + x).copied().unwrap_or(0.0);
    // the blocks' mean and corrected variance, from their clusters below `limit`, of which at least `least` are left
    let measure = |limit: f32, least: usize| -> Vec<(f32, f32)> {
        let row = |by: usize| {
            let quads = &quads;
            (0..(w - 1) / SIDE).filter_map(move |bx| {
                let (mut sum, mut sq, mut found) = (0f64, 0f64, 0usize);
                for cy in (0..SIDE).step_by(PERIOD) {
                    for cx in (0..SIDE).step_by(PERIOD) {
                        for &(qx, qy) in quads {
                            let (x, y) = (bx * SIDE + cx + qx, by * SIDE + cy + qy);
                            let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1));
                            if a.max(b).max(c).max(d) < limit {
                                sum += f64::from(a + b + c + d);
                                sq += f64::from((a - b - c + d) * (a - b - c + d));
                                found += 1;
                            }
                        }
                    }
                }
                if found < least {
                    return None;
                }
                let mean = (sum / (4 * found) as f64) as f32;
                // the 5% quantile of the variance of `found` differences of pure noise, over the true variance
                let count = found as f32;
                let bias = 1.0 - 1.645 * (2.0 / count).sqrt() + 0.6 / count;
                let var = (sq / (4 * found) as f64) as f32 / bias;
                (mean.is_finite() && var.is_finite()).then_some((mean, var))
            })
        };
        (0..(h - 1) / SIDE).into_par_iter().flat_map_iter(row).collect()
    };
    let mut blocks = measure(0.9, per);
    if blocks.len() < 8 {
        // bright nearly all over: whatever is not clipped has to do
        blocks = measure(CLIPPED, per / 2);
    }
    if blocks.len() < 8 {
        return None;
    }
    Some(crate::builtin::fit_quiet_blocks(blocks, 0.05, 1.0))
}

/// Clean a whole mosaic (black = 0, white = 1) with noise of variance `a · signal + b`.
pub fn denoise(m: &[f32], w: usize, h: usize, pattern: &Pattern, noise: (f32, f32), p: &Params, ctl: &Control) -> Result<Vec<f32>, Error> {
    let n = p.block.clamp(4, 16);
    if w.checked_mul(h) != Some(m.len()) || w < 4 * n || h < 4 * n {
        return Err(Error::Input("the mosaic is too small or not the size it says".into()));
    }
    if !(p.sigma > 0.0 && (p.sigma * p.sigma).is_normal()) {
        return Err(Error::Input("the noise deviation must be above 0".into()));
    }
    // Include the last block on the grid, even when it extends into the repeated samples at the far edge.
    let search = |side: usize| p.search.min((side - n).next_multiple_of(GRID));
    let (search_x, search_y) = (search(w), search(h));
    let shifts = shifts(pattern, search_x, search_y)?;
    let cancelled = || ctl.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let st = Stabiliser::new(noise.0, noise.1);
    let mut y: Vec<f32> = m.par_iter().map(|&v| st.forward(if v.is_finite() { v } else { 0.0 })).collect();
    y = without_outliers(&y, w, h, pattern);
    let level = if p.level > 0 { levels(&y, w, h, pattern, p.level) } else { vec![0.0; y.len()] };
    y.par_iter_mut().zip(&level).for_each(|(v, l)| *v -= l);
    // enough round the core for the blocks of the second pass that reach into it to be complete in the first
    let (pad_x, pad_y) = ((search_x + n).next_multiple_of(GRID), (search_y + n).next_multiple_of(GRID));
    let tiles: Vec<(usize, usize)> = (0..h).step_by(CORE).flat_map(|y| (0..w).step_by(CORE).map(move |x| (x, y))).collect();
    let count = AtomicUsize::new(0);
    let done: Vec<Vec<f32>> = tiles
        .par_iter()
        .map(|&(cx, cy)| {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let (x0, y0) = (cx.saturating_sub(pad_x), cy.saturating_sub(pad_y));
            let (x1, y1) = ((cx + CORE + pad_x).min(w), (cy + CORE + pad_y).min(h));
            // blocks start every `GRID` samples: at the far edges the tile goes on, with the samples of one pattern before,
            // until the last block ends past the picture
            let more = |from: usize, to: usize, size: usize| if to == size { (GRID - (to - from - n) % GRID) % GRID } else { 0 };
            let (tw, th) = (x1 - x0 + more(x0, x1, w), y1 - y0 + more(y0, y1, h));
            let inside = |i: usize, size: usize| if i < size { i } else { i - PERIOD };
            let tile: Vec<f32> = (y0..y0 + th)
                .flat_map(|r| (x0..x0 + tw).map(move |c| inside(r, h) * w + inside(c, w)))
                .map(|i| y.get(i).copied().unwrap_or(0.0))
                .collect();
            let t = Tile { w: tw, h: th, n, shifts: &shifts, p };
            let out = t.run(&tile);
            let (ox, oy) = (cx - x0, cy - y0);
            let core = (0..CORE.min(h - cy))
                .flat_map(|r| out.get((oy + r) * tw + ox..(oy + r) * tw + ox + CORE.min(w - cx)).unwrap_or(&[]).to_vec())
                .collect();
            if let Some(report) = ctl.progress {
                report(count.fetch_add(1, Ordering::Relaxed) + 1, tiles.len());
            }
            Ok(core)
        })
        .collect::<Result<_, Error>>()?;
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let mut clean = y.clone();
    for (&(cx, cy), d) in tiles.iter().zip(&done) {
        let cw = CORE.min(w - cx);
        for (r, row) in d.chunks_exact(cw).enumerate() {
            let at = (cy + r) * w + cx;
            if let Some(o) = clean.get_mut(at..at + cw) {
                o.copy_from_slice(row);
            }
        }
    }
    if p.restore > 0 {
        clean = restored(&y, &clean, w, h, pattern, p);
    }
    let mut out = m.to_vec();
    out.par_iter_mut().zip(&clean).zip(&level).for_each(|((o, &v), &l)| {
        if *o < CLIPPED {
            *o = st.inverse(v + l);
        }
    });
    Ok(out)
}

/// The photosites of the same colour within `radius` of each place of the pattern (row by row), itself included.
fn neighbours(pattern: &Pattern, radius: usize) -> Vec<Vec<(isize, isize)>> {
    let (r, period) = (radius as isize, PERIOD as isize);
    (0..period * period)
        .map(|i| {
            let (px, py) = (i % period, i / period);
            let own = pattern[py as usize][px as usize];
            (-r..=r)
                .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
                .filter(|&(dx, dy)| dx * dx + dy * dy <= r * r + 1)
                .filter(|&(dx, dy)| pattern[(py + dy).rem_euclid(period) as usize][(px + dx).rem_euclid(period) as usize] == own)
                .collect()
        })
        .collect()
}

/// `y` (unit noise) with single photosites that stand far outside every near one of their colour brought back to them:
/// the block transform would keep such a spike, and the demosaic makes it a coloured speck.
fn without_outliers(y: &[f32], w: usize, h: usize, pattern: &Pattern) -> Vec<f32> {
    let near = neighbours(pattern, 3);
    let mut out = y.to_vec();
    out.par_chunks_exact_mut(w).enumerate().for_each(|(row, o)| {
        for (x, o) in o.iter_mut().enumerate() {
            let Some(near) = near.get(row % PERIOD * PERIOD + x % PERIOD) else { continue };
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for &(dx, dy) in near.iter().filter(|&&d| d != (0, 0)) {
                let (nx, ny) = (x as isize + dx, row as isize + dy);
                if nx >= 0
                    && ny >= 0
                    && nx < w as isize
                    && ny < h as isize
                    && let Some(&v) = y.get(ny as usize * w + nx as usize)
                {
                    (lo, hi) = (lo.min(v), hi.max(v));
                }
            }
            if lo <= hi {
                *o = o.clamp(lo - OUTLIER, hi + OUTLIER);
            }
        }
    });
    out
}

/// `clean` with the colour put back that the filter took for noise. What it removed (`y - clean`) should average to nothing
/// over the photosites of one colour in a small neighbourhood of like brightness; where the average is well beyond the
/// chance level of so many samples of unit noise, it was signal.
fn restored(y: &[f32], clean: &[f32], w: usize, h: usize, pattern: &Pattern, p: &Params) -> Vec<f32> {
    let near = neighbours(pattern, p.restore.min(12));
    let k = 1.0 / (p.like * p.like).max(1e-3);
    let mut out = clean.to_vec();
    out.par_chunks_exact_mut(w).enumerate().for_each(|(row, o)| {
        for (x, o) in o.iter_mut().enumerate() {
            let here = *o;
            let Some(near) = near.get(row % PERIOD * PERIOD + x % PERIOD) else { continue };
            let (mut sum, mut total, mut squares) = (0f32, 0f32, 0f32);
            for &(dx, dy) in near {
                let (nx, ny) = (x as isize + dx, row as isize + dy);
                if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                    continue;
                }
                let i = ny as usize * w + nx as usize;
                if let (Some(&a), Some(&c)) = (y.get(i), clean.get(i)) {
                    let d = (c - here) * (c - here) * k;
                    let g = 1.0 / (1.0 + d * d);
                    sum += g * (a - c);
                    total += g;
                    squares += g * g;
                }
            }
            let mean = sum / total.max(1e-6);
            let chance = squares / (total * total).max(1e-6);
            *o += mean * (1.0 - p.chance * chance / (mean * mean).max(1e-12)).max(0.0);
        }
    });
    out
}

/// How far each photosite's colour stands from green round it (0 on green): the difference of the colours' local means.
fn levels(y: &[f32], w: usize, h: usize, pattern: &Pattern, radius: usize) -> Vec<f32> {
    let mean = |c: u8| -> Vec<f32> {
        let mut val = vec![0f32; w * h];
        let mut cnt = vec![0f32; w * h];
        val.par_chunks_exact_mut(w).zip(cnt.par_chunks_exact_mut(w)).zip(y.par_chunks_exact(w)).enumerate().for_each(|(r, ((v, k), src))| {
            for (x, ((v, k), &s)) in v.iter_mut().zip(k.iter_mut()).zip(src).enumerate() {
                if pattern[r % PERIOD][x % PERIOD] == c {
                    (*v, *k) = (s, 1.0);
                }
            }
        });
        for _ in 0..2 {
            val = box_sum(&val, w, h, radius);
            cnt = box_sum(&cnt, w, h, radius);
        }
        val.par_iter_mut().zip(&cnt).for_each(|(v, k)| *v /= k.max(1e-6));
        val
    };
    let (r, g, b) = (mean(0), mean(1), mean(2));
    let mut out = vec![0f32; w * h];
    out.par_chunks_exact_mut(w).enumerate().for_each(|(j, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = j * w + x;
            let own = match pattern[j % PERIOD][x % PERIOD] {
                0 => &r,
                2 => &b,
                _ => continue,
            };
            *o = own.get(i).copied().unwrap_or(0.0) - g.get(i).copied().unwrap_or(0.0);
        }
    });
    out
}

/// The mean over a `2r + 1` window (cut at the edges, always over the full window's area: only ratios are used).
fn box_sum(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let k = 1.0 / (2 * r + 1) as f32;
    let mut rows = vec![0f32; w * h];
    rows.par_chunks_exact_mut(w).zip(v.par_chunks_exact(w)).for_each(|(o, s)| {
        let mut acc: f64 = s.iter().take(r).map(|&v| f64::from(v)).sum();
        for (x, o) in o.iter_mut().enumerate() {
            if let Some(&v) = s.get(x + r) {
                acc += f64::from(v);
            }
            if let Some(&v) = x.checked_sub(r + 1).and_then(|i| s.get(i)) {
                acc -= f64::from(v);
            }
            *o = acc as f32 * k;
        }
    });
    // down the columns, a band of rows per task
    let mut out = vec![0f32; w * h];
    const BAND: usize = 128;
    out.par_chunks_mut(w * BAND).enumerate().for_each(|(band, o)| {
        let y0 = band * BAND;
        let mut acc = vec![0f64; w];
        let add = |row: usize, sign: f64, acc: &mut [f64]| {
            if let Some(s) = rows.get(row * w..(row + 1) * w) {
                acc.iter_mut().zip(s).for_each(|(a, &v)| *a += sign * f64::from(v));
            }
        };
        for row in y0.saturating_sub(r)..(y0 + r).min(h) {
            add(row, 1.0, &mut acc);
        }
        for (j, o) in o.chunks_exact_mut(w).enumerate() {
            let y = y0 + j;
            if y + r < h {
                add(y + r, 1.0, &mut acc);
            }
            if y > r && j > 0 {
                add(y - r - 1, -1.0, &mut acc);
            }
            o.iter_mut().zip(&acc).for_each(|(o, &a)| *o = a as f32 * k);
        }
    });
    out
}

struct Tile<'a> {
    w: usize,
    h: usize,
    n: usize,
    shifts: &'a [(isize, isize)],
    p: &'a Params,
}

/// The blocks of a tile in the DCT domain, and the transform.
struct Dct {
    n: usize,
    /// `n × n`, and its transpose.
    c: Vec<f32>,
    ct: Vec<f32>,
    window: Vec<f32>,
}

impl Dct {
    fn new(n: usize) -> Dct {
        let c: Vec<f32> = (0..n * n)
            .map(|i| {
                let (k, x) = (i / n, i % n);
                let s = if k == 0 { 1.0 / n as f32 } else { 2.0 / n as f32 }.sqrt();
                s * (std::f32::consts::PI * (2 * x + 1) as f32 * k as f32 / (2 * n) as f32).cos()
            })
            .collect();
        let ct = (0..n * n).map(|i| c.get(i % n * n + i / n).copied().unwrap_or(0.0)).collect();
        // a raised cosine down each side: a block's edge counts less than its middle
        let side: Vec<f32> = (0..n).map(|i| 0.25 + 0.75 * (std::f32::consts::PI * (i as f32 + 0.5) / n as f32).sin()).collect();
        let window = side.iter().flat_map(|a| side.iter().map(move |b| a * b)).collect();
        Dct { n, c, ct, window }
    }

    /// `out = m · v · mᵀ` for the `n × n` matrix `m` (`mt` its transpose).
    fn apply(&self, m: &[f32], mt: &[f32], v: &mut [f32], tmp: &mut [f32]) {
        let n = self.n;
        for (t, mr) in tmp.chunks_exact_mut(n).zip(m.chunks_exact(n)) {
            t.fill(0.0);
            for (&k, vr) in mr.iter().zip(v.chunks_exact(n)) {
                t.iter_mut().zip(vr).for_each(|(t, &x)| *t += k * x);
            }
        }
        for (o, t) in v.chunks_exact_mut(n).zip(tmp.chunks_exact(n)) {
            o.fill(0.0);
            for (&k, mr) in t.iter().zip(mt.chunks_exact(n)) {
                o.iter_mut().zip(mr).for_each(|(o, &x)| *o += k * x);
            }
        }
    }
}

/// Orthonormal Haar across the `m` blocks of `nn` values in `b`.
fn haar(b: &mut [f32], tmp: &mut [f32], m: usize, nn: usize, forward: bool) {
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let mut len = if forward { m } else { 2 };
    while len > 1 && len <= m {
        let half = len / 2;
        for i in 0..half {
            let (x, y) = if forward { (2 * i, 2 * i + 1) } else { (i, half + i) };
            let (p, q) = if forward { (i, half + i) } else { (2 * i, 2 * i + 1) };
            if let (Some(a), Some(c)) = (b.get(x * nn..(x + 1) * nn), b.get(y * nn..(y + 1) * nn)) {
                if let Some(t) = tmp.get_mut(p * nn..(p + 1) * nn) {
                    t.iter_mut().zip(a).zip(c).for_each(|((t, a), c)| *t = (a + c) * s);
                }
                if let Some(t) = tmp.get_mut(q * nn..(q + 1) * nn) {
                    t.iter_mut().zip(a).zip(c).for_each(|((t, a), c)| *t = (a - c) * s);
                }
            }
        }
        if let (Some(d), Some(t)) = (b.get_mut(..len * nn), tmp.get(..len * nn)) {
            d.copy_from_slice(t);
        }
        len = if forward { half } else { len * 2 };
    }
}

impl Tile<'_> {
    fn run(&self, y: &[f32]) -> Vec<f32> {
        let dct = Dct::new(self.n);
        let coeffs = self.blocks(&dct, y);
        let first = self.collaborate(&dct, &coeffs, None, &self.matches(y, self.p.tau1), y);
        let pilot = self.blocks(&dct, &first);
        self.collaborate(&dct, &coeffs, Some(&pilot), &self.matches(&first, self.p.tau2), y)
    }

    /// Blocks along the tile's width and height, on the grid.
    fn grid(&self) -> (usize, usize) {
        ((self.w - self.n) / GRID + 1, (self.h - self.n) / GRID + 1)
    }

    /// The DCT of every block on the grid.
    fn blocks(&self, dct: &Dct, y: &[f32]) -> Vec<f32> {
        let (gw, gh) = self.grid();
        let nn = self.n * self.n;
        let mut out = vec![0f32; gw * gh * nn];
        let mut tmp = vec![0f32; nn];
        for (i, b) in out.chunks_exact_mut(nn).enumerate() {
            let at = i / gw * GRID * self.w + i % gw * GRID;
            for (j, r) in b.chunks_exact_mut(self.n).enumerate() {
                if let Some(s) = y.get(at + j * self.w..at + j * self.w + self.n) {
                    r.copy_from_slice(s);
                }
            }
            dct.apply(&dct.c, &dct.ct, b, &mut tmp);
        }
        out
    }

    /// For each block on the grid, the grid indices of the nearest blocks (itself first), at most `group`.
    fn matches(&self, y: &[f32], tau: f32) -> Vec<u32> {
        let (gw, gh) = self.grid();
        let cap = self.p.group.clamp(1, 32);
        let mut dist = vec![f32::MAX; gw * gh * cap];
        let mut idx = vec![u32::MAX; gw * gh * cap];
        for (i, (d, k)) in dist.chunks_exact_mut(cap).zip(idx.chunks_exact_mut(cap)).enumerate() {
            if let (Some(d), Some(k)) = (d.first_mut(), k.first_mut()) {
                (*d, *k) = (-1.0, i as u32);
            }
        }
        let n = self.n;
        let limit = tau * (n * n) as f32;
        // sums of squared differences over 1 × n runs at the grid's columns, per row
        let mut sq = vec![0f32; self.w];
        let mut runs = vec![0f32; gw * self.h];
        let mut col = vec![0f32; gw];
        for &(dx, dy) in self.shifts {
            if self.w < n + dx.unsigned_abs() || self.h < n + dy.unsigned_abs() {
                continue;
            }
            let (x0, x1) = ((-dx).max(0) as usize, (self.w as isize - dx.max(0)) as usize);
            let (y0, y1) = ((-dy).max(0) as usize, (self.h as isize - dy.max(0)) as usize);
            let (g0, g1) = (x0 / GRID, (x1 - n) / GRID);
            for r in y0..y1 {
                let o = ((r as isize + dy) * self.w as isize + x0 as isize + dx) as usize;
                if let (Some(a), Some(b), Some(s)) = (y.get(r * self.w + x0..r * self.w + x1), y.get(o..o + x1 - x0), sq.get_mut(x0..x1)) {
                    s.iter_mut().zip(a).zip(b).for_each(|((s, a), b)| *s = (a - b) * (a - b));
                }
                if let Some(run) = runs.get_mut(r * gw + g0..=r * gw + g1) {
                    for (i, v) in run.iter_mut().enumerate() {
                        let x = (g0 + i) * GRID;
                        *v = sq.get(x..x + n).map_or(0.0, |s| s.iter().sum());
                    }
                }
            }
            for gy in y0 / GRID..=(y1 - n) / GRID {
                col.fill(0.0);
                for r in gy * GRID..gy * GRID + n {
                    if let Some(s) = runs.get(r * gw..(r + 1) * gw) {
                        col.iter_mut().zip(s).for_each(|(c, s)| *c += s);
                    }
                }
                for gx in g0..=g1 {
                    let d = col.get(gx).copied().unwrap_or(f32::MAX);
                    let i = gy * gw + gx;
                    if d > limit || dist.get((i + 1) * cap - 1).is_none_or(|&last| d >= last) {
                        continue;
                    }
                    let other = (i as isize + dy / GRID as isize * gw as isize + dx / GRID as isize) as u32;
                    if let (Some(ds), Some(ks)) = (dist.get_mut(i * cap..(i + 1) * cap), idx.get_mut(i * cap..(i + 1) * cap)) {
                        let at = ds.partition_point(|&v| v <= d);
                        ds.copy_within(at..cap - 1, at + 1);
                        ks.copy_within(at..cap - 1, at + 1);
                        if let (Some(a), Some(b)) = (ds.get_mut(at), ks.get_mut(at)) {
                            (*a, *b) = (d, other);
                        }
                    }
                }
            }
        }
        idx
    }

    /// Shrink every group and put the blocks back: by a threshold without a `pilot`, by its Wiener filter with one.
    fn collaborate(&self, dct: &Dct, coeffs: &[f32], pilot: Option<&[f32]>, groups: &[u32], y: &[f32]) -> Vec<f32> {
        let (n, nn) = (self.n, self.n * self.n);
        let (gw, _) = self.grid();
        let cap = self.p.group.clamp(1, 32);
        let var = self.p.sigma * self.p.sigma;
        let cut = self.p.lambda * self.p.sigma;
        let (mut num, mut den) = (vec![0f32; self.w * self.h], vec![0f32; self.w * self.h]);
        let (mut b, mut q, mut tmp) = (vec![0f32; cap * nn], vec![0f32; cap * nn], vec![0f32; cap * nn]);
        for g in groups.chunks_exact(cap) {
            let found = g.iter().take_while(|&&k| k != u32::MAX).count().max(1);
            let m = 1usize << found.ilog2();
            let load = |src: &[f32], dst: &mut [f32]| {
                for (d, &k) in dst.chunks_exact_mut(nn).zip(g.iter().take(m)) {
                    if let Some(s) = src.get(k as usize * nn..(k as usize + 1) * nn) {
                        d.copy_from_slice(s);
                    }
                }
            };
            load(coeffs, &mut b);
            haar(&mut b, &mut tmp, m, nn, true);
            let mut energy = 0f32;
            if let Some(pl) = pilot {
                load(pl, &mut q);
                haar(&mut q, &mut tmp, m, nn, true);
                for (v, s) in b.iter_mut().zip(&q).take(m * nn) {
                    let k = s * s / (s * s + var);
                    *v *= k;
                    energy += k * k;
                }
            } else {
                for (i, v) in b.iter_mut().take(m * nn).enumerate() {
                    // the group's mean is always kept
                    let cut = if i < nn { cut * self.p.common } else { cut };
                    let keep = if i == 0 || v.abs() > cut { 1.0 } else { 0.0 };
                    *v *= keep;
                    energy += keep;
                }
            }
            let weight = 1.0 / energy.max(1.0);
            haar(&mut b, &mut tmp, m, nn, false);
            for (blk, &k) in b.chunks_exact_mut(nn).zip(g.iter().take(m)) {
                dct.apply(&dct.ct, &dct.c, blk, &mut tmp[..nn]);
                let at = k as usize / gw * GRID * self.w + k as usize % gw * GRID;
                for (j, (r, win)) in blk.chunks_exact(n).zip(dct.window.chunks_exact(n)).enumerate() {
                    let o = at + j * self.w;
                    if let (Some(a), Some(d)) = (num.get_mut(o..o + n), den.get_mut(o..o + n)) {
                        for (((a, d), &v), &k) in a.iter_mut().zip(d).zip(r).zip(win) {
                            *a += weight * k * v;
                            *d += weight * k;
                        }
                    }
                }
            }
        }
        num.iter().zip(&den).zip(y).map(|((a, d), &y)| if *d > 0.0 { a / d } else { y }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    const PATTERN: Pattern = [[1, 1, 0, 1, 1, 2], [1, 1, 2, 1, 1, 0], [2, 0, 1, 0, 2, 1], [1, 1, 2, 1, 1, 0], [1, 1, 0, 1, 1, 2], [0, 2, 1, 2, 0, 1]];
    const NOISE: (f32, f32) = (1.8e-3, 5e-6);
    const SIDE: usize = 240;

    /// A coloured picture (a slope and an edge between two colours) as a mosaic, and the same with noise.
    fn pictures() -> (Vec<f32>, Vec<f32>) {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut uniform = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 40) as f32 + 0.5) / (1u64 << 24) as f32
        };
        let clean: Vec<f32> = (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = (i % SIDE, i / SIDE);
                let colour = if x < SIDE / 2 { [0.30, 0.20, 0.08] } else { [0.08, 0.20, 0.30] };
                colour[usize::from(PATTERN[y % 6][x % 6])] * (0.7 + 0.6 * y as f32 / SIDE as f32)
            })
            .collect();
        let noisy = clean
            .iter()
            .map(|v| v + (-2.0 * uniform().ln()).sqrt() * (std::f32::consts::TAU * uniform()).cos() * (NOISE.0 * v + NOISE.1).sqrt())
            .collect();
        (clean, noisy)
    }

    fn error(a: &[f32], b: &[f32]) -> f32 {
        (a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>() / a.len() as f32).sqrt()
    }

    #[test]
    fn noise_is_measured_and_taken_out_without_mixing_the_colours() {
        let (clean, noisy) = pictures();
        let (a, b) = measure_noise(&noisy, SIDE, SIDE, &PATTERN).unwrap();
        let (got, want) = ((a * 0.2 + b).sqrt(), (NOISE.0 * 0.2 + NOISE.1).sqrt());
        assert!((0.7..1.4).contains(&(got / want)), "measured {got}, is {want}");
        let out = denoise(&noisy, SIDE, SIDE, &PATTERN, NOISE, &Params::default(), &Control::default()).unwrap();
        assert!(error(&out, &clean) < 0.35 * error(&noisy, &clean), "{} of {}", error(&out, &clean), error(&noisy, &clean));
        // each colour keeps its own level on both sides of the edge
        for colour in 0..3u8 {
            for half in 0..2 {
                let mean = |m: &[f32]| {
                    let v: Vec<f32> = (0..SIDE * SIDE)
                        .filter(|i| PATTERN[i / SIDE % 6][i % SIDE % 6] == colour && i % SIDE * 2 / SIDE == half)
                        .map(|i| m[i])
                        .collect();
                    v.iter().sum::<f32>() / v.len() as f32
                };
                assert!((mean(&out) / mean(&clean) - 1.0).abs() < 0.03, "colour {colour}, half {half}");
            }
        }
    }

    #[test]
    fn the_noise_quantile_accounts_for_clusters_lost_to_clipping() {
        // Above the first pass's cutoff, with the same mixed difference in every green quad.
        let mut bright: Vec<f32> = (0..SIDE * SIDE).map(|i| if (i / SIDE + i % SIDE).is_multiple_of(2) { 0.9375 } else { 0.9296875 }).collect();
        let (_, full) = measure_noise(&bright, SIDE, SIDE, &PATTERN).unwrap();
        for row in bright.as_chunks_mut::<SIDE>().0 {
            for block in row.as_chunks_mut::<48>().0 {
                block[24..].fill(1.0);
            }
        }
        let (_, half) = measure_noise(&bright, SIDE, SIDE, &PATTERN).unwrap();
        assert!(half > full, "a lower quantile needs a larger correction with half the clusters: {half} vs {full}");
    }

    #[test]
    fn a_single_defect_goes_and_clipped_samples_stay() {
        let (clean, mut noisy) = pictures();
        let (dark, white) = (100 * SIDE + 60, 180 * SIDE + 60);
        noisy[dark] = 0.0;
        noisy[white] = 1.0;
        let out = denoise(&noisy, SIDE, SIDE, &PATTERN, NOISE, &Params::default(), &Control::default()).unwrap();
        assert!((out[dark] - clean[dark]).abs() < 0.25 * clean[dark], "{} for {}", out[dark], clean[dark]);
        assert_eq!(out[white], 1.0);
    }

    /// Whatever the size is a multiple of, the last rows and columns are cleaned like the first ones.
    #[test]
    fn the_far_edges_are_cleaned_too() {
        let (clean, noisy) = pictures();
        for side in [SIDE, SIDE - 1, SIDE - 2] {
            let cut = |m: &[f32]| -> Vec<f32> { m.as_chunks::<SIDE>().0.iter().take(side).flat_map(|r| r[..side].to_vec()).collect() };
            let (clean, noisy) = (cut(&clean), cut(&noisy));
            let out = denoise(&noisy, side, side, &PATTERN, NOISE, &Params::default(), &Control::default()).unwrap();
            let last = |m: &[f32]| -> Vec<f32> { (0..side).flat_map(|i| [m[i * side + side - 1], m[(side - 1) * side + i]]).collect() };
            let (before, after) = (error(&last(&noisy), &last(&clean)), error(&last(&out), &last(&clean)));
            assert!(after < 0.7 * before, "side {side}: {after} of {before}");
        }
    }

    #[test]
    fn a_job_cancelled_during_its_last_tile_gives_no_picture() {
        let (_, noisy) = pictures();
        let stop = AtomicBool::new(false);
        let at_the_end = |done: usize, total: usize| stop.store(done == total, Ordering::Relaxed);
        let ctl = Control { cancel: Some(&stop), progress: Some(&at_the_end) };
        assert!(matches!(denoise(&noisy, SIDE, SIDE, &PATTERN, NOISE, &Params::default(), &ctl), Err(Error::Cancelled)));
    }

    #[test]
    fn a_search_wider_than_the_picture_is_harmless() {
        let (_, noisy) = pictures();
        let (w, h) = (96, 61);
        let small: Vec<f32> = noisy.as_chunks::<SIDE>().0.iter().take(h).flat_map(|r| r[..w].to_vec()).collect();
        let run = |search| denoise(&small, w, h, &PATTERN, NOISE, &Params { search, ..Params::default() }, &Control::default()).unwrap();
        let useful = (w - Params::default().block).next_multiple_of(GRID);
        assert_eq!(run(usize::MAX), run(useful));
    }

    #[test]
    fn a_search_grid_that_remains_too_large_is_rejected() {
        // 255 × 257 positions fit the budget, while 257 × 257 do not.
        assert!(shifts(&PATTERN, 127 * GRID, 128 * GRID).is_ok());
        let side = 392;
        let mosaic = vec![0.2; side * side];
        let wide = Params { search: usize::MAX, ..Params::default() };
        let result = denoise(&mosaic, side, side, &PATTERN, NOISE, &wide, &Control::default());
        assert!(matches!(result, Err(Error::Input(why)) if why.contains("search grid")));
    }

    /// Without a noise deviation the filter would divide nothing by nothing.
    #[test]
    fn a_noise_deviation_of_nothing_is_an_error() {
        let black = vec![0.0; SIDE * SIDE];
        for sigma in [0.0, 1e-30, f32::NAN] {
            let p = Params { sigma, ..Params::default() };
            assert!(matches!(denoise(&black, SIDE, SIDE, &PATTERN, (0.0, 1e-5), &p, &Control::default()), Err(Error::Input(_))), "{sigma}");
        }
    }

    #[test]
    fn a_cancelled_job_and_a_wrong_size_are_errors() {
        let (_, noisy) = pictures();
        let stop = AtomicBool::new(true);
        let ctl = Control { cancel: Some(&stop), progress: None };
        assert!(matches!(denoise(&noisy, SIDE, SIDE, &PATTERN, NOISE, &Params::default(), &ctl), Err(Error::Cancelled)));
        assert!(denoise(&noisy, SIDE + 1, SIDE, &PATTERN, NOISE, &Params::default(), &Control::default()).is_err());
    }
}
