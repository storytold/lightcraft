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

use crate::sidecar::SidecarNaming;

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

/// The catalog and the directory can spell the same accent differently on macOS.
/// Keep the existing case policy. Export's wider batch fold also joins distinct names
/// like `Straße` and `Strasse`, which a missing sidecar has no file identity to separate.
fn name_key(name: &str) -> String {
    #[cfg(target_os = "macos")]
    if !name.is_ascii() {
        use unicode_normalization::UnicodeNormalization;
        return name.to_lowercase().nfc().collect();
    }
    name.to_lowercase()
}

/// The library's originals and their sidecars, looked up by file name.
#[derive(Debug, Default)]
pub struct OriginalGuard {
    /// [`name_key`] → protected originals and sidecars
    by_name: HashMap<String, Vec<ProtectedPath>>,
    /// Every indexed entry, built on the first identity check: a hard link may name an original
    /// differently from the catalogued path.
    others: std::sync::OnceLock<Vec<ProtectedPath>>,
    /// Discover link paths once from folder listings (#3533). A link can change its
    /// destination between writes, even when its own directory hasn't changed.
    symlinks: std::sync::OnceLock<Vec<ProtectedPath>>,
    /// Raw sibling names for missing XMP probes. Never cache the result of a probe.
    #[cfg(target_os = "macos")]
    siblings: std::sync::Mutex<HashMap<PathBuf, std::collections::BTreeSet<String>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProtectedPath {
    path: PathBuf,
    what: String,
    /// The sidecar naming convention, when this is a sidecar.
    naming: Option<SidecarNaming>,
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
        self.reset_indexes();
        let mut put = |file: String, path, what, naming| self.by_name.entry(name_key(&file)).or_default().push(ProtectedPath { path, what, naming });
        put(name.clone(), path.to_path_buf(), format!("the original of {label}"), None);
        // every sidecar name the reader accepts (`.xmp`, `.XMP`, `.Xmp`, a recased photo extension), not only lowercase ones
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let stem_sidecar = path.with_extension("xmp");
        put(format!("{stem}.xmp"), stem_sidecar.clone(), format!("the XMP sidecar of {label}"), Some(SidecarNaming::Stem));
        put(
            format!("{name}.xmp"),
            PathBuf::from(format!("{}.xmp", path.to_string_lossy())),
            format!("the XMP sidecar of {label}"),
            Some(SidecarNaming::Full),
        );
        for (c, naming) in crate::sidecar::sidecar_candidates_with_naming(&path.to_string_lossy(), SidecarNaming::Stem) {
            if let Some(file) = c.file_name().map(|n| n.to_string_lossy().to_string()) {
                put(file, c, format!("the XMP sidecar of {label}"), Some(naming));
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
        self.reset_indexes();
    }

    fn reset_indexes(&mut self) {
        self.others = std::sync::OnceLock::new();
        self.symlinks = std::sync::OnceLock::new();
        #[cfg(target_os = "macos")]
        {
            self.siblings = Default::default();
        }
    }

    /// `Err` (a message for the user) when writing `target` would replace a protected file, or
    /// create a protected sidecar that isn't there yet.
    pub fn check(&self, target: &Path) -> Result<(), String> {
        self.check_target(target, false)
    }

    /// Recheck each destination after waiting for the writer lock. A known link
    /// can change between the image check and the check of its sidecar.
    pub(crate) fn check_export_group(&self, files: impl IntoIterator<Item = impl AsRef<Path>>) -> Result<(), String> {
        files.into_iter().try_for_each(|f| self.check(f.as_ref()))
    }

    /// [`Self::check`] plus hard links: a screenshot target must not replace an original reached
    /// through a link with a different name. The per-entry identity scan is limited to this
    /// long-lived, user-visible destination check, not every ordinary export overwrite.
    pub fn check_identity(&self, target: &Path) -> Result<(), String> {
        self.check_target(target, true)
    }

    fn check_target(&self, target: &Path, hard_links: bool) -> Result<(), String> {
        if std::fs::symlink_metadata(target).is_err() {
            return self.check_new(target); // nothing there to replace
        }
        let mut names: Vec<String> = target.file_name().map(|n| name_key(&n.to_string_lossy())).into_iter().collect();
        if let Some(n) = std::fs::canonicalize(target).ok().and_then(|c| c.file_name().map(|n| name_key(&n.to_string_lossy()))) {
            names.push(n);
        }
        // The identity check refuses a target whose file identity cannot be read, so an unreadable
        // hard link to an original is not taken for an ordinary file.
        let refuse_if_same = |p: &Path, what: &str| -> Result<(), String> {
            let same = if hard_links {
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
            for entry in self.by_name.get(n).into_iter().flatten() {
                refuse_if_same(&entry.path, &entry.what)?;
            }
        }
        if hard_links {
            // A hard link shares no name with its original, so the identity check compares the
            // target with every indexed entry (screenshots only, not every export overwrite). The
            // list is built once per guard, not once per target.
            let others = self.others.get_or_init(|| self.by_name.values().flatten().cloned().collect());
            for entry in others {
                refuse_if_same(&entry.path, &entry.what)?;
            }
            return Ok(());
        }
        // An imported symlink can have a different name from the file it points to, and a write to
        // that file would change what the library reads. Compare the discovered links by identity
        // each time, even if they pointed elsewhere when checking the previous file.
        for entry in self.symlinks.get_or_init(|| self.find_symlinks()) {
            if let Err(error) = refuse_if_same(&entry.path, &entry.what)
                && !separate_hard_link(&entry.path, target)
            {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Include dangling links, which can resolve again later. Only ask individual
    /// entries when their folder exists but can't be listed.
    fn find_symlinks(&self) -> Vec<ProtectedPath> {
        let mut by_folder: HashMap<&Path, Vec<(&str, &ProtectedPath)>> = HashMap::new();
        for (name, files) in &self.by_name {
            for entry in files {
                by_folder.entry(folder_of(&entry.path)).or_default().push((name, entry));
            }
        }
        let mut out = Vec::new();
        for (folder, entries) in by_folder {
            let listed = std::fs::read_dir(folder).and_then(|listing| {
                let mut links = std::collections::HashSet::new();
                for e in listing {
                    let e = e?;
                    // an entry whose type can't be read is resolved below, like a link
                    if e.file_type().map_or(true, |t| t.is_symlink()) {
                        links.insert(name_key(&e.file_name().to_string_lossy()));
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
            for (name, entry) in entries {
                let is_link = match &links {
                    Some(links) => links.contains(name),
                    None => std::fs::symlink_metadata(&entry.path).is_ok_and(|m| m.file_type().is_symlink()),
                };
                if is_link {
                    out.push(entry.clone());
                }
            }
        }
        out
    }

    /// A new file with a sidecar's name in that sidecar's folder would be read back as the
    /// photo's edits. The folders are compared by identity, so `sub/../` or a link counts.
    fn check_new(&self, target: &Path) -> Result<(), String> {
        if !is_xmp(target) {
            return Ok(());
        }
        let Some(name) = target.file_name().map(|n| name_key(&n.to_string_lossy())) else { return Ok(()) };
        for entry in self.by_name.get(&name).into_iter().flatten() {
            if same_file(folder_of(&entry.path), folder_of(target)) {
                #[cfg(target_os = "macos")]
                if entry.naming.is_some_and(|naming| self.separate_spellings(&entry.path, target, naming, |path| std::fs::symlink_metadata(path))) {
                    continue;
                }
                return Err(format!("{} would become {} in the library (choose another folder or file name)", target.display(), entry.what));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl OriginalGuard {
    /// List each folder at most once for accent probes. A cached name is only a
    /// candidate: a missing or unstable sibling still leaves the sidecar reserved.
    fn sibling_pair(&self, folder: &Path, a: &str, b: &str) -> Option<(PathBuf, PathBuf)> {
        let mut folders = self.siblings.lock().ok()?;
        let names = match folders.entry(folder.to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let mut names = std::collections::BTreeSet::new();
                for entry in std::fs::read_dir(folder).ok()? {
                    if let Ok(name) = entry.ok()?.file_name().into_string() {
                        names.insert(name);
                    }
                }
                e.insert(names)
            }
        };
        for (from, to) in [(a, b), (b, a)] {
            let prefix = format!("{from}.");
            if let Some(name) = names.range(prefix.clone()..).next().filter(|n| n.starts_with(&prefix)) {
                return Some((folder.join(name), folder.join(format!("{to}{}", &name[from.len()..]))));
            }
        }
        None
    }

    /// A share mounted on macOS may distinguish accents that the local disk equates.
    /// Only relax an NFC-only stem match when a stable sibling entry demonstrates that
    /// distinction in this folder. A stem that also changes case stays reserved.
    fn separate_spellings(
        &self,
        sidecar: &Path,
        target: &Path,
        naming: SidecarNaming,
        lookup: impl Fn(&Path) -> std::io::Result<std::fs::Metadata>,
    ) -> bool {
        use unicode_normalization::UnicodeNormalization;

        let (Some(a), Some(b)) = (sidecar.file_stem().and_then(|s| s.to_str()), target.file_stem().and_then(|s| s.to_str())) else {
            return false;
        };
        // The full form can recase the photo extension. A dot in a stem stays part of that stem.
        let (a, b) = match (naming, a.rsplit_once('.'), b.rsplit_once('.')) {
            (SidecarNaming::Full, Some((a, x)), Some((b, y))) if x.eq_ignore_ascii_case(y) => (a, b),
            _ => (a, b),
        };
        if a.to_lowercase() == b.to_lowercase() || !a.nfc().eq(b.nfc()) {
            return false;
        }
        let Some((sibling, other)) = self.sibling_pair(folder_of(sidecar), a, b) else { return false };
        // Follow a link to the containing folder, but inspect the sibling entries
        // themselves. Losing a photo symlink's referent says nothing about aliases.
        // Check both stamps across the lookup in case a sibling was renamed or replaced.
        let snapshot = || {
            let folder = std::fs::metadata(folder_of(&sibling)).ok()?;
            let entry = std::fs::symlink_metadata(&sibling).ok()?;
            Some((entry_stamp(&folder)?, entry_stamp(&entry)?))
        };
        let Some((folder_before, sibling_before)) = snapshot() else { return false };
        let distinct = match lookup(&other) {
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            Ok(metadata) => entry_stamp(&metadata).is_some_and(|(identity, ..)| identity != sibling_before.0),
        };
        distinct && snapshot() == Some((folder_before, sibling_before))
    }
}

#[cfg(target_os = "macos")]
fn entry_stamp(m: &std::fs::Metadata) -> Option<((u64, u64), i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    (m.ino() != 0).then_some(((m.dev(), m.ino()), m.ctime(), m.ctime_nsec()))
}

/// Atomic export replaces just one name. After an identity match, allow a separately
/// named hard link only if both spellings actually appear in the directory listings.
/// Never replace an intermediate symlink or infer distinct entries from case or accents.
fn separate_hard_link(link: &Path, target: &Path) -> bool {
    if !std::fs::symlink_metadata(target).is_ok_and(|m| m.is_file()) || !lightcraft_catalog::safe_file::has_multiple_links(target) {
        return false;
    }
    let Ok(real) = std::fs::canonicalize(link) else { return false };
    // A name that resolves to another spelling is not evidence of a separate entry.
    let Ok(output) = std::fs::canonicalize(target) else { return false };
    if output.file_name() != target.file_name() || output == real {
        return false;
    }
    let listed = |p: &Path| {
        let Some(name) = p.file_name() else { return false };
        std::fs::read_dir(folder_of(p)).is_ok_and(|mut entries| entries.any(|e| e.is_ok_and(|e| e.file_name() == name)))
    };
    real.file_name() != target.file_name() && listed(&real) && listed(target) && std::fs::canonicalize(link).is_ok_and(|now| now == real)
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
        assert_eq!(symlinks.len(), 1, "only the symlink is resolved: {symlinks:?}");
        assert!(same_file(&symlinks[0].path, &real));
        assert!(g.others.get().is_none(), "an export overwrite doesn't scan every original");

        let copy = d.join("out/copy.jpg");
        if let Err(error) = std::fs::hard_link(&real, &copy) {
            let _ = std::fs::remove_dir_all(&d);
            lightcraft_testkit::skip!(System, "no hard links in {}: {error}", d.display());
            return;
        }
        g.check(&copy).unwrap();
        assert!(g.check_identity(&copy).is_err());
        assert!(g.check(&real).is_err());
        for alias in ["EXPORT.JPG", "export.jpg."] {
            let path = d.join("out").join(alias);
            if same_file(&real, &path) {
                assert!(g.check(&path).is_err());
            }
        }
        crate::export::write_file(copy.to_str().unwrap(), b"export").unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"export");
        assert_eq!(std::fs::read(&link).unwrap(), b"pixels");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_known_link_can_return_to_the_sidecar_between_export_group_checks() {
        use std::os::unix::fs::symlink;

        let d = crate::tests_xmp::temp_dir("sidecar-retarget");
        let image = d.join("export.jpg");
        let sidecar = d.join("export.xmp");
        let other = d.join("other.xmp");
        let link = d.join("photo.xmp");
        std::fs::write(&image, b"image").unwrap();
        std::fs::write(&sidecar, b"edits").unwrap();
        std::fs::write(&other, b"other").unwrap();
        symlink(&sidecar, &link).unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&d.join("photo.jpg"), "photo.jpg");
        assert!(guard.check(&sidecar).is_err());
        std::fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        // The iterator advances only after the image has passed its check.
        let files = std::iter::once(&image).chain(std::iter::once_with(|| {
            std::fs::remove_file(&link).unwrap();
            symlink(&sidecar, &link).unwrap();
            &sidecar
        }));
        let err = guard.check_export_group(files).unwrap_err();
        assert!(err.contains("export.xmp") && err.contains("XMP sidecar of photo.jpg"), "{err}");
        let _ = std::fs::remove_dir_all(d);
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
    fn a_dangling_symlinked_original_refuses_nothing_until_its_target_returns() {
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
        assert_eq!(symlinks.len(), 1);
        assert!(!symlinks[0].path.try_exists().unwrap(), "a dangling link resolves to no file");
        std::fs::write(d.join("out/missing.jpg"), b"back").unwrap();
        assert!(g.check(&d.join("out/missing.jpg")).is_err());
        let _ = std::fs::remove_dir_all(&d);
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
        let resolved = g.symlinks.get().expect("built by the first existing target").len();
        std::fs::set_permissions(d.join("lib"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(refused.unwrap_err().contains("original of IMG_1.jpg"));
        assert!(allowed.is_ok(), "an ordinary existing file: {allowed:?}");
        assert_eq!(resolved, 1, "only the symlink is resolved");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unicode_forms_of_an_original_and_its_sidecars_follow_file_identity() {
        let d = crate::tests_xmp::temp_dir("originals-unicode");
        let mut g = OriginalGuard::default();
        g.add(&d.join("Café.jpg"), "Café.jpg");
        // The catalog has the composed spelling. The directory entry and export use a combining accent.
        for ext in ["jpg", "xmp", "jpg.xmp"] {
            let original = d.join(format!("Café.{ext}"));
            let target = d.join(format!("Cafe\u{301}.{ext}"));
            std::fs::write(&target, b"keep").unwrap();
            if !original.exists() {
                std::fs::write(&original, b"other").unwrap();
            }
            assert_eq!(g.check(&target).is_err(), same_file(&original, &target), "{ext}");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn unicode_forms_of_a_catalogued_symlink_match_the_directory_listing() {
        let d = crate::tests_xmp::temp_dir("symlink-unicode");
        let real = d.join("photo.jpg");
        std::fs::write(&real, b"keep").unwrap();
        std::os::unix::fs::symlink(&real, d.join("Cafe\u{301}.jpg")).unwrap();
        let link = d.join("Café.jpg");
        let mut g = OriginalGuard::default();
        g.add(&link, "Café.jpg");
        assert_eq!(g.check(&real).is_err(), same_file(&link, &real));
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unicode_forms_of_a_missing_sidecar_are_reserved_only_in_the_photos_folder() {
        let d = crate::tests_xmp::temp_dir("sidecar-unicode");
        std::fs::create_dir(d.join("other")).unwrap();
        let mut g = OriginalGuard::default();
        g.add(&d.join("Café.jpg"), "Café.jpg");
        // Only the lowercase j has a precomposed form with a caron.
        g.add(&d.join("J\u{30c}.jpg"), "J\u{30c}.jpg");
        for name in ["Cafe\u{301}.xmp", "Cafe\u{301}.JPG.XMP", "j\u{30c}.xmp", "j\u{30c}.jpg.xmp"] {
            assert!(g.check(&d.join(name)).is_err_and(|e| e.contains("XMP sidecar")), "{name}");
            assert!(g.check(&d.join("other").join(name)).is_ok());
        }
        assert!(g.check(&d.join("Cafe.xmp")).is_ok());
        g.add(&d.join("Straße.jpg"), "Straße.jpg");
        assert!(g.check(&d.join("Strasse.xmp")).is_ok());
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unicode_forms_on_a_share_that_distinguishes_accents() {
        let d = crate::tests_xmp::temp_dir("sidecar-share");
        let photo = d.join("Café.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        // Simulate a byte-sensitive lookup even on a normalization-insensitive test disk.
        let listed = std::fs::read_dir(&d).unwrap().next().unwrap().unwrap().path();
        let exact = |path: &Path| {
            if path == listed { std::fs::symlink_metadata(path) } else { Err(std::io::ErrorKind::NotFound.into()) }
        };
        let mut g = OriginalGuard::default();
        g.add(&photo, "Café.jpg");
        for (reserved, requested, naming) in
            [("Café.xmp", "Cafe\u{301}.xmp", SidecarNaming::Stem), ("Café.jpg.xmp", "Cafe\u{301}.JPG.XMP", SidecarNaming::Full)]
        {
            let (a, b) = (d.join(reserved), d.join(requested));
            assert!(g.separate_spellings(&a, &b, naming, exact));
            assert!(!g.separate_spellings(&a, &b, naming, |_| Err(std::io::ErrorKind::PermissionDenied.into())));
            assert_eq!(g.check(&b).is_err(), d.join("Cafe\u{301}.jpg").exists());
            assert!(g.check(&a).is_err());
        }
        // A missing lookup followed by a newly arrived photo is not evidence that
        // both spellings can coexist. Replace the sibling during the first lookup.
        let replacement = d.join("incoming.jpg");
        std::fs::write(&replacement, b"other").unwrap();
        let during_replace = |path: &Path| {
            if path != listed {
                std::fs::rename(&replacement, &listed)?;
                return Err(std::io::ErrorKind::NotFound.into());
            }
            std::fs::symlink_metadata(path)
        };
        assert!(!g.separate_spellings(&d.join("Café.xmp"), &d.join("Cafe\u{301}.xmp"), SidecarNaming::Stem, during_replace));
        assert_eq!(std::fs::read(&listed).unwrap(), b"other");
        assert!(!g.separate_spellings(&d.join("Café.xmp"), &d.join("CAFÉ.xmp"), SidecarNaming::Stem, exact));
        for (reserved, requested, naming) in
            [("Café.xmp", "CAFE\u{301}.xmp", SidecarNaming::Stem), ("Café.jpg.xmp", "CAFE\u{301}.JPG.XMP", SidecarNaming::Full)]
        {
            // Even a byte-sensitive share keeps the reservation when the stem also changes case.
            assert!(!g.separate_spellings(&d.join(reserved), &d.join(requested), naming, exact));
            assert!(g.check(&d.join(requested)).is_err_and(|e| e.contains("XMP sidecar")), "{requested}");
        }
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dotted_photo_stems_keep_case_protection_on_a_byte_sensitive_share() {
        let d = crate::tests_xmp::temp_dir("sidecar-dotted-stem");
        let photo = d.join("Café.foo.jpg");
        // The catalog can spell the accent differently from the directory listing.
        std::fs::write(d.join("Cafe\u{301}.foo.jpg"), b"photo").unwrap();
        let listed = std::fs::read_dir(&d).unwrap().next().unwrap().unwrap().path();
        let exact = |path: &Path| {
            if path == listed { std::fs::symlink_metadata(path) } else { Err(std::io::ErrorKind::NotFound.into()) }
        };
        let mut g = OriginalGuard::default();
        g.add(&photo, "Café.foo.jpg");
        for (requested, allowed) in
            [("Cafe\u{301}.FOO.xmp", false), ("Cafe\u{301}.foo.xmp", true), ("Cafe\u{301}.FOO.JPG.XMP", false), ("Cafe\u{301}.foo.JPG.XMP", true)]
        {
            let target = d.join(requested);
            let candidates = &g.by_name[&name_key(requested)];
            assert_eq!(
                candidates.iter().all(|entry| entry.naming.is_some_and(|naming| g.separate_spellings(&entry.path, &target, naming, exact))),
                allowed,
                "{requested}"
            );
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_dangling_photo_link_reserves_both_sidecars_under_its_unicode_alias() {
        let d = crate::trash::Scratch::claim("sidecar-alias");
        let link = d.0.join("Café.jpg");
        let missing = d.0.join("missing.jpg");
        std::os::unix::fs::symlink(&missing, &link).unwrap();
        // Check the volume's spelling rules without following the dangling link.
        match std::fs::read_link(d.0.join("Cafe\u{301}.jpg")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                lightcraft_testkit::skip!(System, "this volume distinguishes composed and decomposed accents");
                return;
            }
            alias => assert_eq!(alias.unwrap(), missing),
        }
        let mut g = OriginalGuard::default();
        g.add(&link, "Café.jpg");
        for name in ["Cafe\u{301}.xmp", "Cafe\u{301}.jpg.xmp"] {
            assert!(g.check(&d.0.join(name)).is_err_and(|e| e.contains("XMP sidecar")), "{name}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn temporarily_missing_symlink_referent_does_not_prove_distinct_spellings() {
        let d = crate::tests_xmp::temp_dir("sidecar-dangling-sibling");
        let referents = d.join("referents");
        let current = referents.join("current");
        let moved = referents.join("moved");
        std::fs::create_dir_all(&current).unwrap();
        let referent = current.join("photo.jpg");
        std::fs::write(&referent, b"photo").unwrap();
        let link = d.join("Café.jpg");
        std::os::unix::fs::symlink(&referent, &link).unwrap();
        let g = OriginalGuard::default();
        let other_link = referents.join("other.jpg");
        std::os::unix::fs::symlink(&referent, &other_link).unwrap();
        for (reserved, requested, naming) in
            [("Café.xmp", "Cafe\u{301}.xmp", SidecarNaming::Stem), ("Café.jpg.xmp", "Cafe\u{301}.jpg.xmp", SidecarNaming::Full)]
        {
            let during_lookup = |alternate: &Path| {
                // Move only an ancestor of the referent, leaving the photo entry and its directory untouched.
                std::fs::rename(&current, &moved)?;
                // Simulate aliasing if this test disk distinguishes the two spellings.
                let alias = if std::fs::symlink_metadata(alternate).is_ok() { alternate } else { &link };
                let result = std::fs::symlink_metadata(alias);
                std::fs::rename(&moved, &current)?;
                result
            };
            assert!(!g.separate_spellings(&d.join(reserved), &d.join(requested), naming, during_lookup), "{requested}");
            // Separate symlink entries can share a referent. Simulate a share resolving the
            // alternate spelling to that other entry.
            assert!(g.separate_spellings(&d.join(reserved), &d.join(requested), naming, |_| std::fs::symlink_metadata(&other_link)), "{requested}");
        }
        let _ = std::fs::remove_dir_all(d);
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
