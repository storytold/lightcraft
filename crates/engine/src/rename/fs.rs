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
        self.copy_new(a, b, None)
    }

    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        std::fs::remove_file(p)
    }

    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        crate::import_move::sibling_photo(sidecar)
    }
}

impl RealFs {
    /// [`MoveFs::copy_no_replace`], telling `watch` how many bytes each read gave; it stops the copy with an error.
    fn copy_new(&self, a: &Path, b: &Path, watch: Option<&dyn Fn(u64) -> std::io::Result<()>>) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // Streamed in 1 MiB writes (a large raw or video is never read into memory whole, and a
        // network share isn't asked once per 8 KiB, issue #3561), into a hidden name
        // beside `b` that only takes `b`'s name once complete: a share that drops mid-copy, so
        // the partial file can't be removed either, leaves no truncated file under the photo's
        // name for a retry to take for the photo.
        // a free name: one left by a copy the share cut off (it couldn't be removed then) doesn't
        // block the next
        let partial = (0..1000u32)
            .map(|k| temporary_beside(b, "partial", k))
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
        let copied = match watch {
            None => crate::import_move::copy_in_chunks(&mut from, &mut f),
            Some(watch) => crate::import_move::copy_in_chunks(&mut Watched { from: &mut from, watch }, &mut f),
        };
        let copied = copied
            .inspect(|_| {
                // it is the same file moved, so it keeps its date (read after the bytes: another program may have saved into
                // it since); a disk that refuses gives it its own, as in an import
                let _ = from.metadata().and_then(|of| of.modified()).and_then(|date| f.set_modified(date));
            })
            // after the bytes, so a read-only original can't stop the writes
            .and_then(|_| keep_permissions(&f, &checked))
            .and_then(|()| lightcraft_catalog::safe_file::sync_file(&f));
        drop(f);
        let placed = copied.and_then(|()| self.rename_no_replace(&partial, b));
        if placed.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        placed
    }
}

/// A file being copied, with each read reported.
struct Watched<'a> {
    from: &'a mut std::fs::File,
    watch: &'a dyn Fn(u64) -> std::io::Result<()>,
}

impl std::io::Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.from.read(buf)?;
        (self.watch)(n as u64)?;
        Ok(n)
    }
}

/// The `k`th hidden temporary name beside `p`. It keeps only the first 64 bytes of `p`'s, so a name near the length
/// limit still has room for the rest.
fn temporary_beside(p: &Path, what: &str, k: u32) -> PathBuf {
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let kept = name.char_indices().map(|(i, c)| i + c.len_utf8()).take_while(|&end| end <= 64).last().unwrap_or(0);
    p.with_file_name(format!(".{}.lc-{what}-{}-{k}", name.get(..kept).unwrap_or_default(), std::process::id()))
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
    move_across_volumes_with(fs, a, b, sync_parent)
}

/// [`move_across_volumes`] with the flush of the copy's name handed in, so a test can make it fail.
fn move_across_volumes_with(fs: &RealFs, a: &Path, b: &Path, sync_name: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    fs.copy_no_replace(a, b)?;
    if !same_contents(a, b).unwrap_or(false) {
        let _ = std::fs::remove_file(b);
        return Err(std::io::Error::other(format!("the copy at {} did not match the original; the original was kept", b.display())));
    }
    if let Err(e) = sync_name(b) {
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
/// name only once complete, with the originals unchanged meanwhile. Anything that fails before that
/// removes the partial copy and keeps `a` as it was. The originals are not removed here: the caller removes them with
/// [`Copied::remove_originals`] once the move is final (the photos point at `b`), or takes the
/// copy back with [`Copied::remove_copies`]. A link or other special file inside `a` is refused: a
/// link's target isn't the folder's to move, and copying it would turn it into a plain file.
/// `watch` hears about each file and its bytes, and can stop the copy.
pub(crate) fn move_folder_across_volumes(a: &Path, b: &Path, watch: &CopyWatch<'_>) -> std::io::Result<Copied> {
    // before anything is written: a link deep inside refuses the move at once, not after gigabytes
    let total = folder_bytes(a, watch)?;
    let names = DriveNames::new(a, b, watch.expected);
    let b = &b.with_file_name(names.kept(b.file_name().unwrap_or_default())?);
    if b.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
    }
    // a free name: one left by a move the share cut off (it couldn't be removed then) doesn't
    // block the next
    let mut partial = None;
    for k in 0..1000u32 {
        let candidate = temporary_beside(b, "partial", k);
        match create_private_dir(&candidate) {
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
    let placed = copy_tree(a, &partial, &mut copied, &Copying { names: &names, watch, total, done: std::cell::Cell::new(0) }).and_then(|()| {
        copied.dirs.push((Checked { path: a.to_path_buf(), stamp: None }, Checked { path: partial.clone(), stamp: None }));
        copied.still_whole(watch)?;
        keep_folder_attributes(a, &partial);
        // (the originals go later: a power cut then must not take the copies' names)
        for (_, copy) in &copied.dirs {
            watch.check()?;
            sync_names(&copy.path)?;
        }
        watch.check()?;
        if b.exists() {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        std::fs::rename(&partial, b)
    });
    if let Err(e) = placed {
        return Err(match remove_partial(&partial) {
            Ok(()) => e,
            Err(left) => {
                log::warn!("the partial copy {} could not be removed: {left}", partial.display());
                std::io::Error::new(e.kind(), format!("{e}; the partial copy is still at {} ({left})", partial.display()))
            }
        });
    }
    // the copies were checked under the hidden name, which is `b` now
    for (_, copy) in copied.files.iter_mut().chain(copied.dirs.iter_mut()) {
        if let Ok(rel) = copy.path.strip_prefix(&partial) {
            // (joining an empty path would leave a slash at the end)
            copy.path = if rel.as_os_str().is_empty() { b.to_path_buf() } else { b.join(rel) };
        }
    }
    if let Err(e) = sync_parent(b) {
        return Err(match copied.remove_copies() {
            Ok(()) => e,
            Err(left) => std::io::Error::new(e.kind(), format!("{e}; some of the copy is still at {} ({left})", b.display())),
        });
    }
    Ok(copied)
}

/// Removes an unfinished copy. Its folders can be read-only already, as their originals are.
fn remove_partial(partial: &Path) -> std::io::Result<()> {
    fn open_up(dir: &Path) {
        make_writable(dir);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                open_up(&entry.path());
            }
        }
    }
    open_up(partial);
    std::fs::remove_dir_all(partial)
}

/// Lets the owner change what is in the folder `dir` (what can't be changed shows when it is removed).
fn make_writable(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::symlink_metadata(dir)
            && m.is_dir()
            && m.permissions().mode() & 0o700 != 0o700
        {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m.permissions().mode() & 0o777 | 0o700));
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// A folder only its owner can look into, so nobody else reads a private folder's files while they are copied. It gets
/// the original's permissions once whole ([`keep_folder_attributes`]).
fn create_private_dir(p: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(p)?;
        // (so what is made inside inherits none either; one that stays is dealt with in `drop_inherited`)
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        for list in [ACCESS_LIST, DEFAULT_LIST] {
            let _ = rustix::fs::removexattr(p, list);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::create_dir(p)
}

/// Follows a copy to another drive: `progress` gets the bytes copied, the bytes in all and the name of the file being
/// copied; `cancel` stops it.
pub(crate) struct CopyWatch<'a> {
    /// Files the library is about to look for in the copy: what has the same name there, but for how its accents are
    /// stored, is spelled as here.
    pub(crate) expected: &'a [String],
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
    pub(crate) progress: &'a dyn Fn(u64, u64, &str),
}

/// What a copy stopped through [`CopyWatch::cancel`] fails with.
pub(crate) const COPY_STOPPED: &str = "cancelled";

impl CopyWatch<'_> {
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(std::io::Error::other(COPY_STOPPED)) } else { Ok(()) }
    }
}

/// The name of a path with every accent stored on its own: two spellings of a name are equal this way.
fn decomposed(p: &Path) -> String {
    use unicode_normalization::UnicodeNormalization;
    p.to_string_lossy().nfd().collect()
}

/// Names as the drive a folder is copied to spells them. `ä` can be stored as one character or as `a` and its accent.
/// macOS lists the names on some shares in the second way and finds a file made under the first one for a few seconds
/// only. Which characters a drive changes follows no rule to rely on, so the drive is asked: a folder of that name is
/// made in an empty one, listed and removed again.
struct DriveNames<'a> {
    /// The folder being copied, and where the copy goes.
    from: &'a Path,
    to: &'a Path,
    /// The paths of [`CopyWatch::expected`] inside the folder, and of the folders that lead to them.
    expected: HashSet<PathBuf>,
    /// Their names, by [`decomposed`] path; `None` where two of them differ only in how an accent is stored.
    alike: HashMap<String, Option<std::ffi::OsString>>,
    /// The empty folder; `None` on a drive that keeps names as they are.
    asking: std::cell::OnceCell<Option<PathBuf>>,
}

impl<'a> DriveNames<'a> {
    fn new(from: &'a Path, to: &'a Path, expected: &[String]) -> Self {
        let inside = expected.iter().filter(|p| !p.is_ascii()).filter_map(|p| Path::new(p).strip_prefix(to).ok());
        let expected: HashSet<PathBuf> = inside.flat_map(Path::ancestors).map(Path::to_path_buf).collect();
        let mut alike = HashMap::new();
        for p in &expected {
            let Some(name) = p.file_name() else { continue };
            let one = alike.entry(decomposed(p)).or_insert_with(|| Some(name.to_os_string()));
            if one.as_deref() != Some(name) {
                *one = None;
            }
        }
        DriveNames { from, to, expected, alike, asking: std::cell::OnceCell::new() }
    }

    /// The name for the copy of `original`, an entry somewhere in the folder.
    fn of(&self, original: &Path) -> std::io::Result<std::ffi::OsString> {
        let name = original.file_name().unwrap_or_default();
        if name.is_ascii() {
            return Ok(name.to_os_string());
        }
        let inside = original.strip_prefix(self.from).ok().filter(|p| !self.alike.is_empty() && !self.expected.contains(*p));
        self.kept(inside.and_then(|p| self.alike.get(&decomposed(p))?.as_deref()).unwrap_or(name))
    }

    /// `name` as the drive lists it.
    fn kept(&self, name: &std::ffi::OsStr) -> std::io::Result<std::ffi::OsString> {
        if name.is_ascii() {
            return Ok(name.to_os_string());
        }
        let asking = match self.asking.get() {
            Some(asking) => asking,
            None => {
                let asking = self.start_asking()?;
                self.asking.get_or_init(|| asking)
            }
        };
        asking.as_ref().map_or_else(|| Ok(name.to_os_string()), |dir| listed_as(dir, name))
    }

    fn start_asking(&self) -> std::io::Result<Option<PathBuf>> {
        let beside = self.to.with_file_name("names");
        let dir = (0..1000u32)
            .map(|k| temporary_beside(&beside, "names", k))
            .find(|p| !RealFs.exists(p))
            .ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", self.to.display())))?;
        create_private_dir(&dir)?;
        let keeps = ["\u{e4}", "a\u{308}"].iter().try_fold(true, |keeps, n| Ok::<_, std::io::Error>(keeps && listed_as(&dir, n.as_ref())? == *n));
        if matches!(keeps, Ok(false)) {
            return Ok(Some(dir));
        }
        std::fs::remove_dir(&dir).and(keeps).map(|_| None)
    }
}

impl Drop for DriveNames<'_> {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.asking.get().and_then(Option::as_ref).map(std::fs::remove_dir) {
            log::warn!("a temporary folder beside {} could not be removed: {e}", self.to.display());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Every drive lists names [`decomposed`], as some shares do on macOS.
    pub(crate) static DECOMPOSES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What a folder made as `name` in the empty folder `dir` is listed as.
fn listed_as(dir: &Path, name: &std::ffi::OsStr) -> std::io::Result<std::ffi::OsString> {
    let made = dir.join(name);
    std::fs::create_dir(&made)?;
    let listed = std::fs::read_dir(dir).and_then(|entries| entries.map(|e| Ok(e?.file_name())).collect::<std::io::Result<Vec<_>>>());
    std::fs::remove_dir(&made)?;
    #[cfg(test)]
    if DECOMPOSES.get() {
        return Ok(decomposed(Path::new(name)).into());
    }
    let listed = listed?;
    let same = |n: &&std::ffi::OsString| decomposed(Path::new(n)) == decomposed(Path::new(name));
    Ok(if listed.iter().any(|n| n == name) { None } else { listed.iter().find(same) }.map_or_else(|| name.to_os_string(), Clone::clone))
}

/// How the names in a copied folder are spelled there, for paths made from the names its originals have.
#[derive(Default)]
pub(crate) struct Spelling {
    copies: HashSet<PathBuf>,
    /// The copies with more than ASCII in their name, by [`decomposed`] path.
    alike: HashMap<String, PathBuf>,
}

impl Spelling {
    /// `path` as it is spelled on the drive; one that isn't in the copy as it is.
    pub(crate) fn of(&self, path: &Path) -> PathBuf {
        if self.alike.is_empty() {
            return path.to_path_buf();
        }
        // (a drive can hold both spellings of a name as two files: each stands for itself)
        let found = path.ancestors().find_map(|p| {
            let copy = self.copies.get(p).or_else(|| self.alike.get(&decomposed(p)))?;
            Some((copy, path.strip_prefix(p).ok()?))
        });
        match found {
            // (joining an empty path would leave a slash at the end)
            Some((copy, rest)) if rest.as_os_str().is_empty() => copy.clone(),
            Some((copy, rest)) => copy.join(rest),
            None => path.to_path_buf(),
        }
    }
}

struct Copying<'a> {
    names: &'a DriveNames<'a>,
    watch: &'a CopyWatch<'a>,
    total: u64,
    done: std::cell::Cell<u64>,
}

fn refuse_special(p: &Path) -> std::io::Error {
    std::io::Error::other(format!("{} is a link or special file, which can't be moved to another drive: move or remove it first", p.display()))
}

/// The bytes of the files in `a` and the folders inside it; a link or other special file is refused.
fn folder_bytes(a: &Path, watch: &CopyWatch<'_>) -> std::io::Result<u64> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(a)? {
        watch.check()?;
        let entry = entry?;
        let kind = entry.file_type()?;
        let bytes = if kind.is_dir() {
            folder_bytes(&entry.path(), watch)?
        } else if kind.is_file() {
            entry.metadata()?.len()
        } else {
            return Err(refuse_special(&entry.path()));
        };
        total = total.saturating_add(bytes);
    }
    Ok(total)
}

/// Gives the copy `b` of the file `a` its dates and extended attributes (Finder tags). What the drive can't keep is
/// logged and left out: the contents are what the move depends on.
fn keep_file_attributes(a: &Path, b: &Path) {
    let kept = std::fs::metadata(a).and_then(|of| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // (a read-only file takes no attributes: writable while they are set)
            if of.permissions().mode() & 0o200 == 0 {
                std::fs::set_permissions(b, std::fs::Permissions::from_mode(0o600))?;
            }
        }
        let f = std::fs::OpenOptions::new().write(true).open(b);
        let kept = f.and_then(|f| copy_xattrs(a, &f).and(f.set_times(times_of(&of))).and(keep_permissions(&f, &of)));
        #[cfg(unix)]
        if kept.is_err() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(b, std::fs::Permissions::from_mode(of.permissions().mode() & 0o777))?;
        }
        drop_inherited(ACCESS_LIST, a, b, &of).and(stay_private_without(ACCESS_LIST, a, b, &of)).and(kept)
    });
    if let Err(e) = kept {
        log::warn!("{}: not all dates and attributes of the original could be kept: {e}", b.display());
    }
}

/// [`keep_file_attributes`] for a folder, once everything is in it (adding a file changes its date).
#[cfg(unix)]
fn keep_folder_attributes(a: &Path, b: &Path) {
    let kept = std::fs::metadata(a).and_then(|of| {
        let f = std::fs::File::open(b)?;
        let kept = copy_xattrs(a, &f).and(f.set_times(times_of(&of))).and(keep_permissions(&f, &of));
        let [default, access] = [DEFAULT_LIST, ACCESS_LIST].map(|list| drop_inherited(list, a, b, &of));
        default.and(access).and(stay_private_without(ACCESS_LIST, a, b, &of)).and(kept)
    });
    if let Err(e) = kept {
        log::warn!("{}: not all dates and attributes of the original could be kept: {e}", b.display());
    }
}

/// Windows opens no folder as a file, and the web has none.
#[cfg(not(unix))]
fn keep_folder_attributes(_a: &Path, _b: &Path) {}

fn times_of(of: &std::fs::Metadata) -> std::fs::FileTimes {
    let mut times = std::fs::FileTimes::new();
    if let Ok(t) = of.modified() {
        times = times.set_modified(t);
    }
    #[cfg(any(target_os = "macos", windows))]
    if let Ok(t) = of.created() {
        #[cfg(target_os = "macos")]
        use std::os::macos::fs::FileTimesExt;
        #[cfg(windows)]
        use std::os::windows::fs::FileTimesExt;
        times = times.set_created(t);
    }
    times
}

/// Copies the extended attributes of `a` to the open file or folder `b`: all are tried, the first error is returned.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn copy_xattrs(a: &Path, b: &std::fs::File) -> std::io::Result<()> {
    use rustix::fs::{XattrFlags, fsetxattr};
    let mut first = Ok(());
    for (name, value) in xattrs(&std::fs::File::open(a)?)? {
        if let Err(e) = value.and_then(|value| fsetxattr(b, name.as_slice(), &value, XattrFlags::empty())) {
            first = first.and(Err(std::io::Error::from(e)));
        }
    }
    first
}

/// An extended attribute's name, and its value or why it can't be read.
#[cfg(any(target_os = "macos", target_os = "linux"))]
type Xattr = (Vec<u8>, Result<Vec<u8>, rustix::io::Errno>);

/// The extended attributes of an open file or folder that are its user's to keep. On Linux that includes the access lists.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn xattrs(f: &std::fs::File) -> std::io::Result<Vec<Xattr>> {
    use rustix::fs::{fgetxattr, flistxattr};
    let names = whole_xattr(&|buf| flistxattr(f, buf))?;
    // (the provenance mark says which app wrote a file: the system sets it itself and refuses it from others)
    let kept = |n: &&[u8]| {
        !n.is_empty()
            && *n != b"com.apple.provenance"
            && (!cfg!(target_os = "linux") || n.starts_with(b"user.") || n.starts_with(b"system.posix_acl_"))
    };
    Ok(names.split(|b| *b == 0).filter(kept).map(|n| (n.to_vec(), whole_xattr(&|buf| fgetxattr(f, n, buf)))).collect())
}

/// Asks with a buffer that grows: macOS refuses the empty one that asks for the size.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn whole_xattr(read: &dyn Fn(&mut [u8]) -> Result<usize, rustix::io::Errno>) -> Result<Vec<u8>, rustix::io::Errno> {
    let mut buf = vec![0u8; 4 << 10];
    loop {
        match read(&mut buf) {
            Ok(n) => {
                buf.truncate(n);
                return Ok(buf);
            }
            Err(rustix::io::Errno::RANGE) if buf.len() < 256 << 20 => buf.resize(buf.len() * 4, 0),
            Err(e) => return Err(e),
        }
    }
}

/// Linux's list of who else may open a file, beyond its mode.
const ACCESS_LIST: &str = "system.posix_acl_access";

/// Linux's list a folder gives to what is made in it.
#[cfg(unix)]
const DEFAULT_LIST: &str = "system.posix_acl_default";

/// Takes the access list `list` off the copy `b` when its original `a` has none: `b` got it from the folder it was made in,
/// and with the original's mode it could let in people the original kept out. Only the owner may open `b` where it stays.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drop_inherited(list: &str, a: &Path, b: &Path, of: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let on = |p: &Path| whole_xattr(&|buf| rustix::fs::getxattr(p, list, buf)).is_ok();
    if on(a) || !on(b) {
        return Ok(());
    }
    rustix::fs::removexattr(b, list).or_else(|_| std::fs::set_permissions(b, std::fs::Permissions::from_mode(of.permissions().mode() & 0o700)))
}

/// Where the drive of the copy `b` did not take the access list `list` of `a`, only the owner may open `b`: with a list, the
/// group's part of the mode is the most anyone on it may do, so without it the group could read what the list kept from it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn stay_private_without(list: &str, a: &Path, b: &Path, of: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let on = |p: &Path| whole_xattr(&|buf| rustix::fs::getxattr(p, list, buf));
    match on(a) {
        Ok(original) if on(b).ok().as_ref() != Some(&original) => {
            std::fs::set_permissions(b, std::fs::Permissions::from_mode(of.permissions().mode() & 0o700))
        }
        _ => Ok(()),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn drop_inherited(_list: &str, _a: &Path, _b: &Path, _of: &std::fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn stay_private_without(_list: &str, _a: &Path, _b: &Path, _of: &std::fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

/// Tells one set of extended attributes (Finder tags) from another: changing them leaves the file's size and date as they
/// were. `None` where they can't be read.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn attributes_mark(p: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    // (macOS sets these by itself when the file is only opened)
    let opened = [b"com.apple.lastuseddate#PS".as_slice(), b"com.apple.macl", b"com.apple.quarantine"];
    let (file, _) = crate::import_move::open_input(p).ok()?;
    let mut all = xattrs(&file).ok()?;
    all.retain(|(name, _)| !opened.contains(&name.as_slice()));
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let mut mark = std::hash::DefaultHasher::new();
    for (name, value) in all {
        (name, value.ok()).hash(&mut mark);
    }
    Some(mark.finish())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn attributes_mark(_p: &Path) -> Option<u64> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn copy_xattrs(_a: &Path, _b: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

/// What a file was when it was checked, to tell later whether it is still that file with those
/// contents: its identity where the system has one, its size, its modification time and its attributes.
#[cfg(not(windows))]
type FileId = (u64, u64);
#[cfg(windows)]
type FileId = (u64, [u8; 16]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    id: Option<FileId>,
    len: u64,
    modified: Option<std::time::SystemTime>,
    attributes: Option<u64>,
}

impl Stamp {
    fn of(p: &Path) -> std::io::Result<Stamp> {
        let m = std::fs::symlink_metadata(p)?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((m.dev(), m.ino()))
        };
        #[cfg(windows)]
        let id = std::fs::File::open(p).ok().and_then(|f| lightcraft_catalog::safe_file::open_full_file_id(&f));
        #[cfg(not(any(unix, windows)))]
        let id = None;
        let attributes = if m.is_file() { attributes_mark(p) } else { None };
        Ok(Stamp { id, len: m.len(), modified: m.modified().ok(), attributes })
    }
}

/// Whether the file of a pair that stays still is the one that was checked: a plain file of that size and date. It is
/// opened, so a share answers for it now and not from what the system remembers. Its identity isn't compared: the folder
/// it is in was renamed since, and some shares make the identity up from the path. Nor is the date to the last digit: a
/// drive can round it once the file is closed (FAT to two seconds).
fn still_holds(f: &Checked) -> bool {
    if !is_real_file(&f.path) {
        return false;
    }
    let now = crate::import_move::open_input(&f.path).and_then(|(file, len)| Ok((len, file.metadata()?.modified().ok())));
    let (Some(then), Ok((len, modified))) = (f.stamp, now) else { return false };
    let close = match (then.modified, modified) {
        (Some(a), Some(b)) => a.duration_since(b).unwrap_or_else(|e| e.duration()) <= std::time::Duration::from_secs(2),
        (a, b) => a == b,
    };
    len == then.len && close
}

/// A path [`copy_tree`] checked; files carry their [`Stamp`] at the check, folders none.
#[derive(Clone, Debug)]
pub(crate) struct Checked {
    path: PathBuf,
    stamp: Option<Stamp>,
}

/// What [`move_folder_across_volumes`] copied and checked, as (original, copy): the files, and the
/// folders, each after the folders inside it (the moved folder itself last).
#[derive(Clone, Default, Debug)]
pub(crate) struct Copied {
    files: Vec<(Checked, Checked)>,
    dirs: Vec<(Checked, Checked)>,
    /// Original `._name` files whose attributes the copy of `name` already carries.
    companions: Vec<PathBuf>,
}

impl Copied {
    /// Where the copy of the folder is, as its drive spells it.
    pub(crate) fn place(&self) -> Option<&Path> {
        self.dirs.last().map(|(_, copy)| copy.path.as_path())
    }

    /// How the names of the copies are spelled.
    pub(crate) fn spelling(&self) -> Spelling {
        self.spelling_of(false)
    }

    /// The path of every file and folder on one side: of the originals, or of the copies.
    fn paths(&self, originals: bool) -> impl Iterator<Item = &PathBuf> {
        self.files.iter().chain(&self.dirs).map(move |(o, c)| if originals { &o.path } else { &c.path })
    }

    /// The paths of the originals whose names inside the folder are more than ASCII: a copy back has to spell them so
    /// ([`CopyWatch::expected`]), the sidecars and empty folders too, which no photo names.
    pub(crate) fn original_names(&self) -> Vec<String> {
        self.special_names(true)
    }

    fn special_names(&self, originals: bool) -> Vec<String> {
        let Some(top) = self.paths(originals).last() else { return Vec::new() };
        let special = self.paths(originals).filter(|p| p.strip_prefix(top).is_ok_and(|inside| !inside.to_string_lossy().is_ascii()));
        special.filter_map(|p| p.to_str().map(str::to_string)).collect()
    }

    fn spelling_of(&self, originals: bool) -> Spelling {
        let copies = || self.paths(originals);
        let special = copies().filter(|p| p.file_name().is_some_and(|n| !n.is_ascii()));
        let alike: HashMap<_, _> = special.map(|p| (decomposed(p), p.clone())).collect();
        if alike.is_empty() { Spelling::default() } else { Spelling { copies: copies().cloned().collect(), alike } }
    }

    /// Whether the folder still holds exactly the files that were copied, none changed, added or gone since, and every
    /// copy is there: the copy can take its place. Names the first difference.
    fn still_whole(&self, watch: &CopyWatch<'_>) -> std::io::Result<()> {
        let changed =
            |p: &Path| Err(std::io::Error::other(format!("{} changed while the folder was being copied: nothing was moved, try again", p.display())));
        for (original, copy) in &self.files {
            watch.check()?;
            if Stamp::of(&original.path).ok() != original.stamp {
                return changed(&original.path);
            }
            if !still_holds(copy) {
                return changed(&copy.path);
            }
        }
        let known: HashSet<&Path> = self.files.iter().chain(&self.dirs).map(|(o, _)| o.path.as_path()).collect();
        for (dir, _) in &self.dirs {
            watch.check()?;
            // (a link put in a folder's place would lead to files outside)
            if !is_real_folder(&dir.path) {
                return changed(&dir.path);
            }
            for entry in std::fs::read_dir(&dir.path)? {
                let p = entry?.path();
                if !known.contains(p.as_path()) && !self.companions.contains(&p) {
                    return changed(&p);
                }
            }
        }
        Ok(())
    }

    /// Whether every copy is still there, before the photos point at it. The folders are listed, which asks a share far
    /// less than each file would; that each copy still holds what was copied is checked before its original goes.
    pub(crate) fn all_there(&self) -> std::io::Result<()> {
        let mut listed = HashSet::new();
        for (_, dir) in &self.dirs {
            if !is_real_folder(&dir.path) {
                return Err(not_there(&dir.path));
            }
            for entry in std::fs::read_dir(&dir.path)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    listed.insert(entry.path());
                }
            }
        }
        match self.files.iter().find(|(_, c)| !listed.contains(&c.path) && !is_there(c)) {
            Some((_, c)) => Err(not_there(&c.path)),
            None => Ok(()),
        }
    }

    /// The move is final: remove the originals, each only while it is still the file that was
    /// checked (one changed or replaced since stays) and its copy still holds the same bytes, then their folders, each only when empty (a
    /// file that arrived after its folder was copied keeps its folder). The first error, after
    /// trying everything.
    pub(crate) fn remove_originals(&self) -> std::io::Result<()> {
        let (originals, copies) = self.folders();
        let stands_in = |c: &Checked| in_real_folders(&c.path, &copies) && still_holds(c);
        remove_checked(self.files.iter().map(|(o, c)| (o, stands_in(c), c)), &originals)
    }

    /// The move is taken back while the originals are all still in place: remove the copies the
    /// same way (one changed since stays, with its folder, and so does one whose original is gone or holds something else
    /// by now).
    pub(crate) fn remove_copies(&self) -> std::io::Result<()> {
        let (originals, copies) = self.folders();
        // (a read-only folder was copied as one)
        copies.iter().for_each(|d| make_writable(d));
        let stands_in = |o: &Checked| in_real_folders(&o.path, &originals) && is_there(o);
        remove_checked(self.files.iter().map(|(o, c)| (c, stands_in(o), o)), &copies)
    }

    /// The original folders and the copied ones, each side ending with the moved folder itself.
    fn folders(&self) -> (Vec<&Path>, Vec<&Path>) {
        self.dirs.iter().map(|(o, c)| (o.path.as_path(), c.path.as_path())).unzip()
    }
}

/// A folder itself, not a link to one.
fn is_real_folder(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Whether no link took the place of one of the folders that lead from the moved folder (the last of `dirs`) to `p`:
/// what is behind one isn't what was copied, and can be the other file of the pair.
fn in_real_folders(p: &Path, dirs: &[&Path]) -> bool {
    dirs.last().is_none_or(|top| p.ancestors().skip(1).take_while(|d| d.starts_with(top)).all(is_real_folder))
}

/// A file itself, not a link to one (which can lead to the other file of the pair).
fn is_real_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

fn not_there(p: &Path) -> std::io::Error {
    std::io::Error::other(format!("{} is not there any more", p.display()))
}

/// Nothing has the name `p`; `false` where that can't be told.
fn is_gone(p: &Path) -> bool {
    matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn is_there(f: &Checked) -> bool {
    is_real_file(&f.path) && crate::import_move::open_input(&f.path).is_ok()
}

/// Copies and originals that are both on disk, carried by the undo or redo step that can settle them: after a step the
/// catalog took only in part, one the library could not save, or a cleanup that had to keep some files. Only a step that
/// ends with every photo back at the originals removes the copies; one that goes the other way hands them on to its
/// opposite.
#[derive(Clone, Debug)]
pub(crate) struct KeptCopies {
    copied: std::sync::Arc<Copied>,
    /// The step carrying this ends with every photo at the originals.
    to_originals: bool,
    /// The files (of [`Copied::files`]) a cleanup removed on the side this step goes to: the step copies them back from
    /// the other side first.
    removed: std::collections::BTreeSet<usize>,
}

impl KeptCopies {
    pub(crate) fn new(copied: Copied) -> KeptCopies {
        KeptCopies { copied: std::sync::Arc::new(copied), to_originals: true, removed: Default::default() }
    }

    /// After [`Copied::remove_originals`] had to keep some of them: the step back needs the others again.
    pub(crate) fn after_cleanup(copied: Copied) -> KeptCopies {
        KeptCopies::new(copied).with_removed()
    }

    fn with_removed(mut self) -> KeptCopies {
        self.removed = self.copied.files.iter().enumerate().filter(|(_, pair)| is_gone(&self.ends(pair).0.path)).map(|(i, _)| i).collect();
        self
    }

    /// The file of a pair this step goes to, and the other one.
    fn ends<'a>(&self, (original, copy): &'a (Checked, Checked)) -> (&'a Checked, &'a Checked) {
        if self.to_originals { (original, copy) } else { (copy, original) }
    }

    /// What the opposite step carries.
    pub(crate) fn turned(self) -> KeptCopies {
        KeptCopies { to_originals: !self.to_originals, ..self }
    }

    /// Whether this step leaves the originals beside the copies it points the photos at.
    pub(crate) fn leaves_originals(&self) -> bool {
        !self.to_originals
    }

    /// How the names on the side this step goes to are spelled.
    pub(crate) fn spelling(&self) -> Spelling {
        self.copied.spelling_of(self.to_originals)
    }

    /// [`Copied::original_names`] for the step after this one, which goes back to the other side.
    pub(crate) fn left_names(&self) -> Vec<String> {
        self.copied.special_names(!self.to_originals)
    }

    /// Refuses the step when a file it points the photos at is gone, and a cleanup didn't remove it or its other half is
    /// gone too: they stay where they are.
    pub(crate) fn can_step(&self) -> std::io::Result<()> {
        let (originals, copies) = self.copied.folders();
        let others = if self.to_originals { copies } else { originals };
        for (i, pair) in self.copied.files.iter().enumerate() {
            let (file, other) = self.ends(pair);
            let can_return = || self.removed.contains(&i) && is_gone(&file.path) && in_real_folders(&other.path, &others) && is_there(other);
            if !is_there(file) && !can_return() {
                return Err(not_there(&file.path));
            }
        }
        Ok(())
    }

    /// [`Self::can_step`], and brings back what a cleanup removed on the side the step goes to. Stopped by an error, what
    /// is back stays, and the step can be tried again.
    pub(crate) fn make_ready(&mut self) -> std::io::Result<()> {
        self.can_step()?;
        if self.removed.is_empty() {
            return Ok(());
        }
        let to_originals = self.to_originals;
        let copied = std::sync::Arc::make_mut(&mut self.copied);
        let mut made = Vec::new();
        let back = (|| {
            // (each folder comes after the ones inside it)
            for (original, copy) in copied.dirs.iter().rev() {
                let (dir, other) = if to_originals { (original, copy) } else { (copy, original) };
                if is_gone(&dir.path) {
                    create_private_dir(&dir.path)?;
                    made.push((&other.path, &dir.path));
                } else if !is_real_folder(&dir.path) {
                    return Err(not_there(&dir.path));
                }
            }
            while let Some(i) = self.removed.first().copied() {
                if let Some((original, copy)) = copied.files.get_mut(i) {
                    let (file, other) = if to_originals { (original, copy) } else { (copy, original) };
                    if !is_there(file) {
                        (*other, *file) = copy_checked(&other.path, &file.path, &|_| Ok(()))?;
                    }
                }
                self.removed.remove(&i);
            }
            Ok(())
        })();
        for (other, dir) in made.iter().rev() {
            keep_folder_attributes(other, dir);
        }
        back?;
        for dir in copied.dirs.iter().map(|(o, c)| if to_originals { &o.path } else { &c.path }) {
            sync_names(dir)?;
            sync_parent(dir)?;
        }
        Ok(())
    }

    /// The catalog took the step: whether the copies can go, as no photo points at them any more; else the opposite step
    /// carries them on. A step taken only in part before can end with photos on both sides, whichever way it went, so
    /// the catalog itself is asked. A photo can name a copy by another path, through a linked folder: one with the name of
    /// a copy is looked up on disk.
    pub(crate) fn unused(&self, catalog: &lightcraft_catalog::Catalog) -> bool {
        if !self.to_originals {
            return false;
        }
        let side = |originals| self.copied.files.iter().map(move |(o, c)| if originals { o.path.as_path() } else { c.path.as_path() });
        let (originals, copies): (HashSet<&Path>, HashSet<&Path>) = (side(true).collect(), side(false).collect());
        let name = |p: &Path| p.file_name().map(|n| decomposed(Path::new(n)).to_lowercase());
        let names: HashSet<_> = copies.iter().map(|p| name(p)).collect();
        let files: HashSet<_> = copies.iter().filter_map(|p| crate::relocate::file_id(p, None)).collect();
        let is_copy = |p: &Path| {
            copies.contains(p)
                || (!originals.contains(p) && names.contains(&name(p)) && crate::relocate::file_id(p, None).is_some_and(|id| files.contains(&id)))
        };
        !catalog.photos().any(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if is_copy(Path::new(path))))
    }

    /// Remove the copies, once they are [`Self::unused`] and the library on disk says so too. The error names what was
    /// kept, and comes with what the opposite step has to carry.
    pub(crate) fn remove(self) -> Result<(), (std::io::Error, KeptCopies)> {
        self.copied.remove_copies().map_err(|e| {
            log::warn!("some of a folder's copy on another drive was kept: {e}");
            (e, self.turned().with_removed())
        })
    }
}

/// Copies the file `from` to `to`, compares the two byte for byte and gives the copy the original's attributes → both as
/// they were checked. `on_read` hears the bytes of each read and can stop it.
fn copy_checked(from: &Path, to: &Path, on_read: &dyn Fn(u64) -> std::io::Result<()>) -> std::io::Result<(Checked, Checked)> {
    // taken before the copy: a change while it is copied or compared shows as another stamp
    let original = Stamp::of(from)?;
    RealFs.copy_new(from, to, Some(on_read))?;
    let same = crate::import_move::same_bytes_while(from, to, &|| on_read(0)).and_then(|same| {
        let differs = || std::io::Error::other(format!("the copy at {} did not match the original; the original was kept", to.display()));
        if same { Ok(()) } else { Err(differs()) }
    });
    if let Err(e) = same {
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    keep_file_attributes(from, to);
    let copy = Stamp::of(to)?;
    Ok((Checked { path: from.to_path_buf(), stamp: Some(original) }, Checked { path: to.to_path_buf(), stamp: Some(copy) }))
}

/// Copy what the folder `a` holds into the existing, empty folder `b`, each file checked byte for
/// byte and recorded in `copied`; a link or other special file is refused.
fn copy_tree(a: &Path, b: &Path, copied: &mut Copied, at: &Copying<'_>) -> std::io::Result<()> {
    let hidden_half = |e: &std::fs::DirEntry| e.file_name().to_string_lossy().starts_with("._");
    let mut entries = std::fs::read_dir(a)?.collect::<std::io::Result<Vec<_>>>()?;
    // (after the files they belong to, see below)
    entries.sort_by_key(hidden_half);
    for entry in entries {
        at.watch.check()?;
        let from = entry.path();
        let to = b.join(at.names.of(&from)?);
        // the entry itself, not what a link points at
        let kind = entry.file_type()?;
        if kind.is_dir() {
            std::fs::create_dir(&to)?;
            copy_tree(&from, &to, copied, at)?;
            keep_folder_attributes(&from, &to);
            copied.dirs.push((Checked { path: from, stamp: None }, Checked { path: to, stamp: None }));
        } else if kind.is_file() {
            // macOS keeps a file's attributes in a `._name` file beside it on a drive that has none: copying them with
            // `name` made that file already
            if cfg!(target_os = "macos") && hidden_half(&entry) && RealFs.exists(&to) {
                copied.companions.push(from);
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            copied.files.push(copy_checked(&from, &to, &|n| {
                at.watch.check()?;
                // (the comparison reads nothing new)
                if n > 0 {
                    at.done.set(at.done.get().saturating_add(n));
                    (at.watch.progress)(at.done.get(), at.total, &name);
                }
                Ok(())
            })?);
        } else {
            return Err(refuse_special(&from));
        }
    }
    Ok(())
}

/// Remove `files`, then `dirs` when empty. A file is first moved aside to a hidden name, so no
/// one can put another file under its name in the meantime, and removed only when it is still the
/// one checked; otherwise it gets its name back. Each comes with the other file of its pair, and stays when that one
/// isn't there to stand in for it (`false`): it may be the last one. `dirs` ends with the folder all of them are in;
/// where a link took the place of one, nothing behind it is touched.
fn remove_checked<'a>(files: impl Iterator<Item = (&'a Checked, bool, &'a Checked)>, dirs: &[&Path]) -> std::io::Result<()> {
    let mut first = Ok(());
    for (f, other_there, other) in files {
        let removed = if !in_real_folders(&f.path, dirs) {
            Err(std::io::Error::other(format!("{} is not in the folder that was copied any more, so it was kept", f.path.display())))
        } else if other_there {
            remove_if_unchanged(f, &other.path)
        } else {
            Err(std::io::Error::other(format!("{} is missing or has changed, so {} was kept", other.path.display(), f.path.display())))
        };
        if let Err(e) = removed {
            first = first.and(Err(e));
        }
    }
    for d in dirs {
        // (Windows would remove the link)
        let removed = if is_real_folder(d) { std::fs::remove_dir(d) } else { Err(std::io::ErrorKind::NotADirectory.into()) };
        if let Err(e) = removed {
            first = first.and(Err(std::io::Error::new(e.kind(), format!("{}: {e}", d.display()))));
        }
    }
    first
}

/// Removes `f` while it is the file that was checked and `other`, which stays, holds the same bytes: size and date alone
/// don't tell, as a program that syncs files can put another one there and give it the old date.
fn remove_if_unchanged(f: &Checked, other: &Path) -> std::io::Result<()> {
    let is_checked = Stamp::of(&f.path).map(|now| Some(now) == f.stamp);
    if matches!(&is_checked, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(());
    }
    let aside = (0..1000u32)
        .map(|k| temporary_beside(&f.path, "remove", k))
        .find(|p| !RealFs.exists(p))
        .ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", f.path.display())))?;
    RealFs.rename_no_replace(&f.path, &aside)?;
    // (some shares make a file's identity up from its name, so the renamed file is compared without it: it was the
    // checked one, identity included, just before)
    let same = |now: Stamp| f.stamp.is_some_and(|s| (s.len, s.modified, s.attributes) == (now.len, now.modified, now.attributes));
    let unchanged = is_checked.unwrap_or(false) && Stamp::of(&aside).is_ok_and(same);
    // (read under the hidden name, where nobody saves into it)
    if unchanged && same_contents(&aside, other).unwrap_or(false) {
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
    let kept = if unchanged {
        format!("{} no longer holds the same as {}, so both were kept", other.display(), f.path.display())
    } else {
        format!("{} changed after it was copied and checked, so it was kept", f.path.display())
    };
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
    sync_names(b.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")))
}

/// Makes the names in the folder `dir` durable, as [`sync_parent`] says.
#[cfg(unix)]
fn sync_names(dir: &Path) -> std::io::Result<()> {
    use rustix::io::Errno;
    let cannot = [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOTTY, Errno::NOSYS, Errno::ACCESS];
    match std::fs::File::open(dir).and_then(|d| lightcraft_catalog::safe_file::sync_file(&d)) {
        Err(e) if !cannot.iter().any(|n| e.raw_os_error() == Some(n.raw_os_error())) => Err(e),
        _ => Ok(()),
    }
}

/// Windows can't open a folder to sync it (NTFS journals the new name), and the web has none.
#[cfg(not(unix))]
fn sync_parent(_b: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn sync_names(_dir: &Path) -> std::io::Result<()> {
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

#[cfg(test)]
thread_local! {
    /// How often this thread opened a folder to check exact spellings.
    pub(crate) static LISTINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn read_spelling_dir(p: &Path) -> Option<std::fs::ReadDir> {
    #[cfg(test)]
    LISTINGS.set(LISTINGS.get() + 1);
    let dir = p.parent()?;
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    std::fs::read_dir(dir).ok()
}

/// Whether `p`'s folder lists an entry spelled exactly like it; `None` when the folder can't be read.
fn read_listed(p: &Path) -> Option<bool> {
    let name = p.file_name()?;
    Some(read_spelling_dir(p)?.flatten().any(|e| e.file_name() == name))
}

/// Whether each of `names` is spelled exactly that way in `p`'s folder, with one pass and space for only those names.
/// If the listing fails, it cannot establish that any name is absent.
pub(crate) fn listed_names(p: &Path, mut names: HashSet<std::ffi::OsString>) -> Option<HashMap<std::ffi::OsString, bool>> {
    let mut listed = HashMap::new();
    for entry in read_spelling_dir(p)? {
        if let Some(name) = names.take(&entry.ok()?.file_name()) {
            listed.insert(name, true);
            if names.is_empty() {
                break;
            }
        }
    }
    listed.extend(names.into_iter().map(|name| (name, false)));
    Some(listed)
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
    use super::{COPY_STOPPED, Checked, Copied, CopyWatch, Copying, DriveNames, copy_tree, move_folder_across_volumes, temporary_beside};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn unwatched<R>(f: impl FnOnce(&CopyWatch<'_>) -> R) -> R {
        f(&CopyWatch { expected: &[], cancel: &AtomicBool::new(false), progress: &|_, _, _| {} })
    }

    fn copy_into(a: &std::path::Path, b: &std::path::Path, copied: &mut Copied) -> std::io::Result<()> {
        let names = DriveNames::new(a, b, &[]);
        unwatched(|watch| copy_tree(a, b, copied, &Copying { names: &names, watch, total: 0, done: Default::default() }))
    }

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

    /// A drive can hold two files whose names differ only in how an accent is stored: a path that names one of them
    /// isn't taken for the other.
    #[test]
    fn two_spellings_of_a_name_stay_two_files() {
        let at = |p: &str| Checked { path: p.into(), stamp: None };
        let (one, two) = ("/share/trip/\u{e4}.jpg", "/share/trip/a\u{308}.jpg");
        let both = Copied { files: vec![(at("/a"), at(one)), (at("/b"), at(two))], ..Default::default() };
        assert_eq!([one, two].map(|p| both.spelling().of(p.as_ref())), [one, two].map(std::path::PathBuf::from));
        let only = Copied { files: vec![(at("/b"), at(two))], ..Default::default() };
        assert_eq!(only.spelling().of(one.as_ref()), std::path::Path::new(two));
    }

    /// A hidden partial copy a cut-off move couldn't remove doesn't block moving the folder again.
    #[test]
    fn a_leftover_partial_copy_does_not_block_a_retry() {
        let dir = scratch("leftover");
        let (a, b) = (dir.join("trip"), dir.join("dest/trip"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        let leftover = temporary_beside(&b, "partial", 0);
        std::fs::create_dir(&leftover).unwrap();
        let r = unwatched(|w| move_folder_across_volumes(&a, &b, w)).and_then(|c| c.remove_originals());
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
        let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w));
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
        copy_into(&a, &b, &mut copied).unwrap();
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
        copy_into(a, &b, &mut copied).unwrap();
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

    /// Cleaning up either side never takes the last file of a pair: one whose other half is gone, or (an original) whose
    /// copy no longer holds what was checked, stays.
    #[test]
    fn the_last_file_of_a_pair_is_kept() {
        let dir = scratch("last");
        let pair = |tag: &str| {
            let a = dir.join(tag).join("trip");
            std::fs::create_dir_all(&a).unwrap();
            for n in ["a.jpg", "b.jpg", "c.jpg"] {
                std::fs::write(a.join(n), b"photo").unwrap();
            }
            let copied = copied_from(&a);
            (a.clone(), a.with_file_name("copy"), copied)
        };
        let (a, b, copied) = pair("forward");
        std::fs::remove_file(b.join("a.jpg")).unwrap();
        std::fs::write(b.join("b.jpg"), b"cut").unwrap();
        let (forward, originals) = (copied.remove_originals(), names(&a));
        let (a, b, copied) = pair("back");
        std::fs::remove_file(a.join("a.jpg")).unwrap();
        let (back, copies) = (copied.remove_copies(), names(&b));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(forward.is_err() && back.is_err(), "says what was kept");
        assert_eq!(originals, ["a.jpg", "b.jpg"]);
        assert_eq!(copies, ["a.jpg"]);
    }

    /// Puts `bytes` in the place of what the file holds, and gives it its old date back, as a program that syncs files does.
    fn swapped(p: &std::path::Path, bytes: &[u8]) {
        let date = std::fs::metadata(p).unwrap().modified().unwrap();
        std::fs::write(p, bytes).unwrap();
        std::fs::File::options().write(true).open(p).unwrap().set_modified(date).unwrap();
    }

    /// Size and date don't show that the file that stays is another one by now: both are kept, whichever side is cleaned up.
    #[test]
    fn a_file_swapped_for_one_of_the_same_size_and_date_does_not_stand_in() {
        let dir = scratch("same-size");
        let seen = [false, true].map(|back| {
            let (a, b) = (dir.join("trip"), dir.join("copy"));
            std::fs::create_dir_all(&a).unwrap();
            std::fs::write(a.join("a.jpg"), b"photo").unwrap();
            std::fs::write(a.join("b.jpg"), b"photo").unwrap();
            let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap();
            let (stays, cleaned) = if back { (&a, &b) } else { (&b, &a) };
            swapped(&stays.join("a.jpg"), b"other");
            let refused = if back { copied.remove_copies() } else { copied.remove_originals() }.is_err();
            let left = (names(cleaned), std::fs::read(cleaned.join("a.jpg")).ok());
            std::fs::remove_dir_all(&dir).unwrap();
            (refused, left)
        });
        let kept = (true, (vec!["a.jpg".to_string()], Some(b"photo".to_vec())));
        assert_eq!(seen, [kept.clone(), kept]);
    }

    /// A cleanup that had to keep a file took others: the step back brings those back from the copies, folders and all, and
    /// the copies can go then. A copy that is gone as well refuses the step.
    #[test]
    fn a_step_back_after_a_partial_cleanup_restores_what_was_removed() {
        let dir = scratch("partial-cleanup");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(a.join("day/empty")).unwrap();
        for (n, bytes) in [("a.jpg", b"A"), ("day/b.jpg", b"B"), ("day/c.jpg", b"C")] {
            std::fs::write(a.join(n), bytes).unwrap();
        }
        let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap();
        std::fs::remove_file(b.join("a.jpg")).unwrap();
        let cleaned = copied.remove_originals().is_err() && names(&a) == ["a.jpg"];
        let mut kept = super::KeptCopies::after_cleanup(copied);
        let mut lost = kept.clone();
        std::fs::rename(b.join("day/c.jpg"), dir.join("aside")).unwrap();
        let refused = lost.make_ready().is_err() && names(&a) == ["a.jpg"];
        std::fs::rename(dir.join("aside"), b.join("day/c.jpg")).unwrap();
        let ready = kept.make_ready();
        let back = ["a.jpg", "day/b.jpg", "day/c.jpg"].map(|n| std::fs::read(a.join(n)).unwrap_or_default());
        let empty = a.join("day/empty").is_dir();
        let removed = kept.remove().is_ok();
        let copy_left = b.exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(cleaned && refused);
        ready.unwrap();
        assert_eq!(back, [b"A", b"B", b"C"]);
        assert!(empty && removed && !copy_left);
    }

    /// A photo of the copy opened through a linked folder has another path: the copy stays all the same.
    #[cfg(unix)]
    #[test]
    fn copies_used_under_another_path_stay() {
        use lightcraft_catalog::{Catalog, Op, Photo, Source};
        let dir = scratch("alias");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        let kept = super::KeptCopies::new(unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap());
        std::os::unix::fs::symlink(&b, dir.join("link")).unwrap();
        let unused = ["trip", "link"].map(|through| {
            let mut catalog = Catalog::default();
            let id = catalog.alloc_photo_id();
            let source = Source::File { path: dir.join(through).join("a.jpg").to_string_lossy().into() };
            catalog.apply(Op::AddPhoto { photo: Box::new(Photo::new(id, source, "a.jpg", "JPEG", 60, 40, "")) }).unwrap();
            kept.unused(&catalog)
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(unused, [true, false]);
    }

    /// Coming back from a drive that changed the spelling, a file gets its old one; where two files differ only in that,
    /// each keeps its own.
    #[test]
    fn old_spellings_come_back_only_where_they_are_certain() {
        let dir = scratch("old-names");
        let (from, to) = (dir.join("share"), dir.join("trip"));
        let (one, two) = ("\u{e4}.jpg", "a\u{308}.jpg");
        let of = |before: &[&str], now: &str| {
            let expected: Vec<String> = before.iter().map(|n| to.join(n).to_string_lossy().to_string()).collect();
            DriveNames::new(&from, &to, &expected).of(&from.join(now)).unwrap().to_string_lossy().to_string()
        };
        let seen = [of(&[one], two), of(&[one, two], one), of(&[one, two], two)];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(seen, [one, one, two]);
    }

    /// The step back to the originals leaves the copies while a photo still points at one (a step taken in part before
    /// can end that way), and is refused once an original is gone.
    #[test]
    fn kept_copies_in_use_stay() {
        use lightcraft_catalog::{Catalog, Op, Photo, Source};
        let dir = scratch("in-use");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        let kept = super::KeptCopies::new(unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap());
        let mut catalog = Catalog::default();
        let id = catalog.alloc_photo_id();
        let source = Source::File { path: b.join("a.jpg").to_string_lossy().into() };
        catalog.apply(Op::AddPhoto { photo: Box::new(Photo::new(id, source, "a.jpg", "JPEG", 60, 40, "")) }).unwrap();
        let could = kept.can_step().is_ok();
        let still_tracked = !kept.unused(&catalog);
        let copy = b.join("a.jpg").exists();
        std::fs::remove_file(a.join("a.jpg")).unwrap();
        let (can, can_away) = (kept.can_step().is_ok(), kept.clone().turned().can_step().is_ok());
        std::fs::remove_file(b.join("a.jpg")).unwrap();
        let away_without_copy = kept.turned().can_step().is_ok();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(could && still_tracked && copy);
        assert!(!can, "the photos stay with the copies");
        assert!(can_away && !away_without_copy, "nor do they go to copies that are gone");
    }

    /// Copies some photos still point at survive a step away from the originals, and go with the one back to them.
    #[test]
    fn kept_copies_go_only_with_the_step_back_to_the_originals() {
        let dir = scratch("kept");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("a.jpg"), b"A").unwrap();
        let kept = super::KeptCopies::new(unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap());
        let catalog = lightcraft_catalog::Catalog::default();
        let away = kept.clone().turned().unused(&catalog);
        let back = kept.unused(&catalog);
        kept.remove().unwrap();
        let (after_back, original) = (b.exists(), a.join("a.jpg").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!away && back);
        assert!(!after_back && original);
    }

    /// Stopped part-way, the copy leaves nothing at the destination and every original in place.
    #[test]
    fn a_stopped_copy_leaves_only_the_originals() {
        let dir = scratch("stopped");
        let (a, b) = (dir.join("trip"), dir.join("dest/trip"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        for n in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(a.join(n), vec![7u8; 3 << 20]).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let r = move_folder_across_volumes(
            &a,
            &b,
            &CopyWatch { expected: &[], cancel: &cancel, progress: &|done, total, _| cancel.store(done > total / 2, Ordering::Relaxed) },
        );
        let (kept, left) = (names(&a), names(&dir.join("dest")));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.map(|_| ()).unwrap_err().to_string(), COPY_STOPPED);
        assert_eq!(kept, ["a.jpg", "b.jpg", "c.jpg"]);
        assert!(left.is_empty(), "nothing left at the destination: {left:?}");
    }

    /// A file edited, added or removed after the copy shows, and so does a copy that went missing, so neither a stale nor
    /// a broken copy is taken for the folder.
    #[test]
    fn a_change_after_the_copy_is_noticed() {
        let dir = scratch("noticed");
        type Change = fn(&std::path::Path, &std::path::Path);
        let changes: [Change; 4] = [
            |a, _| std::fs::write(a.join("a.xmp"), b"edited").unwrap(),
            |a, _| std::fs::write(a.join("sub/new.xmp"), b"new").unwrap(),
            |a, _| std::fs::remove_file(a.join("a.xmp")).unwrap(),
            |_, b| std::fs::remove_file(b.join("a.xmp")).unwrap(),
        ];
        let seen = changes.map(|change| {
            let (a, b) = (dir.join("trip"), dir.join("copy"));
            std::fs::create_dir_all(a.join("sub")).unwrap();
            std::fs::write(a.join("a.xmp"), b"old").unwrap();
            let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap();
            let before = unwatched(|w| copied.still_whole(w)).is_ok();
            change(&a, &b);
            let after = unwatched(|w| copied.still_whole(w)).is_ok();
            std::fs::remove_dir_all(&a).unwrap();
            std::fs::remove_dir_all(&b).unwrap();
            (before, after)
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(seen, [(true, false); 4]);
    }

    /// A link that took the place of a folder inside leads to files outside: the copy isn't taken for the folder, and
    /// nothing behind the link is removed, though the files there are the very ones that were copied.
    #[cfg(unix)]
    #[test]
    fn nothing_behind_a_link_put_in_a_folders_place_is_removed() {
        let dir = scratch("swapped");
        let (a, outside) = (dir.join("trip"), dir.join("outside"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("sub/a.jpg"), b"A").unwrap();
        let copied = unwatched(|w| move_folder_across_volumes(&a, &dir.join("copy"), w)).unwrap();
        std::fs::rename(a.join("sub"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, a.join("sub")).unwrap();
        let whole = unwatched(|w| copied.still_whole(w)).is_ok();
        let removed = copied.remove_originals();
        let there = outside.join("a.jpg").exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!whole && removed.is_err());
        assert!(there, "the file behind the link stays");
    }

    /// A link to the other file of a pair, or to its folder, doesn't stand in for it: that file is the last one and stays,
    /// whichever side is cleaned up.
    #[cfg(unix)]
    #[test]
    fn a_link_to_the_other_side_does_not_stand_in_for_a_file() {
        use std::os::unix::fs::symlink;
        let dir = scratch("linked");
        let seen = [false, true].map(|whole_folder| {
            [false, true].map(|back| {
                let (a, b) = (dir.join("trip"), dir.join("copy"));
                std::fs::create_dir_all(&a).unwrap();
                std::fs::write(a.join("a.jpg"), b"A").unwrap();
                let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w)).unwrap();
                let (stays, linked) = if back { (&b, &a) } else { (&a, &b) };
                if whole_folder {
                    std::fs::remove_dir_all(linked).unwrap();
                    symlink(stays, linked).unwrap();
                } else {
                    std::fs::remove_file(linked.join("a.jpg")).unwrap();
                    symlink(stays.join("a.jpg"), linked.join("a.jpg")).unwrap();
                }
                let refused = if back { copied.remove_copies() } else { copied.remove_originals() }.is_err();
                let there = std::fs::read(stays.join("a.jpg")).is_ok_and(|bytes| bytes == b"A");
                std::fs::remove_dir_all(&dir).unwrap();
                (refused, there)
            })
        });
        assert_eq!(seen, [[(true, true); 2]; 2]);
    }

    /// Stopped once a read-only folder was copied, or taken back whole, the copy goes all the same.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_read_only_folders_can_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("read-only");
        let (a, b) = (dir.join("trip"), dir.join("dest/trip"));
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        let mode = |m| ["one", "two"].iter().for_each(|d| std::fs::set_permissions(a.join(d), std::fs::Permissions::from_mode(m)).unwrap());
        for d in ["one", "two"] {
            std::fs::create_dir_all(a.join(d)).unwrap();
            std::fs::write(a.join(d).join(format!("{d}.jpg")), b"A").unwrap();
        }
        mode(0o555);
        // (at the second file the folder of the first is finished, whichever comes first)
        let (cancel, first) = (AtomicBool::new(false), std::cell::RefCell::new(String::new()));
        let stop = |_, _, name: &str| {
            let mut first = first.borrow_mut();
            if first.is_empty() {
                *first = name.to_string();
            }
            cancel.store(*first != name, Ordering::Relaxed);
        };
        let stopped = move_folder_across_volumes(&a, &b, &CopyWatch { expected: &[], cancel: &cancel, progress: &stop }).is_err();
        let after_stop = names(&dir.join("dest"));
        let taken_back = unwatched(|w| move_folder_across_volumes(&a, &b, w)).and_then(|c| c.remove_copies());
        let after_back = names(&dir.join("dest"));
        mode(0o755);
        super::remove_partial(&dir).unwrap();
        assert!(stopped && after_stop.is_empty(), "{after_stop:?}");
        taken_back.unwrap();
        assert!(after_back.is_empty(), "{after_back:?}");
    }

    /// A folder and a file with names at the length limit copy and are removed: the temporary names fit too.
    #[test]
    fn the_longest_names_move() {
        let dir = scratch("long");
        let (a, b) = (dir.join("t".repeat(255)), dir.join("dest").join("t".repeat(255)));
        let photo = format!("{}.jpg", "p".repeat(251));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(a.join(&photo), b"A").unwrap();
        let r = unwatched(|w| move_folder_across_volumes(&a, &b, w)).and_then(|c| c.remove_originals());
        let (arrived, gone) = (b.join(&photo).exists(), !a.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        r.unwrap();
        assert!(arrived && gone);
    }

    /// Dates, permissions and extended attributes (where Finder keeps its tags) go along, for a read-only file and
    /// for folders too.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn dates_permissions_and_attributes_go_along() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};
        use std::os::unix::fs::PermissionsExt;
        const TAG: &str = "user.lightcraft-test";
        let dir = scratch("attributes");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("sub/a.jpg"), b"A").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        // (tmpfs of an old kernel has no user attributes: the rest is checked all the same)
        let tagged = setxattr(a.join("sub/a.jpg"), TAG, b"red", XattrFlags::empty()).is_ok()
            && setxattr(a.join("sub"), TAG, b"blue", XattrFlags::empty()).is_ok();
        for (p, mode) in [("sub/a.jpg", 0o444), ("sub", 0o700), ("", 0o750)] {
            std::fs::File::open(a.join(p)).unwrap().set_modified(old).unwrap();
            std::fs::set_permissions(a.join(p), std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w));
        let of = |root: &std::path::Path, p: &str| {
            let m = std::fs::metadata(root.join(p)).unwrap();
            let mut tag = [0u8; 16];
            let n = getxattr(root.join(p), TAG, &mut tag).unwrap_or(0);
            (m.modified().unwrap(), m.permissions().mode() & 0o777, tag[..n].to_vec())
        };
        let both = ["sub/a.jpg", "sub", ""].map(|p| (of(&a, p), of(&b, p)));
        std::fs::remove_dir_all(&dir).unwrap();
        copied.unwrap();
        for (original, copy) in &both {
            assert_eq!(original, copy);
        }
        assert!(!tagged || !both[0].1.2.is_empty(), "the tag arrived");
    }

    /// A tag changed after the copy leaves the file's size and date as they were, but the copy has the old one: it isn't
    /// taken for the folder, and the original stays. What macOS notes when a file is opened is no such change.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn an_original_tagged_after_the_copy_is_kept() {
        use rustix::fs::{XattrFlags, setxattr};
        let dir = scratch("tagged");
        let tags: &[(&str, bool)] =
            if cfg!(target_os = "macos") { &[("user.tag", true), ("com.apple.lastuseddate#PS", false)] } else { &[("user.tag", true)] };
        for (tag, counts) in tags {
            let a = dir.join("trip");
            std::fs::create_dir_all(&a).unwrap();
            std::fs::write(a.join("a.jpg"), b"A").unwrap();
            let copied = unwatched(|w| move_folder_across_volumes(&a, &dir.join("copy"), w)).unwrap();
            let tagged = setxattr(a.join("a.jpg"), *tag, b"red", XattrFlags::empty()).is_ok();
            let whole = unwatched(|w| copied.still_whole(w)).is_ok();
            let removed = copied.remove_originals().is_ok();
            let there = a.join("a.jpg").exists();
            std::fs::remove_dir_all(&dir).unwrap();
            // (tmpfs of an old kernel has no user attributes)
            if tagged {
                assert_eq!((whole, removed, there), (!counts, !counts, *counts), "{tag}");
            }
        }
    }

    /// An access list goes along, and where the copy didn't get it, only its owner can open it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_copy_is_no_more_open_than_its_original() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("access-list");
        let (a, b) = (dir.join("trip"), dir.join("copy"));
        std::fs::create_dir_all(&a).unwrap();
        for n in ["a.jpg", "other.jpg"] {
            std::fs::write(a.join(n), b"A").unwrap();
            std::fs::set_permissions(a.join(n), std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        // the owner may write, user 12345 may read, the group may do nothing: (tag, rights, id) for each, and the mask
        let mut list = 2u32.to_le_bytes().to_vec();
        for (tag, rights, id) in [(1u16, 6u16, u32::MAX), (2, 4, 12345), (4, 0, u32::MAX), (0x10, 4, u32::MAX), (0x20, 0, u32::MAX)] {
            list.extend([tag.to_le_bytes(), rights.to_le_bytes()].concat());
            list.extend(id.to_le_bytes());
        }
        // (macOS has no such lists: any attribute shows there what happens without it)
        let name = if cfg!(target_os = "linux") { super::ACCESS_LIST } else { "user.list" };
        let listed = setxattr(a.join("a.jpg"), name, &list, XattrFlags::empty()).is_ok();
        let copied = unwatched(|w| move_folder_across_volumes(&a, &b, w));
        let mode = |n: &str| std::fs::metadata(b.join(n)).unwrap().permissions().mode() & 0o777;
        let mut buf = [0u8; 256];
        let arrived = getxattr(b.join("a.jpg"), name, &mut buf).map(|n| buf[..n].to_vec());
        let with = mode("a.jpg");
        let without = ["a.jpg", "other.jpg"].map(|n| {
            let _ = rustix::fs::removexattr(b.join(n), name);
            std::fs::set_permissions(b.join(n), std::fs::Permissions::from_mode(0o640)).unwrap();
            super::stay_private_without(name, &a.join(n), &b.join(n), &std::fs::metadata(a.join(n)).unwrap()).unwrap();
            mode(n)
        });
        std::fs::remove_dir_all(&dir).unwrap();
        copied.unwrap();
        // (a drive without access lists: nothing to lose)
        if listed {
            assert_eq!((arrived.unwrap(), with), (list, 0o640));
            assert_eq!(without, [0o600, 0o640], "only the one that had a list is closed");
        }
    }

    /// A list the destination gives to everything made in it names people the original kept out: the copy has none of it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_inherits_no_access_list() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};
        let dir = scratch("inherited-list");
        let (a, share) = (dir.join("trip"), dir.join("share"));
        std::fs::create_dir_all(a.join("day")).unwrap();
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(a.join("day/a.jpg"), b"A").unwrap();
        // everybody may read what is made here, user 12345 by name: (tag, rights, id) for each, and the mask
        let mut list = 2u32.to_le_bytes().to_vec();
        for (tag, rights, id) in [(1u16, 7u16, u32::MAX), (2, 5, 12345), (4, 5, u32::MAX), (0x10, 5, u32::MAX), (0x20, 5, u32::MAX)] {
            list.extend([tag.to_le_bytes(), rights.to_le_bytes()].concat());
            list.extend(id.to_le_bytes());
        }
        let listed = setxattr(&share, super::DEFAULT_LIST, &list, XattrFlags::empty()).is_ok();
        let has = |p: &std::path::Path, list: &str| getxattr(p, list, &mut [0u8; 256]).is_ok();
        std::fs::write(share.join("probe"), b"").unwrap();
        let inherits = has(&share.join("probe"), super::ACCESS_LIST);
        let copied = unwatched(|w| move_folder_across_volumes(&a, &share.join("trip"), w));
        // (and a file put into a folder that has such a list already, as a step back does)
        let single = super::copy_checked(&a.join("day/a.jpg"), &share.join("b.jpg"), &|_| Ok(()));
        let left: Vec<_> = ["trip", "trip/day", "trip/day/a.jpg", "b.jpg"]
            .into_iter()
            .filter(|p| [super::ACCESS_LIST, super::DEFAULT_LIST].iter().any(|list| has(&share.join(p), list)))
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        copied.unwrap();
        single.unwrap();
        assert_eq!(listed, inherits);
        assert!(left.is_empty(), "{left:?}");
    }

    /// Before the originals can go, every folder of the copy and the one it is in are on disk, so a power cut can't take
    /// the copies' names.
    #[cfg(unix)]
    #[test]
    fn the_folders_of_a_copy_are_synced() {
        let syncs = lightcraft_catalog::safe_file::syncs_on_this_thread;
        let dir = scratch("synced");
        let a = dir.join("trip");
        std::fs::create_dir_all(a.join("one/two")).unwrap();
        std::fs::write(a.join("one/two/a.jpg"), b"A").unwrap();
        let before = syncs();
        unwatched(|w| move_folder_across_volumes(&a, &dir.join("copy"), w)).unwrap();
        let (files, folders, parent) = (1, 3, 1);
        let seen = syncs() - before;
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(seen >= files + folders + parent, "{seen}");
    }
}

#[cfg(test)]
mod move_across_volumes_tests {
    use super::{RealFs, move_across_volumes_with};

    /// The original is still there while the copy's name is flushed, so a disk that fails at that moment leaves the
    /// photo where it was, and only there.
    #[test]
    fn a_failed_flush_of_the_new_name_keeps_the_original() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-move-failed-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir)?;
        let (a, b) = (dir.join("a.raw"), dir.join("b.raw"));
        std::fs::write(&a, b"photo")?;
        let mut at_the_flush = None;
        let moved = move_across_volumes_with(&RealFs, &a, &b, |name| {
            at_the_flush = Some((a.exists(), name == b && b.exists()));
            Err(std::io::Error::other("the disk failed"))
        });
        let (original, copy_stays) = (std::fs::read(&a), b.exists());
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(at_the_flush, Some((true, true)), "the original and the copy are both there at the flush");
        assert_eq!(moved.map_err(|e| e.to_string()), Err("the disk failed".to_string()));
        assert_eq!(original?, b"photo");
        assert!(!copy_stays, "the copy is dropped, so the photo isn't in two places");
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod open_regular_tests {
    use super::{MoveFs, RealFs, move_across_volumes, open_regular, respell_through_temp, same_contents};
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

    /// The original goes only once the copy and its name are flushed, both in the way a share takes.
    #[test]
    fn a_move_to_another_disk_flushes_the_copy_and_its_folder() -> std::io::Result<()> {
        use lightcraft_catalog::safe_file::syncs_on_this_thread;
        let dir = std::env::temp_dir().join(format!("lc-move-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir)?;
        let (a, b, c) = (dir.join("a.raw"), dir.join("b.raw"), dir.join("c.raw"));
        std::fs::write(&a, b"photo")?;
        let start = syncs_on_this_thread();
        RealFs.copy_no_replace(&a, &b)?;
        let copied = syncs_on_this_thread();
        move_across_volumes(&RealFs, &a, &c)?;
        let moved = syncs_on_this_thread();
        assert!(!a.exists() && c.exists());
        std::fs::remove_dir_all(&dir)?;
        assert!(moved - copied > copied - start, "the folder is flushed too");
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
