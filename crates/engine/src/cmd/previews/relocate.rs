//! Changing the Smart Previews folder on a worker (issue #7132): Settings > Performance asks with `background`, so
//! moving or deleting thousands of previews (a full copy of each one to another drive) no longer holds the window.
//!
//! A move puts a second copy of each preview in the new folder first ([`crate::smart::place_copies`]: a hard link on
//! the same volume) and leaves the old folder as it is, so photos keep reading their previews there. Only when every
//! complete preview has its copy does the session thread switch the setting (one that could not be copied keeps the
//! old folder, and the copies made go again). A second worker then brings over a preview replaced meanwhile and
//! removes the first copies ([`crate::smart::migrate`], which also moves anything written meanwhile). A stop or a crash before the switch leaves every preview in the
//! folder in use; one after it leaves some in the old folder, as "Leave them" does. A delete switches first and
//! deletes on the worker. While a job runs, another folder change, a Smart Previews build and opening a library are
//! refused.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::{FolderEpoch, location_json, retire_smart_folder};
use crate::activity::{Cancel, TaskGuard, TaskHandle};
use crate::smart::Existing;
use crate::{Result, Session};

/// The refusal of what has to wait for a job that changes the folder.
pub(crate) const BUSY: &str = "Smart previews are moving to another folder. Try again when that finishes.";

/// A folder change running on a worker, kept by the session (the row lasts as long as it does).
pub(crate) struct Relocation {
    task: TaskGuard,
    from: PathBuf,
    to: PathBuf,
    custom: Option<PathBuf>,
    existing: Existing,
    /// The folder as it was when the job started: closing the library advances it, and then the setting is not changed.
    folder: FolderEpoch,
    step: Step,
}

enum Step {
    /// Copies are being put in the new folder: what [`Placed`] the worker reports when it ends.
    Placing(Arc<Mutex<Option<Placed>>>),
    /// The setting has changed; the old folder is being cleared → (moved or deleted, failed).
    Clearing(Arc<Mutex<Option<(usize, Vec<String>)>>>),
}

struct Placed {
    /// It was stopped: the copies made are gone again.
    stopped: bool,
    /// Complete previews that got no copy (why not): the folder does not change, and the copies made are gone again.
    unplaced: Vec<String>,
    copies: Vec<crate::smart::Placed>,
}

/// Start changing the folder from `from` to `to` on a worker. `existing` is Move or Discard (Leave has nothing to
/// do). The previews stay where they are now until it finishes ([`pump`]).
pub(crate) fn start(s: &mut Session, from: PathBuf, to: PathBuf, custom: Option<PathBuf>, existing: Existing) -> Result<Value> {
    let task = s.activity.start(
        "smartPreviewsFolder",
        if existing == Existing::Discard { "Deleting smart previews" } else { "Moving smart previews" },
        Cancel::Yes,
    );
    let folder = FolderEpoch::capture(s);
    let step = if existing == Existing::Discard {
        // nothing to read in the old folder afterwards: the setting changes now
        switch(s, &to, custom.clone())?;
        Step::Clearing(clear(task.handle(), from.clone(), to.clone(), existing, Vec::new())?)
    } else {
        Step::Placing(place(task.handle(), from.clone(), to.clone())?)
    };
    s.smart_relocation = Some(Relocation { task, from, to, custom, existing, folder, step });
    let mut r = location_json(s);
    r["running"] = json!(true);
    Ok(r)
}

fn place(handle: TaskHandle, from: PathBuf, to: PathBuf) -> Result<Arc<Mutex<Option<Placed>>>> {
    let slot = Arc::new(Mutex::new(None));
    let out = slot.clone();
    spawn(move || {
        let placement = crate::smart::place_copies(&from, &to, &|done, total| go(&handle, done, total));
        // a stop is seen here or never: from now on the row can't be stopped until the old folder is cleared
        handle.set_cancellable(false);
        let stopped = handle.is_cancelled();
        let crate::smart::Placement { mut copies, unplaced } = placement;
        if stopped || !unplaced.is_empty() {
            crate::smart::remove_copies(&copies);
            copies.clear();
        }
        *lock(&out) = Some(Placed { stopped, unplaced, copies });
    })?;
    Ok(slot)
}

fn clear(
    handle: TaskHandle,
    from: PathBuf,
    to: PathBuf,
    existing: Existing,
    copies: Vec<crate::smart::Placed>,
) -> Result<Arc<Mutex<Option<(usize, Vec<String>)>>>> {
    let slot = Arc::new(Mutex::new(None));
    let out = slot.clone();
    // a delete can stop (what is left stays in the folder no longer used); the end of a move is only removals of
    // previews that have their second copy, and runs to its end
    handle.set_cancellable(existing == Existing::Discard);
    spawn(move || {
        // (the old folder is no longer written to: what changed there while it was copied is final)
        let stale = crate::smart::refresh_changed(&copies);
        let keep: Vec<PathBuf> = stale.iter().map(|(src, _)| src.clone()).collect();
        let (handled, more) = crate::smart::migrate_tracked(&from, &to, existing, &keep, &|done, total| go(&handle, done, total));
        let mut failed: Vec<String> = stale.into_iter().map(|(_, why)| why).collect();
        failed.extend(more);
        *lock(&out) = Some((handled, failed));
    })?;
    Ok(slot)
}

fn spawn(work: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new()
        .name("lc-smart-folder".into())
        .spawn(work)
        .map(drop)
        .map_err(|e| super::bad("library.smartPreviewsLocation", format!("could not start: {e}")))
}

fn go(handle: &TaskHandle, done: usize, total: usize) -> bool {
    #[cfg(test)]
    tests::wait_at_gate();
    handle.progress(done as u64, total as u64);
    !handle.is_cancelled()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Use `to` from now on: what [`super::smart_location`] does once nothing has to move.
fn switch(s: &mut Session, to: &std::path::Path, custom: Option<PathBuf>) -> Result<()> {
    let whites = s.smart_whites.clone();
    let gate = whites.try_publication()?;
    s.apply_smart_whites();
    retire_smart_folder(s, &gate);
    s.smart_previews_dir = custom;
    s.media.smart_dir = Some(to.to_path_buf());
    drop(gate);
    s.save_prefs()
}

/// Move a running folder change on, on the session thread (after every command, and every frame in the app): once
/// the copies are in place, switch the setting and clear the old folder; once that is done, end the job and keep
/// its result for [`Session::take_smart_relocated`].
pub(crate) fn pump(s: &mut Session) {
    let Some(job) = s.smart_relocation.as_ref() else { return };
    match &job.step {
        Step::Placing(slot) => {
            let Some(placed) = lock(slot).take() else { return };
            if placed.stopped || !placed.unplaced.is_empty() {
                let unchanged = json!({"handled": 0, "failed": placed.unplaced, "stopped": placed.stopped, "changed": false});
                return finish(s, Ok(unchanged));
            }
            if job.folder.check().is_err() {
                // the library closed meanwhile: its setting is not changed, and the old folder keeps its previews
                return finish(s, Err("The library closed before the smart previews were moved; they stay where they were.".into()));
            }
            let (from, to, custom, existing, handle) = (job.from.clone(), job.to.clone(), job.custom.clone(), job.existing, job.task.handle());
            if let Err(e) = switch(s, &to, custom) {
                // the setting is in memory only, or not changed: the old folder keeps its previews either way
                return finish(s, Err(e.to_string()));
            }
            match clear(handle, from, to, existing, placed.copies) {
                Ok(slot) => {
                    if let Some(job) = s.smart_relocation.as_mut() {
                        job.step = Step::Clearing(slot);
                    }
                }
                Err(e) => finish(s, Err(e.to_string())),
            }
        }
        Step::Clearing(slot) => {
            let Some((handled, failed)) = lock(slot).take() else { return };
            let stopped = job.task.is_cancelled();
            finish(s, Ok(json!({"handled": handled, "failed": failed, "stopped": stopped, "changed": true})));
        }
    }
}

fn finish(s: &mut Session, result: std::result::Result<Value, String>) {
    let existing = s.smart_relocation.take().map(|job| job.existing);
    let what = if existing == Some(Existing::Discard) { "discard" } else { "move" };
    s.smart_relocated = Some(result.map(|extra| {
        let mut r = location_json(s);
        if let (Some(r), Some(extra)) = (r.as_object_mut(), extra.as_object()) {
            r.extend(extra.clone());
        }
        r["existing"] = json!(what);
        r
    }));
}

impl Session {
    /// Whether the Smart Previews folder is being changed on a worker ([`relocate`](self)).
    pub fn smart_relocating(&self) -> bool {
        self.smart_relocation.is_some()
    }

    /// What the folder change running on a worker does with the previews: `move` (they stay in use where they are
    /// until it switches) or `discard` (the new folder is in use already).
    pub fn smart_relocation_mode(&self) -> Option<&'static str> {
        self.smart_relocation.as_ref().map(|job| if job.existing == Existing::Discard { "discard" } else { "move" })
    }

    /// The result of the last folder change that ran on a worker, once: as the command's answer without
    /// `background` (`{path, …, handled, failed}`, plus `stopped`, `existing`: move or discard, and `changed`: false when
    /// a move ended before the setting changed, stopped or with previews it could not copy, listed in `failed`), or
    /// why it failed.
    pub fn take_smart_relocated(&mut self) -> Option<std::result::Result<Value, String>> {
        self.smart_relocated.take()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Condvar, Mutex, PoisonError};

    /// Holds each step of a folder change while a test keeps it shut.
    static GATE: Mutex<bool> = Mutex::new(false);
    static OPENED: Condvar = Condvar::new();

    pub(crate) struct Shut;

    /// Keep every folder change waiting before its next preview until the returned value is dropped. One test at a
    /// time holds it (`SERIAL`).
    /// (`Shut` first: a tuple drops in order, so the gate opens before the next test can take `SERIAL` and shut it)
    pub(crate) fn shut() -> (Shut, std::sync::MutexGuard<'static, ()>) {
        static SERIAL: Mutex<()> = Mutex::new(());
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        *GATE.lock().unwrap_or_else(PoisonError::into_inner) = true;
        (Shut, serial)
    }

    impl Drop for Shut {
        fn drop(&mut self) {
            *GATE.lock().unwrap_or_else(PoisonError::into_inner) = false;
            OPENED.notify_all();
        }
    }

    pub(super) fn wait_at_gate() {
        let shut = GATE.lock().unwrap_or_else(PoisonError::into_inner);
        // (bounded, so a test that fails while holding it doesn't strand the worker)
        let _ = OPENED.wait_timeout_while(shut, std::time::Duration::from_secs(30), |shut| *shut);
    }
}
