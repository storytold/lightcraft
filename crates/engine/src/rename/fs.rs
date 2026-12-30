use super::sidecar::PacketVersion;
use super::{HashMap, HashSet, Path, PathBuf, SidecarNaming};
use std::sync::atomic::{AtomicU64, Ordering};

/// Every sidecar that may belong to `path` (both naming conventions, `.xmp` and `.XMP`).
pub(super) fn sidecars(path: &str) -> Vec<(PathBuf, SidecarNaming, bool)> {
    let mut v = Vec::new();
    for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
        let p = crate::sidecar::sidecar_path(path, naming);
        v.push((p.with_extension("XMP"), naming, true));
        v.push((p, naming, false));
    }
    v
}

/// The file-system primitives renaming uses. [`RealFs`] is the disk; tests substitute a model of
/// a case-insensitive or case-sensitive volume (and inject failures).
pub(crate) trait MoveFs {
    /// Something (file, folder, link) answers to `p`.
    fn exists(&self, p: &Path) -> bool;
    fn is_file(&self, p: &Path) -> bool;
    /// `a` and `b` name the same file (e.g. `IMG.JPG` and `img.jpg` on a case-insensitive
    /// volume). Decided by file identity, never by comparing names: on a case-sensitive volume
    /// they are two different photos. When in doubt: `false`.
    fn same_file(&self, a: &Path, b: &Path) -> bool;
    /// Rename `a` to `b`, failing (never replacing) when `b` exists.
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()>;
    /// Rename a single directory entry in place, changing only its case (`b` is `a` itself under
    /// another spelling, so it exists: [`Self::rename_no_replace`] would refuse).
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()>;
    /// [`Self::respell`] without the listing afterwards that checks the folder took the new spelling: for a folder
    /// where a respelling was already seen to take in one rename (issue #5849). A volume whose `respell` doesn't
    /// list the folder leaves this to it.
    fn respell_unchecked(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.respell(a, b)
    }
    /// Copy `a` to a new file `b` (an independent copy, never a link), failing when `b` exists.
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()>;
    fn remove_file(&self, p: &Path) -> std::io::Result<()>;
    /// Another photo file beside the stem-named sidecar `sidecar` that shares its stem (e.g.
    /// `IMG_1.JPG` for `IMG_1.xmp`), which still uses that sidecar.
    fn stem_sibling(&self, sidecar: &Path) -> Option<String>;
    /// The folder lists an entry spelled exactly like `p` (letter case included). On a
    /// case-insensitive volume `a.XMP` "exists" when only `a.xmp` is there; this tells the two
    /// apart. When the folder can't be listed: `true`, so nothing is skipped.
    fn listed(&self, p: &Path) -> bool {
        read_listed(p).unwrap_or(true)
    }
    /// [`Self::listed`], or `None` when the folder couldn't be read: for a caller that learns from the answer, where
    /// "can't tell" isn't "listed" (issue #5849). The default only wraps `listed`, so it cannot tell an unreadable
    /// folder from a listed name (`listed` answers `true` for both): an implementor whose `listed` reads a real
    /// folder overrides this too, to return `None` there.
    fn listed_seen(&self, p: &Path) -> Option<bool> {
        Some(self.listed(p))
    }
    /// The names in folder `dir`, or `None` when it can't be listed or holds more than `budget`
    /// entries (it stops reading at that many, so a huge folder is never collected).
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(dir).ok()? {
            if names.len() == budget {
                return None;
            }
            names.push(entry.ok()?.file_name());
        }
        Some(names)
    }
    /// Content observed in a packet, independent of its pathname or inode. Model volumes
    /// override this; disk implementations stream a bounded buffer without retaining the XML.
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        use std::io::Read;
        let mut file = crate::read_file::open_for_read(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other(format!("{} is not a regular file", path.display())));
        }
        let mut hash = lightcraft_preview::Hasher128::new();
        let mut len = 0u64;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let n = match file.read(&mut buffer) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if n == 0 {
                return Ok(PacketVersion { len, hash: hash.finish() });
            }
            let bytes = buffer.get(..n).ok_or_else(|| std::io::Error::other("invalid sidecar read length"))?;
            len = len.checked_add(n as u64).ok_or_else(|| std::io::Error::other("sidecar is too large"))?;
            hash.update(bytes);
        }
    }
}

/// The real file system.
pub(crate) struct RealFs;

impl MoveFs for RealFs {
    fn exists(&self, p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok()
    }

    fn is_file(&self, p: &Path) -> bool {
        p.is_file()
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ma.dev() == mb.dev() && ma.ino() == mb.ino()
        }
        #[cfg(not(unix))]
        {
            // no stable file id in std here: `a` and `b` are one file under two spellings when
            // they look alike and the folder doesn't list both (on a case-sensitive folder
            // holding both `IMG.JPG` and `img.jpg`, both entries are listed; [`two_entries`] also
            // answers where the folder can't be listed). Either may be the listed one: the answer
            // must not depend on the argument order.
            let (Some(dir), Some(name_a), Some(name_b)) = (b.parent(), a.file_name(), b.file_name()) else { return false };
            let respelled = name_a.to_string_lossy().to_lowercase() == name_b.to_string_lossy().to_lowercase();
            if !respelled || a.parent() != Some(dir) || ma.len() != mb.len() || ma.modified().ok() != mb.modified().ok() {
                return false;
            }
            !two_entries(std::fs::read_dir(dir), a, b)
        }
    }

    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        respell_checked(self, a, b).map(|_| ())
    }

    fn listed_seen(&self, p: &Path) -> Option<bool> {
        read_listed(p)
    }

    fn respell_unchecked(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        // A hard link or a symlink to the same inode is a distinct entry.
        if !is_respelling(self, a, b) || (!one_entry(a, b) && both_listed(self, a, b)) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, b.display().to_string()));
        }
        std::fs::rename(a, b)
    }

    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // A single no-replace rename has no crash window with two names and
        // cannot clobber a file that arrives after the check above.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            use rustix::io::Errno;
            match renameat_with(CWD, a, CWD, b, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(()),
                Err(Errno::XDEV) => return move_across_volumes(self, a, b),
                // (a list, not a pattern: NOTSUP and OPNOTSUPP are one value on Linux, two on macOS)
                Err(e) if [Errno::NOSYS, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        // Without exclusive rename a hard link still fails when `b` exists. Volumes with
        // neither (FAT, some network shares) fall back to a plain rename after the check above.
        match std::fs::hard_link(a, b) {
            Ok(()) => std::fs::remove_file(a).inspect_err(|_| {
                // both names are the same file: dropping the new one loses nothing
                let _ = std::fs::remove_file(b);
            }),
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => move_across_volumes(self, a, b),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
            Err(_) => std::fs::rename(a, b)
                .or_else(|e| if e.kind() == std::io::ErrorKind::CrossesDevices { move_across_volumes(self, a, b) } else { Err(e) }),
        }
    }

    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // Streamed in 1 MiB writes (a large raw or video is never read into memory whole, and a
        // network share isn't asked once per 8 KiB, issue #3561), into a hidden name
        // beside `b` that only takes `b`'s name once complete: a share that drops mid-copy, so
        // the partial file can't be removed either, leaves no truncated file under the photo's
        // name for a retry to take for the photo.
        let name = b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // a free name: one left by a copy the share cut off (it couldn't be removed then) doesn't
        // block the next
        let partial = (0..1000u32)
            .map(|k| b.with_file_name(format!(".{name}.lc-partial-{}-{k}", std::process::id())))
            .find(|p| !self.exists(p))
            .ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", b.display())))?;
        // a sidecar found beside the photo by its name is copied only when it is a plain file: a
        // link there would have its target's contents copied into a new, readable file
        let checked = std::fs::symlink_metadata(a)?;
        if !checked.is_file() {
            return Err(std::io::Error::other(format!("{} is not a regular file", a.display())));
        }
        // Only clean up a partial we actually created. Another writer may have won the name.
        let mut from = open_regular(a, &checked)?;
        let mut f = partial_options().open(&partial)?;
        let copied = crate::import_move::copy_in_chunks(&mut from, &mut f)
            // after the bytes, so a read-only original can't stop the writes
            .and_then(|_| keep_permissions(&f, &checked))
            .and_then(|()| f.sync_all());
        drop(f);
        let placed = copied.and_then(|()| self.rename_no_replace(&partial, b));
        if placed.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        placed
    }

    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        std::fs::remove_file(p)
    }

    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        crate::import_move::sibling_photo(sidecar)
    }
}

/// How a copy's temporary file is made: new, and on Unix private until it is whole, so a private
/// original is never readable by others while it is copied.
fn partial_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Gives the copy `f` the permissions of the original (`of`), so a private file stays private. A
/// disk whose modes are fixed when it is mounted (FAT, some shares) refuses and keeps its own.
#[cfg(unix)]
fn keep_permissions(f: &std::fs::File, of: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match f.set_permissions(std::fs::Permissions::from_mode(of.permissions().mode() & 0o777)) {
        Err(e) if !matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported) => Err(e),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn keep_permissions(_f: &std::fs::File, _of: &std::fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

/// Opens `a` for reading and checks the open handle is the regular file `checked` (the
/// `symlink_metadata` of `a` taken before): the path check alone can be outrun by a swap for a
/// link, whose target the open would follow.
fn open_regular(a: &Path, checked: &std::fs::Metadata) -> std::io::Result<std::fs::File> {
    #[cfg(not(windows))]
    let file = crate::read_file::open_for_read(a)?;
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: inspect the link itself.
        std::fs::File::options().read(true).custom_flags(0x0020_0000).open(a)?
    };
    let opened = file.metadata()?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        (opened.dev(), opened.ino()) == (checked.dev(), checked.ino())
    };
    #[cfg(not(unix))]
    let same = {
        let _ = checked;
        true
    };
    if !opened.is_file() || !same {
        return Err(std::io::Error::other(format!("{} is not a regular file", a.display())));
    }
    Ok(file)
}

/// A folder with this many photos leaving it is listed once, and its photos' sidecars are looked
/// for in that listing: asking the disk for four names per photo costs a round trip each on a
/// network share, found or not. Fewer photos are probed one by one.
pub(super) const LIST_FOLDER_AT: usize = 8;

/// Directory entries the folder listings of one move may collect in all: the walk's own bound
/// ([`crate::walk::MAX_ENTRIES`]). A folder past what is left of it isn't listed, and its photos
/// are probed one by one as before.
const LIST_ENTRIES_AT_MOST: usize = crate::walk::MAX_ENTRIES;

/// A move through a second path would update only one spelling's listing. Check both
/// ends, even a destination no photo leaves. Keep only folders with one spelling.
fn unaliased_folders(moves: &[(String, String)]) -> HashSet<&Path> {
    let parents: HashSet<_> = moves.iter().flat_map(|(a, b)| [a, b]).filter_map(|p| Path::new(p).parent()).collect();
    if parents.len() < 2 {
        return parents;
    }
    let mut seen = HashMap::new();
    for dir in parents {
        let path = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let Some(id) = crate::relocate::file_id(path, None) else {
            // An unidentified path could be an alias of any of the listed folders.
            return HashSet::new();
        };
        seen.entry(id).and_modify(|path| *path = None).or_insert(Some(dir));
    }
    seen.into_values().flatten().collect()
}

/// `inner`, with the question "is this sidecar a file?" answered from one listing of each folder
/// that many photos leave ([`LIST_FOLDER_AT`]) where the listing can vouch for a "no": the folder was
/// listed whole, and its names are all ASCII (a file system may treat other names alike in other
/// cases), and the name is a plain one ([`crate::sync::plain_name`], no device names). A name the
/// listing holds (in any case), a folder not listed or not listed whole, and every other question
/// go to `inner` as before. A sidecar a move or copy brings into a listed folder is added to its names, and one that
/// a move or removal takes out of it leaves them.
///
/// Two more questions are answered from the batch's own record (issue #5849): [`MoveFs::listed`] and
/// [`MoveFs::listed_seen`] for a plain ASCII `.xmp` name in a folder listed whole are answered from the exact
/// spellings kept in `spelled` (updated by `rename_no_replace`, `copy_no_replace`, `remove_file` and `respell`),
/// and [`MoveFs::respell`] skips the listing that checks the new spelling in a folder where one respelling was
/// already seen to take in one rename. A folder where a respelling failed has its exact spellings dropped.
/// [`MoveFs::stem_sibling`] is answered the same way for a folder listed whole whose names are all ASCII: from the
/// photo names of that listing, kept in `photos` as files leave and arrive (a name found only in another case drops
/// the folder's photo names, as for `spelled`), so a batch asks the disk for no photo beside a stem sidecar.
pub(super) struct ListedSources<'a> {
    inner: &'a dyn MoveFs,
    /// folder → the `.xmp` names in it, lower-cased.
    pub(super) folders: std::cell::RefCell<HashMap<PathBuf, HashSet<String>>>,
    /// The same folders → their `.xmp` names spelled exactly, kept as files leave and arrive: they answer
    /// [`MoveFs::listed`] for an uppercase sidecar name without reading the folder again (issue #5849).
    spelled: std::cell::RefCell<HashMap<PathBuf, HashSet<String>>>,
    /// The same folders → their photo names (by extension), spelled exactly and grouped by stem, kept as files leave
    /// and arrive: they answer [`MoveFs::stem_sibling`] without reading the folder again (issue #5849).
    photos: std::cell::RefCell<HashMap<PathBuf, HashMap<String, HashSet<String>>>>,
    /// Folder → whether a respelling there was seen to take in one rename (`true`: the volume changes case in place,
    /// so later ones there skip the listing that checks it) or seen to need two (`false`) (issue #5849).
    respells_in_place: std::cell::RefCell<HashMap<PathBuf, bool>>,
}

impl<'a> ListedSources<'a> {
    pub(super) fn new(inner: &'a dyn MoveFs, moves: &[(String, String)]) -> Self {
        Self::with_budget(inner, moves, LIST_ENTRIES_AT_MOST)
    }

    /// As [`Self::new`], with at most `budget` directory entries listed over all folders.
    pub(super) fn with_budget(inner: &'a dyn MoveFs, moves: &[(String, String)], mut budget: usize) -> Self {
        // No directory lookups for batches too small to use a listing.
        let unaliased = std::cell::LazyCell::new(|| unaliased_folders(moves));
        let mut leaving: HashMap<&Path, usize> = HashMap::new();
        for (from, _) in moves {
            if let Some(dir) = Path::new(from).parent().filter(|d| !d.as_os_str().is_empty()) {
                *leaving.entry(dir).or_default() += 1;
            }
        }
        let (mut folders, mut spelled, mut photos) = (HashMap::new(), HashMap::new(), HashMap::new());
        for (dir, n) in leaving {
            if n < LIST_FOLDER_AT || !unaliased.contains(dir) {
                continue;
            }
            let Some(names) = inner.list_dir(dir, budget) else { continue };
            // (an override that lists more than the budget it was given breaks the contract: not trusted)
            let Some(left) = budget.checked_sub(names.len()) else { continue };
            budget = left;
            // (any name that is no ASCII text: the listing can't say what another name's other case is)
            let exact: Option<HashSet<String>> = names
                .iter()
                .map(|n| n.to_str().filter(|n| n.is_ascii()).map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .map(|v| v.into_iter().filter(|n| n.to_ascii_lowercase().ends_with(".xmp")).collect());
            if let Some(exact) = exact {
                let mut by_stem: HashMap<String, HashSet<String>> = HashMap::new();
                for name in names.iter().filter_map(|n| n.to_str()) {
                    if let Some((stem, name)) = Self::photo_name(name) {
                        by_stem.entry(stem).or_default().insert(name);
                    }
                }
                photos.insert(dir.to_path_buf(), by_stem);
                folders.insert(dir.to_path_buf(), exact.iter().map(|n| n.to_ascii_lowercase()).collect());
                spelled.insert(dir.to_path_buf(), exact);
            }
        }
        ListedSources {
            inner,
            folders: std::cell::RefCell::new(folders),
            spelled: std::cell::RefCell::new(spelled),
            photos: std::cell::RefCell::new(photos),
            respells_in_place: std::cell::RefCell::new(HashMap::new()),
        }
    }

    /// A shared packet is safe to leave only if another photo stays beside it.
    pub(super) fn staying_photo(&self, path: &Path, leaving: &HashSet<&Path>) -> bool {
        let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else { return false };
        let stays = |name: &Path| {
            let photo = dir.join(name);
            photo != path && !leaving.contains(photo.as_path()) && self.inner.is_file(&photo)
        };
        if let Some(photos) = self.photos.borrow().get(dir) {
            return photos.get(stem.to_string_lossy().as_ref()).is_some_and(|names| names.iter().any(|n| stays(Path::new(n))));
        }
        let folder = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        self.inner.list_dir(folder, crate::walk::MAX_ENTRIES).is_some_and(|names| {
            names.iter().any(|n| {
                let name = Path::new(n);
                name.file_stem() == Some(stem) && crate::import::is_supported(name) && stays(name)
            })
        })
    }

    /// The stem and name of a photo (by extension), as [`crate::import_move::sibling_photo`] reads them.
    fn photo_name(name: &str) -> Option<(String, String)> {
        let path = Path::new(name);
        crate::import::is_supported(path).then(|| (path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), name.to_string()))
    }

    /// A file left `p`: its name leaves its folder's photo names. When the folder has the name only in another case,
    /// the entry left under an alias: as in [`Self::left`], with `one_entry` every spelling of the name goes,
    /// otherwise the folder's photo names are dropped and the folder is read again.
    fn photo_left(&self, p: &Path, one_entry: bool) {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else { return };
        let mut photos = self.photos.borrow_mut();
        let Some(by_stem) = photos.get_mut(dir) else { return };
        let Some((stem, name)) = Self::photo_name(name) else {
            return;
        };
        if let Some(names) = by_stem.get_mut(&stem)
            && names.remove(&name)
        {
            if names.is_empty() {
                by_stem.remove(&stem);
            }
            return;
        }
        let alias = |n: &String| n.eq_ignore_ascii_case(&name);
        if !by_stem.values().any(|names| names.iter().any(alias)) {
            return;
        }
        if one_entry {
            by_stem.values_mut().for_each(|names| names.retain(|n| !alias(n)));
            by_stem.retain(|_, names| !names.is_empty());
        } else {
            photos.remove(dir);
        }
    }

    /// A file arrived at `p`: a photo joins its folder's photo names.
    fn photo_arrived(&self, p: &Path) {
        let Some(dir) = p.parent() else { return };
        let mut photos = self.photos.borrow_mut();
        let Some(by_stem) = photos.get_mut(dir) else { return };
        match p.file_name().and_then(|n| n.to_str()).filter(|n| n.is_ascii()) {
            Some(name) => {
                if let Some((stem, name)) = Self::photo_name(name) {
                    by_stem.entry(stem).or_default().insert(name);
                }
            }
            None => {
                photos.remove(dir);
            }
        }
    }

    /// `p`'s folder and name when the listing can answer for it: a plain ASCII sidecar name in a folder listed whole.
    fn listed_name<'p>(&self, p: &'p Path) -> Option<(PathBuf, &'p str)> {
        let (dir, name) = (p.parent()?, p.file_name()?.to_str()?);
        (self.spelled.borrow().contains_key(dir)
            && p.to_str().is_some_and(|s| s.ends_with(name))
            && name.is_ascii()
            && name.len() > ".xmp".len()
            && name.to_ascii_lowercase().ends_with(".xmp")
            && crate::sync::plain_name(name)
            && !crate::sync::asks_the_disk(name))
        .then(|| (dir.to_path_buf(), name))
    }

    /// A file left `p`: its `.xmp` name leaves its folder's spellings. When the folder has the name only in another
    /// case, the entry left under an alias and which spelling it had isn't known: with `one_entry` (a respelling,
    /// where both names were one entry, so the volume folds case) every spelling of the name goes; otherwise the
    /// folder's spellings are dropped, and its names are read from the folder again.
    fn left(&self, p: &Path, one_entry: bool) {
        let Some((dir, name)) = self.listed_name(p) else { return };
        let mut spelled = self.spelled.borrow_mut();
        let Some(names) = spelled.get_mut(&dir) else { return };
        if names.remove(name) || !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return;
        }
        if one_entry {
            names.retain(|n| !n.eq_ignore_ascii_case(name));
        } else {
            spelled.remove(&dir);
        }
    }

    /// Whether the listing shows `p`, a sidecar name, is not there.
    fn surely_absent(&self, p: &Path) -> bool {
        let folders = self.folders.borrow();
        let (Some(xmp), Some(name)) = (p.parent().and_then(|d| folders.get(d)), p.file_name().and_then(|n| n.to_str())) else { return false };
        p.to_str().is_some_and(|s| s.ends_with(name))
            && name.len() > ".xmp".len()
            && name.to_ascii_lowercase().ends_with(".xmp")
            && crate::sync::plain_name(name)
            && !crate::sync::asks_the_disk(name)
            && !xmp.contains(&name.to_ascii_lowercase())
    }

    /// A file arrived at `p`: a `.xmp` joins its folder's names (one that leaves changes nothing:
    /// a name listed that is gone is asked about, and found missing, as before).
    fn arrived(&self, p: &Path) {
        let Some(dir) = p.parent() else { return };
        let mut folders = self.folders.borrow_mut();
        let Some(xmp) = folders.get_mut(dir) else { return };
        match p.file_name().and_then(|n| n.to_str()).filter(|n| n.is_ascii()) {
            Some(name) if name.to_ascii_lowercase().ends_with(".xmp") => {
                xmp.insert(name.to_ascii_lowercase());
                if let Some(names) = self.spelled.borrow_mut().get_mut(dir) {
                    names.insert(name.to_string());
                }
            }
            Some(_) => {}
            None => {
                folders.remove(dir);
                self.spelled.borrow_mut().remove(dir);
            }
        }
    }
}

impl MoveFs for ListedSources<'_> {
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        !self.surely_absent(p) && self.inner.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.inner.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let moved = self.inner.rename_no_replace(a, b);
        if moved.is_ok() {
            self.left(a, false);
            self.photo_left(a, false);
            self.arrived(b);
            self.photo_arrived(b);
        }
        moved
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        // (the check reads the folder itself, never the listing: it asks what the host did)
        let dir = b.parent().filter(|d| a.parent() == Some(*d)).map(Path::to_path_buf);
        let seen = dir.as_ref().and_then(|d| self.respells_in_place.borrow().get(d).copied());
        let moved = match (seen, dir) {
            (Some(true), _) => self.inner.respell_unchecked(a, b),
            (Some(false), _) | (None, None) => respell_checked(self.inner, a, b).map(|_| ()),
            // (one rename counts as taking only when the folder was seen not to list `b` before and to list it
            // after: a destination already spelled so, or a folder that couldn't be read, says nothing about the volume)
            (None, Some(d)) => {
                let b_was_absent = self.inner.listed_seen(b) == Some(false);
                respell_checked(self.inner, a, b).map(|after| {
                    if let Some(in_place) = after.filter(|took| b_was_absent || !took) {
                        self.respells_in_place.borrow_mut().insert(d, in_place);
                    }
                })
            }
        };
        if moved.is_ok() {
            self.left(a, true);
            self.photo_left(a, true);
            self.arrived(b);
            self.photo_arrived(b);
        } else if let Some(dir) = a.parent() {
            // (a respelling that failed part-way may have left the file under a temporary name: what the folder
            // holds isn't known any more, so its exact spellings are read from the disk again)
            self.spelled.borrow_mut().remove(dir);
            self.photos.borrow_mut().remove(dir);
        }
        moved
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let copied = self.inner.copy_no_replace(a, b);
        if copied.is_ok() {
            self.arrived(b);
            self.photo_arrived(b);
        }
        copied
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        let removed = self.inner.remove_file(p);
        if removed.is_ok() {
            self.left(p, false);
            self.photo_left(p, false);
        }
        removed
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        // (a folder listed whole: its photo names answer, found or not, as `sibling_photo` reads them: by exact stem)
        let photos = self.photos.borrow();
        match (sidecar.parent().and_then(|d| photos.get(d)), sidecar.file_stem()) {
            (Some(by_stem), Some(stem)) => by_stem.get(stem.to_string_lossy().as_ref()).and_then(|names| names.iter().min().cloned()),
            _ => self.inner.stem_sibling(sidecar),
        }
    }
    fn listed(&self, p: &Path) -> bool {
        match self.listed_name(p) {
            Some((dir, name)) => self.spelled.borrow().get(&dir).is_some_and(|names| names.contains(name)),
            None => self.inner.listed(p),
        }
    }
    fn listed_seen(&self, p: &Path) -> Option<bool> {
        match self.listed_name(p) {
            Some((dir, name)) => Some(self.spelled.borrow().get(&dir).is_some_and(|names| names.contains(name))),
            None => self.inner.listed_seen(p),
        }
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        self.inner.list_dir(dir, budget)
    }
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        self.inner.packet_version(path)
    }
}

/// Move `a` to `b` on another volume: copy (never replacing), compare the copy with the original
/// byte for byte, and only then remove the original. A copy that doesn't match is removed.
fn move_across_volumes(fs: &RealFs, a: &Path, b: &Path) -> std::io::Result<()> {
    fs.copy_no_replace(a, b)?;
    if !same_contents(a, b).unwrap_or(false) {
        let _ = std::fs::remove_file(b);
        return Err(std::io::Error::other(format!("the copy at {} did not match the original; the original was kept", b.display())));
    }
    if let Err(e) = sync_parent(b) {
        let _ = std::fs::remove_file(b);
        return Err(e);
    }
    std::fs::remove_file(a).inspect_err(|_| {
        // the original stays: drop the copy so the file isn't in two places
        let _ = std::fs::remove_file(b);
    })
}

/// Move the folder `a` to `b` (which must not exist) on another volume, where a rename can't: the
/// folder is built under a hidden name beside `b`, each file copied with
/// [`MoveFs::copy_no_replace`] and compared with its original byte for byte, and it takes `b`'s
/// name only once complete. Anything that fails before that removes the partial copy and keeps `a`
/// as it was. The originals are not removed here: the caller removes them with
/// [`Copied::remove_originals`] once the move is final (the photos point at `b`), or takes the
/// copy back with [`Copied::remove_copies`]. A link or other special file inside `a` is refused: a
/// link's target isn't the folder's to move, and copying it would turn it into a plain file.
pub(crate) fn move_folder_across_volumes(a: &Path, b: &Path) -> std::io::Result<Copied> {
    let name = b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // a free name: one left by a move the share cut off (it couldn't be removed then) doesn't
    // block the next
    let mut partial = None;
    for k in 0..1000u32 {
        let candidate = b.with_file_name(format!(".{name}.lc-partial-{}-{k}", std::process::id()));
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                partial = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let partial = partial.ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", b.display())))?;
    let mut copied = Copied::default();
    let placed = copy_tree(&RealFs, a, &partial, &mut copied).and_then(|()| {
        if b.exists() {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        std::fs::rename(&partial, b)
    });
    if let Err(e) = placed {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(e);
    }
    // the copies were checked under the hidden name, which is `b` now
    for (_, copy) in copied.files.iter_mut().chain(copied.dirs.iter_mut()) {
        if let Ok(rel) = copy.path.strip_prefix(&partial) {
            copy.path = b.join(rel);
        }
    }
    copied.dirs.push((Checked { path: a.to_path_buf(), stamp: None }, Checked { path: b.to_path_buf(), stamp: None }));
    Ok(copied)
}

/// What a file was when it was checked, to tell later whether it is still that file with those
/// contents: its identity where the system has one, its size and its modification time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    id: Option<(u64, u64)>,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl Stamp {
    fn of(p: &Path) -> std::io::Result<Stamp> {
        let m = std::fs::symlink_metadata(p)?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((m.dev(), m.ino()))
        };
        #[cfg(not(unix))]
        let id = None;
        Ok(Stamp { id, len: m.len(), modified: m.modified().ok() })
    }
}

/// A path [`copy_tree`] checked; files carry their [`Stamp`] at the check, folders none.
#[derive(Debug)]
pub(crate) struct Checked {
    path: PathBuf,
    stamp: Option<Stamp>,
}

/// What [`move_folder_across_volumes`] copied and checked, as (original, copy): the files, and the
/// folders, each after the folders inside it (the moved folder itself last).
#[derive(Default, Debug)]
pub(crate) struct Copied {
    files: Vec<(Checked, Checked)>,
    dirs: Vec<(Checked, Checked)>,
}

impl Copied {
    /// The move is final: remove the originals, each only while it is still the file that was
    /// checked (one changed or replaced since stays), then their folders, each only when empty (a
    /// file that arrived after its folder was copied keeps its folder). The first error, after
    /// trying everything.
    pub(crate) fn remove_originals(&self) -> std::io::Result<()> {
        remove_checked(self.files.iter().map(|(o, _)| o), self.dirs.iter().map(|(o, _)| o))
    }

    /// The move is taken back while the originals are all still in place: remove the copies the
    /// same way (one changed since stays, with its folder).
    pub(crate) fn remove_copies(&self) -> std::io::Result<()> {
        remove_checked(self.files.iter().map(|(_, c)| c), self.dirs.iter().map(|(_, c)| c))
    }
}

/// Copies and originals that are both on disk after a step the catalog took only in part, carried by the undo or redo
/// step that can settle them. Only a step that ends with every photo back at the originals removes the copies; one
/// that goes the other way hands them on to its opposite.
#[derive(Clone, Debug)]
pub(crate) struct KeptCopies {
    copied: std::sync::Arc<Copied>,
    /// The step carrying this ends with every photo at the originals.
    to_originals: bool,
}

impl KeptCopies {
    pub(crate) fn new(copied: Copied) -> KeptCopies {
        KeptCopies { copied: std::sync::Arc::new(copied), to_originals: true }
    }

    /// What the opposite step carries.
    pub(crate) fn turned(self) -> KeptCopies {
        KeptCopies { to_originals: !self.to_originals, ..self }
    }

    /// The catalog took the step: remove the copies when no photo points at them any more, else what the opposite
    /// step carries.
    pub(crate) fn step_taken(self) -> Option<KeptCopies> {
        if !self.to_originals {
            return Some(self.turned());
        }
        if let Err(e) = self.copied.remove_copies() {
            log::warn!("the folder copied to another drive was taken back, but some of the copy was kept: {e}");
        }
        None
    }
}

/// Copy what the folder `a` holds into the existing, empty folder `b`, each file checked byte for
/// byte and recorded in `copied`; a link or other special file is refused.
fn copy_tree(fs: &RealFs, a: &Path, b: &Path, copied: &mut Copied) -> std::io::Result<()> {
    for entry in std::fs::read_dir(a)? {
        let entry = entry?;
        let (from, to) = (entry.path(), b.join(entry.file_name()));
        // the entry itself, not what a link points at
        let kind = entry.file_type()?;
        if kind.is_dir() {
            std::fs::create_dir(&to)?;
            copy_tree(fs, &from, &to, copied)?;
            copied.dirs.push((Checked { path: from, stamp: None }, Checked { path: to, stamp: None }));
        } else if kind.is_file() {
            // taken before the copy: a change while it is copied or compared shows as another stamp
            let original = Stamp::of(&from)?;
            fs.copy_no_replace(&from, &to)?;
            if !same_contents(&from, &to)? {
                return Err(std::io::Error::other(format!("the copy at {} did not match the original; the original was kept", to.display())));
            }
            let copy = Stamp::of(&to)?;
            copied.files.push((Checked { path: from, stamp: Some(original) }, Checked { path: to, stamp: Some(copy) }));
        } else {
            return Err(std::io::Error::other(format!(
                "{} is a link or special file, which can't be moved to another drive: move or remove it first",
                from.display()
            )));
        }
    }
    Ok(())
}

/// Remove `files`, then `dirs` when empty. A file is first moved aside to a hidden name, so no
/// one can put another file under its name in the meantime, and removed only when it is still the
/// one checked; otherwise it gets its name back.
fn remove_checked<'a>(files: impl Iterator<Item = &'a Checked>, dirs: impl Iterator<Item = &'a Checked>) -> std::io::Result<()> {
    let mut first = Ok(());
    for f in files {
        if let Err(e) = remove_if_unchanged(f) {
            first = first.and(Err(e));
        }
    }
    for d in dirs {
        if let Err(e) = std::fs::remove_dir(&d.path) {
            first = first.and(Err(std::io::Error::new(e.kind(), format!("{}: {e}", d.path.display()))));
        }
    }
    first
}

fn remove_if_unchanged(f: &Checked) -> std::io::Result<()> {
    let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let aside = (0..1000u32)
        .map(|k| f.path.with_file_name(format!(".{name}.lc-remove-{}-{k}", std::process::id())))
        .find(|p| !RealFs.exists(p))
        .ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", f.path.display())))?;
    RealFs.rename_no_replace(&f.path, &aside)?;
    if f.stamp.is_some() && Stamp::of(&aside).ok() == f.stamp {
        // (a share that drops now leaves the file under the hidden name: it gets its own name back)
        return std::fs::remove_file(&aside).map_err(|e| match RealFs.rename_no_replace(&aside, &f.path) {
            Ok(()) => std::io::Error::new(e.kind(), format!("{}: {e}", f.path.display())),
            Err(e2) => std::io::Error::other(format!(
                "{}: {e}; it could not be given its name back either ({e2}): it is now {}",
                f.path.display(),
                aside.display()
            )),
        });
    }
    let kept = format!("{} changed after it was copied and checked, so it was kept", f.path.display());
    Err(match RealFs.rename_no_replace(&aside, &f.path) {
        Ok(()) => std::io::Error::other(kept),
        Err(e) => std::io::Error::other(format!("{kept} as {} ({e})", aside.display())),
    })
}

/// Makes the new name `b` durable before the original goes, so a power cut never leaves the file
/// under neither name. A folder that can't be synced (a file system without it, or one we may
/// write to but not read) leaves nothing more to do.
#[cfg(unix)]
fn sync_parent(b: &Path) -> std::io::Result<()> {
    use rustix::io::Errno;
    let dir = b.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let cannot = [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOTTY, Errno::NOSYS, Errno::ACCESS];
    match std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        Err(e) if !cannot.iter().any(|n| e.raw_os_error() == Some(n.raw_os_error())) => Err(e),
        _ => Ok(()),
    }
}

/// Windows can't open a folder to sync it (NTFS journals the new name), and the web has none.
#[cfg(not(unix))]
fn sync_parent(_b: &Path) -> std::io::Result<()> {
    Ok(())
}

pub(super) use crate::import_move::same_bytes as same_contents;

/// `from` → `to` differs only in letter case and `to` is that very file (a case-insensitive
/// volume): the host can change the spelling in one rename.
pub(super) fn is_respelling(fs: &dyn MoveFs, from: &Path, to: &Path) -> bool {
    from != to && folded_path(&from.to_string_lossy()) == folded_path(&to.to_string_lossy()) && fs.exists(to) && fs.same_file(from, to)
}

/// Windows accepts both separators; spelling differences must not hide file identity.
pub(super) fn folded_path(path: &str) -> String {
    if cfg!(windows) { path.replace('\\', "/").to_lowercase() } else { path.to_lowercase() }
}

/// `a` and `b` can only be one directory entry: on unix, a plain file (no link) with a single hard
/// link. No listing is needed to tell it from two entries, so a folder that can't be listed (or a
/// large one) costs nothing.
#[cfg(unix)]
fn one_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let plain = |p: &Path| std::fs::symlink_metadata(p).ok().filter(|m| m.is_file());
    matches!((plain(a), plain(b)), (Some(ma), Some(_)) if ma.nlink() == 1)
}

#[cfg(not(unix))]
fn one_entry(_a: &Path, _b: &Path) -> bool {
    false
}

/// `a` and `b` are one plain file on disk that has no other hard link, so they can only be one directory entry. Asked
/// where the folder can't be listed: it needs only the file itself.
fn one_unlinked_file(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    plain(a) && plain(b) && same_id(a, b) && !lightcraft_catalog::safe_file::has_multiple_links(a)
}

/// `a` and `b` have one file id. Only the full 128-bit id counts: on ReFS two files can share the shorter one, and a
/// rename would then replace another photo. Where the drive gives no full id, they are two files.
#[cfg(windows)]
fn same_id(a: &Path, b: &Path) -> bool {
    use lightcraft_catalog::safe_file::open_full_file_id;
    let (Ok(a), Ok(b)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    open_full_file_id(&a).is_some_and(|id| open_full_file_id(&b) == Some(id))
}

#[cfg(not(windows))]
fn same_id(a: &Path, b: &Path) -> bool {
    lightcraft_catalog::safe_file::same_file_identity(a, b) == Some(true)
}

/// The folder lists entries spelled exactly like `a` and like `b`: two entries, not one respelled.
/// The folder is read once. When it can't be listed: `true`, so nothing is respelled blindly, unless the file itself
/// shows that it is one entry ([`one_unlinked_file`]).
fn both_listed(fs: &dyn MoveFs, a: &Path, b: &Path) -> bool {
    let (Some(dir), Some(_), Some(_)) = (a.parent(), a.file_name(), b.file_name()) else { return true };
    if b.parent() != Some(dir) {
        return fs.listed(a) && fs.listed(b);
    }
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    two_entries(std::fs::read_dir(dir), a, b)
}

/// [`both_listed`] with what listing the folder of `a` and `b` gave.
pub(super) fn two_entries(listing: std::io::Result<std::fs::ReadDir>, a: &Path, b: &Path) -> bool {
    let Ok(entries) = listing else { return !one_unlinked_file(a, b) };
    let (name_a, name_b) = (a.file_name().unwrap_or_default(), b.file_name().unwrap_or_default());
    let (mut listed_a, mut listed_b) = (false, false);
    for e in entries.flatten() {
        let name = e.file_name();
        listed_a |= name == name_a;
        listed_b |= name == name_b;
        if listed_a && listed_b {
            return true;
        }
    }
    false
}

/// Whether `p`'s folder lists an entry spelled exactly like it; `None` when the folder can't be read.
fn read_listed(p: &Path) -> Option<bool> {
    let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return None };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    Some(std::fs::read_dir(dir).ok()?.flatten().any(|e| e.file_name() == name))
}

/// Respell `a` as `b` with [`MoveFs::respell_unchecked`], then check that the folder lists `b`: some hosts (Linux on
/// a FAT or exFAT volume) answer "done" and keep the old spelling when both names are one entry, and then it
/// changes in two steps. What the check saw: `Some(true)` the folder lists `b`, `Some(false)` it didn't (and the
/// change took two steps), `None` the folder couldn't be read (the rename is trusted, as before).
fn respell_checked(fs: &dyn MoveFs, a: &Path, b: &Path) -> std::io::Result<Option<bool>> {
    fs.respell_unchecked(a, b)?;
    match fs.listed_seen(b) {
        Some(false) => respell_through_temp(fs, a, b).map(|()| Some(false)),
        seen => Ok(seen),
    }
}

/// Changes `a` to `b` (one entry under two spellings) by way of a free temporary name beside it,
/// so each step is a real rename. When the second step fails, the file is put back under `a`; if
/// that fails too, the error names where the file is. The temporary name keeps only the first 64 bytes of `a`'s, so
/// a name near the length limit still has room for the hop (#5847), and a file stranded by a stop between the two
/// steps can still be told by its name. Each name is numbered from
/// one counter for the process, so two hops at once in this process never try the same one (a volume without an exclusive rename
/// would let the second replace the first); a name something else takes between the look and the rename is passed
/// over for the next one only where the no-replace rename reports the collision (`AlreadyExists`). On a volume
/// whose no-replace rename falls back to a plain rename, a file created after the look can still be replaced.
fn respell_through_temp(fs: &dyn MoveFs, a: &Path, b: &Path) -> std::io::Result<()> {
    static TEMP_NAMES: AtomicU64 = AtomicU64::new(0);
    let name = a.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let kept = name.char_indices().map(|(i, c)| i + c.len_utf8()).take_while(|&end| end <= 64).last().unwrap_or(0);
    let hint = name.get(..kept).unwrap_or_default();
    let numbered = |_| a.with_file_name(format!(".lc-respell-{}-{}-{hint}", std::process::id(), TEMP_NAMES.fetch_add(1, Ordering::Relaxed)));
    let mut free = (0..1000u32).map(numbered).filter(|p| !fs.exists(p));
    let temp = loop {
        let Some(temp) = free.next() else {
            return Err(std::io::Error::other(format!("no free temporary name beside {}", a.display())));
        };
        match fs.rename_no_replace(a, &temp) {
            Ok(()) => break temp,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    match fs.rename_no_replace(&temp, b) {
        Ok(()) => Ok(()),
        Err(e) => match fs.rename_no_replace(&temp, a) {
            Ok(()) => Err(e),
            Err(back) => Err(std::io::Error::other(format!(
                "could not rename {} to {} ({e}); it is left at {} ({back})",
                a.display(),
                b.display(),
                temp.display()
            ))),
        },
    }
}

/// A temporary hop could strand an original or XMP under an untracked
/// third name after a second failure. Use one host rename for a respelling.
pub(super) fn move_one(fs: &dyn MoveFs, a: &Path, b: &Path) -> std::io::Result<()> {
    if is_respelling(fs, a, b) { fs.respell(a, b) } else { fs.rename_no_replace(a, b) }
}

#[cfg(test)]
mod folder_move_tests {
    use super::{Copied, RealFs, copy_tree, move_folder_across_volumes};

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lightcraft-folder-move-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The names in `dir`, hidden ones too, sorted.
    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    /// A hidden partial copy a cut-off move couldn't remove doesn't block moving the folder again.
    #[test]
    fn a_leftover_partial_copy_does_not_block_a_retry() {
        let dir = scratch("leftover");
        let (a, b) = (dir.join("trip"), dir.join("dest/trip"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        let leftover = b.with_file_name(format!(".trip.lc-partial-{}-0", std::process::id()));
        std::fs::create_dir(&leftover).unwrap();
        let r = move_folder_across_volumes(&a, &b).and_then(|c| c.remove_originals());
        let (arrived, gone) = (std::fs::read(b.join("a.jpg")).ok(), !a.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        r.unwrap();
        assert_eq!(arrived.as_deref(), Some(&b"A"[..]));
        assert!(gone);
    }

    /// The originals stay until the move is final, so a move taken back (the catalog refused it)
    /// only has to remove the copy: the folder is as it was and nothing is left at `b`.
    #[test]
    fn a_move_taken_back_removes_the_copy_and_keeps_every_original() {
        let dir = scratch("revert");
        let (a, b) = (dir.join("trip"), dir.join("dest/trip"));
        std::fs::create_dir_all(a.join("day 2")).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        std::fs::write(a.join("day 2/b.jpg"), b"B").unwrap();
        let copied = move_folder_across_volumes(&a, &b);
        let kept_meanwhile = std::fs::read(a.join("day 2/b.jpg")).ok();
        let back = copied.as_ref().map(Copied::remove_copies);
        let (a_after, b_gone, dest_left) =
            ((std::fs::read(a.join("a.jpg")).ok(), std::fs::read(a.join("day 2/b.jpg")).ok()), !b.exists(), names(&dir.join("dest")));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(copied.is_ok() && matches!(back, Ok(Ok(()))), "{copied:?} {back:?}");
        assert_eq!(kept_meanwhile.as_deref(), Some(&b"B"[..]), "the originals stay until the move is final");
        assert_eq!(a_after, (Some(b"A".to_vec()), Some(b"B".to_vec())));
        assert!(b_gone && dest_left.is_empty(), "nothing left at the destination: {dest_left:?}");
    }

    /// A file that arrives in the folder after it was copied was never checked: it stays, with
    /// its folder, while what was copied is removed.
    #[test]
    fn a_file_added_after_the_copy_is_kept() {
        let dir = scratch("added");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(a.join("day 2")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        std::fs::write(a.join("day 2/b.jpg"), b"B").unwrap();
        let mut copied = Copied::default();
        copy_tree(&RealFs, &a, &b, &mut copied).unwrap();
        std::fs::write(a.join("day 2/new.jpg"), b"new").unwrap();
        let r = copied.remove_originals();
        let (new, a_left, b_left) = (std::fs::read(a.join("day 2/new.jpg")).ok(), a.join("a.jpg").exists(), a.join("day 2/b.jpg").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(r.is_err(), "the folder holding the new file is not removed");
        assert_eq!(new.as_deref(), Some(&b"new"[..]), "the new file is kept");
        assert!(!a_left && !b_left, "the copied files are removed");
    }

    /// Copies `a`'s files into a new folder beside it and returns what was checked.
    fn copied_from(a: &std::path::Path) -> Copied {
        let b = a.with_file_name("copy");
        std::fs::create_dir_all(&b).unwrap();
        let mut copied = Copied::default();
        copy_tree(&RealFs, a, &b, &mut copied).unwrap();
        copied
    }

    /// An original another program edited after it was copied and checked holds what the copy
    /// doesn't: it is kept under its own name, the unchanged one is removed, and nothing is left
    /// under a temporary name.
    #[test]
    fn an_original_changed_after_the_check_is_kept() {
        use std::io::Write as _;
        let dir = scratch("changed");
        let a = dir.join("trip");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("a.xmp"), b"old").unwrap();
        std::fs::write(a.join("c.jpg"), b"C").unwrap();
        let copied = copied_from(&a);
        std::fs::OpenOptions::new().append(true).open(a.join("a.xmp")).unwrap().write_all(b" + new").unwrap();
        let r = copied.remove_originals();
        let (left, xmp) = (names(&a), std::fs::read(a.join("a.xmp")).ok());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(r.is_err(), "says some of the original was kept");
        assert_eq!(xmp.as_deref(), Some(&b"old + new"[..]), "the edited original is kept");
        assert_eq!(left, ["a.xmp"], "the unchanged original is removed, nothing hidden is left");
    }

    /// An original replaced by another file under the same name (saved to a temporary name and
    /// renamed over it, as editors save), even one of the same size and time, is not the file that
    /// was checked: the replacement is kept.
    #[cfg(unix)]
    #[test]
    fn an_original_replaced_after_the_check_is_kept() {
        let dir = scratch("replaced");
        let a = dir.join("trip");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("b.xmp"), b"old").unwrap();
        let copied = copied_from(&a);
        let modified = std::fs::metadata(a.join("b.xmp")).unwrap().modified().unwrap();
        std::fs::write(a.join("b.xmp.tmp"), b"new").unwrap();
        std::fs::File::options().write(true).open(a.join("b.xmp.tmp")).unwrap().set_modified(modified).unwrap();
        std::fs::rename(a.join("b.xmp.tmp"), a.join("b.xmp")).unwrap();
        let r = copied.remove_originals();
        let (left, xmp) = (names(&a), std::fs::read(a.join("b.xmp")).ok());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(r.is_err(), "says some of the original was kept");
        assert_eq!(xmp.as_deref(), Some(&b"new"[..]), "the replacement is kept");
        assert_eq!(left, ["b.xmp"], "nothing hidden is left");
    }
}

#[cfg(all(test, unix))]
mod open_regular_tests {
    use super::{MoveFs, RealFs, open_regular, respell_through_temp, same_contents};
    use std::path::{Path, PathBuf};

    #[test]
    fn packet_refuses_fifo_without_a_writer() -> std::io::Result<()> {
        check_fifo("packet", |path, _| RealFs.packet_version(path).is_err())
    }

    #[test]
    fn copy_refuses_fifo_swapped_in_after_check() -> std::io::Result<()> {
        check_fifo("copy", |path, regular| open_regular(path, &regular.metadata().unwrap()).is_err())
    }

    #[test]
    fn verification_never_equates_a_fifo_with_an_empty_file() -> std::io::Result<()> {
        check_fifo("compare", |path, regular| same_contents(regular, path).is_err())
    }

    #[test]
    fn import_refuses_fifo_and_cleans_up_the_partial_copy() -> std::io::Result<()> {
        check_fifo("import", |path, regular| {
            let dst = regular.with_extension("copy");
            crate::import_move::copy_verified(path, &dst, None).is_err() && !dst.exists()
        })
    }

    fn check_fifo(tag: &str, refused: fn(&std::path::Path, &std::path::Path) -> bool) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("lc-{tag}-fifo-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let fifo = dir.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status()?.success());
        let path = dir.join("link");
        std::os::unix::fs::symlink(&fifo, &path)?;
        let regular = dir.join("empty");
        std::fs::write(&regular, [])?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(refused(&path, &regular));
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(5));
        if result.is_err() {
            let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
        }
        std::fs::remove_dir_all(dir)?;
        assert!(matches!(result, Ok(true)), "FIFO should be refused without waiting: {result:?}");
        Ok(())
    }

    #[test]
    fn a_copy_keeps_the_original_s_permissions() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        /// The scratch folder goes away with the test, also when it fails.
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("lc-copy-mode-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let guard = Scratch(dir);
        let (a, b) = (guard.0.join("a.raw"), guard.0.join("b.raw"));
        std::fs::write(&a, b"photo")?;
        // (a mode no usual umask gives a new file)
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o604))?;
        RealFs.copy_no_replace(&a, &b)?;
        let mode = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777);
        let (from, to) = (mode(&a)?, mode(&b)?);
        assert_eq!(to, from, "the copy is no more open than the original");
        Ok(())
    }

    #[test]
    fn a_link_swapped_in_after_the_check_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("lightcraft-open-regular-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, other, link) = (dir.join("a.xmp"), dir.join("secret"), dir.join("link.xmp"));
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(&other, b"secret").unwrap();
        let checked = std::fs::symlink_metadata(&file).unwrap();
        assert!(open_regular(&file, &checked).is_ok());
        // the name now holds a link to another file: the handle is not the one checked
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        std::fs::rename(&link, &file).unwrap();
        assert!(open_regular(&file, &checked).is_err(), "the link's target must not be opened");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_new_spelling_reaches_the_folder_and_no_temporary_name_stays() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-respell-temp-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let (a, b) = (dir.join("IMG_1.JPG"), dir.join("img_1.jpg"));
        std::fs::write(&a, b"photo")?;
        let done = respell_through_temp(&RealFs, &a, &b);
        let mut names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        let kept = std::fs::read(&b);
        std::fs::remove_dir_all(&dir)?;
        done?;
        assert_eq!(names, ["img_1.jpg"]);
        assert_eq!(kept?, b"photo");
        Ok(())
    }

    /// A name of 240 characters, well inside the 255-byte limit, still changes case through the temporary name:
    /// the hop's name keeps no more than 64 bytes of the source name (#5847).
    #[test]
    fn a_long_name_changes_case_through_the_temporary_name() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-respell-long-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let stem = "a".repeat(236);
        let (a, b) = (dir.join(format!("{stem}.JPG")), dir.join(format!("{stem}.jpg")));
        std::fs::write(&a, b"photo")?;
        let done = respell_through_temp(&RealFs, &a, &b);
        let names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let kept = std::fs::read(&b);
        std::fs::remove_dir_all(&dir)?;
        done?;
        assert_eq!(names, [format!("{stem}.jpg")]);
        assert_eq!(kept?, b"photo");
        Ok(())
    }

    /// [`RealFs`], except that the first temporary name asked about is taken by another file just after the look.
    #[derive(Default)]
    struct TakenAfterTheLook(std::cell::RefCell<Option<PathBuf>>);

    impl MoveFs for TakenAfterTheLook {
        fn exists(&self, p: &Path) -> bool {
            let mut taken = self.0.borrow_mut();
            if taken.is_none() && p.to_string_lossy().contains(".lc-respell-") && !RealFs.exists(p) {
                let _ = std::fs::write(p, b"other");
                *taken = Some(p.to_path_buf());
                return false;
            }
            RealFs.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            RealFs.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            RealFs.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.rename_no_replace(a, b)
        }
        fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.respell(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.copy_no_replace(a, b)
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            RealFs.remove_file(p)
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            RealFs.stem_sibling(sidecar)
        }
    }

    /// Given the first temporary name taken by another move between the look and the rename, when a name changes
    /// case through a temporary one, then the next name is used: the change is made and the other file is untouched.
    #[test]
    fn a_temporary_name_taken_after_the_look_is_passed_over() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-respell-taken-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let (a, b) = (dir.join("IMG_1.JPG"), dir.join("img_1.jpg"));
        std::fs::write(&a, b"photo")?;
        let fs = TakenAfterTheLook::default();
        let done = respell_through_temp(&fs, &a, &b);
        let mut names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        let taken = fs.0.borrow().clone();
        let (kept, other) = (std::fs::read(&b), taken.as_ref().map(std::fs::read));
        std::fs::remove_dir_all(&dir)?;
        done?;
        let taken_name = taken.as_ref().and_then(|t| t.file_name()).map(|n| n.to_string_lossy().to_string());
        assert_eq!(names, [taken_name.unwrap_or_default(), "img_1.jpg".to_string()]);
        assert_eq!(kept?, b"photo");
        assert_eq!(other.transpose()?, Some(b"other".to_vec()));
        Ok(())
    }

    /// [`RealFs`], except that every rename after the first fails, as if the app stopped between the two steps.
    #[derive(Default)]
    struct StopsAfterTheFirstStep(std::cell::Cell<bool>);

    impl MoveFs for StopsAfterTheFirstStep {
        fn exists(&self, p: &Path) -> bool {
            RealFs.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            RealFs.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            RealFs.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            if self.0.replace(true) {
                return Err(std::io::Error::other("stopped"));
            }
            RealFs.rename_no_replace(a, b)
        }
        fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.respell(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.copy_no_replace(a, b)
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            RealFs.remove_file(p)
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            RealFs.stem_sibling(sidecar)
        }
    }

    /// Given a stop between the two steps of a case change, the file left under the temporary name still carries the
    /// name it had, so it can be matched to the photo that is missing.
    #[test]
    fn a_file_stranded_between_the_two_steps_keeps_its_name_in_the_temporary_one() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-respell-stranded-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let (a, b) = (dir.join("IMG_1.JPG"), dir.join("img_1.jpg"));
        std::fs::write(&a, b"photo")?;
        let done = respell_through_temp(&StopsAfterTheFirstStep::default(), &a, &b);
        let names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        std::fs::remove_dir_all(&dir)?;
        assert!(done.is_err());
        assert!(matches!(names.as_slice(), [left] if left != "IMG_1.JPG" && left.contains("IMG_1.JPG")), "{names:?}");
        Ok(())
    }

    #[test]
    fn a_refused_second_step_puts_the_file_back() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-respell-back-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let (a, b) = (dir.join("IMG_1.JPG"), dir.join("taken.jpg"));
        std::fs::write(&a, b"photo")?;
        std::fs::write(&b, b"other")?;
        let done = respell_through_temp(&RealFs, &a, &b);
        let names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let kept = std::fs::read(&a);
        std::fs::remove_dir_all(&dir)?;
        assert!(done.is_err());
        assert_eq!(names.len(), 2);
        assert_eq!(kept?, b"photo");
        Ok(())
    }
}
