//! Finds the exposed frame of a film scan: the picture inside the film holder, the unexposed film
//! border (the film base) and the sprocket holes, as a rectangle turned by a small angle.
//!
//! The scan is reduced to a grid of about 320 cells on its long side. Each cell is a holder (much
//! darker than the film base and flat), film base or light (close to the base colour or brighter,
//! and flat) or picture (anything else: darker than the base in some channel, or textured). The
//! picture cells are cleaned of thin rims, the largest connected group is kept, the angle that
//! makes its row and column profiles sharpest is searched within [`MAX_ANGLE`], and the rectangle
//! is the longest run of rows and of columns in which most cells are picture.
//!
//! The result uses the convention of a crop: the straightened frame is the scan turned `angle`
//! degrees about its center (`x' = x cos a - y sin a`, `y' = x sin a + y cos a`, y down), and `rect`
//! is normalized in that frame.

use core::fmt;

/// The largest turn the search considers, in degrees.
pub const MAX_ANGLE: f32 = 10.0;

/// The result is at least this share of the scan's area.
const MIN_AREA: f32 = 0.3;

/// Cells on the long side of the analysis grid.
const GRID: f32 = 320.0;

/// A rectangle covering at least this much of both sides of the scan is the whole scan.
const FILLS: f32 = 0.97;

/// Smallest scan side, in pixels, that can be analyzed.
const MIN_SIDE: usize = 16;

/// The exposed frame: `angle` in degrees (the crop's straighten angle) and `rect` as
/// `[x0, y0, x1, y1]` normalized in the straightened frame, inset by the requested margin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmFrame {
    pub angle: f32,
    pub rect: [f32; 4],
}

/// Why no frame was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoFrame {
    /// Fewer than 16 pixels on a side, or fewer pixels than the size says.
    TooSmall,
    /// No picture cells: the scan is flat, or only film base and holder.
    NoImage,
    /// The picture reaches every edge: nothing to crop away.
    FillsScan,
    /// The frame found is under 30 % of the scan's area.
    Unclear,
}

impl fmt::Display for NoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NoFrame::TooSmall => "the scan is too small to find a frame in",
            NoFrame::NoImage => "no frame found: the scan has no exposed area apart from the film base and holder",
            NoFrame::FillsScan => "no frame found: the picture fills the whole scan",
            NoFrame::Unclear => "no clear frame found: the edges are not distinct enough (the frame would be under 30 % of the scan)",
        })
    }
}

/// The scan reduced to cells: mean colour and luma.
struct Cells {
    w: usize,
    h: usize,
    rgb: Vec<[f32; 3]>,
    luma: Vec<f32>,
}

fn reduce(pixels: &[[f32; 3]], w: usize, h: usize) -> Cells {
    let f = (w.max(h) as f32 / GRID).max(1.0);
    let gw = ((w as f32 / f).round() as usize).clamp(1, w);
    let gh = ((h as f32 / f).round() as usize).clamp(1, h);
    let mut rgb = Vec::with_capacity(gw * gh);
    for j in 0..gh {
        let (y0, y1) = (j * h / gh, ((j + 1) * h / gh).max(j * h / gh + 1).min(h));
        for i in 0..gw {
            let (x0, x1) = (i * w / gw, ((i + 1) * w / gw).max(i * w / gw + 1).min(w));
            let mut acc = [0.0f32; 3];
            let mut n = 0.0f32;
            for y in y0..y1 {
                for p in pixels.get(y * w + x0..y * w + x1).unwrap_or(&[]) {
                    for (a, v) in acc.iter_mut().zip(p) {
                        *a += if v.is_finite() { v.max(0.0) } else { 0.0 };
                    }
                    n += 1.0;
                }
            }
            rgb.push(acc.map(|a| a / n.max(1.0)));
        }
    }
    let luma = rgb.iter().map(|c| (c[0] + c[1] + c[2]) / 3.0).collect();
    Cells { w: gw, h: gh, rgb, luma }
}

/// Standard deviation of the luma over each cell's 3 x 3 neighborhood.
fn texture(c: &Cells) -> Vec<f32> {
    let at = |x: isize, y: isize| {
        let (x, y) = (x.clamp(0, c.w as isize - 1) as usize, y.clamp(0, c.h as isize - 1) as usize);
        c.luma.get(y * c.w + x).copied().unwrap_or(0.0)
    };
    let mut out = Vec::with_capacity(c.w * c.h);
    for y in 0..c.h as isize {
        for x in 0..c.w as isize {
            let (mut s, mut s2) = (0.0f32, 0.0f32);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let v = at(x + dx, y + dy);
                    s += v;
                    s2 += v * v;
                }
            }
            let m = s / 9.0;
            out.push(((s2 / 9.0 - m * m).max(0.0)).sqrt());
        }
    }
    out
}

/// The `q`-quantile (0..1) of `v`.
fn quantile(v: &[f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s: Vec<f32> = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let i = ((s.len() - 1) as f32 * q.clamp(0.0, 1.0)).round() as usize;
    s.get(i).copied().unwrap_or(0.0)
}

/// The film base: the brightest large flat area. Bins the luma of flat, not dark cells, takes the
/// highest bin holding at least a quarter of the fullest one (sprocket holes are bright but small),
/// and averages the cells of that bin and its neighbors.
fn estimate_base(c: &Cells, tex: &[f32]) -> [f32; 3] {
    let reference = quantile(&c.luma, 0.99);
    let flat: Vec<usize> = (0..c.luma.len())
        .filter(|&i| tex.get(i).is_some_and(|&t| t < 0.03 * reference) && c.luma.get(i).is_some_and(|&l| l > 0.1 * reference))
        .collect();
    let top = flat.iter().filter_map(|&i| c.luma.get(i)).fold(0.0f32, |a, &b| a.max(b));
    if flat.is_empty() || top <= 0.0 {
        return [0, 1, 2].map(|ch| quantile(&c.rgb.iter().map(|p| p[ch]).collect::<Vec<_>>(), 0.98));
    }
    const BINS: usize = 48;
    let bin = |l: f32| (((l / top) * BINS as f32) as usize).min(BINS - 1);
    let mut count = [0usize; BINS];
    for &i in &flat {
        if let Some(l) = c.luma.get(i)
            && let Some(n) = count.get_mut(bin(*l))
        {
            *n += 1;
        }
    }
    let fullest = count.iter().copied().max().unwrap_or(0);
    let chosen = (0..BINS).rev().find(|&b| count.get(b).is_some_and(|&n| n * 4 >= fullest && n > 0)).unwrap_or(0);
    let mut acc = [0.0f32; 3];
    let mut n = 0.0f32;
    for &i in &flat {
        if let (Some(l), Some(p)) = (c.luma.get(i), c.rgb.get(i))
            && bin(*l).abs_diff(chosen) <= 1
        {
            for (a, v) in acc.iter_mut().zip(p) {
                *a += v;
            }
            n += 1.0;
        }
    }
    acc.map(|a| a / n.max(1.0))
}

/// 3 x 3 erosion (`erode`) or dilation of a mask; cells past the edge read as their nearest cell.
fn morph(m: &[bool], w: usize, h: usize, erode: bool) -> Vec<bool> {
    let at = |x: isize, y: isize| {
        let (x, y) = (x.clamp(0, w as isize - 1) as usize, y.clamp(0, h as isize - 1) as usize);
        m.get(y * w + x).copied().unwrap_or(false)
    };
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h as isize {
        for x in 0..w as isize {
            let mut all = true;
            let mut any = false;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let v = at(x + dx, y + dy);
                    all &= v;
                    any |= v;
                }
            }
            out.push(if erode { all } else { any });
        }
    }
    out
}

/// Keeps the largest 4-connected group of `m`.
fn largest_group(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut label = vec![0usize; m.len()];
    let (mut best, mut best_size, mut next) = (0usize, 0usize, 0usize);
    let mut stack = Vec::new();
    for start in 0..m.len() {
        if !m.get(start).copied().unwrap_or(false) || label.get(start).copied().unwrap_or(1) != 0 {
            continue;
        }
        next += 1;
        let mut size = 0;
        stack.push(start);
        if let Some(l) = label.get_mut(start) {
            *l = next;
        }
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % w, i / w);
            let mut visit = |j: usize| {
                if m.get(j).copied().unwrap_or(false)
                    && let Some(l) = label.get_mut(j)
                    && *l == 0
                {
                    *l = next;
                    stack.push(j);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < w {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - w);
            }
            if y + 1 < h {
                visit(i + w);
            }
        }
        if size > best_size {
            (best, best_size) = (next, size);
        }
    }
    label.iter().map(|&l| l == best && best != 0).collect()
}

/// Cell centers (grid units) of the true cells of `m`.
fn centers(m: &[bool], w: usize) -> Vec<(f32, f32)> {
    m.iter().enumerate().filter(|(_, v)| **v).map(|(i, _)| ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5)).collect()
}

/// A cell center turned `angle` radians (sin, cos given) about the grid center.
fn turn(p: (f32, f32), (sin, cos): (f32, f32), (cx, cy): (f32, f32)) -> (f32, f32) {
    let (dx, dy) = (p.0 - cx, p.1 - cy);
    (cx + dx * cos - dy * sin, cy + dx * sin + dy * cos)
}

/// Row and column profiles of `pts` turned by `angle` degrees, over a canvas padded by half the
/// grid on each side. `keep` selects the points.
fn profiles(pts: &[(f32, f32)], angle: f32, (gw, gh): (usize, usize), keep: impl Fn(f32, f32) -> bool) -> (Vec<f32>, Vec<f32>) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let c = (gw as f32 / 2.0, gh as f32 / 2.0);
    let (pw, ph) = (gw / 2, gh / 2);
    let mut cols = vec![0.0f32; gw + 2 * pw];
    let mut rows = vec![0.0f32; gh + 2 * ph];
    for &p in pts {
        let (x, y) = turn(p, (sin, cos), c);
        if !keep(x, y) {
            continue;
        }
        let (ix, iy) = ((x.floor() as isize + pw as isize).max(0) as usize, (y.floor() as isize + ph as isize).max(0) as usize);
        if let Some(v) = cols.get_mut(ix) {
            *v += 1.0;
        }
        if let Some(v) = rows.get_mut(iy) {
            *v += 1.0;
        }
    }
    (rows, cols)
}

/// How sharp the profiles' steps are: the sum of squared differences between neighbors.
fn sharpness(p: &[f32]) -> f32 {
    p.windows(2).map(|w| (w[1] - w[0]) * (w[1] - w[0])).sum()
}

/// The angle in `[-MAX_ANGLE, MAX_ANGLE]` that makes the picture's edges axis-aligned.
fn estimate_angle(pts: &[(f32, f32)], dims: (usize, usize)) -> f32 {
    let score = |a: f32| {
        let (r, c) = profiles(pts, a, dims, |_, _| true);
        sharpness(&r) + sharpness(&c)
    };
    let mut best = (0.0f32, score(0.0));
    let mut a = -MAX_ANGLE;
    while a <= MAX_ANGLE + 1e-3 {
        let s = score(a);
        if s > best.1 * 1.0005 {
            best = (a, s);
        }
        a += 1.0;
    }
    let centre = best.0;
    let mut a = centre - 1.0;
    while a <= centre + 1.0 + 1e-3 {
        if a.abs() <= MAX_ANGLE {
            let s = score(a);
            if s > best.1 {
                best = (a, s);
            }
        }
        a += 0.1;
    }
    best.0
}

/// The longest run of bins at or above half the fullest one, bridging gaps of up to 3 bins.
/// Returns `(start, end)` with `end` exclusive.
fn longest_run(p: &[f32]) -> Option<(usize, usize)> {
    let top = p.iter().copied().fold(0.0f32, f32::max);
    if top <= 0.0 {
        return None;
    }
    let on = |i: usize| p.get(i).is_some_and(|&v| v >= 0.5 * top);
    let mut best: Option<(usize, usize)> = None;
    let mut cur: Option<(usize, usize)> = None;
    for i in 0..p.len() {
        if on(i) {
            cur = match cur {
                Some((s, e)) if i <= e + 3 => Some((s, i + 1)),
                Some(r) => {
                    if best.is_none_or(|b| r.1 - r.0 > b.1 - b.0) {
                        best = Some(r);
                    }
                    Some((i, i + 1))
                }
                None => Some((i, i + 1)),
            };
        }
    }
    if let Some(r) = cur
        && best.is_none_or(|b| r.1 - r.0 > b.1 - b.0)
    {
        best = Some(r);
    }
    best
}

/// Finds the exposed frame of a `w x h` scan (row-major linear or encoded samples, any positive
/// scale). `base` is the film base colour in the same values when known (a picked or measured one),
/// else it is estimated from the brightest large flat area. `margin` is the inset from the frame's
/// edges as a share of the scan's short side (0.01 = 1 %), clamped to `0..=0.1`.
pub fn find_frame(pixels: &[[f32; 3]], w: usize, h: usize, base: Option<[f32; 3]>, margin: f32) -> Result<FilmFrame, NoFrame> {
    if w < MIN_SIDE || h < MIN_SIDE || pixels.len() < w.saturating_mul(h) {
        return Err(NoFrame::TooSmall);
    }
    // a margin that is not a number has no clamp: refuse it before it reaches the rectangle
    if !margin.is_finite() {
        return Err(NoFrame::Unclear);
    }
    let cells = reduce(pixels, w, h);
    let (gw, gh) = (cells.w, cells.h);
    let tex = texture(&cells);
    let base = base.filter(|b| b.iter().all(|v| v.is_finite() && *v > 0.0)).unwrap_or_else(|| estimate_base(&cells, &tex));
    // every threshold below is relative to the base, so the scan's scale does not matter
    let base_luma = (base[0] + base[1] + base[2]) / 3.0;
    if !(base_luma.is_finite() && base_luma > 0.0) {
        return Err(NoFrame::NoImage);
    }
    let flat_below = 0.03 * base_luma;
    let picture: Vec<bool> = (0..cells.luma.len())
        .map(|i| {
            let (Some(c), Some(&l), Some(&t)) = (cells.rgb.get(i), cells.luma.get(i), tex.get(i)) else { return false };
            let flat = t < flat_below;
            let holder = l < 0.1 * base_luma && flat;
            let ratio = (0..3).map(|ch| if base[ch] > 0.0 { c[ch] / base[ch] } else { f32::INFINITY }).fold(f32::INFINITY, f32::min);
            !holder && (ratio < 0.8 || !flat)
        })
        .collect();
    let mut mask = picture;
    for _ in 0..2 {
        mask = morph(&mask, gw, gh, true);
    }
    for _ in 0..2 {
        mask = morph(&mask, gw, gh, false);
    }
    let mask = largest_group(&mask, gw, gh);
    let pts = centers(&mask, gw);
    if pts.len() < 16 {
        return Err(NoFrame::NoImage);
    }
    let angle = estimate_angle(&pts, (gw, gh));

    // the rectangle: rows, then the columns within them, then the rows within those columns
    let (pw, ph) = ((gw / 2) as f32, (gh / 2) as f32);
    let (rows, _) = profiles(&pts, angle, (gw, gh), |_, _| true);
    let (r0, r1) = longest_run(&rows).ok_or(NoFrame::NoImage)?;
    let (_, cols) = profiles(&pts, angle, (gw, gh), |_, y| (y + ph) >= r0 as f32 && (y + ph) < r1 as f32);
    let (c0, c1) = longest_run(&cols).ok_or(NoFrame::NoImage)?;
    let (rows, _) = profiles(&pts, angle, (gw, gh), |x, _| (x + pw) >= c0 as f32 && (x + pw) < c1 as f32);
    let (r0, r1) = longest_run(&rows).ok_or(NoFrame::NoImage)?;

    // grid units of the straightened frame
    let (x0, x1) = (c0 as f32 - pw, c1 as f32 - pw);
    let (y0, y1) = (r0 as f32 - ph, r1 as f32 - ph);
    let (fw, fh) = ((x1 - x0) / gw as f32, (y1 - y0) / gh as f32);
    if fw >= FILLS && fh >= FILLS {
        return Err(NoFrame::FillsScan);
    }
    // inset by the margin (a share of the short side, in cells), then shrink toward the center
    // until the turned corners are on the scan
    let m = margin.clamp(0.0, 0.1) * gw.min(gh) as f32;
    let (rx0, ry0, rx1, ry1) = (x0 + m, y0 + m, x1 - m, y1 - m);
    if rx1 <= rx0 || ry1 <= ry0 {
        return Err(NoFrame::Unclear);
    }
    let (sin, cos) = angle.to_radians().sin_cos();
    // (relative to the grid center from here on)
    let (cx, cy) = ((rx0 + rx1) / 2.0 - gw as f32 / 2.0, (ry0 + ry1) / 2.0 - gh as f32 / 2.0);
    let (hw, hh) = ((rx1 - rx0) / 2.0, (ry1 - ry0) / 2.0);
    // the rect's corners in the straightened frame (origin: grid center) turned back by `angle`
    let mut k = 1.0f32;
    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let (px, py) = (cx, cy);
        let (ox, oy) = (sx * hw, sy * hh);
        // inverse turn: x = x' cos + y' sin, y = -x' sin + y' cos
        let (bx, by) = (px * cos + py * sin, -px * sin + py * cos);
        let (dx, dy) = (ox * cos + oy * sin, -ox * sin + oy * cos);
        for (b, d, half) in [(bx, dx, gw as f32 / 2.0), (by, dy, gh as f32 / 2.0)] {
            if d > 1e-6 {
                k = k.min(((half - b) / d).max(0.0));
            } else if d < -1e-6 {
                k = k.min(((-half - b) / d).max(0.0));
            }
        }
    }
    let (hw, hh) = (hw * k, hh * k);
    let (gwf, ghf) = (gw as f32, gh as f32);
    let rect = [(cx - hw + gwf / 2.0) / gwf, (cy - hh + ghf / 2.0) / ghf, (cx + hw + gwf / 2.0) / gwf, (cy + hh + ghf / 2.0) / ghf];
    if (rect[2] - rect[0]) * (rect[3] - rect[1]) < MIN_AREA {
        return Err(NoFrame::Unclear);
    }
    Ok(FilmFrame { angle, rect })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: [f32; 3] = [0.8, 0.45, 0.2];

    /// A deterministic value in -1..1 for an integer pair.
    fn noise(x: i64, y: i64, seed: u64) -> f32 {
        let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
            ^ seed.wrapping_mul(0x1656_67B1_9E37_79F9);
        h ^= h >> 29;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 32;
        (h % 20001) as f32 / 10000.0 - 1.0
    }

    /// The scene the scan shows, in the straightened frame (`u`, `v` in 0..1 of the canvas).
    struct Scene {
        /// Exposed frame, normalized in the straightened frame.
        frame: [f32; 4],
        /// Film strip (frame and base), the rest is holder.
        strip: [f32; 4],
    }

    impl Scene {
        fn new(frame: [f32; 4]) -> Self {
            Self { frame, strip: [0.04, 0.08, 0.96, 0.92] }
        }

        fn sample(&self, u: f32, v: f32, (w, h): (f32, f32), seed: u64) -> [f32; 3] {
            let inside = |r: &[f32; 4]| u >= r[0] && u < r[2] && v >= r[1] && v < r[3];
            let n = noise((u * w) as i64, (v * h) as i64, seed) * 0.01;
            if !inside(&self.strip) {
                return [0.005; 3];
            }
            if inside(&self.frame) {
                // texture: smooth variation plus per-pixel noise, always darker than the base
                let t = 0.5 + 0.25 * ((u * 23.0).sin() + (v * 31.0 + u * 7.0).cos());
                let k = 0.25 + 0.4 * t;
                return [BASE[0] * k + n, BASE[1] * (k * 0.9) + n, BASE[2] * (k * 0.8) + n];
            }
            // sprocket holes along the long edges of the strip
            let (pu, pv) = ((u * w / 22.0).fract(), v);
            let hole = pu > 0.25 && pu < 0.75 && ((pv > 0.11 && pv < 0.16) || (pv > 0.84 && pv < 0.89));
            if hole {
                return [0.95 + n, 0.95 + n, 0.95 + n];
            }
            [BASE[0] + n, BASE[1] + n, BASE[2] + n]
        }
    }

    /// The scan of `scene` turned so that the straightened frame is the scan turned `angle` degrees.
    fn render(scene: &Scene, angle: f32, w: usize, h: usize, seed: u64) -> Vec<[f32; 3]> {
        let (sin, cos) = angle.to_radians().sin_cos();
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let (u, v) = ((cx + dx * cos - dy * sin) / w as f32, (cy + dx * sin + dy * cos) / h as f32);
                out.push(scene.sample(u, v, (w as f32, h as f32), seed));
            }
        }
        out
    }

    /// Whether the detected frame lies inside the true one (within `slack` of the short side) and
    /// covers at least `cover` of its area.
    fn check(found: &FilmFrame, truth: &Scene, true_angle: f32, (w, h): (usize, usize), cover: f32, label: &str) {
        let (wf, hf) = (w as f32, h as f32);
        let slack = 0.004 * wf.min(hf);
        let (sin_t, cos_t) = true_angle.to_radians().sin_cos();
        let (sin_d, cos_d) = found.angle.to_radians().sin_cos();
        let (cx, cy) = (wf / 2.0, hf / 2.0);
        // a point of the detected frame (normalized, straightened by the detected angle) in the true straightened frame (pixels)
        let to_truth = |u: f32, v: f32| {
            let (dx, dy) = (u * wf - cx, v * hf - cy);
            // back to the scan, then into the true straightened frame
            let (sx, sy) = (dx * cos_d + dy * sin_d, -dx * sin_d + dy * cos_d);
            (cx + sx * cos_t - sy * sin_t, cy + sx * sin_t + sy * cos_t)
        };
        let t = truth.frame;
        let n = 20;
        let mut outside = 0;
        for i in 0..=n {
            for j in 0..=n {
                let (u, v) = (
                    found.rect[0] + (found.rect[2] - found.rect[0]) * i as f32 / n as f32,
                    found.rect[1] + (found.rect[3] - found.rect[1]) * j as f32 / n as f32,
                );
                let (x, y) = to_truth(u, v);
                if x < t[0] * wf - slack || x > t[2] * wf + slack || y < t[1] * hf - slack || y > t[3] * hf + slack {
                    outside += 1;
                }
            }
        }
        assert_eq!(outside, 0, "{label}: {outside} sample points of the detected frame lie outside the true frame: {found:?}");
        let area = (found.rect[2] - found.rect[0]) * (found.rect[3] - found.rect[1]);
        let truth_area = (t[2] - t[0]) * (t[3] - t[1]);
        assert!(area >= cover * truth_area, "{label}: covers {:.3} of the frame: {found:?}", area / truth_area);
        assert!((found.angle - true_angle).abs() <= 0.3, "{label}: angle {} for {true_angle}", found.angle);
        eprintln!("{label}: coverage {:.3}, angle error {:.2}", area / truth_area, found.angle - true_angle);
    }

    #[test]
    fn finds_the_frame_at_several_angles_and_positions() {
        let frames = [[0.15, 0.22, 0.85, 0.78], [0.08, 0.18, 0.65, 0.82], [0.3, 0.2, 0.92, 0.8]];
        for (k, frame) in frames.iter().enumerate() {
            for angle in [0.0f32, 3.0, -3.0, 8.0, -8.0] {
                let scene = Scene::new(*frame);
                let (w, h) = (900, 600);
                let scan = render(&scene, angle, w, h, k as u64);
                let found = find_frame(&scan, w, h, None, 0.01).unwrap_or_else(|e| panic!("frame {k} at {angle}: {e}"));
                check(&found, &scene, angle, (w, h), 0.9, &format!("frame {k} at {angle}"));
            }
        }
    }

    #[test]
    fn a_given_base_finds_the_same_frame() {
        let scene = Scene::new([0.15, 0.22, 0.85, 0.78]);
        let scan = render(&scene, -3.0, 900, 600, 7);
        let found = find_frame(&scan, 900, 600, Some(BASE), 0.01).unwrap();
        check(&found, &scene, -3.0, (900, 600), 0.9, "given base");
    }

    /// The doc promises any positive scale: the same scan at 1e-7 finds the same frame.
    #[test]
    fn the_frame_is_found_at_any_scale() {
        let (w, h) = (100, 100);
        let base = [0.8, 0.45, 0.2];
        let picture = [0.4, 0.2, 0.1];
        for scale in [1.0f32, 1e-7] {
            let scan: Vec<[f32; 3]> = (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let c = if (10..90).contains(&x) && (10..90).contains(&y) { picture } else { base };
                    c.map(|v| v * scale)
                })
                .collect();
            let found = find_frame(&scan, w, h, Some(base.map(|v| v * scale)), 0.0).unwrap_or_else(|e| panic!("scale {scale}: {e}"));
            assert!(found.rect[0] >= 0.05 && found.rect[2] <= 0.95 && found.rect[2] - found.rect[0] > 0.6, "scale {scale}: {found:?}");
        }
    }

    #[test]
    fn a_margin_that_is_not_finite_is_refused() {
        let scene = Scene::new([0.15, 0.22, 0.85, 0.78]);
        let scan = render(&scene, 0.0, 400, 300, 3);
        assert!(find_frame(&scan, 400, 300, None, 0.01).is_ok());
        for m in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(find_frame(&scan, 400, 300, None, m).is_err(), "margin {m}");
        }
    }

    #[test]
    fn a_larger_margin_gives_a_smaller_frame() {
        let scene = Scene::new([0.15, 0.22, 0.85, 0.78]);
        let scan = render(&scene, 0.0, 900, 600, 3);
        let area = |f: FilmFrame| (f.rect[2] - f.rect[0]) * (f.rect[3] - f.rect[1]);
        let thin = find_frame(&scan, 900, 600, None, 0.0).unwrap();
        let wide = find_frame(&scan, 900, 600, None, 0.05).unwrap();
        assert!(area(wide) < area(thin));
    }

    #[test]
    fn no_frame_in_a_flat_tiny_or_all_picture_scan() {
        let flat = vec![BASE; 400 * 300];
        assert_eq!(find_frame(&flat, 400, 300, None, 0.01), Err(NoFrame::NoImage));
        let grey = vec![[0.3; 3]; 400 * 300];
        assert!(find_frame(&grey, 400, 300, None, 0.01).is_err());
        let black = vec![[0.0; 3]; 400 * 300];
        assert!(find_frame(&black, 400, 300, None, 0.01).is_err());
        assert_eq!(find_frame(&[[0.5; 3]], 1, 1, None, 0.01), Err(NoFrame::TooSmall));
        assert_eq!(find_frame(&[[0.5; 3]; 6], 3, 2, None, 0.01), Err(NoFrame::TooSmall));
        // all picture: the frame covers the whole scan
        let scene = Scene { frame: [-1.0, -1.0, 2.0, 2.0], strip: [-1.0, -1.0, 2.0, 2.0] };
        let all = render(&scene, 0.0, 400, 300, 1);
        // (without a base the smooth picture can pass for base: no frame either way)
        assert!(find_frame(&all, 400, 300, None, 0.01).is_err());
        assert_eq!(find_frame(&all, 400, 300, Some(BASE), 0.01), Err(NoFrame::FillsScan));
    }

    #[test]
    fn hostile_input_does_not_panic() {
        let (w, h) = (64, 48);
        let n = w * h;
        let cases: Vec<(Vec<[f32; 3]>, usize, usize, Option<[f32; 3]>, f32)> = vec![
            (vec![], 0, 0, None, 0.01),
            (vec![[0.0; 3]; n], 0, 48, None, 0.01),
            (vec![[0.0; 3]; n], usize::MAX, usize::MAX, None, 0.01),
            (vec![[0.0; 3]; 10], w, h, None, 0.01),
            (vec![[f32::NAN; 3]; n], w, h, None, 0.01),
            (vec![[f32::INFINITY; 3]; n], w, h, None, f32::NAN),
            (vec![[-5.0; 3]; n], w, h, Some([f32::NAN; 3]), -1.0),
            (vec![[1e30; 3]; n], w, h, Some([0.0; 3]), 100.0),
            ((0..n).map(|i| [noise(i as i64, 1, 1).abs(); 3]).collect(), w, h, None, 0.5),
            (vec![[0.5; 3]; 16 * 16], 16, 16, None, 0.0),
            (vec![[0.5; 3]; n], w, h, Some(BASE), f32::NAN),
            (vec![[0.5; 3]; n], w, h, Some(BASE), f32::INFINITY),
            (vec![[0.5; 3]; n], w, h, Some(BASE), f32::NEG_INFINITY),
            (vec![[0.5; 3]; 4000], 4000, 1, None, 0.01),
        ];
        for (px, w, h, base, m) in cases {
            let _ = find_frame(&px, w, h, base, m);
        }
    }
}
