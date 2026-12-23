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
    let mut faces_not_written = Vec::new();
    let ids = s.targets(p)?;
    let owners = crate::sidecar::StemOwners::among(&s.catalog, &ids);
    for id in ids {
        match s.save_sidecar_with(id, &owners) {
            Ok(r) => {
                let path = r.path.display().to_string();
                if r.merged {
                    merged.push(path.clone());
                }
                if r.faces_left {
                    faces_not_written.push(json!({"id": id.0, "path": path, "error": "the file's orientation can't be read, so its face regions and names were not written; the sidecar's are left as they are"}));
                }
                if let Some(b) = r.backup {
                    backups.push(json!({"path": path, "backup": b.display().to_string()}));
                }
                written.push(path);
            }
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    Ok(json!({"written": written, "merged": merged, "backups": backups, "failed": failed, "facesNotWritten": faces_not_written}))
}

fn read(s: &mut Session, p: &Value) -> Result<Value> {
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut failed = Vec::new();
    let mut warnings = Vec::new();
    for id in s.targets(p)? {
        match s.read_sidecar_op_with_warnings(id) {
            Ok(Some((op, from, mut photo_warnings))) => {
                ops.push(op);
                read.push(json!({"id": id.0, "from": from.display().to_string()}));
                warnings.append(&mut photo_warnings);
            }
            Ok(None) => failed.push(json!({"id": id.0, "error": "no XMP sidecar or embedded XMP"})),
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    if !ops.is_empty() {
        s.commit_keeping_wb("Read Metadata from File", Op::Batch { ops })?;
        // Don't auto-write the sidecars just read: that would add our `lc:settings` to one that had
        // only another app's `crs:` settings, and later reads prefer `lc:settings`, so that app's
        // next edits would be ignored (issue #934). The next edit, or Save Metadata, writes them.
        s.skip_auto_write = true;
    }
    let mut result = json!({"read": read, "failed": failed});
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
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.saveMetadataToFile",
                "Save Metadata to File",
                ["Photo", "Metadata"],
                Some("Cmd+S"),
                "{ids?} — writes each photo's XMP sidecar (metadata + develop settings) next to the original, merged into an existing one (other apps' data kept; an unreadable one is backed up first) → {written: [path], merged: [path], backups: [{path, backup}], failed, facesNotWritten: [{id, path, error}] (written without the photo's face regions and names, its file's orientation unreadable; the sidecar's are kept)}",
                has_selection,
                save
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.readMetadataFromFile",
                "Read Metadata from File",
                ["Photo", "Metadata"],
                None,
                "{ids?} — reads each photo's XMP sidecar, or when there is none the packet import takes from the original (the XMP embedded in a raw, DNG, HEIF, PSD, JPEG XL, PNG, TIFF, WebP or JPEG, else, except for a JPEG, one written from a rating its Exif states; a JPEG's packet is read from its header alone): metadata, and develop settings only from a sidecar or a raw's embedded packet (the settings in a rendered file's packet are already in its pixels and are not applied), one undo step; never writes the sidecar, even with auto-write on; JPEG uses the first complete standard XMP APP1 before SOS/EOI, within 16 MiB of headers and 4096 marker/fill steps; an unreadable sidecar fails without embedded fallback → {read, failed, warnings?: [{path, code, profile?, mode?, fields?}]}",
                has_selection,
                read
            )
        },
        cmd!(
            "library.xmpPreferences",
            "XMP Sidecar Preferences",
            [],
            None,
            "{autoWrite?: bool, naming?: stem (IMG_1.xmp, default) | full (IMG_1.CR3.xmp), regionFrame?: detect (default: tell from the size the regions were drawn on) | stored (face regions without a rotation are on the photo as stored, before its orientation turns it; applies to photos imported or read from file afterwards, such as with photo.readMetadataFromFile)}; an unknown value or a wrong type refuses the whole call and changes nothing → current preferences (saved with the library)",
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
        cmd!("library.toggleAutoWriteXmp", "Automatically Write Changes into XMP", ["File"], None, "{} → {autoWrite}", always, |s, _| {
            let on = !s.xmp.auto_write;
            prefs(s, &json!({"autoWrite": on}))
        }),
    ]
}
