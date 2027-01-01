//! Never write over an original: exports, renders and other files LightCraft writes for the user
//! must not land on a catalogued photo's own file (or its XMP sidecar), whatever the conflict
//! setting or exact path asked for. [`OriginalGuard`] is a snapshot of the library's originals
//! that answers "would writing here replace one?" by file identity (the same file under another
//! spelling, through `..`, a link or a case-insensitive volume counts), not by comparing strings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(not(any(unix, windows)))]
use std::time::SystemTime;

use lightcraft_catalog::safe_file::{same_file, same_file_strict};
use lightcraft_catalog::{Catalog, Source};

/// The directory entry a screenshot is about to write, pinned at request admission.
///
/// A later write must not replace a path that was absent when the request was admitted (for
/// example a photo imported while the capture was waiting), nor a destination that was replaced by
/// another file in the meantime. [`Session::revalidate_write_target`] checks this immediately
/// before the write, and an absent destination is then published with create-new semantics.
#[derive(Clone, Debug)]
pub struct WriteTarget {
    path: String,
    state: WriteTargetState,
    /// The canonical parent folder at admission, when it existed: a retargeted parent symlink is a
    /// different destination even when the file name is unchanged.
    parent: Option<PathBuf>,
}

#[derive(Clone, Debug)]
enum WriteTargetState {
    /// The directory entry did not exist at admission.
    Absent,
    /// The directory entry existed; this is its identity (not its contents).
    Existing(FileIdentity),
}

/// The volume and file ID of the file `path` names, following a symlink. Opened without read
/// access, so a file that denies reading, or that another program holds open, still has one.
#[cfg(windows)]
fn windows_file_id(path: &Path) -> Option<(u64, [u8; 16])> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().access_mode(0).open(path).ok()?;
    lightcraft_catalog::safe_file::open_file_id(&file)
}

/// Best-effort identity of a directory entry, from `symlink_metadata`: replacing the entry with a
/// different file or a symlink changes it, but a hard link to the same file (another name for the
/// pinned file) does not. Unix uses device + inode; Windows uses the canonical path, length and
/// creation time plus the file ID; other platforms use a canonical/len/mtime fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    canonical: PathBuf,
    #[cfg(windows)]
    len: u64,
    #[cfg(windows)]
    created: u64,
    /// The ID of the file the entry names (through a symlink), or `None` when the file system
    /// reports none. NTFS tunneling gives a file created under a name deleted or renamed away
    /// seconds earlier the old creation time, but not the old ID. It only adds to the fields
    /// above: FAT can reuse one. An ID readable at admission and not at write time (or the
    /// reverse) is a change.
    #[cfg(windows)]
    file_id: Option<(u64, [u8; 16])>,
    #[cfg(not(any(unix, windows)))]
    canonical: PathBuf,
    #[cfg(not(any(unix, windows)))]
    len: u64,
    #[cfg(not(any(unix, windows)))]
    modified: Option<SystemTime>,
}

impl FileIdentity {
    fn of(path: &Path, meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Self { dev: meta.dev(), ino: meta.ino() }
        }
        #[cfg(windows)]
        {
            // Stable metadata that changes when a different file replaces the entry, which keeps
            // same-length in-place content edits (same creation time and length) overwritable.
            use std::os::windows::fs::MetadataExt;
            Self {
                canonical: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
                len: meta.len(),
                created: meta.creation_time(),
                file_id: windows_file_id(path),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self { canonical: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()), len: meta.len(), modified: meta.modified().ok() }
        }
    }
}

impl WriteTarget {
    /// The destination path as the request named it.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Was the directory entry absent at admission? Such a destination is published with
    /// create-new semantics, never with the overwriting writer.
    pub fn was_absent(&self) -> bool {
        matches!(&self.state, WriteTargetState::Absent)
    }
}

/// The library's originals and their sidecars, looked up by file name.
#[derive(Debug, Default)]
pub struct OriginalGuard {
    /// lower-case file name → (path on disk, what it is: "the original of IMG_1.CR3", …)
    by_name: HashMap<String, Vec<(PathBuf, String)>>,
    /// Every indexed entry, built on the first identity check: a hard link may name an original
    /// differently from the catalogued path.
    others: std::sync::OnceLock<Vec<(PathBuf, String)>>,
    /// The indexed entries that are symlinks, by the lower-case name of the file they resolve to.
    /// Built once per guard from folder listings (no per-file open), so checking an existing
    /// target is a lookup by its own resolved name, not a `read_link` per original (#3533).
    symlinks: std::sync::OnceLock<HashMap<String, Vec<(PathBuf, String)>>>,
    /// During publication, cache only the names of links, never their destinations.
    slideshow: Option<HashMap<PathBuf, FolderLinks>>,
}

type FolderStamp = (u64, u128, i64, i64);

#[derive(Debug, Default)]
struct FolderLinks {
    stamp: Option<FolderStamp>,
    entries: Vec<(PathBuf, String)>,
    unreadable: Option<std::io::Error>,
}

/// Follow parent links. A directory replacement changes its identity, and changing
/// an entry changes ctime even when another program puts the old mtime back.
/// Don't reuse a listing from the current clock tick or without a change time.
#[cfg(unix)]
fn folder_stamp(folder: &Path) -> Option<FolderStamp> {
    use std::os::unix::fs::MetadataExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let m = std::fs::metadata(folder).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    (m.ino() != 0 && m.ctime() > 0 && (m.ctime() as u64).saturating_add(1) < now).then_some((m.dev(), u128::from(m.ino()), m.ctime(), m.ctime_nsec()))
}

#[cfg(windows)]
fn folder_stamp(folder: &Path) -> Option<FolderStamp> {
    use lightcraft_catalog::safe_file::{open_file_change_time, open_file_id};
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder).ok()?;
    let (volume, id) = open_file_id(&file)?;
    let changed = open_file_change_time(&file)?;
    let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    (age.as_secs() > 1).then_some((volume, u128::from_le_bytes(id), changed, 0))
}

#[cfg(not(any(unix, windows)))]
fn folder_stamp(_: &Path) -> Option<FolderStamp> {
    None
}

impl FolderLinks {
    /// A folder that cannot be listed may still allow individual lookups.
    /// Distinguish an absent entry from one whose type we cannot determine.
    fn probe(&mut self, folder: &Path, index: &HashMap<String, Vec<(PathBuf, String)>>, stamp: Option<FolderStamp>) {
        use std::io::ErrorKind;
        *self = Self::default();
        for entry in index.values().flatten().filter(|(p, _)| folder_of(p) == folder) {
            match std::fs::symlink_metadata(&entry.0) {
                Ok(m) if m.is_symlink() => self.entries.push(entry.clone()),
                Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => self.unreadable = Some(e),
                _ => {}
            }
        }
        if self.unreadable.is_none() {
            self.stamp = stamp;
        }
    }

    /// Retain just the catalogued link paths. Their destinations can change
    /// without any change to the directory that holds the link itself.
    fn refresh(&mut self, folder: &Path, index: &HashMap<String, Vec<(PathBuf, String)>>) -> std::io::Result<()> {
        let stamp = folder_stamp(folder);
        if stamp.is_some() && self.stamp == stamp {
            return Ok(());
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type().is_ok_and(|t| !t.is_symlink()) {
                continue;
            }
            // macOS may list a different Unicode spelling from the catalogued path.
            // Ask the filesystem which of this folder's catalogued paths are links.
            #[cfg(target_os = "macos")]
            if !entry.file_name().is_ascii() {
                self.probe(folder, index, stamp);
                return Ok(());
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            entries.extend(index.get(&name).into_iter().flatten().filter(|(p, _)| folder_of(p) == folder).cloned());
        }
        self.entries = entries;
        self.unreadable = None;
        self.stamp = stamp;
        Ok(())
    }
}

impl OriginalGuard {
    /// The originals of every photo in `catalog`.
    pub fn new(catalog: &Catalog) -> Self {
        let mut g = Self::default();
        for p in catalog.photos() {
            if let Source::File { path } = &p.source {
                g.add(Path::new(path), &p.file_name);
            }
        }
        g
    }

    /// Protect `path` (an original named `label`) and its sidecars (`IMG_1.xmp`, `IMG_1.CR3.xmp`).
    pub fn add(&mut self, path: &Path, label: &str) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { return };
        self.others = std::sync::OnceLock::new();
        self.slideshow = None;
        self.symlinks = std::sync::OnceLock::new();
        let mut put = |file: String, p: PathBuf, what: String| self.by_name.entry(file.to_lowercase()).or_default().push((p, what));
        put(name.clone(), path.to_path_buf(), format!("the original of {label}"));
        // every sidecar name the reader accepts (`.xmp`, `.XMP`, `.Xmp`, a recased photo extension), not only lowercase ones
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        put(format!("{stem}.xmp"), path.with_extension("xmp"), format!("the XMP sidecar of {label}"));
        put(format!("{name}.xmp"), PathBuf::from(format!("{}.xmp", path.to_string_lossy())), format!("the XMP sidecar of {label}"));
        for c in crate::sidecar::sidecar_candidates(&path.to_string_lossy(), crate::sidecar::SidecarNaming::Stem) {
            if let Some(file) = c.file_name().map(|n| n.to_string_lossy().to_string()) {
                put(file, c, format!("the XMP sidecar of {label}"));
            }
        }
    }

    /// Also protect everything `other` protects: an export that waited its turn keeps the originals of
    /// the library it was asked for in, which may not be the one open when it starts (issue #2965).
    pub fn include(&mut self, other: &OriginalGuard) {
        for (name, files) in &other.by_name {
            let mine = self.by_name.entry(name.clone()).or_default();
            for f in files {
                if !mine.contains(f) {
                    mine.push(f.clone());
                }
            }
        }
        // as `add`: the indexes built by earlier checks don't know the entries taken from `other`
        self.others = std::sync::OnceLock::new();
        self.slideshow = None;
        self.symlinks = std::sync::OnceLock::new();
    }

    /// The preflight after rendering needs a fresh snapshot, even before the first overwrite.
    pub(crate) fn begin_slideshow_commit(&mut self) {
        self.symlinks.take();
        self.slideshow = None;
    }

    /// Reserve missing originals as well as existing ones. Otherwise the library
    /// could adopt the new output, and JPEG rollback would have to leave it there.
    pub(crate) fn check_slideshow_target(&mut self, target: &Path, staging: &Path) -> Result<(), String> {
        // Share the listing across preflight, but follow links again for each target.
        if self.slideshow.is_none() {
            self.refresh_slideshow_links();
        }
        self.check_slideshow_access(target)?;
        match std::fs::symlink_metadata(target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return self.check_new(target, Some(staging)),
            Err(e) => return Err(format!("{}: {e}", target.display())),
            // Replacing a link removes the entry itself, even if its referent is missing.
            Ok(m) if m.is_symlink() => self.check_new(target, Some(staging))?,
            _ => {}
        }
        self.check(target)
    }

    pub(crate) fn recheck_slideshow_target(&mut self, target: &Path, staging: &Path) -> Result<(), String> {
        self.refresh_slideshow_links();
        self.check_slideshow_target(target, staging)
    }

    /// Moving a relative link into staging can change what it points at. Undo and
    /// cleanup move the link itself, so only library paths using that entry matter.
    pub(crate) fn recheck_saved_slide(&mut self, saved: &Path, staging: &Path) -> Result<(), String> {
        self.refresh_slideshow_links();
        if saved.is_symlink() {
            self.check_slideshow_access(saved)?;
            return self.check_new(saved, Some(staging));
        }
        self.check_slideshow_target(saved, staging)
    }

    /// Undo removes only a verified output. It does not publish to a free name.
    pub(crate) fn check_slideshow_removal(&mut self, target: &Path) -> Result<(), String> {
        if let Err(e) = std::fs::symlink_metadata(target) {
            if e.kind() == std::io::ErrorKind::NotFound {
                return self.check_new(target, None);
            }
            return Err(format!("{}: {e}", target.display()));
        }
        self.refresh_slideshow_links();
        self.check_slideshow_access(target)?;
        self.check(target)
    }

    /// A library link may have adopted a published slide since the last check.
    fn check_slideshow_access(&self, target: &Path) -> Result<(), String> {
        for (folder, links) in self.slideshow.iter().flatten() {
            if let Some(e) = &links.unreadable {
                return Err(format!(
                    "{}: cannot check library files in {} ({e}). Restore access to this folder and retry.",
                    target.display(),
                    folder.display()
                ));
            }
        }
        Ok(())
    }

    /// A plain original can become a link between slides. Re-list changed folders
    /// and follow all known links again, including previously dangling ones.
    fn refresh_slideshow_links(&mut self) {
        let folders = self.slideshow.get_or_insert_with(|| {
            let mut folders = HashMap::new();
            for (p, _) in self.by_name.values().flatten() {
                let folder = folder_of(p);
                if !folders.contains_key(folder) {
                    folders.insert(folder.to_owned(), FolderLinks::default());
                }
            }
            folders
        });
        for (folder, links) in folders {
            if let Err(e) = links.refresh(folder, &self.by_name) {
                if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) {
                    *links = FolderLinks::default();
                    continue;
                }
                links.probe(folder, &self.by_name, folder_stamp(folder));
            }
        }
    }

    /// `Err` (a message for the user) when writing `target` would replace a protected file, or
    /// create a protected sidecar that isn't there yet.
    pub fn check(&self, target: &Path) -> Result<(), String> {
        self.check_target(target, false)
    }

    /// [`Self::check`] plus hard links: a screenshot target must not replace an original reached
    /// through a link with a different name. The per-entry identity scan is limited to this
    /// long-lived, user-visible destination check, not every ordinary export overwrite.
    pub fn check_identity(&self, target: &Path) -> Result<(), String> {
        self.check_target(target, true)
    }

    fn check_target(&self, target: &Path, hard_links: bool) -> Result<(), String> {
        if std::fs::symlink_metadata(target).is_err() {
            return self.check_new(target, None); // nothing there to replace
        }
        let mut names: Vec<String> = target.file_name().map(|n| n.to_string_lossy().to_lowercase()).into_iter().collect();
        if let Some(n) = std::fs::canonicalize(target).ok().and_then(|c| c.file_name().map(|n| n.to_string_lossy().to_lowercase())) {
            names.push(n);
        }
        // The identity check refuses a target whose file identity cannot be read, so an unreadable
        // hard link to an original is not taken for an ordinary file.
        let refuse_if_same = |p: &Path, what: &str, strict: bool| -> Result<(), String> {
            let same = if strict {
                same_file_strict(p, target).map_err(|e| {
                    format!(
                        "{}: LightCraft cannot tell whether this is {what} in the library ({e}) and never writes over an original (choose another folder or file name)",
                        target.display()
                    )
                })?
            } else {
                same_file(p, target)
            };
            if same {
                return Err(format!(
                    "{} is {what} in the library: LightCraft never writes over an original (choose another folder or file name)",
                    target.display()
                ));
            }
            Ok(())
        };
        for n in &names {
            for (p, what) in self.by_name.get(n).into_iter().flatten() {
                refuse_if_same(p, what, hard_links)?;
            }
        }
        if hard_links {
            // A hard link shares no name with its original, so the identity check compares the
            // target with every indexed entry (screenshots only, not every export overwrite). The
            // list is built once per guard, not once per target.
            let others = self.others.get_or_init(|| self.by_name.values().flatten().cloned().collect());
            for (p, what) in others {
                refuse_if_same(p, what, hard_links)?;
            }
            return Ok(());
        }
        if let Some(folders) = &self.slideshow {
            // An inaccessible catalogued link could name this existing output too.
            for (p, what) in folders.values().flat_map(|links| &links.entries) {
                refuse_if_same(p, what, true)?;
            }
            return Ok(());
        }
        // An imported symlink can have a different name from the file it points to, and a write to
        // that file would change what the library reads. Its resolved name equals the target's
        // resolved name, so ordinary exports only look up the target's own names.
        let symlinks = self.symlinks.get_or_init(|| self.resolve_symlinks());
        for n in &names {
            for (p, what) in symlinks.get(n).into_iter().flatten() {
                refuse_if_same(p, what, hard_links)?;
            }
        }
        Ok(())
    }

    /// The indexed entries that are symlinks, keyed by the lower-case name of the file each one
    /// resolves to. Each folder is listed once; only the entries the listing reports as symlinks
    /// are resolved, so a library of plain files costs one listing per folder. A folder that is
    /// there but can't be listed has each of its entries asked instead.
    fn resolve_symlinks(&self) -> HashMap<String, Vec<(PathBuf, String)>> {
        let mut by_folder: HashMap<&Path, Vec<(String, &PathBuf, &String)>> = HashMap::new();
        for (p, what) in self.by_name.values().flatten() {
            if let Some(name) = p.file_name() {
                by_folder.entry(folder_of(p)).or_default().push((name.to_string_lossy().to_lowercase(), p, what));
            }
        }
        let mut out: HashMap<String, Vec<(PathBuf, String)>> = HashMap::new();
        for (folder, entries) in by_folder {
            let listed = std::fs::read_dir(folder).and_then(|listing| {
                let mut links = std::collections::HashSet::new();
                for e in listing {
                    let e = e?;
                    // an entry whose type can't be read is resolved below, like a link
                    if e.file_type().map_or(true, |t| t.is_symlink()) {
                        links.insert(e.file_name().to_string_lossy().to_lowercase());
                    }
                }
                Ok(links)
            });
            let links = match listed {
                Ok(links) if links.is_empty() => continue,
                Ok(links) => Some(links),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // gone: nothing to replace there
                Err(_) => None,
            };
            for (name, p, what) in entries {
                let is_link = match &links {
                    Some(links) => links.contains(&name),
                    None => std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()),
                };
                if !is_link {
                    continue;
                }
                let Some(resolved) = std::fs::canonicalize(p).ok().and_then(|c| c.file_name().map(|n| n.to_string_lossy().to_lowercase())) else {
                    continue; // a dangling link: no file for a write to replace through it
                };
                out.entry(resolved).or_default().push((p.clone(), what.clone()));
            }
        }
        out
    }

    /// A new file with a sidecar's name in that sidecar's folder would be read back as the
    /// photo's edits. A staged slideshow must also avoid missing originals, including dangling links.
    /// The folders are compared by identity, so `sub/../` or a link counts.
    fn check_new(&self, target: &Path, staging: Option<&Path>) -> Result<(), String> {
        if staging.is_none() && !is_xmp(target) {
            return Ok(());
        }
        let Some(name) = target.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return Ok(()) };
        let same_entry = |p: &Path| {
            same_file(folder_of(p), folder_of(target)) && (p.file_name() == target.file_name() || !staging.is_some_and(distinguishes_case))
        };
        let conflict = |what: &str| format!("{} would become {what} in the library (choose another folder or file name)", target.display());
        for (p, what) in self.by_name.get(&name).into_iter().flatten() {
            if same_entry(p) {
                return Err(conflict(what));
            }
        }
        if staging.is_some()
            && let Some(folders) = &self.slideshow
        {
            for (p, what) in folders.values().flat_map(|links| &links.entries) {
                let uses_target =
                    link_uses_entry(p, |dest| dest.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == name) && same_entry(dest))
                        .map_err(|e| format!("{}: cannot check {what} in the library through {} ({e})", target.display(), p.display()))?;
                if uses_target {
                    return Err(conflict(what));
                }
            }
        }
        Ok(())
    }
}

/// The private .lc-slides-* folder or .part file already exists beside the target.
/// Only allow a case-only difference when the filesystem distinguishes the two spellings.
fn distinguishes_case(staging: &Path) -> bool {
    let Some(name) = staging.file_name() else { return false };
    let upper = staging.with_file_name(name.to_ascii_uppercase());
    matches!(same_file_strict(staging, &upper), Ok(false)) && std::fs::symlink_metadata(staging).is_ok_and(|m| m.is_dir() || m.is_file())
}

/// A slide could replace an intermediate link as well as fill a missing endpoint.
/// Follow each hop relative to its own folder. Bound the walk in case of a cycle.
fn link_uses_entry(path: &Path, matches: impl Fn(&Path) -> bool) -> std::io::Result<bool> {
    use std::{fs, io};

    let mut path = path.to_owned();
    for _ in 0..64 {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_symlink() => {
                if matches(&path) {
                    return Ok(true);
                }
                path = folder_of(&path).join(fs::read_link(&path)?);
            }
            Ok(_) => return Ok(false),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(matches(&path)),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many symbolic links"))
}

fn is_xmp(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
}

/// The folder `path` is in (`.` for a bare file name).
fn folder_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

impl crate::Session {
    /// A guard over this library's originals (see [`OriginalGuard`]).
    pub fn original_guard(&self) -> OriginalGuard {
        OriginalGuard::new(&self.catalog)
    }

    /// `Err` when writing `path` would replace a catalogued photo's original or sidecar, or
    /// create one of its sidecars. A free path that isn't an `.xmp` (the usual case) is answered
    /// without building the guard over the whole library.
    pub fn check_write_target(&self, path: &str) -> Result<(), String> {
        let path = Path::new(path);
        if std::fs::symlink_metadata(path).is_err() {
            // `missing/../IMG_1.jpg` names an existing file once the writer creates `missing`, so a
            // `..` that cannot be resolved now cannot be checked: refuse it.
            if path.components().any(|c| c == std::path::Component::ParentDir) && std::fs::canonicalize(folder_of(path)).is_err() {
                return Err(format!("{}: the folder part has `..` components that cannot be resolved; use a path without them", path.display()));
            }
            if !is_xmp(path) {
                return Ok(()); // nothing there to replace, and no sidecar to create
            }
        }
        self.original_guard().check(path)
    }

    /// Pin the destination of a long-running write (a screenshot) now.
    ///
    /// The returned [`WriteTarget`] records whether the directory entry existed and, if so, its
    /// identity, plus the canonical parent folder. Pass it to [`Self::revalidate_write_target`]
    /// immediately before writing.
    pub fn pin_write_target(&self, path: &str) -> Result<WriteTarget, String> {
        let p = Path::new(path);
        let parent = p.parent().filter(|d| !d.as_os_str().is_empty()).and_then(|d| std::fs::canonicalize(d).ok());
        match std::fs::symlink_metadata(p) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // nothing there yet, but a new file with a photo's sidecar name would be read as its edits
                if is_xmp(p) {
                    self.original_guard().check(p)?;
                }
                Ok(WriteTarget { path: path.to_string(), state: WriteTargetState::Absent, parent })
            }
            Err(error) => Err(format!("{path}: {error}")),
            Ok(meta) => {
                // Refuse a catalogued original or sidecar (including a differently named hard
                // link) before the request is queued.
                self.original_guard().check_identity(p)?;
                Ok(WriteTarget { path: path.to_string(), state: WriteTargetState::Existing(FileIdentity::of(p, &meta)), parent })
            }
        }
    }

    /// Re-check a pinned target immediately before writing.
    ///
    /// An absent target must still be absent; an existing target must still name the same
    /// directory entry and must still pass the current catalog's original guard. A parent folder
    /// whose canonical path changed (a retargeted symlink) is refused too.
    pub fn revalidate_write_target(&self, target: &WriteTarget) -> Result<(), String> {
        if let Some(parent) = &target.parent {
            // Resolve the request's parent again: canonicalizing the saved resolved folder
            // would miss a directory symlink in the original path being retargeted.
            let now = Path::new(&target.path).parent().and_then(|path| std::fs::canonicalize(path).ok());
            match now {
                Some(now) if now == *parent => {}
                _ => {
                    return Err(format!(
                        "{}: the destination folder changed while the screenshot was being captured; refusing to write",
                        target.path
                    ));
                }
            }
        }
        match std::fs::symlink_metadata(&target.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => match &target.state {
                WriteTargetState::Absent => Ok(()),
                WriteTargetState::Existing(_) => {
                    Err(format!("{}: the file was removed while the screenshot was being captured; refusing to create it again", target.path))
                }
            },
            Err(error) => Err(format!("{}: {error}", target.path)),
            Ok(meta) => match &target.state {
                WriteTargetState::Absent => Err(format!("{} appeared while the screenshot was being captured; refusing to replace it", target.path)),
                WriteTargetState::Existing(identity) => {
                    if FileIdentity::of(Path::new(&target.path), &meta) != *identity {
                        return Err(format!("{} changed while the screenshot was being captured; refusing to replace the new file", target.path));
                    }
                    // The catalog may have gained this file as an original since admission.
                    self.original_guard().check_identity(Path::new(&target.path))
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{Op, Photo, PhotoId};

    #[test]
    fn originals_and_their_sidecars_are_protected_by_identity() {
        let d = std::env::temp_dir().join(format!("lc-originals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        std::fs::write(d.join("IMG_1.xmp"), b"<x/>").unwrap();
        std::fs::write(d.join("other.jpg"), b"other").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let g = OriginalGuard::new(&c);
        assert!(g.check(&orig).unwrap_err().contains("original of IMG_1.jpg"));
        assert!(g.check(&d.join("sub/../IMG_1.jpg")).is_err(), "another spelling of the same file");
        assert!(g.check(&d.join("IMG_1.xmp")).unwrap_err().contains("sidecar"));
        assert!(g.check(&d.join("other.jpg")).is_ok(), "an ordinary existing file");
        assert!(g.check(&d.join("new.jpg")).is_ok(), "a free name");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// #3533: an export overwrite looked every original up with `read_link`, minutes per file in a
    /// large Windows library. The symlinks are now found from folder listings, once per guard, and
    /// a symlinked original under another name is still refused.
    #[test]
    fn an_original_symlinked_under_another_name_is_found_from_folder_listings() {
        let d = std::env::temp_dir().join(format!("lc-originals-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        std::fs::write(d.join("out/other.jpg"), b"other").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
            return;
        }
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: link.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        // Many originals in folders that aren't there: one failed listing each, not a lookup per file.
        for i in 0..5000 {
            let p = Photo::new(
                PhotoId(i + 2),
                Source::File { path: d.join(format!("gone/{}/IMG_{i}.jpg", i % 50)).to_string_lossy().to_string() },
                &format!("IMG_{i}.jpg"),
                "JPEG",
                10,
                10,
                "2026-01-01",
            );
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let g = OriginalGuard::new(&c);
        assert!(g.check(&real).unwrap_err().contains("original of IMG_1.jpg"), "the file the library reads through the link");
        assert!(g.check(&d.join("out/other.jpg")).is_ok(), "an ordinary existing file");
        let symlinks = g.symlinks.get().expect("built by the first existing target");
        assert_eq!(symlinks.values().flatten().count(), 1, "only the symlink is resolved: {symlinks:?}");
        assert!(g.others.get().is_none(), "an export overwrite doesn't scan every original");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The symlink index is built by the first check; an original added after it must still be
    /// found, so `add` drops the index and the next check builds it again.
    #[test]
    fn a_symlinked_original_added_after_a_check_is_found_by_the_next_one() {
        let d = std::env::temp_dir().join(format!("lc-originals-symlink-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        let plain = d.join("lib/IMG_0.jpg");
        std::fs::write(&plain, b"plain").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
            return;
        }
        let mut g = OriginalGuard::default();
        g.add(&plain, "IMG_0.jpg");
        assert!(g.check(&real).is_ok(), "nothing in the library reads this file yet");
        assert!(g.symlinks.get().is_some(), "the first check built the index");
        g.add(&link, "IMG_1.jpg");
        assert!(g.symlinks.get().is_none(), "adding an original drops the index");
        assert!(g.check(&real).unwrap_err().contains("original of IMG_1.jpg"), "the index built again sees the new link");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `include` after a check: the symlink index the check built doesn't know the other guard's links, so it is
    /// dropped and the next check builds it again (a waiting export's guard widened at start, issue #2965).
    #[test]
    fn a_symlinked_original_included_after_a_check_is_found_by_the_next_one() {
        let d = std::env::temp_dir().join(format!("lc-originals-symlink-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        let plain = d.join("lib/IMG_0.jpg");
        std::fs::write(&plain, b"plain").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
            return;
        }
        let mut g = OriginalGuard::default();
        g.add(&plain, "IMG_0.jpg");
        assert!(g.check(&real).is_ok(), "nothing in this guard reads this file");
        let mut other = OriginalGuard::default();
        other.add(&link, "IMG_1.jpg");
        g.include(&other);
        assert!(g.check(&real).unwrap_err().contains("original of IMG_1.jpg"), "the included link is seen");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A symlinked original whose file is gone has nothing a write could replace through it: an
    /// export over an ordinary file next to where it pointed goes ahead, and nothing panics.
    #[test]
    fn a_dangling_symlinked_original_refuses_nothing() {
        let d = std::env::temp_dir().join(format!("lc-originals-dangling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let other = d.join("out/other.jpg");
        std::fs::write(&other, b"other").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(d.join("out/missing.jpg"), &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(d.join("out/missing.jpg"), &link);
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
            return;
        }
        let mut g = OriginalGuard::default();
        g.add(&link, "IMG_1.jpg");
        assert!(g.check(&other).is_ok(), "an ordinary existing file");
        assert!(g.check(&d.join("out/missing.jpg")).is_ok(), "the link's missing file is a free name");
        let symlinks = g.symlinks.get().expect("built by the first existing target");
        assert!(symlinks.is_empty(), "a dangling link resolves to no file: {symlinks:?}");
        g.check_slideshow_removal(&other).unwrap();
        let target = d.join("out/missing.jpg");
        std::fs::write(&target, b"photo").unwrap();
        assert!(g.check_slideshow_removal(&target).unwrap_err().contains("original of IMG_1.jpg"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn jpeg_missing_original_uses_the_output_folders_case_rules() {
        let root = crate::trash::Scratch::claim("slide-case");
        let staging = root.0.join(".lc-slides-case");
        std::fs::create_dir(&staging).unwrap();
        let original = root.0.join("Trip-001.JPG");
        let target = root.0.join("trip-001.jpg");
        let mut guard = OriginalGuard::default();
        guard.add(&original, "Trip-001.JPG");
        assert!(guard.check_slideshow_target(&original, &staging).is_err());
        let result = guard.check_slideshow_target(&target, &staging);
        let part = root.0.join("show.pdf.part");
        std::fs::write(&part, b"staged").unwrap();
        let single = guard.check_slideshow_target(&target, &part);
        std::fs::write(&target, b"slide").unwrap();
        assert_eq!(result.is_err(), original.exists(), "{result:?}");
        assert_eq!(single.is_err(), original.exists(), "{single:?}");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn jpeg_reserves_a_dangling_originals_destination_even_after_a_link_changes() {
        use std::fs;
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;

        let root = crate::trash::Scratch::claim("slide-dangling");
        let staging = root.0.join(".lc-slides-test");
        let lib = root.0.join("lib");
        fs::create_dir(&staging).unwrap();
        fs::create_dir(&lib).unwrap();
        let original = lib.join("photo.jpg");
        let alias = root.0.join("alias");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        if let Err(e) = symlink("../alias", &original) {
            lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
            return;
        }
        symlink(&first, &alias).unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&original, "photo.jpg");
        guard.check(&first).unwrap();
        assert!(guard.check_slideshow_target(&first, &staging).unwrap_err().contains("original of photo.jpg"));
        guard.check_slideshow_target(&last, &staging).unwrap();

        fs::remove_file(&alias).unwrap();
        symlink("last.jpg", &alias).unwrap();
        guard.check_slideshow_target(&first, &staging).unwrap();
        assert!(guard.check_slideshow_target(&last, &staging).unwrap_err().contains("original of photo.jpg"));
        assert!(!first.exists() && !last.exists() && original.is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn slideshow_checks_links_changed_during_rendering_and_between_overwrites() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let root = crate::trash::Scratch::claim("slide-links");
        let lib = root.0.join("lib");
        fs::create_dir(&lib).unwrap();
        let original = lib.join("photo.jpg");
        let alias = root.0.join("alias");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        for p in [&original, &first, &last] {
            fs::write(p, b"photo").unwrap();
        }
        let mut guard = OriginalGuard::default();
        guard.add(&original, "photo.jpg");
        guard.check(&first).unwrap();

        // Rendering took long enough for an original to become a link.
        fs::remove_file(&original).unwrap();
        symlink(&first, &alias).unwrap();
        symlink(&alias, &original).unwrap();
        guard.begin_slideshow_commit();
        assert!(guard.check(&first).unwrap_err().contains("original of photo.jpg"));
        guard.check_slideshow_removal(&last).unwrap();

        // Only the intermediate link changes. The library folder is untouched.
        fs::remove_file(&alias).unwrap();
        symlink(&last, &alias).unwrap();
        assert!(guard.check_slideshow_removal(&last).unwrap_err().contains("original of photo.jpg"));
        guard.check_slideshow_removal(&first).unwrap();
    }

    /// The export check and the identity check split in #3533: a hard link with another name shares
    /// no name with its original, so only the identity check (screenshots) compares it with every
    /// original. An export overwrite looks up the target's own names and lets it through.
    #[test]
    fn a_hard_link_under_another_name_is_refused_by_the_identity_check_only() {
        let d = std::env::temp_dir().join(format!("lc-originals-hard-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let original = d.join("lib/IMG_1.jpg");
        std::fs::write(&original, b"original").unwrap();
        let linked = d.join("out/export.jpg");
        std::fs::hard_link(&original, &linked).unwrap();
        let other = d.join("out/other.jpg");
        std::fs::write(&other, b"other").unwrap();
        let guard = || {
            let mut g = OriginalGuard::default();
            g.add(&original, "IMG_1.jpg");
            g
        };
        let g = guard();
        assert!(g.check_identity(&linked).unwrap_err().contains("original of IMG_1.jpg"), "the identity check compares every original");
        assert!(g.check_identity(&other).is_ok(), "an ordinary existing file");
        let g = guard();
        assert!(g.check(&linked).is_ok(), "an export overwrite looks up only the target's own names");
        assert!(g.others.get().is_none(), "and doesn't scan every original");
        assert!(g.check(&original).is_err(), "the original itself is still refused");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder that can be entered but not listed (`-wx`) still has its symlinked originals
    /// found: each catalogued entry is asked instead of the listing.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_original_in_a_folder_that_cant_be_listed_is_still_found() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("lc-originals-unlisted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let real = d.join("out/export.jpg");
        std::fs::write(&real, b"pixels").unwrap();
        let other = d.join("out/other.jpg");
        std::fs::write(&other, b"other").unwrap();
        let link = d.join("lib/IMG_1.jpg");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let plain = d.join("lib/IMG_2.jpg");
        std::fs::write(&plain, b"plain").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: link.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let p = Photo::new(PhotoId(2), Source::File { path: plain.to_string_lossy().to_string() }, "IMG_2.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        std::fs::set_permissions(d.join("lib"), std::fs::Permissions::from_mode(0o300)).unwrap();
        if std::fs::read_dir(d.join("lib")).is_ok() {
            std::fs::set_permissions(d.join("lib"), std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "a -wx folder can still be listed here (running as root?), so the per-entry fallback can't be tested");
            return;
        }
        let g = OriginalGuard::new(&c);
        let refused = g.check(&real);
        // the plain original in the same unlisted folder is asked too, and isn't taken for a link
        let allowed = g.check(&other);
        let resolved = g.symlinks.get().map(|s| s.values().flatten().count());
        std::fs::set_permissions(d.join("lib"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(refused.unwrap_err().contains("original of IMG_1.jpg"));
        assert!(allowed.is_ok(), "an ordinary existing file: {allowed:?}");
        assert_eq!(resolved, Some(1), "only the symlink is resolved");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sidecars_the_reader_accepts_in_other_cases_are_protected() {
        let d = std::env::temp_dir().join(format!("lc-originals-case-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let g = OriginalGuard::new(&c);
        for name in ["IMG_1.XMP", "IMG_1.Xmp", "IMG_1.JPG.xmp", "IMG_1.jpg.XMP"] {
            std::fs::write(d.join(name), b"<x/>").unwrap();
            assert!(g.check(&d.join(name)).unwrap_err().contains("sidecar"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_sidecar_that_isnt_there_yet_is_protected_too() {
        let d = std::env::temp_dir().join(format!("lc-originals-new-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let orig = d.join("IMG_1.jpg");
        std::fs::write(&orig, b"original").unwrap();
        let mut c = Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: orig.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let g = OriginalGuard::new(&c);
        assert!(g.check(&d.join("IMG_1.xmp")).unwrap_err().contains("XMP sidecar of IMG_1.jpg"));
        assert!(g.check(&d.join("IMG_1.jpg.xmp")).is_err(), "the appended spelling");
        assert!(g.check(&d.join("sub/../IMG_1.xmp")).is_err(), "another spelling of the folder");
        assert!(g.check(&d.join("sub/IMG_1.xmp")).is_ok(), "the same name in another folder");
        assert!(g.check(&d.join("other.xmp")).is_ok(), "no photo of that name");
        assert!(g.check(&d.join("missing/IMG_1.xmp")).is_ok(), "a folder that isn't there");
        // a write pinned ahead of time (a queued screenshot) is refused the same way
        let mut s = crate::Session::new();
        s.catalog = c;
        let pinned = s.pin_write_target(&d.join("IMG_1.xmp").to_string_lossy());
        assert!(pinned.unwrap_err().contains("XMP sidecar of IMG_1.jpg"));
        assert!(s.pin_write_target(&d.join("sub/IMG_1.xmp").to_string_lossy()).is_ok(), "the same name in another folder");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_targets_pin_absent_paths_and_recheck_the_current_library() {
        let d = std::env::temp_dir().join(format!("lc-write-targets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut s = crate::Session::new();
        let original = d.join("IMG_1.jpg");
        std::fs::write(&original, b"original").unwrap();
        let photo = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();

        // A path that was absent at admission is refused when anything appears there.
        let free = d.join("new-shot.png");
        let absent = s.pin_write_target(&free.to_string_lossy()).expect("free path");
        assert!(absent.was_absent());
        std::fs::write(&free, b"appeared").unwrap();
        assert!(s.revalidate_write_target(&absent).unwrap_err().contains("appeared"));
        std::fs::remove_file(&free).unwrap();

        // An ordinary existing path can still be overwritten in place (same entry).
        let allowed = d.join("old-shot.png");
        std::fs::write(&allowed, b"old").unwrap();
        let existing = s.pin_write_target(&allowed.to_string_lossy()).expect("ordinary file");
        assert!(!existing.was_absent());
        std::fs::write(&allowed, b"new").unwrap();
        assert!(s.revalidate_write_target(&existing).is_ok(), "an allowed screenshot refresh keeps working");

        // A hard link to an original is refused at admission, and an absent path that becomes
        // such a link is refused at write time.
        let linked = d.join("linked.png");
        std::fs::hard_link(&original, &linked).unwrap();
        assert!(s.pin_write_target(&linked.to_string_lossy()).unwrap_err().contains("original"));
        std::fs::remove_file(&linked).unwrap();
        let appears_as_link = d.join("late-link.png");
        let late = s.pin_write_target(&appears_as_link.to_string_lossy()).expect("free path");
        std::fs::hard_link(&original, &appears_as_link).unwrap();
        assert!(s.revalidate_write_target(&late).unwrap_err().contains("appeared"));

        // A path pinned as an ordinary file becomes an original through a catalog import while
        // the capture is queued: the current guard refuses the write.
        let imported = d.join("imported.png");
        std::fs::write(&imported, b"not yet imported").unwrap();
        let queued = s.pin_write_target(&imported.to_string_lossy()).expect("ordinary file");
        let p = Photo::new(PhotoId(2), Source::File { path: imported.to_string_lossy().to_string() }, "imported.png", "PNG", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        assert!(s.revalidate_write_target(&queued).unwrap_err().contains("original"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = d.join("link-shot.png");
            symlink(&original, &link).unwrap();
            assert!(s.pin_write_target(&link.to_string_lossy()).unwrap_err().contains("original"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn a_hard_link_whose_identity_cannot_be_read_is_refused() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("lc-unreadable-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut s = crate::Session::new();
        let original = d.join("IMG_1.jpg");
        std::fs::write(&original, b"original").unwrap();
        let photo = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().to_string() }, "IMG_1.jpg", "JPEG", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let linked = d.join("shot.png");
        std::fs::hard_link(&original, &linked).unwrap();

        // A handle that shares nothing makes every other open of the file fail, so the file
        // identity of either name cannot be read while it is held.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&original).unwrap();
        let refused = s.pin_write_target(&linked.to_string_lossy()).unwrap_err();
        // Except with SeBackupPrivilege enabled (an admin's Git Bash, so every Windows CI gate leg):
        // a backup-semantics open of both names, as the guard's identity read uses, gets past the
        // held handle. The guard then sees the link and refuses it as the original instead (#3228).
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let backup_open = |p: &std::path::Path| std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p).is_ok();
        if backup_open(&original) && backup_open(&linked) {
            assert!(refused.contains("is the original"), "{refused}");
            assert!(!refused.contains("cannot tell whether"), "{refused}");
            lightcraft_testkit::skip!(
                System,
                "a backup-semantics open gets past share_mode(0) here (SeBackupPrivilege is enabled), so the \"cannot tell whether\" refusal can't be tested"
            );
        } else {
            assert!(refused.contains("cannot tell whether"), "{refused}");
        }
        drop(held);

        let refused = s.pin_write_target(&linked.to_string_lossy()).unwrap_err();
        assert!(refused.contains("original"), "{refused}");
        assert!(!refused.contains("cannot tell whether"), "{refused}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn a_tunnelled_replacement_of_a_pinned_target_is_refused() {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        // read apart from the pin's own reader, so that one finding no ID fails instead of skipping
        let id_of = |p: &Path| lightcraft_catalog::safe_file::open_file_id(&std::fs::File::open(p).unwrap());
        let d = std::env::temp_dir().join(format!("lc-tunnelled-target-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let s = crate::Session::new();
        let shot = d.join("shot.png");
        std::fs::write(&shot, b"old").unwrap();
        let Some(old_id) = id_of(&shot) else {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "the temp volume reports no file ID");
            return;
        };

        // A different file of the same length created under the deleted name within NTFS's
        // tunneling window inherits the old creation time, but not the old file ID.
        // Another program holds the file open, sharing nothing, while it is pinned.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&shot).unwrap();
        let pinned = s.pin_write_target(&shot.to_string_lossy()).expect("ordinary file");
        drop(held);
        assert!(
            matches!(&pinned.state, WriteTargetState::Existing(identity) if identity.file_id == Some(old_id)),
            "the pin records the file ID: {:?}",
            pinned.state
        );
        let before = std::fs::metadata(&shot).unwrap().creation_time();
        std::fs::remove_file(&shot).unwrap();
        std::fs::write(&shot, b"new").unwrap();
        let after = std::fs::metadata(&shot).unwrap().creation_time();
        eprintln!("creation time before {before}, after {after}");
        if before != after {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "the temp volume did not tunnel the creation time ({before} -> {after})");
            return;
        }
        // Without a usable ID on both files the refusal would only show that one side is
        // missing, not that two different IDs are told apart.
        let Some(new_id) = id_of(&shot) else {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "the temp volume reports no file ID for the new file");
            return;
        };
        // FAT can give the new file the old one's ID; that case is not caught, by design.
        if new_id == old_id {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "the temp volume reused the file ID for the new file");
            return;
        }
        let refused = s.revalidate_write_target(&pinned).unwrap_err();
        assert!(refused.contains("changed while the screenshot was being captured"), "{refused}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
