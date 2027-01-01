//! Bounded folder walks (issue #374): every recursive listing of the disk — import, Local's
//! Include Subfolders, Find Missing Photos, preset and LUT folders, MCP — goes through
//! [`files_in`], which stops at a depth and a number of directory entries instead of walking a
//! whole drive, follows a symbolic link or junction to a folder at most once (no loops), and
//! decides what is a folder from the directory listing itself (no extra open per entry, which
//! is what makes a large walk slow on Windows).
//!
//! It never chooses where to walk: callers pass a folder the user named. Nothing in the app walks
//! at startup or on the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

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
    /// entry inside a listed folder that couldn't be examined ([`Walked::unexamined`]).
    pub unreadable: usize,
    /// Entries of listed folders that were left out because they couldn't be examined: the listing broke off
    /// or skipped one, or its kind or a link's folder couldn't be read. Not one that was deleted meanwhile.
    pub unexamined: usize,
    /// Links whose target's metadata could not be read (an error other than `NotFound`). They stay in
    /// [`Walked::files`] when `keep` accepts them, so what follows reports them.
    pub inaccessible: usize,
    /// Files the walk reached that `keep` refused. Hidden entries and the skipped folder are left
    /// out silently and not counted.
    pub skipped: usize,
}

/// Whether the entry has a dot-prefixed name or a Windows or macOS hidden attribute (a link's
/// own, not its target's).
pub fn is_hidden_entry(entry: &std::fs::DirEntry) -> bool {
    hidden_with_metadata(&entry.path(), || entry.metadata())
}

/// Whether the path has a dot-prefixed name or a Windows or macOS hidden attribute.
pub fn is_hidden_path(path: &Path) -> bool {
    hidden_with_metadata(path, || std::fs::symlink_metadata(path))
}

/// [`is_hidden_path`] for a path whose own metadata (not a link's target's) the caller has
/// already read, so the attribute costs no second read.
pub(crate) fn is_hidden_with(path: &Path, metadata: &std::fs::Metadata) -> bool {
    hidden_with_metadata(path, || Ok(metadata.clone()))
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

/// The files below folder `root` that `keep` accepts. Hidden entries (see [`is_hidden_entry`])
/// are left out, the walk stays out of what [`keeps_out`] says of the folder `library` (the open
/// library's: its data folders, and the library reached under another name), and stops at
/// `limits` (see [`Walked::truncated`]). Unreadable folders are skipped and counted
/// ([`Walked::unreadable`]), as are inaccessible links ([`Walked::inaccessible`]) and the files
/// `keep` refuses ([`Walked::skipped`]).
pub fn files_in(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool) -> Walked {
    walk(root, library, limits, keep, |_| true, None, Asked::default())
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
pub(crate) fn same_link(a: &Path, b: &Path) -> bool {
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
/// which can hold more entries than the photos beside them).
pub fn files_in_entering(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    keep: impl FnMut(&Path) -> bool,
    enter: impl FnMut(&Path) -> bool,
) -> Walked {
    walk(root, library, limits, keep, enter, None, Asked::default())
}

/// [`files_in`], handing the listing of every folder it reads to `note`: who walks a folder to
/// find its files has, with that, the answer to "is this name there" for everything in it, and
/// need not ask the disk again (a round trip for each name on a network share).
pub fn files_in_noting(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool, note: NoteFolder) -> Walked {
    walk(root, library, limits, keep, |_| true, Some((note, false)), Asked::default())
}

/// Like [`files_in_noting`], but some regular files are needed only in the
/// listing. Never put them into the import queue or ask for their attributes.
/// Directories and links must still pass the normal traversal checks.
pub(crate) fn files_in_noting_except(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    keep: impl FnMut(&Path) -> bool,
    note: NoteFolder,
    list_only: &dyn Fn(&Path) -> bool,
) -> Walked {
    walk(root, library, limits, keep, |_| true, Some((note, false)), Asked { list_only: Some(list_only), ..Asked::default() })
}

/// [`files_in_noting`], also reading each folder's modification time (before it is listed; a round
/// trip on a network share) and handing it over when it is old enough to show a later change.
pub fn files_in_noting_timed(root: &Path, library: Option<&Path>, limits: Limits, keep: impl FnMut(&Path) -> bool, note: NoteFolder) -> Walked {
    walk(root, library, limits, keep, |_| true, Some((note, true)), Asked::default())
}

/// What [`list_folder`] read, as a [`NoteFolder`] takes it: the entries, whether that is all of them, and the folder's time.
pub(crate) type Listing = (Vec<(std::ffi::OsString, EntryKind)>, bool, Option<std::time::SystemTime>);

/// The names in folder `dir` alone, with no question to the disk about any of them: no folder is entered, and a link is
/// named without a look at where it leads. `None` when it can't be listed, or `cancel` was set meanwhile.
pub(crate) fn list_folder(dir: &Path, cancel: &std::sync::atomic::AtomicBool) -> Option<Listing> {
    if crate::file_access::check_read(dir).is_err() {
        return None;
    }
    let modified = settled_time(dir);
    let mut names = Vec::new();
    let mut complete = true;
    for entry in std::fs::read_dir(dir).ok()? {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if names.len() >= MAX_ENTRIES {
            complete = false;
            break;
        }
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let kind = match entry.file_type() {
            Ok(t) if t.is_file() => EntryKind::File(None),
            Ok(t) if t.is_dir() => EntryKind::Folder,
            _ => EntryKind::Other,
        };
        names.push((entry.file_name(), kind));
    }
    Some((names, complete, modified))
}

/// Classify a directory entry's type and optional file size for a folder listing.
fn entry_kind(ft: &std::io::Result<std::fs::FileType>, size: Option<u64>) -> EntryKind {
    match ft {
        Ok(t) if t.is_symlink() => EntryKind::Other,
        Ok(t) if t.is_dir() => EntryKind::Folder,
        Ok(t) if t.is_file() => EntryKind::File(size),
        _ => EntryKind::Other,
    }
}

/// Record a non-directory entry from the walk stack when permitted by the active read roots.
fn visit_file(path: PathBuf, keep: &mut impl FnMut(&Path) -> bool, out: &mut Walked) {
    if crate::file_access::check_read(&path).is_err() {
        return;
    }
    if keep(&path) {
        out.files.push(path);
    } else {
        out.skipped = out.skipped.saturating_add(1);
    }
}

/// [`files_in`] that asks the disk for nothing more once `cancel` is set (what it found is part of it then).
pub(crate) fn files_in_until(root: &Path, limits: Limits, keep: impl FnMut(&Path) -> bool, cancel: &std::sync::atomic::AtomicBool) -> Walked {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Walked::default();
    }
    walk(root, None, limits, keep, |_| true, None, Asked { cancel: Some(cancel), ..Asked::default() })
}

/// `items` until `stopped`, which is asked before each one is taken and once it is there: the next entry of a folder can be
/// a read of its own, and take long.
pub(crate) fn unless_stopped<T>(items: impl IntoIterator<Item = T>, stopped: impl Fn() -> bool) -> impl Iterator<Item = T> {
    let mut items = items.into_iter();
    std::iter::from_fn(move || if stopped() { None } else { items.next().filter(|_| !stopped()) })
}

/// What some walks ask for besides the files.
#[derive(Clone, Copy, Default)]
struct Asked<'a> {
    /// [`files_in_noting_except`].
    list_only: Option<&'a dyn Fn(&Path) -> bool>,
    /// [`files_in_until`].
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
}

/// Walk a folder tree while applying the supplied inclusion and traversal rules.
fn walk(
    root: &Path,
    library: Option<&Path>,
    limits: Limits,
    mut keep: impl FnMut(&Path) -> bool,
    mut enter: impl FnMut(&Path) -> bool,
    mut note: Option<(NoteFolder, bool)>,
    Asked { list_only, cancel }: Asked,
) -> Walked {
    let mut out = Walked::default();
    // (nothing about a root the roots refuse is asked of the disk, not even where it leads)
    if crate::file_access::check_read(root).is_err() {
        out.unreadable = out.unreadable.saturating_add(1);
        return out;
    }
    let stopped = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    // canonical folders reached through a link, so a link loop is walked at most once
    let mut linked: HashSet<PathBuf> = HashSet::new();
    if let Ok(c) = std::fs::canonicalize(root) {
        linked.insert(c);
    }
    // (resolved once: every folder of the walk is compared with it, aliases to it included)
    let library = library.map(LibraryFolder::new);
    // (path, depth of the folder it is in, is a folder); popped in path order
    let mut stack: Vec<(PathBuf, usize, bool)> = vec![(root.to_path_buf(), 0, true)];
    while let Some((path, depth, is_dir)) = stack.pop().filter(|_| !stopped()) {
        if !is_dir {
            visit_file(path, &mut keep, &mut out);
            continue;
        }
        if crate::file_access::check_read(&path).is_err() {
            out.unreadable = out.unreadable.saturating_add(1);
            continue;
        }
        if library.as_ref().is_some_and(|l| l.keeps_out(&path)) {
            continue;
        }
        if depth >= limits.max_depth {
            out.truncated = true;
            continue;
        }
        let modified = if note.as_ref().is_some_and(|n| n.1) { settled_time(&path) } else { None };
        let Ok(rd) = std::fs::read_dir(&path) else {
            out.unreadable = out.unreadable.saturating_add(1);
            continue;
        };
        let mut children: Vec<(PathBuf, bool)> = Vec::new();
        // (the folder's listing, for who asked for it; all of it unless something below says otherwise)
        let mut listed = note.is_some().then(Vec::new);
        let mut complete = true;
        for e in unless_stopped(rd, stopped) {
            let Ok(e) = e else {
                out.unexamined = out.unexamined.saturating_add(1);
                complete = false;
                continue;
            };
            if out.entries >= limits.max_entries {
                out.truncated = true;
                complete = false;
                break;
            }
            out.entries = out.entries.saturating_add(1);
            let p = e.path();
            // (a hidden entry's kind is only asked for when the listing is wanted; every other
            // entry's is asked once)
            if let (Some(list_only), Some(listed)) = (list_only, listed.as_mut())
                && list_only(&p)
                && e.file_type().is_ok_and(|t| t.is_file())
            {
                listed.push((e.file_name(), EntryKind::File(None)));
                continue;
            }
            let mut size = None;
            let is_hidden = hidden_with_metadata(&p, || {
                let metadata = e.metadata()?;
                size = Some(metadata.len());
                Ok(metadata)
            });
            if is_hidden && listed.is_none() {
                continue;
            }
            let ft = e.file_type();
            if let Some(listed) = listed.as_mut() {
                listed.push((e.file_name(), entry_kind(&ft, size)));
            }
            if is_hidden {
                continue;
            }
            let ft = match ft {
                Ok(ft) => ft,
                Err(e) => {
                    out.unexamined = out.unexamined.saturating_add(usize::from(e.kind() != std::io::ErrorKind::NotFound));
                    continue;
                }
            };
            let dir = if ft.is_symlink() {
                // (a link out of the automation roots is passed over, whatever it leads to)
                if crate::file_access::check_read(&p).is_err() || library.as_ref().is_some_and(|l| l.keeps_file_out(&p)) {
                    continue;
                }
                // a link (or a Windows junction): a folder is entered once, a file is a file
                match std::fs::metadata(&p) {
                    Ok(m) if m.is_dir() => {
                        // (asked before the folder is marked as entered, so a folder turned down
                        // here can still be entered through another link to it)
                        if !enter(&p) {
                            continue;
                        }
                        let c = match std::fs::canonicalize(&p) {
                            Ok(c) => c,
                            Err(e) => {
                                out.unexamined = out.unexamined.saturating_add(usize::from(e.kind() != std::io::ErrorKind::NotFound));
                                continue;
                            }
                        };
                        if !linked.insert(c) {
                            continue;
                        }
                        true
                    }
                    Ok(_) => false,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => {
                        out.inaccessible = out.inaccessible.saturating_add(1);
                        complete = false;
                        false
                    }
                }
            } else if ft.is_dir() {
                if !enter(&p) {
                    continue;
                }
                true
            } else {
                false
            };
            children.push((p, dir));
        }
        if let (Some((note, _)), Some(listed)) = (note.as_mut(), listed)
            && !note(&path, listed, complete, modified)
        {
            break;
        }
        children.sort();
        let below = depth.saturating_add(1);
        stack.extend(children.into_iter().rev().map(|(p, d)| (p, below, d)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Given a link to a folder of photos, when the link itself is hidden (not the folder it leads
    /// to), then a walk no longer goes through it: the link's own attribute counts, as a hidden
    /// folder's does. A macOS symbolic link (`chflags -h`), a Windows junction (`attrib /L`).
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_hidden_link_to_a_folder_is_not_followed() {
        let root = tmp("hidden-link");
        let target = tmp("hidden-link-target");
        std::fs::write(target.join("inside.jpg"), b"x").unwrap();
        let link = root.join("Linked");
        #[cfg(windows)]
        let linked = {
            use std::os::windows::process::CommandExt;
            let quoted = |p: &Path| format!("\"{}\"", p.display());
            std::process::Command::new("cmd")
                .arg("/C")
                .raw_arg(format!("mklink /J {} {}", quoted(&link), quoted(&target)))
                .output()
                .is_ok_and(|o| o.status.success())
        };
        #[cfg(target_os = "macos")]
        let linked = std::os::unix::fs::symlink(&target, &link).is_ok();
        if !linked {
            std::fs::remove_dir_all(&root).unwrap();
            std::fs::remove_dir_all(&target).unwrap();
            lightcraft_testkit::skip!(System, "can't link to a folder here");
            return;
        }
        assert_eq!(files_in(&root, None, Limits::default(), |_| true).files, vec![link.join("inside.jpg")], "a visible link is followed");
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").args(["+h", "/L"]).arg(&link).status().unwrap().success());
        #[cfg(target_os = "macos")]
        assert!(std::process::Command::new("chflags").args(["-h", "hidden"]).arg(&link).status().unwrap().success());
        assert!(!is_hidden_path(&target), "the folder it leads to isn't hidden");
        assert_eq!(files_in(&root, None, Limits::default(), |_| true).files, Vec::<PathBuf>::new());
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap();
        #[cfg(target_os = "macos")]
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(target).unwrap();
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

    /// A walk stopped on its way opens no other folder, and one stopped before it starts lists nothing.
    #[test]
    fn a_stopped_walk_leaves_the_rest_of_the_disk_alone() {
        let root = tmp("stopped");
        std::fs::create_dir(root.join("z")).unwrap();
        for file in ["a.jpg", "z/b.jpg"] {
            std::fs::write(root.join(file), b"x").unwrap();
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let walk = || {
            files_in_until(
                &root,
                Limits::default(),
                |_| {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    true
                },
                &cancel,
            )
        };
        assert_eq!(walk().files, [root.join("a.jpg")]);
        assert_eq!(walk(), Walked::default());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Nothing is taken from a listing after the stop, and an entry that was on its way then is dropped.
    #[test]
    fn a_stopped_listing_reads_no_further_entry() {
        let (read, stop) = (std::cell::Cell::new(0), std::cell::Cell::new(false));
        let entries = (0..9).inspect(|_| read.set(read.get() + 1));
        for e in unless_stopped(entries, || stop.get()) {
            stop.set(e == 2);
        }
        assert_eq!(read.get(), 3);
        stop.set(false);
        let slow = (0..9).inspect(|e| stop.set(*e == 2));
        assert_eq!(unless_stopped(slow, || stop.get()).collect::<Vec<_>>(), [0, 1]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_target_error_marks_the_listing_incomplete() {
        let root = tmp("symlink-target-error");
        let dangling = root.join("dangling.jpg");
        std::os::unix::fs::symlink("missing.jpg", &dangling).unwrap();
        let scan = || {
            let mut complete = None;
            let walked = files_in_noting(&root, None, Limits::default(), |_| true, &mut |_, _, all, _| {
                complete = Some(all);
                true
            });
            (walked, complete)
        };
        let (walked, complete) = scan();
        assert_eq!(complete, Some(true));
        assert_eq!(walked.inaccessible, 0);
        assert_eq!(walked.files.as_slice(), std::slice::from_ref(&dangling));

        std::os::unix::fs::symlink("loop.jpg", root.join("loop.jpg")).unwrap();
        let (walked, complete) = scan();
        assert_eq!(complete, Some(false));
        assert_eq!((walked.unreadable, walked.inaccessible), (0, 1));
        assert_eq!(walked.files, [dangling, root.join("loop.jpg")], "the link stays a file, so what follows reports it");
        std::fs::remove_dir_all(root).unwrap();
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
}
