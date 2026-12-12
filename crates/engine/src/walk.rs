//! Bounded folder walks (issue #374): every recursive listing of the disk — import, Local's
//! Include Subfolders, Find Missing Photos, preset and LUT folders, MCP — goes through
//! [`files_in`], which stops at a depth and a number of directory entries instead of walking a
//! whole drive, follows a symbolic link or junction to a folder at most once (no loops), and
//! decides what is a folder from the directory listing itself (no extra open per entry, which
//! is what makes a large walk slow on Windows).
//!
//! It never chooses where to walk: callers pass a folder the user named. Nothing in the app walks
//! at startup or on the UI thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// How far a walk may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Folder levels below the starting folder that are listed (its own entries are level 1).
    pub max_depth: usize,
    /// Directory entries looked at in all (files and folders, hidden ones included).
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_depth: MAX_DEPTH, max_entries: MAX_ENTRIES }
    }
}

/// Folder levels a walk descends at most; photo trees are a handful of levels deep.
pub const MAX_DEPTH: usize = 32;
/// Directory entries a walk looks at at most: far more than any photo folder holds, far fewer
/// than a whole system drive.
pub const MAX_ENTRIES: usize = 1_000_000;

/// What a walk found.
#[derive(Debug, Default, PartialEq)]
pub struct Walked {
    /// The files `keep` accepted, in path order, folder by folder (depth first).
    pub files: Vec<PathBuf>,
    /// The walk stopped at a [`Limits`] bound: there may be more files.
    pub truncated: bool,
    /// Directory entries looked at.
    pub entries: usize,
    /// Folders whose contents couldn't be listed (permissions, a folder that vanished or went
    /// offline): the walk skipped them and carried on. Only a refused listing counts, not an
    /// entry inside a listed folder that couldn't be examined.
    pub unreadable: usize,
    /// Files the walk reached that `keep` refused. Hidden entries and the skipped folder are left
    /// out silently and not counted.
    pub skipped: usize,
}

/// Whether the entry has a dot-prefixed name or a Windows or macOS hidden attribute.
pub fn is_hidden_entry(entry: &std::fs::DirEntry) -> bool {
    hidden_with_metadata(&entry.path(), || entry.metadata())
}

/// Whether the path has a dot-prefixed name or a Windows or macOS hidden attribute.
pub fn is_hidden_path(path: &Path) -> bool {
    hidden_with_metadata(path, || std::fs::symlink_metadata(path))
}

fn hidden_with_metadata(path: &Path, metadata: impl FnOnce() -> std::io::Result<std::fs::Metadata>) -> bool {
    if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        metadata().is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::darwin::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x0000_8000;
        metadata().is_ok_and(|m| m.st_flags() & UF_HIDDEN != 0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = metadata;
        false
    }
}

/// What a folder's listing says an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file and its size when already available during enumeration.
    File(Option<u64>),
    Folder,
    /// A link, or an entry whose kind the listing did not say.
    Other,
}

/// What [`files_in_noting`] hands over for each folder it lists: the folder, the name and kind
/// of every entry in it (hidden ones too), and whether that is all of them (not when the walk
/// stopped inside the folder, or an entry could not be read), and the folder's modification time when the walk read
/// it and it was old enough to show a later change ([`files_in_noting_timed`]; else `None`). It answers whether to go
/// on: `false` ends the walk there (a scan cancelled; [`Walked::truncated`] is left alone: who stopped it knows).
pub type NoteFolder<'a> = &'a mut dyn FnMut(&Path, Vec<(std::ffi::OsString, EntryKind)>, bool, Option<std::time::SystemTime>) -> bool;

/// How old a folder's modification time must be, when the folder is read, for a change after the
/// listing to show in it. File systems keep folder times in whole seconds (HFS+, ext3) or two
/// (FAT, and SMB1's DOS times): a file added in the same tick as the listing would leave the
/// time as it was. Two seconds is the coarsest of them (git's "racily clean" rule, for the same reason).
const TIME_GRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// `dir`'s modification time, when it is old enough ([`TIME_GRAIN`]) that a change after now
/// would move it: read before the folder is listed, so nothing added during the listing hides.
fn settled_time(dir: &Path) -> Option<std::time::SystemTime> {
    let modified = std::fs::metadata(dir).and_then(|m| m.modified()).ok()?;
    let now = std::time::SystemTime::now();
    modified.checked_add(TIME_GRAIN).filter(|t| *t <= now).map(|_| modified)
}

/// The files below folder `root` that `keep` accepts. Hidden entries (names starting with `.`)
/// are left out, the walk stays out of what [`keeps_out`] says of the folder `library` (the open
/// library's: its data folders, and the library reached under another name), and stops at
/// `limits` (see [`Walked::truncated`]). Unreadable folders are skipped and counted
/// ([`Walked::unreadable`]), as are the files `keep` refuses ([`Walked::skipped`]).
pub fn files_in(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool) -> Walked {
    walk(root, library, limits, keep, |_| true, None)
}

/// A library folder as a walk compares folders with it: as named and as resolved on disk.
pub(crate) struct LibraryFolder<'a> {
    named: &'a Path,
    /// `named` as an absolute path with `.` and `..` taken out ([`spelled`]), compared with a
    /// folder's own spelling when `named` is not a prefix of the folder as given.
    spelled: PathBuf,
    resolved: Option<PathBuf>,
    data: Vec<PathBuf>,
}

/// `path` as an absolute path. A path with `.` or `..` in it has them taken out as the disk resolves
/// them ([`crate::import::browse_path`]); any other path is made absolute without reading the disk.
/// `path` itself when that fails.
fn spelled(path: &Path) -> PathBuf {
    use std::path::Component;
    let dots = path.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir));
    let out = if dots { crate::import::browse_path(path) } else { std::path::absolute(path) };
    out.unwrap_or_else(|_| path.to_path_buf())
}

/// Returns whether `a` and `b` have equal or case-equivalent names in the same canonical parent folder
/// and identify the same entry without following its link target ([`same_entry`]).
fn same_link(a: &Path, b: &Path) -> bool {
    let (Some(x), Some(y)) = (a.file_name(), b.file_name()) else { return false };
    let folder = |p: &Path| p.parent().and_then(|p| std::fs::canonicalize(p).ok());
    let Some(holder) = folder(a) else { return false };
    if folder(b).as_ref() != Some(&holder) {
        return false;
    }
    // Windows folds case with its own table, so there the entry identity alone decides.
    #[cfg(not(windows))]
    if x != y && !x.to_str().zip(y.to_str()).is_some_and(|(x, y)| x.to_lowercase() == y.to_lowercase()) {
        return false;
    }
    #[cfg(windows)]
    let _ = (x, y);
    same_entry(a, b)
}

/// Returns whether `a` and `b` identify the same entry without following the final symbolic link or reparse point.
/// Unix compares device and inode; Windows compares volume serial number and nonzero file index while both
/// entries are open. Unavailable identities and unsupported platforms return false.
fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(x), Ok(y)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) else { return false };
        x.dev() == y.dev() && x.ino() == y.ino()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use winapi_util::file::information;

        let mut options = std::fs::OpenOptions::new();
        // FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS opens links and directories themselves.
        options.access_mode(0).custom_flags(0x0020_0000 | 0x0200_0000);
        let (Ok(ha), Ok(hb)) = (options.open(a), options.open(b)) else { return false };
        let (Ok(x), Ok(y)) = (information(&ha), information(&hb)) else { return false };
        x.file_index() != 0 && y.file_index() != 0 && (x.volume_serial_number(), x.file_index()) == (y.volume_serial_number(), y.file_index())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        false
    }
}

impl<'a> LibraryFolder<'a> {
    pub(crate) fn new(named: &'a Path) -> Self {
        let data = crate::library::DATA_FOLDERS.iter().filter_map(|d| std::fs::canonicalize(named.join(d)).ok()).collect();
        LibraryFolder { named, spelled: spelled(named), resolved: std::fs::canonicalize(named).ok(), data }
    }

    pub(crate) fn keeps_file_out(&self, file: &Path) -> bool {
        std::fs::canonicalize(file).is_ok_and(|f| self.in_data(&f))
    }

    fn in_data(&self, resolved: &Path) -> bool {
        self.data.iter().any(|d| resolved.starts_with(d))
    }

    /// Whether a walk stays out of `folder` ([`keeps_out`]).
    fn keeps_out(&self, folder: &Path) -> bool {
        let data = |rest: &Path| rest.components().next().is_some_and(|c| crate::library::DATA_FOLDERS.iter().any(|d| c.as_os_str() == *d));
        // the folder under the library's name as given (with any `.` and `..` after the name taken
        // out as the disk resolves them), else in the same absolute spelling (a relative library and an absolute
        // folder, or a library named through `..`). A folder with `..` takes that spelling only
        // when its `..`s lead the same way by name and with the links before them resolved
        // ([`crate::import::browse_path`]); otherwise it is compared where it resolves, below.
        let has_parent = |p: &Path| p.components().any(|c| c == std::path::Component::ParentDir);
        let direct = folder.strip_prefix(self.named).ok().and_then(|rest| {
            if !has_parent(rest) {
                return Some(rest.to_path_buf());
            }
            let normalized = crate::import::browse_path(folder).ok()?;
            normalized.strip_prefix(&self.spelled).ok().or_else(|| normalized.strip_prefix(self.resolved.as_deref()?).ok()).map(Path::to_path_buf)
        });
        let by_name = direct.or_else(|| {
            let spelling = if has_parent(folder) {
                let by_name = crate::import::browse_spelling(folder).ok()?;
                by_name.strip_prefix(&self.spelled).ok()?;
                (crate::import::browse_path(folder).ok()? == by_name).then_some(by_name)?
            } else {
                std::path::absolute(folder).ok()?
            };
            spelling.strip_prefix(&self.spelled).ok().map(Path::to_path_buf)
        });
        // one of the library's data folders (or a folder in one), named as the library is
        if by_name.as_deref().is_some_and(data) {
            return true;
        }
        let Ok(resolved) = std::fs::canonicalize(folder) else { return false };
        if self.in_data(&resolved) {
            return true;
        }
        let Some(lib) = &self.resolved else { return false };
        let Ok(rest) = resolved.strip_prefix(lib) else { return false };
        // a folder named under the library through a link (or a Windows junction) that leads back
        // into the library: the walk reaches that folder under its own path already (only a folder
        // that resolves somewhere else than its name says is looked at link by link)
        let alias = by_name.as_deref().is_some_and(|n| lib.join(n) != resolved)
            && by_name.as_deref().is_some_and(|n| {
                let mut at = self.named.to_path_buf();
                n.components().any(|c| {
                    at.push(c);
                    std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink())
                })
            });
        // a folder in the library named in another spelling that no link is part of (another letter
        // case on a volume that ignores case) is compared where it resolves, like a folder named as
        // the library is. A link that the library's own name also goes through (in any letter case) is
        // not counted, unless a `..` in the folder's name is resolved through it.
        let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
        let linked = || {
            let Ok(f) = std::path::absolute(folder) else { return false };
            if has_parent(folder) {
                return f.ancestors().any(is_link);
            }
            let mut components = f.components();
            let mut a = PathBuf::new();
            let mut b = PathBuf::new();
            let shared = self.spelled.components().all(|c| {
                let Some(other) = components.next() else { return false };
                a.push(other);
                b.push(c);
                a == b || same_link(&a, &b)
            });
            let extra = if shared { f.components().count() - self.spelled.components().count() } else { f.components().count() };
            f.ancestors().take(extra).any(is_link)
        };
        data(rest) || (by_name.is_none() && linked()) || alias
    }
}

/// Whether a walk given the open library's folder `library` stays out of `folder`: one of the
/// library's own [`crate::library::DATA_FOLDERS`] (its thumbnails, the photos copied into it…),
/// however it is reached, or the library reached under another name than `library` (a link to it
/// or to a folder above it). The library's folder itself and the folders people keep their photos
/// in there (a library made in a folder of photos) are walked like any other folder.
/// Links to photo folders inside the library are excluded; their real folders are walked.
pub fn keeps_out(folder: &Path, library: &Path) -> bool {
    LibraryFolder::new(library).keeps_out(folder)
}

/// [`files_in`], entering a folder below `root` only when `enter` accepts it: a folder it turns
/// down is neither listed nor counted against `limits` (e.g. a NAS's `@eaDir` thumbnail folders,
/// which can hold more entries than the photos beside them). `enter` is asked from the threads
/// that read folders ahead as well, so it is a pure, quick function of the path (`Fn`, `Sync`; no I/O).
pub fn files_in_entering(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    keep: impl FnMut(&Path) -> bool,
    enter: impl Fn(&Path) -> bool + Sync,
) -> Walked {
    walk(root, library, limits, keep, enter, None)
}

/// [`files_in`], handing the listing of every folder it reads to `note`: who walks a folder to
/// find its files has, with that, the answer to "is this name there" for everything in it, and
/// need not ask the disk again (a round trip for each name on a network share).
pub fn files_in_noting(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool, note: NoteFolder) -> Walked {
    walk(root, library, limits, keep, |_| true, Some((note, false)))
}

/// [`files_in_noting`], also reading each folder's modification time (before it is listed; a round
/// trip on a network share) and handing it over when it is old enough to show a later change.
pub fn files_in_noting_timed(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool, note: NoteFolder) -> Walked {
    walk(root, library, limits, keep, |_| true, Some((note, true)))
}

/// Folder listings read at the same time. A folder on a network share costs a round trip, so
/// many folders listed one after another cost a chain of them; the listing is latency, not work,
/// and a few threads waiting at once cut it by about that many.
const WORKERS: usize = 8;
/// Listed entries held ahead of the walk: the readers pause when this many wait to be used.
const READ_AHEAD: usize = 200_000;

/// An entry as the folder's listing gave it, with what the walk would otherwise ask the disk for
/// one entry at a time (the kind, where a link leads).
struct Entry {
    name: std::ffi::OsString,
    path: PathBuf,
    hidden: bool,
    /// `None`: not asked for (a hidden entry nobody wants listed) or could not be read.
    file_type: Option<std::fs::FileType>,
    /// The entry's size, when the hidden-attribute check read its metadata ([`EntryKind::File`]).
    size: Option<u64>,
    link: Link,
}

/// Where a link leads.
enum Link {
    /// Not a link.
    No,
    /// A link to something that is not a folder.
    File,
    /// A link to this (canonical) folder.
    Folder(PathBuf),
    /// A link to a folder whose canonical path could not be had.
    Unresolved,
}

/// One folder as read from the disk.
struct Listing {
    /// The folder is the one to skip (or inside it).
    skipped: bool,
    /// Its entries in listing order (`Err`: one that could not be read); `None` if the folder
    /// could not be opened.
    entries: Option<Vec<Result<Entry, ()>>>,
    /// How many of `entries` could be read (are not `Err`).
    oks: usize,
    /// The folder holds more entries than were read: reading stopped at the cap.
    cut: bool,
    /// The folder's modification time, read before it was listed ([`settled_time`]), when asked for.
    modified: Option<std::time::SystemTime>,
}

impl Listing {
    fn none(skipped: bool) -> Self {
        Listing { skipped, entries: None, oks: 0, cut: false, modified: None }
    }

    /// Folders (or links, which may lead to one) in it.
    fn folders(&self) -> usize {
        let entries = self.entries.as_deref().unwrap_or_default();
        entries.iter().flatten().filter(|e| !e.hidden && e.file_type.is_some_and(|t| t.is_dir() || t.is_symlink())).count()
    }

    fn held(&self) -> usize {
        self.entries.as_ref().map_or(0, Vec::len)
    }
}

/// The folders a walk stays out of: what [`keeps_out`] says of the open library's folder.
#[derive(Clone, Copy)]
struct Skip<'a> {
    library: Option<&'a LibraryFolder<'a>>,
}

impl Skip<'_> {
    fn skips(&self, path: &Path) -> bool {
        self.library.is_some_and(|l| l.keeps_out(path))
    }
}

/// Reads folder `path`: everything the walk needs from the disk for it, in the order the
/// listing gives, but no more than `cap` entries (a folder with more is `cut`: nothing past the
/// cap is asked of the disk). `want_all`: hidden entries' kinds too (the listing is handed on);
/// `timed`: the folder's [`settled_time`] too, read before the listing.
/// Reading stops where `stop` is set, and the listing is `cut` there: a reader the walk no longer needs does not
/// finish a folder of 200,000 entries first (on a network share each costs a round trip). The walk's own calls pass
/// [`NEVER_STOP`].
fn load(path: &Path, skip: Skip, want_all: bool, timed: bool, cap: usize, stop: &AtomicBool) -> Listing {
    if skip.skips(path) {
        return Listing::none(true);
    }
    let modified = if timed { settled_time(path) } else { None };
    let Ok(rd) = std::fs::read_dir(path) else { return Listing::none(false) };
    let mut entries = Vec::new();
    let mut oks = 0usize;
    let mut cut = false;
    for e in rd {
        let Ok(e) = e else {
            entries.push(Err(()));
            continue;
        };
        if oks >= cap || stop.load(Ordering::Relaxed) {
            cut = true;
            break;
        }
        oks = oks.saturating_add(1);
        let path = e.path();
        let mut size = None;
        let hidden = hidden_with_metadata(&path, || {
            let metadata = e.metadata()?;
            size = Some(metadata.len());
            Ok(metadata)
        });
        let file_type = if hidden && !want_all { None } else { e.file_type().ok() };
        let link = match file_type {
            Some(t) if t.is_symlink() && !hidden => match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => std::fs::canonicalize(&path).map_or(Link::Unresolved, Link::Folder),
                _ => Link::File,
            },
            _ => Link::No,
        };
        entries.push(Ok(Entry { name: e.file_name(), path, hidden, file_type, size, link }));
    }
    Listing { skipped: false, entries: Some(entries), oks, cut, modified }
}

/// A `stop` that is never set, for the reads the walk makes itself.
static NEVER_STOP: AtomicBool = AtomicBool::new(false);

enum Slot {
    Queued,
    Running,
    Done(Listing),
}

#[derive(Default)]
struct Pool {
    /// Folders for the readers to read, with their depth: the folders in listings, in the order
    /// the listings came back (the walk may take any of them first).
    queue: VecDeque<(PathBuf, usize)>,
    slots: HashMap<PathBuf, Slot>,
    /// Entries in finished listings the walk has not used yet.
    buffered: usize,
    /// What reading has cost in all, by anyone: the entries read, and at least one for each folder
    /// (an empty folder still costs a listing).
    read_entries: usize,
    stop: bool,
    /// Folders the readers (not the walk itself) have listed: opened, not the skipped one, whether
    /// or not the walk went on to use the listing.
    read_by_workers: usize,
    /// Readers of [`files_in_parallel`] still running.
    live: usize,
    /// Folders whose listing has just been handed over, in the order they finished, for
    /// [`files_in_parallel`] (only filled when [`ReadCfg::completion`] is set).
    finished: VecDeque<(PathBuf, usize)>,
}

struct Shared {
    pool: Mutex<Pool>,
    changed: Condvar,
    /// [`Pool::stop`] where a reader can look without the lock: set by [`Shared::halt`].
    stopped: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Pool> {
        self.pool.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the folders in `listing` (a folder at `depth`) for the readers, in path order, unless
    /// `enter` turns them down (it runs under the pool's lock: no I/O in it). Only
    /// plain folders: a link to a folder is entered, if at all, by the walk itself, in the order it
    /// goes through them (which of several links to one folder wins depends on that order).
    fn enqueue(&self, pool: &mut Pool, listing: &Listing, depth: usize, max_depth: usize, enter: &(dyn Fn(&Path) -> bool + Sync)) {
        let below = depth.saturating_add(1);
        if pool.stop || below >= max_depth {
            return; // (the walk does not list those, it only reports it stopped)
        }
        let Some(entries) = listing.entries.as_ref() else { return };
        let mut dirs: Vec<PathBuf> = entries
            .iter()
            .flatten()
            .filter(|e| !e.hidden && matches!(e.link, Link::No) && e.file_type.is_some_and(|t| t.is_dir()) && enter(&e.path))
            .map(|e| e.path.clone())
            .collect();
        dirs.sort();
        for d in dirs {
            if pool.slots.insert(d.clone(), Slot::Queued).is_none() {
                pool.queue.push_back((d, below));
            }
        }
        self.changed.notify_all();
    }

    /// The walk is done or needs no more: nothing more is read ahead.
    fn halt(&self) {
        // (set first, outside the lock: a reader in the middle of a folder sees it without taking the lock)
        self.stopped.store(true, Ordering::Relaxed);
        let mut pool = self.lock();
        pool.stop = true;
        pool.queue.clear();
        self.changed.notify_all();
    }
}

/// Held by the walk for as long as readers may run: when it ends, however it ends (a panic in
/// `keep` or `note` too), the readers are told to stop, so the scope can end and the panic reach
/// the caller.
struct Halt<'a>(&'a Shared);

impl Drop for Halt<'_> {
    fn drop(&mut self) {
        self.0.halt();
    }
}

/// Counts a reader of [`files_in_parallel`] as alive until it ends, however it ends.
struct Live<'a>(&'a Shared);

impl Drop for Live<'_> {
    fn drop(&mut self) {
        let mut pool = self.0.lock();
        pool.live = pool.live.saturating_sub(1);
        self.0.changed.notify_all();
    }
}

/// Held while a reader lists a folder: if the reader dies before handing the listing over, the
/// ordered walk is told, and lists the folder itself instead of waiting for ever; with `requeue`
/// (the folder's depth; [`files_in_parallel`]) the folder goes back in the queue for whoever is next.
struct Reading<'a> {
    shared: &'a Shared,
    path: PathBuf,
    requeue: Option<usize>,
    handed_over: bool,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if !self.handed_over {
            let mut pool = self.shared.lock();
            match self.requeue {
                Some(depth) => {
                    pool.slots.insert(self.path.clone(), Slot::Queued);
                    pool.queue.push_back((self.path.clone(), depth));
                }
                None => {
                    pool.slots.remove(&self.path);
                }
            }
            self.shared.changed.notify_all();
        }
    }
}

/// What the readers need to know about the walk.
#[derive(Clone, Copy)]
struct ReadCfg<'a> {
    skip: Skip<'a>,
    /// Whether to enter a folder below the root ([`files_in_entering`]); asked by the readers (to
    /// queue it) and by the walk (to go on to it), so it must give the same answer each time.
    enter: &'a (dyn Fn(&Path) -> bool + Sync),
    want_all: bool,
    /// Read each folder's [`settled_time`] before listing it ([`files_in_noting_timed`]).
    timed: bool,
    /// Note each listing as it finishes ([`Pool::finished`]): the consumer takes them in that order.
    completion: bool,
    max_depth: usize,
    max_entries: usize,
}

/// The `enter` of a walk that turns no folder down.
fn all_folders(_: &Path) -> bool {
    true
}

/// A reader: takes the next queued folder, lists it, queues the folders in it.
fn read_ahead(shared: &Shared, cfg: ReadCfg) {
    let _live = cfg.completion.then(|| Live(shared));
    // (no more than the walk could use of one folder, and nothing once as much has been read as
    // the walk may count: what is left it lists itself, or stops at)
    let cap = cfg.max_entries.min(READ_AHEAD);
    loop {
        let (path, depth) = {
            let mut pool = shared.lock();
            loop {
                if pool.stop {
                    return;
                }
                let paused = pool.buffered >= READ_AHEAD || pool.read_entries >= cfg.max_entries;
                match if paused { None } else { pool.queue.pop_front() } {
                    // (the walk may have taken it to list itself)
                    Some((path, depth)) if matches!(pool.slots.get(&path), Some(Slot::Queued)) => {
                        pool.slots.insert(path.clone(), Slot::Running);
                        break (path, depth);
                    }
                    Some(_) => {}
                    None => pool = shared.changed.wait(pool).unwrap_or_else(PoisonError::into_inner),
                }
            }
        };
        let mut reading = Reading { shared, path, requeue: cfg.completion.then_some(depth), handed_over: false };
        let listing = load(&reading.path, cfg.skip, cfg.want_all, cfg.timed, cap, &shared.stopped);
        let mut pool = shared.lock();
        pool.read_entries = pool.read_entries.saturating_add(listing.oks.max(1));
        if !listing.cut {
            // (a cut one is not worth the walk's folders: it stops in it, or lists it again)
            shared.enqueue(&mut pool, &listing, depth, cfg.max_depth, cfg.enter);
        }
        pool.buffered = pool.buffered.saturating_add(listing.held());
        if listing.entries.is_some() && !listing.skipped {
            pool.read_by_workers = pool.read_by_workers.saturating_add(1);
        }
        pool.slots.insert(reading.path.clone(), Slot::Done(listing));
        if cfg.completion {
            pool.finished.push_back((reading.path.clone(), depth));
        }
        reading.handed_over = true;
        shared.changed.notify_all();
    }
}

fn walk(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    keep: impl FnMut(&Path) -> bool,
    enter: impl Fn(&Path) -> bool + Sync,
    note: Option<(NoteFolder, bool)>,
) -> Walked {
    walk_with(root, library, limits, keep, enter, note, WORKERS).0
}

/// Whether the walk goes on to an entry that is a folder, a link or a file: `Some(true)` a folder
/// to list, `Some(false)` a file, `None` an entry to leave out (a folder `enter` turns down, a link
/// to one already entered or that could not be followed).
fn enters_as_folder(
    path: &Path,
    ft: std::fs::FileType,
    link: Link,
    linked: &mut HashSet<PathBuf>,
    enter: &(dyn Fn(&Path) -> bool + Sync),
) -> Option<bool> {
    if ft.is_symlink() {
        // a link (or a Windows junction): a folder is entered once, a file is a file
        match link {
            Link::Folder(c) => {
                // (asked before the folder is marked as entered, so a folder turned down
                // here can still be entered through another link to it)
                (enter(path) && linked.insert(c)).then_some(true)
            }
            Link::Unresolved => None,
            Link::File | Link::No => Some(false),
        }
    } else if ft.is_dir() {
        // (the readers did not queue a folder `enter` turns down)
        enter(path).then_some(true)
    } else {
        Some(false)
    }
}

/// How long [`files_in_parallel`] waits for a listing before it looks at `cancel` again.
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// What the readers made of `path`, once they have: waits while one is still listing it. `None`
/// when they did not get to it (a queued folder they now pass by, or one they never had).
fn take_read(shared: &Shared, path: &Path) -> Option<Listing> {
    let mut pool = shared.lock();
    loop {
        match pool.slots.get(path) {
            Some(Slot::Running) => pool = shared.changed.wait(pool).unwrap_or_else(PoisonError::into_inner),
            Some(Slot::Done(_)) => {
                if let Some(Slot::Done(l)) = pool.slots.remove(path) {
                    pool.buffered = pool.buffered.saturating_sub(l.held());
                    shared.changed.notify_all();
                    return Some(l);
                }
            }
            Some(Slot::Queued) => {
                pool.slots.remove(path); // the readers pass it by
                return None;
            }
            None => return None,
        }
    }
}

/// [`files_in_parallel`]'s next listing: the next one to come back; or, when no reader can take
/// the next folder (none started, or they stop reading at the entry limit), the next folder to
/// list on the calling thread (no listing). `None` when `cancel` is set or nothing is left.
fn next_listing(shared: &Shared, cancel: &std::sync::atomic::AtomicBool, max_entries: usize) -> Option<(PathBuf, usize, Option<Listing>)> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut pool = shared.lock();
    loop {
        if cancel.load(Relaxed) {
            return None;
        }
        if let Some((p, d)) = pool.finished.pop_front() {
            if let Some(Slot::Done(l)) = pool.slots.remove(&p) {
                pool.buffered = pool.buffered.saturating_sub(l.held());
                shared.changed.notify_all();
                return Some((p, d, Some(l)));
            }
            continue;
        }
        if pool.slots.is_empty() {
            return None; // nothing left to read, nothing being read
        }
        if (pool.live == 0 || pool.read_entries >= max_entries)
            && let Some((p, d)) = pool.queue.pop_front()
        {
            if matches!(pool.slots.get(&p), Some(Slot::Queued)) {
                pool.slots.remove(&p);
                return Some((p, d, None));
            }
            continue;
        }
        // (woken when a listing ends; the timeout notices `cancel`)
        pool = shared.changed.wait_timeout(pool, CANCEL_POLL).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// [`files_in`] for a folder that may be on a slow (network) share, as browsing it with its
/// subfolders reads it: `threads` readers (the pool's, as the ordered walk's) list folders at the
/// same time, and each folder's files that `keep` accepts are handed to `found` (sorted) as soon
/// as that folder's listing has been read, in the order the listings finish, not path order.
/// `keep` and `found` run on the calling thread. The same limits, hidden entries and links as
/// [`files_in`] (no folder is skipped; which of several links to one folder is entered, and which
/// entries a [`Limits::max_entries`] stop leaves out, follow the completion order). Nothing more
/// is handed over once `cancel` is set, though a listing the calling thread is reading ends first (the readers
/// stop at their next entry). Returns whether the walk stopped at a [`Limits`] bound.
pub fn files_in_parallel(
    root: &Path,
    limits: Limits,
    threads: usize,
    mut keep: impl FnMut(&Path) -> bool,
    cancel: &std::sync::atomic::AtomicBool,
    mut found: impl FnMut(Vec<PathBuf>),
) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if limits.max_depth == 0 {
        return true;
    }
    let skipper = Skip { library: None };
    let cfg = ReadCfg {
        skip: skipper,
        enter: &all_folders,
        want_all: false,
        timed: false,
        completion: true,
        max_depth: limits.max_depth,
        max_entries: limits.max_entries,
    };
    let shared = Shared { pool: Mutex::new(Pool::default()), changed: Condvar::new(), stopped: AtomicBool::new(false) };
    // canonical folders reached through a link, so a link loop is walked at most once
    let mut linked: HashSet<PathBuf> = HashSet::new();
    if let Ok(c) = std::fs::canonicalize(root) {
        linked.insert(c);
    }
    let mut truncated = false;
    let mut counted = 0usize;
    std::thread::scope(|scope| {
        let _halt = Halt(&shared);
        {
            let mut pool = shared.lock();
            pool.slots.insert(root.to_path_buf(), Slot::Queued);
            pool.queue.push_back((root.to_path_buf(), 0));
        }
        let mut readers = Vec::new();
        for _ in 0..threads.max(1) {
            let shared = &shared;
            shared.lock().live += 1;
            match std::thread::Builder::new().name("walk-read".into()).spawn_scoped(scope, move || read_ahead(shared, cfg)) {
                Ok(h) => readers.push(h),
                Err(_) => shared.lock().live -= 1,
            }
        }
        'walk: loop {
            let Some((path, depth, taken)) = next_listing(&shared, cancel, limits.max_entries) else { break 'walk };
            // (as many entries as may still be counted, and one more to know it stops)
            let room = limits.max_entries.saturating_sub(counted);
            let (listing, own) = match taken {
                Some(l) if !l.cut || l.oks >= room => (l, false),
                _ => {
                    let l = load(&path, skipper, false, false, room, &NEVER_STOP);
                    let mut pool = shared.lock();
                    pool.read_entries = pool.read_entries.saturating_add(l.oks.max(1));
                    (l, true)
                }
            };
            // (a blocking read that ended after `cancel` was set: nothing more is queued or handed over)
            if cancel.load(Relaxed) {
                break 'walk;
            }
            if own && !listing.cut {
                // (the readers queue the folders in the listings they read; this one they did not)
                let mut pool = shared.lock();
                shared.enqueue(&mut pool, &listing, depth, limits.max_depth, cfg.enter);
            }
            let cut = listing.cut;
            let Some(entries) = listing.entries else { continue };
            let below = depth.saturating_add(1);
            let mut files: Vec<PathBuf> = Vec::new();
            let mut linked_dirs: Vec<PathBuf> = Vec::new();
            let mut tripped = false;
            for e in entries.into_iter().flatten() {
                // (`keep` may read the file: a cancel stops it within a folder, not after it)
                if cancel.load(Relaxed) {
                    break 'walk;
                }
                if counted >= limits.max_entries {
                    tripped = true;
                    break;
                }
                counted = counted.saturating_add(1);
                if e.hidden {
                    continue;
                }
                let Some(ft) = e.file_type else { continue };
                if ft.is_symlink() {
                    // a link (or a Windows junction): a folder is entered once, a file is a file
                    match e.link {
                        Link::Folder(c) => {
                            if linked.insert(c) {
                                linked_dirs.push(e.path);
                            }
                        }
                        Link::Unresolved => {}
                        Link::File | Link::No => {
                            if keep(&e.path) {
                                files.push(e.path);
                            }
                        }
                    }
                } else if ft.is_dir() {
                    // (a plain folder the readers queued, unless it is below the depth limit)
                    truncated |= below >= limits.max_depth;
                } else if keep(&e.path) {
                    files.push(e.path);
                }
            }
            if below >= limits.max_depth {
                truncated |= !linked_dirs.is_empty();
            } else if !linked_dirs.is_empty() {
                let mut pool = shared.lock();
                for d in linked_dirs {
                    if pool.slots.insert(d.clone(), Slot::Queued).is_none() {
                        pool.queue.push_back((d, below));
                    }
                }
                shared.changed.notify_all();
            }
            // (a listing that ended, or `keep` that ran, while `cancel` was set is not handed over)
            if cancel.load(Relaxed) {
                break 'walk;
            }
            if !files.is_empty() {
                files.sort();
                found(files);
            }
            // (more entries than could be read: the limit is next)
            if tripped || cut {
                truncated = true;
                break 'walk;
            }
        }
        shared.halt();
        for r in readers {
            let _ = r.join(); // (a reader that died has put its folder back, and this thread lists it)
        }
    });
    truncated
}

/// The walk, with up to `workers` threads reading folders ahead of it (none: one folder at a
/// time); the second value is how many folders they read that the walk used.
///
/// The walk itself is one thread going through the folders depth first, in path order, exactly as
/// a single-threaded walk would: it alone counts entries against the limits, enters linked
/// folders, and calls `keep` and `note`. The readers only fetch what it is about to ask the disk
/// for, so the result does not depend on how many there are or how fast each folder comes back. A
/// folder the readers have not got to, it lists itself, as it does every folder reached through a
/// link; and once a limit stops the walk, the readers stop too.
fn walk_with(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    mut keep: impl FnMut(&Path) -> bool,
    enter: impl Fn(&Path) -> bool + Sync,
    mut note: Option<(NoteFolder, bool)>,
    workers: usize,
) -> (Walked, usize) {
    let mut out = Walked::default();
    // canonical folders reached through a link, so a link loop is walked at most once
    let mut linked: HashSet<PathBuf> = HashSet::new();
    if let Ok(c) = std::fs::canonicalize(root) {
        linked.insert(c);
    }
    // (resolved once: every folder of the walk is compared with it, aliases to it included)
    let library = library.map(LibraryFolder::new);
    let skipper = Skip { library: library.as_ref() };
    let want_all = note.is_some();
    let timed = note.as_ref().is_some_and(|n| n.1);
    // (the readers ask it too, so no folder it turns down is read ahead)
    let enter: &(dyn Fn(&Path) -> bool + Sync) = &enter;
    let cfg = ReadCfg { skip: skipper, enter, want_all, timed, completion: false, max_depth: limits.max_depth, max_entries: limits.max_entries };
    let shared = Shared { pool: Mutex::new(Pool::default()), changed: Condvar::new(), stopped: AtomicBool::new(false) };
    let read_by_workers = std::thread::scope(|scope| {
        let _halt = Halt(&shared);
        let mut readers = Vec::new();
        let mut stopped = false;
        // (path, depth of the folder it is in, is a folder); popped in path order
        let mut stack: Vec<(PathBuf, usize, bool)> = vec![(root.to_path_buf(), 0, true)];
        while let Some((path, depth, is_dir)) = stack.pop() {
            if !is_dir {
                if keep(&path) {
                    out.files.push(path);
                } else {
                    out.skipped = out.skipped.saturating_add(1);
                }
                continue;
            }
            if depth >= limits.max_depth {
                if !skipper.skips(&path) {
                    out.truncated = true;
                }
                continue;
            }
            let taken = take_read(&shared, &path);
            // (as many entries as the walk may still count, and one more to know it stops)
            let room = limits.max_entries.saturating_sub(out.entries);
            let (listing, own) = match taken {
                Some(l) if !l.cut || l.oks >= room => (l, false),
                _ => {
                    let l = load(&path, skipper, want_all, timed, room, &NEVER_STOP);
                    let mut pool = shared.lock();
                    pool.read_entries = pool.read_entries.saturating_add(l.oks.max(1));
                    (l, true)
                }
            };
            // a first folder with folders in it is worth readers; one without, or a chain of single
            // folders, is not; nor is one the walk stops in
            if own && !stopped && !listing.cut && (!readers.is_empty() || (workers > 0 && listing.folders() >= 2)) {
                if readers.is_empty() {
                    for _ in 0..workers {
                        let shared = &shared;
                        if let Ok(h) = std::thread::Builder::new().name("walk-read".into()).spawn_scoped(scope, move || read_ahead(shared, cfg)) {
                            readers.push(h);
                        }
                    }
                }
                let mut pool = shared.lock();
                shared.enqueue(&mut pool, &listing, depth, limits.max_depth, enter);
            }
            if listing.skipped {
                continue;
            }
            let cut = listing.cut;
            let modified = listing.modified;
            let Some(entries) = listing.entries else {
                out.unreadable = out.unreadable.saturating_add(1);
                continue;
            };
            let mut children: Vec<(PathBuf, bool)> = Vec::new();
            // (the folder's listing, for who asked for it; all of it unless something below says otherwise)
            let mut listed = note.is_some().then(Vec::new);
            let mut complete = true;
            let mut tripped = false;
            for e in entries {
                let Ok(e) = e else {
                    complete = false;
                    continue;
                };
                if out.entries >= limits.max_entries {
                    tripped = true;
                    break;
                }
                out.entries = out.entries.saturating_add(1);
                // (a hidden entry's kind is only asked for when the listing is wanted)
                if e.hidden && listed.is_none() {
                    continue;
                }
                if let Some(listed) = listed.as_mut() {
                    let kind = match &e.file_type {
                        Some(t) if t.is_symlink() => EntryKind::Other,
                        Some(t) if t.is_dir() => EntryKind::Folder,
                        Some(t) if t.is_file() => EntryKind::File(e.size),
                        _ => EntryKind::Other,
                    };
                    listed.push((e.name, kind));
                }
                if e.hidden {
                    continue;
                }
                let Some(ft) = e.file_type else { continue };
                if ft.is_symlink() && library.as_ref().is_some_and(|l| l.keeps_file_out(&e.path)) {
                    continue;
                }
                let Some(dir) = enters_as_folder(&e.path, ft, e.link, &mut linked, enter) else { continue };
                children.push((e.path, dir));
            }
            // (more entries than could be read: the limit is next)
            tripped |= cut;
            if tripped {
                out.truncated = true;
                complete = false;
                if !stopped {
                    stopped = true;
                    shared.halt();
                }
            }
            // (`note` says whether to go on: `false` ends the walk here, and the readers stop below;
            // `Walked::truncated` is left alone, who stopped the walk knows)
            if let (Some((note, _)), Some(listed)) = (note.as_mut(), listed)
                && !note(&path, listed, complete, modified)
            {
                break;
            }
            children.sort();
            let below = depth.saturating_add(1);
            stack.extend(children.into_iter().rev().map(|(p, d)| (p, below, d)));
        }
        shared.halt();
        for r in readers {
            let _ = r.join(); // (a reader that died has told the walk, which listed its folder itself)
        }
        shared.lock().read_by_workers
    });
    (out, read_by_workers)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parallel walk finds what a walk finds (the same files; the same limit and link rules),
    /// handing over each folder's files once, and stops when cancelled.
    /// (From #2480 by Matt Sivak, adapted to the shared reader pool: `found` runs on the caller.)
    #[test]
    fn a_parallel_walk_finds_what_a_walk_finds() {
        let root = tmp("parallel");
        for d in ["a/b/c", "d", "e/.hidden"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["1.jpg", "a/2.jpg", "a/b/3.jpg", "a/b/c/4.jpg", "d/5.jpg", "e/.hidden/6.jpg", ".7.jpg", "a/8.txt"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a"), root.join("d/link-to-a")).unwrap();
        let keep = |p: &Path| p.extension().is_some_and(|e| e == "jpg");
        let walk_all = |limits: Limits, threads: usize| {
            let mut got = Vec::new();
            let mut calls = 0usize;
            let truncated = files_in_parallel(&root, limits, threads, keep, &std::sync::atomic::AtomicBool::new(false), |files| {
                calls += 1;
                got.extend(files);
            });
            got.sort();
            (got, truncated, calls)
        };
        for threads in [1, 4] {
            let (got, truncated, calls) = walk_all(Limits::default(), threads);
            assert_eq!(got, files_in(&root, None, Limits::default(), keep).files, "{threads} threads");
            assert!(!truncated);
            // once per folder with photos: root, a, a/b, a/b/c, d (and, through the link, a, a/b and a/b/c
            // again, as `files_in` walks them)
            assert_eq!(calls, if cfg!(unix) { 8 } else { 5 });
        }
        let shallow = Limits { max_depth: 2, ..Limits::default() };
        let (got, truncated, _) = walk_all(shallow, 4);
        assert_eq!(got, files_in(&root, None, shallow, keep).files);
        assert!(truncated);
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        assert!(!files_in_parallel(&root, Limits::default(), 4, keep, &cancelled, |_| panic!("nothing is listed once cancelled")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Given a folder of many files, when the walk is cancelled from `keep` on the first file, then
    /// `keep` is asked about no other file of that folder and nothing is handed over.
    #[test]
    fn a_cancel_stops_keep_within_a_folder() {
        let root = tmp("parallel-cancel-in-folder");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..50 {
            std::fs::write(root.join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let keep = |_: &Path| {
            asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            true
        };
        files_in_parallel(&root, Limits::default(), 2, keep, &cancel, |_| panic!("nothing is handed over once cancelled"));
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1, "one file asked about, not the folder's 50");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A walk cancelled while it runs hands over nothing more and returns; one that hits the
    /// entry limit says so, whatever order the folders finish in.
    #[test]
    fn a_parallel_walk_stops_when_cancelled_or_at_the_entry_limit() {
        let root = tmp("parallel-stop");
        for d in 0..6 {
            std::fs::create_dir_all(root.join(format!("d{d}"))).unwrap();
            for f in 0..5 {
                std::fs::write(root.join(format!("d{d}/{f}.jpg")), b"x").unwrap();
            }
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut calls = 0usize;
        files_in_parallel(
            &root,
            Limits::default(),
            4,
            |_| true,
            &cancel,
            |_| {
                calls += 1;
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            },
        );
        assert_eq!(calls, 1);
        let mut got = 0usize;
        let limits = Limits { max_depth: 8, max_entries: 12 };
        let truncated = files_in_parallel(&root, limits, 4, |_| true, &std::sync::atomic::AtomicBool::new(false), |files| got += files.len());
        assert!(truncated);
        assert!(got <= 12, "{got}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-walk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Given a folder holding `Pictures` and `Other`, when two paths are compared, then [`same_entry`] matches another
    /// spelling of the same path and keeps different entries and missing ones apart.
    #[test]
    fn same_entry_matches_one_entry_and_keeps_others_apart() {
        let root = tmp("same-entry");
        std::fs::create_dir_all(root.join("Pictures")).unwrap();
        std::fs::create_dir_all(root.join("Other")).unwrap();
        assert!(same_entry(&root.join("Pictures"), &root.join(".").join("Pictures")));
        assert!(!same_entry(&root.join("Pictures"), &root.join("Other")));
        assert!(!same_entry(&root.join("Pictures"), &root.join("Missing")));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Two links with the same target compare as different entries. One link matches another spelling of its own path.
    #[cfg(unix)]
    #[test]
    fn same_entry_keeps_two_links_with_one_target_apart() {
        let root = tmp("same-entry-links");
        std::fs::create_dir_all(root.join("photos")).unwrap();
        std::os::unix::fs::symlink(root.join("photos"), root.join("Shortcut")).unwrap();
        std::os::unix::fs::symlink(root.join("photos"), root.join("OtherShortcut")).unwrap();
        assert!(!same_entry(&root.join("Shortcut"), &root.join("OtherShortcut")));
        assert!(same_entry(&root.join("Shortcut"), &root.join(".").join("Shortcut")));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Given a folder on Windows holding `Pictures`, when it is named as `pictures`, then [`same_link`] takes the two
    /// names as one entry where the folder ignores case, and as separate names where it does not.
    #[cfg(windows)]
    #[test]
    fn same_link_takes_another_case_of_one_entry_as_the_same_entry() {
        let root = tmp("same-link-case");
        std::fs::create_dir_all(root.join("Pictures")).unwrap();
        let ignores_case = root.join("pictures").exists();
        assert_eq!(same_link(&root.join("Pictures"), &root.join("pictures")), ignores_case);
        assert!(!same_link(&root.join("Pictures"), &root.join("Other")));
        assert!(!same_entry(&root.join("Pictures"), &root.join("Other")));
        assert!(!same_entry(&root.join("Other"), &root.join("Pictures")));
        assert!(!same_link(&root.join("Other"), &root.join("Other")));
        if !ignores_case {
            std::fs::create_dir(root.join("pictures")).unwrap();
            assert!(!same_link(&root.join("Pictures"), &root.join("pictures")));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Given two junctions `Shortcut` and `Other` to one folder on Windows, when they are compared, then [`same_link`]
    /// takes another case of `Shortcut` as `Shortcut` where the folder ignores case, and keeps `Other` apart.
    #[cfg(windows)]
    #[test]
    fn same_link_matches_a_junction_in_another_case_and_keeps_a_second_junction_apart() {
        let root = tmp("same-link-junctions");
        std::fs::create_dir_all(root.join("photos")).unwrap();
        let junction = |name: &str| {
            use std::os::windows::process::CommandExt;
            let quoted = |p: std::path::PathBuf| format!("\"{}\"", p.display());
            std::process::Command::new("cmd")
                .arg("/C")
                .raw_arg(format!("mklink /J {} {}", quoted(root.join(name)), quoted(root.join("photos"))))
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !(junction("Shortcut") && junction("Other")) {
            std::fs::remove_dir_all(root).unwrap();
            lightcraft_testkit::skip!(System, "the temporary folder's volume does not accept junctions");
            return;
        }
        let ignores_case = root.join("shortcut").exists();
        assert_eq!(same_link(&root.join("Shortcut"), &root.join("shortcut")), ignores_case);
        assert!(!same_link(&root.join("Shortcut"), &root.join("Other")));
        assert!(!same_entry(&root.join("Shortcut"), &root.join("Other")));
        std::fs::remove_dir(root.join("Shortcut")).unwrap();
        std::fs::remove_dir(root.join("Other")).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_names_and_platform_attributes_are_excluded_from_walks() {
        let root = tmp("hidden-attributes");
        for folder in [".dot", "Hidden"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("inside.jpg"), b"x").unwrap();
        }
        for file in ["Shown.jpg", ".dot.jpg", "hidden.jpg"] {
            std::fs::write(root.join(file), b"x").unwrap();
        }
        for name in ["Hidden", "hidden.jpg"] {
            #[cfg(windows)]
            assert!(std::process::Command::new("attrib").arg("+h").arg(root.join(name)).status().unwrap().success());
            #[cfg(target_os = "macos")]
            assert!(std::process::Command::new("chflags").arg("hidden").arg(root.join(name)).status().unwrap().success());
            assert_eq!(is_hidden_path(&root.join(name)), cfg!(any(windows, target_os = "macos")));
        }
        let mut found = files_in(&root, None, Limits::default(), |_| true).files;
        found.sort();
        let mut expected = vec![root.join("Shown.jpg")];
        if !cfg!(any(windows, target_os = "macos")) {
            expected.extend([root.join("Hidden/inside.jpg"), root.join("hidden.jpg")]);
        }
        expected.sort();
        assert_eq!(found, expected);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Given a folder with files, a folder inside it, a hidden file and a link, when it is walked
    /// with its listings noted, then the walk finds what it finds without them, and each folder's
    /// listing holds every entry by name with its kind (hidden ones too, a link as neither file nor
    /// folder) and says it is all of them; a walk that stops inside a folder says it is not.
    #[test]
    fn a_walk_notes_each_folders_listing() {
        let root = tmp("noting");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for name in ["a.jpg", ".hidden", "sub/b.jpg"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a.jpg"), root.join("link.jpg")).unwrap();
        let mut noted: Vec<(PathBuf, Vec<(String, EntryKind)>, bool)> = Vec::new();
        let walked = files_in_noting(&root, None, Limits::default(), |_| true, &mut |dir, entries, complete, _| {
            let mut entries: Vec<(String, EntryKind)> = entries
                .into_iter()
                .map(|(n, k)| (n.to_string_lossy().to_string(), if matches!(k, EntryKind::File(_)) { EntryKind::File(None) } else { k }))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            noted.push((dir.to_path_buf(), entries, complete));
            true
        });
        assert_eq!(walked, files_in(&root, None, Limits::default(), |_| true), "the same walk, noted or not");
        let named = |n: &str, k: EntryKind| (n.to_string(), k);
        let mut top = vec![named(".hidden", EntryKind::File(None)), named("a.jpg", EntryKind::File(None)), named("sub", EntryKind::Folder)];
        if cfg!(unix) {
            top.insert(2, named("link.jpg", EntryKind::Other));
        }
        assert_eq!(noted, [(root.clone(), top, true), (root.join("sub"), vec![named("b.jpg", EntryKind::File(None))], true)]);

        // stopped inside the first folder: its listing is not all of it
        let mut cut = Vec::new();
        let walked = files_in_noting(&root, None, Limits { max_depth: 8, max_entries: 2 }, |_| true, &mut |dir, entries, complete, _| {
            cut.push((dir.to_path_buf(), entries.len(), complete));
            true
        });
        assert!(walked.truncated);
        assert_eq!(cut.first().map(|(dir, n, complete)| (dir.clone(), *n, *complete)), Some((root.clone(), 2, false)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_come_in_path_order_without_hidden_ones_or_the_librarys_data() {
        let d = tmp("order");
        for f in ["b/2.jpg", "a/1.jpg", "a/x/0.jpg", "c.jpg", ".hidden/h.jpg", "a/.h.jpg", "lib/thumbs/l.jpg", "a/n.txt"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let lib = d.join("lib");
        let w = files_in(&d, Some(&lib), Limits::default(), |p| p.extension().is_some_and(|e| e == "jpg"));
        let rel: Vec<String> = w.files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(rel, ["a/1.jpg", "a/x/0.jpg", "b/2.jpg", "c.jpg"]);
        assert!(!w.truncated);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue #374: a walk never runs on without end — a tree deeper than the limit, or with more
    /// entries than the limit, stops and says so.
    #[test]
    fn deep_and_wide_trees_stop_at_the_limits() {
        let d = tmp("bounds");
        let mut deep = d.join("deep");
        for i in 0..12 {
            deep = deep.join(format!("l{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("bottom.jpg"), b"x").unwrap();
        let wide = d.join("wide");
        std::fs::create_dir_all(&wide).unwrap();
        for i in 0..50 {
            std::fs::write(wide.join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        let all = |_: &Path| true;
        let w = files_in(&d.join("deep"), None, Limits { max_depth: 5, max_entries: 1000 }, all);
        assert!(w.files.is_empty() && w.truncated, "{w:?}");
        let w = files_in(&d.join("deep"), None, Limits { max_depth: 13, max_entries: 1000 }, all);
        assert_eq!((w.files.len(), w.truncated), (1, false), "{w:?}");
        let w = files_in(&wide, None, Limits { max_depth: 5, max_entries: 20 }, all);
        assert_eq!((w.files.len(), w.entries, w.truncated), (20, 20, true));
        let w = files_in(&wide, None, Limits::default(), all);
        assert_eq!((w.files.len(), w.truncated), (50, false));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Files the caller's `keep` refuses are counted (an import reports most of them as
    /// unsupported), and so are only those: hidden files and the library's data folders are left out without a count,
    /// and the files returned are the same ones in the same order.
    #[test]
    fn unkept_files_are_counted_as_skipped() {
        let d = tmp("skipped");
        for f in ["a.jpg", "b.txt", "c.png", "sub/d.jpg", "sub/e.md", ".hidden.txt", "lib/thumbs/l.txt"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let lib = d.join("lib");
        let w = files_in(&d, Some(&lib), Limits::default(), |p| p.extension().is_some_and(|e| e == "jpg"));
        let rel: Vec<String> = w.files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(rel, ["a.jpg", "sub/d.jpg"]);
        assert_eq!((w.skipped, w.unreadable, w.truncated), (3, 0, false), "{w:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder that is gone by the time the walk reaches it (here removed while an earlier file is
    /// looked at, as an unplugged disk or a deleted folder would be) is counted as unreadable;
    /// the walk carries on and still returns the other files.
    #[test]
    fn a_folder_that_vanishes_is_counted_as_unreadable() {
        let d = tmp("vanished");
        for f in ["a.jpg", "b/b.jpg", "c.jpg"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let gone = d.join("b");
        // `a.jpg` is looked at before the folder `b` is entered
        let w = files_in(&d, None, Limits::default(), |p| {
            if p.ends_with("a.jpg") {
                let _ = std::fs::remove_dir_all(&gone);
            }
            true
        });
        let rel: Vec<String> = w.files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(rel, ["a.jpg", "c.jpg"]);
        assert_eq!((w.unreadable, w.skipped, w.truncated), (1, 0, false), "{w:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Folder imports must not revisit the user's own library through symlinks
    /// or through an alias to the library's parent.
    #[cfg(unix)]
    #[test]
    fn skipped_library_stays_skipped_through_symlinks_and_ancestors() {
        let d = tmp("skip-alias");
        let root = d.join("incoming");
        let library = d.join("library");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(library.join("Originals")).unwrap();
        std::fs::write(root.join("ordinary.jpg"), b"photo").unwrap();
        std::fs::write(library.join("Originals").join("library-only.jpg"), b"original").unwrap();
        std::os::unix::fs::symlink(&library, root.join("library-link")).unwrap();
        std::os::unix::fs::symlink(&d, root.join("parent-link")).unwrap();

        let photos = files_in(&root, Some(&library), Limits::default(), |p| p.extension().is_some_and(|e| e == "jpg"));
        assert!(photos.files.contains(&root.join("ordinary.jpg")));
        assert!(!photos.files.iter().any(|p| p.ends_with("library-only.jpg")), "{photos:?}");

        // Scanning a subfolder already inside the excluded library is also forbidden.
        let inside = files_in(&library.join("Originals"), Some(&library), Limits::default(), |_| true);
        assert!(inside.files.is_empty(), "{inside:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A library named through `..`: a folder of photos inside it, walked by its absolute path (as
    /// Synchronize Folder and folder imports do), lists its photos, and the data folders stay out.
    #[test]
    fn a_library_named_through_dots_keeps_its_photo_folders_walkable() {
        let d = tmp("lib-dots");
        let library = d.join("lib");
        std::fs::create_dir_all(library.join("photos")).unwrap();
        std::fs::create_dir_all(library.join("thumbs")).unwrap();
        std::fs::create_dir_all(d.join("other")).unwrap();
        std::fs::write(library.join("photos").join("a.jpg"), b"photo").unwrap();
        std::fs::write(library.join("thumbs").join("t.jpg"), b"cache").unwrap();
        let dotted = d.join("other").join("..").join("lib");
        let w = files_in(&library, Some(&dotted), Limits::default(), |_| true);
        assert_eq!(w.files, vec![library.join("photos").join("a.jpg")], "{w:?}");
        assert!(keeps_out(&library.join("thumbs"), &dotted));
        // and the other way round: the library by its plain name, the folder through `..`
        let photos = dotted.join("photos");
        assert_eq!(files_in(&photos, Some(&library), Limits::default(), |_| true).files, [photos.join("a.jpg")]);
        assert!(keeps_out(&dotted.join("thumbs"), &library));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dots_after_a_data_folder_can_reach_photo_folders() {
        let library = tmp("data-dots");
        std::fs::create_dir_all(library.join("thumbs")).unwrap();
        std::fs::create_dir_all(library.join("trip")).unwrap();
        std::fs::write(library.join("trip").join("a.jpg"), b"photo").unwrap();
        let root = library.join("thumbs").join("..").join(".").join("trip");
        let photos = files_in(&root, Some(&library), Limits::default(), |_| true);
        assert_eq!(photos.files, [root.join("a.jpg")], "{photos:?}");
        let _ = std::fs::remove_dir_all(&library);
    }

    /// A link into the library followed by `..` stays an alias of the library and is not walked;
    /// a link inside the library followed by `..` names an ordinary photo folder and is walked.
    #[cfg(unix)]
    #[test]
    fn a_link_and_dots_into_the_library_stay_an_alias() {
        let d = tmp("alias-dots");
        let library = d.join("library");
        std::fs::create_dir_all(library.join("photos")).unwrap();
        std::fs::create_dir_all(library.join("album").join("sub")).unwrap();
        std::fs::create_dir_all(d.join("incoming")).unwrap();
        std::fs::write(library.join("photos").join("a.jpg"), b"photo").unwrap();
        std::fs::write(library.join("album").join("b.jpg"), b"photo").unwrap();
        std::os::unix::fs::symlink(library.join("photos"), d.join("incoming").join("link")).unwrap();
        std::os::unix::fs::symlink(library.join("album").join("sub"), library.join("link")).unwrap();
        assert!(keeps_out(&d.join("incoming").join("link").join(".."), &library));
        assert!(!keeps_out(&library.join("link").join(".."), &library));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link inside the library that leads back to the library's own folder is not walked: the
    /// walk lists each photo once, under its own path.
    #[cfg(unix)]
    #[test]
    fn a_link_back_to_the_library_is_not_walked() {
        let library = tmp("link-back");
        std::fs::create_dir_all(library.join("trip")).unwrap();
        std::fs::create_dir_all(library.join("other")).unwrap();
        std::fs::write(library.join("trip").join("a.jpg"), b"photo").unwrap();
        std::fs::write(library.join("other").join("b.jpg"), b"photo").unwrap();
        std::os::unix::fs::symlink(&library, library.join("trip").join("back")).unwrap();
        assert!(keeps_out(&library.join("trip").join("back"), &library));
        assert!(!keeps_out(&library, &library));
        let root = library.join("trip");
        let photos = files_in(&root, Some(&library), Limits::default(), |_| true);
        assert_eq!(photos.files, [root.join("a.jpg")], "{photos:?}");
        let _ = std::fs::remove_dir_all(&library);
    }

    /// A library opened through a link to the folder above it: a photo folder named through the
    /// same link in another letter case (on a volume that ignores case) is walked.
    #[cfg(unix)]
    #[test]
    fn a_link_shared_with_the_library_does_not_keep_another_case_out() {
        let d = tmp("shared-link");
        let trip = d.join("photos").join("Pictures").join("trip");
        std::fs::create_dir_all(&trip).unwrap();
        std::fs::write(trip.join("a.jpg"), b"photo").unwrap();
        std::os::unix::fs::symlink(d.join("photos"), d.join("shortcut")).unwrap();
        let library = d.join("shortcut").join("Pictures");
        for link in ["shortcut", "SHORTCUT"] {
            let other = d.join(link).join("pictures").join("trip");
            if std::fs::canonicalize(&other).is_ok() {
                assert!(!keeps_out(&other, &library), "{other:?}");
                assert_eq!(files_in(&other, Some(&library), Limits::default(), |_| true).files, [other.join("a.jpg")]);
            }
        }
        std::os::unix::fs::symlink(d.join("photos"), d.join("photos").join("shortcut")).unwrap();
        let library = d.join("photos").join("shortcut").join("Pictures");
        let repeated = d.join("photos").join("shortcut").join("shortcut").join("Pictures");
        assert!(keeps_out(&repeated, &library));
        // a `..` after the shared link is resolved where the link points: the library under another name
        std::fs::create_dir_all(d.join("storage").join("album").join("Pictures")).unwrap();
        std::os::unix::fs::symlink(d.join("storage").join("album"), d.join("up")).unwrap();
        let library = d.join("up").join("Pictures");
        assert!(keeps_out(&d.join("up").join("..").join("album").join("Pictures"), &library));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn managed_folders_follow_the_volumes_case_behavior() {
        let library = tmp("data-case");
        let lower = library.join("originals");
        let managed = library.join("Originals");
        std::fs::create_dir_all(&lower).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(lower.join("lower.jpg"), b"photo").unwrap();
        std::fs::write(managed.join("managed.jpg"), b"copy").unwrap();
        let same = std::fs::canonicalize(&lower).unwrap() == std::fs::canonicalize(&managed).unwrap();
        assert_eq!(keeps_out(&lower, &library), same);
        let photos = files_in(&library, Some(&library), Limits::default(), |_| true);
        let expected = if same { Vec::new() } else { vec![lower.join("lower.jpg")] };
        assert_eq!(photos.files, expected, "{photos:?}");
        let _ = std::fs::remove_dir_all(&library);
    }

    #[cfg(unix)]
    #[test]
    fn managed_folders_are_excluded_by_their_resolved_location() {
        let library = tmp("data-resolved");
        let actual = library.join("copies");
        std::fs::create_dir_all(actual.join("day")).unwrap();
        std::fs::write(actual.join("day").join("a.jpg"), b"copy").unwrap();
        std::os::unix::fs::symlink(&actual, library.join("Originals")).unwrap();
        assert!(keeps_out(&actual, &library));
        assert!(keeps_out(&actual.join("day"), &library));
        let photos = files_in(&library, Some(&library), Limits::default(), |_| true);
        assert!(photos.files.is_empty(), "{photos:?}");
        let _ = std::fs::remove_dir_all(&library);
    }

    #[cfg(unix)]
    #[test]
    fn linked_files_in_managed_folders_are_not_discovered() {
        let library = tmp("linked-managed-file");
        let root = library.join("trip");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(library.join("thumbs")).unwrap();
        std::fs::write(library.join("thumbs").join("x.jpg"), b"cache").unwrap();
        let link = root.join("cover.jpg");
        std::os::unix::fs::symlink(library.join("thumbs").join("x.jpg"), &link).unwrap();
        let photos = files_in(&root, Some(&library), Limits::default(), |_| true);
        assert!(photos.files.is_empty(), "{photos:?}");
        assert_eq!(photos.skipped, 0);
        let paths = vec![link.to_string_lossy().to_string()];
        assert_eq!(crate::import::expand(&paths, Some(&library)), paths);
        std::fs::write(root.join("real.jpg"), b"photo").unwrap();
        let ordinary = root.join("ordinary.jpg");
        std::os::unix::fs::symlink(root.join("real.jpg"), &ordinary).unwrap();
        let photos = files_in(&root, Some(&library), Limits::default(), |_| true);
        assert_eq!(photos.files, [ordinary, root.join("real.jpg")], "{photos:?}");
        let _ = std::fs::remove_dir_all(&library);
    }

    #[cfg(unix)]
    #[test]
    fn local_listings_exclude_linked_files_in_managed_folders() {
        let library = tmp("local-linked-managed-file");
        let mut s = crate::Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        let root = library.join("trip");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(library.join("thumbs")).unwrap();
        std::fs::write(library.join("thumbs").join("x.jpg"), b"cache").unwrap();
        std::os::unix::fs::symlink(library.join("thumbs").join("x.jpg"), root.join("cover.jpg")).unwrap();
        let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
        for subfolders in [false, true] {
            let listed = crate::import::browse_files(&input, &root.to_string_lossy(), subfolders).unwrap();
            assert!(listed.is_empty(), "{listed:?}");
            let report = s.execute("library.browse", &serde_json::json!({"path": root, "subfolders": subfolders})).unwrap();
            assert_eq!(report["new"], 0);
            assert_eq!(report["failed"], 0);
        }
        std::fs::write(root.join("real.jpg"), b"photo").unwrap();
        std::os::unix::fs::symlink(root.join("real.jpg"), root.join("ordinary.jpg")).unwrap();
        let expected = vec![root.join("ordinary.jpg").to_string_lossy().to_string(), root.join("real.jpg").to_string_lossy().to_string()];
        assert_eq!(crate::import::browse_files(&input, &root.to_string_lossy(), false).unwrap(), expected);
        drop(s);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn local_command_skips_managed_folders() {
        let library = tmp("local-managed-folders");
        let mut s = crate::Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        let thumbs = library.join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(thumbs.join("x.jpg"), b"cache").unwrap();
        for root in [&library, &thumbs] {
            for subfolders in [false, true] {
                let report = s.execute("library.browse", &serde_json::json!({"path": root, "subfolders": subfolders})).unwrap();
                assert_eq!(report["new"], 0);
                assert_eq!(report["failed"], 0);
            }
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_photo_folder_inside_the_library_is_not_walked() {
        let library = tmp("link-photo-folder");
        let trip = library.join("trip");
        std::fs::create_dir_all(&trip).unwrap();
        std::fs::write(trip.join("a.jpg"), b"photo").unwrap();
        for name in ["shortcut", "z-shortcut"] {
            let alias = library.join(name);
            std::os::unix::fs::symlink(&trip, &alias).unwrap();
            assert!(keeps_out(&alias, &library));
            assert!(files_in(&alias, Some(&library), Limits::default(), |_| true).files.is_empty());
        }
        for root in [library.clone(), library.join("."), trip.join("..")] {
            let photos = files_in(&root, Some(&library), Limits::default(), |_| true);
            assert_eq!(photos.files, [root.join("trip").join("a.jpg")], "{photos:?}");
        }
        for root in [trip.clone(), library.join(".").join("trip"), trip.join("..").join("trip")] {
            assert!(!keeps_out(&root, &library));
            assert_eq!(files_in(&root, Some(&library), Limits::default(), |_| true).files, [root.join("a.jpg")]);
        }
        let _ = std::fs::remove_dir_all(&library);
    }

    /// A folder named through a link and `..` is compared where it points: a `thumbs` folder that
    /// is spelled like the library's but lies elsewhere is walked.
    #[cfg(unix)]
    #[test]
    fn a_link_before_dots_is_compared_where_it_points() {
        let d = tmp("link-dots");
        let library = d.join("photos").join("library");
        let elsewhere = d.join("external").join("library").join("thumbs");
        std::fs::create_dir_all(library.join("thumbs")).unwrap();
        std::fs::create_dir_all(d.join("external").join("album")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("a.jpg"), b"photo").unwrap();
        std::os::unix::fs::symlink(d.join("external").join("album"), d.join("photos").join("link")).unwrap();
        let through = d.join("photos").join("link").join("..").join("library").join("thumbs");
        let w = files_in(&through, Some(&d.join("photos").join(".").join("library")), Limits::default(), |_| true);
        assert_eq!(w.files.len(), 1, "{w:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A library named relative to the current folder: a folder in it walked by its absolute path,
    /// or by the same relative spelling, lists its photos, and the data folders stay out.
    #[cfg(unix)]
    #[test]
    fn a_relative_library_keeps_its_photo_folders_walkable() {
        let d = std::path::absolute(tmp("relative")).unwrap();
        let absolute = d.join("lib");
        std::fs::create_dir_all(absolute.join("photos")).unwrap();
        std::fs::create_dir_all(absolute.join("thumbs")).unwrap();
        std::fs::write(absolute.join("photos").join("a.jpg"), b"photo").unwrap();
        std::fs::write(absolute.join("thumbs").join("t.jpg"), b"cache").unwrap();
        // (the temporary folder named from the current folder: up to the root, then down)
        let cwd = std::env::current_dir().unwrap();
        let mut library = PathBuf::new();
        for _ in cwd.components().skip(1) {
            library.push("..");
        }
        library.push(absolute.strip_prefix("/").unwrap());
        let w = files_in(&absolute, Some(&library), Limits::default(), |_| true);
        assert_eq!(w.files, vec![absolute.join("photos").join("a.jpg")], "{w:?}");
        let all = files_in(&library, Some(&library), Limits::default(), |_| true);
        assert_eq!(all.files, vec![library.join("photos").join("a.jpg")], "{all:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A library made in a folder of photos: the photo folders beside its catalog are walked, from
    /// the library's folder or from one of them, and its data folders (thumbnail cache, copied
    /// originals, smart previews…) never are, by name or through a link. Before, nothing inside
    /// the library's folder was walked, so Synchronize Folder found no new photo there.
    #[test]
    fn photo_folders_inside_the_library_are_walked_but_not_its_data_folders() {
        let d = tmp("in-library");
        let library = d.join("TAKEN");
        for folder in crate::library::DATA_FOLDERS {
            std::fs::create_dir_all(library.join(folder)).unwrap();
            std::fs::write(library.join(folder).join("data.jpg"), b"cache").unwrap();
        }
        std::fs::create_dir_all(library.join("misc").join("day1")).unwrap();
        std::fs::write(library.join("catalog.snap"), b"{}").unwrap();
        std::fs::write(library.join("misc").join("a.jpg"), b"photo").unwrap();
        std::fs::write(library.join("misc").join("day1").join("b.jpg"), b"photo").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(library.join("thumbs"), library.join("misc").join("thumbs-link")).unwrap();
        let jpg = |p: &Path| p.extension().is_some_and(|e| e == "jpg");
        let photos = [library.join("misc").join("a.jpg"), library.join("misc").join("day1").join("b.jpg")];

        let from_folder = files_in(&library.join("misc"), Some(&library), Limits::default(), jpg);
        assert_eq!(from_folder.files, photos, "{from_folder:?}");
        let from_library = files_in(&library, Some(&library), Limits::default(), jpg);
        assert_eq!(from_library.files, photos, "{from_library:?}");
        for folder in crate::library::DATA_FOLDERS {
            assert!(keeps_out(&library.join(folder), &library), "{folder}");
            assert!(keeps_out(&library.join(folder).join("below"), &library), "{folder}/below");
        }
        assert!(!keeps_out(&library, &library));
        assert!(!keeps_out(&library.join("misc"), &library));
        // (a folder merely named like one, elsewhere, is not the library's)
        assert!(!keeps_out(&library.join("misc").join("thumbs"), &library));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder `enter` turns down is not listed: its entries neither come back nor use up the
    /// entry budget, so a sibling folder after it is still walked.
    #[test]
    fn folders_turned_down_are_not_listed_or_counted() {
        let d = tmp("enter");
        std::fs::create_dir_all(d.join("@eaDir")).unwrap();
        std::fs::create_dir_all(d.join("z")).unwrap();
        for i in 0..20 {
            std::fs::write(d.join("@eaDir").join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        std::fs::write(d.join("z/keep.jpg"), b"x").unwrap();
        let not_at = |p: &Path| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@'));
        let w = files_in_entering(&d, None, Limits { max_depth: 8, max_entries: 5 }, |_| true, not_at);
        assert_eq!((w.files, w.entries, w.truncated), (vec![d.join("z/keep.jpg")], 3, false));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link `enter` turns down does not use up its folder's one visit through a link: another
    /// link to the same folder is still entered.
    #[cfg(unix)]
    #[test]
    fn folder_turned_down_through_one_link_is_entered_through_another() {
        let d = tmp("enter-link");
        std::fs::create_dir_all(d.join("real")).unwrap();
        std::fs::write(d.join("real/p.jpg"), b"x").unwrap();
        let root = d.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(d.join("real"), root.join("@meta")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), root.join("photos")).unwrap();
        let not_at = |p: &Path| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@'));
        let w = files_in_entering(&root, None, Limits::default(), |_| true, not_at);
        assert_eq!(w.files, vec![root.join("photos/p.jpg")]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The readers do not read ahead a folder `enter` turns down (they would, on a NAS, read the
    /// whole `@eaDir` tree for nothing): with them running, none of its folders is listed by them,
    /// and the result is the one a walk without readers gives.
    #[test]
    fn readers_do_not_read_a_folder_that_is_turned_down() {
        let d = tmp("enter-readers");
        for dir in ["@meta/a", "@meta/b", "x", "y"] {
            std::fs::create_dir_all(d.join(dir)).unwrap();
            std::fs::write(d.join(dir).join("p.jpg"), b"x").unwrap();
        }
        let not_at = |p: &Path| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@'));
        let plain = walk_with(&d, None, Limits::default(), |_| true, not_at, None, 0).0;
        assert_eq!(plain.files, vec![d.join("x/p.jpg"), d.join("y/p.jpg")]);
        for _ in 0..20 {
            let (w, by_workers) = walk_with(&d, None, Limits::default(), |_| true, not_at, None, 8);
            assert_eq!(w, plain);
            assert!(by_workers <= 2, "only x and y may be read ahead: {by_workers}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link back up the tree (a loop) is followed at most once: the walk ends.
    #[cfg(unix)]
    #[test]
    fn link_loops_end() {
        let d = tmp("loop");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/p.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink(&d, d.join("a/b/up")).unwrap();
        std::os::unix::fs::symlink(d.join("a"), d.join("alias")).unwrap();
        let w = files_in(&d, None, Limits::default(), |_| true);
        assert!(!w.truncated, "{w:?}");
        assert!(w.files.len() <= 2, "{w:?}");
        assert!(w.files.iter().any(|p| p.ends_with("a/b/p.jpg")), "{w:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// What a walk gives back and calls, to compare two walks of the same tree.
    type Seen = (Walked, Vec<(PathBuf, Vec<(std::ffi::OsString, EntryKind)>, bool)>);

    fn seen(root: &Path, skip: Option<&Path>, limits: Limits, workers: usize) -> (Seen, usize) {
        let mut noted = Vec::new();
        let (walked, by_workers) = walk_with(
            root,
            skip,
            limits,
            |p| p.extension().is_some_and(|e| e == "jpg"),
            |_| true,
            Some((
                &mut |d: &Path, e, c, _| {
                    noted.push((d.to_path_buf(), e, c));
                    true
                },
                false,
            )),
            workers,
        );
        ((walked, noted), by_workers)
    }

    /// A tree with wide and deep parts, hidden entries, a library whose data folder is kept out
    /// (and a link into it), links to folders (twice to one, one up the tree) and to a file, and a
    /// folder that cannot be read.
    fn tree(tag: &str) -> (PathBuf, PathBuf) {
        let d = tmp(tag);
        for i in 0..40 {
            for j in 0..3 {
                let dir = d.join(format!("w{i:02}/s{j}"));
                std::fs::create_dir_all(&dir).unwrap();
                for k in 0..3 {
                    std::fs::write(dir.join(format!("{k}.jpg")), b"x").unwrap();
                }
                std::fs::write(dir.join(".hidden.jpg"), b"x").unwrap();
            }
            std::fs::write(d.join(format!("w{i:02}/top.jpg")), b"x").unwrap();
        }
        let mut deep = d.join("deep");
        for i in 0..10 {
            deep = deep.join(format!("l{i}"));
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(deep.join("p.jpg"), b"x").unwrap();
        }
        std::fs::create_dir_all(d.join(".hidden/in")).unwrap();
        std::fs::write(d.join(".hidden/in/h.jpg"), b"x").unwrap();
        std::fs::create_dir_all(d.join("lib/x")).unwrap();
        std::fs::write(d.join("lib/x/l.jpg"), b"x").unwrap();
        std::fs::create_dir_all(d.join("lib/thumbs")).unwrap();
        std::fs::write(d.join("lib/thumbs/x.jpg"), b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(d.join("w05"), d.join("alias-a")).unwrap();
            symlink(d.join("w05"), d.join("alias-b")).unwrap();
            symlink(&d, d.join("w07/s1/up")).unwrap();
            symlink(d.join("deep/l0"), d.join("w39/to-deep")).unwrap();
            symlink(d.join("w01/top.jpg"), d.join("w39/file-link.jpg")).unwrap();
            symlink(d.join("nowhere"), d.join("w39/dangling")).unwrap();
            symlink(d.join("lib/thumbs"), d.join("w39/to-thumbs")).unwrap();
            symlink(d.join("lib/thumbs/x.jpg"), d.join("w39/thumb-link.jpg")).unwrap();
        }
        (d.clone(), d.join("lib"))
    }

    /// Given a tree with every kind of entry the walk treats specially, when it is walked with
    /// readers at the same time, then the files, the counts, the stop flag and every listing it
    /// hands over (and their order) equal those of the walk that lists one folder at a time, for
    /// each way of limiting it.
    #[test]
    fn readers_at_the_same_time_give_the_one_at_a_time_result() {
        let (d, lib) = tree("equal");
        let (oracle, by_workers) = seen(&d, Some(&lib), Limits::default(), 0);
        assert_eq!(by_workers, 0);
        assert!(oracle.0.files.len() > 400 && !oracle.0.truncated, "{}", oracle.0.files.len());
        // (the library's data folder is kept out, also through a link to it or to a file in it)
        assert!(oracle.0.files.iter().all(|f| !f.ends_with("thumbs/x.jpg") && !f.ends_with("thumb-link.jpg")), "{:?}", oracle.0.files);
        assert!(oracle.0.files.iter().any(|f| f.ends_with("lib/x/l.jpg")), "the library's own photo folder is walked");
        let all = oracle.0.entries;
        let mut limits = vec![Limits::default()];
        limits.extend([1, 2, 3, 5, 11, 12, 13].map(|max_depth| Limits { max_depth, max_entries: MAX_ENTRIES }));
        limits.extend([0, 1, 7, 100, 401, 777, all - 1, all, all + 1].map(|max_entries| Limits { max_depth: MAX_DEPTH, max_entries }));
        limits.push(Limits { max_depth: 4, max_entries: 500 });
        for limits in limits {
            let (serial, _) = seen(&d, Some(&lib), limits, 0);
            for workers in [1, 3, 8] {
                let (parallel, _) = seen(&d, Some(&lib), limits, workers);
                assert_eq!(parallel, serial, "{limits:?} with {workers} readers");
            }
        }
        // without the folder to skip, and without a listing wanted
        let (serial, _) = seen(&d, None, Limits::default(), 0);
        assert_eq!(seen(&d, None, Limits::default(), 8).0, serial);
        let plain = |w| walk_with(&d, Some(&lib), Limits::default(), |_| true, |_| true, None, w).0;
        assert_eq!(plain(8), plain(0));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The readers do the listing of a tree with many folders (and the walk alone lists a tree
    /// that is one folder, or a chain, without them).
    #[test]
    fn many_folders_are_read_by_the_readers_and_a_small_tree_by_the_walk() {
        let (d, lib) = tree("who");
        let (_, by_workers) = seen(&d, Some(&lib), Limits::default(), 8);
        assert!(by_workers > 20, "{by_workers}");

        let flat = tmp("flat");
        std::fs::write(flat.join("a.jpg"), b"x").unwrap();
        assert_eq!(seen(&flat, None, Limits::default(), 8).1, 0);
        let chain = tmp("chain");
        std::fs::create_dir_all(chain.join("a/b/c")).unwrap();
        assert_eq!(seen(&chain, None, Limits::default(), 8).1, 0);
        for p in [d, flat, chain] {
            let _ = std::fs::remove_dir_all(p);
        }
    }

    /// A folder that cannot be opened is passed over by both, and its siblings still come.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_is_skipped_by_both() {
        use std::os::unix::fs::PermissionsExt;
        let (d, lib) = tree("unreadable");
        let locked = d.join("w10/s1");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&locked).is_ok(); // (running as root)
        let (serial, _) = seen(&d, Some(&lib), Limits::default(), 0);
        let (parallel, _) = seen(&d, Some(&lib), Limits::default(), 8);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(parallel, serial);
        assert_eq!(serial.0.unreadable, usize::from(!readable));
        assert!(readable || !serial.0.files.iter().any(|p| p.starts_with(&locked)));
        assert!(serial.0.files.iter().any(|p| p.starts_with(d.join("w10/s2"))));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A walk that stops early leaves no reader running: it returns (the scope would not end
    /// otherwise) and a second walk is as good as the first.
    #[test]
    fn a_walk_that_stops_early_returns() {
        let (d, lib) = tree("early");
        let limits = Limits { max_depth: MAX_DEPTH, max_entries: 5 };
        let a = seen(&d, Some(&lib), limits, 8).0;
        assert!(a.0.truncated);
        assert_eq!(seen(&d, Some(&lib), limits, 8).0, a);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A listing noted that answers `false` ends the walk there, however many readers are ahead of
    /// it: the walk returns (the scope would not end otherwise), is not truncated, and has noted no
    /// folder after the one that said stop.
    #[test]
    fn a_note_that_says_stop_ends_a_parallel_walk() {
        let (d, lib) = tree("note-stop");
        let mut noted = 0;
        let (walked, _) = walk_with(
            &d,
            Some(&lib),
            Limits::default(),
            |p| p.extension().is_some_and(|e| e == "jpg"),
            |_| true,
            Some((
                &mut |_, _, _, _| {
                    noted += 1;
                    noted < 4
                },
                false,
            )),
            8,
        );
        assert_eq!(noted, 4, "no folder is noted after the one that said stop");
        assert!(!walked.truncated, "who stopped the walk knows: it is not a limit");
        assert!(walked.files.len() < 400, "the walk ended early: {} files", walked.files.len());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Given two links to one folder with subfolders, one deep in the tree and one in a folder
    /// that is listed sooner, when it is walked, then the folder is entered once, by the first link
    /// the walk meets, and the readers never list anything the walk does not use.
    #[cfg(unix)]
    #[test]
    fn readers_do_not_read_what_a_second_link_to_a_folder_leads_to() {
        let d = tmp("two-links");
        let target = d.join("t");
        for i in 0..4 {
            std::fs::create_dir_all(target.join(format!("s{i}/u"))).unwrap();
            std::fs::write(target.join(format!("s{i}/u/p.jpg")), b"x").unwrap();
        }
        std::fs::create_dir_all(d.join("a/x/y")).unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        std::fs::create_dir_all(d.join("c")).unwrap();
        std::os::unix::fs::symlink(&target, d.join("a/x/y/link1")).unwrap();
        std::os::unix::fs::symlink(&target, d.join("b/link2")).unwrap();
        let (serial, _) = seen(&d, None, Limits::default(), 0);
        for _ in 0..50 {
            let (parallel, by_workers) = seen(&d, None, Limits::default(), 8);
            assert_eq!(parallel, serial);
            assert!(by_workers <= parallel.1.len(), "{by_workers} read, {} listed", parallel.1.len());
        }
        let listed = |p: &PathBuf| serial.1.iter().filter(|(dir, ..)| dir.starts_with(p)).count();
        assert_eq!((listed(&d.join("a")), listed(&d.join("b"))), (3 + 4 + 4 + 1, 1), "entered through a/x/y/link1 only, by the walk's order");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The entry limit bounds what is read: a listing stops at its cap, and the readers start no
    /// folder once what has been read (an empty folder counts one) reaches the limit, so they list
    /// at most `max_entries + WORKERS` folders however the tree is shaped.
    #[test]
    fn the_entry_limit_bounds_what_is_read() {
        let d = tmp("cap");
        for i in 0..50 {
            std::fs::write(d.join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        let none = Skip { library: None };
        let l = load(&d, none, false, false, 21, &NEVER_STOP);
        assert_eq!((l.oks, l.cut, l.held()), (21, true, 21));
        let l = load(&d, none, false, false, 50, &NEVER_STOP);
        assert_eq!((l.oks, l.cut), (50, false));
        let l = load(&d, none, false, false, 0, &NEVER_STOP);
        assert_eq!((l.oks, l.cut), (0, true));
        let _ = std::fs::remove_dir_all(&d);

        let (d, lib) = tree("cap-walk");
        for max_entries in [7, 100, 401] {
            let limits = Limits { max_depth: MAX_DEPTH, max_entries };
            for _ in 0..20 {
                let (parallel, by_workers) = seen(&d, Some(&lib), limits, 8);
                assert_eq!(parallel, seen(&d, Some(&lib), limits, 0).0, "{limits:?}");
                assert!(by_workers <= parallel.1.len() + 2 * WORKERS, "{limits:?}: {by_workers} read, {} listed", parallel.1.len());
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Given a queue of empty folders and a limit of a few entries, when a reader works through it, then it
    /// pauses once as many have been read as the limit allows (an empty folder costs one entry's worth), not
    /// after the last of them.
    #[test]
    fn readers_do_not_run_through_empty_folders_past_the_limit() {
        let d = tmp("empties");
        std::fs::create_dir_all(&d).unwrap();
        let shared = Shared { pool: Mutex::new(Pool::default()), changed: Condvar::new(), stopped: AtomicBool::new(false) };
        {
            let mut pool = shared.lock();
            for i in 0..100 {
                let p = d.join(format!("{i:03}"));
                std::fs::create_dir_all(&p).unwrap();
                pool.slots.insert(p.clone(), Slot::Queued);
                pool.queue.push_back((p, 1));
            }
        }
        let cfg = ReadCfg {
            skip: Skip { library: None },
            enter: &all_folders,
            want_all: false,
            timed: false,
            completion: false,
            max_depth: MAX_DEPTH,
            max_entries: 10,
        };
        let listed = std::thread::scope(|scope| {
            // (a failed assert below still stops the paused reader, so the scope ends)
            let _halt = Halt(&shared);
            let reader = scope.spawn(|| read_ahead(&shared, cfg));
            let t0 = std::time::Instant::now();
            while shared.lock().read_by_workers < 10 {
                assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the reader did not list ten folders");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            // (room to run on, were the pause not there)
            std::thread::sleep(std::time::Duration::from_millis(100));
            let listed = shared.lock().read_by_workers;
            shared.halt();
            reader.join().unwrap();
            listed
        });
        assert_eq!(listed, 10, "the reader paused at the limit");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Given a folder of many files, when the walk stops and tells the readers, then a listing in progress stops
    /// there (it is `cut`) instead of finishing the folder first.
    #[test]
    fn a_listing_in_progress_stops_when_the_readers_are_told_to() {
        let d = tmp("stop-mid-listing");
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..50 {
            std::fs::write(d.join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        let none = Skip { library: None };
        let stop = AtomicBool::new(false);
        let l = load(&d, none, false, false, 1000, &stop);
        assert_eq!((l.oks, l.cut), (50, false), "not told to stop: all of it");
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let l = load(&d, none, false, false, 1000, &stop);
        assert!(l.cut && l.oks < 50, "told to stop: {} of 50 read, cut: {}", l.oks, l.cut);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Given a tree wide enough to start readers, when `keep` panics, then the panic reaches the
    /// caller (the readers are stopped, so the walk's scope can end) instead of the walk hanging.
    #[test]
    fn a_panic_during_a_walk_reaches_the_caller() {
        let (d, lib) = tree("panic");
        let (tx, rx) = std::sync::mpsc::channel();
        let root = d.clone();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(|| files_in(&root, Some(&lib), Limits::default(), |_| panic!("keep failed")));
            let _ = tx.send(r.is_err());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(20));
        assert_eq!(got, Ok(true), "the walk hung or did not panic");
        let _ = std::fs::remove_dir_all(&d);
    }
}
