//! Synchronize Folder commands (see [`crate::sync`]).

use lightcraft_catalog::query::folder_key;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::sync::{FolderChanges, SyncChoice, SyncInput, SyncMode, SyncProgress, SyncReport, scan_with_mode, synchronize};
use crate::{Result, Session};

fn path(p: &Value, c: &str) -> Result<String> {
    str_param(p, "path").filter(|d| !d.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(c, "missing `path`"))
}

fn mode(p: &Value, c: &str) -> Result<Option<SyncMode>> {
    p.get("mode").map(|v| serde_json::from_value(v.clone()).map_err(|_| bad(c, "mode must be fast or full"))).transpose()
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "folder.scanChanges",
            "Scan Folder for Changes",
            [],
            None,
            "{path, mode?: full (default, including size and sidecar checks) | fast (check known paths by name, still probe new files), disk?: bool (a whole disk or share, or a folder holding disks)} — compare a folder of the library (and the folders inside it) with the disk; changes nothing → {path, mode, sidecars: originals with a listed sidecar in fast mode (contents unchecked), new: [{path, name, format, …}] files the library doesn't have, duplicates: files whose content it already has, unreadable: [{path, error}], changed: [{id, path}] originals with a different byte length at the same path (photo.reload reads them again), missing: [{id, path}] photos whose file is gone, moved: [{id, from, to}] photos whose file is elsewhere in the folder (same content), metadata: [{id, path}] photos whose XMP sidecar was saved after they came in or were last edited here and says something the library doesn't}. Changed originals are reported by folder.scanChanges; use photo.reload to update them. Folder scans skip the library's managed folders.",
            always,
            |s, p| {
                let (input, mode) = plan_scan(s, p)?;
                keep(s, scan_with_mode(input, &SyncProgress::default(), mode))
            }
        ),
        cmd!(
            "folder.synchronize",
            "Synchronize Folder",
            [],
            None,
            "{path, mode?: full | fast, disk?: bool, scanned?: bool, importNew?: true, relinkMoved?: true, removeMissing?: false, readMetadata?: false} — bring a folder of the library up to date with the disk (see folder.scanChanges): import its new files in place, relink photos whose file was renamed or moved within it, move photos whose file is gone to Recently Deleted, read XMP sidecars saved by other apps (the sidecar wins); readMetadata requires full mode. Uses the last folder.scanChanges of the folder in the requested mode (default full, or the reviewed mode with scanned: true) while it is current (the folder still listed, its photos unchanged), else scans again — or, with `scanned: true`, refuses; one undo step, no file is touched → {imported, relinked, removed, read, failed: [[path, error]], warnings?: [{path, code, mode?, fields?}] (what sidecars said that couldn't be carried over, as for library.import)}. Changed originals are reported by folder.scanChanges; use photo.reload to update them. Folder scans skip the library's managed folders.",
            always,
            sync
        ),
    ]
}

/// What `folder.scanChanges` with `p` scans, for [`scan_with_mode`]: on a worker thread in the app, whose window
/// waits for no disk.
pub fn plan_scan(s: &mut Session, p: &Value) -> Result<(SyncInput, SyncMode)> {
    const C: &str = "folder.scanChanges";
    let (path, mode) = (path(p, C)?, mode(p, C)?.unwrap_or_default());
    Ok((SyncInput::new(s, &path, bool_or(p, "disk", false)).map_err(|e| bad(C, e.to_string()))?, mode))
}

/// The answer of `folder.scanChanges`, whose `changes` are kept for `folder.synchronize`
/// ([`Session::keep_folder_changes`]).
pub fn keep(s: &mut Session, changes: FolderChanges) -> Result<Value> {
    let changes = changes.there().map_err(|e| bad("folder.scanChanges", e.to_string()))?;
    let v = serde_json::to_value(&changes).unwrap_or_default();
    s.keep_folder_changes(changes).map_err(|e| bad("folder.scanChanges", e.to_string()))?;
    Ok(v)
}

/// The changes a `folder.synchronize` acts on.
pub enum Changes {
    /// Those of the last scan, which is current.
    Known(FolderChanges),
    /// Those the folder is scanned for first ([`scan_with_mode`]).
    Scan(SyncInput, SyncMode),
}

/// What `folder.synchronize` with `p` acts on, and what it does with it.
pub fn plan(s: &mut Session, p: &Value) -> Result<(Changes, SyncChoice)> {
    const C: &str = "folder.synchronize";
    let path = path(p, C)?;
    let d = SyncChoice::default();
    let choice = SyncChoice {
        import_new: bool_or(p, "importNew", d.import_new),
        relink_moved: bool_or(p, "relinkMoved", d.relink_moved),
        remove_missing: bool_or(p, "removeMissing", d.remove_missing),
        read_metadata: bool_or(p, "readMetadata", d.read_metadata),
    };
    let scanned = bool_or(p, "scanned", false);
    let requested = mode(p, C)?.or_else(|| (!scanned).then_some(SyncMode::Full));
    // Only a kept scan this request can use is taken: another folder's, or one in another mode, stays for the
    // `scanned: true` it was made for, also when this request is refused later.
    let kept =
        s.folder_changes.as_ref().filter(|c| folder_key(&c.path) == folder_key(&path) && requested.is_none_or(|m| m == c.mode)).map(|c| c.mode);
    // (said before a scan is taken or made for nothing; [`crate::sync::SyncJob::start`] refuses it too)
    if choice.read_metadata && requested.or(kept) == Some(SyncMode::Fast) {
        return Err(bad(C, "Reading sidecar updates requires a Full scan"));
    }
    let changes = match kept.and_then(|_| s.take_folder_changes(&path)) {
        Some(c) => Changes::Known(c),
        // the person agreed to what a scan showed: never act on something else
        None if scanned => return Err(bad(C, format!("{path} or the scan mode changed since it was scanned: scan again"))),
        None => {
            let (input, mode) = plan_own_scan(s, p)?;
            Changes::Scan(input, mode)
        }
    };
    Ok((changes, choice))
}

/// What `folder.synchronize` with `p` scans when it acts on no scan made before.
pub fn plan_own_scan(s: &mut Session, p: &Value) -> Result<(SyncInput, SyncMode)> {
    const C: &str = "folder.synchronize";
    let (path, mode) = (path(p, C)?, mode(p, C)?.unwrap_or_default());
    Ok((SyncInput::new(s, &path, bool_or(p, "disk", false)).map_err(|e| bad(C, e.to_string()))?, mode))
}

/// The answer of `folder.synchronize`.
pub fn answer(r: &SyncReport) -> Value {
    let mut done = json!({"imported": r.imported, "relinked": r.relinked, "removed": r.removed, "read": r.read, "failed": r.failed});
    if !r.warnings.is_empty() {
        done["warnings"] = json!(r.warnings);
    }
    // (the folder went away part-way: the rest was not done)
    if r.offline {
        done["offline"] = json!(true);
    }
    done
}

fn sync(s: &mut Session, p: &Value) -> Result<Value> {
    let (changes, choice) = plan(s, p)?;
    let changes = match changes {
        Changes::Known(c) => c,
        Changes::Scan(input, mode) => {
            scan_with_mode(input, &SyncProgress::default(), mode).there().map_err(|e| bad("folder.synchronize", e.to_string()))?
        }
    };
    let folder = changes.path.clone();
    let done = synchronize(s, changes, choice)?;
    // (nothing was done: the same refusal as for a folder that isn't there to begin with)
    if done.offline && done.imported + done.relinked + done.removed + done.read == 0 {
        return Err(bad("folder.synchronize", format!("{folder} is not there any more: nothing was done")));
    }
    Ok(answer(&done))
}
