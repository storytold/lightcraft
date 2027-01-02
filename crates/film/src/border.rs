//! Finds the frame from the border around the picture, as a camera scan of film shows it: the
//! holder, the rebate (the bright unexposed film beside the picture), sprocket holes and the
//! picture's own edges. A holder often covers the film's edges, so nothing here reads the film's
//! width.
//!
//! 1. The film window is the largest lit area of the scan; its straight sides give the turn.
//! 2. The film base is the brightest flat band just inside the window's sides.
//! 3. Each side of the window gets several candidates for the picture's edge: straight density
//!    steps, the place the film leaves the base, the window's edge itself and the inner edge of a
//!    hole row.
//! 4. The four edges are chosen together. A candidate with anything but rebate outside it loses,
//!    as does one that leaves rebate inside, and common frame shapes are preferred. A window edge
//!    with strong evidence of rebate inside it leaves the scan to the strip reader.
//!
//! Slides have no bright rebate. Their holes give the turn and place the frame, which must hold
//! some picture inside its rim. Film exposed over its holes along its length is its whole window.
//! When two negative frames show with bare film between them, the `strip` module reads their spacing.

use crate::frame::{Cells, Format, NoFrame, largest_group, quantile, reduce};
use crate::strip::{BAND_35, BAND_120, MIN_CONFIDENCE};

/// Cells on the long side of the grid.
const GRID: f32 = 960.0;
/// Film is brighter than this share of the scan's bright end; the holder is darker.
const FILM: f32 = 0.02;
/// Density over the base from which a cell is picture and not rebate.
const EXPOSED: f32 = 0.18;
/// Density over the base under which a cell is clearly rebate.
const CLEAR: f32 = 0.10;
/// Density over the base under which a band between frames counts as bare, across uneven light.
const GAP: f32 = 0.25;
/// The least score accepted. It is reported as [`MIN_CONFIDENCE`], the strip reader's floor, and a
/// full score as 1.
const ACCEPT: f32 = 0.3;
/// The most the channels of a colourless light differ by (a colour negative's base is orange).
const NEUTRAL: f32 = 1.3;
/// The least red over blue, against the light through the holes, of film that carries the orange
/// mask of a colour negative.
const MASKED: f32 = 2.0;
/// A line across the film is bare when at least this share of it is not exposed.
const BARE: f32 = 0.95;

/// A frame read from the border; `rect` is normalized in the straightened frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    pub angle: f32,
    pub rect: [f32; 4],
    pub format: Option<Format>,
    pub confidence: f32,
    /// A row of sprocket holes was seen.
    pub holes: bool,
    /// A holder side or a row of holes established the turn.
    pub has_turn: bool,
    /// The length along the holes fits none of the 35 mm formats.
    pub pitch_mismatch: bool,
}

const LEFT: usize = 0;
const TOP: usize = 1;
const RIGHT: usize = 2;
const BOTTOM: usize = 3;

/// The cells turned so that the film is straight; NaN off the scan.
struct Img {
    w: usize,
    rgb: Vec<[f32; 3]>,
    luma: Vec<f32>,
}

impl Img {
    /// `x' = x cos a - y sin a`, `y' = x sin a + y cos a` about the center, as in [`crate::frame`].
    fn turned(c: &Cells, angle: f32) -> Img {
        if angle.abs() < 0.03 {
            return Img { w: c.w, rgb: c.rgb.clone(), luma: c.luma.clone() };
        }
        let (sin, cos) = angle.to_radians().sin_cos();
        let (cx, cy) = (c.w as f32 / 2.0, c.h as f32 / 2.0);
        let mut rgb = Vec::with_capacity(c.w * c.h);
        for v in 0..c.h {
            for u in 0..c.w {
                let (du, dv) = (u as f32 + 0.5 - cx, v as f32 + 0.5 - cy);
                let (x, y) = (cx + du * cos + dv * sin - 0.5, cy - du * sin + dv * cos - 0.5);
                rgb.push(bilinear(c, x, y));
            }
        }
        let luma = rgb.iter().map(|p| (p[0] + p[1] + p[2]) / 3.0).collect();
        Img { w: c.w, rgb, luma }
    }
}

fn bilinear(c: &Cells, x: f32, y: f32) -> [f32; 3] {
    if !(x >= -0.5 && y >= -0.5 && x <= c.w as f32 - 0.5 && y <= c.h as f32 - 0.5) {
        return [f32::NAN; 3];
    }
    let (x, y) = (x.clamp(0.0, c.w as f32 - 1.0), y.clamp(0.0, c.h as f32 - 1.0));
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(c.w - 1), (y0 + 1).min(c.h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let g = |xx: usize, yy: usize| c.rgb.get(yy * c.w + xx).copied().unwrap_or([0.0; 3]);
    let (a, b, d, e) = (g(x0, y0), g(x1, y0), g(x0, y1), g(x1, y1));
    [0, 1, 2].map(|k| a[k] * (1.0 - fx) * (1.0 - fy) + b[k] * fx * (1.0 - fy) + d[k] * (1.0 - fx) * fy + e[k] * fx * fy)
}

// ---- film window -------------------------------------------------------------------------------

/// The window of film: `[x0, y0, x1, y1]` in cells.
#[derive(Clone, Copy)]
struct Window([usize; 4]);

impl Window {
    /// Cells across the window from side `s` to the opposite one.
    fn depth(&self, s: usize) -> usize {
        let [x0, y0, x1, y1] = self.0;
        if s == LEFT || s == RIGHT { x1.saturating_sub(x0) } else { y1.saturating_sub(y0) }
    }

    /// The lines that cross side `s`, leaving out `trim` of the side at each end.
    fn lines(&self, s: usize, trim: f32) -> core::ops::Range<usize> {
        let [x0, y0, x1, y1] = self.0;
        let (a, b) = if s == LEFT || s == RIGHT { (y0, y1) } else { (x0, x1) };
        let t = ((b.saturating_sub(a)) as f32 * trim) as usize;
        a + t..b.saturating_sub(t)
    }

    /// The index of the cell `t` cells in from side `s` on line `i`.
    fn at(&self, s: usize, i: usize, t: usize, w: usize) -> usize {
        let [x0, y0, x1, y1] = self.0;
        match s {
            LEFT => i * w + x0 + t,
            TOP => (y0 + t) * w + i,
            RIGHT => i * w + x1.saturating_sub(1 + t),
            _ => y1.saturating_sub(1 + t) * w + i,
        }
    }
}

/// The distance from side `s` of the scan to the first film cell, on each line in `lines`.
fn first_film(mask: &[bool], w: usize, h: usize, s: usize, lines: core::ops::Range<usize>) -> Vec<(f32, f32)> {
    let depth = if s == LEFT || s == RIGHT { w } else { h };
    let all = Window([0, 0, w, h]);
    lines.filter_map(|i| (0..depth).find(|&t| mask.get(all.at(s, i, t, w)).copied().unwrap_or(false)).map(|t| (i as f32, t as f32))).collect()
}

/// The bounding lines of the lit area and, per side, whether the holder shows there.
fn film_window(mask: &[bool], w: usize, h: usize) -> Option<(Window, [bool; 4])> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (i, _) in mask.iter().enumerate().filter(|(_, m)| **m) {
        (x0, y0, x1, y1) = (x0.min(i % w), y0.min(i / w), x1.max(i % w + 1), y1.max(i / w + 1));
    }
    if x1 <= x0 + 32 || y1 <= y0 + 32 {
        return None;
    }
    let bounds = Window([x0, y0, x1, y1]);
    let mut at = [0usize; 4];
    let mut holder = [false; 4];
    for s in 0..4 {
        let first: Vec<f32> = first_film(mask, w, h, s, bounds.lines(s, 0.2)).iter().map(|p| p.1).collect();
        let d = quantile(&first, 0.5).max(0.0) as usize;
        if let (Some(a), Some(shows)) = (at.get_mut(s), holder.get_mut(s)) {
            *a = d;
            *shows = d * 100 > if s == LEFT || s == RIGHT { w } else { h };
        }
    }
    let win = Window([at[LEFT], at[TOP], w.saturating_sub(at[RIGHT]), h.saturating_sub(at[BOTTOM])]);
    (win.depth(LEFT) > 32 && win.depth(TOP) > 32).then_some((win, holder))
}

/// A line `t = m i + b` through the points by the median of slopes, and the share of points on it.
fn theil_sen(p: &[(f32, f32)]) -> Option<(f32, f32)> {
    if p.len() < 16 {
        return None;
    }
    let half = p.len() / 2;
    let step = (half / 8).max(1);
    let mut slopes = Vec::new();
    for gap in (half / 2..=half).step_by(step) {
        for (a, b) in p.iter().zip(p.iter().skip(gap.max(1))) {
            slopes.push((b.1 - a.1) / (b.0 - a.0).max(1.0));
        }
    }
    let m = quantile(&slopes, 0.5);
    let rest: Vec<f32> = p.iter().map(|q| q.1 - m * q.0).collect();
    let b = quantile(&rest, 0.5);
    let on = rest.iter().filter(|r| (**r - b).abs() <= 1.5).count();
    Some((m, on as f32 / p.len() as f32))
}

/// The turn that straightens the window's sides, in degrees.
fn window_angle(mask: &[bool], w: usize, h: usize, win: Window, holder: [bool; 4]) -> Option<f32> {
    let angles: Vec<f32> = (0..4)
        .filter(|&s| holder.get(s).copied().unwrap_or(false))
        .filter_map(|s| {
            let pts = first_film(mask, w, h, s, win.lines(s, 0.2));
            let (m, share) = theil_sen(&pts)?;
            // a side's slope runs inward, so the far sides count it backwards
            let sign = if s == LEFT || s == BOTTOM { 1.0 } else { -1.0 };
            (share >= 0.67).then(|| sign * m.atan().to_degrees())
        })
        .collect();
    let median = quantile(&angles, 0.5);
    let near: Vec<f32> = angles.iter().copied().filter(|a| (a - median).abs() <= 0.5).collect();
    let mean = near.iter().sum::<f32>() / near.len() as f32;
    mean.is_finite().then(|| mean.clamp(-crate::frame::MAX_ANGLE, crate::frame::MAX_ANGLE))
}

// ---- film base ---------------------------------------------------------------------------------

/// The film base: the brightest flat band, running along a side just inside the window, that more
/// than a line or two agree on. A bright band on one side can be bare light. Prefer a darker
/// band across sides, looking for an orange mask relative to tinted light. For neutral light,
/// check a lone dark strip against the picture before mistaking a flat sky for the base.
fn film_base(img: &Img, win: Window) -> Option<[f32; 3]> {
    let light = quantile(&img.luma.iter().copied().filter(|l| l.is_finite()).collect::<Vec<_>>(), 0.999);
    let mut rows: Vec<(f32, [f32; 3], usize)> = Vec::new();
    for s in 0..4 {
        for t in 1..(win.depth(s) * 12 / 100) {
            let cells: Vec<usize> = win.lines(s, 0.1).map(|i| win.at(s, i, t, img.w)).collect();
            let luma: Vec<f32> = cells.iter().filter_map(|&c| img.luma.get(c)).copied().filter(|l| l.is_finite()).collect();
            let v = quantile(&luma, 0.35);
            if v <= FILM * light || quantile(&luma, 0.45) - quantile(&luma, 0.2) > 0.08 * v {
                continue;
            }
            let (mut acc, mut n) = ([0.0f32; 3], 0.0f32);
            for &c in &cells {
                if let (Some(&l), Some(p)) = (img.luma.get(c), img.rgb.get(c))
                    && (l - v).abs() <= 0.06 * v
                {
                    acc = [acc[0] + p[0], acc[1] + p[1], acc[2] + p[2]];
                    n += 1.0;
                }
            }
            if n > 0.0 {
                rows.push((v, acc.map(|a| a / n), s));
            }
        }
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let near = |v: f32| rows.iter().filter(move |r| (r.0 - v).abs() <= 0.08 * v);
    let supported = |v: f32| near(v).count() >= 3;
    let sides = |v: f32| (0..4).filter(|&s| near(v).filter(|r| r.2 == s).count() >= 3).count();
    let best = rows.iter().find(|r| supported(r.0))?;
    let [red, green, blue] = best.1;
    let neutral = red.max(green).max(blue) < NEUTRAL * red.min(green).min(blue);
    let warmth = |[red, _, blue]: [f32; 3]| red / blue.max(1e-12);
    if best.0 > 0.9 * light && sides(best.0) < 2 {
        // Try bands in brightness order: even a flat picture can reach two sides.
        let mut checked_lone = false;
        for &(v, rgb, side) in &rows {
            if v <= 0.2 * light || v >= 0.92 * best.0 || !supported(v) {
                continue;
            }
            if sides(v) >= 2 {
                if neutral || warmth(rgb) > MASKED * warmth(best.1) {
                    return Some(rgb);
                }
            } else if neutral && v < 0.5 * light && !checked_lone {
                // A dimmer lone strip cannot explain a picture too bright for this one.
                checked_lone = true;
                // On opposite sides two neutral bands are ambiguous. Only extend the
                // search beyond the rim for a plausible clear base (at most one unit
                // of log density below the light), a colour mask or light on this side.
                let stray = v >= best.0 / std::f32::consts::E || side == best.2 || warmth(rgb) > MASKED * warmth(best.1);
                if picture_below(img, win, side, v, stray.then_some(best.0)) {
                    return Some(rgb);
                }
            }
        }
    }
    Some(best.1)
}

/// Skip the rebate up to its picture-side edge, even when it is wider than the
/// band search. A shadow can be nearly clear. A substantial patch brighter than
/// the proposed base (beyond the band tolerance) means the band can be sky.
fn picture_below(img: &Img, win: Window, side: usize, base: f32, light: Option<f32>) -> bool {
    let depth = win.depth(side);
    let rim = depth * 12 / 100;
    // Follow bare light inward only from the far edge. Bright patches inside
    // the picture still count against the proposed base.
    let far = light.map_or(0, |level| {
        let lines = win.lines(side, 0.12);
        // As in the band search, leave out the outermost line. Turning the
        // scan blends it with the holder.
        (0..depth)
            .rev()
            .skip(1)
            .take_while(|&t| {
                let lit =
                    lines.clone().filter_map(|i| img.luma.get(win.at(side, i, t, img.w))).filter(|&&l| (l - level).abs() <= 0.08 * level).count();
                lit as f32 >= BARE * lines.len() as f32
            })
            .count()
    });
    let (mut total, mut brighter) = (0usize, 0usize);
    for t in 1..depth - rim.max(far + 1) {
        let (mut n, mut clear, mut bright) = (0usize, 0usize, 0usize);
        for i in win.lines(side, 0.12) {
            if let Some(&l) = img.luma.get(win.at(side, i, t, img.w))
                && l.is_finite()
            {
                n += 1;
                clear += usize::from(l >= 0.92 * base);
                bright += usize::from(l > 1.08 * base);
            }
        }
        if n == 0 {
            continue;
        }
        if total == 0 && clear as f32 >= BARE * n as f32 {
            // An uninterrupted band reaching into the picture can itself be sky.
            if light.is_none() && t >= rim {
                return false;
            }
            continue;
        }
        total += n;
        brighter += bright;
    }
    total > 0 && brighter * 20 <= total
}

fn brightest(img: &Img, win: Window) -> [f32; 3] {
    let cells: Vec<[f32; 3]> = win
        .lines(TOP, 0.1)
        .flat_map(|x| (0..win.depth(TOP)).map(move |t| win.at(TOP, x, t, img.w)))
        .filter_map(|c| img.rgb.get(c).copied())
        .filter(|p| p[0].is_finite())
        .collect();
    [0, 1, 2].map(|k| quantile(&cells.iter().map(|p| p[k]).collect::<Vec<_>>(), 0.98))
}

/// Density of every cell over the base: 0 is bare film, above it exposed, below it brighter.
fn density(img: &Img, base: [f32; 3]) -> Vec<f32> {
    img.rgb
        .iter()
        .map(|p| {
            if !p[0].is_finite() {
                return f32::NAN;
            }
            (0..3).map(|k| (base[k].max(1e-12) / p[k].max(base[k] * 0.01).max(1e-14)).ln()).sum::<f32>() / 3.0
        })
        .collect()
}

// ---- sprocket holes ----------------------------------------------------------------------------

/// A row of sprocket holes along a side.
#[derive(Clone, Copy)]
struct Holes {
    /// Depth from the side where the holes end.
    inner: usize,
    /// Cells from one hole to the next.
    pitch: f32,
}

/// The mean distance between bright runs, when a line reads like a row of holes: several runs of
/// about one width at about one spacing.
fn hole_pitch(bright: &[bool]) -> Option<f32> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    for (i, &b) in bright.iter().chain([false].iter()).enumerate() {
        match (b, start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                // runs cut by the ends of the line have no width of their own
                if a > 0 && i < bright.len() && i - a >= 4 {
                    runs.push((a, i));
                }
                start = None;
            }
            _ => {}
        }
    }
    if runs.len() < 4 {
        return None;
    }
    let steps: Vec<f32> = runs.windows(2).map(|r| (r[1].0 - r[0].0) as f32).collect();
    let pitch = quantile(&steps, 0.5);
    let width = quantile(&runs.iter().map(|r| (r.1 - r.0) as f32).collect::<Vec<_>>(), 0.5);
    let even = steps.iter().filter(|&&s| (s - pitch).abs() <= 0.08 * pitch).count() * 4 >= steps.len() * 3;
    (even && width > 0.25 * pitch && width < 0.75 * pitch).then_some(pitch)
}

/// The luma from which a cell beside film of `base_luma` is bare `light` seen through a hole: well
/// over the base, or half way (in density) to the light when the film is nearly as clear as that.
fn hole_from(base_luma: f32, light: f32) -> f32 {
    if light > 1.08 * base_luma { (1.4 * base_luma).min((base_luma * light).sqrt()) } else { 1.4 * base_luma }
}

fn holes(img: &Img, win: Window, s: usize, bright_from: f32) -> Option<Holes> {
    let mut found: Vec<(usize, f32)> = Vec::new();
    for t in 0..win.depth(s) / 4 {
        let bright: Vec<bool> = win.lines(s, 0.0).map(|i| img.luma.get(win.at(s, i, t, img.w)).is_some_and(|&l| l > bright_from)).collect();
        if let Some(p) = hole_pitch(&bright) {
            found.push((t, p));
        }
    }
    if found.len() < 3 {
        return None;
    }
    let pitch = quantile(&found.iter().map(|f| f.1).collect::<Vec<_>>(), 0.5);
    let inner = found.iter().filter(|f| (f.1 - pitch).abs() < 0.08 * pitch).map(|f| f.0).max()?;
    Some(Holes { inner: inner + 1, pitch })
}

/// The turn that lays the rows of holes flat, in degrees, from the line through the inner ends of
/// the holes. `None` when no row gives a straight one.
fn hole_turn(img: &Img, win: Window, rows: &[Option<Holes>], bright_from: f32) -> Option<f32> {
    let turns: Vec<f32> = (0..4)
        .filter_map(|s| {
            let holes = rows.get(s).copied().flatten()?;
            let lit = |i: usize, t: usize| img.luma.get(win.at(s, i, t, img.w)).is_some_and(|&l| l > bright_from);
            let deep = (holes.inner + holes.pitch as usize / 2).min(win.depth(s));
            let ends: Vec<(f32, f32)> = win
                .lines(s, 0.02)
                .filter_map(|i| {
                    let first = (0..deep).find(|&t| lit(i, t))?;
                    let end = (first..deep).find(|&t| !lit(i, t))?;
                    Some((i as f32, end as f32))
                })
                .collect();
            let (m, share) = theil_sen(&ends)?;
            let sign = if s == LEFT || s == BOTTOM { 1.0 } else { -1.0 };
            (share >= 0.67).then(|| sign * m.atan().to_degrees())
        })
        .collect();
    let turn = turns.iter().sum::<f32>() / turns.len() as f32;
    turn.is_finite().then(|| turn.clamp(-crate::frame::MAX_ANGLE, crate::frame::MAX_ANGLE))
}

// ---- edge candidates ---------------------------------------------------------------------------

/// A possible place of the picture's edge, `t` cells in from a side of the window.
#[derive(Clone, Copy)]
struct Edge {
    t: usize,
    /// Evidence for an edge here less what speaks against it.
    score: f32,
    /// A density step or the end of the rebate was seen here.
    seen: bool,
    /// Cells of depth per line that this side's straight steps lean, when they show it.
    slope: Option<f32>,
}

fn edges(dens: &[f32], w: usize, win: Window, s: usize, holes: Option<Holes>) -> Vec<Edge> {
    let lines: Vec<usize> = win.lines(s, 0.04).collect();
    let dim = win.depth(s);
    let max = dim / 3;
    let k = (dim / 80).max(3);
    // the profile of every line, `max + k + 4` cells deep
    let deep = (max + k + 4).min(dim);
    let mut d = Vec::with_capacity(lines.len() * deep);
    for &i in &lines {
        for t in 0..deep {
            d.push(dens.get(win.at(s, i, t, w)).copied().unwrap_or(f32::NAN));
        }
    }
    let n = lines.len().max(1) as f32;
    let mean = |c: &[f32], a: usize, b: usize| {
        let (sum, m) = c.get(a..b).unwrap_or(&[]).iter().filter(|v| v.is_finite()).fold((0.0f32, 0.0f32), |(s, m), &v| (s + v, m + 1.0));
        (m > 0.0).then_some(sum / m)
    };
    // the density step inward across depth `t` of every line
    let jumps: Vec<f32> = d
        .chunks(deep.max(1))
        .flat_map(|c| (0..max).map(move |t| if t == 0 { None } else { Some(mean(c, t, (t + 3).min(c.len()))? - mean(c, t.saturating_sub(3), t)?) }))
        .map(|v| v.unwrap_or(f32::NAN))
        .collect();
    let (slope, steps) = straightest(&jumps, max);
    // the shares of the lines at a depth, read along the same lean as the steps
    let mid = lines.len() as f32 / 2.0;
    let shift: Vec<isize> = (0..lines.len()).map(|i| (slope.unwrap_or(0.0) * (i as f32 - mid)).round() as isize).collect();
    let share = |t: usize, test: &dyn Fn(f32) -> bool| {
        let at = |(c, off): (&[f32], &isize)| usize::try_from(t as isize + off).ok().and_then(|u| c.get(u)).copied();
        d.chunks(deep.max(1)).zip(&shift).filter(|&l| at(l).is_some_and(test)).count() as f32 / n
    };
    let exposed: Vec<f32> = (0..deep).map(|t| share(t, &|v| v > EXPOSED)).collect();
    let clear: Vec<f32> = (0..deep).map(|t| share(t, &|v| v < CLEAR)).collect();
    let departed: Vec<bool> = exposed.iter().take(max).map(|&e| e > 0.6).collect();

    let mut at: Vec<(usize, f32, bool)> = vec![(0, 0.15, false)];
    for t in 1..max {
        let (q, part) = steps.get(t).copied().unwrap_or_default();
        let lower = steps.get(t.saturating_sub(3)..t).unwrap_or(&[]).iter().all(|x| x.0 < q);
        let upper = steps.get(t + 1..(t + 4).min(max)).unwrap_or(&[]).iter().all(|x| x.0 <= q);
        if q > 0.06 && lower && upper {
            at.push((t, 0.6 * (q / 0.35).min(1.0) + 0.4 * part, true));
        }
    }
    if let Some(t) = (1..max.saturating_sub(4)).find(|&t| (t..t + 4).all(|u| departed.get(u).copied().unwrap_or(false))) {
        at.push((t, 0.35, true));
    }
    if let Some(h) = holes {
        // the picture ends about 1.1 mm inside the holes
        let t = h.inner + (h.pitch * 1.1 / 4.75).round() as usize;
        at.push((t.min(max.saturating_sub(1)), 0.3, false));
    }

    let from = holes.map_or(0, |h| h.inner);
    let grip = (dim as f32 * 0.02).max(1.0);
    at.iter()
        .filter(|c| c.0 >= from || (c.0 == 0 && holes.is_none()))
        .map(|&(t, evidence, seen)| {
            // what lies outside must be rebate, read outward from the candidate (the blurred cells
            // at both ends aside) up to a bare band right across: beyond that is another frame's
            // (the rebate beside a picture is often a little dense: the penumbra of its edge)
            let soft = (dim / 70).max(2);
            let outside = exposed.get(from + soft..t.saturating_sub(soft)).unwrap_or(&[]);
            let (mut sum, mut read, mut bare) = (0.0f32, 0usize, 0usize);
            for &e in outside.iter().rev() {
                sum += e;
                read += 1;
                bare = if e <= 1.0 - BARE { bare + 1 } else { 0 };
                if bare >= (dim / 100).max(3) {
                    break;
                }
            }
            let dirty = sum / read.max(1) as f32;
            let dirt = 2.5 * dirty * ((t.saturating_sub(from)) as f32 / grip).min(1.0);
            // and no rebate is left just inside
            let inside = clear.get(t + 2..t + 2 + k).unwrap_or(&[]);
            let left = if inside.is_empty() { 0.0 } else { inside.iter().sum::<f32>() / inside.len() as f32 };
            let spare = 1.0 * ((left - 0.6) / 0.4).max(0.0);
            Edge { t, score: evidence - dirt - spare, seen, slope }
        })
        .collect()
}

/// The steepest lean of a picture edge against the window that is searched.
const MAX_LEAN: f32 = 0.02;

/// Reads the lines' steps (`max` per line) along the lean that shows them best: for each depth, the
/// step a third of the lines stay under and the share of lines with a clear one. Also returns that
/// lean, when some step is clear enough to carry one.
fn straightest(jumps: &[f32], max: usize) -> (Option<f32>, Vec<(f32, f32)>) {
    let lines = jumps.len() / max.max(1);
    let mid = lines as f32 / 2.0;
    let mut v = Vec::with_capacity(lines);
    let mut read = |m: f32| -> Vec<(f32, f32)> {
        let shift: Vec<isize> = (0..lines).map(|i| (m * (i as f32 - mid)).round() as isize).collect();
        (0..max)
            .map(|t| {
                v.clear();
                let mut clear = 0usize;
                for (line, off) in jumps.chunks_exact(max.max(1)).zip(&shift) {
                    if let Some(&x) = usize::try_from(t as isize + off).ok().and_then(|u| line.get(u))
                        && x.is_finite()
                    {
                        clear += usize::from(x > 0.15);
                        v.push(x);
                    }
                }
                // (too few lines on the scan at this depth say nothing)
                if v.len() * 2 < lines {
                    return (0.0, 0.0);
                }
                let k = (v.len() - 1) / 3;
                let (_, q, _) = v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
                (*q, clear as f32 / lines.max(1) as f32)
            })
            .collect()
    };
    let sharp = |s: &[(f32, f32)]| s.iter().map(|x| x.0.max(0.0) * x.0.max(0.0)).sum::<f32>();
    let flat = read(0.0);
    let mut best = (0.0f32, sharp(&flat) * 1.02, flat);
    for k in 1..=8 {
        for m in [MAX_LEAN * k as f32 / 8.0, -MAX_LEAN * k as f32 / 8.0] {
            let steps = read(m);
            let score = sharp(&steps);
            if score > best.1 {
                best = (m, score, steps);
            }
        }
    }
    let shows = best.2.iter().any(|x| x.0 > 0.15);
    (shows.then_some(best.0), best.2)
}

// ---- the four edges together -------------------------------------------------------------------

/// Long side over short side of a format's frame.
fn shape(f: Format) -> f32 {
    let r = f.length() / if f.is_120() { BAND_120 } else { BAND_35 };
    r.max(1.0 / r)
}

/// How far (as a log ratio) a rectangle is from the shape of `hint`, or of the nearest format.
fn shape_miss(width: f32, height: f32, hint: Option<Format>) -> f32 {
    let r = (width.max(height) / width.min(height).max(1.0)).max(1.0);
    let miss = |f: Format| (r / shape(f)).ln().abs();
    match hint {
        Some(f) => miss(f),
        None => Format::ALL.iter().map(|&(f, _)| miss(f)).fold(f32::INFINITY, f32::min),
    }
}

/// The best four edges: their candidates and the shape's miss.
fn choose(win: Window, sides: &[Vec<Edge>], hint: Option<Format>) -> Option<([Edge; 4], f32)> {
    let [x0, y0, x1, y1] = win.0;
    let (ww, wh) = ((x1 - x0) as f32, (y1 - y0) as f32);
    let [left, top, right, bottom] = sides else { return None };
    let pairs = |a: &[Edge], b: &[Edge], len: f32| {
        let mut out: Vec<(Edge, Edge, f32, f32)> = Vec::new();
        for &p in a {
            for &q in b {
                let size = len - (p.t + q.t) as f32;
                if size > 0.2 * len {
                    let uneven = (p.t as f32 - q.t as f32).abs() / len;
                    out.push((p, q, size, p.score + q.score - 0.6 * uneven));
                }
            }
        }
        out.sort_by(|a, b| b.3.total_cmp(&a.3));
        out.truncate(80);
        out
    };
    let (across, down) = (pairs(left, right, ww), pairs(top, bottom, wh));
    let weight = if hint.is_some() { 8.0 } else { 2.5 };
    let mut best: Option<(f32, [Edge; 4], f32)> = None;
    for &(l, r, width, a) in &across {
        for &(t, b, height, c) in &down {
            let miss = shape_miss(width, height, hint);
            // a larger frame wins between equals
            let score = a + c - weight * miss.min(0.15) + 0.3 * (width / ww) * (height / wh);
            if best.as_ref().is_none_or(|x| score > x.0) {
                best = Some((score, [l, t, r, b], miss));
            }
        }
    }
    best.map(|b| (b.1, b.2))
}

// ---- pictures over the holes -------------------------------------------------------------------

/// Film exposed right across its width, holes included: both film edges show, and between the holes
/// is picture, not rebate, along nearly the whole length (a deep shadow can thin one row of holes
/// where the other shows the picture). The frame is then the film window.
fn over_holes(img: &Img, dens: &[f32], win: Window, holder: [bool; 4], rows: &[Option<Holes>], bright_from: f32) -> Option<[usize; 4]> {
    const PARTS: usize = 20;
    // which parts of a row of holes are exposed
    let exposed = |s: usize| -> Option<[bool; PARTS]> {
        let h = rows.get(s).copied().flatten()?;
        let lines = win.lines(s, 0.05);
        let part = (lines.len() / PARTS).max(1);
        Some(std::array::from_fn(|p| {
            let (mut total, mut dense) = (0usize, 0usize);
            for i in lines.clone().skip(p * part).take(part) {
                for t in 2..h.inner {
                    let c = win.at(s, i, t, img.w);
                    if let (Some(&l), Some(&d)) = (img.luma.get(c), dens.get(c))
                        && l <= bright_from
                    {
                        total += 1;
                        dense += usize::from(d > EXPOSED);
                    }
                }
            }
            total > 0 && dense * 2 > total
        }))
    };
    let edge = |s: usize| holder.get(s).copied().unwrap_or(false);
    let covered = |a: usize, b: usize| {
        let (Some(first), Some(second)) = (exposed(a), exposed(b)) else { return false };
        let count = |row: &[bool; PARTS]| row.iter().filter(|&&x| x).count();
        let either = first.iter().zip(&second).filter(|(a, b)| **a || **b).count();
        edge(a) && edge(b) && count(&first).min(count(&second)) >= PARTS * 3 / 4 && either >= PARTS - 2
    };
    let across = covered(TOP, BOTTOM) || covered(LEFT, RIGHT);
    across.then_some(win.0)
}

// ---- slides ------------------------------------------------------------------------------------

/// What the slide reading of a scan found.
struct Slide {
    rect: [usize; 4],
    rows: Vec<Option<Holes>>,
    has_picture: bool,
}

/// The rows of holes of a slide, read over the whole scan: the rebate can separate them from the
/// picture by as much dark as the holder.
fn slide_rows(img: &Img, light: f32) -> (Window, Vec<Option<Holes>>) {
    let whole = Window([0, 0, img.w, img.luma.len() / img.w.max(1)]);
    let rows = (0..4).map(|s| holes(img, whole, s, 0.4 * light)).collect();
    (whole, rows)
}

/// Red over blue of the film between the holes of a row, against that of the light through them (so
/// the scan's white balance drops out). `None` when the film there is as black as the holder.
fn tint(img: &Img, win: Window, s: usize, holes: Holes, light: f32) -> Option<f32> {
    let row = || win.lines(s, 0.0).flat_map(|i| (0..holes.inner).map(move |t| win.at(s, i, t, img.w)));
    // the red and blue of the cells with a luma in `range`
    let sum = |from: f32, to: f32| {
        row()
            .filter(|&c| img.luma.get(c).is_some_and(|&l| l > from && l <= to))
            .filter_map(|c| img.rgb.get(c))
            .fold((0.0f32, 0.0f32), |(red, blue), p| (red + p[0], blue + p[2]))
    };
    let (red, blue) = sum(0.005 * light, 0.2 * light);
    let (lamp_red, lamp_blue) = sum(0.4 * light, f32::INFINITY);
    (red > 0.0 && blue > 0.0 && lamp_red > 0.0).then_some((red / blue) * (lamp_blue / lamp_red))
}

/// Whether `len` cells along rows of holes `pitch` cells apart are the length of `format`'s frame.
fn is_length(len: usize, pitch: f32, format: Format) -> bool {
    (len as f32 / (format.length() * pitch / 4.75) - 1.0).abs() <= 0.08
}

/// A slide: the film beside its holes is as dark as the holder, so there is no rebate to read. The
/// frame is 24 mm high midway between the rows of holes, and runs along as far as the picture shows.
/// `None` when the scan is not read as a slide; `Some(None)` when what is as dark as that is a dense
/// negative.
fn slide(
    img: &Img,
    light: f32,
    given_base: Option<[f32; 3]>,
    hint: Option<Format>,
    (win, rows): (Window, Vec<Option<Holes>>),
) -> Option<Option<Slide>> {
    let across =
        [(TOP, BOTTOM), (LEFT, RIGHT)].into_iter().find_map(|(a, b)| Some((a, rows.get(a).copied().flatten()?, b, rows.get(b).copied().flatten()?)));
    let (near, first, far, second) = across?;
    // depths of the film just inside a row of holes, clear of their blur
    let inside = |h: Holes| h.inner + 3..h.inner + 9;
    let beside = |s: usize, h: Holes| {
        let v: Vec<f32> = inside(h)
            .flat_map(|t| win.lines(s, 0.2).map(move |i| (i, t)))
            .filter_map(|(i, t)| img.luma.get(win.at(s, i, t, img.w)).copied())
            .filter(|l| l.is_finite())
            .collect();
        quantile(&v, 0.4)
    };
    let dark = beside(near, first).max(beside(far, second));
    // a dense negative exposed over its holes is as dark there, but keeps the colour of its mask
    let masked = |s: usize, h: Holes| tint(img, win, s, h, light).is_some_and(|t| t > MASKED);
    if dark >= 0.09 * light {
        return None;
    }
    // so does a picked film base far brighter than that film: it is not the unexposed film of a slide
    let exposed = given_base.is_some_and(|[r, g, b]| (r + g + b) / 3.0 > 2.0 * dark);
    if exposed || (masked(near, first) && masked(far, second)) {
        return Some(None);
    }
    let [x0, y0, x1, y1] = win.0;
    let flat = near == TOP;
    let (lo, hi) = if flat { (y0 + first.inner, y1.saturating_sub(second.inner)) } else { (x0 + first.inner, x1.saturating_sub(second.inner)) };
    let mm = (first.pitch + second.pitch) / 2.0 / 4.75;
    let (mid, half) = ((lo + hi) as f32 / 2.0, (BAND_35 / 2.0 * mm).min(hi.saturating_sub(lo) as f32 / 2.0));
    let (lo, hi) = ((mid - half) as usize, (mid + half) as usize);
    // along the strip: the runs of lines across it with light in them, dark under 1 mm bridged
    let level = (1.5 * dark).max(0.01 * light);
    let luma_at = |u: usize, v: usize| img.luma.get(if flat { v * img.w + u } else { u * img.w + v }).copied();
    let column = |u: usize| -> Vec<f32> { (lo..hi).filter_map(|v| luma_at(u, v)).filter(|l| l.is_finite()).collect() };
    // bare light both beside the picture's band and in it: past the film's end (a white picture has
    // dark film beside it; an end that cuts only the film beside the picture leaves the picture whole)
    let past = |u: usize| {
        [(near, first), (far, second)].iter().any(|&(s, h)| {
            let v: Vec<f32> = inside(h).filter_map(|t| img.luma.get(win.at(s, u, t, img.w)).copied()).filter(|l| l.is_finite()).collect();
            quantile(&v, 0.5) > 0.85 * light
        })
    };
    let lit = |u: usize| {
        let v = column(u);
        quantile(&v, 0.75) > level && !(past(u) && quantile(&v, 0.9) > 0.85 * light)
    };
    let (a, b) = if flat { (x0, x1) } else { (y0, y1) };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for u in (a..b).filter(|&u| lit(u)) {
        match runs.last_mut() {
            Some(run) if (u - run.1) as f32 <= mm => run.1 = u + 1,
            _ => runs.push((u, u + 1)),
        }
    }
    let (mut start, mut end) = (runs.first()?.0, runs.last()?.1);
    let fits = |(s, e): (usize, usize), f: Format| is_length(e - s, mm * 4.75, f);
    let a_frame = |run: (usize, usize)| [Format::Mm35, Format::Half, Format::Pano].into_iter().any(|f| fits(run, f));
    // several frames: two runs of a frame's length, or too long for one with dark across it
    let long = (end - start) as f32 > 1.08 * Format::Mm35.length() * mm && !a_frame((start, end));
    let centre = (a + b) / 2;
    let from_centre = |r: &(usize, usize)| ((r.0 + r.1) / 2).abs_diff(centre);
    // a dark part of the scene splits a picture: runs that together are a frame, none of them one
    let joined = (0..runs.len())
        .flat_map(|i| (i + 2..=runs.len()).map(move |j| i..j))
        .filter_map(|r| runs.get(r))
        .filter(|parts| !parts.iter().any(|&r| a_frame(r)))
        .filter_map(|parts| Some((parts.first()?.0, parts.last()?.1)))
        .filter(|&r| fits(r, hint.unwrap_or(Format::Mm35)))
        .min_by_key(from_centre);
    // an end where the light changes at once, as at a picture's edge; not one that fades away
    let sharp = |u: usize| {
        let d = (mm / 2.0).max(1.0) as usize;
        let at = |u: usize| quantile(&column(u), 0.75);
        u > a + d && u + d < b && {
            let (before, after) = (at(u - d), at(u + d));
            before.max(after) > 3.0 * before.min(after)
        }
    };
    // A narrow frame gap can separate a complete half frame from a clipped neighbour.
    let mut frames = runs.iter().copied().filter(|&r| a_frame(r));
    let complete_half = match (hint, frames.next(), frames.next()) {
        (None | Some(Format::Half), Some(half), None) if fits(half, Format::Half) && sharp(half.0) && sharp(half.1) => {
            let separated = runs.iter().copied().zip(runs.iter().copied().skip(1)).any(|(left, right)| {
                let neighbour = if left == half {
                    right
                } else if right == half {
                    left
                } else {
                    return false;
                };
                if neighbour.1 - neighbour.0 >= half.1 - half.0 || (right.0 - left.1) as f32 > 2.5 * mm {
                    return false;
                }
                let gap = column((left.1 + right.0) / 2);
                !gap.is_empty() && quantile(&gap, 0.75) <= level && sharp(left.1) && sharp(right.0)
            });
            separated.then_some(half)
        }
        _ => None,
    };
    let several = joined.is_none() && runs.len() > 1 && (complete_half.is_some() || long || runs.iter().filter(|&&r| a_frame(r)).count() > 1);
    if let Some(run) = joined {
        (start, end) = run;
    } else if several {
        (start, end) = complete_half.or_else(|| runs.iter().copied().min_by_key(from_centre))?;
    }
    // (a picture that fades away at both ends can look like half a frame)
    let kept = a_frame((start, end)) && (hint == Some(Format::Half) || !fits((start, end), Format::Half) || (sharp(start) && sharp(end)));
    // a picture that fades to black: the frame's own length about the middle of the holes in view
    let length = hint.unwrap_or(Format::Mm35).length() * mm;
    if !kept && ((end - start) as f32) < length {
        let holed = |u: usize| {
            [(near, first), (far, second)]
                .iter()
                .any(|&(s, h)| (2..h.inner).any(|t| img.luma.get(win.at(s, u, t, img.w)).is_some_and(|&l| l > 0.4 * light)))
        };
        let lines = win.lines(near, 0.0);
        let (first_hole, last_hole) = (lines.clone().find(|&u| holed(u))?, lines.rev().find(|&u| holed(u))?);
        let middle = if several { (start + end) / 2 } else { (first_hole + last_hole) / 2 } as f32;
        // one sharp end is the picture's: the frame runs from there
        let from = match (sharp(start), sharp(end)) {
            (true, false) => start as f32,
            (false, true) => end as f32 - length,
            _ => middle - length / 2.0,
        };
        // the film ends within a hole's pitch of the last hole in view
        let from_end = (last_hole as f32 + first.pitch).min(b as f32);
        let from = from.min(from_end - length).max((first_hole as f32 - first.pitch).max(a as f32));
        start = from as usize;
        end = (from + length).min(b as f32) as usize;
    }
    let rect = if flat { [start, lo, end, hi] } else { [lo, start, hi, end] };
    // Require some light inside the placed frame, leaving the rim to adjacent frames.
    let window = Window(rect);
    let (across, along) = if flat { (LEFT, TOP) } else { (TOP, LEFT) };
    let has_picture =
        window.lines(along, 0.12).filter(|&u| lit(u)).any(|u| window.lines(across, 0.12).any(|v| luma_at(u, v).is_some_and(|l| l > level)));
    Some(Some(Slide { rect, rows, has_picture }))
}

// ---- more than one frame -----------------------------------------------------------------------

/// Whether two frames show along the window: a band of bare film right across it, at least as wide
/// as the gap between frames, with a good part of a picture on both sides. Which of the frames is
/// meant is a question of their spacing, which is not this detector's to answer.
fn neighbours(dens: &[f32], w: usize, win: Window) -> bool {
    [LEFT, TOP].into_iter().any(|s| {
        let along = win.depth(s);
        let other = if s == LEFT { TOP } else { LEFT };
        // per column (row) of the window: the shares of clear and of exposed cells
        let shares: Vec<(f32, f32)> = (0..along)
            .map(|t| {
                let (mut n, mut clear, mut exposed) = (0.0f32, 0.0f32, 0.0f32);
                for i in win.lines(s, 0.03) {
                    if let Some(&d) = dens.get(win.at(s, i, t, w))
                        && d.is_finite()
                    {
                        n += 1.0;
                        // (looser than the rebate test: uneven light dims a gap at the far end)
                        clear += f32::from(u8::from(d < GAP));
                        exposed += f32::from(u8::from(d > EXPOSED));
                    }
                }
                (clear / n.max(1.0), exposed / n.max(1.0))
            })
            .collect();
        let gap = (win.depth(other).max(along) / 125).max(3);
        let picture = |c: &[(f32, f32)]| c.iter().filter(|x| x.1 > 0.3).count() * 10 >= along;
        let (mut run, mut found) = (0usize, false);
        for (t, x) in shares.iter().enumerate() {
            run = if x.0 >= 0.97 { run + 1 } else { 0 };
            if run >= gap {
                found |= shares.get(..t + 1 - run).is_some_and(picture) && shares.get(t + 1..).is_some_and(picture);
            }
        }
        found
    })
}

// ---- the whole ---------------------------------------------------------------------------------

/// The reading of a scan at one turn.
struct Reading {
    rect: [usize; 4],
    rows: Vec<Option<Holes>>,
    confidence: f32,
    /// What is left of the turn, from the picture's edges.
    lean: f32,
    /// The picture covers the holes: the frame's height says nothing about the format.
    over_holes: bool,
}

fn read(img: &Img, mask: &[bool], light: f32, given_base: Option<[f32; 3]>, hint: Option<Format>) -> Option<Reading> {
    let (w, h) = (img.w, mask.len() / img.w.max(1));
    let (win, holder) = film_window(mask, w, h)?;
    let base = match given_base {
        Some(b) => b,
        // (no rebate in view: the brightest the film gets stands in)
        None => film_base(img, win).unwrap_or_else(|| brightest(img, win)),
    };
    let base_luma = (base[0] + base[1] + base[2]) / 3.0;
    if !(base_luma > 0.0 && base_luma.is_finite()) {
        return None;
    }
    let rows: Vec<Option<Holes>> = (0..4).map(|s| holes(img, win, s, hole_from(base_luma, light))).collect();
    // a scan of a print or a flatbed has neither holder nor holes: not this detector's case
    if rows.iter().all(Option::is_none) && !holder.iter().any(|&h| h) {
        return None;
    }
    let dens = density(img, base);
    if neighbours(&dens, w, win) {
        return None;
    }
    if let Some(rect) = over_holes(img, &dens, win, holder, &rows, hole_from(base_luma, light)) {
        if !has_picture(img, &dens, rect) {
            return None;
        }
        return Some(Reading { rect, rows, confidence: 0.4, lean: 0.0, over_holes: true });
    }
    let sides: Vec<Vec<Edge>> = (0..4).map(|s| edges(&dens, w, win, s, rows.get(s).copied().flatten())).collect();
    let (best, miss) = choose(win, &sides, hint)?;
    // A window edge with mostly rebate inside it can hide a picture edge beyond the search.
    if best.iter().any(|e| e.t == 0 && !e.seen && e.score < -0.5) {
        return None;
    }
    let [x0, y0, x1, y1] = win.0;
    let [l, t, r, b] = best.map(|e| e.t);
    let rect = [x0 + l, y0 + t, x1.saturating_sub(r), y1.saturating_sub(b)];
    let [rx0, ry0, rx1, ry1] = rect;
    if rx1 <= rx0 + 8 || ry1 <= ry0 + 8 || (rx1 - rx0) * (ry1 - ry0) * 25 < w * h || !has_picture(img, &dens, rect) {
        return None;
    }
    let seen = best.iter().filter(|e| e.seen).count();
    let mean = best.iter().map(|e| e.score.clamp(-1.0, 1.0)).sum::<f32>() / 4.0;
    let confidence = (0.35 + 0.1 * seen as f32 + 0.4 * mean - miss).clamp(0.0, 1.0);
    if seen == 0 || confidence < ACCEPT || (hint.is_some() && miss > 0.08) {
        return None;
    }
    // a side's slope runs inward, so the far sides count it backwards
    let leans: Vec<f32> = best
        .iter()
        .enumerate()
        .filter(|(_, e)| e.seen)
        .filter_map(|(s, e)| e.slope.map(|m| if s == LEFT || s == BOTTOM { 1.0 } else { -1.0 } * m.atan().to_degrees()))
        .collect();
    let lean = if leans.len() >= 2 { quantile(&leans, 0.5) } else { 0.0 };
    Some(Reading { rect, rows, confidence, lean, over_holes: false })
}

/// Reads the frame of a `w x h` scan from its border. `given_base` is the film base when known and
/// `hint` the format when stated. Returns a blank verdict when a slide can be placed but its
/// centre has no picture, and `None` when the scan does not show enough to go on.
pub(crate) fn locate(pixels: &[[f32; 3]], w: usize, h: usize, given_base: Option<[f32; 3]>, hint: Option<Format>) -> Option<Result<Found, NoFrame>> {
    let cells = reduce(pixels, w, h, GRID);
    let (w, h) = (cells.w, cells.h);
    let light = quantile(&cells.luma, 0.99);
    if !(light > 0.0 && light.is_finite()) || w < 64 || h < 64 {
        return None;
    }
    let flat = Img::turned(&cells, 0.0);
    // a slide askew: its rows of holes say by how much
    let (whole, rows) = slide_rows(&flat, light);
    // (only a pair of rows can be a slide's)
    let pair = [(TOP, BOTTOM), (LEFT, RIGHT)].iter().any(|&(a, b)| [a, b].iter().all(|&s| rows.get(s).is_some_and(Option::is_some)));
    let turn = pair.then(|| hole_turn(&flat, whole, &rows, 0.4 * light)).flatten();
    let turned = turn.filter(|t| t.abs() > 0.1).map(|t| (t, Img::turned(&cells, t)));
    let found = turned
        .as_ref()
        .and_then(|(t, img)| Some((*t, slide(img, light, given_base, hint, slide_rows(img, light))?)))
        .or_else(|| Some((0.0, slide(&flat, light, given_base, hint, (whole, rows))?)));
    // (the holder is darker still than the dense picture of such a negative)
    let floor = if matches!(found, Some((_, None))) { FILM / 8.0 } else { FILM };
    if let Some((angle, Some(Slide { rect, rows, has_picture }))) = found {
        // A blank slide or one that does not fit has no rebate to be read as a negative.
        if !has_picture {
            return Some(Err(NoFrame::Blank));
        }
        let has_turn = angle != 0.0 || turn.is_some_and(|t| t.abs() <= 0.1);
        return finish(angle, has_turn, Reading { rect, rows, confidence: 0.5, lean: 0.0, over_holes: false }, (w, h), hint).map(Ok);
    }
    let lit = |luma: &[f32]| largest_group(&luma.iter().map(|&l| l > floor * light).collect::<Vec<_>>(), w, h);
    let mask = lit(&cells.luma);
    // (a few holes are under a hundredth of the scan)
    let bright = quantile(&cells.luma, 0.999);
    let (win, holder) = film_window(&mask, w, h)?;
    // (with no side of the holder to go by, as when film fills the scan, the rows of holes)
    let from_holes = || {
        let base = given_base.or_else(|| film_base(&flat, win))?;
        let bright_from = hole_from((base[0] + base[1] + base[2]) / 3.0, bright);
        let rows: Vec<Option<Holes>> = (0..4).map(|s| holes(&flat, win, s, bright_from)).collect();
        hole_turn(&flat, win, &rows, bright_from)
    };
    let turn = window_angle(&mask, w, h, win, holder).or_else(from_holes);
    let mut angle = turn.unwrap_or(0.0);
    let at = |angle: f32| {
        let img = Img::turned(&cells, angle);
        let mask = lit(&img.luma);
        read(&img, &mask, bright, given_base, hint)
    };
    let mut reading = at(angle)?;
    // the film can sit askew in the holder: the picture's own edges have the last word
    if reading.lean.abs() > 0.08 {
        let turned = (angle + reading.lean).clamp(-crate::frame::MAX_ANGLE, crate::frame::MAX_ANGLE);
        if let Some(again) = at(turned) {
            (angle, reading) = (turned, again);
        }
    }
    finish(angle, turn.is_some(), reading, (w, h), hint).map(Ok)
}

fn finish(angle: f32, has_turn: bool, reading: Reading, (w, h): (usize, usize), hint: Option<Format>) -> Option<Found> {
    let Reading { rect: [x0, y0, x1, y1], rows, confidence, over_holes, .. } = reading;
    let (width, height) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let measured = [TOP, BOTTOM, LEFT, RIGHT].into_iter().find_map(|s| {
        let holes = rows.get(s).copied().flatten()?;
        let (along, across) = if s == TOP || s == BOTTOM { (width, height) } else { (height, width) };
        Some((along, across, holes.pitch))
    });
    // The pitch gives millimetres, so the length along the holes tells what the shape cannot.
    let fits_length = |f| measured.is_some_and(|(along, _, pitch)| is_length(along, pitch, f));
    if let Some(hint) = hint {
        // For a picture over the holes the height is the film's, not the frame's.
        if measured.is_some() == hint.is_120()
            || (measured.is_some() && !fits_length(hint))
            || (!over_holes && shape_miss(width as f32, height as f32, Some(hint)) > 0.08)
        {
            return None;
        }
    }
    let mut formats = Format::of(false).iter().copied().filter(|&f| fits_length(f));
    let pitch_mismatch = !over_holes && measured.is_some() && formats.clone().next().is_none();
    let format = hint.or_else(|| {
        let (along, across, _) = measured.filter(|_| !over_holes)?;
        let r = along as f32 / across.max(1) as f32;
        formats.find(|f| (r / (f.length() / BAND_35)).ln().abs() < 0.08)
    });
    let (wf, hf) = (w as f32, h as f32);
    let rect = [x0 as f32 / wf, y0 as f32 / hf, x1 as f32 / wf, y1 as f32 / hf];
    let confidence = MIN_CONFIDENCE + (confidence - ACCEPT).max(0.0) / (1.0 - ACCEPT) * (1.0 - MIN_CONFIDENCE);
    Some(Found { angle, rect, format, confidence, holes: measured.is_some(), has_turn, pitch_mismatch })
}

/// Whether at least 5 % of the middle of the frame is exposed. The rim is left out: slivers of the
/// frames beside a blank one are not its picture.
fn has_picture(img: &Img, dens: &[f32], [x0, y0, x1, y1]: [usize; 4]) -> bool {
    let (rim_x, rim_y) = ((x1 - x0) * 12 / 100, (y1 - y0) * 12 / 100);
    let (mut total, mut exposed) = (0usize, 0usize);
    for y in y0 + rim_y..y1.saturating_sub(rim_y) {
        for x in x0 + rim_x..x1.saturating_sub(rim_x) {
            if let Some(&d) = dens.get(y * img.w + x)
                && d.is_finite()
            {
                total += 1;
                exposed += usize::from(d > CLEAR);
            }
        }
    }
    total > 0 && exposed * 20 >= total
}

#[cfg(test)]
mod tests {
    use super::{Found, NoFrame};
    use crate::frame::{Format, Method, find_frame};

    fn locate(scan: &[[f32; 3]], w: usize, h: usize, base: Option<[f32; 3]>, hint: Option<Format>) -> Option<Found> {
        super::locate(scan, w, h, base, hint).and_then(Result::ok)
    }

    const W: usize = 600;
    const H: usize = 400;
    const BASE: [f32; 3] = [0.8, 0.45, 0.2];
    const HOLE: [f32; 3] = [1.5, 1.3, 1.2];
    /// The part of the scan the holder leaves open.
    const WINDOW: [f32; 4] = [0.08, 0.05, 0.92, 0.95];
    const FRAME: [f32; 4] = [0.11, 0.09, 0.89, 0.91];

    fn inside(r: [f32; 4], u: f32, v: f32) -> bool {
        u >= r[0] && u < r[2] && v >= r[1] && v < r[3]
    }

    /// A textured negative: always denser than the base.
    fn picture(u: f32, v: f32) -> [f32; 3] {
        let t = 0.5 + 0.25 * ((u * 23.0).sin() + (v * 31.0 + u * 7.0).cos());
        BASE.map(|b| b * (0.25 + 0.4 * t))
    }

    fn render(sample: impl Fn(usize, f32, f32) -> [f32; 3]) -> Vec<[f32; 3]> {
        (0..W * H)
            .map(|i| {
                let (x, y) = (i % W, i / W);
                let noise = ((x * 7919 + y * 104_729) % 101) as f32 / 50.0 - 1.0;
                sample(x, (x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32).map(|c| c + 0.003 * noise)
            })
            .collect()
    }

    /// Film in a holder, with a picture in `frame`.
    fn negative(window: [f32; 4], frame: [f32; 4]) -> Vec<[f32; 3]> {
        render(|_, u, v| {
            if inside(frame, u, v) {
                picture(u, v)
            } else if inside(window, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        })
    }

    /// A scan of film lying `angle` degrees askew: `sample` is given the straightened position.
    fn turned(angle: f32, sample: impl Fn(usize, f32, f32) -> [f32; 3]) -> Vec<[f32; 3]> {
        let (sin, cos) = angle.to_radians().sin_cos();
        render(|x, _, v| {
            let y = (v * H as f32) as usize;
            let (dx, dy) = (x as f32 + 0.5 - W as f32 / 2.0, y as f32 + 0.5 - H as f32 / 2.0);
            let (u, v) = ((dx * cos - dy * sin) / W as f32 + 0.5, (dx * sin + dy * cos) / H as f32 + 0.5);
            sample((u * W as f32).max(0.0) as usize, u, v)
        })
    }

    fn assert_finds(scan: &[[f32; 3]], truth: [f32; 4]) {
        let found = locate(scan, W, H, None, None).expect("a frame");
        let miss = (0..4).map(|i| (found.rect[i] - truth[i]).abs()).fold(0.0, f32::max);
        assert!(miss < 0.02, "{found:?} against {truth:?}");
    }

    #[test]
    fn a_window_holder_that_hides_the_films_edges_does_not_set_the_frame() {
        assert_finds(&negative(WINDOW, FRAME), FRAME);
    }

    #[test]
    fn a_picture_that_ends_at_the_holder_on_one_side_is_found() {
        let frame = [WINDOW[0], FRAME[1], FRAME[2], FRAME[3]];
        assert_finds(&negative(WINDOW, frame), frame);
    }

    /// The film fills the scan and the scan's bottom edge cuts the row of holes.
    #[test]
    fn a_tight_scan_with_a_cut_row_of_holes_stops_at_the_picture() {
        let frame = [0.015, 0.02, 0.985, 0.87];
        let scan = render(|x, u, v| {
            if inside(frame, u, v) {
                picture(u, v)
            } else if v >= 0.93 && x % 41 < 22 {
                HOLE
            } else {
                BASE
            }
        });
        assert_finds(&scan, frame);
    }

    #[test]
    fn a_strong_line_in_the_scene_does_not_take_a_weak_edges_place() {
        let scan = render(|_, u, v| {
            if inside(FRAME, u, v) {
                if u < 0.18 { BASE.map(|b| b * 0.7) } else { picture(u, v).map(|c| c * 0.6) }
            } else if inside(WINDOW, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert_finds(&scan, FRAME);
    }

    /// The next frame starts inside the window, past the gap.
    #[test]
    fn a_sliver_of_the_next_frame_does_not_take_the_frame_to_the_window_edge() {
        let frame = [FRAME[0], FRAME[1], 0.82, FRAME[3]];
        let scan = render(|_, u, v| {
            if inside(frame, u, v) || inside([0.86, FRAME[1], WINDOW[2], FRAME[3]], u, v) {
                picture(u, v)
            } else if inside(WINDOW, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert_finds(&scan, frame);
    }

    /// Clear film: the holes are clipped and less than 1.4 times as bright as the film.
    #[test]
    fn holes_barely_brighter_than_the_film_are_seen() {
        let frame = [0.015, 0.02, 0.985, 0.87];
        let scan = render(|x, u, v| {
            if inside(frame, u, v) {
                picture(u, v)
            } else if v >= 0.93 && x % 41 < 22 {
                [1.0; 3]
            } else {
                [0.8; 3]
            }
        });
        assert_finds(&scan, frame);
    }

    /// A slide with a picture in each of `frames`, between two rows of holes.
    fn slide_sample(x: usize, u: f32, v: f32, frames: &[[f32; 4]]) -> [f32; 3] {
        let holes = (0.09..0.20).contains(&v) || (0.80..0.91).contains(&v);
        if frames.iter().any(|&f| inside(f, u, v)) {
            let t = 0.5 + 0.25 * ((u * 23.0).sin() + (v * 31.0 + u * 7.0).cos());
            [1.0, 0.8, 0.6].map(|c| c * (0.1 + 0.3 * t))
        } else if holes && (0.05..0.95).contains(&u) && x % 41 < 22 {
            [1.0; 3]
        } else if inside([0.05, 0.07, 0.95, 0.93], u, v) {
            [0.004; 3]
        } else {
            [0.002; 3]
        }
    }

    /// 36 x 24 mm at the holes' scale.
    const SLIDE: [f32; 4] = [0.24, 0.24, 0.76, 0.76];

    /// A slide's film is as dark as the holder: only the picture and the holes are lit.
    #[test]
    fn a_slide_is_placed_between_its_holes() {
        assert_finds(&render(|x, u, v| slide_sample(x, u, v, &[SLIDE])), SLIDE);
    }

    #[test]
    fn a_slide_askew_is_straightened_by_its_holes() {
        let found = locate(&turned(3.0, |x, u, v| slide_sample(x, u, v, &[SLIDE])), W, H, None, None).expect("a frame");
        assert!((found.angle - 3.0).abs() < 0.5, "{found:?}");
        assert!((0..4).all(|i| (found.rect[i] - SLIDE[i]).abs() < 0.02), "{found:?}");
    }

    #[test]
    fn a_half_frame_slide_keeps_its_length_and_one_of_two_is_chosen() {
        let half = [0.37, 0.24, 0.63, 0.76];
        assert_finds(&render(|x, u, v| slide_sample(x, u, v, &[half])), half);
        let two = [[0.14, 0.24, 0.40, 0.76], [0.44, 0.24, 0.70, 0.76]];
        assert_finds(&render(|x, u, v| slide_sample(x, u, v, &two)), two[1]);
        for clipped in [[[0.05, 0.24, 0.28, 0.76], [0.31, 0.24, 0.57, 0.76]], [[0.42, 0.24, 0.65, 0.76], [0.68, 0.24, 0.94, 0.76]]] {
            let scan = render(|x, u, v| slide_sample(x, u, v, &clipped));
            for method in [Method::Holder, Method::Auto] {
                let found = find_frame(&scan, W, H, None, 0.0, None, method).expect("a frame");
                assert_eq!(found.format, Some(Format::Half), "{method:?}: {found:?}");
                assert!((0..4).all(|i| (found.rect[i] - clipped[1][i]).abs() < 0.02), "{method:?}: {found:?}");
            }
        }
    }

    #[test]
    fn a_blank_slide_with_a_sliver_of_its_neighbour_is_declined() {
        for end in [0.14, 0.21] {
            let scan = render(|x, u, v| slide_sample(x, u, v, &[[0.06, 0.24, end, 0.76]]));
            assert!(matches!(super::locate(&scan, W, H, None, None), Some(Err(NoFrame::Blank))));
            for method in [Method::Holder, Method::Auto] {
                assert_eq!(find_frame(&scan, W, H, None, 0.0, None, method), Err(NoFrame::Blank), "{end} {method:?}");
            }
        }
    }

    /// A 36 x 24 mm slide at `frame` whose light falls off to black from `peak` towards the sides
    /// named by `left` and `right`.
    fn fading_slide(frame: [f32; 4], left: bool, right: bool) -> Vec<[f32; 3]> {
        render(|x, u, v| {
            if !inside(frame, u, v) {
                return slide_sample(x, u, v, &[]);
            }
            let out = (u - (frame[0] + frame[2]) / 2.0) / 0.26;
            let fade = if (out < 0.0 && left) || (out > 0.0 && right) { (1.0 - out.abs()).max(0.0).powi(6) } else { 1.0 };
            [1.0, 0.8, 0.6].map(|c| c * (0.004 + 0.3 * fade))
        })
    }

    /// What shows of a picture that fades out can be as long as half a frame.
    #[test]
    fn a_slide_fading_to_black_is_not_cut_to_what_shows() {
        assert_finds(&fading_slide(SLIDE, true, true), SLIDE);
        // with one end in view the frame runs from there, not from the middle of the holes
        let frame = [0.14, 0.24, 0.66, 0.76];
        assert_finds(&fading_slide(frame, false, true), frame);
    }

    /// Dark across the scene parts the picture, and a sliver of the frame before makes all of it
    /// too long for one.
    #[test]
    fn a_dark_part_of_a_slides_scene_does_not_end_the_frame() {
        let frames = [[0.12, 0.24, 0.19, 0.76], [0.24, 0.24, 0.62, 0.76], [0.66, 0.24, 0.76, 0.76]];
        assert_finds(&render(|x, u, v| slide_sample(x, u, v, &frames)), SLIDE);
    }

    #[test]
    fn bare_light_past_the_end_of_a_slide_is_not_picture() {
        let scan = render(|x, u, v| if inside([0.77, 0.07, 0.795, 0.93], u, v) { [1.0; 3] } else { slide_sample(x, u, v, &[SLIDE]) });
        assert_finds(&scan, SLIDE);
    }

    #[test]
    fn a_white_part_of_a_slides_picture_is_not_bare_light() {
        let half = [0.37, 0.24, 0.63, 0.76];
        let scan = render(|x, u, v| {
            if inside([0.37, 0.24, 0.45, 0.76], u, v) {
                [1.0; 3]
            } else if inside(half, u, v) {
                [0.25; 3]
            } else {
                slide_sample(x, u, v, &[])
            }
        });
        assert_finds(&scan, half);
    }

    /// The film ends unevenly, with bare light behind it: lines that are part film, part light.
    #[test]
    fn an_uneven_film_end_is_not_taken_for_picture() {
        let scan =
            render(
                |x, u, v| {
                    if (0.07..0.93).contains(&v) && (u >= 0.795 || (u >= 0.765 && v < 0.55)) { [1.0; 3] } else { slide_sample(x, u, v, &[SLIDE]) }
                },
            );
        assert_finds(&scan, SLIDE);
    }

    #[test]
    fn a_film_end_that_misses_the_picture_does_not_cut_it() {
        let half = [0.37, 0.24, 0.63, 0.76];
        let scan = render(|x, u, v| {
            if (0.07..0.93).contains(&v) && u >= 0.53 + 4.0 * (v - 0.20) {
                [1.0; 3]
            } else if inside(half, u, v) {
                [0.25; 3]
            } else {
                slide_sample(x, u, v, &[])
            }
        });
        assert_finds(&scan, half);
    }

    #[test]
    fn a_stated_format_a_slide_does_not_have_is_declined() {
        let scan = render(|x, u, v| slide_sample(x, u, v, &[SLIDE]));
        assert!(locate(&scan, W, H, None, Some(Format::Mm35)).is_some());
        assert!(locate(&scan, W, H, None, Some(Format::Pano)).is_none());
        // A 34 mm run still fits a standard frame, although its aspect alone can also fit Half.
        let short = [0.255, 0.24, 0.745, 0.76];
        let scan = render(|x, u, v| slide_sample(x, u, v, &[short]));
        assert!(locate(&scan, W, H, None, Some(Format::Mm35)).is_some());
        assert!(locate(&scan, W, H, None, Some(Format::Half)).is_none());
    }

    #[test]
    fn film_filling_the_scan_is_straightened_by_its_holes() {
        let frame = [0.06, 0.16, 0.94, 0.84];
        let scan = turned(3.0, |x, u, v| {
            if inside(frame, u, v) {
                picture(u, v)
            } else if ((0.03..0.10).contains(&v) || (0.90..0.97).contains(&v)) && x % 41 < 22 {
                HOLE
            } else {
                BASE
            }
        });
        let found = locate(&scan, W, H, None, None).expect("a frame");
        assert!((found.angle - 3.0).abs() < 0.5, "{found:?}");
        assert!((0..4).all(|i| (found.rect[i] - frame[i]).abs() < 0.02), "{found:?}");
    }

    /// 33 x 24 mm has about the shape of half a frame: the holes say it is far longer than one.
    #[test]
    fn a_stated_format_is_checked_by_its_length_along_the_holes() {
        let (hw, hh) = (33.0 * 41.0 / 4.75 / W as f32 / 2.0, 24.0 * 41.0 / 4.75 / H as f32 / 2.0);
        let scan = render(|x, u, v| {
            if ((0.14..0.225).contains(&v) || (0.775..0.86).contains(&v)) && (0.05..0.95).contains(&u) && x % 41 < 22 {
                HOLE
            } else if inside([0.5 - hw, 0.5 - hh, 0.5 + hw, 0.5 + hh], u, v) {
                picture(u, v)
            } else if inside([0.05, 0.12, 0.95, 0.88], u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert!(locate(&scan, W, H, None, None).is_some());
        assert!(locate(&scan, W, H, None, Some(Format::Half)).is_none());
    }

    /// Only the ends of the neighbouring frames show: they are not the blank frame's picture.
    #[test]
    fn a_blank_frame_between_slivers_of_its_neighbours_is_not_cropped() {
        let window = [0.04, 0.08, 0.96, 0.92];
        let scan = render(|_, u, v| {
            if inside([0.04, 0.12, 0.10, 0.88], u, v) || inside([0.90, 0.12, 0.96, 0.88], u, v) {
                picture(u, v)
            } else if inside(window, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert!(locate(&scan, W, H, None, None).is_none());
    }

    /// Film between holder edges with rows of holes, exposed over them in each of `frames`.
    fn over_holes(frames: &[[f32; 4]]) -> Vec<[f32; 3]> {
        render(|x, u, v| {
            if ((0.12..0.20).contains(&v) || (0.80..0.88).contains(&v)) && x % 41 < 22 {
                HOLE
            } else if frames.iter().any(|&f| inside(f, u, v)) {
                picture(u, v)
            } else if (0.1..0.9).contains(&v) {
                BASE
            } else {
                [0.002; 3]
            }
        })
    }

    #[test]
    fn a_picture_over_part_of_the_holes_does_not_take_the_whole_window() {
        let found = locate(&over_holes(&[[0.05, 0.11, 0.75, 0.89]]), W, H, None, None).expect("a frame");
        assert!(found.rect[2] < 0.77, "{found:?}");
        // two frames are left to the strip reader, exposed over their holes or not
        assert!(locate(&over_holes(&[[0.0, 0.11, 0.45, 0.89], [0.55, 0.11, 1.0, 0.89]]), W, H, None, None).is_none());
    }

    #[test]
    fn film_exposed_only_beside_the_holes_has_no_picture() {
        let scan = over_holes(&[[0.0, 0.1, 1.0, 0.19], [0.0, 0.81, 1.0, 0.9]]);
        assert!(locate(&scan, W, H, None, None).is_none());
    }

    /// A deep shadow leaves one row of holes thin along a part of the frame.
    #[test]
    fn a_shadow_beside_one_row_of_holes_does_not_cut_a_picture_over_them() {
        let mut scan = over_holes(&[[0.0, 0.11, 1.0, 0.89]]);
        let shadow = over_holes(&[]);
        for (i, (cell, bare)) in scan.iter_mut().zip(shadow).enumerate() {
            let (u, v) = ((i % W) as f32 / W as f32, (i / W) as f32 / H as f32);
            if inside([0.545, 0.79, 0.59, 0.9], u, v) || inside([0.68, 0.79, 0.77, 0.9], u, v) {
                *cell = bare;
            }
        }
        let found = locate(&scan, W, H, None, None).expect("a frame");
        assert!(found.rect[3] - found.rect[1] > 0.75 && found.rect[2] - found.rect[0] > 0.9, "{found:?}");
    }

    /// A colour negative so dense that its picture is as dark as a slide's rebate, exposed over the
    /// holes: it keeps the colour of its mask, so it is not cut to a slide's 24 mm.
    #[test]
    fn a_dense_negative_over_its_holes_keeps_the_films_height() {
        let scan = render(|x, u, v| {
            if ((0.12..0.20).contains(&v) || (0.80..0.88).contains(&v)) && x % 41 < 16 {
                [1.0; 3]
            } else if (0.12..0.88).contains(&v) {
                picture(u, v).map(|c| c * 0.1)
            } else if (0.1..0.9).contains(&v) {
                BASE.map(|b| b * 0.2)
            } else {
                [0.0004; 3]
            }
        });
        let found = locate(&scan, W, H, None, None).expect("a frame");
        assert!(found.rect[3] - found.rect[1] > 0.75 && found.rect[2] - found.rect[0] > 0.9, "{found:?}");
    }

    /// Without the mask's colour a dense negative over its holes looks like a slide, unless the picked
    /// film base says that the film beside the holes is exposed.
    #[test]
    fn a_picked_film_base_keeps_a_dense_black_and_white_negative_from_being_a_slide() {
        let base = [0.48333335; 3];
        let scan = render(|x, u, v| {
            if ((0.12..0.20).contains(&v) || (0.80..0.88).contains(&v)) && x % 41 < 16 {
                [1.0; 3]
            } else if (0.12..0.88).contains(&v) {
                let [r, g, b] = picture(u, v);
                [(r + g + b) / 3.0 * 0.1; 3]
            } else if (0.1..0.9).contains(&v) {
                base.map(|b| b * 0.2)
            } else {
                [0.0004; 3]
            }
        });
        let found = locate(&scan, W, H, Some(base.map(|b| b * 0.2)), None);
        assert!(found.is_none_or(|f| f.rect[3] - f.rect[1] > 0.75), "{found:?}");
    }

    /// A flat sky along one side is darker than the rebate on another: the coloured band is the film.
    #[test]
    fn a_flat_sky_is_not_taken_for_the_film_base() {
        let frame = [0.08, 0.05, 0.92, 0.85];
        let scan = render(|_, u, v| {
            if inside([0.08, 0.05, 0.92, 0.2], u, v) {
                BASE.map(|b| b * 0.35)
            } else if inside(frame, u, v) {
                picture(u, v)
            } else if inside(WINDOW, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert_finds(&scan, frame);
        // The same scan on black-and-white film: the bare strip below the picture is neutral too.
        let mono: Vec<_> = scan.iter().map(|p| [p[1]; 3]).collect();
        assert_finds(&mono, frame);
        // Even a darker foreground does not turn the whole band of sky into a rebate.
        for bottom in [0.85, 0.75] {
            let frame = [0.08, 0.05, 0.92, bottom];
            let dense = render(|_, u, v| {
                if inside(frame, u, v) && v >= 0.2 {
                    [picture(u, v)[1] * 0.35; 3]
                } else if inside(frame, u, v) {
                    [BASE[1] * 0.35; 3]
                } else if inside(WINDOW, u, v) {
                    [BASE[1]; 3]
                } else {
                    [0.002; 3]
                }
            });
            assert_finds(&dense, frame);
            // The sample scale does not say whether the brightest band is bare light.
            let scaled: Vec<_> = dense.iter().map(|p| p.map(|v| v * 3.0)).collect();
            assert_finds(&scaled, frame);
        }
    }

    /// The rebate shows along one side only, the picture flat and dense along the other three.
    #[test]
    fn a_dense_picture_on_three_sides_is_not_taken_for_the_film_base() {
        let frame = [0.08, 0.05, 0.92, 0.85];
        let scan = render(|_, u, v| {
            if inside(frame, u, v) {
                BASE.map(|b| b * 0.35)
            } else if inside(WINDOW, u, v) {
                BASE
            } else {
                [0.002; 3]
            }
        });
        assert_finds(&scan, frame);
    }

    #[test]
    fn bare_light_opposite_a_single_strip_of_black_and_white_film() {
        let check = |top, bottom, light, image: fn(f32, f32) -> f32| {
            let frame = [0.08, top, 0.92, bottom];
            let scan = render(|_, u, v| {
                if !inside(WINDOW, u, v) {
                    [0.002; 3]
                } else if v < frame[1] {
                    [light; 3]
                } else if inside(frame, u, v) {
                    [image(u, v); 3]
                } else {
                    [0.4; 3]
                }
            });
            assert_finds(&scan, frame);
        };
        let textured = |u, v| picture(u, v)[1] * 0.4 / BASE[1];
        check(0.15, 0.85, 1.0, textured);
        // Either strip can extend past the rim searched for flat bands.
        check(0.15, 0.78, 1.0, textured);
        check(0.15, 0.78, 0.9, textured);
        check(0.25, 0.85, 1.0, textured);
        check(0.25, 0.78, 0.9, textured);
        // A flat picture reaches both sides. The brighter strip is still the film base.
        check(0.15, 0.85, 1.0, |_, _| 0.3);
        // A deep shadow is nearly clear on the negative.
        check(0.15, 0.85, 1.0, |u, v| if inside([0.30, 0.45, 0.70, 0.60], u, v) { 0.37 } else { picture(u, v)[1] * 0.4 / BASE[1] });
    }

    #[test]
    fn tinted_bare_light_beside_the_film_does_not_set_the_base() {
        let frame = [0.2, 0.1, 0.89, 0.9];
        let scan = render(|_, u, v| {
            let rgb = if inside([0.08, 0.05, 0.16, 0.95], u, v) {
                [1.5; 3]
            } else if inside(frame, u, v) {
                BASE.map(|b| b * 0.25)
            } else if inside(WINDOW, u, v) {
                BASE
            } else {
                [0.002; 3]
            };
            let [r, g, b] = rgb;
            [r / 1.5, g * 0.7 / 1.5, b * 0.4 / 1.5]
        });
        assert_finds(&scan, frame);
    }
}
