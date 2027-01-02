//! The work of `photo.trashFiles` (see [`crate::trash`]), in steps:
//!
//! 1. [`TrashPlan::new`] (session): check the selection and take the Trash lease.
//! 2. [`TrashPlan::survey`] (any thread): identify each folder's disk and whether it has a
//!    Trash, before any file moves, so the person can be asked about erasing first.
//! 3. For background work, [`TrashPlan::resolve`] snapshots the catalog paths on the session
//!    thread and [`ResolvedTrashPlan::work_real`] moves the originals and sidecars on a worker.
//!    [`TrashPlan::work`] runs synchronously, including any approved permanent erasure.
//! 4. [`TrashWork::finish`] (session): the photos whose files went leave the library, as one undo
//!    step. The result also carries any files whose compensating put-back can be retried.
//!
//! Before the first move or erase, one catalog pass indexes paths and symbolic-link hops that
//! reach a selected entry, regardless of their names. A photo that stays can keep that entry.
//! Finish checks for new owners and puts back reversible moves they depend on. Callers allowing
//! permanent erasure must serialize ownership-changing edits with work through finish. Erasure
//! uses the canonical path from the survey or prior attempt and rechecks the disk and entry identity.
//!
//! Background callers must collect work and handle pending restores before dropping the
//! session. An abandoned job tries to restore its files, but its retry queue is in memory.
//! The synchronous commands run these steps on the session's thread.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use lightcraft_catalog::{
    Aspects, Catalog, CatalogError, LibraryLock, Op, OpenedFolder, PhotoId, Source, file_name_index_key, folder_index_key, photo_folder_index_key,
};
use serde_json::{Value, json};

use crate::activity::TaskHandle;
use crate::availability::Availability;
use crate::cmd::bad;
use crate::rename::{MoveFs, RealFs};
use crate::sidecar::{SidecarNaming, sidecar_candidates};
use crate::trash::{
    Bin, BinError, FileMark, Place, Ran, Returned, Room, Taken, TrashHere, TrashStep, Trashed, Undone, Whereabouts, files, list, sidecar_owner_names,
};
use crate::{EngineError, Result, Session};

/// Below this threshold, probe first to avoid listing folders without sidecars. A match
/// still needs a listing for its exact spelling and to check for other owners.
const LIST_FOLDER_AT: usize = 8;

/// What a panic in the work is reported as.
const WHAT: &str = "move files to the Trash";

/// Refuses competing file commands until the moves are committed or put back.
struct TrashLease {
    /// Keep a successor from opening the library until the last move or put-back finishes.
    library_lock: Option<Arc<LibraryLock>>,
    active_library: Weak<()>,
    busy: Arc<AtomicBool>,
    recovery: Arc<Mutex<Vec<TrashRecovery>>>,
    /// The session's file availability (the clone shares its cache): what a work that is dropped
    /// puts back is published to it without a session at hand.
    availability: Availability,
}

impl TrashLease {
    fn take(s: &Session, c: &str) -> Result<Self> {
        s.trash_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| bad(c, "files are already being moved to the Trash: wait for that to finish"))?;
        Ok(Self {
            library_lock: s.library.as_ref().and_then(|library| library.lock.clone()),
            active_library: Arc::downgrade(&s.trash_library),
            busy: Arc::clone(&s.trash_busy),
            recovery: Arc::clone(&s.pending_trash_restores),
            availability: s.media.availability.clone(),
        })
    }
}

impl Drop for TrashLease {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

/// What stays in the library, by folder (its folder-index key): the names and the stems (name
/// without the last extension) of its photos' files, lower-cased. A sidecar one of them may use
/// stays, also when that photo's file is not there right now (a disk that is away).
#[derive(Default)]
struct Kept {
    names: HashSet<(String, String)>,
    stems: HashSet<(String, String)>,
}

impl Kept {
    /// Sidecar lookup uses the recorded name. The spelling the OS opens can also own a sidecar.
    fn add_under(&mut self, key: &str, recorded: &Path, owner: &Path) {
        for path in std::iter::once(recorded).chain((recorded != owner).then_some(owner)) {
            if let Some(name) = path.file_name() {
                self.names.insert((key.to_string(), name.to_string_lossy().to_lowercase()));
            }
            if let Some(stem) = path.file_stem() {
                self.stems.insert((key.to_string(), stem.to_string_lossy().to_lowercase()));
            }
        }
    }

    fn add(&mut self, recorded: &Path, owner: &Path, real: Option<&str>) {
        for key in owner_folder_keys(recorded, owner, real) {
            self.add_under(&key, recorded, owner);
        }
    }

    /// A photo that stays in folder `key` is named `of` or has the stem `of`.
    fn holds(&self, key: &str, of: &str) -> bool {
        let k = (key.to_string(), of.to_string());
        self.names.contains(&k) || self.stems.contains(&k)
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

/// The selection for one Move Files to Trash, before the folders are surveyed.
pub struct TrashPlan {
    named: Vec<Planned>,
    /// Named photos without a file (demo scenes): they just leave.
    no_file: Vec<PhotoId>,
    /// Photos only browsed in Local, left alone.
    browsed: usize,
    include_local: bool,
    going: HashSet<PhotoId>,
    /// The files, as recorded, of the photos that stay in the folders of the named photos.
    staying: HashSet<PathBuf>,
    bin: Arc<dyn Bin>,
    library: Arc<()>,
    revision: u64,
    lease: TrashLease,
    /// What the files looked like when the person was asked about them
    /// ([`ResolvedTrashPlan::only_as_marked`]).
    marks: Option<FileMarks>,
}

/// What photos' files looked like when the person was shown them, so that only those files move.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileMarks(HashMap<PhotoId, Option<FileMark>>);

impl FileMarks {
    /// Look at each file (any thread). Files not reached before `cancelled` have no mark.
    pub fn read<'a>(files: impl IntoIterator<Item = (PhotoId, &'a Path)>, cancelled: impl Fn() -> bool) -> Self {
        Self(files.into_iter().take_while(|_| !cancelled()).map(|(id, path)| (id, FileMark::of(path))).collect())
    }

    /// Whether the file at `path` is the one marked for photo `id`.
    fn still(&self, id: PhotoId, current: Option<&FileMark>) -> bool {
        current.is_some() && self.0.get(&id).and_then(Option::as_ref) == current
    }
}

/// A reversible Trash job ready to run without borrowing the session.
pub struct ResolvedTrashPlan {
    plan: TrashPlan,
    survey: Survey,
    paths: Vec<(PhotoId, String)>,
}

impl ResolvedTrashPlan {
    /// Move a file only while it is the one in `marks`. One that changed since, or has no mark,
    /// stays with its photo and is listed in `failed`.
    pub fn only_as_marked(mut self, marks: FileMarks) -> Self {
        self.plan.marks = Some(marks);
        self
    }

    /// Cancellation or a library change stops subsequent moves. A move already in progress
    /// can finish, so join the worker before editing the same files through another catalog.
    /// A disk without a Trash is reported for a later, explicitly approved synchronous retry.
    pub fn work_real(self, cancel: &AtomicBool, row: Option<&TaskHandle>) -> TrashWork {
        let Self { plan, survey, paths } = self;
        plan.work_from_paths(|| paths.iter().map(|(id, path)| (*id, path.as_str())), survey, &HashSet::new(), cancel, row, &RealFs)
    }
}

#[derive(Default)]
struct Ownership {
    /// (folder key, lower-cased name) → the files of photos that stay in that folder (or in it
    /// reached through a link) with that name.
    near: HashMap<(String, String), Vec<PathBuf>>,
    beside: Kept,
}

/// What [`TrashPlan::survey`] found out about each folder, before any file moved.
pub struct Survey {
    library: Arc<()>,
    folders: HashMap<PathBuf, Surveyed>,
    candidates: HashMap<PhotoId, EraseCandidate>,
    /// The ids in `candidates`, in plan order.
    order: Vec<PhotoId>,
}

struct Surveyed {
    trash: TrashHere,
    disk: Option<Arc<Disk>>,
}

#[derive(Clone)]
struct EraseCandidate {
    path: PathBuf,
    disk: Option<Arc<Disk>>,
    identity: Option<EraseIdentity>,
    /// A Local report is limited to its confirmed original even if Trash becomes available.
    from_local: bool,
}

pub(crate) struct TrashRetryReports {
    library: Arc<()>,
    candidates: HashMap<PhotoId, ReportedEraseCandidate>,
}

struct ReportedEraseCandidate {
    report: Option<Arc<str>>,
    evidence: EraseCandidate,
}

impl TrashRetryReports {
    pub(crate) fn for_library(s: &Session) -> Option<&Self> {
        s.trash_retry_survey.as_ref().filter(|reports| Arc::ptr_eq(&reports.library, &s.library_identity))
    }

    pub(crate) fn contains(&self, report: &str, id: PhotoId, require_local: bool) -> bool {
        self.candidates
            .get(&id)
            .is_some_and(|candidate| candidate.report.as_deref() == Some(report) && (!require_local || candidate.evidence.from_local))
    }

    pub(crate) fn ids<'a>(&'a self, report: &'a str) -> impl Iterator<Item = PhotoId> + 'a {
        self.candidates.iter().filter(move |(_, candidate)| candidate.report.as_deref() == Some(report)).map(|(id, _)| *id)
    }
}

/// Identity of the entry itself, including a timestamp to guard against reuse of its file ID.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EraseIdentity {
    #[cfg(any(unix, windows))]
    device: u64,
    #[cfg(any(unix, windows))]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(unix)]
    modified: (i64, i64),
    #[cfg(any(unix, windows))]
    size: u64,
    #[cfg(unix)]
    links: u64,
    #[cfg(windows)]
    created: std::time::SystemTime,
    #[cfg(windows)]
    last_write: std::time::SystemTime,
}

impl EraseIdentity {
    fn read(path: &Path) -> Option<Self> {
        Self::of(path, &path.symlink_metadata().ok()?)
    }

    #[cfg(unix)]
    fn of(_path: &Path, meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;

        let inode = meta.ino();
        (inode != 0).then_some(Self {
            device: meta.dev(),
            inode,
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
            size: meta.size(),
            links: meta.nlink(),
        })
    }

    /// Pin a multiply linked inode during a move or unlink so its new ctime can be read
    /// from the same inode, without trusting whatever is now at another path.
    #[cfg(unix)]
    fn open_link(self, path: &Path) -> Option<std::fs::File> {
        use rustix::fs::{Mode, OFlags};

        if self.links < 2 {
            return None;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let access = OFlags::PATH;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let access = OFlags::RDONLY;
        let flags = access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = std::fs::File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?);
        (Self::of(path, &file.metadata().ok()?) == Some(self)).then_some(file)
    }

    #[cfg(windows)]
    fn of(path: &Path, _meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::windows::fs::OpenOptionsExt;

        // FILE_FLAG_OPEN_REPARSE_POINT opens the entry without following its target.
        let handle = std::fs::OpenOptions::new().access_mode(0).custom_flags(0x0020_0000).open(path).ok()?;
        let info = winapi_util::file::information(&handle).ok()?;
        let inode = info.file_index();
        let meta = handle.metadata().ok()?;
        let created = meta.created().ok()?;
        let last_write = meta.modified().ok()?;
        (inode != 0).then_some(Self { device: info.volume_serial_number(), inode, size: meta.len(), created, last_write })
    }

    #[cfg(not(any(unix, windows)))]
    fn of(_path: &Path, _meta: &std::fs::Metadata) -> Option<Self> {
        None
    }
}

impl Survey {
    fn trash_of(&self, folder: &Path) -> TrashHere {
        self.folders.get(folder).map_or(TrashHere::Unknown, |f| f.trash)
    }

    /// Recheck previously reported evidence even if the path has since been relinked.
    pub(crate) fn reuse_erase_candidates(&mut self, previous: &TrashRetryReports, ids: &[PhotoId]) {
        for id in ids {
            let Some(reported) = previous.candidates.get(id) else { continue };
            if self.candidates.insert(*id, reported.evidence.clone()).is_none() {
                self.order.push(*id);
            }
        }
    }

    pub(crate) fn remember_for_retry(self, s: &mut Session, report: &str, result: &mut Value) {
        if !Arc::ptr_eq(&self.library, &s.library_identity) {
            return;
        }
        let mut candidates = s
            .trash_retry_survey
            .take()
            .filter(|previous| Arc::ptr_eq(&self.library, &previous.library))
            .map_or_else(HashMap::new, |previous| previous.candidates);
        // A new report for any member supersedes its entire earlier report. Keep the evidence
        // for the other members so a tokenless delete still rechecks the files last shown.
        let superseded: HashSet<_> = self.candidates.keys().filter_map(|id| candidates.get(id)?.report.clone()).collect();
        candidates.retain(|id, candidate| {
            if candidate.report.as_ref().is_some_and(|report| superseded.contains(report)) {
                candidate.report = None;
            }
            s.catalog.photo(*id).is_some()
        });
        if !self.candidates.is_empty() {
            result["retryOf"] = json!(report);
            let report = Arc::<str>::from(report);
            candidates
                .extend(self.candidates.into_iter().map(|(id, evidence)| (id, ReportedEraseCandidate { report: Some(report.clone()), evidence })));
        }
        s.trash_retry_survey = (!candidates.is_empty()).then_some(TrashRetryReports { library: self.library, candidates });
    }

    /// The photos whose files can be offered for explicit erase consent: those whose file is
    /// there and that no photo that stays uses at the same path, in plan order.
    pub fn no_trash_ids(&self) -> impl Iterator<Item = PhotoId> + '_ {
        self.order.iter().copied()
    }
}

impl TrashPlan {
    /// The checks `photo.trashFiles` makes before anything (in its words), and what stays.
    pub fn new(s: &Session, ids: &[PhotoId], c: &str) -> Result<TrashPlan> {
        Self::with_scope(s, ids, c, false)
    }

    /// A confirmed file operation from Local can include browsed-only records.
    pub fn including_local(s: &Session, ids: &[PhotoId], c: &str) -> Result<TrashPlan> {
        Self::with_scope(s, ids, c, true)
    }

    fn with_scope(s: &Session, ids: &[PhotoId], c: &str, include_local: bool) -> Result<TrashPlan> {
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
        // Each photo once. The catalog command skips records only browsed in Local.
        let mut named_ids: Vec<PhotoId> = Vec::new();
        let mut once: HashSet<PhotoId> = HashSet::new();
        let mut browsed = 0usize;
        for id in ids.iter().filter(|id| once.insert(**id)) {
            if !include_local && s.catalog.photo(*id).is_some_and(|p| p.local) {
                browsed += 1;
            } else {
                named_ids.push(*id);
            }
        }
        if named_ids.is_empty() {
            return Err(bad(c, "photos browsed in Local are not in the library: add them to My Photos first"));
        }
        let lease = TrashLease::take(s, c)?;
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
        let mut staying = HashSet::new();
        let mut keys = HashSet::new();
        for p in named.iter().filter(|p| keys.insert(p.key.clone())) {
            for id in s.catalog.photos_in_folder_any_case(&p.key).into_iter().filter(|id| !going.contains(id)) {
                staying.extend(file_of(s, id).map(PathBuf::from));
            }
        }
        Ok(TrashPlan {
            named,
            no_file,
            browsed,
            include_local,
            going,
            staying,
            bin: Arc::clone(&s.trash),
            library: Arc::clone(&s.library_identity),
            revision: s.catalog.revision,
            lease,
            marks: None,
        })
    }

    /// How many selected photos have a file.
    pub fn len(&self) -> usize {
        self.named.len()
    }

    pub fn is_empty(&self) -> bool {
        self.named.is_empty()
    }

    /// Each folder's disk, and whether it has a Trash. Folders not reached before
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
            let disk = disk_of(folder).map(Arc::new);
            let trash = if disk.is_some() { self.bin.trash_here(folder) } else { TrashHere::Unknown };
            folders.insert(folder.to_path_buf(), Surveyed { trash, disk });
            if let Some(r) = row {
                r.progress(done, total);
            }
        }
        let candidates: Vec<(PhotoId, EraseCandidate)> = self
            .named
            .iter()
            .filter_map(|p| {
                let folder = folders.get(&p.folder)?;
                let disk = folder.disk.as_ref().filter(|_| folder.trash == TrashHere::No)?;
                check_trash_path(&p.file).ok()?;
                // a file that is gone, or that a photo that stays has at this very path, is not
                // erased: nothing to ask about (a read error says nothing: it may be there)
                let meta = p.file.symlink_metadata();
                if meta.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) || self.staying.contains(&p.file) {
                    return None;
                }
                let identity = meta.ok().and_then(|meta| EraseIdentity::of(&p.file, &meta));
                Some((p.id, EraseCandidate { path: p.file.clone(), disk: Some(Arc::clone(disk)), identity, from_local: self.include_local }))
            })
            .collect();
        let order = candidates.iter().map(|(id, _)| *id).collect();
        Survey { library: Arc::clone(&self.library), folders, candidates: candidates.into_iter().collect(), order }
    }

    /// Find the current owners in the recorded and real folders, including offline sidecar owners.
    fn ownership<'a>(&self, paths: impl Iterator<Item = (PhotoId, &'a str)>, real_folders: &HashMap<PathBuf, Option<PathBuf>>) -> Ownership {
        if self.named.is_empty() {
            return Ownership::default();
        }
        let mut folders: HashMap<String, HashSet<&str>> = HashMap::new();
        for p in &self.named {
            for key in [p.key.clone(), place_key(real_folders, p)] {
                folders.entry(key).or_default().insert(&p.key);
            }
        }
        let mut owners = Ownership::default();
        let mut owner_folders = HashMap::new();
        for (_, path) in paths.filter(|(id, _)| !self.going.contains(id)) {
            let recorded = Path::new(path);
            let owner = trash_owner_path(recorded);
            let real = if matches!(&owner, Cow::Owned(_)) { real_owner_folder_key(&owner, &mut owner_folders) } else { None };
            for folder in owner_folder_keys(recorded, &owner, real) {
                let Some(keys) = folders.get(&folder) else { continue };
                let name = file_name_index_key(&owner.to_string_lossy()).unwrap_or_default();
                for &key in keys {
                    owners.near.entry((key.to_owned(), name.clone())).or_default().push(owner.to_path_buf());
                    owners.beside.add_under(key, recorded, &owner);
                }
            }
        }
        owners
    }

    /// Validate the selection again and snapshot the paths needed for off-thread work.
    pub fn resolve(mut self, s: &Session, survey: Survey) -> Result<ResolvedTrashPlan> {
        self.validate(s, &survey)?;
        let paths = catalog_paths(&s.catalog).map(|(id, path)| (id, path.to_owned())).collect();
        Ok(ResolvedTrashPlan { plan: self, survey, paths })
    }

    /// Move or erase files until cancelled. Pass the survey used to ask for erase consent
    /// and the IDs explicitly approved for erasure.
    /// The session borrow keeps catalog ownership stable until the last file operation.
    /// When allowing erasure, the caller must prevent ownership changes until finish returns.
    pub fn work(self, s: &Session, survey: Survey, erase: &HashSet<PhotoId>, cancel: &AtomicBool, row: Option<&TaskHandle>) -> Result<TrashWork> {
        self.work_with_fs(s, survey, erase, cancel, row, &RealFs)
    }

    pub(crate) fn work_with_fs(
        mut self,
        s: &Session,
        survey: Survey,
        erase: &HashSet<PhotoId>,
        cancel: &AtomicBool,
        row: Option<&TaskHandle>,
        fs: &dyn MoveFs,
    ) -> Result<TrashWork> {
        self.validate(s, &survey)?;
        if !erase.is_empty() {
            s.catalog.check_removal_memberships(&self.going)?;
        }
        Ok(self.work_from_paths(|| catalog_paths(&s.catalog), survey, erase, cancel, row, fs))
    }

    fn validate(&mut self, s: &Session, survey: &Survey) -> Result<()> {
        if !Arc::ptr_eq(&self.library, &s.library_identity) || !Arc::ptr_eq(&survey.library, &s.library_identity) {
            return Err(EngineError::Other("the library changed before its files could be moved".into()));
        }
        let selected = self.named.iter().map(|p| (p.id, Some(p.path.as_str()))).chain(self.no_file.iter().map(|id| (*id, None)));
        for (id, path) in selected {
            if s.catalog.photo(id).is_none_or(|p| p.local && !self.include_local) || file_of(s, id) != path {
                return Err(EngineError::Other(format!("photo {} changed before its files could be moved", id.0)));
            }
        }
        self.revision = s.catalog.revision;
        Ok(())
    }

    fn work_from_paths<'a, I: Iterator<Item = (PhotoId, &'a str)>>(
        self,
        paths: impl Fn() -> I,
        survey: Survey,
        erase: &HashSet<PhotoId>,
        cancel: &AtomicBool,
        row: Option<&TaskHandle>,
        fs: &dyn MoveFs,
    ) -> TrashWork {
        let mut real_folders = HashMap::new();
        for p in &self.named {
            real_folders.entry(p.folder.clone()).or_insert_with(|| canonical_trash_folder(&p.folder));
        }
        let Ownership { near, mut beside } = self.ownership(paths(), &real_folders);
        let TrashPlan { named, no_file, browsed, include_local, bin, library, going, revision, lease, marks, .. } = self;
        let erase: HashMap<_, _> = erase.iter().filter_map(|id| Some((*id, survey.candidates.get(id)?))).collect();
        let (changed, no_file): (Vec<_>, Vec<_>) = no_file.into_iter().partition(|id| erase.get(id).is_some_and(|c| c.from_local));
        // The other photos of one selected file are found one folder and name at a time.
        let mut by_place: HashMap<(String, String), Vec<&Planned>> = HashMap::new();
        let mut entries = HashSet::new();
        for p in &named {
            if check_trash_path(&p.file).is_err() {
                continue;
            }
            by_place.entry((place_key(&real_folders, p), p.name.clone())).or_default().push(p);
            let Some(name) = p.file.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { continue };
            if let Some(folder) = real_folders.get(&p.folder).and_then(Option::as_ref) {
                entries.insert((folder.clone(), name.clone()));
            }
            if let Some(disk) = erase.get(&p.id).and_then(|candidate| candidate.disk.as_deref()) {
                entries.insert((disk.canonical.clone(), name));
            }
        }
        let entry_owners = EntryOwners::new(paths(), &entries, &HashMap::new(), cancel);
        let order = entry_owners.move_order(&named, &real_folders, cancel);
        let mut moved = Moved { groups: Vec::new(), bin: Arc::clone(&bin), library, lease };
        let stopped = || cancel.load(Ordering::Relaxed) || moved.lease.active_library.upgrade().is_none();
        let mut w = Worker {
            bin: bin.as_ref(),
            fs,
            survey: &survey,
            near: &near,
            by_place: &by_place,
            going: &going,
            entry_owners,
            moved_links: HashMap::new(),
            erase: &erase,
            include_local,
            marks: marks.as_ref(),
            should_stop: &stopped,
            confirmed: HashMap::new(),
            real_folders: &real_folders,
            done: HashMap::new(),
            owner: HashMap::new(),
            removed: no_file,
            left: HashSet::new(),
            groups: &mut moved.groups,
            gone: Vec::new(),
            stayed: Vec::new(),
            kept: HashSet::new(),
            missing: HashSet::new(),
            shared: HashSet::new(),
            no_trash: Vec::new(),
            changed_originals: changed.into_iter().map(|id| id.0).collect(),
            #[cfg(unix)]
            changed_link_identities: HashMap::new(),
            retry_candidates: HashMap::new(),
            failed: Vec::new(),
            first_lost: None,
            lost: Vec::new(),
            stopped: 0,
            room: Room::default(),
        };
        // Reject ambiguous paths and mark stale records before processing photos that might share their files.
        for p in &named {
            if let Err(e) = check_trash_path(&p.file) {
                w.fail(p, format!("{}: {e}", p.path));
                continue;
            }
            if w.requires_reported_original(p.id) {
                let disk = disk_of(&p.folder).map(Arc::new);
                w.check_reported_original(p, disk.as_ref(), EraseIdentity::read(&p.file));
            }
        }
        let total = named.len() as u64;
        for (i, p) in order.iter().copied().enumerate() {
            if stopped() {
                for q in order[i..].iter().copied() {
                    if w.kept.contains(&q.id) {
                        continue;
                    }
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
        let mut owner_folders = HashMap::new();
        for path in &w.stayed {
            let recorded = Path::new(path);
            let owner = trash_owner_path(recorded);
            let real = if matches!(&owner, Cow::Owned(_)) { real_owner_folder_key(&owner, &mut owner_folders) } else { None };
            beside.add(recorded, &owner, real);
        }
        let mut room = std::mem::take(&mut w.room);
        room.sidecars_next();
        let mut sidecars = Sidecars {
            fs,
            bin: bin.as_ref(),
            should_stop: &stopped,
            beside: &beside,
            real_folders: &real_folders,
            listings: HashMap::new(),
            taken: HashSet::new(),
            per_folder: HashMap::new(),
            left: HashMap::new(),
            broke_off: 0,
            room,
        };
        for path in &w.lost {
            moved.lease.availability.invalidate(path);
        }
        for g in &w.gone {
            *sidecars.per_folder.entry(g.folder.clone()).or_default() += 1;
        }
        for g in &w.gone {
            let mut found = Vec::new();
            if crate::guard::catch(WHAT, || sidecars.of(g, &mut found)).is_err() {
                // (the lookup broke off: at least one sidecar may be left)
                sidecars.broke_off += 1;
            }
            if let Some((_, group)) = w.groups.get_mut(g.group) {
                group.sidecars.append(&mut found);
            }
        }
        // what each photo that leaves was planned with: the session checks it again at the end
        let paths: HashMap<PhotoId, &str> = named.iter().map(|p| (p.id, p.path.as_str())).collect();
        let planned = w.removed.iter().map(|id| (*id, paths.get(id).map(|p| p.to_string()))).collect();
        TrashWork {
            removed: w.removed,
            planned,
            owner: w.owner,
            missing: w.missing,
            shared: w.shared,
            sidecars_left: sidecars.left.values().map(Vec::len).sum::<usize>() + sidecars.broke_off,
            no_trash: w.no_trash,
            changed_originals: w.changed_originals,
            retry_order: named.iter().map(|p| p.id).filter(|id| w.retry_candidates.contains_key(id)).collect(),
            retry_candidates: w.retry_candidates,
            failed: w.failed,
            first_lost: w.first_lost,
            stopped: w.stopped,
            browsed,
            include_local,
            revision,
            moved_links: w.moved_links,
            real_folders,
            moved,
        }
    }
}

fn check_trash_path(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    return lightcraft_recycle::check_path_spelling(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// An owner protects the entry Windows opens for its recorded path. Use the ordinary Win32
/// spelling even when that path is unsafe to move. Resolve it as a whole before taking its
/// parent, so that a space which is significant in a folder name stays significant.
fn trash_owner_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    if check_trash_path(path).is_err()
        && let Ok(absolute) = lightcraft_recycle::owner_path(path)
    {
        return Cow::Owned(absolute);
    }
    Cow::Borrowed(path)
}

/// Resolve only the parent so that an offline or already moved original can still have sidecars.
fn real_owner_folder_key<'a>(owner: &Path, folders: &'a mut HashMap<PathBuf, Option<String>>) -> Option<&'a str> {
    let parent = owner.parent()?;
    folders.entry(parent.to_path_buf()).or_insert_with(|| parent.canonicalize().ok().map(|p| folder_index_key(&p.to_string_lossy()))).as_deref()
}

fn owner_folder_keys(recorded: &Path, owner: &Path, real: Option<&str>) -> impl Iterator<Item = String> {
    let recorded_key = photo_folder_index_key(&recorded.to_string_lossy());
    let owner_key =
        (recorded != owner).then(|| photo_folder_index_key(&owner.to_string_lossy())).flatten().filter(|key| Some(key) != recorded_key.as_ref());
    let real = real.filter(|key| Some(*key) != recorded_key.as_deref() && Some(*key) != owner_key.as_deref()).map(str::to_owned);
    [recorded_key, owner_key, real].into_iter().flatten()
}

/// Resolve a folder for a move or erase only if its spelling identifies it unambiguously.
fn canonical_trash_folder(folder: &Path) -> Option<PathBuf> {
    check_trash_path(folder).ok()?;
    folder.canonicalize().ok()
}

/// The key of the folder a named photo's file is in, for finding the other photos of one file:
/// its current real path, falling back to the folder as recorded.
fn place_key(real_folders: &HashMap<PathBuf, Option<PathBuf>>, p: &Planned) -> String {
    real_folders.get(&p.folder).and_then(Option::as_ref).map_or_else(|| p.key.clone(), |c| folder_index_key(&c.to_string_lossy()))
}

fn real_entry(folders: &HashMap<PathBuf, Option<PathBuf>>, path: &Path) -> Option<PathBuf> {
    Some(folders.get(path.parent()?)?.as_ref()?.join(path.file_name()?))
}

/// The library's photos that may use a sidecar, indexed one folder at a time.
#[derive(Default)]
struct LibraryKept {
    indexed: HashSet<String>,
    kept: Kept,
    #[cfg(windows)]
    aliases: Option<Vec<(PathBuf, PathBuf)>>,
    #[cfg(windows)]
    folders: HashMap<PathBuf, Option<String>>,
}

impl LibraryKept {
    /// Index the folder `sidecar` is in, unless it is already.
    fn index(&mut self, s: &Session, sidecar: &Path) {
        let Some(key) = sidecar.to_str().and_then(photo_folder_index_key) else { return };
        if !self.indexed.insert(key.clone()) {
            return;
        }
        #[cfg(windows)]
        self.aliases.get_or_insert_with(|| {
            // An ambiguous owner can be cataloged in another folder, such as a junction.
            // Keep the path snapshot here and resolve its folders with the file work.
            catalog_paths(&s.catalog)
                .filter_map(|(_, path)| {
                    let recorded = Path::new(path);
                    match trash_owner_path(recorded) {
                        Cow::Owned(owner) => Some((recorded.to_path_buf(), owner)),
                        Cow::Borrowed(_) => None,
                    }
                })
                .collect()
        });
        for id in s.catalog.photos_in_folder_any_case(&key) {
            if let Some(path) = file_of(s, id) {
                let path = Path::new(path);
                self.kept.add_under(&key, path, path);
            }
        }
    }

    /// Whether a photo may use `sidecar`: also when it can't be told (its folder is not indexed).
    fn holds(&mut self, sidecar: &Path) -> bool {
        let (Some(text), Some(stem)) = (sidecar.to_str(), sidecar.file_stem()) else { return true };
        let Some(key) = photo_folder_index_key(text) else { return true };
        let stem = stem.to_string_lossy().to_lowercase();
        #[cfg(windows)]
        {
            let held = !self.indexed.contains(&key) || self.kept.holds(&key, &stem);
            held || {
                if let Some(aliases) = &mut self.aliases {
                    for (recorded, owner) in aliases.drain(..) {
                        self.kept.add(&recorded, &owner, real_owner_folder_key(&owner, &mut self.folders));
                    }
                }
                self.kept.holds(&key, &stem)
                    || (!self.folders.is_empty()
                        && real_owner_folder_key(&trash_owner_path(sidecar), &mut self.folders).is_some_and(|real| self.kept.holds(real, &stem)))
            }
        }
        #[cfg(not(windows))]
        {
            !self.indexed.contains(&key) || self.kept.holds(&key, &stem)
        }
    }
}

/// Recheck the catalog after redo, indexing each sidecar folder and Windows aliases once for this step.
pub(crate) fn library_holds(s: &Session) -> impl FnMut(&Path) -> bool + '_ {
    let mut library = LibraryKept::default();
    move |sidecar| {
        library.index(s, sidecar);
        library.holds(sidecar)
    }
}

/// The file work of an Undo or Redo of Move Files to Trash, left to the caller by
/// [`Session::execute_trash_history_apart`]: the catalog step is done and the step's history entry
/// waits while [`HistoryFiles::run`] puts the files back or moves them to the Trash again, on any
/// thread. [`HistoryDone::finish`] then records the result. Holds the Trash lease until then.
#[must_use = "the files are put back or moved only when this is run"]
pub struct HistoryFiles {
    step: TrashStep,
    /// Whether the entry waits on the undo stack (a redo) or on the redo stack (an undo).
    on_undo: bool,
    label: String,
    bin: Arc<dyn Bin>,
    /// Who may use the sidecars a redo takes, as of after its catalog step.
    library_kept: LibraryKept,
    library: Arc<()>,
    lease: TrashLease,
}

impl HistoryFiles {
    /// Take the lease for `step`. `None`: another job holds it.
    pub(crate) fn begin(s: &Session, step: &TrashStep, on_undo: bool, label: &str) -> Option<Self> {
        let lease = TrashLease::take(s, "edit.undo").ok()?;
        let mut library_kept = LibraryKept::default();
        if let TrashStep::Again(groups) = step {
            for place in groups.iter().flat_map(|group| &group.sidecars) {
                if matches!(place, Place::Back(_)) {
                    library_kept.index(s, place.path());
                }
            }
        }
        Some(Self {
            step: step.clone(),
            on_undo,
            label: label.to_string(),
            bin: Arc::clone(&s.trash),
            library_kept,
            library: Arc::clone(&s.library_identity),
            lease,
        })
    }

    /// Do the file work. It never touches the catalog, and a panic is reported by
    /// [`HistoryDone::finish`].
    pub fn run(self) -> HistoryDone {
        let Self { step, on_undo, label, bin, mut library_kept, library, lease } = self;
        let ran = crate::guard::catch(WHAT, || {
            let ran = step.run(bin.as_ref(), |sidecar| library_kept.holds(sidecar));
            for path in ran.back.iter().filter(|p| p.is_file()).filter_map(|p| p.to_str()) {
                lease.availability.found(path);
            }
            for path in ran.left.iter().filter_map(|p| p.to_str()) {
                lease.availability.invalidate(path);
            }
            ran
        });
        HistoryDone { step, ran, on_undo, label, bin, library, lease }
    }
}

/// What [`HistoryFiles::run`] did, for the session to record ([`HistoryDone::finish`]).
#[must_use = "the history entry waits for this"]
pub struct HistoryDone {
    step: TrashStep,
    ran: std::result::Result<Ran, String>,
    on_undo: bool,
    label: String,
    bin: Arc<dyn Bin>,
    library: Arc<()>,
    lease: TrashLease,
}

impl HistoryDone {
    /// Put the reversing step on the history entry that waited for it, then release the lease.
    /// Returns the step's label with a note when not everything was done. Files still in the
    /// Trash that no history entry can restore any more are kept for
    /// [`Session::retry_trash_restores`].
    pub fn finish(self, s: &mut Session) -> Option<String> {
        let Self { step, ran, on_undo, label, bin, library, lease } = self;
        let (next, note) = match ran {
            Ok(Ran { next, note, .. }) => (next, note),
            // (the files may be anywhere: the step stays, to be tried again)
            Err(why) => (step, Some(format!("the files could not be moved: {why}"))),
        };
        let current = Arc::ptr_eq(&library, &s.library_identity);
        if current {
            let stack = if on_undo { &mut s.undo } else { &mut s.redo };
            match stack.iter_mut().rev().find(|entry| matches!(entry.trash, Some(TrashStep::Pending))) {
                Some(entry) => entry.trash = Some(next),
                // a new edit discarded the redo history while an undo's files were on their way
                None if !on_undo => s.retain_trash_restores(next.into_recovery_groups()),
                None => {}
            }
        } else {
            let folder = lease.library_lock.as_deref().and_then(LibraryLock::folder).cloned();
            let recovery = TrashRecovery::new(bin, library, folder, next.into_recovery_groups());
            if recovery.pending() > 0 {
                lease.recovery.lock().unwrap_or_else(PoisonError::into_inner).push(recovery);
            }
        }
        drop(lease);
        if current {
            s.finish_copy_sidecars();
        }
        note.map(|note| crate::noted(label, Some(note)))
    }
}

/// An original that went, to the Trash or erased.
struct Gone {
    path: String,
    folder: PathBuf,
    key: String,
    erased: bool,
    /// Its place in [`Worker::groups`].
    group: usize,
}

/// The real folder and its volume. Both must agree with the survey before erasing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Disk {
    canonical: PathBuf,
    #[cfg(any(unix, windows))]
    device: u64,
}

#[cfg(unix)]
fn disk_of(folder: &Path) -> Option<Disk> {
    use std::os::unix::fs::MetadataExt;
    let canonical = canonical_trash_folder(folder)?;
    let device = std::fs::metadata(&canonical).ok()?.dev();
    Some(Disk { canonical, device })
}

#[cfg(windows)]
fn disk_of(folder: &Path) -> Option<Disk> {
    use std::os::windows::fs::OpenOptionsExt;
    let canonical = canonical_trash_folder(folder)?;
    // FILE_FLAG_BACKUP_SEMANTICS allows a handle to a directory.
    let handle = std::fs::OpenOptions::new().access_mode(0).custom_flags(0x0200_0000).open(&canonical).ok()?;
    let device = winapi_util::file::information(&handle).ok()?.volume_serial_number();
    Some(Disk { canonical, device })
}

#[cfg(not(any(unix, windows)))]
fn disk_of(_folder: &Path) -> Option<Disk> {
    None
}

struct Worker<'a> {
    bin: &'a dyn Bin,
    fs: &'a dyn MoveFs,
    survey: &'a Survey,
    near: &'a HashMap<(String, String), Vec<PathBuf>>,
    /// The photos named in this call, by [`place_key`] and file name.
    by_place: &'a HashMap<(String, String), Vec<&'a Planned>>,
    going: &'a HashSet<PhotoId>,
    entry_owners: EntryOwners,
    /// The original targets of moved symlinks, for following a new owner's path at finish.
    moved_links: MovedLinks,
    erase: &'a HashMap<PhotoId, &'a EraseCandidate>,
    include_local: bool,
    /// The files the person was shown: only those move.
    marks: Option<&'a FileMarks>,
    should_stop: &'a dyn Fn() -> bool,
    /// What a real attempt said about a folder's Trash this run (over the survey's hint), and for
    /// "no Trash" the disk it was said of.
    confirmed: HashMap<PathBuf, (TrashHere, Option<Arc<Disk>>)>,
    real_folders: &'a HashMap<PathBuf, Option<PathBuf>>,
    /// Files that went, and the photo that took each (another photo named may be the same file).
    done: HashMap<PathBuf, PhotoId>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    removed: Vec<PhotoId>,
    /// The photos in `removed`, to ask cheaply whether one has left.
    left: HashSet<PhotoId>,
    groups: &'a mut Vec<(PhotoId, Taken)>,
    gone: Vec<Gone>,
    /// Paths of the photos named that stay after all: keepers for the sidecars.
    stayed: Vec<String>,
    /// The photos named that stayed, for whatever reason: their file stays with them.
    kept: HashSet<PhotoId>,
    /// Photos that leave without a file moved: gone from their folder, or another photo's file.
    missing: HashSet<PhotoId>,
    shared: HashSet<PhotoId>,
    no_trash: Vec<u64>,
    changed_originals: Vec<u64>,
    #[cfg(unix)]
    changed_link_identities: HashMap<EraseIdentity, EraseIdentity>,
    retry_candidates: HashMap<PhotoId, EraseCandidate>,
    failed: Vec<Value>,
    /// Where `failed` first tells of a file that is gone without it being known where it is.
    first_lost: Option<usize>,
    /// The paths of such files, as the photos have them.
    lost: Vec<&'a str>,
    stopped: usize,
    room: Room,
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

    /// `p`'s file is gone, and it is not known where it is. Its photo stays, shown as missing, for the person to locate,
    /// and so do the photos of `others` that are the same file.
    fn lose(&mut self, p: &'a Planned, others: &[&'a Planned], why: &str) {
        // (the job may be dropped before anyone hears its answer)
        log::warn!("{} is gone from its folder: {why}", p.path);
        self.first_lost.get_or_insert(self.failed.len());
        let same = others.iter().copied().filter(|q| went_with(q, p));
        for q in std::iter::once(p).chain(same) {
            self.lost.push(&q.path);
            self.fail(q, why.to_string());
        }
    }

    fn no_trash(&mut self, p: &Planned, disk: Option<Arc<Disk>>, identity: Option<EraseIdentity>) {
        self.no_trash.push(p.id.0);
        let from_local = self.include_local || self.requires_reported_original(p.id);
        self.retry_candidates.insert(p.id, EraseCandidate { path: p.file.clone(), disk, identity, from_local });
        self.stay(p);
    }

    fn requires_reported_original(&self, id: PhotoId) -> bool {
        self.erase.get(&id).is_some_and(|candidate| candidate.from_local)
    }

    fn check_reported_original(&mut self, p: &Planned, disk: Option<&Arc<Disk>>, identity: Option<EraseIdentity>) -> bool {
        if disk.map(Arc::as_ref).zip(identity).is_some_and(|(disk, identity)| self.approved_entry(p, disk, identity)) {
            return true;
        }
        self.changed_originals.push(p.id.0);
        // A replacement at the same location can be offered for fresh consent when the
        // survey confirms that disk has no Trash. A relink needs a new Trash question.
        if self.survey.folders.get(&p.folder).is_some_and(|f| f.trash == TrashHere::No && f.disk.as_ref() == disk)
            && disk.is_some()
            && identity.is_some()
            && self.erase.get(&p.id).is_some_and(|candidate| candidate.path == p.file && candidate.disk.as_ref() == disk)
        {
            self.no_trash(p, disk.cloned(), identity);
        } else {
            self.stay(p);
        }
        false
    }

    /// Whether the work was stopped: then `p` stays, and is counted as such.
    fn stopped_at(&mut self, p: &Planned) -> bool {
        if !(self.should_stop)() {
            return false;
        }
        self.stopped += 1;
        self.stay(p);
        true
    }

    /// `p`'s file went (`others`: the other photos named that are the same file, from before it
    /// moved).
    fn went(&mut self, p: &Planned, original: Trashed, others: &[&Planned]) {
        let erased = original.now == Whereabouts::Erased;
        self.gone.push(Gone { path: p.path.clone(), folder: p.folder.clone(), key: p.key.clone(), erased, group: self.groups.len() });
        let mut aliases = Vec::new();
        let mut spellings = HashSet::new();
        self.done.insert(p.file.clone(), p.id);
        // Keep each recorded spelling for the availability cache. A hard link or other entry
        // that is still there goes by itself.
        for q in others {
            if q.path != p.path && spellings.insert(q.path.as_str()) && went_with(q, p) {
                self.done.entry(q.file.clone()).or_insert(p.id);
                aliases.push(q.file.clone());
            }
        }
        self.groups.push((p.id, Taken { original, sidecars: Vec::new(), aliases }));
        self.leave(p.id);
    }

    /// The other photos named, not left yet, that are `p`'s file: the same path, or another
    /// spelling of it that the disk takes for one file.
    fn others(&self, p: &Planned) -> Vec<&'a Planned> {
        let by_place = self.by_place;
        let group = by_place.get(&(place_key(self.real_folders, p), p.name.clone()));
        group
            .into_iter()
            .flatten()
            .copied()
            .filter(|q| q.id != p.id && !self.left.contains(&q.id) && (q.file == p.file || self.fs.same_file(&q.file, &p.file)))
            .collect()
    }

    /// Whether folder `folder` is on the disk a real attempt said has no Trash.
    #[cfg(not(windows))]
    fn same_disk(&self, folder: &Path) -> bool {
        let was = self.confirmed.get(folder).and_then(|c| c.1.as_deref());
        was.is_some_and(|was| disk_of(folder).as_ref() == Some(was))
    }

    /// One photo's file.
    fn one(&mut self, p: &'a Planned) {
        if self.kept.contains(&p.id) {
            return;
        }
        let survey_says = self.survey.trash_of(&p.folder);
        let trash = self.confirmed.get(&p.folder).map_or(survey_says, |c| c.0);
        let erasing = self.erase.contains_key(&p.id);
        // a photo that stays in its folder is this file (another spelling of its name, or the
        // folder reached through a link): it stays with it
        if self.near.get(&(p.key.clone(), p.name.clone())).is_some_and(|same| same.iter().any(|k| *k == p.file || self.fs.same_file(k, &p.file))) {
            self.share(p);
            return;
        }
        if let Some(owner) = self.done.get(&p.file).copied() {
            // another of the photos named is this file, which went with it
            self.owner.insert(p.id, owner);
            self.leave(p.id);
            return;
        }
        #[cfg(windows)]
        let (metadata, checked_mark) = match lightcraft_recycle::file_entry(&p.file) {
            Ok(entry) => {
                let mark = FileMark::from_entry(&entry);
                (Ok(entry.metadata), Some(mark))
            }
            Err(e) => (Err(e), None),
        };
        #[cfg(not(windows))]
        let metadata = std::fs::symlink_metadata(&p.file);
        let symlink = match metadata {
            Ok(meta) => {
                let t = meta.file_type();
                if !(t.is_file() || (t.is_symlink() && std::fs::metadata(&p.file).is_ok_and(|m| m.is_file()))) {
                    self.fail(p, format!("{}: not a file", p.path));
                    return;
                }
                t.is_symlink()
            }
            // gone from a folder that is there: the photo just leaves. A folder that isn't
            // there says nothing about the file (a disk that is away): the photo stays
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.requires_reported_original(p.id) {
                    self.changed_originals.push(p.id.0);
                    self.stay(p);
                } else if p.folder.is_dir() {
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
        };
        #[cfg(not(windows))]
        let checked_mark = self.marks.and_then(|_| FileMark::of(&p.file));
        if self.marks.is_some_and(|marks| !marks.still(p.id, checked_mark.as_ref())) {
            self.fail(p, format!("{}: the original file changed since you were asked, so it was not moved", p.path));
            return;
        }
        // Wait for consent before asking the Trash to take a file expected to need erasure. Only a
        // file that is there, and that no photo that stays uses, is asked about: a photo whose file
        // is gone, or stays with another photo, leaves as on any other disk. (The other photos
        // named that are this file are not looked at yet: all of them are asked about together.)
        if trash == TrashHere::No && !erasing {
            let disk = self.confirmed.get(&p.folder).map_or_else(|| self.survey.folders.get(&p.folder).and_then(|f| f.disk.clone()), |c| c.1.clone());
            self.no_trash(p, disk, EraseIdentity::read(&p.file));
            return;
        }
        // the other photos named that are this file, before it moves: when one of them stayed
        // (for whatever reason), the file stays with it
        let others = self.others(p);
        if others.iter().any(|q| self.kept.contains(&q.id)) {
            self.share(p);
            return;
        }
        // a disk known to have no Trash this run: erased (it is in `erase`, see above), as long
        // as the folder is on the disk that said so. Windows checks each file because the bin
        // can be turned on again on the same disk, or the next drive lookup can fail.
        #[cfg(not(windows))]
        if trash == TrashHere::No && self.confirmed.contains_key(&p.folder) {
            if self.same_disk(&p.folder) {
                self.erase_one(p, &others);
                return;
            }
            // (a link now leads to another disk: what was learned of the old one says nothing)
            self.confirmed.remove(&p.folder);
        }
        self.trash_one(p, &others, erasing, symlink, checked_mark.as_ref());
    }

    fn trash_one(&mut self, p: &'a Planned, others: &[&'a Planned], erasing: bool, symlink: bool, checked_mark: Option<&FileMark>) {
        let entry = real_entry(self.real_folders, &p.file);
        if self.stopped_at(p) {
            return;
        }
        if entry.as_deref().is_some_and(|entry| self.held(p.id, entry, None)) {
            self.share(p);
            return;
        }
        let target = symlink.then(|| std::fs::read_link(&p.file).ok()).flatten();
        // Capture the disk being offered to the Trash; it can change during the call.
        // An unknown folder may need a second question, even when nothing can be erased yet.
        let attempted_disk = disk_of(&p.folder).map(Arc::new);
        let attempted_identity = attempted_disk.as_ref().and_then(|_| EraseIdentity::read(&p.file));
        for alias in others.iter().copied() {
            if self.requires_reported_original(alias.id)
                && (alias.file == p.file || crate::walk::same_link(&alias.file, &p.file))
                && !self.check_reported_original(alias, attempted_disk.as_ref(), attempted_identity)
            {
                self.stay(p);
                return;
            }
        }
        if self.requires_reported_original(p.id) && !self.check_reported_original(p, attempted_disk.as_ref(), attempted_identity) {
            return;
        }
        #[cfg(unix)]
        let link =
            attempted_identity.filter(|_| !self.erase.is_empty()).and_then(|identity| identity.open_link(&p.file).map(|handle| (identity, handle)));
        if self.stopped_at(p) {
            return;
        }
        match self.room.take(&p.file, self.bin, checked_mark, || sidecar_names(&p.path)) {
            Ok(original) => {
                #[cfg(unix)]
                if let (Some((before, handle)), Whereabouts::At { path, .. }) = (link, &original.now) {
                    self.record_link_change(&p.file, before, &handle, Some(path));
                }
                if let (Some(entry), Some(target)) = (entry, target)
                    && let Some(key) = EntryOwners::key(&entry)
                {
                    self.moved_links.entry(key).or_default().push((entry, target));
                }
                self.confirmed.insert(p.folder.clone(), (TrashHere::Yes, None));
                self.went(p, original, others);
            }
            Err(BinError::NoTrash) => {
                self.confirmed.insert(p.folder.clone(), (TrashHere::No, attempted_disk.clone()));
                if erasing {
                    self.erase_one(p, others);
                } else {
                    self.no_trash(p, attempted_disk, attempted_identity);
                }
            }
            Err(BinError::Failed(why) | BinError::Unverified(why)) => self.fail(p, why),
            Err(BinError::Lost(why)) => self.lose(p, others, &why),
        }
    }

    fn erase_disk(&self, id: PhotoId) -> Option<&Disk> {
        self.erase.get(&id)?.disk.as_deref()
    }

    fn approved_entry(&self, p: &Planned, disk: &Disk, identity: EraseIdentity) -> bool {
        let Some(approved) = self.erase.get(&p.id).filter(|candidate| candidate.path == p.file && candidate.disk.as_deref() == Some(disk)) else {
            return false;
        };
        let approved_now = approved.identity == Some(identity);
        #[cfg(unix)]
        let approved_now =
            approved_now || self.changed_link_identities.get(&identity).copied().is_some_and(|before| approved.identity == Some(before));
        approved_now
    }

    #[cfg(unix)]
    fn record_link_change(&mut self, entry: &Path, before: EraseIdentity, handle: &std::fs::File, destination: Option<&Path>) {
        let after = handle.metadata().ok().and_then(|meta| EraseIdentity::of(entry, &meta));
        if let Some(after) = after.filter(|after| {
            after.device == before.device
                && after.inode == before.inode
                && after.modified == before.modified
                && after.size == before.size
                && after.links == before.links - u64::from(destination.is_none())
                && destination.is_none_or(|path| EraseIdentity::read(path) == Some(*after))
        }) {
            let approved = self.changed_link_identities.remove(&before).unwrap_or(before);
            self.changed_link_identities.insert(after, approved);
        }
    }

    fn unconfirmed_erase(&mut self, p: &Planned, disk: Option<Arc<Disk>>, identity: Option<EraseIdentity>) {
        self.changed_originals.push(p.id.0);
        if self.requires_reported_original(p.id) {
            self.stay(p);
        } else {
            self.no_trash(p, disk, identity);
        }
    }

    fn held(&self, id: PhotoId, entry: &Path, erase_from: Option<&Disk>) -> bool {
        self.entry_owners.of(entry).any(|owner| {
            owner.id != id
                && !self.left.contains(&owner.id)
                && (owner.through_link
                    || !self.going.contains(&owner.id)
                    || self.kept.contains(&owner.id)
                    || erase_from.is_some_and(|disk| self.erase_disk(owner.id) != Some(disk)))
                && owner.matches(entry)
        })
    }

    /// Erase one entry only if no photo that will stay uses it directly or through a link.
    fn erase_one(&mut self, p: &Planned, others: &[&Planned]) {
        let confirmed = self.confirmed.get(&p.folder).and_then(|c| c.1.clone());
        let current = confirmed.filter(|disk| disk_of(&p.folder).as_ref() == Some(disk.as_ref()));
        let Some(disk) = current
            .as_deref()
            .filter(|disk| self.erase.get(&p.id).is_some_and(|candidate| candidate.path == p.file && self.erase_disk(p.id) == Some(*disk)))
        else {
            self.unconfirmed_erase(p, current, EraseIdentity::read(&p.file));
            return;
        };
        let Some(name) = p.file.file_name() else {
            self.fail(p, format!("{}: no file name to erase", p.path));
            return;
        };
        if self.stopped_at(p) {
            return;
        }
        let entry = disk.canonical.join(name);
        if self.held(p.id, &entry, Some(disk)) {
            self.share(p);
            return;
        }
        // the other photos named that are this file: it goes only when all of them may be
        // erased (one that may be erased but stayed earlier in this run keeps its file too)
        if others.iter().any(|q| self.erase_disk(q.id) != Some(disk) || self.kept.contains(&q.id)) {
            self.share(p);
            return;
        }
        if self.stopped_at(p) {
            return;
        }
        // Other selected spellings of this entry also need consent for its current identity.
        let aliases = others.iter().copied().filter(|q| q.file == p.file || crate::walk::same_link(&q.file, &entry));
        if disk_of(&p.folder).as_ref() != Some(disk) {
            self.unconfirmed_erase(p, None, None);
            return;
        }
        if self.stopped_at(p) {
            return;
        }
        #[cfg(unix)]
        let link = self
            .erase
            .get(&p.id)
            .and_then(|candidate| candidate.identity)
            .filter(|id| id.links > 1)
            .and_then(|_| EraseIdentity::read(&entry))
            .and_then(|identity| identity.open_link(&entry).map(|handle| (identity, handle)));
        let identity = EraseIdentity::read(&entry);
        let approved = |q| identity.is_some_and(|identity| self.approved_entry(q, disk, identity));
        if !approved(p) || !aliases.clone().all(&approved) {
            let changed: Vec<_> = std::iter::once(p).chain(aliases).map(|q| (q, !approved(q))).collect();
            for (q, changed) in changed {
                if changed {
                    self.changed_originals.push(q.id.0);
                }
                self.no_trash(q, current.clone(), identity);
            }
            return;
        }
        match self.bin.erase(&entry) {
            // (its sidecars stay: only the file that was asked about is erased)
            Ok(()) => {
                #[cfg(unix)]
                if let Some((before, handle)) = link.filter(|(before, _)| Some(*before) == identity) {
                    self.record_link_change(&entry, before, &handle, None);
                }
                self.went(p, Trashed { from: p.file.clone(), now: Whereabouts::Erased }, others);
            }
            Err(e) => self.fail(p, format!("{}: can't be erased: {e}", p.path)),
        }
    }
}

fn catalog_paths(catalog: &Catalog) -> impl Iterator<Item = (PhotoId, &str)> {
    catalog.photos().filter_map(|p| match &p.source {
        Source::File { path } => Some((p.id, path.as_str())),
        Source::Demo { .. } => None,
    })
}

type EntryKey = (PathBuf, String);
type MovedLinks = HashMap<EntryKey, Vec<(PathBuf, PathBuf)>>;

/// The catalog paths that reach selected entries, either directly or through a link.
#[derive(Default)]
struct EntryOwners {
    entries: HashMap<EntryKey, Vec<EntryOwner>>,
}

struct EntryOwner {
    id: PhotoId,
    name: OsString,
    through_link: bool,
}

impl EntryOwner {
    fn matches(&self, entry: &Path) -> bool {
        entry.file_name() == Some(self.name.as_os_str()) || crate::walk::same_link(&entry.with_file_name(&self.name), entry)
    }
}

impl EntryOwners {
    fn new<'a>(paths: impl Iterator<Item = (PhotoId, &'a str)>, wanted: &HashSet<EntryKey>, moved_links: &MovedLinks, cancel: &AtomicBool) -> Self {
        let mut owners = Self::default();
        if wanted.is_empty() {
            return owners;
        }
        let mut folders = HashMap::new();
        for (id, path) in paths {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut at = trash_owner_path(Path::new(path)).into_owned();
            let mut followed = HashSet::new();
            while let (Some(parent), Some(name)) = (at.parent(), at.file_name()) {
                let resolved = folders.entry(parent.to_path_buf()).or_insert_with(|| parent.canonicalize().ok());
                let Some(folder) = resolved else { break };
                let entry = folder.join(name);
                if followed.contains(&entry) || cancel.load(Ordering::Relaxed) {
                    break;
                }
                let key = (folder.clone(), name.to_string_lossy().to_lowercase());
                if wanted.contains(&key) {
                    owners.entries.entry(key.clone()).or_default().push(EntryOwner {
                        id,
                        name: name.to_os_string(),
                        through_link: !followed.is_empty(),
                    });
                }
                // Resolve each link's parent before interpreting its target, including relative targets.
                let to = match std::fs::read_link(&entry) {
                    Ok(to) => Some(to),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => moved_links.get(&key).and_then(|links| {
                        links
                            .iter()
                            .find(|(path, _)| *path == entry)
                            .or(match links.as_slice() {
                                [link] => Some(link),
                                _ => None,
                            })
                            .map(|(_, to)| to.clone())
                    }),
                    Err(_) => None,
                };
                let Some(to) = to else { break };
                followed.insert(entry);
                at = folder.join(to);
                if let Cow::Owned(normalized) = trash_owner_path(&at) {
                    at = normalized;
                }
            }
        }
        owners
    }

    fn key(entry: &Path) -> Option<EntryKey> {
        Some((entry.parent()?.to_path_buf(), entry.file_name()?.to_string_lossy().to_lowercase()))
    }

    fn of(&self, entry: &Path) -> impl Iterator<Item = &EntryOwner> {
        Self::key(entry).and_then(|key| self.entries.get(&key)).into_iter().flatten()
    }

    /// Process selected links before entries they traverse. The target moves only after
    /// its selected dependents have had a chance to move or keep it.
    fn move_order<'a>(&self, named: &'a [Planned], real_folders: &HashMap<PathBuf, Option<PathBuf>>, cancel: &AtomicBool) -> Vec<&'a Planned> {
        if cancel.load(Ordering::Relaxed) || !self.entries.values().flatten().any(|owner| owner.through_link) {
            return named.iter().collect();
        }
        let positions: HashMap<_, _> = named.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
        let mut targets: HashMap<_, Vec<_>> = HashMap::new();
        let mut incoming = vec![0; named.len()];
        for (i, p) in named.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return named.iter().collect();
            }
            let Some(entry) = real_entry(real_folders, &p.file) else { continue };
            for owner in self.of(&entry).filter(|owner| owner.through_link && owner.id != p.id) {
                if let Some(&link) = positions.get(&owner.id)
                    && owner.matches(&entry)
                {
                    targets.entry(link).or_default().push(i);
                    incoming[i] += 1;
                }
            }
        }
        if targets.is_empty() {
            return named.iter().collect();
        }
        let mut ready: BinaryHeap<_> = incoming.iter().enumerate().filter(|(_, count)| **count == 0).map(|(i, _)| Reverse(i)).collect();
        let mut order = Vec::with_capacity(named.len());
        while let Some(Reverse(i)) = ready.pop() {
            if cancel.load(Ordering::Relaxed) {
                return named.iter().collect();
            }
            order.push(&named[i]);
            for target in targets.remove(&i).into_iter().flatten() {
                incoming[target] -= 1;
                if incoming[target] == 0 {
                    ready.push(Reverse(target));
                }
            }
        }
        // A link cycle cannot resolve to a file. Let the usual file and ownership checks report it.
        order.extend(named.iter().zip(incoming).filter(|(_, count)| *count > 0).map(|(p, _)| p));
        order
    }
}

/// The names a sidecar of `original` is looked for under: every one LightCraft reads it from
/// ([`sidecar_candidates`]).
fn sidecar_names(original: &str) -> Vec<PathBuf> {
    sidecar_candidates(original, SidecarNaming::Stem).collect()
}

/// A snapshot of one folder after the originals have moved. XMP entries are never owners,
/// so moving a sidecar changes only its name bucket.
struct SidecarListing {
    names: HashMap<String, Vec<(String, bool)>>,
    owners: HashSet<String>,
}

impl SidecarListing {
    fn new(entries: Vec<(OsString, bool)>) -> Self {
        let mut index = Self { names: HashMap::new(), owners: HashSet::new() };
        for (name, file) in entries {
            if file {
                index.owners.extend(sidecar_owner_names(Path::new(&name)));
            }
            if Path::new(&name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("xmp"))
                && let Ok(name) = name.into_string()
            {
                index.names.entry(name.to_lowercase()).or_default().push((name, file));
            }
        }
        index
    }

    /// Find the same names a probe would find. An exact non-file blocks an alternate spelling.
    /// If no exact entry is listed, use a spelling only when it resolves to the same file.
    fn sidecars(&self, fs: &dyn MoveFs, folder: &Path, candidates: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for path in candidates {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let Some(bucket) = self.names.get(&name.to_lowercase()) else { continue };
            let exact = bucket.iter().any(|(entry, _)| entry == name);
            for (entry, file) in bucket {
                if !*file || exact && entry != name {
                    continue;
                }
                let candidate = folder.join(entry);
                if !found.contains(&candidate) && (entry == name || fs.same_file(&path, &candidate)) {
                    found.push(candidate);
                }
            }
        }
        found
    }

    fn remove(&mut self, sidecar: &Path) {
        if let Some(name) = sidecar.file_name().and_then(|n| n.to_str())
            && let Some(bucket) = self.names.get_mut(&name.to_lowercase())
        {
            bucket.retain(|(entry, _)| entry != name);
        }
    }
}

struct Sidecars<'a> {
    fs: &'a dyn MoveFs,
    bin: &'a dyn Bin,
    should_stop: &'a dyn Fn() -> bool,
    beside: &'a Kept,
    real_folders: &'a HashMap<PathBuf, Option<PathBuf>>,
    /// One listing per folder, taken on first need after the originals moved.
    listings: HashMap<PathBuf, Option<SidecarListing>>,
    /// Sidecars moved to the Trash: each goes once (a raw and a JPEG may share one).
    taken: HashSet<PathBuf>,
    /// How many originals went from each folder.
    per_folder: HashMap<PathBuf, usize>,
    /// Sidecars left behind, by their lower-cased path: spellings of one file (a disk that
    /// ignores case) count once, two files that differ only in case count twice.
    left: HashMap<String, Vec<PathBuf>>,
    /// Lookups that broke off: each may have left a sidecar.
    broke_off: usize,
    room: Room,
}

impl Sidecars<'_> {
    fn listing(&mut self, folder: &Path) -> Option<&SidecarListing> {
        self.listings.entry(folder.to_path_buf()).or_insert_with(|| list(folder).map(SidecarListing::new)).as_ref()
    }

    /// Counts `sidecar` as left behind, unless it or another spelling of it already is.
    fn leave_behind(&mut self, sidecar: PathBuf) {
        let fs = self.fs;
        let list = self.left.entry(sidecar.to_string_lossy().to_lowercase()).or_default();
        if !list
            .iter()
            .any(|o| *o == sidecar || fs.same_file(o, &sidecar) && (o.file_name() == sidecar.file_name() || !(fs.listed(o) && fs.listed(&sidecar))))
        {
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

    /// The sidecars of original `g`: those of a file that went to the Trash and are its alone go
    /// there too (into `moved`); the rest are counted as left.
    fn of(&mut self, g: &Gone, moved: &mut Vec<Trashed>) {
        let fs = self.fs;
        let many = self.per_folder.get(&g.folder).is_some_and(|n| *n >= LIST_FOLDER_AT);
        let mut candidates = sidecar_names(&g.path);
        if !many || self.listing(&g.folder).is_none() {
            candidates.retain(|path| fs.is_file(path));
        }
        if candidates.is_empty() {
            return;
        }
        let found = match self.listing(&g.folder) {
            Some(entries) => entries.sidecars(fs, &g.folder, candidates),
            // The names are still reported as left behind when ownership cannot be checked.
            None => candidates,
        };
        let real_key = if cfg!(windows) {
            self.real_folders.get(&g.folder).and_then(Option::as_ref).map(|folder| folder_index_key(&folder.to_string_lossy()))
        } else {
            None
        };
        for sidecar in found {
            if self.taken.contains(&sidecar) {
                continue;
            }
            if g.erased || (self.should_stop)() || !self.is_free(g, real_key.as_deref(), &sidecar) || (self.should_stop)() {
                self.leave_behind(sidecar);
                continue;
            }
            let mark = FileMark::of(&sidecar);
            let went = match self.room.take(&sidecar, self.bin, mark.as_ref(), Vec::new) {
                // (it isn't left: undo tells of it)
                Err(BinError::Lost(why)) => Ok(Trashed::lost(&sidecar, why, mark)),
                other => other,
            };
            match went {
                Ok(trashed) => {
                    if let Some(entries) = self.listings.get_mut(&g.folder).and_then(Option::as_mut) {
                        entries.remove(&sidecar);
                    }
                    moved.push(trashed);
                    self.forget_left(&sidecar);
                    self.taken.insert(sidecar);
                }
                Err(_) => self.leave_behind(sidecar),
            }
        }
    }

    /// Whether `sidecar` (`S.xmp`) is nobody's but the original's (gone from the folder by now):
    /// no file in the folder may use it, and no photo that stays in the
    /// library is such a file there. When in doubt (a folder that can't be listed): not free.
    fn is_free(&mut self, g: &Gone, real_key: Option<&str>, sidecar: &Path) -> bool {
        let Some(of) = sidecar.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { return false };
        if self.beside.holds(&g.key, &of) || real_key.is_some_and(|key| key != g.key && self.beside.holds(key, &of)) {
            return false;
        }
        let Some(entries) = self.listing(&g.folder) else { return false };
        !entries.owners.contains(&of)
    }
}

/// Whether the file of `q`, which was `p`'s too, went with it: it has the same path, or nothing is at its own now.
fn went_with(q: &Planned, p: &Planned) -> bool {
    q.file == p.file || std::fs::symlink_metadata(&q.file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Moves that still need a catalog commit or compensation.
struct Moved {
    groups: Vec<(PhotoId, Taken)>,
    bin: Arc<dyn Bin>,
    library: Arc<()>,
    lease: TrashLease,
}

impl Moved {
    fn recovery(&self) -> TrashRecovery {
        TrashRecovery {
            bin: Arc::clone(&self.bin),
            library: Arc::clone(&self.library),
            folder: self.lease.library_lock.as_deref().and_then(LibraryLock::folder).cloned(),
            pending: Vec::new(),
        }
    }

    fn put_back(&mut self, s: Option<&Session>) -> Option<String> {
        let mut recovery = self.recovery();
        let note = self.restore_all(s, &mut recovery);
        if recovery.pending() > 0 {
            self.lease.recovery.lock().unwrap_or_else(PoisonError::into_inner).push(recovery);
        }
        note
    }

    fn restore_all(&mut self, s: Option<&Session>, recovery: &mut TrashRecovery) -> Option<String> {
        let groups = std::mem::take(&mut self.groups).into_iter().map(|(_, taken)| RecoveryGroup::from_taken(taken));
        let original = s.filter(|s| Arc::ptr_eq(&self.library, &s.library_identity));
        let restored = recovery.restore(original, groups, RestoreMode::Together);
        // After a switch or drop, only the lease can reach the original cache.
        for path in restored.back.iter().filter(|p| p.is_file()).filter_map(|p| p.to_str()) {
            self.lease.availability.found(path);
        }
        restored.note
    }
}

impl Drop for Moved {
    fn drop(&mut self) {
        if !self.groups.is_empty()
            && let Ok(Some(note)) = crate::guard::catch("put back a dropped Trash job", || self.put_back(None))
        {
            log::warn!("{note}");
        }
    }
}

/// File operations awaiting [`TrashWork::finish`] in the original library.
#[must_use = "dropping unfinished Trash work attempts to put the files back"]
pub struct TrashWork {
    removed: Vec<PhotoId>,
    /// The path each photo in `removed` had when the work was planned (`None`: no file).
    planned: HashMap<PhotoId, Option<String>>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    /// Photos that leave without a file moved (counted in the answer while they leave).
    missing: HashSet<PhotoId>,
    shared: HashSet<PhotoId>,
    sidecars_left: usize,
    no_trash: Vec<u64>,
    changed_originals: Vec<u64>,
    retry_candidates: HashMap<PhotoId, EraseCandidate>,
    /// The ids in `retry_candidates`, in plan order.
    retry_order: Vec<PhotoId>,
    failed: Vec<Value>,
    /// Where `failed` first tells of a file that is gone without it being known where it is.
    first_lost: Option<usize>,
    stopped: usize,
    browsed: usize,
    include_local: bool,
    revision: u64,
    real_folders: HashMap<PathBuf, Option<PathBuf>>,
    moved_links: MovedLinks,
    moved: Moved,
}

struct NewOwners<'a> {
    originals: EntryOwners,
    beside: Kept,
    real_folders: &'a HashMap<PathBuf, Option<PathBuf>>,
}

impl<'a> NewOwners<'a> {
    fn find(
        s: &Session,
        revision: u64,
        leaving: &[PhotoId],
        groups: &HashMap<PhotoId, Taken>,
        real_folders: &'a HashMap<PathBuf, Option<PathBuf>>,
        moved_links: &MovedLinks,
    ) -> Option<Self> {
        if s.catalog.revision == revision || groups.values().all(|g| g.original.now == Whereabouts::Erased) {
            return None;
        }
        let leaving: HashSet<_> = leaving.iter().copied().collect();
        let paths: Vec<_> = match s.catalog.photos_changed_since(revision, Aspects::FILE.with(Aspects::PRESENCE)) {
            Some(ids) => ids.into_iter().filter(|id| !leaving.contains(id)).filter_map(|id| file_of(s, id).map(|p| (id, p))).collect(),
            None => catalog_paths(&s.catalog).filter(|(id, _)| !leaving.contains(id)).collect(),
        };
        if paths.is_empty() {
            return None;
        }
        let wanted = groups
            .values()
            .filter(|g| g.original.now != Whereabouts::Erased)
            .filter_map(|g| EntryOwners::key(&real_entry(real_folders, &g.original.from)?))
            .collect();
        // Completing already-started moves or putting them back is required even after a stop.
        let originals = EntryOwners::new(paths.iter().copied(), &wanted, moved_links, &AtomicBool::new(false));
        let mut beside = Kept::default();
        let mut folders = HashMap::new();
        for (_, path) in paths {
            let recorded = Path::new(path);
            let owner = trash_owner_path(recorded);
            beside.add(recorded, &owner, real_owner_folder_key(&owner, &mut folders));
        }
        Some(Self { originals, beside, real_folders })
    }

    fn holds(&self, entry: &Path) -> bool {
        // The moved entry is absent. An existing alternate-case entry is independent.
        self.originals.of(entry).any(|owner| {
            entry.file_name() == Some(owner.name.as_os_str())
                || entry.with_file_name(&owner.name).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
    }

    fn holds_sidecar(&self, path: &Path) -> bool {
        let Some(of) = path.file_stem().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
        [
            photo_folder_index_key(&path.to_string_lossy()),
            real_entry(self.real_folders, path).and_then(|p| photo_folder_index_key(&p.to_string_lossy())),
        ]
        .into_iter()
        .flatten()
        .any(|key| self.beside.holds(&key, &of))
    }

    /// Put back new owners' files, leaving the remaining groups available to undo.
    fn compensate(
        &self,
        s: &Session,
        removed: &[PhotoId],
        groups: &mut HashMap<PhotoId, Taken>,
        recovery: &mut TrashRecovery,
        failed: &mut Vec<Value>,
    ) -> (Vec<PhotoId>, usize) {
        let mut restored = Vec::new();
        let mut sidecars_left = 0;
        // what came back, published once when every group is done: a link restored before its target
        // is no file yet when its own group is done
        let mut found: Vec<PathBuf> = Vec::new();
        for id in removed {
            let Some(mut group) = groups.remove(id) else { continue };
            let put_original = group.original.now != Whereabouts::Erased
                && real_entry(self.real_folders, &group.original.from).is_some_and(|entry| self.holds(&entry));
            if put_original {
                let path = group.original.from.clone();
                let aliases = group.aliases.clone();
                let put = recovery.restore(Some(s), [RecoveryGroup::from_taken(group)], RestoreMode::Together);
                sidecars_left += put.sidecars;
                if let Some(why) = put.note {
                    failed.push(json!({"id": id.0, "path": path, "why": why}));
                }
                if put.originals > 0 {
                    restored.push(*id);
                    // the new owners' own paths too (they are not among the selected aliases)
                    let owners = real_entry(self.real_folders, &path)
                        .into_iter()
                        .flat_map(|entry| self.originals.of(&entry).map(|o| o.id).collect::<Vec<_>>());
                    found.extend(owners.filter_map(|owner| file_of(s, owner).map(PathBuf::from)));
                    found.extend(aliases);
                    found.push(path);
                }
                continue;
            }
            for sidecar in group.sidecars.extract_if(.., |sidecar| self.holds_sidecar(&sidecar.from)) {
                let path = sidecar.from.clone();
                let detached = RecoveryGroup {
                    original: Place::Out(group.original.clone()),
                    original_pending: false,
                    aliases: Vec::new(),
                    sidecars: vec![sidecar],
                };
                let put = recovery.restore(Some(s), [detached], RestoreMode::DetachedSidecar);
                sidecars_left += put.sidecars;
                if let Some(why) = put.note {
                    failed.push(json!({"id": id.0, "path": path, "why": why}));
                }
            }
            groups.insert(*id, group);
        }
        if Arc::ptr_eq(&recovery.library, &s.library_identity) {
            s.files_found(&found);
        }
        (restored, sidecars_left)
    }
}

/// The command result and the files that can still be put back after compensation.
#[must_use]
pub struct TrashFinish {
    pub result: Result<Value>,
    pub(crate) lost_original: bool,
    pub recovery: TrashRecovery,
    /// Evidence for asking permission to erase photos reported in `noTrash`.
    pub retry_survey: Survey,
}

/// Files with a known Trash location that could not be put back. Keep this
/// handle across retries. It carries the original Bin and uses no undo or redo history.
/// If the system gives no location for an original, restore it and its sidecars manually
/// from the Trash. The engine cannot verify which file belongs with those sidecars.
pub struct TrashRecovery {
    bin: Arc<dyn Bin>,
    library: Arc<()>,
    folder: Option<OpenedFolder>,
    pending: Vec<RecoveryGroup>,
}

struct RecoveryGroup {
    /// The original's recorded identity, including when only a sidecar needs recovery.
    original: Place,
    original_pending: bool,
    aliases: Vec<PathBuf>,
    sidecars: Vec<Trashed>,
}

impl RecoveryGroup {
    fn from_taken(Taken { original, sidecars, aliases }: Taken) -> Self {
        Self { original: Place::Out(original), original_pending: true, aliases, sidecars }
    }

    fn pending(&self) -> usize {
        usize::from(self.original_pending) + self.sidecars.len()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestoreMode {
    /// Restore a detached sidecar for a new owner.
    DetachedSidecar,
    /// Restore sidecars only after restoring their original.
    Together,
    /// Recheck the original, including one manually restored since the first attempt.
    Retry,
}

#[derive(Default)]
struct RestoredTrash {
    originals: usize,
    sidecars: usize,
    note: Option<String>,
    /// The files put back, when no session was there to be told (`restore` called without one).
    back: Vec<PathBuf>,
}

impl TrashRecovery {
    /// Recover files left behind by Undo when its catalog redo is discarded.
    pub(crate) fn from_history(s: &Session, groups: impl IntoIterator<Item = Returned>) -> Self {
        let folder = s.library.as_ref().and_then(|l| l.lock.as_deref()).and_then(LibraryLock::folder).cloned();
        Self::new(Arc::clone(&s.trash), Arc::clone(&s.library_identity), folder, groups)
    }

    /// The files of `groups` that are still in the Trash, at a known place, for `library`.
    fn new(bin: Arc<dyn Bin>, library: Arc<()>, folder: Option<OpenedFolder>, groups: impl IntoIterator<Item = Returned>) -> Self {
        let pending = groups
            .into_iter()
            .map(|Returned { original, sidecars, aliases }| RecoveryGroup {
                original_pending: matches!(&original, Place::Out(file) if file.has_known_location()),
                original,
                aliases,
                sidecars: sidecars
                    .into_iter()
                    .filter_map(|place| match place {
                        Place::Out(file) if file.has_known_location() => Some(file),
                        _ => None,
                    })
                    .collect(),
            })
            .filter(|g| g.pending() > 0)
            .collect();
        Self { bin, library, folder, pending }
    }

    pub fn pending(&self) -> usize {
        self.pending.iter().map(RecoveryGroup::pending).sum()
    }

    /// After a library switch, a successor session may now own the original catalog.
    /// Hold its lock only for the retry, so idle recovery handles never block reopening.
    fn lock_for_retry(&self, s: &Session) -> Result<Option<LibraryLock>> {
        let Some(folder) = &self.folder else { return Ok(None) };
        let current = s.library.as_ref().and_then(|l| l.lock.as_deref());
        if current.is_some_and(|lock| lock.dir() == folder.path() && lock.folder().is_some_and(|f| folder.same_folder(f))) {
            return Ok(None);
        }
        folder.check().map_err(|e| EngineError::Other(e.to_string()))?;
        let lock = crate::library::lock_in(folder.path(), folder)?;
        if !lock.held() {
            return Err(EngineError::Other("could not lock the original library to restore files from the Trash".into()));
        }
        Ok(Some(lock))
    }

    /// Retry only outstanding put-backs and report any that still fail. While a Trash job is
    /// active in `s`, leave all restores pending. Refresh availability only for the original library.
    pub fn retry(&mut self, s: &Session) -> Option<String> {
        if let Err(error) = s.refuse_while_trashing("library.retryTrashRestores") {
            return Some(error.to_string());
        }
        if self.pending.is_empty() {
            return None;
        }
        let _lock = match self.lock_for_retry(s) {
            Ok(lock) => lock,
            Err(error) => return Some(error.to_string()),
        };
        let pending = std::mem::take(&mut self.pending);
        self.restore(Some(s), pending, RestoreMode::Retry).note
    }

    /// Put the files back original first: a sidecar comes back only after its original did, so a
    /// file that took the original's place never gets the old sidecar. What cannot come back stays pending.
    fn put_back_together(&mut self, s: &Session, taken: impl IntoIterator<Item = Taken>) -> Option<String> {
        self.restore(Some(s), taken.into_iter().map(RecoveryGroup::from_taken), RestoreMode::Together).note
    }

    /// Undo owns these files after a partial catalog commit. Keep each file's location in
    /// history as the put-backs succeed or fail, so only one path can retry a failed restore.
    fn compensate_for_history(&self, s: &mut Session, mut groups: Vec<Taken>) -> Option<String> {
        let mut undone = Undone::default();
        let mut back = Vec::new();
        let mut deferred_sidecars = 0;
        for group in &mut groups {
            undone.put_for_history(&mut group.original, self.bin.as_ref(), &group.aliases, &mut back);
            let original_back = matches!(group.original.now, Whereabouts::InPlace { .. });
            for sidecar in &mut group.sidecars {
                if original_back || sidecar.is_lost() {
                    undone.put_for_history(sidecar, self.bin.as_ref(), &[], &mut back);
                } else {
                    deferred_sidecars += 1;
                }
            }
        }
        s.files_found(&back);
        if !groups.is_empty()
            && let Some(entry) = s.undo.last_mut()
        {
            entry.trash = Some(TrashStep::PutBack(groups));
        }
        let note = undone.note()?;
        if deferred_sidecars == 0 {
            return Some(note);
        }
        Some(format!("{note}; {} left in the Trash with their originals until Undo", files(deferred_sidecars)))
    }

    fn restore(&mut self, s: Option<&Session>, groups: impl IntoIterator<Item = RecoveryGroup>, mode: RestoreMode) -> RestoredTrash {
        let mut result = RestoredTrash::default();
        let mut undone = Undone::default();
        let mut back = Vec::new();
        let mut blocked = 0;
        let mut first_blocked = None;
        let mut left_in_trash = 0;
        for mut group in groups {
            // whether the original was put back by this call (its mark is then not asked again)
            let mut put_now = false;
            if group.original_pending
                && let Place::Out(original) = &group.original
            {
                if mode == RestoreMode::Retry && group.original.verified_at_destination() {
                    // The original was restored manually while the retry was pending.
                    back.push(original.from.clone());
                    back.extend(group.aliases.iter().filter(|alias| crate::walk::same_link(&original.from, alias)).cloned());
                    group.original_pending = false;
                    result.originals += 1;
                } else {
                    let restored = undone.put(original, self.bin.as_ref(), &group.aliases, &mut back);
                    put_now = matches!(restored, Place::Back(_));
                    result.originals += usize::from(put_now);
                    group.original_pending = matches!(&restored, Place::Out(file) if file.has_known_location());
                    group.original = restored;
                }
            }
            // an original with no known place, in the Trash or at all, or erased, can never be verified at
            // its destination: no retry could release its sidecars
            let original_lost =
                matches!(&group.original, Place::Out(Trashed { now: Whereabouts::InTrash | Whereabouts::Lost { .. } | Whereabouts::Erased, .. }));
            let original_back = put_now || group.original.verified_at_destination();
            group.sidecars.retain(|sidecar| {
                if mode != RestoreMode::DetachedSidecar && !original_back && !sidecar.is_lost() {
                    if original_lost {
                        left_in_trash += 1;
                        return false;
                    }
                    blocked += 1;
                    first_blocked.get_or_insert_with(|| group.original.path().to_path_buf());
                    return true;
                }
                match undone.put(sidecar, self.bin.as_ref(), &[], &mut back) {
                    Place::Back(_) => {
                        result.sidecars += 1;
                        false
                    }
                    Place::Out(file) => file.has_known_location(),
                }
            });
            if group.pending() > 0 {
                self.pending.push(group);
            }
        }
        match s {
            Some(s) if Arc::ptr_eq(&self.library, &s.library_identity) => s.files_found(&back),
            Some(_) => {}
            None => result.back = back,
        }
        undone.left_in_trash(left_in_trash);
        let blocked_note = first_blocked.map(|path| {
            format!(
                "{} could not be put back from the Trash because the original at {} is missing, changed or unverifiable",
                files(blocked),
                path.display()
            )
        });
        result.note = match (undone.note(), blocked_note) {
            (Some(note), Some(blocked)) => Some(format!("{note}; {blocked}")),
            (note, blocked) => note.or(blocked),
        };
        result
    }
}

impl TrashWork {
    /// How many originals were not reached because the job was cancelled.
    pub fn stopped(&self) -> usize {
        self.stopped
    }

    /// Put the moved files back, keeping unresolved restores available in the original session. What did not come back
    /// is said, and so is why a file whose place isn't known can't.
    pub fn put_back(mut self, s: &mut Session) -> Option<String> {
        let notes: Vec<String> = [self.moved.put_back(Some(s)), self.why_lost()].into_iter().flatten().collect();
        (!notes.is_empty()).then(|| notes.join("; "))
    }

    /// Why the first original that is gone without a known place is.
    fn why_lost(&self) -> Option<String> {
        self.failed.get(self.first_lost?)?["why"].as_str().map(str::to_string)
    }

    /// Take the photos whose files went out of the library as one undo step. Keep the
    /// returned recovery handle if any files still need putting back, even if the result is an error.
    pub fn finish(self, s: &mut Session, c: &str) -> TrashFinish {
        self.finish_with_commit(s, c, Session::commit)
    }

    pub(crate) fn finish_with_commit(mut self, s: &mut Session, c: &str, commit: impl FnOnce(&mut Session, &str, Op) -> Result<()>) -> TrashFinish {
        let mut recovery = self.moved.recovery();
        let candidates = std::mem::take(&mut self.retry_candidates);
        let order = std::mem::take(&mut self.retry_order);
        let retry_survey = Survey { library: Arc::clone(&self.moved.library), folders: HashMap::new(), candidates, order };
        let lost_original = self.first_lost.is_some();
        let result = self.finish_with_recovery(s, c, &mut recovery, commit);
        TrashFinish { result, lost_original, recovery, retry_survey }
    }

    fn finish_with_recovery(
        self,
        s: &mut Session,
        c: &str,
        recovery: &mut TrashRecovery,
        commit: impl FnOnce(&mut Session, &str, Op) -> Result<()>,
    ) -> Result<Value> {
        let why_lost = self.why_lost();
        let TrashWork {
            mut removed,
            planned,
            owner,
            mut missing,
            mut shared,
            mut sidecars_left,
            no_trash,
            changed_originals,
            mut failed,
            first_lost,
            stopped,
            browsed,
            include_local,
            revision,
            real_folders,
            moved_links,
            mut moved,
            ..
        } = self;
        if !Arc::ptr_eq(&moved.library, &s.library_identity) {
            let why = "the library changed before the Trash operation could finish";
            let notes = [Some(why.to_string()), moved.restore_all(None, recovery), why_lost];
            return Err(bad(c, notes.into_iter().flatten().collect::<Vec<_>>().join("; ")));
        }
        let groups = std::mem::take(&mut moved.groups);
        // Invalidate only paths that went. A successful put-back repopulates the cache.
        for (_, group) in &groups {
            for path in std::iter::once(&group.original.from).chain(&group.aliases).filter_map(|p| p.to_str()) {
                s.media.availability.invalidate(path);
            }
        }
        let mut groups: HashMap<PhotoId, Taken> = groups.into_iter().collect();
        // a photo whose file was changed in the library while the files moved (linked to another
        // file, or gone) does not leave: its file is not the one that was moved
        let changed: Vec<PhotoId> = removed
            .iter()
            .copied()
            .filter(|id| {
                s.catalog.photo(*id).is_none_or(|p| p.local && !include_local) || file_of(s, *id) != planned.get(id).and_then(|p| p.as_deref())
            })
            .collect();
        // (erased files can't come back: they are counted all the same)
        let mut lost = 0usize;
        let mut first_unresolved = first_lost;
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
                        if let Some(note) = recovery.put_back_together(s, [taken]) {
                            first_unresolved.get_or_insert(failed.len());
                            why = format!("{why}: {note}");
                        }
                    }
                }
            }
            failed.push(json!({"id": id.0, "path": planned.get(id).cloned().flatten(), "why": why}));
        }
        if let Some(owners) = NewOwners::find(s, revision, &removed, &groups, &real_folders, &moved_links) {
            let first_failure = failed.len();
            let (restored, sidecars) = owners.compensate(s, &removed, &mut groups, recovery, &mut failed);
            if failed.len() > first_failure {
                first_unresolved.get_or_insert(first_failure);
            }
            sidecars_left += sidecars;
            let restored: HashSet<_> = restored.iter().map(|id| *owner.get(id).unwrap_or(id)).collect();
            shared.extend(removed.iter().copied().filter(|id| restored.contains(owner.get(id).unwrap_or(id))));
        }
        first_unresolved = told_first(&mut failed, first_unresolved);
        let taken: Vec<_> = removed.iter().filter_map(|id| groups.remove(id).map(|taken| (*id, taken))).collect();
        let files = || taken.iter().flat_map(|(_, group)| group.files());
        let erased_now = files().filter(|t| t.now == Whereabouts::Erased).count();
        let sidecars_lost: Vec<_> = files()
            .filter_map(|t| if let Whereabouts::Lost { why, .. } = &t.now { Some(json!({"path": t.from, "why": why})) } else { None })
            .collect();
        let trashed = files().count() - erased_now - sidecars_lost.len();
        let erased = erased_now + lost;
        if removed.is_empty() {
            // Report stops, files awaiting erase consent and completed erases in the result.
            // When only failures remain, report them as an error and keep any pending recovery.
            if failed.is_empty() || !no_trash.is_empty() || stopped > 0 || lost > 0 {
                return Ok(json!({
                    "removed": 0, "trashed": 0, "erased": lost, "missing": 0, "shared": 0, "sidecarsLeft": sidecars_left, "sidecarsLost": [],
                    "noTrash": no_trash, "changedOriginals": changed_originals, "failed": failed, "skipped": browsed, "stopped": stopped,
                    "pendingRestores": recovery.pending(),
                }));
            }
            let why = failed
                .get(first_unresolved.unwrap_or_default())
                .and_then(|f| f["why"].as_str())
                .unwrap_or("the files could not be moved to the Trash");
            let more = if failed.len() > 1 { format!(" (and {} more)", failed.len() - 1) } else { String::new() };
            let effect = if first_unresolved.is_some() { "" } else { ": nothing was changed" };
            return Err(bad(c, format!("{why}{more}{effect}")));
        }
        let before = s.visible_cloned();
        let n = removed.len();
        // counted while the records are there
        let in_my_photos = removed.iter().filter(|id| s.catalog.photo(**id).is_some_and(|p| !p.local)).count();
        let whose = if n == 1 { "Photo's".to_string() } else { format!("{n} Photos'") };
        let label = if trashed == 0 && erased_now > 0 { format!("Erase {whose} Files") } else { format!("Move {whose} Files to Trash") };
        // a slider drag open on one of the photos that leave is its own undo step first, as for
        // Delete Permanently: undo then brings the photo back with its edit. A drag on a surviving
        // photo goes on through promotion or repointing.
        let drag_leaves = s.interaction.as_ref().is_some_and(|i| removed.contains(&i.photo));
        let mut partial = false;
        let committed = (if drag_leaves { s.end_interaction() } else { Ok(()) }).and_then(|()| {
            let op = s.catalog.delete_photos_permanently_ops(&removed);
            let result = commit(s, &label, op);
            partial = matches!(&result, Err(EngineError::Catalog(CatalogError::PartlyApplied { .. })));
            result
        });
        if let Err(e) = committed {
            // An erase cannot be compensated. Identify each affected original even when
            // the catalog rolls back and the command has no normal result to return.
            s.last_failed_trash_commit.clear();
            let mut erased_files = Vec::new();
            for (id, group) in &taken {
                if group.original.now == Whereabouts::Erased {
                    s.last_failed_trash_commit
                        .push(json!({"id": id.0, "path": group.original.from, "recordRemoved": s.catalog.photo(*id).is_none()}));
                    erased_files.push(format!("photo {}: {}", id.0, group.original.from.display()));
                }
            }
            let erased_note =
                (!erased_files.is_empty()).then(|| format!("permanently erased {} (see library.lastFailedTrashCommit)", erased_files.join(", ")));
            // A photo restored by the catalog rollback keeps its file, even if another
            // photo of the same entry is still removed and will leave again at redo.
            let still_used: HashSet<_> = removed
                .iter()
                .filter(|id| partial && s.catalog.photo(**id).is_some())
                .filter_map(|id| owner.get(id))
                .map(|of| if changed_ids.contains(of) { heirs.get(of).copied().unwrap_or(*of) } else { *of })
                .collect();
            let (for_history, for_recovery): (Vec<_>, Vec<_>) =
                taken.into_iter().partition(|(id, _)| partial && s.catalog.photo(*id).is_none() && !still_used.contains(id));
            let pending_history = recovery.compensate_for_history(s, for_history.into_iter().map(|(_, group)| group).collect());
            let pending_recovery = recovery.put_back_together(s, for_recovery.into_iter().map(|(_, group)| group));
            if partial {
                crate::cmd::library::select_after_deletion(s, &before);
            }
            let notes =
                [first_unresolved.and_then(|i| failed[i]["why"].as_str()).map(str::to_string), pending_history, pending_recovery, erased_note];
            let notes = notes.into_iter().flatten().collect::<Vec<_>>().join("; ");
            if notes.is_empty() {
                return Err(if partial { e } else { EngineError::Other(e.to_string()) });
            }
            return Err(match e {
                EngineError::Catalog(CatalogError::PartlyApplied { cause, remaining }) => EngineError::Catalog(CatalogError::PartlyApplied {
                    cause: Box::new(CatalogError::Invalid(format!("{cause}; {notes}"))),
                    remaining,
                }),
                e => EngineError::Other(format!("{e}; {notes}")),
            });
        }
        if let Some(entry) = s.undo.last_mut() {
            entry.trash = Some(TrashStep::PutBack(taken.into_iter().map(|(_, taken)| taken).collect()));
        }
        crate::cmd::library::select_after_deletion(s, &before);
        let mut result = json!({
            "removed": n,
            "trashed": trashed,
            "erased": erased,
            "missing": missing.len(),
            "shared": shared.len(),
            "sidecarsLeft": sidecars_left,
            "sidecarsLost": sidecars_lost,
            "noTrash": no_trash,
            "changedOriginals": changed_originals,
            "failed": failed,
            "skipped": browsed,
            "stopped": stopped,
            "pendingRestores": recovery.pending(),
        });
        // Local's records need not be in My Photos: say how many of those that left were
        if include_local {
            result["removedFromMyPhotos"] = json!(in_my_photos);
        }
        Ok(result)
    }
}

/// Move the failure that left a file out of its folder (`at`) to the front of `failed`, and say where it is now: only the
/// first reason is shown, and a file that merely stayed can wait.
fn told_first(failed: &mut [Value], at: Option<usize>) -> Option<usize> {
    failed.get_mut(..=at?)?.rotate_right(1);
    Some(0)
}
