//! XMP sidecar commands: save/read metadata to/from files, sidecar preferences.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::folder_metadata::{same_file_facts, unchanged_for_read};
use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::media::FileProbe;
use crate::sidecar::{OriginalProbe, PacketRead, SidecarLookup, SidecarNaming, acquire_packet};
use crate::sync::FileStamp;
use crate::{Result, Session};

/// Why a photo is left unread when it was edited, its file changed, or another sidecar became its own, while its files
/// were read.
const CHANGED_WHILE_READ_FILES: &str = "the photo, or which sidecar is its own, changed while its metadata was being read \
     (an edit, or an update made in the background): read it again";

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
    let items = read_plan(s, p)?;
    let files = read_files(read_probe(s).as_ref(), &items, &AtomicBool::new(false), &|_| {});
    read_apply(s, p, files)
}

/// A photo whose metadata `photo.readMetadataFromFile` reads: the photo as it was when the read was planned, and where to
/// look for its sidecar.
#[derive(Clone)]
pub struct ReadItem {
    id: PhotoId,
    photo: Option<Arc<Photo>>,
    lookup: SidecarLookup,
}

/// What [`read_files`] found for one photo: its packet and the probe of its original, to be merged by [`read_apply`].
pub struct ReadFiles {
    id: PhotoId,
    /// The photo as it was when the read was planned: the read is dropped if it is not that photo any more.
    photo: Option<Arc<Photo>>,
    lookup: SidecarLookup,
    /// The original's stamp from before anything was read.
    stamp: Option<FileStamp>,
    read: std::result::Result<Option<PacketRead>, String>,
    probe: OriginalProbe,
}

/// The photos `p` targets (`ids`, else the selection) as `photo.readMetadataFromFile` reads them, each with where to look
/// for its sidecar. No file-system calls. [`read_files`] reads their files without the session, and [`read_apply`]
/// commits what came of it: the app does the first on a worker, and the command does all three at once.
pub fn read_plan(s: &Session, p: &Value) -> Result<Vec<ReadItem>> {
    let ids = s.targets(p)?;
    let lookups = s.sidecar_lookups(&ids);
    Ok(ids.into_iter().zip(lookups).map(|(id, lookup)| ReadItem { id, photo: s.catalog.photo(id).cloned(), lookup }).collect())
}

/// The session's file probe, to [`read_files`] with on a worker thread (`None` without file access).
pub fn read_probe(s: &Session) -> Option<FileProbe> {
    s.media.file_probe.clone()
}

/// Read each planned photo's packet (its sidecar, or the packet embedded in its original) and probe its original in full,
/// as a reread does: the file may have changed since it was catalogued. Doesn't touch the session. `progress(done)` is
/// called after each photo; once `cancel` is set no further file is read, and the photos not reached come back as errors
/// (left unchanged by [`read_apply`]).
pub fn read_files(probe: Option<&FileProbe>, items: &[ReadItem], cancel: &AtomicBool, progress: &dyn Fn(usize)) -> Vec<ReadFiles> {
    items
        .iter()
        .enumerate()
        .map(|(done, item)| {
            let mut found =
                ReadFiles { id: item.id, photo: item.photo.clone(), lookup: item.lookup, stamp: None, read: Ok(None), probe: Default::default() };
            match &item.photo {
                _ if cancel.load(Ordering::Relaxed) => found.read = Err("stopped before its files were read".into()),
                None => found.read = Err(lightcraft_catalog::CatalogError::NoPhoto(item.id).to_string()),
                Some(photo) => {
                    if let Source::File { path } = &photo.source {
                        found.stamp = FileStamp::read(path);
                    }
                    found.read = acquire_packet(photo, item.lookup, item.lookup.region_frame);
                    if let Ok(Some(read)) = &found.read {
                        found.probe = OriginalProbe::whole(read.original(), probe);
                    }
                }
            }
            progress(done + 1);
            found
        })
        .collect()
}

/// Commit what [`read_files`] read, as `photo.readMetadataFromFile` does: one undo step. A photo that was deleted, edited
/// or updated meanwhile, whose file changed, or that is read for other preferences than the library has now, is left as it
/// is and listed in `failed`: the read would put the sidecar over the edit. So is one whose sidecar is looked for in
/// another place now: the naming preference changed, or a file that owns the shared sidecar was imported or removed.
///
/// `p` is the command's parameters. `onlyChanged` is for a caller that re-reads sidecars other apps may have touched: a
/// photo whose sidecar says what the catalog already has gets no op, so no undo step and no log record.
pub fn read_apply(s: &mut Session, p: &Value, files: Vec<ReadFiles>) -> Result<Value> {
    let only_changed = p.get("onlyChanged").and_then(Value::as_bool).unwrap_or(false);
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut unchanged = Vec::new();
    let mut failed = Vec::new();
    let mut warnings = Vec::new();
    let lookups = s.sidecar_lookups(&files.iter().map(|f| f.id).collect::<Vec<_>>());
    for (ReadFiles { id, photo, lookup, stamp, read: packet, probe }, lookup_now) in files.into_iter().zip(lookups) {
        let result = match packet {
            Err(e) => Err(e),
            Ok(_) if lookup != lookup_now => Err(CHANGED_WHILE_READ_FILES.to_string()),
            Ok(None) => Ok(None),
            Ok(Some(packet)) => {
                let changed = match (s.catalog.photo(id), &photo) {
                    (Some(now), Some(then)) => {
                        !unchanged_for_read(now, then)
                            || !same_file_facts(now, then)
                            || matches!(&now.source, Source::File { path } if FileStamp::read(path) != stamp)
                    }
                    _ => true,
                };
                if changed {
                    Err(CHANGED_WHILE_READ_FILES.to_string())
                } else {
                    s.sidecar_packet_op(id, packet, probe).map(Some).map_err(|e| e.to_string())
                }
            }
        };
        match result {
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
            Err(e) => failed.push(json!({"id": id.0, "error": e})),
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
                "{ids?, onlyChanged?: bool} — reads each photo's XMP sidecar, or when there is none the packet import takes from the original (the XMP embedded in a raw, DNG, HEIF, PSD, JPEG XL, PNG, TIFF, WebP or JPEG, else, except for a JPEG, one written from a rating its Exif states; a JPEG's packet is read from its header alone): metadata, and develop settings only from a sidecar or a raw's embedded packet (the settings in a rendered file's packet are already in its pixels and are not applied), one undo step; never writes the sidecar, even with auto-write on; JPEG uses the first complete standard XMP APP1 before SOS/EOI, within 16 MiB of headers and 4096 marker/fill steps; an unreadable sidecar fails without embedded fallback; a virtual copy is not read (its settings live only in the library) and lands in `failed`, the rest are read; `onlyChanged: true` skips photos whose sidecar changes nothing (no undo step or log record for them) and lists them in `unchanged`; the app reads the files in the background and answers {background: true, count} at once (`wait: true` reads in place), leaving a photo edited meanwhile in `failed` → {read, failed, unchanged?: [{id, from}], warnings?: [{path, code, profile?, mode?, fields?}]}",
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
