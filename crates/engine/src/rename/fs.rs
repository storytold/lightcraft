use super::sidecar::PacketVersion;
use super::{HashMap, HashSet, Path, PathBuf, SidecarNaming};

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
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return true };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        match std::fs::read_dir(dir) {
            Ok(entries) => entries.flatten().any(|e| e.file_name() == name),
            Err(_) => true,
        }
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
        let mut file = std::fs::File::open(path)?;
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
            // holding both `IMG.JPG` and `img.jpg`, both entries are listed). Either may be the
            // listed one: the answer must not depend on the argument order.
            let (Some(dir), Some(name_a), Some(name_b)) = (b.parent(), a.file_name(), b.file_name()) else { return false };
            let respelled = name_a.to_string_lossy().to_lowercase() == name_b.to_string_lossy().to_lowercase();
            if !respelled || a.parent() != Some(dir) || ma.len() != mb.len() || ma.modified().ok() != mb.modified().ok() {
                return false;
            }
            let Ok(entries) = std::fs::read_dir(dir) else { return false };
            let (mut listed_a, mut listed_b) = (false, false);
            for e in entries.flatten() {
                let name = e.file_name();
                listed_a |= name == name_a;
                listed_b |= name == name_b;
            }
            !(listed_a && listed_b)
        }
    }

    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // A hard link fails when `b` exists — even if it appeared since the check above — so
        // nothing is ever replaced. Volumes without hard links (FAT, some network shares) fall back
        // to a plain rename after the check.
        match std::fs::hard_link(a, b) {
            Ok(()) => std::fs::remove_file(a).inspect_err(|_| {
                // both names are the same file: dropping the new one loses nothing
                let _ = std::fs::remove_file(b);
            }),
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
        let copied = (|| {
            let mut from = open_regular(a, &checked)?;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&partial)?;
            crate::import_move::copy_in_chunks(&mut from, &mut f)?;
            f.sync_all()
        })();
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

/// Opens `a` for reading and checks the open handle is the regular file `checked` (the
/// `symlink_metadata` of `a` taken before): the path check alone can be outrun by a swap for a
/// link, whose target the open would follow.
fn open_regular(a: &Path, checked: &std::fs::Metadata) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // FILE_FLAG_OPEN_REPARSE_POINT: a symbolic link is opened itself, and then refused below
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    let file = options.open(a)?;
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

/// `inner`, with the question "is this sidecar a file?" answered from one listing of each folder
/// that many photos leave ([`LIST_FOLDER_AT`]) where the listing can vouch for a "no": the folder was
/// listed whole, and its names are all ASCII (a file system may treat other names alike in other
/// cases), and the name is a plain one ([`crate::sync::plain_name`], no device names). A name the
/// listing holds (in any case), a folder not listed or not listed whole, and every other question
/// go to `inner` as before. A sidecar a move or copy brings into a listed folder is added to its names.
pub(super) struct ListedSources<'a> {
    inner: &'a dyn MoveFs,
    /// folder → the `.xmp` names in it, lower-cased.
    pub(super) folders: std::cell::RefCell<HashMap<PathBuf, HashSet<String>>>,
}

impl<'a> ListedSources<'a> {
    pub(super) fn new(inner: &'a dyn MoveFs, moves: &[(String, String)]) -> Self {
        Self::with_budget(inner, moves, LIST_ENTRIES_AT_MOST)
    }

    /// As [`Self::new`], with at most `budget` directory entries listed over all folders.
    pub(super) fn with_budget(inner: &'a dyn MoveFs, moves: &[(String, String)], mut budget: usize) -> Self {
        let mut leaving: HashMap<&Path, usize> = HashMap::new();
        for (from, _) in moves {
            if let Some(dir) = Path::new(from).parent().filter(|d| !d.as_os_str().is_empty()) {
                *leaving.entry(dir).or_default() += 1;
            }
        }
        let mut folders = HashMap::new();
        for (dir, n) in leaving {
            if n < LIST_FOLDER_AT {
                continue;
            }
            let Some(names) = inner.list_dir(dir, budget) else { continue };
            // (an override that lists more than the budget it was given breaks the contract: not trusted)
            let Some(left) = budget.checked_sub(names.len()) else { continue };
            budget = left;
            // (any name that is no ASCII text: the listing can't say what another name's other case is)
            let xmp: Option<HashSet<String>> = names
                .iter()
                .map(|n| n.to_str().filter(|n| n.is_ascii()).map(str::to_ascii_lowercase))
                .collect::<Option<Vec<_>>>()
                .map(|v| v.into_iter().filter(|n| n.ends_with(".xmp")).collect());
            if let Some(xmp) = xmp {
                folders.insert(dir.to_path_buf(), xmp);
            }
        }
        ListedSources { inner, folders: std::cell::RefCell::new(folders) }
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
            }
            Some(_) => {}
            None => {
                folders.remove(dir);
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
            self.arrived(b);
        }
        moved
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let copied = self.inner.copy_no_replace(a, b);
        if copied.is_ok() {
            self.arrived(b);
        }
        copied
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.inner.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.inner.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.inner.listed(p)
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

/// Whether files `a` and `b` hold the same bytes: lengths first, then 1 MiB chunks at a time, so
/// a large raw or video is never read into memory whole.
pub(super) fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    const CHUNK: usize = 1 << 20;
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba.get(..n) != bb.get(..m) {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// Fill `buf` from `r` as far as the file goes; the number of bytes read (less than the buffer
/// only at the end of the file).
fn read_full(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buf.get_mut(filled..).filter(|r| !r.is_empty()) {
        match r.read(rest) {
            Ok(0) => break,
            Ok(k) => filled = filled.saturating_add(k),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// `from` → `to` differs only in letter case and `to` is that very file (a case-insensitive
/// volume): the rename must go through a temporary name.
pub(super) fn is_respelling(fs: &dyn MoveFs, from: &Path, to: &Path) -> bool {
    from != to && folded_path(&from.to_string_lossy()) == folded_path(&to.to_string_lossy()) && fs.exists(to) && fs.same_file(from, to)
}

/// Windows accepts both separators; spelling differences must not hide file identity.
pub(super) fn folded_path(path: &str) -> String {
    if cfg!(windows) { path.replace('\\', "/").to_lowercase() } else { path.to_lowercase() }
}

/// Rename `a` to `b` without ever replacing a file; a change of letter case only goes through a
/// unique temporary name so case-insensitive volumes see a real change.
pub(super) fn move_one(fs: &dyn MoveFs, a: &Path, b: &Path) -> std::io::Result<()> {
    if !is_respelling(fs, a, b) {
        return fs.rename_no_replace(a, b);
    }
    let tmp = (0..1000u32)
        .map(|k| a.with_file_name(format!(".lc-rename-{}-{k}", std::process::id())))
        .find(|t| !fs.exists(t))
        .ok_or_else(|| std::io::Error::other("no free temporary name"))?;
    fs.rename_no_replace(a, &tmp)?;
    fs.rename_no_replace(&tmp, b).map_err(|e| match fs.rename_no_replace(&tmp, a) {
        Ok(()) => e,
        Err(e2) => std::io::Error::other(format!("{e}; it could not be given its old name back either ({e2}): it is now {}", tmp.display())),
    })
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
    use super::open_regular;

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
}
