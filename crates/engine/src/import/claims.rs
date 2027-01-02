//! Which files prepared imports are about to reference, so cleaning up after an abandoned import never removes a file
//! another one has cataloged or readied.

use super::{HashMap, Path, PathBuf, Session};
use crate::import_move::{compare_key, compare_key_among, compare_key_in, folder_of, resolved_folder};
use std::collections::HashSet;

/// Paths prepared imports have claimed but not committed yet. The session's cleanup of an
/// abandoned import asks this before removing a file: another import may have readied that
/// same path and be about to point a catalog record at it.
#[derive(Clone, Debug, Default)]
pub(crate) struct ImportClaims {
    inner: std::sync::Arc<std::sync::Mutex<ClaimedPaths>>,
}

/// The library a prepared import belongs to. A disk library is identified by its folder so its
/// cleanup can resume after reopening it; an in-memory catalog belongs to one session generation.
#[derive(Debug, Clone, Default)]
pub(crate) struct ImportLibrary {
    /// The folder, resolved to compare by.
    dir: Option<PathBuf>,
    /// The folder as it was opened.
    opened: Option<PathBuf>,
    /// Whether the folder was not resolved (nobody asked yet, or its disk was away): it goes by `opened` then.
    away: bool,
    generation: u64,
}

impl ImportLibrary {
    /// The open library, by the path it was opened by: no disk is asked.
    pub(crate) fn unresolved(s: &Session) -> Self {
        let opened = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        Self { dir: None, away: opened.is_some(), opened, generation: s.library_generation() }
    }

    /// This library with its folder resolved, which asks the disk it is on: a slow one holds up who calls this.
    pub(super) fn resolve(&self) -> Self {
        Self::at(self.opened.clone(), self.generation)
    }

    /// The library in `folder`, which the session calls `generation`. If the folder can't be resolved it is
    /// [away](Self::is_away).
    pub(super) fn at(folder: Option<PathBuf>, generation: u64) -> Self {
        let real = folder.as_ref().map(std::fs::canonicalize);
        let away = matches!(real, Some(Err(_)));
        let dir = real.and_then(|r| r.ok()).or_else(|| folder.clone()).map(|f| compare_key(&f));
        Self { dir, opened: folder, away, generation }
    }

    /// Whether its folder was not there to resolve, so it goes by the path it was opened by. A later look may find it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn is_away(&self) -> bool {
        self.away
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn same_as(&self, other: &Self) -> bool {
        // (as long as it is open it is the same one, whatever its folder resolved to)
        self.generation == other.generation
            || self.dir.is_some() && self.dir == other.dir
            // (a mapped drive or a link leads elsewhere once its disk is back)
            || (self.away || other.away) && self.opened.is_some() && self.opened == other.opened
    }
}

#[derive(Debug, Default)]
pub(super) struct ClaimedPaths {
    by_owner: HashMap<u64, Vec<PathBuf>>,
    by_path: HashMap<PathBuf, HashSet<u64>>,
}

impl ImportClaims {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, ClaimedPaths> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn release(&self, owner: u64) {
        let mut claimed = self.lock();
        for key in claimed.by_owner.remove(&owner).unwrap_or_default() {
            if let Some(owners) = claimed.by_path.get_mut(&key) {
                owners.remove(&owner);
                if owners.is_empty() {
                    claimed.by_path.remove(&key);
                }
            }
        }
    }
}

impl ClaimedPaths {
    /// Whether a prepared import other than `owner` references the file with this key.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn by_another(&self, key: &Path, owner: Option<u64>) -> bool {
        self.by_path.get(key).is_some_and(|owners| owners.iter().any(|o| Some(*o) != owner))
    }
}

/// One prepared batch's claims. Dropping the batch releases them (after a commit, its catalog
/// records are the ownership; a discarded batch leaves no references behind).
pub(crate) struct ImportClaim {
    pub(super) owner: u64,
    claims: ImportClaims,
    /// What this batch already asked about: the folders it resolved, and the paths it claimed. A path claimed again
    /// (a stored path that is its input) costs nothing, and a folder's files share one resolution of it.
    memo: std::sync::Mutex<Memo>,
}

#[derive(Default)]
struct Memo {
    parents: HashMap<PathBuf, PathBuf>,
    claimed: HashSet<PathBuf>,
}

impl std::fmt::Debug for ImportClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportClaim").field("owner", &self.owner).finish()
    }
}

impl ImportClaim {
    pub(super) fn new(claims: ImportClaims) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self { owner: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), claims, memo: Default::default() }
    }

    pub(super) fn add(&self, path: &Path) {
        // (resolved outside the claims lock: another import's cleanup waits on it)
        let key = {
            let mut memo = self.memo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !memo.claimed.insert(path.to_path_buf()) {
                return;
            }
            compare_key_in(path, &mut memo.parents)
        };
        let mut claimed = self.claims.lock();
        claimed.by_owner.entry(self.owner).or_default().push(key.clone());
        claimed.by_path.entry(key).or_default().insert(self.owner);
    }

    /// [`ImportClaim::add`] for each of `paths`, several at once: first the folders not resolved yet, each once, then
    /// the files' own names. On a network share each of those is a round trip, and a batch waited for them one file
    /// after another before it read any file.
    pub(super) fn add_all(&self, paths: &[&Path]) {
        let (todo, mut parents) = {
            let mut memo = self.memo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let todo: Vec<&Path> = paths.iter().copied().filter(|p| memo.claimed.insert(p.to_path_buf())).collect();
            (todo, std::mem::take(&mut memo.parents))
        };
        // (never cut short: every input is claimed before any of them is read)
        let never = std::sync::atomic::AtomicBool::new(false);
        let folders: HashSet<PathBuf> = todo.iter().filter_map(|p| folder_of(p)).filter(|f| !parents.contains_key(f)).collect();
        let folders: Vec<PathBuf> = folders.into_iter().collect();
        for (folder, out) in folders.iter().zip(super::files::at_once(&folders, &never, |f| resolved_folder(f))) {
            if let Some(out) = out.flatten() {
                parents.insert(folder.clone(), out);
            }
        }
        let known = &parents;
        let keys: Vec<PathBuf> = super::files::at_once(&todo, &never, |p| compare_key_among(p, known)).into_iter().flatten().collect();
        self.memo.lock().unwrap_or_else(std::sync::PoisonError::into_inner).parents = parents;
        let mut claimed = self.claims.lock();
        for key in keys {
            claimed.by_owner.entry(self.owner).or_default().push(key.clone());
            claimed.by_path.entry(key).or_default().insert(self.owner);
        }
    }
}

impl Drop for ImportClaim {
    fn drop(&mut self) {
        self.claims.release(self.owner);
    }
}

/// Test-only pauses for the cleanup interleavings: a claim can arrive while cleanup is between two files, and the final
/// check and removal must be one step.
#[cfg(test)]
pub(crate) mod hooks {
    use super::Path;
    use std::cell::{Cell, RefCell};

    type Hook = Option<Box<dyn Fn(&Path)>>;
    type Slot = std::thread::LocalKey<RefCell<Hook>>;

    thread_local! {
        pub(crate) static CLEANUP_PAUSE: RefCell<Hook> = const { RefCell::new(None) };
        pub(crate) static BEFORE_UNLINK: RefCell<Hook> = const { RefCell::new(None) };
        pub(crate) static CATALOG_PATH_SCANS: Cell<usize> = const { Cell::new(0) };
    }

    pub(in crate::import) fn run(slot: &'static Slot, path: &Path) {
        slot.with(|slot| {
            if let Some(hook) = slot.borrow().as_ref() {
                hook(path);
            }
        });
    }

    /// Run `hook` at `slot` on this thread while `f` runs.
    pub(crate) fn with(slot: &'static Slot, hook: impl Fn(&Path) + 'static, f: impl FnOnce()) {
        slot.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        f();
        slot.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::leftovers::Leftover;
    use crate::import_move::Written;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn copies(tag: &str, n: usize) -> (PathBuf, Vec<Written>) {
        let dir = std::env::temp_dir().join(format!("lc-import-claims-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = (0..n).map(|i| {
            let path = dir.join(format!("copy-{i}.jpg"));
            std::fs::write(&path, b"copy").unwrap();
            let original = dir.join(format!("original-{i}.jpg"));
            std::fs::write(&original, b"copy").unwrap();
            Written::copy_of(&original, &path, None).unwrap()
        });
        let files = files.collect();
        (dir, files)
    }

    fn discard(s: &mut Session, files: Vec<Written>) {
        let library = ImportLibrary::unresolved(s);
        s.import_leftovers.add(&library, None, files.into_iter().map(Leftover::Written));
        s.finish_import_cleanup();
    }

    #[test]
    fn a_batch_claims_the_key_a_cleanup_looks_up_and_asks_once_per_path() {
        let (dir, files) = copies("keys", 3);
        let claims = ImportClaims::default();
        let claim = ImportClaim::new(claims.clone());
        for file in &files {
            claim.add(&file.path);
        }
        // a path claimed again (a stored path that is its input) is not a second claim
        claim.add(&files[0].path);
        // a file that is not there, in a folder that is not there, is still claimed
        claim.add(&dir.join("later").join("not-yet.jpg"));
        let held = claims.lock();
        assert_eq!(held.by_owner[&claim.owner].len(), 4, "three files and the one to come, each once");
        for file in &files {
            assert!(held.by_path.contains_key(&compare_key(&file.path)), "{:?} is claimed under the key a cleanup compares by", file.path);
        }
        assert!(held.by_path.contains_key(&compare_key(&dir.join("later").join("not-yet.jpg"))));
        drop(held);
        // the folder was not there when it was first asked about, so that answer was not kept: once it is made, its
        // files are keyed on what it is then
        assert!(!claim.memo.lock().unwrap().parents.contains_key(&dir.join("later")));
        std::fs::create_dir_all(dir.join("later")).unwrap();
        let made = dir.join("later").join("b.jpg");
        claim.add(&made);
        assert!(claims.lock().by_path.contains_key(&compare_key(&made)));
        assert!(claim.memo.lock().unwrap().parents.contains_key(&dir.join("later")), "an existing folder is kept for the next file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A batch's files claimed together are each claimed once, under the key a cleanup compares by, in whichever
    /// folder they are (one that is not there included), and the folders that are there are kept for its next claims.
    #[test]
    fn files_claimed_together_get_the_keys_a_cleanup_looks_up() {
        let (dir, files) = copies("together", 20);
        std::fs::create_dir_all(dir.join("other")).unwrap();
        let other: Vec<PathBuf> = (0..20).map(|i| dir.join("other").join(format!("o-{i}.jpg"))).collect();
        let missing = dir.join("later").join("not-yet.jpg");
        let mut paths: Vec<&Path> = files.iter().map(|f| f.path.as_path()).chain(other.iter().map(PathBuf::as_path)).collect();
        paths.push(&missing);
        // a path named twice (a stored path that is its input) is one claim
        paths.push(&files[3].path);
        let claims = ImportClaims::default();
        let claim = ImportClaim::new(claims.clone());
        claim.add_all(&paths);
        claim.add_all(&paths[..5]);
        let held = claims.lock();
        assert_eq!(held.by_owner[&claim.owner].len(), 20 + 20 + 1, "each file once");
        for p in &paths {
            assert!(held.by_path.get(&compare_key(p)).is_some_and(|owners| owners.contains(&claim.owner)), "{p:?} is not claimed under its key");
        }
        drop(held);
        let memo = claim.memo.lock().unwrap();
        assert!(memo.parents.contains_key(&dir) && memo.parents.contains_key(&dir.join("other")), "an existing folder is kept");
        assert!(!memo.parents.contains_key(&dir.join("later")), "a folder that is not there is asked about again");
        drop(memo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_reached_through_a_dotdot_folder_gets_the_key_of_the_real_file() {
        let (dir, files) = copies("dotdot", 1);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let through = dir.join("sub").join("..").join("copy-0.jpg");
        let mut parents = HashMap::new();
        assert_eq!(crate::import_move::compare_key_in(&through, &mut parents), compare_key(&files[0].path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_cleanup_pass_reads_the_catalog_paths_once_for_all_its_copies() {
        let (dir, files) = copies("scan", 5);
        let mut s = Session::new();
        let paths: Vec<PathBuf> = files.iter().map(|w| w.path.clone()).collect();
        hooks::CATALOG_PATH_SCANS.with(|n| n.set(0));
        discard(&mut s, files);
        assert_eq!(hooks::CATALOG_PATH_SCANS.with(|n| n.get()), 1, "one cleanup pass must reuse one catalog path set");
        assert!(paths.iter().all(|p| !p.exists()), "all unclaimed copies are removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_holds_the_claims_lock_from_its_final_check_through_unlink() {
        let (dir, files) = copies("lock", 1);
        let mut s = Session::new();
        let paths: Vec<PathBuf> = files.iter().map(|w| w.path.clone()).collect();
        let observed = Arc::new(AtomicBool::new(false));
        let (seen, probe) = (observed.clone(), s.import_claims.clone());
        let locked = move |_: &Path| seen.store(matches!(probe.inner.try_lock(), Err(std::sync::TryLockError::WouldBlock)), Ordering::SeqCst);
        hooks::with(&hooks::BEFORE_UNLINK, locked, || discard(&mut s, files));
        assert!(paths.iter().all(|p| !p.exists()), "the unclaimed copy is removed");
        assert!(observed.load(Ordering::SeqCst), "another import must not be able to claim the path between the final check and the removal");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
