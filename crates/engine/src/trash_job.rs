//! The work of `photo.trashFiles` (see [`crate::trash`]), in steps that let the app run it off its
//! own thread, with a row in the activity stack:
//!
//! 1. [`TrashPlan::new`] (session): the checks, and what stays in the library that may be one of
//!    the files: the photos in each file's own folder.
//!    It takes the session's Trash lease, so the commands that move files wait
//!    ([`Session::refuse_while_trashing`]).
//! 2. [`TrashPlan::survey`] (any thread): each folder's real path, and whether its disk has a
//!    Trash, before any file moves, so the person can be asked about erasing first.
//! 3. [`TrashPlan::resolve`] (session): the photos recorded under a folder's real path count as
//!    being in that folder too. Snapshot the file records for the erase dependency and finish checks.
//! 4. [`TrashPlan::work`] (any thread, never the catalog): the files go, one by one, until it is
//!    cancelled; then the sidecars of those that went, unless cancelled.
//! 5. [`TrashWork::finish`] (session): the photos whose files went leave the library, as one undo
//!    step; [`TrashWork::put_back`] instead puts every file back.
//!
//! Whether a file is another photo's too is asked only of the photos in its own folder (any
//! letter case, and that folder reached through a link), so a name that is common across a big
//! library costs no file checks for Trash. Before erasure, photos at any path can keep a file:
//! either they use that directory entry directly, or their links pass through it. A folder
//! whose disk was found to have no Trash is trusted only while it is on the same disk, and
//! the file is erased only from the folder the survey saw.
//!
//! `photo.trashFiles` and `library.emptyRecentlyDeleted {files: "trash"}` run these steps one
//! after the other on the session's thread (`cmd/trash.rs`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use lightcraft_catalog::{Aspects, Catalog, Photo, PhotoId, Source, file_name_index_key, folder_index_key, photo_folder_index_key};
use serde_json::{Value, json};

use crate::activity::TaskHandle;
use crate::availability::Availability;
use crate::cmd::bad;
use crate::rename::MoveFs;
use crate::sidecar::{SidecarNaming, sidecar_candidates};
use crate::trash::{Bin, BinError, Listing, Ran, SharedRestore, SidecarOwners, Taken, TrashHere, TrashStep, Trashed, Whereabouts, proven_alias};
use crate::{EngineError, Result, Session};

/// From this many originals gone from one folder, the folder is listed once instead of probed per
/// photo: a cold SMB listing took a median 98 ms, one photo's 4 sidecar probes 12 ms (2026-10-20).
const LIST_FOLDER_AT: usize = 8;

/// What a panic in the work is reported as.
const WHAT: &str = "move files to the Trash";

/// Source assignments wait for file work and for the session to record any approved erase.
/// File-moving commands wait until the session also finishes the catalog update.
#[derive(Default)]
pub(crate) struct TrashState {
    phase: AtomicU8,
    erase_pending: AtomicBool,
}

impl TrashState {
    const IDLE: u8 = 0;
    const WORKING: u8 = 1;
    const FINISHING: u8 = 2;

    pub(crate) fn busy(&self) -> bool {
        self.phase.load(Ordering::Acquire) != Self::IDLE
    }

    pub(crate) fn check_close(&self) -> Result<()> {
        if self.erase_pending.load(Ordering::Acquire) {
            return Err(EngineError::Other("Wait for the file erase to finish before closing the library".into()));
        }
        Ok(())
    }

    pub(crate) fn protects_sources(&self) -> bool {
        self.phase.load(Ordering::Acquire) == Self::WORKING || self.erase_pending.load(Ordering::Acquire)
    }
}

/// The session's Trash lease: while one is held, another trash job is refused and so are the
/// commands that move files ([`Session::refuse_while_trashing`]). Dropped, it is free again.
pub(crate) struct TrashLease(Arc<TrashState>);

impl TrashLease {
    fn take(flag: &Arc<TrashState>) -> Option<TrashLease> {
        flag.phase.compare_exchange(TrashState::IDLE, TrashState::WORKING, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| TrashLease(flag.clone()))
    }
}

impl Drop for TrashLease {
    fn drop(&mut self) {
        self.0.erase_pending.store(false, Ordering::Release);
        self.0.phase.store(TrashState::IDLE, Ordering::Release);
    }
}

/// What stays in the library, by folder (its folder-index key): the names and the stems (name
/// without the last extension) of its photos' files, lower-cased. A sidecar one of them may use
/// stays, also when that photo's file is not there right now (a disk that is away).
#[derive(Default)]
struct Kept(HashMap<String, SidecarOwners>);

impl Kept {
    fn add_under(&mut self, key: &str, path: &Path) {
        self.0.entry(key.to_string()).or_default().add(path);
    }

    fn add(&mut self, path: &str) {
        if let Some(key) = photo_folder_index_key(path) {
            self.add_under(&key, Path::new(path));
        }
    }

    fn holds(&self, key: &str, sidecar: &Path) -> bool {
        self.0.get(key).is_some_and(|owners| owners.holds(sidecar))
    }
}

/// A photo named whose file is to go.
struct Planned {
    id: PhotoId,
    path: String,
    file: PathBuf,
    folder: PathBuf,
    /// [`photo_folder_index_key`] of `path`.
    key: String,
    /// [`file_name_index_key`] of `path`.
    name: String,
}

/// The path of photo `id`'s file (`None`: no such photo, or no file).
fn file_of(s: &Session, id: PhotoId) -> Option<&str> {
    match &s.catalog.photo(id)?.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// The plan of one Move Files to Trash: made on the session's thread, then surveyed and worked off
/// it. Dropping it (or the [`TrashWork`] it becomes) frees the session's Trash lease.
pub struct TrashPlan {
    command: String,
    named: Vec<Planned>,
    /// Named photos without a file (demo scenes): they just leave.
    no_file: Vec<PhotoId>,
    /// Photos only browsed in Local, left alone.
    browsed: usize,
    going: HashSet<PhotoId>,
    /// (folder key, lower-cased name) → the files of photos that stay in that folder (or in it
    /// reached through a link) with that name.
    near: HashMap<(String, String), Vec<PathBuf>>,
    file_records: Vec<Arc<Photo>>,
    beside: Kept,
    library: Arc<()>,
    revision: u64,
    bin: Arc<dyn Bin>,
    availability: Availability,
    lease: TrashLease,
}

/// What [`TrashPlan::survey`] found out about each folder, before any file moved.
pub struct Survey {
    originals: FileMarks,
    check_originals: bool,
    folders: HashMap<PathBuf, Surveyed>,
}

/// Directory entries seen before a Trash or Erase confirmation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileMarks(HashMap<u64, EntryMark>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryMark {
    Present(FileIdentity),
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl EntryMark {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(Self::Missing),
            Err(_) => return None,
        };
        Some(Self::Present(FileIdentity {
            #[cfg(unix)]
            device: meta.dev(),
            #[cfg(unix)]
            inode: meta.ino(),
            len: meta.len(),
            modified: meta.modified().ok(),
        }))
    }
}

impl FileMarks {
    /// Read the entries by photo id. An unreadable entry has no mark.
    pub fn read<'a>(files: impl IntoIterator<Item = (u64, &'a Path)>, cancelled: impl Fn() -> bool) -> Self {
        let mut marks = Self::default();
        for (id, path) in files.into_iter().take_while(|_| !cancelled()) {
            if let Some(mark) = EntryMark::read(path) {
                marks.0.insert(id, mark);
            }
        }
        marks
    }

    fn matches(&self, id: PhotoId, path: &Path) -> bool {
        self.0.get(&id.0).is_some_and(|mark| EntryMark::read(path).as_ref() == Some(mark))
    }

    fn matches_present(&self, id: PhotoId, path: &Path) -> bool {
        matches!(self.0.get(&id.0), Some(EntryMark::Present(_))) && self.matches(id, path)
    }

    pub fn merge(&mut self, newer: Self) {
        self.0.extend(newer.0);
    }
}

struct Surveyed {
    trash: TrashHere,
    canonical: Option<PathBuf>,
}

impl Survey {
    /// Require the entries surveyed after approval to match the ones shown in the Trash question.
    #[must_use]
    pub fn approve_originals(&mut self, originals: &FileMarks) -> bool {
        self.check_originals = self.originals == *originals;
        self.check_originals
    }

    /// A second run after the user agreed to erase the first run's files.
    pub fn use_originals(&mut self, originals: FileMarks) {
        self.originals = originals;
        self.check_originals = true;
    }

    fn trash_of(&self, folder: &Path) -> TrashHere {
        self.folders.get(folder).map_or(TrashHere::Unknown, |f| f.trash)
    }

    /// The photos of `plan` with a file whose folder's disk says it has no Trash, in plan order:
    /// the ones to ask about erasing before anything moves.
    pub fn no_trash_ids(&self, plan: &TrashPlan) -> Vec<u64> {
        plan.named.iter().filter(|p| self.trash_of(&p.folder) == TrashHere::No).map(|p| p.id.0).collect()
    }
}

impl TrashPlan {
    /// The checks `photo.trashFiles` makes before anything (in its words), and what stays. Takes
    /// the session's Trash lease: a second plan is refused while this one (or its work) lives.
    pub fn new(s: &Session, ids: &[PhotoId], c: &str) -> Result<TrashPlan> {
        if !s.trash.works_here() {
            return Err(bad(c, "moving files to the Trash is not available here yet: nothing was changed"));
        }
        if ids.is_empty() {
            return Err(bad(c, "no photos to move to the Trash"));
        }
        if let Some(why) = crate::trash::too_many(ids.len()) {
            return Err(bad(c, why));
        }
        if let Some(gone) = ids.iter().find(|id| s.catalog.photo(**id).is_none()) {
            return Err(bad(c, format!("no such photo {}", gone.0)));
        }
        // each photo once; photos only browsed in Local are not the library's to take out
        let mut named_ids: Vec<PhotoId> = Vec::new();
        let mut once: HashSet<PhotoId> = HashSet::new();
        let mut browsed = 0usize;
        for id in ids.iter().filter(|id| once.insert(**id)) {
            if s.catalog.photo(*id).is_some_and(|p| p.local) {
                browsed += 1;
            } else {
                named_ids.push(*id);
            }
        }
        if named_ids.is_empty() {
            return Err(bad(c, "photos browsed in Local are not in the library: add them to My Photos first"));
        }
        let lease = TrashLease::take(&s.trash_state).ok_or_else(|| bad(c, "files are already being moved to the Trash: wait for that to finish"))?;
        let going: HashSet<PhotoId> = named_ids.iter().copied().collect();
        let (mut named, mut no_file) = (Vec::new(), Vec::new());
        for id in &named_ids {
            match file_of(s, *id) {
                Some(path) => named.push(Planned {
                    id: *id,
                    path: path.to_string(),
                    file: PathBuf::from(path),
                    folder: Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default(),
                    key: photo_folder_index_key(path).unwrap_or_default(),
                    name: file_name_index_key(path).unwrap_or_default(),
                }),
                None => no_file.push(*id),
            }
        }
        // what stays in each file's own folder (every other record, browsed ones too): a file one
        // of them is stays with it, and so does a stem sidecar one of them may share
        let (mut near, mut beside) = (HashMap::new(), Kept::default());
        let mut keys: HashSet<&str> = HashSet::new();
        for p in &named {
            if !keys.insert(&p.key) {
                continue;
            }
            for id in s.catalog.photos_in_folder_any_case(&p.key) {
                if going.contains(&id) {
                    continue;
                }
                let Some(path) = file_of(s, id) else { continue };
                near.entry((p.key.clone(), file_name_index_key(path).unwrap_or_default())).or_insert_with(Vec::new).push(PathBuf::from(path));
                beside.add_under(&p.key, Path::new(path));
            }
        }
        Ok(TrashPlan {
            command: c.to_string(),
            named,
            no_file,
            browsed,
            going,
            near,
            file_records: Vec::new(),
            beside,
            library: s.library_identity.clone(),
            revision: s.catalog.revision,
            bin: s.trash.clone(),
            availability: s.media.availability.clone(),
            lease,
        })
    }

    /// Keep the originating library open from approval until it has recorded the result.
    /// Call before handing an approved erase to a background thread.
    pub fn protect_erase(&self) {
        self.lease.0.erase_pending.store(true, Ordering::Release);
    }

    /// Photos to process, including catalog-only photos.
    pub fn len(&self) -> usize {
        self.named.len() + self.no_file.len()
    }

    pub fn is_empty(&self) -> bool {
        self.named.is_empty() && self.no_file.is_empty()
    }

    /// The photos named that have a file (for erasing all of them that are on a disk without a
    /// Trash, as `noTrash: "delete"` says).
    pub fn file_ids(&self) -> HashSet<PhotoId> {
        self.named.iter().map(|p| p.id).collect()
    }

    /// Each folder's real path, and whether its disk has a Trash. Folders not reached before
    /// `cancel` stay unknown. No file is moved.
    pub fn survey(&self, cancel: &AtomicBool, row: Option<&TaskHandle>) -> Survey {
        let mut order: Vec<&Path> = Vec::new();
        let mut seen: HashSet<&Path> = HashSet::new();
        for p in &self.named {
            if seen.insert(&p.folder) {
                order.push(&p.folder);
            }
        }
        let total = order.len() as u64;
        let mut folders = HashMap::new();
        for (done, folder) in (1u64..).zip(order) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let surveyed = match std::fs::canonicalize(folder) {
                Ok(c) => Surveyed { trash: self.bin.trash_here(folder), canonical: Some(c) },
                // (unreachable now: each file says so when it is tried)
                Err(_) => Surveyed { trash: TrashHere::Unknown, canonical: None },
            };
            folders.insert(folder.to_path_buf(), surveyed);
            if let Some(r) = row {
                r.progress(done, total);
            }
        }
        let originals = FileMarks::read(self.named.iter().map(|p| (p.id.0, p.file.as_path())), || cancel.load(Ordering::Relaxed));
        Survey { folders, originals, check_originals: false }
    }

    /// The photos recorded under a folder's real path (the folder named through a link) count as
    /// being in that folder too. (A photo recorded through a link while the real path is named is
    /// not looked for: the file goes to the Trash, from where Undo brings it back.)
    pub fn resolve(&mut self, s: &Session, survey: &Survey) -> Result<()> {
        if !Arc::ptr_eq(&self.library, &s.library_identity) {
            return Err(bad(&self.command, "another library was opened meanwhile: nothing was moved to the Trash"));
        }
        self.file_records = s.catalog.photos().filter(|p| matches!(p.source, Source::File { .. })).cloned().collect();
        self.revision = s.catalog.revision;
        let mut done: HashSet<&Path> = HashSet::new();
        for p in &self.named {
            if !done.insert(&p.folder) {
                continue;
            }
            let Some(real) = survey.folders.get(&p.folder).and_then(|f| f.canonical.as_ref()) else { continue };
            let real_key = folder_index_key(&real.to_string_lossy());
            if real_key == p.key {
                continue;
            }
            for id in s.catalog.photos_in_folder_any_case(&real_key) {
                if self.going.contains(&id) {
                    continue;
                }
                let Some(path) = file_of(s, id) else { continue };
                self.near.entry((p.key.clone(), file_name_index_key(path).unwrap_or_default())).or_default().push(PathBuf::from(path));
                self.beside.add_under(&p.key, Path::new(path));
            }
        }
        Ok(())
    }

    /// [`TrashPlan::work`] on the real disk.
    pub fn work_real(self, survey: Survey, erase: &HashSet<PhotoId>, cancel: &AtomicBool, row: Option<&TaskHandle>) -> TrashWork {
        self.work(survey, erase, cancel, row, &crate::rename::RealFs)
    }

    /// Move the files, one by one: to the Trash, or erased when their photo is in `erase` and
    /// their disk has none. Stops after the file in hand when `cancel` is set. Never touches the
    /// catalog, and always returns (a panic is one photo's failure).
    pub(crate) fn work(self, survey: Survey, erase: &HashSet<PhotoId>, cancel: &AtomicBool, row: Option<&TaskHandle>, fs: &dyn MoveFs) -> TrashWork {
        if !erase.is_empty() {
            self.protect_erase();
        }
        let TrashPlan { command: _, named, no_file, browsed, going: _, near, file_records, mut beside, library, revision, bin, availability, lease } =
            self;
        // Photos named in the same place are checked together before a file moves.
        let mut by_place: HashMap<(String, String), Vec<&Planned>> = HashMap::new();
        for p in &named {
            by_place.entry((place_key(&survey, p), p.name.clone())).or_default().push(p);
        }
        let mut w = Worker {
            bin: bin.as_ref(),
            fs,
            survey: &survey,
            near: &near,
            file_records: &file_records,
            named: &named,
            by_place: &by_place,
            erase,
            cancel,
            confirmed: HashMap::new(),
            dependencies: None,
            done: HashMap::new(),
            owner: HashMap::new(),
            removed: Vec::with_capacity(no_file.len()),
            left: HashSet::new(),
            moved: Moved { groups: Vec::new(), bin: Arc::clone(&bin), availability },
            gone: Vec::new(),
            stayed: Vec::new(),
            kept: HashSet::new(),
            missing: HashSet::new(),
            shared: HashSet::new(),
            no_trash: Vec::new(),
            failed: Vec::new(),
            stopped: 0,
        };
        for id in no_file {
            if cancel.load(Ordering::Relaxed) {
                w.stopped += 1;
            } else {
                w.leave(id);
            }
        }
        let total = named.len() as u64;
        for (i, p) in named.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                for q in named.iter().skip(i) {
                    // (its file went with another photo's: it leaves with it)
                    if let Some(owner) = w.done.get(&q.file).copied() {
                        w.owner.insert(q.id, owner);
                        w.leave(q.id);
                        continue;
                    }
                    w.stopped += 1;
                    w.stay(q);
                }
                break;
            }
            if let Err(why) = crate::guard::catch(WHAT, || w.one(p)) {
                w.failed.push(json!({"id": p.id.0, "path": p.path, "why": why}));
                w.stay(p);
            }
            if let Some(r) = row {
                r.progress(i as u64 + 1, total);
            }
        }
        // the sidecars of the files that went to the Trash follow them there: those that are
        // theirs alone. One that can't go stays behind (and is counted); nothing is lost by that.
        for path in &w.stayed {
            beside.add(path);
        }
        let mut sidecars = Sidecars {
            fs,
            bin: bin.as_ref(),
            beside: &beside,
            cancel,
            listings: HashMap::new(),
            taken: HashSet::new(),
            per_folder: HashMap::new(),
            left: HashMap::new(),
            broke_off: 0,
        };
        for g in &w.gone {
            if let Some(folder) = &g.resolved {
                *sidecars.per_folder.entry(folder.clone()).or_default() += 1;
            }
        }
        for g in &w.gone {
            let mut found = Vec::new();
            if crate::guard::catch(WHAT, || sidecars.of(g, &mut found)).is_err() {
                // (the lookup broke off: at least one sidecar may be left)
                sidecars.broke_off += 1;
            }
            if let Some((_, group)) = w.moved.groups.get_mut(g.group) {
                group.sidecars.append(&mut found);
            }
        }
        // what each photo that leaves was planned with: the session checks it again at the end
        let paths: HashMap<PhotoId, &str> = named.iter().map(|p| (p.id, p.path.as_str())).collect();
        let planned = w.removed.iter().map(|id| (*id, paths.get(id).map(|p| p.to_string()))).collect();
        let mut pending = FileMarks::default();
        for id in &w.no_trash {
            // (a file already gone is kept too: the later run lets that photo leave as missing)
            if let Some(mark) = survey.originals.0.get(id) {
                pending.0.insert(*id, mark.clone());
            }
        }
        lease.0.phase.store(TrashState::FINISHING, Ordering::Release);
        TrashWork {
            removed: w.removed,
            planned,
            owner: w.owner,
            moved: w.moved,
            missing: w.missing,
            shared: w.shared,
            sidecars_left: sidecars.left.values().map(Vec::len).sum::<usize>() + sidecars.broke_off,
            no_trash: w.no_trash,
            pending,
            failed: w.failed,
            stopped: w.stopped,
            browsed,
            library,
            revision,
            file_records,
            // (before the lease: the files are back when another run may start)
            _lease: lease,
        }
    }
}

/// The key of the folder a named photo's file is in, for finding the other photos of one file:
/// its real path when the survey got one (a folder reached through a link is the same folder),
/// else the folder as recorded.
fn place_key(survey: &Survey, p: &Planned) -> String {
    survey.folders.get(&p.folder).and_then(|f| f.canonical.as_ref()).map_or_else(|| p.key.clone(), |c| folder_index_key(&c.to_string_lossy()))
}

/// Who in the library may use a sidecar in the folder `key`: the photos in that folder (any letter case).
fn owners_in(s: &Session, key: &str) -> SidecarOwners {
    let mut owners = SidecarOwners::default();
    for path in s.catalog.photos_in_folder_any_case(key).into_iter().filter_map(|id| file_of(s, id)) {
        owners.add(Path::new(path));
    }
    owners
}

/// Whether a photo that stays in the library may use `sidecar`: one in its folder (any letter
/// case) whose file is named like the sidecar's stem or has it as its stem. Used at redo after
/// the catalog step, with one owner index per folder.
pub(crate) fn library_holds(s: &Session) -> impl FnMut(&Path) -> bool + '_ {
    let mut folders = HashMap::<String, SidecarOwners>::new();
    move |sidecar| {
        let Some(key) = sidecar.to_str().and_then(photo_folder_index_key) else { return true };
        folders.entry(key).or_insert_with_key(|key| owners_in(s, key)).holds(sidecar)
    }
}

/// The file work of an undo or redo step of `photo.trashFiles`, taken off the session's thread:
/// the catalog step is done and the step's history entry waits ([`TrashStep::Pending`]) while a
/// worker puts the files back or moves them to the Trash again ([`HistoryFiles::run`]); the
/// session then stores what reverses it ([`HistoryDone::finish`]). Holds the Trash lease meanwhile,
/// so the commands that move files wait.
#[must_use = "its files are put back or moved only when it is run"]
pub struct HistoryFiles {
    step: TrashStep,
    /// Whether the entry waits on the undo stack (a redo) or on the redo stack (an undo).
    on_undo: bool,
    label: String,
    bin: Arc<dyn Bin>,
    availability: Availability,
    /// Who in the library may use the sidecars of a redo, by folder (read after the catalog step).
    owners: HashMap<String, SidecarOwners>,
    library: Arc<()>,
    lease: TrashLease,
}

impl HistoryFiles {
    /// Take the lease for `step`, whose catalog step is done and whose entry waits on the undo stack
    /// when `on_undo`. `None`: another job holds the lease.
    pub(crate) fn begin(s: &Session, step: &TrashStep, on_undo: bool, label: &str) -> Option<Self> {
        let lease = TrashLease::take(&s.trash_state)?;
        let mut owners = HashMap::new();
        for sidecar in step.sidecars_asked_about() {
            if let Some(key) = sidecar.to_str().and_then(photo_folder_index_key) {
                owners.entry(key).or_insert_with_key(|key| owners_in(s, key));
            }
        }
        Some(Self {
            step: step.clone(),
            on_undo,
            label: label.to_string(),
            bin: s.trash.clone(),
            availability: s.media.availability.clone(),
            owners,
            library: s.library_identity.clone(),
            lease,
        })
    }

    /// Do the file work (any thread, never the catalog). Always returns: a panic is the step's failure.
    pub fn run(self) -> HistoryDone {
        let Self { step, on_undo, label, bin, availability, owners, library, lease } = self;
        let ran = crate::guard::catch(WHAT, || {
            let uses = |sidecar: &Path| match sidecar.to_str().and_then(photo_folder_index_key) {
                Some(key) => owners.get(&key).is_none_or(|folder| folder.holds(sidecar)),
                None => true,
            };
            let ran = step.run(bin.as_ref(), uses);
            // (a file that did not come back is left alone: it is checked again as any other)
            availability.files_found(&ran.back);
            ran
        });
        HistoryDone { step, ran, on_undo, label, library, _lease: lease }
    }
}

/// What [`HistoryFiles::run`] did, for the session to record ([`HistoryDone::finish`]).
#[must_use = "the history entry waits for it"]
pub struct HistoryDone {
    step: TrashStep,
    ran: std::result::Result<Ran, String>,
    on_undo: bool,
    label: String,
    library: Arc<()>,
    _lease: TrashLease,
}

impl HistoryDone {
    /// Store the step that reverses the file work on the history entry that waited for it, and say
    /// what could not be done: the step's label with a note, when not everything was done. An entry
    /// that is gone meanwhile (a new edit clears the redo history), or one of another library, keeps
    /// nothing. The files stay where the work left them either way.
    pub fn finish(self, s: &mut Session) -> Option<String> {
        let Self { step, ran, on_undo, label, library, _lease } = self;
        let (next, note) = match ran {
            Ok(Ran { next, note, .. }) => (next, note),
            // (the files may be anywhere: the step stays to be tried again)
            Err(why) => (step, Some(format!("the files could not be moved: {why}"))),
        };
        if Arc::ptr_eq(&library, &s.library_identity) {
            let stack = if on_undo { &mut s.undo } else { &mut s.redo };
            if let Some(entry) = stack.iter_mut().rev().find(|e| matches!(e.trash, Some(TrashStep::Pending))) {
                entry.trash = Some(next);
            }
        }
        note.map(|note| crate::noted(label, Some(note)))
    }
}

/// An original that went, to the Trash or erased.
struct Gone {
    path: String,
    folder: PathBuf,
    /// The folder resolved immediately before the move, if it still matched the survey.
    resolved: Option<PathBuf>,
    key: String,
    erased: bool,
    /// Its place in [`Worker::groups`].
    group: usize,
}

/// Which disk a folder was on when a real attempt said it has no Trash: its real path and, where
/// there are device numbers, the device. A link retargeted to another disk changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Disk {
    canonical: PathBuf,
    #[cfg(unix)]
    device: u64,
}

#[cfg(unix)]
fn disk_of(folder: &Path) -> Option<Disk> {
    use std::os::unix::fs::MetadataExt;
    let canonical = std::fs::canonicalize(folder).ok()?;
    let device = std::fs::metadata(&canonical).ok()?.dev();
    Some(Disk { canonical, device })
}

#[cfg(not(unix))]
fn disk_of(folder: &Path) -> Option<Disk> {
    Some(Disk { canonical: std::fs::canonicalize(folder).ok()? })
}

/// How many links one file name is followed through, looking for the file being erased.
const MAX_HOPS: usize = 40;

type ListedNames = HashMap<String, Option<OsString>>;

/// Dependencies observed through the catalog's file paths. Recheck the distinct folders and
/// the entries in observed link chains before relying on the index again.
struct EraseDependencies {
    watched: HashMap<PathBuf, HashSet<String>>,
    names: HashMap<PathBuf, Option<ListedNames>>,
    uses: HashSet<PathBuf>,
    folders: DependencyFolders,
    entries: HashMap<PathBuf, DependencyEntry>,
}

type DependencyFolders = HashMap<PathBuf, io::Result<DependencyFolder>>;

struct DependencyFolder {
    version: DependencyFolderVersion,
    ordinary: HashSet<OsString>,
    settled: bool,
}

#[derive(PartialEq, Eq)]
struct DependencyFolderVersion {
    path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
    modified: Option<std::time::SystemTime>,
}

impl DependencyFolderVersion {
    fn read(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let meta = path.metadata()?;
        #[cfg(unix)]
        let (identity, changed) = {
            use std::os::unix::fs::MetadataExt;
            ((meta.dev(), meta.ino()), (meta.ctime(), meta.ctime_nsec()))
        };
        Ok(Self {
            path,
            #[cfg(unix)]
            identity,
            #[cfg(unix)]
            changed,
            modified: meta.modified().ok(),
        })
    }

    fn settled(&self) -> bool {
        #[cfg(unix)]
        {
            // A recent directory change can share a timestamp with a later change,
            // even on a filesystem with subsecond timestamps.
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok();
            let changed = u64::try_from(self.changed.0).ok();
            now.zip(changed).is_some_and(|(now, changed)| now.as_secs().saturating_sub(changed) > 2) && self.modified.is_some() && self.changed.1 != 0
        }
        #[cfg(not(unix))]
        false
    }
}

impl DependencyFolder {
    fn observe(&mut self, entry: &Path, name: &std::ffi::OsStr, direct: bool) -> io::Result<(DependencyEntry, bool)> {
        let cache = cfg!(unix) && direct;
        if cache && self.ordinary.contains(name) {
            return Ok((DependencyEntry::Other, true));
        }
        let observed = DependencyEntry::read(entry)?;
        let covered_by_folder = cache && observed == DependencyEntry::Other;
        if covered_by_folder {
            self.ordinary.insert(name.to_os_string());
        }
        Ok((observed, covered_by_folder))
    }

    fn ordinary_current(&self, cancel: &AtomicBool) -> bool {
        if self.ordinary.is_empty() || self.settled {
            return true;
        }
        self.listed_ordinary(cancel).unwrap_or_else(|| {
            self.ordinary.iter().all(|name| {
                !cancel.load(Ordering::Relaxed)
                    && DependencyEntry::read(&self.version.path.join(name)).is_ok_and(|entry| entry == DependencyEntry::Other)
            })
        })
    }

    fn listed_ordinary(&self, cancel: &AtomicBool) -> Option<bool> {
        let mut matched = 0;
        for entry in self.version.path.read_dir().ok()? {
            if cancel.load(Ordering::Relaxed) {
                return Some(false);
            }
            let entry = entry.ok()?;
            if self.ordinary.contains(&entry.file_name()) {
                if entry.file_type().ok()?.is_symlink() {
                    return Some(false);
                }
                matched += 1;
                if matched == self.ordinary.len() {
                    return Some(true);
                }
            }
        }
        // If listing cannot confirm a spelling, check the catalog's path directly.
        None
    }
}

#[derive(PartialEq, Eq)]
enum DependencyEntry {
    Missing,
    Link(PathBuf),
    Other,
}

#[cfg(all(test, unix))]
thread_local! {
    pub(crate) static DEPENDENCY_ENTRY_READS: std::cell::RefCell<Option<(PathBuf, usize)>> = const { std::cell::RefCell::new(None) };
}

impl DependencyEntry {
    fn read(path: &Path) -> io::Result<Self> {
        #[cfg(all(test, unix))]
        DEPENDENCY_ENTRY_READS.with_borrow_mut(|probe| {
            if let Some((folder, count)) = probe
                && path.parent() == Some(folder.as_path())
            {
                *count += 1;
            }
        });
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_symlink() => std::fs::read_link(path).map(Self::Link),
            Ok(_) => Ok(Self::Other),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::Missing),
            Err(e) => Err(e),
        }
    }
}

impl EraseDependencies {
    fn read(worker: &Worker<'_>, mut previous_folders: DependencyFolders) -> Option<Self> {
        let mut index =
            Self { watched: HashMap::new(), names: HashMap::new(), uses: HashSet::new(), folders: HashMap::new(), entries: HashMap::new() };
        for p in worker.named.iter().filter(|p| worker.erase.contains(&p.id)) {
            if worker.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let folder = worker.survey.folders.get(&p.folder).and_then(|f| f.canonical.as_ref());
            if let Some((folder, name)) = folder.zip(p.file.file_name().and_then(|name| name.to_str())) {
                index.watched.entry(folder.clone()).or_default().insert(name.to_lowercase());
            }
        }
        let mut paths = HashMap::new();
        for photo in worker.file_records.iter().filter(|p| !worker.left.contains(&p.id)) {
            if worker.cancel.load(Ordering::Relaxed) {
                return None;
            }
            if let Source::File { path } = &photo.source {
                let kept = !worker.erase.contains(&photo.id) || worker.kept.contains(&photo.id);
                paths.entry(Path::new(path)).and_modify(|stays| *stays |= kept).or_insert(kept);
            }
        }
        for (path, kept) in paths {
            index.record(path, kept, &mut previous_folders, worker.cancel).ok()?;
        }
        Some(index)
    }

    fn record(&mut self, path: &Path, kept: bool, previous_folders: &mut DependencyFolders, cancel: &AtomicBool) -> io::Result<()> {
        let mut next = path.to_path_buf();
        let mut links = HashSet::new();
        for hop in 0..=MAX_HOPS {
            if cancel.load(Ordering::Relaxed) {
                return Err(ErrorKind::Interrupted.into());
            }
            let Some((parent, name)) = next.parent().zip(next.file_name()) else { return Ok(()) };
            let Some(folder) = self.folder(parent, previous_folders, cancel)? else { return Ok(()) };
            let entry = folder.version.path.join(name);
            if links.contains(&entry) {
                // This link was already observed. The closing hop can also pass through the
                // catalog path itself, which an approved photo did not count on its first hop.
                if let Some(key) = self.key(&entry) {
                    self.uses.insert(key);
                }
                return Ok(());
            }
            let (observed, covered_by_folder) = folder.observe(&entry, name, hop == 0)?;
            if observed != DependencyEntry::Missing
                && (kept || hop > 0)
                && let Some(key) = self.key(&entry)
            {
                self.uses.insert(key);
            }
            let target = match &observed {
                DependencyEntry::Link(target) => {
                    links.insert(entry.clone());
                    Some(entry.with_file_name(target))
                }
                _ => None,
            };
            // Always recheck the links and their targets. A direct ordinary entry can
            // become a link too, so reuse it only while its folder version matches.
            if !covered_by_folder {
                self.entries.insert(entry, observed);
            }
            match target {
                Some(target) => next = target,
                None => return Ok(()),
            }
        }
        Err(io::Error::other("could not resolve the photo's link chain"))
    }

    fn folder(&mut self, parent: &Path, previous_folders: &mut DependencyFolders, cancel: &AtomicBool) -> io::Result<Option<&mut DependencyFolder>> {
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        let folder = self.folders.entry(parent.to_path_buf()).or_insert_with(|| {
            let version = DependencyFolderVersion::read(parent)?;
            if let Some(Ok(previous)) = previous_folders.remove(parent)
                && previous.version == version
                && previous.ordinary_current(cancel)
            {
                return Ok(previous);
            }
            let settled = version.settled();
            Ok(DependencyFolder { version, ordinary: HashSet::new(), settled })
        });
        match folder {
            Ok(folder) => Ok(Some(folder)),
            Err(e) if unreachable_folder(e) => Ok(None),
            Err(e) => Err(e.kind().into()),
        }
    }

    fn current(&self, cancel: &AtomicBool) -> bool {
        let folders_match = self.folders.iter().all(|(path, folder)| {
            !cancel.load(Ordering::Relaxed)
                && match (folder, DependencyFolderVersion::read(path)) {
                    (Ok(was), Ok(now)) => was.version == now,
                    (Err(was), Err(now)) => unreachable_folder(was) && was.kind() == now.kind(),
                    _ => false,
                }
        });
        folders_match
            && self.entries.iter().all(|(path, entry)| !cancel.load(Ordering::Relaxed) && DependencyEntry::read(path).is_ok_and(|now| now == *entry))
            && self.folders.values().filter_map(|folder| folder.as_ref().ok()).all(|folder| folder.ordinary_current(cancel))
    }

    /// Match case aliases in a watched folder while keeping its individually listed names distinct.
    fn key(&mut self, entry: &Path) -> Option<PathBuf> {
        let (folder, name) = entry.parent().zip(entry.file_name())?;
        let folded = name.to_str()?.to_lowercase();
        let watched = self.watched.get(folder)?;
        if !watched.contains(&folded) {
            return None;
        }
        let names = self.names.entry(folder.to_path_buf()).or_insert_with(|| {
            let mut names = HashMap::new();
            for item in std::fs::read_dir(folder).ok()? {
                let name = item.ok()?.file_name();
                if let Some(folded) = name.to_str().map(str::to_lowercase).filter(|folded| watched.contains(folded)) {
                    names.entry(folded).and_modify(|listed| *listed = None).or_insert(Some(name));
                }
            }
            Some(names)
        });
        Some(match names {
            Some(names) => names.get(&folded).and_then(Option::as_ref).map_or_else(|| entry.to_path_buf(), |listed| folder.join(listed)),
            // If spelling cannot be checked, keep the possible dependency.
            None => folder.join(folded),
        })
    }

    fn uses(&mut self, entry: &Path) -> bool {
        self.key(entry).is_some_and(|key| self.uses.contains(&key))
    }
}

/// Whether nothing can be reached through a folder that failed to read like this: it isn't
/// there, or its links go round in a loop.
fn unreachable_folder(e: &io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return true;
    }
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

struct Worker<'a> {
    bin: &'a dyn Bin,
    fs: &'a dyn MoveFs,
    survey: &'a Survey,
    near: &'a HashMap<(String, String), Vec<PathBuf>>,
    file_records: &'a [Arc<Photo>],
    named: &'a [Planned],
    /// The photos named in this call, by [`place_key`] and file name.
    by_place: &'a HashMap<(String, String), Vec<&'a Planned>>,
    erase: &'a HashSet<PhotoId>,
    cancel: &'a AtomicBool,
    /// What a real attempt said about a folder's Trash this run (over the survey's hint), and for
    /// "no Trash" the disk it was said of.
    confirmed: HashMap<PathBuf, (TrashHere, Option<Disk>)>,
    dependencies: Option<EraseDependencies>,
    /// Files that went, and the photo that took each (another photo named may be the same file).
    done: HashMap<PathBuf, PhotoId>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    removed: Vec<PhotoId>,
    /// The photos in `removed`, to ask cheaply whether one has left.
    left: HashSet<PhotoId>,
    moved: Moved,
    gone: Vec<Gone>,
    /// Paths of the photos named that stay after all: keepers for the sidecars.
    stayed: Vec<String>,
    /// The photos named that stayed, for whatever reason: their file stays with them.
    kept: HashSet<PhotoId>,
    /// Photos that leave without a file moved: gone from their folder, or another photo's file.
    missing: HashSet<PhotoId>,
    shared: HashSet<PhotoId>,
    no_trash: Vec<u64>,
    failed: Vec<Value>,
    stopped: usize,
}

impl<'a> Worker<'a> {
    /// Photo `id` leaves the library.
    fn leave(&mut self, id: PhotoId) {
        self.removed.push(id);
        self.left.insert(id);
    }

    /// Photo `p` stays in the library, with its file.
    fn stay(&mut self, p: &Planned) {
        self.stayed.push(p.path.clone());
        self.kept.insert(p.id);
        if self.erase.contains(&p.id) {
            self.dependencies = None;
        }
    }

    /// Photo `p` leaves, and its file stays with another photo.
    fn share(&mut self, p: &Planned) {
        self.shared.insert(p.id);
        self.leave(p.id);
    }

    fn fail(&mut self, p: &Planned, why: String) {
        self.failed.push(json!({"id": p.id.0, "path": p.path, "why": why}));
        self.stay(p);
    }

    /// Whether the work was stopped: then `p` stays, and is counted as such.
    fn stopped_at(&mut self, p: &Planned) -> bool {
        if !self.cancel.load(Ordering::Relaxed) {
            return false;
        }
        self.stopped += 1;
        self.stay(p);
        true
    }

    /// `p`'s file went (`others`: the other photos named that are the same file, from before it
    /// moved).
    fn went(&mut self, p: &Planned, now: Whereabouts, others: &[&Planned], resolved: Option<PathBuf>) {
        let erased = now == Whereabouts::Erased;
        let group = self.moved.groups.len();
        let origin = resolved.as_deref().zip(p.file.file_name()).map_or_else(|| p.file.clone(), |(folder, name)| folder.join(name));
        let resolved = resolved.filter(|folder| self.survey.folders.get(&p.folder).and_then(|f| f.canonical.as_ref()) == Some(folder));
        self.gone.push(Gone { path: p.path.clone(), folder: p.folder.clone(), resolved, key: p.key.clone(), erased, group });
        self.moved.groups.push((p.id, Taken { original: Trashed { from: p.file.clone(), origin, now }, aliases: Vec::new(), sidecars: Vec::new() }));
        let aliases = &mut self.moved.groups[group].1.aliases;
        self.done.insert(p.file.clone(), p.id);
        // another spelling of it (a linked folder's) went with it, also when the work stops here;
        // a hard link or other entry that is still there is another file, and goes by itself
        for q in others {
            if q.file != p.file
                && std::fs::symlink_metadata(&q.file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && self.done.insert(q.file.clone(), p.id).is_none()
            {
                aliases.push(q.file.clone());
            }
        }
        self.leave(p.id);
    }

    /// The other photos named, not left yet, that are `p`'s file: the same path, or another
    /// spelling of it that the disk takes for one file.
    fn others(&self, p: &Planned) -> Vec<&'a Planned> {
        let by_place = self.by_place;
        let group = by_place.get(&(place_key(self.survey, p), p.name.clone()));
        group
            .into_iter()
            .flatten()
            .copied()
            .filter(|q| q.id != p.id && !self.left.contains(&q.id) && (q.file == p.file || self.fs.same_file(&q.file, &p.file)))
            .collect()
    }

    /// Whether folder `folder` is on the disk a real attempt said has no Trash.
    fn same_disk(&self, folder: &Path) -> bool {
        let was = self.confirmed.get(folder).and_then(|c| c.1.as_ref());
        was.is_some_and(|was| disk_of(folder).as_ref() == Some(was))
    }

    /// One photo's file.
    fn one(&mut self, p: &Planned) {
        let survey_says = self.survey.trash_of(&p.folder);
        let trash = self.confirmed.get(&p.folder).map_or(survey_says, |c| c.0);
        let erasing = self.erase.contains(&p.id);
        // Without permission to erase, skip the move on a disk known to lack a Trash.
        if trash == TrashHere::No && !erasing {
            self.no_trash.push(p.id.0);
            self.stay(p);
            return;
        }
        if let Some(owner) = self.done.get(&p.file).copied() {
            // another of the photos named is this file, which went with it
            self.owner.insert(p.id, owner);
            self.leave(p.id);
            return;
        }
        if !self.check_originals(p, &p.file, &[], false) {
            return;
        }
        // A photo that stays in its folder can use the same directory entry.
        if self.near.get(&(p.key.clone(), p.name.clone())).is_some_and(|same| {
            same.iter().any(|k| *k == p.file || (self.fs.same_file(k, &p.file) && (!erasing || !distinct_names(self.fs, k, &p.file))))
        }) {
            self.share(p);
            return;
        }
        match std::fs::symlink_metadata(&p.file) {
            Ok(meta) => {
                let t = meta.file_type();
                if !(t.is_file() || (t.is_symlink() && std::fs::metadata(&p.file).is_ok_and(|m| m.is_file()))) {
                    self.fail(p, format!("{}: not a file", p.path));
                    return;
                }
            }
            // gone from a folder that is there: the photo just leaves. A folder that isn't
            // there says nothing about the file (a disk that is away): the photo stays
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if p.folder.is_dir() {
                    self.missing.insert(p.id);
                    self.leave(p.id);
                } else {
                    self.fail(p, format!("{}: its folder can't be reached (is the disk connected?)", p.path));
                }
                return;
            }
            // (it may well be there: only "not found" means gone)
            Err(e) => {
                self.fail(p, format!("{}: can't be read: {e}", p.path));
                return;
            }
        }
        // the other photos named that are this file, before it moves: when one of them stayed
        // (for whatever reason), the file stays with it
        let mut others = self.others(p);
        if erasing {
            others.retain(|q| !distinct_names(self.fs, &q.file, &p.file));
        }
        if others.iter().any(|q| self.kept.contains(&q.id)) {
            self.share(p);
            return;
        }
        // a disk known to have no Trash this run: erased (it is in `erase`, see above), as long
        // as the folder is on the disk that said so
        if trash == TrashHere::No && self.confirmed.contains_key(&p.folder) {
            if self.same_disk(&p.folder) {
                self.erase_one(p, &others);
                return;
            }
            // (a link now leads to another disk: what was learned of the old one says nothing)
            self.confirmed.remove(&p.folder);
        }
        // otherwise the Trash is tried; for a folder the survey said has none, once, to confirm
        let Some(name) = p.file.file_name() else {
            self.fail(p, format!("{}: not a file", p.path));
            return;
        };
        let folder = if p.folder.as_os_str().is_empty() { Path::new(".") } else { &p.folder };
        let resolved = match folder.canonicalize() {
            Ok(folder) => folder,
            Err(e) => {
                self.fail(p, format!("{}: its folder can't be reached: {e}", p.path));
                return;
            }
        };
        let origin = resolved.join(name);
        if !self.check_originals(p, &origin, &others, true) || self.stopped_at(p) {
            return;
        }
        match self.bin.trash(&origin) {
            Ok(at) => {
                self.confirmed.insert(p.folder.clone(), (TrashHere::Yes, None));
                self.went(p, Whereabouts::in_trash(at), &others, Some(resolved));
            }
            Err(BinError::NoTrash) => {
                self.confirmed.insert(p.folder.clone(), (TrashHere::No, disk_of(&p.folder)));
                if erasing {
                    self.erase_one(p, &others);
                } else {
                    self.no_trash.push(p.id.0);
                    self.stay(p);
                }
            }
            Err(BinError::Failed(why)) => self.fail(p, why),
        }
    }

    fn check_originals(&mut self, p: &Planned, path: &Path, others: &[&Planned], moving: bool) -> bool {
        let marks = &self.survey.originals;
        if !self.survey.check_originals {
            return true;
        }
        let matches = if moving { marks.matches_present(p.id, path) } else { marks.matches(p.id, path) };
        if matches && others.iter().all(|q| marks.matches(q.id, &q.file)) {
            return true;
        }
        self.fail(p, format!("{}: the original file changed or could not be verified, so it was not erased or moved to the Trash", p.path));
        false
    }

    /// Erase one directory entry if every photo using it directly can go and no recorded link
    /// needs that entry to reach its target.
    fn erase_one(&mut self, p: &Planned, others: &[&Planned]) {
        // what else uses the file was worked out for the folder the survey saw: when the folder
        // is another one now, nothing is erased
        let surveyed = self.survey.folders.get(&p.folder).and_then(|f| f.canonical.clone());
        if surveyed.is_none() || std::fs::canonicalize(&p.folder).ok() != surveyed {
            let why = format!(
                "{}: its folder changed since it was looked at, and what else uses the file was worked out for the old one: nothing was erased",
                p.path
            );
            self.fail(p, why);
            return;
        }
        if others.iter().any(|q| !self.erase.contains(&q.id) || self.kept.contains(&q.id)) {
            self.share(p);
            return;
        }
        if !self.check_erase_dependencies(p, surveyed.as_deref()) {
            return;
        }
        if !self.check_originals(p, &p.file, others, true) {
            return;
        }
        // Use the same resolved entry for the last identity check and the removal. A
        // retargeted catalog folder must not redirect the erase between those operations.
        let Some(origin) = surveyed.as_ref().zip(p.file.file_name()).map(|(dir, name)| dir.join(name)) else {
            self.fail(p, format!("{}: could not verify the original path", p.path));
            return;
        };
        if std::fs::canonicalize(&p.folder).ok() != surveyed || !self.survey.originals.matches_present(p.id, &origin) {
            self.fail(p, format!("{}: the original file changed or could not be verified, so it was not erased", p.path));
            return;
        }
        if self.stopped_at(p) {
            return;
        }
        match self.bin.erase(&origin) {
            // (its sidecars stay: only the file that was asked about is erased)
            Ok(()) => self.went(p, Whereabouts::Erased, others, surveyed),
            Err(e) => self.fail(p, format!("{}: can't be erased: {e}", p.path)),
        }
    }

    fn check_erase_dependencies(&mut self, p: &Planned, folder: Option<&Path>) -> bool {
        if !self.dependencies.as_ref().is_some_and(|deps| deps.current(self.cancel)) {
            let previous_folders = self.dependencies.take().map_or_else(HashMap::new, |deps| deps.folders);
            self.dependencies = EraseDependencies::read(self, previous_folders).filter(|deps| deps.current(self.cancel));
        }
        if self.stopped_at(p) {
            return false;
        }
        let Some(deps) = &mut self.dependencies else {
            self.fail(p, format!("{}: other photos' file paths could not be verified, so it was not erased", p.path));
            return false;
        };
        if let Some((folder, name)) = folder.zip(p.file.file_name())
            && deps.uses(&folder.join(name))
        {
            self.share(p);
            return false;
        }
        true
    }
}

/// Equal file identities can belong to separate directory entries, even within a folded name.
fn distinct_names(fs: &dyn MoveFs, a: &Path, b: &Path) -> bool {
    if a.file_name() != b.file_name() && fs.listed(a) && fs.listed(b) {
        return true;
    }
    let (Some(a), Some(b)) = (a.parent(), b.parent()) else { return false };
    a != b && a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(a, b)| a != b)
}

/// The names a sidecar of `original` is looked for under: every one the app's own sidecar reader
/// takes (both namings, as `.xmp`, `.XMP` and `.Xmp`, and the whole name with the photo extension
/// in the other case).
fn sidecar_names(original: &str) -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = Vec::new();
    for name in sidecar_candidates(original, SidecarNaming::Stem) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The sidecars of `original` among `entries` (the listing of its `folder`): those the probes
/// find, without asking the disk about each name. An entry whose name is not text never matches. An
/// entry matches when it is one of the names; one that differs from a name only in letter case
/// matches only when that name is not listed itself and the disk takes the two for one file.
fn listed_sidecars(fs: &dyn MoveFs, folder: &Path, original: &str, entries: &Listing) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut add = |path: PathBuf| {
        if !found.iter().any(|o| *o == path || fs.same_file(o, &path)) {
            found.push(path);
        }
    };
    for candidate in sidecar_names(original) {
        let Some(name) = candidate.file_name().and_then(|n| n.to_str()) else { continue };
        let exact = folder.join(name);
        match entries.exact.get(name) {
            Some(true) => add(exact),
            Some(false) => {}
            None => {
                for spelling in entries.folded.get(&name.to_lowercase()).into_iter().flatten().filter(|s| entries.exact.contains_key(*s)) {
                    let path = folder.join(spelling);
                    if fs.same_file(&exact, &path) {
                        add(path);
                    }
                }
            }
        }
    }
    found
}

struct Sidecars<'a> {
    fs: &'a dyn MoveFs,
    bin: &'a dyn Bin,
    beside: &'a Kept,
    cancel: &'a AtomicBool,
    /// One listing per folder, taken on first need after the originals moved.
    listings: HashMap<PathBuf, Option<Listing>>,
    /// Sidecars moved to the Trash: each goes once (a raw and a JPEG may share one).
    taken: HashSet<PathBuf>,
    /// How many originals went from each folder.
    per_folder: HashMap<PathBuf, usize>,
    /// Sidecars left behind, by their lower-cased path: spellings of one file (a disk that
    /// ignores case) count once, two files that differ only in case count twice.
    left: HashMap<String, Vec<PathBuf>>,
    /// Lookups that broke off: each may have left a sidecar.
    broke_off: usize,
}

impl Sidecars<'_> {
    fn listing(&mut self, folder: &Path) -> Option<&mut Listing> {
        self.listings.entry(folder.to_path_buf()).or_insert_with(|| Listing::read(folder)).as_mut()
    }

    /// Counts `sidecar` as left behind, unless it or another spelling of it already is.
    fn leave_behind(&mut self, sidecar: PathBuf) {
        let fs = self.fs;
        let list = self.left.entry(sidecar.to_string_lossy().to_lowercase()).or_default();
        if !list.iter().any(|o| *o == sidecar || fs.same_file(o, &sidecar)) {
            list.push(sidecar);
        }
    }

    /// `sidecar` went to the Trash: it is not left behind, and neither is another spelling of it
    /// that is no file now. (Nothing is asked of the disk when nothing is left under its name.)
    fn forget_left(&mut self, sidecar: &Path) {
        let key = sidecar.to_string_lossy().to_lowercase();
        let fs = self.fs;
        if let Some(list) = self.left.get_mut(&key) {
            list.retain(|o| o != sidecar && fs.is_file(o));
            if list.is_empty() {
                self.left.remove(&key);
            }
        }
    }

    /// The sidecars beside `original` that are there now (`.xmp` and `.XMP` are one file on a
    /// disk that ignores case), by the names the app reads a sidecar under.
    fn probe(&self, folder: &Path, original: &str) -> Vec<PathBuf> {
        let mut seen: Vec<PathBuf> = Vec::new();
        for name in sidecar_names(original).iter().filter_map(|p| p.file_name()) {
            let path = folder.join(name);
            if !self.fs.is_file(&path) || seen.iter().any(|o| self.fs.same_file(o, &path)) {
                continue;
            }
            seen.push(path);
        }
        seen
    }

    fn find(&mut self, folder: &Path, original: &str) -> Vec<PathBuf> {
        let fs = self.fs;
        let many = self.per_folder.get(folder).is_some_and(|n| *n >= LIST_FOLDER_AT);
        if !many && !self.listings.contains_key(folder) {
            let probed = self.probe(folder, original);
            if probed.is_empty() {
                return probed;
            }
            return self.listing(folder).map_or(probed, |entries| listed_sidecars(fs, folder, original, entries));
        }
        match self.listing(folder) {
            Some(entries) => listed_sidecars(fs, folder, original, entries),
            // Probe to count sidecars left behind when the listing fails.
            None => self.probe(folder, original),
        }
    }

    /// The sidecars of original `g`: those of a file that went to the Trash and are its alone go
    /// there too (into `moved`); the rest are counted as left.
    fn of(&mut self, g: &Gone, moved: &mut Vec<Trashed>) {
        let Some(folder) = g.resolved.as_deref().filter(|folder| g.folder.canonicalize().ok().as_deref() == Some(*folder)) else {
            self.broke_off += 1;
            return;
        };
        // Look up and move using the bound folder, even if the catalog path traverses a link.
        for sidecar in self.find(folder, &g.path) {
            let Some(name) = sidecar.file_name() else { continue };
            if self.taken.contains(&sidecar) {
                continue;
            }
            if g.erased || self.cancel.load(Ordering::Relaxed) || !self.is_free(g, folder, &sidecar) {
                self.leave_behind(sidecar);
                continue;
            }
            if self.cancel.load(Ordering::Relaxed) {
                self.leave_behind(sidecar);
                continue;
            }
            match self.bin.trash(&sidecar) {
                Ok(at) => {
                    if let Some(entries) = self.listings.get_mut(folder).and_then(Option::as_mut)
                        && let Some(name) = name.to_str()
                    {
                        entries.exact.remove(name);
                    }
                    moved.push(Trashed { from: g.folder.join(name), origin: sidecar.clone(), now: Whereabouts::in_trash(at) });
                    self.forget_left(&sidecar);
                    self.taken.insert(sidecar);
                }
                Err(_) => self.leave_behind(sidecar),
            }
        }
    }

    /// Whether `sidecar` (`S.xmp`) is nobody's but the original's (gone from the folder by now):
    /// no entry in the folder may use it, and no photo that stays in the
    /// library is such a file there. When in doubt (a folder that can't be listed): not free.
    fn is_free(&mut self, g: &Gone, folder: &Path, sidecar: &Path) -> bool {
        !self.beside.holds(&g.key, sidecar) && self.listing(folder).is_some_and(|entries| !entries.owners.holds(sidecar))
    }
}

/// The files [`TrashPlan::work`] moved, until the session takes them over. Dropped with files in
/// it (a job whose result nobody collected, a panic), they are put back where they were.
struct Moved {
    /// The files each photo took along (its own first, then its sidecars).
    groups: Vec<(PhotoId, Taken)>,
    bin: Arc<dyn Bin>,
    availability: Availability,
}

impl Moved {
    fn take(&mut self) -> Vec<(PhotoId, Taken)> {
        std::mem::take(&mut self.groups)
    }

    fn put_back(&mut self) -> Option<String> {
        let groups = self.take().into_iter().map(|(_, group)| group).collect();
        self.rollback(groups).note
    }

    fn rollback(&self, groups: Vec<Taken>) -> Ran {
        let ran = TrashStep::PutBack(groups).run(self.bin.as_ref(), |_| false);
        self.availability.files_found(&ran.back);
        ran
    }
}

impl Drop for Moved {
    fn drop(&mut self) {
        if !self.groups.is_empty() {
            self.put_back();
        }
    }
}

/// What [`TrashPlan::work`] did with the files, for the session to commit
/// ([`TrashWork::finish`]) or undo ([`TrashWork::put_back`]). Dropping it puts the files back.
#[must_use = "dropping it puts the files back"]
pub struct TrashWork {
    pending: FileMarks,
    removed: Vec<PhotoId>,
    /// The path each photo in `removed` had when the work was planned (`None`: no file).
    planned: HashMap<PhotoId, Option<String>>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    moved: Moved,
    /// Photos that leave without a file moved (counted in the answer while they leave).
    missing: HashSet<PhotoId>,
    shared: HashSet<PhotoId>,
    sidecars_left: usize,
    no_trash: Vec<u64>,
    failed: Vec<Value>,
    stopped: usize,
    browsed: usize,
    library: Arc<()>,
    revision: u64,
    file_records: Vec<Arc<Photo>>,
    /// Last, so that it is freed after the files above are back, when they have to be.
    _lease: TrashLease,
}

/// When the recent change history has expired, compare file sources in memory before probing
/// any paths. A metadata edit may replace a photo record without changing its source.
pub(crate) fn changed_file_ids(catalog: &Catalog, revision: u64, file_records: &[Arc<Photo>]) -> Vec<PhotoId> {
    catalog.photos_changed_since(revision, Aspects::FILE).unwrap_or_else(|| {
        let before: HashMap<_, _> = file_records.iter().map(|p| (p.id, p)).collect();
        catalog
            .photos()
            .filter(|p| matches!(p.source, Source::File { .. }) && before.get(&p.id).is_none_or(|old| !Arc::ptr_eq(old, p) && old.source != p.source))
            .map(|p| p.id)
            .collect()
    })
}

/// Resolve the parent and follow leaf links, including links to a file now in the Trash.
fn alias_entry(path: &Path) -> Option<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_HOPS {
        let parent = path.parent()?;
        let folder = if parent.as_os_str().is_empty() { Path::new(".") } else { parent }.canonicalize().ok()?;
        let entry = folder.join(path.file_name()?);
        match std::fs::symlink_metadata(&entry) {
            Ok(m) if m.is_symlink() => path = folder.join(std::fs::read_link(entry).ok()?),
            Ok(_) => return Some(entry),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(entry),
            Err(_) => return None,
        }
    }
    None
}

fn entry_key(entry: &Path) -> Option<(String, String)> {
    Some((folder_index_key(&entry.parent()?.to_string_lossy()), entry.file_name()?.to_string_lossy().to_lowercase()))
}

fn may_name_origin(entry: &Path, origin: &Path) -> bool {
    let same_parent = entry.parent().zip(origin.parent()).is_some_and(|(a, b)| a == b || proven_alias(a, b));
    same_parent && (entry.file_name() == origin.file_name() || entry.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
}

impl TrashWork {
    /// Last resort during forced exit when the session can no longer accept the result.
    /// Leave completed moves in the system Trash instead of rolling them back on drop.
    pub fn retain_completed(mut self) {
        self.moved.groups.clear();
    }

    /// Retain the identities for a later, separately confirmed erase.
    pub fn take_pending(&mut self) -> FileMarks {
        std::mem::take(&mut self.pending)
    }

    /// How many photos were not reached (the job was cancelled).
    pub fn stopped(&self) -> usize {
        self.stopped
    }

    /// Take the photos whose files went out of the library, as one undo step that puts the files
    /// back, and say what happened (`photo.trashFiles`'s answer). First try to put back files of
    /// photos that are gone or changed meanwhile, or whose file another photo now uses. Report
    /// failed restores, and keep the undo record for files taken with a photo that still leaves.
    pub fn finish(self, s: &mut Session, c: &str) -> Result<Value> {
        let TrashWork {
            pending: _,
            mut removed,
            mut moved,
            mut missing,
            mut shared,
            sidecars_left,
            no_trash,
            mut failed,
            stopped,
            browsed,
            planned,
            owner,
            library,
            revision,
            file_records,
            _lease,
        } = self;
        if !Arc::ptr_eq(&library, &s.library_identity) {
            let outcome = moved.put_back().unwrap_or_else(|| "they were put back".into());
            return Err(EngineError::Other(format!("another library was opened while the files were being moved: {outcome}")));
        }
        let mut groups: HashMap<PhotoId, Taken> = moved.take().into_iter().collect();
        let bin = moved.bin.as_ref();
        // a photo whose file was changed in the library while the files moved (linked to another
        // file, or gone) does not leave: its file is not the one that was moved
        let changed: Vec<PhotoId> = removed
            .iter()
            .copied()
            .filter(|id| s.catalog.photo(*id).is_none() || file_of(s, *id) != planned.get(id).and_then(|p| p.as_deref()))
            .collect();
        // (erased files can't come back: they are counted all the same)
        let mut lost = 0usize;
        let mut stranded = 0usize;
        let mut rollback_problem = None;
        let changed_ids: HashSet<PhotoId> = changed.iter().copied().collect();
        removed.retain(|id| !changed_ids.contains(id));
        // the photos that leave with a file another photo took, by that photo
        let mut heirs: HashMap<PhotoId, PhotoId> = HashMap::new();
        for q in &removed {
            if let Some(of) = owner.get(q) {
                heirs.entry(*of).or_insert(*q);
            }
        }
        for id in &changed {
            missing.remove(id);
            shared.remove(id);
        }
        for id in &changed {
            let mut why = "its file was changed in the library while the files were moving".to_string();
            if let Some(taken) = groups.remove(id) {
                // a photo that left with the file takes it over; else the files go back
                match heirs.get(id).copied() {
                    Some(heir) => {
                        groups.insert(heir, taken);
                    }
                    None => {
                        lost += taken.files().filter(|t| t.now == Whereabouts::Erased).count();
                        let ran = moved.rollback(vec![taken]);
                        stranded += ran.still_trashed;
                        if let Some(note) = ran.note {
                            why = format!("{why}: {note}");
                            rollback_problem.get_or_insert(note);
                        }
                    }
                }
            }
            failed.push(json!({"id": id.0, "path": planned.get(id).cloned().flatten(), "why": why}));
        }
        // A photo added or relinked while the job ran may use a file it moved. Fold names
        // only to find candidates in the physical folder. Verify them after restoring.
        let leaving: HashSet<_> = removed.iter().copied().collect();
        let mut other_paths: HashMap<_, Vec<_>> = HashMap::new();
        let mut unconfirmed = 0;
        if !groups.is_empty() {
            let changed = changed_file_ids(&s.catalog, revision, &file_records);
            for path in changed.into_iter().filter(|id| !leaving.contains(id)).filter_map(|id| file_of(s, id)).map(Path::new) {
                if let Some(entry) = alias_entry(path)
                    && let Some(key) = entry_key(&entry)
                {
                    other_paths.entry(key).or_default().push((entry, path.to_path_buf()));
                }
            }
        }
        let mut retained = HashSet::new();
        for id in &removed {
            let Some(group) = groups.get_mut(id) else { continue };
            if group.original.now == Whereabouts::Erased {
                continue;
            }
            let Some(paths) = entry_key(&group.original.origin).and_then(|key| other_paths.get(&key)) else { continue };
            let candidates: Vec<_> =
                paths.iter().filter(|(entry, _)| may_name_origin(entry, &group.original.origin)).map(|(_, path)| path.clone()).collect();
            if candidates.is_empty() {
                continue;
            }
            let mut back = Vec::new();
            let (restored, note) = group.restore_shared(&candidates, bin, &mut back);
            moved.availability.files_found(&back);
            if let Some(why) = note {
                failed.push(json!({"id": id.0, "path": group.original.from, "why": why}));
                if !matches!(restored, SharedRestore::Retained) {
                    unconfirmed += group.files().filter(|t| matches!(t.now, Whereabouts::At { .. }) && !t.still_trashed()).count();
                }
            }
            match restored {
                SharedRestore::Retained => {
                    // A group may have passed to an heir above. Keep everyone who was to leave with it.
                    retained.insert(*owner.get(id).unwrap_or(id));
                    stranded += group.files().filter(|t| t.still_trashed()).count();
                    groups.remove(id);
                }
                SharedRestore::Shared => {
                    shared.insert(*id);
                    if group.sidecars.is_empty() {
                        groups.remove(id);
                    }
                }
                SharedRestore::Unshared => {}
            }
        }
        removed.retain(|id| !retained.contains(owner.get(id).unwrap_or(id)));
        let taken: Vec<Taken> = removed.iter().filter_map(|id| groups.remove(id)).collect();
        // (whatever is left belongs to no photo leaving: back where it was)
        for (id, group) in groups {
            lost += group.files().filter(|t| t.now == Whereabouts::Erased).count();
            let ran = moved.rollback(vec![group]);
            stranded += ran.still_trashed;
            if let Some(why) = ran.note {
                rollback_problem.get_or_insert_with(|| why.clone());
                failed.push(json!({"id": id.0, "path": planned.get(&id).cloned().flatten(), "why": why}));
            }
        }
        let erased_now = taken.iter().flat_map(Taken::files).filter(|t| t.now == Whereabouts::Erased).count();
        let trashed_now =
            taken.iter().flat_map(Taken::files).filter(|t| matches!(t.now, Whereabouts::At { .. } | Whereabouts::InTrash)).count() - unconfirmed;
        let trashed = trashed_now + stranded;
        let erased = erased_now + lost;
        if removed.is_empty() {
            // Report files that remain out even when no photos left the library. A stop or
            // a disk without a Trash also returns a result so the caller can report it.
            if failed.is_empty() || !no_trash.is_empty() || erased > 0 || trashed > 0 || rollback_problem.is_some() || !retained.is_empty() {
                return Ok(json!({
                    "removed": 0, "trashed": trashed, "erased": erased, "missing": 0, "shared": 0, "sidecarsLeft": 0,
                    "noTrash": no_trash, "failed": failed, "skipped": browsed, "stopped": stopped
                }));
            }
            let why = failed.first().and_then(|f| f["why"].as_str()).unwrap_or("the files could not be moved to the Trash").to_string();
            let more = if failed.len() > 1 { format!(" (and {} more)", failed.len() - 1) } else { String::new() };
            return Err(bad(c, format!("{why}{more}: nothing was changed")));
        }
        let before = s.visible_cloned();
        let n = removed.len();
        let whose = if n == 1 { "Photo's".to_string() } else { format!("{n} Photos'") };
        let label = if trashed_now == 0 && erased_now > 0 { format!("Erase {whose} Files") } else { format!("Move {whose} Files to Trash") };
        // a slider drag open on one of the photos that leave is its own undo step first, as for
        // Delete Permanently: undo then brings the photo back with its edit (a drag on a photo
        // that stays goes on: this runs after the files moved, which may have taken a while)
        let drag_leaves = s.interaction.as_ref().is_some_and(|i| removed.contains(&i.photo));
        let committed = (if drag_leaves { s.end_interaction() } else { Ok(()) }).and_then(|()| {
            let op = s.catalog.delete_photos_permanently_ops(&removed);
            s.commit(&label, op)
        });
        if let Err(e) = committed {
            // the library did not take the change: the files go back where they were
            let ran = moved.rollback(taken);
            let mut why = e.to_string();
            if let Some(note) = ran.note {
                why.push_str(&format!("; {note}"));
            }
            if let Some(note) = rollback_problem {
                why.push_str(&format!("; earlier rollback: {note}"));
            }
            return Err(EngineError::Other(why));
        }
        if let Some(entry) = s.undo.last_mut() {
            entry.trash = Some(TrashStep::PutBack(taken));
        }
        crate::cmd::library::select_after_deletion(s, &before);
        Ok(json!({
            "removed": n,
            "trashed": trashed,
            "erased": erased,
            "missing": missing.len(),
            "shared": shared.len(),
            "sidecarsLeft": sidecars_left,
            "noTrash": no_trash,
            "failed": failed,
            "skipped": browsed,
            "stopped": stopped,
        }))
    }

    /// Put every file that moved back where it was (the library changed under the job); the
    /// sentence says what could not be.
    pub fn put_back(mut self) -> Option<String> {
        self.moved.put_back()
    }
}
