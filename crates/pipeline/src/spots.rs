//! Remove / Heal / Clone spots, rendered at output resolution in scene-linear light.
//!
//! - **Clone** copies the source patch with a feathered edge.
//! - **Heal** copies the source's *detail* and keeps the target's *tone*. How depends on the photo's
//!   process ([`HealMethod`]): from V14 the patch is pinned to the photo on the spot's edge by a membrane
//!   fill of the log ratio, with the source's fine detail matched to its surroundings ([`pinned`]);
//!   before V14 it is src + blur(target − src), a Gaussian-weighted average of the difference around the
//!   spot (frequency separation).
//! - **Remove** is Heal with an automatically chosen source: candidate offsets on rings around the
//!   spot are scored by how well the source's surrounding annulus matches the target's.
//! - **Fill** (content-aware) rebuilds the spot from patches of its surroundings instead of one
//!   source: PatchMatch-based completion ([`lightcraft_inpaint::complete`]), coarse to fine, so the
//!   structure is chosen at a scale set by the spot's size (the same at preview and export size).
//!   Deterministic; the source offset is ignored.

use lightcraft_develop::{DevelopSettings, Process, Spot, SpotMode};
use lightcraft_geom::{Point, Rect, Vec2};
use lightcraft_raster::{Plane, Rgb32f};

use crate::geometry::{Frame, bilinear};

mod pinned;

/// How Heal and Remove spots blend their source in, and how every spot reads it: chosen by the
/// photo's process (`docs/process-versions.md`), so a photo keeps its look until it is updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HealMethod {
    /// V1 to V13: the source plus a Gaussian-weighted average of the difference around the spot
    /// (not pinned to the spot's edge, added in linear light), the source read where its offset
    /// lands, between pixels.
    Averaged,
    /// V14 on: pinned to the photo on the spot's edge in log space, the source's fine detail matched
    /// to its surroundings ([`pinned`]), and every spot (Clone too) reads its source at whole pixels,
    /// so the grain isn't averaged away.
    Pinned,
}

impl HealMethod {
    /// The method `s`'s process renders spots with.
    pub fn of(s: &DevelopSettings) -> HealMethod {
        if s.process.process() >= Process::V14 { HealMethod::Pinned } else { HealMethod::Averaged }
    }
}

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    // Zero feather is a hard edge, including when the pixel lies exactly on the radius.
    // Dividing 0 by 0 here would give that pixel a NaN alpha, even at zero opacity.
    if e0 >= e1 {
        return if x < e1 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Most a spot's size counts for, in long edges: a size read from a sidecar isn't held to the slider's range, and one
/// far past the picture (or infinite) made the radius, the blur it heals with and the patch it reads from unbounded
/// (issue #1519). Two long edges cover the whole frame from anywhere in it.
const MAX_SPOT_SIZE: f64 = 2.0;

/// A spot's radius in output pixels, `ppl` output pixels to the long edge: at least a pixel (a size that is not a
/// number too), at most [`MAX_SPOT_SIZE`] long edges.
fn radius_px(size: f64, ppl: f64) -> f64 {
    let size = if size.is_nan() { 0.0 } else { size.min(MAX_SPOT_SIZE) };
    (size * ppl).max(1.0)
}

/// Directions (cos, sin) of the 24 spokes [`ring_stats`] samples along.
pub fn ring_dirs() -> [(f32, f32); 24] {
    std::array::from_fn(|i| {
        let a = i as f32 / 24.0 * std::f32::consts::TAU;
        (a.cos(), a.sin())
    })
}

/// The radii (inner, middle, outer) of the rings a source is scored on for a spot of radius `r`:
/// the surroundings (compared between target and source) and the inside of the source.
pub fn score_radii(r: f32) -> [[f32; 3]; 2] {
    let ring = |r0: f32, r1: f32| [r0, (r0 + r1) / 2.0, r1];
    [ring(r * 1.05, r * 1.6), ring(r * 0.2, r * 0.9)]
}

/// Samples of `img` along the spokes at three radii (spoke by spoke); `None` for one that falls
/// outside the image.
fn ring_samples(img: &Rgb32f, c: (f32, f32), radii: [f32; 3]) -> impl Iterator<Item = Option<[f32; 3]>> + '_ {
    ring_dirs().into_iter().flat_map(move |(cos, sin)| {
        radii.map(|rr| {
            let (x, y) = (c.0 + cos * rr, c.1 + sin * rr);
            let outside = x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32;
            (!outside).then(|| img.sample_bilinear(x, y))
        })
    })
}

/// [`ring_samples`], `None` when one falls outside the image.
fn ring_stats(img: &Rgb32f, c: (f32, f32), radii: [f32; 3]) -> Option<Vec<[f32; 3]>> {
    ring_samples(img, c, radii).collect()
}

fn score(img: &Rgb32f, target: (f32, f32), source: (f32, f32), r: f32) -> f32 {
    let [around, within] = score_radii(r);
    let (Some(a), Some(b)) = (ring_stats(img, target, around), ring_stats(img, source, around)) else { return f32::MAX };
    // also compare the inside of the source against the target's surroundings (texture continuity)
    let inside = ring_stats(img, source, within);
    let mut s = 0.0;
    for (p, q) in a.iter().zip(&b) {
        for c in 0..3 {
            let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
            s += (u - v) * (u - v);
        }
    }
    if let Some(ins) = inside {
        let mean_a: f32 = a.iter().map(|p| p[1].max(0.0).sqrt()).sum::<f32>() / a.len() as f32;
        let var: f32 = ins.iter().map(|p| (p[1].max(0.0).sqrt() - mean_a).powi(2)).sum::<f32>() / ins.len() as f32;
        s += var * a.len() as f32 * 0.5;
    }
    s
}

/// [`score`] over the samples that lie inside the image for both target and source, as a mean so that
/// fewer samples don't score better; `f32::MAX` when they share none. For spots at the photo's edge,
/// whose own surroundings are cut off.
fn score_partial(img: &Rgb32f, target: (f32, f32), source: (f32, f32), r: f32) -> f32 {
    let [around, within] = score_radii(r);
    let (mut sum, mut mean_a, mut n) = (0.0f32, 0.0f32, 0usize);
    for (p, q) in ring_samples(img, target, around).zip(ring_samples(img, source, around)) {
        let (Some(p), Some(q)) = (p, q) else { continue };
        for c in 0..3 {
            let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
            sum += (u - v) * (u - v);
        }
        mean_a += p[1].max(0.0).sqrt();
        n += 1;
    }
    if n == 0 {
        return f32::MAX;
    }
    let (n, mut s) = (n as f32, sum / n as f32);
    mean_a /= n;
    let inside: Vec<f32> = ring_samples(img, source, within).flatten().map(|p| p[1].max(0.0).sqrt()).collect();
    if !inside.is_empty() {
        s += inside.iter().map(|g| (g - mean_a).powi(2)).sum::<f32>() / inside.len() as f32 * 0.5;
    }
    s
}

/// Candidate source offsets (output pixels) for a spot of radius `r` at `target`, best first
/// (candidates reaching outside the image are left out).
pub fn ranked_sources(img: &Rgb32f, target: (f32, f32), r: f32) -> Vec<(f32, f32)> {
    let scores: Vec<f32> = candidates(r).iter().map(|d| score(img, target, (target.0 + d.0, target.1 + d.1), r)).collect();
    rank(&candidates(r), &scores)
}

/// The source offsets [`ranked_sources`] tries for a spot of radius `r`, in order: 16 directions
/// on each of three rings.
pub fn candidates(r: f32) -> Vec<(f32, f32)> {
    let mut c = Vec::with_capacity(48);
    for ring in [2.4f32, 3.2, 4.2] {
        for i in 0..16 {
            let a = i as f32 / 16.0 * std::f32::consts::TAU;
            c.push((a.cos() * r * ring, a.sin() * r * ring));
        }
    }
    c
}

/// `candidates` ordered by `scores` (best first, ties in candidate order), leaving out those
/// that scored `f32::MAX` (they reach outside the image).
pub fn rank(candidates: &[(f32, f32)], scores: &[f32]) -> Vec<(f32, f32)> {
    let mut c: Vec<(f32, (f32, f32))> = scores.iter().zip(candidates).filter(|(s, _)| **s < f32::MAX).map(|(s, d)| (*s, *d)).collect();
    c.sort_by(|a, b| a.0.total_cmp(&b.0));
    c.into_iter().map(|(_, d)| d).collect()
}

/// The offset used when no candidate fits in the image.
pub fn fallback_source(r: f32) -> (f32, f32) {
    (r * 2.5, 0.0)
}

/// Pick a source offset (in output pixels) for a remove/heal spot.
pub fn auto_source(img: &Rgb32f, target: (f32, f32), r: f32) -> (f32, f32) {
    ranked_sources(img, target, r).first().copied().unwrap_or_else(|| fallback_source(r))
}

/// A source offset (normalized, as [`Spot::source_offset`]) for `spot` on `src` developed with
/// `s`: the best match, or with `avoid` (the current offset) the best one at least a spot radius
/// away from it ("refresh source"). Unlike the render of a saved spot without a source (which keeps
/// its look), this takes the whole stroke into account: the source stays inside the photo where it
/// can, keeps off the stroke's own path, and is matched along the stroke, not only at its start.
/// If no nearby candidate fits the native read window, the best nearby offset still gives the
/// user a source to drag.
pub fn pick_source(
    src: &Rgb32f,
    info: &crate::SourceInfo,
    s: &lightcraft_develop::DevelopSettings,
    spot: &Spot,
    avoid: Option<Point>,
) -> Option<Point> {
    SourceProxy::new(src, info, s)?.pick_for_stroke(spot, avoid, s, info)
}

/// The small render of a photo that sources are picked on, made once for all of its spots.
pub(crate) struct SourceProxy {
    img: Rgb32f,
    frame: Frame,
}

/// A spot on a [`SourceProxy`]: its radius, the offset to avoid and the conversions to and from the proxy's
/// pixels.
struct PickSetup {
    to_out: lightcraft_geom::Affine,
    to_norm: lightcraft_geom::Affine,
    r: f32,
    avoid: Option<(f32, f32)>,
}

impl PickSetup {
    fn far(&self, d: &(f32, f32)) -> bool {
        self.avoid.is_none_or(|a| ((d.0 - a.0).powi(2) + (d.1 - a.1).powi(2)).sqrt() > self.r)
    }

    /// The normalized offset of pixel offset `d` at pixel `t`.
    fn offset(&self, t: Point, d: (f32, f32)) -> Point {
        let (n0, n1) = (self.to_norm.apply(t), self.to_norm.apply(Point::new(t.x + d.0 as f64, t.y + d.1 as f64)));
        Point::new(n1.x - n0.x, n1.y - n0.y)
    }
}

impl SourceProxy {
    /// `None` when there is nothing to render.
    pub(crate) fn new(src: &Rgb32f, info: &crate::SourceInfo, s: &DevelopSettings) -> Option<SourceProxy> {
        let frame = crate::frame_for(src, info, s, true);
        let (w, h) = frame.fit(512, 512);
        if w == 0 || h == 0 {
            return None;
        }
        let mut img = frame.sample(src, w, h);
        // the spot renders on the positive, so its source is chosen there
        crate::negative::apply_in(&mut img, s, Some(&frame));
        Some(SourceProxy { img, frame })
    }

    fn setup(&self, spot: &Spot, avoid: Option<Point>) -> PickSetup {
        let (frame, w, h) = (&self.frame, self.img.width, self.img.height);
        let (to_out, to_norm) = (frame.norm_to_out(w, h), frame.out_to_norm(w, h));
        let r = radius_px(spot.size, frame.px_per_long(w)) as f32;
        let avoid = avoid.map(|o| pixel_offset(to_out, o));
        PickSetup { to_out, to_norm, r, avoid }
    }

    /// The source a saved spot without one renders with, from the stroke's first point alone. It must not
    /// change, so that such spots keep their look and windowed renders match the whole one; new and
    /// refreshed sources use [`SourceProxy::pick_for_stroke`].
    pub(crate) fn pick(&self, spot: &Spot, avoid: Option<Point>) -> Option<Point> {
        let s = self.setup(spot, avoid);
        let t = s.to_out.apply(*spot.points.first()?);
        let d = ranked_sources(&self.img, (t.x as f32, t.y as f32), s.r).into_iter().find(|d| s.far(d))?;
        Some(s.offset(t, d))
    }

    /// [`SourceProxy::pick`] for a new or refreshed source. A stroke of several points gets the offset
    /// that keeps the stroke's box (what it writes, clipped to the photo) inside the photo, keeps the
    /// shifted stroke two radii off its own path at the proxy and native sizes, and matches along
    /// the stroke. Whole-pixel sources prefer clearance down to half the proxy size. When the
    /// nearby rings overlap the stroke, rings sized to the stroke are tried, checking each
    /// candidate against the native read window. For single points or when no clear source fits,
    /// pick the best source from the first point that takes the box inside the photo. Near an edge,
    /// pick the candidate with the smallest overrun, then the best score in the photo.
    /// Prefer candidates that fit the native read window. A nearby fallback keeps the source
    /// draggable when the read window cannot hold the target and any candidate.
    fn pick_for_stroke(&self, spot: &Spot, avoid: Option<Point>, settings: &DevelopSettings, info: &crate::SourceInfo) -> Option<Point> {
        let img = &self.img;
        let s = self.setup(spot, avoid);
        let pts: Vec<Point> = spot.points.iter().map(|p| s.to_out.apply(*p)).collect();
        let first = *pts.first()?;
        if !pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
            return None;
        }
        let (w, h, r) = (img.width as f64, img.height as f64, s.r as f64);
        let fold = |f: fn(f64, f64) -> f64, init: f64, g: fn(&Point) -> f64| pts.iter().map(g).fold(init, f);
        let x0 = (fold(f64::min, f64::INFINITY, |p| p.x) - r).max(0.0);
        let y0 = (fold(f64::min, f64::INFINITY, |p| p.y) - r).max(0.0);
        let x1 = (fold(f64::max, f64::NEG_INFINITY, |p| p.x) + r).min(w);
        let y1 = (fold(f64::max, f64::NEG_INFINITY, |p| p.y) + r).min(h);
        if !(x0 < x1 && y0 < y1) {
            return None;
        }
        // A thumbnail can have rounded dimensions of its own, so lay out the read window using
        // the original photo's framing when its dimensions are available.
        let native_frame = self
            .frame
            .native_size
            .filter(|&(w, h)| w > 0 && h > 0 && (w, h) != (self.frame.src_w, self.frame.src_h))
            .map(|(w, h)| Frame::with_lens(w, h, settings, true, info.lens.as_ref()));
        let full_frame = native_frame.as_ref().unwrap_or(&self.frame);
        let (fw, fh) = full_frame.native_size();
        let (fw, fh) = (fw.round().max(1.0) as usize, fh.round().max(1.0) as usize);
        let full = layout(spot, full_frame, fw, fh, full_frame.px_per_long(fw))?;
        if !full.pts.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
            return None;
        }
        let to_full = full_frame.norm_to_out(fw, fh);
        let target = box_of(&full).map(|v| v as f64);
        let method = HealMethod::of(settings);
        let full_offset = |d| pixel_offset(to_full, s.offset(first, d));
        let fits = |d: &(f32, f32)| {
            let src = shifted_read_box(target, full_offset(*d), method);
            src.iter().all(|v| v.is_finite())
                && target[2].max(src[2]).min(fw as f64) - target[0].min(src[0]).max(0.0) <= MAX_SPOT_SPAN as f64
                && target[3].max(src[3]).min(fh as f64) - target[1].min(src[1]).max(0.0) <= MAX_SPOT_SPAN as f64
        };
        // how far the box moved by `d` passes a side of the photo
        let overrun = |d: &(f32, f32)| {
            let (dx, dy) = (d.0 as f64, d.1 as f64);
            (-(x0 + dx)).max(-(y0 + dy)).max(x1 + dx - w).max(y1 + dy - h).max(0.0)
        };
        let at = (first.x as f32, first.y as f32);
        // If every nearby offset exceeds the span, keep checking clearance and give the
        // user a draggable pin. The renderer still enforces its own window limit.
        let nearby = candidates(s.r);
        let require_fit = nearby.iter().any(|d| s.far(d) && fits(d));
        let eligible = |d: &(f32, f32)| s.far(d) && (!require_fit || fits(d));
        let inside = |d: &(f32, f32)| eligible(d) && overrun(d) == 0.0;
        if pts.len() > 1 {
            let native_pts = collision_path(full.pts.iter().map(|&(x, y)| Point::new(f64::from(x), f64::from(y))));
            let proxy_pts = collision_path(pts.iter().map(|p| Point::new(f64::from(p.x as f32), f64::from(p.y as f32))));
            let native_path = collision_groups(&native_pts);
            let proxy_path = collision_groups(&proxy_pts);
            // Each axis can round by half a pixel. At larger render sizes this error is at most
            // sqrt(0.5) proxy pixels, even when the two endpoint sizes round favourably.
            let check_rounding = method == HealMethod::Pinned && (fw > img.width || fh > img.height);
            let proxy_clearance = 2.0 * r;
            let native_clearance = 2.0 * f64::from(full.r);
            let proxy_offset = |d| pixel_offset(s.to_out, s.offset(first, d));
            let clear = |d: &(f32, f32)| {
                let offset = proxy_offset(*d);
                inside(d)
                    && !overlaps_itself(&proxy_path, read_offset(offset, method), proxy_clearance)
                    && (!check_rounding || !overlaps_itself(&proxy_path, offset, proxy_clearance + 0.5_f64.sqrt()))
                    && !overlaps_itself(&native_path, read_offset(full_offset(*d), method), native_clearance)
            };
            if method == HealMethod::Pinned {
                // In proxy pixels, half-size rendering needs four pixels for two minimum radii
                // and up to one pixel per axis for rounding.
                let reduced_clearance = proxy_clearance.max(4.0) + std::f64::consts::SQRT_2;
                let safe_to_reduce = |d: &(f32, f32)| !overlaps_itself(&proxy_path, proxy_offset(*d), reduced_clearance) && clear(d);
                if let Some(d) = best_along_stroke(img, s.r, &pts, &nearby, &safe_to_reduce) {
                    return Some(s.offset(first, d));
                }
                let half_size = img.width.max(img.height).div_ceil(2);
                let (hw, hh) = self.frame.fit(half_size, half_size);
                let to_half = self.frame.norm_to_out(hw, hh);
                let half_pts = collision_path(spot.points.iter().map(|&p| {
                    let p = to_half.apply(p);
                    Point::new(f64::from(p.x as f32), f64::from(p.y as f32))
                }));
                let half_path = collision_groups(&half_pts);
                let half_clearance = 2.0 * f64::from(radius_px(spot.size, self.frame.px_per_long(hw)) as f32);
                let clear_at_half = |d: &(f32, f32)| {
                    let offset = read_offset(pixel_offset(to_half, s.offset(first, *d)), method);
                    !overlaps_itself(&half_path, offset, half_clearance) && clear(d)
                };
                if let Some(d) = best_along_stroke(img, s.r, &pts, &nearby, &clear_at_half) {
                    return Some(s.offset(first, d));
                }
            }
            if let Some(d) = best_along_stroke(img, s.r, &pts, &nearby, &clear) {
                return Some(s.offset(first, d));
            }
            if let Some(d) = best_along_stroke(img, s.r, &pts, &far_candidates(s.r, &pts), &|d| fits(d) && clear(d)) {
                return Some(s.offset(first, d));
            }
        }
        if let Some(d) = ranked_sources(img, at, s.r).into_iter().find(inside) {
            return Some(s.offset(first, d));
        }
        let inside = pts.iter().find(|p| p.x >= 0.0 && p.y >= 0.0 && p.x < w && p.y < h).unwrap_or(&first);
        let at = (inside.x as f32, inside.y as f32);
        candidates(s.r)
            .into_iter()
            .filter(eligible)
            .map(|d| ((overrun(&d), score_partial(img, at, (at.0 + d.0, at.1 + d.1), s.r)), d))
            .min_by(|(a, _), (b, _)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map(|(_, d)| s.offset(first, d))
    }
}

/// The most a window grows to take in the spots that touch it.
const MAX_SPOT_SPAN: usize = if cfg!(target_arch = "wasm32") { 4096 } else { 8192 };
/// The most dabs of a stroke a source is scored on.
const SCORED_DABS: usize = 16;
/// The most groups of consecutive segments in a path.
const MAX_PATH_GROUPS: usize = 256;
/// The most exact segment comparisons per candidate.
const MAX_SEGMENT_PAIRS: usize = MAX_PATH_GROUPS * MAX_PATH_GROUPS;

struct PathGroup<'a> {
    bounds: Rect,
    chord: [Point; 2],
    deviation: f64,
    points: &'a [Point],
}

/// Merge consecutive collinear segments heading the same way. Keep turns and reversals so the
/// collision check sees the same path, including its extrema.
fn collision_path(pts: impl Iterator<Item = Point>) -> Vec<Point> {
    let mut path: Vec<Point> = Vec::new();
    for p in pts {
        if let [.., a, b] = path.as_mut_slice() {
            let (ab, bp) = (*b - *a, p - *b);
            if ab.cross(bp) == 0.0 && ab.dot(bp) >= 0.0 {
                *b = p;
                continue;
            }
        }
        path.push(p);
    }
    path
}

/// Keep both ends of every segment in a group so that nearby bounds can be checked against the
/// original path, including bends inside a group.
fn collision_groups(pts: &[Point]) -> Vec<PathGroup<'_>> {
    let n = pts.len().saturating_sub(1);
    let step = n.div_ceil(MAX_PATH_GROUPS).max(1);
    (0..n)
        .step_by(step)
        .map(|start| {
            let end = (start + step).min(n);
            let points = &pts[start..=end];
            let bounds = points[1..].iter().fold(Rect::from_points(points[0], points[0]), |b, &p| b.union(&Rect::from_points(p, p)));
            let chord = [pts[start], pts[end]];
            let chord_vec = chord[1] - chord[0];
            let deviation = points[1..points.len() - 1].iter().map(|&p| point_segment_dist2(p, chord[0], chord_vec)).fold(0.0, f64::max).sqrt();
            PathGroup { bounds, chord, deviation, points }
        })
        .collect()
}

fn point_segment_dist2(p: Point, start: Point, v: Vec2) -> f64 {
    let diff = p - start;
    let len2 = v.dot(v);
    let t = if len2 > 0.0 { (diff.dot(v) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let gap = diff - v * t;
    gap.dot(gap)
}

/// Test interior crossings first, then the four endpoint distances (also covering collinear
/// and zero-length segments).
fn segments_within([a, b]: [Point; 2], [c, d]: [Point; 2], limit2: f64) -> bool {
    let (ab, cd, ac) = (b - a, d - c, c - a);
    let cross = ab.cross(cd);
    if cross != 0.0 && (0.0..=1.0).contains(&(ac.cross(cd) / cross)) && (0.0..=1.0).contains(&(ac.cross(ab) / cross)) {
        return true;
    }
    let near = |p, start, v| point_segment_dist2(p, start, v) < limit2;
    near(a, c, cd) || near(b, c, cd) || near(c, a, ab) || near(d, a, ab)
}

/// Whether the shifted path comes within `clearance` of itself. If the exact checks would exceed
/// the comparison budget, treat the unverified candidate as a collision.
fn overlaps_itself(path: &[PathGroup<'_>], d: (f32, f32), clearance: f64) -> bool {
    let shift = Vec2::new(f64::from(d.0), f64::from(d.1));
    let limit2 = clearance.powi(2);
    let mut remaining = MAX_SEGMENT_PAIRS;
    for a in path {
        let moved = a.bounds.translate(shift);
        let moved_chord = a.chord.map(|p| p + shift);
        for b in path {
            let dx = (moved.x0 - b.bounds.x1).max(b.bounds.x0 - moved.x1).max(0.0);
            let dy = (moved.y0 - b.bounds.y1).max(b.bounds.y0 - moved.y1).max(0.0);
            if dx * dx + dy * dy >= limit2 {
                continue;
            }
            // Each chord's capsule encloses every vertex and, by convexity, every segment.
            if !segments_within(moved_chord, b.chord, (clearance + a.deviation + b.deviation).powi(2)) {
                continue;
            }
            let pairs = (a.points.len() - 1).saturating_mul(b.points.len() - 1);
            if pairs == 1 {
                return true;
            }
            let Some(left) = remaining.checked_sub(pairs) else {
                return true;
            };
            remaining = left;
            for segment in a.points.windows(2) {
                let moved = [segment[0] + shift, segment[1] + shift];
                if b.points.windows(2).any(|segment| segments_within(moved, [segment[0], segment[1]], limit2)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Candidate offsets for a stroke too long for the rings around its first point to clear it: 16
/// directions at its extent (the furthest its path gets from its first point) plus 2.4 and plus 4.2
/// radii.
fn far_candidates(r: f32, path: &[Point]) -> Vec<(f32, f32)> {
    let first = path.first().copied().unwrap_or_default();
    let extent = path.iter().map(|&p| p.dist(first)).fold(0.0, f64::max) as f32;
    let mut c = Vec::with_capacity(32);
    for ring in [2.4f32, 4.2] {
        for i in 0..16 {
            let a = i as f32 / 16.0 * std::f32::consts::TAU;
            c.push((a.cos() * (extent + r * ring), a.sin() * (extent + r * ring)));
        }
    }
    c
}

/// The candidate that passes `ok` and scores best, averaged over up to `SCORED_DABS` of the
/// stroke's dabs (including the first and last). Ties go to the earlier candidate.
fn best_along_stroke(img: &Rgb32f, r: f32, pts: &[Point], cands: &[(f32, f32)], ok: &dyn Fn(&(f32, f32)) -> bool) -> Option<(f32, f32)> {
    let m = pts.len().min(SCORED_DABS);
    let dabs: Vec<(f32, f32)> = (0..m)
        .map(|k| {
            let p = pts[if m > 1 { k * (pts.len() - 1) / (m - 1) } else { 0 }];
            (p.x as f32, p.y as f32)
        })
        .collect();
    let mut best: Option<(f32, (f32, f32))> = None;
    for d in cands.iter().copied().filter(ok) {
        let scores: Vec<f32> = dabs.iter().map(|p| score_partial(img, *p, (p.0 + d.0, p.1 + d.1), r)).filter(|s| *s < f32::MAX).collect();
        if scores.is_empty() {
            continue;
        }
        let mean = scores.iter().sum::<f32>() / scores.len() as f32;
        if best.is_none_or(|(b, _)| mean < b) {
            best = Some((mean, d));
        }
    }
    best.map(|(_, d)| d)
}

/// Strokes with more dabs than this are not examined dab by dab (the render would be too slow anyway).
const MAX_DABS_CONSIDERED: usize = 200_000;

/// The pixels read by an explicit source, before clipping. From V14 its offset is rounded to
/// whole pixels. Earlier processes also read the bilinear neighbour unless the offset is whole.
fn shifted_read_box(t: [f64; 4], (dx, dy): (f32, f32), method: HealMethod) -> [f64; 4] {
    let reach = |d: f32| match method {
        HealMethod::Pinned => (f64::from(d.round()), f64::from(d.round())),
        HealMethod::Averaged => (f64::from(d.floor()), f64::from(d.ceil())),
    };
    let ((x0, x1), (y0, y1)) = (reach(dx), reach(dy));
    [t[0] + x0, t[1] + y0, t[2] + x1, t[3] + y1]
}

/// `win` (a window of the `full_w × full_h` output of `frame`) grown to hold, for every spot (or
/// Auto Mask stroke) that reaches into it, the whole spot and the patch it reads from: [`apply`] works on the pixels it
/// is given, so a spot cut by the window's edge, or whose source lies outside it, would come out
/// different from the same spot in the whole render. Spots with an automatic source (`None`)
/// search up to 4.2 radii around themselves. Growth that would pass [`MAX_SPOT_SPAN`] pixels is not
/// done (the window comes back as asked; see [`window_for_reads_checked`] to know).
pub fn window_for_reads(
    s: &lightcraft_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
) -> crate::PixelWindow {
    window_for_reads_checked(s, frame, full_w, full_h, ppl, win).unwrap_or(win)
}

/// [`window_for_reads`], or `None` when holding everything the window reads would take more than
/// [`MAX_SPOT_SPAN`] pixels along an axis: a caller that can show something else (the loupe's
/// whole-frame render) must, because the window alone would come out wrong. `s` holds only the spots that render
/// ([`rendered`]), as a render's plan does.
pub fn window_for_reads_checked(
    s: &lightcraft_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
) -> Option<crate::PixelWindow> {
    let spots = &s.spots;
    // (with whether its mask's coordinates are on the photo before the warp)
    let autos: Vec<(bool, &lightcraft_develop::BrushStroke)> = s
        .masks
        .iter()
        .filter(|m| m.visible)
        .flat_map(|m| m.components.iter().map(move |c| (m.on_photo, c)))
        .filter_map(|(on, c)| match &c.shape {
            lightcraft_develop::MaskShape::Brush { strokes } => Some(strokes.iter().map(move |st| (on, st))),
            _ => None,
        })
        .flatten()
        .filter(|(_, st)| st.auto_mask)
        .collect();
    if spots.is_empty() && autos.is_empty() {
        return Some(win);
    }
    let method = HealMethod::of(s);
    // (target box, source box) of each spot, in output pixels: [x0, y0, x1, y1), the pixels
    // `apply` reads with a weight, worked out as it lays the spot out (a pixel more would refuse a
    // window that fits at the span limit, a pixel less would read the window's edge instead)
    let boxes: Vec<([f64; 4], [f64; 4])> = spots
        .iter()
        .filter_map(|spot| {
            let l = layout(spot, frame, full_w, full_h, ppl)?;
            let t = box_of(&l).map(|v| v as f64);
            let s = match l.offset {
                Some(d) => shifted_read_box(t, d, method),
                // the source is chosen as the spot renders, up to 4.2 radii away
                None => {
                    let d = 4.2 * f64::from(l.r) + 1.0;
                    [t[0] - d, t[1] - d, t[2] + d, t[3] + d]
                }
            };
            Some((t, s)).filter(|(t, s)| t.iter().chain(s).all(|v| v.is_finite()))
        })
        .collect();
    // Auto Mask strokes weigh each dab by its similarity to the pixel under the dab's centre and
    // refine the stroke over a couple of radii: each dab matters to pixels within 2.5 radii
    let mut dab_boxes: Vec<[f64; 4]> = Vec::new();
    for (on_photo, st) in autos {
        // One more than the window takes, so a stroke past it is still recognised as past it
        // without the other 1.8 million dabs being built first (#1520).
        let dabs = crate::masks::brush_dabs_within(st, &frame.for_mask(on_photo), full_w, full_h, MAX_DABS_CONSIDERED + 1);
        let r = dabs.r;
        if dabs.dabs.len() > MAX_DABS_CONSIDERED {
            continue;
        }
        for d in &dabs.dabs {
            let b = [d.x - 2.5 * r, d.y - 2.5 * r, d.x + 2.5 * r, d.y + 2.5 * r];
            if b.iter().all(|v| v.is_finite()) {
                dab_boxes.push(b);
            }
        }
    }
    let (fw, fh) = (full_w as f64, full_h as f64);
    let mut r = [win.x as f64, win.y as f64, (win.x + win.w) as f64, (win.y + win.h) as f64];
    let touches = |r: &[f64; 4], b: &[f64; 4]| b[0] < r[2] && b[2] > r[0] && b[1] < r[3] && b[3] > r[1];
    // a dab reaching the requested window needs its surroundings, once: the pixels that brings in
    // are only read, not drawn on (unlike spots, whose patches other spots may read)
    let asked = r;
    for b in dab_boxes.iter().filter(|b| touches(&asked, b)) {
        r = [r[0].min(b[0]), r[1].min(b[1]), r[2].max(b[2]), r[3].max(b[3])];
    }
    r = [r[0].max(0.0), r[1].max(0.0), r[2].min(fw), r[3].min(fh)];
    if r[2] - r[0] > MAX_SPOT_SPAN as f64 || r[3] - r[1] > MAX_SPOT_SPAN as f64 {
        return None;
    }
    for _ in 0..=boxes.len() {
        let mut grown = r;
        for (t, s) in &boxes {
            if touches(&r, t) {
                for b in [t, s] {
                    grown = [grown[0].min(b[0]), grown[1].min(b[1]), grown[2].max(b[2]), grown[3].max(b[3])];
                }
            }
        }
        let grown = [grown[0].max(0.0), grown[1].max(0.0), grown[2].min(fw), grown[3].min(fh)];
        if grown == r {
            break;
        }
        if grown[2] - grown[0] > MAX_SPOT_SPAN as f64 || grown[3] - grown[1] > MAX_SPOT_SPAN as f64 {
            return None;
        }
        r = grown;
    }
    let (x, y) = (r[0].floor() as usize, r[1].floor() as usize);
    Some(
        crate::PixelWindow { x, y, w: (r[2].ceil() as usize).saturating_sub(x).max(1), h: (r[3].ceil() as usize).saturating_sub(y).max(1) }
            .clamped(full_w, full_h),
    )
}

/// One spot as both renderers lay it out, in output pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotLayout {
    /// Radius.
    pub r: f32,
    /// The stroke's points.
    pub pts: Vec<(f32, f32)>,
    /// Where the patch is read from, relative to the target; `None`: chosen automatically
    /// ([`auto_source`] around the first point, on the pre-spot snapshot).
    pub offset: Option<(f32, f32)>,
    /// The box the spot works in: left, top, width, height (inside the image, never empty).
    pub bx: usize,
    pub by: usize,
    pub bw: usize,
    pub bh: usize,
    /// Alpha at distance d from the stroke: `(1 − smoothstep(inner, r, d)) · opacity`.
    pub inner: f32,
    pub opacity: f32,
    /// Heal / Remove (tone from the surroundings) rather than Clone or Fill.
    pub heal: bool,
    /// Content-aware Fill: the stroke is rebuilt on the CPU from the box around it.
    pub fill: bool,
}

/// Transform a normalized displacement without the affine's translation.
fn pixel_offset(to_out: lightcraft_geom::Affine, offset: Point) -> (f32, f32) {
    let (a, b) = (to_out.apply(Point::ZERO), to_out.apply(offset));
    ((b.x - a.x) as f32, (b.y - a.y) as f32)
}

/// `spot`'s layout in a `w × h` output of `frame` (`ppl` = output pixels per long-edge unit);
/// `None` when it has no points or its box misses the image.
pub fn layout(spot: &Spot, frame: &Frame, w: usize, h: usize, ppl: f64) -> Option<SpotLayout> {
    let to_out = frame.norm_to_out(w, h);
    let r = radius_px(spot.size, ppl) as f32;
    let pts: Vec<(f32, f32)> = spot
        .points
        .iter()
        .map(|p| {
            let q = to_out.apply(*p);
            (q.x as f32, q.y as f32)
        })
        .collect();
    pts.first()?;
    let fill = spot.mode == SpotMode::Fill;
    let offset = if fill { Some((0.0, 0.0)) } else { spot.source_offset.map(|o| pixel_offset(to_out, o)) };
    // Bounding box of the stroke.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &pts {
        x0 = x0.min(p.0 - r);
        y0 = y0.min(p.1 - r);
        x1 = x1.max(p.0 + r);
        y1 = y1.max(p.1 + r);
    }
    // content-aware fill reads the spot's surroundings (the window holds 2 radii around it)
    let pad = if fill { 2.0 * r } else { r };
    let (bx0, by0) = (((x0 - pad).floor().max(0.0)) as usize, ((y0 - pad).floor().max(0.0)) as usize);
    let (bx1, by1) = (((x1 + pad).ceil() as usize).min(w), ((y1 + pad).ceil() as usize).min(h));
    if bx1 <= bx0 || by1 <= by0 {
        return None;
    }
    let feather = if spot.feather.is_finite() { (spot.feather / 100.0).clamp(0.0, 1.0) } else { 0.0 } as f32;
    let opacity = if spot.opacity.is_finite() { (spot.opacity / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    Some(SpotLayout {
        r,
        pts,
        offset,
        bx: bx0,
        by: by0,
        bw: bx1 - bx0,
        bh: by1 - by0,
        inner: r * (1.0 - feather * 0.8),
        opacity: opacity as f32,
        heal: matches!(spot.mode, SpotMode::Remove | SpotMode::Heal),
        fill,
    })
}

/// Content-aware fill of the box: `src` becomes `tgt` with every pixel under the stroke (`alpha > 0`)
/// rebuilt from the rest of the box. Falls back to a smooth membrane fill when the box holds no whole
/// patch to copy from.
fn fill_box(src: &mut [[f32; 3]], tgt: &[[f32; 3]], alpha: &[f32], bw: usize, bh: usize) {
    let hole: Vec<bool> = alpha.iter().map(|a| *a > 0.0).collect();
    let flat: Vec<f32> = tgt.iter().flatten().copied().collect();
    let out = lightcraft_inpaint::complete(bw, bh, 3, &flat, &hole, &lightcraft_inpaint::CompleteParams::default())
        .unwrap_or_else(|| lightcraft_inpaint::membrane_fill(bw, bh, 3, &flat, &hole));
    let (pixels, _) = out.as_chunks::<3>();
    for (d, v) in src.iter_mut().zip(pixels) {
        *d = *v;
    }
}

/// How far from the target, in radii, an automatic source ([`candidates`]) can lie.
const AUTO_REACH: f32 = 4.2;

/// Bytes of a pixel in the copies a spot reads from (RGB f32).
const PIXEL_BYTES: usize = 12;

/// What the spots of `s` are measured against ([`lightcraft_develop::SpotView`]) on the original `w × h` photo (not a
/// smaller copy of it, so every render of a photo leaves out the same spots) with embedded lens data `lens`: the
/// photo's shape and the crop, narrowed as the lens and perspective corrections narrow it to keep it on the photo (the
/// automatic lateral CA estimate, measured from the pixels and narrowing the crop by a fraction of a percent, is left
/// out). `s` is the settings as stored: an automatic Upright stored without its transform narrows nothing here, as the
/// render solves it from the pixels of its own source, which differ between a preview and an export (the catalog, which
/// has no pixels, measures it so too when a spot is added or inspected).
pub fn view(s: &DevelopSettings, w: usize, h: usize, lens: Option<&lightcraft_develop::EmbeddedLens>) -> lightcraft_develop::SpotView {
    let frame = Frame::with_lens(w.max(1), h.max(1), s, true, lens);
    let set = s.crop.geometry.bounded(frame.ow, frame.oh).rect.width();
    lightcraft_develop::SpotView::new(s.crop.geometry, frame.ow, frame.oh, frame.crop.rect.width() / set)
}

/// What the spot area limit measures a photo's spots on ([`view_on`]): the original's size and the lens data of the
/// photo's catalog record. The catalog's commands (adding a spot, inspecting a photo, the Find commands) know only
/// these, so every render measures on them too ([`crate::SourceInfo::spot_basis`]), though it corrects its pixels with
/// the lens data its decode found: both then leave out the same spots (#2556).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpotBasis {
    /// The original's width and height (0: not known yet, measured as a pixel).
    pub size: (usize, usize),
    pub lens: Option<lightcraft_develop::EmbeddedLens>,
}

/// [`view`] on `basis`.
pub fn view_on(s: &DevelopSettings, basis: &SpotBasis) -> lightcraft_develop::SpotView {
    view(s, basis.size.0, basis.size.1, basis.lens.as_ref())
}

/// The spots of `s` that render in `view`: the first [`lightcraft_develop::rendered_spots`] (#2556).
pub fn rendered<'a>(s: &'a DevelopSettings, view: &lightcraft_develop::SpotView) -> &'a [Spot] {
    s.spots.get(..lightcraft_develop::rendered_spots(&s.spots, view)).unwrap_or(&s.spots)
}

/// The layouts of the spots of `spots` that change pixels of a `w × h` output, in order: a spot
/// whose box misses the image, or whose opacity is zero, changes none and is left out.
fn effective(spots: &[Spot], frame: &Frame, w: usize, h: usize, ppl: f64) -> Vec<SpotLayout> {
    spots.iter().filter_map(|spot| layout(spot, frame, w, h, ppl)).filter(|l| l.opacity > 0.0).collect()
}

/// A spot's box as `[x0, y0, x1, y1)`: the pixels it writes (and reads as its target).
fn box_of(l: &SpotLayout) -> [usize; 4] {
    [l.bx, l.by, l.bx + l.bw, l.by + l.bh]
}

/// The pixels `[x0, y0, x1, y1)` of a `w × h` image the source patch of the spot laid out as `l`
/// can read: its box moved by the offset, a pixel wider on each side (it is sampled bilinearly,
/// and a sample past the edge reads the edge). An automatic source lies at most [`AUTO_REACH`]
/// radii away; an offset that is not a finite number may read anywhere.
fn source_reads(l: &SpotLayout, w: usize, h: usize) -> [usize; 4] {
    let (dx0, dy0, dx1, dy1) = match l.offset {
        Some((x, y)) => (x, y, x, y),
        None => {
            let m = AUTO_REACH * l.r;
            (-m, -m, m, m)
        }
    };
    let [bx0, by0, bx1, by1] = box_of(l).map(|v| v as f32);
    let r = [bx0 + dx0 - 1.0, by0 + dy0 - 1.0, bx1 + dx1 + 1.0, by1 + dy1 + 1.0];
    if !r.iter().all(|v| v.is_finite()) {
        return [0, 0, w, h];
    }
    // at least one pixel inside the image: the edge, for a patch wholly past it
    let span = |a: f32, b: f32, n: usize| {
        let lo = (a.floor().max(0.0) as usize).min(n.saturating_sub(1));
        (lo, (b.ceil().max(1.0) as usize).min(n).max(lo + 1))
    };
    let ((x0, x1), (y0, y1)) = (span(r[0], r[2], w), span(r[1], r[3], h));
    [x0, y0, x1, y1]
}

fn overlaps(a: &[usize; 4], b: &[usize; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// What [`apply_signed`] copies from the image before any spot runs, so that every spot reads the
/// image as it was then: the source and target patches of the spots that read pixels an earlier
/// spot writes (the others read the image itself, untouched where they read), or the whole image
/// when those patches together would take more.
struct SnapshotPlan {
    /// For each effective spot: whether its patches are copied.
    copied: Vec<bool>,
    /// Copy the whole image instead of patches.
    whole: bool,
    /// Bytes the copy holds.
    bytes: usize,
}

fn snapshot_plan(ls: &[SpotLayout], w: usize, h: usize) -> SnapshotPlan {
    let copied: Vec<bool> = ls
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let (tgt, src) = (box_of(l), source_reads(l, w, h));
            ls[..i].iter().map(box_of).any(|b| overlaps(&b, &tgt) || overlaps(&b, &src))
        })
        .collect();
    // a source and a target patch per copied spot
    let patches =
        ls.iter().zip(&copied).filter(|(_, c)| **c).fold(0usize, |n, (l, _)| n.saturating_add((l.bw * l.bh).saturating_mul(2 * PIXEL_BYTES)));
    let frame = w.saturating_mul(h).saturating_mul(PIXEL_BYTES);
    let whole = patches > frame;
    SnapshotPlan { copied, whole, bytes: if whole { frame } else { patches } }
}

/// Bytes [`apply`] holds, while it runs on a `w × h` image, in copies of what its spots read from
/// the image as it was before any of them ran: 0 when no spot reads pixels an earlier one writes.
/// A render that budgets its memory counts them.
pub fn snapshot_bytes(spots: &[Spot], frame: &Frame, w: usize, h: usize, ppl: f64) -> usize {
    snapshot_plan(&effective(spots, frame, w, h, ppl), w, h).bytes
}

/// The source offset a spot reads with: whole pixels under [`HealMethod::Pinned`] (V14 reads whole
/// pixels: between them, bilinear sampling averages the source's grain away).
fn read_offset(offset: (f32, f32), method: HealMethod) -> (f32, f32) {
    if method == HealMethod::Pinned { (offset.0.round(), offset.1.round()) } else { offset }
}

/// The source patch and the target of the spot laid out as `l` with source `offset` (resolved: see
/// [`apply_spot`]), read from `img`, a crop of the output whose pixel (0, 0) is output pixel `origin`.
pub fn read_patches(img: &Rgb32f, origin: (usize, usize), l: &SpotLayout, offset: (f32, f32), method: HealMethod) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let offset = read_offset(offset, method);
    let (ox, oy) = origin;
    let (mut src, mut tgt) = (Vec::with_capacity(l.bw * l.bh), Vec::with_capacity(l.bw * l.bh));
    for y in l.by..l.by + l.bh {
        for x in l.bx..l.bx + l.bw {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            src.push(img.sample_bilinear(px + offset.0 - ox as f32, py + offset.1 - oy as f32));
            tgt.push(img.get(x - ox, y - oy));
        }
    }
    (src, tgt)
}

/// The stroke's weight at each pixel of `l`'s box. `dist`: each pixel's distance to the stroke where
/// already known ([`pinned_distances`]), else empty.
fn stroke_weights(l: &SpotLayout, dist: &[f32]) -> Vec<f32> {
    let mut weights = vec![0.0f32; l.bw * l.bh];
    for y in 0..l.bh {
        for x in 0..l.bw {
            let (px, py) = ((l.bx + x) as f32 + 0.5, (l.by + y) as f32 + 0.5);
            let d = dist.get(y * l.bw + x).copied().unwrap_or_else(|| distance(&l.pts, px, py));
            weights[y * l.bw + x] = (1.0 - smooth(l.inner, l.r, d)) * l.opacity;
        }
    }
    weights
}

/// The distance from the pixel centre (`px`, `py`) to the nearest of the stroke's points.
fn distance(pts: &[(f32, f32)], px: f32, py: f32) -> f32 {
    pts.iter().map(|p| ((px - p.0).powi(2) + (py - p.1).powi(2)).sqrt()).fold(f32::MAX, f32::min)
}

/// Each pixel's distance to the stroke over `l`'s box, which only the pinned heal reads; empty (nothing
/// allocated) unless `l` is a Heal or Remove spot under [`HealMethod::Pinned`] whose box fits the
/// pinned heal's working memory ([`pinned::fits`]).
fn pinned_distances(l: &SpotLayout, method: HealMethod) -> Vec<f32> {
    if !l.heal || method != HealMethod::Pinned || !pinned::fits(l.bw, l.bh) {
        return Vec::new();
    }
    let mut d = Vec::with_capacity(l.bw * l.bh);
    for y in 0..l.bh {
        for x in 0..l.bw {
            d.push(distance(&l.pts, (l.bx + x) as f32 + 0.5, (l.by + y) as f32 + 0.5));
        }
    }
    d
}

/// Apply all spots to `img` (output resolution). `ppl` = output pixels per long-edge unit; `method`
/// is [`HealMethod::of`] the photo's settings.
pub fn apply(img: &mut Rgb32f, spots: &[Spot], frame: &Frame, ppl: f64, method: HealMethod) {
    apply_signed(img, spots, frame, ppl, method, None);
}

/// [`apply`] on an image that keeps signed sensor noise until colour noise reduction (process V19,
/// [`crate::Plan::signed_nr`]) when `black` is its noise at black ([`crate::black_noise`]): the
/// spots keep the sign of what they copy, so a spot in a deep shadow averages like the shadow around
/// it instead of carrying noise clamped to black.
pub fn apply_signed(img: &mut Rgb32f, spots: &[Spot], frame: &Frame, ppl: f64, method: HealMethod, black: Option<f32>) {
    apply_with_alpha(img, None, spots, frame, ppl, method, black);
}

/// [`apply_signed`] on an image that keeps transparency: with `alpha` (the image's size) each spot
/// also moves alpha from its source, as it was before any spot, with the same offset and stroke
/// weights, and blends the colour weighted by it.
pub(crate) fn apply_with_alpha(
    img: &mut Rgb32f,
    alpha: Option<&mut Plane>,
    spots: &[Spot],
    frame: &Frame,
    ppl: f64,
    method: HealMethod,
    black: Option<f32>,
) {
    let (w, h) = (img.width, img.height);
    let ls = effective(spots, frame, w, h, ppl);
    if ls.is_empty() {
        return;
    }
    // Every spot reads its source patch, its target tone and its automatic source from the
    // image as it was before any spot was applied, so a spot never copies pixels another spot
    // already wrote and its source does not depend on spot order: automatic sources are chosen
    // before anything is written, and what a spot reads where an earlier spot writes is copied
    // then too ([`SnapshotPlan`]). Each spot's correction is blended against the current output
    // pixel, so overlapping spots preserve earlier corrections instead of resetting the pixel to
    // the original. Writes accumulate in `img`.
    let plan = snapshot_plan(&ls, w, h);
    let offsets: Vec<(f32, f32)> = ls
        .iter()
        .map(|l| l.offset.unwrap_or_else(|| l.pts.first().map_or_else(|| fallback_source(l.r), |&first| auto_source(img, first, l.r))))
        .collect();
    let whole = plan.whole.then(|| img.clone());
    let copies: Vec<_> = ls
        .iter()
        .zip(&offsets)
        .zip(&plan.copied)
        .map(|((l, &o), &c)| (c && whole.is_none()).then(|| read_patches(img, (0, 0), l, o, method)))
        .collect();
    let mut alpha = alpha.filter(|a| (a.width, a.height) == (w, h) && a.data.len() == img.data.len());
    let before = alpha.as_deref().cloned();
    for ((l, offset), copy) in ls.into_iter().zip(offsets).zip(copies) {
        let patches = copy.unwrap_or_else(|| read_patches(whole.as_ref().unwrap_or(img), (0, 0), &l, offset, method));
        match (alpha.as_deref_mut(), &before) {
            (Some(alpha), Some(before)) => {
                let mut current = Vec::with_capacity(l.bw * l.bh);
                for y in l.by..l.by + l.bh {
                    for x in l.bx..l.bx + l.bw {
                        current.push(img.get(x, y));
                    }
                }
                write_spot(img, (0, 0), l.clone(), patches, method, black);
                move_alpha(img, (alpha, before), &current, (&l, offset), method, black);
            }
            _ => write_spot(img, (0, 0), l, patches, method, black),
        }
    }
}

/// The alpha part of one spot of [`apply_with_alpha`], after [`write_spot`]: `current` is the box's
/// colour before it, `before` the whole alpha before any spot.
fn move_alpha(
    img: &mut Rgb32f,
    (alpha, before): (&mut Plane, &Plane),
    current: &[[f32; 3]],
    (l, offset): (&SpotLayout, (f32, f32)),
    method: HealMethod,
    black: Option<f32>,
) {
    let weights = stroke_weights(l, &[]);
    let source: Vec<f32> = if l.fill {
        let mut boxed = Vec::with_capacity(l.bw * l.bh);
        for y in l.by..l.by + l.bh {
            for x in l.bx..l.bx + l.bw {
                boxed.push([before.get(x, y); 3]);
            }
        }
        // (an opaque box completes to opaque)
        if boxed.iter().any(|a| a[0] < 1.0) {
            let known = boxed.clone();
            fill_box(&mut boxed, &known, &weights, l.bw, l.bh);
        }
        boxed.iter().map(|a| a[0].clamp(0.0, 1.0)).collect()
    } else {
        let (dx, dy) = read_offset(offset, method);
        // (held to a pixel outside, as `Rgb32f::sample_bilinear` holds it)
        let (max_x, max_y) = (before.width as f32 + 1.0, before.height as f32 + 1.0);
        let mut source = Vec::with_capacity(l.bw * l.bh);
        for y in l.by..l.by + l.bh {
            for x in l.bx..l.bx + l.bw {
                let (px, py) = ((x as f32 + 0.5 + dx).clamp(-1.0, max_x), (y as f32 + 0.5 + dy).clamp(-1.0, max_y));
                source.push(bilinear(before, px, py));
            }
        }
        source
    };
    let pixels = (l.by..l.by + l.bh).flat_map(|y| (l.bx..l.bx + l.bw).map(move |x| (x, y)));
    for ((((x, y), &weight), &sa), &cur) in pixels.zip(&weights).zip(&source).zip(current) {
        if weight <= 0.0 {
            continue;
        }
        let a = alpha.get(x, y);
        if a >= 1.0 && sa >= 1.0 {
            continue;
        }
        let out = a * (1.0 - weight) + sa * weight;
        alpha.set(x, y, out.clamp(0.0, 1.0));
        if out > 1e-6 {
            // `write_spot` wrote cur·(1 − w) + s·w: take s·w back out and blend premultiplied
            let new = img.get(x, y);
            let v: [f32; 3] = std::array::from_fn(|c| (cur[c] * a * (1.0 - weight) + (new[c] - cur[c] * (1.0 - weight)) * sa) / out);
            img.set(x, y, if black.is_some() { v } else { v.map(|c| c.max(0.0)) });
        }
    }
}

/// The pixels [`apply_spot`] reads for `l` with source `offset` in a `w × h` output: the spot's box
/// and its source patch (whole pixels under [`HealMethod::Pinned`], also the bilinear neighbour
/// otherwise), clamped to the image, as [x0, y0, x1, y1). A source past the image's edge reads the
/// edge pixel, which the clamped rectangle holds, so a crop of it renders as the whole image does.
pub fn spot_reads(l: &SpotLayout, offset: (f32, f32), method: HealMethod, w: usize, h: usize) -> [usize; 4] {
    let whole = [0, 0, w, h];
    let t = [l.bx, l.by, l.bx + l.bw, l.by + l.bh].map(|v| v as f64);
    let reach = |d: f32| {
        let d = f64::from(d);
        match method {
            HealMethod::Pinned => (d.round(), d.round()),
            HealMethod::Averaged => (d.floor(), d.ceil() + 1.0),
        }
    };
    let ((x0, x1), (y0, y1)) = (reach(offset.0), reach(offset.1));
    let s = [t[0] + x0, t[1] + y0, t[2] + x1, t[3] + y1];
    if !s.iter().all(|v| v.is_finite()) {
        return whole;
    }
    // (a pixel more on every side)
    let r = [t[0].min(s[0]) - 1.0, t[1].min(s[1]) - 1.0, t[2].max(s[2]) + 1.0, t[3].max(s[3]) + 1.0];
    // Where the source lies past the image's edge, this clamps to the edge itself: `sample_bilinear`
    // clamps its coordinate to the image and reads the edge pixel there, and so does a crop that
    // starts or ends on that edge.
    let clamp = |v: f64, hi: usize| v.clamp(0.0, hi as f64) as usize;
    [clamp(r[0], w), clamp(r[1], h), clamp(r[2], w), clamp(r[3], h)]
}

/// One spot of [`apply`] on `img`, a crop of the output whose pixel (0, 0) is output pixel `origin`;
/// `l` is in output pixels and `offset` is the resolved source offset (auto-chosen already when the
/// spot's is `None`). The crop must hold [`spot_reads`] of the spot. The spot reads its source and
/// target from `img` and writes to it; `black`: see [`apply_signed`].
pub fn apply_spot(img: &mut Rgb32f, origin: (usize, usize), l: SpotLayout, offset: (f32, f32), method: HealMethod, black: Option<f32>) {
    let patches = read_patches(img, origin, &l, offset, method);
    write_spot(img, origin, l, patches, method, black);
}

/// [`apply_spot`] with the spot's source patch and target tone (`patches`, from [`read_patches`])
/// read beforehand, possibly from another image than `img`: the corrected tone is blended against
/// the pixels `img` holds now. `img` must hold the spot's box.
pub fn write_spot(
    img: &mut Rgb32f,
    origin: (usize, usize),
    l: SpotLayout,
    patches: (Vec<[f32; 3]>, Vec<[f32; 3]>),
    method: HealMethod,
    black: Option<f32>,
) {
    // (empty unless the pinned heal will use it: a box too big for its working memory gets the
    // averaged heal without the plane being built)
    let dist = pinned_distances(&l, method);
    let pinned_heal = !dist.is_empty();
    // alpha of the stroke in the box
    let alpha = stroke_weights(&l, &dist);
    let SpotLayout { r, bx: bx0, by: by0, bw, bh, heal, fill, .. } = l;
    let (ox, oy) = origin;
    let (mut src, tgt) = patches;
    if fill {
        fill_box(&mut src, &tgt, &alpha, bw, bh);
    }
    let log = black.map_or(pinned::LogSpace::Floor, pinned::LogSpace::signed);
    let healed = if pinned_heal { pinned::heal(&pinned::Patch { w: bw, h: bh, src: &src, tgt: &tgt, dist: &dist, r, log }) } else { None };
    let pinned_here = healed.is_some();
    if let Some(healed) = healed {
        src = healed;
    }
    let low = if heal && !pinned_here {
        // Tone correction from the spot's *surroundings* only: normalized convolution of
        // (target − source) over pixels outside the stroke (a membrane-like interpolation).
        let outside: Vec<f32> = alpha.iter().map(|a| if *a < 0.02 { 1.0 } else { 0.0 }).collect();
        let diff = Rgb32f {
            width: bw,
            height: bh,
            data: tgt.iter().zip(&src).zip(&outside).map(|((t, s), m)| [(t[0] - s[0]) * m, (t[1] - s[1]) * m, (t[2] - s[2]) * m]).collect(),
        };
        let wts = lightcraft_raster::Plane { width: bw, height: bh, data: outside };
        let sigma = (r * 0.6).max(1.0);
        let (bd, bm) = (lightcraft_raster::blur::gaussian(&diff, sigma), lightcraft_raster::blur::gaussian(&wts, sigma));
        Some(Rgb32f {
            width: bw,
            height: bh,
            data: bd
                .data
                .iter()
                .zip(&bm.data)
                .map(|(d, m)| {
                    let m = m.max(1e-4);
                    [d[0] / m, d[1] / m, d[2] / m]
                })
                .collect(),
        })
    } else {
        None
    };
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            let a = alpha[i];
            if a <= 0.0 {
                continue;
            }
            let mut v = src[i];
            if let Some(l) = &low {
                let d = l.data[i];
                v = [v[0] + d[0], v[1] + d[1], v[2] + d[2]];
            }
            let t = img.get(bx0 + x - ox, by0 + y - oy);
            let o = [t[0] + (v[0] - t[0]) * a, t[1] + (v[1] - t[1]) * a, t[2] + (v[2] - t[2]) * a];
            // (signed: the render clamps after colour noise reduction)
            img.set(bx0 + x - ox, by0 + y - oy, if black.is_some() { o } else { o.map(|c| c.max(0.0)) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both processes' spot rendering (before and from V14).
    const BOTH: [HealMethod; 2] = [HealMethod::Averaged, HealMethod::Pinned];

    /// A hard-edged spot of every mode at opacity 0, in the middle and at a corner, leaves every
    /// pixel as it was, with either heal.
    #[test]
    fn hard_edge_spots_at_zero_opacity_leave_every_pixel_unchanged() {
        for (mode, method) in [SpotMode::Clone, SpotMode::Heal, SpotMode::Remove, SpotMode::Fill].into_iter().flat_map(|m| BOTH.map(|h| (m, h))) {
            for (cx, cy) in [(32.5, 24.5), (0.5, 0.5)] {
                let original = Rgb32f::from_fn(64, 48, |x, y| [0.2 + x as f32 / 128.0, 0.3 + y as f32 / 128.0, 0.4]);
                let mut img = original.clone();
                let frame = Frame::new(64, 48, &DevelopSettings::default(), true);
                let spot = Spot {
                    mode,
                    points: vec![Point::new(cx / 64.0, cy / 48.0)],
                    size: 5.0 / 64.0,
                    feather: 0.0,
                    opacity: 0.0,
                    source_offset: Some(Point::new(8.0 / 64.0, 0.0)),
                };
                apply(&mut img, &[spot], &frame, frame.px_per_long(64), method);
                for (i, (actual, expected)) in img.data.iter().zip(&original.data).enumerate() {
                    assert_eq!(actual, expected, "zero-opacity {mode:?} ({method:?}) at ({cx}, {cy}), pixel {i}");
                }
            }
        }
    }

    /// A hard-edged Clone copies the source inside its radius and leaves the pixels on the radius
    /// unchanged, at two output sizes and with either heal.
    #[test]
    fn hard_edge_clone_copies_inside_and_preserves_pixels_on_the_radius() {
        for ((w, h, cx, cy, radius), method) in
            [(64, 48, 32.5, 24.5, 5.0), (128, 96, 64.5, 48.5, 10.0)].into_iter().flat_map(|c| BOTH.map(|m| (c, m)))
        {
            let original = Rgb32f::from_fn(w, h, |x, y| [0.2 + x as f32 / w as f32, y as f32 / h as f32, 0.4]);
            let mut img = original.clone();
            let frame = Frame::new(w, h, &DevelopSettings::default(), true);
            let spot = Spot {
                mode: SpotMode::Clone,
                points: vec![Point::new(cx / w as f64, cy / h as f64)],
                size: radius / w as f64,
                feather: 0.0,
                opacity: 100.0,
                source_offset: Some(Point::new(0.125, 0.0)),
            };
            apply(&mut img, &[spot], &frame, frame.px_per_long(w), method);
            let (x, y) = (cx as usize, cy as usize);
            assert_eq!(img.get(x, y), original.get(x + w / 8, y), "inside copies the source at {w}px");
            assert_eq!(img.get(x + radius as usize, y), original.get(x + radius as usize, y), "radius stays unchanged at {w}px");
            assert!(img.data.iter().flatten().all(|v| v.is_finite()));
        }
    }

    /// A hard-edged Clone of 6 px radius at (cx, 24) reading `dx` px to the side, on a 64 × 48 image
    /// whose left half is transparent white and right half opaque red.
    fn clone_across_transparency(cx: usize, dx: f64, method: HealMethod) -> (Rgb32f, Plane) {
        let mut img = Rgb32f::from_fn(64, 48, |x, _| if x < 32 { [1.0; 3] } else { [0.5, 0.1, 0.1] });
        let mut alpha = Plane::from_fn(64, 48, |x, _| if x < 32 { 0.0 } else { 1.0 });
        let frame = Frame::new(64, 48, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new((cx as f64 + 0.5) / 64.0, 24.5 / 48.0)],
            size: 6.0 / 64.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(dx / 64.0, 0.0)),
        };
        apply_with_alpha(&mut img, Some(&mut alpha), &[spot], &frame, frame.px_per_long(64), method, None);
        (img, alpha)
    }

    #[test]
    fn a_clone_moves_alpha_with_the_colour() {
        for method in BOTH {
            let (img, alpha) = clone_across_transparency(16, 32.0, method);
            assert!((alpha.get(16, 24) - 1.0).abs() < 1e-5, "{method:?}: an opaque source fills the transparent area");
            let c = img.get(16, 24);
            assert!((c[0] - 0.5).abs() < 1e-4 && (c[1] - 0.1).abs() < 1e-4, "{method:?}: {c:?}");
            assert_eq!((alpha.get(2, 2), alpha.get(60, 2)), (0.0, 1.0), "{method:?}: away from the stroke");
            let (_, alpha) = clone_across_transparency(48, -32.0, method);
            assert!(alpha.get(48, 24) < 1e-5, "{method:?}: a transparent source clears the opaque area");
            assert_eq!((alpha.get(2, 2), alpha.get(60, 2)), (0.0, 1.0), "{method:?}: away from the stroke");
        }
    }

    #[test]
    fn an_opaque_alpha_leaves_the_colours_as_without_it() {
        let frame = Frame::new(64, 48, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(64);
        let original = Rgb32f::from_fn(64, 48, |x, y| [0.2 + (x * 7 % 13) as f32 / 40.0, 0.3 + y as f32 / 128.0, 0.4]);
        for (mode, method) in [SpotMode::Clone, SpotMode::Heal, SpotMode::Fill].into_iter().flat_map(|m| BOTH.map(|h| (m, h))) {
            let spot = Spot {
                mode,
                points: vec![Point::new(0.5, 0.5)],
                size: 6.0 / 64.0,
                feather: 50.0,
                opacity: 100.0,
                source_offset: Some(Point::new(0.2, 0.1)),
            };
            let (mut plain, mut with) = (original.clone(), original.clone());
            let mut alpha = Plane::filled(64, 48, 1.0);
            apply(&mut plain, std::slice::from_ref(&spot), &frame, ppl, method);
            apply_with_alpha(&mut with, Some(&mut alpha), &[spot], &frame, ppl, method, None);
            assert_eq!(with.data, plain.data, "{mode:?} ({method:?})");
            assert!(alpha.data.iter().all(|&a| a == 1.0), "{mode:?} ({method:?})");
        }
    }

    /// Remove with an automatic source erases a black dot on a gentle gradient, with either heal.
    #[test]
    fn remove_erases_a_dot() {
        for method in BOTH {
            // flat grey with a gentle gradient and a black dot in the middle
            let mut img = Rgb32f::from_fn(120, 80, |x, _| [0.2 + x as f32 * 0.001; 3]);
            for y in 36..44 {
                for x in 56..64 {
                    img.set(x, y, [0.0; 3]);
                }
            }
            let frame = Frame::new(120, 80, &DevelopSettings::default(), true);
            let spot = Spot { points: vec![Point::new(0.5, 0.5)], size: 8.0 / 120.0, feather: 30.0, ..Default::default() };
            apply(&mut img, &[spot], &frame, frame.px_per_long(120), method);
            let c = img.get(60, 40);
            assert!((c[0] - 0.26).abs() < 0.03, "{method:?}: {c:?}");
        }
    }

    #[test]
    fn a_negatives_source_is_chosen_on_the_positive() {
        use crate::negative::{positive, scan_of};
        // grey around the spot; further out the left side differs in red and the right in blue: the
        // right is nearer on the scan, the left once converted
        let (around, left, right) = (scan_of([0.5; 3]), scan_of([0.7, 0.5, 0.5]), scan_of([0.5, 0.5, 0.78]));
        let scan = Rgb32f::from_fn(512, 384, |x, y| {
            if (x as f32 + 0.5 - 256.0).hypot(y as f32 + 0.5 - 192.0) < 41.0 {
                around
            } else if x < 256 {
                left
            } else {
                right
            }
        });
        let spot = Spot { points: vec![Point::new(0.5, 0.5)], size: 24.0 / 512.0, ..Default::default() };
        let off = DevelopSettings::default();
        let mut on = off.clone();
        on.negative.enabled = true;
        let pick = |img: &Rgb32f, s: &DevelopSettings| pick_source(img, &crate::SourceInfo::default(), s, &spot, None).unwrap();
        let (of_scan, of_positive) = (pick(&scan, &off), pick(&positive(&scan, &on), &off));
        assert!(of_scan.x > 0.0 && of_positive.x < 0.0, "the fixture tells the scan from the positive: {of_scan:?} {of_positive:?}");
        let got = pick(&scan, &on);
        assert!(got.x < 0.0, "{got:?}, on the positive {of_positive:?}");
    }

    /// Each spot on a crop of what [`spot_reads`] says it reads gives the same pixels in its box as
    /// [`apply`] on the whole image: Heal and Clone, either heal, and a spot cut by the edge whose
    /// source lies past it.
    #[test]
    fn a_spot_on_its_reads_matches_the_whole_image() {
        let (w, h) = (96, 64);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(w);
        let spot = |mode, x: f64, y: f64, off: (f64, f64)| Spot {
            mode,
            points: vec![Point::new(x, y)],
            size: 6.0 / w as f64,
            feather: 50.0,
            opacity: 100.0,
            source_offset: Some(Point::new(off.0, off.1)),
        };
        let spots = [
            spot(SpotMode::Heal, 0.5, 0.5, (0.17, 0.06)),
            spot(SpotMode::Clone, 0.3, 0.4, (-0.11, 0.13)),
            spot(SpotMode::Heal, 0.99, 0.02, (-0.2, 0.2)),
            spot(SpotMode::Heal, 0.03, 0.9, (-0.4, 0.3)),
        ];
        for method in BOTH {
            for spot in &spots {
                let original = Rgb32f::from_fn(w, h, |x, y| {
                    [0.2 + (x * 7 % 13) as f32 / 40.0, 0.1 + (y * 5 % 11) as f32 / 30.0, 0.3 + ((x + y) % 5) as f32 / 20.0]
                });
                let mut whole = original.clone();
                apply(&mut whole, std::slice::from_ref(spot), &frame, ppl, method);
                let l = layout(spot, &frame, w, h, ppl).expect("on the image");
                let offset = l.offset.expect("manual source");
                let [x0, y0, x1, y1] = spot_reads(&l, offset, method, w, h);
                let mut crop = Rgb32f::from_fn(x1 - x0, y1 - y0, |x, y| original.get(x0 + x, y0 + y));
                let (bx, by, bw, bh) = (l.bx, l.by, l.bw, l.bh);
                apply_spot(&mut crop, (x0, y0), l, offset, method, None);
                let mut pasted = original.clone();
                for y in by..by + bh {
                    for x in bx..bx + bw {
                        pasted.set(x, y, crop.get(x - x0, y - y0));
                    }
                }
                assert_eq!(pasted.data, whole.data, "{:?} spot at {:?} ({method:?})", spot.mode, spot.points[0]);
            }
        }
    }

    /// Vertical stripes (period `period` px) with a black blot over the middle.
    fn striped_with_blot(w: usize, h: usize, period: usize) -> Rgb32f {
        let mut img = Rgb32f::from_fn(w, h, |x, _| if (x / period).is_multiple_of(2) { [0.2; 3] } else { [0.7; 3] });
        let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, w as f32 * 0.04);
        for y in 0..h {
            for x in 0..w {
                if (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) < r {
                    img.set(x, y, [0.0; 3]);
                }
            }
        }
        img
    }

    fn fill_spot() -> Spot {
        // a source offset is ignored by Fill
        Spot {
            mode: SpotMode::Fill,
            points: vec![Point::new(0.5, 0.5)],
            size: 0.06,
            feather: 0.0,
            source_offset: Some(Point::new(0.3, 0.0)),
            ..Default::default()
        }
    }

    /// Fill rebuilds the stripes through the blot it covers, and renders the same twice.
    #[test]
    fn fill_rebuilds_structure_deterministically() {
        let (w, h) = (200, 160);
        let mut img = striped_with_blot(w, h, 8);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        apply(&mut img, &[fill_spot()], &frame, frame.px_per_long(w), HealMethod::Pinned);
        // the blot is gone and the stripes continue through it
        let mut err = 0.0f32;
        for x in 90..110 {
            let want = if (x / 8) % 2 == 0 { 0.2 } else { 0.7 };
            err += (img.get(x, 80)[0] - want).abs();
        }
        assert!(err / 20.0 < 0.12, "mean error {}", err / 20.0);
        let mut again = striped_with_blot(w, h, 8);
        apply(&mut again, &[fill_spot()], &frame, frame.px_per_long(w), HealMethod::Pinned);
        assert_eq!(img.data, again.data);
    }

    /// Fill at half size matches the full-size fill box-downscaled (resolution independence).
    #[test]
    fn fill_matches_between_preview_and_export_size() {
        // the same photo at two sizes: the half-size fill matches the full-size one, downsampled
        let (mut big, mut small) = (striped_with_blot(320, 240, 16), striped_with_blot(160, 120, 8));
        let (fb, fs) = (Frame::new(320, 240, &DevelopSettings::default(), true), Frame::new(160, 120, &DevelopSettings::default(), true));
        apply(&mut big, &[fill_spot()], &fb, fb.px_per_long(320), HealMethod::Pinned);
        apply(&mut small, &[fill_spot()], &fs, fs.px_per_long(160), HealMethod::Pinned);
        let (mut err, mut n) = (0.0f32, 0);
        for y in 50..70 {
            for x in 70..90 {
                let b: f32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| big.get(2 * x + dx, 2 * y + dy)[0]).sum::<f32>() / 4.0;
                err += (b - small.get(x, y)[0]).abs();
                n += 1;
            }
        }
        assert!(err / n as f32 <= 0.08, "mean difference {}", err / n as f32);
    }

    /// Fill spots off the image, of size 0, 2 or infinity, or at a NaN position render finite pixels.
    #[test]
    fn fill_survives_hostile_spots() {
        let frame = Frame::new(40, 30, &DevelopSettings::default(), true);
        for (p, size) in [((0.0, 0.0), 2.0), ((-5.0, 9.0), 0.1), ((0.5, 0.5), 0.0), ((f64::NAN, 0.5), 0.1), ((0.5, 0.5), f64::INFINITY)] {
            let mut img = Rgb32f::from_fn(40, 30, |x, _| [x as f32 / 40.0; 3]);
            let spot = Spot { mode: SpotMode::Fill, points: vec![Point::new(p.0, p.1)], size, ..Default::default() };
            apply(&mut img, &[spot], &frame, frame.px_per_long(40), HealMethod::Pinned);
            assert!(img.data.iter().flatten().all(|v| v.is_finite()));
        }
    }

    /// Clone copies the bright source half into a spot on the dark half and leaves pixels away from
    /// the spot alone, with either heal.
    #[test]
    fn clone_copies_source() {
        for method in BOTH {
            let mut img = Rgb32f::from_fn(100, 100, |x, _| if x < 50 { [0.1; 3] } else { [0.9; 3] });
            let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
            let spot = Spot {
                mode: SpotMode::Clone,
                points: vec![Point::new(0.25, 0.5)],
                size: 0.05,
                feather: 0.0,
                source_offset: Some(Point::new(0.5, 0.0)),
                ..Default::default()
            };
            apply(&mut img, &[spot], &frame, frame.px_per_long(100), method);
            assert!(img.get(25, 50)[0] > 0.8, "{method:?}");
            assert!(img.get(5, 50)[0] < 0.2, "{method:?}");
        }
    }

    #[test]
    fn spots_do_not_read_each_others_output() {
        // spot 1 copies bright columns onto the left side; spot 2's source patch
        // overlaps the pixels spot 1 wrote. Each spot must read from the original
        // image, so the result must not depend on spot order.
        let mut base = Rgb32f::from_fn(100, 100, |_, _| [0.1; 3]);
        for x in 68..72 {
            for y in 0..100 {
                base.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.40, 0.0)),
        };
        let spot2 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.60, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(-0.30, 0.0)),
        };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl, HealMethod::Pinned);
        let mut second = base.clone();
        apply(&mut second, &[spot2.clone(), spot1.clone()], &frame, ppl, HealMethod::Pinned);
        assert!(first.get(30, 50)[0] > 0.5, "spot 1 copied the bright columns");
        assert_eq!(first.data, second.data, "spot 2 read spot 1's output when spot 1 ran first");
    }

    #[test]
    fn spots_that_change_nothing_copy_nothing() {
        // a nonempty list whose spots are all outside the window or have zero opacity
        let base = Rgb32f::from_fn(100, 100, |x, y| [x as f32 / 100.0, y as f32 / 100.0, 0.4]);
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot = |x: f64, opacity: f64, source_offset| Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(x, 0.5)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity,
            source_offset,
        };
        let idle = [
            spot(3.0, 100.0, Some(Point::new(-2.7, 0.0))),
            spot(0.5, 0.0, Some(Point::new(0.2, 0.0))),
            spot(0.52, f64::NAN, None),
            spot(-2.0, 100.0, None),
        ];
        let mut img = base.clone();
        apply(&mut img, &idle, &frame, ppl, HealMethod::Pinned);
        assert_eq!(img.data, base.data, "spots that change nothing changed the image");
        assert_eq!(snapshot_bytes(&idle, &frame, 100, 100, ppl), 0, "spots that change nothing copied the image");
    }

    #[test]
    fn auto_source_reads_the_pre_spot_snapshot() {
        // spot 1 copies bright columns onto the left side; spot 2's auto source
        // must choose from the original image, not from pixels spot 1 wrote, so
        // the result must not depend on spot order.
        let mut base = Rgb32f::from_fn(100, 100, |_, _| [0.1; 3]);
        for x in 68..72 {
            for y in 0..100 {
                base.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.40, 0.0)),
        };
        let spot2 = Spot {
            mode: SpotMode::Remove,
            points: vec![Point::new(0.60, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: None,
        };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl, HealMethod::Pinned);
        let mut second = base.clone();
        apply(&mut second, &[spot2.clone(), spot1.clone()], &frame, ppl, HealMethod::Pinned);
        assert_eq!(first.data, second.data, "auto source read spot 1's output when spot 1 ran first");
    }

    fn with_spots(spots: Vec<Spot>) -> DevelopSettings {
        DevelopSettings { spots, ..Default::default() }
    }

    fn spot_at(x: f64, y: f64, size: f64, offset: Option<Point>) -> Spot {
        Spot { points: vec![Point::new(x, y)], size, source_offset: offset, ..Default::default() }
    }

    /// Horizontal stripes: a source level with the target matches it exactly, however far along x.
    fn striped_rows() -> Rgb32f {
        Rgb32f::from_fn(480, 320, |_, y| {
            let v = 0.3 + 0.25 * (y as f32 * 0.35).sin() + 0.15 * (y as f32 * 0.11).sin();
            [v, v * 0.8, v * 0.6]
        })
    }

    /// The source `pick_source` gives `spot` takes the box the stroke writes (clipped to the photo) inside the
    /// photo, give or take a proxy pixel.
    fn assert_source_stays_inside(img: &Rgb32f, spot: &Spot) {
        let off = pick_source(img, &crate::SourceInfo::default(), &DevelopSettings::default(), spot, None)
            .unwrap_or_else(|| panic!("no source for {spot:?}"));
        let (rx, ry) = (spot.size, spot.size * img.width as f64 / img.height as f64);
        let span = |f: fn(&Point) -> f64, r: f64| {
            let lo = spot.points.iter().map(f).fold(f64::INFINITY, f64::min) - r;
            let hi = spot.points.iter().map(f).fold(f64::NEG_INFINITY, f64::max) + r;
            (lo.max(0.0), hi.min(1.0))
        };
        let ((x0, x1), (y0, y1)) = (span(|p| p.x, rx), span(|p| p.y, ry));
        let tol = 0.004;
        assert!(
            x0 + off.x >= -tol && x1 + off.x <= 1.0 + tol && y0 + off.y >= -tol && y1 + off.y <= 1.0 + tol,
            "the source {off:?} of {:?} leaves the photo (box {x0:.3}..{x1:.3} x {y0:.3}..{y1:.3})",
            spot.points
        );
    }

    #[test]
    fn a_source_picked_near_an_edge_stays_inside_the_photo() {
        let img = striped_rows();
        for at in [(0.01, 0.5), (0.99, 0.5), (0.5, 0.01), (0.5, 0.99), (0.01, 0.01), (0.99, 0.99)] {
            assert_source_stays_inside(&img, &spot_at(at.0, at.1, 0.03, None));
        }
    }

    #[test]
    fn a_source_picked_for_a_stroke_running_into_an_edge_stays_inside_the_photo() {
        let img = striped_rows();
        // into each edge, and out from one
        for (from, to) in
            [((0.3, 0.5), (0.01, 0.5)), ((0.7, 0.5), (0.99, 0.5)), ((0.5, 0.3), (0.5, 0.01)), ((0.5, 0.7), (0.5, 0.99)), ((0.99, 0.5), (0.7, 0.5))]
        {
            let spot = Spot { points: vec![Point::new(from.0, from.1), Point::new(to.0, to.1)], size: 0.03, ..Default::default() };
            assert_source_stays_inside(&img, &spot);
        }
    }

    #[test]
    fn a_source_picked_for_a_long_stroke_stays_off_the_stroke() {
        // a dark thin diagonal line on plain grey, brushed over end to end
        let (w, h) = (512usize, 384usize);
        let (a, b) = ((60.0f32, 50.0f32), (450.0f32, 330.0f32));
        let img = Rgb32f::from_fn(w, h, |x, y| {
            let (px, py) = (x as f32 - a.0, y as f32 - a.1);
            let (vx, vy) = (b.0 - a.0, b.1 - a.1);
            let t = ((px * vx + py * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            let d = ((px - vx * t).powi(2) + (py - vy * t).powi(2)).sqrt();
            let v = if d < 1.5 { 0.1 } else { 0.5 + 0.01 * (x as f32 * 0.3).sin() * (y as f32 * 0.2).cos() };
            [v; 3]
        });
        let points: Vec<Point> = (0..48)
            .map(|i| {
                let t = 0.05 + 0.9 * i as f64 / 47.0;
                Point::new((a.0 as f64 + (b.0 - a.0) as f64 * t) / w as f64, (a.1 as f64 + (b.1 - a.1) as f64 * t) / h as f64)
            })
            .collect();
        let spot = Spot { points, size: 0.012, ..Default::default() };
        assert_source_stays_inside(&img, &spot);
        let off = pick_source(&img, &crate::SourceInfo::default(), &DevelopSettings::default(), &spot, None).unwrap();
        let (rx, ry) = (spot.size, spot.size * w as f64 / h as f64);
        for p in &spot.points {
            for q in &spot.points {
                let (dx, dy) = ((p.x + off.x - q.x) / rx, (p.y + off.y - q.y) / ry);
                assert!(dx.hypot(dy) >= 1.8, "the shifted stroke comes within {:.2} radii of the stroke itself", dx.hypot(dy));
            }
        }
    }

    #[test]
    fn an_automatic_stroke_source_cannot_grow_a_native_window_past_its_limit() {
        // The closed loop collides with every nearby offset. The far rings clear it, but only
        // fit the read window when the thumbnail is treated as the original.
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let points = [(206.0, 206.0), (306.0, 206.0), (306.0, 306.0), (206.0, 306.0), (206.0, 206.0)].map(|(x, y)| Point::new(x / 512.0, y / 512.0));
        let spot = Spot { points: points.to_vec(), size: 2.0 / 512.0, ..Default::default() };
        let d = DevelopSettings::default();
        let n = 3 * MAX_SPOT_SPAN;
        let frame = Frame::new(n, n, &d, true);
        let ppl = frame.px_per_long(n);
        let l = layout(&spot, &frame, n, n, ppl).expect("the stroke is in frame");
        let win = crate::PixelWindow { x: l.bx, y: l.by, w: l.bw, h: l.bh };
        let reads = |offset| {
            let d = with_spots(vec![Spot { source_offset: Some(offset), ..spot.clone() }]);
            window_for_reads_checked(&d, &frame, n, n, ppl, win)
        };
        let thumbnail_pick = pick_source(&img, &crate::SourceInfo::default(), &d, &spot, None).expect("a far source fits the thumbnail");
        assert!(reads(thumbnail_pick).is_none());
        let info = crate::SourceInfo { native_size: Some((n, n)), ..Default::default() };
        let native_pick = pick_source(&img, &info, &d, &spot, None).expect("a nearby fallback fits at native size");
        assert!(reads(native_pick).is_some());
    }

    #[test]
    fn far_stroke_sources_can_fit_a_read_window_in_a_larger_frame() {
        let span = MAX_SPOT_SPAN;
        let d = DevelopSettings::default();
        let spot = Spot {
            points: [(0.4, 0.4), (0.6, 0.4), (0.6, 0.6), (0.4, 0.6), (0.4, 0.4)].map(|(x, y)| Point::new(x, y)).to_vec(),
            size: 2.0 / 512.0,
            ..Default::default()
        };
        for ((w, h), (fw, fh)) in [((512, 256), (2 * span, span)), ((256, 512), (span, 2 * span))] {
            let img = Rgb32f::from_fn(w, h, |_, _| [0.0; 3]);
            let info = crate::SourceInfo { native_size: Some((fw, fh)), ..Default::default() };
            let off = pick_source(&img, &info, &d, &spot, None).expect("a far source fits at native size");
            assert!((off.x * w as f64).hypot(off.y * h as f64) > 4.21 * 512.0 * spot.size, "a far source fits for {fw} × {fh}: {off:?}");
            let frame = Frame::new(fw, fh, &d, true);
            let ppl = frame.px_per_long(fw);
            let with_source = with_spots(vec![Spot { source_offset: Some(off), ..spot.clone() }]);
            let l = layout(&with_source.spots[0], &frame, fw, fh, ppl).expect("the stroke is in frame");
            let (dx, dy) = read_offset(l.offset.expect("the chosen offset"), HealMethod::of(&d));
            let (x0, y0) = l.pts[0];
            let (x1, y1) = l.pts[2];
            let clearance = (dx.abs() - (x1 - x0)).max(0.0).hypot((dy.abs() - (y1 - y0)).max(0.0));
            assert!(clearance >= 2.0 * l.r, "the far source clears the loop for {fw} × {fh}: {off:?}");
            let win = crate::PixelWindow { x: l.bx, y: l.by, w: l.bw, h: l.bh };
            assert!(window_for_reads_checked(&with_source, &frame, fw, fh, ppl, win).is_some(), "the far source fits the native read window");
        }
    }

    #[test]
    fn an_oversized_remove_stroke_keeps_a_nearby_source_handle() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let n = 3 * MAX_SPOT_SPAN;
        let info = crate::SourceInfo { native_size: Some((n, n)), ..Default::default() };
        // The loop is wider than the native window and a clear source would need a far ring.
        let points = [(128.0, 206.0), (312.0, 206.0), (312.0, 306.0), (128.0, 306.0), (128.0, 206.0)].map(|(x, y)| Point::new(x / 512.0, y / 512.0));
        let mut spot = Spot { points: points.to_vec(), size: 2.0 / 512.0, mode: SpotMode::Remove, ..Default::default() };
        let mut d = DevelopSettings::default();
        let frame = Frame::new(n, n, &d, true);
        let off = pick_source(&img, &info, &d, &spot, None).expect("the oversized stroke keeps its source handle");
        assert!(off.x.hypot(off.y) <= 4.21 * spot.size, "the source stays on a nearby ring: {off:?}");
        spot.source_offset = Some(off);
        d.spots = vec![spot];
        let win = crate::PixelWindow { x: n / 4, y: n * 206 / 512, w: 1, h: 1 };
        assert!(window_for_reads_checked(&d, &frame, n, n, frame.px_per_long(n), win).is_none());
    }

    #[test]
    fn a_stroke_that_uses_the_entire_span_keeps_a_nearby_source_handle() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let n = 2 * MAX_SPOT_SPAN;
        let info = crate::SourceInfo { native_size: Some((n, n)), ..Default::default() };
        let size = 2.0 / 512.0;
        let (a, b) = (0.25 + 2.0 * size, 0.75 - 2.0 * size);
        let spot = Spot { points: vec![Point::new(a, a), Point::new(b, b)], size, ..Default::default() };
        let d = DevelopSettings::default();
        let frame = Frame::new(n, n, &d, true);
        let ppl = frame.px_per_long(n);
        let l = layout(&spot, &frame, n, n, ppl).expect("the stroke is in frame");
        assert_eq!((l.bw, l.bh), (MAX_SPOT_SPAN, MAX_SPOT_SPAN));
        let off = pick_source(&img, &info, &d, &spot, None).expect("the stroke keeps its source handle");
        assert!((2.39 * size..=4.21 * size).contains(&off.x.hypot(off.y)), "the source stays on a nearby ring: {off:?}");
        assert!((off.x - off.y).abs() / std::f64::consts::SQRT_2 >= 2.0 * size, "the pin clears the diagonal");
        let d = with_spots(vec![Spot { source_offset: Some(off), ..spot }]);
        let win = crate::PixelWindow { x: l.bx, y: l.by, w: l.bw, h: l.bh };
        assert!(window_for_reads_checked(&d, &frame, n, n, ppl, win).is_none(), "the source needs more room than the target");
    }

    #[test]
    fn a_stroke_source_at_the_native_span_limit_leaves_room_for_bilinear_reads() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let n = 3 * MAX_SPOT_SPAN;
        let info = crate::SourceInfo { native_size: Some((n, n)), ..Default::default() };
        let span = MAX_SPOT_SPAN as f64;
        let r = span * (1250.1 / 8192.0);
        // The first ring's horizontal offset fits if rounded to the nearest pixel. Its extra
        // bilinear neighbour takes the read window past the limit.
        let width = span - (2.4 * r).round();
        let mid = n as f64 / 2.0;
        let points = [Point::new(mid + 2.0 * r + 0.25, mid), Point::new(mid + width - 2.0 * r - 0.25, mid + span / 6.0)]
            .map(|p| Point::new(p.x / n as f64, p.y / n as f64));
        let mut spot = Spot { points: points.to_vec(), size: r / n as f64, ..Default::default() };
        let mut d = DevelopSettings { process: Process::V14.version(), ..Default::default() };
        let frame = Frame::new(n, n, &d, true);
        let ppl = frame.px_per_long(n);
        let l = layout(&spot, &frame, n, n, ppl).expect("the stroke is in frame");
        let win = crate::PixelWindow { x: l.bx, y: l.by, w: l.bw, h: l.bh };
        spot.source_offset = pick_source(&img, &info, &d, &spot, None);
        assert!(spot.source_offset.is_some());
        d.spots = vec![spot.clone()];
        assert_eq!(window_for_reads_checked(&d, &frame, n, n, ppl, win).expect("rounded offset fits").w, MAX_SPOT_SPAN);
        d.process = Process::V13.version();
        assert!(window_for_reads_checked(&d, &frame, n, n, ppl, win).is_none(), "that source needs one more pixel");
        d.spots[0].source_offset = Some(pick_source(&img, &info, &d, &spot, None).expect("another source leaves room"));
        assert!(window_for_reads_checked(&d, &frame, n, n, ppl, win).is_some());
    }

    #[test]
    fn a_pinned_stroke_source_stays_clear_after_rounding() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let slope = 3.0_f64.sqrt();
        let points = (0..=200)
            .map(|i| {
                let x = 0.2 * f64::from(i);
                Point::new((100.0 + x) / 512.0, (100.0 + slope * x) / 512.0)
            })
            .collect();
        let spot = Spot { points, size: 1.0 / 512.0, ..Default::default() };
        let d = DevelopSettings { process: Process::V14.version(), ..Default::default() };
        for native_size in [None, Some((1024, 1024))] {
            let info = crate::SourceInfo { native_size, ..Default::default() };
            let off = pick_source(&img, &info, &d, &spot, None).expect("a clear source fits");
            for size in 512..=native_size.map_or(512, |(w, _)| w) {
                let size = size as f64;
                let radius = size * spot.size;
                let (dx, dy) = ((off.x * size).round(), (off.y * size).round());
                let clearance = (slope * dx - dy).abs() / slope.hypot(1.0);
                assert!(clearance >= 2.0 * radius, "at {size} px, the rounded source shift ({dx}, {dy}) clears the stroke by {clearance} px");
            }
        }
    }

    #[test]
    fn a_pinned_stroke_source_stays_clear_at_half_the_proxy_size() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let mut spot = Spot {
            points: vec![Point::new(200.0 / 512.0, 100.0 / 512.0), Point::new(200.0 / 512.0, 450.0 / 512.0)],
            size: 1.0 / 512.0,
            ..Default::default()
        };
        let d = DevelopSettings { process: Process::V14.version(), ..Default::default() };
        spot.source_offset = pick_source(&img, &crate::SourceInfo::default(), &d, &spot, None);
        let frame = Frame::new(512, 512, &d, true);
        let l = layout(&spot, &frame, 256, 256, frame.px_per_long(256)).expect("the stroke is in frame");
        let (dx, _) = read_offset(l.offset.expect("a clear source fits"), HealMethod::of(&d));
        assert!(dx.abs() >= 2.0 * l.r, "the rounded source shift {dx} px must clear the stroke at half size");
    }

    #[test]
    fn a_source_picked_for_a_grouped_diagonal_stays_off_the_stroke() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let d = DevelopSettings { process: Process::V13.version(), ..Default::default() };
        for (count, size, jitter) in [(258, 1.0 / 512.0, 0.0), (5001, 0.001, 0.0), (5001, 0.001, 0.05)] {
            let points = (0..count)
                .map(|i| {
                    let p = 20.0 + 470.0 * f64::from(i) / f64::from(count - 1);
                    let dy = if i % 2 == 0 { jitter } else { -jitter };
                    Point::new(p / 512.0, (p + dy) / 512.0)
                })
                .collect();
            let spot = Spot { points, size, ..Default::default() };
            let off = pick_source(&img, &crate::SourceInfo::default(), &d, &spot, None).expect("a clear source fits");
            // The far rings cannot fit. The collision budget must leave room to check nearby
            // sources even when the input has thousands of bends along the line.
            let clearance = ((off.x - off.y).abs() * 512.0 - 2.0 * jitter) / std::f64::consts::SQRT_2;
            assert!(clearance >= 2.0, "source {off:?} for {count} points clears the stroke by {clearance} px");
        }
    }

    #[test]
    fn a_source_picked_for_a_stroke_keeps_clear_of_short_bends() {
        let img = Rgb32f::from_fn(512, 512, |_, _| [0.0; 3]);
        let pts = [(200.0, 100.0), (200.0, 450.0), (200.0, 100.0), (200.0, 450.0), (200.0, 100.0), (202.4, 100.0), (200.0, 100.0)]
            .map(|(x, y)| Point::new(x, y));
        let points = pts.map(|p| Point::new(p.x / 512.0, p.y / 512.0)).to_vec();
        let spot = Spot { points, size: 1.0 / 512.0, ..Default::default() };
        for process in [Process::V13, Process::V14] {
            let d = DevelopSettings { process: process.version(), ..Default::default() };
            let off = pick_source(&img, &crate::SourceInfo::default(), &d, &spot, None).expect("a clear source fits");
            assert!(off.x.hypot(off.y) * 512.0 < 4.21, "a nearby source fits: {off:?}");
            let (dx, dy) = (off.x * 512.0, off.y * 512.0);
            let (dx, dy) = if process == Process::V14 { (dx.round(), dy.round()) } else { (dx, dy) };
            // The shift must separate the vertical legs and clear the horizontal tip. When
            // both components have the same sign, the tip also has a vertical gap to the leg.
            let tip_gap = (dx.abs() - 2.4).max(0.0);
            let vertical_gap = if dx * dy > 0.0 { dy.abs() } else { 0.0 };
            assert!(dx.abs() >= 2.0 && tip_gap.hypot(vertical_gap) >= 2.0, "source intersects the stroke: {off:?}");
        }
    }

    #[test]
    fn stroke_collision_checks_segment_crossings_and_grouped_bends() {
        let pts = [Point::ZERO, Point::new(10.0, 0.0), Point::new(10.0, 10.0)];
        let path = collision_groups(&pts);
        assert!(overlaps_itself(&path, (-5.0, -5.0), 2.0), "the shifted upright crosses the horizontal segment");
        assert!(!overlaps_itself(&path, (5.0, -5.0), 2.0));

        let mut pts = vec![Point::ZERO; MAX_PATH_GROUPS + 3];
        pts[1] = Point::new(0.0, 10.0);
        let path = collision_groups(&pts);
        assert!(overlaps_itself(&path, (0.0, 9.0), 2.0), "the bend inside a group reaches the shifted path");
        assert!(!overlaps_itself(&path, (3.0, 0.0), 2.0));
    }

    #[test]
    fn a_spot_without_a_source_renders_the_same_source_as_before() {
        // the first point's best source, near the edge or not (saved spots keep their look)
        let img = striped_rows();
        let (info, d) = (crate::SourceInfo::default(), DevelopSettings::default());
        let proxy = SourceProxy::new(&img, &info, &d).unwrap();
        let spot = spot_at(0.5, 0.5, 0.03, None);
        assert_eq!(proxy.pick(&spot, None), proxy.pick_for_stroke(&spot, None, &d, &info), "away from the edges both agree");
        let spot = spot_at(0.99, 0.5, 0.03, None);
        assert_eq!(proxy.pick(&spot, None), None, "the render of a saved spot at the edge has no source of its own");
    }

    #[test]
    fn a_window_grows_to_hold_the_spots_that_touch_it_and_their_sources() {
        use crate::PixelWindow;
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(4000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // none: the window is left alone
        assert_eq!(window_for_reads(&with_spots(vec![]), &frame, 4000, 3000, ppl, win), win);
        // a spot far away is no business of this window
        let far = spot_at(0.9, 0.9, 0.01, Some(Point::new(0.02, 0.0)));
        assert_eq!(window_for_reads(&with_spots(vec![far]), &frame, 4000, 3000, ppl, win), win);
        // a spot inside it, reading from 300 px to the right, widens it to the source
        let near = spot_at(0.30, 0.38, 0.01, Some(Point::new(0.075, 0.0)));
        let g = window_for_reads(&with_spots(vec![near]), &frame, 4000, 3000, ppl, win);
        assert!(g.x <= win.x && g.x + g.w >= 1200 + 300 + 80 && g.y <= win.y && g.y + g.h >= win.y + win.h, "{g:?}");
        // a spot that only reaches in with its edge counts too
        let edge = spot_at(0.24, 0.38, 0.01, Some(Point::new(-0.05, 0.0)));
        assert!(window_for_reads(&with_spots(vec![edge]), &frame, 4000, 3000, ppl, win).x < win.x);
    }

    #[test]
    fn spot_windows_are_bounded_and_survive_hostile_spots() {
        use crate::PixelWindow;
        let frame = Frame::new(40_000, 30_000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(40_000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // a spot whose source is a long way off would need an enormous window: not granted
        let wide = spot_at(0.03, 0.04, 0.01, Some(Point::new(0.6, 0.0)));
        let g = window_for_reads(&with_spots(vec![wide]), &frame, 40_000, 30_000, ppl, win);
        assert!(g.w <= MAX_SPOT_SPAN && g.h <= MAX_SPOT_SPAN, "{g:?}");
        for bad in [f64::NAN, f64::INFINITY, 1e300, -1e300] {
            let s = spot_at(bad, bad, bad, Some(Point::new(bad, bad)));
            let g = window_for_reads(&with_spots(vec![s]), &frame, 40_000, 30_000, ppl, win);
            assert_eq!(g, win);
        }
        let empty = Spot { points: vec![], ..Default::default() };
        assert_eq!(window_for_reads(&with_spots(vec![empty]), &frame, 40_000, 30_000, ppl, win), win);
    }

    // Given an Auto Mask stroke reaching into the window, the window grows to hold all of it
    #[test]
    fn a_window_grows_to_hold_an_auto_mask_stroke() {
        use crate::PixelWindow;
        use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(4000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let stroke =
            |auto| BrushStroke { points: vec![Point::new(0.30, 0.38), Point::new(0.5, 0.38)], size: 0.01, auto_mask: auto, ..Default::default() };
        let mask = |auto| Mask {
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke(auto)] } }],
            ..Default::default()
        };
        let plain = DevelopSettings { masks: vec![mask(false)], ..Default::default() };
        assert_eq!(window_for_reads(&plain, &frame, 4000, 3000, ppl, win), win, "a plain stroke reads nothing around it");
        let auto = DevelopSettings { masks: vec![mask(true)], ..Default::default() };
        let g = window_for_reads(&auto, &frame, 4000, 3000, ppl, win);
        // the dabs near the window, not the whole stroke (it runs on to x = 2000)
        assert!(g.x <= 1000 && g.x + g.w > 1400 && g.x + g.w < 1700, "{g:?}");
        // a window at the far end of a long stroke does not grow back along all of it
        let far = window_for_reads(&auto, &frame, 4000, 3000, ppl, PixelWindow { x: 1900, ..win });
        assert!(far.x > 1500, "{far:?}");
        // a hidden mask reads nothing
        let hidden = DevelopSettings { masks: vec![Mask { visible: false, ..auto.masks[0].clone() }], ..Default::default() };
        assert_eq!(window_for_reads(&hidden, &frame, 4000, 3000, ppl, win), win);
    }

    /// A window holds exactly the pixels [`apply`] reads with a weight, whatever the spot's sub-pixel
    /// position and offset: the whole pixels V14 rounds the offset to, and the bilinear neighbours before it.
    /// One pixel short, the window's edge pixel was read instead and a tile differed from the whole
    /// render; one pixel more refused windows that fit at the span limit.
    #[test]
    fn a_window_holds_every_source_pixel_a_spot_reads() {
        use crate::PixelWindow;
        let (fw, fh) = (4000, 3000);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        // whole pixels read along one axis from box start `b`, length `n`, offset `o`
        let reads = |b: usize, n: usize, o: f32, method: HealMethod| -> (i64, i64) {
            let at = |i: usize| (b + i) as f32 + o;
            match method {
                HealMethod::Pinned => (b as i64 + o.round() as i64, (b + n - 1) as i64 + o.round() as i64),
                HealMethod::Averaged => {
                    let last = at(n - 1);
                    (at(0).floor() as i64, last.floor() as i64 + i64::from(last.fract() > 0.0))
                }
            }
        };
        for i in 0..40 {
            let f = f64::from(i) / 40.0;
            let (cx, cy) = (2000.0 + 7.0 * f, 1500.0 + 3.0 * f);
            let (ox, oy) = (300.0 + 11.0 * f, -200.0 - 5.0 * f);
            let spot = spot_at(cx / 4000.0, cy / 3000.0, 12.3 / 4000.0, Some(Point::new(ox / 4000.0, oy / 3000.0)));
            let win = PixelWindow { x: 1995, y: 1495, w: 10, h: 10 };
            let l = layout(&spot, &frame, fw, fh, ppl).expect("a spot inside the image");
            let (dx, dy) = l.offset.expect("an explicit source");
            for process in [Process::V13, Process::V14] {
                let s = DevelopSettings { process: process.version(), ..with_spots(vec![spot.clone()]) };
                let method = HealMethod::of(&s);
                let g = window_for_reads(&s, &frame, fw, fh, ppl, win);
                let ((x0, x1), (y0, y1)) = (reads(l.bx, l.bw, dx, method), reads(l.by, l.bh, dy, method));
                // the target box and the pixels its source is read from, and nothing more
                let want = (l.bx.min(x0 as usize), l.by.min(y0 as usize), (l.bx + l.bw).max(x1 as usize + 1), (l.by + l.bh).max(y1 as usize + 1));
                assert_eq!((g.x, g.y, g.x + g.w, g.y + g.h), want, "{process:?}, step {i}: reads x {x0}..={x1}, y {y0}..={y1}");
            }
        }
    }

    // Given a Heal box too big for the pinned heal's working memory, `apply` builds no distance plane
    // for it (the averaged heal, which it falls back to, doesn't read one)
    #[test]
    fn an_oversized_heal_box_builds_no_distance_plane() {
        let l = |bw, bh, heal| SpotLayout {
            r: 4.0,
            pts: vec![(2.0, 2.0)],
            offset: Some((8.0, 0.0)),
            bx: 0,
            by: 0,
            bw,
            bh,
            inner: 2.0,
            opacity: 1.0,
            heal,
            fill: false,
        };
        for (bw, bh) in [(MAX_SPOT_SPAN, MAX_SPOT_SPAN), (usize::MAX, 2)] {
            assert_eq!(pinned_distances(&l(bw, bh, true), HealMethod::Pinned).capacity(), 0, "{bw} × {bh}");
        }
        // a box that fits gets one, for the pinned heal only
        assert_eq!(pinned_distances(&l(16, 8, true), HealMethod::Pinned).len(), 16 * 8);
        assert_eq!(pinned_distances(&l(16, 8, true), HealMethod::Averaged).capacity(), 0);
        assert_eq!(pinned_distances(&l(16, 8, false), HealMethod::Pinned).capacity(), 0);
    }

    // Given a window that would have to grow past the cap, there is no answer (never a wrong one)
    #[test]
    fn a_window_that_cannot_hold_what_it_reads_is_refused() {
        use crate::PixelWindow;
        let frame = Frame::new(40_000, 30_000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(40_000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let far = with_spots(vec![spot_at(0.03, 0.04, 0.01, Some(Point::new(0.6, 0.0)))]);
        assert_eq!(window_for_reads_checked(&far, &frame, 40_000, 30_000, ppl, win), None);
        let near = with_spots(vec![spot_at(0.03, 0.04, 0.01, Some(Point::new(0.02, 0.0)))]);
        assert!(window_for_reads_checked(&near, &frame, 40_000, 30_000, ppl, win).is_some());
        // a spot that doesn't touch the window is no business of it, however far it reads
        let elsewhere = with_spots(vec![spot_at(0.9, 0.9, 0.01, Some(Point::new(-0.8, 0.0)))]);
        assert_eq!(window_for_reads_checked(&elsewhere, &frame, 40_000, 30_000, ppl, win), Some(win));
    }

    #[test]
    fn overlapping_spots_preserve_earlier_correction() {
        // Two overlapping clone spots at the same target: the first paints it
        // bright, the second paints it half-dark. Blending against the pre-spot
        // snapshot resets the pixel to the original (the last spot wins); blending
        // against the current output preserves the earlier correction.
        let mut img = Rgb32f::from_fn(100, 100, |_, _| [0.1; 3]);
        for y in 60..62 {
            for x in 60..62 {
                img.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.5, 0.5)],
            size: 10.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.1, 0.1)),
        };
        let spot2 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.5, 0.5)],
            size: 10.0 / 100.0,
            feather: 0.0,
            opacity: 50.0,
            source_offset: Some(Point::new(0.0, 0.0)),
        };
        apply(&mut img, &[spot1, spot2], &frame, ppl, HealMethod::Pinned);
        let c = img.get(50, 50);
        assert!(c[0] > 0.4, "second spot should blend against the current output, preserving the first correction: {c:?}");
    }

    #[test]
    fn overlapping_spot_reads_source_from_snapshot_not_prior_output() {
        // Spot 1 copies bright columns onto the left quarter. Spot 2's source patch
        // overlaps the pixels spot 1 wrote. Spot 2 must read from the pre-spot
        // snapshot, so its source is the original dark pixels, not spot 1's output.
        let base = Rgb32f::from_fn(100, 100, |x, _| if x < 50 { [0.1; 3] } else { [0.9; 3] });
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 10.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.30, 0.0)),
        };
        let spot2 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.40, 0.50)],
            size: 10.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(-0.10, 0.0)),
        };
        let mut img = base.clone();
        apply(&mut img, &[spot1.clone(), spot2.clone()], &frame, ppl, HealMethod::Pinned);
        // Spot 2's target covers x in [30, 50]. Its source reads from x in [20, 40]
        // (offset -10). Those pixels were overwritten by spot 1 with bright values,
        // but spot 2 must read from the snapshot, so they are dark (original x < 50).
        let c = img.get(35, 50);
        assert!(c[0] < 0.5, "spot 2 read spot 1's output instead of the snapshot: {c:?}");
    }

    #[test]
    fn overlapping_spots_with_auto_source_are_order_independent() {
        // Spot 1 copies bright columns onto the left side. Spot 2 is a Remove spot
        // whose automatic source must be chosen from the pre-spot snapshot, so its
        // result (and the preserved earlier correction) must not depend on order.
        let mut base = Rgb32f::from_fn(100, 100, |_, _| [0.1; 3]);
        for x in 68..72 {
            for y in 0..100 {
                base.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.40, 0.0)),
        };
        let spot2 = Spot {
            mode: SpotMode::Remove,
            points: vec![Point::new(0.60, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: None,
        };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl, HealMethod::Pinned);
        let mut second = base.clone();
        apply(&mut second, &[spot2.clone(), spot1.clone()], &frame, ppl, HealMethod::Pinned);
        assert_eq!(first.data, second.data, "overlapping spots with auto source depended on order");
        assert!(first.get(30, 50)[0] > 0.5, "earlier clone correction was lost: {:?}", first.get(30, 50));
    }

    /// Thousands of spots that each cover the whole photo (from a sidecar, preset or agent): only the first that fit
    /// the area limit render, the same ones at an export's size, a preview's and in a zoomed window, so the render's
    /// work is bounded (#2556).
    #[test]
    fn hostile_spot_lists_render_only_the_spots_within_the_area_limit() {
        let hostile: Vec<Spot> = (0..4000)
            .map(|i| Spot {
                mode: if i % 2 == 0 { SpotMode::Clone } else { SpotMode::Heal },
                points: vec![Point::new(0.5, 0.5)],
                size: 2.0,
                feather: 50.0,
                opacity: 50.0,
                source_offset: Some(Point::new(0.01 * f64::from(i % 7) - 0.03, 0.02 * f64::from(i % 5) - 0.04)),
            })
            .collect();
        let settings = |spots: &[Spot], crop: Rect| {
            let mut s = DevelopSettings { spots: spots.to_vec(), ..DevelopSettings::default() };
            s.crop.geometry.rect = crop;
            s
        };
        let src =
            Rgb32f::from_fn(48, 32, |x, y| [0.2 + (x * 7 % 13) as f32 / 40.0, 0.1 + (y * 5 % 11) as f32 / 30.0, 0.3 + ((x + y) % 5) as f32 / 20.0]);
        let info = crate::SourceInfo::default();
        // whole-photo spots, and small spots that each cover a 10% crop (a render scales the crop up to the output)
        let small: Vec<Spot> = hostile.iter().cycle().take(8192).map(|sp| Spot { size: 0.05, ..sp.clone() }).collect();
        for (spots, crop) in [(&hostile, Rect::UNIT), (&small, Rect::new(0.45, 0.45, 0.55, 0.55))] {
            let all = settings(spots, crop);
            let n = rendered(&all, &view(&all, 48, 32, None)).len();
            assert!(n > 0 && n < spots.len(), "{n} of {} render", spots.len());
            let first = settings(&spots[..n], crop);
            let mut window = crate::RenderRequest::fit(48, 32);
            window.window = Some(crate::PixelWindow { x: 8, y: 4, w: 20, h: 12 });
            // (and the crop tool's view of the whole photo)
            let uncropped = crate::RenderRequest { apply_crop: false, ..crate::RenderRequest::fit(48, 32) };
            for req in [crate::RenderRequest::fit(48, 32), crate::RenderRequest::fit(24, 16), window, uncropped] {
                let (a, b) = (crate::render(&src, &info, &all, &req).image, crate::render(&src, &info, &first, &req).image);
                assert_eq!(a.data, b.data, "the spots past the limit are left out of a {}x{} render", a.width, a.height);
            }
        }
    }

    /// A turned crop is measured in the output's axes: a spot anywhere in what the render shows counts its share of the
    /// crop (#2556).
    #[test]
    fn a_turned_crop_holds_every_spot_it_shows() {
        // (an angle past ±45° turns the render's crop by 45°: `CropGeometry::bounded`)
        for angle in [-70.0, -40.0, -12.0, 0.0, 7.0, 30.0, 60.0, 90.0] {
            for (w, h) in [(300, 200), (200, 300)] {
                let mut s = DevelopSettings::default();
                s.crop.geometry = lightcraft_geom::CropGeometry { rect: Rect::new(0.55, 0.2, 0.7, 0.35), angle };
                let v = view(&s, w, h, None);
                let frame = Frame::new(w, h, &s, true);
                let (ow, oh) = frame.fit(400, 400);
                let to = frame.out_to_norm(ow, oh);
                for (fx, fy) in [(0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9), (0.5, 0.5)] {
                    let p = to.apply(Point::new(fx * ow as f64, fy * oh as f64));
                    let spot = Spot { points: vec![p], size: 0.005, ..Spot::default() };
                    assert!(spot.area_in(&v) > lightcraft_develop::MIN_SPOT_AREA, "{angle} {w}x{h} at {fx},{fy}: {p:?}");
                }
            }
        }
    }

    /// A spot counts at least the share of the output its box covers as a render lays it out: a thin stroke on a
    /// turned crop lays out the box around it turned into the output's axes, mirrored or not, with a perspective
    /// correction or without (#2556).
    #[test]
    fn a_spot_counts_the_box_a_render_lays_out() {
        let stroke = |mode: SpotMode, (x0, y0): (f64, f64), (x1, y1): (f64, f64)| Spot {
            mode,
            points: (0..=40).map(|k| Point::new(x0 + (x1 - x0) * f64::from(k) / 40.0, y0 + (y1 - y0) * f64::from(k) / 40.0)).collect(),
            size: 0.001,
            ..Spot::default()
        };
        // (a centred crop, and one off the centre, which a turn the wrong way round would undercount)
        for (rect, angle) in [Rect::new(0.2, 0.2, 0.8, 0.8), Rect::new(0.35, 0.4, 0.85, 0.75)]
            .into_iter()
            .flat_map(|r| [-45.0, -30.0, -14.0, -7.0, 0.0, 12.0, 45.0].map(|a| (r, a)))
        {
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                for upright in [false, true] {
                    for (w, h) in [(600, 600), (600, 400), (400, 600)] {
                        let mut s = DevelopSettings::default();
                        s.crop.geometry = lightcraft_geom::CropGeometry { rect, angle };
                        (s.crop.flip_h, s.crop.flip_v) = (flip_h, flip_v);
                        if upright {
                            (s.geometry.vertical, s.geometry.constrain_crop) = (40.0, true);
                        }
                        let v = view(&s, w, h, None);
                        let frame = Frame::new(w, h, &s, true);
                        let (ow, oh) = frame.fit(1200, 1200);
                        let ppl = frame.px_per_long(ow);
                        for spot in [
                            stroke(SpotMode::Heal, (0.3, 0.5), (0.7, 0.5)),
                            stroke(SpotMode::Fill, (0.5, 0.3), (0.5, 0.7)),
                            stroke(SpotMode::Clone, (0.3, 0.35), (0.7, 0.65)),
                            stroke(SpotMode::Heal, (0.45, 0.5), (0.8, 0.7)),
                        ] {
                            let Some(l) = layout(&spot, &frame, ow, oh, ppl) else { continue };
                            // (less a pixel on each side the layout rounds out)
                            let laid = (l.bw.saturating_sub(2) * l.bh.saturating_sub(2)) as f64 / (ow * oh) as f64;
                            let counted = spot.area_in(&v);
                            assert!(
                                counted >= laid,
                                "{angle}° flip {flip_h},{flip_v} upright {upright} {w}x{h} {:?}: counts {counted}, lays out {laid}",
                                spot.mode
                            );
                        }
                    }
                }
            }
        }
    }

    /// A lens or perspective correction that narrows the crop to keep it on the photo scales the crop up further:
    /// spots count against the narrowed crop, so fewer large ones render (#2556).
    #[test]
    fn a_crop_narrowed_by_a_correction_counts_spots_against_it() {
        let mut s = DevelopSettings {
            spots: vec![Spot { points: vec![Point::new(0.5, 0.5)], size: 0.2, ..Spot::default() }; 8192],
            ..DevelopSettings::default()
        };
        let plain = rendered(&s, &view(&s, 300, 200, None)).len();
        s.geometry.vertical = 100.0;
        s.geometry.horizontal = 100.0;
        s.geometry.constrain_crop = true;
        assert!(rendered(&s, &view(&s, 300, 200, None)).len() < plain);
    }

    /// A preview renders a smaller copy, whose shape is a little off the original's: it leaves out the spots an
    /// export of the original does (#2556).
    #[test]
    fn a_smaller_copy_leaves_out_the_spots_the_original_does() {
        let spots: Vec<Spot> = (0..4000)
            .map(|i| Spot {
                mode: SpotMode::Clone,
                points: vec![Point::new(0.1 + f64::from(i % 37) / 37.0 * 0.8, 0.1 + f64::from(i % 29) / 29.0 * 0.55)],
                size: 0.05,
                source_offset: Some(Point::new(if i % 2 == 0 { 0.08 } else { -0.08 }, 0.0)),
                ..Spot::default()
            })
            .collect();
        let all = DevelopSettings { spots, ..DevelopSettings::default() };
        // the original is 400x300; the copy 64x47 (4:3 rounded down)
        let src = Rgb32f::from_fn(64, 47, |x, y| [0.2 + (x * 7 % 13) as f32 / 40.0, 0.1 + (y * 5 % 11) as f32 / 30.0, 0.4]);
        let info = crate::SourceInfo { native_size: Some((400, 300)), ..crate::SourceInfo::default() };
        let (n, copy) = (rendered(&all, &view(&all, 400, 300, None)).len(), rendered(&all, &view(&all, 64, 47, None)).len());
        assert!(n < all.spots.len() && n != copy, "the copy's own shape would leave out others: {n} {copy}");
        let first = |n: usize| DevelopSettings { spots: all.spots[..n].to_vec(), ..DevelopSettings::default() };
        let req = crate::RenderRequest::fit(64, 47);
        let render = |s: &DevelopSettings| crate::render(&src, &info, s, &req).image.data;
        assert_ne!(render(&first(n)), render(&first(copy)), "all {n} spots that fit on the original render, not only {copy}");
        assert_eq!(render(&all), render(&first(n)), "the spots past the original's limit are left out");
    }
}
