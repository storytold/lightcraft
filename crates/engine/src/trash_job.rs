//! The work of `photo.trashFiles` (see [`crate::trash`]), in steps:
//!
//! 1. [`TrashPlan::new`] (session): check the selection.
//! 2. [`TrashPlan::survey`] (any thread): identify each folder's disk and whether it has a
//!    Trash, before any file moves, so the person can be asked about erasing first.
//! 3. [`TrashPlan::work`] (shared session borrow): refresh ownership and move the files,
//!    one by one, until cancelled, then move the sidecars of those that went.
//! 4. [`TrashWork::finish`] (session): the photos whose files went leave the library, as one undo
//!    step. The result also carries any files whose compensating put-back can be retried.
//!
//! Moving to the Trash checks for another photo of the file in its recorded and real folders.
//! Before the first permanent erase, one catalog pass indexes paths and symbolic-link hops that
//! reach a selected entry, regardless of their names. A photo that stays can keep that entry.
//! A folder with no Trash must still be on the surveyed disk, and erasure uses its surveyed path.
//!
//! `photo.trashFiles` and `library.emptyRecentlyDeleted {files: "trash"}`, the commands that run
//! these steps, come in the next pull request; until then nothing calls them, so no file is
//! moved or erased by the app, and the unit tests are their only caller.

// (`photo.trashFiles`, the next pull request, is the caller of `work` and everything it reaches;
// until then only the tests use them)
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Catalog, CatalogError, Op, PhotoId, Source, file_name_index_key, folder_index_key, photo_folder_index_key};
use serde_json::{Value, json};

use crate::activity::TaskHandle;
use crate::cmd::bad;
use crate::rename::MoveFs;
use crate::sidecar::{SidecarNaming, sidecar_path};
use crate::trash::{Bin, BinError, Place, Taken, TrashHere, TrashStep, Trashed, Undone, Whereabouts, list, sidecar_owner_names};
use crate::{EngineError, Result, Session};

/// From this many originals gone from one folder, the folder is listed once instead of probed per
/// photo: a cold SMB listing took a median 98 ms, one photo's 4 sidecar probes 12 ms (2026-10-20).
const LIST_FOLDER_AT: usize = 8;

/// What a panic in the work is reported as.
const WHAT: &str = "move files to the Trash";

/// What stays in the library, by folder (its folder-index key): the names and the stems (name
/// without the last extension) of its photos' files, lower-cased. A sidecar one of them may use
/// stays, also when that photo's file is not there right now (a disk that is away).
#[derive(Default)]
struct Kept {
    names: HashSet<(String, String)>,
    stems: HashSet<(String, String)>,
}

impl Kept {
    fn add_under(&mut self, key: &str, path: &Path) {
        if let Some(name) = path.file_name() {
            self.names.insert((key.to_string(), name.to_string_lossy().to_lowercase()));
        }
        if let Some(stem) = path.file_stem() {
            self.stems.insert((key.to_string(), stem.to_string_lossy().to_lowercase()));
        }
    }

    fn add(&mut self, path: &str) {
        if let Some(key) = photo_folder_index_key(path) {
            self.add_under(&key, Path::new(path));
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
    going: HashSet<PhotoId>,
    bin: Arc<dyn Bin>,
    library: Arc<()>,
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
}

struct Surveyed {
    trash: TrashHere,
    disk: Option<Disk>,
}

impl Survey {
    fn trash_of(&self, folder: &Path) -> TrashHere {
        self.folders.get(folder).map_or(TrashHere::Unknown, |f| f.trash)
    }
}

impl TrashPlan {
    /// The checks `photo.trashFiles` makes before anything (in its words), and what stays.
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
        Ok(TrashPlan { named, no_file, browsed, going, bin: s.trash.clone(), library: Arc::clone(&s.library_identity) })
    }

    /// The photos named that have a file (for erasing all of them that are on a disk without a
    /// Trash, as `noTrash: "delete"` says).
    pub fn file_ids(&self) -> HashSet<PhotoId> {
        self.named.iter().map(|p| p.id).collect()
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
            let disk = disk_of(folder);
            let trash = if disk.is_some() { self.bin.trash_here(folder) } else { TrashHere::Unknown };
            folders.insert(folder.to_path_buf(), Surveyed { trash, disk });
            if let Some(r) = row {
                r.progress(done, total);
            }
        }
        Survey { library: Arc::clone(&self.library), folders }
    }

    /// Find the current owners in the recorded and real folders, including offline sidecar owners.
    fn ownership(&self, s: &Session, real_folders: &HashMap<PathBuf, Option<PathBuf>>) -> Ownership {
        let mut owners = Ownership::default();
        let mut folders = HashSet::new();
        for p in &self.named {
            for key in [p.key.clone(), place_key(real_folders, p)] {
                if !folders.insert((&p.key, key.clone())) {
                    continue;
                }
                for id in s.catalog.photos_in_folder_any_case(&key) {
                    if self.going.contains(&id) {
                        continue;
                    }
                    let Some(path) = file_of(s, id) else { continue };
                    owners.near.entry((p.key.clone(), file_name_index_key(path).unwrap_or_default())).or_default().push(PathBuf::from(path));
                    owners.beside.add_under(&p.key, Path::new(path));
                }
            }
        }
        owners
    }

    /// Move or erase files until cancelled. Pass the survey used to ask for erase consent.
    /// The session borrow keeps catalog ownership stable until the last file operation.
    pub(crate) fn work(
        self,
        s: &Session,
        survey: Survey,
        erase: &HashSet<PhotoId>,
        cancel: &AtomicBool,
        row: Option<&TaskHandle>,
        fs: &dyn MoveFs,
    ) -> Result<TrashWork> {
        if !Arc::ptr_eq(&self.library, &s.library_identity) || !Arc::ptr_eq(&survey.library, &s.library_identity) {
            return Err(EngineError::Other("the library changed before its files could be moved".into()));
        }
        let selected = self.named.iter().map(|p| (p.id, Some(p.path.as_str()))).chain(self.no_file.iter().map(|id| (*id, None)));
        for (id, path) in selected {
            if s.catalog.photo(id).is_none_or(|p| p.local) || file_of(s, id) != path {
                return Err(EngineError::Other(format!("photo {} changed before its files could be moved", id.0)));
            }
        }
        let mut real_folders = HashMap::new();
        for p in &self.named {
            real_folders.entry(p.folder.clone()).or_insert_with(|| std::fs::canonicalize(&p.folder).ok());
        }
        let Ownership { near, mut beside } = self.ownership(s, &real_folders);
        let TrashPlan { named, no_file, browsed, bin, library, going } = self;
        // The other photos of one selected file are found one folder and name at a time.
        let mut by_place: HashMap<(String, String), Vec<&Planned>> = HashMap::new();
        let mut erase_entries = HashSet::new();
        for p in &named {
            by_place.entry((place_key(&real_folders, p), p.name.clone())).or_default().push(p);
            if erase.contains(&p.id)
                && let Some(disk) = survey.folders.get(&p.folder).and_then(|f| f.disk.as_ref())
                && let Some(name) = p.file.file_name()
            {
                erase_entries.insert((disk.canonical.clone(), name.to_string_lossy().to_lowercase()));
            }
        }
        let mut w = Worker {
            bin: bin.as_ref(),
            fs,
            survey: &survey,
            near: &near,
            by_place: &by_place,
            catalog: &s.catalog,
            going: &going,
            erase_entries,
            erase_owners: None,
            erase,
            cancel,
            confirmed: HashMap::new(),
            real_folders: &real_folders,
            done: HashMap::new(),
            owner: HashMap::new(),
            removed: no_file,
            left: HashSet::new(),
            groups: Vec::new(),
            gone: Vec::new(),
            stayed: Vec::new(),
            kept: HashSet::new(),
            missing: HashSet::new(),
            shared: HashSet::new(),
            no_trash: Vec::new(),
            failed: Vec::new(),
            stopped: 0,
        };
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
            listings: HashMap::new(),
            taken: HashSet::new(),
            per_folder: HashMap::new(),
            left: HashMap::new(),
            broke_off: 0,
        };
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
        Ok(TrashWork {
            removed: w.removed,
            planned,
            owner: w.owner,
            groups: w.groups,
            missing: w.missing,
            shared: w.shared,
            sidecars_left: sidecars.left.values().map(Vec::len).sum::<usize>() + sidecars.broke_off,
            no_trash: w.no_trash,
            failed: w.failed,
            stopped: w.stopped,
            browsed,
            bin,
            library,
        })
    }
}

/// The key of the folder a named photo's file is in, for finding the other photos of one file:
/// its current real path, falling back to the folder as recorded.
fn place_key(real_folders: &HashMap<PathBuf, Option<PathBuf>>, p: &Planned) -> String {
    real_folders.get(&p.folder).and_then(Option::as_ref).map_or_else(|| p.key.clone(), |c| folder_index_key(&c.to_string_lossy()))
}

/// Whether a photo that stays in the library may use `sidecar`: one in its folder (any letter
/// case) whose file is named like the sidecar's stem or has it as its stem. Asked at a redo, once
/// the catalog step is done.
pub(crate) fn library_holds(s: &Session, sidecar: &Path) -> bool {
    // (a name that is not text is not one a photo's path has: nothing can be told, so it stays)
    let (Some(text), Some(of)) = (sidecar.to_str(), sidecar.file_stem().map(|n| n.to_string_lossy().to_lowercase())) else { return true };
    let Some(key) = photo_folder_index_key(text) else { return true };
    let mut kept = Kept::default();
    for id in s.catalog.photos_in_folder_any_case(&key) {
        if let Some(path) = file_of(s, id) {
            kept.add_under(&key, Path::new(path));
        }
    }
    kept.holds(&key, &of)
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
    let canonical = std::fs::canonicalize(folder).ok()?;
    let device = std::fs::metadata(&canonical).ok()?.dev();
    Some(Disk { canonical, device })
}

#[cfg(windows)]
fn disk_of(folder: &Path) -> Option<Disk> {
    use std::os::windows::fs::OpenOptionsExt;
    let canonical = std::fs::canonicalize(folder).ok()?;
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
    catalog: &'a Catalog,
    going: &'a HashSet<PhotoId>,
    erase_entries: HashSet<(PathBuf, String)>,
    erase_owners: Option<EraseOwners>,
    erase: &'a HashSet<PhotoId>,
    cancel: &'a AtomicBool,
    /// What a real attempt said about a folder's Trash this run (over the survey's hint), and for
    /// "no Trash" the disk it was said of.
    confirmed: HashMap<PathBuf, (TrashHere, Option<Disk>)>,
    real_folders: &'a HashMap<PathBuf, Option<PathBuf>>,
    /// Files that went, and the photo that took each (another photo named may be the same file).
    done: HashMap<PathBuf, PhotoId>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    removed: Vec<PhotoId>,
    /// The photos in `removed`, to ask cheaply whether one has left.
    left: HashSet<PhotoId>,
    groups: Vec<(PhotoId, Taken)>,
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
    fn went(&mut self, p: &Planned, original: Trashed, others: &[&Planned]) {
        let erased = original.now == Whereabouts::Erased;
        self.gone.push(Gone { path: p.path.clone(), folder: p.folder.clone(), key: p.key.clone(), erased, group: self.groups.len() });
        let mut aliases = Vec::new();
        self.done.insert(p.file.clone(), p.id);
        // another spelling of it (a linked folder's) went with it, also when the work stops here;
        // a hard link or other entry that is still there is another file, and goes by itself
        for q in others {
            if q.file != p.file
                && std::fs::symlink_metadata(&q.file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && let std::collections::hash_map::Entry::Vacant(entry) = self.done.entry(q.file.clone())
            {
                entry.insert(p.id);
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
    fn same_disk(&self, folder: &Path) -> bool {
        let was = self.confirmed.get(folder).and_then(|c| c.1.as_ref());
        was.is_some_and(|was| disk_of(folder).as_ref() == Some(was))
    }

    /// One photo's file.
    fn one(&mut self, p: &Planned) {
        let survey_says = self.survey.trash_of(&p.folder);
        let trash = self.confirmed.get(&p.folder).map_or(survey_says, |c| c.0);
        let erasing = self.erase.contains(&p.id);
        // a disk without a Trash, and erasing was not asked for: the file is not looked at
        if trash == TrashHere::No && !erasing {
            self.no_trash.push(p.id.0);
            self.stay(p);
            return;
        }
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
        let others = self.others(p);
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
        // Capture the disk being offered to the Trash; it can change during the call.
        let attempted_disk = if erasing { disk_of(&p.folder) } else { None };
        match Trashed::take(&p.file, self.bin) {
            Ok(original) => {
                self.confirmed.insert(p.folder.clone(), (TrashHere::Yes, None));
                self.went(p, original, &others);
            }
            Err(BinError::NoTrash) => {
                self.confirmed.insert(p.folder.clone(), (TrashHere::No, attempted_disk));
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

    /// Erase one entry only if no photo that will stay uses it directly or through a link.
    fn erase_one(&mut self, p: &Planned, others: &[&Planned]) {
        let surveyed = self.survey.folders.get(&p.folder).and_then(|f| f.disk.as_ref());
        let confirmed = self.confirmed.get(&p.folder).and_then(|c| c.1.as_ref());
        let Some(disk) = surveyed.filter(|disk| confirmed == Some(*disk) && disk_of(&p.folder).as_ref() == Some(*disk)).cloned() else {
            self.no_trash.push(p.id.0);
            self.stay(p);
            return;
        };
        let mine = &disk.canonical;
        let Some(name) = p.file.file_name() else {
            self.fail(p, format!("{}: no file name to erase", p.path));
            return;
        };
        self.erase_owners.get_or_insert_with(|| EraseOwners::new(self.catalog, &self.erase_entries, self.cancel));
        if self.stopped_at(p) {
            return;
        }
        let entry = mine.join(name);
        if self.erase_owners.as_ref().and_then(|owners| owners.entries.get(&(mine.clone(), name.to_string_lossy().to_lowercase()))).is_some_and(
            |owners| {
                owners.iter().any(|owner| {
                    owner.id != p.id
                        && !self.left.contains(&owner.id)
                        && (owner.through_link || !self.going.contains(&owner.id) || self.kept.contains(&owner.id) || !self.erase.contains(&owner.id))
                        && (owner.name.as_os_str() == name || crate::walk::same_link(&mine.join(&owner.name), &entry))
                })
            },
        ) {
            self.share(p);
            return;
        }
        // the other photos named that are this file: it goes only when all of them may be
        // erased (one that may be erased but stayed earlier in this run keeps its file too)
        if others.iter().any(|q| !self.erase.contains(&q.id) || self.kept.contains(&q.id)) {
            self.share(p);
            return;
        }
        if self.stopped_at(p) {
            return;
        }
        if disk_of(&p.folder).as_ref() != Some(&disk) {
            self.no_trash.push(p.id.0);
            self.stay(p);
            return;
        }
        match self.bin.erase(&entry) {
            // (its sidecars stay: only the file that was asked about is erased)
            Ok(()) => self.went(p, Trashed { from: p.file.clone(), now: Whereabouts::Erased }, others),
            Err(e) => self.fail(p, format!("{}: can't be erased: {e}", p.path)),
        }
    }
}

/// The catalog paths that reach entries eligible for erasure, indexed on the first erase.
#[derive(Default)]
struct EraseOwners {
    entries: HashMap<(PathBuf, String), Vec<EraseOwner>>,
}

struct EraseOwner {
    id: PhotoId,
    name: OsString,
    through_link: bool,
}

impl EraseOwners {
    fn new(catalog: &Catalog, wanted: &HashSet<(PathBuf, String)>, cancel: &AtomicBool) -> Self {
        let mut owners = Self::default();
        let mut folders = HashMap::new();
        for photo in catalog.photos() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Source::File { path } = &photo.source else { continue };
            let mut at = PathBuf::from(path);
            let mut followed = HashSet::new();
            while let (Some(parent), Some(name)) = (at.parent(), at.file_name()) {
                let resolved = folders.entry(parent.to_path_buf()).or_insert_with(|| std::fs::canonicalize(parent).ok());
                let Some(folder) = resolved else { break };
                let entry = folder.join(name);
                if followed.contains(&entry) || cancel.load(Ordering::Relaxed) {
                    break;
                }
                let key = (folder.clone(), name.to_string_lossy().to_lowercase());
                if wanted.contains(&key) {
                    owners.entries.entry(key).or_default().push(EraseOwner {
                        id: photo.id,
                        name: name.to_os_string(),
                        through_link: !followed.is_empty(),
                    });
                }
                // Resolve each link's parent before interpreting its target, including relative targets.
                let Ok(to) = std::fs::read_link(&entry) else { break };
                followed.insert(entry);
                at = folder.join(to);
            }
        }
        owners
    }
}

/// The 4 names a sidecar of `original` is looked for under: that of its stem and that of its whole
/// name, each as `.xmp` and `.XMP`.
fn sidecar_names(original: &str) -> Vec<PathBuf> {
    let mut names = Vec::with_capacity(4);
    for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
        let lower = sidecar_path(original, naming);
        let upper = lower.with_extension("XMP");
        names.push(lower);
        names.push(upper);
    }
    names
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
    beside: &'a Kept,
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
        for sidecar in found {
            if self.taken.contains(&sidecar) {
                continue;
            }
            if g.erased || !self.is_free(g, &sidecar) {
                self.leave_behind(sidecar);
                continue;
            }
            match Trashed::take(&sidecar, self.bin) {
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
    fn is_free(&mut self, g: &Gone, sidecar: &Path) -> bool {
        let Some(of) = sidecar.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { return false };
        if self.beside.holds(&g.key, &of) {
            return false;
        }
        let Some(entries) = self.listing(&g.folder) else { return false };
        !entries.owners.contains(&of)
    }
}

/// File operations awaiting [`TrashWork::finish`] in the original library.
pub struct TrashWork {
    removed: Vec<PhotoId>,
    /// The path each photo in `removed` had when the work was planned (`None`: no file).
    planned: HashMap<PhotoId, Option<String>>,
    /// A photo that left because its file went with another photo's, and that photo.
    owner: HashMap<PhotoId, PhotoId>,
    /// The files each photo took along (its own first, then its sidecars).
    groups: Vec<(PhotoId, Taken)>,
    /// Photos that leave without a file moved (counted in the answer while they leave).
    missing: HashSet<PhotoId>,
    shared: HashSet<PhotoId>,
    sidecars_left: usize,
    no_trash: Vec<u64>,
    failed: Vec<Value>,
    stopped: usize,
    browsed: usize,
    bin: Arc<dyn Bin>,
    library: Arc<()>,
}

/// The command result and the files that can still be put back after compensation.
#[must_use]
pub struct TrashFinish {
    pub result: Result<Value>,
    pub recovery: TrashRecovery,
}

/// Files with a known Trash location that could not be put back. Keep this
/// handle across retries. It carries the original Bin and uses no undo or redo history.
pub struct TrashRecovery {
    bin: Arc<dyn Bin>,
    library: Arc<()>,
    pending: Vec<(Trashed, Vec<PathBuf>)>,
}

impl TrashRecovery {
    /// Recover files left behind by Undo when its catalog redo is discarded.
    pub(crate) fn from_history(s: &Session, groups: impl IntoIterator<Item = crate::trash::Returned>) -> Self {
        let pending = groups
            .into_iter()
            .flat_map(|g| std::iter::once((g.original, g.aliases)).chain(g.sidecars.into_iter().map(|sidecar| (sidecar, Vec::new()))))
            .filter_map(|(place, aliases)| match place {
                Place::Out(file) if matches!(file.now, Whereabouts::At { .. }) => Some((file, aliases)),
                _ => None,
            })
            .collect();
        Self { bin: Arc::clone(&s.trash), library: Arc::clone(&s.library_identity), pending }
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Retry only outstanding put-backs and report any that still fail. Availability is
    /// refreshed only if `s` is the session for which the files were moved.
    pub fn retry(&mut self, s: &Session) -> Option<String> {
        let pending = std::mem::take(&mut self.pending);
        self.restore(s, pending)
    }

    fn compensate(&mut self, s: &Session, taken: impl IntoIterator<Item = Taken>) -> Option<String> {
        self.restore(
            s,
            taken
                .into_iter()
                .flat_map(|g| std::iter::once((g.original, g.aliases)).chain(g.sidecars.into_iter().map(|sidecar| (sidecar, Vec::new())))),
        )
    }

    /// Undo owns these files after a partial catalog commit. Keep each file's location in
    /// history as the put-backs succeed or fail, so only one path can retry a failed restore.
    fn compensate_for_history(&self, s: &mut Session, mut groups: Vec<Taken>) -> Option<String> {
        let mut undone = Undone::default();
        let mut back = Vec::new();
        for group in &mut groups {
            undone.put_for_history(&mut group.original, self.bin.as_ref(), &group.aliases, &mut back);
            for sidecar in &mut group.sidecars {
                undone.put_for_history(sidecar, self.bin.as_ref(), &[], &mut back);
            }
        }
        s.files_found(&back);
        if !groups.is_empty()
            && let Some(entry) = s.undo.last_mut()
        {
            entry.trash = Some(TrashStep::PutBack(groups));
        }
        undone.note()
    }

    fn restore(&mut self, s: &Session, files: impl IntoIterator<Item = (Trashed, Vec<PathBuf>)>) -> Option<String> {
        let mut undone = Undone::default();
        let mut back = Vec::new();
        for (file, aliases) in files {
            if let Place::Out(file) = undone.put(&file, self.bin.as_ref(), &aliases, &mut back)
                && matches!(file.now, Whereabouts::At { .. })
            {
                self.pending.push((file, aliases));
            }
        }
        if Arc::ptr_eq(&self.library, &s.library_identity) {
            s.files_found(&back);
        }
        undone.note()
    }
}

impl TrashWork {
    /// Take the photos whose files went out of the library as one undo step. Keep the
    /// returned recovery handle if any files still need putting back, even if the result is an error.
    pub fn finish(self, s: &mut Session, c: &str) -> TrashFinish {
        self.finish_with_commit(s, c, Session::commit)
    }

    pub(crate) fn finish_with_commit(self, s: &mut Session, c: &str, commit: impl FnOnce(&mut Session, &str, Op) -> Result<()>) -> TrashFinish {
        let mut recovery = TrashRecovery { bin: Arc::clone(&self.bin), library: Arc::clone(&self.library), pending: Vec::new() };
        let result = self.finish_with_recovery(s, c, &mut recovery, commit);
        TrashFinish { result, recovery }
    }

    fn finish_with_recovery(
        self,
        s: &mut Session,
        c: &str,
        recovery: &mut TrashRecovery,
        commit: impl FnOnce(&mut Session, &str, Op) -> Result<()>,
    ) -> Result<Value> {
        let TrashWork {
            mut removed,
            planned,
            owner,
            groups,
            mut missing,
            mut shared,
            sidecars_left,
            no_trash,
            mut failed,
            stopped,
            browsed,
            library,
            ..
        } = self;
        if !Arc::ptr_eq(&library, &s.library_identity) {
            let why = "the library changed before the Trash operation could finish";
            let note = recovery.compensate(s, groups.into_iter().map(|(_, taken)| taken));
            return Err(bad(c, note.map_or_else(|| why.to_string(), |note| format!("{why}; {note}"))));
        }
        let mut groups: HashMap<PhotoId, Taken> = groups.into_iter().collect();
        // a photo whose file was changed in the library while the files moved (linked to another
        // file, or gone) does not leave: its file is not the one that was moved
        let changed: Vec<PhotoId> = removed
            .iter()
            .copied()
            .filter(|id| s.catalog.photo(*id).is_none_or(|p| p.local) || file_of(s, *id) != planned.get(id).and_then(|p| p.as_deref()))
            .collect();
        // (erased files can't come back: they are counted all the same)
        let mut lost = 0usize;
        let mut first_unresolved = None;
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
                        if let Some(note) = recovery.compensate(s, [taken]) {
                            first_unresolved.get_or_insert(failed.len());
                            why = format!("{why}: {note}");
                        }
                    }
                }
            }
            failed.push(json!({"id": id.0, "path": planned.get(id).cloned().flatten(), "why": why}));
        }
        let taken: Vec<_> = removed.iter().filter_map(|id| groups.remove(id).map(|taken| (*id, taken))).collect();
        let files = || taken.iter().flat_map(|(_, group)| group.files());
        let erased_now = files().filter(|t| t.now == Whereabouts::Erased).count();
        let trashed = files().count() - erased_now;
        let erased = erased_now + lost;
        if removed.is_empty() {
            // Report stops, files awaiting erase consent and completed erases in the result.
            // When only failures remain, report them as an error and keep any pending recovery.
            if failed.is_empty() || !no_trash.is_empty() || lost > 0 {
                return Ok(json!({
                    "removed": 0, "trashed": 0, "erased": lost, "missing": 0, "shared": 0, "sidecarsLeft": sidecars_left,
                    "noTrash": no_trash, "failed": failed, "skipped": browsed, "stopped": stopped,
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
        let whose = if n == 1 { "Photo's".to_string() } else { format!("{n} Photos'") };
        let label = if trashed == 0 && erased_now > 0 { format!("Erase {whose} Files") } else { format!("Move {whose} Files to Trash") };
        // a slider drag open on one of the photos that leave is its own undo step first, as for
        // Delete Permanently: undo then brings the photo back with its edit (a drag on a photo
        // that stays goes on: this runs after the files moved, which may have taken a while)
        let drag_leaves = s.interaction.as_ref().is_some_and(|i| removed.contains(&i.photo));
        let mut partial = false;
        let committed = (if drag_leaves { s.end_interaction() } else { Ok(()) }).and_then(|()| {
            let op = s.catalog.delete_photos_permanently_ops(&removed);
            let result = commit(s, &label, op);
            partial = matches!(&result, Err(EngineError::Catalog(CatalogError::PartlyApplied { .. })));
            result
        });
        if let Err(e) = committed {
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
            let pending_recovery = recovery.compensate(s, for_recovery.into_iter().map(|(_, group)| group));
            if partial {
                crate::cmd::library::select_after_deletion(s, &before);
            }
            let notes = [first_unresolved.and_then(|i| failed[i]["why"].as_str()).map(str::to_string), pending_history, pending_recovery];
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
            "pendingRestores": recovery.pending(),
        }))
    }
}
