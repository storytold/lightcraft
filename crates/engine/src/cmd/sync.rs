//! Synchronize Folder commands (see [`crate::sync`]).

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::sync::{SyncChoice, SyncMode, scan_mode, synchronize};
use crate::{EngineError, Result, Session};

fn path(p: &Value, c: &str) -> Result<String> {
    str_param(p, "path").filter(|d| !d.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(c, "missing `path`"))
}

fn mode(p: &Value, c: &str) -> Result<Option<SyncMode>> {
    p.get("mode").map(|v| serde_json::from_value(v.clone()).map_err(|_| bad(c, "mode must be fast or full"))).transpose()
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "folder.syncExclusions",
            "Folder Sync Exclusions",
            [],
            None,
            "{path} — active subfolder names skipped at every depth when this root is synchronized → {path, names, pending} (pending while the folder record awaits a write retry).",
            always,
            |s, p| {
                let root = path(p, "folder.syncExclusions")?;
                Ok(json!({"path":root,"names":s.catalog.sync_exclusions(&root),"pending":s.sync_exclusions_pending(&root)}))
            }
        ),
        cmd!(
            "folder.setSyncExclusions",
            "Set Folder Sync Exclusions",
            [],
            None,
            "{path, names: [name]} — replace this root's list of subfolders to skip during synchronization. Each name (or **/name/**) matches one complete directory name at any depth. No other patterns. Use [] to clear. Existing photos are left alone.",
            always,
            set_exclusions
        ),
        cmd!(
            query "folder.scanChanges",
            "Scan Folder for Changes",
            [],
            None,
            "{path, mode?: full (default, including size and sidecar checks) | fast (check known paths by name, still probe new files), disk?: bool (a whole disk or share, or a folder holding disks)} — compare a folder of the library (and the folders inside it) with the disk; changes nothing → {path, mode, scanId (pass to folder.synchronize to confirm this preview), sidecars: originals with a listed sidecar in fast mode (contents unchecked), new: [{path, name, format, …}] files the library doesn't have, duplicates: files whose content it already has, unreadable: [{path, error}], changed: [{id, path}] originals with a different byte length at the same path (photo.reload reads them again), missing: [{id, path}] photos whose file is gone, moved: [{id, from, to}] photos whose file is elsewhere in the folder (same content), metadata: [{id, path}] photos whose XMP sidecar was saved after they came in or were last edited here and says something the library doesn't}. Changed originals are reported by folder.scanChanges; use photo.reload to update them. Folder scans skip the library's managed folders and this root's excluded subfolders (folder.syncExclusions).",
            always,
            |s, p| {
                const C: &str = "folder.scanChanges";
                let path = path(p, C)?;
                let changes = scan_mode(s, &path, bool_or(p, "disk", false), mode(p, C)?.unwrap_or_default()).map_err(|e| bad(C, e.to_string()))?;
                s.pending_folder_review.get_or_insert(changes.scan_id);
                let v = serde_json::to_value(&changes).unwrap_or_default();
                s.folder_changes = Some(changes);
                Ok(v)
            }
        ),
        cmd!(
            "folder.synchronize",
            "Synchronize Folder",
            [],
            None,
            "{path, mode?: full | fast, disk?: bool, scanned?: bool, scanId?: number, importNew?: true, relinkMoved?: true, removeMissing?: false, readMetadata?: false} — bring a folder of the library up to date with the disk (see folder.scanChanges): import its new files in place, relink photos whose file was renamed or moved within it, move photos whose file is gone to Recently Deleted, read XMP sidecars saved by other apps (the sidecar wins); readMetadata requires full mode. Uses the last folder.scanChanges of the folder in the requested mode (default full, or the reviewed mode with scanned: true) while it is current (the folder's photos unchanged), else scans again. Pass the reviewed scanId to refuse if that preview is no longer current. After an unconfirmed command scan is replaced, reviewed syncs need scanId for the rest of the session; one undo step, no file is touched → {imported, relinked, removed, read, failed: [[path, error]]}. Changed originals are reported by folder.scanChanges; use photo.reload to update them. Folder scans skip the library's managed folders and this root's excluded subfolders (folder.syncExclusions).",
            always,
            sync
        ),
    ]
}

fn set_exclusions(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.setSyncExclusions";
    let root = path(p, C)?;
    let names = p["names"].as_array().ok_or_else(|| bad(C, "expected a list of subfolder names in 'names'"))?;
    let mut keep = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in names {
        let raw = raw.as_str().ok_or_else(|| bad(C, "expected a subfolder name"))?.trim();
        let name = raw.strip_prefix("**/").and_then(|n| n.strip_suffix("/**")).unwrap_or(raw);
        if matches!(name, "" | "." | "..") || name.contains(['/', '\\', '*', '?', '[', ']']) || name.chars().any(char::is_control) {
            return Err(bad(C, "use a subfolder name such as EXPORTS or **/EXPORTS/**"));
        }
        if seen.insert(crate::sync::exclusion_key(name)) {
            keep.push(name.to_string());
        }
    }
    let previous = s.catalog.sync_exclusions(&root);
    if previous != keep {
        if !keep.is_empty() && s.catalog.sync_photo_ids(&root).is_empty() {
            return Err(bad(C, format!("{root}: no photo in the library was imported from it")));
        }
        let op = s.catalog.sync_exclusions_op(&root, keep);
        s.prepare_upgrade(|journal| journal.needs_snapshot_for(std::slice::from_ref(&op)))?;
        s.commit("Set Folder Sync Exclusions", op)?;
    } else if s.sync_exclusions_pending(&root) {
        // An identical retry adds no operation for run_command to track.
        s.persist()?;
        if s.sync_exclusions_pending(&root) {
            s.flush_log().map_err(|e| EngineError::NotSaved(e.to_string()))?;
        }
    }
    Ok(json!({"path":root,"names":s.catalog.sync_exclusions(&root)}))
}

fn sync(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.synchronize";
    let path = path(p, C)?;
    let d = SyncChoice::default();
    let choice = SyncChoice {
        import_new: bool_or(p, "importNew", d.import_new),
        relink_moved: bool_or(p, "relinkMoved", d.relink_moved),
        remove_missing: bool_or(p, "removeMissing", d.remove_missing),
        read_metadata: bool_or(p, "readMetadata", d.read_metadata),
    };
    let id = p.get("scanId").map(|v| v.as_u64().ok_or_else(|| bad(C, "scanId must be the number returned by folder.scanChanges"))).transpose()?;
    let scanned = id.is_some() || bool_or(p, "scanned", false);
    let requested = mode(p, C)?.or_else(|| (!scanned).then_some(SyncMode::Full));
    // Reject a stale caller without taking the replacement scan away from its reviewer.
    if scanned && let Some(c) = &s.folder_changes {
        if id.or(s.pending_folder_review) != Some(c.scan_id) {
            return Err(bad(C, "the preview was replaced: pass the reviewed scanId from folder.scanChanges or scan again"));
        }
        if requested.is_some_and(|mode| mode != c.mode)
            || lightcraft_catalog::query::sync_root_key(&c.path) != lightcraft_catalog::query::sync_root_key(&path)
        {
            return Err(bad(C, "the folder or scan mode differs from the preview: scan again"));
        }
        if s.pending_folder_review == Some(c.scan_id) {
            s.pending_folder_review = None;
        }
    }
    let changes = match s.take_folder_changes(&path).filter(|c| requested.is_none_or(|m| m == c.mode)) {
        Some(c) => c,
        // the person agreed to what a scan showed: never act on something else
        None if scanned => return Err(bad(C, format!("{path} or the scan mode changed since it was scanned: scan again"))),
        None => scan_mode(s, &path, bool_or(p, "disk", false), requested.unwrap_or_default()).map_err(|e| bad(C, e.to_string()))?,
    };
    let r = synchronize(s, changes, choice)?;
    Ok(json!({"imported": r.imported, "relinked": r.relinked, "removed": r.removed, "read": r.read, "failed": r.failed}))
}
