//! Find Film Defects (`spot.findFilmDefects`): dust, hairs and scratches on a film scan, healed as
//! ordinary Remove spots. The detector (`lightcraft_pipeline::film_dust`) reads the scan at its full
//! size before any conversion, so the work is split as the other long jobs are: [`plan`] reads what
//! the job needs from the session, [`run`] needs no session and can run on a worker thread, and
//! [`apply`] writes the spots as one undo step.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_develop::{DevelopSettings, Spot, SpotMode};
use lightcraft_geom::{Orientation, Point};
use lightcraft_pipeline::SourceInfo;
use lightcraft_pipeline::film_dust;
use lightcraft_pipeline::geometry::Frame;
use serde_json::{Value, json};

use super::masks::SPOT_SIZE;
use super::{CommandSpec, bad, bool_or, cmd, f64_or, has_active};
use crate::media::{SourceLevel, SourceRef};
use crate::{PhotoId, Result, Session};

/// Why a photo whose original is offline is not searched.
pub const SMART_PREVIEW_ONLY: &str = "only a smart preview is available, and it is too small to search for film defects: reconnect the original";

/// Most spots one run adds.
pub const MAX_SPOTS: usize = 400;

/// Feather of the spots a run adds: the defect lies inside the 0.76 of the radius that replaces fully.
const FEATHER: f64 = 30.0;

/// What a run needs from the session.
pub struct Plan {
    pub id: PhotoId,
    pub settings: Arc<DevelopSettings>,
    pub source: SourceRef,
    pub info: SourceInfo,
    pub sensitivity: f32,
    pub area: Option<AreaSpec>,
    pub add: bool,
    /// Pixels per millimeter of film the command gave; `None`: the file's resolution tag, else the
    /// long edge over 36 mm.
    pub px_per_mm: Option<f32>,
    /// The file whose resolution tag [`run`] reads when `px_per_mm` is `None`.
    pub tiff: Option<String>,
    /// How many of `settings.spots`, from the first, render (the rest are past the spot area limit): only those cover
    /// a finding.
    pub rendered_spots: usize,
    pub library: u64,
    pub commits: u64,
}

/// Where to search.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AreaSpec {
    /// A rectangle in the spots' coordinates (normalized, oriented, uncropped).
    Rect([f64; 4]),
    /// The photo's crop, which lies in the frame rotated by the straighten angle.
    Crop,
}

/// One spot to add.
pub struct Planned {
    pub points: Vec<Point>,
    pub size: f64,
    /// Where its source lies from it.
    pub source: Point,
    /// The finding it covers (a long one takes several spots, one after another): its pieces are added all or none.
    pub finding: usize,
}

/// What a run found. Every count is of findings (a long one takes several spots).
pub struct Detected {
    pub spots: Vec<Planned>,
    pub findings: usize,
    pub skipped: film_dust::Skipped,
    /// Left out by the limit of a run.
    pub capped: usize,
    /// Left out because existing spots that render cover them.
    pub duplicates: usize,
    /// Healed in part or not at all because no source near them is clear of other defects.
    pub unsourced: usize,
    /// The scan has more marks than one run reads ([`film_dust::Found::truncated`]).
    pub truncated: bool,
}

fn area_param(p: &Value, c: &str) -> Result<Option<AreaSpec>> {
    let Some(a) = p.get("area").filter(|a| !a.is_null()) else { return Ok(None) };
    if let Some(name) = a.as_str() {
        return if name == "crop" { Ok(Some(AreaSpec::Crop)) } else { Err(bad(c, "area must be \"crop\" or {x0, y0, x1, y1} (numbers, 0..1)")) };
    }
    let get = |k: &str, i: usize| a.get(k).and_then(Value::as_f64).or_else(|| a.get(i).and_then(Value::as_f64));
    let v = [get("x0", 0), get("y0", 1), get("x1", 2), get("y1", 3)];
    let [Some(x0), Some(y0), Some(x1), Some(y1)] = v else { return Err(bad(c, "area must be {x0, y0, x1, y1} (numbers, 0..1)")) };
    if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return Err(bad(c, "area must be finite numbers"));
    }
    let r = [x0.min(x1).clamp(0.0, 1.0), y0.min(y1).clamp(0.0, 1.0), x0.max(x1).clamp(0.0, 1.0), y0.max(y1).clamp(0.0, 1.0)];
    if r[2] <= r[0] || r[3] <= r[1] {
        return Err(bad(c, "area is empty"));
    }
    Ok(Some(AreaSpec::Rect(r)))
}

/// Reads what the job needs for photo `id` (the active one when `None`).
pub fn plan(s: &mut Session, p: &Value, c: &str) -> Result<Plan> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?.clone();
    let settings = s.develop_of(id).unwrap_or_default();
    // an uncropped photo's crop is the whole scan
    let area = match area_param(p, c)? {
        Some(AreaSpec::Crop) if settings.crop.geometry.is_identity() => None,
        a => a,
    };
    let sensitivity = f64_or(p, "sensitivity", if area.is_some() { 75.0 } else { 35.0 });
    let sensitivity = if sensitivity.is_finite() { sensitivity.clamp(0.0, 100.0) as f32 } else { 35.0 };
    let px_per_mm = p.get("pxPerMm").and_then(Value::as_f64).filter(|v| v.is_finite() && *v > 0.0).map(|v| v as f32);
    let tiff = match &photo.source {
        lightcraft_catalog::Source::File { path } if px_per_mm.is_none() => Some(path.clone()),
        _ => None,
    };
    let (rendered_spots, _) = s.spots_rendered(id, &settings);
    Ok(Plan {
        id,
        settings,
        source: s.media.source_ref(&photo, SourceLevel::Full),
        info: s.source_info(id),
        sensitivity,
        area,
        add: bool_or(p, "add", true),
        px_per_mm,
        tiff,
        rendered_spots,
        library: s.library_generation(),
        commits: s.commits(),
    })
}

/// The resolution a TIFF file states (XResolution with its unit), in pixels per millimeter; `None`
/// for any other file, or one that states no film scan's (under 1000 or over 25600 dpi): a camera scan often carries the
/// resolution to print it at, such as 240 or 300 dpi.
pub(crate) fn tiff_px_per_mm(path: &str) -> Option<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let read = |f: &mut std::fs::File, n: usize| {
        let mut b = vec![0u8; n];
        f.read_exact(&mut b).ok().map(|()| b)
    };
    let (little, big) = match read(&mut f, 4)?[..] {
        [0x49, 0x49, 0x2a, 0] => (true, false),
        [0x4d, 0x4d, 0, 0x2a] => (false, false),
        [0x49, 0x49, 0x2b, 0] => (true, true),
        [0x4d, 0x4d, 0, 0x2b] => (false, true),
        _ => return None,
    };
    let uint = |b: &[u8]| {
        let add = |v: u64, byte: &u8| (v << 8) | u64::from(*byte);
        if little { b.iter().rev().fold(0, add) } else { b.iter().fold(0, add) }
    };
    // a BigTIFF states the size of its offsets (8) and a zero first, and counts in 8 bytes
    if big && uint(&read(&mut f, 4)?[..2]) != 8 {
        return None;
    }
    let word = if big { 8 } else { 4 };
    let directory = uint(&read(&mut f, word)?);
    f.seek(SeekFrom::Start(directory)).ok()?;
    let n = uint(&read(&mut f, if big { 8 } else { 2 })?);
    let (mut x_res, mut unit) = (None, 2);
    for _ in 0..n.min(256) {
        let entry = read(&mut f, 4 + 2 * word)?;
        let value = &entry[4 + word..];
        match uint(&entry[..2]) {
            296 => unit = uint(&value[..2]),
            282 => x_res = Some(value.to_vec()),
            _ => {}
        }
    }
    // numerator and denominator: in the entry of a BigTIFF, away from it otherwise
    let mut r = x_res?;
    if !big {
        f.seek(SeekFrom::Start(uint(&r))).ok()?;
        r = read(&mut f, 8)?;
    }
    let (numerator, denominator) = (uint(&r[..4]), uint(&r[4..]));
    if denominator == 0 {
        return None;
    }
    let value = numerator as f64 / denominator as f64;
    let per_inch = match unit {
        2 => value,
        3 => value * 2.54,
        _ => return None,
    };
    (1000.0..=25600.0).contains(&per_inch).then_some((per_inch / 25.4) as f32)
}

/// The inverse of the orientation `o`.
fn inverse(o: Orientation) -> Orientation {
    match o {
        Orientation::Rotate90 => Orientation::Rotate270,
        Orientation::Rotate270 => Orientation::Rotate90,
        o => o,
    }
}

/// Whether `p` lies in the convex polygon `poly` (edges included).
fn in_convex(poly: &[Point], p: Point) -> bool {
    let (mut left, mut right) = (false, false);
    for (i, a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        left |= cross > 0.0;
        right |= cross < 0.0;
    }
    !(left && right)
}

/// The part of the line from `a` to `b` in the convex polygon `poly` (edges included), as two
/// fractions of the way; `None` when the line misses it.
fn clip_line(poly: &[Point], a: Point, b: Point) -> Option<(f64, f64)> {
    let edges = || poly.iter().enumerate().map(|(i, p)| (*p, poly[(i + 1) % poly.len()]));
    // the polygon's winding says which side of an edge is inside
    let winding = edges().map(|(p, q)| p.x * q.y - q.x * p.y).sum::<f64>().signum();
    let (mut from, mut to) = (0.0f64, 1.0f64);
    for (p, q) in edges() {
        let side = |s: Point| winding * ((q.x - p.x) * (s.y - p.y) - (q.y - p.y) * (s.x - p.x));
        let (da, db) = (side(a), side(b));
        match (da < 0.0, db < 0.0) {
            (true, true) => return None,
            (true, false) => from = from.max(da / (da - db)),
            (false, true) => to = to.min(da / (da - db)),
            (false, false) => {}
        }
    }
    (from <= to).then_some((from, to))
}

/// Finds the defects of the scan the plan names. Needs no session.
pub fn run(plan: &Plan, cancel: &AtomicBool, progress: &(dyn Fn(usize, usize) + Sync)) -> std::result::Result<Detected, String> {
    run_capped(plan, cancel, progress, MAX_SPOTS)
}

/// A photo's spots as discs (each point of a spot that heals anything, at its radius), in the spots' frame: those
/// that render (the first `rendered` of them, within the spot area limit) and the rest, each point indexed once.
pub(crate) struct SpotDiscs {
    pub(crate) rendering: film_dust::Discs,
    pub(crate) rest: film_dust::Discs,
}

impl SpotDiscs {
    /// `at`: a normalized point in the spots' frame, in pixels; `long`: the pixels of the long edge spot sizes are of.
    pub(crate) fn new(spots: &[lightcraft_develop::Spot], rendered: usize, at: impl Fn(Point) -> (f32, f32), long: f64) -> Self {
        let (first, rest) = spots.split_at(rendered.min(spots.len()));
        let at = &at;
        let discs = |spots: &[lightcraft_develop::Spot]| {
            film_dust::Discs::new(spots.iter().filter(|sp| sp.opacity > 0.0).flat_map(|sp| {
                let r = (sp.size * long) as f32;
                sp.points.iter().map(move |p| {
                    let q = at(*p);
                    (q.0, q.1, r)
                })
            }))
        };
        SpotDiscs { rendering: discs(first), rest: discs(rest) }
    }

    /// Whether any spot, rendering or not, lies less than `reach` from `q`.
    pub(crate) fn any_within(&self, q: (f32, f32), reach: f32) -> bool {
        self.rendering.any_within(q, reach) || self.rest.any_within(q, reach)
    }
}

/// [`run`] adding at most `max_spots`.
pub(crate) fn run_capped(
    plan: &Plan,
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
    max_spots: usize,
) -> std::result::Result<Detected, String> {
    let loaded = plan.source.load_source()?;
    if loaded.from_proxy {
        return Err(SMART_PREVIEW_ONLY.into());
    }
    let img = &loaded.image;
    let info = loaded.info_or(plan.info.clone());
    let o = plan.settings.orientation;
    let (w, h) = (img.width, img.height);
    let (ow, oh) = if o.swaps_axes() { (h, w) } else { (w, h) };
    let (ow, oh) = (ow as f64, oh as f64);
    // scan pixels -> the spots' normalized coordinates: orientation, then the lens and perspective warp
    // (an automatic Upright stored without its transform is solved here, as the renderer does)
    let settings = lightcraft_pipeline::upright::resolve(img, &info, &plan.settings);
    let frame = Frame::with_lens(w, h, &settings, false, info.lens.as_ref());
    let warp = frame.warp.as_ref().filter(|wp| wp.moves_pixels());
    // (`None`: a strong warp shows the point nowhere)
    let norm = |q: (f32, f32)| -> Option<Point> {
        let (x, y) = film_dust::to_oriented(o, w, h, (f64::from(q.0), f64::from(q.1)));
        let p = match warp {
            Some(wp) => wp.from_source(Point::new(x, y))?,
            None => Point::new(x, y),
        };
        Some(Point::new(p.x / ow, p.y / oh))
    };
    let long = ow.max(oh);
    // what the photo shows, at the scan's resolution: the render holds only this, and a heal that reads
    // past it repeats the pixels of its edge
    // (the renderer's own frame: Remove CA can move the crop's edges)
    let shown = lightcraft_pipeline::frame_for(img, &info, &settings, true);
    let (shown_w, shown_h) = shown.native_size();
    let (shown_w, shown_h) = (shown_w.round().max(1.0), shown_h.round().max(1.0));
    let to_shown = shown.norm_to_out(shown_w as usize, shown_h as usize);
    let shown_long = shown.px_per_long(shown_w as usize);
    // the area as a convex polygon in the spots' frame: a rectangle, the crop's quad, or the whole photo (Geometry can push a
    // part of the scan out of it)
    let polygon: Vec<Point> = match plan.area.unwrap_or(AreaSpec::Rect([0.0, 0.0, 1.0, 1.0])) {
        AreaSpec::Rect(a) => vec![Point::new(a[0], a[1]), Point::new(a[2], a[1]), Point::new(a[2], a[3]), Point::new(a[0], a[3])],
        AreaSpec::Crop => shown.crop_quad_norm().to_vec(),
    };
    let px_per_mm = plan.px_per_mm.or_else(|| plan.tiff.as_deref().and_then(tiff_px_per_mm)).unwrap_or(w.max(h) as f32 / 36.0);
    // the polygon's outline as a rectangle of the scan: through the warp and the inverse orientation,
    // widened by a margin because the warp bends its edges; the findings there are checked against the
    // polygon itself below
    let area = plan.area.map(|_| {
        let poly = &polygon;
        let outline = (0..poly.len()).flat_map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            (0..=8).map(move |k| {
                let t = f64::from(k) / 8.0;
                (a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
            })
        });
        let scan: Vec<(f64, f64)> = outline
            .map(|(x, y)| {
                let p = Point::new(x * ow, y * oh);
                let p = warp.map_or(p, |wp| wp.to_source(p, 1));
                film_dust::to_oriented(inverse(o), ow as usize, oh as usize, (p.x, p.y))
            })
            .collect();
        // (and by the 2 mm past which a line's direction tells a wire from a scratch: one that crosses the area is read at
        // that length)
        let margin = (0.02 * long).max(2.0 * f64::from(px_per_mm)).min(long);
        let (mut lo, mut hi) = ((f64::INFINITY, f64::INFINITY), (f64::NEG_INFINITY, f64::NEG_INFINITY));
        for c in &scan {
            (lo, hi) = ((lo.0.min(c.0), lo.1.min(c.1)), (hi.0.max(c.0), hi.1.max(c.1)));
        }
        [lo.0 - margin, lo.1 - margin, hi.0 + margin, hi.1 + margin]
    });
    let options = film_dust::Options {
        sensitivity: plan.sensitivity,
        area,
        // (the limit is on the spots: only placing a finding tells whether it has a source, and any number of stronger ones
        // may have none)
        max_findings: usize::MAX,
        px_per_mm,
    };
    // a finding inside an existing spot's footprint is left out, so a second run adds only what the
    // cap left out of the first
    // (in the spots' frame, in pixels)
    let at = |n: Point| ((n.x * ow) as f32, (n.y * oh) as f32);
    let existing = SpotDiscs::new(&plan.settings.spots, plan.rendered_spots, at, long);
    let duplicates = std::cell::Cell::new(0usize);
    let within = |q: &(f32, f32)| norm(*q).is_some_and(|n| in_convex(&polygon, n));
    // (a spot past the spot area limit heals nothing: the mark under it is still found, and then counted over the limit)
    let covered = |q: &(f32, f32)| norm(*q).is_some_and(|n| existing.rendering.any_within(at(n), 0.0));
    // where the line between two points outside the area crosses it, when a scan point lies there
    let crossing = |a: (f32, f32), b: (f32, f32)| {
        let (from, to) = clip_line(&polygon, norm(a)?, norm(b)?)?;
        let t = (0.5 * (from + to)) as f32;
        Some((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)).filter(within)
    };
    // the parts of a piece that become spots, and whether an existing spot covers any of it: the runs
    // of its points that are in the area and not covered (a run of one point is a dot), and a dot
    // where it crosses an area narrower than the gap between two points
    let usable = |piece: film_dust::Piece| -> (Vec<film_dust::Piece>, bool) {
        let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
        let (mut open, mut met) = (false, false);
        let mut last: Option<((f32, f32), bool)> = None;
        for q in piece.points {
            let inside = within(&q);
            let point = match last {
                _ if inside => Some(q),
                Some((p, false)) => crossing(p, q),
                _ => None,
            };
            let hit = point.as_ref().is_some_and(covered);
            met |= hit;
            let free = point.filter(|_| !hit);
            match (free, runs.last_mut()) {
                (Some(p), Some(run)) if inside && open => run.push(p),
                (Some(p), _) => runs.push(vec![p]),
                (None, _) => {}
            }
            open = inside && free.is_some();
            last = Some((q, inside));
        }
        (runs.into_iter().map(|points| film_dust::Piece { points, radius: piece.radius, offset: None, finding: piece.finding }).collect(), met)
    };
    let (min_r, max_r) = ((SPOT_SIZE.0 * long) as f32, (SPOT_SIZE.1 * long) as f32);
    // (the search region is wider than the area, and the warp bends it): a finding stays while any
    // part of it is still to heal
    let accept = |f: &film_dust::Finding| {
        let mut met = false;
        for piece in film_dust::footprint(f, min_r, max_r) {
            let (kept, covered) = usable(piece);
            if !kept.is_empty() {
                return true;
            }
            met |= covered;
        }
        duplicates.set(duplicates.get() + usize::from(met));
        false
    };
    let found = film_dust::detect_where(img, &options, cancel, progress, &accept);
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    // (a cancelled run keeps nothing, so placing ends without looking for more sources)
    let stopped = || cancel.load(std::sync::atomic::Ordering::Relaxed);
    let refine = |piece: film_dust::Piece| if stopped() { Vec::new() } else { usable(piece).0 };
    // whether the part of a spot that shows reads its source from what the photo shows (half a pixel past
    // it still rounds to the pixel of the edge)
    let reads_shown = |piece: &film_dust::Piece, size: f64, source: Point| {
        let r = size * shown_long + 2.0;
        let (zero, o) = (to_shown.apply(Point::ZERO), to_shown.apply(source));
        let inside = |c: f64, d: f64, edge: f64| (c - r).max(0.0) + d >= -0.5 && (c + r).min(edge) + d <= edge + 0.5;
        piece.points.iter().all(|q| {
            let Some(p) = norm(*q).map(|n| to_shown.apply(n)) else { return false };
            let hidden = p.x + r <= 0.0 || p.y + r <= 0.0 || p.x - r >= shown_w || p.y - r >= shown_h;
            hidden || (inside(p.x, o.x - zero.x, shown_w) && inside(p.y, o.y - zero.y, shown_h))
        })
    };
    let px = |p: Point| (p.x * ow).hypot(p.y * oh);
    // from scan point `q` to the one `(dx, dy)` scan pixels away, in the spots' frame
    let from = |q: (f32, f32), dx: f32, dy: f32| {
        let (a, b) = (norm(q)?, norm((q.0 + dx, q.1 + dy))?);
        Some(Point::new(b.x - a.x, b.y - a.y))
    };
    // how much the warp scales the picture at `q`, along the scan's two axes: the smaller and the larger (measured over 8
    // pixels, toward the middle of the scan)
    let scales = |q: (f32, f32)| {
        let step = |v: f32, size: usize| if v * 2.0 > size as f32 { -8.0 } else { 8.0 };
        let (x, y) = (px(from(q, step(q.0, w), 0.0)?) / 8.0, px(from(q, 0.0, step(q.1, h))?) / 8.0);
        Some((x.min(y), x.max(y)))
    };
    // a spot of `radius` scan pixels takes the larger scale and covers the defect
    let spot_size = |radius: f32, scale: f64| (f64::from(radius) * scale / long).clamp(SPOT_SIZE.0, SPOT_SIZE.1);
    // every finding where the warp puts it, healed or not: a spot is a circle there, and on the scan its source reaches
    // further along the direction the warp compresses (without a warp the detector's own check is this one)
    let warped_defects = warp.map(|_| {
        let footprints = found.findings.iter().chain(&found.avoid).flat_map(|f| film_dust::footprint(f, min_r, max_r));
        film_dust::Discs::new(footprints.flat_map(|p| {
            let disc = |q: &(f32, f32)| {
                if stopped() {
                    return None;
                }
                let (n, (_, scale)) = (norm(*q)?, scales(*q)?);
                Some(((n.x * ow) as f32, (n.y * oh) as f32, (spot_size(p.radius, scale) * long) as f32))
            };
            p.points.iter().filter_map(disc).collect::<Vec<_>>()
        }))
    });
    let reads_defect = |piece: &film_dust::Piece, size: f64, source: Point| {
        warped_defects.as_ref().is_some_and(|defects| {
            piece.points.iter().any(|q| norm(*q).is_none_or(|n| !defects.clear(at(Point::new(n.x + source.x, n.y + source.y)), (size * long) as f32)))
        })
    };
    // the size of a piece's spot and where a source at `d` scan pixels lies from it, in the spots' frame, and whether that
    // source reads a mark the detector refused, or what an existing spot heals (a source is read as it was before every
    // spot); `None` when it reaches the spot or another finding there, or lies outside what the photo shows or the scan
    let placed = |piece: &film_dust::Piece, d: (f32, f32)| -> Option<(f64, Point, bool)> {
        let q = *piece.points.first()?;
        let (low, high) = scales(q)?;
        let (size, source) = (spot_size(piece.radius, high), from(q, d.0, d.1)?);
        if px(source) < 2.0 * size * long || !reads_shown(piece, size, source) || reads_defect(piece, size, source) {
            return None;
        }
        // (how far the spot reaches on the scan, along the direction the warp compresses)
        let reach = (size * long / low) as f32;
        // (past the scan's edge a warp shows an empty canvas)
        let on_scan = |q: &(f32, f32)| {
            let (x, y) = (q.0 + d.0, q.1 + d.1);
            x >= reach && y >= reach && x <= w as f32 - reach && y <= h as f32 - reach
        };
        if !piece.points.iter().all(on_scan) {
            return None;
        }
        // (every spot, rendering or not: a source reads the pixels as they were before every spot, so the mark a spot
        // past the spot area limit was put on is there too)
        let healed =
            |q: &(f32, f32)| norm(*q).is_none_or(|n| existing.any_within(at(Point::new(n.x + source.x, n.y + source.y)), (size * long) as f32));
        let marked = |q: &(f32, f32)| !found.refused.clear((q.0 + d.0, q.1 + d.1), reach) || healed(q);
        Some((size, source, piece.points.iter().any(marked)))
    };
    let place = |piece: &film_dust::Piece, d: (f32, f32)| match placed(piece, d) {
        None => film_dust::Place::No,
        Some((.., true)) => film_dust::Place::Marked,
        Some((.., false)) => film_dust::Place::Clean,
    };
    let (pieces, capped, unsourced) = film_dust::pieces(img, &found.findings, &found.avoid, (min_r, max_r), max_spots, &refine, &place);
    if stopped() {
        return Err("cancelled".into());
    }
    let spots = pieces
        .iter()
        .filter_map(|piece| {
            let (size, source, _) = placed(piece, piece.offset?)?;
            Some(Planned { points: piece.points.iter().filter_map(|q| norm(*q)).collect(), size, source, finding: piece.finding })
        })
        .collect();
    Ok(Detected {
        spots,
        findings: found.findings.len(),
        skipped: found.skipped,
        capped: capped + found.capped,
        duplicates: duplicates.get(),
        unsourced,
        truncated: found.truncated,
    })
}

/// The report of a run, and the spots it adds when `plan.add`: one undo step.
pub fn apply(s: &mut Session, plan: &Plan, d: Detected) -> Result<Value> {
    let c = "spot.findFilmDefects";
    let out: Vec<Value> = d
        .spots
        .iter()
        .map(|sp| {
            let first = sp.points.first().copied().unwrap_or(Point::new(0.0, 0.0));
            let mut v = json!({"x": first.x, "y": first.y, "size": sp.size, "kind": if sp.points.len() > 1 { "stroke" } else { "dot" }});
            if sp.points.len() > 1 {
                v["points"] = sp.points.iter().map(|q| json!([q.x, q.y])).collect::<Vec<_>>().into();
            }
            v
        })
        .collect();
    let skipped = json!({
        "weak": d.skipped.weak, "shape": d.skipped.shape, "edge": d.skipped.edge, "colored": d.skipped.colored,
        "glow": d.skipped.glow, "soft": d.skipped.soft, "line": d.skipped.line, "parallel": d.skipped.parallel, "duplicate": d.duplicates,
        "noSource": d.unsourced,
    });
    if !plan.add || d.spots.is_empty() {
        return Ok(json!({"spots": out, "added": 0, "overLimit": 0, "skipped": skipped, "capped": d.capped, "truncated": d.truncated}));
    }
    // an open interaction shows a change as a preview that has no undo step of its own: Cancel would
    // drop the spots and End would commit them under its label
    if s.interaction.as_ref().is_some_and(|i| i.photo == plan.id) {
        return Err(bad(c, "Find Film Defects was not applied because the photo is being adjusted; try again"));
    }
    let mut dd = (*s.develop_of(plan.id).ok_or_else(|| bad(c, "no photo"))?).clone();
    let mut over_limit = 0usize;
    // (the spots there are summed once: each finding adds its own area)
    let mut budget = lightcraft_develop::SpotBudget::new(&dd.spots, &s.spot_view(plan.id, &dd));
    // (a finding's spots all or none: a scratch is not healed in part)
    for finding in d.spots.chunk_by(|a, b| a.finding == b.finding) {
        let spots: Vec<Spot> = finding
            .iter()
            .map(|sp| Spot {
                mode: SpotMode::Heal,
                points: sp.points.clone(),
                size: sp.size.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                feather: FEATHER,
                opacity: 100.0,
                source_offset: Some(sp.source),
            })
            .collect();
        // (a spot past the photo's spot area limit would not render)
        if budget.admit_all(&spots) {
            dd.spots.extend(spots);
        } else {
            over_limit = over_limit.saturating_add(spots.len());
        }
    }
    let added = d.spots.len().saturating_sub(over_limit);
    if added > 0 {
        s.set_develop(plan.id, dd, "Find Film Defects")?;
    }
    Ok(json!({"spots": out, "added": added, "overLimit": over_limit, "skipped": skipped, "capped": d.capped, "truncated": d.truncated}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "spot.findFilmDefects",
        "Find Film Defects",
        [],
        None,
        "{sensitivity?: 0..100 (35; 75 with an area), add?: bool (true), pxPerMm?: pixels per millimeter of film (the TIFF's resolution tag, else the long edge over 36 mm), area?: {x0, y0, x1, y1} (normalized, as spots; search only there) or \"crop\" (the photo's crop, with its straighten angle; the whole scan when there is no crop)} — find dust, hairs and scratches on a film scan (marks that are dark in every channel, read at the scan's full size before the negative is converted) and add a heal spot on each, a dot for a speck and a stroke for a hair or scratch (one undo step, at most 400 spots, and none that would pass the photo's spot area limit; findings inside an existing spot that renders are left out, and a stroke that leaves the area is cut at its edge; refused while the photo is being adjusted in an interaction) → {spots: [{x, y, size, kind, points?}], added, overLimit, skipped: {weak, shape, edge, colored, glow, soft, line, parallel, duplicate, noSource}, capped, truncated} (added and overLimit count spots: those added and those the spot area limit left out, a long finding's spots all or none; skipped's counts and capped count findings, capped those a limit left out; a long scratch is one finding and several spots; truncated: the scan has more marks than one run reads, so search an area for the rest). The app searches in the background and answers {pending: true}: activity.list shows the search, ui.inspect's status how it ended; wait: true or add: false runs it in place, holds the window until it ends and returns the report (both are refused while a search runs)",
        has_active,
        |s, p| {
            let c = "spot.findFilmDefects";
            let plan = plan(s, p, c)?;
            let cancel = AtomicBool::new(false);
            let found = run(&plan, &cancel, &|_, _| {}).map_err(|e| bad(c, e))?;
            apply(s, &plan, found)
        }
    )]
}
