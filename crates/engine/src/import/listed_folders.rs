//! What an import (or the review before it) learned of the folders it listed: the files in them
//! and the `.xmp` names.
//!
//! Looking for a photo's sidecar asks the disk about up to nine names ([`sidecar_candidates`]).
//! On a network share a name that is not there costs a round trip as much as one that is, so a
//! folder with no `.xmp` at all cost nine for each of its photos. Telling a file from a folder
//! (`is_dir`) is a round trip too, for each of the thousands of files a review hands over. The
//! listing that found those files already has both answers.
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use crate::sidecar::{SidecarNaming, find_sidecar, sidecar_candidates};
use crate::walk::EntryKind;

/// One listed folder.
#[derive(Debug, Default)]
struct Folder {
    /// The names listed as files (links are not: the disk says where they lead).
    files: HashSet<String>,
    /// The `.xmp` names, lower-cased. Only for a folder that was listed completely, with plain
    /// ASCII names (the names a file system treats alike in other cases are the ones we can fold
    /// ourselves): for any other the disk decides, as before.
    xmp: Option<HashSet<String>>,
    /// The folder's modification time when it was listed: a file added, removed or replaced since
    /// changes it, and the `.xmp` and file names are then not trusted (a listing taken by a review
    /// can be hours old).
    modified: Option<SystemTime>,
}

/// The folders listed so far (see the module docs). The review's scan hands its listing to the
/// import that review starts ([`crate::import::ImportJob::with_listed`]), and nowhere else.
/// The `.xmp` names and the file names of a folder are trusted only while its modification time
/// is what it was when it was listed (looked at once per folder per batch: [`ListedFolders::new_batch`]); a
/// volume whose folders keep no usable time (it can't be read) is probed as before.
#[derive(Debug, Default)]
pub struct ListedFolders {
    folders: HashMap<PathBuf, Folder>,
    /// folder → whether its time is still the listed one, for the batch being handled.
    checked: Mutex<HashMap<PathBuf, Arc<OnceLock<bool>>>>,
    /// How often the disk was asked after all about a sidecar (for the tests).
    pub(crate) asked: AtomicUsize,
    /// How many folders' times were looked at (for the tests).
    pub(crate) looked: AtomicUsize,
    /// The threads that looked a sidecar up for an import (for the tests: the lookups of a batch are
    /// not made one after another by the thread that plans it).
    #[cfg(test)]
    pub(crate) lookers: Mutex<HashSet<std::thread::ThreadId>>,
    /// The threads that read the sidecars found (for the tests: nor are the reads).
    #[cfg(test)]
    pub(crate) readers: Mutex<HashSet<std::thread::ThreadId>>,
}

impl ListedFolders {
    /// Take the listing of `folder` from the walk ([`crate::walk::files_in_noting`]), with the
    /// folder's time as the walk read it before listing (`None`: too recent to vouch for, or unreadable).
    pub(crate) fn note(&mut self, folder: &Path, entries: Vec<(OsString, EntryKind)>, complete: bool, modified: Option<SystemTime>) {
        let mut listed = Folder { modified, ..Default::default() };
        let mut xmp = (complete && listed.modified.is_some()).then(HashSet::new);
        for (name, kind) in entries {
            // (a name that is no text is not one a path can be compared with)
            let Some(name) = name.to_str() else {
                xmp = None;
                continue;
            };
            if let Some(set) = &mut xmp {
                if name.is_ascii() {
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".xmp") {
                        set.insert(lower);
                    }
                } else {
                    // (not ours to say what another name's other case is)
                    xmp = None;
                }
            }
            if matches!(kind, EntryKind::File(_)) && crate::import::is_supported(Path::new(name)) {
                listed.files.insert(name.to_string());
            }
        }
        listed.xmp = xmp;
        self.folders.insert(folder.to_path_buf(), listed);
    }

    /// The folders that hold `files` and were not listed yet.
    pub(crate) fn unlisted(&self, files: &[String]) -> Vec<PathBuf> {
        let mut seen: HashSet<&Path> = HashSet::new();
        let dirs = files.iter().filter_map(|f| Path::new(f).parent());
        dirs.filter(|d| !self.folders.contains_key(*d) && seen.insert(*d)).map(Path::to_path_buf).collect()
    }

    /// The folders that hold `files` and have no listing or a listing that changed since it was taken.
    /// A listing with no usable time already leaves sidecar lookups to the disk.
    pub(crate) fn folders_to_list(&self, files: &[String], cancel: &std::sync::atomic::AtomicBool) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let dirs: Vec<&Path> = files.iter().filter_map(|f| Path::new(f).parent()).filter(|d| seen.insert(*d)).collect();
        let needs_listing = super::files::at_once(&dirs, cancel, |dir| {
            self.folders.get(*dir).is_none_or(|folder| folder.modified.is_some() && !self.unchanged(dir, folder.modified))
        });
        dirs.into_iter().zip(needs_listing).filter(|(_, needed)| *needed == Some(true)).map(|(dir, _)| dir.to_path_buf()).collect()
    }

    /// List the folders `dirs`, several at once, each counted in `done`. A photo in a folder without `.xmp` files is then
    /// looked up without a question to the disk ([`ListedFolders::find_for_import`]).
    pub(crate) fn list(&mut self, dirs: &[PathBuf], done: &AtomicUsize, cancel: &std::sync::atomic::AtomicBool) {
        // (each worker reduces its folder's entries to what is kept before the next: the names of every folder
        // are not held until the last is listed)
        let listings = super::files::at_once(dirs, cancel, |dir| {
            let compact = crate::walk::list_folder(dir, cancel).map(|(names, complete, modified)| {
                let mut one = ListedFolders::default();
                one.note(dir, names, complete, modified);
                // (only the `.xmp` names are asked for)
                one.forget_files();
                one
            });
            done.fetch_add(1, Ordering::Relaxed);
            compact
        });
        for listed in listings.into_iter().flatten().flatten() {
            self.absorb(listed);
        }
        self.forget_files();
    }

    /// A new batch of files is handled: look at the folders' times again. A folder's time is looked at
    /// once per batch for each listing (a look for each photo would cost the round trip each that the
    /// listing saves), so a sidecar added there while the batch is handled is not seen until the next batch.
    pub(crate) fn new_batch(&self) {
        self.checked.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The names of files are needed to take a path for a file (once the files are expanded, no more).
    pub(crate) fn forget_files(&mut self) {
        for f in self.folders.values_mut() {
            f.files = HashSet::new();
        }
    }

    /// Whether `dir` is as it was listed.
    fn unchanged(&self, dir: &Path, listed: Option<SystemTime>) -> bool {
        // (no time to compare with: not trusted, and the disk is not asked)
        let Some(listed) = listed else { return false };
        // (the lock only finds or makes the folder's cell: the disk is asked outside it, so the first lookups in
        // other folders are not held up by this round trip; a lookup in the same folder waits for the answer in the
        // cell, so the folder is still looked at once)
        let cell = {
            let mut checked = self.checked.lock().unwrap_or_else(|e| e.into_inner());
            match checked.get(dir) {
                Some(cell) => Arc::clone(cell),
                None => Arc::clone(checked.entry(dir.to_path_buf()).or_default()),
            }
        };
        *cell.get_or_init(|| {
            self.looked.fetch_add(1, Ordering::Relaxed);
            let now = std::fs::metadata(dir).and_then(|m| m.modified()).ok();
            now == Some(listed)
        })
    }

    /// Take over `walked`'s folders, which are newer than the ones held for them.
    pub(crate) fn absorb(&mut self, walked: ListedFolders) {
        let checked = self.checked.get_mut().unwrap_or_else(|e| e.into_inner());
        for (dir, folder) in walked.folders {
            checked.remove(&dir);
            self.folders.insert(dir, folder);
        }
    }

    /// Whether a listing says `path` is a file, as it was found: the disk need not be asked.
    /// Only while its folder is as it was listed (a file may have been replaced by a folder since;
    /// a folder with no usable time is never trusted).
    pub fn is_known_file(&self, path: &Path) -> bool {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else { return false };
        // (the path ends in that name: no `/.` or separator after it, which the disk would resolve)
        path.to_str().is_some_and(|p| p.ends_with(name))
            && self.folders.get(dir).is_some_and(|f| f.files.contains(name) && self.unchanged(dir, f.modified))
    }

    /// Whether the listing of `original`'s folder shows that none of its sidecar names `candidates` is there.
    /// `false` where it can't say: the folder was not listed (or not completely), or a name is
    /// one the disk may resolve another way.
    fn rules_out(&self, original: &str, mut candidates: impl Iterator<Item = PathBuf>) -> bool {
        let path = Path::new(original);
        let Some(dir) = path.parent() else { return false };
        let Some((xmp, modified)) = self.folders.get(dir).and_then(|f| Some((f.xmp.as_ref()?, f.modified))) else { return false };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
        if !original.ends_with(name) || crate::sync::asks_the_disk(name) || !crate::sync::plain_name(name) || !self.unchanged(dir, modified) {
            return false;
        }
        candidates
            .all(|c| c.file_name().and_then(|n| n.to_str()).is_some_and(|n| crate::sync::plain_name(n) && !xmp.contains(&n.to_ascii_lowercase())))
    }

    /// [`crate::sidecar::find_sidecar_for_import`], without asking the disk where the listing shows
    /// there is none: a file that owns its stem sidecar ([`crate::sidecar::ImportStems`]) is looked
    /// up as [`ListedFolders::find`] does; one that doesn't reads only its own `<file>.xmp`, and the disk is not asked
    /// either where the listing shows that there is none.
    pub(crate) fn find_for_import(&self, stems: &crate::sidecar::ImportStems, naming: SidecarNaming, original: &str) -> Option<PathBuf> {
        #[cfg(test)]
        self.lookers.lock().unwrap_or_else(|e| e.into_inner()).insert(std::thread::current().id());
        if stems.owns(original) {
            return self.find(original, naming);
        }
        let own = crate::sidecar::SidecarLookup { naming, owns_stem: false, region_frame: Default::default() };
        if self.rules_out(original, own.candidates(original)) {
            return None;
        }
        self.asked.fetch_add(1, Ordering::Relaxed);
        crate::sidecar::find_sidecar_for_import(stems, naming, original)
    }

    /// [`find_sidecar`], without asking the disk where the listing shows there is none.
    pub(crate) fn find(&self, original: &str, naming: SidecarNaming) -> Option<PathBuf> {
        if self.rules_out(original, sidecar_candidates(original, naming)) {
            return None;
        }
        self.asked.fetch_add(1, Ordering::Relaxed);
        find_sidecar(original, naming)
    }
}
