//! Synchronous command entry points for moving photos' files to the system Trash.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::trash_job::{TrashFinish, TrashPlan, TrashRetryReports, TrashWork};
use crate::{Result, Session};

/// What to do with files on a disk without a Trash.
#[derive(Clone, Copy)]
pub(crate) enum NoTrash<'a> {
    Keep,
    Erase,
    Retry(&'a str),
}

impl<'a> NoTrash<'a> {
    pub(crate) fn read(params: &'a Value, command: &str) -> Result<Self> {
        let mode = match params.get("noTrash").filter(|v| !v.is_null()).map(Value::as_str) {
            None | Some(Some("keep")) => Self::Keep,
            Some(Some("delete")) => Self::Erase,
            _ => return Err(bad(command, "`noTrash` is \"keep\" (the default) or \"delete\"")),
        };
        match params.get("retryOf").filter(|v| !v.is_null()) {
            None => Ok(mode),
            Some(value) if matches!(mode, Self::Erase) => value
                .as_str()
                .filter(|report| !report.is_empty())
                .map(Self::Retry)
                .ok_or_else(|| bad(command, "`retryOf` must be a nonempty report string")),
            Some(_) => Err(bad(command, "`retryOf` requires `noTrash: \"delete\"`")),
        }
    }
}

fn new_report_id(command: &str) -> Result<String> {
    static PROCESS: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(web_time::SystemTime::now()));
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |serial| serial.checked_add(1))
        .map_err(|_| bad(command, "no more Trash retry report IDs are available"))?;
    Ok(format!("{:016x}{serial:016x}", *PROCESS))
}

pub(crate) fn recently_deleted_retry_ids(s: &Session, report: &str, command: &str) -> Result<Vec<PhotoId>> {
    let mut ids: Vec<_> = TrashRetryReports::for_library(s)
        .into_iter()
        .flat_map(|reports| reports.ids(report))
        .filter(|id| s.catalog.photo(*id).is_some_and(|photo| photo.deleted))
        .collect();
    if ids.is_empty() {
        return Err(bad(command, "`retryOf` has no matching photos in Recently Deleted"));
    }
    ids.sort_unstable();
    Ok(ids)
}

pub(crate) fn trash_files(s: &mut Session, ids: &[PhotoId], no_trash: NoTrash<'_>, command: &str) -> Result<Value> {
    trash_files_with_scope(s, ids, no_trash, command, false)
}

/// Move or erase the originals for `ids`, checking write access under any active automation roots.
fn trash_files_with_scope(s: &mut Session, ids: &[PhotoId], no_trash: NoTrash<'_>, command: &str, include_local: bool) -> Result<Value> {
    let previous = TrashRetryReports::for_library(s);
    if let NoTrash::Retry(report) = no_trash
        && (ids.is_empty()
            || !previous.is_some_and(|p| ids.iter().all(|id| p.contains(report, *id, include_local) && s.catalog.photo(*id).is_some())))
    {
        return Err(bad(command, "`retryOf` does not match the requested photos in this library session"));
    }
    for &id in ids {
        if let Some(lightcraft_catalog::Source::File { path }) = s.catalog.photo(id).map(|p| &p.source) {
            crate::file_access::check_write(path).map_err(|e| bad(command, e))?;
        }
    }
    let plan = if include_local { TrashPlan::including_local(s, ids, command) } else { TrashPlan::new(s, ids, command) }?;
    let report = new_report_id(command)?;
    let cancel = AtomicBool::new(false);
    let mut survey = plan.survey(&cancel, None);
    let erase = match no_trash {
        NoTrash::Keep => HashSet::new(),
        NoTrash::Erase | NoTrash::Retry(_) => {
            if let Some(previous) = previous {
                survey.reuse_erase_candidates(previous, ids);
            }
            survey.no_trash_ids().collect()
        }
    };
    // A failing edit must not abort catalog removal after an irreversible unlink.
    if !erase.is_empty() && s.interaction.as_ref().is_some_and(|i| ids.contains(&i.photo)) {
        s.end_interaction()?;
    }
    let work = plan.work(s, survey, &erase, &cancel, None)?;
    finish_work(s, work, &report, command)
}

/// Commit `work`, note what can be retried under `report`, and keep what is left to put back.
fn finish_work(s: &mut Session, work: TrashWork, report: &str, command: &str) -> Result<Value> {
    let TrashFinish { mut result, lost_original, recovery, retry_survey } = work.finish(s, command);
    if let Ok(value) = &mut result {
        retry_survey.remember_for_retry(s, report, value);
        // Keep the file disposition and recovery guidance even when saving the catalog fails.
        if lost_original || value["sidecarsLost"].as_array().is_some_and(|files| !files.is_empty()) || value["erased"].as_u64().is_some_and(|n| n > 0)
        {
            s.not_saved_in_result = true;
        }
    }
    s.keep_trash_recovery(recovery);
    result
}

impl Session {
    /// Erase only files from a Local Trash report after the separate Erase Files confirmation.
    pub fn erase_after_local_trash(&mut self, ids: &[PhotoId], report: &str) -> Result<Value> {
        const C: &str = "photo.trashFiles";
        self.execute_fn(C, |s| trash_files_with_scope(s, ids, NoTrash::Retry(report), C, true))
    }

    /// Finish background Trash work ([`crate::trash_job::ResolvedTrashPlan::work_real`]) as
    /// `photo.trashFiles` does, and save. `c` is the command named in errors. The answer is the
    /// command's: with `retryOf` when files in `noTrash` can be erased by a second call, and with
    /// `notSaved` when the library could not be saved (the files have moved, so the report of
    /// them is not lost). A Local run ([`crate::trash_job::TrashPlan::including_local`]) that
    /// takes records out also has `removedFromMyPhotos`: how many of them were in My Photos.
    pub fn finish_trash(&mut self, work: TrashWork, c: &str) -> Result<Value> {
        self.execute_fn(c, |s| {
            let report = new_report_id(c)?;
            let result = finish_work(s, work, &report, c);
            if result.is_ok() {
                s.not_saved_in_result = true;
            }
            result
        })
    }
}

pub(super) fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "library.lastFailedTrashCommit", "Erased Files After a Failed Trash Commit", [], None,
            "{} → [{id, path, recordRemoved}] — originals permanently erased during the most recent failed Trash catalog commit in this session. recordRemoved describes the record immediately after the failure.",
            always, |s, _| Ok(Value::Array(s.last_failed_trash_commit.clone()))
        ),
        cmd!(
            "library.retryTrashRestores",
            "Retry Restoring Files from Trash",
            [],
            None,
            "{} → {restored, pendingRestores} — retries pending restores outside undo history in this session; refused while files are being moved to the Trash. If Undo was blocked and Redo is still available, run Redo, clear the obstruction, then run Undo again.",
            always,
            |s, p| {
                const C: &str = "library.retryTrashRestores";
                if !p.as_object().is_some_and(|params| params.is_empty()) {
                    return Err(bad(C, "expected an empty object"));
                }
                let before = s.pending_trash_restores();
                if let Some(why) = s.retry_trash_restores()? {
                    return Err(crate::EngineError::Other(format!("{why} ({} still pending)", s.pending_trash_restores())));
                }
                Ok(json!({"restored": before, "pendingRestores": 0}))
            }
        ),
        cmd!(
            "photo.trashFiles",
            "Move Files to Trash",
            [],
            None,
            "{id?: photoId, ids?: [photoIds], noTrash?: keep|delete, retryOf?: string} → {removed, trashed, erased, missing, shared, sidecarsLeft, sidecarsLost: [{path, why}], noTrash: [ids], retryOf?: string, changedOriginals: [ids], failed: [{id, path, why}], skipped, stopped, pendingRestores, notSaved?} — removes photos from the library and moves their originals and unshared XMP sidecars to the system Trash. Targets ids first, then id, then the selection or active photo. Works on library photos, including Recently Deleted. Local-only photos are skipped. Trash moves are one undo step and restorations depend on the files still being in the Trash and their original destinations being free. Other photos that use a file or sidecar keep it. sidecarsLost names sidecars that are gone from their folder without the system saying where they are. A missing file in a reachable folder lets its photo leave. An unreachable folder or a failed move leaves the photo in the library. Files on disks without a Trash stay by default and their photo IDs are returned in noTrash, with a retryOf report ID. For a direct delete, use noTrash: \"delete\" with the selected or named photos. Where the system cannot tell in advance that a disk has no Trash (as on Linux), the first noTrash: \"delete\" call erases nothing: it returns the photo in noTrash with a retryOf, and erasing needs a second call with that report. To retry a report, pass the approved IDs in ids with retryOf and noTrash: \"delete\". The report limits which IDs are allowed without selecting them. If changedOriginals lists an ID, verify the current file and get fresh approval before using the new report. Reports expire when superseded or when this library session ends. Erased files cannot be restored and their sidecars stay. If a file was erased or an original or sidecar has no verified location and the catalog could not be saved, the result still comes back with the save's error as `notSaved` (the change is kept and the save retried). The operation runs on the session thread and stopped is always zero. On Windows, only files on fixed disks with a Recycle Bin can go there. Unavailable in the browser.",
            always,
            |s, p| {
                const C: &str = "photo.trashFiles";
                let params = p.as_object().ok_or_else(|| bad(C, "expected an object"))?;
                if let Some(key) = params.keys().find(|key| !matches!(key.as_str(), "id" | "ids" | "noTrash" | "retryOf")) {
                    return Err(bad(C, format!("unknown parameter `{key}`")));
                }
                let no_trash = NoTrash::read(p, C)?;
                let ids = s.targets(p)?;
                trash_files(s, &ids, no_trash, C)
            }
        ),
    ]
}
