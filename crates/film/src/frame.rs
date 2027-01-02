//! Finds the exposed frame of a film scan: the picture inside the film holder, the unexposed film
//! border (the film base) and the sprocket holes, as a rectangle turned by a small angle.
//!
//! There are two detectors ([`Method`]). The holder detector reads the border around the picture
//! as a camera scan shows it (holder, rebate, sprocket holes: the `border` module) and, when that
//! finds nothing to go on, needs a turn from the holes, or measures a length that disagrees with
//! the hole pitch, the film's geometry from a whole strip (the `strip` module). Both decline when
//! unsure. The picture detector, described next, reads the picture against the film base.
//! [`find_frame`] runs either, or the holder detector first. Only the holder detector reports a
//! format (none when the scan does not show it) and a confidence.
//!
//! The picture detector reduces the scan to a grid of about 320 cells on its long side. Each cell is a holder (much
//! darker than the film base and flat), film base or light (close to the base colour or brighter,
//! and flat) or picture (anything else: darker than the base in some channel, or textured). The
//! picture cells are cleaned of thin rims, the largest connected group is kept, the angle that
//! makes its row and column profiles sharpest is searched within [`MAX_ANGLE`], and the rectangle
//! is the longest run of rows and of columns in which most cells are picture.
//!
//! Three more steps handle scans that the first pass reads wrongly:
//! - Thin or fogged film stays close to the base. When the first pass finds no frame, the cells
//!   are classified again with a picture threshold closer to the base and a lower texture threshold.
//! - The base estimated from the reduced scan mixes in hole light and picture. When it was not
//!   given, it is read again from the scan's own pixels in the rebate beyond the frame's long edges
//!   (the bright, flat band between the picture and the holder or holes), and the cells are
//!   classified again with it.
//! - A frame needs a border (the scan's edge at least 1.5 % away) on three sides: a flat area of
//!   the picture can pass for film base, and a picture running to the scan's edge has no frame to
//!   find. With a holder around the film but no base to tell the picture from, the frame is the
//!   film area inside the holder, provided it holds an exposed picture (blank film is not cropped).
//!
//! The result uses the convention of a crop: the straightened frame is the scan turned `angle`
//! degrees about its center (`x' = x cos a - y sin a`, `y' = x sin a + y cos a`, y down), and `rect`
//! is normalized in that frame.

use crate::{border, strip};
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

/// A film format: the size of the frame on the film. 35 mm film has sprocket holes, 120 does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 36 x 24 mm on 35 mm film.
    Mm35,
    /// 18 x 24 mm on 35 mm film.
    Half,
    /// 65 x 24 mm on 35 mm film.
    Pano,
    F645,
    F66,
    F67,
    F68,
    F69,
}

impl Format {
    /// The names the command and the panel use.
    pub const ALL: [(Format, &'static str); 8] = [
        (Format::Mm35, "35mm"),
        (Format::Half, "half"),
        (Format::Pano, "pano"),
        (Format::F645, "6x4.5"),
        (Format::F66, "6x6"),
        (Format::F67, "6x7"),
        (Format::F68, "6x8"),
        (Format::F69, "6x9"),
    ];

    pub fn name(self) -> &'static str {
        Format::ALL.iter().find(|(f, _)| *f == self).map_or("", |(_, n)| n)
    }

    pub fn from_name(name: &str) -> Option<Format> {
        Format::ALL.iter().find(|(_, n)| *n == name).map(|(f, _)| *f)
    }
}

/// Which detector looks for the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The holder detector, then the picture detector when the scan shows no film structure.
    Auto,
    /// The film's border and geometry: holder, rebate, strip edges, sprocket holes, format sizes.
    /// Never falls back.
    Holder,
    /// The picture's content: the exposed area against the film base.
    Picture,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Auto => "auto",
            Method::Holder => "holder",
            Method::Picture => "picture",
        }
    }

    pub fn from_name(name: &str) -> Option<Method> {
        [Method::Auto, Method::Holder, Method::Picture].into_iter().find(|m| m.name() == name)
    }
}

/// The exposed frame: `angle` in degrees (the crop's straighten angle) and `rect` as
/// `[x0, y0, x1, y1]` normalized in the straightened frame, inset by the requested margin.
/// `method` is the detector that found it (never [`Method::Auto`]); `format` and `confidence`
/// (0..1) come from the holder detector only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmFrame {
    pub angle: f32,
    pub rect: [f32; 4],
    pub method: Method,
    pub format: Option<Format>,
    pub confidence: Option<f32>,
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
    /// The picture detector's frame is under 30 % of the scan's area.
    Unclear,
    /// The margin is not a number.
    BadMargin,
    /// The frame found is too small once the margin is taken off and it is fitted to the scan.
    Inset,
    /// The picture has no border on at least two sides: there is no film border or holder to
    /// tell the frame from the scan, as when the picture runs to the film's edge.
    NoBorder,
    /// The holder detector found no strip edge and no sprocket holes that fit a format.
    NoStructure,
    /// The film's holes or width do not fit the format asked for.
    FormatMismatch,
    /// The film's geometry is there but the frame's edges do not agree with the format.
    Uncertain,
    /// The frame the holder detector chose has no picture in it.
    Blank,
}

impl fmt::Display for NoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NoFrame::TooSmall => "the scan is too small to find a frame in",
            NoFrame::NoImage => "no frame found: the scan has no exposed area apart from the film base and holder",
            NoFrame::FillsScan => "no frame found: the picture fills the whole scan",
            NoFrame::NoBorder => "no frame found: the picture reaches the edge of the scan on several sides, with no film border or holder around it",
            NoFrame::NoStructure => "no frame found from the film holder: no film edges or sprocket holes that fit a film format",
            NoFrame::FormatMismatch => "no frame found from the film holder: the film's holes, width or frames do not fit the format asked for",
            NoFrame::Uncertain => "no frame found from the film holder: the frame's edges could not be placed from the film's geometry (they do not agree with the format's size, or too little of the film is in view)",
            NoFrame::Blank => "no frame found from the film holder: the frame nearest the center has no picture in it",
            NoFrame::BadMargin => "the margin is not a number",
            NoFrame::Inset => "no frame found: the frame left after the margin is taken off is too small to crop to",
            NoFrame::Unclear => "no clear frame found: the edges are not distinct enough (the frame would be under 30 % of the scan)",
        })
    }
}

/// The scan reduced to cells: mean colour and luma.
pub(crate) struct Cells {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) rgb: Vec<[f32; 3]>,
    pub(crate) luma: Vec<f32>,
}

pub(crate) fn reduce(pixels: &[[f32; 3]], w: usize, h: usize, grid: f32) -> Cells {
    let f = (w.max(h) as f32 / grid).max(1.0);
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
pub(crate) fn texture(c: &Cells) -> Vec<f32> {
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
pub(crate) fn quantile(v: &[f32], q: f32) -> f32 {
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
pub(crate) fn estimate_base(c: &Cells, tex: &[f32]) -> [f32; 3] {
    let reference = quantile(&c.luma, 0.99);
    let flat: Vec<usize> = (0..c.luma.len())
        .filter(|&i| tex.get(i).is_some_and(|&t| t < 0.03 * reference) && c.luma.get(i).is_some_and(|&l| l > 0.1 * reference))
        .collect();
    let top = flat.iter().filter_map(|&i| c.luma.get(i)).fold(0.0f32, |a, &b| a.max(b));
    if flat.is_empty() || top <= 0.0 {
        return [0, 1, 2].map(|ch| quantile(&c.rgb.iter().map(|p| p[ch]).collect::<Vec<_>>(), 0.98));
    }
    // log-spaced bins from a tenth of the reference to the top, about 2.4 % wide: a smooth picture
    // that stays within a few percent of the base falls in the bins next to it, not in its bin
    const BINS: usize = 96;
    let floor = 0.1 * reference.min(top);
    let bin = |l: f32| (((l / floor).max(1.0).ln() / (top / floor).max(1.0 + 1e-6).ln()) * BINS as f32).clamp(0.0, BINS as f32 - 1.0) as usize;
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
pub(crate) fn largest_group(m: &[bool], w: usize, h: usize) -> Vec<bool> {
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

/// Thresholds of one classification pass, relative to the film base.
#[derive(Clone, Copy)]
struct Pass {
    /// A flat cell is picture when some channel is below this share of the base.
    ratio: f32,
    /// A cell is flat when its texture is below this share of the base's luma.
    flat: f32,
}

/// The first look: contrast typical of a negative.
const STRICT: Pass = Pass { ratio: 0.8, flat: 0.03 };

/// The second look, for thin or fogged film whose picture stays close to the base.
const LOOSE: Pass = Pass { ratio: 0.94, flat: 0.012 };

/// A side of the frame has a border when the frame is at least this share of the scan's side away
/// from the scan's edge. A frame with a border on fewer than [`MIN_SIDES`] sides is a flat area of
/// the picture taken for film base, or a picture running to the film's edge.
const BORDER: f32 = 0.015;

/// The least share of the scan that is holder for the film area inside it to be the frame.
const MIN_HOLDER: f32 = 0.02;

/// Sides of the frame that must have a border.
const MIN_SIDES: usize = 3;

/// The frame found by one pass: the turn and the rectangle normalized in the straightened frame,
/// before the margin.
struct Located {
    angle: f32,
    rect: [f32; 4],
}

/// Picture cells under `pass`: not holder, and either darker than the base or textured.
fn classify(cells: &Cells, tex: &[f32], base: [f32; 3], base_luma: f32, pass: Pass) -> Vec<bool> {
    // every threshold below is relative to the base, so the scan's scale does not matter
    let flat_below = pass.flat * base_luma;
    (0..cells.luma.len())
        .map(|i| {
            let (Some(c), Some(&l), Some(&t)) = (cells.rgb.get(i), cells.luma.get(i), tex.get(i)) else { return false };
            let flat = t < flat_below;
            let holder = l < 0.1 * base_luma && flat;
            let ratio = (0..3).map(|ch| if base[ch] > 0.0 { c[ch] / base[ch] } else { f32::INFINITY }).fold(f32::INFINITY, f32::min);
            !holder && (ratio < pass.ratio || !flat)
        })
        .collect()
}

/// The film area inside the holder, for a scan with no film base to tell the picture from: every
/// cell that is not holder, a flat area under a twentieth of the brightest light in the scan.
/// Returns the mask and the share of cells that are holder.
fn film_area(cells: &Cells, tex: &[f32]) -> (Vec<bool>, f32) {
    let reference = quantile(&cells.luma, 0.99);
    let holder: Vec<bool> = (0..cells.luma.len())
        .map(|i| cells.luma.get(i).is_some_and(|&l| l < 0.05 * reference) && tex.get(i).is_some_and(|&t| t < 0.01 * reference))
        .collect();
    let share = holder.iter().filter(|&&h| h).count() as f32 / holder.len().max(1) as f32;
    (holder.iter().map(|&h| !h).collect(), share)
}

/// Whether the cells of `mask` hold an exposed picture: at least 5 % of them are darker than the
/// base in some channel or textured. Blank film (base and holder only) has none. The two rings of cells
/// at the mask's boundary are left out: the texture of the step from the holder to the film (3 x 3 cells wide)
/// falls on the holder cells that still are in the mask and on the film cells beside them, not on the picture.
fn has_picture(cells: &Cells, tex: &[f32], mask: &[bool], base: [f32; 3], base_luma: f32) -> bool {
    let (mut total, mut exposed) = (0usize, 0usize);
    let inside = morph(&morph(mask, cells.w, cells.h, true), cells.w, cells.h, true);
    for i in (0..inside.len()).filter(|&i| inside.get(i).copied().unwrap_or(false)) {
        let (Some(c), Some(&t)) = (cells.rgb.get(i), tex.get(i)) else { continue };
        total += 1;
        let ratio = (0..3).map(|k| if base[k] > 0.0 { c[k] / base[k] } else { f32::INFINITY }).fold(f32::INFINITY, f32::min);
        if ratio < LOOSE.ratio || t >= LOOSE.flat * base_luma {
            exposed += 1;
        }
    }
    total > 0 && exposed * 20 >= total
}

/// Cleans the picture mask and fits the frame to it.
fn fit(cells: &Cells, picture: Vec<bool>) -> Result<Located, NoFrame> {
    let (gw, gh) = (cells.w, cells.h);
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

    // normalized in the straightened frame
    let (gwf, ghf) = (gw as f32, gh as f32);
    let rect = [(c0 as f32 - pw) / gwf, (r0 as f32 - ph) / ghf, (c1 as f32 - pw) / gwf, (r1 as f32 - ph) / ghf];
    if rect[2] - rect[0] >= FILLS && rect[3] - rect[1] >= FILLS {
        return Err(NoFrame::FillsScan);
    }
    if (rect[2] - rect[0]) * (rect[3] - rect[1]) < MIN_AREA {
        return Err(NoFrame::Unclear);
    }
    let sides = [rect[0], rect[1], 1.0 - rect[2], 1.0 - rect[3]].iter().filter(|&&m| m >= BORDER).count();
    if sides < MIN_SIDES {
        return Err(NoFrame::NoBorder);
    }
    Ok(Located { angle, rect })
}

/// The film base from the rebate along the film's long edges, read from the scan's own pixels: the
/// bright, flat band between the frame and the holder or the sprocket holes. The film runs along the
/// frame's longer side, so the rebate lies beyond its longer edges. Takes the pixels of two bands
/// just outside them (skipping a thin strip at the frame's edge, where the picture bleeds), drops the
/// holder (dark) and returns the mean of the fullest brightness group, which is the rebate (the hole
/// light is brighter but covers less of the band).
fn rebate_base(pixels: &[[f32; 3]], w: usize, h: usize, found: &Located) -> Option<[f32; 3]> {
    let [nx0, ny0, nx1, ny1] = found.rect;
    let (sin, cos) = found.angle.to_radians().sin_cos();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let wide = (nx1 - nx0) * w as f32 >= (ny1 - ny0) * h as f32;
    let short = w.min(h) as f32;
    // the bands, as pixel distances beyond the frame's long edges
    let (skip, depth) = (0.004 * short, 0.08 * short);
    let step = ((w * h) as f32 / 200_000.0).sqrt().ceil().max(1.0) as usize;
    let mut samples: Vec<([f32; 3], f32)> = Vec::new();
    for y in (0..h).step_by(step) {
        for x in (0..w).step_by(step) {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            // straightened position in pixels (the straightened frame is the scan turned by the angle)
            let (u, v) = (cx + dx * cos - dy * sin, cy + dx * sin + dy * cos);
            let (along, across, lo, hi, a0, a1) = if wide {
                (u, v, ny0 * h as f32, ny1 * h as f32, nx0 * w as f32, nx1 * w as f32)
            } else {
                (v, u, nx0 * w as f32, nx1 * w as f32, ny0 * h as f32, ny1 * h as f32)
            };
            let beyond = if across < lo {
                lo - across
            } else if across > hi {
                across - hi
            } else {
                continue;
            };
            if along < a0 || along > a1 || beyond < skip || beyond > depth {
                continue;
            }
            let Some(p) = pixels.get(y * w + x) else { continue };
            if p.iter().all(|c| c.is_finite() && *c >= 0.0) {
                samples.push((*p, (p[0] + p[1] + p[2]) / 3.0));
            }
        }
    }
    if samples.len() < 64 {
        return None;
    }
    let top = samples.iter().map(|s| s.1).fold(0.0f32, f32::max);
    if top <= 0.0 {
        return None;
    }
    // 64 bins on the log scale of the band's own range, the holder dropped below a tenth of the top
    const BINS: usize = 64;
    let floor = 0.1 * top;
    let bin = |l: f32| (((l / floor).ln() / (top / floor).ln()) * BINS as f32).clamp(0.0, BINS as f32 - 1.0) as usize;
    let mut count = [0usize; BINS];
    for s in samples.iter().filter(|s| s.1 > floor) {
        if let Some(n) = count.get_mut(bin(s.1)) {
            *n += 1;
        }
    }
    // the rebate fills more of the band than the hole light, which is brighter
    let fullest = count.iter().copied().max().unwrap_or(0);
    let chosen = (0..BINS).rev().find(|&b| count.get(b).is_some_and(|&n| n == fullest && n > 0))?;
    let mut acc = [0.0f32; 3];
    let mut n = 0.0f32;
    for s in samples.iter().filter(|s| s.1 > floor && bin(s.1).abs_diff(chosen) <= 1) {
        for (a, v) in acc.iter_mut().zip(&s.0) {
            *a += v;
        }
        n += 1.0;
    }
    (n > 0.0).then(|| acc.map(|a| a / n))
}

/// The picture detector: finds the exposed frame of a `w x h` scan (row-major linear or encoded samples, any positive
/// scale). `base` is the film base colour in the same values when known (a picked or measured one),
/// else it is estimated from the brightest large flat area. `margin` is the inset from the frame's
/// edges as a share of the scan's short side (0.01 = 1 %), clamped to `0..=0.1`.
fn by_picture(pixels: &[[f32; 3]], w: usize, h: usize, base: Option<[f32; 3]>, margin: f32) -> Result<FilmFrame, NoFrame> {
    let cells = reduce(pixels, w, h, GRID);
    let (gw, gh) = (cells.w, cells.h);
    let tex = texture(&cells);
    let given = base.filter(|b| b.iter().all(|v| v.is_finite() && *v > 0.0));
    let base = given.unwrap_or_else(|| estimate_base(&cells, &tex));
    let base_luma = (base[0] + base[1] + base[2]) / 3.0;
    if !(base_luma.is_finite() && base_luma > 0.0) {
        return Err(NoFrame::NoImage);
    }
    let locate = |base: [f32; 3], luma: f32, pass: Pass| fit(&cells, classify(&cells, &tex, base, luma, pass));
    let look = |base: [f32; 3], luma: f32| match locate(base, luma, STRICT) {
        // a picture that never leaves the base far behind: look again closer to the base
        Err(first @ (NoFrame::NoImage | NoFrame::Unclear | NoFrame::NoBorder)) => locate(base, luma, LOOSE).map(|f| (f, LOOSE)).map_err(|_| first),
        other => other.map(|f| (f, STRICT)),
    };
    let found = match look(base, base_luma) {
        Ok((mut found, pass)) => {
            if given.is_none()
                && let Some(refined) = rebate_base(pixels, w, h, &found)
            {
                let luma = (refined[0] + refined[1] + refined[2]) / 3.0;
                if luma > 0.0 && (luma - base_luma).abs() > 0.02 * base_luma {
                    // the rebate along the film's long edges, read from the pixels, is a better base
                    // than the one from the reduced scan: classify again with it, keeping the first
                    // frame if that fails
                    if let Ok(again) = locate(refined, luma, pass) {
                        found = again;
                    }
                }
            }
            found
        }
        // no film border to tell the picture from: the film area inside a holder, if there is one
        Err(first @ (NoFrame::NoImage | NoFrame::Unclear | NoFrame::NoBorder)) => {
            let (mask, holder) = film_area(&cells, &tex);
            // (a film area with nothing exposed in it is blank film, not a picture)
            if holder < MIN_HOLDER || !has_picture(&cells, &tex, &mask, base, base_luma) {
                return Err(first);
            }
            fit(&cells, mask).map_err(|_| first)?
        }
        Err(e) => return Err(e),
    };
    let rect = inset(found.angle, found.rect, margin, (gw, gh), MIN_AREA)?;
    Ok(FilmFrame { angle: found.angle, rect, method: Method::Picture, format: None, confidence: None })
}

/// The holder detector reads the border around the picture. It also consults the strip when the
/// border lacks holes or a turn, or when the holes' pitch does not fit the measured length.
fn by_holder(pixels: &[[f32; 3]], w: usize, h: usize, base: Option<[f32; 3]>, margin: f32, format: Option<Format>) -> Result<FilmFrame, NoFrame> {
    let given = base.filter(|b| b.iter().all(|v| v.is_finite() && *v > 0.0));
    let cells = reduce(pixels, w, h, strip::GRID);
    let border = border::locate(pixels, w, h, given, format).transpose()?;
    let by_border = |f: border::Found| {
        let rect = inset(f.angle, f.rect, margin, (cells.w, cells.h), 0.04)?;
        Ok(FilmFrame { angle: f.angle, rect, method: Method::Holder, format: f.format, confidence: Some(f.confidence) })
    };
    if let Some(f) = border.filter(|f| f.holes && f.has_turn && !f.pitch_mismatch) {
        return by_border(f);
    }
    let base = given.unwrap_or_else(|| estimate_base(&cells, &texture(&cells)));
    let strip = if base.iter().sum::<f32>() > 0.0 && base.iter().all(|v| v.is_finite()) {
        strip::locate(&cells, base, format)
    } else {
        strip::Outcome::Declined(NoFrame::NoImage)
    };
    match (strip, border) {
        // A strip read as 35 mm can supply missing geometry or place a frame whose border length
        // disagrees with the pitch. A width-based 120 reading can still supply a missing turn.
        (strip::Outcome::Found(f), b) if b.is_none_or(|b| b.holes && !b.pitch_mismatch) || !f.format.is_120() => {
            let rect = inset(f.angle, f.rect, margin, (cells.w, cells.h), 0.04)?;
            Ok(FilmFrame { angle: f.angle, rect, method: Method::Holder, format: Some(f.format), confidence: Some(f.confidence) })
        }
        (strip::Outcome::HolesContradictFormat, _) => Err(NoFrame::FormatMismatch),
        (strip::Outcome::Declined(NoFrame::Blank), Some(f)) if !f.holes => Err(NoFrame::Blank),
        (_, Some(f)) => by_border(f),
        (strip::Outcome::Declined(e), None) => Err(e),
        (_, None) => Err(NoFrame::NoStructure),
    }
}

/// Finds the exposed frame of a `w x h` scan (row-major linear or encoded samples, any positive
/// scale). `base` is the film base colour in the same values when known (a picked or measured one),
/// else it is estimated from the brightest large flat area. `margin` is the inset from the frame's
/// edges as a share of the scan's short side (0.01 = 1 %), clamped to `0..=0.1`. `format` is the
/// film format when the user states it (the holder detector then reads only that format).
///
/// `method` picks the detector: the holder detector reads the border around the picture, then the
/// film's geometry, and declines when it is unsure (it leaves the result's `format` out when the
/// scan does not show it), the picture detector reads the picture against the film base, and `Auto` tries
/// the holder detector first and the picture detector when the scan shows no film structure.
pub fn find_frame(
    pixels: &[[f32; 3]],
    w: usize,
    h: usize,
    base: Option<[f32; 3]>,
    margin: f32,
    format: Option<Format>,
    method: Method,
) -> Result<FilmFrame, NoFrame> {
    if w < MIN_SIDE || h < MIN_SIDE || pixels.len() < w.saturating_mul(h) {
        return Err(NoFrame::TooSmall);
    }
    // a margin that is not a number has no clamp: refuse it before it reaches the rectangle
    if !margin.is_finite() {
        return Err(NoFrame::BadMargin);
    }
    match method {
        Method::Holder => by_holder(pixels, w, h, base, margin, format),
        Method::Picture => by_picture(pixels, w, h, base, margin),
        Method::Auto => match by_holder(pixels, w, h, base, margin, format) {
            Err(NoFrame::NoStructure) => by_picture(pixels, w, h, base, margin),
            other => other,
        },
    }
}

/// Insets the frame `rect` (normalized in the frame straightened by `angle`) by the margin, a share
/// of the scan's short side, then shrinks it toward its center until its turned corners are on a
/// scan of `gw x gh` cells.
fn inset(angle: f32, [nx0, ny0, nx1, ny1]: [f32; 4], margin: f32, (gw, gh): (usize, usize), min_area: f32) -> Result<[f32; 4], NoFrame> {
    // grid units of the straightened frame
    let (x0, x1) = (nx0 * gw as f32, nx1 * gw as f32);
    let (y0, y1) = (ny0 * gh as f32, ny1 * gh as f32);
    // inset by the margin (a share of the short side, in cells), then shrink toward the center
    // until the turned corners are on the scan
    let m = margin.clamp(0.0, 0.1) * gw.min(gh) as f32;
    let (rx0, ry0, rx1, ry1) = (x0 + m, y0 + m, x1 - m, y1 - m);
    if rx1 <= rx0 || ry1 <= ry0 {
        return Err(NoFrame::Inset);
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
    if (rect[2] - rect[0]) * (rect[3] - rect[1]) < min_area {
        return Err(NoFrame::Inset);
    }
    Ok(rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: [f32; 3] = [0.8, 0.45, 0.2];

    /// The picture detector (these scenes have a holder and holes that are not to scale).
    fn find_frame(pixels: &[[f32; 3]], w: usize, h: usize, base: Option<[f32; 3]>, margin: f32) -> Result<FilmFrame, NoFrame> {
        super::find_frame(pixels, w, h, base, margin, None, Method::Picture)
    }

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
        /// Film base colour.
        base: [f32; 3],
        /// How far the picture goes from the base: 1 is a negative with its full range, 0.2 a thin one.
        contrast: f32,
        /// Rows (normalized `v` ranges) of sprocket holes along the strip.
        hole_rows: [[f32; 2]; 2],
    }

    impl Scene {
        fn new(frame: [f32; 4]) -> Self {
            Self { frame, strip: [0.04, 0.08, 0.96, 0.92], base: BASE, contrast: 1.0, hole_rows: [[0.11, 0.16], [0.84, 0.89]] }
        }

        /// A scene with its film base and contrast set.
        fn with_film(mut self, base: [f32; 3], contrast: f32) -> Self {
            self.base = base;
            self.contrast = contrast;
            self
        }

        fn sample(&self, u: f32, v: f32, (w, h): (f32, f32), seed: u64) -> [f32; 3] {
            let inside = |r: &[f32; 4]| u >= r[0] && u < r[2] && v >= r[1] && v < r[3];
            let lum = (self.base[0] + self.base[1] + self.base[2]) / 3.0;
            let n = noise((u * w) as i64, (v * h) as i64, seed) * 0.02 * lum;
            if !inside(&self.strip) {
                return [0.0104 * lum; 3];
            }
            if inside(&self.frame) {
                // texture: smooth variation plus per-pixel noise, always darker than the base
                let t = 0.5 + 0.25 * ((u * 23.0).sin() + (v * 31.0 + u * 7.0).cos());
                let k = |tint: f32| 1.0 - self.contrast * (1.0 - (0.25 + 0.4 * t) * tint);
                return [self.base[0] * k(1.0) + n, self.base[1] * k(0.9) + n, self.base[2] * k(0.8) + n];
            }
            // sprocket holes along the long edges of the strip
            let (pu, pv) = ((u * w / 22.0).fract(), v);
            let hole = pu > 0.25 && pu < 0.75 && self.hole_rows.iter().any(|r| pv > r[0] && pv < r[1]);
            if hole {
                return [0.95 + n, 0.95 + n, 0.95 + n];
            }
            [self.base[0] + n, self.base[1] + n, self.base[2] + n]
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

    /// Thin and fogged black-and-white film: the film base is 13 % to 50 % of the hole light and
    /// the picture stays within a fifth to a third of the way to black, so no cell is far below the
    /// base. The first look finds nothing, the second finds the frame.
    #[test]
    fn a_thin_low_contrast_negative_is_found_by_a_second_look() {
        for (base, contrast) in [(0.12f32, 0.2f32), (0.3, 0.25), (0.47, 0.3)] {
            for angle in [0.0f32, 3.0, -4.0] {
                let scene = Scene::new([0.15, 0.22, 0.85, 0.78]).with_film([base; 3], contrast);
                let (w, h) = (900, 600);
                let scan = render(&scene, angle, w, h, 5);
                let label = format!("thin base {base} contrast {contrast} at {angle}");
                let found = find_frame(&scan, w, h, None, 0.01).unwrap_or_else(|e| panic!("{label}: {e}"));
                check(&found, &scene, angle, (w, h), 0.9, &label);
            }
        }
    }

    /// A tight holder: the film fills the scan, the rebate is a strip of 4 % of the height between
    /// the picture and sprocket holes that the scan's bottom edge cuts off. The frame stops at the
    /// picture, not at the scan's edge.
    #[test]
    fn a_tight_holder_with_cut_off_holes_stops_at_the_picture() {
        for angle in [0.0f32, 1.5, -1.5] {
            let mut scene = Scene::new([0.1, 0.05, 0.9, 0.85]);
            scene.strip = [0.04, -0.5, 0.96, 1.5];
            scene.hole_rows = [[0.89, 1.2], [-1.0, -1.0]];
            let (w, h) = (900, 600);
            let scan = render(&scene, angle, w, h, 9);
            let label = format!("tight holder at {angle}");
            let found = find_frame(&scan, w, h, None, 0.01).unwrap_or_else(|e| panic!("{label}: {e}"));
            check(&found, &scene, angle, (w, h), 0.9, &label);
            assert!(found.rect[3] < 0.9, "{label}: the bottom edge {} is in the holes", found.rect[3]);
        }
    }

    /// A picture that runs to the film's edge has no border of film base: the frame is the film
    /// area inside the holder, whether the picture touches two edges of the strip or all four.
    #[test]
    fn a_picture_running_to_the_films_edge_is_the_film_area() {
        for frame in [[0.04, 0.08, 0.96, 0.92], [0.04, 0.2, 0.96, 0.8]] {
            for angle in [0.0f32, 2.0, -3.0] {
                let scene = Scene::new(frame);
                let (w, h) = (900, 600);
                let scan = render(&scene, angle, w, h, 11);
                let label = format!("edge to edge {frame:?} at {angle}");
                let found = find_frame(&scan, w, h, None, 0.01).unwrap_or_else(|e| panic!("{label}: {e}"));
                check(&found, &scene, angle, (w, h), 0.9, &label);
            }
        }
    }

    /// A picture that reaches the scan's edge on two sides, with film base for the rest, is not a
    /// frame: the base is a flat area of the scene and the crop would be wrong. Says so.
    #[test]
    fn a_picture_at_the_scans_edge_without_a_border_is_refused() {
        let (w, h) = (400, 300);
        let scan: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                let k = 0.3 + 0.1 * (x * 20.0).sin();
                if x < 0.7 && y < 0.8 { [BASE[0] * k, BASE[1] * k, BASE[2] * k] } else { BASE }
            })
            .collect();
        let found = find_frame(&scan, w, h, Some(BASE), 0.01);
        assert_eq!(found, Err(NoFrame::NoBorder), "{found:?}");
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

    /// A holder hides the film's edges, so the strip reader's scale is off: it neither overrules the
    /// border on a stated format nor names the border's rectangle.
    #[test]
    fn the_border_is_not_relabelled_by_the_strip_reader() {
        let scan: Vec<[f32; 3]> = (0..600 * 400)
            .map(|i| {
                let (u, v) = ((i % 600) as f32 / 600.0, (i / 600) as f32 / 400.0);
                if (0.11..0.89).contains(&u) && (0.11..0.89).contains(&v) {
                    let t = 0.5 + 0.25 * ((u * 23.0).sin() + (v * 31.0 + u * 7.0).cos());
                    BASE.map(|b| b * (0.25 + 0.4 * t))
                } else if (0.08..0.92).contains(&u) && (0.10..0.90).contains(&v) {
                    BASE
                } else {
                    [0.002; 3]
                }
            })
            .collect();
        let read = |format| super::find_frame(&scan, 600, 400, None, 0.0, format, Method::Holder).expect("a frame");
        let stated = read(Some(Format::F69));
        assert!(stated.rect[0] > 0.09 && stated.rect[2] < 0.91, "{stated:?}");
        assert_eq!(read(None).format, None);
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
        let scene = Scene { frame: [-1.0, -1.0, 2.0, 2.0], strip: [-1.0, -1.0, 2.0, 2.0], ..Scene::new([0.0; 4]) };
        let all = render(&scene, 0.0, 400, 300, 1);
        // (without a base the smooth picture can pass for base: no frame either way)
        assert!(find_frame(&all, 400, 300, None, 0.01).is_err());
        assert_eq!(find_frame(&all, 400, 300, Some(BASE), 0.01), Err(NoFrame::FillsScan));
    }

    /// The step from the holder to the film base is the film area's edge, not texture in the picture: a small
    /// rectangle of film base in a holder is blank film for every method.
    #[test]
    fn a_small_rectangle_of_film_base_in_a_holder_is_no_frame() {
        let (w, h) = (64, 48);
        let scan: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if (6..58).contains(&x) && (5..43).contains(&y) { BASE } else { [0.004; 3] }
            })
            .collect();
        for method in [Method::Auto, Method::Holder, Method::Picture] {
            for base in [None, Some(BASE)] {
                let found = super::find_frame(&scan, w, h, base, 0.01, None, method);
                assert!(found.is_err(), "{method:?} base {base:?}: {found:?}");
            }
        }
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
            for method in [Method::Auto, Method::Holder, Method::Picture] {
                for format in [None, Some(Format::F66)] {
                    let _ = super::find_frame(&px, w, h, base, m, format, method);
                }
            }
        }
    }
}
