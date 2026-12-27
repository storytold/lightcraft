//! Convert Negative: switch the conversion of the active photo (or of the photos a call names) on or off,
//! measure the scan, choose the film preset and the advanced choices, pick the film base or a gray point from
//! the scan, and measure several frames together as a roll. The sliders are develop controls (`negative.*`,
//! set with `develop.set`).

use lightcraft_develop::{DevelopSettings, Negative};
use lightcraft_geom::CropGeometry;
use lightcraft_pipeline::negative::film::{Format, Look, Method, Preset, Tone, WbPreset};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_req, has_active, has_selection, str_param};
use crate::media::{FailedScan, FlatScan, LearnedFacts, NegativeFrame, SourceLevel};
use crate::{PhotoId, Result, Session};

/// The photo's conversion as the panel and the control channel see it.
fn state(n: &Negative, c: &str) -> Result<Value> {
    let mut v = serde_json::to_value(n).map_err(|e| bad(c, format!("the conversion could not be described: {e}")))?;
    if let Some(o) = v.as_object_mut() {
        o.insert("presetName".into(), json!(lightcraft_pipeline::negative::preset_of(n).name));
        o.insert("balance".into(), json!(if n.measure_neutral { "neutral" } else { "scene" }));
    }
    Ok(v)
}

/// A choice parameter: `None` when absent, `Some("")` for the preset's own, else a name `known`
/// accepts.
fn choice(p: &Value, key: &str, c: &str, known: impl Fn(&str) -> bool) -> Result<Option<String>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() || known(s) => Ok(Some(s.clone())),
        Some(v) => Err(bad(c, format!("unknown `{key}` {v}"))),
    }
}

/// A boolean parameter: `None` when absent, an error when present and not a boolean.
fn flag(p: &Value, key: &str, c: &str) -> Result<Option<bool>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(v) => Err(bad(c, format!("`{key}` must be true or false, not {v}"))),
    }
}

/// The `balance` parameter: `None` when absent, `Some(true)` for `"neutral"` (the measurement
/// brings the channel medians together), `Some(false)` for `"scene"` (the scene keeps its colour).
fn balance(p: &Value, c: &str) -> Result<Option<bool>> {
    match p.get("balance") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s == "neutral" => Ok(Some(true)),
        Some(Value::String(s)) if s == "scene" => Ok(Some(false)),
        Some(v) => Err(bad(c, format!("`balance` must be \"neutral\" or \"scene\", not {v}"))),
    }
}

/// The scan the measurement and the pickers read: the preview-size source, so a picked colour and
/// the measurement it sits next to come from the same pixels.
pub(crate) const SCAN: SourceLevel = SourceLevel::Preview;

/// Measures photo `id` inside its crop, straightened as the render shows it, `border` in from each
/// edge. `neutral` is the stored choice of how the measurement balances colour.
fn measure(s: &mut Session, id: crate::PhotoId, border: f64, neutral: bool, c: &str) -> Result<lightcraft_develop::NegativeMeasurement> {
    let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
    let d = s.develop_of(id).unwrap_or_default();
    measure_scan(&src, &d, border, neutral, c)
}

/// An automatic measurement may fall back to the preset. Keep that separate from an edit
/// that did not measure at all, so only a new failure raises the notice.
enum Reading {
    Keep,
    Measured(lightcraft_develop::NegativeMeasurement),
    Unmeasurable { image: std::sync::Arc<lightcraft_raster::Rgb32f>, frame: NegativeFrame, reason: String },
}

impl Reading {
    fn automatic(s: &Session, id: PhotoId, image: std::sync::Arc<lightcraft_raster::Rgb32f>, d: &DevelopSettings, c: &str) -> Result<Self> {
        let frame = NegativeFrame::from(d);
        // A pasted conversion can be on without ever having tried this scan.
        if d.negative.measured.is_some() || (lightcraft_pipeline::negative::enabled(d) && s.media.unmeasurable(id, frame)) {
            return Ok(Self::Keep);
        }
        Ok(match try_measure_scan(&image, d, d.negative.measure_border, d.negative.measure_neutral, c)? {
            Ok(m) => Self::Measured(m),
            Err(reason) => Self::Unmeasurable { image, frame, reason },
        })
    }

    fn apply(self, s: &mut Session, id: PhotoId, mut d: DevelopSettings, c: &str, label: &str) -> Result<Value> {
        if let Self::Measured(m) = self {
            d.negative.measured = Some(m);
        }
        let mut out = state(&d.negative, c)?;
        s.set_develop(id, d, label)?;
        if let Self::Unmeasurable { image, frame, reason } = self {
            s.media.remember_unmeasurable(id, &image, frame);
            out["notMeasured"] = json!(reason);
        }
        Ok(out)
    }
}

/// Whether the crop `px` (a rectangle of the frame the scan of `ow` x `oh` pixels is turned
/// `angle` degrees in) overlaps the turned scan. The sampler reads the edge pixel for a tap outside
/// the scan, so a crop clear of it would measure the edge. Separating-axis test of two convex
/// quads: the axes are the crop's own and the turned scan's.
fn crop_meets_scan(px: &lightcraft_geom::Rect, ow: f64, oh: f64, angle: f64) -> bool {
    use lightcraft_geom::{Affine, Point, Rect};
    let angle = angle.clamp(-45.0, 45.0).to_radians();
    let turn = Affine::rotate_about(angle, Point::new(ow / 2.0, oh / 2.0));
    let scan = Rect::new(0.0, 0.0, ow, oh).corners().map(|p| turn.apply(p));
    let crop = px.corners();
    let (sin, cos) = angle.sin_cos();
    [(1.0, 0.0), (0.0, 1.0), (cos, sin), (-sin, cos)].iter().all(|&(ax, ay)| {
        let span =
            |q: &[Point; 4]| q.iter().map(|p| p.x * ax + p.y * ay).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        let (a, b) = (span(&scan), span(&crop));
        a.0 < b.1 && b.0 < a.1
    })
}

/// Whether the measurement of a `w x h` framing of the turned scan reads a sample inside the scan.
/// It reads what `pipeline::negative::measure` and `film::measure` keep: every `step`th pixel of
/// every `step`th row (for at most `max_samples`), then the grid inside `border` of each edge,
/// again every `step`th. A kept pixel `(x, y)` is read at its center `(x + 0.5, y + 0.5)` of the
/// framing, which `frame` maps to the oriented scan (rotation about its center, the inverse of
/// `crop_quad_norm`); the sampler reads the edge pixel for a center outside `[0, ow) x [0, oh)`.
/// Stops at the first sample inside the scan, and allocates nothing.
fn samples_reach_scan(frame: &lightcraft_pipeline::geometry::Frame, w: usize, h: usize, border: f64) -> bool {
    let max_samples = lightcraft_pipeline::negative::film::MeasureOptions::default().max_samples.max(1) as f64;
    let step1 = (((w as f64 * h as f64) / max_samples).sqrt().ceil() as usize).max(1);
    let (sw, sh) = (w.div_ceil(step1), h.div_ceil(step1));
    let border = if border.is_finite() { (border as f32).clamp(0.0, 0.45) } else { 0.0 };
    let (bx, by) = ((sw as f32 * border) as usize, (sh as f32 * border) as usize);
    let (x0, x1, y0, y1) = (bx, sw.saturating_sub(bx), by, sh.saturating_sub(by));
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let area = (x1 - x0).saturating_mul(y1 - y0);
    let step2 = ((area as f64 / max_samples).sqrt().ceil() as usize).max(1);
    let to_scan = frame.out_to_oriented(w, h);
    (y0..y1).step_by(step2).any(|y| {
        (x0..x1).step_by(step2).any(|x| {
            let p = to_scan.apply(lightcraft_geom::Point::new((x * step1) as f64 + 0.5, (y * step1) as f64 + 0.5));
            p.x >= 0.0 && p.x < frame.ow && p.y >= 0.0 && p.y < frame.oh
        })
    })
}

/// [`measure`] of a scan already read, with the photo's settings `d`.
fn measure_scan(
    src: &lightcraft_raster::Rgb32f,
    d: &DevelopSettings,
    border: f64,
    neutral: bool,
    c: &str,
) -> Result<lightcraft_develop::NegativeMeasurement> {
    try_measure_scan(src, d, border, neutral, c)?.map_err(|e| bad(c, e))
}

/// [`measure_scan`] telling a scan that can't be measured (the inner `Err`, with the reason: a flat frame has no
/// tonal range) from a crop that has no pixels to measure (the outer one, always an error).
fn try_measure_scan(
    src: &lightcraft_raster::Rgb32f,
    d: &DevelopSettings,
    border: f64,
    neutral: bool,
    c: &str,
) -> Result<std::result::Result<lightcraft_develop::NegativeMeasurement, String>> {
    let framed = frame_scan(src, d, border, c)?;
    Ok(lightcraft_pipeline::negative::measure(&framed, border, neutral).map_err(|e| e.to_string()))
}

/// The area of the scan `src` that photo settings `d` measure: the scan oriented and cropped as the render shows it,
/// straightened when the crop is turned. `border` only decides whether the crop has a sample to measure. A crop with no
/// pixels at the size of the scan is an error.
fn frame_scan(src: &lightcraft_raster::Rgb32f, d: &DevelopSettings, border: f64, c: &str) -> Result<lightcraft_raster::Rgb32f> {
    let angle = d.crop.geometry.angle;
    if angle.is_finite() && angle != 0.0 {
        // A turned crop is not a box of the scan: sample the straightened crop, as the render does.
        // Only the orientation and the crop frame it: lens corrections, perspective and vignetting
        // change what the scan reads and are not part of the film's measurement.
        // A crop with no overlap with the turned scan is too small to measure: the frame would
        // stand the whole scan in for it.
        let (ow, oh) = if d.orientation.swaps_axes() { (src.height as f64, src.width as f64) } else { (src.width as f64, src.height as f64) };
        let px = d.crop.geometry.rect_px(ow, oh);
        let finite = [px.x0, px.y0, px.x1, px.y1].iter().all(|v| v.is_finite());
        // (the whole crop is checked here: the measurement's border is whole pixels of a sample grid, which
        // `samples_reach_scan` walks, and every sample center lies inside the crop)
        if finite && !px.is_empty() && !crop_meets_scan(&px, ow, oh, angle) {
            return Err(bad(c, "the crop is too small to measure: it has no pixels at the size of the scan"));
        }
        let framing = DevelopSettings { orientation: d.orientation, crop: d.crop, ..Default::default() };
        let frame = lightcraft_pipeline::frame_for(src, &lightcraft_pipeline::SourceInfo::default(), &framing, true);
        let r = frame.crop.rect_px(frame.ow, frame.oh);
        let side = |v: f64| if v.is_finite() { v.round().clamp(0.0, 16384.0) as usize } else { 0 };
        let (w, h) = (side(r.x1 - r.x0), side(r.y1 - r.y0));
        if w == 0 || h == 0 {
            return Err(bad(c, "the crop is too small to measure: it has no pixels at the size of the scan"));
        }
        if !samples_reach_scan(&frame, w, h, border) {
            return Err(bad(c, "the crop is too small to measure: it has no pixels at the size of the scan"));
        }
        return Ok(frame.sample(src, w, h));
    }
    let o = src.oriented(d.orientation);
    let r = d.crop.geometry.rect;
    let (w, h) = (o.width as f64, o.height as f64);
    let at = |v: f64, n: f64| if v.is_finite() { (v.clamp(0.0, 1.0) * n).round() as usize } else { 0 };
    let (x0, y0, x1, y1) = (at(r.x0, w), at(r.y0, h), at(r.x1, w), at(r.y1, h));
    // (an empty or non-finite rectangle is the whole scan; a crop narrower than half a pixel at
    // this size is too small to measure, not the whole scan: the extent is checked before the
    // endpoints are rounded, as for a turned crop)
    let finite = [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite());
    let extent = |a: f64, b: f64, n: f64| (b.clamp(0.0, 1.0) - a.clamp(0.0, 1.0)) * n;
    let framed = if !finite || r.is_empty() {
        o
    } else if extent(r.x0, r.x1, w).round() < 1.0 || extent(r.y0, r.y1, h).round() < 1.0 {
        return Err(bad(c, "the crop is too small to measure: it has no pixels at the size of the scan"));
    } else {
        // (rounded endpoints can meet for an extent of half a pixel, and past the last pixel when
        // the start rounds to the far edge: start inside the scan and keep one pixel)
        let (x0, y0) = (x0.min(o.width.saturating_sub(1)), y0.min(o.height.saturating_sub(1)));
        let (x1, y1) = (x1.max(x0 + 1), y1.max(y0 + 1));
        o.crop(x0, y0, x1 - x0, y1 - y0)
    };
    Ok(framed)
}

/// Keeps a stored measurement the one its balance choice makes. An edit (`partial`, a merge or a
/// preset's settings) that changes `measure_neutral` or `measure_border` without naming a `measured` measures `after`
/// again with the new choice, as `develop.negative` does; one that carries a measurement of its
/// own, and a photo without a measurement, are left as they are.
pub(crate) fn measure_for_choice(
    s: &mut Session,
    id: crate::PhotoId,
    before: &DevelopSettings,
    after: &mut DevelopSettings,
    partial: &Value,
    c: &str,
) -> Result<()> {
    let names_measurement = partial.get("negative").and_then(Value::as_object).is_some_and(|n| n.contains_key("measured"));
    remeasure_for_choice(s, id, before, after, names_measurement, true, c)
}

/// [`measure_for_choice`] for a preset: it stores its settings as composed (`preset.apply` does
/// not fit a constrained crop to the warp), so the measurement reads the crop as stored.
pub(crate) fn measure_for_preset_choice(
    s: &mut Session,
    id: crate::PhotoId,
    before: &DevelopSettings,
    after: &mut DevelopSettings,
    preset: &Value,
    c: &str,
) -> Result<()> {
    let names_measurement = preset.get("negative").and_then(Value::as_object).is_some_and(|n| n.contains_key("measured"));
    remeasure_for_choice(s, id, before, after, names_measurement, false, c)
}

/// Whether [`remeasure_for_choice`] would measure: the edit names no measurement, the photo has one,
/// and the balance choice or the border changes.
pub(crate) fn choice_needs_measuring(before: &DevelopSettings, after: &DevelopSettings, names_measurement: bool) -> bool {
    let (b, a) = (&before.negative, &after.negative);
    !names_measurement && b.measured.is_some() && (a.measure_neutral != b.measure_neutral || a.measure_border != b.measure_border)
}

/// [`measure_for_choice`] for an edit known to name a measurement or not. `fit`: the edit is stored
/// through `set_develop`, which fits a constrained crop to the warp; the measurement belongs to the
/// crop that is stored.
pub(crate) fn remeasure_for_choice(
    s: &mut Session,
    id: crate::PhotoId,
    before: &DevelopSettings,
    after: &mut DevelopSettings,
    names_measurement: bool,
    fit: bool,
    c: &str,
) -> Result<()> {
    if choice_needs_measuring(before, after, names_measurement) {
        // the crop the edit will store (`after` itself stays as asked)
        let fitted = if fit { s.fit_constrained_crop(id, after.clone()) } else { after.clone() };
        // the scan as `after` would decode it (its camera profile), not as the catalog has it now
        let asked = [(id, Some(std::sync::Arc::new(fitted.clone())))];
        let (_, src) = s.sources_with(&asked, SCAN).pop().ok_or_else(|| bad(c, "no such photo"))?;
        let (src, _) = src.map_err(|e| bad(c, e))?;
        let m = measure_scan(&src, &fitted, fitted.negative.measure_border, fitted.negative.measure_neutral, c)?;
        after.negative.measured = Some(m);
    }
    Ok(())
}

/// Whether `a` and `b` give the same positive of a scan.
pub(crate) fn converts_alike(a: &DevelopSettings, b: &DevelopSettings) -> bool {
    use lightcraft_pipeline::negative::enabled;
    enabled(a) == enabled(b) && (!enabled(a) || read_by_conversion(&a.negative) == read_by_conversion(&b.negative))
}

/// `n` as the conversion reads it: out of range numbers fitted, and the Advanced-only choices
/// (including the picked base and gray point) left out in Simple. Advanced with all of them at their
/// defaults converts as Simple does, so the flag alone is left out too.
fn read_by_conversion(n: &lightcraft_develop::Negative) -> lightcraft_develop::Negative {
    let mut n = n.sanitized();
    // (the balance choice reaches the positive only through the measurement it made, compared as stored)
    n.measure_neutral = Negative::default().measure_neutral;
    n.measure_border = Negative::default().measure_border;
    let d = lightcraft_develop::Negative::default();
    // (a tint's hue shows only at an Amount above 0, so it is left out at 0)
    if n.highlight_amount <= 0.0 {
        n.highlight_hue = d.highlight_hue;
    }
    if n.shadow_amount <= 0.0 {
        n.shadow_hue = d.shadow_hue;
    }
    if n.mid_amount <= 0.0 {
        n.mid_hue = d.mid_hue;
    }
    let mut simple = n.clone();
    (simple.tone, simple.look, simple.wb) = (d.tone, d.look, d.wb);
    (simple.highlights, simple.shadows, simple.whites, simple.blacks, simple.fade, simple.glow, simple.range) =
        (d.highlights, d.shadows, d.whites, d.blacks, d.fade, d.glow, d.range);
    (simple.base, simple.gray) = (None, None);
    (
        simple.separation,
        simple.highlight_hue,
        simple.highlight_amount,
        simple.highlight_reach,
        simple.shadow_hue,
        simple.shadow_amount,
        simple.shadow_reach,
        simple.mid_hue,
        simple.mid_amount,
        simple.highlight_rolloff,
        simple.shadow_rolloff,
    ) = (
        d.separation,
        d.highlight_hue,
        d.highlight_amount,
        d.highlight_reach,
        d.shadow_hue,
        d.shadow_amount,
        d.shadow_reach,
        d.mid_hue,
        d.mid_amount,
        d.highlight_rolloff,
        d.shadow_rolloff,
    );
    let advanced_only_at_defaults = lightcraft_develop::Negative { advanced: true, ..simple.clone() } == n;
    if !n.advanced || advanced_only_at_defaults {
        simple.advanced = false;
        return simple;
    }
    if lightcraft_pipeline::negative::gray_overrides_balance(&n) {
        // (a picked gray point that can be made gray states what is neutral: the renderer ignores the measured balance)
        if let Some(m) = n.measured.as_mut() {
            m.balance = [1.0; 3];
        }
    }
    n
}

/// Why a frame has no measurement. `flat`: the frame was read and framed but has no tonal range (the one case a
/// conversion goes on without), with the fingerprint of the scan read; else the scan could not be read or the crop has
/// no pixels, which fail a single photo.
pub(crate) struct Unmeasured {
    pub why: String,
    pub flat: Option<FailedScan>,
}

/// What measuring a frame found: its measurement, or why it has none.
pub(crate) type Found = std::result::Result<lightcraft_develop::NegativeMeasurement, Unmeasured>;

/// The reason an error gives, without the command it came from.
fn reason(e: crate::EngineError) -> String {
    match e {
        crate::EngineError::BadParams { msg, .. } => msg,
        e => e.to_string(),
    }
}

/// How many scans are held decoded at once while a selection is read: a core's worth, as the Auto white balance reads.
fn read_batch() -> usize {
    rayon::current_num_threads().clamp(1, 16)
}

/// Measures the scan `src` of a photo with settings `d`, inside its crop and orientation, with its measurement border and
/// balance choice: what switching the conversion on measures.
pub(crate) fn measure_read(src: &std::sync::Arc<lightcraft_raster::Rgb32f>, d: &DevelopSettings, c: &str) -> Found {
    match try_measure_scan(src, d, d.negative.measure_border, d.negative.measure_neutral, c) {
        Ok(found) => found.map_err(|why| Unmeasured { why, flat: Some(FailedScan::of(src)) }),
        Err(e) => Err(Unmeasured { why: reason(e), flat: None }),
    }
}

/// The photos a command acts on: `photos` (photo ids, each once), else the active photo.
fn photos_param(s: &Session, p: &Value, c: &str) -> Result<Vec<crate::PhotoId>> {
    match p.get("photos") {
        None | Some(Value::Null) => Ok(vec![s.active().ok_or_else(|| bad(c, "no active photo"))?]),
        Some(Value::Array(a)) => {
            let mut ids: Vec<crate::PhotoId> = Vec::with_capacity(a.len());
            for v in a {
                let id = crate::PhotoId(v.as_u64().ok_or_else(|| bad(c, "`photos` must be photo ids (whole numbers)"))?);
                if s.catalog.photo(id).is_none() {
                    return Err(bad(c, format!("no such photo {}", id.0)));
                }
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            if ids.is_empty() {
                return Err(bad(c, "`photos` is empty"));
            }
            Ok(ids)
        }
        Some(_) => Err(bad(c, "`photos` must be a list of photo ids")),
    }
}

/// The photos a paste or sync could not measure: `listed` with the reason, for its result.
#[derive(Default)]
pub(crate) struct NotMeasured {
    pub listed: Vec<(crate::PhotoId, String)>,
    flat: Vec<(crate::PhotoId, NegativeFrame, FailedScan)>,
}

impl NotMeasured {
    /// Records the flat frames, so the next edit does not measure them again. Called once the paste is committed:
    /// switching the conversion on forgets an earlier failure.
    pub(crate) fn remember(&self, s: &mut Session) {
        for (id, frame, scan) in &self.flat {
            s.media.remember_unmeasurable_frame(*id, *frame, scan);
        }
    }
}

/// The frames a paste or sync must measure: the settings `items` that came with the conversion on and no measurement,
/// when the paste `partial` named none (the conversion was copied without it). Each such photo is measured on its own
/// scan. Split as [`ConvertPlan`] is, so that the app can read the scans on a worker thread: [`Self::new`] (the session),
/// [`Self::run`] (no session) and [`Measured::fill`] (the session).
///
/// A paste that measures also reads, on the same worker, the Auto white balance of each target its commit will need
/// one for: the commit then reads no file on the session's thread.
pub(crate) struct MeasurePlan {
    /// The indexes in `items` of the photos to measure, each with the settings it will have.
    asked: Vec<(usize, std::sync::Arc<DevelopSettings>)>,
    reads: Vec<crate::media::FrameRead>,
    /// The Auto white balance reads: the index in `items` of each photo on Auto that may need its own (measured here,
    /// or its conversion changes otherwise), with the settings it will have, from where [`Session::auto_wb_reads`]
    /// says, as the commit would read them.
    auto: Vec<(usize, std::sync::Arc<DevelopSettings>, crate::media::AutoWbRead)>,
    auto_reads: Vec<crate::media::FrameRead>,
}

/// What [`MeasurePlan::run`] found: one result per photo asked.
pub(crate) struct Measured {
    asked: Vec<(usize, std::sync::Arc<DevelopSettings>)>,
    found: Vec<Found>,
    /// One per Auto read of the plan: the index in `items`, the settings with the measurement found and the Auto read,
    /// or why the pixels did not load.
    wb: Vec<(usize, DevelopSettings, Option<String>)>,
    reads: Reads,
}

impl MeasurePlan {
    pub(crate) fn new(s: &mut Session, items: &[(crate::PhotoId, DevelopSettings)], partial: &Value) -> MeasurePlan {
        use lightcraft_develop::WbMode;
        if !Self::may_measure(partial) {
            return MeasurePlan::none();
        }
        let asked: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(_, (_, d))| d.negative.enabled && d.negative.measured.is_none())
            .map(|(i, (_, d))| (i, std::sync::Arc::new(d.clone())))
            .collect();
        if asked.is_empty() {
            return MeasurePlan::none();
        }
        let wanted: Vec<_> = asked.iter().filter_map(|(i, d)| Some((items.get(*i)?.0, Some(d.clone())))).collect();
        let reads = s.frame_reads(&wanted, SCAN);
        let measured: std::collections::HashSet<usize> = asked.iter().map(|(i, _)| *i).collect();
        // (a photo measured here gets a new conversion; another one too when the paste changes it otherwise: the
        // commit's rule decides which of them take what is read)
        let on_auto: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(i, (id, d))| {
                d.wb.mode == WbMode::Auto && (measured.contains(i) || s.develop_of(*id).is_some_and(|before| crate::needs_own_auto(&before, d)))
            })
            .map(|(i, (id, d))| (i, *id, std::sync::Arc::new(d.clone())))
            .collect();
        let wanted: Vec<_> = on_auto.iter().map(|(_, id, d)| (*id, d.clone())).collect();
        let auto_reads = s.auto_wb_reads(&wanted);
        let auto = on_auto.into_iter().zip(&auto_reads).map(|((i, _, d), read)| (i, d, s.auto_wb_read(read))).collect();
        MeasurePlan { asked, reads, auto, auto_reads }
    }

    /// Whether pasting `partial` can measure: only a paste that brings the conversion (a key of `negative` that is not
    /// part of the measurement) without a measurement of its own measures; one of other settings leaves an unmeasured
    /// photo as it is.
    pub(crate) fn may_measure(partial: &Value) -> bool {
        let named = partial.get("negative").and_then(Value::as_object);
        let converts = named.is_some_and(|n| n.keys().any(|k| !lightcraft_develop::presets::MEASUREMENT_KEYS.contains(&k.as_str())));
        converts && !named.is_some_and(|n| n.contains_key("measured"))
    }

    /// A plan that reads nothing.
    pub(crate) fn none() -> MeasurePlan {
        MeasurePlan { asked: Vec::new(), reads: Vec::new(), auto: Vec::new(), auto_reads: Vec::new() }
    }

    /// How many scans are read.
    pub(crate) fn frames(&self) -> usize {
        self.reads.len()
    }

    /// Reads and measures each scan, then reads the Auto white balance of the photos on Auto, `progress(done, total)`
    /// after each read. `None` when `cancel` was set.
    pub(crate) fn run(self, cancel: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Option<Measured> {
        let MeasurePlan { asked, reads, auto, auto_reads } = self;
        let (scans, total) = (reads.len() as u64, (reads.len() + auto_reads.len()) as u64);
        let mut found = Vec::with_capacity(reads.len());
        let mut made = read_batches(
            &reads,
            cancel,
            &|done, _| progress(done, total),
            |i, src| match asked.get(i) {
                Some((_, d)) => measure_read(&src.image, d, "paste"),
                None => Err(Unmeasured { why: "the photo is no longer part of the paste".into(), flat: None }),
            },
            |_, got| found.push(got.unwrap_or_else(|why| Err(Unmeasured { why, flat: None }))),
        )?;
        // each photo's Auto on the positive the paste writes: with the measurement just found, or from the preset's
        // levels when its frame could not be measured
        let found_at: std::collections::HashMap<usize, usize> = asked.iter().enumerate().map(|(k, (i, _))| (*i, k)).collect();
        let settings: Vec<DevelopSettings> = auto
            .iter()
            .map(|(i, d, _)| {
                let mut next = (**d).clone();
                if let Some(k) = found_at.get(i) {
                    next.negative.measured = found.get(*k).and_then(|f| f.as_ref().ok()).cloned();
                }
                next
            })
            .collect();
        let mut wb = Vec::with_capacity(auto.len());
        let more = read_batches(
            &auto_reads,
            cancel,
            &|done, _| progress(scans + done, total),
            |i, src| {
                let (Some((_, _, read)), Some(d)) = (auto.get(i), settings.get(i)) else { return None };
                let mut next = d.clone();
                read.work_out(src, &mut next);
                Some(next)
            },
            |i, got| {
                let (Some((at, _, _)), Some(d)) = (auto.get(i), settings.get(i)) else { return };
                wb.push(match got {
                    Ok(Some(next)) => (*at, next, None),
                    Ok(None) => (*at, d.clone(), Some("the photo is no longer part of the paste".into())),
                    Err(why) => (*at, d.clone(), Some(why)),
                });
            },
        )?;
        made.add(more);
        Some(Measured { asked, found, wb, reads: made })
    }
}

impl Measured {
    /// Whether a read was asked of a raw developed with the camera profiles, loaded or not: what was measured and read
    /// holds only with the camera profiles of the plan.
    pub(crate) fn profiled(&self) -> bool {
        self.reads.profiled
    }

    /// Puts each measurement on its photo in `items.settings` (the items the plan was made from). The Auto white balance
    /// read for the photos on Auto goes to `items.auto_wb`, for the commit to use where it needs a photo's own Auto
    /// ([`Session::commit_with_worked_out_wb`]). The photos that could not be measured, with the reason, go to
    /// `items.failed`; they convert from the preset's levels.
    pub(crate) fn fill(self, s: &mut Session, items: &mut super::PasteItems) {
        s.learn_from_reads(&self.reads.learned);
        let mut failed = NotMeasured::default();
        for ((i, _), found) in self.asked.into_iter().zip(self.found) {
            let Some((id, d)) = items.settings.get_mut(i) else { continue };
            match found {
                Ok(m) => d.negative.measured = Some(m),
                Err(u) => {
                    failed.flat.extend(u.flat.map(|scan| (*id, NegativeFrame::from(&*d), scan)));
                    failed.listed.push((*id, u.why));
                }
            }
        }
        items.failed = failed;
        items.auto_wb = self
            .wb
            .into_iter()
            .filter_map(|(i, settings, failed)| Some(crate::WorkedWb { id: items.settings.get(i)?.0, settings, failed }))
            .collect();
    }
}

/// `[{id, reason}]` for the photos that could not be measured.
pub(crate) fn not_measured_json(failed: &[(crate::PhotoId, String)]) -> Value {
    Value::Array(failed.iter().map(|(id, why)| json!({"id": id.0, "reason": why})).collect())
}

/// What `develop.negative` was asked, apart from the photos.
struct Edit {
    preset: Option<&'static str>,
    tone: Option<String>,
    look: Option<String>,
    wb: Option<String>,
    /// The border stated, in percent (kept for the photo's later measurements).
    border: Option<f64>,
    balance: Option<bool>,
    on: bool,
    advanced: Option<bool>,
    remeasure: Option<bool>,
    clear_base: bool,
    clear_gray: bool,
}

impl Edit {
    fn parse(p: &Value, c: &str) -> Result<Edit> {
        let preset = match str_param(p, "preset") {
            Some(name) => Some(Preset::parse(name).ok_or_else(|| bad(c, format!("unknown film preset `{name}`")))?.name),
            None if p.get("preset").is_some_and(|v| !v.is_null()) => return Err(bad(c, "`preset` must be a name")),
            None => None,
        };
        let border = match p.get("border") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_f64() {
                Some(b) if b.is_finite() && (0.0..=45.0).contains(&b) => Some(b),
                _ => return Err(bad(c, "`border` must be a number from 0 to 45 (%)")),
            },
        };
        let e = Edit {
            preset,
            tone: choice(p, "tone", c, |n| Tone::parse(n).is_some())?,
            look: choice(p, "look", c, |n| Look::parse(n).is_some())?,
            wb: choice(p, "wb", c, |n| WbPreset::parse(n).is_some())?,
            border,
            balance: balance(p, c)?,
            on: flag(p, "on", c)?.unwrap_or(true),
            advanced: flag(p, "advanced", c)?,
            remeasure: flag(p, "measure", c)?,
            clear_base: flag(p, "clearBase", c)?.unwrap_or(false),
            clear_gray: flag(p, "clearGray", c)?.unwrap_or(false),
        };
        if e.remeasure == Some(false) && e.border.is_some() {
            return Err(bad(c, "`border` sets the area a measurement reads: it can't go with `measure: false`"));
        }
        Ok(e)
    }

    /// How the edit measures photo whose conversion is `current`.
    fn plan(&self, current: &Negative) -> Plan {
        let stated = self.border.is_some();
        // (in percent as stated: the result reports it as it came, not as a share turned back into a percent;
        // the photo's own is rounded so that a share turned back into a percent has no float noise)
        let percent = self.border.unwrap_or((current.measure_border * 1e8).round() / 1e6);
        let border = if stated { percent / 100.0 } else { current.measure_border };
        let neutral = self.balance.unwrap_or(current.measure_neutral);
        // Measured when the conversion goes on without a measurement, or on request (a stated border asks for it).
        // The stored measurement depends on the balance, so a changed one measures again.
        let explicit = self.remeasure.unwrap_or(stated) || neutral != current.measure_neutral;
        Plan { border, percent, neutral, explicit, measuring: explicit || (self.on && current.measured.is_none()) }
    }

    /// `d` with the edit made and `measured` (when it measured) stored.
    fn apply(&self, d: &mut DevelopSettings, plan: &Plan, measured: Option<lightcraft_develop::NegativeMeasurement>) {
        // (switching it on shows it: the eye of the Convert Negative section would
        // otherwise keep the conversion off while the command reports it on)
        if self.on {
            d.set_section_enabled("negative", true);
        }
        let n = &mut d.negative;
        n.enabled = self.on;
        n.measure_neutral = plan.neutral;
        if self.border.is_some() {
            n.measure_border = plan.border;
        }
        if let Some(a) = self.advanced {
            n.advanced = a;
        }
        if let Some(name) = self.preset {
            n.preset = name.to_string();
        }
        if let Some(t) = &self.tone {
            n.tone = t.clone();
        }
        if let Some(l) = &self.look {
            n.look = l.clone();
        }
        if let Some(w) = &self.wb {
            n.wb = w.clone();
        }
        if self.clear_base {
            n.base = None;
        }
        if self.clear_gray {
            n.gray = None;
        }
        if measured.is_some() {
            n.measured = measured;
        }
    }
}

/// How one photo is measured by an edit.
struct Plan {
    border: f64,
    percent: f64,
    neutral: bool,
    /// The edit asks for a measurement (a failure is an error); else it measures only because there is none.
    explicit: bool,
    measuring: bool,
}

/// A batch does not run while a slider drag is open on one of its photos: ending the drag would commit it even if the
/// batch then fails, and its setter could sync the drag's edit to photos the batch was not given.
fn refuse_during_drag(s: &Session, ids: &[crate::PhotoId], c: &str) -> Result<()> {
    match s.interaction.as_ref().filter(|i| ids.contains(&i.photo)) {
        Some(i) => Err(bad(c, format!("photo {} has a slider drag in progress: end or cancel it first", i.photo.0))),
        None => Ok(()),
    }
}

/// What a batch conversion, a roll or a paste checks before it writes, as it was when the command was planned: the
/// library, the undos and redos made ([`Session::rewinds`]: writing after an undo would drop the redo history the user
/// just made), the camera profiles, each target's settings (an edit, committed or live, changes them), and whether it is in Recently Deleted and
/// which file it is (a relinked photo's measurement would be the old file's, and so would one of a file whose content changed). Edits, ratings and imports of other photos
/// meanwhile leave the result as valid as it was, so they let it through.
pub(crate) struct Unchanged {
    library: u64,
    rewinds: u64,
    /// The camera profiles there were ([`crate::camera_profiles::profiles_key`]): a raw read with them measures in
    /// colours the photo has only while they stay.
    profiles: u64,
    settings: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
    /// Each target's deleted flag, source and content ([`crate::media::content_key`]), in the order of `settings`
    /// (`None`: not in the catalog).
    files: Vec<Option<(bool, lightcraft_catalog::Source, String)>>,
}

impl Unchanged {
    pub(crate) fn of(s: &Session, settings: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>) -> Unchanged {
        let files = settings.iter().map(|(id, _)| Self::file_of(s, *id)).collect();
        Unchanged { library: s.library_generation(), rewinds: s.rewinds(), profiles: crate::camera_profiles::profiles_key(), settings, files }
    }

    fn file_of(s: &Session, id: crate::PhotoId) -> Option<(bool, lightcraft_catalog::Source, String)> {
        s.catalog.photo(id).map(|p| (p.deleted, p.source.clone(), crate::media::content_key(p)))
    }

    /// An error that says what moved and that nothing was changed, when the library, the history or a target's
    /// settings or file moved since the plan of `c`, or the camera profiles did and a read was `profiled` (asked of a
    /// raw developed with them, whether it loaded or not: a JPEG or TIFF scan has none, and nothing made of it changes
    /// with them).
    pub(crate) fn check(&self, s: &Session, c: &str, profiled: bool) -> Result<()> {
        let what = if s.library_generation() != self.library {
            "another library was opened"
        } else if s.rewinds() != self.rewinds {
            "an undo or a redo happened"
        } else if profiled && Self::profiles_moved(self.profiles) {
            "the camera profiles changed"
        } else if self.settings.iter().zip(&self.files).any(|((id, _), before)| Self::file_of(s, *id) != *before) {
            "one of its photos was removed, moved or relinked, or its file changed"
        } else if self.settings.iter().any(|(id, before)| s.develop_of(*id).is_none_or(|now| now != *before)) {
            "one of its photos was edited"
        } else {
            return Ok(());
        };
        Err(crate::EngineError::Other(format!("{}: {what} while the frames were read, so nothing was changed; try again", label_of(c))))
    }

    /// The camera profiles there were when the plan was made.
    pub(crate) fn profiles(&self) -> u64 {
        self.profiles
    }

    /// Whether the camera profiles changed since they were `recorded` ([`crate::camera_profiles::profiles_key`]): a
    /// measurement or an Auto made with them no longer holds. Every write of what a read made asks this.
    pub(crate) fn profiles_moved(recorded: u64) -> bool {
        crate::camera_profiles::profiles_key() != recorded
    }
}

#[cfg(test)]
impl MeasurePlan {
    /// This plan as if the camera profiles changed after it was made, before its reads load.
    pub(crate) fn with_profiles_moved(mut self) -> MeasurePlan {
        self.reads = self.reads.into_iter().map(crate::media::FrameRead::with_profiles_moved).collect();
        self.auto_reads = self.auto_reads.into_iter().map(crate::media::FrameRead::with_profiles_moved).collect();
        self
    }
}

#[cfg(test)]
impl ConvertPlan {
    /// This plan as if the camera profiles changed after it was made, before its reads load.
    pub(crate) fn with_profiles_moved(mut self) -> ConvertPlan {
        self.reads = self.reads.into_iter().map(crate::media::FrameRead::with_profiles_moved).collect();
        self.unchanged = self.unchanged.with_other_profiles();
        self
    }
}

#[cfg(test)]
impl RollPlan {
    /// This plan as if the camera profiles changed after it was made, before its reads load.
    pub(crate) fn with_profiles_moved(mut self) -> RollPlan {
        self.reads = self.reads.into_iter().map(crate::media::FrameRead::with_profiles_moved).collect();
        self.unchanged = self.unchanged.with_other_profiles();
        self
    }
}

#[cfg(test)]
impl Unchanged {
    /// As if the camera profiles changed after the plan (they are the process's, which a test must not change).
    pub(crate) fn with_other_profiles(mut self) -> Unchanged {
        self.profiles = !self.profiles;
        self
    }
}

/// The menu label of the command `c`, for a message (its id when it has none).
fn label_of(c: &str) -> &str {
    super::find_command(c).map_or(c, |spec| spec.label)
}

/// Reads the frames of `reads` a few at a time, `each(index, scan)` on every frame that loaded (the frames of a batch in
/// parallel) and `sink(index, what each made, or why the frame has none)` on the calling thread in order. `progress(done,
/// total)` follows each frame, a frame that failed to load too, from the calling thread, so the counts arrive in order
/// (a batch's frames are counted when the batch ends). Stops between frames when `cancel` is set (`None`); else what the
/// reads were ([`Reads`]).
fn read_batches<T: Send>(
    reads: &[crate::media::FrameRead],
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(dyn Fn(u64, u64) + Sync),
    each: impl Fn(usize, &crate::media::DecodedSource) -> T + Sync,
    mut sink: impl FnMut(usize, std::result::Result<T, String>),
) -> Option<Reads> {
    use rayon::prelude::*;
    use std::sync::atomic::Ordering;
    let stopped = || cancel.load(Ordering::Relaxed);
    let total = reads.len() as u64;
    progress(0, total);
    // (decided by what was asked: a raw read that fails, or is refused below because the profiles changed under it,
    // makes the run depend on them as much as one that loads)
    let mut made = Reads { learned: Vec::new(), profiled: reads.iter().any(crate::media::FrameRead::profiled) };
    for (n, chunk) in reads.chunks(read_batch()).enumerate() {
        if stopped() {
            return None;
        }
        let first = n * read_batch();
        let loaded: Vec<std::result::Result<(T, Option<LearnedFacts>), String>> = chunk
            .par_iter()
            .enumerate()
            .map(|(i, read)| {
                if stopped() {
                    return Err("stopped".to_string());
                }
                let source = read.load()?;
                // (a raw decoded with other camera profiles than there are now, one the plan found in memory before
                // they changed, would be measured in colours the photo no longer has)
                if !source.fits_profiles(crate::camera_profiles::profiles_key()) {
                    return Err(crate::media::PROFILES_CHANGED.to_string());
                }
                let made = each(first + i, &source);
                Ok((made, read.learned(&source)))
            })
            .collect();
        if stopped() {
            return None;
        }
        for (i, got) in loaded.into_iter().enumerate() {
            sink(
                first + i,
                got.map(|(each_made, facts)| {
                    made.learned.extend(facts);
                    each_made
                }),
            );
            progress((first + i + 1) as u64, total);
        }
    }
    Some(made)
}

/// What the reads of [`read_batches`] were.
#[derive(Default)]
pub(crate) struct Reads {
    /// The photos' facts the decoders read, for [`Session::learn_from_reads`].
    learned: Vec<LearnedFacts>,
    /// Whether a read was asked of a raw developed with the camera profiles ([`crate::media::FrameRead::profiled`]),
    /// whether it loaded or not: what the run made holds only while they stay.
    profiled: bool,
}

impl Reads {
    fn add(&mut self, more: Reads) {
        self.learned.extend(more.learned);
        self.profiled |= more.profiled;
    }
}

/// `develop.negative` for several photos: the same edit on each, the ones that have no measurement (or all, with
/// `measure: true`) measured each on its own scan, one undo step.
/// A frame that has no measurement and has no tonal range converts without one and is listed in `notMeasured`; one
/// whose scan can't be read or whose crop has no pixels fails the whole edit before any edit is stored, as for one photo.
/// A list of one photo has the result and errors of the single-photo path, with no Auto Sync to the other selected photos.
///
/// Split so that the app can read the frames on a worker thread: [`ConvertPlan::new`] (the session: checks the parameters and
/// snapshots what the reads need), [`ConvertPlan::run`] (no session: reads and measures, stoppable, with progress) and
/// [`ConvertRun::apply`] (the session: refuses when the selection changed meanwhile, else writes one undo step). The command
/// does the three at once.
pub struct ConvertPlan {
    ids: Vec<crate::PhotoId>,
    edit: Edit,
    before: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
    plans: Vec<Plan>,
    /// The photos to measure, with the border and balance each will have.
    asked: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
    /// Detached scans still need a successful read. Measure only if their pixels changed.
    checks: std::collections::HashMap<crate::PhotoId, lightcraft_preview::Hash128>,
    reads: Vec<crate::media::FrameRead>,
    unchanged: Unchanged,
}

/// What [`ConvertPlan::run`] found.
pub struct ConvertRun {
    plan: ConvertPlan,
    /// One result per read. An unchanged flat scan has no new result.
    found: Vec<Option<Found>>,
    reads: Reads,
}

impl ConvertPlan {
    /// The plan of `develop.negative` with `photos` named in `p`.
    pub fn new(s: &mut Session, p: &Value) -> Result<ConvertPlan> {
        use std::sync::Arc;
        let c = "develop.negative";
        let ids = photos_param(s, p, c)?;
        let edit = Edit::parse(p, c)?;
        refuse_during_drag(s, &ids, c)?;
        let before: Vec<(crate::PhotoId, Arc<DevelopSettings>)> = ids
            .iter()
            .map(|id| s.develop_of(*id).map(|d| (*id, d)).ok_or_else(|| bad(c, format!("no such photo {}", id.0))))
            .collect::<Result<_>>()?;
        // a frame whose automatic measurement failed for this preview and framing, with the conversion still on, is not
        // measured again (and does not raise the notice again)
        let mut checks = std::collections::HashMap::new();
        let plans: Vec<Plan> = before
            .iter()
            .map(|(id, d)| {
                let mut plan = edit.plan(&d.negative);
                if plan.measuring
                    && !plan.explicit
                    && lightcraft_pipeline::negative::enabled(d)
                    && let Some(photo) = s.catalog.photo(*id)
                    && let Some(flat) = s.media.flat_scan(photo, NegativeFrame::from(&**d))
                {
                    match flat {
                        FlatScan::Available => plan.measuring = false,
                        FlatScan::Check(hash) => {
                            checks.insert(*id, hash);
                        }
                    }
                }
                plan
            })
            .collect();
        // each measuring photo is measured with the border and balance it will have
        let asked: Vec<_> = before
            .iter()
            .zip(&plans)
            .filter(|(_, plan)| plan.measuring)
            .map(|((id, d), plan)| {
                let mut probe = (**d).clone();
                probe.negative.measure_border = plan.border;
                probe.negative.measure_neutral = plan.neutral;
                (*id, Arc::new(probe))
            })
            .collect();
        let wanted: Vec<_> = asked.iter().map(|(id, d)| (*id, Some(d.clone()))).collect();
        let reads = s.frame_reads(&wanted, SCAN);
        let unchanged = Unchanged::of(s, before.clone());
        Ok(ConvertPlan { ids, edit, before, plans, asked, checks, reads, unchanged })
    }

    /// How many photos the command converts.
    pub fn photos(&self) -> usize {
        self.ids.len()
    }

    /// Frames that need measurement even if the source is unchanged.
    pub fn frames(&self) -> usize {
        self.reads.len() - self.checks.len()
    }

    /// Total reads reported to the task, including checks of previously flat scans.
    pub fn reads(&self) -> usize {
        self.reads.len()
    }

    /// Reads and measures each frame that needs it on its own scan, `progress(done, total)` after each. `None` when `cancel`
    /// was set: nothing is left to apply.
    pub fn run(mut self, cancel: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Option<ConvertRun> {
        let c = "develop.negative";
        let reads = std::mem::take(&mut self.reads);
        let asked = &self.asked;
        let mut found = Vec::with_capacity(reads.len());
        let made = read_batches(
            &reads,
            cancel,
            progress,
            |i, src| {
                let src = &src.image;
                let (id, d) = &asked[i];
                if self.checks.get(id).is_some_and(|hash| *hash == crate::media::scan_fingerprint(src)) {
                    return None;
                }
                Some(match try_measure_scan(src, d, d.negative.measure_border, d.negative.measure_neutral, c) {
                    Ok(found) => found.map_err(|why| Unmeasured { why, flat: Some(FailedScan::of(src)) }),
                    Err(e) => Err(Unmeasured { why: reason(e), flat: None }),
                })
            },
            |_, got| found.push(got.unwrap_or_else(|why| Some(Err(Unmeasured { why, flat: None })))),
        )?;
        Some(ConvertRun { plan: self, found, reads: made })
    }
}

impl ConvertRun {
    /// Writes the result as one undo step, or changes nothing and says so when the library, the history or a target's
    /// settings moved since the plan.
    pub fn apply(self, s: &mut Session) -> Result<Value> {
        let c = "develop.negative";
        let ConvertRun { plan, found, reads } = self;
        let ConvertPlan { ids, edit, before, plans, unchanged, .. } = plan;
        unchanged.check(s, c, reads.profiled)?;
        s.learn_from_reads(&reads.learned);
        let mut found = found.into_iter();
        let mut not_measured = Vec::new();
        let mut photos = Vec::new();
        let mut ops = Vec::new();
        let mut flat = Vec::new();
        for ((id, d), plan) in before.iter().zip(&plans) {
            let measured = if plan.measuring {
                match found.next().flatten() {
                    Some(Ok(m)) => Some(m),
                    // a measurement the edit asked for fails the edit, as for one photo
                    Some(Err(u)) if plan.explicit || u.flat.is_none() => {
                        if let [_] = ids.as_slice() {
                            return Err(bad(c, u.why));
                        }
                        return Err(bad(c, format!("photo {} could not be measured: {}", id.0, u.why)));
                    }
                    Some(Err(u)) => {
                        not_measured.push((*id, u.why));
                        flat.extend(u.flat.map(|scan| (*id, NegativeFrame::from(&**d), scan)));
                        None
                    }
                    None => None,
                }
            } else {
                None
            };
            let mut next = (**d).clone();
            let measured_now = measured.is_some();
            edit.apply(&mut next, plan, measured);
            let mut out = state(&next.negative, c)?;
            out["id"] = json!(id.0);
            if measured_now {
                out["border"] = json!(plan.percent);
            }
            photos.push(out);
            if next != **d {
                ops.extend(s.develop_op(*id, next, "Convert Negative"));
            }
        }
        if !ops.is_empty() {
            s.commit("Convert Negative", lightcraft_catalog::Op::Batch { ops })?;
        }
        // (after the commit: switching the conversion on forgets an earlier failure)
        for (id, frame, scan) in flat {
            s.media.remember_unmeasurable_frame(id, frame, &scan);
        }
        if let [_] = ids.as_slice() {
            let mut out = photos.remove(0);
            if let Some(obj) = out.as_object_mut() {
                obj.remove("id");
            }
            if let Some((_, why)) = not_measured.into_iter().next() {
                out["notMeasured"] = json!(why);
            }
            return Ok(out);
        }
        let mut out = json!({"photos": photos});
        if !not_measured.is_empty() {
            out["notMeasured"] = not_measured_json(&not_measured);
        }
        Ok(out)
    }
}

/// `develop.negativeRoll`: the frames of a selection measured together. Split as [`ConvertPlan`] is: [`RollPlan::new`],
/// [`RollPlan::run`], [`RollRun::apply`].
pub struct RollPlan {
    neutral: bool,
    before: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
    reads: Vec<crate::media::FrameRead>,
    unchanged: Unchanged,
}

/// What [`RollPlan::run`] found: the roll's measurement, or why it has none.
pub struct RollRun {
    plan: RollPlan,
    used: Vec<crate::PhotoId>,
    skipped: Vec<(crate::PhotoId, String)>,
    measured: Result<lightcraft_develop::NegativeMeasurement>,
    reads: Reads,
}

impl RollPlan {
    /// The plan of `develop.negativeRoll` with the photos and balance `p` names.
    pub fn new(s: &mut Session, p: &Value) -> Result<RollPlan> {
        let c = "develop.negativeRoll";
        // the photos the call names (`photos`, else `ids`, else `id`), else the selection
        let named = |k: &str| p.get(k).filter(|v| !v.is_null()).cloned();
        let ids = match (named("photos"), named("ids"), named("id")) {
            (Some(v), ..) | (None, Some(v), _) => photos_param(s, &json!({"photos": v}), c)?,
            (None, None, Some(v)) => photos_param(s, &json!({"photos": [v]}), c)?,
            _ => s.selected(),
        };
        let first = *ids.first().ok_or_else(|| bad(c, "no photos selected"))?;
        refuse_during_drag(s, &ids, c)?;
        let own = |id| s.develop_of(id).map(|d| d.negative.measure_neutral);
        let neutral = match balance(p, c)? {
            Some(n) => n,
            None => s.active().filter(|a| ids.contains(a)).and_then(own).or_else(|| own(first)).unwrap_or(true),
        };
        let before: Vec<_> = ids.iter().filter_map(|id| s.develop_of(*id).map(|d| (*id, d))).collect();
        let wanted: Vec<_> = before.iter().map(|(id, d)| (*id, Some(d.clone()))).collect();
        let reads = s.frame_reads(&wanted, SCAN);
        let unchanged = Unchanged::of(s, before.clone());
        Ok(RollPlan { neutral, before, reads, unchanged })
    }

    /// How many frames [`RollPlan::run`] reads.
    pub fn frames(&self) -> usize {
        self.reads.len()
    }

    /// Reads each frame as its own measurement would read it and measures them together, `progress(done, total)` after
    /// each. `None` when `cancel` was set: nothing is left to apply.
    pub fn run(mut self, cancel: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Option<RollRun> {
        let c = "develop.negativeRoll";
        let reads = std::mem::take(&mut self.reads);
        let mut roll = lightcraft_pipeline::negative::RollMeasure::new(self.neutral);
        let (mut used, mut skipped) = (Vec::new(), Vec::new());
        let before = &self.before;
        let made = read_batches(
            &reads,
            cancel,
            progress,
            |i, src| {
                let src = &src.image;
                // each frame as its own measurement would read it
                let d = &before[i].1;
                frame_scan(src, d, d.negative.measure_border, c).map_err(reason)
            },
            |i, got| {
                let (id, d) = &before[i];
                match got.and_then(|framed| framed).and_then(|f| roll.add(&f, d.negative.measure_border)) {
                    Ok(()) => used.push(*id),
                    Err(why) => skipped.push((*id, why)),
                }
            },
        )?;
        let measured = if used.is_empty() {
            let why = skipped.first().map(|(_, w)| format!(": {w}")).unwrap_or_default();
            Err(bad(c, format!("no frame has pixels to measure{why}")))
        } else {
            roll.finish().map_err(|e| bad(c, e))
        };
        Some(RollRun { plan: self, used, skipped, measured, reads: made })
    }
}

impl RollRun {
    /// Writes the measurement to the frames that contributed as one undo step, or changes nothing and says so when the
    /// library, the history or a frame's settings moved since the plan.
    pub fn apply(self, s: &mut Session) -> Result<Value> {
        let c = "develop.negativeRoll";
        let RollRun { plan, used, skipped, measured, reads } = self;
        let RollPlan { neutral, before, unchanged, .. } = plan;
        unchanged.check(s, c, reads.profiled)?;
        s.learn_from_reads(&reads.learned);
        let m = measured?;
        let ops: Vec<_> = before
            .iter()
            .filter(|(id, _)| used.contains(id))
            .filter_map(|(id, d)| {
                let mut next = (**d).clone();
                next.negative.measured = Some(m);
                next.negative.measure_neutral = neutral;
                (next != **d).then(|| s.develop_op(*id, next, "Measure Roll")).flatten()
            })
            .collect();
        if !ops.is_empty() {
            s.commit("Measure Roll", lightcraft_catalog::Op::Batch { ops })?;
        }
        Ok(json!({
            "measured": used.iter().map(|id| id.0).collect::<Vec<_>>(),
            "skipped": not_measured_json(&skipped),
            "measurement": m,
            "balance": if neutral { "neutral" } else { "scene" },
        }))
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "develop.negative",
                "Convert Negative",
                [],
                None,
                "{photos?: [photo ids] (default: the active photo with Auto Sync; a list, even of one photo, converts only those photos, no Auto Sync, one undo step; with several, the ones that have no measurement are measured, each on its own scan, and `measure: true` measures each again, one undo step, a slider drag in progress on one of them is an error: end or cancel it first, the result is {photos: [{id, …the conversion}], notMeasured?: [{id, reason}]} (a list of one photo returns the conversion itself) and a frame that has no measurement and no tonal range converts without one), on?: bool (default true; false changes the other choices and leaves the conversion off), advanced?: bool, preset?: film preset name, tone?, look?: names (\"\" = the preset's), wb?: name (\"\" = As Shot: presets set none), balance?: \"neutral\" (default: the measurement brings the channel medians together) | \"scene\" (the scene keeps its own colour); a change measures the scan again, also while off, measure?: bool (measure the scan again, also while off), border?: 0..45 (% of each edge the measurement leaves out, default 8, kept for the photo's later measurements; stating it measures the scan again, not with measure: false; the result's `border` is the one used), clearBase?: bool, clearGray?: bool} — the photo is a film negative, converted to a positive; switching it on measures the scan when it has no measurement yet (if the frame has no tonal range the conversion goes on with no measurement and the result has `notMeasured`: the reason, for the active photo once for the current preview and framing while conversion stays on; an unreadable scan, a crop with no pixels, a stated measure, border or balance still fails); an Auto white balance is worked out again on the positive → the conversion",
                has_active,
                |s, p| {
                    let c = "develop.negative";
                    let ids = photos_param(s, p, c)?;
                    // a named list, even of one photo, converts those photos only: no Auto Sync to the others
                    if p.get("photos").is_some_and(|v| !v.is_null()) {
                        let never = std::sync::atomic::AtomicBool::new(false);
                        let run = ConvertPlan::new(s, p)?.run(&never, &|_, _| {}).ok_or_else(|| bad(c, "stopped"))?;
                        return run.apply(s);
                    }
                    let id = ids[0];
                    let edit = Edit::parse(p, c)?;
                    let current = s.develop_of(id).unwrap_or_default().negative.clone();
                    let plan = edit.plan(&current);
                    // A measurement the edit does not state (switching on a photo that has none) may fail:
                    // the conversion then uses the preset's levels, as with no measurement, and the
                    // result says why.
                    let reading = if plan.explicit {
                        Reading::Measured(measure(s, id, plan.border, plan.neutral, c)?)
                    } else if plan.measuring {
                        let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
                        let d = s.develop_of(id).unwrap_or_default();
                        Reading::automatic(s, id, src, &d, c)?
                    } else {
                        Reading::Keep
                    };
                    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                    edit.apply(&mut d, &plan, None);
                    let measured = matches!(reading, Reading::Measured(_));
                    let mut out = reading.apply(s, id, d, c, "Convert Negative")?;
                    if measured {
                        out["border"] = json!(plan.percent);
                    }
                    Ok(out)
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "develop.negativeRoll",
                "Measure Selection as a Roll",
                [],
                None,
                "{photos?: [photo ids] (or `ids`, or one `id`; default: the selection), balance?: \"neutral\" | \"scene\" (default: the active photo's choice when it is one of the frames, else the first frame's)} → {measured: [photo ids], skipped: [{id, reason}], measurement, balance} — measures the frames together, each inside its own crop, orientation and measurement border, and stores that one measurement (and the balance) on every frame that has pixels to contribute, in one undo step (an error while a slider drag is in progress on one of them: end or cancel it first); the conversion's other settings and whether it is on stay as they are. Fails when no frame can contribute or the pooled samples have no tonal range",
                has_selection,
                |s, p| {
                    let c = "develop.negativeRoll";
                    let never = std::sync::atomic::AtomicBool::new(false);
                    let run = RollPlan::new(s, p)?.run(&never, &|_, _| {}).ok_or_else(|| bad(c, "stopped"))?;
                    run.apply(s)
                }
            )
        },
        cmd!(
            "crop.toFilmFrame",
            "Crop to Frame",
            [],
            None,
            "{margin?: 0..10 (% of the shorter side the crop is inset from the frame's edges, default 1), method?: auto|holder|picture (default auto), format?: auto|35mm|half|pano|6x4.5|6x6|6x7|6x8|6x9 (default auto)} — finds the exposed frame of the film scan (turned by up to 10°) and crops to it, setting the crop and the straighten angle. holder reads the film's geometry (strip edges, sprocket holes, the format's frame size, so it needs the holder and film border in view) and declines when unsure; picture reads the picture against the film base (for scans with no film structure, such as a flatbed scan of one frame); auto tries holder, then picture when holder finds no film structure (also a 120 strip whose edges it finds but whose frame size it can't establish); a strip whose frames holder places but can't choose between, or whose nearest frame is blank, is declined. format states the film format for holder (auto detects it). With Convert Negative on, the scan is measured again inside the new crop in the same step. Only the active photo changes, with Auto Sync on too. An error while a slider drag is open on the photo (develop.endInteraction or develop.cancelInteraction first). A picked film base that finds no frame is dropped for the base estimated from the scan (`note` says so). A crop that can't be measured keeps the frame found and drops the old measurement (`notMeasured`: the reason). No clear frame: an error naming the method tried, nothing changes → {rect, angle, measured, method: holder|picture, format?, confidence?, notMeasured?, note?}",
            has_active,
            |s, p| {
                let c = "crop.toFilmFrame";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                // The crop is committed from the settings the photo shows. With a drag open those carry its preview, which
                // Cancel and Undo of the crop could then not take back.
                if s.interaction.as_ref().is_some_and(|i| i.photo == id) {
                    return Err(bad(c, format!("photo {} has a slider drag in progress: end or cancel it first", id.0)));
                }
                let margin = match p.get("margin") {
                    None | Some(Value::Null) => 1.0,
                    Some(v) => match v.as_f64() {
                        Some(m) if m.is_finite() && (0.0..=10.0).contains(&m) => m,
                        _ => return Err(bad(c, "`margin` must be a number from 0 to 10 (%)")),
                    },
                };
                let method = match p.get("method") {
                    None | Some(Value::Null) => Method::Auto,
                    Some(Value::String(m)) => Method::from_name(m).ok_or_else(|| bad(c, format!("unknown method {m} (auto, holder or picture)")))?,
                    Some(m) => return Err(bad(c, format!("unknown method {m} (auto, holder or picture)"))),
                };
                let format = match p.get("format") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(f)) if f == "auto" => None,
                    Some(Value::String(f)) => Some(
                        Format::from_name(f)
                            .ok_or_else(|| bad(c, format!("unknown format {f} (auto, 35mm, half, pano, 6x4.5, 6x6, 6x7, 6x8 or 6x9)")))?,
                    ),
                    Some(f) => return Err(bad(c, format!("unknown format {f} (auto, 35mm, half, pano, 6x4.5, 6x6, 6x7, 6x8 or 6x9)"))),
                };
                // the oriented scan, whatever the crop is now
                let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                let o = src.oriented(d.orientation);
                let pixels = lightcraft_pipeline::negative::scan_values(&o);
                // The film base the user picked, else the one the scan shows. The measured base is not
                // used: before the crop it is read from a scan with the holder and the sprocket
                // holes in it, and can be the brightness of a hole.
                let known = d.negative.base.map(|b| b.map(|v| v as f32));
                let margin = (margin / 100.0) as f32;
                let find = |base| lightcraft_pipeline::negative::film::find_frame(&pixels, o.width, o.height, base, margin, format, method);
                // A base that finds no frame is not the end: the scan's own base is tried, and the result says so.
                let mut note = None;
                let frame = match known.map(|b| find(Some(b))) {
                    Some(Ok(f)) => f,
                    Some(Err(picked)) => match find(None) {
                        Ok(f) => {
                            note = Some(format!("the picked film base found no frame ({picked}): the base estimated from the scan was used"));
                            f
                        }
                        Err(e) => {
                            return Err(bad(c, format!("{e} (method tried: {}; with the picked film base: {picked})", method.name())));
                        }
                    },
                    None => find(None).map_err(|e| bad(c, format!("{e} (method tried: {})", method.name())))?,
                };
                let (w, h) = (o.width as f64, o.height as f64);
                let [x0, y0, x1, y1] = frame.rect.map(f64::from);
                let angle = (f64::from(frame.angle) * 100.0).round() / 100.0;
                d.crop.geometry = CropGeometry { rect: lightcraft_geom::Rect::new(x0, y0, x1, y1), angle }.constrained(w, h);
                let mut measured = false;
                let mut not_measured = None;
                if lightcraft_pipeline::negative::enabled(&d) {
                    // (the crop is stored with this measurement, so one undo step takes back both)
                    // A crop that can't be measured keeps the frame found, as when the conversion is switched on.
                    match try_measure_scan(&src, &d, d.negative.measure_border, d.negative.measure_neutral, c)? {
                        Ok(m) => {
                            d.negative.measured = Some(m);
                            measured = true;
                        }
                        Err(why) => {
                            // the measurement kept would be of another crop: the conversion uses the preset's levels
                            d.negative.measured = None;
                            not_measured = Some(why);
                        }
                    }
                }
                let r = d.crop.geometry.rect;
                // A detected frame belongs to this scan: it goes to this photo only (the explicit-target path), not to the
                // other selected photos through Auto Sync.
                if let Some(op) = s.develop_op(id, d, "Crop to Frame") {
                    s.commit("Crop to Frame", op)?;
                }
                let mut out = json!({ "rect": [r.x0, r.y0, r.x1, r.y1], "angle": angle, "measured": measured, "method": frame.method.name() });
                if let Some(f) = frame.format {
                    out["format"] = json!(f.name());
                }
                if let Some(q) = frame.confidence {
                    out["confidence"] = json!(q);
                }
                if let Some(why) = not_measured {
                    out["notMeasured"] = json!(why);
                }
                if let Some(note) = note {
                    out["note"] = json!(note);
                }
                Ok(out)
            }
        ),
        cmd!(
            "develop.negativePick",
            "Film Base Selector",
            [],
            None,
            "{x, y: normalized image point (outside 0..1 is the nearest edge), target?: base|gray (default base)} — the colour of the scan there is the film base (the unexposed border) or a gray point; switches the conversion on and to Advanced; measures the scan when it has no measurement (if the scan has no tonal range the pick is kept with no measurement and the result has `notMeasured`: the reason, once for the current preview and framing while conversion stays on; an unreadable scan or a crop with no pixels still fails); an Auto white balance is worked out again on the positive",
            has_active,
            |s, p| {
                let c = "develop.negativePick";
                let (x, y) = (f64_req(p, "x", c)?, f64_req(p, "y", c)?);
                if !(x.is_finite() && y.is_finite()) {
                    return Err(bad(c, "`x` and `y` must be numbers"));
                }
                let gray = match p.get("target") {
                    None | Some(Value::Null) => false,
                    Some(Value::String(t)) if t == "base" => false,
                    Some(Value::String(t)) if t == "gray" => true,
                    Some(t) => return Err(bad(c, format!("unknown target {t} (base or gray)"))),
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                // the scan the measurement reads, read once for both
                let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
                let d = s.develop_of(id).unwrap_or_default();
                // A small neighbourhood of the oriented scan (the negative, before any conversion),
                // about a 100th of its long edge across.
                let o = src.oriented(d.orientation);
                if o.width == 0 || o.height == 0 {
                    return Err(bad(c, "the photo has no pixels"));
                }
                // the far edge (1.0) is in the last pixel, not one past it
                let at = |v: f64, n: usize| ((v.clamp(0.0, 1.0) * n as f64) as isize).min(n as isize - 1);
                let (cx, cy) = (at(x, o.width), at(y, o.height));
                let r = (o.width.max(o.height) / 200).clamp(2, 32) as isize;
                let patch: Vec<[f32; 3]> =
                    (-r..=r).flat_map(|dy| (-r..=r).map(move |dx| (dx, dy))).map(|(dx, dy)| o.get_clamped(cx + dx, cy + dy)).collect();
                let colour = lightcraft_pipeline::negative::scan_colour_mean(&patch);
                // (a scan that can't be measured is still picked from: the conversion then uses the preset's levels)
                let reading = Reading::automatic(s, id, src, &d, c)?;
                let mut d = (*d).clone();
                d.set_section_enabled("negative", true);
                let n = &mut d.negative;
                n.enabled = true;
                n.advanced = true;
                if gray {
                    n.gray = Some(colour);
                } else {
                    n.base = Some(colour);
                }
                reading.apply(s, id, d, c, if gray { "Gray Point" } else { "Film Base" })
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use lightcraft_develop::DEFAULT_MEASURE_BORDER as DEFAULT_BORDER;
    use lightcraft_geom::Rect;
    use lightcraft_raster::Rgb32f;

    use super::*;

    /// A scan whose colour changes along both axes, so a measurement depends on where it reads.
    fn scan(w: usize, h: usize) -> Rgb32f {
        Rgb32f::from_fn(w, h, |x, y| {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            [0.2 + 0.6 * u, 0.3 + 0.5 * v, 0.2 + 0.3 * u * v]
        })
    }

    fn settings(rect: [f64; 4], angle: f64) -> DevelopSettings {
        let mut d = DevelopSettings::default();
        d.crop.geometry.rect = Rect::new(rect[0], rect[1], rect[2], rect[3]);
        d.crop.geometry.angle = angle;
        d
    }

    /// A frame read from a raw decoded with other camera profiles than there are now (a decode the plan found in memory
    /// before they changed) is not measured: its colours are not the photo's any more.
    #[test]
    fn a_frame_decoded_with_other_camera_profiles_is_not_measured() {
        let now = crate::camera_profiles::profiles_key();
        let mut d = DevelopSettings::default();
        d.negative.enabled = true;
        let plan = |profiles: u64| {
            let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
            let decoded = crate::media::DecodedSource { profiles, ..crate::media::DecodedSource::new(std::sync::Arc::new(scan(64, 48)), Some(info)) };
            let read = crate::media::FrameRead::of_decoded(crate::PhotoId(1), decoded);
            MeasurePlan { asked: vec![(0, std::sync::Arc::new(d.clone()))], reads: vec![read], auto: Vec::new(), auto_reads: Vec::new() }
        };
        let never = std::sync::atomic::AtomicBool::new(false);
        let why = |profiles| plan(profiles).run(&never, &|_, _| {}).unwrap().found.remove(0).err().map(|u| u.why);
        assert_eq!(why(now), None, "a decode with the profiles there are is measured");
        let stale = why(!now).unwrap_or_default();
        assert!(stale.contains("camera profiles"), "{stale}");
    }

    /// A turned crop is measured only where it overlaps the turned scan: the bounding box of the
    /// turned scan has corners no scan pixel reaches, and the sampler would read the edge there.
    #[test]
    fn a_turned_crop_must_overlap_the_turned_scan() {
        let src = scan(100, 100);
        let missing = settings([0.0, 0.0, 0.1, 0.1], 45.0);
        let e = measure_scan(&src, &missing, 0.0, true, "t").expect_err("no scan pixels under the crop");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop in the same corner that reaches the scan is measured
        assert!(measure_scan(&src, &settings([0.0, 0.0, 0.3, 0.3], 45.0), 0.0, true, "t").is_ok());
        assert!(measure_scan(&src, &settings([0.0, 0.0, 0.1, 0.1], -45.0), 0.0, true, "t").is_err());
        assert!(measure_scan(&src, &settings([0.9, 0.9, 1.0, 1.0], 45.0), 0.0, true, "t").is_err());
    }

    /// The border the measurement leaves out can remove the only part of a crop that reaches the scan.
    #[test]
    fn a_turned_crop_must_reach_the_scan_inside_the_border() {
        let src = scan(100, 100);
        let tip = settings([0.0, 0.0, 0.16, 0.16], 45.0);
        assert!(measure_scan(&src, &tip, 0.0, true, "t").is_ok());
        let e = measure_scan(&src, &tip, DEFAULT_BORDER, true, "t").expect_err("the border leaves no scan pixels");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop with scan pixels inside the border is still measured
        assert!(measure_scan(&src, &settings([0.0, 0.0, 0.4, 0.4], 45.0), DEFAULT_BORDER, true, "t").is_ok());
    }

    /// A crop can overlap the turned scan inside the border and still have no sample center in it:
    /// the samples are a grid of pixel centers, and the sampler reads the edge for the rest.
    #[test]
    fn a_turned_crop_needs_a_sample_inside_the_scan() {
        let src = scan(100, 100);
        let corner = settings([0.0, 0.0, 0.16, 0.16], 45.0);
        let e = measure_scan(&src, &corner, DEFAULT_BORDER, true, "t").expect_err("no sample center in the scan");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop that reaches a few centers is measured
        assert!(measure_scan(&src, &settings([0.0, 0.0, 0.2, 0.2], 45.0), DEFAULT_BORDER, true, "t").is_ok());
    }

    /// The border is cut in whole pixels of the sample grid, so a crop whose continuous inset misses the scan can
    /// still have a sample inside it: a 10x10 grid has no border pixel at 8%, and its last sample is in the scan.
    #[test]
    fn a_turned_crop_is_measured_when_a_sample_outside_the_border_inset_is_in_the_scan() {
        let src = scan(100, 100);
        let crop = settings([0.104, 0.0, 0.204, 0.1], 45.0);
        assert!(measure_scan(&src, &crop, DEFAULT_BORDER, true, "t").is_ok());
    }

    /// With a gray point in Advanced the renderer ignores the measured balance, so a change of it
    /// alone converts alike. In Simple, or with no gray point, it reaches the positive.
    #[test]
    fn the_balance_is_ignored_only_with_a_gray_point_in_advanced() {
        let measured = |balance: [f64; 3]| lightcraft_develop::NegativeMeasurement { base: [0.9; 3], black: [0.9; 3], white: [0.2; 3], balance };
        let with = |advanced: bool, gray: Option<[f64; 3]>, balance: [f64; 3]| {
            let mut d = DevelopSettings::default();
            d.negative.enabled = true;
            d.negative.advanced = advanced;
            d.negative.gray = gray;
            d.negative.measured = Some(measured(balance));
            d
        };
        let (a, b) = ([1.0; 3], [0.8, 1.0, 1.25]);
        let gray = Some([0.5, 0.4, 0.3]);
        assert!(converts_alike(&with(true, gray, a), &with(true, gray, b)), "ignored with a gray point");
        assert!(!converts_alike(&with(true, None, a), &with(true, None, b)), "used without one");
        assert!(!converts_alike(&with(false, gray, a), &with(false, gray, b)), "used in Simple");
        // the levels still count
        let mut other = with(true, gray, a);
        if let Some(m) = other.negative.measured.as_mut() {
            m.white = [0.3; 3];
        }
        assert!(!converts_alike(&with(true, gray, a), &other));
    }

    /// A crop on the last half pixel of the scan keeps that pixel instead of starting past the end.
    #[test]
    fn a_crop_on_the_last_half_pixel_keeps_the_last_pixel() {
        let src = scan(64, 32);
        let right = settings([63.5 / 64.0, 0.0, 1.0, 1.0], 0.0);
        assert!(measure_scan(&src, &right, 0.0, true, "t").is_ok());
        let bottom = settings([0.0, 31.5 / 32.0, 1.0, 1.0], 0.0);
        assert!(measure_scan(&src, &bottom, 0.0, true, "t").is_ok());
        // an extent under half a pixel is still too small
        let thin = settings([63.7 / 64.0, 0.0, 1.0, 1.0], 0.0);
        assert!(measure_scan(&src, &thin, 0.0, true, "t").is_err());
    }
}
