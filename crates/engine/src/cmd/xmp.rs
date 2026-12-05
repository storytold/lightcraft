//! XMP sidecar commands: save/read metadata to/from files, sidecar preferences.

use lightcraft_catalog::Op;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::sidecar::SidecarNaming;
use crate::{Result, Session};

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    let mut written = Vec::new();
    let mut merged = Vec::new();
    let mut backups = Vec::new();
    let mut failed = Vec::new();
    let ids = s.targets(p)?;
    let owners = crate::sidecar::StemOwners::among(&s.catalog, &ids);
    for id in ids {
        match s.save_sidecar_with(id, &owners) {
            Ok(r) => {
                let path = r.path.display().to_string();
                if r.merged {
                    merged.push(path.clone());
                }
                if let Some(b) = r.backup {
                    backups.push(json!({"path": path, "backup": b.display().to_string()}));
                }
                written.push(path);
            }
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    Ok(json!({"written": written, "merged": merged, "backups": backups, "failed": failed}))
}

/// Whether applying `op` (from [`Session::read_sidecar_op_with_warnings`]) would change its photo.
fn changes_photo(s: &Session, op: &Op) -> bool {
    let differs = |id: &lightcraft_catalog::PhotoId, f: &dyn Fn(&lightcraft_catalog::Photo) -> bool| s.catalog.photo(*id).is_some_and(|p| f(p));
    match op {
        Op::Batch { ops } => ops.iter().any(|o| changes_photo(s, o)),
        Op::SetRating { id, rating } => differs(id, &|p| p.rating != *rating),
        Op::SetFlag { id, flag } => differs(id, &|p| p.flag != *flag),
        Op::SetLabel { id, label } => differs(id, &|p| p.label != *label),
        Op::SetMeta { id, meta } => differs(id, &|p| p.meta != **meta),
        Op::SetCaptured { id, captured } => differs(id, &|p| p.captured != *captured),
        Op::SetDevelop { id, settings, .. } => differs(id, &|p| *p.develop != **settings),
        // the history step only comes with a changed `SetDevelop`
        Op::PushHistory { .. } => false,
        // an op this doesn't know yet counts as a change, so nothing a sidecar says is skipped
        _ => true,
    }
}

pub(crate) fn read(s: &mut Session, p: &Value) -> Result<Value> {
    // `onlyChanged` is for a caller that re-reads sidecars other apps may have touched: photos whose
    // sidecar says what the catalog already has get no op, so no undo step and no log record.
    let only_changed = p.get("onlyChanged").and_then(Value::as_bool).unwrap_or(false);
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut unchanged = Vec::new();
    let mut failed = Vec::new();
    let mut warnings = Vec::new();
    for id in s.targets(p)? {
        match s.read_sidecar_op_with_warnings(id) {
            Ok(Some((op, from, mut photo_warnings))) => {
                // a sidecar that changes nothing can still hold what LightCraft can't take (a camera profile,
                // Upright): report it as a plain read would
                warnings.append(&mut photo_warnings);
                if only_changed && !changes_photo(s, &op) {
                    unchanged.push(json!({"id": id.0, "from": from.display().to_string()}));
                    continue;
                }
                ops.push(op);
                read.push(json!({"id": id.0, "from": from.display().to_string()}));
            }
            Ok(None) => failed.push(json!({"id": id.0, "error": "no XMP sidecar or embedded XMP"})),
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    if !ops.is_empty() {
        s.commit("Read Metadata from File", Op::Batch { ops })?;
        // Don't auto-write the sidecars just read: that would add our `lc:settings` to one that had
        // only another app's `crs:` settings, and later reads prefer `lc:settings`, so that app's
        // next edits would be ignored (issue #934). The next edit, or Save Metadata, writes them.
        s.skip_auto_write = true;
    }
    let mut result = json!({"read": read, "failed": failed});
    if only_changed {
        result["unchanged"] = json!(unchanged);
    }
    if !warnings.is_empty() {
        result["warnings"] = serde_json::to_value(warnings).unwrap_or_default();
    }
    Ok(result)
}

fn prefs(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.xmpPreferences";
    // Every preference given is read and checked before any is set: a wrong type or an unknown value anywhere
    // refuses the whole call and changes nothing (absent or null leaves a preference as it is).
    let given = |key: &str| p.get(key).filter(|v| !v.is_null());
    let text = |key: &str, choices: &str| -> Result<Option<&str>> {
        match given(key) {
            None => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or_else(|| bad(C, format!("`{key}` must be a string ({choices})"))),
        }
    };
    let mut next = s.xmp;
    if let Some(v) = given("autoWrite") {
        next.auto_write = v.as_bool().ok_or_else(|| bad(C, "`autoWrite` must be true or false"))?;
    }
    if let Some(v) = given("rereadChanged") {
        let r = v.as_bool().ok_or_else(|| bad(C, "`rereadChanged` must be true or false"))?;
        if s.xmp.reread_changed != r {
            // what was followed while it was on (or off) says nothing about what changed meanwhile: start from what is there
            s.sidecar_watch = Default::default();
        }
        next.reread_changed = r;
    }
    if let Some(n) = text("naming", "stem|full")? {
        next.naming = match n {
            "stem" => SidecarNaming::Stem,
            "full" => SidecarNaming::Full,
            other => return Err(bad(C, format!("unknown naming `{other}` (stem|full)"))),
        };
    }
    if let Some(f) = text("regionFrame", "detect|stored")? {
        next.region_frame = match f {
            "detect" => lightcraft_meta::RegionFrame::Detect,
            "stored" => lightcraft_meta::RegionFrame::Stored,
            other => return Err(bad(C, format!("unknown regionFrame `{other}` (detect|stored)"))),
        };
    }
    s.xmp = next;
    if p.as_object().is_some_and(|o| !o.is_empty()) {
        s.save_prefs()?;
    }
    Ok(serde_json::to_value(s.xmp).unwrap_or_default())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.saveMetadataToFile",
            "Save Metadata to File",
            ["Photo", "Metadata"],
            Some("Cmd+S"),
            "{ids?} — writes each photo's XMP sidecar (metadata + develop settings) next to the original, merged into an existing one (other apps' data kept; an unreadable one is backed up first) → {written: [path], merged: [path], backups: [{path, backup}], failed}",
            has_selection,
            save
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.readMetadataFromFile",
                "Read Metadata from File",
                ["Photo", "Metadata"],
                None,
                "{ids?, onlyChanged?: bool} — reads each photo's XMP sidecar, or embedded XMP in raw/DNG and JPEG files when no sidecar exists: metadata and develop settings, one undo step; never writes the sidecar, even with auto-write on; `onlyChanged: true` skips photos whose sidecar changes nothing (no undo step or log record for them) and lists them in `unchanged`; with explicit `ids` it needs no selection; JPEG uses the first complete standard XMP APP1 before SOS/EOI, within 16 MiB of headers and 4096 marker/fill steps; an unreadable sidecar fails without embedded fallback → {read, failed, unchanged?: [{id, from}], warnings?: [{path, code, profile?, mode?, fields?}]}",
                has_selection,
                read
            )
        },
        cmd!(
            "library.xmpPreferences",
            "XMP Sidecar Preferences",
            [],
            None,
            "{autoWrite?: bool, naming?: stem (IMG_1.xmp, default) | full (IMG_1.CR3.xmp), rereadChanged?: bool (while the app runs, re-read sidecars other apps change: library.sidecarScan), regionFrame?: detect (default: tell from the size the regions were drawn on) | stored (face regions without a rotation are on the photo as stored, before its orientation turns it; applies to photos imported or read from file afterwards, such as with photo.readMetadataFromFile)}; an unknown value or a wrong type refuses the whole call and changes nothing → current preferences (saved with the library)",
            always,
            prefs
        ),
        cmd!(
            "library.retrySidecars",
            "Write Waiting XMP Sidecars",
            [],
            None,
            "{} — writes again the automatic XMP sidecars that failed (folder offline, read-only or full) whose originals are reachable now → {written, waiting}",
            always,
            |s, _| {
                let written = s.retry_unsaved_sidecars();
                Ok(json!({"written": written, "waiting": s.unsaved_sidecars()}))
            }
        ),
        cmd!(
            "library.sidecarScan",
            "Re-read Changed Sidecars Now",
            [],
            None,
            "{listing?: [[path, size, mtimeMicros]] (the photos' folders' .xmp files as listed by the caller, e.g. on a worker thread; see sidecar_watch_folders), at?: seconds (the caller's clock, for the settle time)} — with `rereadChanged` on (library.xmpPreferences), follows the sidecars' size and modification time and, once one has held still for 3 s, re-reads its photos like photo.readMetadataFromFile {onlyChanged: true}: one undo step, the sidecar is not written back. The first scan only records what exists; LightCraft's own writes are not read back; a photo whose automatic write is still waiting (library.retrySidecars) is skipped and reported once (conflict policy: #2603) → {updated: [id], unchanged, failed: [{id, error}], skipped: [id], waiting}",
            always,
            |s, p| {
                let listing: Vec<(String, u64, u64)> = match p.get("listing").and_then(Value::as_array) {
                    Some(l) => l.iter().filter_map(|e| Some((e.get(0)?.as_str()?.to_string(), e.get(1)?.as_u64()?, e.get(2)?.as_u64()?))).collect(),
                    None => crate::sidecar::watch::list_sidecars(&s.sidecar_watch_folders()),
                };
                let at = p.get("at").and_then(Value::as_f64).unwrap_or_else(crate::sidecar::watch::now_secs);
                s.scan_sidecars(&listing, at)
            }
        ),
        cmd!("library.toggleAutoWriteXmp", "Automatically Write Changes into XMP", ["File"], None, "{} → {autoWrite}", always, |s, _| {
            let on = !s.xmp.auto_write;
            prefs(s, &json!({"autoWrite": on}))
        }),
    ]
}
