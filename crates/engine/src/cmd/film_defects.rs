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

/// Most spots one run adds.
pub const MAX_SPOTS: usize = 400;

/// How many findings the detector keeps per spot a run may add. Findings outside the area or inside
/// an existing spot are refused before the detector counts them, and a finding can give several
/// spots, so the spot limit is enforced on the pieces and this one only bounds the work.
const FINDINGS_PER_SPOT: usize = 4;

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
    pub source: Option<Point>,
}

/// What a run found.
pub struct Detected {
    pub spots: Vec<Planned>,
    pub findings: usize,
    pub skipped: film_dust::Skipped,
    pub capped: usize,
    pub duplicates: usize,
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
        library: s.library_generation(),
        commits: s.commits(),
    })
}

/// The resolution a TIFF file states (XResolution with its unit), in pixels per millimeter; `None`
/// for any other file, or one that states nothing sensible (under 100 or over 25600 dpi).
pub(crate) fn tiff_px_per_mm(path: &str) -> Option<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    let little = match &head[..4] {
        [0x49, 0x49, 0x2a, 0] => true,
        [0x4d, 0x4d, 0, 0x2a] => false,
        _ => return None,
    };
    let u16_of = |b: [u8; 2]| if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let u32_of = |b: [u8; 4]| if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) };
    f.seek(SeekFrom::Start(u64::from(u32_of([head[4], head[5], head[6], head[7]])))).ok()?;
    let mut n = [0u8; 2];
    f.read_exact(&mut n).ok()?;
    let (mut x_res, mut unit) = (None, 2u16);
    for _ in 0..u16_of(n).min(256) {
        let mut e = [0u8; 12];
        f.read_exact(&mut e).ok()?;
        let (tag, value) = (u16_of([e[0], e[1]]), [e[8], e[9], e[10], e[11]]);
        match tag {
            296 => unit = u16_of([value[0], value[1]]),
            282 => x_res = Some(u64::from(u32_of(value))),
            _ => {}
        }
    }
    // the rational is stored away from the entry: numerator and denominator
    f.seek(SeekFrom::Start(x_res?)).ok()?;
    let mut r = [0u8; 8];
    f.read_exact(&mut r).ok()?;
    let denominator = u32_of([r[4], r[5], r[6], r[7]]);
    if denominator == 0 {
        return None;
    }
    let value = f64::from(u32_of([r[0], r[1], r[2], r[3]])) / f64::from(denominator);
    let per_inch = match unit {
        2 => value,
        3 => value * 2.54,
        _ => return None,
    };
    (100.0..=25600.0).contains(&per_inch).then(|| (per_inch / 25.4) as f32)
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

/// [`run`] adding at most `max_spots`.
pub(crate) fn run_capped(
    plan: &Plan,
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
    max_spots: usize,
) -> std::result::Result<Detected, String> {
    let loaded = plan.source.load_source()?;
    if loaded.from_proxy {
        return Err("only a smart preview is available, and it is too small to search for film defects: reconnect the original".into());
    }
    let img = &loaded.image;
    let info = loaded.info_or(plan.info.clone());
    let o = plan.settings.orientation;
    let (w, h) = (img.width, img.height);
    let (ow, oh) = if o.swaps_axes() { (h, w) } else { (w, h) };
    let (ow, oh) = (ow as f64, oh as f64);
    // scan pixels -> the spots' normalized coordinates: orientation, then the lens and perspective warp
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(w, h, &plan.settings, false, info.lens.as_ref());
    let warp = frame.warp.as_ref().filter(|wp| wp.moves_pixels());
    let norm = |q: (f32, f32)| -> Point {
        let (x, y) = film_dust::to_oriented(o, w, h, (f64::from(q.0), f64::from(q.1)));
        let (x, y) = match warp.and_then(|wp| wp.from_source(Point::new(x, y))) {
            Some(t) => (t.x, t.y),
            None => (x, y),
        };
        Point::new(x / ow, y / oh)
    };
    let long = ow.max(oh);
    // the marked area as a convex polygon in the spots' frame: a rectangle, or the crop's quad
    let polygon: Option<Vec<Point>> = plan.area.map(|a| match a {
        AreaSpec::Rect(a) => vec![Point::new(a[0], a[1]), Point::new(a[2], a[1]), Point::new(a[2], a[3]), Point::new(a[0], a[3])],
        AreaSpec::Crop => Frame::with_lens(w, h, &plan.settings, true, info.lens.as_ref()).crop_quad_norm().to_vec(),
    });
    // the polygon's outline as a rectangle of the scan: through the warp and the inverse orientation,
    // widened by a margin because the warp bends its edges; the findings there are checked against the
    // polygon itself below
    let area = polygon.as_ref().map(|poly| {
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
        let margin = 0.02 * long;
        let (mut lo, mut hi) = ((f64::INFINITY, f64::INFINITY), (f64::NEG_INFINITY, f64::NEG_INFINITY));
        for c in &scan {
            (lo, hi) = ((lo.0.min(c.0), lo.1.min(c.1)), (hi.0.max(c.0), hi.1.max(c.1)));
        }
        [lo.0 - margin, lo.1 - margin, hi.0 + margin, hi.1 + margin]
    });
    let px_per_mm = plan.px_per_mm.or_else(|| plan.tiff.as_deref().and_then(tiff_px_per_mm));
    let options = film_dust::Options {
        sensitivity: plan.sensitivity,
        area,
        max_findings: max_spots.saturating_mul(FINDINGS_PER_SPOT),
        px_per_mm: px_per_mm.unwrap_or(w.max(h) as f32 / 36.0),
    };
    // a finding inside an existing spot's footprint is left out, so a second run adds only what the
    // cap left out of the first
    let existing: Vec<(Vec<Point>, f64)> = plan.settings.spots.iter().map(|sp| (sp.points.clone(), sp.size * long)).collect();
    let duplicates = std::cell::Cell::new(0usize);
    let within = |q: &(f32, f32)| polygon.as_ref().is_none_or(|poly| in_convex(poly, norm(*q)));
    let covered = |pts: &[(f32, f32)]| {
        let inside = pts
            .iter()
            .filter(|q| {
                let n = norm(**q);
                existing.iter().any(|(pts, r)| pts.iter().any(|e| ((e.x - n.x) * ow).hypot((e.y - n.y) * oh) < *r))
            })
            .count();
        // (a piece that only touches its neighbor's end is new)
        inside * 10 >= pts.len() * 6
    };
    // where the line between two points outside the area crosses it
    let crossing = |a: (f32, f32), b: (f32, f32)| {
        let (from, to) = clip_line(polygon.as_ref()?, norm(a), norm(b))?;
        let t = (0.5 * (from + to)) as f32;
        Some((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
    };
    // the parts of a piece that become spots, and how many an existing spot covers: the runs of its
    // points in the area (a run of one point is a dot), and a dot where it crosses an area narrower
    // than the gap between two points
    let usable = |piece: film_dust::Piece| -> (Vec<film_dust::Piece>, usize) {
        let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
        let mut last: Option<((f32, f32), bool)> = None;
        for q in piece.points {
            let inside = within(&q);
            match (last, inside) {
                (Some((_, true)), true) => runs.last_mut().into_iter().for_each(|run| run.push(q)),
                (_, true) => runs.push(vec![q]),
                (Some((p, false)), false) => runs.extend(crossing(p, q).map(|m| vec![m])),
                _ => {}
            }
            last = Some((q, inside));
        }
        let all = runs.len();
        let kept: Vec<_> =
            runs.into_iter().filter(|r| !covered(r)).map(|points| film_dust::Piece { points, radius: piece.radius, offset: None }).collect();
        let dropped = all - kept.len();
        (kept, dropped)
    };
    let (min_r, max_r) = ((SPOT_SIZE.0 * long) as f32, (SPOT_SIZE.1 * long) as f32);
    // made on the findings before the detector caps them, so the cap counts only what becomes a spot
    // (the search region is wider than the area, and the warp bends it): a finding stays while any
    // part of it is still to heal
    let accept = |f: &film_dust::Finding| {
        let mut dropped = 0;
        for piece in film_dust::footprint(f, min_r, max_r) {
            let (kept, covered) = usable(piece);
            if !kept.is_empty() {
                return true;
            }
            dropped += covered;
        }
        duplicates.set(duplicates.get() + usize::from(dropped > 0));
        false
    };
    let found = film_dust::detect_where(img, &options, cancel, progress, &accept);
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let refine = |piece: film_dust::Piece| {
        let (kept, covered) = usable(piece);
        duplicates.set(duplicates.get() + covered);
        kept
    };
    let (pieces, capped) = film_dust::pieces(img, &found.findings, &found.avoid, min_r, max_r, max_spots, &refine);
    let spots = pieces
        .iter()
        .map(|piece| {
            let points: Vec<Point> = piece.points.iter().map(|q| norm(*q)).collect();
            let source = piece.offset.map(|d| {
                let q = piece.points[0];
                let (a, b) = (norm(q), norm((q.0 + d.0, q.1 + d.1)));
                Point::new(b.x - a.x, b.y - a.y)
            });
            Planned { points, size: f64::from(piece.radius) / long, source }
        })
        .collect();
    Ok(Detected { spots, findings: found.findings.len(), skipped: found.skipped, capped: capped + found.capped, duplicates: duplicates.get() })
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
    });
    if !plan.add || d.spots.is_empty() {
        return Ok(json!({"spots": out, "added": 0, "skipped": skipped, "capped": d.capped}));
    }
    // an open interaction shows a change as a preview that has no undo step of its own: Cancel would
    // drop the spots and End would commit them under its label
    if s.interaction.as_ref().is_some_and(|i| i.photo == plan.id) {
        return Err(bad(c, "Find Film Defects was not applied because the photo is being adjusted; try again"));
    }
    let mut dd = (*s.develop_of(plan.id).ok_or_else(|| bad(c, "no photo"))?).clone();
    for sp in &d.spots {
        let mut spot = Spot {
            mode: SpotMode::Heal,
            points: sp.points.clone(),
            size: sp.size.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
            feather: FEATHER,
            opacity: 100.0,
            source_offset: sp.source,
        };
        if spot.source_offset.is_none() {
            spot.source_offset = super::masks::pick_source(s, plan.id, &dd, &spot, None);
        }
        dd.spots.push(spot);
    }
    s.set_develop(plan.id, dd, "Find Film Defects")?;
    Ok(json!({"spots": out, "added": d.spots.len(), "skipped": skipped, "capped": d.capped}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "spot.findFilmDefects",
        "Find Film Defects",
        [],
        None,
        "{sensitivity?: 0..100 (35; 75 with an area), add?: bool (true), pxPerMm?: pixels per millimeter of film (the TIFF's resolution tag, else the long edge over 36 mm), area?: {x0, y0, x1, y1} (normalized, as spots; search only there) or \"crop\" (the photo's crop, with its straighten angle; the whole scan when there is no crop)} — find dust, hairs and scratches on a film scan (marks that are dark in every channel, read at the scan's full size before the negative is converted) and add a heal spot on each, a dot for a speck and a stroke for a hair or scratch (one undo step, at most 400 spots; findings inside an existing spot are left out, and a stroke that leaves the area is cut at its edge; refused while the photo is being adjusted in an interaction) → {spots: [{x, y, size, kind, points?}], added, skipped: {weak, shape, edge, colored, glow, soft, line, parallel, duplicate}, capped}",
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
