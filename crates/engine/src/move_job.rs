//! Moving photos to another folder on disk (`photo.moveToFolder`) as a job in two halves, so the
//! app can run the slow part on a worker thread: copying a large raw or video to a NAS takes as
//! long as the network needs, and no frame should wait for it.
//!
//! * [`start`] (on the session): the sort `photo.checkMove` makes (Local photos, files missing or
//!   offline, names taken; one look at each file), the plan, and the activity row.
//! * [`MoveWork::run`] (anywhere): the checks that read the disk (the folder, each file, names
//!   already taken there), the record of the move ([`crate::move_intent`]), then the files, one at
//!   a time, reporting progress to the activity row.
//! * [`MoveFinish::finish`] (on the session): the library follows the files that moved, as one
//!   undo step.
//!
//! While a move runs, the session refuses anything else that moves files or opens another library
//! ([`Session::refuse_while_moving`]), and doesn't write the XMP sidecars of the photos on their way
//! (they're written once the move ends, at the new place).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use lightcraft_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard, TaskHandle};
use crate::cmd::bad;
use crate::move_intent::MoveRecord;
use crate::rename::{BatchMoveError, MoveFs, RealFs, RenamePlan, StemShares, folded_path};
use crate::{EngineError, Result, Session};

const C: &str = "photo.moveToFolder";

/// The files of a move in progress; the session holds it weakly ([`Session::moving`]), so the move
/// ends for the session when its [`MoveFinish`] goes, however it goes.
#[derive(Debug, Default)]
pub struct MoveTicket {
    /// The old paths, folded (see [`folded_path`]).
    paths: HashSet<String>,
}

impl MoveTicket {
    fn holds(&self, path: &str) -> bool {
        self.paths.contains(&folded_path(path))
    }
}

/// The half of a move that reads and writes the disk ([`MoveWork::run`]); `Send`, for a worker.
pub struct MoveWork {
    folder: String,
    /// (from, to), one per file (a master and its virtual copies move once).
    moves: Vec<(String, String)>,
    /// Where the record of the move goes; `None` for a library without a folder of its own.
    library: Option<PathBuf>,
    /// How each file stands to its stem sidecar, decided on the session before anything moves.
    shares: StemShares,
    task: TaskHandle,
}

/// What [`MoveWork::run`] did, for [`MoveFinish::finish`].
pub struct MoveOutcome(Ran);

enum Ran {
    /// Nothing moved, and why (a name taken, a file offline…).
    Refused(String),
    /// Every file moved.
    Moved { record: Option<MoveRecord> },
    /// The worker died part-way and left no outcome: the disk says what moved (its record stays
    /// where it is).
    Died,
    /// A file couldn't move: the earlier ones were moved back (what couldn't be is in `error`).
    Failed { error: BatchMoveError, record: Option<MoveRecord> },
}

/// The half of a move that brings the library along ([`MoveFinish::finish`]); it holds the
/// activity row and the session's [`MoveTicket`].
pub struct MoveFinish {
    folder: String,
    plans: Vec<RenamePlan>,
    /// The photos asked for that go (a virtual copy counted, though it moves with its master's file).
    movable: usize,
    /// The photos left out as `skip` asked (`{id, name, kind}`), for the result.
    skipped: Vec<Value>,
    /// The same as the worker's, kept with the undo step so its undo and redo move each stem sidecar alike.
    shares: StemShares,
    identity: Arc<()>,
    ticket: Arc<MoveTicket>,
    guard: TaskGuard,
}

impl std::fmt::Debug for MoveFinish {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveFinish").field("folder", &self.folder).field("files", &self.plans.len()).finish()
    }
}

/// What [`start`] made of a move.
// one per move, taken apart at once: boxing the job would only add an allocation
#[allow(clippy::large_enum_variant)]
pub enum Started {
    /// The files to move: the work for a worker, and the half that finishes on the session.
    Job(MoveWork, MoveFinish),
    /// Nothing to move (every photo is there already or skipped): the result, `{moved: 0, files: 0, folder, skipped}`.
    Nothing(Value),
}

impl Started {
    /// The job, if there is one.
    pub fn job(self) -> Option<(MoveWork, MoveFinish)> {
        match self {
            Started::Job(work, finish) => Some((work, finish)),
            Started::Nothing(_) => None,
        }
    }
}

/// Plan the move `p` asks for (`{folder, ids?, skip?}`; the selection by default), sorted as
/// `photo.checkMove` sorts it ([`crate::move_check::sort`]): a photo that can't go refuses the move
/// unless it is in `skip`. [`Started::Nothing`] when every photo is in that folder already or skipped.
pub fn start(s: &mut Session, p: &Value) -> Result<Started> {
    let folder = crate::cmd::browse::folder_param(p, "folder").ok_or_else(|| bad(C, "missing folder"))?;
    let dir = Path::new(folder);
    s.refuse_while_moving()?;
    // refused before anything touches the disk, as it always was (one look at one folder; the
    // worker looks again before the first file moves)
    if !dir.is_dir() {
        return Err(EngineError::Other(format!(
            "“{}” is not a folder (offline, moved or deleted?). Choose another folder",
            crate::move_check::folder_name(folder)
        )));
    }
    let ids = s.targets(p).map_err(|e| match e {
        EngineError::BadParams { cmd, msg } if cmd.is_empty() => bad(C, msg),
        e => e,
    })?;
    if ids.is_empty() {
        return Err(EngineError::Other("There are no photos to move. Select some first".into()));
    }
    // the same sort as `photo.checkMove`: photos in `skip` stay put and the rest move
    let skip = crate::move_check::skip_param(p)?;
    let sorted = crate::move_check::sort(s, dir, &ids, &skip, false)?;
    if !sorted.problems.is_empty() {
        return Err(EngineError::Other(crate::move_check::refusal(folder, &sorted.problems)));
    }
    let skipped: Vec<Value> = sorted.skipped.iter().map(crate::move_check::Left::json).collect();
    let plans = sorted.plans;
    let movable = sorted.movable;
    if plans.is_empty() {
        return Ok(Started::Nothing(json!({"moved": 0, "files": 0, "folder": folder, "skipped": skipped})));
    }
    // a sidecar repair left by an earlier step goes first, as before any file move
    s.repair_sidecars_with(&RealFs)?;
    let moves: Vec<(String, String)> = plans.iter().filter_map(|pl| Some((pl.from_path.clone()?, pl.to_path.clone()?))).collect();
    let shares = s.stem_shares(&RealFs, &moves);
    let ticket = Arc::new(MoveTicket { paths: moves.iter().map(|(from, _)| folded_path(from)).collect() });
    s.moving = Arc::downgrade(&ticket);
    let guard = s.activity.start("move", "Moving photos", Cancel::No);
    guard.progress(0, moves.len() as u64);
    let library = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
    let work = MoveWork { folder: folder.to_string(), moves, library, shares: shares.clone(), task: guard.handle() };
    let finish = MoveFinish { folder: folder.to_string(), plans, movable, skipped, shares, identity: Arc::clone(&s.library_identity), ticket, guard };
    Ok(Started::Job(work, finish))
}

impl MoveWork {
    /// Do the move on the disk (blocking: on a worker thread in the app).
    pub fn run(self) -> MoveOutcome {
        self.run_with(&RealFs)
    }

    pub(crate) fn run_with(self, fs: &dyn MoveFs) -> MoveOutcome {
        let MoveWork { folder, moves, library, shares, task } = self;
        if !Path::new(&folder).is_dir() {
            return MoveOutcome(Ran::Refused(format!(
                "Nothing was moved. “{}” is not a folder (offline, moved or deleted?). Choose another folder",
                crate::move_check::folder_name(&folder)
            )));
        }
        let mut clashes = Vec::new();
        for (from, to) in &moves {
            if !fs.is_file(Path::new(from)) {
                return MoveOutcome(Ran::Refused(format!(
                    "Nothing was moved. {} is missing or offline. To go on: reconnect the disk or use File → Find Missing Photos…, or leave this photo out of the move.",
                    name_of(from)
                )));
            }
            if fs.exists(Path::new(to)) {
                clashes.push(name_of(to));
            }
        }
        if !clashes.is_empty() {
            return MoveOutcome(Ran::Refused(clash_message(&clashes, &folder)));
        }
        // the record goes first: whatever stops this from here on, the record names the files
        let record = match library.as_deref().map(|dir| crate::move_intent::write(dir, &moves)).transpose() {
            Ok(r) => r,
            Err(e) => return MoveOutcome(Ran::Refused(format!("can't note the move in the library ({e}): nothing was moved"))),
        };
        let total = moves.len() as u64;
        let ran = crate::rename::move_all_shared_with(fs, &moves, &shares, &mut |k, (from, _)| {
            task.progress(k as u64, total);
            task.detail(&name_of(from));
        });
        match ran {
            Ok(()) => {
                task.progress(total, total);
                MoveOutcome(Ran::Moved { record })
            }
            Err(error) => MoveOutcome(Ran::Failed { error, record }),
        }
    }
}

/// The worker's refusal when names became taken in the folder after [`start`] looked: the same
/// words as [`crate::move_check::refusal`].
fn clash_message(names: &[String], folder: &str) -> String {
    let verb = if names.len() == 1 { "is" } else { "are" };
    format!(
        "Nothing was moved. {} {verb} already in “{}”. To go on: rename the clashing photos, or leave these photos out of the move.",
        names.join(", "),
        crate::move_check::folder_name(folder)
    )
}

fn name_of(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

impl MoveFinish {
    /// How many files the move is for.
    pub fn files(&self) -> usize {
        self.plans.len()
    }

    /// The activity row's id (`activity.list`).
    pub fn task_id(&self) -> u64 {
        self.guard.id()
    }

    /// The worker died part-way (a panic, logged; this path runs only then) and left no outcome: the move is over for the
    /// session. The library follows the files that reached the new place (and are gone from the
    /// old one); the sidecars held back meanwhile are written where their photos now are.
    pub fn abandon(self, s: &mut Session) -> Result<Value> {
        self.finish(s, MoveOutcome(Ran::Died))
    }

    /// Point the photos whose files moved at their new place, as one undo step (labelled as
    /// before: "Move 3 Photos to “Porto”", counting virtual copies). `{moved, files, folder, skipped}` (`moved` in photos, `files` the files moved, what the interface counts);
    /// an error when nothing moved (`Refused`, `Failed`: the files went back, or the library
    /// follows those that couldn't). The sidecars held back meanwhile are written after.
    pub fn finish(self, s: &mut Session, out: MoveOutcome) -> Result<Value> {
        let MoveFinish { folder, plans, movable, skipped, shares, identity, ticket, guard } = self;
        // the move is over for the session: other file work, and these photos' sidecars, may go on
        drop(ticket);
        drop(guard);
        let held: Vec<PhotoId> = std::mem::take(&mut s.held_sidecars).into_iter().collect();
        if !Arc::ptr_eq(&identity, &s.library_identity) {
            // (opening a library is refused while a move runs)
            return Err(EngineError::Other(
                "the library changed while photos were being moved: the files are in their new folder, but the library still points at the old places (File ▸ Find Missing Photos… relinks them)".into(),
            ));
        }
        let r = match out.0 {
            Ran::Refused(why) => Err(EngineError::Other(why)),
            Ran::Failed { error, record } => {
                let op = Op::Batch { ops: s.set_file_ops(&plans) };
                let steps = s.commits();
                let (message, _, followed) = s.follow_stuck(&op, error, true);
                s.keep_stem_shares(steps, shares);
                // (a library that could not follow keeps the record)
                if followed {
                    s.settle_moves(record);
                }
                Err(EngineError::Other(message))
            }
            Ran::Moved { record } => s.follow_moved(&folder, &plans, Some(movable), shares, record),
            Ran::Died => {
                let arrived: Vec<RenamePlan> = plans
                    .into_iter()
                    .filter(|pl| match (&pl.from_path, &pl.to_path) {
                        (Some(from), Some(to)) => !Path::new(from).is_file() && Path::new(to).is_file(),
                        _ => false,
                    })
                    .collect();
                s.follow_moved(&folder, &arrived, None, shares, None)
            }
        };
        // (a sidecar write the person switched off meanwhile isn't made now)
        if s.xmp.auto_write {
            s.auto_write_sidecar_ids(held);
        }
        r.map(|mut v| {
            v["skipped"] = Value::Array(skipped);
            v
        })
    }
}

fn label(n: usize, folder: &str) -> String {
    let name = Path::new(folder).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| folder.to_string());
    format!("Move {n} Photo{} to “{name}”", if n == 1 { "" } else { "s" })
}

impl Session {
    /// The library follows the files `done` moved: one undo step. When it can't (a failed
    /// commit), the files go back (the record covers a stop meanwhile). `moved` reports `photos`
    /// (the photos asked for, when every file moved), or else the photos that followed.
    fn follow_moved(
        &mut self,
        folder: &str,
        done: &[RenamePlan],
        photos: Option<usize>,
        shares: StemShares,
        record: Option<MoveRecord>,
    ) -> Result<Value> {
        let ops = self.set_file_ops(done);
        // photos as the person sees them (a virtual copy is one, though it moves with its master's file), not files
        let photos = photos.unwrap_or(ops.len());
        if ops.is_empty() {
            self.settle_moves(record);
            return Ok(json!({"moved": 0, "files": 0, "folder": folder}));
        }
        let steps = self.commits();
        match self.commit(&label(ops.len(), folder), Op::Batch { ops }) {
            Ok(()) => {
                self.settle_moves(record);
                self.keep_stem_shares(steps, shares);
                Ok(json!({"moved": photos, "files": done.len(), "folder": folder}))
            }
            Err(err) => {
                // the library can't follow: the files go back, each stem sidecar as it went
                let back: Vec<(String, String)> = done.iter().rev().filter_map(|pl| Some((pl.to_path.clone()?, pl.from_path.clone()?))).collect();
                match crate::rename::move_all_shared(&RealFs, &back, &shares) {
                    Ok(()) => {
                        self.settle_moves(record);
                        Err(err)
                    }
                    // the files stay at the new place and the library doesn't point there: the record stays
                    Err(e) => Err(EngineError::Other(format!("{err}; the moved files could not all be moved back: {}", e.message))),
                }
            }
        }
    }

    /// The move running in the background, if any.
    pub fn move_running(&self) -> bool {
        self.moving.strong_count() > 0
    }

    /// Anything else that moves files, or opens another library, waits for a running move: the
    /// two would work on the same files, and the move's photos belong to this library.
    pub(crate) fn refuse_while_moving(&self) -> Result<()> {
        if self.move_running() {
            return Err(EngineError::MoveInProgress("photos are being moved to another folder: wait for the move to finish".into()));
        }
        Ok(())
    }

    /// The photos `op` removes whose file is on its way to another folder (the undo of its import,
    /// Delete Permanently, Empty Recently Deleted, the import's purge of a trashed photo), or
    /// points at another file (Convert to DNG, Find Missing Photos, Locate, a Synchronize relink,
    /// the undo of any of them): the move's finish finds no photo at the old place to point at the
    /// new one, and a later undo would bring the photo back at a path the files have left.
    pub(crate) fn detached_moving_photos(&self, op: &Op) -> Vec<PhotoId> {
        let mut found = Vec::new();
        if !self.move_running() {
            return found;
        }
        let mut pending = vec![op];
        while let Some(op) = pending.pop() {
            match op {
                Op::Batch { ops } => pending.extend(ops),
                Op::RemovePhoto { id } | Op::Relink { id, .. } => {
                    if let Some(Source::File { path }) = self.catalog.photo(*id).map(|p| &p.source)
                        && self.is_moving(path)
                        && !found.contains(id)
                    {
                        found.push(*id);
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// Refuse a change that would detach `moving` (see [`Session::detached_moving_photos`]),
    /// saying how many photos it is. Nothing to refuse when the list is empty.
    pub(crate) fn refuse_detaching(&self, moving: &[PhotoId]) -> Result<()> {
        match moving.len() {
            0 => Ok(()),
            1 => Err(EngineError::MoveInProgress("1 photo is being moved to another folder: wait for the move to finish".into())),
            n => Err(EngineError::MoveInProgress(format!("{n} photos are being moved to another folder: wait for the move to finish"))),
        }
    }

    /// The file `path` is on its way to another folder (its sidecar waits until it arrives).
    pub(crate) fn is_moving(&self, path: &str) -> bool {
        Weak::upgrade(&self.moving).is_some_and(|t| t.holds(path))
    }
}
