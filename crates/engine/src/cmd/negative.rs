//! Convert Negative: switch the active photo's conversion on or off, measure the scan, choose the
//! film preset and the advanced choices, and pick the film base or a gray point from the scan. The
//! sliders are develop controls (`negative.*`, set with `develop.set`).

use lightcraft_develop::{DevelopSettings, Negative};
use lightcraft_geom::CropGeometry;
use lightcraft_pipeline::negative::film::{Format, Look, Method, Preset, Tone, WbPreset};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_req, has_active, str_param};
use crate::{Result, Session, media::SourceLevel};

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
const SCAN: SourceLevel = SourceLevel::Preview;

/// Measures photo `id` inside its crop, straightened as the render shows it, `border` in from each
/// edge. `neutral` is the stored choice of how the measurement balances colour.
fn measure(s: &mut Session, id: crate::PhotoId, border: f64, neutral: bool, c: &str) -> Result<lightcraft_develop::NegativeMeasurement> {
    let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
    let d = s.develop_of(id).unwrap_or_default();
    measure_scan(&src, &d, border, neutral, c)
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
        let straightened = frame.sample(src, w, h);
        return Ok(lightcraft_pipeline::negative::measure(&straightened, border, neutral).map_err(|e| e.to_string()));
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
    Ok(lightcraft_pipeline::negative::measure(&framed, border, neutral).map_err(|e| e.to_string()))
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
    let mut simple = n.clone();
    let d = lightcraft_develop::Negative::default();
    (simple.tone, simple.look, simple.wb) = (d.tone, d.look, d.wb);
    (simple.highlights, simple.shadows, simple.whites, simple.blacks, simple.fade, simple.glow, simple.range) =
        (d.highlights, d.shadows, d.whites, d.blacks, d.fade, d.glow, d.range);
    (simple.base, simple.gray) = (None, None);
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

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "develop.negative",
            "Convert Negative",
            [],
            None,
            "{on?: bool (default true; false changes the other choices and leaves the conversion off), advanced?: bool, preset?: film preset name, tone?, look?: names (\"\" = the preset's), wb?: name (\"\" = As Shot: presets set none), balance?: \"neutral\" (default: the measurement brings the channel medians together) | \"scene\" (the scene keeps its own colour); a change measures the scan again, also while off, measure?: bool (measure the scan again, also while off), border?: 0..45 (% of each edge the measurement leaves out, default 8, kept for the photo's later measurements; stating it measures the scan again, not with measure: false; the result's `border` is the one used), clearBase?: bool, clearGray?: bool} — the photo is a film negative, converted to a positive; switching it on measures the scan when it has no measurement yet (if that fails the conversion goes on with no measurement and the result has `notMeasured`: the reason; a stated measure, border or balance still fails); an Auto white balance is worked out again on the positive → the conversion",
            has_active,
            |s, p| {
                let c = "develop.negative";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let preset = match str_param(p, "preset") {
                    Some(name) => Some(Preset::parse(name).ok_or_else(|| bad(c, format!("unknown film preset `{name}`")))?.name),
                    None if p.get("preset").is_some_and(|v| !v.is_null()) => return Err(bad(c, "`preset` must be a name")),
                    None => None,
                };
                let tone = choice(p, "tone", c, |n| Tone::parse(n).is_some())?;
                let look = choice(p, "look", c, |n| Look::parse(n).is_some())?;
                let wb = choice(p, "wb", c, |n| WbPreset::parse(n).is_some())?;
                let stated = !matches!(p.get("border"), None | Some(Value::Null));
                // (in percent as stated: the result reports it as it came, not as a share turned back into a percent)
                let current = s.develop_of(id).unwrap_or_default().negative.clone();
                let border_percent = match p.get("border") {
                    // (the photo's own border, rounded so that a share turned back into a percent has no float noise)
                    None | Some(Value::Null) => (current.measure_border * 1e8).round() / 1e6,
                    Some(v) => match v.as_f64() {
                        Some(b) if b.is_finite() && (0.0..=45.0).contains(&b) => b,
                        _ => return Err(bad(c, "`border` must be a number from 0 to 45 (%)")),
                    },
                };
                let border = if stated { border_percent / 100.0 } else { current.measure_border };
                let new_balance = balance(p, c)?;
                let on = flag(p, "on", c)?.unwrap_or(true);
                let advanced = flag(p, "advanced", c)?;
                let remeasure = flag(p, "measure", c)?;
                let clear_base = flag(p, "clearBase", c)?.unwrap_or(false);
                let clear_gray = flag(p, "clearGray", c)?.unwrap_or(false);
                if remeasure == Some(false) && stated {
                    return Err(bad(c, "`border` sets the area a measurement reads: it can't go with `measure: false`"));
                }
                // Measured when the conversion goes on without a measurement, or on request (a
                // stated border asks for it).
                // The stored measurement depends on the balance, so a changed one measures again.
                let neutral = new_balance.unwrap_or(current.measure_neutral);
                // A measurement the edit does not state (switching on a photo that has none) may fail:
                // the conversion then uses the preset's levels, as with no measurement, and the
                // result says why.
                let explicit = remeasure.unwrap_or(stated) || neutral != current.measure_neutral;
                let measuring = explicit || (on && current.measured.is_none());
                let mut not_measured = None;
                let measured = if !measuring {
                    None
                } else if explicit {
                    Some(measure(s, id, border, neutral, c)?)
                } else {
                    let src = s.source_now(id, SCAN).map_err(|e| bad(c, e))?;
                    let d = s.develop_of(id).unwrap_or_default();
                    match try_measure_scan(&src, &d, border, neutral, c)? {
                        Ok(m) => Some(m),
                        Err(why) => {
                            not_measured = Some(why);
                            None
                        }
                    }
                };
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                // (switching it on shows it: the eye of the Convert Negative section would
                // otherwise keep the conversion off while the command reports it on)
                if on {
                    d.set_section_enabled("negative", true);
                }
                let n = &mut d.negative;
                n.enabled = on;
                n.measure_neutral = neutral;
                if stated {
                    n.measure_border = border;
                }
                if let Some(a) = advanced {
                    n.advanced = a;
                }
                if let Some(name) = preset {
                    n.preset = name.to_string();
                }
                if let Some(t) = tone {
                    n.tone = t;
                }
                if let Some(l) = look {
                    n.look = l;
                }
                if let Some(w) = wb {
                    n.wb = w;
                }
                if clear_base {
                    n.base = None;
                }
                if clear_gray {
                    n.gray = None;
                }
                if measured.is_some() {
                    n.measured = measured;
                }
                let mut out = state(n, c)?;
                if measuring && not_measured.is_none() {
                    out["border"] = json!(border_percent);
                }
                if let Some(why) = not_measured {
                    out["notMeasured"] = json!(why);
                }
                s.set_develop(id, d, "Convert Negative")?;
                Ok(out)
            }
        ),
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
            "{x, y: normalized image point (outside 0..1 is the nearest edge), target?: base|gray (default base)} — the colour of the scan there is the film base (the unexposed border) or a gray point; switches the conversion on and to Advanced; measures the scan when it has no measurement (if that fails the pick is kept with no measurement and the result has `notMeasured`: the reason); an Auto white balance is worked out again on the positive",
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
                let (mut measured, mut not_measured) = (None, None);
                if d.negative.measured.is_none() {
                    match try_measure_scan(&src, &d, d.negative.measure_border, d.negative.measure_neutral, c)? {
                        Ok(m) => measured = Some(m),
                        Err(why) => not_measured = Some(why),
                    }
                }
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                d.set_section_enabled("negative", true);
                let n = &mut d.negative;
                n.enabled = true;
                n.advanced = true;
                if measured.is_some() {
                    n.measured = measured;
                }
                if gray {
                    n.gray = Some(colour);
                } else {
                    n.base = Some(colour);
                }
                let mut out = state(n, c)?;
                if let Some(why) = not_measured {
                    out["notMeasured"] = json!(why);
                }
                s.set_develop(id, d, if gray { "Gray Point" } else { "Film Base" })?;
                Ok(out)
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
