//! Photo management commands: batch rename, capture time, colour label names and sets.

use serde_json::{Value, json};

use lightcraft_catalog::{ColorLabel, Op};

use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, has_selection, str_param};
use crate::Result;

/// The photos, template and first number of a rename command, after checking each photo's file:
/// planning asks whether names are taken in its folder, which a folder outside the roots must not answer.
fn rename_args(s: &mut crate::Session, p: &Value, c: &str) -> Result<(Vec<lightcraft_catalog::PhotoId>, String, usize)> {
    let template = str_param(p, "template").ok_or_else(|| bad(c, "missing `template`"))?.to_string();
    let start = p.get("start").and_then(Value::as_u64).unwrap_or(1);
    let mut ids = s.targets(p)?;
    if !super::names_photos(c, p) {
        // the selection is numbered (`{seq}`) in the order the grid shows it (Custom Order too), as the
        // Rename dialog's preview shows it
        ids = s.in_shown_order(ids);
    }
    for id in &ids {
        if let Some(lightcraft_catalog::Source::File { path }) = s.catalog.photo(*id).map(|ph| &ph.source) {
            crate::file_access::check_read(path).map_err(|e| bad(c, e))?;
        }
    }
    // every number of the sequence `start..start + n` must fit
    let last = start.checked_add((ids.len() as u64).saturating_sub(1));
    let start = last.and_then(|l| usize::try_from(l).ok()).and_then(|_| usize::try_from(start).ok());
    let start = start.ok_or_else(|| bad(c, "start out of range"))?;
    Ok((ids, template, start))
}

/// A named set of colour-label names (red, yellow, green, blue, purple; empty = the colour's name).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LabelSet {
    pub name: String,
    pub names: [String; 5],
}

/// Our built-in sets.
pub fn builtin_label_sets() -> Vec<LabelSet> {
    let set = |name: &str, n: [&str; 5]| LabelSet { name: name.into(), names: n.map(str::to_string) };
    vec![set("Colors", ["", "", "", "", ""]), set("Review", ["Reject", "Needs Work", "Approved", "Retouch", "Print"])]
}

fn all_label_sets(s: &crate::Session) -> Vec<LabelSet> {
    builtin_label_sets().into_iter().chain(s.label_sets.iter().cloned()).collect()
}

/// The set whose names are the catalog's current ones.
fn current_label_set(s: &crate::Session) -> Option<String> {
    let cur: [String; 5] = ColorLabel::ALL.map(|l| s.catalog.custom_label_name(l).unwrap_or("").to_string());
    all_label_sets(s)
        .into_iter()
        .find(|x| x.names.iter().zip(&cur).all(|(a, b)| a.trim() == b.trim() || (a.trim().is_empty() && b.is_empty())))
        .map(|x| x.name)
}

/// Every set (built-ins first) and the one in use: `{sets: [{name, names, builtin}], current}`.
pub fn label_sets_json(s: &crate::Session) -> Value {
    let builtin = builtin_label_sets().len();
    let sets: Vec<Value> =
        all_label_sets(s).iter().enumerate().map(|(i, x)| json!({"name": x.name, "names": x.names, "builtin": i < builtin})).collect();
    json!({"sets": sets, "current": current_label_set(s)})
}

fn set_names_ops(s: &crate::Session, names: &[String; 5]) -> Vec<Op> {
    ColorLabel::ALL
        .iter()
        .zip(names)
        .filter_map(|(l, n)| {
            let n = n.trim();
            let name = (!n.is_empty() && !n.eq_ignore_ascii_case(&format!("{l:?}"))).then(|| n.to_string());
            (s.catalog.custom_label_name(*l) != name.as_deref()).then_some(Op::SetLabelName { label: *l, name })
        })
        .collect()
}

/// The name two labels would share if the labels got `names` (red, yellow, green, blue, purple; empty = the colour's
/// own name), any case. Only the name is written to a file, so such a label could come back as the other colour.
/// A pair the library already has is no reason to refuse other names: one of the two must be a new name.
pub fn shared_label_name(s: &crate::Session, names: &[String; 5]) -> Option<String> {
    let labels = ColorLabel::ALL.iter().zip(names).map(|(l, n)| {
        let name = if n.trim().is_empty() { format!("{l:?}") } else { n.trim().to_string() };
        let key = name.to_lowercase();
        let is_new = s.catalog.label_name(*l).trim().to_lowercase() != key;
        (name, key, is_new)
    });
    let labels: Vec<_> = labels.collect();
    let shared = labels.iter().enumerate().find(|(i, (_, key, is_new))| {
        labels.iter().enumerate().any(|(j, (_, other, other_is_new))| *i != j && key == other && (*is_new || *other_is_new))
    });
    shared.map(|(_, (name, ..))| name.clone())
}

/// Give the labels `names`, as one undo step called `step`. Nothing changes when two would share a name.
fn set_label_names(s: &mut crate::Session, cmd: &str, step: &str, names: &[String; 5]) -> Result<Value> {
    if let Some(name) = shared_label_name(s, names) {
        return Err(bad(cmd, format!("two labels can't both be named `{name}`")));
    }
    let ops = set_names_ops(s, names);
    let n = ops.len();
    if n > 0 {
        s.commit(step, Op::Batch { ops })?;
    }
    Ok(json!({"changed": n}))
}

/// Geotag photos from a GPX track log by capture time (Lightroom Classic's Map ▸ Tracklog ▸
/// Auto-Tag Photos). GPX times are UTC; capture times are the camera's local clock, so a photo's
/// recorded zone (Exif `OffsetTimeOriginal`) or the `offset` parameter converts them.
fn auto_tag_tracklog(s: &mut crate::Session, p: &Value) -> Result<Value> {
    use lightcraft_meta::{DateTime, Match, parse_gpx};
    const C: &str = "photo.autoTagTracklog";
    // the bound this command always had; the Map view's track log (which keeps the parsed file) has less
    const MAX_GPX_BYTES: u64 = 256 << 20;
    let from_map = bool_or(p, "loaded", false);
    // the Map view's track log (its active track and offset), or a file / text given here
    let (log, map_offset) = if from_map {
        let t = s.map.track.as_ref().ok_or_else(|| bad(C, "no track log is loaded in the Map view (map.trackLog {path})"))?;
        (t.active_log.clone(), t.offset_minutes)
    } else {
        let (text, _) = crate::tracklog::read_gpx(C, p, MAX_GPX_BYTES)?.ok_or_else(|| bad(C, "missing `path` (a .gpx file) or `gpx` (its text)"))?;
        (std::sync::Arc::new(parse_gpx(&text).map_err(|e| bad(C, e.to_string()))?), None)
    };
    let (start, end) = log.span().ok_or_else(|| bad(C, "the track log has no timed track points"))?;
    // minutes east of UTC; `None` = not given (zone-less capture times are then read as UTC)
    let offset: Option<i64> = match p.get("offset") {
        None => map_offset,
        Some(v) => crate::tracklog::parse_offset(C, v)?,
    };
    let max_gap = f64_or(p, "maxGap", crate::tracklog::DEFAULT_MAX_GAP);
    if max_gap.is_nan() || max_gap < 0.0 {
        return Err(bad(C, "maxGap must be ≥ 0 seconds"));
    }
    let replace = bool_or(p, "replace", false);
    let (mut no_time, mut outside, mut has_gps, mut assumed_utc, mut interpolated) = (0, 0, 0, 0, 0);
    let mut ops = Vec::new();
    let mut photos = Vec::new();
    for id in s.targets(p)? {
        let Some(ph) = s.catalog.photo(id) else { continue };
        if ph.meta.gps.is_some() && !replace {
            has_gps += 1;
            continue;
        }
        let Some(dt) = ph.captured.as_deref().and_then(DateTime::parse_iso) else {
            no_time += 1;
            continue;
        };
        if dt.offset_minutes.is_none() && offset.is_none() {
            assumed_utc += 1;
        }
        let Some((g, m)) = log.locate(crate::tracklog::capture_utc(&dt, offset), max_gap) else {
            outside += 1;
            continue;
        };
        if m == Match::Interpolated {
            interpolated += 1;
        }
        let pos = crate::tracklog::rounded(&g);
        photos.push(json!({"id": id.0, "gps": [pos.0, pos.1], "match": if m == Match::Interpolated { "interpolated" } else { "nearest" }}));
        if ph.meta.gps != Some(pos) {
            let mut meta = ph.meta.clone();
            meta.gps = Some(pos);
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
    }
    let tagged = photos.len();
    if !bool_or(p, "dryRun", false) && !ops.is_empty() {
        // the positions are LightCraft's (as photo.setGps's): marked once the commit landed (a
        // refused one marks nothing), before the sidecars are written after the command, so they
        // and an undo follow them
        let ids: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                Op::SetMeta { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        s.commit("Auto-Tag from Tracklog", Op::Batch { ops })?;
        s.own_gps(ids);
    }
    let iso = |t: f64| format!("{}Z", lightcraft_catalog::dates::civil(t.floor() as i64));
    Ok(json!({
        "tagged": tagged,
        "interpolated": interpolated,
        "nearest": tagged - interpolated,
        "skipped": {"noTime": no_time, "outside": outside, "hasGps": has_gps},
        "assumedUtc": assumed_utc,
        "points": log.points.len(),
        "start": iso(start),
        "end": iso(end),
        "photos": photos,
    }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "photo.renameTokens", "Rename Template Tags", [], None, "{} → {tokens: [{tag, aliases, meaning, example}], dateDirectives: [{directive, meaning}], notes: [..], sample} — the file-name template tags shared by photo.rename, library.import (rename) and app.export (naming); examples are for a sample photo", always, |_, _| {
            Ok(crate::rename::token_help_json())
        }),
        cmd!(read "photo.renamePreview", "Rename Preview", [], None, "{template: e.g. `{date}_{name}`, `Trip-{seq:3}` (tokens: {name} {num} {seq} {seq:N} {date} {date:%Y%m%d} {folder} {camera} {lens} {iso} {rating} {title} {creator} {ext}; photo.renameTokens explains each), start?: first sequence number (1), ids?} → the planned renames photo.rename would make (collisions get -1, -2…); changes nothing on disk", has_selection, |s, p| {
            let (ids, template, start) = rename_args(s, p, "photo.renamePreview")?;
            Ok(serde_json::to_value(s.plan_rename(&ids, &template, start)).unwrap_or_default())
        }),
        cmd!(
            "photo.rename",
            "Rename Photos",
            [],
            None,
            "{template: e.g. `{date}_{name}`, `Trip-{seq:3}` (tokens: {name} {num} {seq} {seq:N} {date} {date:%Y%m%d} {folder} {camera} {lens} {iso} {rating} {title} {creator} {ext}; photo.renameTokens explains each), start?: first sequence number (1), ids?} — renames the files on disk (sidecars too, never overwriting: collisions get -1, -2…); undoable",
            has_selection,
            |s, p| {
                s.refuse_while_trashing("photo.rename")?;
                let (ids, template, start) = rename_args(s, p, "photo.rename")?;
                let plans = s.plan_rename(&ids, &template, start);
                let n = s.apply_rename(&plans)?;
                Ok(json!({"renamed": n, "plans": plans}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.setCaptureTime",
                "Edit Capture Time",
                [],
                None,
                "{ids?, time?: `2026-09-30T14:05:00` (the active photo gets it, or, when the active photo isn't one of them, the first of `ids` that is in the library; the others shift by the same amount), each?: bool (every photo gets `time`), shift?: seconds, hours?: time-zone shift in hours} → {changed, captured: [..], unreadable: photos skipped because their capture time can't be read}",
                has_selection,
                |s, p| {
                    use lightcraft_catalog::dates::{iso_seconds, normalize_iso, shift_iso};
                    let c = "photo.setCaptureTime";
                    // each photo once, however often `ids` names it
                    let mut seen = std::collections::HashSet::new();
                    let targets: Vec<_> = s.targets(p)?.into_iter().filter(|id| s.catalog.photo(*id).is_some() && seen.insert(*id)).collect();
                    if targets.is_empty() {
                        return Err(bad(c, "no photos"));
                    }
                    // photos without a capture time start from their import time
                    let base = |s: &crate::Session, id| s.catalog.photo(id).map(|p| p.date().to_string()).unwrap_or_default();
                    // seconds; a shift beyond 10,000 years is a mistake (and would overflow), not a date
                    const MAX_SHIFT: f64 = 10_000.0 * 365.25 * 86_400.0;
                    let shift = f64_or(p, "shift", 0.0) + f64_or(p, "hours", 0.0) * 3600.0;
                    if shift.is_nan() || shift.abs() > MAX_SHIFT {
                        return Err(bad(c, "the shift is more than 10,000 years"));
                    }
                    let mut delta = shift.round() as i64;
                    let mut each: Option<String> = None;
                    if let Some(t) = str_param(p, "time") {
                        let t = normalize_iso(t).ok_or_else(|| bad(c, format!("`{t}` is not a date (YYYY-MM-DDTHH:MM:SS)")))?;
                        if bool_or(p, "each", false) {
                            each = Some(t);
                        } else {
                            let anchor = s.active().filter(|a| targets.contains(a)).unwrap_or(targets[0]);
                            let anchor_date = base(s, anchor);
                            // A readable date shifts so its fraction and zone survive. A lone photo
                            // can take the new time directly even when its old date is impossible.
                            let from = normalize_iso(anchor_date.trim().get(..10).unwrap_or("")).and_then(|_| iso_seconds(&anchor_date));
                            if let Some(from) = from
                                && shift_iso(&anchor_date, 0).is_some()
                            {
                                delta += iso_seconds(&t).unwrap_or(from) - from;
                            } else if targets.len() == 1 {
                                each = Some(t);
                            } else {
                                return Err(bad(
                                    c,
                                    "the active photo's capture time can't be read, so the other photos can't move by the same amount; set its time with it selected alone",
                                ));
                            }
                        }
                    }
                    let mut ops = Vec::new();
                    let mut out = Vec::new();
                    let mut out_of_range = 0usize;
                    let mut unreadable = 0usize;
                    for id in &targets {
                        let from = match &each {
                            Some(t) => t.clone(),
                            None => base(s, *id),
                        };
                        let Some(new) = shift_iso(&from, delta) else {
                            // a date that reads but would leave years 0000–9999 is refused below; one
                            // that doesn't read is skipped and counted
                            if shift_iso(&from, 0).is_some() {
                                out_of_range += 1;
                            } else {
                                unreadable += 1;
                            }
                            continue;
                        };
                        out.push(json!(new));
                        if s.catalog.photo(*id).and_then(|p| p.captured.as_deref()) != Some(new.as_str()) {
                            ops.push(Op::SetCaptured { id: *id, captured: Some(new) });
                        }
                    }
                    if out_of_range > 0 {
                        return Err(bad(c, format!("the shift would take {out_of_range} photo(s) outside the years 0000–9999; nothing was changed")));
                    }
                    let n = ops.len();
                    if n > 0 {
                        let changed: Vec<_> =
                            ops.iter().filter_map(|op| if let Op::SetCaptured { id, .. } = op { Some(*id) } else { None }).collect();
                        s.commit("Edit Capture Time", Op::Batch { ops })?;
                        // once it landed: the sidecars, written after the command, and an undo follow
                        // LightCraft's capture time (Session::captured_edited)
                        s.own_captured(changed);
                    }
                    Ok(json!({"changed": n, "captured": out, "unreadable": unreadable}))
                }
            )
        },
        cmd!(
            "photo.autoTagTracklog",
            "Auto-Tag Photos from Tracklog",
            [],
            None,
            "{path?: GPX file (at most 50 MB) | gpx?: GPX text | loaded?: true (the Map view's track log: its active track, and its offset unless `offset` is given; map.trackLog), ids?, offset?: camera clock's UTC offset for photos whose capture time has no zone (`+02:00`, or hours; default UTC), maxGap?: seconds (600), replace?: bool (also photos that already have GPS), dryRun?: bool} → {tagged, interpolated, nearest, skipped: {noTime, outside, hasGps}, assumedUtc, points, start, end, photos: [{id, gps, match}]} — positions from the track log by capture time; one undo step",
            has_selection,
            auto_tag_tracklog
        ),
        cmd!(read "label.names", "Color Label Names", [], None, "{} → [{label, name, custom}]", always, |s, _| {
            Ok(json!(ColorLabel::ALL
                .iter()
                .map(|l| json!({"label": format!("{l:?}").to_lowercase(), "name": s.catalog.label_name(*l), "custom": s.catalog.custom_label_name(*l)}))
                .collect::<Vec<_>>()))
        }),
        cmd!(
            "label.setNames",
            "Edit Color Label Names",
            [],
            None,
            "{names: {red?: name|null, yellow?, green?, blue?, purple?}} — null or empty restores the colour's name; refused when two labels would share a name",
            always,
            |s, p| {
                let names = p.get("names").and_then(Value::as_object).ok_or_else(|| bad("label.setNames", "missing `names`"))?;
                let mut all = ColorLabel::ALL.map(|l| s.catalog.custom_label_name(l).unwrap_or("").to_string());
                for (k, v) in names {
                    let label = ColorLabel::parse(k).ok_or_else(|| bad("label.setNames", format!("unknown label `{k}`")))?;
                    for (_, name) in ColorLabel::ALL.iter().zip(&mut all).filter(|(l, _)| **l == label) {
                        *name = v.as_str().unwrap_or("").to_string();
                    }
                }
                set_label_names(s, "label.setNames", "Edit Label Names", &all)
            }
        ),
        cmd!(read "label.sets", "Color Label Sets", [], None, "{} → {sets: [{name, names: [red, yellow, green, blue, purple], builtin}], current: name|null}", always, |s, _| Ok(label_sets_json(s))),
        cmd!(
            "label.applySet",
            "Apply Color Label Set",
            [],
            None,
            "{name} — use a set's label names (undoable); refused when two labels would share a name",
            always,
            |s, p| {
                let name = str_param(p, "name").ok_or_else(|| bad("label.applySet", "missing `name`"))?;
                let set = all_label_sets(s)
                    .into_iter()
                    .find(|x| x.name.eq_ignore_ascii_case(name))
                    .ok_or_else(|| bad("label.applySet", format!("no label set `{name}`")))?;
                set_label_names(s, "label.applySet", &format!("Label Set: {}", set.name), &set.names)
            }
        ),
        cmd!(
            "label.saveSet",
            "Save Color Label Set",
            [],
            None,
            "{name} — save the current label names as a set (replaces a user set of that name)",
            always,
            |s, p| {
                let name =
                    str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("label.saveSet", "missing `name`"))?.to_string();
                if builtin_label_sets().iter().any(|b| b.name.eq_ignore_ascii_case(&name)) {
                    return Err(bad("label.saveSet", format!("`{name}` is a built-in set")));
                }
                let set = LabelSet { name: name.clone(), names: ColorLabel::ALL.map(|l| s.catalog.custom_label_name(l).unwrap_or("").to_string()) };
                match s.label_sets.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&name)) {
                    Some(x) => *x = set,
                    None => s.label_sets.push(set),
                }
                s.save_prefs()?;
                Ok(json!({"name": name}))
            }
        ),
        cmd!("label.deleteSet", "Delete Color Label Set", [], None, "{name} — user sets only", always, |s, p| {
            let name = str_param(p, "name").ok_or_else(|| bad("label.deleteSet", "missing `name`"))?;
            let before = s.label_sets.len();
            s.label_sets.retain(|x| !x.name.eq_ignore_ascii_case(name));
            if s.label_sets.len() == before {
                return Err(bad("label.deleteSet", format!("no user label set `{name}`")));
            }
            s.save_prefs()?;
            Ok(json!({"deleted": name}))
        }),
    ]
}
