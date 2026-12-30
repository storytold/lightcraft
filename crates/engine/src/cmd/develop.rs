//! Develop commands. All operate on the active photo unless `ids` are given (sync).

use std::collections::HashSet;

use lightcraft_catalog::{HistoryStep, Op, PhotoId, Version};
use lightcraft_develop::{DevelopSettings, Preset, ProcessVersion, Section, SettingsGroup, Treatment, Upright, WbMode, controls};
use lightcraft_geom::{CropGeometry, CropHandle, Homography, MIN_CROP_FRACTION, Point, Rect, crop_box, crop_fit_angle, drag_crop};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, f64_req, has_active, has_clipboard, has_selection, index_req, ok, opt_crop, str_param};
use crate::{Result, Session, media::SourceLevel, wb_sample};

/// The optional `size` of the White Balance Selector's sample ([`wb_sample`]).
fn size_param(p: &Value, c: &str) -> Result<usize> {
    let invalid = || bad(c, format!("`size` must be an odd whole number from {} to {}", wb_sample::SIZE_MIN, wb_sample::SIZE_MAX));
    match p.get("size").filter(|v| !v.is_null()) {
        None => Ok(wb_sample::SIZE_DEFAULT),
        Some(_) => index_req(p, "size", c).ok().filter(|n| wb_sample::valid_size(*n)).ok_or_else(invalid),
    }
}

/// Strokes one Lens Blur refinement brush keeps (a document can't grow without bound).
const MAX_LENS_BLUR_STROKES: usize = 2000;

fn active(s: &Session, c: &str) -> Result<PhotoId> {
    s.active().ok_or_else(|| bad(c, "no active photo"))
}

fn check_infrared(s: &Session, id: PhotoId, profile: &str, command: &str) -> Result<()> {
    if !s.catalog.photo(id).is_some_and(|p| p.fitted_look()) {
        return Err(bad(command, "Infrared camera look requires a RAW photo whose colour is fitted from its embedded preview"));
    }
    if super::dcp_profiles::is_dcp_id(profile) {
        return Err(bad(command, "An imported camera profile replaces the fitted camera look. Choose a built-in profile first."));
    }
    Ok(())
}

/// Modify the active photo's settings with `f` and commit (or preview during an interaction).
pub(super) fn edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut DevelopSettings) -> Result<()>) -> Result<Value> {
    edit_naming_wb(s, c, label, false, f)
}

/// [`edit`] for a command that may name a white balance (`names_wb`): during a drag the preview then records it as
/// the requested one even when it equals the white balance shown, which an edit that doesn't name it carries along.
pub(super) fn edit_naming_wb(
    s: &mut Session,
    c: &str,
    label: &str,
    names_wb: bool,
    f: impl FnOnce(&mut DevelopSettings) -> Result<()>,
) -> Result<Value> {
    edit_naming_wb_as(s, c, label, names_wb, false, f)
}

/// [`edit_naming_wb`] for an edit that has worked its white balance out itself: with `resolved` the numbers it sets
/// are stored as they are, also on Auto (no second read of the photo).
fn edit_naming_wb_as(
    s: &mut Session,
    c: &str,
    label: &str,
    names_wb: bool,
    resolved: bool,
    f: impl FnOnce(&mut DevelopSettings) -> Result<()>,
) -> Result<Value> {
    let id = active(s, c)?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    f(&mut d)?;
    store_edit(s, id, d, label, names_wb, resolved)
}

/// [`edit_naming_wb_as`] for a reset or a switch: when the photo is already as asked, nothing is recorded. An empty
/// step would make Undo seem to do nothing, and would clear Redo. During a drag it stays one more preview.
pub(super) fn edit_if_changed(
    s: &mut Session,
    c: &str,
    label: &str,
    names_wb: bool,
    resolved: bool,
    f: impl FnOnce(&mut DevelopSettings) -> Result<()>,
) -> Result<Value> {
    let id = active(s, c)?;
    let now = s.develop_of(id).unwrap_or_default();
    let mut d = (*now).clone();
    f(&mut d)?;
    if d == *now && s.interaction.as_ref().is_none_or(|i| i.photo != id) {
        return ok();
    }
    store_edit(s, id, d, label, names_wb, resolved)
}

fn store_edit(s: &mut Session, id: PhotoId, d: DevelopSettings, label: &str, names_wb: bool, resolved: bool) -> Result<Value> {
    s.names_wb = names_wb;
    if resolved {
        s.set_develop_with_wb_numbers(id, d, label)?;
    } else {
        s.set_develop(id, d, label)?;
    }
    ok()
}

fn history_control_id(id: &str) -> String {
    let mut parts = id.splitn(3, '.');
    if let (Some(family), Some(index), Some(field)) = (parts.next(), parts.next(), parts.next())
        && let Ok(index) = index.parse::<usize>()
    {
        return format!("{family}.{index}.{field}");
    }
    id.into()
}

fn section_param(p: &Value, c: &str) -> Result<Section> {
    let v = p.get("section").cloned().ok_or_else(|| bad(c, "missing `section`"))?;
    serde_json::from_value(v).map_err(|e| bad(c, e.to_string()))
}

fn groups_param(p: &Value, c: &str) -> Result<Option<Vec<SettingsGroup>>> {
    match p.get("groups") {
        None | Some(Value::Null) => Ok(None),
        // (the old single Convert Negative group names both of the groups that replaced it)
        Some(v) => serde_json::from_value::<Vec<SettingsGroup>>(v.clone())
            .map(|g| Some(SettingsGroup::expanded(&g)))
            .map_err(|e| bad(c, format!("invalid `groups`: {e}"))),
    }
}

pub(crate) struct PasteItems {
    pub(crate) settings: Vec<(PhotoId, DevelopSettings)>,
    /// Photos that kept their own profile in this carry.
    pub(crate) kept_profiles: HashSet<PhotoId>,
    pub(crate) failed: super::negative::NotMeasured,
}

/// Prepare the settings `partial` gives each of `ids` for a paste or sync.
pub(crate) fn paste_items(
    s: &mut Session,
    ids: &[PhotoId],
    source: Option<&str>,
    partial: &Value,
    upright: Option<&crate::upright_transfer::UprightSource>,
) -> PasteItems {
    // (a profile made for another camera than a photo's stays off it: `source` is the profile of the photo the
    // settings come from, when known, [`Session::carried_onto`])
    let mut kept_profiles = HashSet::new();
    let mut settings: Vec<_> = ids
        .iter()
        .filter_map(|id| {
            let current = s.develop_of(*id)?;
            let (mut d, kept_own) = s.carried_onto(*id, source, &current, partial);
            if let Some(photo) = s.catalog.photo(*id) {
                crate::upright_transfer::settle(photo, &current, &mut d, partial, upright);
            }
            if kept_own {
                kept_profiles.insert(*id);
            }
            Some((*id, d))
        })
        .collect();
    let failed = super::negative::measure_unmeasured(s, &mut settings, partial);
    PasteItems { settings, kept_profiles, failed }
}

/// The ops that put the settings `partial` names on `ids` (a paste or a sync). A conversion that comes without its
/// measurement onto a photo with none is measured on that photo's own scan ([`super::negative::measure_unmeasured`]);
/// the photos that could not be measured are returned with the reason.
fn paste_ops(
    s: &mut Session,
    ids: &[PhotoId],
    source: Option<&str>,
    partial: &Value,
    label: &str,
    upright: Option<&crate::upright_transfer::UprightSource>,
) -> (Vec<Op>, super::negative::NotMeasured) {
    let PasteItems { settings, kept_profiles, failed } = paste_items(s, ids, source, partial, upright);
    let supplied = crate::Supplied::of_partial(partial);
    // (a photo the camera rule leaves as it was, its own profile kept by this carry, gets no History entry)
    let ops = settings.into_iter().filter_map(|(id, d)| s.develop_op_carried(id, d, label, supplied, kept_profiles.contains(&id))).collect();
    (ops, failed)
}

/// For a Convert Negative group the preset holds (`conversion`: the film, tone and sliders, `measurement`: the
/// scan's levels) that `current` has no keys for, because the photo had nothing to state there (its conversion is off,
/// or it has no measurement): the preset's own values, so a later update from a photo that has them can still bring
/// them back.
fn keep_own_negative(current: &mut Value, own_settings: &Value, conversion: bool, measurement: bool) {
    let is_measurement = |k: &str| lightcraft_develop::presets::MEASUREMENT_KEYS.contains(&k);
    let own = own_settings.get("negative").and_then(Value::as_object).cloned().unwrap_or_default();
    for (is_m, held) in [(false, conversion), (true, measurement)] {
        let stated = current.get("negative").and_then(Value::as_object).is_some_and(|n| n.keys().any(|k| is_measurement(k) == is_m));
        if !held || stated {
            continue;
        }
        let add: Vec<(String, Value)> = own.iter().filter(|(k, _)| is_measurement(k) == is_m).map(|(k, v)| (k.clone(), v.clone())).collect();
        // (no `negative` object for a preset that has no key of this group)
        if add.is_empty() {
            continue;
        }
        if let Some(o) = current.as_object_mut() {
            let n = o.entry("negative").or_insert_with(|| Value::Object(Default::default()));
            if let Some(n) = n.as_object_mut() {
                n.extend(add);
            }
        }
    }
}

/// `{changed}` with the photos that could not be measured, when there are some.
pub(crate) fn pasted(changed: usize, failed: &[(PhotoId, String)]) -> Value {
    let mut out = json!({"changed": changed});
    if !failed.is_empty() {
        out["notMeasured"] = super::negative::not_measured_json(failed);
    }
    out
}

/// The leaves of `a` that differ from `b` (same shape), as a partial JSON object: `None` when they
/// are equal. Used to store only what a batch-edit recipe names, so applying the saved preset
/// later never overrides the settings the recipe doesn't name.
fn partial_diff(a: &Value, b: &Value) -> Option<Value> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut out = serde_json::Map::new();
            for (k, v) in x {
                if let Some(d) = partial_diff(v, y.get(k).unwrap_or(&Value::Null)) {
                    out.insert(k.clone(), d);
                }
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
        (x, y) => (x != y).then(|| x.clone()),
    }
}

/// The settings as JSON with everything stored JSON leaves out at its default stated: the HDR subtree
/// ([`Hdr`] is left out while it is the default, its JSON stays as it was), an untouched channel mixer
/// and Remove Hot Pixels off ([`DevelopSettings::to_json_for_merge`]). A reset to one of those defaults
/// would otherwise have nothing to compare with and would be dropped from a saved preset.
fn full_json(s: &DevelopSettings) -> Value {
    let mut v = s.to_json_for_merge();
    if let Some(obj) = v.as_object_mut() {
        obj.entry("hdr").or_insert_with(|| serde_json::to_value(s.hdr).unwrap_or(Value::Null));
        // (as HDR, Convert Negative is left out of stored JSON at its defaults)
        obj.entry("negative").or_insert_with(|| serde_json::to_value(&s.negative).unwrap_or(Value::Null));
    }
    v
}

/// The partial settings a batch-edit recipe names, with the values the import would give (clamped
/// by the control specs). Each named control is compared with the same control at a value it is not
/// set to, so a control the recipe sets to its default (a reset) is stored too, and nothing else is.
/// `None` when the recipe names nothing that is stored, or a control that cannot be written.
fn recipe_partial(recipe: &[(String, f64)]) -> Option<Value> {
    let (mut named, mut other) = (DevelopSettings::default(), DevelopSettings::default());
    for (id, v) in recipe {
        if !controls::set(&mut named, id, *v) {
            return None;
        }
    }
    for (id, _) in recipe {
        let (spec, now) = (controls::find(id)?, controls::get(&named, id)?);
        if !controls::set(&mut other, id, if now > spec.min { spec.min } else { spec.max }) {
            return None;
        }
    }
    partial_diff(&full_json(&named), &full_json(&other))
}

/// The longest name or group a saved recipe preset may have (characters).
const MAX_PRESET_TEXT: usize = 100;

pub(super) fn crop_dims(s: &Session, id: PhotoId) -> (f64, f64) {
    let p = s.catalog.photo(id);
    let (w, h) = p.map(|p| (p.width.max(1) as f64, p.height.max(1) as f64)).unwrap_or((3.0, 2.0));
    let o = p.map(|p| p.develop.orientation).unwrap_or_default();
    if o.swaps_axes() { (h, w) } else { (w, h) }
}

/// A suggestion protects one photo. Keep its validation and commit together:
/// a deferred interaction could finish on a different Auto Sync selection.
fn suggestion_lock(s: &Session, id: PhotoId, p: &Value, guard: &Value) -> Result<Option<(u32, u32)>> {
    const CMD: &str = "crop.applySuggestion";
    if !s.catalog.photo(id).is_some_and(|photo| *guard == json!(crate::crop_suggest::target(s, photo))) {
        return Err(bad(CMD, "the session, photo, edit or face regions changed. Request new crop suggestions"));
    }
    if s.auto_sync_applies(id, "Crop") {
        return Err(bad(CMD, "turn off Auto Sync or select one photo before applying a crop suggestion"));
    }
    if s.interaction.is_some() {
        return Err(bad(CMD, "finish the current edit before applying a crop suggestion"));
    }
    if p.get("angle").is_some() || !p.get("rect").and_then(Value::as_array).is_some_and(|r| r.len() == 4 && r.iter().all(Value::is_number)) {
        return Err(bad(CMD, "pass the complete crop suggestion without changing its angle"));
    }
    match p.get("initialAspect") {
        None => Ok(None),
        Some(v) => match numbers(Some(v)).as_deref() {
            Some(&[w, h]) => aspect_tuple(CMD, w, h).map(Some),
            _ => Err(bad(CMD, "initialAspect needs a width and height")),
        },
    }
}

/// After a generic control write (`develop.set`, `develop.adjust`, …) that touched `crop.angle`:
/// refit the crop as `crop.straighten` does, from the crop it had `before`, so the box never takes in
/// canvas outside the photo (issue #742).
fn refit_crop_angle(touched: bool, before: CropGeometry, d: &mut DevelopSettings, (w, h): (f64, f64)) {
    if touched {
        d.crop.geometry = before.with_angle(d.crop.geometry.angle, w, h);
    }
}

const CROP_ANGLE: &str = "crop.angle";

/// Whether a white balance mode renders its own white instead of the numbers stored on the photo: `As Shot`
/// renders the source's as-shot white, and on a raw edited in Kelvin a named preset renders its own Kelvin / tint
/// ([`WbMode::preset`]). Either way a number written into `temp` / `tint` is stored but read by nothing, so the
/// panel shows the number while the render uses the mode's white. `Custom` reads its stored numbers, and so does
/// `Auto` on such a raw: its white is resolved and stored when the mode is set (`develop.wb`), not at render time.
fn wb_mode_ignores_its_numbers(mode: WbMode, info: &lightcraft_pipeline::SourceInfo) -> bool {
    mode == WbMode::AsShot || (info.raw && !info.relative_wb && mode.preset().is_some())
}

/// Bring a photo's settings onto the scale and mode a white balance partial names, so a one-field partial means
/// what it says (issue #2910, and its review). `None` when the partial needs no such preparation: it names both
/// numbers, neither, or a mode of its own. [`merge_settings_for_photo`] and `preset.apply` both start here, and
/// both finish with `normalize_wb` so the photo ends on the scale it is edited on.
pub(crate) fn prepare_photo_for_wb_partial(d: &DevelopSettings, partial: &Value, info: &lightcraft_pipeline::SourceInfo) -> Option<DevelopSettings> {
    if !wb_partial_names_one_field(partial) {
        return None;
    }
    let mut d = (*d).clone();
    let wb = partial.get("wb").and_then(Value::as_object);
    // a photo whose source is edited in Kelvin is the one with two scales to trip over
    let kelvin_source = info.raw && !info.relative_wb;
    // the scale the partial's numbers are written on: an unmentioned scale means the relative scale, as `merged` reads it
    let partial_scale = match wb.as_ref().and_then(|wb| wb.get("scale")).and_then(Value::as_str) {
        Some("kelvin") => lightcraft_develop::WbScale::Kelvin,
        _ => lightcraft_develop::WbScale::Legacy,
    };
    // put the photo onto the scale it is edited on: its values marked Kelvin, or a look still on the relative
    // scale converted to the Kelvin / tint that renders the same
    lightcraft_pipeline::local::normalize_wb(&mut d, info);
    // a mode that answers its own white would swallow the partial's number: write the white the photo really
    // renders as Custom values, so the number means what it says and the other field carries that white's look
    if !wb.is_some_and(|wb| wb.contains_key("mode")) && wb_mode_ignores_its_numbers(d.wb.mode, info) {
        let (t, tint) = lightcraft_pipeline::local::effective_wb(info, &d);
        (d.wb.mode, d.wb.temp, d.wb.tint) = (WbMode::Custom, t, tint);
    }
    if kelvin_source && partial_scale == lightcraft_develop::WbScale::Legacy {
        // and onto the partial's scale, so the field the partial leaves out is the photo's own look read there
        let as_shot = (info.as_shot_temp, info.as_shot_tint);
        let (kt, ktint) = lightcraft_pipeline::local::effective_wb(info, &d);
        if let Some((lt, ltint)) = lightcraft_pipeline::local::kelvin_to_legacy(kt, ktint, as_shot) {
            (d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale) = (WbMode::Custom, lt, ltint, lightcraft_develop::WbScale::Legacy);
        }
    }
    Some(d)
}

/// Whether `partial`'s white balance holds a field of [`lightcraft_develop::WhiteBalance`]: an empty or null `wb`
/// changes nothing, so it names no white balance.
fn wb_partial_names_a_field(partial: &Value) -> bool {
    partial.get("wb").and_then(Value::as_object).is_some_and(|wb| ["mode", "temp", "tint", "scale"].iter().any(|k| wb.contains_key(*k)))
}

/// Whether a preset whose settings are `preset`, applied to a photo that has `before`, gives `next`, keeps the white
/// balance numbers it names as they are: it names numbers and no mode, the photo is on Auto and the preset leaves its
/// conversion alone. `preset.apply` stores them without the photo's own Auto, and the previews show the same.
pub(crate) fn preset_keeps_wb_numbers(preset: &Value, before: &DevelopSettings, next: &DevelopSettings) -> bool {
    preset.get("wb").and_then(Value::as_object).is_some_and(|w| !w.contains_key("mode"))
        && before.wb.mode == WbMode::Auto
        && super::converts_alike(before, next)
}

/// Whether `partial`'s white balance names one of the two numbers, and not both or neither: the partials
/// [`prepare_photo_for_wb_partial`] prepares the photo for.
pub(crate) fn wb_partial_names_one_field(partial: &Value) -> bool {
    partial.get("wb").and_then(Value::as_object).is_some_and(|wb| wb.contains_key("temp") != wb.contains_key("tint"))
}

/// Merge a partial settings JSON into a photo's settings (issue #2910). `DevelopSettings::merged` keeps a white
/// balance that names no scale on the relative scale; on a photo edited in Kelvin the field the partial does not
/// name (a partial with only `temp`, or only `tint`) would then be read on the other scale, giving a white neither
/// the photo nor the partial asked for. A one-field white balance partial is therefore resolved against the photo
/// first: the photo's white balance is brought onto the partial's scale with the photo's as-shot white
/// (`kelvin_to_legacy` / `legacy_to_kelvin` via `normalize_wb`), the partial merges unchanged, and the result lands
/// back on the photo's editing scale (`normalize_wb`), where the kept field carries the look the photo had.
/// Partials naming both fields, or neither, mean the same as before. A photo whose white balance mode renders its
/// own white — `As Shot`, or a named preset on a raw edited in Kelvin — has that white written out as Custom values
/// first ([`wb_mode_ignores_its_numbers`]), because a mode that answers its own white would otherwise store the
/// partial's number without any render reading it; a partial that names a `mode` itself stays authoritative.
pub(crate) fn merge_settings_for_photo(
    d: &DevelopSettings,
    partial: &Value,
    info: &lightcraft_pipeline::SourceInfo,
) -> std::result::Result<DevelopSettings, serde_json::Error> {
    let prepared = prepare_photo_for_wb_partial(d, partial, info);
    let on_kelvin_scale = prepared.is_some() && info.raw && !info.relative_wb;
    let mut out = prepared.as_ref().unwrap_or(d).merged(partial)?;
    if on_kelvin_scale {
        // and the result back onto the scale this photo is edited on
        lightcraft_pipeline::local::normalize_wb(&mut out, info);
    }
    Ok(out)
}

/// `v` as a list of numbers; `None` unless it is an array of nothing but numbers.
fn numbers(v: Option<&Value>) -> Option<Vec<f64>> {
    v?.as_array()?.iter().map(Value::as_f64).collect()
}

/// A width × height lock stored as hundredths. Rejects non-finite, non-positive and
/// extreme (beyond 20:1) shapes, which would give an empty or unusable crop.
pub(crate) fn aspect_tuple(c: &str, x: f64, y: f64) -> Result<(u32, u32)> {
    let ratio = x / y;
    if !(x.is_finite()
        && y.is_finite()
        && x > 0.0
        && y > 0.0
        && ratio.is_finite()
        && (1.0 / lightcraft_geom::MAX_RATIO..=lightcraft_geom::MAX_RATIO).contains(&ratio))
    {
        return Err(bad(c, "aspect needs two positive numbers with a ratio between 1:20 and 20:1"));
    }
    let to = |v: f64| (v * 100.0).round();
    let (a, b) = (to(x), to(y));
    if a < 1.0 || b < 1.0 || a > f64::from(u32::MAX) || b > f64::from(u32::MAX) {
        return Err(bad(c, "aspect numbers are out of range"));
    }
    // what is stored is the rounded pair: `[0.0149, 0.297]` is 1:19.9 as given, but 1:30 once it is `(1, 30)`
    if !(1.0 / lightcraft_geom::MAX_RATIO..=lightcraft_geom::MAX_RATIO).contains(&(a / b)) {
        return Err(bad(c, "aspect needs two positive numbers with a ratio between 1:20 and 20:1"));
    }
    Ok((a as u32, b as u32))
}

/// How a new aspect ratio is turned (issue #2253).
#[derive(Clone, Copy, PartialEq)]
enum Turn {
    /// As the crop is now: a named ratio ("2x3", "original"…) lands landscape on a landscape crop
    /// and portrait on a portrait one (after X), as in Lightroom. A square crop follows the image.
    LikeCrop,
    /// As given: a custom `[w, h]` taller than wide is a portrait crop.
    AsGiven,
}

fn set_aspect(d: &mut DevelopSettings, w: f64, h: f64, aspect: Option<(u32, u32)>, turn: Turn) {
    let r = d.crop.geometry.rect_px(w, h);
    let landscape = if (r.width() - r.height()).abs() > 1e-6 * r.width().max(r.height()) { r.width() > r.height() } else { w >= h };
    let aspect = aspect.map(|(aw, ah)| if turn == Turn::LikeCrop && (aw >= ah) != landscape { (ah, aw) } else { (aw, ah) });
    d.crop.aspect = aspect;
    let a = aspect.map(|(aw, ah)| aw as f64 / ah as f64);
    let angle = d.crop.geometry.angle;
    d.crop.geometry = crop_fit_angle(w, h, angle, a);
}

/// Photo `id` is on an older rendering process than [`ProcessVersion::LATEST`].
fn outdated(s: &Session, id: PhotoId) -> bool {
    s.catalog.photo(id).is_some_and(|p| p.develop.process.is_outdated())
}

fn already_current() -> String {
    format!("already on the current process (version {})", ProcessVersion::LATEST.0)
}

/// Update to Current Process applies to the selection (the selected photos, else the active
/// photo): one of them is on an older rendering process. Calls that name their photos are
/// checked by the command instead (`explicit_targets`).
fn has_outdated_process(s: &Session) -> std::result::Result<(), String> {
    has_selection(s)?;
    let sel = &s.selection;
    let targets = if sel.ids.is_empty() { sel.active.as_slice() } else { sel.ids.as_slice() };
    if targets.iter().any(|id| outdated(s, *id)) { Ok(()) } else { Err(already_current()) }
}

/// The photos a call names (`ids`, or `id`), each of which must be in the library; `None` when it
/// names none (the selection applies).
fn named_photos(s: &Session, p: &Value, c: &str) -> Result<Option<Vec<PhotoId>>> {
    if !["ids", "id"].iter().any(|k| p.get(k).is_some_and(|v| !v.is_null())) {
        return Ok(None);
    }
    let given = match p.get("ids").filter(|v| !v.is_null()) {
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(bad(c, "`ids` must be a list of photo ids")),
        None => p.get("id").cloned().into_iter().collect(),
    };
    if given.is_empty() {
        return Err(bad(c, "`ids` names no photos"));
    }
    let ids = given
        .iter()
        .map(|v| match v.as_u64().map(PhotoId) {
            Some(id) if s.catalog.photo(id).is_some() => Ok(id),
            _ => Err(bad(c, format!("no such photo {v}"))),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(ids))
}

/// The user preset named by `p.id` (built-ins can't be changed).
fn user_preset<'a>(s: &'a mut Session, p: &Value, c: &str) -> Result<&'a mut Preset> {
    let pid = str_param(p, "id").ok_or_else(|| bad(c, "missing id"))?;
    let pr = s.presets.iter_mut().find(|x| x.id == pid).ok_or_else(|| bad(c, format!("unknown preset `{pid}`")))?;
    if pr.builtin {
        return Err(bad(c, "built-in presets can't be changed"));
    }
    Ok(pr)
}

/// Change version `p.index` of the active photo (`f` gets it and the current settings).
fn edit_version(s: &mut Session, p: &Value, c: &str, label: &str, f: impl FnOnce(&mut Version, std::sync::Arc<DevelopSettings>)) -> Result<Value> {
    let id = active(s, c)?;
    let i = index_req(p, "index", c)?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let mut versions = ph.versions.clone();
    let v = versions.get_mut(i).ok_or_else(|| bad(c, "no such version"))?;
    f(v, ph.develop.clone());
    s.commit(label, Op::SetVersions { id, versions })?;
    ok()
}

/// Where to look for photo `id`'s subject: the camera's focus point when the file records it
/// (`"camera"`), else the likeliest subject in the photo (`"photo"`,
/// [`lightcraft_pipeline::lens_blur::subject_point`]). Normalized, on the upright photo.
pub(super) fn subject_point(s: &mut Session, id: PhotoId, c: &str) -> Result<(Point, &'static str)> {
    let d = s.develop_of(id).unwrap_or_default();
    let camera = s.catalog.photo(id).and_then(|p| p.meta.focus.clone());
    let (point, from) = match camera {
        // stored on the upright photo: the user's Rotate / Flip on top, as masks are
        Some(f) => {
            let r = d.orientation.map_norm_rect(f.rect);
            (Point::new((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0), "camera")
        }
        None => {
            let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad(c, e))?;
            let info = s.source_info(id);
            let p = lightcraft_pipeline::lens_blur::subject_point(&src, &d, info.mattes.as_deref())
                .ok_or_else(|| bad(c, "the photo has no picture to look for a subject in"))?;
            (p, "photo")
        }
    };
    if !(point.x.is_finite() && point.y.is_finite()) {
        return Err(bad(c, "the camera's focus point is not usable"));
    }
    Ok((Point::new(point.x.clamp(0.0, 1.0), point.y.clamp(0.0, 1.0)), from))
}

/// True when `after` only removes one or more entries from `before` (preserving multiplicity).
fn is_guide_removal(before: &[(Point, Point)], after: &[(Point, Point)]) -> bool {
    if after.len() >= before.len() {
        return false;
    }
    let mut pool: Vec<&(Point, Point)> = before.iter().collect();
    after.iter().all(|g| {
        let Some(pos) = pool.iter().position(|x| *x == g) else { return false };
        pool.swap_remove(pos);
        true
    })
}

/// Clear the straighten angle and manual rotation/keystone sliders before a new perspective
/// correction is applied, so the two don't add up on top of the same tilt (#6711).
/// Returns whether the crop angle was reset so callers can refit a constrained crop in the same undo step.
fn reset_for_perspective(d: &mut DevelopSettings, w: f64, h: f64) -> bool {
    if !d.section_enabled("geometry") {
        return false;
    }
    let angle_reset = d.crop.geometry.angle != 0.0;
    if angle_reset {
        d.crop.geometry = d.crop.geometry.with_angle(0.0, w, h);
    }
    d.geometry.vertical = 0.0;
    d.geometry.horizontal = 0.0;
    d.geometry.rotate = 0.0;
    angle_reset
}

type ConstrainCropFrame = (usize, usize, Option<lightcraft_develop::EmbeddedLens>);

/// Snapshot source dimensions and embedded lens needed to refit a constrained crop inside `edit`.
fn constrain_crop_frame(s: &Session, id: PhotoId) -> Option<ConstrainCropFrame> {
    let p = s.catalog.photo(id)?;
    p.develop.geometry.constrain_crop.then(|| (p.width.max(1) as usize, p.height.max(1) as usize, p.embedded_lens.as_deref().copied()))
}

/// Refit the stored crop when Constrain Crop is on after `reset_for_perspective` wrote `crop.geometry`
/// (which causes `Session::fit_constrained_crop` to treat the edit as a user crop change).
fn refit_constrained_crop_after_reset(d: &mut DevelopSettings, frame_in: Option<ConstrainCropFrame>) {
    if !d.geometry.constrain_crop {
        return;
    }
    let Some((src_w, src_h, lens)) = frame_in else { return };
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(src_w, src_h, d, true, lens.as_ref());
    d.crop.geometry.rect = frame.crop.rect;
}

/// Signed angle (degrees, clockwise +) that turns the vector mapped from `(dx, dy)` by `h` at the
/// image centre back to horizontal (`!vertical`) or vertical (`vertical`), folded into `(-90, 90]`.
///
/// Limitation: this linearises `h` at the image centre because `upright::level_degrees` only
/// reports a scalar angle, not a line position. Under strong keystone correction an off-centre
/// horizon can rotate by a slightly different amount than the centre (for example, Horizontal +40
/// turns a line a quarter of a half-long-edge above centre by ~1.9° more than the centre).
fn axis_turn_after(h: &Homography, dx: f64, dy: f64, vertical: bool) -> Option<f64> {
    const EPS: f64 = 1e-3;
    let a = h.apply(Point::new(-dx * EPS, -dy * EPS));
    let b = h.apply(Point::new(dx * EPS, dy * EPS));
    let (vx, vy) = (b.x - a.x, b.y - a.y);
    if ![a.x, a.y, b.x, b.y, vx, vy].iter().copied().all(f64::is_finite) || (vx == 0.0 && vy == 0.0) {
        return None;
    }
    let deg = if vertical { vx.atan2(vy) } else { -vy.atan2(vx) }.to_degrees();
    let folded = if deg > 90.0 {
        deg - 180.0
    } else if deg <= -90.0 {
        deg + 180.0
    } else {
        deg
    };
    Some(folded)
}

/// Crop straighten angle left after perspective homography `h` has already turned the centre of
/// the photo: checks a horizontal and a vertical line that `level_deg` would level and keeps
/// whichever has less left to turn, so verticals just corrected aren't tilted (#6711).
fn residual_straighten_angle(level_deg: f64, h: &Homography) -> f64 {
    if *h == Homography::IDENTITY || h.inverse().is_none() {
        return level_deg;
    }
    let (s, c) = level_deg.to_radians().sin_cos();
    // A line levelled by crop angle `level_deg` has direction (c, -s) if horizontal and (s, c)
    // if vertical in the lens-corrected image, as CropGeometry::output_to_source rotates by `-angle`.
    let horiz = axis_turn_after(h, c, -s, false);
    let vert = axis_turn_after(h, s, c, true);
    match (horiz, vert) {
        (Some(a), Some(b)) if b.abs() < a.abs() => b,
        (a, b) => a.or(b).unwrap_or(level_deg),
    }
}

/// Parameterized edits and fixed-mode shortcuts share analysis, feedback and one undo record.
fn correct_perspective(s: &mut Session, command: &str, mode: Upright) -> Result<Value> {
    let id = active(s, command)?;
    let (w, h) = crop_dims(s, id);
    let frame_in = constrain_crop_frame(s, id);
    let d = s.develop_of(id).unwrap_or_default();
    let (transform, note, family, instead) = match mode {
        Upright::Off | Upright::Guided => (None, None, "", None),
        m => {
            let src = s.source_now(id, SourceLevel::Preview).map_err(|e| bad(command, e))?;
            let info = s.source_info(id);
            let a = lightcraft_pipeline::upright::analyze_source(&src, &info, &d);
            let family = lightcraft_pipeline::upright::guided_hint(m, &a);
            let instead = lightcraft_pipeline::upright::fallback(m, &a);
            (Some(lightcraft_pipeline::upright::solve(m, &a)), lightcraft_pipeline::upright::shortfall(m, &a), family, instead)
        }
    };
    edit(s, command, "Perspective Correction", |d| {
        let has_correction = match mode {
            Upright::Off => false,
            Upright::Guided => !d.geometry.guides.is_empty(),
            _ => transform.is_some_and(|h| h != Homography::IDENTITY),
        };
        let angle_reset = has_correction && d.geometry.upright != mode && reset_for_perspective(d, w, h);
        d.geometry.upright = mode;
        d.geometry.upright_transform = transform;
        if angle_reset {
            refit_constrained_crop_after_reset(d, frame_in);
        }
        Ok(())
    })?;
    // say why when the mode can't do what it says, instead of nothing happening
    let note = note.map(|why| {
        let what = match mode {
            Upright::Level => "No level correction",
            Upright::Vertical => "No vertical correction",
            Upright::Full => "No full correction",
            _ => "No perspective correction",
        };
        // (and what it did instead, when it fell back to a lesser correction: "nothing" is only said of none)
        let instead = instead.map(|i| format!(" {i}.")).unwrap_or_default();
        format!("{what}: {why}.{instead} Try Guided: draw {family}.")
    });
    Ok(json!({"mode": mode, "transform": transform, "note": note}))
}

macro_rules! perspective_mode {
    ($id:literal, $label:literal, $mode:ident) => {
        cmd!($id, $label, [], None, "{} — apply this perspective correction to the active photo → {mode, transform, note}", has_active, |s, _| {
            correct_perspective(s, $id, Upright::$mode)
        })
    };
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "develop.set",
            "Set Develop Values",
            [],
            None,
            "{control?: controlId, value?: number, values?: {controlId: number}, ids?: [photo], interaction?: number} — see develop.controls; `crop.angle` turns the crop as crop.straighten does (kept if it still fits, else the largest of its aspect inside the photo)",
            has_active,
            |s, p| {
                let mut vals: Vec<(String, f64)> = Vec::new();
                if let (Some(c), Some(v)) = (str_param(p, "control"), p.get("value").and_then(Value::as_f64)) {
                    vals.push((c.to_string(), v));
                }
                if let Some(o) = p.get("values").and_then(Value::as_object) {
                    for (k, v) in o {
                        vals.push((k.clone(), v.as_f64().ok_or_else(|| bad("develop.set", format!("`{k}` must be a number")))?));
                    }
                }
                if vals.is_empty() {
                    return Err(bad("develop.set", "give `control`+`value` or `values`"));
                }
                for (k, _) in &vals {
                    if controls::find(k).is_none() {
                        return Err(bad("develop.set", format!("unknown control `{k}`")));
                    }
                }
                let label = if vals.len() == 1 { controls::find(&vals[0].0).map(|c| c.label).unwrap_or("Edit").to_string() } else { "Edit".into() };
                let angle = vals.iter().any(|(k, _)| k == CROP_ANGLE);
                let apply = |d: &mut DevelopSettings, info: &lightcraft_pipeline::SourceInfo, dims: (f64, f64)| {
                    let before = d.crop.geometry;
                    if vals.iter().any(|(k, _)| k == "wb.temp" || k == "wb.tint") {
                        lightcraft_pipeline::local::normalize_wb(d, info);
                        if d.wb.mode == WbMode::AsShot {
                            d.wb.temp = info.as_shot_temp;
                            d.wb.tint = info.as_shot_tint;
                        }
                    }
                    for (k, v) in &vals {
                        controls::set(d, k, *v);
                        if k == "wb.temp" || k == "wb.tint" {
                            d.wb.mode = WbMode::Custom;
                        }
                    }
                    refit_crop_angle(angle, before, d, dims);
                };
                let control = (vals.len() == 1).then(|| history_control_id(&vals[0].0));
                if let Some(ids) = super::photo_ids(p, "develop.set")? {
                    let single = ids.len() == 1;
                    let ops = ids
                        .iter()
                        .filter_map(|&id| {
                            let d = s.develop_of(id)?;
                            let mut d = (*d).clone();
                            let info = s.source_info(id);
                            apply(&mut d, &info, crop_dims(s, id));
                            let mut op = s.develop_op(id, d, &label)?;
                            if single {
                                s.note_history_control(&mut op, control.clone());
                            }
                            Some(op)
                        })
                        .collect();
                    s.commit(&label, Op::Batch { ops })?;
                    return ok();
                }
                let id = active(s, "develop.set")?;
                let info = s.source_info(id);
                let dims = crop_dims(s, id);
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                apply(&mut d, &info, dims);
                s.names_wb = vals.iter().any(|(k, _)| k.starts_with("wb."));
                s.set_develop_control(id, d, &label, control)?;
                ok()
            }
        ),
        cmd!("develop.adjust", "Nudge Develop Value", [], None, "{control, delta, interaction?: number}", has_active, |s, p| {
            let c = str_param(p, "control").ok_or_else(|| bad("develop.adjust", "missing control"))?.to_string();
            let spec = controls::find(&c).ok_or_else(|| bad("develop.adjust", "unknown control"))?;
            let delta = f64_req(p, "delta", "develop.adjust")?;
            let id = active(s, "develop.adjust")?;
            let (info, dims) = (s.source_info(id), crop_dims(s, id));
            let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
            let before = d.crop.geometry;
            if c == "wb.temp" || c == "wb.tint" {
                lightcraft_pipeline::local::normalize_wb(&mut d, &info);
                if d.wb.mode == WbMode::AsShot {
                    d.wb.temp = info.as_shot_temp;
                    d.wb.tint = info.as_shot_tint;
                }
                d.wb.mode = WbMode::Custom;
            }
            let v = controls::get(&d, &c).unwrap_or(spec.default);
            controls::set(&mut d, &c, v + delta);
            refit_crop_angle(c == CROP_ANGLE, before, &mut d, dims);
            s.names_wb = c.starts_with("wb.");
            s.set_develop_control(id, d, spec.label, Some(history_control_id(&c)))?;
            ok()
        }),
        cmd!("develop.merge", "Apply Settings JSON", [], None, "{settings: partial DevelopSettings JSON, label?}", has_active, |s, p| {
            let partial = p.get("settings").cloned().ok_or_else(|| bad("develop.merge", "missing settings"))?;
            let label = edit_label(p, "develop.merge")?.to_string();
            let id = active(s, "develop.merge")?;
            // the camera rule `develop.profile` keeps: a profile made for another camera than this photo's is refused,
            // naming both cameras (it would render as no profile here)
            // During a drag, fit_profile keeps the current profile and previews the other edits
            // when the partial carries a measured look for another camera.
            if let Some(pid) = partial.get("profile").and_then(|g| g.get("id")).and_then(Value::as_str)
                && !(s.interaction.is_some() && crate::camera_looks::find(pid).is_some())
                && let Some(why) = s.profile_misfit(pid, id)
            {
                return Err(bad("develop.merge", why));
            }
            let info = s.source_info(id);
            let before = s.develop_of(id).unwrap_or_default();
            let mut d = merge_settings_for_photo(&before, &partial, &info).map_err(|e| bad("develop.merge", e.to_string()))?;
            crate::upright_transfer::settle_json(&before, &mut d, &partial);
            if partial.get("infrared").is_some() && d.infrared {
                check_infrared(s, id, &d.profile.id, "develop.merge")?;
            }
            // (a changed balance choice without a measurement of its own measures the scan again)
            super::negative::measure_for_choice(s, id, &before, &mut d, &partial, "develop.merge")?;
            // (a white balance the merge names is asked for, also during a drag: see `edit_naming_wb`)
            s.names_wb = wb_partial_names_a_field(&partial);
            // a partial that names white balance numbers but no mode on a photo already on Auto sets those numbers
            // (Auto keeps its mode and reads them back); a partial that names Auto, or brings it, is the photo's own
            // Auto, worked out by the commit
            let numbers_only = partial.get("wb").and_then(Value::as_object).is_some_and(|w| !w.contains_key("mode"));
            // (a partial that names `masks` puts those in place of the photo's: see `Session::note_masks_merged`)
            let merged_masks = partial.get("masks").is_some().then(|| d.masks.clone());
            if numbers_only && before.wb.mode == WbMode::Auto && super::converts_alike(&before, &d) {
                s.set_develop_with_wb_numbers(id, d, &label)?;
            } else {
                s.set_develop(id, d, &label)?;
            }
            if let Some(after) = merged_masks {
                s.note_masks_merged(id, &before.masks, &after);
            }
            ok()
        }),
        cmd!("develop.reset", "Reset Edits", ["Photo"], Some("Cmd+Shift+R"), "{ids?}", has_selection, |s, p| {
            let ids = s.targets(p)?;
            let ops = ids
                .iter()
                .filter_map(|id| s.develop_of(*id).map(|d| (*id, d)))
                .filter_map(|(id, _d)| {
                    // back to the photo's import defaults when a default preset gave it its look
                    let look = s.catalog.photo(id).and_then(|p| p.import_look.clone());
                    let fresh = match look {
                        Some(l) => (*l).clone(),
                        None => {
                            // the photo's built-in defaults (raws: capture sharpening and colour noise
                            // reduction, embedded lens corrections), as at import, with the white balance
                            // of its current as-shot reference
                            let info = s.source_info(id);
                            let defaults = s.catalog.photo(id).map(|p| p.camera_defaults()).unwrap_or_default();
                            let mut fresh = DevelopSettings {
                                wb: lightcraft_develop::WhiteBalance {
                                    mode: WbMode::AsShot,
                                    temp: info.as_shot_temp,
                                    tint: info.as_shot_tint,
                                    ..Default::default()
                                },
                                ..defaults
                            };
                            lightcraft_pipeline::local::normalize_wb(&mut fresh, &info);
                            fresh
                        }
                    };
                    // a fresh start renders with the current process (a section or slider reset doesn't change it)
                    s.develop_op_supplied(id, DevelopSettings { process: ProcessVersion::LATEST, ..fresh }, "Reset", crate::Supplied::ALL)
                })
                .collect();
            // (an import look brings its own white balance, Auto numbers worked out on this photo: they are kept as they are)
            s.commit_keeping_wb("Reset", Op::Batch { ops })?;
            ok()
        }),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "develop.updateProcess",
                "Update to Current Process",
                ["Photo"],
                None,
                "{ids?}: moves the target photos (`ids`, else the selection) that are on an older rendering process to the current one, as one undo step (their look can change; the sliders keep their values; see docs/process-versions.md). Enabled while a selected photo is on an older process; named photos are checked themselves (each must exist, one must be on an older process) → {changed, process}",
                has_outdated_process,
                |s, p| {
                    const C: &str = "develop.updateProcess";
                    const LABEL: &str = "Update to Current Process";
                    let targets = match named_photos(s, p, C)? {
                        Some(ids) if !ids.iter().any(|id| outdated(s, *id)) => return Err(crate::EngineError::Disabled(C.into(), already_current())),
                        Some(ids) => ids,
                        None => s.targets(p)?,
                    };
                    let ops: Vec<Op> = targets
                        .into_iter()
                        .filter_map(|id| s.develop_of(id).map(|d| (id, d)))
                        .filter(|(_, d)| d.process.is_outdated())
                        .filter_map(|(id, d)| s.develop_op(id, DevelopSettings { process: ProcessVersion::LATEST, ..(*d).clone() }, LABEL))
                        .collect();
                    let n = ops.len();
                    if n > 0 {
                        s.commit(LABEL, Op::Batch { ops })?;
                    }
                    Ok(json!({"changed": n, "process": ProcessVersion::LATEST}))
                }
            )
        },
        cmd!(
            "develop.resetSection",
            "Reset Section",
            [],
            None,
            "{section: profile|light|curve|color|mixer|grading|effects|vignette|grain|detail|optics|geometry|lensBlur, interaction?: number}",
            has_active,
            |s, p| {
                let sec = section_param(p, "develop.resetSection")?;
                edit_if_changed(s, "develop.resetSection", &format!("Reset {}", sec.label()), sec == Section::Color, false, |d| {
                    d.reset_section(sec);
                    Ok(())
                })
            }
        ),
        cmd!("develop.resetControl", "Reset Control", [], None, "{control, interaction?: number}", has_active, |s, p| {
            let c = str_param(p, "control").ok_or_else(|| bad("develop.resetControl", "missing control"))?.to_string();
            let spec = controls::find(&c).ok_or_else(|| bad("develop.resetControl", "unknown control"))?;
            let dims = crop_dims(s, active(s, "develop.resetControl")?);
            // (a white balance control reset on a photo on Auto sets its number and keeps the mode: the numbers are stored as
            // they are, not worked out on the photo again)
            let wb = c.starts_with("wb.");
            edit_if_changed(s, "develop.resetControl", spec.label, wb, wb, |d| {
                let before = d.crop.geometry;
                controls::set(d, &c, spec.default);
                refit_crop_angle(c == CROP_ANGLE, before, d, dims);
                Ok(())
            })
        }),
        cmd!(
            "lensBlur.brushStroke",
            "Lens Blur Brush Stroke",
            [],
            None,
            "{mode: \"focus\"|\"blur\", points: [[x,y],…] normalized, size?: fraction of long edge (0.03), feather?: 0..100, flow?: 1..100, amount?: 1..100 (how far the stroke refines), erase?: bool, autoMask?: bool, pressure?: [p,…] 0..1 per point, interaction?: number} — Lens Blur Brush Refinement: Focus strokes stay sharp, Blur strokes are blurred",
            has_active,
            |s, p| {
                const C: &str = "lensBlur.brushStroke";
                let focus = match str_param(p, "mode") {
                    Some("focus") => true,
                    Some("blur") => false,
                    _ => return Err(bad(C, "`mode` must be \"focus\" or \"blur\"")),
                };
                let points: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad(C, "missing points"))?
                    .iter()
                    .filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?)))
                    .filter(|q| q.x.is_finite() && q.y.is_finite())
                    .collect();
                if points.is_empty() {
                    return Err(bad(C, "a stroke needs at least one point"));
                }
                let d = lightcraft_develop::BrushStroke::default();
                let num = |key: &str, def: f64, lo: f64, hi: f64| {
                    let v = f64_or(p, key, def);
                    if v.is_finite() { v.clamp(lo, hi) } else { def }
                };
                let stroke = lightcraft_develop::BrushStroke {
                    pressure: super::masks::pressure_list(p.get("pressure"), points.len())?,
                    points,
                    size: num("size", d.size, 0.001, 0.5),
                    feather: num("feather", d.feather, 0.0, 100.0),
                    flow: num("flow", d.flow, 1.0, 100.0),
                    density: num("amount", d.density, 1.0, 100.0),
                    erase: bool_or(p, "erase", false),
                    auto_mask: bool_or(p, "autoMask", false),
                };
                edit(s, C, if focus { "Lens Blur Focus Brush" } else { "Lens Blur Blur Brush" }, |d| {
                    let strokes = if focus { &mut d.lens_blur.focus_strokes } else { &mut d.lens_blur.blur_strokes };
                    if strokes.len() >= MAX_LENS_BLUR_STROKES {
                        return Err(bad(C, format!("at most {MAX_LENS_BLUR_STROKES} strokes per brush: Reset the brush first")));
                    }
                    strokes.push(stroke);
                    Ok(())
                })
            }
        ),
        cmd!(
            "lensBlur.findSubject",
            "Find Subject",
            [],
            None,
            "{} — selects the photo's subject with an Object mask (SAM 3) clicked where the camera focused, when the file records it, else at the likeliest subject; Lens Blur is switched on and keeps that mask in focus → {mask, point: [x,y], from: \"camera\"|\"photo\", pending?, activeMask, appliedMasks, maxMasks} (the last three as mask.add)",
            has_active,
            |s, _| {
                const C: &str = "lensBlur.findSubject";
                let id = active(s, C)?;
                let (point, from) = subject_point(s, id, C)?;
                // an Object waiting for the subject (the photo is analyzed meanwhile); the
                // segmenter fills it with the people / animals the focus falls on, or the object
                // at the point
                let mut out = s.execute("mask.add", &json!({"kind": "object", "name": "Lens Blur Subject"}))?;
                let mask = out
                    .get("activeMask")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| bad(C, "the subject mask was not created"))?;
                let focus = (from == "camera").then_some(point);
                if let Err(e) = s.segment_subject_later(id, mask, 0, point, focus, None) {
                    // nothing half-made: the empty mask goes again
                    let _ = s.execute("edit.undo", &json!({}));
                    return Err(crate::EngineError::Other(e));
                }
                out["pending"] = json!(s.segmenter.background);
                edit(s, C, "Lens Blur Subject", |d| {
                    // a mask that only says what is in focus: no adjustments of its own
                    if let Some(m) = d.masks.iter_mut().find(|m| m.id == mask) {
                        m.adjust = lightcraft_develop::LocalAdjustments::default();
                    }
                    let b = &mut d.lens_blur;
                    b.enabled = true;
                    if b.amount <= 0.0 || !b.amount.is_finite() {
                        b.amount = 50.0;
                    }
                    b.focus_mask = Some(mask);
                    d.set_section_enabled("lensBlur", true);
                    Ok(())
                })?;
                if let Some(o) = out.as_object_mut() {
                    o.insert("mask".into(), json!(mask));
                    o.insert("point".into(), json!([point.x, point.y]));
                    o.insert("from".into(), json!(from));
                }
                Ok(out)
            }
        ),
        cmd!(
            "lensBlur.brushReset",
            "Reset Lens Blur Brush",
            [],
            None,
            "{mode?: \"focus\"|\"blur\", interaction?: number} — removes that brush's strokes (both brushes without `mode`)",
            has_active,
            |s, p| {
                const C: &str = "lensBlur.brushReset";
                let (focus, blur) = match str_param(p, "mode") {
                    None => (true, true),
                    Some("focus") => (true, false),
                    Some("blur") => (false, true),
                    Some(_) => return Err(bad(C, "`mode` must be \"focus\" or \"blur\"")),
                };
                edit(s, C, "Reset Lens Blur Brush", |d| {
                    if focus {
                        d.lens_blur.focus_strokes.clear();
                    }
                    if blur {
                        d.lens_blur.blur_strokes.clear();
                    }
                    Ok(())
                })
            }
        ),
        cmd!(
            "lensBlur.bokeh",
            "Lens Blur Bokeh",
            [],
            None,
            "{bokeh: \"circle\"|\"bubble\"|\"blades5\"|\"ring\"|\"catEye\"} — the shape out-of-focus highlights take",
            has_active,
            |s, p| {
                const C: &str = "lensBlur.bokeh";
                let name = str_param(p, "bokeh").ok_or_else(|| bad(C, "missing bokeh"))?;
                let bokeh = lightcraft_develop::Bokeh::ALL
                    .into_iter()
                    .find(|b| serde_json::to_value(b).is_ok_and(|v| v == name))
                    .ok_or_else(|| bad(C, "`bokeh` must be \"circle\", \"bubble\", \"blades5\", \"ring\" or \"catEye\""))?;
                edit(s, C, "Lens Blur Bokeh", |d| {
                    d.lens_blur.bokeh = bokeh;
                    Ok(())
                })
            }
        ),
        cmd!("develop.sectionEnabled", "Toggle Section", [], None, "{section: string, enabled: bool, interaction?: number}", has_active, |s, p| {
            let sec = str_param(p, "section").ok_or_else(|| bad("develop.sectionEnabled", "missing section"))?.to_string();
            let on = bool_or(p, "enabled", true);
            edit_if_changed(s, "develop.sectionEnabled", "Toggle Section", false, false, |d| {
                if d.section_enabled(&sec) != on {
                    d.set_section_enabled(&sec, on);
                }
                Ok(())
            })
        }),
        cmd!(
            "develop.autoBwMix",
            "Auto B&W Mix",
            [],
            None,
            "{} — sets the black & white mix from the photo's colours (and switches to B&W)",
            has_active,
            |s, _| {
                let id = active(s, "develop.autoBwMix")?;
                let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad("develop.autoBwMix", e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let m = lightcraft_pipeline::auto::auto_bw_mix(&lightcraft_pipeline::negative::positive(&src, &d), &info, &d);
                edit(s, "develop.autoBwMix", "Auto B&W Mix", |d| {
                    d.treatment = Treatment::Bw;
                    let b = &mut d.bw_mix;
                    [b.red, b.orange, b.yellow, b.green, b.aqua, b.blue, b.purple, b.magenta] = m;
                    Ok(())
                })?;
                Ok(json!({"mix": m}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!("develop.auto", "Auto Settings", ["Photo"], Some("Shift+A"), "{ids?}", has_selection, |s, p| {
                const C: &str = "develop.auto";
                let ids = s.targets(p)?;
                if ids.is_empty() {
                    return Err(bad(C, "`ids` names no photos"));
                }
                // a wrong id is a bad request, unlike a photo that can't be read just now
                if let Some(id) = ids.iter().find(|id| s.catalog.photo(**id).is_none()) {
                    return Err(bad(C, format!("no such photo: {}", id.0)));
                }
                let mut first: Option<Value> = None;
                let mut ops: Vec<Op> = Vec::new();
                let mut failed = None;
                for id in ids {
                    // a photo that can't be read (offline, no decoder) is left out, not the whole selection
                    let src = match s.source_now(id, SourceLevel::Thumb) {
                        Ok(src) => src,
                        Err(e) => {
                            failed.get_or_insert(e);
                            continue;
                        }
                    };
                    let info = s.source_info(id);
                    let d = s.develop_of(id).unwrap_or_default();
                    let a = lightcraft_pipeline::auto::auto_tone(&lightcraft_pipeline::negative::positive(&src, &d), &info, &d);
                    if first.is_none() {
                        first = Some(serde_json::to_value(a).unwrap_or_default());
                    }
                    let mut nd = (*d).clone();
                    nd.light.exposure = a.exposure;
                    nd.light.contrast = a.contrast;
                    nd.light.highlights = a.highlights;
                    nd.light.shadows = a.shadows;
                    nd.light.whites = a.whites;
                    nd.light.blacks = a.blacks;
                    nd.color.vibrance = a.vibrance;
                    nd.color.saturation = a.saturation;
                    if let Some(op) = s.develop_op(id, nd, "Auto") {
                        ops.push(op);
                    }
                }
                if let (None, Some(e)) = (&first, failed) {
                    return Err(bad(C, e));
                }
                if !ops.is_empty() {
                    s.commit("Auto", Op::Batch { ops })?;
                }
                Ok(first.unwrap_or_default())
            })
        },
        // (a call that names its photos needs no selection: they are checked by the command itself)
        CommandSpec {
            explicit_targets: true,
            ..cmd!("develop.autoFix", "Auto Fix", ["Photo"], Some("Alt+Shift+A"), "{ids?}", has_selection, |s, p| {
                // Auto Settings plus the colour cast, in one undo step (#4856)
                const C: &str = "develop.autoFix";
                let ids = s.targets(p)?;
                if let Some(id) = ids.iter().find(|id| s.catalog.photo(**id).is_none()) {
                    return Err(bad(C, format!("no such photo: {}", id.0)));
                }
                let mut ops: Vec<Op> = Vec::new();
                let (mut fixed, mut failed, mut skipped) = (0usize, None, 0usize);
                for id in ids {
                    // a photo that can't be read (offline, no decoder) is left out, not the whole selection
                    let src = match s.source_now(id, SourceLevel::Thumb) {
                        Ok(src) => src,
                        Err(e) => {
                            failed.get_or_insert(e);
                            skipped += 1;
                            continue;
                        }
                    };
                    let info = s.source_info(id);
                    let d = s.develop_of(id).unwrap_or_default();
                    let nd = lightcraft_pipeline::auto::auto_fix(&src, &info, &d);
                    fixed += 1;
                    if let Some(op) = s.develop_op(id, nd, "Auto Fix") {
                        ops.push(op);
                    }
                }
                if let (0, Some(e)) = (fixed, failed) {
                    return Err(bad(C, e));
                }
                if !ops.is_empty() {
                    s.commit("Auto Fix", Op::Batch { ops })?;
                }
                Ok(json!({"fixed": fixed, "skipped": skipped}))
            })
        },
        cmd!(
            "develop.wb",
            "White Balance",
            [],
            None,
            "{mode: asShot|auto|daylight|cloudy|shade|tungsten|fluorescent|flash|custom, temp?, tint?, interaction?: number}",
            has_active,
            |s, p| {
                let mode: WbMode =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("custom"))).map_err(|e| bad("develop.wb", e.to_string()))?;
                let id = active(s, "develop.wb")?;
                // (the pixels first: reading the photo again can change its facts)
                let src = match mode {
                    WbMode::Auto => Some(s.source_now(id, SourceLevel::Thumb).map_err(|e| bad("develop.wb", e))?),
                    _ => None,
                };
                let info = s.source_info(id);
                let (mut t, mut tint) = match (mode, src) {
                    (WbMode::AsShot, _) => (info.as_shot_temp, info.as_shot_tint),
                    (_, Some(src)) => {
                        let d = s.develop_of(id).unwrap_or_default();
                        lightcraft_pipeline::auto::auto_wb(&lightcraft_pipeline::negative::positive(&src, &d), &info)
                    }
                    (m, None) => m
                        .preset()
                        .map(|(t, ti)| {
                            // presets are Kelvin on raws with that scale, relative to daylight (6500 K = as shot) elsewhere
                            if info.raw && !info.relative_wb { (t, ti) } else { (6500.0 * t / 5500.0, ti) }
                        })
                        .unwrap_or((info.as_shot_temp, info.as_shot_tint)),
                };
                // (clamped here, so the values returned are the ones stored)
                t = f64_or(p, "temp", t).clamp(2000.0, 50000.0);
                tint = f64_or(p, "tint", tint).clamp(-150.0, 150.0);
                // The resolved temperature/tint is stored, so rendering never depends on the mode; the
                // mode is kept for the UI's WB dropdown.
                // (Auto was worked out above, on the photo as it is now: stored as it is, not worked out again)
                edit_naming_wb_as(s, "develop.wb", "White Balance", true, mode == WbMode::Auto, |d| {
                    lightcraft_pipeline::local::normalize_wb(d, &info);
                    d.wb.mode = mode;
                    d.wb.temp = t;
                    d.wb.tint = tint;
                    Ok(())
                })?;
                Ok(json!({"temp": t, "tint": tint}))
            }
        ),
        cmd!(
            "develop.wbPick",
            "White Balance Selector",
            [],
            Some("W"),
            "{x, y, size?} normalized image coords (0..1) of a neutral point; size: the side of the sampled square in pixels of a 2560 px source, odd, 5..101 (default 25)",
            has_active,
            |s, p| {
                let (x, y) = (f64_req(p, "x", "develop.wbPick")?, f64_req(p, "y", "develop.wbPick")?);
                // (checked before the photo is read: a refused size changes nothing)
                let size = size_param(p, "develop.wbPick")?;
                let id = active(s, "develop.wbPick")?;
                let (src, info) = s.wb_source_now(id, true).map_err(|e| bad("develop.wbPick", e))?;
                let d = s.develop_of(id).unwrap_or_default();
                let positive = lightcraft_pipeline::negative::pixel_converter(&d);
                let side = wb_sample::actual_side(size, src.width.max(src.height));
                let patch = lightcraft_raster::Rgb32f::filled(4, 4, wb_sample::sample_point_with(&src, d.orientation, x, y, side, positive));
                let (t, tint) = lightcraft_pipeline::auto::auto_wb(&patch, &info);
                edit_naming_wb(s, "develop.wbPick", "White Balance", true, |d| {
                    lightcraft_pipeline::local::normalize_wb(d, &info);
                    d.wb.mode = WbMode::Custom;
                    d.wb.temp = t;
                    d.wb.tint = tint;
                    Ok(())
                })?;
                Ok(json!({"temp": t, "tint": tint}))
            }
        ),
        cmd!(
            read "develop.wbSample",
            "White Balance Sample",
            [],
            None,
            "Params: {x, y, size?} normalized image coords (0..1); size as develop.wbPick's (odd, 5..101, default 25, pixels of a 2560 px source). Returns: {size: the side of the square actually read, in the source's pixels; rgb: [r, g, b] in percent 0..100}. The mean of the pixels develop.wbPick would sample there, with the photo's current white balance applied, in sRGB: a spot that already looks neutral reads equal numbers. No exposure or tone is applied, so these are not the numbers of the rendered photo. Changes nothing",
            has_active,
            |s, p| {
                let (x, y) = (f64_req(p, "x", "develop.wbSample")?, f64_req(p, "y", "develop.wbSample")?);
                let size = size_param(p, "develop.wbSample")?;
                let id = active(s, "develop.wbSample")?;
                let reading = s.wb_reading_now(id, x, y, size).map_err(|e| bad("develop.wbSample", e))?;
                Ok(json!({"size": reading.size, "rgb": reading.rgb}))
            }
        ),
        cmd!(
            "develop.mixerNeutralPick",
            "Channel Mixer Neutral",
            [],
            None,
            "Params: {x, y} normalized image coords (0..1) of a spot that should be neutral (white or grey). Returns: {scaled: the factor (0..1] the new mixer was scaled down by to fit the ±200 % sliders, 1 when it fit; darker: the stops the photo came out darker by because of that scaling, log2(1/scaled), 0 when none; mixer: the new mixer as {red, green, blue} rows of {red, green, blue} percentages}. Notes: the mixer and switching the section on (when its eye was off) are one undo step; Exposure is never changed; the white balance is read as the render does (Color's eye off means its defaults); a mask's local temperature/tint is not modelled, as the mixer is global; the spot keeps the brightness it has with no mix (through Calibration, before its shadow tint), whatever mix the pick starts from, so picking the same spot again changes nothing; refused (bad params) when the spot or the mixer can't be made neutral",
            has_active,
            |s, p| {
                let (x, y) = (f64_req(p, "x", "develop.mixerNeutralPick")?, f64_req(p, "y", "develop.mixerNeutralPick")?);
                let id = active(s, "develop.mixerNeutralPick")?;
                // a source that cannot be loaded is an operational failure, not a bad parameter: the
                // picker's UI shows this message itself and saves its "can't be made neutral" advice
                // for the maths' refusal (a BadParams answer)
                let src = s.source_now(id, SourceLevel::Thumb).map_err(crate::EngineError::Other)?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                // The colour at the mixer's input: the sample with the white balance the photo
                // actually renders applied — read through `effective()`, because with the Color
                // section's eye off the render resets the stored white balance to the defaults, and
                // a pick computed on the stored one would neutralize for a look the photo doesn't
                // have. The mixer is global, so a mask's local temperature/tint is deliberately not
                // modelled here: the pick neutralizes for the photo as a whole, not per masked
                // region. The channel mixer itself keeps its own eye (below): `effective()` never
                // resets it.
                // a converted negative is picked on its positive, as the render shows it
                // (always the 5×5 of the thumbnail-level source)
                let sample = wb_sample::sample_point_with(&src, d.orientation, x, y, 5, lightcraft_pipeline::negative::pixel_converter(&d));
                let c = lightcraft_pipeline::local::wb_matrix_for(&info, &d.effective()).map_or(sample, |m| {
                    [
                        m[0][0] * sample[0] + m[0][1] * sample[1] + m[0][2] * sample[2],
                        m[1][0] * sample[0] + m[1][1] * sample[1] + m[1][2] * sample[2],
                        m[2][0] * sample[0] + m[2][1] * sample[1] + m[2][2] * sample[2],
                    ]
                });
                // The pick means the mixer, even with its section's eye off: instead of computing from
                // the identity (nine values the render would never show), the same undo step switches
                // the section on and the pick computes from the stored mixer — the one that will
                // render once the section is on.
                let section_off = !d.section_enabled("channelMixer");
                let current = d.channel_mixer;
                // the calibration the render will apply after the mixer (the pick keeps the mixer
                // neutral through it: it is white-preserving), gated by its own section's eye; the
                // spot comes out at its own brightness with no mix, through the calibration, so the
                // result doesn't depend on the mix the pick starts from (testers of the PR: aiming
                // for the mixed brightness blew infrared photos out). The calibration's shadow tint
                // comes after the colour matrix and touches only dark tones; it is not modelled, so
                // a dark spot with a shadow tint set may keep a little of it.
                let calib = if d.section_enabled("calibration") {
                    lightcraft_pipeline::colorops::calibration_matrix(&d.calibration).map(|m| m.map(|r| r.map(f64::from)))
                } else {
                    None
                };
                let (mixer, scaled) = lightcraft_pipeline::colorops::mixer_neutral(&current, c.map(f64::from), calib)
                    .map_err(|e| bad("develop.mixerNeutralPick", e))?;
                // A mixer scaled down to fit the ±200 % sliders is a gain lost: the photo comes out
                // darker by log2(1/scaled) stops, and the result says so (`darker`) for the picker's
                // message. Exposure is left alone. Testers of the PR found that raising Exposure to
                // make up for it piled up: the next pick can't tell the Exposure an earlier pick
                // added from the photographer's own, so picking the same spot again, or after
                // another mix, added the raise again each time.
                edit(s, "develop.mixerNeutralPick", "Channel Mixer Neutral", |d| {
                    if section_off {
                        d.set_section_enabled("channelMixer", true);
                    }
                    d.channel_mixer = mixer;
                    Ok(())
                })?;
                Ok(json!({
                    "scaled": scaled,
                    "darker": if scaled < 1.0 { -scaled.log2() } else { 0.0 },
                    "mixer": mixer,
                }))
            }
        ),
        cmd!(
            "develop.mixerSwapRB",
            "Swap Red and Blue",
            [],
            None,
            "{} (no parameters) → {mixer: the new mixer as {red, green, blue} rows of {red, green, blue} percentages} — swaps the mixer's red and blue output rows (the infrared swap; twice is the identity); with the section's eye off it switches the section on in the same step",
            has_active,
            |s, _| {
                edit(s, "develop.mixerSwapRB", "Swap Red and Blue", |d| {
                    // like the pick: a swap the render ignores (the section's eye off) would look
                    // like a dead button, so the same undo step switches the section on
                    if !d.section_enabled("channelMixer") {
                        d.set_section_enabled("channelMixer", true);
                    }
                    std::mem::swap(&mut d.channel_mixer.red, &mut d.channel_mixer.blue);
                    Ok(())
                })?;
                let d = s.develop_of(active(s, "develop.mixerSwapRB")?).unwrap_or_default();
                Ok(json!({"mixer": d.channel_mixer}))
            }
        ),
        cmd!(
            "develop.treatment",
            "Black & White",
            ["Photo"],
            Some("V"),
            "{bw?: bool, interaction?: number} (toggles when omitted)",
            has_active,
            |s, p| {
                edit(s, "develop.treatment", "Treatment", |d| {
                    let bw = p.get("bw").and_then(Value::as_bool).unwrap_or(d.treatment != Treatment::Bw);
                    d.treatment = if bw { Treatment::Bw } else { Treatment::Color };
                    Ok(())
                })
            }
        ),
        cmd!(
            "develop.infrared",
            "Infrared camera look",
            [],
            None,
            "{enabled: bool} — let the active RAW's embedded preview guide infrared colour, even when it mixes channels or tints grey. Requires a fitted camera look. A poor fit can still be rejected. Does not Auto Sync.",
            has_active,
            |s, p| {
                let command = "develop.infrared";
                let id = active(s, command)?;
                let enabled = p.get("enabled").and_then(Value::as_bool).ok_or_else(|| bad(command, "expected a boolean enabled"))?;
                let current = s.develop_of(id).ok_or_else(|| bad(command, "no photo"))?;
                if enabled {
                    check_infrared(s, id, &current.profile.id, command)?;
                }
                if current.infrared == enabled {
                    return ok();
                }
                edit(s, command, "Infrared camera look", |d| {
                    d.infrared = enabled;
                    Ok(())
                })
            }
        ),
        cmd!(
            "develop.profile",
            "Set Profile",
            [],
            None,
            "{id: profile id (see profiles.list), amount?: 0..200, interaction?: number}",
            has_active,
            |s, p| {
                let id = str_param(p, "id").ok_or_else(|| bad("develop.profile", "missing id"))?.to_string();
                if s.profile_info(&id).is_none() {
                    return Err(bad("develop.profile", format!("unknown profile `{id}`")));
                }
                // an imported camera profile whose file is missing or damaged (choosing it would develop with the
                // file's own colour without saying so), or an imported LUT that couldn't be loaded (the photo would
                // render with no profile)
                if s.profile_is_missing(&id) {
                    let kind = if crate::cmd::dcp_profiles::is_dcp_id(&id) { "camera" } else { "LUT" };
                    return Err(bad("develop.profile", format!("{kind} profile `{id}` can't be used: its file is missing or damaged")));
                }
                // a profile made for one camera (`crs:CameraModelRestriction`) is for that camera's photos only: on
                // another, it would render as no profile
                if let Some(why) = s.profile_misfit(&id, active(s, "develop.profile")?) {
                    return Err(bad("develop.profile", why));
                }
                edit(s, "develop.profile", "Profile", |d| {
                    d.profile.id = id.clone();
                    d.profile.amount = f64_or(p, "amount", d.profile.amount).clamp(0.0, 200.0);
                    Ok(())
                })?;
                s.note_profile_used(&id);
                ok()
            }
        ),
        cmd!("profile.favorite", "Favorite Profile", [], None, "{id, favorite?: bool} (toggles when omitted)", always, |s, p| {
            let id = str_param(p, "id").ok_or_else(|| bad("profile.favorite", "missing id"))?.to_string();
            if s.profile_info(&id).is_none() {
                return Err(bad("profile.favorite", format!("unknown profile `{id}`")));
            }
            let on = s.profile_favorites.contains(&id);
            let want = bool_or(p, "favorite", !on);
            if want && !on {
                s.profile_favorites.push(id);
            } else if !want {
                s.profile_favorites.retain(|f| *f != id);
            }
            Ok(json!({"favorite": want}))
        }),
        cmd!(
            "develop.curve",
            "Set Point Curve",
            [],
            None,
            "{channel: master|red|green|blue, points: [[x,y],...] in 0..1 (a point that is not exactly two numbers refuses the whole request), mask?: id (that mask's local Curve instead of the Tone Curve), interaction?: number}",
            has_active,
            |s, p| {
                let ch = str_param(p, "channel").unwrap_or("master").to_string();
                let mask = super::curves::mask_param(p, "develop.curve")?;
                // every point is [x, y] (finite numbers, clamped to 0..1): one that isn't refuses the whole
                // request, so it never replaces a curve with what is left of it
                let mut pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("develop.curve", "missing points"))?
                    .iter()
                    .enumerate()
                    .map(|(i, q)| {
                        let xy = q.as_array().filter(|a| a.len() == 2).and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)));
                        match xy {
                            Some((x, y)) if x.is_finite() && y.is_finite() => Ok(Point::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))),
                            _ => Err(bad("develop.curve", format!("point {i} is not [x, y] with two numbers: {q}"))),
                        }
                    })
                    .collect::<Result<_>>()?;
                // stored in the order the curve runs, as the editor draws and drags them
                pts.sort_by(|a, b| a.x.total_cmp(&b.x));
                if let Some(m) = mask {
                    return edit(s, "develop.curve", "Mask Curve", |d| {
                        let c = super::curves::mask_curve_mut(d, m, "develop.curve")?;
                        *c.channel_mut(&ch).ok_or_else(|| bad("develop.curve", format!("unknown channel `{ch}`")))? = pts;
                        Ok(())
                    });
                }
                edit(s, "develop.curve", "Tone Curve", |d| {
                    match ch.as_str() {
                        "master" | "rgb" => d.curve.master = pts,
                        "red" => d.curve.red = pts,
                        "green" => d.curve.green = pts,
                        "blue" => d.curve.blue = pts,
                        other => return Err(bad("develop.curve", format!("unknown channel `{other}`"))),
                    }
                    Ok(())
                })
            }
        ),
        // ---- crop & rotate
        cmd!(
            read "crop.suggest",
            "Suggest Crops",
            [],
            None,
            "{aspect?: [width, height] (default: current crop), maxTrim?: fraction 0..0.8 (default: 0.45)} → {suggestions: [{rect, kept, suggestionFor}], applyCommand, faces, reason?}. Pass a complete suggestion to crop.applySuggestion.",
            has_active,
            |s, p| {
                const CMD: &str = "crop.suggest";
                let id = active(s, CMD)?;
                let aspect = match p.get("aspect") {
                    None => None,
                    Some(v) => {
                        let [x, y]: [f64; 2] = serde_json::from_value(v.clone()).map_err(|_| bad(CMD, "aspect needs [width, height]"))?;
                        aspect_tuple(CMD, x, y)?;
                        Some(x/y)
                    }
                };
                let limit = match p.get("maxTrim") {
                    None => crate::crop_suggest::DEFAULT_MAX_TRIM,
                    Some(v) => v.as_f64().ok_or_else(|| bad(CMD, "maxTrim needs a number"))?,
                };
                let job = crate::crop_suggest::Job::prepare(s, id, aspect, limit).map_err(|e| bad(CMD,e))?;
                let result = job.run().map_err(crate::EngineError::Other)?;
                Ok(json!({"suggestions": result.choices, "applyCommand":"crop.applySuggestion", "faces":result.faces, "reason":result.reason}))
            }
        ),
        // A backend predating suggestions rejects this command. Its crop.set
        // would silently ignore an unknown target and edit the active photo.
        cmd!(
            "crop.applySuggestion",
            "Apply Crop Suggestion",
            [],
            None,
            "{rect, suggestionFor, kept?, initialAspect?: [width, height]} from crop.suggest. Applies to a single photo. An optional initial aspect locks a previously untouched crop.",
            has_active,
            |s, p| {
                if p.get("suggestionFor").is_none() {
                    return Err(bad("crop.applySuggestion", "a complete suggestion from crop.suggest is required"));
                }
                s.execute("crop.set", p)
            }
        ),
        cmd!(
            "crop.set",
            "Set Crop",
            [],
            None,
            "{rect?: [x0,y0,x1,y1] normalized in the straightened frame, suggestionFor?: {photo, edit} from crop.suggest, angle?: degrees, interaction?: number}",
            has_active,
            |s, p| {
                let id = active(s, "crop.set")?;
                let initial_lock = match p.get("suggestionFor") {
                    Some(guard) => suggestion_lock(s, id, p, guard)?,
                    None => None,
                };
                let (w, h) = crop_dims(s, id);
                // the smallest crop a drag of the crop tool can make: below it an export comes out 1×1 (#1952)
                let min_side = MIN_CROP_FRACTION * w.min(h) * (1.0 - 1e-9);
                let too_small = |r: Rect| {
                    (r.width() * w < min_side || r.height() * h < min_side).then(|| {
                        bad("crop.set", format!("rect is smaller than the smallest crop ({} % of the shorter side)", MIN_CROP_FRACTION * 100.0))
                    })
                };
                edit(s, "crop.set", "Crop", |d| {
                    if let Some(lock) = initial_lock
                        && d.crop == lightcraft_develop::Crop::default()
                    {
                        set_aspect(d, w, h, Some(lock), Turn::LikeCrop);
                    }
                    let explicit = p.get("rect").and_then(Value::as_array);
                    if let Some(a) = explicit {
                        let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
                        if v.len() != 4 {
                            return Err(bad("crop.set", "rect needs 4 numbers"));
                        }
                        let r = Rect::new(v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3]));
                        if let Some(e) = too_small(r) {
                            return Err(e);
                        }
                        d.crop.geometry.rect = r;
                    }
                    let angle = p.get("angle").and_then(Value::as_f64).map(|a| a.clamp(-45.0, 45.0));
                    d.crop.geometry = match (p.get("rect"), angle) {
                        // a new angle alone turns the crop as Straighten does (issue #742)
                        (None, Some(a)) => d.crop.geometry.with_angle(a, w, h),
                        (_, a) => CropGeometry { angle: a.unwrap_or(d.crop.geometry.angle), ..d.crop.geometry }.constrained(w, h),
                    };
                    // a rect far larger than the photo is shrunk to fit it, and can come out a sliver
                    if explicit.is_some()
                        && let Some(e) = too_small(d.crop.geometry.rect)
                    {
                        return Err(e);
                    }
                    Ok(())
                })
            }
        ),
        cmd!(
            "crop.drag",
            "Drag Crop Handle",
            [],
            None,
            "{handle: topLeft|topRight|bottomRight|bottomLeft|top|right|bottom|left|move | 0..8, from: [x,y], to: [x,y] (normalized, straightened frame), start?: [x0,y0,x1,y1] (default: the current crop), keepRatio?: bool (default false), interaction?: number} — drags a crop handle; stops at the image edge, keeps the opposite edges, honours the aspect lock; keepRatio holds the frame's current proportions for this drag even with the lock off (the UI sends it while Shift is held)",
            has_active,
            |s, p| {
                let id = active(s, "crop.drag")?;
                let (w, h) = crop_dims(s, id);
                let handle = match p.get("handle") {
                    Some(Value::String(n)) => CropHandle::from_name(n),
                    Some(v) => v.as_u64().and_then(|i| u8::try_from(i).ok()).and_then(CropHandle::from_index),
                    None => None,
                }
                .ok_or_else(|| bad("crop.drag", "unknown handle"))?;
                let point = |k: &str| -> Result<Point> {
                    match numbers(p.get(k)).as_deref() {
                        Some([x, y]) if x.is_finite() && y.is_finite() => Ok(Point::new(*x, *y)),
                        _ => Err(bad("crop.drag", format!("`{k}` needs [x, y]"))),
                    }
                };
                let (from, to) = (point("from")?, point("to")?);
                let given = match (p.get("start"), numbers(p.get("start")).as_deref()) {
                    (None | Some(Value::Null), _) => None,
                    (_, Some(&[x0, y0, x1, y1])) if [x0, y0, x1, y1].iter().all(|v| v.is_finite()) => {
                        Some(Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
                    }
                    _ => return Err(bad("crop.drag", "`start` needs 4 numbers")),
                };
                let keep_ratio = bool_or(p, "keepRatio", false);
                edit(s, "crop.drag", "Crop", |d| {
                    let start = CropGeometry { rect: given.unwrap_or(d.crop.geometry.rect), angle: d.crop.geometry.angle };
                    // A locked crop keeps the shape it has: the lock stores a width:height tuple whose
                    // orientation is reinterpreted per image, so the frame itself is the truth.
                    // `keepRatio` (Shift held) asks for the same thing for one drag without touching the lock.
                    let ratio = (d.crop.aspect.is_some() || keep_ratio).then(|| start.rect_px(w, h).aspect()).filter(|a| a.is_finite() && *a > 0.0);
                    d.crop.geometry = drag_crop(start, handle, from, to, w, h, ratio);
                    Ok(())
                })
            }
        ),
        cmd!(
            "crop.box",
            "Draw Crop Box",
            [],
            None,
            "{from: [x,y], to: [x,y] (normalized, straightened frame), keepRatio?: bool (default false), interaction?: number} — draws a new crop box from the press point (its corner stays put) to the pointer, honouring the aspect lock; stops at the image edge and never goes below the minimum frame; an error (crop unchanged) when no such frame fits at `from`, e.g. off the turned photo",
            has_active,
            |s, p| {
                let id = active(s, "crop.box")?;
                let (w, h) = crop_dims(s, id);
                let point = |k: &str| -> Result<Point> {
                    match numbers(p.get(k)).as_deref() {
                        Some([x, y]) if x.is_finite() && y.is_finite() => Ok(Point::new(*x, *y)),
                        _ => Err(bad("crop.box", format!("`{k}` needs [x, y]"))),
                    }
                };
                let (from, to) = (point("from")?, point("to")?);
                let keep_ratio = bool_or(p, "keepRatio", false);
                edit(s, "crop.box", "Crop", |d| {
                    let angle = d.crop.geometry.angle;
                    // same truth as crop.drag: a locked crop keeps the shape it has; Shift holds it for
                    // one gesture without touching the lock
                    let ratio =
                        (d.crop.aspect.is_some() || keep_ratio).then(|| d.crop.geometry.rect_px(w, h).aspect()).filter(|a| a.is_finite() && *a > 0.0);
                    d.crop.geometry = crop_box(from, to, angle, w, h, ratio)
                        .ok_or_else(|| bad("crop.box", "no crop box of the minimum size fits at `from`; the crop is unchanged"))?;
                    Ok(())
                })
            }
        ),
        cmd!(
            "crop.straighten",
            "Straighten",
            [],
            None,
            "{angle: degrees -45..45, from?: {rect: [x0,y0,x1,y1] normalized in the straightened frame, angle: degrees}, interaction?: number} — keeps the crop if it still fits, else shrinks it about its centre (the largest crop of its aspect stays the largest). `from` is the crop a drag began with, measured instead of the current one; a malformed `from` is an error, a `from.rect` below the smallest crop is not used (the crop as it stands is turned instead); a turn that would fit a crop of at least the smallest size to less than it is an error",
            has_active,
            |s, p| {
                let id = active(s, "crop.straighten")?;
                let (w, h) = crop_dims(s, id);
                let angle = f64_req(p, "angle", "crop.straighten")?.clamp(-45.0, 45.0);
                // `from` is the crop the drag started from — where it was, and at what angle, when
                // the drag began. A rotate drag re-enters here on every pointer move, and shrinking
                // the last step's crop loses the drawn one (issue #1794). The angle comes with it
                // because whether that crop was the largest of its aspect is a property of the crop
                // the user drew, not of the step being applied (PR #1876 review)
                let from = opt_crop(p, "from").map_err(|e| bad("crop.straighten", e))?;
                // a drag's starting crop is still a crop: one under the smallest the tool can draw (an
                // import or `develop.merge` can store one) is not a crop to grow back to, so it is
                // not used. The drag then turns the crop as it stands, as without `from`: nothing is
                // grown (which would change its aspect) and no step refuses or persists a sliver
                let min_side = MIN_CROP_FRACTION * w.min(h) * (1.0 - 1e-9);
                let above_min = |g: CropGeometry| g.rect.width() * w >= min_side && g.rect.height() * h >= min_side;
                let from = from.filter(|c| above_min(*c));
                edit(s, "crop.straighten", "Straighten", |d| {
                    let fitted = match from {
                        Some(c) => d.crop.geometry.with_angle_from(c.rect, c.angle, angle, w, h),
                        None => d.crop.geometry.with_angle(angle, w, h),
                    };
                    // fitting a turned crop inside the photo shrinks it: a crop that is at least the
                    // smallest the tool can draw does not leave this call below it. Such a turn is
                    // refused, and says so, rather than persisting a sliver. A crop that began under
                    // the minimum (an import or `develop.merge` can store one) is turned as it is
                    if above_min(from.unwrap_or(d.crop.geometry)) && !above_min(fitted) {
                        return Err(bad(
                            "crop.straighten",
                            format!(
                                "the crop cannot turn to {angle}° and stay inside the photo above the smallest crop ({} % of the shorter side)",
                                MIN_CROP_FRACTION * 100.0
                            ),
                        ));
                    }
                    d.crop.geometry = fitted;
                    Ok(())
                })
            }
        ),
        cmd!(
            "crop.autoStraighten",
            "Auto Straighten",
            [],
            None,
            "{} — level the horizon (or plumb lines) with the crop angle",
            has_active,
            |s, _| {
                let id = active(s, "crop.autoStraighten")?;
                let src = s.source_now(id, SourceLevel::Preview).map_err(|e| bad("crop.autoStraighten", e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let Some(level) = lightcraft_pipeline::upright::level_degrees(&src, &info, &d) else {
                    return Ok(json!({"changed": false, "reason": "no dominant horizontal or vertical lines"}));
                };
                let (w, h) = crop_dims(s, id);
                let mut resolved = d.clone();
                if resolved.section_enabled("geometry")
                    && resolved.geometry.upright_transform.is_none()
                    && matches!(resolved.geometry.upright, Upright::Auto | Upright::Level | Upright::Vertical | Upright::Full)
                {
                    let a = lightcraft_pipeline::upright::analyze_source(&src, &info, &resolved);
                    let solved = lightcraft_pipeline::upright::solve(resolved.geometry.upright, &a);
                    std::sync::Arc::make_mut(&mut resolved).geometry.upright_transform = Some(solved);
                }
                let persp = lightcraft_pipeline::geometry::perspective(&resolved, w, h);
                // Same convention as the crop angle (verified: a horizon descending 6° to the right
                // comes out level with angle = level ≈ −6°). Subtract what the current perspective
                // correction already turns at the centre so the two don't add up (#6711).
                let angle = residual_straighten_angle(level, &persp).clamp(-45.0, 45.0);
                let angle = if angle == 0.0 { 0.0 } else { angle };
                let rounded = (angle * 100.0).round() / 100.0;
                let rounded = if rounded == 0.0 { 0.0 } else { rounded };
                s.execute("crop.straighten", &json!({"angle": rounded}))?;
                Ok(json!({"changed": true, "angle": angle}))
            }
        ),
        cmd!(
            "crop.aspect",
            "Crop Aspect",
            [],
            None,
            "{aspect: \"original\"|\"free\"|\"current\" (lock the crop's present shape)|\"toggle\" (lock ↔ free)|\"1x1\"|\"4x5\"|\"8.5x11\"|\"5x7\"|\"2x3\"|\"4x3\"|\"16x9\"|\"16x10\"|[w,h], orientation?: \"crop\"|\"given\", interaction?: number} — a named ratio takes the crop's present orientation (landscape, or portrait after X); [w,h] is used as given (taller than wide → portrait); `orientation` overrides either",
            has_active,
            |s, p| {
                let id = active(s, "crop.aspect")?;
                let (w, h) = crop_dims(s, id);
                // checked first, whatever the aspect: a bad value is an error on every path
                let turn = match p.get("orientation") {
                    Some(Value::String(o)) if o == "crop" => Turn::LikeCrop,
                    Some(Value::String(o)) if o == "given" => Turn::AsGiven,
                    Some(_) => return Err(bad("crop.aspect", "orientation is \"crop\" or \"given\"")),
                    None if matches!(p.get("aspect"), Some(Value::Array(_))) => Turn::AsGiven,
                    None => Turn::LikeCrop,
                };
                let locked = s.develop_of(id).is_some_and(|d| d.crop.aspect.is_some());
                let lock_current = match p.get("aspect").and_then(Value::as_str) {
                    Some("current") => true,
                    Some("toggle") => !locked,
                    _ => false,
                };
                if lock_current {
                    // lock to the rectangle as it is: no refit
                    return edit(s, "crop.aspect", "Lock Crop Aspect", |d| {
                        let r = d.crop.geometry.rect_px(w, h);
                        d.crop.aspect = Some(((r.width() * 100.0).round().max(1.0) as u32, (r.height() * 100.0).round().max(1.0) as u32));
                        Ok(())
                    });
                }
                let aspect = match p.get("aspect") {
                    Some(Value::String(a)) if a == "toggle" => None,
                    Some(Value::String(a)) if a == "free" => None,
                    Some(Value::String(a)) if a == "original" => Some(((w * 100.0) as u32, (h * 100.0) as u32)),
                    Some(Value::String(a)) => {
                        let (x, y) = a.split_once('x').ok_or_else(|| bad("crop.aspect", "use WxH"))?;
                        let (x, y): (f64, f64) =
                            (x.parse().map_err(|_| bad("crop.aspect", "bad number"))?, y.parse().map_err(|_| bad("crop.aspect", "bad number"))?);
                        Some(aspect_tuple("crop.aspect", x, y)?)
                    }
                    Some(v @ Value::Array(_)) => match numbers(Some(v)).as_deref() {
                        Some(&[x, y]) => Some(aspect_tuple("crop.aspect", x, y)?),
                        _ => return Err(bad("crop.aspect", "use [w, h] with two numbers")),
                    },
                    _ => return Err(bad("crop.aspect", "missing aspect")),
                };
                edit(s, "crop.aspect", "Crop Aspect", |d| {
                    if aspect.is_none() {
                        d.crop.aspect = None;
                    } else {
                        set_aspect(d, w, h, aspect, turn);
                    }
                    Ok(())
                })
            }
        ),
        cmd!("crop.rotateAspect", "Rotate Crop Aspect", [], Some("X"), "{interaction?: number}", has_active, |s, _| {
            let id = active(s, "crop.rotateAspect")?;
            let (w, h) = crop_dims(s, id);
            edit(s, "crop.rotateAspect", "Rotate Crop", |d| {
                let r = d.crop.geometry.rect_px(w, h);
                // a degenerate crop has no aspect to rotate: fall back to the image's own
                let a = Some(r.height() / r.width()).filter(|a| a.is_finite() && *a > 0.0);
                d.crop.aspect = d.crop.aspect.map(|(x, y)| (y, x));
                let angle = d.crop.geometry.angle;
                d.crop.geometry = crop_fit_angle(w, h, angle, a);
                Ok(())
            })
        }),
        cmd!("crop.reset", "Reset Crop", [], Some("Cmd+Alt+R"), "{interaction?: number}", has_active, |s, _| {
            edit(s, "crop.reset", "Reset Crop", |d| {
                d.crop = Default::default();
                Ok(())
            })
        }),
        // ---- HDR editing
        cmd!(
            "develop.hdr",
            "HDR",
            [],
            None,
            "{enabled?: bool (default: toggle), maxEv?: number 0..5 (headroom limit, stops above SDR white), interaction?: number} — HDR editing: highlights above SDR white for HDR exports and displays; every SDR render uses the SDR rendition (the hdr.sdr* controls)",
            has_active,
            |s, p| {
                let id = active(s, "develop.hdr")?;
                let cur = s.develop_of(id).unwrap_or_default().hdr;
                let enabled = bool_or(p, "enabled", !cur.enabled);
                let max_ev = match p.get("maxEv") {
                    None => None,
                    Some(v) => Some(v.as_f64().filter(|x| x.is_finite()).ok_or_else(|| bad("develop.hdr", "`maxEv` must be a number"))?),
                };
                let label = if enabled { "HDR On" } else { "HDR Off" };
                edit(s, "develop.hdr", label, |d| {
                    d.hdr.enabled = enabled;
                    if let Some(m) = max_ev {
                        d.hdr.max_ev = m.clamp(0.0, lightcraft_develop::Hdr::MAX_EV_LIMIT);
                    }
                    Ok(())
                })?;
                Ok(json!({"enabled": enabled, "maxEv": s.develop_of(id).map(|d| d.hdr.max_ev)}))
            }
        ),
        // ---- geometry: Upright
        cmd!(
            "geometry.upright",
            "Perspective Correction",
            [],
            None,
            "{mode: off|auto|guided|level|vertical|full} — analyses the photo (line segments → vanishing points) and stores the correction; run again to update after lens changes → {mode, transform, note (why the mode corrects less than it says, and what it did instead, when it does)}",
            has_active,
            |s, p| {
                let mode: Upright =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("auto"))).map_err(|e| bad("geometry.upright", e.to_string()))?;
                correct_perspective(s, "geometry.upright", mode)
            }
        ),
        // A keymap entry carries only a command id. Guided already has tool.guidedUpright,
        // which also opens the drawing tool.
        perspective_mode!("geometry.upright.off", "Perspective Correction — Off", Off),
        perspective_mode!("geometry.upright.auto", "Perspective Correction — Auto", Auto),
        perspective_mode!("geometry.upright.level", "Perspective Correction — Level", Level),
        perspective_mode!("geometry.upright.vertical", "Perspective Correction — Vertical", Vertical),
        perspective_mode!("geometry.upright.full", "Perspective Correction — Full", Full),
        cmd!(
            "geometry.guides",
            "Perspective Guides",
            [],
            None,
            "{guides: [[x0,y0,x1,y1], …] (≤ 4, normalized coords of the lens-corrected image), add?: bool (append one guide, dropping the oldest beyond 4)} — switches Perspective Correction to Guided",
            has_active,
            |s, p| {
                let id = active(s, "geometry.guides")?;
                let (w, h) = crop_dims(s, id);
                let frame_in = constrain_crop_frame(s, id);
                let parse = |v: &Value| -> Option<(Point, Point)> {
                    let a: Vec<f64> = v.as_array()?.iter().filter_map(Value::as_f64).collect();
                    (a.len() == 4 && a.iter().all(|x| x.is_finite())).then(|| (Point::new(a[0], a[1]), Point::new(a[2], a[3])))
                };
                let guides: Vec<(Point, Point)> =
                    p.get("guides").and_then(Value::as_array).map(|a| a.iter().filter_map(parse).collect()).unwrap_or_default();
                let add = bool_or(p, "add", false);
                edit(s, "geometry.guides", "Guided Perspective", |d| {
                    let mut next = if add { d.geometry.guides.clone() } else { Vec::new() };
                    next.extend(guides);
                    let n = next.len();
                    if n > 4 {
                        next.drain(..n - 4);
                    }
                    let guides_changed = next != d.geometry.guides;
                    let mode_changed = d.geometry.upright != Upright::Guided;
                    let mut next_geo = d.geometry.clone();
                    next_geo.guides = next.clone();
                    next_geo.upright = Upright::Guided;
                    next_geo.upright_transform = None;
                    let has_correction = !next.is_empty() && lightcraft_pipeline::upright::homography(&next_geo, w, h) != Homography::IDENTITY;
                    let angle_reset = has_correction
                        && (mode_changed || (guides_changed && (add || !is_guide_removal(&d.geometry.guides, &next))))
                        && reset_for_perspective(d, w, h);
                    d.geometry.guides = next;
                    d.geometry.upright = Upright::Guided;
                    d.geometry.upright_transform = None;
                    if angle_reset {
                        refit_constrained_crop_after_reset(d, frame_in);
                    }
                    Ok(())
                })
            }
        ),
        cmd!(
            "geometry.constrainCrop",
            "Constrain Crop",
            [],
            None,
            "{enabled?: bool (default: toggle)} — keep the crop inside the warped photo: turning it on tightens the stored crop until no blank corner is left → {enabled}",
            has_active,
            |s, p| {
                let id = active(s, "geometry.constrainCrop")?;
                let enabled = match p.get("enabled") {
                    None => !s.develop_of(id).unwrap_or_default().geometry.constrain_crop,
                    Some(v) => v.as_bool().ok_or_else(|| bad("geometry.constrainCrop", "`enabled` must be true or false"))?,
                };
                edit(s, "geometry.constrainCrop", "Constrain Crop", |d| {
                    d.geometry.constrain_crop = enabled;
                    Ok(())
                })?;
                Ok(json!({"enabled": enabled}))
            }
        ),
        // ---- copy / paste / sync
        cmd!(
            "develop.copy",
            "Copy Edit Settings",
            ["Edit"],
            Some("Cmd+C"),
            "{groups?: [settingsGroup]} (default: all but crop, masks, remove, red eye, lens blur)",
            has_active,
            |s, p| {
                let c = "develop.copy";
                let id = active(s, c)?;
                if let Some(g) = groups_param(p, c)? {
                    s.copy_groups = g;
                }
                let d = s.develop_of(id).unwrap_or_default();
                s.clipboard = Some(lightcraft_develop::extract_groups(&d, &s.copy_groups));
                s.clipboard_source = s.catalog.photo(id).map(|p| crate::upright_transfer::source_of(p, &d, &s.library_identity));
                Ok(json!({"groups": s.copy_groups}))
            }
        ),
        cmd!(
            "develop.pastePrevious",
            "Paste Settings from Previous",
            ["Edit"],
            Some("Cmd+Alt+V"),
            "{ids?, groups?: [settingsGroup] (default: the copy groups)} → {changed, from, notMeasured?: [{id, reason}], keptOwnProfile?: photos that kept their own profile and Amount, the carried one being made for another camera} (as develop.paste) — from the photo that was active before this one; copied AI masks are recomputed on each destination (SAM 3 required)",
            has_active,
            |s, p| {
                let c = "develop.pastePrevious";
                let prev =
                    s.previous_active.filter(|id| s.catalog.photo(*id).is_some_and(|ph| !ph.deleted)).ok_or_else(|| bad(c, "no previous photo"))?;
                let groups = groups_param(p, c)?.unwrap_or_else(|| s.copy_groups.clone());
                let prev_settings = s.develop_of(prev).unwrap_or_default();
                let partial = lightcraft_develop::extract_groups(&prev_settings, &groups);
                let prev_profile = prev_settings.profile.id.clone();
                let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| *id != prev).collect();
                let source = s.catalog.photo(prev).map(|ph| crate::upright_transfer::source_of(ph, &prev_settings, &s.library_identity));
                let mut out = s.paste_settings(&ids, Some(&prev_profile), partial, "Paste from Previous", source.as_ref())?;
                out["from"] = json!(prev.0);
                Ok(out)
            }
        ),
        cmd!(
            "develop.paste",
            "Paste Edit Settings",
            ["Edit"],
            Some("Cmd+V"),
            "{ids?, groups?: [settingsGroup] (paste only these of the copied groups)} → {changed, notMeasured?: [{id, reason}], keptOwnProfile?: photos that kept their own profile and Amount, the carried one being made for another camera} (a Convert Negative pasted without Negative Measurement measures a target that has none on its own scan; one that can't be measured is listed); copied Object/Describe masks are recomputed on each destination (SAM 3 required); successive app pastes queue captured targets/settings and return {pending, changed: 0, targets, queued, task}",
            has_clipboard,
            |s, p| {
                let c = "develop.paste";
                let mut clip = s.clipboard.clone().unwrap_or_default();
                if let Some(only) = groups_param(p, c)? {
                    // the clipboard holds whole groups: rebuild it with just the chosen (copied) ones
                    let only: Vec<_> = only.into_iter().filter(|g| s.copy_groups.contains(g)).collect();
                    let full = lightcraft_develop::apply_partial(&DevelopSettings::default(), &clip, 1.0);
                    clip = lightcraft_develop::extract_groups(&full, &only);
                }
                let ids = s.targets(p)?;
                // copied in another library: its photo ids say nothing about this one's
                let source = s.clipboard_source.clone().filter(|from| from.taken_in(&s.library_identity));
                s.paste_settings(&ids, None, clip, "Paste Settings", source.as_ref())
            }
        ),
        cmd!(
            "develop.sync",
            "Sync Settings",
            [],
            None,
            "{groups?} — copy the active photo's settings to all selected photos → {changed, notMeasured?: [{id, reason}], keptOwnProfile?: photos that kept their own profile and Amount, the carried one being made for another camera} (as develop.paste)",
            has_selection,
            |s, p| {
                let c = "develop.sync";
                let id = active(s, c)?;
                let groups = groups_param(p, c)?.unwrap_or_else(SettingsGroup::default_copy);
                let d = s.develop_of(id).unwrap_or_default();
                let partial = lightcraft_develop::extract_groups(&d, &groups);
                let ids: Vec<PhotoId> = s.selection.ids.clone().into_iter().filter(|x| *x != id).collect();
                let source = s.catalog.photo(id).map(|ph| crate::upright_transfer::source_of(ph, &d, &s.library_identity));
                let (ops, failed) = paste_ops(s, &ids, Some(&d.profile.id), &partial, "Sync Settings", source.as_ref());
                let n = ops.len();
                // nothing to change: no empty undo step, which would clear the redo history
                if n > 0 {
                    s.commit("Sync Settings", Op::Batch { ops })?;
                }
                failed.remember(s);
                Ok(pasted(n, &failed.listed))
            }
        ),
        cmd!(
            "develop.quickAdjust",
            "Quick Develop",
            [],
            None,
            "{control: develop control id, delta, ids?} — add `delta` to the control on every target photo (each from its own value; Quick Develop) in one undo step → {changed}",
            has_selection,
            |s, p| {
                let c = "develop.quickAdjust";
                let ctl = str_param(p, "control").ok_or_else(|| bad(c, "missing control"))?.to_string();
                let spec = controls::find(&ctl).ok_or_else(|| bad(c, format!("unknown control `{ctl}`")))?;
                let delta = f64_req(p, "delta", c)?;
                let label = format!("Quick Develop: {}", spec.label);
                let ops: Vec<Op> = s
                    .targets(p)?
                    .into_iter()
                    .filter_map(|id| s.develop_of(id).map(|d| (id, d)))
                    .filter_map(|(id, d)| {
                        let mut nd = (*d).clone();
                        if ctl == "wb.temp" || ctl == "wb.tint" {
                            // each photo on its own scale: Kelvin (an old relative value converted first) or relative
                            let info = s.source_info(id);
                            lightcraft_pipeline::local::normalize_wb(&mut nd, &info);
                            if nd.wb.mode == WbMode::AsShot {
                                nd.wb.temp = info.as_shot_temp;
                                nd.wb.tint = info.as_shot_tint;
                            }
                        }
                        let before = nd.crop.geometry;
                        let v = controls::get(&nd, &ctl).unwrap_or(spec.default);
                        controls::set(&mut nd, &ctl, v + delta);
                        refit_crop_angle(ctl == CROP_ANGLE, before, &mut nd, crop_dims(s, id));
                        if ctl == "wb.temp" || ctl == "wb.tint" {
                            nd.wb.mode = WbMode::Custom;
                        }
                        s.develop_op(id, nd, &label)
                    })
                    .collect();
                let n = ops.len();
                if n > 0 {
                    s.commit(&label, Op::Batch { ops })?;
                }
                Ok(json!({"changed": n}))
            }
        ),
        cmd!(
            "develop.matchExposure",
            "Match Total Exposures",
            ["Photo"],
            None,
            "{ids?} — set each selected photo's Exposure so its total exposure (shutter × ISO ÷ aperture², plus the slider) equals the active photo's; photos without exposure data are skipped → {changed, skipped}",
            has_selection,
            |s, p| {
                let c = "develop.matchExposure";
                let reference = active(s, c)?;
                // log2 of the light the photo gathered (shutter s × ISO / f-number²)
                let gathered = |s: &Session, id: PhotoId| -> Option<f64> {
                    let m = &s.catalog.photo(id)?.meta;
                    let t = m.shutter_seconds()?;
                    let (n, iso) = (m.aperture? as f64, m.iso? as f64);
                    (t > 0.0 && n > 0.0 && iso > 0.0).then(|| (t * iso / (n * n)).log2())
                };
                let r_ev = gathered(s, reference).ok_or_else(|| bad(c, "the active photo has no shutter / aperture / ISO"))?;
                let r_slider = s.develop_of(reference).map(|d| d.light.exposure).unwrap_or(0.0);
                let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|x| *x != reference).collect();
                let (mut ops, mut skipped) = (Vec::new(), Vec::new());
                for id in ids {
                    let (Some(ev), Some(d)) = (gathered(s, id), s.develop_of(id)) else {
                        skipped.push(id.0);
                        continue;
                    };
                    let mut nd = (*d).clone();
                    nd.light.exposure = (r_slider + r_ev - ev).clamp(-5.0, 5.0);
                    ops.extend(s.develop_op(id, nd, "Match Total Exposures"));
                }
                let n = ops.len();
                if n > 0 {
                    s.commit("Match Total Exposures", Op::Batch { ops })?;
                }
                Ok(json!({"changed": n, "skipped": skipped}))
            }
        ),
        cmd!(
            "develop.autoSync",
            "Auto Sync",
            ["Edit"],
            Some("Cmd+Alt+Shift+A"),
            "{on?: bool} (toggles when omitted) — edits to the active photo also change the other selected photos (only the settings that changed; not spot removal / red eye) → {on}",
            always,
            |s, p| {
                s.auto_sync = p.get("on").and_then(Value::as_bool).unwrap_or(!s.auto_sync);
                Ok(json!({"on": s.auto_sync}))
            }
        ),
        // ---- presets
        cmd!(
            "preset.apply",
            "Apply Preset",
            [],
            None,
            "{id: presetId, amount?: 0..200 (percent), ids?} → null, or {keptOwnProfile?: photos that kept their own profile and Amount, the carried one being made for another camera}",
            has_selection,
            |s, p| {
                let pid = str_param(p, "id").ok_or_else(|| bad("preset.apply", "missing id"))?;
                let preset = s.presets.iter().find(|x| x.id == pid).cloned().ok_or_else(|| bad("preset.apply", format!("unknown preset `{pid}`")))?;
                let amount = f64_or(p, "amount", 100.0).clamp(0.0, 200.0) / 100.0;
                // `id` names the preset here: the photos are `ids`, else the selection
                let ids = s.targets(&json!({"ids": p.get("ids")}))?;
                let (mut ops, mut kept_noop) = (Vec::new(), false);
                let (mut kept, mut masks_skipped) = (0usize, 0usize);
                // a preset that names white balance numbers and no mode, applied to a photo on Auto: the numbers are set (Auto
                // keeps its mode and reads them back), as `develop.merge` does; the photo's own Auto is worked out for the rest
                let mut numbers: Vec<PhotoId> = Vec::new();
                for id in ids {
                    let Some(before) = s.develop_of(id) else { continue };
                    // the same composition, white balance preparation and final scale as previews and import
                    // (`Session::preset_composed`, issues #2159 and #2910); the commit works an Auto white balance the preset brings out on the photo's own pixels ([`Session::refresh_auto_wb_in`])
                    // (a profile made for another camera than this photo's stays off it, counted for the report)
                    let Some((mut next, kept_own, fallbacks)) = s.preset_composed_reporting(id, &preset, amount) else { continue };
                    kept += usize::from(fallbacks.merge_failed);
                    masks_skipped += fallbacks.masks_skipped;
                    // (a preset that names only the balance choice measures the scan again)
                    // (a photo whose scan can't be measured keeps its own settings, as its preview shows, and doesn't stop the others)
                    if let Err(e) = super::negative::measure_for_preset_choice(s, id, &before, &mut next, &preset.settings, "preset.apply") {
                        log::warn!("Measuring photo {} for preset {}: {e}", id.0, preset.id);
                        continue;
                    }
                    if kept_own {
                        s.note_kept_own_profile(id);
                    }
                    if preset_keeps_wb_numbers(&preset.settings, &before, &next) {
                        numbers.push(id);
                    }
                    // (a photo the camera rule leaves as it was, its own profile kept, gets no History entry)
                    let import_has_area = || s.catalog.photo(id).is_some_and(|p| p.import_look.as_ref().is_some_and(|l| l.lens_blur.area.is_some()));
                    let supplied = crate::Supplied::of_preset(&preset, amount, import_has_area);
                    match s.develop_op_carried(id, next, &format!("Preset: {}", preset.name), supplied, kept_own) {
                        Some(op) => ops.push(op),
                        None => kept_noop = true,
                    }
                }
                // Reported here, once per apply, never by the previews (the panel composes every visible
                // row on every frame): fixed categories and counts only, no preset values, names or paths.
                if kept > 0 {
                    log::debug!("preset.apply: settings did not merge; {kept} photo(s) kept their current settings");
                }
                if masks_skipped > 0 {
                    log::debug!("preset.apply: {masks_skipped} preset mask(s) did not parse and were skipped");
                }
                // the camera rule left every photo as it was: no empty undo step, which would clear the redo history
                // (otherwise committed as ever, an empty batch included)
                if !(ops.is_empty() && kept_noop) {
                    s.commit_keeping_wb_of(&format!("Preset: {}", preset.name), Op::Batch { ops }, &numbers)?;
                }
                ok()
            }
        ),
        cmd!("preset.create", "Create Preset", ["Photo"], None, "{name, group?, groups?: [settingsGroup]}", has_active, |s, p| {
            let c = "preset.create";
            let id = active(s, c)?;
            let name = str_param(p, "name").ok_or_else(|| bad(c, "missing name"))?;
            let group = str_param(p, "group").unwrap_or("User Presets");
            let groups = groups_param(p, c)?.unwrap_or_else(SettingsGroup::default_copy);
            let d = s.develop_of(id).unwrap_or_default();
            // the list's length repeats once a preset is deleted, so the id is checked against the presets there
            // (#4903): two presets with one id act as one, and the second is lost when the library is opened again
            let base = format!("user.{}.{}", s.presets.len(), name.to_lowercase().replace(' ', "-"));
            let pid = crate::presets::free_id(&base, |id| s.presets.iter().any(|q| q.id == id));
            let mut preset = Preset::from_settings(&pid, name, group, &d, &groups);
            // an Upright correction is this photo's own analysis: a preset keeps the mode
            preset.settings = crate::upright_transfer::without_correction(preset.settings);
            s.presets.push(preset);
            Ok(json!({"id": pid}))
        }),
        cmd!(
            "preset.saveRecipe",
            "Save Import Recipe as Preset",
            [],
            None,
            "{name (up to 100 characters), group?: default Import Recipes, recipe: [{id: a plain develop control (develop.controls; no white balance, geometry or crop), value}]} → {id, name} — save a batch-edit recipe (as library.import takes it) as a user preset, so it can be reused from the Preset list; only the settings the recipe names are stored, so applying it later never overrides the rest. The preset gets an id no other preset has; saving the same recipe under the same name and group again returns the preset that already is",
            always,
            |s, p| {
                const C: &str = "preset.saveRecipe";
                let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing name"))?.to_string();
                let group = str_param(p, "group").map(str::trim).filter(|g| !g.is_empty()).unwrap_or("Import Recipes").to_string();
                if name.chars().count() > MAX_PRESET_TEXT || group.chars().count() > MAX_PRESET_TEXT {
                    return Err(bad(C, format!("a name or group is at most {MAX_PRESET_TEXT} characters")));
                }
                let recipe = super::recipe_param(p, C)?;
                if recipe.is_empty() {
                    return Err(bad(C, "the recipe is empty"));
                }
                let settings = recipe_partial(&recipe).ok_or_else(|| bad(C, "the recipe sets nothing a preset can store"))?;
                // presets get their ids as imported ones do (`user.<group>-<name>`, then -2, -3…): an id from the list's
                // length repeats once a preset is deleted, and the first preset with an id is the one that gets applied
                let preset = Preset { id: String::new(), name, group, settings, favorite: false, builtin: false };
                let id = match s.add_presets(vec![preset.clone()]).into_iter().next() {
                    Some(id) => id,
                    // the same recipe under the same name and group is already a preset
                    None => s
                        .presets
                        .iter()
                        .find(|q| !q.builtin && q.name == preset.name && q.group == preset.group && q.settings == preset.settings)
                        .map(|q| q.id.clone())
                        .ok_or_else(|| bad(C, "the preset could not be saved"))?,
                };
                Ok(json!({"id": id, "name": preset.name}))
            }
        ),
        cmd!("preset.delete", "Delete Preset", [], None, "{id}", always, |s, p| {
            let pid = str_param(p, "id").ok_or_else(|| bad("preset.delete", "missing id"))?;
            let i = s.presets.iter().position(|x| x.id == pid).ok_or_else(|| bad("preset.delete", "unknown preset"))?;
            if s.presets[i].builtin {
                return Err(bad("preset.delete", "built-in presets can't be deleted"));
            }
            s.presets.remove(i);
            s.presets.prune_favorite_groups();
            ok()
        }),
        cmd!("preset.favorite", "Favorite Preset", [], None, "{id, favorite?: bool}", always, |s, p| {
            let pid = str_param(p, "id").ok_or_else(|| bad("preset.favorite", "missing id"))?;
            let pr = s.presets.iter_mut().find(|x| x.id == pid).ok_or_else(|| bad("preset.favorite", "unknown preset"))?;
            pr.favorite = bool_or(p, "favorite", !pr.favorite);
            ok()
        }),
        cmd!("preset.rename", "Rename Preset", [], None, "{id, name}", always, |s, p| {
            let c = "preset.rename";
            let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?.to_string();
            user_preset(s, p, c)?.name = name;
            ok()
        }),
        cmd!("preset.move", "Move Preset to Group", [], None, "{id, group}", always, |s, p| {
            let c = "preset.move";
            // a group picked from the list, as written: its name can have spaces around it
            let group = match str_param(p, "group") {
                Some(g) if super::preset_groups::group_exists(s, g) => g.to_string(),
                g => g.map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing group"))?.to_string(),
            };
            user_preset(s, p, c)?.group = group;
            s.presets.prune_favorite_groups();
            ok()
        }),
        cmd!(
            "preset.update",
            "Update Preset with Current Settings",
            [],
            None,
            "{id, groups?: [settingsGroup] (default: the groups the preset already sets)} — from the active photo; a Convert Negative group the photo has nothing to state (conversion off, no measurement) keeps the preset's own values",
            has_active,
            |s, p| {
                let c = "preset.update";
                let id = active(s, c)?;
                // the mixer and Remove Hot Pixels stated even at their defaults: a preset whose keys name
                // them keeps the key, and updating from an untouched photo resets a mixed target
                let d = s.develop_of(id).unwrap_or_default();
                let groups = groups_param(p, c)?;
                let pr = user_preset(s, p, c)?;
                pr.settings = crate::upright_transfer::without_correction(match groups {
                    Some(g) => {
                        let mut current = lightcraft_develop::preset_settings(&d, &g);
                        let g = lightcraft_develop::SettingsGroup::expanded(&g);
                        let has = |x| g.contains(&x);
                        keep_own_negative(
                            &mut current,
                            &pr.settings,
                            has(lightcraft_develop::SettingsGroup::ConvertNegative),
                            has(lightcraft_develop::SettingsGroup::NegativeMeasurement),
                        );
                        current
                    }
                    // the same keys as before, with the current values
                    None => {
                        let mut current = d.to_json_for_merge();
                        // as `preset_settings`: a conversion that is off, or a measurement the photo has none of, is not the preset's to apply
                        lightcraft_develop::presets::drop_unstated_negative(&mut current, &d);
                        let keys: Vec<String> = pr.settings.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
                        // (`negative` holds two groups: the preset keeps the one or both it had, not the whole object)
                        let had: Vec<&String> =
                            pr.settings.get("negative").and_then(Value::as_object).map(|n| n.keys().collect()).unwrap_or_default();
                        let is_measurement = |k: &str| lightcraft_develop::presets::MEASUREMENT_KEYS.contains(&k);
                        let (conversion, measurement) = (had.iter().any(|k| !is_measurement(k)), had.iter().any(|k| is_measurement(k)));
                        if let Some(n) = current.get_mut("negative").and_then(Value::as_object_mut) {
                            n.retain(|k, _| if is_measurement(k) { measurement } else { conversion });
                        }
                        keep_own_negative(&mut current, &pr.settings, conversion, measurement);
                        Value::Object(keys.into_iter().filter_map(|k| current.get(&k).cloned().map(|v| (k, v))).collect())
                    }
                });
                ok()
            }
        ),
        // ---- versions & history
        cmd!("version.create", "Create Version", ["Photo"], Some("Cmd+Shift+S"), "{name?}", has_active, |s, p| {
            let id = active(s, "version.create")?;
            let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad("version.create", "no photo"))?;
            let mut versions = ph.versions.clone();
            let name = str_param(p, "name").map(str::to_string).unwrap_or_else(|| format!("Version {}", versions.len() + 1));
            versions.push(Version { name, created: (s.clock)(), settings: ph.develop.clone(), auto: false });
            s.commit("Create Version", Op::SetVersions { id, versions })?;
            ok()
        }),
        cmd!("version.restore", "Restore Version", [], None, "{index}", has_active, |s, p| {
            let id = active(s, "version.restore")?;
            let i = index_req(p, "index", "version.restore")?;
            let v = s.catalog.photo(id).and_then(|ph| ph.versions.get(i).cloned()).ok_or_else(|| bad("version.restore", "no such version"))?;
            s.set_develop_keeping_wb(id, (*v.settings).clone(), &format!("Restore {}", v.name))?;
            ok()
        }),
        cmd!("version.delete", "Delete Version", [], None, "{index}", has_active, |s, p| {
            let id = active(s, "version.delete")?;
            let i = index_req(p, "index", "version.delete")?;
            let mut versions = s.catalog.photo(id).map(|ph| ph.versions.clone()).unwrap_or_default();
            if i >= versions.len() {
                return Err(bad("version.delete", "no such version"));
            }
            versions.remove(i);
            s.commit("Delete Version", Op::SetVersions { id, versions })?;
            ok()
        }),
        cmd!("version.rename", "Rename Version", [], None, "{index, name}", has_active, |s, p| {
            let c = "version.rename";
            let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?.to_string();
            edit_version(s, p, c, "Rename Version", |v, _| v.name = name)
        }),
        cmd!("version.update", "Update Version with Current Settings", [], None, "{index}", has_active, |s, p| {
            edit_version(s, p, "version.update", "Update Version", |v, current| v.settings = current)
        }),
        cmd!("history.clear", "Clear History", [], None, "{} — keeps the current settings as the only step", has_active, |s, _| {
            let id = active(s, "history.clear")?;
            let d = s.develop_of(id).unwrap_or_default();
            // the settings it keeps are where History starts again, kept below the edits after it as the Import step is (#4203)
            let history = vec![HistoryStep { label: "Cleared History".into(), settings: d, start: true, control: None }];
            s.commit("Clear History", Op::Batch { ops: vec![Op::SetHistory { id, history }, Op::SetHistoryCursor { id, cursor: None }] })?;
            ok()
        }),
        cmd!(
            "history.compress",
            "Compress History",
            [],
            None,
            "{} — keeps the last edit per identifiable control in each run through the current step → {removed}",
            has_active,
            |s, _| compress_history(s)
        ),
        cmd!(
            "history.restore",
            "Go to History Step",
            [],
            None,
            "{index} — loads that step's settings and moves the History cursor there; later steps stay listed until a new edit",
            has_active,
            |s, p| {
                let c = "history.restore";
                let id = active(s, c)?;
                let i = index_req(p, "index", c)?;
                go_to_history_step(s, c, id, i)
            }
        ),
        cmd!("history.previous", "Previous History Step", [], None, "{} — steps the History cursor back one step", has_history_before, |s, _| {
            let c = "history.previous";
            let id = active(s, c)?;
            let i = s
                .catalog
                .photo(id)
                .and_then(|ph| ph.history_index())
                .and_then(|i| i.checked_sub(1))
                .ok_or_else(|| bad(c, "at the first History step"))?;
            go_to_history_step(s, c, id, i)
        }),
        cmd!("history.next", "Next History Step", [], None, "{} — steps the History cursor forward one step", has_history_after, |s, _| {
            let c = "history.next";
            let id = active(s, c)?;
            let ph = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
            let i = ph
                .history_index()
                .map(|i| i.saturating_add(1))
                .filter(|i| *i < ph.history.len())
                .ok_or_else(|| bad(c, "at the latest History step"))?;
            go_to_history_step(s, c, id, i)
        }),
        // ---- interactions (slider drags, brush strokes)
        cmd!("develop.beginInteraction", "Begin Interaction", [], None, "{label} -> {interaction}", has_active, |s, p| {
            s.begin_interaction(edit_label(p, "develop.beginInteraction")?)?;
            Ok(json!({"interaction": s.interaction_serial()}))
        }),
        cmd!("develop.endInteraction", "End Interaction", [], None, "{interaction?: number}", always, |s, _| {
            s.end_interaction()?;
            ok()
        }),
        cmd!("develop.cancelInteraction", "Cancel Interaction", [], None, "{interaction?: number}", always, |s, _| {
            s.cancel_interaction()?;
            ok()
        }),
    ]
}

fn compress_history(s: &mut Session) -> Result<Value> {
    let c = "history.compress";
    let id = active(s, c)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let Some(current) = photo.history_index() else { return Ok(json!({"removed": 0})) };
    let mut history = Vec::with_capacity(photo.history.len());
    let mut seen = HashSet::new();
    let exported: HashSet<_> = photo.history_exports.iter().copied().chain(s.pending_history_export_serials(id)).collect();
    for step in photo.history[..=current].iter().skip(1).rev() {
        if let Some(control) = step.control.as_ref().filter(|control| !step.start && controls::find(&control.id).is_some()) {
            if exported.contains(&control.serial) {
                seen.clear();
            }
            if !seen.insert(control.id.as_str()) {
                continue;
            }
        } else {
            seen.clear();
        }
        history.push(step.clone());
    }
    history.push(photo.history[0].clone());
    history.reverse();
    let removed = current + 1 - history.len();
    if removed > 0 {
        let cursor = photo.history_cursor.map(|_| current - removed);
        history.extend_from_slice(&photo.history[current + 1..]);
        s.commit("Compress History", Op::Batch { ops: vec![Op::SetHistory { id, history }, Op::SetHistoryCursor { id, cursor }] })?;
    }
    Ok(json!({"removed": removed}))
}

/// Load History step `i` of photo `id` and put the cursor there, without adding a step: the later
/// steps stay listed (one undo step).
fn go_to_history_step(s: &mut Session, c: &str, id: PhotoId, i: usize) -> Result<Value> {
    let ph = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let st = ph.history.get(i).cloned().ok_or_else(|| bad(c, "no such step"))?;
    let cursor = (i.saturating_add(1) < ph.history.len()).then_some(i);
    let label = format!("History: {}", st.label);
    let edited = Some((s.clock)());
    s.commit_keeping_wb(
        &label,
        Op::Batch { ops: vec![Op::SetDevelop { id, settings: st.settings, label: label.clone(), edited }, Op::SetHistoryCursor { id, cursor }] },
    )?;
    ok()
}

/// The History label call `c` gives its edit: `label`, else `Edit`. `Import` is refused: History keeps it for the step
/// a photo's first edit adds below it (#4203), which it adds only once and keeps past the History limit.
fn edit_label<'a>(p: &'a Value, c: &str) -> Result<&'a str> {
    let label = str_param(p, "label").unwrap_or("Edit");
    if label == lightcraft_catalog::IMPORT_STEP {
        return Err(bad(c, format!("`label` \"{label}\" names a photo's starting point in History: use another label")));
    }
    Ok(label)
}

fn has_history_before(s: &Session) -> std::result::Result<(), String> {
    let at = s.active().and_then(|id| s.catalog.photo(id)).and_then(|p| p.history_index());
    if at.is_some_and(|i| i > 0) { Ok(()) } else { Err("at the first History step".into()) }
}

fn has_history_after(s: &Session) -> std::result::Result<(), String> {
    let photo = s.active().and_then(|id| s.catalog.photo(id));
    if photo.is_some_and(|p| p.history_index().is_some_and(|i| i.saturating_add(1) < p.history.len())) {
        Ok(())
    } else {
        Err("at the latest History step".into())
    }
}

#[cfg(test)]
mod recipe_tests {
    use super::*;

    /// Equal settings differ nowhere, so there is nothing to store; a difference comes back with
    /// its path only.
    #[test]
    fn partial_diff_is_the_changed_leaves_only() {
        let a = json!({"light": {"exposure": 1.0, "contrast": 0.0}, "color": {"vibrance": 5.0}});
        assert_eq!(partial_diff(&a, &a), None);
        let b = json!({"light": {"exposure": 0.0, "contrast": 0.0}, "color": {"vibrance": 5.0}});
        assert_eq!(partial_diff(&a, &b), Some(json!({"light": {"exposure": 1.0}})));
        assert_eq!(partial_diff(&a, &json!({})), Some(a.clone()), "a leaf the other side lacks is a difference");
    }

    fn recipe(items: &[(&str, f64)]) -> Vec<(String, f64)> {
        items.iter().map(|(id, v)| (id.to_string(), *v)).collect()
    }

    /// A recipe that names nothing, or a control `set` would drop (a per-photo instance on fresh
    /// settings), stores nothing: the command answers with an error, not an empty preset.
    #[test]
    fn a_recipe_that_stores_nothing_is_none() {
        assert_eq!(recipe_partial(&[]), None);
        assert_eq!(recipe_partial(&recipe(&[("pointColor.0.hueShift", 5.0)])), None, "set returns false for it");
        assert_eq!(recipe_partial(&recipe(&[("nope.nope", 5.0)])), None);
        assert_eq!(recipe_partial(&recipe(&[("light.exposure", 0.5)])), Some(json!({"light": {"exposure": 0.5}})));
        // a reset to the control's default is stored
        assert_eq!(recipe_partial(&recipe(&[("light.exposure", 0.0)])), Some(json!({"light": {"exposure": 0.0}})));
    }

    /// The HDR subtree is left out of the JSON while it is the default, so a reset of a headroom to its
    /// default is stored in the preset by itself and next to another adjustment.
    #[test]
    fn an_hdr_reset_is_stored_alone_and_next_to_another_adjustment() {
        let reset = recipe_partial(&recipe(&[("hdr.maxEv", 3.0)])).expect("a reset is stored");
        assert_eq!(reset.pointer("/hdr/max_ev"), Some(&json!(3.0)), "{reset}");
        let both = recipe_partial(&recipe(&[("hdr.maxEv", 3.0), ("light.exposure", 0.5)])).expect("both are stored");
        assert_eq!(both.pointer("/hdr/max_ev"), Some(&json!(3.0)), "{both}");
        assert_eq!(both.pointer("/light/exposure"), Some(&json!(0.5)), "{both}");
    }

    /// An untouched channel mixer is left out of the JSON too (issue #2158), so a recipe that puts mixer
    /// sliders back at neutral, to undo a red/blue swap say, is stored: alone, where the recipe's
    /// settings are the identity and there was no mixer key to compare, and next to another adjustment.
    #[test]
    fn a_channel_mixer_reset_is_stored_alone_and_next_to_another_adjustment() {
        let unswap = [("channelMixer.red.red", 100.0), ("channelMixer.red.blue", 0.0)];
        let reset = recipe_partial(&recipe(&unswap)).expect("a reset is stored");
        assert_eq!(reset, json!({"channel_mixer": {"red": {"red": 100.0, "blue": 0.0}}}));
        let both = recipe_partial(&recipe(&[unswap[0], unswap[1], ("light.exposure", 0.5)])).expect("both are stored");
        assert_eq!(both.pointer("/channel_mixer/red/red"), Some(&json!(100.0)), "{both}");
        assert_eq!(both.pointer("/channel_mixer/red/blue"), Some(&json!(0.0)), "{both}");
        assert_eq!(both.pointer("/light/exposure"), Some(&json!(0.5)), "{both}");
        // a mix that isn't neutral was stored already
        let swap = recipe_partial(&recipe(&[("channelMixer.red.red", 0.0), ("channelMixer.red.blue", 100.0)])).expect("stored");
        assert_eq!(swap, json!({"channel_mixer": {"red": {"red": 0.0, "blue": 100.0}}}));
    }
}

#[cfg(test)]
mod straighten_perspective_tests {
    use super::*;

    fn rot_z(deg: f64) -> Homography {
        let (s, c) = deg.to_radians().sin_cos();
        Homography([c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0])
    }

    #[test]
    fn identity_leaves_level_angle_unchanged() {
        for level in [-4.5, 0.0, 3.0, 4.0] {
            let got = residual_straighten_angle(level, &Homography::IDENTITY);
            assert!((got - level).abs() < 1e-12, "level={level} got={got}");
        }
    }

    #[test]
    fn perspective_rotation_is_subtracted_for_horizons_and_plumb_lines() {
        // Horizon tilted +4.5° (level = -4.5°), -3.0° (level = +3.0°), plumb tilted +4.0° (level = +4.0°).
        for (level, persp_deg) in [(-4.5, -4.5), (3.0, 3.0), (4.0, 4.0)] {
            let got = residual_straighten_angle(level, &rot_z(persp_deg));
            assert!(got.abs() < 1e-6, "level={level} persp={persp_deg} got={got}");
        }
        // Extra manual Rotate ±6° leaves the opposite crop angle so both cancel.
        for (level, persp_deg, want) in [(-4.5, 6.0, -10.5), (-4.5, -6.0, 1.5), (-4.5, -4.5 + 6.0, -6.0), (3.0, 3.0 - 6.0, 6.0)] {
            let got = residual_straighten_angle(level, &rot_z(persp_deg));
            assert!((got - want).abs() < 1e-6, "level={level} persp={persp_deg} got={got} want={want}");
        }
    }

    #[test]
    fn keeps_the_axis_with_less_turn_left() {
        // Shear that leaves vertical lines vertical while tilting horizontals by ~2°:
        // a photo already levelled vertically stays at 0° instead of tilting the verticals.
        let shear = Homography([1.0, 0.0, 0.0, 0.035, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let got = residual_straighten_angle(0.0, &shear);
        assert!(got.abs() < 1e-6, "expected vertical axis 0°, got {got}");
    }

    #[test]
    fn degenerate_homography_falls_back_to_level() {
        let zero = Homography([0.0; 9]);
        assert_eq!(residual_straighten_angle(-4.5, &zero), -4.5);
        let nan = Homography([f64::NAN; 9]);
        assert_eq!(residual_straighten_angle(3.0, &nan), 3.0);
        let singular = Homography([1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(residual_straighten_angle(-4.5, &singular), -4.5);
    }

    #[test]
    fn reset_for_perspective_clears_angle_and_manual_tilt_sliders() {
        let mut d = DevelopSettings::default();
        d.crop.geometry = d.crop.geometry.with_angle(-4.5, 1500.0, 1000.0);
        d.geometry.vertical = 15.0;
        d.geometry.horizontal = -10.0;
        d.geometry.rotate = 6.0;
        d.geometry.scale = 110.0;
        assert!(reset_for_perspective(&mut d, 1500.0, 1000.0));
        assert_eq!(d.crop.geometry.angle, 0.0);
        assert_eq!(d.crop.geometry.rect, Rect::UNIT);
        assert_eq!((d.geometry.vertical, d.geometry.horizontal, d.geometry.rotate), (0.0, 0.0, 0.0));
        assert_eq!(d.geometry.scale, 110.0, "unrelated geometry sliders stay");
        assert!(!reset_for_perspective(&mut d, 1500.0, 1000.0));
    }

    #[test]
    fn refit_constrained_crop_after_reset_matches_rendered_crop() {
        let mut d = DevelopSettings::default();
        d.geometry.constrain_crop = true;
        d.crop.geometry = d.crop.geometry.with_angle(-4.5, 1500.0, 1000.0);
        assert!(reset_for_perspective(&mut d, 1500.0, 1000.0));
        d.geometry.upright = Upright::Level;
        d.geometry.upright_transform = Some(rot_z(4.5));
        refit_constrained_crop_after_reset(&mut d, Some((1500, 1000, None)));
        let rendered = lightcraft_pipeline::geometry::Frame::with_lens(1500, 1000, &d, true, None).crop.rect;
        assert_eq!(d.crop.geometry.rect, rendered);
        assert!(d.crop.geometry.rect.width() < 1.0 && d.crop.geometry.rect.height() < 1.0, "expected constrained crop to shrink");
    }
}
