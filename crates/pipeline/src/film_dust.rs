//! Film defect detection: dust, hairs and scratches on a scan of film, found before the negative is
//! converted. A defect is opaque, so on the scan it is darker than its surroundings in every channel
//! at once (the image is dye density with its own color), with sharp edges, on film grain.
//!
//! - **Measurement.** The log of each channel is combined with weights from the channels' grain. The
//!   largest Hessian eigenvalue of that plane at six scales is the strength of a dark ridge or blob.
//!   It is normalized per 64 px block by the block's median and MAD, so the threshold follows the
//!   grain. Only ridge centers count (valley bottom, non-maximum suppression across the ridge).
//! - **Shape.** Ridge pixels are joined into candidates by hysteresis. A candidate is a speck
//!   (compact), a fiber (thin, curved, long) or a scratch (thin, straight, long).
//! - **Scene structure.** A candidate is dropped unless both of its flanks are brighter by the same
//!   amount (edges), all channels are darker (colored structure), the surround is flat (stars and
//!   highlights have a halo), and it does not belong to a family of parallel strokes (railings, lines
//!   of text). Missing a faint defect is preferred to erasing detail.
//!
//! Findings are in pixels of the scan; [`pieces`] turns them into heal spots and [`to_oriented`] maps
//! a point to the user-oriented scan the spots' normalized coordinates refer to.
//!
//! Bright scratches (missing emulsion) are not looked for. Sources: the Hessian ridge detectors of
//! the vessel and line detection literature (Lindeberg's scale-space normalization of derivatives).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use lightcraft_geom::Orientation;
use lightcraft_raster::Rgb32f;
use rayon::prelude::*;

/// Kinds of finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Speck,
    Fiber,
    Scratch,
}

/// A defect: a point (speck) or a polyline (fiber, scratch) in scan pixels, pixel centers at `.5`.
#[derive(Clone, Debug)]
pub struct Finding {
    pub kind: Kind,
    pub points: Vec<(f32, f32)>,
    /// Half-width of the defect in pixels.
    pub radius: f32,
    /// How much stronger than the threshold it is; 1 at the threshold.
    pub strength: f32,
}

/// Candidates left out, by the first test that rejected them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub weak: usize,
    pub shape: usize,
    pub edge: usize,
    pub colored: usize,
    pub glow: usize,
    pub soft: usize,
    pub parallel: usize,
    pub line: usize,
}

/// What [`detect`] found.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// Strongest first.
    pub findings: Vec<Finding>,
    pub skipped: Skipped,
    /// Findings left out because of the cap.
    pub capped: usize,
    /// Defects that are not in `findings`, either because `accept` refused them or because the cap
    /// left them out: the sources of the spots still keep clear of them ([`pieces`]).
    pub avoid: Vec<Finding>,
    /// Where the marks lie that were seen and refused ([`Skipped`]): a source clear of them too is preferred.
    pub refused: Discs,
    /// The scan has more ridge pixels than one run reads ([`MAX_RIDGE_PIXELS`]): the weakest were left out, so marks may
    /// be missing that no count states.
    pub truncated: bool,
}

/// Settings of [`detect`].
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// 0..100, higher finds fainter defects.
    pub sensitivity: f32,
    /// Only look inside this rectangle of the scan (x0, y0, x1, y1 in pixels).
    pub area: Option<[f64; 4]>,
    /// Most findings returned.
    pub max_findings: usize,
    /// Pixels per millimeter of film: from the file's resolution, else the long edge over a 36 mm
    /// frame. Sizes and edge widths are scaled from the 6400 dpi roll they were fitted on.
    pub px_per_mm: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options { sensitivity: 35.0, area: None, max_findings: 400, px_per_mm: REFERENCE_PX_PER_MM }
    }
}

/// Pixels per millimeter of film of the roll the thresholds were fitted on (6400 dpi: 4 µm pixels).
const REFERENCE_PX_PER_MM: f32 = 250.0;
/// Scales of the ridge detector in pixels at the reference resolution.
const BASE_SIGMAS: [f32; 6] = [1.0, 1.6, 2.6, 4.2, 7.0, 11.0];

/// The detector's scales for a scan of `k` times the reference resolution: the same physical sizes,
/// none finer than a pixel and none within 15 % of its neighbor.
fn sigmas(k: f32) -> Vec<f32> {
    let mut out: Vec<f32> = Vec::new();
    for b in BASE_SIGMAS {
        let s = (b * k).max(0.8);
        if out.last().is_none_or(|l| s > l * 1.15) {
            out.push(s);
        }
    }
    out
}
const TILE: usize = 512;
const BLOCK: usize = 64;
const EPS: f32 = 1.0 / 8192.0;
/// Most ridge pixels one run reads, the strongest first: it bounds the memory on a scan that is texture all over.
const MAX_RIDGE_PIXELS: usize = 4_000_000;
/// Tiles searched before their ridge pixels join the strongest so far: only a batch is held beyond [`MAX_RIDGE_PIXELS`].
const TILE_BATCH: usize = 32;
/// Largest candidate (pixels) examined: bigger ones are texture.
const MAX_CANDIDATE: usize = 20_000;

/// What a sensitivity means: the seed and grow strengths (in grain units), the least depth (natural
/// log of the transmittance ratio) and the widest edge (20 to 80 % rise, in pixels) of a defect.
/// Fitted on development frames of a 6400 dpi roll (`docs/film-defects.md`).
struct Thresholds {
    /// The scan's long axis is vertical (film scratches run along the strip: the long side of a frame).
    vertical: bool,
    /// Resolution relative to the reference.
    k: f32,
    z_hi: f32,
    z_lo: f32,
    depth: f32,
    rise: f32,
}

fn thresholds(sensitivity: f32, px_per_mm: f32) -> Thresholds {
    let k = if px_per_mm.is_finite() { (px_per_mm / REFERENCE_PX_PER_MM).clamp(0.05, 8.0) } else { 1.0 };
    let s = if sensitivity.is_finite() { sensitivity.clamp(0.0, 100.0) } else { 35.0 };
    let z_hi = 10.5 - 0.05 * s;
    Thresholds { vertical: false, k, z_hi, z_lo: 0.55 * z_hi, depth: 0.12 - 0.0008 * s, rise: ((4.0 + 0.04 * s) * k).max(1.2) }
}

/// The log planes of a scan, read from the source on demand.
struct Scan<'a> {
    src: &'a Rgb32f,
    /// Channel weights of the combined plane (sum 1).
    w: [f32; 3],
    /// Grain of the combined plane (log units).
    noise: f32,
    /// Grain of each channel.
    noise_c: [f32; 3],
}

impl<'a> Scan<'a> {
    #[inline]
    fn ln_px(&self, x: isize, y: isize) -> [f32; 3] {
        let x = x.clamp(0, self.src.width as isize - 1) as usize;
        let y = y.clamp(0, self.src.height as isize - 1) as usize;
        let p = self.src.data[y * self.src.width + x];
        [p[0].max(EPS).ln(), p[1].max(EPS).ln(), p[2].max(EPS).ln()]
    }

    #[inline]
    fn comb(&self, v: [f32; 3]) -> f32 {
        v[0] * self.w[0] + v[1] * self.w[1] + v[2] * self.w[2]
    }

    /// Bilinear log value of every channel at a point (pixel centers at `.5`).
    fn lc(&self, x: f32, y: f32) -> [f32; 3] {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as isize, y0 as isize);
        let a = self.ln_px(x0, y0);
        let b = self.ln_px(x0 + 1, y0);
        let c = self.ln_px(x0, y0 + 1);
        let d = self.ln_px(x0 + 1, y0 + 1);
        std::array::from_fn(|i| (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty) + (c[i] * (1.0 - tx) + d[i] * tx) * ty)
    }

    fn l(&self, x: f32, y: f32) -> f32 {
        self.comb(self.lc(x, y))
    }

    /// Weights and grain from a grid of samples: the spread of each channel's difference from the
    /// mean of its four neighbors two pixels away (a median absolute deviation, so defects and
    /// edges do not count).
    fn measure(src: &'a Rgb32f) -> Scan<'a> {
        let mut s = Scan { src, w: [1.0 / 3.0; 3], noise: 0.02, noise_c: [0.02; 3] };
        let n = 160usize;
        let mut dev: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for j in 0..n {
            for i in 0..n {
                let x = 4 + (i * (src.width.saturating_sub(8))) / n;
                let y = 4 + (j * (src.height.saturating_sub(8))) / n;
                let (x, y) = (x as isize, y as isize);
                let c = s.ln_px(x, y);
                let (l, r, u, d) = (s.ln_px(x - 2, y), s.ln_px(x + 2, y), s.ln_px(x, y - 2), s.ln_px(x, y + 2));
                for k in 0..3 {
                    dev[k].push(c[k] - 0.25 * (l[k] + r[k] + u[k] + d[k]));
                }
            }
        }
        let mut sig = [0.0f32; 3];
        for k in 0..3 {
            // the difference of a sample and four neighbors has 1.25 times the sample's variance
            sig[k] = (mad(&mut dev[k]) * 1.4826 / 1.118).max(1e-4);
        }
        let inv: Vec<f32> = sig.iter().map(|v| 1.0 / (v * v)).collect();
        let total: f32 = inv.iter().sum();
        s.w = [inv[0] / total, inv[1] / total, inv[2] / total];
        s.noise = (1.0 / total).sqrt();
        s.noise_c = sig;
        s
    }
}

/// Median absolute deviation from the median (reorders `v`).
fn mad(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let m = median(v);
    for x in v.iter_mut() {
        *x = (*x - m).abs();
    }
    median(v)
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let k = v.len() / 2;
    let (_, m, _) = v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    *m
}

fn kernel(sigma: f32, order: u8) -> Vec<f32> {
    let r = (3.0 * sigma).ceil() as i32;
    let mut k: Vec<f32> = (-r..=r)
        .map(|t| {
            let t = t as f32;
            let g = (-t * t / (2.0 * sigma * sigma)).exp();
            match order {
                0 => g,
                1 => -t / (sigma * sigma) * g,
                _ => (t * t / sigma.powi(4) - 1.0 / (sigma * sigma)) * g,
            }
        })
        .collect();
    let ts: Vec<f32> = (-r..=r).map(|t| t as f32).collect();
    match order {
        0 => {
            let s: f32 = k.iter().sum();
            k.iter_mut().for_each(|v| *v /= s);
        }
        1 => {
            let s: f32 = k.iter().zip(&ts).map(|(v, t)| -v * t).sum();
            k.iter_mut().for_each(|v| *v /= s);
        }
        _ => {
            let mean = k.iter().sum::<f32>() / k.len() as f32;
            k.iter_mut().for_each(|v| *v -= mean);
            let s: f32 = k.iter().zip(&ts).map(|(v, t)| v * t * t * 0.5).sum();
            k.iter_mut().for_each(|v| *v /= s);
        }
    }
    k
}

fn conv_x(src: &[f32], w: usize, h: usize, k: &[f32]) -> Vec<f32> {
    let r = (k.len() / 2) as isize;
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let o = &mut out[y * w..(y + 1) * w];
        for (x, ov) in o.iter_mut().enumerate() {
            let mut a = 0.0;
            for (i, kv) in k.iter().enumerate() {
                let xx = (x as isize + i as isize - r).clamp(0, w as isize - 1) as usize;
                a += kv * row[xx];
            }
            *ov = a;
        }
    }
    out
}

fn conv_y(src: &[f32], w: usize, h: usize, k: &[f32]) -> Vec<f32> {
    let r = (k.len() / 2) as isize;
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let o = &mut out[y * w..(y + 1) * w];
        for (i, kv) in k.iter().enumerate() {
            let yy = (y as isize + i as isize - r).clamp(0, h as isize - 1) as usize;
            let row = &src[yy * w..(yy + 1) * w];
            for (ov, rv) in o.iter_mut().zip(row) {
                *ov += kv * rv;
            }
        }
    }
    out
}

/// A ridge pixel that survived suppression.
#[derive(Clone, Copy)]
struct Cand {
    x: i32,
    y: i32,
    z: f32,
    sigma: f32,
}

/// Ridge pixels of the tile with core `[x0, x1) × [y0, y1)`.
fn tile_candidates(scan: &Scan<'_>, core: [usize; 4], z_lo: f32, sigmas: &[f32]) -> Vec<Cand> {
    let margin = (3.0 * sigmas.iter().cloned().fold(0.0, f32::max)).ceil() as usize + 8;
    let (w, h) = (scan.src.width, scan.src.height);
    let wx0 = core[0].saturating_sub(margin);
    let wy0 = core[1].saturating_sub(margin);
    let wx1 = (core[2] + margin).min(w);
    let wy1 = (core[3] + margin).min(h);
    let (ww, wh) = (wx1 - wx0, wy1 - wy0);
    let mut plane = Vec::with_capacity(ww * wh);
    for y in 0..wh {
        for x in 0..ww {
            plane.push(scan.comb(scan.ln_px((wx0 + x) as isize, (wy0 + y) as isize)));
        }
    }
    let n = ww * wh;
    let mut best_z = vec![f32::NEG_INFINITY; n];
    let mut nx = vec![0.0f32; n];
    let mut ny = vec![0.0f32; n];
    let mut sc = vec![0.0f32; n];
    let (bw, bh) = (ww.div_ceil(BLOCK), wh.div_ceil(BLOCK));
    for &sigma in sigmas {
        let (g0, g1, g2) = (kernel(sigma, 0), kernel(sigma, 1), kernel(sigma, 2));
        let a0 = conv_x(&plane, ww, wh, &g0);
        let a1 = conv_x(&plane, ww, wh, &g1);
        let a2 = conv_x(&plane, ww, wh, &g2);
        let lx = conv_y(&a1, ww, wh, &g0);
        let ly = conv_y(&a0, ww, wh, &g1);
        let lxx = conv_y(&a2, ww, wh, &g0);
        let lyy = conv_y(&a0, ww, wh, &g2);
        let lxy = conv_y(&a1, ww, wh, &g1);
        drop((a0, a1, a2));
        let s2 = sigma * sigma;
        let mut r = vec![0.0f32; n];
        let mut ang = vec![0.0f32; n];
        for i in 0..n {
            let (a, b, c) = (lxx[i], lxy[i], lyy[i]);
            let m = 0.5 * (a + c);
            let d = (0.25 * (a - c) * (a - c) + b * b).sqrt();
            r[i] = s2 * (m + d);
            ang[i] = 0.5 * (2.0 * b).atan2(a - c);
        }
        // grain of this scale per block
        let mut stats = vec![(0.0f32, 1.0f32); bw * bh];
        let mut buf: Vec<f32> = Vec::with_capacity(BLOCK * BLOCK / 4);
        for by in 0..bh {
            for bx in 0..bw {
                buf.clear();
                for y in ((by * BLOCK)..((by + 1) * BLOCK).min(wh)).step_by(2) {
                    for x in ((bx * BLOCK)..((bx + 1) * BLOCK).min(ww)).step_by(2) {
                        buf.push(r[y * ww + x]);
                    }
                }
                let m = median(&mut buf);
                let d = mad(&mut buf) * 1.4826;
                stats[by * bw + bx] = (m, d.max(1e-5));
            }
        }
        for y in 0..wh {
            for x in 0..ww {
                let i = y * ww + x;
                let l1 = r[i] / s2;
                if l1 <= 0.0 || (lx[i] * lx[i] + ly[i] * ly[i]).sqrt() > 0.5 * sigma * l1 {
                    continue;
                }
                let (m, d) = stats[(y / BLOCK) * bw + x / BLOCK];
                let z = (r[i] - m) / d;
                if z > best_z[i] {
                    best_z[i] = z;
                    nx[i] = ang[i].cos();
                    ny[i] = ang[i].sin();
                    sc[i] = sigma;
                }
            }
        }
    }
    let mut out = Vec::new();
    let at = |x: f32, y: f32| -> f32 {
        let (xi, yi) = (x.round() as isize, y.round() as isize);
        if xi < 0 || yi < 0 || xi >= ww as isize || yi >= wh as isize { f32::NEG_INFINITY } else { best_z[yi as usize * ww + xi as usize] }
    };
    for y in core[1]..core[3] {
        for x in core[0]..core[2] {
            let (lx, ly) = (x - wx0, y - wy0);
            let i = ly * ww + lx;
            let z = best_z[i];
            if z < z_lo {
                continue;
            }
            let (fx, fy) = (lx as f32, ly as f32);
            if z < at(fx + nx[i], fy + ny[i]) || z < at(fx - nx[i], fy - ny[i]) {
                continue;
            }
            out.push(Cand { x: x as i32, y: y as i32, z, sigma: sc[i] });
        }
    }
    out
}

struct Dsu(Vec<u32>);

impl Dsu {
    fn find(&mut self, mut a: u32) -> u32 {
        while self.0[a as usize] != a {
            let p = self.0[a as usize];
            self.0[a as usize] = self.0[p as usize];
            a = p;
        }
        a
    }
    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

/// Why a candidate was left out.
enum Reject {
    Weak,
    Shape,
    Edge,
    Colored,
    Glow,
    Soft,
    Line,
}

/// Depth and asymmetry of a stroke or speck against its flanks, for the combined plane and each channel.
struct Evidence {
    depth: f32,
    asym: f32,
    flat: f32,
    /// How much brighter the surround farther out is than the flanks (a halo).
    glow: f32,
    /// Spread of the surround farther out (a speck's): how busy the scene is around it.
    activity: f32,
    channel: [f32; 3],
}

fn median_of(v: &mut [f32]) -> f32 {
    median(v)
}

/// Evidence along a polyline: flanks at `d` pixels on both sides.
fn stroke_evidence(scan: &Scan<'_>, path: &[(f32, f32)], d: f32, k: f32) -> Option<Evidence> {
    if path.len() < 2 {
        return None;
    }
    let mut depth = Vec::new();
    let mut asym = Vec::new();
    let mut far_asym = Vec::new();
    let mut flat = Vec::new();
    let mut act = Vec::new();
    let mut glow = Vec::new();
    let mut ch: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let nb = 3usize;
    for i in 0..path.len() {
        let (a, b) = (path[i.saturating_sub(nb)], path[(i + nb).min(path.len() - 1)]);
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let tl = tx.hypot(ty);
        if tl < 1e-3 {
            continue;
        }
        let (tx, ty) = (tx / tl, ty / tl);
        let (nx, ny) = (-ty, tx);
        let p = path[i];
        let mut c = [0.0f32; 3];
        let mut fl = [0.0f32; 3];
        let mut fr = [0.0f32; 3];
        let mut fl2 = [0.0f32; 3];
        let mut fr2 = [0.0f32; 3];
        let offs = [-2.0f32 * k, 0.0, 2.0 * k];
        for t in offs {
            let q = (p.0 + tx * t, p.1 + ty * t);
            let cc = scan.lc(q.0, q.1);
            let l = scan.lc(q.0 + nx * d, q.1 + ny * d);
            let r = scan.lc(q.0 - nx * d, q.1 - ny * d);
            let l2 = scan.lc(q.0 + nx * 2.0 * d, q.1 + ny * 2.0 * d);
            let r2 = scan.lc(q.0 - nx * 2.0 * d, q.1 - ny * 2.0 * d);
            for j in 0..3 {
                c[j] += cc[j] / 3.0;
                fl[j] += l[j] / 3.0;
                fr[j] += r[j] / 3.0;
                fl2[j] += l2[j] / 3.0;
                fr2[j] += r2[j] / 3.0;
            }
        }
        let (cm, lm, rm) = (scan.comb(c), scan.comb(fl), scan.comb(fr));
        depth.push(0.5 * (lm + rm) - cm);
        asym.push(lm - rm);
        far_asym.push(scan.comb(fl2) - scan.comb(fr2));
        flat.push(lm.min(rm) - cm);
        if i % 5 == 0 {
            // the scene around this point of the stroke: spread of a ring well outside the flanks
            let reach = (4.0 * d).max(30.0 * k);
            // (to the sides only: along the stroke the ring would read the stroke itself)
            let base = ty.atan2(tx);
            let mut ring: Vec<f32> = [50.0f32, 90.0, 130.0, -50.0, -90.0, -130.0]
                .iter()
                .map(|deg| {
                    let a = base + deg.to_radians();
                    scan.l(p.0 + a.cos() * reach, p.1 + a.sin() * reach)
                })
                .collect();
            ring.sort_by(|a, b| a.total_cmp(b));
            act.push(ring[5] - ring[0]);
        }
        glow.push(0.5 * (scan.comb(fl2) + scan.comb(fr2)) - 0.5 * (lm + rm));
        for j in 0..3 {
            ch[j].push(0.5 * (fl[j] + fr[j]) - c[j]);
        }
    }
    if depth.is_empty() {
        return None;
    }
    let dm = median_of(&mut depth);
    // a steady gradient across the stroke doubles from the near flanks to the far ones; a step edge
    // does not: what the gradient explains is removed
    let (a1, a2) = (median_of(&mut asym), median_of(&mut far_asym));
    let am = (2.0 * a1 - a2).abs().min(a1.abs());
    let good = flat.iter().filter(|f| **f >= 0.5 * dm).count() as f32 / flat.len() as f32;
    Some(Evidence {
        depth: dm,
        asym: am,
        flat: good,
        glow: median_of(&mut glow),
        activity: if act.is_empty() { 0.0 } else { median_of(&mut act) },
        channel: [median_of(&mut ch[0]), median_of(&mut ch[1]), median_of(&mut ch[2])],
    })
}

fn channels_neutral(scan: &Scan<'_>, e: &Evidence) -> bool {
    let mean = (e.channel[0] + e.channel[1] + e.channel[2]) / 3.0;
    let mn = e.channel.iter().cloned().fold(f32::INFINITY, f32::min);
    let mx = e.channel.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
    let slack = scan.noise_c.iter().cloned().fold(0.0, f32::max) * 0.5;
    mn > -slack && mn >= 0.45 * mean - slack && mx <= 2.2 * mn.max(0.02) + slack
}

/// Evidence of a compact defect at `c` with radius `r0`.
fn speck_evidence(scan: &Scan<'_>, c: (f32, f32), r0: f32, k: f32) -> Evidence {
    let rho = 1.6 * r0 + 2.5 * k;
    let mut sectors = [[0.0f32; 3]; 8];
    for (j, s) in sectors.iter_mut().enumerate() {
        for q in 0..3 {
            let a = (j as f32 + (q as f32 - 1.0) * 0.28) / 8.0 * std::f32::consts::TAU;
            let v = scan.lc(c.0 + a.cos() * (rho + q as f32 * 0.5), c.1 + a.sin() * (rho + q as f32 * 0.5));
            for k in 0..3 {
                s[k] += v[k] / 3.0;
            }
        }
    }
    let mut cen = [0.0f32; 3];
    let cr = (r0 * 0.5).max(0.7);
    let offs = [(0.0, 0.0), (cr, 0.0), (-cr, 0.0), (0.0, cr), (0.0, -cr)];
    for (dx, dy) in offs {
        let v = scan.lc(c.0 + dx, c.1 + dy);
        for k in 0..3 {
            cen[k] += v[k] / 5.0;
        }
    }
    let comb: Vec<f32> = sectors.iter().map(|s| scan.comb(*s)).collect();
    let cm = scan.comb(cen);
    let mut sorted = comb.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let med = 0.5 * (sorted[3] + sorted[4]);
    let depth = med - cm;
    let asym = sorted[6] - sorted[1];
    let good = comb.iter().filter(|s| **s - cm >= 0.5 * depth).count();
    // halo: the ring farther out is brighter than the near ring when the center sits in a glow
    let mut far = 0.0;
    let mut ring = Vec::with_capacity(16);
    for j in 0..16 {
        let a = j as f32 / 16.0 * std::f32::consts::TAU;
        let v = scan.l(c.0 + a.cos() * rho * 2.2, c.1 + a.sin() * rho * 2.2);
        far += v / 16.0;
        ring.push(v);
    }
    ring.sort_by(|a, b| a.total_cmp(b));
    let activity = ring[13] - ring[2];
    let near = comb.iter().sum::<f32>() / 8.0;
    let mut channel = [0.0f32; 3];
    for k in 0..3 {
        let mut v: Vec<f32> = sectors.iter().map(|s| s[k]).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        channel[k] = 0.5 * (v[3] + v[4]) - cen[k];
    }
    Evidence { depth, asym, flat: good as f32 / 8.0, glow: far - near, activity, channel }
}

/// The longest chain of a candidate's pixels, in pixel centers: two breadth-first passes.
fn longest_path(comp: &[Cand]) -> Vec<(f32, f32)> {
    if comp.len() == 1 {
        return vec![(comp[0].x as f32 + 0.5, comp[0].y as f32 + 0.5)];
    }
    let index: HashMap<(i32, i32), usize> = comp.iter().enumerate().map(|(i, c)| ((c.x, c.y), i)).collect();
    let bfs = |from: usize| -> (usize, Vec<usize>) {
        let mut parent = vec![usize::MAX; comp.len()];
        let mut dist = vec![u32::MAX; comp.len()];
        dist[from] = 0;
        let mut queue = std::collections::VecDeque::from([from]);
        let mut last = from;
        while let Some(i) = queue.pop_front() {
            last = i;
            let c = comp[i];
            for dy in -2..=2 {
                for dx in -2..=2 {
                    if let Some(&j) = index.get(&(c.x + dx, c.y + dy))
                        && dist[j] == u32::MAX
                    {
                        dist[j] = dist[i] + 1;
                        parent[j] = i;
                        queue.push_back(j);
                    }
                }
            }
        }
        (last, parent)
    };
    let (a, _) = bfs(0);
    let (b, parent) = bfs(a);
    let mut path = Vec::new();
    let mut i = b;
    while i != usize::MAX {
        path.push((comp[i].x as f32 + 0.5, comp[i].y as f32 + 0.5));
        i = parent[i];
    }
    path
}

fn path_len(p: &[(f32, f32)]) -> f32 {
    p.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum()
}

/// `p` resampled every `step` pixels along its length (both ends kept).
fn resample(p: &[(f32, f32)], step: f32) -> Vec<(f32, f32)> {
    let Some(&first) = p.first() else { return Vec::new() };
    let mut out = vec![first];
    let mut carry = 0.0f32;
    for w in p.windows(2) {
        let seg = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        if seg <= 0.0 {
            continue;
        }
        let mut t = step - carry;
        while t <= seg {
            let u = t / seg;
            out.push((w[0].0 + (w[1].0 - w[0].0) * u, w[0].1 + (w[1].1 - w[0].1) * u));
            t += step;
        }
        carry = seg - (t - step);
    }
    let last = p[p.len() - 1];
    if out.last().is_none_or(|l| (l.0 - last.0).hypot(l.1 - last.1) > step * 0.3) {
        out.push(last);
    }
    out
}

/// Width at half depth and 20 to 80 % rise width of a dark profile `p` of 33 samples `step` apart,
/// the minimum near the middle.
fn profile_metrics(p: &[f32], step: f32) -> (f32, f32) {
    let bg = 0.5 * (p[..4].iter().sum::<f32>() / 4.0 + p[29..].iter().sum::<f32>() / 4.0);
    let (mid, cen) = p.iter().enumerate().skip(10).take(13).fold((16, f32::INFINITY), |m, (k, v)| if *v < m.1 { (k, *v) } else { m });
    let depth = (bg - cen).max(1e-6);
    let level = |f: f32| cen + f * depth;
    let (mut lo, mut hi) = (mid, mid);
    while lo > 0 && p[lo - 1] < level(0.5) {
        lo -= 1;
    }
    while hi + 1 < p.len() && p[hi + 1] < level(0.5) {
        hi += 1;
    }
    // rise: from the 20 % to the 80 % level going out from the middle, each side
    let mut rises = Vec::new();
    for dir in [-1i32, 1] {
        let (mut a, mut b) = (None, None);
        for k in 0..=16 {
            let i = mid as i32 + dir * k;
            if i < 0 || i as usize >= p.len() {
                break;
            }
            let v = p[i as usize];
            if a.is_none() && v >= level(0.2) {
                a = Some(k);
            }
            if b.is_none() && v >= level(0.8) {
                b = Some(k);
                break;
            }
        }
        if let (Some(a), Some(b)) = (a, b) {
            rises.push((b - a) as f32 * step);
        }
    }
    let rise = if rises.is_empty() { 16.0 * step } else { rises.iter().sum::<f32>() / rises.len() as f32 };
    (step * (hi - lo + 1) as f32, rise)
}

/// Median width and rise of a stroke from the profiles across it.
fn stroke_width(scan: &Scan<'_>, path: &[(f32, f32)], sigma: f32, k: f32) -> (f32, f32) {
    let reach = (3.5 * sigma).max(8.0 * k.max(0.4));
    let step = reach / 16.0;
    let (mut ws, mut rs) = (Vec::new(), Vec::new());
    for i in (0..path.len()).step_by(3) {
        let (a, b) = (path[i.saturating_sub(3)], path[(i + 3).min(path.len() - 1)]);
        let tl = (b.0 - a.0).hypot(b.1 - a.1);
        if tl < 1e-3 {
            continue;
        }
        let (tx, ty, nx, ny) = ((b.0 - a.0) / tl, (b.1 - a.1) / tl, -(b.1 - a.1) / tl, (b.0 - a.0) / tl);
        let p: Vec<f32> = (0..33)
            .map(|k| {
                let t = -reach + step * k as f32;
                (-1..=1).map(|j| scan.l(path[i].0 + nx * t + tx * j as f32, path[i].1 + ny * t + ty * j as f32)).sum::<f32>() / 3.0
            })
            .collect();
        let (w, r) = profile_metrics(&p, step);
        ws.push(w);
        rs.push(r);
    }
    (median(&mut ws).max(1.0), median(&mut rs))
}

/// Width and rise of a compact defect from profiles through its center in four directions.
fn speck_profile(scan: &Scan<'_>, c: (f32, f32), r0: f32, k: f32) -> (f32, f32) {
    let reach = 1.6 * r0 + 6.0 * k;
    let step = reach / 16.0;
    let (mut ws, mut rs) = (Vec::new(), Vec::new());
    for d in 0..4 {
        let a = d as f32 / 4.0 * std::f32::consts::PI;
        let p: Vec<f32> = (0..33)
            .map(|k| {
                let t = -reach + step * k as f32;
                scan.l(c.0 + a.cos() * t, c.1 + a.sin() * t)
            })
            .collect();
        let (w, r) = profile_metrics(&p, step);
        ws.push(w);
        rs.push(r);
    }
    (median(&mut ws), median(&mut rs))
}

/// Radius of the part of the disc of radius `rho` around `c` that is darker than half way between
/// its darkest pixel and the depth `depth` above it.
fn half_depth_radius(scan: &Scan<'_>, c: (f32, f32), rho: f32, depth: f32) -> f32 {
    let mut cv = f32::INFINITY;
    for dy in -1..=1 {
        for dx in -1..=1 {
            cv = cv.min(scan.l(c.0 + dx as f32, c.1 + dy as f32));
        }
    }
    let thr = cv + 0.5 * depth.max(0.0);
    let steps = (rho * 4.0).ceil() as i32;
    let mut count = 0;
    for j in -steps..=steps {
        for i in -steps..=steps {
            let (dx, dy) = (i as f32 * 0.25, j as f32 * 0.25);
            if dx.hypot(dy) <= rho && scan.l(c.0 + dx, c.1 + dy) <= thr {
                count += 1;
            }
        }
    }
    (count as f32 * 0.0625 / std::f32::consts::PI).sqrt().clamp(0.8, 80.0)
}

/// The darkest spot (mean of five samples) within `reach` pixels of `c`.
fn darkest_near(scan: &Scan<'_>, c: (f32, f32), reach: f32) -> (f32, f32) {
    let mut best = (f32::INFINITY, c);
    let n = reach.ceil() as i32;
    for j in -n..=n {
        for i in -n..=n {
            let q = (c.0 + i as f32, c.1 + j as f32);
            // (past the edge the scan repeats its last pixels, as dark as the speck there)
            let on_scan = q.0 >= 0.0 && q.1 >= 0.0 && q.0 <= scan.src.width as f32 && q.1 <= scan.src.height as f32;
            if (i as f32).hypot(j as f32) > reach || !on_scan {
                continue;
            }
            let v =
                (scan.l(q.0, q.1) * 2.0 + scan.l(q.0 - 1.0, q.1) + scan.l(q.0 + 1.0, q.1) + scan.l(q.0, q.1 - 1.0) + scan.l(q.0, q.1 + 1.0)) / 6.0;
            if v < best.0 {
                best = (v, q);
            }
        }
    }
    best.1
}

fn analyze(scan: &Scan<'_>, comp: &[Cand], th: &Thresholds) -> Result<Finding, Reject> {
    let (z_hi, d_min, k) = (th.z_hi, th.depth, th.k);
    let n = comp.len();
    let zmax = comp.iter().map(|c| c.z).fold(0.0, f32::max);
    let mut sg: Vec<f32> = comp.iter().map(|c| c.sigma).collect();
    let sigma = median(&mut sg);
    let path = longest_path(comp);
    let len = path_len(&path);
    let sf = scan.noise * 0.6;
    let (w_prof, rise_s) = if path.len() >= 2 { stroke_width(scan, &resample(&path, (2.0 * k).max(1.0)), sigma, k) } else { (0.0, 0.0) };
    let (x0, x1) = (comp.iter().map(|c| c.x).min().unwrap_or(0), comp.iter().map(|c| c.x).max().unwrap_or(0));
    let (y0, y1) = (comp.iter().map(|c| c.y).min().unwrap_or(0), comp.iter().map(|c| c.y).max().unwrap_or(0));
    let extent = ((x1 - x0).max(y1 - y0) + 1) as f32;
    if extent <= (2.0 * sigma + 4.0 * k).max(2.0 * w_prof) {
        // speck
        let c = (comp.iter().map(|c| c.x as f32 + 0.5).sum::<f32>() / n as f32, comp.iter().map(|c| c.y as f32 + 0.5).sum::<f32>() / n as f32);
        let c = darkest_near(scan, c, 0.7 * sigma + 2.0);
        // the radius and the evidence depend on each other: start small, measure, repeat
        let mut r0 = 0.7 * sigma + 1.0;
        let mut e = speck_evidence(scan, c, r0, k);
        for _ in 0..4 {
            // (a blob's radius is about 1.4 times the scale it is strongest at: the cap keeps grain from growing it)
            r0 = half_depth_radius(scan, c, 1.6 * r0 + 2.5 * k, e.depth).min(2.2 * sigma + 2.0);
            e = speck_evidence(scan, c, r0, k);
        }
        let (_, rise) = speck_profile(scan, c, r0, k);
        if e.depth < d_min {
            return Err(Reject::Weak);
        }
        // a wide defect may have a wide edge, in proportion: a Gaussian blob's rise is 0.7 of its width
        // (a speck on a smooth surround is not mistaken for scene structure: its edge may be soft)
        let smooth = e.activity <= (0.4 * e.depth).max(8.0 * sf);
        // (a speck inside busy structure is a highlight or a detail of the scene)
        if e.activity > 1.0 * e.depth.max(8.0 * sf) {
            return Err(Reject::Edge);
        }
        if !smooth && rise > th.rise.max(0.8 * r0) {
            return Err(Reject::Soft);
        }
        if e.flat < 0.62 || e.asym > 0.4 * e.depth + 2.0 * sf {
            return Err(Reject::Edge);
        }
        if !channels_neutral(scan, &e) {
            return Err(Reject::Colored);
        }
        if e.glow > 0.2 * e.depth + sf {
            return Err(Reject::Glow);
        }
        let r_def = r0;
        if 2.0 * r_def > (0.4 * th.k * REFERENCE_PX_PER_MM).max(16.0 * k) {
            return Err(Reject::Shape);
        }
        return Ok(Finding { kind: Kind::Speck, points: vec![c], radius: r_def, strength: (zmax / z_hi).min(e.depth / d_min) });
    }
    // stroke
    let w = w_prof;
    // (hairs and scratches are under 0.05 mm wide; wider soft lines are folds and shadows of the scene)
    if w > 0.05 * k * REFERENCE_PX_PER_MM {
        return Err(Reject::Shape);
    }
    // ridge pixels per pixel of length: about 1 to 2 for a line, more where it branches or is texture
    let branch = n as f32 / len.max(1.0);
    let chord = (path[0].0 - path[path.len() - 1].0).hypot(path[0].1 - path[path.len() - 1].1);
    if branch > 4.0 || (chord < 2.0 * w && len > 8.0 * w) {
        return Err(Reject::Shape);
    }
    let straight = chord / len.max(1e-3);
    let scratch = straight >= 0.97 && len >= 0.7 * REFERENCE_PX_PER_MM * k;
    // a long straight line that does not run along the strip is a wire, a rail or an edge of the scene
    if scratch && len >= 2.0 * REFERENCE_PX_PER_MM * k {
        let (dx, dy) = ((path[0].0 - path[path.len() - 1].0).abs(), (path[0].1 - path[path.len() - 1].1).abs());
        let along = if th.vertical { dy } else { dx };
        if along < chord * 6f32.to_radians().cos() {
            return Err(Reject::Line);
        }
    }
    if !scratch && len > 8.0 * REFERENCE_PX_PER_MM * k {
        return Err(Reject::Shape);
    }
    // corners and curl
    let step = (3.0 * w).max(6.0 * k);
    let rough = resample(&path, step);
    // (the ridge pixels jitter by a pixel: average neighbors before measuring angles)
    let coarse: Vec<(f32, f32)> = (0..rough.len())
        .map(|k| {
            let (a, b) = (rough[k.saturating_sub(1)], rough[(k + 1).min(rough.len() - 1)]);
            if k == 0 || k + 1 == rough.len() {
                rough[k]
            } else {
                (0.25 * a.0 + 0.5 * rough[k].0 + 0.25 * b.0, 0.25 * a.1 + 0.5 * rough[k].1 + 0.25 * b.1)
            }
        })
        .collect();
    let mut total = 0.0f32;
    for k in 2..coarse.len() {
        let (a, b, c) = (coarse[k - 2], coarse[k - 1], coarse[k]);
        let (h0, h1) = ((b.1 - a.1).atan2(b.0 - a.0), (c.1 - b.1).atan2(c.0 - b.0));
        let mut d = (h1 - h0).abs();
        if d > std::f32::consts::PI {
            d = std::f32::consts::TAU - d;
        }
        if d > 70f32.to_radians() {
            return Err(Reject::Shape);
        }
        total += d;
    }
    if total > 400f32.to_radians() {
        return Err(Reject::Shape);
    }
    let pts = resample(&path, (2.0 * k).max(1.0));
    let e = stroke_evidence(scan, &pts, w + 2.0 * k, k).ok_or(Reject::Shape)?;
    // strokes are where scene structure (wires, edges, text) gets in: they need more depth
    if e.depth < 1.5 * d_min {
        return Err(Reject::Weak);
    }
    if rise_s > th.rise {
        return Err(Reject::Soft);
    }
    // (a line in a busy scene is a wire, a frame or a fold; a hair lies on a calm surround)
    if e.activity > (0.7 * e.depth).max(8.0 * sf) || e.flat < 0.85 || e.asym > 0.25 * e.depth + 2.0 * sf {
        return Err(Reject::Edge);
    }
    if !channels_neutral(scan, &e) {
        return Err(Reject::Colored);
    }
    if e.glow > 0.2 * e.depth + sf {
        return Err(Reject::Glow);
    }
    let kind = if scratch { Kind::Scratch } else { Kind::Fiber };
    Ok(Finding { kind, points: pts, radius: (w / 2.0).max(0.7), strength: (zmax / z_hi).min(e.depth / d_min) })
}

/// Dust, hairs and scratches on `src`, a film scan (linear values, dark = dense). `cancel` is
/// checked between tiles, while the candidates are grouped and before each is analyzed;
/// `progress(done, total)` counts tiles.
pub fn detect(src: &Rgb32f, opts: &Options, cancel: &AtomicBool, progress: &(dyn Fn(usize, usize) + Sync)) -> Found {
    detect_where(src, opts, cancel, progress, &|_| true)
}

/// [`detect`] returning only the findings `accept` takes. It is applied before the cap, so findings
/// the caller would drop afterwards do not use up `opts.max_findings`.
pub fn detect_where(
    src: &Rgb32f,
    opts: &Options,
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
    accept: &dyn Fn(&Finding) -> bool,
) -> Found {
    let (w, h) = (src.width, src.height);
    if w < 32 || h < 32 || src.data.len() < w * h {
        return Found::default();
    }
    let scan = Scan::measure(src);
    let th = thresholds(opts.sensitivity, opts.px_per_mm);
    let th = Thresholds { vertical: h > w, ..th };
    let sigma_set = sigmas(th.k);
    let z_lo = th.z_lo;
    let clampi = |v: f64, hi: usize| if v.is_finite() { v.round().clamp(0.0, hi as f64) as usize } else { 0 };
    let (ax0, ay0, ax1, ay1) = match opts.area {
        Some(a) => (clampi(a[0], w), clampi(a[1], h), clampi(a[2], w), clampi(a[3], h)),
        None => (0, 0, w, h),
    };
    if ax1 <= ax0 || ay1 <= ay0 {
        return Found::default();
    }
    let mut tiles = Vec::new();
    for y in (ay0..ay1).step_by(TILE) {
        for x in (ax0..ax1).step_by(TILE) {
            tiles.push([x, y, (x + TILE).min(ax1), (y + TILE).min(ay1)]);
        }
    }
    let total = tiles.len();
    let done = Mutex::new(0);
    let search = |t: &[usize; 4]| {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let c = tile_candidates(&scan, *t, z_lo, &sigma_set);
        // counted and reported under one lock: the last count reported is the last tile's
        let mut n = done.lock().unwrap_or_else(PoisonError::into_inner);
        *n += 1;
        progress(*n, total);
        drop(n);
        c
    };
    let mut strongest = Strongest::new(MAX_RIDGE_PIXELS);
    for batch in tiles.chunks(TILE_BATCH) {
        let per: Vec<Vec<Cand>> = batch.par_iter().map(search).collect();
        if cancel.load(Ordering::Relaxed) {
            return Found::default();
        }
        strongest.add(per);
    }
    let Strongest { kept: cands, truncated, .. } = strongest;
    let index: HashMap<(i32, i32), u32> = cands.iter().enumerate().map(|(i, c)| ((c.x, c.y), i as u32)).collect();
    let mut dsu = Dsu((0..cands.len() as u32).collect());
    for (i, c) in cands.iter().enumerate() {
        if i % 8192 == 0 && cancel.load(Ordering::Relaxed) {
            return Found::default();
        }
        for dy in 0..=2 {
            for dx in -2..=2 {
                if dy == 0 && dx <= 0 {
                    continue;
                }
                if let Some(&j) = index.get(&(c.x + dx, c.y + dy)) {
                    dsu.union(i as u32, j);
                }
            }
        }
    }
    // in the order of their first candidates, which findings of equal strength keep when they are sorted:
    // two runs on one scan cap the same ones
    let mut groups: Vec<Vec<Cand>> = Vec::new();
    let mut group_of: HashMap<u32, usize> = HashMap::new();
    for i in 0..cands.len() {
        if i % 8192 == 0 && cancel.load(Ordering::Relaxed) {
            return Found::default();
        }
        let r = dsu.find(i as u32);
        let g = *group_of.entry(r).or_insert(groups.len());
        if g == groups.len() {
            groups.push(Vec::new());
        }
        groups[g].push(cands[i]);
    }
    let mut skipped = Skipped::default();
    groups.retain(|g| g.iter().any(|c| c.z >= th.z_hi));
    // (a cancelled run returns right after, so the verdict of a skipped component does not matter)
    let verdict = |c: &Vec<Cand>| {
        if cancel.load(Ordering::Relaxed) || c.len() > MAX_CANDIDATE { Err(Reject::Shape) } else { analyze(&scan, c, &th) }
    };
    let results: Vec<Result<Finding, Reject>> = groups.par_iter().map(verdict).collect();
    if cancel.load(Ordering::Relaxed) {
        return Found::default();
    }
    let refused = refused_marks(groups.iter().zip(&results).filter(|(_, r)| r.is_err()).flat_map(|(g, _)| g));
    let refused: Vec<(f32, f32, f32)> = refused.collect();
    let mut findings = Vec::new();
    for r in results {
        match r {
            Ok(f) => findings.push(f),
            Err(Reject::Weak) => skipped.weak += 1,
            Err(Reject::Shape) => skipped.shape += 1,
            Err(Reject::Edge) => skipped.edge += 1,
            Err(Reject::Colored) => skipped.colored += 1,
            Err(Reject::Glow) => skipped.glow += 1,
            Err(Reject::Soft) => skipped.soft += 1,
            Err(Reject::Line) => skipped.line += 1,
        }
    }
    findings.sort_by(|a, b| b.strength.total_cmp(&a.strength));
    drop_repeats(&mut findings);
    let families = drop_parallel_families(&mut findings, &mut skipped, cancel);
    let families = families.iter().flat_map(|f| f.points.iter().map(|q| (q.0, q.1, f.radius)));
    let refused = Discs::new(refused.into_iter().chain(families));
    let (findings, avoid, capped) = select(findings, opts.max_findings, cancel, accept);
    if cancel.load(Ordering::Relaxed) {
        return Found::default();
    }
    Found { findings, skipped, capped, avoid, refused, truncated }
}

/// The `max` strongest candidates of those added so far, the first added of equally strong ones. How they were split
/// into batches does not change them.
struct Strongest {
    max: usize,
    /// In the order they were added, and strongest first once `truncated`.
    kept: Vec<Cand>,
    /// Whether any was left out.
    truncated: bool,
}

impl Strongest {
    fn new(max: usize) -> Self {
        Strongest { max, kept: Vec::new(), truncated: false }
    }

    /// Adds the candidates of a batch of tiles.
    fn add(&mut self, batch: Vec<Vec<Cand>>) {
        // (once some were left out, one that is not stronger than the weakest kept cannot enter)
        let floor = if self.truncated { self.kept.last().map(|c| c.z) } else { None };
        let enters = |c: &Cand| floor.is_none_or(|f| c.z.total_cmp(&f).is_gt());
        self.kept.extend(batch.into_iter().flatten().filter(enters));
        if self.kept.len() > self.max {
            // (a stable sort: equally strong ones stay in the order they were added)
            self.kept.sort_by(|a, b| b.z.total_cmp(&a.z));
            self.kept.truncate(self.max);
            self.truncated = true;
        }
    }
}

/// Discs over refused ridge pixels: one for each 8 px square that has any, wide enough for every mark in it.
fn refused_marks<'a>(cands: impl Iterator<Item = &'a Cand>) -> impl Iterator<Item = (f32, f32, f32)> {
    let mut squares: HashMap<(i32, i32), f32> = HashMap::new();
    let middle = |s: (i32, i32)| (s.0 as f32 * 8.0 + 4.0, s.1 as f32 * 8.0 + 4.0);
    for c in cands {
        let square = (c.x / 8, c.y / 8);
        let m = middle(square);
        let reach = (c.x as f32 + 0.5 - m.0).hypot(c.y as f32 + 0.5 - m.1) + 1.4 * c.sigma;
        let r = squares.entry(square).or_insert(reach);
        *r = r.max(reach);
    }
    squares.into_iter().map(move |(s, r)| (middle(s).0, middle(s).1, r))
}

/// Of `findings` (strongest first), at most `max` that `accept` takes, the others, and how many that it takes the limit left
/// out.
fn select(findings: Vec<Finding>, max: usize, cancel: &AtomicBool, accept: &dyn Fn(&Finding) -> bool) -> (Vec<Finding>, Vec<Finding>, usize) {
    let (mut taken, mut others, mut capped) = (Vec::new(), Vec::new(), 0);
    for f in findings {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if !accept(&f) {
            others.push(f);
        } else if taken.len() < max {
            taken.push(f);
        } else {
            capped += 1;
            others.push(f);
        }
    }
    (taken, others, capped)
}

/// Keeps the first of findings in the same place and of the same size: two candidates beside one mark can both settle on its
/// darkest point.
fn drop_repeats(findings: &mut Vec<Finding>) {
    let mut seen: std::collections::HashSet<(u32, Vec<(u32, u32)>)> = Default::default();
    findings.retain(|f| seen.insert((f.radius.to_bits(), f.points.iter().map(|p| (p.0.to_bits(), p.1.to_bits())).collect())));
}

/// Strokes with four or more neighbors of nearly the same direction close by (railings, lines of
/// text, grids) belong to the scene. Returns those taken out of `findings`.
fn drop_parallel_families(findings: &mut Vec<Finding>, skipped: &mut Skipped, cancel: &AtomicBool) -> Vec<Finding> {
    // how close: 40 widths, and at least 80 pixels, the side of a bucket. A stroke reads the buckets in its own reach and
    // stops at the fourth neighbor, so the work follows the area the strokes cover, not the square of their number
    const BUCKET: f32 = 80.0;
    let reach = |radius: f32| BUCKET * radius.max(1.0);
    let bucket = |m: (f32, f32)| ((m.0 / BUCKET) as i32, (m.1 / BUCKET) as i32);
    // the middle and the direction of each stroke
    let info: Vec<Option<((f32, f32), f32)>> = findings
        .iter()
        .map(|f| {
            if f.kind == Kind::Speck || f.points.len() < 2 {
                return None;
            }
            let (a, b) = (f.points[0], f.points[f.points.len() - 1]);
            Some(((0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1)), (b.1 - a.1).atan2(b.0 - a.0).rem_euclid(std::f32::consts::PI)))
        })
        .collect();
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, o) in info.iter().enumerate() {
        if let Some((m, _)) = o {
            grid.entry(bucket(*m)).or_default().push(i);
        }
    }
    let in_family = |i: usize| {
        let Some((m, ang)) = info[i] else { return false };
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let reach = reach(findings[i].radius);
        let near = |j: &&usize| {
            info[**j].is_some_and(|(m2, ang2)| {
                let d = (ang - ang2).abs();
                let d = d.min(std::f32::consts::PI - d);
                **j != i && (m.0 - m2.0).hypot(m.1 - m2.1) <= reach && d < 15f32.to_radians()
            })
        };
        let (n, (cx, cy)) = ((reach / BUCKET).ceil() as i32, bucket(m));
        let cells = (-n..=n).flat_map(|dy| (-n..=n).map(move |dx| (cx + dx, cy + dy)));
        cells.filter_map(|c| grid.get(&c)).flatten().filter(near).nth(3).is_some()
    };
    let family: Vec<bool> = (0..findings.len()).into_par_iter().map(in_family).collect();
    let (dropped, kept): (Vec<_>, Vec<_>) = std::mem::take(findings).into_iter().zip(family).partition(|(_, family)| *family);
    *findings = kept.into_iter().map(|(f, _)| f).collect();
    skipped.parallel += dropped.len();
    dropped.into_iter().map(|(f, _)| f).collect()
}

/// A scan point (pixels, centers at `.5`) in the scan after `o` turned it (`Rgb32f::oriented`);
/// `w`, `h` are the scan's own size.
pub fn to_oriented(o: Orientation, w: usize, h: usize, p: (f64, f64)) -> (f64, f64) {
    let (w, h) = (w as f64, h as f64);
    match o {
        Orientation::Normal => p,
        Orientation::FlipH => (w - p.0, p.1),
        Orientation::Rotate180 => (w - p.0, h - p.1),
        Orientation::FlipV => (p.0, h - p.1),
        Orientation::Transpose => (p.1, p.0),
        Orientation::Rotate90 => (h - p.1, p.0),
        Orientation::Transverse => (h - p.1, w - p.0),
        Orientation::Rotate270 => (p.1, w - p.0),
    }
}

/// A heal spot in scan pixels: a dot (one point) or a stroke, `radius` the spot's radius, `offset`
/// where its source patch lies relative to the target.
#[derive(Clone, Debug)]
pub struct Piece {
    pub points: Vec<(f32, f32)>,
    pub radius: f32,
    pub offset: Option<(f32, f32)>,
    /// The finding it covers: its index in what [`pieces`] was given (0 from [`footprint`]), so that a long finding's
    /// pieces can be kept or left out together.
    pub finding: usize,
}

/// The spots that cover `f`: a dot for a speck, strokes of at most 16 radii for a fiber or scratch
/// (a spot costs its box times its points). Radii are the defect's plus a margin so that it lies
/// inside the part of the spot that replaces fully (feather 30: 0.76 of the radius), held to
/// `min_r..=max_r`.
pub fn footprint(f: &Finding, min_r: f32, max_r: f32) -> Vec<Piece> {
    let r = ((f.radius + 1.5) / 0.76).clamp(min_r.max(0.5), max_r.max(min_r).max(0.5));
    let mut mine: Vec<Piece> = Vec::new();
    if f.kind == Kind::Speck || f.points.len() < 2 {
        mine.push(Piece { points: vec![f.points[0]], radius: r, offset: None, finding: 0 });
    } else {
        let step = (r / 3.0).max(1.0);
        let dense = resample(&f.points, step);
        // rounded down (past float error): a chunk and its shared end point span `per` steps
        let per = (16.0 * r / step + 1e-3).floor() as usize;
        for chunk in dense.chunks(per.max(2)) {
            // neighbors share an end point so the strokes meet
            mine.push(Piece { points: chunk.to_vec(), radius: r, offset: None, finding: 0 });
        }
        for k in 1..mine.len() {
            let first = mine[k].points[0];
            mine[k - 1].points.push(first);
        }
        // a last chunk of one point is already the end of the piece before it (now `per` steps long)
        if mine.len() > 1 && mine[mine.len() - 1].points.len() == 1 {
            mine.pop();
        }
    }
    mine
}

/// Discs on the plane, in buckets about as wide as the largest is, so that a query reads a few buckets whatever the sizes.
#[derive(Clone, Debug, Default)]
pub struct Discs {
    grid: HashMap<(i32, i32), Vec<(f32, f32, f32)>>,
    /// The side of a bucket.
    cell: f32,
    /// The largest radius.
    max: f32,
}

impl Discs {
    /// `discs`: `(x, y, radius)`.
    pub fn new(discs: impl Iterator<Item = (f32, f32, f32)>) -> Self {
        let discs: Vec<(f32, f32, f32)> = discs.collect();
        let max = discs.iter().fold(1.0f32, |m, d| m.max(d.2));
        let mut out = Discs { grid: HashMap::new(), cell: max.max(64.0), max };
        for d in discs {
            out.grid.entry(out.bucket((d.0, d.1))).or_default().push(d);
        }
        out
    }

    fn bucket(&self, q: (f32, f32)) -> (i32, i32) {
        ((q.0 / self.cell).floor() as i32, (q.1 / self.cell).floor() as i32)
    }

    /// How many discs there are.
    pub fn len(&self) -> usize {
        self.grid.values().map(Vec::len).sum()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.grid.is_empty()
    }

    /// Whether any of them lies less than `reach` from `q`.
    pub fn any_within(&self, q: (f32, f32), reach: f32) -> bool {
        if self.grid.is_empty() {
            return false;
        }
        let n = ((self.max + reach) / self.cell).ceil() as i32;
        let (cx, cy) = self.bucket(q);
        (-n..=n)
            .flat_map(|dy| (-n..=n).map(move |dx| (cx + dx, cy + dy)))
            .any(|cell| self.grid.get(&cell).is_some_and(|discs| discs.iter().any(|o| (o.0 - q.0).hypot(o.1 - q.1) < o.2 + reach)))
    }

    /// Whether a disc of radius `r` at `q` stays two pixels away from all of them.
    pub fn clear(&self, q: (f32, f32), r: f32) -> bool {
        !self.any_within(q, r + 2.0)
    }
}

/// What a caller of [`pieces`] says about a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// It cannot be used.
    No,
    /// It can, when no place is clean: it reads a mark that was seen and is no finding.
    Marked,
    Clean,
}

/// Spots for `findings` (see [`footprint`]), each with its source. `keep` takes each piece and returns
/// the parts of it to keep (none drops it, a clip returns a part), before its source is chosen. At
/// most `max_spots` come back (a finding is never cut), strongest first; the second value counts the
/// findings the cap left out, the third those of which a part or all got no spot because no source near it is
/// clear. The sources keep clear of every piece of `findings` and of `avoid`, whether or not `keep` and the cap
/// let it through, so a source never lands on a defect that is left unhealed. `place` judges a source at an
/// offset from a piece where the caller places them (its frame may be warped).
pub fn pieces(
    src: &Rgb32f,
    findings: &[Finding],
    avoid: &[Finding],
    (min_r, max_r): (f32, f32),
    max_spots: usize,
    keep: &dyn Fn(Piece) -> Vec<Piece>,
    place: &dyn Fn(&Piece, (f32, f32)) -> Place,
) -> (Vec<Piece>, usize, usize) {
    let footprints = findings.iter().chain(avoid).flat_map(|f| footprint(f, min_r, max_r));
    let defects = Discs::new(footprints.flat_map(|p| p.points.into_iter().map(move |q| (q.0, q.1, p.radius))));
    let scan = Scan::measure(src);
    let size = (src.width as f32, src.height as f32);
    let mut all: Vec<Piece> = Vec::new();
    let (mut capped, mut unsourced) = (0, 0);
    for (i, f) in findings.iter().enumerate() {
        let mut mine: Vec<Piece> = footprint(f, min_r, max_r).into_iter().flat_map(keep).map(|p| Piece { finding: i, ..p }).collect();
        if mine.is_empty() {
            continue;
        }
        if all.len() >= max_spots {
            capped += 1;
            continue;
        }
        // (the sources first: a piece without one takes no place under the limit)
        let wanted = mine.len();
        mine.retain_mut(|p| {
            p.offset = choose_offset(&scan, p, &defects, size, place);
            p.offset.is_some()
        });
        if all.len() + mine.len() > max_spots {
            capped += 1;
            continue;
        }
        unsourced += usize::from(mine.len() < wanted);
        all.extend(mine);
    }
    (all, capped, unsourced)
}

/// Where the source of `p` lies from it: beside a stroke, around a dot, and around a stroke with no
/// room beside it. A clean place goes before one that reads a refused mark. `None` when every place tried leaves the
/// scan or meets one of `defects`.
fn choose_offset(scan: &Scan<'_>, p: &Piece, defects: &Discs, (w, h): (f32, f32), place: &dyn Fn(&Piece, (f32, f32)) -> Place) -> Option<(f32, f32)> {
    let r = p.radius;
    let n = p.points.len();
    let sample: Vec<(f32, f32)> = (0..n.min(6)).map(|i| p.points[if n <= 6 { i } else { i * (n - 1) / 5 }]).collect();
    let stroke = n >= 2;
    let (a, b) = (p.points[0], p.points[n - 1]);
    let tl = (b.0 - a.0).hypot(b.1 - a.1);
    let context = |q: (f32, f32), normals: Option<(f32, f32)>| -> f32 {
        let mut s = 0.0;
        let mut m = 0;
        let ring = |dx: f32, dy: f32, s: &mut f32, m: &mut i32| {
            *s += scan.l(q.0 + dx, q.1 + dy);
            *m += 1;
        };
        match normals {
            Some((nx, ny)) => {
                for k in [1.5f32, 1.9] {
                    ring(nx * k * r, ny * k * r, &mut s, &mut m);
                    ring(-nx * k * r, -ny * k * r, &mut s, &mut m);
                }
            }
            None => {
                for i in 0..8 {
                    let t = i as f32 / 8.0 * std::f32::consts::TAU;
                    ring(t.cos() * 1.6 * r, t.sin() * 1.6 * r, &mut s, &mut m);
                }
            }
        }
        s / m as f32
    };
    let normal = if stroke && tl > 1.0 { Some((-(b.1 - a.1) / tl, (b.0 - a.0) / tl)) } else { None };
    let grain = |q: (f32, f32)| -> f32 {
        let c = scan.l(q.0, q.1);
        (c - 0.25 * (scan.l(q.0 - 2.0, q.1) + scan.l(q.0 + 2.0, q.1) + scan.l(q.0, q.1 - 2.0) + scan.l(q.0, q.1 + 2.0))).abs()
    };
    let search = |dirs: &[(f32, f32)]| {
        let mut best: Option<(bool, f32, (f32, f32))> = None;
        for k in [2.4f32, 3.2, 4.2, 6.0] {
            for d in dirs {
                let o = (d.0 * k * r, d.1 * k * r);
                // every dab of the source, not only the sampled ones, stays on the scan and off the defects
                let fits = |q: &(f32, f32)| {
                    let m = (q.0 + o.0, q.1 + o.1);
                    m.0 >= r + 2.0 && m.1 >= r + 2.0 && m.0 <= w - r - 2.0 && m.1 <= h - r - 2.0 && defects.clear(m, r)
                };
                if !p.points.iter().all(fits) {
                    continue;
                }
                let marked = match place(p, o) {
                    Place::No => continue,
                    at => at == Place::Marked,
                };
                let moved: Vec<(f32, f32)> = sample.iter().map(|q| (q.0 + o.0, q.1 + o.1)).collect();
                let mut score = 0.0;
                for (q, m) in sample.iter().zip(&moved) {
                    let tgt = context(*q, normal);
                    let src_mean = (scan.l(m.0, m.1) + context(*m, normal)) * 0.5;
                    score += (tgt - src_mean).abs() + 0.5 * (grain(*m) - grain(*q)).abs();
                }
                if best.is_none_or(|b| (marked, score) < (b.0, b.1)) {
                    best = Some((marked, score, o));
                }
            }
        }
        best
    };
    let around: Vec<(f32, f32)> = (0..16).map(|i| (i as f32 / 16.0 * std::f32::consts::TAU).cos_sin()).collect();
    let beside = normal.and_then(|(nx, ny)| search(&[(nx, ny), (-nx, -ny)]));
    let best = match beside {
        Some((false, ..)) => beside,
        _ => {
            let near = search(&around);
            near.filter(|b| !b.0).or(beside).or(near)
        }
    };
    best.map(|b| b.2)
}

trait CosSin {
    fn cos_sin(self) -> (f32, f32);
}

impl CosSin for f32 {
    fn cos_sin(self) -> (f32, f32) {
        (self.cos(), self.sin())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic standard normal samples (xorshift + Box-Muller).
    struct Rng(u64);

    impl Rng {
        fn uniform(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
        }
        fn normal(&mut self) -> f32 {
            let (u, v) = (self.uniform(), self.uniform());
            (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
        }
    }

    const W: usize = 320;
    const H: usize = 240;

    /// A film scan: a slow gradient in an orange-masked color, with grain of 3 % in each channel,
    /// correlated over about a pixel (a 2 × 2 average).
    fn grain(seed: u64) -> Rgb32f {
        let mut rng = Rng(seed);
        let noise: Vec<[f32; 3]> = (0..(W + 1) * (H + 1)).map(|_| [rng.normal(), rng.normal(), rng.normal()]).collect();
        Rgb32f::from_fn(W, H, |x, y| {
            let base = 0.30 + 0.25 * (y as f32 / H as f32);
            let at = |dx: usize, dy: usize| noise[(y + dy) * (W + 1) + x + dx];
            let tint = [1.0, 0.8, 0.55];
            std::array::from_fn(|c| {
                let g = (at(0, 0)[c] + at(1, 0)[c] + at(0, 1)[c] + at(1, 1)[c]) * 0.5;
                base * tint[c] * (0.03 * g).exp()
            })
        })
    }

    /// Multiplies the pixels by `exp(-depth · coverage)` in the channels `mask` names: a neutral
    /// defect darkens all three.
    fn paint(img: &mut Rgb32f, cov: impl Fn(f32, f32) -> f32, depth: f32, mask: [bool; 3]) {
        for y in 0..H {
            for x in 0..W {
                let c = cov(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                if c > 0.0 {
                    let p = &mut img.data[y * W + x];
                    for k in 0..3 {
                        if mask[k] {
                            p[k] *= (-depth * c).exp();
                        }
                    }
                }
            }
        }
    }

    const ALL: [bool; 3] = [true; 3];

    fn disc(cx: f32, cy: f32, r: f32) -> impl Fn(f32, f32) -> f32 {
        move |x, y| r + 0.5 - (x - cx).hypot(y - cy)
    }

    /// Distance from a point to a polyline.
    fn dist_to(path: &[(f32, f32)], x: f32, y: f32) -> f32 {
        path.windows(2)
            .map(|s| {
                let (dx, dy) = (s[1].0 - s[0].0, s[1].1 - s[0].1);
                let t = (((x - s[0].0) * dx + (y - s[0].1) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
                (x - s[0].0 - t * dx).hypot(y - s[0].1 - t * dy)
            })
            .fold(f32::INFINITY, f32::min)
    }

    fn line(path: Vec<(f32, f32)>, half: f32) -> impl Fn(f32, f32) -> f32 {
        move |x, y| half + 0.5 - dist_to(&path, x, y)
    }

    fn run(img: &Rgb32f, sensitivity: f32) -> Found {
        detect(img, &Options { sensitivity, ..Default::default() }, &AtomicBool::new(false), &|_, _| {})
    }

    fn arc() -> Vec<(f32, f32)> {
        (0..=40)
            .map(|i| {
                let t = i as f32 / 40.0;
                (60.0 + 170.0 * t, 120.0 + 30.0 * (t * std::f32::consts::PI * 1.3).sin())
            })
            .collect()
    }

    /// Every painted speck becomes a speck finding on it, and nothing else is found.
    #[test]
    fn painted_specks_are_found_and_grain_alone_gives_nothing() {
        let clean = run(&grain(7), 50.0);
        assert!(clean.findings.is_empty(), "grain only: {:?}", clean.findings.iter().map(|f| f.points[0]).collect::<Vec<_>>());
        let mut img = grain(7);
        let specks = [(60.0, 50.0, 2.0), (150.0, 70.0, 3.5), (250.0, 180.0, 5.0), (90.0, 200.0, 1.6)];
        for (x, y, r) in specks {
            paint(&mut img, disc(x, y, r), 0.6, ALL);
        }
        let found = run(&img, 50.0);
        for (x, y, r) in specks {
            assert!(
                found.findings.iter().any(|f| f.kind == Kind::Speck && (f.points[0].0 - x).hypot(f.points[0].1 - y) < r.max(3.0)),
                "speck at {x},{y} not found: {found:?}"
            );
        }
        for f in &found.findings {
            assert!(specks.iter().any(|(x, y, _)| (f.points[0].0 - x).hypot(f.points[0].1 - y) < 6.0), "false finding {f:?}");
        }
    }

    /// A curved hair is found along its whole length.
    #[test]
    fn a_curved_fiber_becomes_strokes_along_it() {
        let mut img = grain(8);
        let path = arc();
        paint(&mut img, line(path.clone(), 1.3), 0.45, ALL);
        let found = run(&img, 50.0);
        assert!(found.findings.iter().any(|f| f.kind != Kind::Speck), "{found:?}");
        let on = |p: &(f32, f32)| dist_to(&path, p.0, p.1) < 4.0;
        // (the end of a ridge may bend away over a few pixels)
        assert!(
            found.findings.iter().all(|f| f.points.iter().filter(|p| on(p)).count() * 10 >= f.points.len() * 9),
            "the strokes stay on the hair: {found:?}"
        );
        let covered = path.iter().filter(|q| found.findings.iter().any(|f| f.points.iter().any(|p| (p.0 - q.0).hypot(p.1 - q.1) < 4.0))).count();
        assert!(covered as f32 >= 0.9 * path.len() as f32, "{covered} of {}", path.len());
    }

    /// A straight scratch is a scratch, and its strokes keep clear of it for their source.
    #[test]
    fn a_straight_scratch_becomes_strokes_with_sources_beside_it() {
        let mut img = grain(9);
        let path = vec![(20.0, 40.0), (300.0, 200.0)];
        paint(&mut img, line(path.clone(), 1.0), 0.4, ALL);
        let found = run(&img, 50.0);
        assert_eq!(found.findings.len(), 1, "{found:?}");
        assert_eq!(found.findings[0].kind, Kind::Scratch);
        let (pieces, capped, _) = pieces(&img, &found.findings, &found.avoid, (4.0, 60.0), 400, &|p| vec![p], &|_, _| Place::Clean);
        assert_eq!(capped, 0);
        assert!(pieces.len() > 1, "a long scratch is cut into several spots");
        for p in &pieces {
            let (dx, dy) = p.offset.expect("a source was found");
            assert!(p.points.iter().all(|q| dist_to(&path, q.0 + dx, q.1 + dy) > p.radius), "the source of {p:?} lies on the scratch");
        }
    }

    /// Structure that is not a film defect is left alone, and a speck of the same depth beside it
    /// is still found.
    #[test]
    fn scene_structure_is_left_alone() {
        let speck = (40.0, 30.0);
        let found_near = |img: &Rgb32f, at: &dyn Fn(&Finding) -> bool| {
            let found = run(img, 50.0);
            assert!(found.findings.iter().any(|f| (f.points[0].0 - speck.0).hypot(f.points[0].1 - speck.1) < 3.0), "the control speck: {found:?}");
            found.findings.iter().filter(|f| at(f)).count()
        };
        // a dark line in the red channel only (colored)
        let mut img = grain(10);
        paint(&mut img, disc(speck.0, speck.1, 3.0), 0.6, ALL);
        paint(&mut img, line(vec![(60.0, 100.0), (260.0, 110.0)], 1.3), 0.6, [true, false, false]);
        assert_eq!(found_near(&img, &|f| f.points[0].1 > 80.0), 0, "a colored line");
        // the dark side of a step edge, with a thin lobe
        let mut img = grain(11);
        paint(&mut img, disc(speck.0, speck.1, 3.0), 0.6, ALL);
        paint(&mut img, |x, _| if x > 160.0 { 1.0 } else { 0.0 }, 0.7, ALL);
        paint(&mut img, |x, y| if y > 60.0 { (2.0 - (x - 162.5).abs()).max(0.0) * 0.2 } else { 0.0 }, 0.3, ALL);
        assert_eq!(found_near(&img, &|f| f.points[0].1 > 80.0), 0, "an edge");
        // a star: a point with a halo
        let mut img = grain(12);
        paint(&mut img, disc(speck.0, speck.1, 3.0), 0.6, ALL);
        paint(
            &mut img,
            |x, y| {
                let d = (x - 200.0).hypot(y - 150.0);
                0.9 * (-d * d / 4.0).exp() + 1.2 * (-d * d / 450.0).exp()
            },
            0.8,
            ALL,
        );
        assert_eq!(found_near(&img, &|f| f.points[0].1 > 80.0), 0, "a star");
        // a railing: parallel thin lines
        let mut img = grain(13);
        paint(&mut img, disc(speck.0, speck.1, 3.0), 0.6, ALL);
        for k in 0..7 {
            let x = 120.0 + 18.0 * k as f32;
            paint(&mut img, line(vec![(x, 70.0), (x + 6.0, 220.0)], 1.0), 0.5, ALL);
        }
        assert_eq!(found_near(&img, &|f| f.points[0].1 > 60.0), 0, "a railing");
    }

    /// A higher sensitivity finds everything a lower one does.
    #[test]
    fn raising_the_sensitivity_never_loses_a_finding() {
        let mut img = grain(14);
        for (i, depth) in [0.1f32, 0.18, 0.3, 0.5].iter().enumerate() {
            paint(&mut img, disc(50.0 + 70.0 * i as f32, 100.0, 3.0), *depth, ALL);
        }
        let (lo, hi) = (run(&img, 30.0), run(&img, 90.0));
        assert!(hi.findings.len() >= lo.findings.len() && !lo.findings.is_empty());
        for f in &lo.findings {
            assert!(hi.findings.iter().any(|g| (g.points[0].0 - f.points[0].0).hypot(g.points[0].1 - f.points[0].1) < 3.0), "{f:?}");
        }
    }

    /// Equally strong specks keep one order, so a capped run repeats the same findings.
    #[test]
    fn equally_strong_findings_keep_their_order_under_the_cap() {
        // the grain and the specks repeat every 64 pixels, the size of the blocks the noise is measured in
        let tile = grain(11);
        let mut img = Rgb32f::from_fn(W, H, |x, y| tile.data[(y % 64) * W + x % 64]);
        let specks: Vec<(f32, f32)> = (0..6).map(|k| (96.0 + 64.0 * (k % 3) as f32, 96.0 + 64.0 * (k / 3) as f32)).collect();
        for &(x, y) in &specks {
            paint(&mut img, disc(x, y, 3.5), 0.6, ALL);
        }
        let all = run(&img, 50.0).findings;
        assert!(all.len() == specks.len() && all.iter().all(|f| f.strength == all[0].strength), "six ties: {all:?}");
        let capped = || {
            let options = Options { sensitivity: 50.0, max_findings: 3, ..Default::default() };
            let found = detect(&img, &options, &AtomicBool::new(false), &|_, _| {});
            found.findings.iter().map(|f| f.points[0]).collect::<Vec<_>>()
        };
        let first = capped();
        assert_eq!(first.len(), 3);
        for _ in 0..8 {
            assert_eq!(capped(), first);
        }
    }

    /// The cap keeps the strongest findings.
    #[test]
    fn the_cap_keeps_the_strongest_findings() {
        let mut img = grain(15);
        for (i, depth) in [0.3f32, 0.6, 0.9, 0.45, 0.75].iter().enumerate() {
            paint(&mut img, disc(40.0 + 55.0 * i as f32, 120.0, 3.0), *depth, ALL);
        }
        let all = run(&img, 60.0);
        let capped = detect(&img, &Options { sensitivity: 60.0, max_findings: 2, ..Default::default() }, &AtomicBool::new(false), &|_, _| {});
        assert_eq!(capped.findings.len(), 2);
        assert_eq!(capped.capped, all.findings.len() - 2);
        assert!(capped.findings.iter().all(|f| f.strength >= all.findings[2].strength));
    }

    /// A source keeps clear of a defect the spot limit or the filter left unhealed. On a flat scan the
    /// first source tried is the one straight to the right, so a second defect placed there is hit
    /// unless it is in the avoided set.
    #[test]
    fn a_source_keeps_clear_of_defects_that_get_no_spot() {
        let img = Rgb32f::filled(W, H, [0.4; 3]);
        let speck = |x: f32| Finding { kind: Kind::Speck, points: vec![(x, 120.5)], radius: 3.0, strength: 2.0 };
        let r = (3.0 + 1.5) / 0.76;
        let (a, b) = (speck(100.5), speck(100.5 + 2.4 * r));
        let clear = |p: &Piece| {
            let (dx, dy) = p.offset.expect("a source was found");
            (a.points[0].0 + dx - b.points[0].0).hypot(a.points[0].1 + dy - b.points[0].1) >= 2.0 * r + 2.0
        };
        // the limit leaves the second defect without a spot
        let (kept, capped, _) = pieces(&img, &[a.clone(), b.clone()], &[], (4.0, 60.0), 1, &|p| vec![p], &|_, _| Place::Clean);
        assert_eq!((kept.len(), capped), (1, 1));
        assert!(clear(&kept[0]), "{:?}", kept[0]);
        // the filter drops the second one's piece
        let (kept, _, _) =
            pieces(&img, &[a.clone(), b.clone()], &[], (4.0, 60.0), 400, &|p| if p.points[0].0 > 105.0 { Vec::new() } else { vec![p] }, &|_, _| {
                Place::Clean
            });
        assert!(kept.len() == 1 && clear(&kept[0]), "{kept:?}");
        // a defect the caller refused is avoided too
        let (kept, _, _) = pieces(&img, std::slice::from_ref(&a), std::slice::from_ref(&b), (4.0, 60.0), 400, &|p| vec![p], &|_, _| Place::Clean);
        assert!(kept.len() == 1 && clear(&kept[0]), "{kept:?}");
    }

    /// A small defect between two of the points a source is scored at is avoided as well.
    #[test]
    fn no_dab_of_a_long_stroke_takes_its_source_from_a_defect() {
        let img = Rgb32f::filled(1200, 700, [0.4; 3]);
        let stroke = Finding { kind: Kind::Scratch, points: vec![(100.0, 300.0), (1060.0, 300.0)], radius: 44.1, strength: 2.0 };
        // straight below the stroke, at the distance of the first source tried
        let speck = Finding { kind: Kind::Speck, points: vec![(380.0, 444.0)], radius: 3.0, strength: 2.0 };
        let (kept, _, _) = pieces(&img, &[stroke], std::slice::from_ref(&speck), (4.0, 60.0), 400, &|p| vec![p], &|_, _| Place::Clean);
        for p in &kept {
            let (dx, dy) = p.offset.expect("a source was found");
            let near = p.points.iter().map(|q| (q.0 + dx - 380.0).hypot(q.1 + dy - 444.0)).fold(f32::INFINITY, f32::min);
            assert!(near > p.radius + speck.radius, "a dab of the source is {near} px from the speck");
        }
    }

    /// The strokes of a thin hair on a small scan stay within the length a spot may have.
    #[test]
    fn a_stroke_is_at_most_sixteen_radii_long() {
        let hair = Finding { kind: Kind::Fiber, points: vec![(10.0, 10.0), (210.0, 10.0)], radius: 0.7, strength: 2.0 };
        let cut = footprint(&hair, 1.0, 60.0);
        assert!(cut.len() > 1);
        for p in &cut {
            let length: f32 = p.points.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
            assert!(length <= 16.0 * p.radius + 0.01, "{length} px for a radius of {}", p.radius);
        }
    }

    /// A stroke one point past a whole number of pieces ends in its last piece, not in a dot on top of it.
    #[test]
    fn a_stroke_does_not_end_in_a_dot() {
        let r = (2.0f32 + 1.5) / 0.76;
        let step = r / 3.0;
        // 49 resampled points at 48 points a piece: the last chunk would hold one
        let hair = Finding { kind: Kind::Fiber, points: vec![(10.0, 10.0), (10.0 + 47.8 * step, 10.0)], radius: 2.0, strength: 2.0 };
        let cut = footprint(&hair, 1.0, 60.0);
        assert_eq!(cut.len(), 1, "{cut:?}");
        assert_eq!(cut[0].points.len(), 49);
        let length: f32 = cut[0].points.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
        assert!(length <= 16.0 * r + 0.01, "{length} px for a radius of {r}");
    }

    /// A stroke with no room beside it takes its source along its own line, and one with no clear place at all gets no spot.
    #[test]
    fn a_spot_without_a_clear_source_is_left_out() {
        let img = Rgb32f::filled(400, 32, [0.4; 3]);
        let stroke = |x1: f32| Finding { kind: Kind::Scratch, points: vec![(150.0, 16.0), (x1, 16.0)], radius: 3.06, strength: 2.0 };
        let (kept, _, unsourced) = pieces(&img, &[stroke(162.0)], &[], (4.0, 60.0), 400, &|p| vec![p], &|_, _| Place::Clean);
        assert!(kept.len() == 1 && unsourced == 0, "{kept:?}");
        assert!(kept[0].offset.is_some_and(|o| o.0.abs() > 12.0 + kept[0].radius), "{kept:?}");
        let (kept, _, unsourced) = pieces(&img, &[stroke(300.0)], &[], (4.0, 60.0), 400, &|p| vec![p], &|_, _| Place::Clean);
        assert!(kept.is_empty() && unsourced > 0, "{kept:?}");
    }

    /// A source the caller refuses is passed over for one farther away, and a piece with none left takes no place under the limit.
    #[test]
    fn a_source_the_caller_refuses_is_passed_over() {
        let img = Rgb32f::filled(W, H, [0.4; 3]);
        let speck = |x: f32| Finding { kind: Kind::Speck, points: vec![(x, 120.5)], radius: 3.0, strength: 2.0 };
        let far = |p: &Piece, o: (f32, f32)| if o.0.hypot(o.1) > 5.0 * p.radius { Place::Clean } else { Place::No };
        let (kept, ..) = pieces(&img, &[speck(100.5)], &[], (4.0, 60.0), 400, &|p| vec![p], &far);
        assert!(kept.len() == 1 && kept[0].offset.is_some_and(|o| far(&kept[0], o) == Place::Clean), "{kept:?}");
        let right = |p: &Piece, _: (f32, f32)| if p.points[0].0 > 150.0 { Place::Clean } else { Place::No };
        let (kept, capped, unsourced) = pieces(&img, &[speck(100.5), speck(200.5)], &[], (4.0, 60.0), 1, &|p| vec![p], &right);
        assert_eq!((kept.len(), capped, unsourced), (1, 0, 1), "{kept:?}");
        assert!(kept[0].points[0].0 > 150.0);
    }

    /// A piece without a clear source takes no place under the limit: the one beside it still gets the last spot.
    #[test]
    fn a_piece_without_a_source_does_not_use_up_the_limit() {
        let img = Rgb32f::filled(400, 32, [0.4; 3]);
        let stroke = Finding { kind: Kind::Scratch, points: vec![(100.0, 16.0), (204.0, 16.0)], radius: 3.06, strength: 2.0 };
        let (kept, capped, unsourced) = pieces(&img, &[stroke], &[], (4.0, 60.0), 1, &|p| vec![p], &|_, _| Place::Clean);
        assert_eq!((kept.len(), capped, unsourced), (1, 0, 1), "{kept:?}");
    }

    /// A weak finding the caller takes is reached behind any number of stronger ones it refuses, and the limit counts only
    /// those it takes.
    #[test]
    fn refused_findings_do_not_hide_a_weaker_one() {
        let all: Vec<Finding> =
            (0..20_005).map(|i| Finding { kind: Kind::Speck, points: vec![(i as f32, 0.0)], radius: 1.0, strength: 2.0 }).collect();
        let last = all[all.len() - 1].points[0];
        let go = AtomicBool::new(false);
        let (taken, others, capped) = select(all.clone(), 4, &go, &|f| f.points[0] == last);
        assert_eq!((taken.len(), others.len(), capped), (1, all.len() - 1, 0));
        let (taken, others, capped) = select(all.clone(), 4, &go, &|f| (f.points[0].0 as usize).is_multiple_of(4001));
        assert_eq!((taken.len(), others.len(), capped), (4, all.len() - 4, 1));
    }

    /// A family of parallel strokes is left alone whatever number of other strokes the scan has, and the others stay.
    #[test]
    fn a_parallel_family_is_dropped_among_any_number_of_strokes() {
        let stroke = |x: f32, y: f32, angle: f32| Finding {
            kind: Kind::Fiber,
            points: vec![(x, y), (x + 60.0 * angle.cos(), y + 60.0 * angle.sin())],
            radius: 1.0,
            strength: 2.0,
        };
        // a railing, and a lone stroke beside it
        let family = (0..6).map(|i| stroke(100.0 + 10.0 * i as f32, 100.0, 1.5));
        let near: Vec<Finding> = family.chain([stroke(130.0, 130.0, 0.2)]).collect();
        for others in [0, 2_000, 4_000, 30_000] {
            // far from the railing and from each other
            let far = (0..others).map(|i| stroke(1_000.0 + 200.0 * (i % 200) as f32, 1_000.0 + 200.0 * (i / 200) as f32, 1.5));
            let mut all: Vec<Finding> = far.chain(near.iter().cloned()).collect();
            let mut skipped = Skipped::default();
            drop_parallel_families(&mut all, &mut skipped, &AtomicBool::new(false));
            assert_eq!((all.len(), skipped.parallel), (others + 1, 6), "{others} others");
        }
    }

    /// Two candidates that settle on one mark are one finding, the stronger; a mark beside it or of another size stays.
    #[test]
    fn a_mark_found_twice_is_one_finding() {
        let speck = |x: f32, radius: f32, strength: f32| Finding { kind: Kind::Speck, points: vec![(x, 5.5)], radius, strength };
        let mut all = vec![speck(9.5, 3.0, 4.0), speck(9.5, 3.0, 3.0), speck(10.5, 3.0, 2.0), speck(9.5, 6.0, 1.0)];
        drop_repeats(&mut all);
        assert_eq!(all.iter().map(|f| f.strength).collect::<Vec<_>>(), [4.0, 2.0, 1.0]);
    }

    /// The rails of a railing are no findings, but a heal source is judged against them as against any other refused mark.
    #[test]
    fn a_dropped_family_counts_as_refused_marks() {
        let mut img = grain(21);
        let rail = |i: usize| (30.0 + 40.0 * i as f32, 90.0);
        for i in 0..7 {
            let (x, y) = rail(i);
            paint(&mut img, line(vec![(x, y), (x + 6.0, y + 60.0)], 1.5), 0.9, ALL);
        }
        let found = run(&img, 50.0);
        assert!(found.skipped.parallel > 0, "{:?}", found.skipped);
        for i in 0..7 {
            let (x, y) = (rail(i).0 + 3.0, rail(i).1 + 30.0);
            let is_finding = found.findings.iter().any(|f| dist_to(&f.points, x, y) < 4.0);
            assert!(is_finding || !found.refused.clear((x, y), 1.0), "rail {i}: {:?}", found.skipped);
            assert!(found.refused.clear((x + 20.0, y), 1.0), "beside rail {i}");
        }
    }

    /// Ridge pixels past the limit are dropped weakest first, and the run says so.
    #[test]
    fn ridge_pixels_past_the_limit_are_reported() {
        let cands: Vec<Cand> = (0..10).map(|i| Cand { x: i, y: 0, z: (i % 5) as f32, sigma: 1.0 }).collect();
        let strongest = |max: usize| {
            let mut s = Strongest::new(max);
            s.add(vec![cands.clone()]);
            (s.kept, s.truncated)
        };
        assert!(matches!(strongest(10), (all, false) if all.len() == 10));
        let (kept, truncated) = strongest(4);
        assert!(truncated && kept.len() == 4 && kept.iter().all(|c| c.z >= 3.0));
    }

    /// Ridge pixels added in batches of any size give the ones that sorting them all at once gives, ties included, and no
    /// more than the limit stays in memory between batches.
    #[test]
    fn batches_keep_the_same_ridge_pixels_as_one_sort() {
        let cands: Vec<Cand> = (0..200).map(|i| Cand { x: i, y: 0, z: (i * 37 % 11) as f32, sigma: 1.0 }).collect();
        for max in [1, 7, 60, 199, 200, 300] {
            let mut sorted = cands.clone();
            if max < cands.len() {
                sorted.sort_by(|a, b| b.z.total_cmp(&a.z));
                sorted.truncate(max);
            }
            let expected: Vec<i32> = sorted.iter().map(|c| c.x).collect();
            for size in [1, 3, 50, 200] {
                let mut s = Strongest::new(max);
                for batch in cands.chunks(size) {
                    s.add(vec![batch.to_vec(), Vec::new()]);
                    assert!(s.kept.len() <= max);
                }
                assert_eq!(s.kept.iter().map(|c| c.x).collect::<Vec<_>>(), expected, "{max} of batches of {size}");
                assert_eq!(s.truncated, max < cands.len(), "{max} of batches of {size}");
            }
        }
    }

    /// A speck that the edge of the scan cuts is found with its middle on the scan, at each of the four edges.
    #[test]
    fn a_speck_at_the_edge_stays_on_the_scan() {
        let (w, h) = (W as f32, H as f32);
        for (x, y) in [(60.0, 1.0), (61.0, h - 1.0), (1.0, 120.0), (w - 1.0, 121.0)] {
            let mut img = grain(23);
            paint(&mut img, disc(x, y, 4.0), 0.8, ALL);
            let found = run(&img, 60.0);
            let near: Vec<_> = found.findings.iter().flat_map(|f| &f.points).filter(|p| (p.0 - x).hypot(p.1 - y) < 8.0).collect();
            assert!(!near.is_empty(), "the speck at ({x}, {y}): {found:?}");
            assert!(near.iter().all(|p| p.0 >= 0.0 && p.1 >= 0.0 && p.0 <= w && p.1 <= h), "({x}, {y}): {near:?}");
        }
    }

    /// Hostile scans give no findings and no panic.
    #[test]
    fn degenerate_scans_give_no_findings() {
        let flat = Rgb32f::filled(64, 64, [0.0; 3]);
        let nan = Rgb32f::filled(64, 64, [f32::NAN; 3]);
        let one = Rgb32f::filled(1, 1, [0.5; 3]);
        let short = Rgb32f { width: 64, height: 64, data: vec![[0.5; 3]; 10] };
        for img in [&flat, &nan, &one, &short] {
            assert!(run(img, 100.0).findings.is_empty());
        }
        assert!(run(&one, 50.0).findings.is_empty() && run(&short, 50.0).findings.is_empty());
        let img = grain(16);
        for area in [[f64::NAN, 0.0, 10.0, 10.0], [50.0, 50.0, 10.0, 10.0], [-1e9, -1e9, 1e9, 1e9]] {
            let _ = detect(&img, &Options { area: Some(area), ..Default::default() }, &AtomicBool::new(false), &|_, _| {});
        }
        for s in [f32::NAN, -5.0, 1e9] {
            let _ = run(&img, s);
        }
    }

    /// The area limits the search.
    #[test]
    fn the_marked_area_limits_the_search() {
        let mut img = grain(17);
        paint(&mut img, disc(60.0, 60.0, 3.0), 0.6, ALL);
        paint(&mut img, disc(250.0, 180.0, 3.0), 0.6, ALL);
        let only = detect(&img, &Options { area: Some([200.0, 120.0, 320.0, 240.0]), ..Default::default() }, &AtomicBool::new(false), &|_, _| {});
        assert!(only.findings.len() == 1 && only.findings[0].points[0].0 > 200.0, "{only:?}");
    }

    /// `to_oriented` agrees with `Rgb32f::oriented` for all eight orientations.
    #[test]
    fn scan_points_map_through_every_orientation() {
        use Orientation::*;
        let (w, h) = (5usize, 3usize);
        for o in [Normal, FlipH, Rotate180, FlipV, Transpose, Rotate90, Transverse, Rotate270] {
            let (sx, sy) = (3usize, 1usize);
            let img = Rgb32f::from_fn(w, h, |x, y| if (x, y) == (sx, sy) { [1.0; 3] } else { [0.0; 3] });
            let turned = img.oriented(o);
            let at = turned.data.iter().position(|p| p[0] == 1.0).expect("the pixel is kept");
            let (x, y) = to_oriented(o, w, h, (sx as f64 + 0.5, sy as f64 + 0.5));
            assert_eq!((x, y), ((at % turned.width) as f64 + 0.5, (at / turned.width) as f64 + 0.5), "{o:?}");
        }
    }

    /// A defect of the same physical size is found at half the resolution (a camera scan or a
    /// 3200 dpi flatbed) once the scan says how many pixels a millimeter is.
    #[test]
    fn the_same_defect_is_found_at_half_the_resolution() {
        let hi = {
            // twice the size: 640 × 480, the grain correlated over two pixels
            let mut rng = Rng(21);
            let noise: Vec<[f32; 3]> = (0..(W + 1) * (H + 1)).map(|_| [rng.normal(), rng.normal(), rng.normal()]).collect();
            let mut img = Rgb32f::from_fn(2 * W, 2 * H, |x, y| {
                let at = |dx: usize, dy: usize| noise[(y / 2 + dy) * (W + 1) + x / 2 + dx];
                let base = 0.30 + 0.25 * (y as f32 / (2 * H) as f32);
                std::array::from_fn(|c| base * [1.0, 0.8, 0.55][c] * (0.03 * (at(0, 0)[c] + at(1, 0)[c] + at(0, 1)[c] + at(1, 1)[c]) * 0.5).exp())
            });
            let paint_hi = |img: &mut Rgb32f, cov: &dyn Fn(f32, f32) -> f32, depth: f32| {
                for y in 0..2 * H {
                    for x in 0..2 * W {
                        let c = cov(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                        for v in img.data[y * 2 * W + x].iter_mut() {
                            *v *= (-depth * c).exp();
                        }
                    }
                }
            };
            paint_hi(&mut img, &|x, y| 9.0 + 0.5 - (x - 200.0).hypot(y - 160.0), 0.6);
            let hair: Vec<(f32, f32)> = (0..=30).map(|i| (300.0 + 8.0 * i as f32, 300.0 + 40.0 * (i as f32 * 0.1).sin())).collect();
            paint_hi(&mut img, &|x, y| 2.6 + 0.5 - dist_to(&hair, x, y), 0.45);
            img
        };
        let lo = Rgb32f::from_fn(W, H, |x, y| {
            let p = |dx: usize, dy: usize| hi.data[(2 * y + dy) * 2 * W + 2 * x + dx];
            std::array::from_fn(|c| 0.25 * (p(0, 0)[c] + p(1, 0)[c] + p(0, 1)[c] + p(1, 1)[c]))
        });
        let at = |img: &Rgb32f, px_per_mm: f32| detect(img, &Options { px_per_mm, ..Default::default() }, &AtomicBool::new(false), &|_, _| {});
        for (found, name) in [(at(&hi, 250.0), "full"), (at(&lo, 125.0), "half")] {
            let scale = if name == "full" { 1.0 } else { 0.5 };
            assert!(
                found
                    .findings
                    .iter()
                    .any(|f| f.kind == Kind::Speck && (f.points[0].0 - 200.0 * scale).hypot(f.points[0].1 - 160.0 * scale) < 12.0 * scale),
                "{name}: the speck: {found:?}"
            );
            assert!(
                found.findings.iter().any(|f| f.kind != Kind::Speck && (f.points[0].1 - 300.0 * scale).abs() < 60.0 * scale),
                "{name}: the hair: {found:?}"
            );
        }
    }

    /// A long straight line that does not run along the strip (the long side) is a wire or an edge of
    /// the scene and is left alone, while one along it is a scratch.
    #[test]
    fn only_long_lines_along_the_strip_are_scratches() {
        let (w, h) = (720usize, 260usize);
        let rng = std::cell::RefCell::new(Rng(33));
        let mut img = Rgb32f::from_fn(w, h, |_, y| {
            let base = 0.30 + 0.25 * (y as f32 / h as f32);
            let mut r = rng.borrow_mut();
            [base * (0.03 * r.normal()).exp(), 0.8 * base * (0.03 * r.normal()).exp(), 0.55 * base * (0.03 * r.normal()).exp()]
        });
        for (path, depth) in [(vec![(40.0f32, 40.0f32), (680.0, 40.0)], 0.5f32), (vec![(40.0, 120.0), (640.0, 250.0)], 0.5)] {
            for y in 0..h {
                for x in 0..w {
                    let c = (1.5 + 0.5 - dist_to(&path, x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                    for v in img.data[y * w + x].iter_mut() {
                        *v *= (-depth * c).exp();
                    }
                }
            }
        }
        let found = run(&img, 50.0);
        assert!(found.findings.iter().any(|f| f.kind == Kind::Scratch && f.points[0].1 < 60.0), "along the strip: {found:?}");
        let across: Vec<_> = found
            .findings
            .iter()
            .filter(|f| f.kind != Kind::Speck && f.points.iter().any(|p| p.1 > 100.0))
            .map(|f| (f.kind, f.points[0], f.points.len()))
            .collect();
        assert!(across.is_empty(), "across it: {across:?}");
        assert!(found.skipped.line >= 1, "{found:?}");
    }
}
