//! Masking and Remove (spot) commands on the active photo; a spot command can name another photo with `id`.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{
    BrushStroke, DevelopSettings, LocalAdjustments, MAX_COLOR_RANGE_SAMPLES, MAX_POINT_COLORS, MAX_RED_EYES, MIXER_BANDS, Mask, MaskComponent,
    MaskOp, MaskShape, PointColor, RedEye, Spot, SpotMode, controls,
};
use lightcraft_geom::Point;
use lightcraft_pipeline::{ColorRangePicker, Covered};
use serde_json::{Value, json};

use super::{CommandSpec, bad, bool_or, cmd, f64_or, f64_req, has_active, index_req, ok, point, str_param};
use crate::segment::{Click, MAX_CLICKS};
use crate::{Result, Session};

/// The most colours one drag over an area adds to a colour range.
pub(crate) const MAX_AREA_SAMPLES: usize = 8;

/// Caps a colour-range shape's sample list at [`MAX_COLOR_RANGE_SAMPLES`] (render cost is pixels x samples).
fn cap_color_range_samples(shape: &mut MaskShape) {
    if let MaskShape::ColorRange { samples, .. } = shape {
        samples.truncate(MAX_COLOR_RANGE_SAMPLES);
    }
}

fn shape_from(kind: &str, p: &Value, c: &str) -> Result<MaskShape> {
    Ok(match kind {
        "wholePhoto" => MaskShape::WholePhoto,
        "brush" => MaskShape::Brush { strokes: vec![] },
        "linear" => {
            MaskShape::Linear { start: point(p, "start").unwrap_or(Point::new(0.5, 0.25)), end: point(p, "end").unwrap_or(Point::new(0.5, 0.6)) }
        }
        "radial" => MaskShape::Radial {
            center: point(p, "center").unwrap_or(Point::new(0.5, 0.5)),
            rx: f64_or(p, "rx", 0.22),
            ry: f64_or(p, "ry", 0.16),
            angle: f64_or(p, "angle", 0.0),
            feather: f64_or(p, "feather", 50.0),
            invert: bool_or(p, "invert", false),
        },
        // New sky selections use SAM 3's concept mask. Keep MaskShape::Sky's legacy
        // renderer unchanged so opening an existing edit never changes its appearance.
        "sky" => MaskShape::Prompt { text: "sky".into(), seg: seg_param(p), detail: vec![], edge: 0.0 },
        "subject" => MaskShape::Subject,
        "background" => MaskShape::Background,
        "luminanceRange" => MaskShape::LuminanceRange {
            lo: f64_or(p, "lo", 0.6),
            hi: f64_or(p, "hi", 1.0),
            lo_feather: f64_or(p, "loFeather", 0.1),
            hi_feather: f64_or(p, "hiFeather", 0.1),
        },
        "colorRange" => {
            let samples: Vec<[f64; 3]> = p
                .get("samples")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| Some([s.get(0)?.as_f64()?, s.get(1)?.as_f64()?, s.get(2)?.as_f64()?]))
                        .take(MAX_COLOR_RANGE_SAMPLES)
                        .collect()
                })
                .unwrap_or_default();
            MaskShape::ColorRange { samples, refine: f64_or(p, "refine", 50.0) }
        }
        "object" => MaskShape::Object { hint: points(p, "points"), exclude: points(p, "exclude"), seg: seg_param(p), detail: vec![], edge: 0.0 },
        "prompt" => {
            MaskShape::Prompt { text: str_param(p, "text").unwrap_or_default().trim().to_string(), seg: seg_param(p), detail: vec![], edge: 0.0 }
        }
        other => {
            return Err(bad(
                c,
                format!(
                    "unknown mask kind `{other}` (brush|linear|radial|sky|subject|background|luminanceRange|colorRange|object|prompt|wholePhoto)"
                ),
            ));
        }
    })
}

/// Sky works without installing a model. Stored segmentations still replay as-is,
/// and a configured remote worker can supply SAM 3 without local weights.
fn new_shape(s: &Session, kind: &str, p: &Value, c: &str) -> Result<MaskShape> {
    let shape = shape_from(kind, p, c)?;
    if kind == "sky" && matches!(shape, MaskShape::Prompt { seg: None, .. }) && !s.segmenter.installed() && s.segmenter.remote_endpoint().is_none() {
        return Ok(MaskShape::Sky);
    }
    Ok(shape)
}

/// The result key telling the caller a Sky, Subject or Background selection used legacy detection
/// (`legacySky` / `legacySubject`), so it can say so: the mask itself is not marked, and redoing
/// it once SAM 3 is available can give a different selection.
fn legacy_key(shape: &MaskShape) -> Option<&'static str> {
    match shape {
        MaskShape::Sky => Some("legacySky"),
        MaskShape::Subject | MaskShape::Background => Some("legacySubject"),
        _ => None,
    }
}

fn with_legacy(mut out: Value, key: Option<&str>) -> Value {
    if let (Some(key), Some(o)) = (key, out.as_object_mut()) {
        o.insert(key.into(), json!(true));
    }
    out
}

fn is_subject(kind: &str) -> bool {
    matches!(kind, "subject" | "background")
}

/// SAM 3 can run: installed locally, or a remote worker configured.
fn sam_available(s: &Session) -> bool {
    s.segmenter.installed() || s.segmenter.remote_endpoint().is_some()
}

/// An Object that waits for the photo's subject. Not inverted while it waits: an inverted empty component would select
/// the whole photo; the result sets it.
fn waiting_component(op: MaskOp) -> MaskComponent {
    let shape = MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
    MaskComponent { name: None, op, invert: false, shape }
}

/// A new mask on photo `id` holding a [`waiting_component`]: its id and the command's reply. With `apply_effect` it
/// starts with the effect last applied to a mask of `kind`.
pub(super) fn add_waiting(
    s: &mut Session,
    id: lightcraft_catalog::PhotoId,
    name: Option<&str>,
    kind: &str,
    apply_effect: bool,
    c: &str,
) -> Result<(u32, Value)> {
    let next = s.develop_of(id).map(|d| d.next_mask_id()).unwrap_or(1);
    let name = name.map_or_else(|| format!("Mask {next}"), str::to_string);
    let mut mask = Mask { id: next, name, components: vec![waiting_component(MaskOp::Add)], ..Default::default() };
    if apply_effect {
        super::mask_effects::apply_remembered_effect(s, kind, &mut mask);
    }
    let out = masks_edit(s, c, "Add Mask", |masks, active| {
        masks.push(mask);
        *active = Some(next);
        Ok(())
    })?;
    Ok((next, out))
}

/// Subject / Background with SAM 3: a new mask (or, with `into`, a component of mask `into.0`
/// combined by `into.1`) holding an Object that waits for the photo's subject, found as Lens
/// Blur's Find Subject finds it (`develop::subject_point`, `Session::segment_subject_later`: the
/// people / animals at the camera's focus point or the likeliest subject, else the object there).
/// Background is the same selection inverted, so its edge is the subject's. The selection is
/// stored with the mask, so renders and exports never need the model.
fn add_sam_subject(s: &mut Session, kind: &str, p: &Value, into: Option<(u32, MaskOp)>, apply_effect: bool, c: &str) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let (point, from) = super::develop::subject_point(s, id, c)?;
    // (`invert` is a component's: mask.add ignores it for every kind, as it does without SAM 3)
    let invert = (kind == "background") != (into.is_some() && bool_or(p, "invert", false));
    let (mask, comp, mut out) = match into {
        None => {
            let (next, out) = add_waiting(s, id, str_param(p, "name"), kind, apply_effect, c)?;
            (next, 0, out)
        }
        Some((mid, op)) => {
            let waiting = waiting_component(op);
            let mut comp = 0;
            let out = masks_edit(s, c, "Edit Mask", |masks, _| {
                let i = find(masks, mid, c)?;
                masks[i].components.push(waiting);
                comp = masks[i].components.len() - 1;
                Ok(())
            })?;
            (mid, comp, out)
        }
    };
    let focus = (from == "camera").then_some(point);
    match s.segment_subject_later(id, mask, comp, point, focus, Some(invert)) {
        Ok(false) => {}
        // waited for, and made as without a model
        Ok(true) => out["legacySubject"] = json!(true),
        Err(e) => {
            // nothing half-made: the waiting component goes again
            let _ = s.execute("edit.undo", &json!({}));
            return Err(ai_err(e));
        }
    }
    out["pending"] = json!(s.segmenter.background);
    out["subject"] = json!(from);
    Ok(out)
}

/// `[[x, y], …]` normalized points under `key`.
fn points(p: &Value, key: &str) -> Vec<Point> {
    p.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
        .unwrap_or_default()
}

/// A segmentation passed in (`seg`: a stored or replayed AI mask; the model isn't needed).
fn seg_param(p: &Value) -> Option<lightcraft_develop::SegMask> {
    p.get("seg").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// What a new AI shape still needs once it is added.
enum Later {
    Nothing,
    /// Background mode: these Object clicks are segmented on the worker.
    Clicks(Vec<Point>, Vec<Point>),
    /// Background mode: the Describe selection is computed first; the mask is added when found.
    Text(String),
}

/// Compute the segmentation of a new AI shape (Object with clicks, Prompt) — or, in background
/// mode, say what to queue. An Object without clicks stays empty until the photo is clicked
/// (the photo is analyzed meanwhile); a Prompt that matches nothing is an error. Shapes given
/// with their `seg` need no model.
fn resolve_ai(s: &mut Session, shape: &mut MaskShape, c: &str) -> Result<Later> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let background = s.segmenter.background;
    match shape {
        MaskShape::Object { seg: Some(_), .. } | MaskShape::Prompt { seg: Some(_), .. } => {}
        MaskShape::Object { hint, exclude, .. } if !hint.is_empty() && background => {
            // refused here, not when the worker later fails at the model's limit after "pending"
            if hint.len() + exclude.len() > crate::segment::MAX_CLICKS {
                return Err(ai_err(format!("an Object selection takes at most {} clicks", crate::segment::MAX_CLICKS)));
            }
            s.segmenter.require_objects()?;
            return Ok(Later::Clicks(std::mem::take(hint), std::mem::take(exclude)));
        }
        MaskShape::Object { hint, exclude, seg, .. } if !hint.is_empty() => {
            s.segmenter.require_objects()?;
            *seg = Some(segment(s, |s| s.segment_clicks(id, &clicks_of(hint, exclude)))?);
        }
        MaskShape::Object { .. } => {
            // the clicks come later: refuse an Object mask that could never be computed (no
            // model) rather than leave an empty one; in the app, analyze the photo meanwhile
            s.segmenter.require_objects()?;
            if background {
                segment(s, |s| s.segment_prepare(id))?;
            }
        }
        MaskShape::Prompt { text, .. } if background => {
            s.segmenter.require_model()?;
            if text.trim().is_empty() {
                return Err(ai_err("describe what to select"));
            }
            return Ok(Later::Text(text.clone()));
        }
        MaskShape::Prompt { text, seg, .. } => {
            let found = segment(s, |s| s.segment_text(id, text))?;
            *seg = Some(found.ok_or_else(|| ai_err(format!("nothing matching “{text}” was found in this photo")))?);
        }
        _ => {}
    }
    Ok(Later::Nothing)
}

/// Queue what a new AI component (component `comp` of mask `mask`) still needs.
fn queue_later(s: &mut Session, later: Later, mask: u32, comp: usize, mut out: Value) -> Result<Value> {
    if let Later::Clicks(hint, exclude) = later {
        let id = s.active().ok_or_else(|| ai_err("no active photo"))?;
        segment(s, |s| s.segment_clicks_later(id, mask, comp, hint, exclude))?;
        out["pending"] = json!(true);
    }
    Ok(out)
}

/// AI mask failures are shown as they are (not as "invalid parameters").
fn ai_err(msg: impl Into<String>) -> crate::EngineError {
    crate::EngineError::Other(msg.into())
}

/// A segmentation call: the model is checked first, so a missing one is [`crate::EngineError::ModelMissing`]
/// (the segmenter's own errors are text).
fn segment<T>(s: &mut Session, f: impl FnOnce(&mut Session) -> std::result::Result<T, String>) -> Result<T> {
    s.segmenter.require_model()?;
    f(s).map_err(ai_err)
}

pub(crate) fn clicks_of(include: &[Point], exclude: &[Point]) -> Vec<Click> {
    include.iter().map(|p| Click { at: *p, include: true }).chain(exclude.iter().map(|p| Click { at: *p, include: false })).collect()
}

fn masks_edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Mask>, &mut Option<u32>) -> Result<()>) -> Result<Value> {
    masks_edit_or_replace(s, c, label, |masks, active| f(masks, active).map(|()| true))
}

/// [`masks_edit`] whose `f` says whether it edited the masks in place (`true`), or put a new component in the place of
/// one (`false`: [`Session::set_develop`], not [`Session::set_develop_of_masks`]).
fn masks_edit_or_replace(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Mask>, &mut Option<u32>) -> Result<bool>) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let mut active = s.active_mask;
    // the Lens Blur focus follows its mask: a deleted one stops being the focus, so a new mask
    // that gets its id (the next id is the highest + 1) doesn't turn into it
    let focus = d.lens_blur.focus_mask.filter(|f| d.masks.iter().any(|m| m.id == *f));
    let in_place = f(&mut d.masks, &mut active)?;
    d.lens_blur.focus_mask = focus.filter(|f| d.masks.iter().any(|m| m.id == *f));
    if in_place {
        s.set_develop_of_masks(id, d, label)?;
    } else {
        s.set_develop(id, d, label)?;
    }
    s.active_mask = active;
    // (a deleted mask's Find Subject request must not fill a later mask that takes its id)
    s.forget_stale_subject_requests();
    Ok(with_mask_limit(s, id, json!({"activeMask": active})))
}

/// `out` with the masks of photo `id` whose adjustments its renders apply (`appliedMasks`, ids in order) and the most
/// there can be at its size (`maxMasks`, null while its size is unknown). It says which masks are within the limit, not
/// that their selections are ready: an Object mask waiting for its clicks is listed too. While `maxMasks` is null there
/// is no limit to apply: every visible mask with components is listed, and the list says nothing about what a render
/// leaves out (it still caps by the decoded size of the source).
pub(super) fn with_mask_limit(s: &Session, id: crate::PhotoId, mut out: Value) -> Value {
    let max = s.max_masks(id);
    let d = s.develop_of(id).unwrap_or_default();
    let applied: Vec<u32> = lightcraft_pipeline::masks::evaluated_up_to(&d.masks, max.unwrap_or(usize::MAX)).map(|m| m.id).collect();
    out["appliedMasks"] = json!(applied);
    out["maxMasks"] = json!(max);
    out
}

/// Most pieces a tapered ⇧-click segment is cut into.
const MAX_TAPER_STEPS: usize = 64;

/// The strokes a ⇧-click adds: `to` drawn on from point `from`, the last point of stroke `last` (a straight segment
/// to `to`'s first point, then the rest of `to`). When the brush's size, feather or flow changed since `last`, the
/// segment is cut into pieces whose values step from `last`'s to `to`'s, so the line tapers; strokes combine by their
/// maximum, so the pieces join without building up.
fn connected_strokes(from: Point, last: &BrushStroke, to: BrushStroke) -> Vec<BrushStroke> {
    let Some(&first) = to.points.first() else { return vec![to] };
    let same = |a: f64, b: f64| (a - b).abs() <= 1e-9;
    // pen pressure along the line: the last dab's at its start, the click's at its end (none when neither has any)
    let pressured = !last.pressure.is_empty() || !to.pressure.is_empty();
    let (p_from, p_to) = (last.pressure_at(0), to.pressure_at(0));
    if same(last.size, to.size) && same(last.feather, to.feather) && same(last.flow, to.flow) {
        let mut points = Vec::with_capacity(to.points.len() + 1);
        points.push(from);
        points.extend(to.points.iter().copied());
        let pressure = if pressured { std::iter::once(p_from).chain((0..to.points.len()).map(|i| to.pressure_at(i))).collect() } else { Vec::new() };
        return vec![BrushStroke { points, pressure, ..to }];
    }
    // about 5% of size, or 2 points of feather or flow, per piece
    let ratio = if last.size > 0.0 && to.size > 0.0 { (to.size / last.size).ln().abs() / 1.05f64.ln() } else { 0.0 };
    let needed = [ratio, (to.feather - last.feather).abs() / 2.0, (to.flow - last.flow).abs() / 2.0]
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(1.0f64, f64::max);
    let steps = (needed.ceil() as usize).clamp(1, MAX_TAPER_STEPS);
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let at = |t: f64| Point::new(lerp(from.x, first.x, t), lerp(from.y, first.y, t));
    let mut out: Vec<BrushStroke> = (0..steps)
        .map(|i| {
            let (t0, t1) = (i as f64 / steps as f64, (i + 1) as f64 / steps as f64);
            let p = |t: f64| (f64::from(p_from) + (f64::from(p_to) - f64::from(p_from)) * t) as f32;
            BrushStroke {
                points: vec![at(t0), at(t1)],
                size: lerp(last.size, to.size, t1),
                feather: lerp(last.feather, to.feather, t1),
                flow: lerp(last.flow, to.flow, t1),
                pressure: if pressured { vec![p(t0), p(t1)] } else { Vec::new() },
                ..to.clone()
            }
        })
        .collect();
    if to.points.len() > 1 {
        out.push(to);
    }
    out
}

pub(super) fn parse_mask_id(v: &Value, c: &str) -> Result<u32> {
    v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad(c, "`id` must be a non-negative integer that fits in u32"))
}

/// Omitted or null targets keep the command's default; malformed explicit targets never do.
fn optional_mask_id(p: &Value, c: &str) -> Result<Option<u32>> {
    p.get("id").filter(|v| !v.is_null()).map(|v| parse_mask_id(v, c)).transpose()
}

pub(super) fn mask_id(p: &Value, active: Option<u32>, c: &str) -> Result<u32> {
    optional_mask_id(p, c)?.or(active).ok_or_else(|| bad(c, "no mask selected (give `id`)"))
}

fn optional_index(p: &Value, key: &str, c: &str) -> Result<Option<usize>> {
    p.get(key)
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| bad(c, format!("`{key}` must be a non-negative integer that fits in usize")))
        })
        .transpose()
}

fn find(masks: &mut [Mask], id: u32, c: &str) -> Result<usize> {
    masks.iter().position(|m| m.id == id).ok_or_else(|| bad(c, format!("no mask {id}")))
}

fn set_color_section(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "mask.setColorSection";
    let id = parse_mask_id(p.get("id").ok_or_else(|| bad(C, "missing `id`"))?, C)?;
    let section = str_param(p, "section").ok_or_else(|| bad(C, "`section` must be a string"))?;
    if section != "mixer" {
        return Err(bad(C, format!("unknown color section {section:?} (valid: mixer)")));
    }
    let bands = p
        .get("value")
        .and_then(Value::as_object)
        .filter(|v| v.len() == MIXER_BANDS.len())
        .ok_or_else(|| bad(C, "`value` must contain exactly the eight mixer bands"))?;
    // The global control table defines both the channel IDs and the slider limits.
    let mut settings = DevelopSettings::default();
    for band in MIXER_BANDS {
        let channels = bands
            .get(band)
            .and_then(Value::as_object)
            .filter(|v| v.len() == 3)
            .ok_or_else(|| bad(C, format!("`value.{band}` must contain hue, sat and lum")))?;
        for (channel, value) in channels {
            let control = format!("mixer.{band}.{channel}");
            let number = value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad(C, format!("`{control}` must be a finite number")))?;
            if !controls::set(&mut settings, &control, number) {
                return Err(bad(C, format!("unknown mixer control `{control}`")));
            }
        }
    }
    masks_edit(s, C, "Mask Color Mixer", |masks, _| {
        let i = find(masks, id, C)?;
        masks[i].mixer = settings.mixer;
        Ok(())
    })
}

/// Create a new mask (`mask.add`); `apply_effect` applies the tool's remembered effect.
pub(super) fn add_mask(s: &mut Session, p: &Value, apply_effect: bool) -> Result<Value> {
    let kind = str_param(p, "kind").unwrap_or("radial").to_string();
    if is_subject(&kind) && sam_available(s) {
        return add_sam_subject(s, &kind, p, None, apply_effect, "mask.add");
    }
    let mut shape = new_shape(s, &kind, p, "mask.add")?;
    let legacy = legacy_key(&shape);
    let later = resolve_ai(s, &mut shape, "mask.add")?;
    let name = str_param(p, "name").map(str::to_string);
    if let Later::Text(text) = &later {
        let id = s.active().ok_or_else(|| bad("mask.add", "no active photo"))?;
        segment(s, |s| s.segment_text_later(id, None, "add", name, text, false))?;
        return Ok(json!({"pending": true}));
    }
    let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
    // the effect last applied to a mask of this kind
    let tool = match &shape {
        MaskShape::Prompt { text, .. } if text == "sky" => "sky",
        _ => &kind,
    };
    let mut mask = Mask {
        id: next,
        name: name.unwrap_or_else(|| format!("Mask {next}")),
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    };
    if apply_effect {
        super::mask_effects::apply_remembered_effect(s, tool, &mut mask);
    }
    let out = masks_edit(s, "mask.add", "Add Mask", |masks, active| {
        masks.push(mask);
        *active = Some(next);
        Ok(())
    })?;
    queue_later(s, later, next, 0, out).map(|out| with_legacy(out, legacy))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.add",
            "Create New Mask",
            [],
            None,
            "{kind: brush|linear|radial|sky|subject|background|luminanceRange|colorRange|object|prompt|wholePhoto, ...shape params (start/end, center/rx/ry/angle/feather, lo/hi…; object: points/exclude [[x,y],…]; prompt: text; sky/object/prompt: seg? a stored segmentation, no model needed), name?, interaction?: number} — sky uses SAM 3 when installed or configured remotely, otherwise legacy sky detection and the result has legacySky: true; subject / background (the same selection, inverted) find the photo's subject with SAM 3 as lensBlur.findSubject does (→ {pending, subject: camera|photo}), otherwise the legacy estimate and legacySubject: true; object/prompt need the model; in the app a text selection returns {pending} and the mask appears when found. → {activeMask, appliedMasks: [id], maxMasks}, as every mask edit that replies with activeMask: a photo's renders apply the adjustments of only its first maxMasks visible masks with components (fewer the larger the photo); appliedMasks lists those, also one whose selection is not made yet; while maxMasks is null (the photo's size is unknown) it lists every visible mask with components and says nothing about the limit; the limit is the export's, so the preview of a built-in demo photo, drawn afresh at its size, can apply a mask that is not listed",
            has_active,
            |s, p| add_mask(s, p, true)
        ),
        cmd!(
            "mask.addComponent",
            "Add/Subtract/Intersect Mask",
            [],
            None,
            "{id?: maskId, op: add|subtract|intersect, kind, ...shape params, interaction?: number}",
            has_active,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("brush").to_string();
                let op: MaskOp =
                    serde_json::from_value(p.get("op").cloned().unwrap_or(json!("add"))).map_err(|e| bad("mask.addComponent", e.to_string()))?;
                let active = s.active_mask;
                let mid = mask_id(p, active, "mask.addComponent")?;
                let id = s.active().ok_or_else(|| bad("mask.addComponent", "no active photo"))?;
                if !s.develop_of(id).is_some_and(|d| d.masks.iter().any(|m| m.id == mid)) {
                    return Err(bad("mask.addComponent", format!("no mask {mid}")));
                }
                if is_subject(&kind) && sam_available(s) {
                    return add_sam_subject(s, &kind, p, Some((mid, op)), false, "mask.addComponent");
                }
                let mut shape = new_shape(s, &kind, p, "mask.addComponent")?;
                let legacy = legacy_key(&shape);
                let later = resolve_ai(s, &mut shape, "mask.addComponent")?;
                if let Later::Text(text) = &later {
                    let op = p.get("op").and_then(Value::as_str).unwrap_or("add");
                    segment(s, |s| s.segment_text_later(id, Some(mid), op, None, text, bool_or(p, "invert", false)))?;
                    return Ok(json!({"pending": true}));
                }
                let mut comp = 0;
                let out = masks_edit(s, "mask.addComponent", "Edit Mask", |masks, _| {
                    let i = find(masks, mid, "mask.addComponent")?;
                    masks[i].components.push(MaskComponent { name: None, op, invert: bool_or(p, "invert", false), shape });
                    comp = masks[i].components.len() - 1;
                    Ok(())
                })?;
                queue_later(s, later, mid, comp, out).map(|out| with_legacy(out, legacy))
            }
        ),
        cmd!(
            "mask.brushStroke",
            "Brush Stroke",
            [],
            None,
            "{id?: maskId, points: [[x,y],…] normalized, size?: fraction of long edge (0.03), feather?, flow?, density?, erase?: bool, autoMask?: bool, pressure?: [p,…] pen pressure 0..1 per point (scales each dab's size and flow; omitted: full), connect?: bool — start from the last point of the mask's last stroke (⇧-click), size / feather / flow tapering from that stroke's to these, continue?: bool — the stroke being painted, sent again as it grows: it replaces the mask's last stroke, so its effect shows while painting, interaction?: number} → {activeMask, connected, appliedMasks, maxMasks} (as mask.add)",
            has_active,
            |s, p| {
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("mask.brushStroke", "missing points"))?
                    .iter()
                    .filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?)))
                    .collect();
                let pts_len = pts.len();
                let d = BrushStroke::default();
                let stroke = BrushStroke {
                    points: pts,
                    size: f64_or(p, "size", d.size),
                    feather: f64_or(p, "feather", d.feather),
                    flow: f64_or(p, "flow", d.flow),
                    density: f64_or(p, "density", d.density),
                    erase: bool_or(p, "erase", false),
                    auto_mask: bool_or(p, "autoMask", false),
                    pressure: pressure_list(p.get("pressure"), pts_len)?,
                };
                let connect = bool_or(p, "connect", false);
                let again = bool_or(p, "continue", false);
                let mut connected = false;
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let want = optional_mask_id(p, "mask.brushStroke")?.or(s.active_mask);
                let mut mask = Mask { id: next, name: format!("Mask {next}"), ..Default::default() };
                super::mask_effects::apply_remembered_effect(s, "brush", &mut mask);
                let mut out = masks_edit(s, "mask.brushStroke", "Brush", |masks, active| {
                    let i = match want.and_then(|m| masks.iter().position(|x| x.id == m)) {
                        Some(i) => i,
                        None => {
                            masks.push(mask);
                            *active = Some(next);
                            masks.len() - 1
                        }
                    };
                    let m = &mut masks[i];
                    if let Some(MaskComponent { shape: MaskShape::Brush { strokes }, .. }) =
                        m.components.iter_mut().rev().find(|c| matches!(c.shape, MaskShape::Brush { .. }))
                    {
                        // the previous stroke's end and its brush values (not its points)
                        let anchor = strokes.last().filter(|_| connect).and_then(|l| {
                            Some((
                                *l.points.last()?,
                                BrushStroke {
                                    points: Vec::new(),
                                    size: l.size,
                                    feather: l.feather,
                                    flow: l.flow,
                                    // the pressure the last dab was painted with, when the stroke recorded any
                                    pressure: if l.pressure.is_empty() { Vec::new() } else { vec![l.pressure_at(l.points.len().saturating_sub(1))] },
                                    ..BrushStroke::default()
                                },
                            ))
                        });
                        match anchor {
                            Some((from, last)) => {
                                strokes.extend(connected_strokes(from, &last, stroke));
                                connected = true;
                            }
                            // the stroke being painted, sent again as it grew: it replaces itself
                            None => match strokes.last_mut() {
                                Some(last) if again => *last = stroke,
                                _ => strokes.push(stroke),
                            },
                        }
                    } else {
                        m.components.push(MaskComponent {
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Brush { strokes: vec![stroke] },
                        });
                    }
                    Ok(())
                })?;
                if let Some(o) = out.as_object_mut() {
                    o.insert("connected".into(), json!(connected));
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.update",
            "Update Mask Shape",
            [],
            None,
            "{id?, component?: index (0), shape: MaskShape JSON, interaction?: number}",
            has_active,
            |s, p| {
                let mut shape: MaskShape =
                    serde_json::from_value(p.get("shape").cloned().unwrap_or_default()).map_err(|e| bad("mask.update", e.to_string()))?;
                cap_color_range_samples(&mut shape);
                let comp = optional_index(p, "component", "mask.update")?.unwrap_or(0);
                let mid = mask_id(p, s.active_mask, "mask.update")?;
                masks_edit_or_replace(s, "mask.update", "Edit Mask", |masks, _| {
                    let i = find(masks, mid, "mask.update")?;
                    let c = masks[i].components.get_mut(comp).ok_or_else(|| bad("mask.update", "no such component"))?;
                    // a shape of another kind is a new component in its place (a Color Range made again is another one)
                    let same_kind = std::mem::discriminant(&c.shape) == std::mem::discriminant(&shape);
                    c.shape = shape;
                    Ok(same_kind)
                })
            }
        ),
        cmd!(
            "mask.sampleColor",
            "Sample Mask Color",
            [],
            None,
            "{x, y: normalized image point, x2?, y2?: the opposite corner, to sample the colours of that rectangle (as the photo is shown), add?: bool (⇧: add to the samples, at most 64), id?, component?} — the colour range of the selected mask (its first colour-range component) samples the colour there; an area leaves out the colours it already covers at the component's Refine → {samples, added, leftOut: colours too small to keep (under 5 % of the area) were left out, full: the list is now full and colours of the area did not fit}",
            has_active,
            |s, p| {
                let c = "mask.sampleColor";
                let mid = mask_id(p, s.active_mask, c)?;
                let comp = optional_index(p, "component", c)?;
                let at = Point::new(super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                let given = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
                let corner = match (given("x2"), given("y2")) {
                    (false, false) => None,
                    (true, true) => Some(Point::new(super::f64_req(p, "x2", c)?, super::f64_req(p, "y2", c)?)),
                    _ => return Err(bad(c, "give both `x2` and `y2`, or neither")),
                };
                let add = p.get("add").and_then(Value::as_bool).unwrap_or(false);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = comp
                    .or_else(|| m.components.iter().position(|x| matches!(x.shape, MaskShape::ColorRange { .. })))
                    .ok_or_else(|| bad(c, "the mask has no colour range"))?;
                let Some(MaskShape::ColorRange { samples: current, refine }) = m.components.get(k).map(|x| &x.shape) else {
                    return Err(bad(c, "not a colour range component"));
                };
                let near: &[[f64; 3]] = if add { current } else { &[] };
                let room = MAX_COLOR_RANGE_SAMPLES.saturating_sub(near.len());
                if room == 0 {
                    return Err(bad(c, format!("the colour range is full ({MAX_COLOR_RANGE_SAMPLES} samples)")));
                }
                let src = s.source_now(id, crate::media::SourceLevel::Thumb).map_err(|e| bad(c, e))?;
                let info = s.source_info(id);
                let req = lightcraft_pipeline::RenderRequest::fit(384, 384);
                let picker = ColorRangePicker::new(&src, &info, &d, &req, Some(mid));
                // (what an area left out: `specks` too small to keep, `capped` for want of room)
                let (new, specks, capped) = match corner {
                    None => {
                        let one = picker.point(at).ok_or_else(|| bad(c, "the point is outside the photo"))?;
                        (vec![one], false, false)
                    }
                    Some(to) => {
                        let area = picker
                            .area([at, to], Covered { colors: near, refine: *refine }, MAX_AREA_SAMPLES.min(room))
                            .ok_or_else(|| bad(c, "the area is outside the photo"))?;
                        (area.colors, area.specks, area.capped)
                    }
                };
                // (an area with nothing new in it is no edit and no undo step)
                if new.is_empty() {
                    return Ok(json!({"samples": current, "added": 0, "leftOut": specks, "full": false}));
                }
                let added = new.len();
                // the list is now full and colours of the area did not fit
                let full = capped && added == room;
                let mut out = Vec::new();
                masks_edit(s, c, "Color Range", |masks, _| {
                    let i = find(masks, mid, c)?;
                    let Some(MaskShape::ColorRange { samples, .. }) = masks[i].components.get_mut(k).map(|x| &mut x.shape) else {
                        return Err(bad(c, "not a colour range component"));
                    };
                    if !add {
                        samples.clear();
                    }
                    samples.extend(new);
                    out = samples.clone();
                    Ok(())
                })?;
                Ok(json!({"samples": out, "added": added, "leftOut": specks, "full": full}))
            }
        ),
        cmd!(
            "mask.objectPoint",
            "Add Object Click",
            [],
            None,
            "{x, y: normalized image point, exclude?: bool (⌥-click: leave this part out), id?: maskId} — a click on the selected mask's Object selection (its last Object component); SAM 3 re-segments the object → {include, exclude}",
            has_active,
            |s, p| {
                let c = "mask.objectPoint";
                let at = Point::new(super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                if !(0.0..=1.0).contains(&at.x) || !(0.0..=1.0).contains(&at.y) {
                    return Err(bad(c, "the point is outside the photo"));
                }
                let exclude = bool_or(p, "exclude", false);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                // an old mask (on the corrected frame, as the click then is) goes onto the photo
                // first, and the click with it: the model works on the photo before lens
                // corrections, Upright and Transform, and reads every click there
                let mut at = at;
                if let Some(cur) = s.develop_of(id).filter(|d| d.masks.iter().any(|m| m.id == mid && !m.on_photo)) {
                    if let Some(f) = s.mask_frame(id, &cur) {
                        // a click on the corrected frame's blank space is off the photo, not on
                        // its edge (a hair past it, from rounding, is on the edge)
                        const EDGE: f64 = 1e-6;
                        let n = f.for_mask(true).norm_to_mask(at);
                        let on = |v: f64| v.is_finite() && (-EDGE..=1.0 + EDGE).contains(&v);
                        if !(on(n.x) && on(n.y)) {
                            return Err(bad(c, "the point is outside the photo"));
                        }
                        at = Point::new(n.x.clamp(0.0, 1.0), n.y.clamp(0.0, 1.0));
                    }
                    let mut on = (*cur).clone();
                    s.attach_masks(id, &cur, &mut on);
                    s.apply_silent(lightcraft_catalog::Op::SetDevelop {
                        id,
                        settings: std::sync::Arc::new(on),
                        label: "Masks".into(),
                        edited: None,
                    })?;
                }
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = m
                    .components
                    .iter()
                    .rposition(|x| matches!(x.shape, MaskShape::Object { .. }))
                    .ok_or_else(|| bad(c, "the mask has no Object selection (add one first)"))?;
                let Some(MaskShape::Object { hint, exclude: ex, edge, .. }) = m.components.get(k).map(|x| &x.shape) else {
                    return Err(bad(c, "not an Object component"));
                };
                let (mut hint, mut ex, edge) = (hint.clone(), ex.clone(), *edge);
                // clicks still on their way to the model count too
                if let Some(pending) = s.segmenter.pending_clicks_at(id, mid, k) {
                    (hint, ex) = (pending.hint.clone(), pending.exclude.clone());
                }
                // (checked here, where the error keeps its kind, so the app offers the model)
                s.segmenter.require_objects()?;
                if hint.len() + ex.len() >= MAX_CLICKS {
                    return Err(ai_err(format!("an Object selection takes at most {MAX_CLICKS} clicks; start a new one")));
                }
                if exclude {
                    ex.push(at)
                } else {
                    hint.push(at)
                }
                if s.segmenter.background && !hint.is_empty() {
                    let out = json!({"include": hint.len(), "exclude": ex.len(), "pending": true});
                    segment(s, |s| s.segment_clicks_later(id, mid, k, hint, ex))?;
                    return Ok(out);
                }
                let seg = if hint.is_empty() { None } else { Some(segment(s, |s| s.segment_clicks(id, &clicks_of(&hint, &ex)))?) };
                let out = json!({"include": hint.len(), "exclude": ex.len()});
                masks_edit(s, c, "Object Mask", |masks, _| {
                    let i = find(masks, mid, c)?;
                    if let Some(comp) = masks[i].components.get_mut(k) {
                        comp.shape = MaskShape::Object { hint, exclude: ex, seg, detail: vec![], edge };
                    }
                    Ok(())
                })?;
                Ok(out)
            }
        ),
        cmd!(
            "mask.refineDetail",
            "Refine AI Mask Detail",
            [],
            None,
            "{id?: maskId, component?} — a zoomed-in SAM 3 pass over an Object/Describe selection (default: the mask's last one): the photo around it is analyzed again at a higher resolution, in the background; the mask updates when it's done. Returns {started: false} while new Object clicks for this component await application → {started}",
            has_active,
            |s, p| {
                let c = "mask.refineDetail";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = match optional_index(p, "component", c)? {
                    Some(k) => k,
                    None => m
                        .components
                        .iter()
                        .rposition(|x| matches!(x.shape, MaskShape::Object { .. } | MaskShape::Prompt { .. }))
                        .ok_or_else(|| bad(c, "the mask has no Object or Describe selection"))?,
                };
                if s.segmenter.pending_clicks_at(id, mid, k).is_some() {
                    return Ok(json!({"started": false}));
                }
                // (checked here: in the background a refusal would only reach the log)
                if m.components.get(k).is_some_and(|x| matches!(x.shape, MaskShape::Object { .. })) {
                    s.segmenter.require_objects()?;
                }
                let started = segment(s, |s| s.segment_detail(id, mid, k))?;
                Ok(json!({"started": started}))
            }
        ),
        cmd!(
            query "segment.prepare",
            "Prepare AI Masks",
            [],
            None,
            "{} — load SAM 3 and analyze the active photo in the background, so Object clicks are instant → {busy}",
            has_active,
            |s, _| {
                let c = "segment.prepare";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                segment(s, |s| s.segment_prepare(id))?;
                Ok(json!({"busy": s.segmenter.busy()}))
            }
        ),
        cmd!(
            query "segment.model.status",
            "AI Mask Model Status",
            [],
            None,
            "{} — whether this build has AI masks, whether the SAM 3 model is installed (and where), loaded, busy (including selections waiting for a develop interaction to end), where it runs and how long the last photo took, and the download's progress → {available, installed, dir, loaded, busy, detailBusy (a zoomed-in detail pass is queued or running), analyzing, unreadable (the files are there but empty, cut off or damaged: download again or remove), objects (the installed model also selects the object at a point; the text detector alone selects from descriptions only; null when not known: a remote worker, or weights that can't be read), runOn (auto | cpu: segment.settings), backend: {device (what runs the backbone: a GPU's name, Metal GPU or CPU; null until loaded), runtime (wgpu|candle), heads (CPU|Metal GPU, and which of the parts after the backbone the GPU accelerator runs, e.g. `CPU; the necks on the GPU`), fallback (why the backbone is not on the GPU), encodeMs (last backbone run), analyzeMs (last photo's analysis before the first click)}, sizeBytes (of the download), diskBytes (what the model's files and partial downloads take now), license, licenseUrl, mirrors, download: {running, done, total, file, error, finished}}",
            super::always,
            |s, _| {
                let g = &s.segmenter;
                Ok(json!({
                    "available": crate::segment::Segmenter::AVAILABLE,
                    "installed": g.installed(),
                    "dir": g.dir.as_ref().map(|d| d.display().to_string()),
                    "remote": g.remote_endpoint(),
                    "loaded": g.loaded(),
                    "busy": g.busy(),
                    "detailBusy": g.detail_busy(),
                    "analyzing": g.analyzing(),
                    "runOn": g.run_on().name(),
                    "backend": g.backend(),
                    "objects": g.objects(),
                    "unreadable": g.unreadable(),
                    "sizeBytes": g.download_bytes(),
                    "diskBytes": g.disk_bytes(),
                    "license": crate::segment::LICENSE_NAME,
                    "licenseUrl": crate::segment::LICENSE_URL,
                    "mirrors": g.mirrors().len(),
                    "download": g.download_status(),
                }))
            }
        ),
        cmd!(
            query "segment.settings",
            "AI Mask Settings",
            [],
            None,
            "{runOn?: auto | cpu} → {runOn} — where SAM 3 runs (Settings → AI Masks): `auto` (the default) the GPU when there is one (Metal on an Apple silicon Mac with macOS 15 or later; elsewhere the parts LightCraft's wgpu kernels run, while GPU rendering is allowed, and the rest on the CPU: `segment.model.status` → `backend` says which), `cpu` all of it on the CPU on every platform (for a GPU that can't run it). Local inference only: a remote worker (`LIGHTCRAFT_SAM3_REMOTE`) runs on its Mac's Metal device either way. Kept with the app's settings; a loaded model moves at its next request",
            super::always,
            |s, p| {
                let c = "segment.settings";
                if let Some(v) = p.get("runOn") {
                    let run_on = v.as_str().and_then(crate::segment::RunOn::parse).ok_or_else(|| bad(c, "`runOn` must be auto or cpu"))?;
                    s.segmenter.set_run_on(run_on).map_err(ai_err)?;
                }
                Ok(json!({"runOn": s.segmenter.run_on().name()}))
            }
        ),
        cmd!(
            query "segment.model.download",
            "Download AI Mask Model",
            [],
            None,
            "{acknowledged: true, sizeBytes?: the size the user agreed to (segment.model.status → sizeBytes): refused when another model would come} — download the SAM 3 model (Meta's SAM License, not LightCraft's) in the background: SAM 3 (about 3.4 GB) from the user's mirrors, or without any SAM 3.1 (about 1.7 GB) from its public repository; only after the user agreed to it. Watch segment.model.status; segment.model.cancel stops it (it resumes later) → {started, installed, downloading}",
            super::always,
            |s, p| {
                let c = "segment.model.download";
                if p.get("acknowledged").and_then(Value::as_bool) != Some(true) {
                    return Err(bad(
                        c,
                        format!(
                            "the SAM 3 model is a {} download under Meta's {} ({}): pass `acknowledged: true` once the user has agreed to download it",
                            crate::segment::size_text(s.segmenter.download_bytes()),
                            crate::segment::LICENSE_NAME,
                            crate::segment::LICENSE_URL
                        ),
                    ));
                }
                let agreed = match p.get("sizeBytes") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_u64().ok_or_else(|| bad(c, "`sizeBytes` must be a whole number of bytes"))?),
                };
                let started = s.segmenter.start_download(&s.activity, agreed).map_err(ai_err)?;
                Ok(json!({"started": started, "installed": s.segmenter.installed(), "downloading": s.segmenter.download_status().running}))
            }
        ),
        cmd!(
            query "segment.model.cancel",
            "Cancel AI Mask Model Download",
            [],
            None,
            "{} — stop the SAM 3 download (what has arrived is kept, and a new download resumes from it) → {cancelled}",
            super::always,
            |s, _| Ok(json!({"cancelled": s.segmenter.cancel_download()}))
        ),
        cmd!(
            query "segment.model.remove",
            "Remove AI Mask Model",
            [],
            None,
            "{id: \"sam3\"} — delete the SAM 3 model's files and partial downloads from the model folder, nothing else; refused while it downloads or computes a mask; masks already made stay, and the next Object or Describe selection offers the download again → {removed: [paths], bytes}",
            super::always,
            |s, p| {
                let c = "segment.model.remove";
                if p.get("id").and_then(Value::as_str) != Some("sam3") {
                    return Err(bad(c, "needs `id`: \"sam3\" (the only mask model); nothing was removed"));
                }
                let (removed, bytes) = s.segmenter.remove_files().map_err(|e| bad(c, e))?;
                Ok(json!({"removed": removed, "bytes": bytes}))
            }
        ),
        cmd!(
            "mask.refine",
            "Refine Mask Edges",
            [],
            None,
            "{id?, value: 0..100, interaction?: number} — the mask's edges snap to the photo's (guided filter; rendered on the CPU)",
            has_active,
            |s, p| {
                let v = f64_or(p, "value", 0.0).clamp(0.0, 100.0);
                let mid = mask_id(p, s.active_mask, "mask.refine")?;
                masks_edit(s, "mask.refine", "Refine Edges", |masks, _| {
                    let i = find(masks, mid, "mask.refine")?;
                    masks[i].refine = v;
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.sectionEnabled",
            "Show/Hide Mask Section",
            [],
            None,
            "{id?, section: tone|curve|color|mixer|pointColor|grading|effects|detail, enabled?: bool (default: toggle)} — the section's eye: off, its adjustments in this mask are kept but not applied",
            has_active,
            |s, p| {
                let section = str_param(p, "section").ok_or_else(|| bad("mask.sectionEnabled", "missing section"))?.to_string();
                if !Mask::SECTIONS.contains(&section.as_str()) {
                    return Err(bad("mask.sectionEnabled", format!("unknown section {section:?} (valid: {})", Mask::SECTIONS.join(", "))));
                }
                // absent or null toggles; any other value must be a boolean
                let wanted = match p.get("enabled") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_bool().ok_or_else(|| bad("mask.sectionEnabled", "`enabled` must be true or false"))?),
                };
                let mid = mask_id(p, s.active_mask, "mask.sectionEnabled")?;
                masks_edit(s, "mask.sectionEnabled", "Toggle Mask Section", |masks, _| {
                    let i = find(masks, mid, "mask.sectionEnabled")?;
                    let on = wanted.unwrap_or_else(|| !masks[i].section_enabled(&section));
                    masks[i].set_section_enabled(&section, on);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.setColorSection",
            "Set Mask Color Section",
            [],
            None,
            "{id: id (mask), section: string (mixer), value: {red, orange, yellow, green, aqua, blue, purple, magenta}, interaction?: number} — replaces the mask's complete Color Mixer block. Each band is an object with numeric hue, sat and lum values, clamped to −100..100.",
            has_active,
            set_color_section
        ),
        cmd!(
            "mask.grading.set",
            "Set Mask Color Grading",
            [],
            None,
            "{id?, values: {control: number, ...}} — sets this mask's grading.* controls using the same IDs and ranges as develop.set",
            has_active,
            |s, p| {
                use lightcraft_develop::{DevelopSettings, Section, controls};

                const C: &str = "mask.grading.set";
                let values = p.get("values").and_then(Value::as_object).ok_or_else(|| bad(C, "values must be an object"))?;
                let mid = mask_id(p, s.active_mask, C)?;
                masks_edit(s, C, "Mask Color Grading", |masks, _| {
                    let i = find(masks, mid, C)?;
                    let mut local = DevelopSettings { grading: masks[i].grading, ..Default::default() };
                    for (key, value) in values {
                        if !controls::find(key).is_some_and(|spec| spec.section == Section::Grading) {
                            return Err(bad(C, format!("unknown grading control {key:?}")));
                        }
                        let value = value.as_f64().ok_or_else(|| bad(C, format!("{key} must be a number")))?;
                        controls::set(&mut local, key, value);
                    }
                    masks[i].grading = local.grading;
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.pointColor.pick",
            "Add Mask Point Color Sample",
            [],
            None,
            "{id?, x, y} normalized image coords — samples the colour there (as a new sample of the mask sees it: after the mask's earlier samples; max 8 per mask) and adds it to the mask's own Point Color; returns {index, lum, chroma, hue}",
            has_active,
            |s, p| {
                const C: &str = "mask.pointColor.pick";
                let (x, y) = (f64_req(p, "x", C)?, f64_req(p, "y", C)?);
                let mid = mask_id(p, s.active_mask, C)?;
                let photo = s.active().ok_or_else(|| bad(C, "no active photo"))?;
                let held = s.develop_of(photo).unwrap_or_default().masks.iter().find(|m| m.id == mid).map(|m| m.point_colors.len());
                match held {
                    None => return Err(bad(C, format!("no mask {mid}"))),
                    Some(n) if n >= MAX_POINT_COLORS => return Err(bad(C, format!("at most {MAX_POINT_COLORS} point colours per mask"))),
                    Some(_) => {}
                }
                let [l, ch, h] = super::color::mask_point_sample(s, C, x, y, mid)?;
                let sample = PointColor { lum: l as f64, chroma: ch as f64, hue: (h as f64).to_degrees().rem_euclid(360.0), ..Default::default() };
                let mut index = 0;
                masks_edit(s, C, "Mask Point Color", |masks, _| {
                    let i = find(masks, mid, C)?;
                    masks[i].point_colors.push(sample);
                    index = masks[i].point_colors.len() - 1;
                    Ok(())
                })?;
                Ok(json!({"index": index, "lum": sample.lum, "chroma": sample.chroma, "hue": sample.hue}))
            }
        ),
        cmd!(
            "mask.pointColor.set",
            "Set Mask Point Color Sample",
            [],
            None,
            "{id?, index, hueShift?, satShift?, lumShift?, variance? (each -100..100), range?, hueRange?, satRange?, lumRange? (each 0..100)} — changes the given fields of one of the mask's Point Color samples (the same fields as pointColor.<i>.<field> on the photo)",
            has_active,
            |s, p| {
                const C: &str = "mask.pointColor.set";
                const FIELDS: [&str; 8] = ["hueShift", "satShift", "lumShift", "variance", "range", "hueRange", "satRange", "lumRange"];
                let index = index_req(p, "index", C)?;
                let mut changes = Vec::new();
                for k in FIELDS {
                    let Some(v) = p.get(k).filter(|v| !v.is_null()) else { continue };
                    let v = v.as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad(C, format!("`{k}` must be a number")))?;
                    // the clamp is the photo's own control range for that field
                    let id = format!("pointColor.{k}");
                    let spec =
                        lightcraft_develop::controls::INDEXED.iter().find(|c| c.id == id).ok_or_else(|| bad(C, format!("no control for `{k}`")))?;
                    changes.push((k, v.clamp(spec.min, spec.max)));
                }
                if changes.is_empty() {
                    return Err(bad(C, format!("give at least one of {}", FIELDS.join(", "))));
                }
                let mid = mask_id(p, s.active_mask, C)?;
                masks_edit(s, C, "Mask Point Color", |masks, _| {
                    let i = find(masks, mid, C)?;
                    let sample = masks[i].point_colors.get_mut(index).ok_or_else(|| bad(C, "no such sample"))?;
                    for (k, v) in changes {
                        match k {
                            "hueShift" => sample.hue_shift = v,
                            "satShift" => sample.sat_shift = v,
                            "lumShift" => sample.lum_shift = v,
                            "variance" => sample.variance = v,
                            "range" => sample.range = v,
                            "hueRange" => sample.hue_range = v,
                            "satRange" => sample.sat_range = v,
                            _ => sample.lum_range = v,
                        }
                    }
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.pointColor.delete",
            "Delete Mask Point Color Sample",
            [],
            None,
            "{id?, index} — removes one of the mask's Point Color samples",
            has_active,
            |s, p| {
                const C: &str = "mask.pointColor.delete";
                let index = index_req(p, "index", C)?;
                let mid = mask_id(p, s.active_mask, C)?;
                masks_edit(s, C, "Delete Mask Point Color", |masks, _| {
                    let i = find(masks, mid, C)?;
                    if index >= masks[i].point_colors.len() {
                        return Err(bad(C, "no such sample"));
                    }
                    masks[i].point_colors.remove(index);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.pointColor.clear",
            "Clear Mask Point Color",
            [],
            None,
            "{id?} — removes all of the mask's Point Color samples",
            has_active,
            |s, p| {
                const C: &str = "mask.pointColor.clear";
                let mid = mask_id(p, s.active_mask, C)?;
                masks_edit(s, C, "Clear Mask Point Color", |masks, _| {
                    let i = find(masks, mid, C)?;
                    masks[i].point_colors.clear();
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.adjust",
            "Set Mask Adjustments",
            [],
            None,
            "{id?, values: {exposure, contrast, highlights, shadows, whites, blacks, temp, tint, texture, clarity, dehaze, hue, saturation, sharpness, noise, moire, defringe, lens_blur, lens_blur_off, lens_blur_outside, lens_blur_boost, lens_blur_transition, color_hue, color_sat, grain, amount}, resetMixer?: bool, interaction?: number}",
            has_active,
            |s, p| {
                let vals = p.get("values").cloned().ok_or_else(|| bad("mask.adjust", "missing values"))?;
                let mid = mask_id(p, s.active_mask, "mask.adjust")?;
                masks_edit(s, "mask.adjust", "Mask Adjustment", |masks, _| {
                    let i = find(masks, mid, "mask.adjust")?;
                    let mut v = serde_json::to_value(masks[i].adjust).unwrap_or_default();
                    lightcraft_develop::presets::deep_merge(&mut v, &vals);
                    let a: LocalAdjustments = serde_json::from_value(v).map_err(|e| bad("mask.adjust", e.to_string()))?;
                    masks[i].adjust = clamp_local(a);
                    if bool_or(p, "resetMixer", false) {
                        masks[i].mixer = Default::default();
                    }
                    Ok(())
                })
            }
        ),
        cmd!("mask.select", "Select Mask", [], None, "{id|null}", has_active, |s, p| {
            s.active_mask = optional_mask_id(p, "mask.select")?;
            ok()
        }),
        cmd!("mask.delete", "Delete Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.delete")?;
            masks_edit(s, "mask.delete", "Delete Mask", |masks, active| {
                let i = find(masks, mid, "mask.delete")?;
                masks.remove(i);
                // deleting another mask (by id) keeps the selection
                if *active == Some(mid) {
                    *active = masks.last().map(|m| m.id);
                }
                Ok(())
            })
        }),
        cmd!("mask.deleteAll", "Delete All Masks", [], None, "{}", has_active, |s, _| {
            masks_edit(s, "mask.deleteAll", "Delete All Masks", |masks, active| {
                masks.clear();
                *active = None;
                Ok(())
            })
        }),
        cmd!("mask.rename", "Rename Mask", [], None, "{id?, name}", has_active, |s, p| {
            let name = str_param(p, "name").ok_or_else(|| bad("mask.rename", "missing name"))?.to_string();
            let mid = mask_id(p, s.active_mask, "mask.rename")?;
            masks_edit(s, "mask.rename", "Rename Mask", |masks, _| {
                let i = find(masks, mid, "mask.rename")?;
                masks[i].name = name;
                Ok(())
            })
        }),
        cmd!("mask.invert", "Invert Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.invert")?;
            masks_edit(s, "mask.invert", "Invert Mask", |masks, _| {
                let i = find(masks, mid, "mask.invert")?;
                masks[i].invert = !masks[i].invert;
                Ok(())
            })
        }),
        cmd!("mask.visible", "Show/Hide Mask", [], None, "{id?, visible?: bool}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.visible")?;
            masks_edit(s, "mask.visible", "Toggle Mask", |masks, _| {
                let i = find(masks, mid, "mask.visible")?;
                masks[i].visible = bool_or(p, "visible", !masks[i].visible);
                Ok(())
            })
        }),
        cmd!(
            "mask.duplicate",
            "Duplicate Mask",
            [],
            None,
            "{id?, invert?: bool (Duplicate and Invert)} — the copy goes right after the original and is selected",
            has_active,
            |s, p| {
                let mid = mask_id(p, s.active_mask, "mask.duplicate")?;
                let invert = bool_or(p, "invert", false);
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let label = if invert { "Duplicate and Invert Mask" } else { "Duplicate Mask" };
                masks_edit(s, "mask.duplicate", label, |masks, active| {
                    let i = find(masks, mid, "mask.duplicate")?;
                    let mut m = masks[i].clone();
                    m.id = next;
                    m.name = format!("{} copy", m.name);
                    if invert {
                        m.invert = !m.invert;
                    }
                    masks.insert(i + 1, m);
                    *active = Some(next);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.component",
            "Edit Mask Component",
            [],
            None,
            "{id?, component: index, action: invert|duplicate|delete|rename|op, name? (rename; empty clears), op?: add|subtract|intersect} — one component of a mask (deleting the last one deletes the mask)",
            has_active,
            |s, p| {
                let c = "mask.component";
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let action = str_param(p, "action").ok_or_else(|| bad(c, "missing action"))?.to_string();
                let op: Option<MaskOp> = match p.get("op") {
                    Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| bad(c, e.to_string()))?),
                    None => None,
                };
                let label = match action.as_str() {
                    "invert" => "Invert Component",
                    "duplicate" => "Duplicate Component",
                    "delete" => "Delete Component",
                    "rename" => "Rename Component",
                    "op" => "Change Component Mode",
                    a => return Err(bad(c, format!("unknown action {a:?} (invert|duplicate|delete|rename|op)"))),
                };
                // (an interaction follows the component that comes or goes by its place: see `Session::component_edit`)
                s.component_edit = match action.as_str() {
                    // (`k` is not checked yet: the edit below refuses one that names no component)
                    "duplicate" => Some((mid, k.saturating_add(1))),
                    "delete" => Some((mid, k)),
                    _ => None,
                };
                let out = masks_edit(s, c, label, |masks, active| {
                    let i = find(masks, mid, c)?;
                    let comps = &mut masks[i].components;
                    let comp = comps.get_mut(k).ok_or_else(|| bad(c, "no such component"))?;
                    match action.as_str() {
                        "invert" => comp.invert = !comp.invert,
                        "rename" => comp.name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string),
                        "op" => comp.op = op.ok_or_else(|| bad(c, "missing op"))?,
                        "duplicate" => {
                            let copy = comp.clone();
                            comps.insert(k + 1, copy);
                        }
                        _ => {
                            comps.remove(k);
                            if comps.is_empty() {
                                masks.remove(i);
                                // deleting another mask (by id) keeps the selection, unless that mask is gone too:
                                // undoing "add mask" leaves the mask it took away selected
                                if active.is_some_and(|a| !masks.iter().any(|m| m.id == a)) {
                                    *active = masks.last().map(|m| m.id);
                                }
                            }
                        }
                    }
                    Ok(())
                });
                s.component_edit = None;
                out
            }
        ),
        cmd!("mask.move", "Move Mask", [], None, "{id?, to?: index (0 = top), delta?: ±n} — reorder the masks list", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.move")?;
            let id = s.active().ok_or_else(|| bad("mask.move", "no active photo"))?;
            let mut masks = s.develop_of(id).map(|d| d.masks.clone()).unwrap_or_default();
            let i = find(&mut masks, mid, "mask.move")?;
            let to = match (p.get("to").and_then(Value::as_i64), p.get("delta").and_then(Value::as_i64)) {
                (Some(t), _) => t,
                // (an agent's delta can be anything: saturate rather than overflow)
                (None, Some(d)) => (i as i64).saturating_add(d),
                (None, None) => return Err(bad("mask.move", "give `to` (index) or `delta`")),
            }
            .clamp(0, masks.len() as i64 - 1) as usize;
            if to == i {
                return Ok(with_mask_limit(s, id, json!({"activeMask": s.active_mask})));
            }
            masks_edit(s, "mask.move", "Reorder Masks", |masks, _| {
                let i = find(masks, mid, "mask.move")?;
                let m = masks.remove(i);
                masks.insert(to, m);
                Ok(())
            })
        }),
        // ---- Remove tool (spots)
        cmd!(
            "spot.findDust",
            "Find Dust Spots",
            [],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true)} — find sensor-dust spots (small soft dark spots on smooth areas) and add a heal spot on each (one undo step) → {spots: [{x, y, size}], added}",
            has_active,
            |s, p| {
                let c = "spot.findDust";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                // the uncropped photo, so positions are the spots' own coordinates
                let job = s.render_job(id, 1600, 1600, false, false).ok_or_else(|| bad(c, "no photo"))?;
                let img = job.run().rendered.map_err(|e| bad(c, e))?.image;
                let found = lightcraft_pipeline::dust::detect(&img, f64_or(p, "sensitivity", 50.0) as f32);
                let out: Vec<Value> = found.iter().map(|d| json!({"x": d.x, "y": d.y, "size": d.radius})).collect();
                if !p.get("add").and_then(Value::as_bool).unwrap_or(true) || found.is_empty() {
                    return Ok(json!({"spots": out, "added": 0}));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let base = Spot::default();
                for d in &found {
                    let mut spot = Spot {
                        mode: SpotMode::Heal,
                        points: vec![Point::new(d.x, d.y)],
                        size: d.radius.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                        feather: base.feather,
                        opacity: 100.0,
                        source_offset: None,
                    };
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                    dd.spots.push(spot);
                }
                s.set_develop(id, dd, "Find Dust Spots")?;
                Ok(json!({"spots": out, "added": found.len()}))
            }
        ),
        cmd!(
            "spot.findBlemishes",
            "Find Blemishes",
            [],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true), maxPerFace?: 1..20 (6)} — find small blemishes (darker or redder round spots on skin) on the faces of the active photo and add a heal spot on each (one undo step); needs the YuNet face detector (`faces.models.download {id: \"yunet-2023mar\"}`). Faces narrower than 160 px at 1600 px, and faces with more than 12 candidates (stubble, freckles, pores), get none → {faces, spots: [{x, y, size, face}], added}",
            has_active,
            |s, p| {
                let c = "spot.findBlemishes";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let detector = super::face_detect::detector(s).map_err(|e| e.into_error(c))?;
                // the uncropped photo, so positions are the spots' own coordinates
                let job = s.render_job(id, 1600, 1600, false, false).ok_or_else(|| bad(c, "no photo"))?;
                let img = job.run().rendered.map_err(|e| bad(c, e))?.image;
                let rgb: Vec<u8> = img.data.iter().flat_map(|px| [px[0], px[1], px[2]]).collect();
                let faces =
                    detector.detect(&rgb, img.width, img.height, &lightcraft_faces::yunet::Options::default()).map_err(|e| bad(c, e.to_string()))?;
                let boxes: Vec<lightcraft_pipeline::blemish::FaceBox> = faces
                    .iter()
                    .map(|f| lightcraft_pipeline::blemish::FaceBox {
                        x0: f64::from(f.x0),
                        y0: f64::from(f.y0),
                        x1: f64::from(f.x1),
                        y1: f64::from(f.y1),
                        landmarks: f.landmarks.map(|(x, y)| (f64::from(x), f64::from(y))),
                    })
                    .collect();
                let max_per_face = (f64_or(p, "maxPerFace", 6.0) as usize).clamp(1, 20);
                let mut found = lightcraft_pipeline::blemish::detect(&img, &boxes, f64_or(p, "sensitivity", 50.0) as f32);
                let mut per_face = std::collections::BTreeMap::new();
                found.retain(|b| {
                    let n = per_face.entry(b.face).or_insert(0usize);
                    *n += 1;
                    *n <= max_per_face
                });
                let out: Vec<Value> = found.iter().map(|b| json!({"x": b.x, "y": b.y, "size": b.radius, "face": b.face})).collect();
                if !p.get("add").and_then(Value::as_bool).unwrap_or(true) || found.is_empty() {
                    return Ok(json!({"faces": boxes.len(), "spots": out, "added": 0}));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let base = Spot::default();
                for b in &found {
                    let mut spot = Spot {
                        mode: SpotMode::Heal,
                        points: vec![Point::new(b.x, b.y)],
                        size: b.radius.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                        feather: base.feather,
                        opacity: 100.0,
                        source_offset: None,
                    };
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                    dd.spots.push(spot);
                }
                s.set_develop(id, dd, "Find Blemishes")?;
                Ok(json!({"faces": boxes.len(), "spots": out, "added": found.len()}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "spot.add",
                "Add Remove Spot",
                [],
                None,
                "{id?: photo (default: the active photo), mode?: remove|heal|clone|fill (content-aware), points: [[x,y],…], size?: radius (a fraction of the long edge), feather?, opacity?, source?: [dx,dy] (default: the best match nearby)} — selects the new spot when it is on the active photo; returns {index, sourceResolved?}. For remove, heal and clone, sourceResolved is false when the spot was saved without a fixed source offset. Fill omits the field.",
                has_active,
                |s, p| {
                    let mode: SpotMode =
                        serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("remove"))).map_err(|e| bad("spot.add", e.to_string()))?;
                    let pts: Vec<Point> = p
                        .get("points")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
                        .unwrap_or_default();
                    if pts.is_empty() {
                        return Err(bad("spot.add", "missing points"));
                    }
                    let d = Spot::default();
                    let size = f64_or(p, "size", d.size).clamp(SPOT_SIZE.0, SPOT_SIZE.1);
                    let id = spot_photo(s, p, "spot.add")?;
                    let mut spot = Spot {
                        mode,
                        points: thin_spot_points(&pts, size, super::develop::crop_dims(s, id)),
                        size,
                        feather: f64_or(p, "feather", d.feather).clamp(0.0, 100.0),
                        opacity: f64_or(p, "opacity", d.opacity).clamp(0.0, 100.0),
                        source_offset: point(p, "source"),
                    };
                    let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                    let uses_source = mode != SpotMode::Fill;
                    if uses_source && spot.source_offset.is_none() {
                        // resolve the automatic source now: it gets a pin and stays put at every size
                        spot.source_offset = pick_source(s, id, &dd, &spot, None);
                    }
                    let index = dd.spots.len();
                    let mut result = json!({"index": index});
                    if uses_source {
                        result["sourceResolved"] = json!(spot.source_offset.is_some());
                    }
                    dd.spots.push(spot);
                    s.set_develop(id, dd, "Remove")?;
                    if s.active() == Some(id) {
                        s.active_spot = Some(index);
                    }
                    Ok(result)
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "spot.select",
                "Select Spot",
                [],
                None,
                "{index|null, id?: photo (refused unless it is the active photo: a script's check that the window still shows the photo it means)}",
                has_active,
                |s, p| {
                    let c = "spot.select";
                    let id = spot_photo(s, p, c)?;
                    if s.active() != Some(id) {
                        return Err(bad(c, format!("photo {} isn't the active photo: only the active photo's spots can be selected", id.0)));
                    }
                    let n = spots_len(s, id);
                    s.active_spot = match optional_index(p, "index", c)? {
                        Some(i) if i < n => Some(i),
                        Some(_) => return Err(bad(c, "no such spot")),
                        None => None,
                    };
                    Ok(json!({"activeSpot": s.active_spot}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "spot.update",
                "Edit Spot",
                [],
                None,
                "{id?: photo (default: the active photo), index? (the selected spot; required on another photo), move?: [dx,dy] (the target, normalized), source?: [dx,dy] (offset from the target), moveSource?: [dx,dy], size?, feather?, opacity?, mode?}",
                has_active,
                |s, p| {
                    let c = "spot.update";
                    let id = spot_photo(s, p, c)?;
                    let i = spot_index(s, p, c, id)?;
                    let mode: Option<SpotMode> = match p.get("mode") {
                        Some(m) => Some(serde_json::from_value(m.clone()).map_err(|e| bad(c, e.to_string()))?),
                        None => None,
                    };
                    spots_edit(s, id, "Edit Spot", |spots| {
                        let sp = &mut spots[i];
                        if let Some(d) = point(p, "move") {
                            sp.points.iter_mut().for_each(|q| *q = Point::new(q.x + d.x, q.y + d.y));
                            // the source moves along (its offset is relative to the target)
                        }
                        if let Some(o) = point(p, "source") {
                            sp.source_offset = Some(o);
                        }
                        if let Some(d) = point(p, "moveSource") {
                            let o = sp.source_offset.unwrap_or(Point::new(0.0, 0.0));
                            sp.source_offset = Some(Point::new(o.x + d.x, o.y + d.y));
                        }
                        if let Some(v) = p.get("size").and_then(Value::as_f64) {
                            sp.size = v.clamp(SPOT_SIZE.0, SPOT_SIZE.1);
                        }
                        if let Some(v) = p.get("feather").and_then(Value::as_f64) {
                            sp.feather = v.clamp(0.0, 100.0);
                        }
                        if let Some(v) = p.get("opacity").and_then(Value::as_f64) {
                            sp.opacity = v.clamp(0.0, 100.0);
                        }
                        if let Some(m) = mode {
                            sp.mode = m;
                        }
                        Ok(())
                    })?;
                    Ok(json!({"index": i}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "spot.refreshSource",
                "Refresh Source",
                [],
                None,
                "{id?: photo (default: the active photo), index? (the selected spot; required on another photo)} — picks the next-best source away from the current one",
                has_active,
                |s, p| {
                    let c = "spot.refreshSource";
                    let id = spot_photo(s, p, c)?;
                    let i = spot_index(s, p, c, id)?;
                    let dd = (*s.develop_of(id).unwrap_or_default()).clone();
                    let spot = dd.spots[i].clone();
                    let next = pick_source(s, id, &dd, &spot, spot.source_offset).ok_or_else(|| bad(c, "no other source fits in the photo"))?;
                    spots_edit(s, id, "Refresh Source", |spots| {
                        spots[i].source_offset = Some(next);
                        Ok(())
                    })?;
                    Ok(json!({"index": i, "source": [next.x, next.y]}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "spot.delete",
                "Delete Spot",
                [],
                None,
                "{id?: photo (default: the active photo), index? (the selected spot; required on another photo)}",
                has_active,
                |s, p| {
                    let c = "spot.delete";
                    let id = spot_photo(s, p, c)?;
                    let i = spot_index(s, p, c, id)?;
                    spots_edit(s, id, "Delete Spot", |spots| {
                        spots.remove(i);
                        Ok(())
                    })?;
                    if s.active() == Some(id) {
                        s.active_spot = match s.active_spot {
                            Some(a) if a == i => None,
                            Some(a) if a > i => Some(a - 1),
                            a => a,
                        };
                    }
                    ok()
                }
            )
        },
        // ---- Red eye / pet eye
        cmd!(
            "redeye.add",
            "Add Red Eye Correction",
            [],
            None,
            "{center: [x,y] normalized, rx, ry: radii as fractions of the long edge, pet?: bool, pupilSize?: 0..100, darken?: 0..100} — the pupil inside is found automatically; returns {index}",
            has_active,
            |s, p| {
                let c = "redeye.add";
                let center = point(p, "center").ok_or_else(|| bad(c, "missing center"))?;
                let d = RedEye::default();
                let eye = RedEye {
                    center,
                    rx: f64_or(p, "rx", d.rx).clamp(1e-4, 0.5),
                    ry: f64_or(p, "ry", d.ry).clamp(1e-4, 0.5),
                    pupil_size: f64_or(p, "pupilSize", d.pupil_size).clamp(0.0, 100.0),
                    darken: f64_or(p, "darken", d.darken).clamp(0.0, 100.0),
                    pet: bool_or(p, "pet", false),
                    catchlight: None,
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                if s.develop_of(id).is_some_and(|d| d.red_eye.len() >= MAX_RED_EYES) {
                    return Err(bad(c, format!("at most {MAX_RED_EYES} red eye corrections")));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                dd.red_eye.push(eye);
                let n = dd.red_eye.len();
                s.set_develop(id, dd, if eye.pet { "Pet Eye" } else { "Red Eye" })?;
                Ok(json!({"index": n - 1}))
            }
        ),
        cmd!(
            "redeye.catchlight",
            "Pet Eye Catchlight",
            [],
            None,
            "{index, on?: bool (default true), offset?: [dx, dy] from the pupil centre in pupil radii (default [-0.35, -0.35])}",
            has_active,
            |s, p| {
                let c = "redeye.catchlight";
                let i = super::index_req(p, "index", c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let eye = dd.red_eye.get_mut(i).ok_or_else(|| bad(c, "no such eye"))?;
                if !eye.pet {
                    return Err(bad(c, "catchlights are for pet eyes"));
                }
                let off = point(p, "offset").or(eye.catchlight).unwrap_or(Point::new(-0.35, -0.35));
                eye.catchlight = bool_or(p, "on", true).then(|| Point::new(off.x.clamp(-1.0, 1.0), off.y.clamp(-1.0, 1.0)));
                s.set_develop(id, dd, "Catchlight")?;
                ok()
            }
        ),
        cmd!("redeye.delete", "Delete Red Eye Correction", [], None, "{index}", has_active, |s, p| {
            let c = "redeye.delete";
            let i = super::index_req(p, "index", c)?;
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
            if i >= dd.red_eye.len() {
                return Err(bad(c, "no such eye"));
            }
            dd.red_eye.remove(i);
            s.set_develop(id, dd, "Delete Red Eye")?;
            ok()
        }),
    ]
}

/// Spot radius limits (fraction of the long edge).
pub const SPOT_SIZE: (f64, f64) = (0.001, 0.25);

/// The photo a spot command edits: the one `id` names, whatever is active (so a script's edit can't land on a photo
/// the user clicked in the meantime, issue #5834), else the active photo. A call that names photos in `ids` is
/// refused: these commands take one photo in `id`, and would otherwise edit the active photo.
fn spot_photo(s: &Session, p: &Value, c: &str) -> Result<PhotoId> {
    if super::names_photo_ids(p) {
        return Err(bad(c, "takes the photo in `id`, not `ids`"));
    }
    match super::photo_id(p, c)? {
        Some(id) if s.catalog.photo(id).is_some() => Ok(id),
        Some(_) => Err(bad(c, "no such photo")),
        None => s.active().ok_or_else(|| bad(c, "no active photo")),
    }
}

fn spots_len(s: &Session, id: PhotoId) -> usize {
    s.develop_of(id).map(|d| d.spots.len()).unwrap_or(0)
}

/// `index` from the params, else the selected spot, which belongs to the active photo.
fn spot_index(s: &Session, p: &Value, c: &str, id: PhotoId) -> Result<usize> {
    let selected = s.active_spot.filter(|_| s.active() == Some(id));
    let i = optional_index(p, "index", c)?.or(selected).ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
    if i >= spots_len(s, id) {
        return Err(bad(c, "no such spot"));
    }
    Ok(i)
}

fn spots_edit(s: &mut Session, id: PhotoId, label: &str, f: impl FnOnce(&mut Vec<Spot>) -> Result<()>) -> Result<()> {
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    f(&mut d.spots)?;
    s.set_develop(id, d, label)
}

/// A brushed spot's points as stored: consecutive near-duplicates dropped and the stroke thinned to one point
/// every `size / 4` (long-edge units, like the mask brush's dabs), the first and the last point kept. `dims` is
/// the oriented photo's width and height: points are normalized per axis, so a distance counts in long-edge
/// units (issue #2359). A caller that records a point per frame (the app's brush, an agent replaying a pointer)
/// then stores a handful of points instead of dozens that all draw and render the same disc.
fn thin_spot_points(pts: &[Point], size: f64, (w, h): (f64, f64)) -> Vec<Point> {
    let long = w.max(h).max(1e-9);
    let (kx, ky) = (w / long, h / long);
    let dist = |a: Point, b: Point| ((b.x - a.x) * kx).hypot((b.y - a.y) * ky);
    let spacing = size / 4.0;
    let mut out: Vec<Point> = Vec::with_capacity(pts.len().min(64));
    for &q in pts {
        // `> 0.0` as well: with a zero size an exact repeat would otherwise count as a step
        if out.last().is_none_or(|&last| dist(last, q) > 0.0 && dist(last, q) >= spacing) {
            out.push(q);
        }
    }
    // the stroke reaches where it ended: a last point closer than the spacing takes the place of the one
    // before it (so a hold at the end doesn't leave a bump), unless it is at that one already
    if let Some(&end) = pts.last()
        && let Some(&last) = out.last()
        && dist(last, end) > 0.0
    {
        match out.len() {
            1 if dist(last, end) < spacing / 2.0 => {}
            1 => out.push(end),
            n => out[n - 1] = end,
        }
    }
    out
}

/// An automatic source for `spot` on photo `id` (a small proxy of the photo, framed by `d`).
fn pick_source(s: &mut Session, id: crate::PhotoId, d: &lightcraft_develop::DevelopSettings, spot: &Spot, avoid: Option<Point>) -> Option<Point> {
    let src = s.source_now(id, crate::media::SourceLevel::Thumb).ok()?;
    let info = s.source_info(id);
    lightcraft_pipeline::spots::pick_source(&src, &info, d, spot, avoid)
}

pub(crate) fn clamp_local(mut a: LocalAdjustments) -> LocalAdjustments {
    let c = |v: &mut f64, lo: f64, hi: f64| *v = if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
    c(&mut a.exposure, -4.0, 4.0);
    for v in [
        &mut a.temp,
        &mut a.tint,
        &mut a.contrast,
        &mut a.highlights,
        &mut a.shadows,
        &mut a.whites,
        &mut a.blacks,
        &mut a.texture,
        &mut a.clarity,
        &mut a.dehaze,
        &mut a.hue,
        &mut a.saturation,
        &mut a.sharpness,
        &mut a.noise,
        &mut a.moire,
        &mut a.defringe,
    ] {
        c(v, -100.0, 100.0);
    }
    c(&mut a.lens_blur, 0.0, 100.0);
    c(&mut a.lens_blur_boost, 0.0, 100.0);
    c(&mut a.lens_blur_transition, 0.0, 100.0);
    c(&mut a.color_hue, 0.0, 360.0);
    c(&mut a.color_sat, 0.0, 100.0);
    c(&mut a.grain, 0.0, 100.0);
    c(&mut a.amount, 0.0, 200.0);
    a
}

/// `mask.brushStroke`'s `pressure`: one number 0..1 per point (clamped), at most one per point; absent or `null`
/// is no pressure data.
pub(super) fn pressure_list(v: Option<&Value>, points: usize) -> Result<Vec<f32>> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let list = v.as_array().ok_or_else(|| bad("mask.brushStroke", "pressure must be a list of numbers 0..1"))?;
    if list.len() > points {
        return Err(bad("mask.brushStroke", "pressure has more values than points"));
    }
    list.iter()
        .map(|q| q.as_f64().filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0) as f32))
        .collect::<Option<Vec<f32>>>()
        .ok_or_else(|| bad("mask.brushStroke", "pressure must be a list of numbers 0..1"))
}

#[cfg(test)]
mod tests_color_range {
    use super::*;

    /// Automation (`mask.add`/`mask.update`) used to take any number of colour-range samples; render
    /// cost is pixels x samples, so a few hundred hung a large render. The list is now capped.
    #[test]
    fn color_range_samples_are_capped() {
        let samples: Vec<Value> = (0..1000).map(|i| json!([i as f64 / 1000.0, 0.1, 0.2])).collect();
        let shape = shape_from("colorRange", &json!({ "samples": samples }), "mask.add").unwrap();
        let MaskShape::ColorRange { samples, .. } = shape else { panic!("expected ColorRange") };
        assert_eq!(samples.len(), MAX_COLOR_RANGE_SAMPLES);
        // A reasonable request is unchanged.
        let few = shape_from("colorRange", &json!({ "samples": [[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]] }), "mask.add").unwrap();
        let MaskShape::ColorRange { samples, .. } = few else { panic!() };
        assert_eq!(samples.len(), 2);
        // mask.update deserializes the shape directly; it is capped the same way.
        let mut shape = shape_from("colorRange", &json!({ "samples": [[0.1, 0.2, 0.3]] }), "mask.add").unwrap();
        if let MaskShape::ColorRange { samples, .. } = &mut shape {
            samples.resize(1000, samples[0]);
        }
        cap_color_range_samples(&mut shape);
        let MaskShape::ColorRange { samples, .. } = shape else { panic!() };
        assert_eq!(samples.len(), MAX_COLOR_RANGE_SAMPLES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thinning measures in long-edge units: on a portrait photo the y axis is the long one (issue #2359).
    #[test]
    fn spot_thinning_respects_the_aspect_ratio() {
        let pts: Vec<Point> = (0..100).map(|i| Point::new(0.1, 0.1 + 0.002 * f64::from(i))).collect();
        // size 0.04: one point per 0.01 long-edge units, which is 0.01 of y on a portrait photo but 0.015 on a landscape one
        let tall = thin_spot_points(&pts, 0.04, (2.0, 3.0));
        let wide = thin_spot_points(&pts, 0.04, (3.0, 2.0));
        assert!(tall.len() > wide.len(), "{} vs {}", tall.len(), wide.len());
        // 0.198 of y: 19.8 spacings of 0.01 (portrait), 13.2 of 0.015 (landscape), plus the first point
        assert!((tall.len() as f64 - 21.0).abs() <= 2.0, "{}", tall.len());
        assert!((wide.len() as f64 - 14.0).abs() <= 2.0, "{}", wide.len());
        assert_eq!(tall.first(), pts.first());
        assert_eq!(tall.last(), pts.last());
        assert_eq!(wide.last(), pts.last());
    }

    #[test]
    fn thinning_keeps_clicks_and_degenerate_input() {
        let one = vec![Point::new(0.5, 0.5)];
        assert_eq!(thin_spot_points(&one, 0.05, (3.0, 2.0)), one);
        assert_eq!(thin_spot_points(&[one[0], one[0], one[0]], 0.05, (3.0, 2.0)), one);
        assert!(thin_spot_points(&[], 0.05, (3.0, 2.0)).is_empty());
        // a zero-sized photo doesn't divide by zero
        assert_eq!(thin_spot_points(&[one[0], Point::new(0.6, 0.6)], 0.05, (0.0, 0.0)).len(), 1);
    }

    /// A long straight stroke keeps about one point per spacing, leaves no gap wider than a spacing plus one
    /// recorded step (two spacings at the end), and still ends where the stroke ended, also after a hold there.
    #[test]
    fn a_long_stroke_is_thinned_without_gaps() {
        let step = 0.0008;
        let mut pts: Vec<Point> = (0..=1000).map(|i| Point::new(0.1 + step * f64::from(i), 0.5)).collect();
        // the pointer rests at the end for a few frames
        pts.extend([*pts.last().unwrap(); 5]);
        let (size, dims) = (0.04, (3.0, 2.0));
        let thin = thin_spot_points(&pts, size, dims);
        // 0.8 long-edge units at one point per 0.01, plus the first
        assert!((70..=82).contains(&thin.len()), "{}", thin.len());
        assert_eq!(thin.first(), pts.first());
        assert_eq!(thin.last(), pts.last());
        let gaps: Vec<f64> = thin.windows(2).map(|w| w[1].x - w[0].x).collect();
        let spacing = size / 4.0;
        for &gap in &gaps[..gaps.len() - 1] {
            assert!(gap > 0.0 && gap <= spacing + step + 1e-12, "gap {gap}");
        }
        // the end takes the place of the last point kept, so the last gap may reach two spacings
        let end_gap = gaps[gaps.len() - 1];
        assert!(end_gap > 0.0 && end_gap < 2.0 * spacing + step, "end gap {end_gap}");
    }

    /// A zero or tiny brush thins nothing but exact repeats: every distinct point is kept, in order.
    #[test]
    fn a_zero_or_tiny_size_keeps_every_distinct_point() {
        let pts: Vec<Point> = (0..50).map(|i| Point::new(0.2 + 0.001 * f64::from(i), 0.3)).collect();
        let doubled: Vec<Point> = pts.iter().flat_map(|&q| [q, q]).collect();
        for size in [0.0, 1e-9] {
            assert_eq!(thin_spot_points(&doubled, size, (3.0, 2.0)), pts, "size {size}");
        }
    }
}
