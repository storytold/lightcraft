//! Convert Negative: switch the conversion of the active photo (or of the photos a call names) on or off,
//! measure the scan, choose the film preset and the advanced choices, pick the film base or a gray point from
//! the scan, and measure several frames together as a roll. The sliders are develop controls (`negative.*`,
//! set with `develop.set`).

use lightcraft_develop::{DevelopSettings, Negative};
use lightcraft_geom::CropGeometry;
use lightcraft_pipeline::negative::Channels;
use lightcraft_pipeline::negative::film::{Format, Look, Method, Preset, Tone, WbPreset};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_req, has_active, has_selection, str_param};
use crate::media::{FailedScan, FlatScan, LearnedFacts, NegativeFrame, SourceLevel};
use crate::{PhotoId, Result, Session};

/// The photo's conversion as the panel and the control channel see it. `raw`: the photo is a raw.
fn state(d: &DevelopSettings, raw: bool, c: &str) -> Result<Value> {
    let n = &d.negative;
    let mut v = serde_json::to_value(n).map_err(|e| bad(c, format!("the conversion could not be described: {e}")))?;
    if let Some(o) = v.as_object_mut() {
        o.insert("presetName".into(), json!(lightcraft_pipeline::negative::preset_of(n).name));
        o.insert("balance".into(), json!(if n.measure_neutral { "neutral" } else { "scene" }));
        // (`range` is the stored number, which can mean automatic)
        o.insert("dynamicRange".into(), json!(lightcraft_pipeline::negative::dynamic_range(d, raw)));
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
    measure_scan(&src, s.source_info(id).raw, &d, border, neutral, c)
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
        let raw = s.source_info(id).raw;
        let frame = NegativeFrame::of(d, raw);
        // A pasted conversion can be on without ever having tried this scan.
        if d.negative.measured.is_some() || (lightcraft_pipeline::negative::enabled(d) && s.media.unmeasurable(id, frame)) {
            return Ok(Self::Keep);
        }
        Ok(match try_measure_scan(&image, raw, d, d.negative.measure_border, d.negative.measure_neutral, c)? {
            Ok(m) => Self::Measured(m),
            Err(reason) => Self::Unmeasurable { image, frame, reason },
        })
    }

    fn apply(self, s: &mut Session, id: PhotoId, mut d: DevelopSettings, c: &str, label: &str) -> Result<Value> {
        if let Self::Measured(m) = self {
            d.negative.measured = Some(m);
        }
        let mut out = state(&d, s.source_info(id).raw, c)?;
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
/// It reads the blocks `pipeline::negative::MeasureGrid` gives (the framing inside `border` of each
/// edge, in blocks of whole pixels, for at most `max_samples`). A block is taken at its center in
/// the framing, which `frame` maps to the oriented scan (rotation about its center, the inverse of
/// `crop_quad_norm`); the sampler reads the edge pixel for a center outside `[0, ow) x [0, oh)`.
/// Stops at the first sample inside the scan, and allocates nothing.
fn samples_reach_scan(frame: &lightcraft_pipeline::geometry::Frame, w: usize, h: usize, border: f64) -> bool {
    let max_samples = lightcraft_pipeline::negative::film::MeasureOptions::default().max_samples;
    let Some(grid) = lightcraft_pipeline::negative::MeasureGrid::new(w, h, border, max_samples) else {
        return false;
    };
    let (sw, sh) = grid.size();
    let center = |r: std::ops::Range<usize>| (r.start + r.end) as f64 / 2.0;
    let to_scan = frame.out_to_oriented(w, h);
    (0..sh).any(|y| {
        let cy = center(grid.rows(y));
        (0..sw).any(|x| {
            let p = to_scan.apply(lightcraft_geom::Point::new(center(grid.cols(x)), cy));
            p.x >= 0.0 && p.x < frame.ow && p.y >= 0.0 && p.y < frame.oh
        })
    })
}

/// [`measure`] of a scan already read, with the photo's settings `d`. `raw`: the scan is a raw.
fn measure_scan(
    src: &lightcraft_raster::Rgb32f,
    raw: bool,
    d: &DevelopSettings,
    border: f64,
    neutral: bool,
    c: &str,
) -> Result<lightcraft_develop::NegativeMeasurement> {
    try_measure_scan(src, raw, d, border, neutral, c)?.map_err(|e| bad(c, e))
}

/// [`measure_scan`] telling a scan that can't be measured (the inner `Err`, with the reason: a flat frame has no
/// tonal range) from a crop that has no pixels to measure (the outer one, always an error).
fn try_measure_scan(
    src: &lightcraft_raster::Rgb32f,
    raw: bool,
    d: &DevelopSettings,
    border: f64,
    neutral: bool,
    c: &str,
) -> Result<std::result::Result<lightcraft_develop::NegativeMeasurement, String>> {
    let framed = frame_scan(src, d, border, c)?;
    Ok(lightcraft_pipeline::negative::measure(&framed, d, raw, border, neutral).map_err(|e| e.to_string()))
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
        // (the whole crop is checked here: the measurement's border is whole pixels of the framing, which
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
        let (src, info) = src.map_err(|e| bad(c, e))?;
        let m = measure_scan(&src, info.raw, &fitted, fitted.negative.measure_border, fitted.negative.measure_neutral, c)?;
        after.negative.measured = Some(m);
    }
    Ok(())
}

/// Whether `a` and `b` give the same positive of a scan.
pub(crate) fn converts_alike(a: &DevelopSettings, b: &DevelopSettings) -> bool {
    use lightcraft_pipeline::negative::{carried, enabled};
    enabled(a) == enabled(b) && carried(a) == carried(b) && (!enabled(a) || read_by_conversion(a) == read_by_conversion(b))
}

/// The conversion settings of `s` as the conversion reads them: out of range numbers fitted, and the Advanced-only choices
/// (including the picked base and gray point) left out in Simple. Advanced with all of them at their
/// defaults converts as Simple does, so the flag alone is left out too.
fn read_by_conversion(s: &DevelopSettings) -> lightcraft_develop::Negative {
    let mut n = s.negative.sanitized();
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
    if lightcraft_pipeline::negative::gray_overrides_balance(s) {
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
/// balance choice: what switching the conversion on measures. `raw`: the scan is a raw.
pub(crate) fn measure_read(src: &std::sync::Arc<lightcraft_raster::Rgb32f>, raw: bool, d: &DevelopSettings, c: &str) -> Found {
    match try_measure_scan(src, raw, d, d.negative.measure_border, d.negative.measure_neutral, c) {
        Ok(found) => found.map_err(|why| Unmeasured { why, flat: Some(FailedScan::of(src)) }),
        Err(e) => Err(Unmeasured { why: reason(e), flat: None }),
    }
}

/// Measures each photo of `asked` on its own scan, with its own settings (crop, orientation, border and balance
/// choice). The scans are read and measured in parallel, a few at a time. A photo that can't be measured (its scan
/// doesn't load, the crop has no pixels, the frame is flat) has the reason instead, with `flat` telling the last from
/// the others.
pub(crate) fn measure_each(s: &mut Session, asked: &[(crate::PhotoId, std::sync::Arc<DevelopSettings>)], c: &str) -> Vec<(crate::PhotoId, Found)> {
    use rayon::prelude::*;
    let mut out = Vec::with_capacity(asked.len());
    for chunk in asked.chunks(read_batch()) {
        let wanted: Vec<_> = chunk.iter().map(|(id, d)| (*id, Some(d.clone()))).collect();
        let reads = s.sources_with(&wanted, SCAN);
        let found: Vec<Found> = reads
            .into_par_iter()
            .zip(chunk.par_iter())
            .map(|((_, read), (_, d))| {
                let (src, info) = read.map_err(|why| Unmeasured { why, flat: None })?;
                measure_read(&src, info.raw, d, c)
            })
            .collect();
        out.extend(chunk.iter().map(|(id, _)| *id).zip(found));
    }
    out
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

/// The settings `items` of a paste or sync that came with the conversion on and no measurement, when the paste
/// `partial` named none (the conversion was copied without it): each such photo is measured on its own scan. The photos that
/// could not be measured, with the reason, are returned; they convert from the preset's levels.
pub(crate) fn measure_unmeasured(s: &mut Session, items: &mut [(crate::PhotoId, DevelopSettings)], partial: &Value) -> NotMeasured {
    // only a paste that brings the conversion (a key of `negative` that is not part of the measurement) without a
    // measurement of its own measures; one of other settings leaves an unmeasured photo as it is
    let named = partial.get("negative").and_then(Value::as_object);
    let converts = named.is_some_and(|n| n.keys().any(|k| !lightcraft_develop::presets::MEASUREMENT_KEYS.contains(&k.as_str())));
    let carries = named.is_some_and(|n| n.contains_key("measured"));
    if !converts || carries {
        return NotMeasured::default();
    }
    let needy: Vec<usize> = (0..items.len()).filter(|i| items[*i].1.negative.enabled && items[*i].1.negative.measured.is_none()).collect();
    let asked: Vec<_> = needy.iter().map(|i| (items[*i].0, std::sync::Arc::new(items[*i].1.clone()))).collect();
    let mut failed = NotMeasured::default();
    for (i, (id, found)) in needy.into_iter().zip(measure_each(s, &asked, "paste")) {
        match found {
            Ok(m) => items[i].1.negative.measured = Some(m),
            Err(u) => {
                failed.flat.extend(u.flat.map(|scan| (id, NegativeFrame::of(&items[i].1, s.source_info(id).raw), scan)));
                failed.listed.push((id, u.why));
            }
        }
    }
    failed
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

/// What a batch conversion or a roll checks before it writes, as it was when the command was planned: the library, the
/// commit count (an undo moves it) and each target's settings (a live edit changes them without a commit).
struct Unchanged {
    library: u64,
    commits: u64,
    settings: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
}

impl Unchanged {
    fn of(s: &Session, settings: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>) -> Unchanged {
        Unchanged { library: s.library_generation(), commits: s.commits(), settings }
    }

    /// An error that says nothing was changed when the library, the history or a target's settings moved since the plan.
    fn check(&self, s: &Session, c: &str) -> Result<()> {
        let moved = self.settings.iter().any(|(id, before)| s.develop_of(*id).is_none_or(|now| now != *before));
        if s.library_generation() != self.library || s.commits() != self.commits || moved {
            return Err(bad(c, "the selection changed while its frames were read, so nothing was changed; try again"));
        }
        Ok(())
    }
}

/// Reads the frames of `reads` a few at a time, `each(index, scan)` on every frame that loaded (the frames of a batch in
/// parallel) and `sink(index, what each made, or why the frame has none)` on the calling thread in order. `progress(done,
/// total)` follows each frame, a frame that failed to load too, from the calling thread, so the counts arrive in order
/// (a batch's frames are counted when the batch ends). Stops between frames when `cancel` is set (`None`); else the photos' facts the decoders
/// read, for [`Session::learn_from_reads`].
fn read_batches<T: Send>(
    reads: &[crate::media::FrameRead],
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(dyn Fn(u64, u64) + Sync),
    each: impl Fn(usize, &std::sync::Arc<lightcraft_raster::Rgb32f>, bool) -> T + Sync,
    mut sink: impl FnMut(usize, std::result::Result<T, String>),
) -> Option<Vec<LearnedFacts>> {
    use rayon::prelude::*;
    use std::sync::atomic::Ordering;
    let stopped = || cancel.load(Ordering::Relaxed);
    let total = reads.len() as u64;
    progress(0, total);
    let mut learned = Vec::new();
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
                let made = each(first + i, &source.image, read.is_raw(&source));
                Ok((made, read.learned(&source)))
            })
            .collect();
        if stopped() {
            return None;
        }
        for (i, got) in loaded.into_iter().enumerate() {
            sink(
                first + i,
                got.map(|(made, facts)| {
                    learned.extend(facts);
                    made
                }),
            );
            progress((first + i + 1) as u64, total);
        }
    }
    Some(learned)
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
    learned: Vec<LearnedFacts>,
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
                    && let Some(flat) = s.media.flat_scan(photo, NegativeFrame::of(d, s.source_info(*id).raw))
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
        let learned = read_batches(
            &reads,
            cancel,
            progress,
            |i, src, raw| {
                let (id, d) = &asked[i];
                if self.checks.get(id).is_some_and(|hash| *hash == crate::media::scan_fingerprint(src)) {
                    return None;
                }
                Some(match try_measure_scan(src, raw, d, d.negative.measure_border, d.negative.measure_neutral, c) {
                    Ok(found) => found.map_err(|why| Unmeasured { why, flat: Some(FailedScan::of(src)) }),
                    Err(e) => Err(Unmeasured { why: reason(e), flat: None }),
                })
            },
            |_, got| found.push(got.unwrap_or_else(|why| Some(Err(Unmeasured { why, flat: None })))),
        )?;
        Some(ConvertRun { plan: self, found, learned })
    }
}

impl ConvertRun {
    /// Writes the result as one undo step, or changes nothing and says so when the library, the history or a target's
    /// settings moved since the plan.
    pub fn apply(self, s: &mut Session) -> Result<Value> {
        let c = "develop.negative";
        let ConvertRun { plan, found, learned } = self;
        let ConvertPlan { ids, edit, before, plans, unchanged, .. } = plan;
        unchanged.check(s, c)?;
        s.learn_from_reads(&learned);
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
                        flat.extend(u.flat.map(|scan| (*id, NegativeFrame::of(d, s.source_info(*id).raw), scan)));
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
            let mut out = state(&next, s.source_info(*id).raw, c)?;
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

/// `develop.negativeRoll`: the frames of a selection measured as a roll. A photo of an earlier process gets the one
/// measurement of all the frames, as it always did; the others keep their own levels and take the roll's color. Split as
/// [`ConvertPlan`] is: [`RollPlan::new`], [`RollPlan::run`], [`RollRun::apply`].
pub struct RollPlan {
    neutral: bool,
    /// The settings of a photo on an earlier process, which every frame is pooled as; `None` when there is none, so no
    /// frame takes the pooled measurement.
    earlier: Option<std::sync::Arc<DevelopSettings>>,
    before: Vec<(crate::PhotoId, std::sync::Arc<DevelopSettings>)>,
    reads: Vec<crate::media::FrameRead>,
    unchanged: Unchanged,
}

/// What [`RollPlan::run`] found.
pub struct RollRun {
    plan: RollPlan,
    skipped: Vec<(crate::PhotoId, String)>,
    /// The measurement of each frame that has one, with its place in the plan, or why there is none.
    measured: Result<Vec<(usize, lightcraft_develop::NegativeMeasurement)>>,
    /// The one measurement of the frames of earlier processes.
    pooled: Option<lightcraft_develop::NegativeMeasurement>,
    /// The places of the frames that keep their own color: too few of their kind to tell the roll's.
    alone: Vec<usize>,
    learned: Vec<LearnedFacts>,
}

impl RollPlan {
    /// The plan of `develop.negativeRoll` with the photos and balance `p` names.
    pub fn new(s: &mut Session, p: &Value) -> Result<RollPlan> {
        use lightcraft_pipeline::negative::takes_roll_color;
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
            None => s.active().filter(|a| ids.contains(a)).and_then(own).or_else(|| own(first)).unwrap_or(Negative::default().measure_neutral),
        };
        let before: Vec<_> = ids.iter().filter_map(|id| s.develop_of(*id).map(|d| (*id, d))).collect();
        let wanted: Vec<_> = before.iter().map(|(id, d)| (*id, Some(d.clone()))).collect();
        let reads = s.frame_reads(&wanted, SCAN);
        let unchanged = Unchanged::of(s, before.clone());
        let earlier = before.iter().find(|(_, d)| !takes_roll_color(d)).map(|(_, d)| d.clone());
        Ok(RollPlan { neutral, earlier, before, reads, unchanged })
    }

    /// How many frames [`RollPlan::run`] reads.
    pub fn frames(&self) -> usize {
        self.reads.len()
    }

    /// Reads each frame as its own measurement would read it and measures them as a roll, `progress(done, total)` after
    /// each. `None` when `cancel` was set: nothing is left to apply.
    pub fn run(mut self, cancel: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Option<RollRun> {
        use lightcraft_pipeline::negative::{RollMeasure, measure, takes_roll_color, with_roll_color};
        let c = "develop.negativeRoll";
        let reads = std::mem::take(&mut self.reads);
        // (an earlier process converts in sRGB, whatever the scan is)
        let mut pool = self.earlier.as_deref().map(|d| (RollMeasure::new(Channels::Srgb, self.neutral), d));
        let (mut own, mut pooled, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        let (before, neutral, pooling) = (&self.before, self.neutral, pool.is_some());
        let learned = read_batches(
            &reads,
            cancel,
            progress,
            |i, src, raw| {
                // each frame as its own measurement would read it
                let d = &before[i].1;
                let border = d.negative.measure_border;
                let framed = frame_scan(src, d, border, c).map_err(reason)?;
                let found = takes_roll_color(d).then(|| measure(&framed, d, raw, border, neutral).map(|m| (Channels::of(d, raw), m)));
                Ok((found, pooling.then_some(framed)))
            },
            |i, got: std::result::Result<std::result::Result<_, String>, String>| {
                let (id, d) = &before[i];
                let taken = got.and_then(|read| read).and_then(|(found, framed)| {
                    if let (Some((pool, earlier)), Some(framed)) = (&mut pool, framed) {
                        pool.add_photo(&framed, earlier, d.negative.measure_border)?;
                    }
                    match found {
                        Some(found) => own.push((i, found?)),
                        None => pooled.push(i),
                    }
                    Ok(())
                });
                if let Err(why) = taken {
                    skipped.push((*id, why));
                }
            },
        )?;
        let (mut one, mut alone) = (None, Vec::new());
        let measured = if own.is_empty() && pooled.is_empty() {
            let why = skipped.first().map(|(_, w)| format!(": {w}")).unwrap_or_default();
            Err(bad(c, format!("no frame has pixels to measure{why}")))
        } else {
            let (at, frames): (Vec<usize>, Vec<_>) = own.into_iter().unzip();
            let mut found = Vec::with_capacity(before.len());
            for (i, (m, colored)) in at.into_iter().zip(with_roll_color(&frames)) {
                found.push((i, m));
                if !colored {
                    alone.push(i);
                }
            }
            match pool.filter(|_| !pooled.is_empty()).map(|(pool, _)| pool.finish()).transpose() {
                Ok(m) => {
                    one = m;
                    if let Some(m) = m {
                        found.extend(pooled.into_iter().map(|i| (i, m)));
                    }
                    found.sort_by_key(|(i, _)| *i);
                    Ok(found)
                }
                Err(e) => Err(bad(c, e)),
            }
        };
        Some(RollRun { plan: self, skipped, measured, pooled: one, alone, learned })
    }
}

impl RollRun {
    /// Writes the measurements to the frames that have one as one undo step, or changes nothing and says so when the
    /// library, the history or a frame's settings moved since the plan.
    pub fn apply(self, s: &mut Session) -> Result<Value> {
        let c = "develop.negativeRoll";
        let RollRun { plan, skipped, measured, pooled, alone, learned } = self;
        let RollPlan { neutral, before, unchanged, .. } = plan;
        unchanged.check(s, c)?;
        s.learn_from_reads(&learned);
        let measured: Vec<_> = measured?.into_iter().filter_map(|(i, m)| before.get(i).map(|(id, d)| (*id, d, m))).collect();
        let ops: Vec<_> = measured
            .iter()
            .filter_map(|(id, d, m)| {
                let mut next = (***d).clone();
                next.negative.measured = Some(*m);
                next.negative.measure_neutral = neutral;
                (next != ***d).then(|| s.develop_op(*id, next, "Measure Roll")).flatten()
            })
            .collect();
        if !ops.is_empty() {
            s.commit("Measure Roll", lightcraft_catalog::Op::Batch { ops })?;
        }
        Ok(json!({
            "measured": measured.iter().map(|(id, ..)| id.0).collect::<Vec<_>>(),
            "skipped": not_measured_json(&skipped),
            "measurements": measured.iter().map(|(id, _, m)| json!({"id": id.0, "measurement": m})).collect::<Vec<_>>(),
            "measurement": pooled,
            "ownColor": alone.iter().filter_map(|i| before.get(*i)).map(|(id, _)| id.0).collect::<Vec<_>>(),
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
                "{photos?: [photo ids] (default: the active photo with Auto Sync; a list, even of one photo, converts only those photos, no Auto Sync, one undo step; with several, the ones that have no measurement are measured, each on its own scan, and `measure: true` measures each again, one undo step, a slider drag in progress on one of them is an error: end or cancel it first, the result is {photos: [{id, …the conversion}], notMeasured?: [{id, reason}]} (a list of one photo returns the conversion itself) and a frame that has no measurement and no tonal range converts without one), on?: bool (default true; false changes the other choices and leaves the conversion off), advanced?: bool, preset?: film preset name, tone?, look?: names (\"\" = the preset's), wb?: name (\"\" = As Shot: presets set none), balance?: \"scene\" (default for a new conversion: only the black and white points are neutral, the scene keeps its own colour) | \"neutral\" (the measurement also brings the channel medians together); a change measures the scan again, also while off, measure?: bool (measure the scan again, also while off), border?: 0..45 (% of each edge the measurement leaves out, default 8, kept for the photo's later measurements; stating it measures the scan again, not with measure: false; the result's `border` is the one used), clearBase?: bool, clearGray?: bool} — the photo is a film negative, converted to a positive; switching it on measures the scan when it has no measurement yet (if the frame has no tonal range the conversion goes on with no measurement and the result has `notMeasured`: the reason, for the active photo once for the current preview and framing while conversion stays on; an unreadable scan, a crop with no pixels, a stated measure, border or balance still fails); an Auto white balance is worked out again on the positive → the conversion",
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
                "{photos?: [photo ids] (or `ids`, or one `id`; default: the selection), balance?: \"neutral\" | \"scene\" (default: the active photo's choice when it is one of the frames, else the first frame's)} → {measured: [photo ids], skipped: [{id, reason}], measurements: [{id, measurement}], measurement, ownColor: [photo ids], balance} — measures each frame inside its own crop, orientation and measurement border, and stores its measurement (and the balance) on it, in one undo step (an error while a slider drag is in progress on one of them: end or cancel it first). From process V53 a frame keeps its own brightness and takes the color of the roll: a black or white point whose color is far from the roll's is brought near it, so the same surface is not equally bright in every frame. Raws and other files have a roll color each, from three frames on; a frame of a kind with fewer is measured alone and listed in ownColor. Photos on an earlier process share one measurement of all the frames together, which is `measurement` (null when there are none). The conversion's other settings and whether it is on stay as they are. A frame with no pixels, or from V53 no tonal range, is skipped. Fails when no frame can be measured",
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
                let known = d.negative.base.map(|b| b.map(|v| v.clamp(0.0, 1.0) as f32));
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
                    match try_measure_scan(&src, s.source_info(id).raw, &d, d.negative.measure_border, d.negative.measure_neutral, c)? {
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
                let colour = lightcraft_pipeline::negative::scan_colour_mean(&patch, Channels::of(&d, s.source_info(id).raw));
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

    /// A turned crop is measured only where it overlaps the turned scan: the bounding box of the
    /// turned scan has corners no scan pixel reaches, and the sampler would read the edge there.
    #[test]
    fn a_turned_crop_must_overlap_the_turned_scan() {
        let src = scan(100, 100);
        let missing = settings([0.0, 0.0, 0.1, 0.1], 45.0);
        let e = measure_scan(&src, false, &missing, 0.0, true, "t").expect_err("no scan pixels under the crop");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop in the same corner that reaches the scan is measured
        assert!(measure_scan(&src, false, &settings([0.0, 0.0, 0.3, 0.3], 45.0), 0.0, true, "t").is_ok());
        assert!(measure_scan(&src, false, &settings([0.0, 0.0, 0.1, 0.1], -45.0), 0.0, true, "t").is_err());
        assert!(measure_scan(&src, false, &settings([0.9, 0.9, 1.0, 1.0], 45.0), 0.0, true, "t").is_err());
    }

    /// The border the measurement leaves out can remove the only part of a crop that reaches the scan.
    #[test]
    fn a_turned_crop_must_reach_the_scan_inside_the_border() {
        let src = scan(100, 100);
        let tip = settings([0.0, 0.0, 0.16, 0.16], 45.0);
        assert!(measure_scan(&src, false, &tip, 0.0, true, "t").is_ok());
        let e = measure_scan(&src, false, &tip, DEFAULT_BORDER, true, "t").expect_err("the border leaves no scan pixels");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop with scan pixels inside the border is still measured
        assert!(measure_scan(&src, false, &settings([0.0, 0.0, 0.4, 0.4], 45.0), DEFAULT_BORDER, true, "t").is_ok());
    }

    /// A crop can overlap the turned scan inside the border and still have no sample center in it:
    /// the samples are a grid of pixel centers, and the sampler reads the edge for the rest.
    #[test]
    fn a_turned_crop_needs_a_sample_inside_the_scan() {
        let src = scan(100, 100);
        let corner = settings([0.0, 0.0, 0.16, 0.16], 45.0);
        let e = measure_scan(&src, false, &corner, DEFAULT_BORDER, true, "t").expect_err("no sample center in the scan");
        assert!(e.to_string().contains("too small"), "{e}");
        // a crop that reaches a few centers is measured
        assert!(measure_scan(&src, false, &settings([0.0, 0.0, 0.2, 0.2], 45.0), DEFAULT_BORDER, true, "t").is_ok());
    }

    /// The border is cut in whole pixels of the sample grid, so a crop whose continuous inset misses the scan can
    /// still have a sample inside it: a 10x10 grid has no border pixel at 8%, and its last sample is in the scan.
    #[test]
    fn a_turned_crop_is_measured_when_a_sample_outside_the_border_inset_is_in_the_scan() {
        let src = scan(100, 100);
        let crop = settings([0.104, 0.0, 0.204, 0.1], 45.0);
        assert!(measure_scan(&src, false, &crop, DEFAULT_BORDER, true, "t").is_ok());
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
        assert!(measure_scan(&src, false, &right, 0.0, true, "t").is_ok());
        let bottom = settings([0.0, 31.5 / 32.0, 1.0, 1.0], 0.0);
        assert!(measure_scan(&src, false, &bottom, 0.0, true, "t").is_ok());
        // an extent under half a pixel is still too small
        let thin = settings([63.7 / 64.0, 0.0, 1.0, 1.0], 0.0);
        assert!(measure_scan(&src, false, &thin, 0.0, true, "t").is_err());
    }
}
