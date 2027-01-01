//! Catalog originals used when filing imports and before removing Move sources.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::import_move::{canonical_key, compare_key, entry_key, same_file};

#[derive(Clone, Debug, Default)]
pub(super) struct CatalogPaths(HashMap<String, Vec<PathBuf>>);

/// Whether two catalog or source paths are written alike. `Path` equality also ignores interior `.`
/// components, which would let a live record's spelling pass for the deleted record a Fresh import
/// replaces.
fn same_spelling(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str()
}

impl CatalogPaths {
    /// Take over the paths of `other`.
    pub(super) fn merge(&mut self, other: CatalogPaths) {
        for (name, paths) in other.0 {
            self.0.entry(name).or_default().extend(paths);
        }
    }

    pub(super) fn add(&mut self, path: &str) {
        let path = Path::new(path);
        if let Some(name) = Self::name(path) {
            self.0.entry(name).or_default().push(path.to_owned());
        }
    }

    /// Keep the physical spelling of a Windows entry owned by this job too, even if it is
    /// later removed before another transfer chooses its destination.
    pub(super) fn add_stored(&mut self, path: &str) {
        self.add(path);
        let entry = Path::new(path);
        if cfg!(windows)
            && entry.symlink_metadata().is_ok_and(|meta| meta.is_file())
            && let Ok(real) = entry.canonicalize()
            && Self::name(&real) != Self::name(entry)
        {
            self.add(&real.to_string_lossy());
        }
    }

    fn name(path: &Path) -> Option<String> {
        path.file_name().map(|name| name.to_string_lossy().to_lowercase())
    }

    fn named(&self, path: &Path) -> &[PathBuf] {
        Self::name(path).and_then(|name| self.0.get(&name)).map_or(&[], Vec::as_slice)
    }

    /// A missing original owns its directory entry too, including through aliases of its parent.
    pub(super) fn reserves(&self, path: &Path) -> bool {
        let named = self.named(path);
        if named.is_empty() {
            return false;
        }
        let key = entry_key(path);
        named.iter().any(|other| entry_key(other) == key)
    }

    /// Whether a catalog original names the file `path`. A `fresh` source is exempt from the records
    /// spelled exactly like it (the deleted ones the import replaces), never from another spelling of
    /// the same file.
    pub(super) fn names_source(&self, path: &Path, fresh: bool) -> bool {
        let matches = |candidate: &PathBuf| !(fresh && same_spelling(candidate, path)) && same_file(candidate, path);
        if self.named(path).iter().any(matches) {
            return true;
        }
        // A Windows path supplied as an 8.3 name can resolve to a different basename.
        cfg!(windows) && path.canonicalize().is_ok_and(|real| self.named(&real).iter().any(matches))
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.values().flatten().map(PathBuf::as_path)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LinkFolders(Arc<HashMap<PathBuf, Vec<PathBuf>>>);

impl LinkFolders {
    pub(super) fn new(paths: &CatalogPaths, cancel: &AtomicBool) -> Option<Self> {
        let mut folders: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for path in paths.paths() {
            if cancel.load(Relaxed) {
                return None;
            }
            let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
            folders.entry(parent.to_owned()).or_default().push(path.to_owned());
        }
        Some(Self(Arc::new(folders)))
    }

    /// Survey catalog entry types and resolve aliases afresh. Directory times can be restored
    /// after an entry is replaced, so a previous listing cannot authorize source removal.
    pub(super) fn survey(&self, cancel: &AtomicBool) -> Option<LinkTargets> {
        let mut targets = LinkTargets::default();
        for (dir, paths) in self.0.iter() {
            targets.survey_folder(dir, paths, cancel)?;
        }
        (!cancel.load(Relaxed)).then_some(targets)
    }
}

#[derive(Default)]
pub(super) struct LinkTargets {
    targets: HashMap<PathBuf, Vec<PathBuf>>,
    unreadable: bool,
}

impl LinkTargets {
    fn survey_folder(&mut self, dir: &Path, paths: &[PathBuf], cancel: &AtomicBool) -> Option<()> {
        let mut unchecked = HashMap::new();
        for path in paths {
            if cancel.load(Relaxed) {
                return None;
            }
            unchecked.insert(path.file_name()?, path);
        }
        if cancel.load(Relaxed) {
            return None;
        }
        let mut entries = fs::read_dir(dir).ok().into_iter().flatten();
        while !cancel.load(Relaxed) {
            let Some(entry) = entries.next() else { break };
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(path) = unchecked.get(name.as_os_str()).copied() else { continue };
            let Ok(kind) = entry.file_type() else { continue };
            unchecked.remove(name.as_os_str());
            if kind.is_symlink() {
                self.add(path);
            }
        }
        // Check known paths missed by the listing directly. On Windows a catalogued 8.3 name
        // may open a regular file whose directory entry is listed under its long name.
        for path in unchecked.into_values() {
            if cancel.load(Relaxed) {
                return None;
            }
            match path.symlink_metadata() {
                Ok(meta) if cfg!(windows) || meta.is_symlink() => self.add(path),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => self.unreadable = true,
            }
        }
        Some(())
    }

    /// `path` can be a symlink or a newly catalogued original to recheck at commit.
    pub(super) fn add(&mut self, path: &Path) {
        match path.canonicalize() {
            Ok(real) => self.targets.entry(canonical_key(real)).or_default().push(path.to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => self.unreadable = true,
        }
    }

    pub(super) fn keep_reason(&self, source: &Path, fresh: bool) -> Option<&'static str> {
        (!self.targets.is_empty()
            && self
                .targets
                .get(&compare_key(source))
                .is_some_and(|paths| paths.iter().any(|path| !(fresh && same_spelling(path, source)) && same_file(path, source))))
        .then_some("a library photo already uses this file")
    }

    /// Why the survey could not look at every library original. That confirms no reference to any
    /// source, so it is no reason to leave a file where it is: a Move places and verifies its copy,
    /// and only the removal of the source waits.
    pub(super) fn incomplete(&self) -> Option<&'static str> {
        self.unreadable.then_some("some library originals could not be checked")
    }
}
