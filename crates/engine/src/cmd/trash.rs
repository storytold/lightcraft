//! Synchronous command entry points for moving photos' files to the system Trash.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::trash_job::{TrashFinish, TrashPlan};
use crate::{Result, Session};

/// What to do with files on a disk without a Trash.
#[derive(Clone, Copy)]
pub(crate) enum NoTrash {
    Keep,
    Erase,
}

impl NoTrash {
    pub(crate) fn read(params: &Value, command: &str) -> Result<Self> {
        match params.get("noTrash").filter(|v| !v.is_null()).map(Value::as_str) {
            None | Some(Some("keep")) => Ok(Self::Keep),
            Some(Some("delete")) => Ok(Self::Erase),
            _ => Err(bad(command, "`noTrash` is \"keep\" (the default) or \"delete\"")),
        }
    }
}

pub(crate) fn trash_files(s: &mut Session, ids: &[PhotoId], no_trash: NoTrash, command: &str) -> Result<Value> {
    let plan = TrashPlan::new(s, ids, command)?;
    let cancel = AtomicBool::new(false);
    let mut survey = plan.survey(&cancel, None);
    let erase = match no_trash {
        NoTrash::Keep => HashSet::new(),
        NoTrash::Erase => {
            if let Some(previous) = &s.trash_retry_survey {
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
    let TrashFinish { result, recovery, retry_survey } = work.finish(s, command);
    if result.is_ok() {
        retry_survey.remember_for_retry(s, ids);
    }
    s.keep_trash_recovery(recovery);
    result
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
            "{} → {restored, pendingRestores} — retries pending restores outside undo history in this session. If Undo was blocked and Redo is still available, run Redo, clear the obstruction, then run Undo again.",
            always,
            |s, p| {
                const C: &str = "library.retryTrashRestores";
                if !p.as_object().is_some_and(|params| params.is_empty()) {
                    return Err(bad(C, "expected an empty object"));
                }
                let before = s.pending_trash_restores();
                if let Some(why) = s.retry_trash_restores() {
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
            "{id?: photoId, ids?: [photoIds], noTrash?: keep|delete} → {removed, trashed, erased, missing, shared, sidecarsLeft, noTrash: [ids], changedOriginals: [ids], failed: [{id, path, why}], skipped, stopped, pendingRestores} — removes the selected or named photos from the library and moves their originals and unshared XMP sidecars to the system Trash. Works on library photos, including Recently Deleted. Local-only photos are skipped. Trash moves are one undo step and restorations depend on the files still being in the Trash and their original destinations being free. Other photos that use a file or sidecar keep it. A missing file in a reachable folder lets its photo leave. An unreachable folder or a failed move leaves the photo in the library. Files on disks without a Trash stay by default and their photo IDs are returned in noTrash. To erase those files, pass noTrash: \"delete\". If the disk first reports that it has no Trash during the move, retry the reported photos with noTrash: \"delete\". If changedOriginals lists an ID, verify the current file and get fresh approval before retrying. Retry evidence lasts only for this session. Erased files cannot be restored and their sidecars stay. The operation runs on the session thread and stopped is always zero. Unavailable on Windows and in the browser.",
            always,
            |s, p| {
                const C: &str = "photo.trashFiles";
                let params = p.as_object().ok_or_else(|| bad(C, "expected an object"))?;
                if let Some(key) = params.keys().find(|key| !matches!(key.as_str(), "id" | "ids" | "noTrash")) {
                    return Err(bad(C, format!("unknown parameter `{key}`")));
                }
                let no_trash = NoTrash::read(p, C)?;
                let ids = s.targets(p)?;
                trash_files(s, &ids, no_trash, C)
            }
        ),
    ]
}
