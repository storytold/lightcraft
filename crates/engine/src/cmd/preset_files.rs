//! Preset files: import `.lcpreset`, XMP, `.lrtemplate`, DNG-preset, Luminar looks and zip bundles; export `.lcpreset`.

use serde_json::{Value, json};

use super::mask_effect_files as mef;
use super::{CommandSpec, always, bad, cmd, str_param};
use crate::preset_import::{group_from_dir, read_presets_and_profiles, read_with_effects};
use crate::presets::{LCPRESET_EXT, expand_preset_paths, to_lcpreset};
use crate::{Result, Session};

fn strings(p: &Value, key: &str) -> Option<Vec<String>> {
    p.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let paths = strings(p, "paths").filter(|v| !v.is_empty()).ok_or_else(|| bad("preset.import", "no paths"))?;
    let group = str_param(p, "group").map(str::trim).filter(|g| !g.is_empty()).map(str::to_string);
    let dry = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let mut imported = Vec::new();
    let mut failed = Vec::new();
    let mut skipped = 0usize;
    // local adjustment (brush) presets — Lightroom's .lrtemplate, Camera Raw's local .xmp, our
    // .lceffect, also inside zips — become mask effects
    let mut effects = Vec::new();
    let mut effect_failed = Vec::new();
    // every file's presets (with the file), resolved and added in one go below (adding one at a
    // time indexed the library each time)
    let mut found: Vec<(crate::preset_import::Imported, String)> = Vec::new();
    // profiles written as XMP among them (issue #1001): they go to the imported profiles
    let mut profiles = Vec::new();
    for top in &paths {
        let from_dir = std::path::Path::new(top).is_dir();
        for f in expand_preset_paths(std::slice::from_ref(top)) {
            // presets in a folder go to a group named after it (unless the file names its own)
            // the path from the imported folder (inclusive) to the file's folder (as `preset_import::folder_group`
            // works it out for `profile.import`, so a profile file without a group lands in the same one either way)
            let base = std::path::Path::new(top).parent().unwrap_or(std::path::Path::new(""));
            let rel = std::path::Path::new(&f).parent().and_then(|d| d.strip_prefix(base).ok()).map(|d| d.to_string_lossy().to_string());
            let rel = rel.filter(|_| from_dir);
            let bytes = match mef::read_capped(&f) {
                Ok(b) => b,
                Err(e) => {
                    failed.push(json!([f, e]));
                    continue;
                }
            };
            let lower = f.to_ascii_lowercase();
            let effect_group = || rel.as_deref().and_then(mef::group_for_dir);
            let dir_group = rel.as_deref().and_then(group_from_dir);
            // (the profiles of a file are kept even when its presets fail: a zip with a profile
            // and a damaged preset gives the profile and reports the preset)
            let read = if lower.ends_with(".zip") {
                // a zip may hold develop presets and profiles as well as mask effects: each entry goes to one reader
                let take_effect = mef::zip_effects(&f, effect_group(), &mut effects, &mut effect_failed);
                read_with_effects(&f, &bytes, dir_group, take_effect)
            } else {
                if [".lrtemplate", ".xmp", ".lceffect"].iter().any(|x| lower.ends_with(x))
                    && mef::found_in(&f, &bytes, effect_group(), &mut effects, &mut effect_failed)
                {
                    continue;
                }
                read_presets_and_profiles(&f, &bytes, dir_group)
            };
            profiles.extend(read.profiles);
            // a zip's entries that couldn't be read, next to those that could
            failed.extend(read.entry_errors.into_iter().map(|(entry, e)| json!([format!("{f}/{entry}"), e])));
            let parsed = read.presets;
            match parsed {
                Ok(list) => found.extend(list.into_iter().map(|it| (it, f.clone()))),
                Err(e) => failed.push(json!([f, e])),
            }
        }
    }
    // the profiles first, so the presets of the same pack resolve to them whatever the order
    let added = crate::look_profiles::add(s, profiles, dry);
    failed.extend(added.failed.iter().cloned());
    let luts = added.over(&s.lut_profiles);
    let mut pending: Vec<(lightcraft_develop::Preset, Value)> = Vec::new();
    for (mut it, f) in found {
        if let Some(g) = &group {
            it.preset.group = g.clone();
        }
        // the profile it names (issue #1001): one the user imported, or ours for a basic one
        let mut profile = Value::Null;
        if let Some((r, _)) = crate::profile_refs::apply(&mut it.preset.settings, &luts) {
            let look = it.preset.settings["profile"]["look"].clone();
            it.unmapped.retain(|u| u != "Look");
            it.unmapped.extend(crate::profile_refs::report(&look, &r, &luts));
            profile = json!({"name": look["name"], "id": it.preset.settings["profile"].get("id")});
        }
        let mut row = json!({"name": it.preset.name, "group": it.preset.group, "file": f, "unmapped": it.unmapped, "profile": profile});
        if dry {
            // a dry run keeps nothing: the row is final, the parsed preset is dropped
            row["id"] = json!(it.preset.id);
            imported.push(row);
        } else {
            pending.push((it.preset, row));
        }
    }
    // split, not cloned: a large import holds one copy of the parsed presets
    let (presets, rows): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
    let ids = if dry { Vec::new() } else { s.add_presets_each(presets) };
    for (mut row, id) in rows.into_iter().zip(ids) {
        match id {
            Some(id) => {
                row["id"] = json!(id);
                imported.push(row);
            }
            None => skipped += 1,
        }
    }
    failed.extend(effect_failed.into_iter().map(|(f, e)| json!([f, e])));
    let (effects, dividers, effects_changed) = mef::add_found(s, effects, group.as_deref(), dry);
    // one save point, after the whole batch (issue #5769): the profiles and effects are saved together, and the
    // profile copies no profile names any more go only once a save lands (this one, or the next). The batch is this
    // session's: a save that fails (retried until it lands) is said beside what each file did
    let not_saved = if added.changed || effects_changed { s.save_prefs().err().map(|e| e.to_string()) } else { None };
    let mut out = json!({
        "imported": imported,
        "skipped": skipped,
        "failed": failed,
        "effects": effects,
        "effectDividers": dividers,
        "lookProfiles": added.rows,
        "lookProfilesSkipped": added.skipped,
    });
    if let Some(e) = not_saved {
        out["notSaved"] = json!(e);
    }
    Ok(out)
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_param(p, "path").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad("preset.export", "missing path"))?;
    let mut path = std::path::PathBuf::from(path);
    if path.extension().is_none() {
        path.set_extension(LCPRESET_EXT);
    }
    let ids = strings(p, "ids");
    let group = str_param(p, "group");
    let chosen: Vec<_> = s
        .presets
        .iter()
        .filter(|x| match (&ids, group) {
            (Some(ids), _) => ids.contains(&x.id),
            (None, Some(g)) => x.group == g,
            (None, None) => !x.builtin,
        })
        .cloned()
        .collect();
    if chosen.is_empty() {
        return Err(bad("preset.export", "no presets to export (create one first, or pass ids/group)"));
    }
    let target = path.to_string_lossy();
    s.check_write_target(&target).map_err(|e| bad("preset.export", e))?;
    crate::export::write_file_durable(&target, to_lcpreset(&chosen).as_bytes()).map_err(crate::EngineError::Other)?;
    Ok(json!({"path": path.display().to_string(), "count": chosen.len()}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "preset.import",
            "Import Presets",
            [],
            None,
            "{paths: [file or folder], group?, dryRun?} — .lcpreset, XMP presets, .lrtemplate, photos carrying edits (DNG/JPEG/TIFF \"DNG presets\"), Luminar looks (.lmp, .mplumpack collections) and .zip bundles of these; folders give their name as group; crs: fields mapped per docs/xmp-interop.md; local adjustment presets (Lightroom .lrtemplate, Camera Raw local .xmp, .lceffect) become mask effects (`mask.effects`; divider presets become their groups); profiles written as XMP (crs:PresetType=\"Look\", also inside zips and folders) become imported profiles, never presets (as with profile.import); a profile the preset names applies when it was imported (before or after) → {imported: [{id,name,group,file,unmapped,profile: {name, id}|null}], skipped, failed, effects: [{name,group,file,unmapped}], effectDividers: [{name,group,file}], lookProfiles: [{id,name,group,existing?,colorTable?,note?}], lookProfilesSkipped: [[file, \"replaced by <file>\" | \"not imported: …\" (no UUID, and two profiles with different UUIDs have its name and group; or its profile's versions replace different profiles of the library, none with its UUID)]], notSaved?} (notSaved: why the library's preferences couldn't be saved; the batch is imported in this session and the save is retried, and a runner of several commands counts the step as failed)",
            always,
            import
        ),
        cmd!(
            "preset.export",
            "Export Presets",
            [],
            None,
            "{path, ids?: [presetId], group?: name} (default: all user presets) → {path, count}; writes a .lcpreset JSON file",
            always,
            export
        ),
    ]
}
