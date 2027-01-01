//! What a scan shows beside the picture: the film holder or a mask, and with it the rebate, the sprocket holes and the
//! bare light. [`crate::measure`] would take them for the scene. The holder is opaque, so it reads as the densest tone
//! and sets white; the light is brighter than the film base and sets black.
//!
//! [`film_window`] reads the scan reduced to cells. The holder is an area that reaches along a whole side of the scan and
//! lets less light through than film does. A picture has dense areas too: a lamp or the sun is not as long as a side,
//! and a sky lets more light through. What the holder leaves free is the window. The rebate and the holes of 35 mm film
//! take [`REBATE`] of the window on each side, and are left out with it. A scan cropped inside the holder can still show the
//! holes: they are bare light at one pitch along a side, and what is past them is left out.

use crate::frame::{morph, quantile};
use crate::{FILM_DENSITY, GREEN};

/// The density, over the brightest light of the scan, past which an area along the scan's side belongs to the holder once a
/// part of the holder is past [`FILM_DENSITY`]: stray light and the edge's shadow lift the rest of it.
const HOLDER_DENSITY: f32 = 1.5;

/// The holder covers at least this share of one side of the scan.
const SIDE: f32 = 0.9;

/// The share of the film's width beyond the picture on each side: 35 mm film is 35 mm wide and the picture on it 24.
const REBATE: f64 = (35.0 - 24.0) / 2.0 / 35.0;

/// Cells around the holder left out with it: its blurred edge.
const EDGE: usize = 2;

/// Fewer cells than this on a side show no holder.
const MIN_CELLS: usize = 16;

/// A window with less than one in this many of the scan's cells to measure is no picture.
const MIN_AREA: usize = 20;

/// The part of a scan to measure, in the cells it was found in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub cols: core::ops::Range<usize>,
    pub rows: core::ops::Range<usize>,
    w: usize,
    opaque: Vec<bool>,
}

impl Window {
    /// Whether the holder, or its blurred edge, is on the cell at column `x` and row `y`.
    pub fn is_holder(&self, x: usize, y: usize) -> bool {
        self.opaque.get(y * self.w + x).copied().unwrap_or(true)
    }
}

/// The part of a scan to measure when it shows more than the picture inside `border` of each edge (a fraction, 0 to 0.45).
/// `cells` are the scan's `w x h` means in linear light, 0 to 1. `None` when nothing beside the picture is found there:
/// neither the holder past the border or with a density range over [`FILM_DENSITY`] inside it, nor sprocket holes.
pub fn film_window(cells: &[[f32; 3]], w: usize, h: usize, border: f64) -> Option<Window> {
    if w < MIN_CELLS || h < MIN_CELLS || cells.len() != w * h {
        return None;
    }
    let holder = holder(cells, w, h);
    let mut opaque = holder.clone();
    for _ in 0..EDGE {
        opaque = morph(&opaque, w, h, false);
    }
    let inside = |i: usize| {
        let edge = |n: usize| (n as f64 * border) as usize;
        let (x, y) = (i % w, i / w);
        (edge(w)..w - edge(w)).contains(&x) && (edge(h)..h - edge(h)).contains(&y)
    };
    let reaches = opaque.iter().enumerate().any(|(i, &o)| o && inside(i));
    // (density alone is no sign of a holder: a dense subject has it too)
    let shown = holder.contains(&true);
    if !reaches && !(shown && past_film(cells.iter().enumerate().filter(|(i, _)| inside(*i)).map(|(_, c)| c[GREEN]))) {
        return past_holes(cells, w, h, border);
    }
    let free = |i: usize| usize::from(!holder.get(i).copied().unwrap_or(true));
    let cols = inset((0..w).map(|x| (0..h).map(|y| free(y * w + x)).sum()), border.max(REBATE))?;
    let rows = inset((0..h).map(|y| (0..w).map(|x| free(y * w + x)).sum()), border.max(REBATE))?;
    let window = Window { cols, rows, w, opaque };
    let left = window.rows.clone().flat_map(|y| window.cols.clone().map(move |x| (x, y))).filter(|&(x, y)| !window.is_holder(x, y)).count();
    (left * MIN_AREA > w * h).then_some(window)
}

/// The part of a scan with no holder in view that its rows of sprocket holes leave, less `border` of it on each side.
/// `None` when it shows none past the border.
fn past_holes(cells: &[[f32; 3]], w: usize, h: usize, border: f64) -> Option<Window> {
    let [left, top, right, bottom] = crate::strip::holes_take(cells, w, h);
    let reach = |n: usize, side: usize| n as f64 > side as f64 * border;
    if !reach(left.max(right), w) && !reach(top.max(bottom), h) {
        return None;
    }
    let run = |low: usize, high: usize, side: usize| {
        let free = (0..side).map(|i| usize::from((low..side.saturating_sub(high)).contains(&i)));
        inset(free, border)
    };
    Some(Window { cols: run(left, right, w)?, rows: run(top, bottom, h)?, w, opaque: vec![false; cells.len()] })
}

/// The cells of the holder: the connected areas past [`HOLDER_DENSITY`] that cover one side of the scan, if a cell of
/// them is past [`FILM_DENSITY`].
fn holder(cells: &[[f32; 3]], w: usize, h: usize) -> Vec<bool> {
    let luma: Vec<f32> = cells.iter().map(|c| (c[0] + c[1] + c[2]) / 3.0).collect();
    let light = quantile(&luma, 0.99);
    let past = |i: usize, density: f32| luma.get(i).is_some_and(|&l| l < light * libm::exp10f(-density));
    let mut holder = vec![false; luma.len()];
    let mut seen = vec![false; luma.len()];
    let mut opaque = false;
    // (an area that covers a side has a cell on it)
    let on_a_side = (0..w).flat_map(|x| [x, (h - 1) * w + x]).chain((0..h).flat_map(|y| [y * w, y * w + w - 1]));
    for start in on_a_side {
        let mut area = Vec::new();
        // (cells on the top, bottom, left and right side)
        let mut on = [0usize; 4];
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            match seen.get_mut(i) {
                Some(s) if !*s && past(i, HOLDER_DENSITY) => *s = true,
                _ => continue,
            }
            area.push(i);
            let (x, y) = (i % w, i / w);
            for (n, at) in on.iter_mut().zip([y == 0, y + 1 == h, x == 0, x + 1 == w]) {
                *n += usize::from(at);
            }
            let next = [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)];
            stack.extend(next.into_iter().flatten());
        }
        if on.iter().zip([w, w, h, h]).any(|(&n, side)| n as f32 >= SIDE * side as f32) {
            opaque |= area.iter().any(|&i| past(i, FILM_DENSITY));
            for i in area {
                if let Some(v) = holder.get_mut(i) {
                    *v = true;
                }
            }
        }
    }
    if opaque { holder } else { vec![false; luma.len()] }
}

/// Whether the light through the scan spans more density than film has, between the shares the measurement's black and
/// white points leave out.
fn past_film(light: impl Iterator<Item = f32>) -> bool {
    let o = crate::MeasureOptions::default();
    let light: Vec<f32> = light.collect();
    let (white, black) = (quantile(&light, o.white_clip), quantile(&light, 1.0 - o.black_clip));
    white < black * libm::exp10f(-FILM_DENSITY)
}

/// The run of columns (or rows) that `free`, the cells of each the holder leaves, gives the window: from the first to the
/// last that is at least half as free as the freest, less `share` of it on each side.
fn inset(free: impl Iterator<Item = usize>, share: f64) -> Option<core::ops::Range<usize>> {
    let free: Vec<usize> = free.collect();
    let most = free.iter().copied().max().filter(|&m| m > 0)?;
    let first = free.iter().position(|&n| 2 * n >= most)?;
    let end = free.iter().rposition(|&n| 2 * n >= most)? + 1;
    let off = libm::round((end - first) as f64 * share) as usize;
    let run = first + off..end.saturating_sub(off);
    (!run.is_empty()).then_some(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 35 mm film at 5 cells per mm with no holder in view: a base a third as bright as the light, a picture that spans `density`, and holes along
    /// the sides `holes` says (top, bottom).
    fn film(density: f32, holes: [bool; 2]) -> (Vec<[f32; 3]>, usize, usize) {
        let (w, h) = (270, 177);
        let cell = |x: usize, y: usize| {
            let (edge, shown) = if y < h / 2 { (y, holes[0]) } else { (h - 1 - y, holes[1]) };
            match edge {
                10..24 if shown && x % 24 < 10 => 1.0,
                0..28 if shown => 0.33,
                _ => 0.33 * libm::exp10f(-density * x as f32 / (w - 1) as f32),
            }
        };
        ((0..w * h).map(|i| [cell(i % w, i / w); 3]).collect(), w, h)
    }

    /// Sprocket holes inside the crop are left out whatever density the picture has, on the sides that show them and
    /// whichever way the film lies.
    #[test]
    fn sprocket_holes_are_left_out_without_a_holder() {
        for density in [1.2, 1.8] {
            for holes in [[true, true], [true, false], [false, true]] {
                let (cells, w, h) = film(density, holes);
                let turned: Vec<[f32; 3]> = (0..w * h).map(|i| cells[(i % h) * w + i / h]).collect();
                let lying = film_window(&cells, w, h, 0.08).expect("holes").rows;
                let standing = film_window(&turned, h, w, 0.08).expect("holes").cols;
                for run in [lying, standing] {
                    assert!((!holes[0] || run.start >= 24) && (!holes[1] || run.end <= h - 24), "{density} {holes:?} {run:?}");
                }
            }
        }
    }

    /// A picture's own pattern is part of it: a row of lights no brighter than the rest, or one away from the side.
    #[test]
    fn a_pattern_in_the_picture_is_measured() {
        let (plain, w, h) = film(1.2, [false, false]);
        assert_eq!(film_window(&plain, w, h, 0.08), None);
        let with = |rows: core::ops::Range<usize>, light: f32| -> Vec<[f32; 3]> {
            plain.iter().enumerate().map(|(i, c)| if rows.contains(&(i / w)) && i % w % 24 < 10 { [light; 3] } else { *c }).collect()
        };
        assert_eq!(film_window(&with(10..25, 0.33), w, h, 0.08), None);
        assert_eq!(film_window(&with(80..95, 1.0), w, h, 0.08), None);
    }

    /// A subject denser than film near a side is the picture's white, not a holder.
    #[test]
    fn a_dense_subject_near_a_side_is_measured() {
        let (w, h) = (300, 200);
        let cell = |x: usize, y: usize| if (33..43).contains(&x) && (50..150).contains(&y) { 0.002 } else { 0.2 + 0.4 * y as f32 / h as f32 };
        let scan: Vec<[f32; 3]> = (0..w * h).map(|i| [cell(i % w, i / w); 3]).collect();
        assert_eq!(film_window(&scan, w, h, 0.08), None);
    }
}
