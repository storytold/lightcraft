//! Catalog originals used when filing imports and before removing Move sources.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::SystemTime;

use crate::import_move::{canonical_key, compare_key, entry_key, same_file};

#[derive(Debug, Default)]
pub(super) struct CatalogPaths(HashMap<String, Vec<PathBuf>>);

impl CatalogPaths {
    pub(super) fn add(&mut self, path: &str) {
        let path = Path::new(path);
        if let Some(name) = Self::name(path) {
            self.0.entry(name).or_default().push(path.to_owned());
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

    pub(super) fn names_source(&self, path: &Path, fresh: bool) -> bool {
        self.named(path).iter().any(|other| !(fresh && other == path) && same_file(other, path))
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.values().flatten().map(PathBuf::as_path)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LinkFolders(HashMap<PathBuf, Arc<LinkFolder>>);

#[derive(Debug, Default)]
struct LinkFolder {
    paths: Arc<[PathBuf]>,
    stamp: Option<(PathBuf, SystemTime)>,
    links: Vec<PathBuf>,
    unreadable: bool,
}

impl LinkFolder {
    fn stamp(dir: &Path) -> Option<(PathBuf, SystemTime)> {
        let resolved = dir.canonicalize().ok()?;
        let modified = resolved.metadata().ok()?.modified().ok()?;
        Some((resolved, modified))
    }

    fn scan(dir: &Path, paths: Arc<[PathBuf]>, stamp: Option<(PathBuf, SystemTime)>, cancel: &AtomicBool) -> Option<Self> {
        let mut unchecked = HashMap::new();
        for path in paths.iter() {
            if cancel.load(Relaxed) {
                return None;
            }
            unchecked.insert(path.file_name()?, path);
        }
        let mut links = Vec::new();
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
                links.push(path.clone());
            }
        }
        // An unreadable listing, entry or file type doesn't tell us about a known name.
        // A differently cased name on a case-insensitive volume also needs a direct lookup.
        let mut unreadable = false;
        for path in unchecked.into_values() {
            if cancel.load(Relaxed) {
                return None;
            }
            match path.symlink_metadata() {
                Ok(meta) if meta.is_symlink() => links.push(path.clone()),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => unreadable = true,
            }
        }
        Some(Self { paths, stamp: stamp.filter(|_| !unreadable), links, unreadable })
    }
}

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
        Some(Self(folders.into_iter().map(|(dir, paths)| (dir, Arc::new(LinkFolder { paths: paths.into(), ..Default::default() }))).collect()))
    }

    /// Reuse listings of unchanged directories. Always resolve the links themselves again, since
    /// another directory could contain a link in the chain. Publish nothing on cancellation.
    pub(super) fn refresh(&mut self, cancel: &AtomicBool) -> Option<LinkTargets> {
        let mut folders = HashMap::with_capacity(self.0.len());
        let mut targets = LinkTargets::default();
        for (dir, previous) in &self.0 {
            if cancel.load(Relaxed) {
                return None;
            }
            let stamp = LinkFolder::stamp(dir);
            let folder = if stamp.is_some() && stamp == previous.stamp {
                previous.clone()
            } else {
                Arc::new(LinkFolder::scan(dir, previous.paths.clone(), stamp, cancel)?)
            };
            targets.unreadable |= folder.unreadable;
            for link in &folder.links {
                if cancel.load(Relaxed) {
                    return None;
                }
                targets.add(link);
            }
            folders.insert(dir.clone(), folder);
        }
        if cancel.load(Relaxed) {
            return None;
        }
        self.0 = folders;
        Some(targets)
    }
}

#[derive(Default)]
pub(super) struct LinkTargets {
    targets: HashMap<PathBuf, Vec<PathBuf>>,
    unreadable: bool,
}

impl LinkTargets {
    /// `path` can be a symlink or a newly catalogued original to recheck at commit.
    pub(super) fn add(&mut self, path: &Path) {
        match path.canonicalize() {
            Ok(real) => self.targets.entry(canonical_key(real)).or_default().push(path.to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => self.unreadable = true,
        }
    }

    pub(super) fn keep_reason(&self, source: &Path, fresh: bool) -> Option<&'static str> {
        if !self.targets.is_empty()
            && self
                .targets
                .get(&compare_key(source))
                .is_some_and(|paths| paths.iter().any(|path| !(fresh && path == source) && same_file(path, source)))
        {
            return Some("a library photo already uses this file");
        }
        self.unreadable.then_some("some library originals could not be checked")
    }
}
