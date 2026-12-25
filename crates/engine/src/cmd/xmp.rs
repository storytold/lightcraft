//! XMP sidecar commands: save/read metadata to/from files, sidecar preferences.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Op, Photo, PhotoId};
use lightcraft_meta::RegionFrame;
use serde_json::{Value, json};

use super::folder_metadata::unchanged_for_read;
use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::import::ImportWarning;
use crate::sidecar::{SidecarData, SidecarLookup, SidecarNaming};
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

/// The photos a Read Metadata from File reads, as they were when it was planned.
pub struct ReadPlan {
    items: Vec<ReadItem>,
    /// The catalog revision and the library's preferences the lookups were worked out with.
    planned_at: (u64, SidecarNaming, RegionFrame),
}

/// One photo of a [`ReadPlan`].
struct ReadItem {
    id: PhotoId,
    /// `None` when the library has no photo of this id.
    photo: Option<Arc<Photo>>,
    lookup: SidecarLookup,
}

/// What the files of one photo gave.
pub type FileRead = Result<Option<(SidecarData, PathBuf, Vec<ImportWarning>)>>;

impl ReadPlan {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The first of the three steps of `photo.readMetadataFromFile`: which photos it reads and where their sidecars are
/// looked for. No file is touched. The command does the three in one go; the app does [`read_files`] on a worker thread.
pub fn plan_read(s: &Session, p: &Value) -> Result<ReadPlan> {
    let ids = s.targets(p)?;
    // once for all of them: per photo it is a pass over the whole catalog (issue #6837)
    let lookups = s.sidecar_lookups(&ids);
    let items = ids.into_iter().zip(lookups).map(|(id, lookup)| ReadItem { id, photo: s.catalog.photo(id).cloned(), lookup }).collect();
    Ok(ReadPlan { items, planned_at: planned_at(s) })
}

fn planned_at(s: &Session) -> (u64, SidecarNaming, RegionFrame) {
    (s.catalog.revision, s.xmp.naming, s.xmp.region_frame)
}

/// Read and parse the files of `plan`'s photos, in order. `cancel` is checked before each photo: once it is set, the
/// photos left have no entry. `progress` is told how many are done.
pub fn read_files(plan: &ReadPlan, cancel: &AtomicBool, progress: &dyn Fn(usize)) -> Vec<FileRead> {
    let mut found = Vec::with_capacity(plan.items.len());
    for item in &plan.items {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        found.push(match &item.photo {
            Some(photo) => crate::sidecar::read_sidecar_file(photo, item.lookup),
            None => Err(lightcraft_catalog::CatalogError::NoPhoto(item.id).into()),
        });
        progress(found.len());
    }
    found
}

/// Commit what [`read_files`] found as one undo step → the command's result. A photo edited, deleted or moved since
/// `plan`, or whose sidecar has another name since, keeps what it has and is in `failed`. A read stopped early commits
/// what it had read, and its result says so (`cancelled`, `done`, `total`). Must run inside a command
/// (`Session::skip_auto_write`).
pub fn apply_read(s: &mut Session, plan: ReadPlan, found: Vec<FileRead>) -> Result<Value> {
    let (total, done) = (plan.items.len(), found.len());
    let lookups = (plan.planned_at != planned_at(s)).then(|| s.sidecar_lookups(&plan.items.iter().map(|i| i.id).collect::<Vec<_>>()));
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut failed = Vec::new();
    let mut warnings = Vec::new();
    for (n, (item, found)) in plan.items.into_iter().zip(found).enumerate() {
        let id = item.id;
        let same = lookups.as_ref().is_none_or(|now| {
            now.get(n) == Some(&item.lookup)
                && match (s.catalog.photo(id), &item.photo) {
                    (Some(now), Some(then)) => unchanged_for_read(now, then),
                    (now, then) => now.is_none() && then.is_none(),
                }
        });
        if !same {
            failed.push(json!({"id": id.0, "error": "the photo changed while its metadata was being read: read it again"}));
            continue;
        }
        match found.and_then(|f| f.map(|(sc, from, warnings)| Ok((s.sidecar_op(id, sc)?, from, warnings))).transpose()) {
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
    if done < total {
        result["cancelled"] = json!(true);
        result["done"] = json!(done);
        result["total"] = json!(total);
    }
    Ok(result)
}

fn read(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan_read(s, p)?;
    let found = read_files(&plan, &AtomicBool::new(false), &|_| {});
    apply_read(s, plan, found)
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
            "detect" => RegionFrame::Detect,
            "stored" => RegionFrame::Stored,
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
                "{ids?} — writes each photo's XMP sidecar (metadata + develop settings) next to the original, merged into an existing one (other apps' data kept; an unreadable one is backed up first) → {written: [path], merged: [path], backups: [{path, backup}], failed}",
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
                "{ids?, wait?: true — in the app: finish before returning, instead of reading in the background} — reads each photo's XMP sidecar, or when there is none the packet import takes from the original (the XMP embedded in a raw, DNG, HEIF, PSD, JPEG XL, PNG, TIFF, WebP or JPEG, else, except for a JPEG, one written from a rating its Exif states; a JPEG's packet is read from its header alone): metadata, and develop settings only from a sidecar or a raw's embedded packet (the settings in a rendered file's packet are already in its pixels and are not applied), one undo step; never writes the sidecar, even with auto-write on; JPEG uses the first complete standard XMP APP1 before SOS/EOI, within 16 MiB of headers and 4096 marker/fill steps; an unreadable sidecar fails without embedded fallback; a virtual copy is not read (its settings live only in the library) and lands in `failed`, the rest are read. The app reads on a worker thread with a row in the activity stack (`readMetadata`): from its menu the reply is {background: true, count}, a control request is answered when the read ends; a photo edited meanwhile keeps the edit and lands in `failed`, and a stopped read commits what it had read → {read, failed, warnings?: [{path, code, profile?, mode?, fields?}], cancelled?, done?, total?}",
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
