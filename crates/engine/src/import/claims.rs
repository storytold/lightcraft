//! Which files prepared imports are about to reference, so cleaning up after an abandoned import never removes a file
//! another one has cataloged or readied.

use super::{HashMap, Path, PathBuf, Session, Source};
use crate::import_move::{Written, compare_key, compare_key_in, remove_written};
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
    dir: Option<PathBuf>,
    generation: u64,
}

impl ImportLibrary {
    pub(crate) fn current(s: &Session) -> Self {
        Self { dir: s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()), generation: s.library_generation() }
    }

    fn same_as(&self, other: &Self) -> bool {
        match (&self.dir, &other.dir) {
            (Some(a), Some(b)) => compare_key(a) == compare_key(b),
            (None, None) => self.generation == other.generation,
            _ => false,
        }
    }
}

#[derive(Debug)]
struct PendingCleanup {
    library: ImportLibrary,
    file: Written,
}

#[derive(Debug, Default)]
struct ClaimedPaths {
    by_owner: HashMap<u64, Vec<PathBuf>>,
    by_path: HashMap<PathBuf, HashSet<u64>>,
    /// Removals that had to wait for a competing prepared import, or for their library to be open again. The session
    /// retries them on its own thread, against the catalog of the library the files were prepared in.
    pending: Vec<PendingCleanup>,
}

/// One cleanup pass's view of the catalog's file paths. The first membership check resolves every
/// catalog path once; all removals in the same pass reuse that set. It is never kept across
/// passes, so a later one sees the catalog as it is then.
struct CatalogPathSet<'a> {
    session: &'a Session,
    paths: std::cell::OnceCell<HashSet<PathBuf>>,
}

impl<'a> CatalogPathSet<'a> {
    fn new(session: &'a Session) -> Self {
        Self { session, paths: std::cell::OnceCell::new() }
    }

    fn contains(&self, key: &Path) -> bool {
        self.paths
            .get_or_init(|| {
                #[cfg(test)]
                hooks::CATALOG_PATH_SCANS.with(|n| n.set(n.get() + 1));
                let sources = self.session.catalog.photos().filter_map(|p| match &p.source {
                    Source::File { path } => Some(compare_key(Path::new(path))),
                    _ => None,
                });
                sources.collect()
            })
            .contains(key)
    }
}

impl ImportClaims {
    fn lock(&self) -> std::sync::MutexGuard<'_, ClaimedPaths> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Remove `files`, which an import that will never be committed wrote into `library`: each only while it is still
    /// the file written, no catalog record points at it, and no live prepared import but `claim`'s own references it.
    pub(super) fn discard(&self, s: &Session, library: &ImportLibrary, claim: Option<&ImportClaim>, files: impl Iterator<Item = Written>) {
        let open = library.same_as(&ImportLibrary::current(s));
        let catalog = CatalogPathSet::new(s);
        for file in files {
            #[cfg(test)]
            hooks::run(&hooks::CLEANUP_PAUSE, &file.path);
            let mut claimed = self.lock();
            if !open || !claimed.remove(&file, claim.map(|c| c.owner), &catalog) {
                claimed.pending.push(PendingCleanup { library: library.clone(), file });
            }
        }
    }

    /// Retry the removals that had to wait. Called on the session's thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn retry_pending(&self, s: &Session) {
        let mut claimed = self.lock();
        if claimed.pending.is_empty() {
            return;
        }
        let current = ImportLibrary::current(s);
        let catalog = CatalogPathSet::new(s);
        for p in std::mem::take(&mut claimed.pending) {
            if !p.library.same_as(&current) || !claimed.remove(&p.file, None, &catalog) {
                claimed.pending.push(p);
            }
        }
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
    /// Remove `file` unless a prepared import other than `owner` references it (`false`: try again later). The claim
    /// check, the catalog check and the removal are one step under the claims lock: a preparation cannot register its
    /// claim in between and be left pointing at a file this cleanup just removed.
    fn remove(&self, file: &Written, owner: Option<u64>, catalog: &CatalogPathSet<'_>) -> bool {
        let key = compare_key(&file.path);
        if self.by_path.get(&key).is_some_and(|owners| owners.iter().any(|o| Some(*o) != owner)) {
            return false;
        }
        if !catalog.contains(&key) {
            #[cfg(test)]
            hooks::run(&hooks::BEFORE_UNLINK, &file.path);
            remove_written(std::slice::from_ref(file));
        }
        true
    }
}

/// One prepared batch's claims. Dropping the batch releases them (after a commit, its catalog
/// records are the ownership; a discarded batch leaves no references behind).
pub(crate) struct ImportClaim {
    owner: u64,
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

    pub(super) fn run(slot: &'static Slot, path: &Path) {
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
        let s = Session::new();
        let paths: Vec<PathBuf> = files.iter().map(|w| w.path.clone()).collect();
        hooks::CATALOG_PATH_SCANS.with(|n| n.set(0));
        s.import_claims.discard(&s, &ImportLibrary::current(&s), None, files.into_iter());
        assert_eq!(hooks::CATALOG_PATH_SCANS.with(|n| n.get()), 1, "one cleanup pass must reuse one catalog path set");
        assert!(paths.iter().all(|p| !p.exists()), "all unclaimed copies are removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_holds_the_claims_lock_from_its_final_check_through_unlink() {
        let (dir, files) = copies("lock", 1);
        let s = Session::new();
        let paths: Vec<PathBuf> = files.iter().map(|w| w.path.clone()).collect();
        let observed = Arc::new(AtomicBool::new(false));
        let (seen, probe) = (observed.clone(), s.import_claims.clone());
        let locked = move |_: &Path| seen.store(matches!(probe.inner.try_lock(), Err(std::sync::TryLockError::WouldBlock)), Ordering::SeqCst);
        hooks::with(&hooks::BEFORE_UNLINK, locked, || {
            s.import_claims.discard(&s, &ImportLibrary::current(&s), None, files.into_iter());
        });
        assert!(paths.iter().all(|p| !p.exists()), "the unclaimed copy is removed");
        assert!(observed.load(Ordering::SeqCst), "another import must not be able to claim the path between the final check and the removal");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
