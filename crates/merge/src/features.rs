//! Feature points and descriptors (our own implementation, after the published MOPS method:
//! M. Brown, R. Szeliski, S. Winder, "Multi-Image Matching using Multi-Scale Oriented Patches",
//! CVPR 2005).
//!
//! - **Detector:** Harris corners on a Gaussian pyramid (octaves of ×½). The corner strength is the
//!   harmonic mean of the structure tensor's eigenvalues, `det / trace` (MOPS); integration scale
//!   σᵢ = 1.5, derivative scale σd = 1.0. Local maxima over 3×3 above a threshold, refined to
//!   sub-pixel by a parabola fit in x and y.
//! - **Selection:** adaptive non-maximal suppression (ANMS) keeps the `max` points with the largest
//!   suppression radius (distance to the nearest point that is ≥ 10 % stronger), which spreads
//!   points evenly over the image.
//! - **Orientation:** the direction of the gradient of the level blurred with σ = 4.5.
//! - **Descriptor:** 8 × 8 samples with 5-pixel spacing (a 40 × 40 window) taken from the level
//!   blurred with σ = 2.5, on a grid rotated by the orientation; normalised to zero mean and unit
//!   variance (bias/gain invariant) — 64 floats.
//! - **Matching:** brute-force nearest neighbour in L2 with Lowe's ratio test, kept only when
//!   mutually consistent.

use lightcraft_raster::Plane;
use lightcraft_raster::blur::gaussian;
use lightcraft_raster::resample::half;
use rayon::prelude::*;

pub const DESC_LEN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Keypoint {
    /// Position in pixels of the input image (pixel centres at +0.5).
    pub x: f32,
    pub y: f32,
    /// Pyramid level (0 = full resolution).
    pub level: u8,
    /// Orientation (radians).
    pub angle: f32,
    pub strength: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Features {
    pub points: Vec<Keypoint>,
    pub desc: Vec<[f32; DESC_LEN]>,
}

impl Features {
    pub fn len(&self) -> usize {
        self.points.len()
    }
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// Detect up to `max` features in a grey image (values roughly perceptual, e.g. gamma-encoded 0..1).
pub fn detect(img: &Plane, max: usize) -> Features {
    let mut levels = vec![img.clone()];
    while levels.len() < 4 {
        let Some(l) = levels.last() else { break };
        if l.width.min(l.height) < 96 {
            break;
        }
        levels.push(half(l));
    }
    let per_level: Vec<(Vec<Keypoint>, Vec<[f32; DESC_LEN]>)> = levels
        .par_iter()
        .enumerate()
        .map(|(li, lvl)| {
            let cands = harris(lvl);
            let orient_img = gaussian(lvl, 4.5);
            let desc_img = gaussian(lvl, 2.5);
            let (gx, gy) = gradients(&orient_img);
            let scale = (1u32 << li) as f32;
            let mut pts = Vec::new();
            let mut descs = Vec::new();
            for (x, y, s) in cands {
                let (xi, yi) = (x as usize, y as usize);
                let (dx, dy) = (gx.get(xi.min(gx.width - 1), yi.min(gx.height - 1)), gy.get(xi.min(gx.width - 1), yi.min(gx.height - 1)));
                let angle = dy.atan2(dx);
                let Some(d) = descriptor(&desc_img, x, y, angle) else { continue };
                pts.push(Keypoint { x: x * scale, y: y * scale, level: li as u8, angle, strength: s });
                descs.push(d);
            }
            (pts, descs)
        })
        .collect();
    let mut all: Vec<(Keypoint, [f32; DESC_LEN])> = per_level.into_iter().flat_map(|(p, d)| p.into_iter().zip(d)).collect();
    all.sort_by(|a, b| b.0.strength.total_cmp(&a.0.strength));
    all.truncate(max.saturating_mul(8).max(64));
    let keep = anms(&all.iter().map(|(k, _)| *k).collect::<Vec<_>>(), max);
    let mut f = Features::default();
    for i in keep {
        f.points.push(all[i].0);
        f.desc.push(all[i].1);
    }
    f
}

/// Indices of the `max` most evenly spread of `points`, by the same suppression as [`detect`].
/// [`detect`] returns its points in that order only when it had more candidates than it keeps
/// (otherwise strongest first), so a caller that wants a spread subset of any [`Features`] asks
/// here instead of taking a prefix.
pub(crate) fn spread_subset(points: &[Keypoint], max: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..points.len()).collect();
    let strength = |i: usize| points.get(i).map_or(f32::NEG_INFINITY, |p| p.strength);
    order.sort_by(|&a, &b| strength(b).total_cmp(&strength(a)).then(a.cmp(&b)));
    let sorted: Vec<Keypoint> = order.iter().filter_map(|&i| points.get(i).copied()).collect();
    anms(&sorted, max).into_iter().filter_map(|k| order.get(k).copied()).collect()
}

fn gradients(p: &Plane) -> (Plane, Plane) {
    let (w, h) = (p.width, p.height);
    let gx = Plane::from_fn(w, h, |x, y| (p.get_clamped(x as isize + 1, y as isize) - p.get_clamped(x as isize - 1, y as isize)) * 0.5);
    let gy = Plane::from_fn(w, h, |x, y| (p.get_clamped(x as isize, y as isize + 1) - p.get_clamped(x as isize, y as isize - 1)) * 0.5);
    (gx, gy)
}

/// Harris corners of one level: (x, y in level pixel coordinates (centre +0.5), strength).
fn harris(lvl: &Plane) -> Vec<(f32, f32, f32)> {
    let (w, h) = (lvl.width, lvl.height);
    if w < 24 || h < 24 {
        return vec![];
    }
    let s = gaussian(lvl, 1.0);
    let (gx, gy) = gradients(&s);
    let xx = gaussian(&gx.zip_map(&gx, |a, b| a * b), 1.5);
    let yy = gaussian(&gy.zip_map(&gy, |a, b| a * b), 1.5);
    let xy = gaussian(&gx.zip_map(&gy, |a, b| a * b), 1.5);
    let mut r = Plane::new(w, h);
    for i in 0..r.data.len() {
        let (a, b, c) = (xx.data[i], yy.data[i], xy.data[i]);
        let tr = a + b;
        r.data[i] = if tr > 1e-12 { (a * b - c * c) / tr } else { 0.0 };
    }
    // threshold relative to the level's strongest response (robust to image contrast)
    let mut sorted: Vec<f32> = r.data.iter().copied().step_by(7).collect();
    sorted.sort_by(|a, b| b.total_cmp(a));
    let top = sorted.get(sorted.len() / 200).copied().unwrap_or(0.0);
    let thr = (top * 0.01).max(1e-7);
    let border = 22usize;
    let rows: Vec<Vec<(f32, f32, f32)>> = (border..h.saturating_sub(border))
        .into_par_iter()
        .map(|y| {
            let mut out = Vec::new();
            for x in border..w.saturating_sub(border) {
                let v = r.get(x, y);
                if v <= thr {
                    continue;
                }
                let mut is_max = true;
                'n: for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if (dx, dy) != (0, 0) {
                            let o = r.get((x as i32 + dx) as usize, (y as i32 + dy) as usize);
                            if o > v || (o == v && (dy < 0 || (dy == 0 && dx < 0))) {
                                is_max = false;
                                break 'n;
                            }
                        }
                    }
                }
                if !is_max {
                    continue;
                }
                let sub = |a: f32, b: f32, c: f32| {
                    let d = a - 2.0 * b + c;
                    if d.abs() > 1e-12 { (0.5 * (a - c) / d).clamp(-0.5, 0.5) } else { 0.0 }
                };
                let ox = sub(r.get(x - 1, y), v, r.get(x + 1, y));
                let oy = sub(r.get(x, y - 1), v, r.get(x, y + 1));
                out.push((x as f32 + 0.5 + ox, y as f32 + 0.5 + oy, v));
            }
            out
        })
        .collect();
    rows.into_iter().flatten().collect()
}

/// Adaptive non-maximal suppression: indices (into `pts`, sorted by decreasing strength) of the `max`
/// points with the largest suppression radii. The nearest stronger point is found by searching
/// rings of a uniform grid outward from each point, which gives exactly the brute-force result in
/// near-linear time.
fn anms(pts: &[Keypoint], max: usize) -> Vec<usize> {
    if pts.len() <= max {
        return (0..pts.len()).collect();
    }
    let mut pmax = Vec::with_capacity(pts.len());
    let mut run = f32::NEG_INFINITY;
    for p in pts {
        pmax.push(run);
        run = run.max(p.strength);
    }
    let grid = AnmsGrid::new(pts);
    let radii: Vec<f32> = (0..pts.len())
        .into_par_iter()
        .map(|i| match (pts.get(i), pmax.get(i)) {
            (Some(p), Some(m)) if m * 0.9 > p.strength => grid.nearest_stronger(pts, i, p),
            _ => f32::INFINITY,
        })
        .collect();
    let mut idx: Vec<usize> = (0..pts.len()).collect();
    idx.sort_by(|&a, &b| radii[b].total_cmp(&radii[a]).then(a.cmp(&b)));
    idx.truncate(max);
    idx
}

/// Uniform grid over the finite points; each cell lists its point indices in ascending order.
struct AnmsGrid {
    minx: f64,
    miny: f64,
    cell: f64,
    gw: usize,
    gh: usize,
    cells: Vec<Vec<usize>>,
}

impl AnmsGrid {
    fn new(pts: &[Keypoint]) -> Self {
        let finite = || pts.iter().filter(|p| p.x.is_finite() && p.y.is_finite());
        let (mut minx, mut miny, mut maxx, mut maxy) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in finite() {
            minx = minx.min(p.x as f64);
            maxx = maxx.max(p.x as f64);
            miny = miny.min(p.y as f64);
            maxy = maxy.max(p.y as f64);
        }
        if minx > maxx {
            (minx, miny, maxx, maxy) = (0.0, 0.0, 0.0, 0.0);
        }
        let (w, h, n) = (maxx - minx, maxy - miny, pts.len().max(1) as f64);
        let mut cell = (w * h / n * 2.0).sqrt().max(1.0);
        while ((w / cell).floor() + 1.0) * ((h / cell).floor() + 1.0) > 4.0 * n {
            cell *= 1.5;
        }
        let (gw, gh) = ((w / cell) as usize + 1, (h / cell) as usize + 1);
        let mut g = AnmsGrid { minx, miny, cell, gw, gh, cells: vec![Vec::new(); gw * gh] };
        for (i, p) in pts.iter().enumerate() {
            if p.x.is_finite() && p.y.is_finite() {
                let (cx, cy) = g.locate(p);
                if let Some(c) = g.cells.get_mut(cy * gw + cx) {
                    c.push(i);
                }
            }
        }
        g
    }

    fn locate(&self, p: &Keypoint) -> (usize, usize) {
        let cx = (((p.x as f64 - self.minx) / self.cell) as usize).min(self.gw - 1);
        let cy = (((p.y as f64 - self.miny) / self.cell) as usize).min(self.gh - 1);
        (cx, cy)
    }

    /// Squared distance from `p` (= `pts[i]`) to the nearest earlier point with `strength * 0.9 > p.strength`.
    fn nearest_stronger(&self, pts: &[Keypoint], i: usize, p: &Keypoint) -> f32 {
        let mut best = f32::INFINITY;
        if !(p.x.is_finite() && p.y.is_finite()) {
            return best;
        }
        let (cx, cy) = self.locate(p);
        let (cx, cy) = (cx as isize, cy as isize);
        let rmax = cx.max(self.gw as isize - 1 - cx).max(cy).max(self.gh as isize - 1 - cy);
        let scan = |x: isize, y: isize, best: &mut f32| {
            if x < 0 || y < 0 || x >= self.gw as isize || y >= self.gh as isize {
                return;
            }
            let Some(list) = self.cells.get(y as usize * self.gw + x as usize) else { return };
            for &j in list.get(..list.partition_point(|&j| j < i)).unwrap_or(&[]) {
                let Some(q) = pts.get(j) else { continue };
                if q.strength * 0.9 > p.strength {
                    let d = (q.x - p.x).powi(2) + (q.y - p.y).powi(2);
                    *best = best.min(d);
                }
            }
        };
        for r in 0..=rmax {
            if r == 0 {
                scan(cx, cy, &mut best);
            } else {
                // (only the ring's edges that lie inside the grid: a long thin grid would otherwise
                // walk the out-of-grid edges cell by cell on every ring)
                let (xs, ys) = ((cx - r).max(0)..=(cx + r).min(self.gw as isize - 1), (cy - r + 1).max(0)..=(cy + r - 1).min(self.gh as isize - 1));
                for y in [cy - r, cy + r].into_iter().filter(|y| (0..self.gh as isize).contains(y)) {
                    for x in xs.clone() {
                        scan(x, y, &mut best);
                    }
                }
                for x in [cx - r, cx + r].into_iter().filter(|x| (0..self.gw as isize).contains(x)) {
                    for y in ys.clone() {
                        scan(x, y, &mut best);
                    }
                }
            }
            // points in rings beyond `r` are at least `r * cell` away; 1 px absorbs rounding in the cell assignment
            let m = (r as f64 * self.cell - 1.0).max(0.0);
            if best as f64 <= m * m {
                break;
            }
        }
        best
    }
}

fn descriptor(img: &Plane, x: f32, y: f32, angle: f32) -> Option<[f32; DESC_LEN]> {
    let (s, c) = angle.sin_cos();
    let mut d = [0f32; DESC_LEN];
    let (w, h) = (img.width as f32, img.height as f32);
    for j in 0..8 {
        for i in 0..8 {
            let u = (i as f32 - 3.5) * 5.0;
            let v = (j as f32 - 3.5) * 5.0;
            let sx = x + c * u - s * v;
            let sy = y + s * u + c * v;
            if sx < 0.5 || sy < 0.5 || sx > w - 0.5 || sy > h - 0.5 {
                return None;
            }
            d[j * 8 + i] = bilinear(img, sx, sy);
        }
    }
    let mean = d.iter().sum::<f32>() / DESC_LEN as f32;
    let var = d.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / DESC_LEN as f32;
    if var < 1e-10 {
        return None;
    }
    let inv = 1.0 / var.sqrt();
    for v in d.iter_mut() {
        *v = (*v - mean) * inv;
    }
    Some(d)
}

#[inline]
pub fn bilinear(img: &Plane, x: f32, y: f32) -> f32 {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let a = img.get_clamped(x0, y0);
    let b = img.get_clamped(x0 + 1, y0);
    let c = img.get_clamped(x0, y0 + 1);
    let d = img.get_clamped(x0 + 1, y0 + 1);
    let top = a + (b - a) * tx;
    let bot = c + (d - c) * tx;
    top + (bot - top) * ty
}

fn dist2(a: &[f32; DESC_LEN], b: &[f32; DESC_LEN]) -> f32 {
    let mut s = 0.0;
    for i in 0..DESC_LEN {
        let d = a[i] - b[i];
        s += d * d;
    }
    s
}

/// Rows per parallel work item in [`match_features`].
const MATCH_CHUNK: usize = 64;

/// Per-row result: (index of nearest in `b`, d1², d2²); per-column best: (d², row index in `a`).
type RowBest = (usize, f32, f32);
type ColBest = (f32, usize);

/// Putative matches `(index in a, index in b)`: ratio test (`ratio` on distances) and mutual
/// consistency. One pass over the distances yields both each row's nearest two and each column's
/// nearest row; the first minimum wins on ties.
pub fn match_features(a: &Features, b: &Features, ratio: f32) -> Vec<(usize, usize)> {
    if a.is_empty() || b.is_empty() {
        return vec![];
    }
    let nb = b.desc.len();
    let (rows, cols): (Vec<RowBest>, Vec<ColBest>) = a
        .desc
        .par_chunks(MATCH_CHUNK)
        .enumerate()
        .map(|(c, chunk)| {
            let mut rows: Vec<RowBest> = Vec::with_capacity(chunk.len());
            let mut cols: Vec<ColBest> = vec![(f32::INFINITY, usize::MAX); nb];
            for (k, da) in chunk.iter().enumerate() {
                let i = c * MATCH_CHUNK + k;
                let (mut bi, mut d1, mut d2) = (usize::MAX, f32::INFINITY, f32::INFINITY);
                for (j, (db, col)) in b.desc.iter().zip(cols.iter_mut()).enumerate() {
                    let d = dist2(da, db);
                    if d < d1 {
                        d2 = d1;
                        d1 = d;
                        bi = j;
                    } else if d < d2 {
                        d2 = d;
                    }
                    if d < col.0 {
                        *col = (d, i);
                    }
                }
                rows.push((bi, d1, d2));
            }
            (rows, cols)
        })
        .reduce(
            || (Vec::new(), Vec::new()),
            |(mut ra, ca), (rb, cb)| {
                ra.extend(rb);
                // (an empty side is the identity: zipping with it would drop every column)
                let cols = if ca.is_empty() {
                    cb
                } else if cb.is_empty() {
                    ca
                } else {
                    ca.into_iter().zip(cb).map(|(x, y)| if y.0 < x.0 || (y.0 == x.0 && y.1 < x.1) { y } else { x }).collect()
                };
                (ra, cols)
            },
        );
    let r2 = ratio * ratio;
    rows.iter().enumerate().filter(|(i, (j, d1, d2))| *j != usize::MAX && *d1 < r2 * *d2 && cols[*j].1 == *i).map(|(i, (j, _, _))| (i, *j)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(w: usize, h: usize, dx: f32, dy: f32) -> Plane {
        Plane::from_fn(w, h, |x, y| {
            let (u, v) = (x as f32 + 0.5 - dx, y as f32 + 0.5 - dy);
            let a = ((u * 0.071).sin() * (v * 0.053).cos()
                + (u * 0.023 + v * 0.031).sin() * 0.7
                + ((u * 0.011).floor() as i32 + (v * 0.013).floor() as i32).rem_euclid(2) as f32 * 0.6)
                * 0.25
                + 0.5;
            a.clamp(0.0, 1.0)
        })
    }

    fn anms_reference(pts: &[Keypoint], max: usize) -> Vec<usize> {
        if pts.len() <= max {
            return (0..pts.len()).collect();
        }
        let radii: Vec<f32> = (0..pts.len())
            .map(|i| {
                let p = pts[i];
                let mut best = f32::INFINITY;
                for q in &pts[..i] {
                    if q.strength * 0.9 > p.strength {
                        let d = (q.x - p.x).powi(2) + (q.y - p.y).powi(2);
                        best = best.min(d);
                    }
                }
                best
            })
            .collect();
        let mut idx: Vec<usize> = (0..pts.len()).collect();
        idx.sort_by(|&a, &b| radii[b].total_cmp(&radii[a]).then(a.cmp(&b)));
        idx.truncate(max);
        idx
    }

    #[test]
    fn grid_anms_matches_quadratic_reference() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let kp = |x: f32, y: f32, strength: f32| Keypoint { x, y, level: 0, angle: 0.0, strength };
        let mut sets: Vec<(Vec<Keypoint>, usize)> = Vec::new();
        sets.push(((0..3000).map(|_| kp(rnd() * 2000.0, rnd() * 1500.0, rnd())).collect(), 400));
        let centres: Vec<(f32, f32)> = (0..6).map(|_| (rnd() * 2000.0, rnd() * 1500.0)).collect();
        sets.push((
            (0..3000)
                .map(|k| {
                    let (cx, cy) = centres[k % centres.len()];
                    let g = |r: f32| (r - 0.5) * 60.0;
                    kp(cx + g(rnd() + rnd()), cy + g(rnd() + rnd()), rnd())
                })
                .collect(),
            400,
        ));
        sets.push(((0..3000).map(|_| kp((rnd() * 40.0).floor(), (rnd() * 30.0).floor(), rnd())).collect(), 400));
        sets.push(((0..3000).map(|_| kp(rnd() * 2000.0, rnd() * 1500.0, (rnd() * 4.0).floor() + 1.0)).collect(), 400));
        // one row of points: a grid one cell tall, where the rings' top and bottom edges are outside it
        sets.push(((0..3000).map(|i| kp(32.0 + 4.0 * i as f32, 32.0, rnd())).collect(), 400));
        sets.push(((0..50).map(|_| kp(rnd() * 100.0, rnd() * 100.0, rnd())).collect(), 400));
        sets.push(((0..500).map(|_| kp(rnd() * 2000.0, rnd() * 1500.0, rnd())).collect(), 0));
        for (mut pts, max) in sets {
            pts.sort_by(|a, b| b.strength.total_cmp(&a.strength));
            assert_eq!(anms(&pts, max), anms_reference(&pts, max));
        }
    }

    #[test]
    fn shifted_images_match_with_the_shift() {
        let a = pattern(400, 300, 0.0, 0.0);
        let b = pattern(400, 300, 7.0, -4.0);
        let fa = detect(&a, 300);
        let fb = detect(&b, 300);
        assert!(fa.len() > 50, "{} features", fa.len());
        let m = match_features(&fa, &fb, 0.8);
        assert!(m.len() > 20, "{} matches", m.len());
        let good = m
            .iter()
            .filter(|(i, j)| {
                let (p, q) = (fa.points[*i], fb.points[*j]);
                ((q.x - p.x - 7.0).powi(2) + (q.y - p.y + 4.0).powi(2)).sqrt() < 1.5
            })
            .count();
        assert!(good as f32 > m.len() as f32 * 0.8, "{good}/{}", m.len());
    }

    /// Reference: the former two-pass search (nearest each way, then mutual check).
    fn nearest(a: &Features, b: &Features) -> Vec<(usize, f32, f32)> {
        a.desc
            .iter()
            .map(|da| {
                let (mut bi, mut d1, mut d2) = (usize::MAX, f32::INFINITY, f32::INFINITY);
                for (j, db) in b.desc.iter().enumerate() {
                    let d = dist2(da, db);
                    if d < d1 {
                        d2 = d1;
                        d1 = d;
                        bi = j;
                    } else if d < d2 {
                        d2 = d;
                    }
                }
                (bi, d1, d2)
            })
            .collect()
    }

    fn random_features(n: usize, seed: u64, dup_every: usize) -> Features {
        let mut state = seed;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let mut desc: Vec<[f32; DESC_LEN]> = Vec::with_capacity(n);
        for i in 0..n {
            if i > 0 && i % dup_every == 0 {
                let prev = desc[i - 1];
                desc.push(prev);
            } else {
                let mut d = [0.0; DESC_LEN];
                d.iter_mut().for_each(|v| *v = next());
                desc.push(d);
            }
        }
        let points = vec![Keypoint { x: 0.0, y: 0.0, level: 0, angle: 0.0, strength: 1.0 }; n];
        Features { points, desc }
    }

    #[test]
    fn one_pass_matching_equals_two_way_nearest_search() {
        let a = random_features(150, 0x9e37_79b9_7f4a_7c15, 7);
        let mut b = random_features(203, 0xd1b5_4a32_d192_ed03, 5);
        // Make some of `a`'s descriptors reappear in `b` (near-copies, plus exact duplicates).
        for k in 0..60 {
            let mut d = a.desc[k * 2];
            if k % 3 != 0 {
                d[0] += 0.01;
            }
            b.desc[k * 3] = d;
        }
        let ab = nearest(&a, &b);
        let ba = nearest(&b, &a);
        let r2 = 0.95f32 * 0.95;
        let expected: Vec<(usize, usize)> = ab
            .iter()
            .enumerate()
            .filter(|(i, (j, d1, d2))| *j != usize::MAX && *d1 < r2 * *d2 && ba[*j].0 == *i)
            .map(|(i, (j, _, _))| (i, *j))
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(match_features(&a, &b, 0.95), expected);
    }
}
