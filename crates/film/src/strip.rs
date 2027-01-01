//! Finds the frame from the film's geometry: the holder around the strip, the sprocket holes and
//! the standard sizes of the formats.
//!
//! The scan is reduced to a grid of cells and read in the orientation where the strip runs along
//! the rows (both orientations are tried, the more confident wins). Steps:
//! 1. The strip's long edges are the sharpest steps between holder and film in the profile across
//!    the strip, searched over the turn.
//! 2. Rows of sprocket holes are rows of bright blobs along the strip at one pitch (4.75 mm).
//!    The pitch gives the scale, and the holes confirm 35 mm film.
//! 3. The scale (film width, or hole pitch) and the strip's centre line place the image band;
//!    each long edge of the frame is moved within 1.5 mm to the strongest steady density step.
//! 4. The short edges come from a one-dimensional search: the frames of a format sit on a lattice
//!    along the strip, and the phase and format with the most step evidence at the lattice's
//!    edges win. The complete frame nearest the scan's centre is the result.
//! 5. The short edges are refined to sub-cell positions at the peak of the step, and the long
//!    edges by a parabola through the step evidence.
//!
//! The turn comes from the strip's edges; with no edge in view it comes from the sharpest row
//! profile of the scan. A scan with no strip edge and no sprocket holes is not a film strip as this
//! module reads it.

use crate::frame::{Cells, Format, NoFrame};

/// What the geometry reading found.
pub(crate) enum Outcome {
    Found(Found),
    /// No strip edge and no sprocket holes (or holes that fit no format): nothing to read.
    NotFilm,
    Declined(NoFrame),
    /// Fitting sprocket holes rule out the requested 120 format.
    HolesContradictFormat,
}

/// A frame read from the geometry; `rect` is normalized in the straightened frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    pub angle: f32,
    pub rect: [f32; 4],
    pub format: Format,
    pub confidence: f32,
    /// Read as 120 film only because no holes were seen (no format was asked for).
    pub guess: bool,
}

/// The least confidence that gives a crop.
pub(crate) const MIN_CONFIDENCE: f32 = 0.55;

const WIDTH_35: f32 = 35.0;
const WIDTH_120: f32 = 61.5;
pub(crate) const BAND_35: f32 = 24.0;
pub(crate) const BAND_120: f32 = 56.0;
const HOLE_PITCH: f32 = 4.75;
/// Distance of a hole row's centre from the film's edge.
const HOLE_ROW: f32 = 3.0;
const MAX_ANGLE: f32 = 10.0;

/// Cells on the long side of the geometry grid.
pub(crate) const GRID: f32 = 480.0;

impl Format {
    /// Frame length in mm.
    pub(crate) fn length(self) -> f32 {
        match self {
            Format::Mm35 => 36.0,
            Format::Half => 18.0,
            Format::Pano => 65.0,
            Format::F645 => 41.5,
            Format::F66 => 56.0,
            Format::F67 => 69.0,
            Format::F68 => 76.0,
            Format::F69 => 84.0,
        }
    }

    pub(crate) fn is_120(self) -> bool {
        matches!(self, Format::F645 | Format::F66 | Format::F67 | Format::F68 | Format::F69)
    }

    pub(crate) fn of(is_120: bool) -> &'static [Format] {
        if is_120 { &[Format::F645, Format::F66, Format::F67, Format::F68, Format::F69] } else { &[Format::Mm35, Format::Half, Format::Pano] }
    }

    /// Gap between frames in mm: nominal pitch 38 for full frames, a range for the others.
    fn gaps(self) -> &'static [f32] {
        match self {
            Format::Mm35 | Format::Pano | Format::Half => &[2.0],
            _ => &[3.0, 4.0, 5.0, 6.0, 8.0],
        }
    }
}

/// The cells of a scan, read with the strip along the rows.
#[derive(Clone)]
struct Plane {
    w: usize,
    h: usize,
    rgb: Vec<[f32; 3]>,
    luma: Vec<f32>,
}

impl Plane {
    fn from(c: &Cells, transpose: bool) -> Plane {
        if !transpose {
            return Plane { w: c.w, h: c.h, rgb: c.rgb.clone(), luma: c.luma.clone() };
        }
        let (w, h) = (c.h, c.w);
        let mut rgb = Vec::with_capacity(w * h);
        let mut luma = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let i = x * c.w + y;
                rgb.push(c.rgb.get(i).copied().unwrap_or([0.0; 3]));
                luma.push(c.luma.get(i).copied().unwrap_or(0.0));
            }
        }
        Plane { w, h, rgb, luma }
    }
}

/// The plane turned so that the strip is straight: `x' = x cos a - y sin a`, `y' = x sin a + y cos a`
/// about the centre. Cells outside the scan are NaN.
struct Raster {
    w: usize,
    h: usize,
    rgb: Vec<[f32; 3]>,
    luma: Vec<f32>,
}

fn straighten(p: &Plane, angle: f32) -> Raster {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (cx, cy) = (p.w as f32 / 2.0, p.h as f32 / 2.0);
    let mut rgb = Vec::with_capacity(p.w * p.h);
    for v in 0..p.h {
        for u in 0..p.w {
            let (du, dv) = (u as f32 + 0.5 - cx, v as f32 + 0.5 - cy);
            let (x, y) = (cx + du * cos + dv * sin - 0.5, cy - du * sin + dv * cos - 0.5);
            rgb.push(sample(p, x, y));
        }
    }
    let luma = rgb.iter().map(|c| (c[0] + c[1] + c[2]) / 3.0).collect();
    Raster { w: p.w, h: p.h, rgb, luma }
}

fn sample(p: &Plane, x: f32, y: f32) -> [f32; 3] {
    if !(x >= 0.0 && y >= 0.0 && x <= p.w as f32 - 1.0 && y <= p.h as f32 - 1.0) {
        return [f32::NAN; 3];
    }
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(p.w - 1), (y0 + 1).min(p.h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let g = |xx: usize, yy: usize| p.rgb.get(yy * p.w + xx).copied().unwrap_or([0.0; 3]);
    let (a, b, c, d) = (g(x0, y0), g(x1, y0), g(x0, y1), g(x1, y1));
    [0, 1, 2].map(|k| a[k] * (1.0 - fx) * (1.0 - fy) + b[k] * fx * (1.0 - fy) + c[k] * (1.0 - fx) * fy + d[k] * fx * fy)
}

impl Raster {
    fn l(&self, u: usize, v: usize) -> f32 {
        self.luma.get(v * self.w + u).copied().unwrap_or(f32::NAN)
    }

    /// Luma at a fractional row (linear), NaN off the scan.
    fn lv(&self, u: usize, v: f32) -> f32 {
        if !(v >= 0.0 && v <= self.h as f32 - 1.0) {
            return f32::NAN;
        }
        let v0 = v.floor() as usize;
        let f = v - v0 as f32;
        let a = self.l(u, v0);
        if f < 1e-4 { a } else { a * (1.0 - f) + self.l(u, (v0 + 1).min(self.h - 1)) * f }
    }

    fn c(&self, u: usize, v: usize) -> [f32; 3] {
        self.rgb.get(v * self.w + u).copied().unwrap_or([f32::NAN; 3])
    }
}

// ---- strip edges -------------------------------------------------------------------------------

/// Share of film cells in each row of the turned plane (row `b` is row `b` of the raster), and
/// whether the scan covers the row's full width.
fn film_profile(film: &[bool], w: usize, h: usize, angle: f32) -> (Vec<f32>, Vec<bool>) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (mut sum, mut cnt) = (vec![0.0f32; h], vec![0.0f32; h]);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let v = (cy + dx * sin + dy * cos).floor();
            if v < 0.0 || v >= h as f32 {
                continue;
            }
            if let (Some(s), Some(c)) = (sum.get_mut(v as usize), cnt.get_mut(v as usize)) {
                *s += if film.get(y * w + x).copied().unwrap_or(false) { 1.0 } else { 0.0 };
                *c += 1.0;
            }
        }
    }
    let top = cnt.iter().copied().fold(0.0f32, f32::max);
    let valid = cnt.iter().map(|&c| c >= 0.7 * top && c > 0.0).collect();
    let p = sum.iter().zip(&cnt).map(|(s, c)| if *c > 0.0 { s / c } else { 0.0 }).collect();
    (p, valid)
}

/// A step of a profile: where (row coordinate) and how large.
#[derive(Clone, Copy, Debug)]
struct Step {
    pos: f32,
    size: f32,
}

/// The strongest rise and fall of the profile `p` over its valid rows: mean of the 3 rows after
/// minus the 3 before, positioned at the centroid of the steps next to the peak.
fn strongest_steps(p: &[f32], valid: &[bool]) -> (Option<Step>, Option<Step>) {
    const K: usize = 3;
    let n = p.len();
    let mut steps = vec![0.0f32; n];
    for b in K..n.saturating_sub(K) {
        if (b - K..b + K).all(|i| valid.get(i).copied().unwrap_or(false)) {
            let after: f32 = p.get(b..b + K).map_or(0.0, |s| s.iter().sum::<f32>() / K as f32);
            let before: f32 = p.get(b - K..b).map_or(0.0, |s| s.iter().sum::<f32>() / K as f32);
            if let Some(s) = steps.get_mut(b) {
                *s = after - before;
            }
        }
    }
    let find = |sign: f32| {
        let (b, best) = steps.iter().enumerate().fold((0, 0.0f32), |a, (i, &s)| if s * sign > a.1 { (i, s * sign) } else { a });
        if best < 0.5 {
            return None;
        }
        let (mut wsum, mut psum) = (0.0f32, 0.0f32);
        for i in b.saturating_sub(K)..(b + K + 1).min(n) {
            let s = (steps.get(i).copied().unwrap_or(0.0) * sign).max(0.0);
            wsum += s;
            psum += s * i as f32;
        }
        Some(Step { pos: psum / wsum.max(1e-6), size: best })
    };
    (find(1.0), find(-1.0))
}

/// The holder-to-film edges of the strip.
struct StripEdges {
    angle: f32,
    /// The edge with film below it (larger row), and the edge with film above it.
    lo: Option<Step>,
    hi: Option<Step>,
}

/// Searches the turn for the sharpest holder-to-film edges.
fn strip_edges(film: &[bool], w: usize, h: usize) -> Option<StripEdges> {
    let eval = |a: f32| {
        let (p, valid) = film_profile(film, w, h, a);
        let (rise, fall) = strongest_steps(&p, &valid);
        (rise, fall, rise.map_or(0.0, |s| s.size) + fall.map_or(0.0, |s| s.size))
    };
    let mut best: Option<(f32, f32)> = None;
    let mut a = -MAX_ANGLE;
    while a <= MAX_ANGLE + 1e-3 {
        let s = eval(a).2;
        if s > best.map_or(0.0, |b| b.1) * 1.001 {
            best = Some((a, s));
        }
        a += 0.5;
    }
    let (mut centre, _) = best?;
    // within each span the angle is the centre of the plateau of near-maximal scores (the step
    // sizes saturate near the film's contrast, so the maximum alone is a tie)
    for (span, step) in [(0.5f32, 0.1f32), (0.15, 0.02)] {
        let mut scored = Vec::new();
        let mut a = centre - span;
        while a <= centre + span + 1e-4 {
            scored.push((a, eval(a).2));
            a += step;
        }
        let top = scored.iter().map(|x| x.1).fold(0.0f32, f32::max);
        let near: Vec<f32> = scored.iter().filter(|x| x.1 >= top - 0.01).map(|x| x.0).collect();
        centre = near.iter().sum::<f32>() / near.len().max(1) as f32;
    }
    let (rise, fall, _) = eval(centre);
    let (lo, hi) = ordered_edges(rise, fall);
    Some(StripEdges { angle: centre, lo, hi })
}

/// The strip's two edges from the strongest rise and fall: film must lie between a rise above and
/// a fall below. In the wrong order only the stronger of the two is kept.
fn ordered_edges(rise: Option<Step>, fall: Option<Step>) -> (Option<Step>, Option<Step>) {
    match (rise, fall) {
        (Some(r), Some(f)) if f.pos < r.pos => {
            if r.size >= f.size {
                (Some(r), None)
            } else {
                (None, Some(f))
            }
        }
        other => other,
    }
}

// ---- sprocket holes ----------------------------------------------------------------------------

/// A row band of periodic bright blobs.
#[derive(Clone, Copy, Debug)]
struct HoleBand {
    centre: f32,
    pitch: f32,
}

/// Normalized autocorrelation peak of a row (mean-removed, slow trend removed), as `(lag, value)`.
fn periodicity(row: &[f32]) -> Option<(f32, f32, f32)> {
    let n = row.len();
    if n < 60 {
        return None;
    }
    let mean = row.iter().sum::<f32>() / n as f32;
    if mean <= 0.0 || mean.is_nan() {
        return None;
    }
    // remove the slow trend with a box mean
    let half = (n / 6).max(8);
    let mut pre = vec![0.0f32; n + 1];
    for (i, v) in row.iter().enumerate() {
        pre[i + 1] = pre[i] + v;
    }
    let hp: Vec<f32> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
            row[i] - (pre[b] - pre[a]) / (b - a) as f32
        })
        .collect();
    let energy: f32 = hp.iter().map(|v| v * v).sum();
    let depth = (energy / n as f32).sqrt() / mean;
    if depth < 0.12 {
        return None;
    }
    let max_lag = n / 3;
    let ac: Vec<f32> = (0..=max_lag)
        .map(|l| {
            if l < 5 {
                return 0.0;
            }
            let (mut s, mut a, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for i in 0..n - l {
                s += hp[i] * hp[i + l];
                a += hp[i] * hp[i];
                b += hp[i + l] * hp[i + l];
            }
            s / (a * b).sqrt().max(1e-9)
        })
        .collect();
    let top = ac.iter().copied().fold(0.0f32, f32::max);
    if top < 0.5 {
        return None;
    }
    let l = (6..max_lag).find(|&l| ac[l] >= 0.6 * top && ac[l] >= ac[l - 1] && ac[l] >= ac[l + 1])?;
    // parabolic refinement of the peak
    let (a, b, c) = (ac[l - 1], ac[l], ac[l + 1]);
    let d = a - 2.0 * b + c;
    let off = if d.abs() > 1e-9 { (0.5 * (a - c) / d).clamp(-0.5, 0.5) } else { 0.0 };
    Some((l as f32 + off, b, depth))
}

/// The luma along row `v` of the raster over its covered part.
fn row_luma(r: &Raster, v: usize) -> Vec<f32> {
    let row: Vec<f32> = (0..r.w).map(|u| r.l(u, v)).filter(|x| x.is_finite()).collect();
    // a row the scan covers only in part (a corner of the turned scan) has no strip to read
    if row.len() * 10 < r.w * 7 {
        return Vec::new();
    }
    // without the holder beyond the film's end
    let mut sorted = row.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let top = sorted.get(sorted.len().saturating_sub(1) * 9 / 10).copied().unwrap_or(0.0);
    let on = |x: &f32| *x > 0.08 * top;
    let (Some(a), Some(b)) = (row.iter().position(on), row.iter().rposition(on)) else { return Vec::new() };
    row.get(a..=b).map(<[f32]>::to_vec).unwrap_or_default()
}

/// Rows of bright periodic blobs in the straightened raster, grouped into bands.
fn hole_bands(r: &Raster) -> Vec<HoleBand> {
    // per row: pitch and whether the row is periodic
    let rows: Vec<Option<(f32, f32, f32)>> = (0..r.h).map(|v| periodicity(&row_luma(r, v))).collect();
    let mut bands = Vec::new();
    let mut v = 0;
    while v < r.h {
        let Some(Some((p0, _, _))) = rows.get(v) else {
            v += 1;
            continue;
        };
        let mut end = v;
        let mut miss = 0;
        let mut pitches = vec![*p0];
        let mut u = v + 1;
        while u < r.h && miss <= 1 {
            match rows.get(u) {
                Some(Some((p, _, _))) if (p / p0 - 1.0).abs() < 0.06 => {
                    end = u;
                    miss = 0;
                    pitches.push(*p);
                }
                _ => miss += 1,
            }
            u += 1;
        }
        if end >= v + 2 {
            pitches.sort_by(|a, b| a.total_cmp(b));
            let pitch = pitches.get(pitches.len() / 2).copied().unwrap_or(*p0);
            let band = HoleBand { centre: (v + end) as f32 / 2.0 + 0.5, pitch };
            if is_bright_band(r, v, end) {
                bands.push(band);
            }
        }
        v = end.max(v) + 1;
    }
    bands
}

/// Whether a periodic band is bright blobs on a darker row (holes) and not dark dashes on a
/// brighter one (edge printing): its upper values exceed those of the rows beside it, its lower
/// values do not fall below them.
fn is_bright_band(r: &Raster, v0: usize, v1: usize) -> bool {
    let band: Vec<f32> = (v0..=v1).flat_map(|v| row_luma(r, v)).collect();
    if band.is_empty() {
        return false;
    }
    let q = |s: &[f32], f: f32| {
        let mut t = s.to_vec();
        t.sort_by(|a, b| a.total_cmp(b));
        t.get(((t.len() - 1) as f32 * f) as usize).copied().unwrap_or(0.0)
    };
    let side = |a: usize, b: usize| -> f32 {
        let s: Vec<f32> = (a..b.min(r.h)).flat_map(|v| row_luma(r, v)).collect();
        if s.is_empty() { 0.0 } else { q(&s, 0.5) }
    };
    let n = (v1 - v0 + 1).max(2);
    let (above, below) = (side(v0.saturating_sub(n), v0), side(v1 + 1, v1 + 1 + n));
    let reference = above.max(below);
    reference > 0.0 && q(&band, 0.9) > 1.25 * reference && q(&band, 0.1) > 0.7 * reference
}

/// How sharp the row profile of the straightened raster is: the sum of squared differences of the
/// mean luma of neighboring rows (rows the scan covers only in part left out).
fn row_sharpness(r: &Raster) -> f32 {
    let m: Vec<f32> = (0..r.h)
        .map(|v| {
            let row: Vec<f32> = (0..r.w).map(|u| r.l(u, v)).filter(|x| x.is_finite()).collect();
            if row.len() * 10 < r.w * 8 { f32::NAN } else { row.iter().sum::<f32>() / row.len() as f32 }
        })
        .collect();
    let top = m.iter().copied().filter(|x| x.is_finite()).fold(0.0f32, f32::max).max(1e-9);
    m.windows(2).filter(|w| w[0].is_finite() && w[1].is_finite()).map(|w| ((w[1] - w[0]) / top).powi(2)).sum()
}

/// The turn that makes the rows of a strip with no edge in view (holes, band edges) sharpest:
/// the row profile's sharpness over `[-MAX_ANGLE, MAX_ANGLE]`, coarse on a decimated plane, then
/// fine on the scan's cells.
fn angle_from_rows(p: &Plane) -> Option<f32> {
    let f = 2;
    let (w, h) = (p.w / f, p.h / f);
    if w < 40 || h < 20 {
        return None;
    }
    let mut rgb = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut a = [0.0f32; 3];
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let c = p.rgb.get((y * f + dy) * p.w + x * f + dx).copied().unwrap_or([0.0; 3]);
                for k in 0..3 {
                    a[k] += c[k] / 4.0;
                }
            }
            rgb.push(a);
        }
    }
    let luma = rgb.iter().map(|c| (c[0] + c[1] + c[2]) / 3.0).collect();
    let q = Plane { w, h, rgb, luma };
    let coarse = |a: f32| row_sharpness(&straighten(&q, a));
    let mut best = (0.0f32, coarse(0.0));
    let mut a = -MAX_ANGLE;
    while a <= MAX_ANGLE + 1e-3 {
        let s = coarse(a);
        if s > best.1 {
            best = (a, s);
        }
        a += 0.5;
    }
    let fine = |a: f32| row_sharpness(&straighten(p, a));
    let (mut centre, mut top) = (best.0, fine(best.0));
    for (span, step) in [(0.5f32, 0.1f32), (0.1, 0.02)] {
        let mut a = (centre - span).max(-MAX_ANGLE);
        let mut found = (centre, top);
        while a <= (centre + span).min(MAX_ANGLE) + 1e-4 {
            let s = fine(a);
            if s > found.1 {
                found = (a, s);
            }
            a += step;
        }
        (centre, top) = found;
    }
    Some(centre)
}

// ---- scale and centre line ---------------------------------------------------------------------

/// Where the strip is, in cells.
struct Layout {
    /// Cells per mm.
    s: f32,
    /// Candidate centre rows of the strip (one, or two when a single hole row leaves the side open).
    centres: Vec<f32>,
    is_120: bool,
    /// How well the scale and centre are established, 0..1.
    trust: f32,
    /// 120 film assumed from two strip edges and no holes, with no format asked for.
    guess: bool,
    /// 35 mm film taken from the format asked for, with two strip edges and no holes to show it: the
    /// film's width alone fits 120 as well.
    stated: bool,
}

fn holes_fit(b: &HoleBand, lo: Option<Step>, hi: Option<Step>, w_cells: Option<f32>) -> bool {
    if let Some(w) = w_cells {
        let s = w / WIDTH_35;
        if (b.pitch / (HOLE_PITCH * s) - 1.0).abs() > 0.12 {
            return false;
        }
    }
    lo.is_none_or(|e| !near_any(b, e, true) || hole_at_edge(b, e, true)) && hi.is_none_or(|e| !near_any(b, e, false) || hole_at_edge(b, e, false))
}

/// Whether the band is at the expected distance from a 35 mm film edge.
fn hole_at_edge(b: &HoleBand, edge: Step, up: bool) -> bool {
    let s = b.pitch / HOLE_PITCH;
    let want = if up { edge.pos + HOLE_ROW * s } else { edge.pos - HOLE_ROW * s };
    (b.centre - want).abs() <= 1.2 * s
}

/// Whether the band is on the film side of the edge and within 8 mm of it.
fn near_any(b: &HoleBand, e: Step, up: bool) -> bool {
    let s = b.pitch / HOLE_PITCH;
    let d = if up { b.centre - e.pos } else { e.pos - b.centre };
    d > -1.0 && d < 8.0 * s
}

/// Reads scale and centre line from the strip edges and hole bands.
fn decide(lo: Option<Step>, hi: Option<Step>, bands: &[HoleBand], hint: Option<Format>) -> Result<Layout, Outcome> {
    let width = lo.zip(hi).map(|(a, b)| b.pos - a.pos).filter(|w| *w > 20.0);
    let fit: Vec<HoleBand> = bands.iter().copied().filter(|b| holes_fit(b, lo, hi, width)).collect();
    // (with the film's width known, a periodic band that is not a row of holes is the picture's own)
    if !bands.is_empty() && fit.is_empty() && width.is_none() {
        return Err(Outcome::NotFilm);
    }
    let pair = || {
        fit.iter().enumerate().find_map(|(i, a)| {
            fit.iter()
                .skip(i + 1)
                .find(|b| {
                    let (pa, pb) = (a.pitch, b.pitch);
                    let d = (a.centre - b.centre).abs();
                    (pa / pb - 1.0).abs() < 0.08 && (d / ((pa + pb) / 2.0) / ((WIDTH_35 - 2.0 * HOLE_ROW) / HOLE_PITCH) - 1.0).abs() < 0.07
                })
                .map(|b| (*a, *b))
        })
    };
    if hint.is_some_and(Format::is_120) && !fit.is_empty() {
        // A periodic band by itself can be part of the picture, especially in the crosswise read.
        let at_edge = fit.iter().any(|b| lo.is_some_and(|e| hole_at_edge(b, e, true)) || hi.is_some_and(|e| hole_at_edge(b, e, false)));
        return Err(if at_edge || pair().is_some() { Outcome::HolesContradictFormat } else { Outcome::Declined(NoFrame::FormatMismatch) });
    }
    if let Some(w) = width {
        let is_120 = fit.is_empty() && !hint.is_some_and(|f| !f.is_120());
        let s = w / if is_120 { WIDTH_120 } else { WIDTH_35 };
        return Ok(Layout {
            s,
            centres: vec![((lo.map_or(0.0, |e| e.pos)) + hi.map_or(0.0, |e| e.pos)) / 2.0],
            is_120,
            trust: if is_120 { 0.85 } else { 1.0 },
            guess: is_120 && hint.is_none(),
            stated: !is_120 && fit.is_empty(),
        });
    }
    // one edge or none: the scale comes from the holes
    if let Some((a, b)) = pair() {
        let s = (a.pitch + b.pitch) / 2.0 / HOLE_PITCH;
        return Ok(Layout { s, centres: vec![(a.centre + b.centre) / 2.0], is_120: false, trust: 0.9, guess: false, stated: false });
    }
    let [one] = fit[..] else { return Err(Outcome::NotFilm) };
    let s = one.pitch / HOLE_PITCH;
    let half = WIDTH_35 / 2.0 * s;
    if let Some(e) = lo {
        return Ok(Layout { s, centres: vec![e.pos + half], is_120: false, trust: 0.85, guess: false, stated: false });
    }
    if let Some(e) = hi {
        return Ok(Layout { s, centres: vec![e.pos - half], is_120: false, trust: 0.85, guess: false, stated: false });
    }
    let off = (WIDTH_35 / 2.0 - HOLE_ROW) * s;
    Ok(Layout { s, centres: vec![one.centre + off, one.centre - off], is_120: false, trust: 0.65, guess: false, stated: false })
}

// ---- the frame's long edges --------------------------------------------------------------------

/// One long edge placed by the density step: row and the share of columns with a clear step.
#[derive(Clone, Copy, Debug)]
struct LongEdge {
    pos: f32,
    share: f32,
}

/// The `q`-quantile (0..1) of `v`, which it sorts.
fn quantile_of(v: &mut [f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(((v.len() - 1) as f32 * q) as usize).copied().unwrap_or(0.0)
}

/// Mean luma of rows `[v0, v1]` (4 samples) in column `u`; NaN when off the scan.
fn mean_rows(r: &Raster, u: usize, v0: f32, v1: f32) -> f32 {
    let mut acc = 0.0;
    for k in 0..4 {
        acc += r.lv(u, v0 + (v1 - v0) * (k as f32 + 0.5) / 4.0);
    }
    acc / 4.0
}

/// The steps of luma across an edge at row `v` over columns `us`: the relative drop from the
/// rebate side into the picture side. `top`: the picture is below the edge.
fn edge_steps(r: &Raster, us: &[usize], v: f32, s: f32, top: bool) -> Vec<f32> {
    let (win, gap) = ((1.0 * s).clamp(2.0, 8.0), 0.25 * s);
    let sgn = if top { 1.0 } else { -1.0 };
    us.iter()
        .filter_map(|&u| {
            let out = mean_rows(r, u, v - sgn * (gap + win), v - sgn * gap);
            let inn = mean_rows(r, u, v + sgn * gap, v + sgn * (gap + win));
            (out.is_finite() && inn.is_finite() && out > 1e-6).then_some((out - inn) / out)
        })
        .collect()
}

/// Moves the predicted edge row `v0` within 1.5 mm to the strongest median step over `us`.
fn refine_edge(r: &Raster, us: &[usize], v0: f32, s: f32, top: bool) -> LongEdge {
    // (luma is read at row centres: boundary coordinate v is row coordinate v - 0.5)
    let v0 = v0 - 0.5;
    let mut e = refine_row(r, us, v0, s, top);
    e.pos += 0.5;
    e
}

fn refine_row(r: &Raster, us: &[usize], v0: f32, s: f32, top: bool) -> LongEdge {
    let reach = 1.5 * s;
    let n = (reach / 0.5).ceil() as i32;
    let mut curve = Vec::new();
    for k in -n..=n {
        let v = v0 + k as f32 * 0.5;
        let mut st = edge_steps(r, us, v, s, top);
        let share = st.iter().filter(|&&x| x > 0.06).count() as f32 / st.len().max(1) as f32;
        // (the 35th percentile, not the median: sprocket holes cover most of the columns just
        // beyond the band and would pass for the edge)
        curve.push((v, quantile_of(&mut st, 0.35), share));
    }
    let best = curve.iter().enumerate().fold(None::<(usize, f32)>, |a, (i, c)| if a.is_none_or(|b| c.1 > b.1) { Some((i, c.1)) } else { a });
    let Some((i, m)) = best else { return LongEdge { pos: v0, share: 0.0 } };
    if m < 0.15 {
        return LongEdge { pos: v0, share: 0.0 };
    }
    let g = |j: usize| curve.get(j).map_or(m, |c| c.1);
    let (a, c) = (g(i.wrapping_sub(1)), g(i + 1));
    let d = a - 2.0 * m + c;
    let off = if i > 0 && d.abs() > 1e-9 { (0.5 * (a - c) / d).clamp(-0.5, 0.5) } else { 0.0 };
    let share = curve.get(i).map_or(0.0, |c| c.2);
    LongEdge { pos: curve.get(i).map_or(v0, |c| c.0) + off * 0.5, share }
}

// ---- the frame's short edges -------------------------------------------------------------------

/// Exposure of the band along the strip and the step evidence at each column.
struct Profile {
    rise: Vec<f32>,
    fall: Vec<f32>,
    /// The same steps before the clamp to 0..1: their peaks give the edges' positions.
    raw: (Vec<f32>, Vec<f32>),
    /// Columns on the scan, and columns that are film.
    valid: (usize, usize),
    film: (usize, usize),
    /// Columns of clear rises and falls (local maxima of the evidence above 0.5).
    peaks: (Vec<f32>, Vec<f32>),
    /// Exposure of the band at each column (NaN off the scan).
    x: Vec<f32>,
}

/// The local film base along the strip: the rebate beside the image band, per channel, smoothed.
fn column_base(r: &Raster, vt: f32, vb: f32, s: f32, fallback: [f32; 3]) -> Vec<[f32; 3]> {
    let side = |u: usize, a: f32, b: f32| -> Option<[f32; 3]> {
        let mut acc = [0.0f32; 3];
        let mut n = 0.0;
        for k in 0..4 {
            let v = a + (b - a) * (k as f32 + 0.5) / 4.0;
            if v >= 0.0 && v <= r.h as f32 - 1.0 {
                let c = r.c(u, v.floor() as usize);
                if c.iter().all(|x| x.is_finite()) {
                    for j in 0..3 {
                        acc[j] += c[j];
                    }
                    n += 1.0;
                }
            }
        }
        (n > 0.0).then(|| acc.map(|x| x / n))
    };
    let raw: Vec<Option<[f32; 3]>> = (0..r.w)
        .map(|u| {
            let up = side(u, vt - 1.0 * s, vt - 0.3 * s);
            let dn = side(u, vb + 0.3 * s, vb + 1.0 * s);
            match (up, dn) {
                (Some(a), Some(b)) => Some(if a.iter().sum::<f32>() >= b.iter().sum::<f32>() { a } else { b }),
                (a, b) => a.or(b),
            }
        })
        .collect();
    // (a low quantile over a window longer than a hole period: hole light reaching into the zone
    // covers about 60 % of the columns, frame numbers and dust less than that)
    let half = (3.0 * s).ceil() as usize;
    (0..r.w)
        .map(|u| {
            let win: Vec<[f32; 3]> = (u.saturating_sub(half)..(u + half + 1).min(r.w)).filter_map(|i| raw.get(i).copied().flatten()).collect();
            if win.is_empty() {
                return fallback;
            }
            [0, 1, 2].map(|k| quantile_of(&mut win.iter().map(|c| c[k]).collect::<Vec<_>>(), 0.25))
        })
        .collect()
}

/// Exposure along the strip (the 90th percentile over the band's rows of the distance from the
/// local base) and the step evidence at every column.
fn profile(r: &Raster, vt: f32, vb: f32, s: f32, fallback: [f32; 3]) -> Option<Profile> {
    let base = column_base(r, vt, vb, s, fallback);
    let rows: Vec<f32> = {
        let (a, b) = (vt + 0.8 * s, vb - 0.8 * s);
        let n = ((b - a) / 0.5).floor().max(0.0) as usize;
        (0..=n).map(|k| a + k as f32 * 0.5).collect()
    };
    let mid = (vt + vb) / 2.0;
    let mut x = vec![f32::NAN; r.w];
    let mut film = vec![false; r.w];
    for u in 0..r.w {
        let b = base.get(u).copied().unwrap_or(fallback);
        let bl = (b[0] + b[1] + b[2]) / 3.0;
        let mut e: Vec<f32> = Vec::with_capacity(rows.len());
        let mut dark = 0usize;
        for &v in &rows {
            let c = r.c(u, v.floor().clamp(0.0, r.h as f32 - 1.0) as usize);
            if !c.iter().all(|q| q.is_finite()) {
                continue;
            }
            let l = (c[0] + c[1] + c[2]) / 3.0;
            if l < 0.05 * bl {
                dark += 1;
                e.push(0.0);
            } else {
                e.push((0..3).map(|k| 1.0 - c[k] / b[k].max(1e-6)).fold(0.0f32, f32::max).clamp(0.0, 1.0));
            }
        }
        if e.len() * 2 < rows.len() || !r.l(u, mid.round() as usize).is_finite() {
            continue;
        }
        film[u] = dark * 2 < e.len();
        if let Some(q) = x.get_mut(u) {
            *q = {
                e.sort_by(|a, b| a.total_cmp(b));
                e.get((e.len() - 1) * 9 / 10).copied().unwrap_or(0.0)
            };
        }
    }
    let first = |f: &dyn Fn(usize) -> bool| (0..r.w).find(|&u| f(u));
    let last = |f: &dyn Fn(usize) -> bool| (0..r.w).rev().find(|&u| f(u));
    let on = |u: usize| x.get(u).is_some_and(|q| q.is_finite());
    let valid = (first(&on)?, last(&on)? + 1);
    let isfilm = |u: usize| on(u) && film.get(u).copied().unwrap_or(false);
    let film_r = (first(&isfilm)?, last(&isfilm)? + 1);
    let (w0, w1) = ((0.3 * s).max(1.0), (1.5 * s).max(2.0));
    let mean = |a: f32, b: f32| -> Option<f32> {
        let (i0, i1) = (a.round().max(0.0) as usize, (b.round() as usize).min(r.w));
        let v: Vec<f32> = (i0..i1).filter_map(|i| x.get(i).copied()).filter(|q| q.is_finite()).collect();
        (v.len() >= 2 && (i1.saturating_sub(i0)) > 0 && v.len() * 2 >= i1 - i0).then(|| v.iter().sum::<f32>() / v.len() as f32)
    };
    let (mut rise, mut fall) = (vec![0.0f32; r.w], vec![0.0f32; r.w]);
    let (mut rraw, mut fraw) = (vec![0.0f32; r.w], vec![0.0f32; r.w]);
    // (without a gap between the two windows the step's peak is at the edge itself)
    let wp = (0.8 * s).max(2.0);
    for u in 0..r.w {
        let (uf, a) = (u as f32, mean(u as f32 + w0, u as f32 + w1));
        let b = mean(uf - w1, uf - w0);
        if let (Some(a), Some(b)) = (a, b) {
            if let Some(q) = rise.get_mut(u) {
                *q = ((a - b) / 0.25).clamp(0.0, 1.0);
            }
            if let Some(q) = fall.get_mut(u) {
                *q = ((b - a) / 0.25).clamp(0.0, 1.0);
            }
        }
        if let (Some(a), Some(b), Some(p), Some(q)) = (mean(uf, uf + wp), mean(uf - wp, uf), rraw.get_mut(u), fraw.get_mut(u)) {
            *p = a - b;
            *q = b - a;
        }
    }
    let peaks = (local_peaks(&rise, s), local_peaks(&fall, s));
    Some(Profile { rise, fall, raw: (rraw, fraw), valid, film: film_r, peaks, x })
}

/// Columns where `v` has a local maximum above 0.5 within `s` columns on both sides.
fn local_peaks(v: &[f32], s: f32) -> Vec<f32> {
    let r = s.round().max(1.0) as usize;
    (0..v.len())
        .filter(|&i| {
            let x = v.get(i).copied().unwrap_or(0.0);
            x >= 0.5
                && (i.saturating_sub(r)..i).all(|j| v.get(j).copied().unwrap_or(0.0) < x)
                && (i + 1..(i + r + 1).min(v.len())).all(|j| v.get(j).copied().unwrap_or(0.0) <= x)
        })
        .map(|i| i as f32)
        .collect()
}

/// Evidence near position `p` (within `tol`): the largest value and its column.
fn near_max(v: &[f32], p: f32, tol: f32) -> (f32, f32) {
    let (a, b) = ((p - tol).round().max(0.0) as usize, (p + tol).round().max(0.0) as usize);
    (a..=b.min(v.len().saturating_sub(1))).fold((0.0, p), |m, i| {
        let q = v.get(i).copied().unwrap_or(0.0);
        if q > m.0 { (q, i as f32) } else { m }
    })
}

/// A format on a lattice along the strip.
#[derive(Clone, Copy, Debug)]
struct Lattice {
    format: Format,
    gap: f32,
    phase: f32,
    /// Mean evidence over the lattice's edges.
    score: f32,
    /// Share of the lattice's edges with evidence above 0.4.
    strong: f32,
}

fn lattice_edges(pr: &Profile, f: Format, gap: f32, phase: f32, s: f32, (lo, hi): (f32, f32)) -> Vec<(bool, f32)> {
    let (len, pitch) = (f.length() * s, (f.length() + gap) * s);
    let mut out = Vec::new();
    let mut a = phase - ((phase - lo) / pitch).ceil() * pitch;
    while a <= hi {
        let _ = pr;
        if a >= lo {
            out.push((true, a));
        }
        if a + len >= lo && a + len <= hi {
            out.push((false, a + len));
        }
        a += pitch;
    }
    out
}

fn score_lattice(pr: &Profile, f: Format, gap: f32, phase: f32, s: f32) -> Option<Lattice> {
    // edges are evaluated where the windows fit on the scan and the film is (or just ended)
    let lo = (pr.valid.0 as f32 + 1.6 * s).max(pr.film.0 as f32 - 0.5 * s);
    let hi = (pr.valid.1 as f32 - 1.6 * s).min(pr.film.1 as f32 + 0.5 * s);
    if hi - lo < f.length() * s * 0.5 {
        return None;
    }
    let edges = lattice_edges(pr, f, gap, phase, s, (lo, hi));
    if edges.len() < 2 {
        return None;
    }
    // a lattice with no complete frame on the scan has no result to give
    let (clo, chi) = ((pr.valid.0 as f32).max(pr.film.0 as f32 - 0.8 * s), (pr.valid.1 as f32).min(pr.film.1 as f32 + 0.8 * s));
    let pitch0 = (f.length() + gap) * s;
    let first = phase + ((clo - phase) / pitch0).ceil() * pitch0;
    if first + f.length() * s > chi {
        return None;
    }
    let evs: Vec<f32> = edges.iter().map(|&(start, p)| near_max(if start { &pr.rise } else { &pr.fall }, p, 0.5 * s).0).collect();
    let precision = evs.iter().sum::<f32>() / evs.len() as f32;
    // the lattice must also explain the clear steps in the profile; a step inside a frame, where the
    // picture has steps of its own, counts for less
    let (len, pitch) = (f.length() * s, (f.length() + gap) * s);
    let interior = |q: f32| {
        let k = ((q - phase) / pitch).floor();
        let a = phase + k * pitch;
        q > a + 1.0 * s && q < a + len - 1.0 * s
    };
    let weights = |peaks: &[f32], start: bool| -> (f32, f32) {
        peaks.iter().fold((0.0, 0.0), |(hit, miss), &q| {
            if edges.iter().any(|&(st, p)| st == start && (p - q).abs() <= 0.7 * s) {
                (hit + 1.0, miss)
            } else {
                (hit, miss + if interior(q) { 0.3 } else { 1.0 })
            }
        })
    };
    let ((h0, m0), (h1, m1)) = (weights(&pr.peaks.0, true), weights(&pr.peaks.1, false));
    let recall = if h0 + h1 + m0 + m1 == 0.0 { 1.0 } else { (h0 + h1) / (h0 + h1 + m0 + m1) };
    // the gaps between the lattice's frames must be unexposed across the whole band
    let (mut gaps, mut clear) = (0usize, 0usize);
    let mut a = phase - ((phase - lo) / pitch).ceil() * pitch;
    while a + pitch <= hi {
        let (g0, g1) = (a + len + 0.3 * s, a + pitch - 0.3 * s);
        if a + len >= lo && g1 > g0 {
            let xs: Vec<f32> = (g0.round() as usize..g1.round() as usize).filter_map(|u| pr.x.get(u).copied()).filter(|q| q.is_finite()).collect();
            if !xs.is_empty() {
                gaps += 1;
                if xs.iter().sum::<f32>() / xs.len() as f32 <= 0.1 {
                    clear += 1;
                }
            }
        }
        a += pitch;
    }
    let gap_share = if gaps == 0 { 0.7 } else { clear as f32 / gaps as f32 };
    // (a lattice with few edges in view is easy to match by chance)
    let n = edges.len() as f32;
    let score = (precision * (0.4 + 0.6 * recall) * (0.3 + 0.7 * gap_share) * n / (n + 2.0) * 1.25).min(1.0);
    let strong = evs.iter().filter(|&&e| e > 0.4).count() as f32 / evs.len() as f32;
    Some(Lattice { format: f, gap, phase, score, strong })
}

/// The format, gap and phase with the most step evidence, and the best rival.
fn best_lattice(pr: &Profile, formats: &[Format], s: f32) -> Option<(Lattice, f32)> {
    let mut all: Vec<Lattice> = Vec::new();
    for &f in formats {
        for &g in f.gaps() {
            let pitch = (f.length() + g) * s;
            let mut ph = 0.0;
            while ph < pitch {
                if let Some(l) = score_lattice(pr, f, g, ph, s) {
                    all.push(l);
                }
                ph += 0.5;
            }
        }
    }
    // (full frames are by far the most common 35 mm format: a rarer one needs clearer evidence)
    let key = |l: &Lattice| l.score + 0.1 * l.strong + if l.format == Format::Mm35 { 0.05 } else { 0.0 };
    let best = all.iter().copied().max_by(|a, b| key(a).total_cmp(&key(b)))?;
    let pitch = (best.format.length() + best.gap) * s;
    let rival = all
        .iter()
        .filter(|l| {
            let d = (l.phase - best.phase).abs();
            let d = d.min(pitch - d.min(pitch));
            l.format != best.format || (l.gap - best.gap).abs() > 0.1 || d > 1.5 * s
        })
        .map(|l| l.score)
        .fold(0.0f32, f32::max);
    Some((best, ((best.score - rival) / best.score.max(1e-6)).clamp(0.0, 1.0)))
}

// ---- one pass ----------------------------------------------------------------------------------

struct Pass {
    rect: [f32; 4],
    format: Format,
    confidence: f32,
}

fn film_columns(r: &Raster, vt: f32, vb: f32) -> Vec<usize> {
    let (a, m, b) = (vt + 1.0, (vt + vb) / 2.0, vb - 1.0);
    (0..r.w).step_by(2).filter(|&u| [a, m, b].iter().all(|&v| r.lv(u, v).is_finite())).collect()
}

/// Whether the frame between columns `a` and `e` holds a picture, away from its edges: at least 5 % of the cells
/// are darker than the local film base or textured, as for the picture method. A blank frame placed from its
/// neighbors' evidence has none.
fn has_picture(r: &Raster, (a, e): (f32, f32), (vt, vb): (f32, f32), s: f32, fallback: [f32; 3]) -> bool {
    // the picture method's second look: some channel under 94 % of the base, or a 3 x 3 texture over 1.2 % of it
    const RATIO: f32 = 0.94;
    const FLAT: f32 = 0.012;
    let base = column_base(r, vt, vb, s, fallback);
    let m = 1.5 * s;
    let (u0, u1) = ((a + m).ceil().max(1.0) as usize, ((e - m).floor().max(0.0) as usize).min(r.w.saturating_sub(2)));
    let (v0, v1) = ((vt + m).ceil().max(1.0) as usize, ((vb - m).floor().max(0.0) as usize).min(r.h.saturating_sub(2)));
    let (mut total, mut exposed) = (0usize, 0usize);
    for v in v0..=v1 {
        for u in u0..=u1 {
            let (c, b) = (r.c(u, v), base.get(u).copied().unwrap_or(fallback));
            if !c.iter().all(|x| x.is_finite()) {
                continue;
            }
            let bl = (b[0] + b[1] + b[2]) / 3.0;
            let (mut sum, mut sum2) = (0.0f32, 0.0f32);
            for (du, dv) in (0..9).map(|k| (k % 3, k / 3)) {
                let l = r.l(u + du - 1, v + dv - 1);
                sum += l;
                sum2 += l * l;
            }
            let texture = ((sum2 / 9.0 - (sum / 9.0).powi(2)).max(0.0)).sqrt();
            total += 1;
            if (0..3).any(|k| c[k] < RATIO * b[k]) || texture >= FLAT * bl {
                exposed += 1;
            }
        }
    }
    total > 0 && exposed * 20 >= total
}

/// Whether long edges `t` and `b` span about the band `2 * half` high.
fn band_fits(t: LongEdge, b: LongEdge, half: f32) -> bool {
    ((b.pos - t.pos) / (2.0 * half) - 1.0).abs() < 0.06
}

/// Whether the long edges of a 120 frame are found on a strip read at the 35 mm scale `s` (centre row
/// `c`) and bear it out better than the 35 mm edges `e35`, which fit their band when `fit35`.
fn rival_120_fits(r: &Raster, c: f32, s: f32, e35: (LongEdge, LongEdge), fit35: bool) -> bool {
    let s120 = s * WIDTH_35 / WIDTH_120;
    let half = BAND_120 / 2.0 * s120;
    let (vt, vb) = (c - half, c + half);
    if vt < 1.0 || vb > r.h as f32 - 2.0 {
        return false;
    }
    let us = film_columns(r, vt, vb);
    if us.len() < 20 {
        return false;
    }
    let (top, bot) = (refine_edge(r, &us, vt, s120, true), refine_edge(r, &us, vb, s120, false));
    // (an edge is found when its step reached the threshold, which gives it a share)
    let found = |e: LongEdge| e.share > 0.0;
    if !(band_fits(top, bot, half) && found(top) && found(bot)) {
        return false;
    }
    // (uncapped: an edge is only found when 65 % of the columns step, so capping each share at 0.5 as the
    // confidence does would make every pair of found edges tie)
    let ev = |(t, b): (LongEdge, LongEdge)| t.share + b.share;
    !(fit35 && found(e35.0) && found(e35.1)) || ev((top, bot)) > ev(e35)
}

fn analyze(r: &Raster, lay: &Layout, c: f32, hint: Option<Format>, fallback: [f32; 3]) -> Result<Pass, Outcome> {
    let s = lay.s;
    let half = (if lay.is_120 { BAND_120 } else { BAND_35 }) / 2.0 * s;
    let (vt0, vb0) = (c - half, c + half);
    if vt0 < 1.0 || vb0 > r.h as f32 - 2.0 || s < 1.0 {
        return Err(Outcome::Declined(NoFrame::Uncertain));
    }
    let us = film_columns(r, vt0, vb0);
    if us.len() < 20 {
        return Err(Outcome::Declined(NoFrame::Uncertain));
    }
    let top = refine_edge(r, &us, vt0, s, true);
    let bot = refine_edge(r, &us, vb0, s, false);
    // the band is about the right height: otherwise the edges found are not the frame's
    // a 35 mm scale that only the format asked for gives (two strip edges, no holes) fits 120 film just as
    // well: the format is declined when the frame's long edges are found where 120 puts them, with better
    // evidence than at the 35 mm band (a weak 35 mm edge alone is no evidence against the format)
    if lay.stated && rival_120_fits(r, c, s, (top, bot), band_fits(top, bot, half)) {
        return Err(Outcome::Declined(NoFrame::FormatMismatch));
    }
    let (vt, vb) = if band_fits(top, bot, half) { (top.pos, bot.pos) } else { (vt0, vb0) };
    let pr = profile(r, vt, vb, s, fallback).ok_or(Outcome::Declined(NoFrame::Uncertain))?;
    let formats: Vec<Format> = match hint {
        Some(f) if f.is_120() != lay.is_120 => return Err(Outcome::Declined(NoFrame::FormatMismatch)),
        _ => Format::of(lay.is_120).to_vec(),
    };
    let (lat, sep) = best_lattice(&pr, &formats, s).ok_or(Outcome::Declined(NoFrame::Uncertain))?;
    // a stated format competes with the others of its family as with no hint, and is declined when another one fits the strip best
    if hint.is_some_and(|f| f != lat.format) {
        return Err(Outcome::Declined(NoFrame::FormatMismatch));
    }
    let (len, pitch) = (lat.format.length() * s, (lat.format.length() + lat.gap) * s);
    // complete frames on the lattice, the one nearest the scan's centre
    let (lo, hi) = (pr.valid.0 as f32, pr.valid.1 as f32);
    let (flo, fhi) = (pr.film.0 as f32 - 0.8 * s, pr.film.1 as f32 + 0.8 * s);
    let first = ((lo - lat.phase) / pitch).ceil();
    let centre = r.w as f32 / 2.0;
    let mut pick: Option<f32> = None;
    let mut k = first;
    while lat.phase + k * pitch + len <= hi {
        let a = lat.phase + k * pitch;
        if a >= lo && a >= flo && a + len <= fhi && pick.is_none_or(|p| (a + len / 2.0 - centre).abs() < (p + len / 2.0 - centre).abs()) {
            pick = Some(a);
        }
        k += 1.0;
    }
    let a0 = pick.ok_or(Outcome::Declined(NoFrame::Uncertain))?;
    // the frame nearest the center is the result or nothing: with no picture in it the neighbors' evidence
    // places an empty frame, which is declined, not replaced by another frame
    if !has_picture(r, (a0, a0 + len), (vt, vb), s, fallback) {
        return Err(Outcome::Declined(NoFrame::Blank));
    }
    let place = |ev_of: &[f32], raw: &[f32], p: f32| {
        let (ev, _) = near_max(ev_of, p, 0.6 * s);
        if ev < 0.9 {
            return (p, ev);
        }
        // the position is the peak of the step between windows with no gap, refined by a parabola
        let (_, at) = near_max(raw, p, 0.6 * s);
        let g = |i: f32| raw.get(i as usize).copied().unwrap_or(0.0);
        let (a, b, c2) = (g(at - 1.0), g(at), g(at + 1.0));
        let d = a - 2.0 * b + c2;
        (at + if d.abs() > 1e-9 { (0.5 * (a - c2) / d).clamp(-0.5, 0.5) } else { 0.0 }, ev)
    };
    let (a, _) = place(&pr.rise, &pr.raw.0, a0);
    let (e, _) = place(&pr.fall, &pr.raw.1, a0 + len);
    let (a, e) = if ((e - a) / len - 1.0).abs() < 0.06 { (a, e) } else { (a0, a0 + len) };
    // confidence
    let long = (top.share.min(0.5) + bot.share.min(0.5)).clamp(0.0, 1.0);
    let ends = 0.7 * (lat.score / 0.5).min(1.0) + 0.3 * (0.5 + 0.5 * sep).min(1.0);
    let confidence = lay.trust * (0.15 * long + 0.85 * ends);
    let (w, h) = (r.w as f32, r.h as f32);
    Ok(Pass { rect: [a / w, vt / h, e / w, vb / h], format: lat.format, confidence })
}

// ---- the driver --------------------------------------------------------------------------------

fn read_plane(p: &Plane, base: [f32; 3], hint: Option<Format>) -> Outcome {
    let bl = (base[0] + base[1] + base[2]) / 3.0;
    let film: Vec<bool> = p.luma.iter().map(|&l| l > 0.05 * bl).collect();
    let edges = strip_edges(&film, p.w, p.h);
    let seeded = edges.as_ref().filter(|e| e.lo.is_some() || e.hi.is_some());
    let Some(angle) = seeded.map(|e| e.angle).or_else(|| angle_from_rows(p)) else { return Outcome::NotFilm };
    let r = straighten(p, angle);
    let (pf, valid) = film_profile(&film, p.w, p.h, angle);
    let (rise, fall) = strongest_steps(&pf, &valid);
    let (lo, hi) = ordered_edges(rise, fall);
    let bands = hole_bands(&r);
    let lay = match decide(lo, hi, &bands, hint) {
        Ok(l) => l,
        Err(o) => return o,
    };
    let mut best: Option<Pass> = None;
    let mut why = None;
    for &c in &lay.centres {
        match analyze(&r, &lay, c, hint, base) {
            Ok(pass) if best.as_ref().is_none_or(|b| pass.confidence > b.confidence) => best = Some(pass),
            Ok(_) => {}
            Err(Outcome::Declined(e)) => why = Some(e),
            Err(o) => return o,
        }
    }
    match best {
        Some(pass) => Outcome::Found(Found { angle, rect: pass.rect, format: pass.format, confidence: pass.confidence, guess: lay.guess }),
        // (a blank frame is a reading of the strip's own edges, even when it was read as 120 for lack of holes)
        None if lay.guess && why != Some(NoFrame::Blank) => Outcome::NotFilm,
        None => Outcome::Declined(why.unwrap_or(NoFrame::Uncertain)),
    }
}

/// Reads the frame from the geometry of a scan reduced to `cells`, with the film base `base`.
/// Fitting holes in either orientation rule out a requested 120 format.
pub(crate) fn locate(cells: &Cells, base: [f32; 3], hint: Option<Format>) -> Outcome {
    let mut best: Option<Found> = None;
    let mut declined: Option<NoFrame> = None;
    for transpose in [false, true] {
        let p = Plane::from(cells, transpose);
        match read_plane(&p, base, hint) {
            Outcome::Found(mut f) => {
                if transpose {
                    f.angle = -f.angle;
                    f.rect = [f.rect[1], f.rect[0], f.rect[3], f.rect[2]];
                }
                if best.is_none_or(|b| f.confidence > b.confidence) {
                    best = Some(f);
                }
            }
            Outcome::HolesContradictFormat => return Outcome::HolesContradictFormat,
            Outcome::Declined(e) => declined = Some(e),
            Outcome::NotFilm => {}
        }
    }
    match (best, declined) {
        (Some(f), _) if f.confidence >= MIN_CONFIDENCE => Outcome::Found(f),
        (Some(f), _) if f.guess => Outcome::NotFilm,
        (Some(_), _) => Outcome::Declined(NoFrame::Uncertain),
        (None, Some(e)) => Outcome::Declined(e),
        (None, None) => Outcome::NotFilm,
    }
}

#[cfg(test)]
mod tests {
    use super::{BAND_35, GRID, Outcome, Plane, Raster, band_fits, film_columns, read_plane, refine_edge, rival_120_fits};
    use crate::frame::{Format, Method, NoFrame, find_frame, reduce};

    const BASE: [f32; 3] = [0.8, 0.45, 0.2];
    const HOLE: [f32; 3] = [1.4, 1.2, 1.1];

    fn noise(x: usize, y: usize) -> f32 {
        let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        h ^= h >> 29;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 32;
        (h % 2001) as f32 / 1000.0 - 1.0
    }

    /// A camera scan of a film strip along the scan's long side, in the straightened frame turned by
    /// `angle`. Sizes in mm, `k` pixels per mm.
    #[derive(Clone)]
    struct Strip {
        w: usize,
        h: usize,
        angle: f32,
        k: f32,
        /// Film width, image band across, frame length and gap between frames (mm).
        film: f32,
        band: f32,
        len: f32,
        gap: f32,
        holes: bool,
        rounded_holes: bool,
        /// Centre line of the strip (row) and the start of the frame in pixels.
        centre: f32,
        start: f32,
        /// Share of the picture's own length (and across) over which it fades to the base, per edge:
        /// start, end, top, bottom.
        fade: [f32; 4],
        /// Darkening at the far corner of the scan (0..1).
        falloff: f32,
        /// Dashes and numbers in the rebate.
        print: bool,
        /// The film ends this many pixels after the frame's end.
        end_after: Option<f32>,
        /// The frame at `start` has no picture: unexposed film.
        blank: bool,
        /// Light that fogs the film (picture, rebate and holes alike) between these columns.
        leak: Option<(f32, f32)>,
        /// The picture's density against the base, 1 as exposed normally (lower: a thin negative).
        contrast: f32,
    }

    impl Strip {
        fn mm35(len: f32) -> Strip {
            Strip {
                w: 480,
                h: 320,
                angle: 0.0,
                k: 6.5,
                film: 35.0,
                band: 24.0,
                len,
                gap: 2.0,
                holes: true,
                rounded_holes: false,
                centre: 165.0,
                start: 130.0,
                fade: [0.0; 4],
                falloff: 0.0,
                print: false,
                end_after: None,
                blank: false,
                leak: None,
                contrast: 1.0,
            }
        }

        fn mm120(len: f32) -> Strip {
            Strip { film: 61.5, band: 56.0, gap: 4.0, holes: false, k: 3.8, ..Strip::mm35(len) }
        }

        /// The frame in the straightened canvas, normalized.
        fn truth(&self) -> [f32; 4] {
            let (hw, a) = (self.band * self.k / 2.0, self.start);
            [a / self.w as f32, (self.centre - hw) / self.h as f32, (a + self.len * self.k) / self.w as f32, (self.centre + hw) / self.h as f32]
        }

        fn picture(&self, fa: f32, fb: f32, x: usize, y: usize) -> [f32; 3] {
            let t = 0.5 + 0.25 * ((fa * 23.0).sin() + (fb * 31.0 + fa * 7.0).cos());
            let mut m = 1.0f32;
            for (d, f) in [(fa, self.fade[0]), (1.0 - fa, self.fade[1]), (fb, self.fade[2]), (1.0 - fb, self.fade[3])] {
                if f > 0.0 {
                    m = m.min((d / f).clamp(0.0, 1.0));
                }
            }
            [0, 1, 2].map(|c| {
                let p = BASE[c] * (0.3 + 0.45 * t * (1.0 - 0.1 * c as f32)) + 0.004 * noise(x, y);
                BASE[c] - (BASE[c] - p) * m * m * self.contrast
            })
        }

        fn render(&self) -> Vec<[f32; 3]> {
            let (sin, cos) = self.angle.to_radians().sin_cos();
            let (cx, cy) = (self.w as f32 / 2.0, self.h as f32 / 2.0);
            let (k, pitch) = (self.k, (self.len + self.gap) * self.k);
            let mut out = Vec::with_capacity(self.w * self.h);
            for y in 0..self.h {
                for x in 0..self.w {
                    let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                    let (u, v) = (cx + dx * cos - dy * sin, cy + dx * sin + dy * cos);
                    let t = v - self.centre;
                    let mut px = [0.004; 3];
                    let ended = self.end_after.is_some_and(|e| u > self.start + self.len * k + e);
                    if t.abs() <= self.film * k / 2.0 && !ended {
                        px = BASE;
                        let from_edge = self.film * k / 2.0 - t.abs();
                        if self.holes && from_edge > 2.0 * k && from_edge < 4.0 * k {
                            let along = (u - 3.0).rem_euclid(4.75 * k);
                            let in_hole = if self.rounded_holes {
                                ((along / k - 2.375) / 1.4).powi(2) + (from_edge / k - 3.0).powi(2) < 1.0
                            } else {
                                along > 0.975 * k && along < 3.775 * k
                            };
                            if in_hole {
                                px = HOLE;
                            }
                        }
                        if self.print
                            && ((from_edge > 0.5 * k && from_edge < 1.7 * k && (u.rem_euclid(12.0 * k)) < 6.0 * k)
                                || (t.abs() > self.band * k / 2.0 + 0.15 * k
                                    && t.abs() < self.band * k / 2.0 + 1.3 * k
                                    && (u - self.start).rem_euclid(pitch) > 5.0 * k
                                    && (u - self.start).rem_euclid(pitch) < 12.0 * k))
                        {
                            px = px.map(|c| c * 0.5);
                        }
                        let rel = (u - self.start).rem_euclid(pitch);
                        let idx = ((u - self.start) / pitch).floor();
                        if rel < self.len * k && t.abs() < self.band * k / 2.0 {
                            let (fa, fb) = (rel / (self.len * k), (t + self.band * k / 2.0) / (self.band * k));
                            // neighbours are never faded
                            let mut s = self.clone();
                            if idx != 0.0 {
                                s.fade = [0.0; 4];
                            }
                            px = if self.blank && idx == 0.0 { BASE } else { s.picture(fa, fb, x, y) };
                        }
                    }
                    if self.leak.is_some_and(|(a, b)| t.abs() <= self.film * k / 2.0 && (a..b).contains(&u)) {
                        px = px.map(|c| c * 1.5 + 0.25);
                    }
                    let g = 1.0 - self.falloff * ((x as f32 / self.w as f32).powi(2) + (y as f32 / self.h as f32).powi(2)) / 2.0;
                    out.push(px.map(|c| (c * g + 0.004 * noise(y, x)).max(0.0)));
                }
            }
            out
        }
    }

    /// The largest distance, as a share of the scan, between the detected frame and the true one.
    fn miss(found: &crate::frame::FilmFrame, truth: [f32; 4]) -> f32 {
        (0..4).map(|i| (found.rect[i] - truth[i]).abs()).fold(0.0, f32::max)
    }

    fn find(s: &Strip, method: Method, hint: Option<Format>) -> Result<crate::frame::FilmFrame, NoFrame> {
        find_frame(&s.render(), s.w, s.h, None, 0.0, hint, method)
    }

    /// Whether the holder detector finds `s` within 2 % of the scan, as the format `format`.
    fn finds(s: &Strip, format: Format, label: &str) {
        let f = find(s, Method::Holder, None).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert!(miss(&f, s.truth()) < 0.02, "{label}: {f:?} against {:?}", s.truth());
        assert!((f.angle - s.angle).abs() < 0.4, "{label}: angle {} for {}", f.angle, s.angle);
        assert_eq!(f.format, Some(format), "{label}");
        assert_eq!(f.method, Method::Holder);
    }

    #[test]
    fn a_standard_35mm_scan_is_found_at_several_angles() {
        for angle in [0.0, 4.0, -4.5] {
            finds(&Strip { angle, ..Strip::mm35(36.0) }, Format::Mm35, &format!("standard at {angle}"));
        }
    }

    #[test]
    fn a_tilted_35mm_scan_with_both_film_edges_cut_is_straightened() {
        // Rounded holes show a pitch even when their inner ends give no straight line to fit.
        let s = Strip { angle: 3.0, k: 10.5, start: 50.0, centre: 160.0, rounded_holes: true, ..Strip::mm35(36.0) };
        let scan = s.render();
        let vertical: Vec<_> = (0..s.w * s.h).map(|i| scan[(i % s.h) * s.w + i / s.h]).collect();
        for method in [Method::Holder, Method::Auto] {
            for (pixels, w, h, angle) in [(&scan, s.w, s.h, s.angle), (&vertical, s.h, s.w, -s.angle)] {
                let found = find_frame(pixels, w, h, None, 0.0, None, method).expect("a frame");
                assert!((found.angle - angle).abs() < 0.4, "{method:?}: {found:?}");
                assert_eq!(found.format, Some(Format::Mm35));
            }
        }
    }

    #[test]
    fn a_scan_with_the_strip_running_down_the_scan_is_found() {
        let s = Strip { angle: 3.0, ..Strip::mm35(36.0) };
        // the generator draws along the rows: transpose the scan to run the strip along the columns
        let px = s.render();
        let (w, h) = (s.h, s.w);
        let turned: Vec<[f32; 3]> = (0..w * h).map(|i| px[(i % w) * s.w + (i / w)]).collect();
        let f = find_frame(&turned, w, h, None, 0.0, None, Method::Holder).expect("found");
        let t = s.truth();
        assert!(miss(&f, [t[1], t[0], t[3], t[2]]) < 0.02, "{f:?}");
    }

    #[test]
    fn a_tight_holder_with_a_cut_film_edge_is_found() {
        // the film is wider than the scan on one side: one film edge and part of the holes
        let s = Strip { k: 8.6, centre: 140.0, start: 120.0, ..Strip::mm35(36.0) };
        finds(&s, Format::Mm35, "tight, one edge");
        let s = Strip { k: 8.8, centre: 160.0, start: 110.0, angle: 2.0, ..Strip::mm35(36.0) };
        finds(&s, Format::Mm35, "tight, both edges cut");
    }

    #[test]
    fn a_frame_with_dark_edges_keeps_its_place() {
        finds(&Strip { fade: [0.3, 0.2, 0.0, 0.0], angle: 2.0, k: 5.0, start: 150.0, ..Strip::mm35(36.0) }, Format::Mm35, "faded ends");
        finds(&Strip { fade: [0.0, 0.0, 0.3, 0.25], ..Strip::mm35(36.0) }, Format::Mm35, "faded long edges");
        finds(&Strip { fade: [0.2, 0.2, 0.3, 0.3], angle: -3.0, k: 5.0, start: 150.0, ..Strip::mm35(36.0) }, Format::Mm35, "faded all around");
    }

    #[test]
    fn uneven_light_and_edge_printing_do_not_move_the_frame() {
        finds(&Strip { falloff: 0.4, angle: 3.0, ..Strip::mm35(36.0) }, Format::Mm35, "falloff");
        finds(&Strip { print: true, angle: -2.0, ..Strip::mm35(36.0) }, Format::Mm35, "edge print");
    }

    #[test]
    fn a_frame_at_the_end_of_the_strip_is_found() {
        finds(&Strip { end_after: Some(10.0), start: 200.0, k: 5.5, ..Strip::mm35(36.0) }, Format::Mm35, "strip end");
    }

    #[test]
    fn bare_film_past_the_last_frame_is_left_out() {
        let s = Strip { start: 40.0, gap: 36.0, ..Strip::mm35(36.0) };
        finds(&s, Format::Mm35, "bare end of a 35 mm roll");
        let s = Strip { start: 40.0, gap: 65.0, ..Strip::mm120(56.0) };
        finds(&s, Format::F66, "bare end of a 120 roll");
    }

    #[test]
    fn a_blank_frame_between_exposed_ones_is_declined_not_placed_from_its_neighbors() {
        // the frame nearest the center of the scan has no picture; the frames on both sides do
        let exposed = Strip { k: 4.0, start: 168.0, angle: 1.0, ..Strip::mm35(36.0) };
        finds(&exposed, Format::Mm35, "all exposed");
        let blank = Strip { blank: true, ..exposed };
        for method in [Method::Holder, Method::Auto] {
            assert_eq!(find(&blank, method, None), Err(NoFrame::Blank), "{method:?}");
        }
    }

    #[test]
    fn a_light_leak_over_the_film_does_not_move_the_frame() {
        // fog across the frame's start and the gap before it, over the picture, the rebate and the holes
        let s = Strip { angle: 1.5, leak: Some((90.0, 190.0)), ..Strip::mm35(36.0) };
        finds(&s, Format::Mm35, "light leak");
    }

    #[test]
    fn a_panoramic_frame_is_told_from_a_full_frame() {
        finds(&Strip { angle: -1.5, k: 5.0, start: 78.0, ..Strip::mm35(65.0) }, Format::Pano, "panoramic");
    }

    #[test]
    fn a_blank_frame_on_a_120_strip_is_declined_as_blank_and_not_left_to_the_picture_method() {
        // no holes: the strip is read as 120 from its width alone
        for (len, format) in [(41.5f32, Format::F645), (56.0, Format::F66), (69.0, Format::F67)] {
            let (w, k) = (900usize, 3.8f32);
            let exposed = Strip { w, angle: 1.0, start: w as f32 / 2.0 - len * k / 2.0, ..Strip::mm120(len) };
            finds(&exposed, format, &format!("120 {len} all exposed"));
            let blank = Strip { blank: true, ..exposed };
            for method in [Method::Holder, Method::Auto] {
                assert_eq!(find(&blank, method, None), Err(NoFrame::Blank), "{len} {method:?}");
            }
        }
    }

    #[test]
    fn a_blank_120_frame_between_narrow_slivers_is_declined() {
        // With the blank frame off centre, one neighbour shows farther into the window.
        for (w, start) in [(270, 28.6), (306, 23.6)] {
            let blank = Strip { w, start, blank: true, ..Strip::mm120(56.0) };
            for method in [Method::Holder, Method::Auto] {
                assert_eq!(find(&blank, method, None), Err(NoFrame::Blank), "{w} {method:?}");
            }
        }
    }

    #[test]
    fn a_half_frame_is_told_from_a_full_frame() {
        finds(&Strip { angle: 1.5, ..Strip::mm35(18.0) }, Format::Half, "half frame");
    }

    #[test]
    fn every_120_size_is_found_and_named() {
        for (len, format) in [(41.5f32, Format::F645), (56.0, Format::F66), (69.0, Format::F67), (76.0, Format::F68), (84.0, Format::F69)] {
            let s = Strip { angle: 2.5, start: (240.0 - len * 3.8 / 2.0).max(40.0), ..Strip::mm120(len) };
            finds(&s, format, &format!("120 {len}"));
        }
    }

    #[test]
    fn a_scan_filled_by_film_has_no_structure_for_the_holder() {
        // the picture runs over the whole scan: no strip edge, no holes
        let (w, h) = (480, 320);
        let px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                let t = 0.5 + 0.25 * ((x * 23.0).sin() + (y * 31.0).cos());
                BASE.map(|b| b * (0.3 + 0.45 * t))
            })
            .collect();
        assert_eq!(find_frame(&px, w, h, None, 0.0, None, Method::Holder), Err(NoFrame::NoStructure));
    }

    /// A square scan with a 38-pixel hole pitch and the film edges or holder visible.
    const PITCH_SCAN_SIDE: usize = 320;

    fn pitch_scan(window: std::ops::Range<usize>, hole_width: usize, picture: impl Fn(usize, usize) -> Option<[f32; 3]>) -> Vec<[f32; 3]> {
        (0..PITCH_SCAN_SIDE * PITCH_SCAN_SIDE)
            .map(|i| {
                let (x, y) = (i % PITCH_SCAN_SIDE, i / PITCH_SCAN_SIDE);
                if !window.contains(&y) {
                    [0.004; 3]
                } else if ((36..52).contains(&y) || (268..284).contains(&y)) && (x + 19) % 38 < hole_width {
                    HOLE
                } else {
                    picture(x, y).unwrap_or(BASE)
                }
            })
            .collect()
    }

    #[test]
    fn sprocket_pitch_keeps_a_faint_colored_edge_in_the_crop() {
        let scan = pitch_scan(20..300, 22, |x, y| {
            ((16..304).contains(&x) && (64..256).contains(&y)).then(|| if x < 64 { [0.56, 0.45, 0.2] } else { BASE.map(|b| b * 0.5) })
        });
        let n = PITCH_SCAN_SIDE;
        let expected = [16.0, 64.0, 304.0, 256.0].map(|x| x / n as f32);
        for method in [Method::Holder, Method::Auto] {
            let found = find_frame(&scan, n, n, None, 0.0, None, method).expect("full frame");
            assert!(miss(&found, expected) < 0.02, "{method:?}: {found:?}");
            assert_eq!(found.format, Some(Format::Mm35));
        }
    }

    #[test]
    fn sprocket_pitch_from_narrow_holes_rules_out_a_120_format() {
        let scan = pitch_scan(20..300, 8, |x, y| ((16..304).contains(&x) && (64..256).contains(&y)).then(|| BASE.map(|b| b * 0.5)));
        let n = PITCH_SCAN_SIDE;
        let vertical: Vec<_> = (0..n * n).map(|i| scan[(i % n) * n + i / n]).collect();
        for pixels in [&scan, &vertical] {
            for method in [Method::Holder, Method::Auto] {
                assert_eq!(find_frame(pixels, n, n, None, 0.0, Some(Format::F69), method), Err(NoFrame::FormatMismatch), "{method:?}");
            }
        }
    }

    #[test]
    fn sprocket_pitch_can_leave_the_format_unknown_without_losing_the_crop() {
        let scan = pitch_scan(36..284, 22, |x, y| ((40..280).contains(&x) && (80..240).contains(&y)).then(|| BASE.map(|b| b * 0.5)));
        let n = PITCH_SCAN_SIDE;
        let expected = [40.0, 80.0, 280.0, 240.0].map(|x| x / n as f32);
        // The border's pitch contradicts an explicit 35 mm label for these edges too.
        assert!(crate::border::locate(&scan, n, n, None, Some(Format::Mm35)).is_none());
        for method in [Method::Holder, Method::Auto] {
            let found = find_frame(&scan, n, n, None, 0.0, None, method).expect("a crop at the measured edges");
            assert!(miss(&found, expected) < 0.02, "{method:?}: {found:?}");
            assert_eq!(found.format, None);
        }
    }

    #[test]
    fn a_wrong_format_is_declined_and_a_right_one_is_found() {
        let s = Strip { angle: 2.0, ..Strip::mm35(36.0) };
        let px = s.render();
        let f = |hint| find_frame(&px, s.w, s.h, None, 0.0, hint, Method::Holder);
        assert!(f(Some(Format::Mm35)).is_ok());
        // sprocket holes on the film: not a 120 format; a half frame lattice does not fit the frames
        assert_eq!(f(Some(Format::F66)), Err(NoFrame::FormatMismatch));
        assert!(f(Some(Format::Half)).is_err());
    }

    #[test]
    fn a_stated_35mm_format_on_a_strip_with_no_holes_is_declined_only_when_120_fits() {
        let find_as = |s: &Strip, f| find(s, Method::Holder, Some(f));
        // 120 strips: two film edges and no holes, so the width alone cannot tell the film apart; their frames'
        // long edges sit where 120 puts them
        for len in [41.5f32, 56.0, 69.0, 84.0] {
            let s = Strip { angle: 1.5, start: (240.0 - len * 3.8 / 2.0).max(40.0), ..Strip::mm120(len) };
            for f in [Format::Mm35, Format::Half, Format::Pano] {
                let got = find_as(&s, f);
                match f {
                    // (the scan read across, as a strip along its short side, can find a weak half frame, and that
                    // outranks the decline as uncertain; read along the strip, it is the format that is declined,
                    // with the scan as it is and turned a quarter)
                    Format::Half => {
                        assert!(got.is_err(), "120 {len} stated as {f:?}: {got:?}");
                        let px = s.render();
                        let turned: Vec<[f32; 3]> = (0..s.w * s.h).map(|i| px[(i % s.h) * s.w + i / s.h]).collect();
                        for (px, w, h, transpose) in [(&px, s.w, s.h, false), (&turned, s.h, s.w, true)] {
                            let along = read_plane(&Plane::from(&reduce(px, w, h, GRID), transpose), BASE, Some(f));
                            assert!(
                                matches!(along, Outcome::Declined(NoFrame::FormatMismatch)),
                                "120 {len} stated as {f:?}, turned {transpose}: read along the strip, {}",
                                match along {
                                    Outcome::Found(found) => format!("found {found:?}"),
                                    Outcome::NotFilm => "not film".into(),
                                    Outcome::Declined(e) => format!("declined: {e:?}"),
                                    Outcome::HolesContradictFormat => "holes contradict the format".into(),
                                }
                            );
                        }
                    }
                    _ => assert_eq!(got.as_ref().err(), Some(&NoFrame::FormatMismatch), "120 {len} stated as {f:?}: {got:?}"),
                }
            }
        }
        // 35 mm strips whose holes are out of view (masked by the holder), stated correctly, are cropped even when
        // the frame's long edges are weak: thin, soft or a slightly small gate
        let hidden = |len: f32| Strip { holes: false, angle: 2.0, centre: 160.0, ..Strip::mm35(len) };
        let cases = [
            (hidden(36.0), Format::Mm35, "plain"),
            (Strip { contrast: 0.35, ..hidden(36.0) }, Format::Mm35, "thin"),
            (Strip { contrast: 0.18, ..hidden(36.0) }, Format::Mm35, "very thin"),
            (Strip { fade: [0.0, 0.0, 0.1, 0.1], ..hidden(36.0) }, Format::Mm35, "soft long edges"),
            (Strip { fade: [0.0, 0.0, 0.0, 0.2], ..hidden(36.0) }, Format::Mm35, "soft bottom edge"),
            (Strip { band: 23.0, ..hidden(36.0) }, Format::Mm35, "small gate"),
            (Strip { contrast: 0.3, angle: -1.0, ..hidden(18.0) }, Format::Half, "thin half frame"),
            (Strip { contrast: 0.3, angle: 1.5, k: 5.0, start: 78.0, ..hidden(65.0) }, Format::Pano, "thin panoramic"),
        ];
        for (s, f, label) in cases {
            let found = find_as(&s, f).unwrap_or_else(|e| panic!("hidden holes, {label}: {e:?}"));
            assert!(miss(&found, s.truth()) < 0.02, "hidden holes, {label}: {found:?} against {:?}", s.truth());
            assert_eq!(found.format, Some(f), "{label}");
        }
    }

    #[test]
    fn the_120_edges_outrank_found_35mm_edges_only_when_they_are_stronger() {
        // a strip 35 mm wide read at 4 px/mm: a dark 120 band with a clear step in every column, and inside it
        // the 35 mm band darker still in `cols` of the columns
        let (w, h, s, c) = (400usize, 300usize, 4.0f32, 150.0f32);
        let raster = |cols: usize| {
            let luma: Vec<f32> = (0..w * h)
                .map(|i| {
                    let (u, v) = (i % w, i / w);
                    if (102..198).contains(&v) && u % 10 < cols {
                        0.3
                    } else if (86..214).contains(&v) {
                        0.4
                    } else {
                        0.8
                    }
                })
                .collect();
            Raster { w, h, rgb: luma.iter().map(|&l| [l; 3]).collect(), luma }
        };
        let half = BAND_35 / 2.0 * s;
        let edges35 = |r: &Raster| {
            let us = film_columns(r, c - half, c + half);
            (refine_edge(r, &us, c - half, s, true), refine_edge(r, &us, c + half, s, false))
        };
        // the 35 mm edges are found and fit their band, but step in fewer columns than the 120 ones
        let weak = raster(7);
        let e = edges35(&weak);
        assert!(e.0.share > 0.0 && e.1.share > 0.0 && band_fits(e.0, e.1, half), "{e:?}");
        assert!(rival_120_fits(&weak, c, s, e, true), "weaker 35 mm edges {e:?}");
        // as strong as the 120 ones: no evidence against the format asked for
        let strong = raster(10);
        let e = edges35(&strong);
        assert!(!rival_120_fits(&strong, c, s, e, band_fits(e.0, e.1, half)), "equal 35 mm edges {e:?}");
    }

    #[test]
    fn a_stated_format_that_does_not_fit_the_strip_is_declined() {
        let find_as = |s: &Strip, f| find(s, Method::Holder, Some(f));
        let mm120 = |len: f32| Strip { angle: 2.5, start: (240.0 - len * 3.8 / 2.0).max(40.0), ..Strip::mm120(len) };
        // (strip, the format it is, formats it must be declined as)
        let strips = [
            (Strip { angle: 1.5, ..Strip::mm35(18.0) }, Format::Half, vec![Format::Mm35]),
            (Strip { angle: -1.5, k: 5.0, start: 78.0, ..Strip::mm35(65.0) }, Format::Pano, vec![Format::Mm35]),
            (mm120(84.0), Format::F69, vec![Format::F645, Format::F66, Format::F67]),
            (mm120(41.5), Format::F645, vec![Format::F69, Format::F67]),
            (mm120(56.0), Format::F66, vec![Format::F69]),
        ];
        for (strip, own, wrong) in &strips {
            for f in wrong {
                assert!(find_as(strip, *f).is_err(), "{own:?} stated as {f:?}");
            }
            // stated as itself it is cropped inside the true frame
            let found = find_as(strip, *own).unwrap_or_else(|e| panic!("{own:?} stated as itself: {e:?}"));
            assert!(miss(&found, strip.truth()) < 0.02, "{own:?}: {found:?}");
        }
        // a full frame stated as such
        let full = Strip { angle: 2.0, ..Strip::mm35(36.0) };
        let f = find_as(&full, Format::Mm35).expect("found");
        assert!(miss(&f, full.truth()) < 0.02, "{f:?}");
    }

    #[test]
    fn the_holder_declines_a_scan_it_cannot_place_and_the_picture_method_ignores_the_holder() {
        // a frame on a plain background with no holder edge or holes
        let (w, h) = (480, 320);
        let px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if (100..380).contains(&x) && (60..260).contains(&y) {
                    let t = 0.5 + 0.25 * ((x as f32 * 0.1).sin() + (y as f32 * 0.07).cos());
                    BASE.map(|b| b * (0.3 + 0.45 * t))
                } else {
                    BASE
                }
            })
            .collect();
        let hold = find_frame(&px, w, h, Some(BASE), 0.0, None, Method::Holder);
        assert_eq!(hold, Err(NoFrame::NoStructure));
        let pic = find_frame(&px, w, h, Some(BASE), 0.0, None, Method::Picture).expect("picture");
        assert_eq!(pic.method, Method::Picture);
        assert_eq!(find_frame(&px, w, h, Some(BASE), 0.0, None, Method::Auto).map(|f| f.method), Ok(Method::Picture));
    }

    /// Film base and holder only: nothing is exposed, so there is no picture to crop to.
    #[test]
    fn blank_film_is_not_cropped() {
        let (w, h) = (320, 240);
        let px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if (32..288).contains(&x) && (24..216).contains(&y) { [0.5; 3] } else { [0.001; 3] }
            })
            .collect();
        for method in [Method::Auto, Method::Holder, Method::Picture] {
            assert!(find_frame(&px, w, h, Some([0.5; 3]), 0.0, None, method).is_err(), "{method:?}");
        }
    }
}
