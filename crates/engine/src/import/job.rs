use super::commit::{How, Plan, Slot, Transfer, commit_prepared, name_family, run_transfers, system_clock};
use super::files::{BrowsedFile, Seen, browsed_files_changed, expand_report_knowing, probe_all, reusable_probes, sidecars_of};
use super::types::{FileFacts, ImportCandidate, ImportMode, ImportOptions, ImportReport, Kept, OnDeleted};
use super::{HashMap, ListedFolders, MediaKind, Path, PathBuf, Photo, PhotoId, ProbeInfo, Session, Source};

/// Import files/folders. See the module docs.
pub fn import(s: &mut Session, paths: &[String], mode: ImportMode) -> crate::Result<ImportReport> {
    import_with(s, paths, &ImportOptions { mode, ..Default::default() })
}

/// Import files/folders with options (preset, keywords). See the module docs.
///
/// The file-system half ([`ImportJob::prepare`]: expanding folders, probing, reading sidecars,
/// copying / placing files) and the catalog half ([`commit_prepared`]) are separate so the app can
/// run the first on a worker thread; here both run in turn.
pub fn import_with(s: &mut Session, paths: &[String], opts: &ImportOptions) -> crate::Result<ImportReport> {
    let mut job = ImportJob::new(s, opts.clone())?;
    let prepared = job.prepare(paths, &std::sync::atomic::AtomicBool::new(false));
    // probes a scan left for files not imported now stay for a later import
    s.import_probes.extend(std::mem::take(&mut job.cache));
    commit_prepared(s, &job.opts, &job.now, prepared)
}

/// Everything the file-system half of an import needs, detached from the session so it can run
/// on another thread (a network share or a card can take minutes). Built by [`ImportJob::new`];
/// [`ImportJob::prepare`] may be called for several batches in turn (renamed copies keep counting,
/// duplicates are found across batches); each batch is then [`commit_prepared`] on the session.
pub struct ImportJob {
    pub opts: ImportOptions,
    /// The mode in effect (Copy / Move become Add only in the browser, whose library has no folder).
    mode: ImportMode,
    lib_dir: Option<PathBuf>,
    copy_root: Option<PathBuf>,
    /// [`ImportOptions::backup`], when the import copies or moves.
    backup_root: Option<PathBuf>,
    /// The library as it was when the import was set up, until it is looked up
    /// ([`ImportJob::look_up_library`], with the first files): setting an import up is the
    /// session's thread, and a table of a library of millions of photos takes seconds. With it,
    /// whether a photo in Recently Deleted is passed over (an import that replaces such photos,
    /// as the options said when the import was set up).
    pub(super) library: Option<(lightcraft_catalog::Catalog, bool)>,
    /// The library this job prepares into. It can differ from the session's current library by
    /// the time a worker's batch comes back, so its abandoned-copy cleanup carries this identity.
    library_identity: ImportLibrary,
    /// The library's files and the ones earlier batches brought in, by stem: what each batch's
    /// files are ranked against for the shared stem sidecars ([`crate::sidecar::ImportStems::against`]).
    /// Made with the first files, from the library as it was then.
    stem_rivals: Option<crate::sidecar::StemRivals>,
    /// path → (photo, a Local browse record?)
    pub(super) by_path: HashMap<String, (PhotoId, bool, Option<String>)>,
    /// path → the size the record of a browsed (Local) file has: a file of another size has been replaced since
    /// it was browsed ([`super::files::browsed_files_changed`])
    local_sizes: HashMap<String, u64>,
    /// content hash → the photo that has it (`None`: a file earlier in this import)
    pub(super) by_hash: HashMap<String, Option<PhotoId>>,
    /// Recently Deleted photos whose library file is gone: a copy import that matches one by
    /// content makes a durable library copy and restores the record onto it.
    trashed_missing: std::collections::HashSet<PhotoId>,
    /// Trashed photos this job already has a restore path for: a verified library copy, or an
    /// item whose own path the ordinary duplicate restore uses. A failed copy is not recorded,
    /// so a later file with the same bytes can try again.
    restore_handled: std::collections::HashSet<PhotoId>,
    pub(super) probe: Option<crate::media::FileProbe>,
    file_bytes: Option<crate::merge::ByteReader>,
    /// The session's prepared-import claims, shared with the thread this job moves to.
    claims: ImportClaims,
    /// Probes from a preceding scan (not read again). Taken back by the caller when the import
    /// ends — the Immich commit worker hands it to the session for the same purpose.
    pub(crate) cache: HashMap<String, ProbeInfo>,
    pub(super) naming: crate::sidecar::SidecarNaming,
    /// How face regions that don't say how the photo was turned are read ([`crate::sidecar::XmpPrefs::region_frame`]).
    pub(super) region_frame: lightcraft_meta::RegionFrame,
    /// The `.xmp` names in the folders [`ImportJob::expand`] listed.
    pub(super) listed: ListedFolders,
    now: String,
    /// Next rename number; `None` once the final representable value has been reserved.
    seq: Option<usize>,
    /// Files found so far (folders expanded) and handled so far, for progress.
    pub total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Of those, the files that have to be read first (not probed by a preceding scan) and the
    /// ones read so far: the step before they are handled.
    pub read_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub read_done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Paths prepared imports have claimed but not committed yet. The session's cleanup of an
/// abandoned import asks this before unlinking a file: another import may have readied that
/// same path and be about to point a catalog record at it.
#[derive(Clone, Debug, Default)]
pub(crate) struct ImportClaims {
    inner: std::sync::Arc<std::sync::Mutex<ClaimedPaths>>,
}

/// The library a prepared import belongs to. A disk library is identified by its folder so its
/// cleanup can resume after reopening it; an in-memory catalog belongs to one session generation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ImportLibrary {
    pub(crate) dir: Option<PathBuf>,
    pub(crate) generation: u64,
}

/// A trashed photo's file is not where the library had it (never on the web, where paths are
/// storage keys, not files).
pub(super) fn trashed_file_is_gone(cat: &lightcraft_catalog::Catalog, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32")
        && match cat.photo(id).map(|p| &p.source) {
            Some(Source::File { path }) => !Path::new(path).exists(),
            _ => false,
        }
}

impl ImportLibrary {
    pub(crate) fn current(s: &Session) -> Self {
        Self { dir: s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()), generation: s.library_generation() }
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        match (&self.dir, &other.dir) {
            (Some(a), Some(b)) => crate::import_move::compare_key(a) == crate::import_move::compare_key(b),
            (None, None) => self.generation == other.generation,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingCleanup {
    library: ImportLibrary,
    path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoveOutcome {
    Removed,
    /// No file was there (or the catalog already owns it): nothing to retry.
    Gone,
    /// Another live prepared import owns the path. Retry when its claim ends.
    Blocked,
}

#[derive(Debug, Default)]
struct ClaimedPaths {
    by_owner: HashMap<u64, Vec<PathBuf>>,
    by_path: HashMap<PathBuf, std::collections::HashSet<u64>>,
    /// Removals that had to wait for a competing prepared import. The session retries them on
    /// its own thread, against the catalog of the library the files were prepared in.
    pending: Vec<PendingCleanup>,
}

/// One cleanup pass's view of the catalog's file paths. The first membership check resolves every
/// catalog path once; all removals in the same pass reuse that set. It is never kept across public
/// calls, so a later pass sees the catalog as it is then.
pub(super) struct CatalogPathSet<'a> {
    session: &'a Session,
    paths: std::cell::OnceCell<std::collections::HashSet<PathBuf>>,
}

impl<'a> CatalogPathSet<'a> {
    pub(super) fn new(session: &'a Session) -> Self {
        Self { session, paths: std::cell::OnceCell::new() }
    }

    fn contains(&self, path: &Path) -> bool {
        let wanted = crate::import_move::compare_key(path);
        self.paths
            .get_or_init(|| {
                #[cfg(test)]
                CATALOG_PATH_SCANS.with(|n| n.set(n.get() + 1));
                self.session
                    .catalog
                    .photos()
                    .filter_map(|p| match &p.source {
                        Source::File { path } => Some(crate::import_move::compare_key(Path::new(path))),
                        _ => None,
                    })
                    .collect()
            })
            .contains(&wanted)
    }
}

#[cfg(test)]
type CleanupHook = dyn Fn(&Path) + 'static;

#[cfg(test)]
thread_local! {
    /// Test-only pauses for the cleanup interleavings: a claim can arrive while cleanup is between
    /// its check and unlink, or the final check and unlink must be one atomic step.
    static CLEANUP_PAUSE: std::cell::RefCell<Option<Box<CleanupHook>>> = const { std::cell::RefCell::new(None) };
    static BEFORE_UNLINK: std::cell::RefCell<Option<Box<CleanupHook>>> = const { std::cell::RefCell::new(None) };
    static CATALOG_PATH_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_catalog_path_scans() {
    CATALOG_PATH_SCANS.with(|n| n.set(0));
}

#[cfg(test)]
pub(crate) fn catalog_path_scans() -> usize {
    CATALOG_PATH_SCANS.with(|n| n.get())
}

/// Pause the calling thread's next cleanup removal before its final claim check.
#[cfg(test)]
pub(crate) fn on_cleanup_pause(hook: impl Fn(&Path) + 'static) {
    CLEANUP_PAUSE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
pub(crate) fn clear_cleanup_pause() {
    CLEANUP_PAUSE.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(test)]
fn cleanup_pause(path: &Path) {
    CLEANUP_PAUSE.with(|slot| {
        if let Some(hook) = slot.borrow().as_ref() {
            hook(path);
        }
    });
}

#[cfg(test)]
fn on_before_unlink(hook: impl Fn(&Path) + 'static) {
    BEFORE_UNLINK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn clear_before_unlink() {
    BEFORE_UNLINK.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(test)]
fn before_unlink(path: &Path) {
    BEFORE_UNLINK.with(|slot| {
        if let Some(hook) = slot.borrow().as_ref() {
            hook(path);
        }
    });
}

impl ImportClaims {
    fn add(&self, owner: u64, path: &Path) {
        let key = crate::import_move::compare_key(path);
        let mut claimed = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        claimed.by_owner.entry(owner).or_default().push(key.clone());
        claimed.by_path.entry(key).or_default().insert(owner);
    }

    fn defer_locked(claimed: &mut ClaimedPaths, library: &ImportLibrary, path: &Path) {
        let key = crate::import_move::compare_key(path);
        if !claimed.pending.iter().any(|p| p.library.same_as(library) && crate::import_move::compare_key(&p.path) == key) {
            claimed.pending.push(PendingCleanup { library: library.clone(), path: path.to_path_buf() });
        }
    }

    /// Remove `path` unless another live prepared import owns it. The claim check and the unlink
    /// are one step under the claims lock: a preparation cannot register its claim in between and
    /// be left pointing at a file this cleanup just removed. A blocked removal stays pending for
    /// [`ImportClaims::retry_pending`] once the competing claim ends.
    fn remove_unclaimed(&self, library: &ImportLibrary, path: &Path, owner: Option<u64>, cataloged: impl FnOnce() -> bool) -> RemoveOutcome {
        let key = crate::import_move::compare_key(path);
        let mut claimed = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if claimed.by_path.get(&key).is_some_and(|owners| owners.iter().any(|o| Some(*o) != owner)) {
            Self::defer_locked(&mut claimed, library, path);
            return RemoveOutcome::Blocked;
        }
        if cataloged() {
            return RemoveOutcome::Gone;
        }
        #[cfg(test)]
        before_unlink(path);
        match std::fs::remove_file(path) {
            Ok(()) => RemoveOutcome::Removed,
            Err(_) => RemoveOutcome::Gone,
        }
    }

    fn defer(&self, library: &ImportLibrary, path: &Path) {
        let mut claimed = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::defer_locked(&mut claimed, library, path);
    }

    /// Retry removals that a competing prepared import blocked. Called on the session thread:
    /// the catalog check, claim check and unlink are all under the claims lock, and only against
    /// the catalog of the library the copy was made in (possibly reopened since).
    pub(crate) fn retry_pending(&self, s: &Session) {
        let current = ImportLibrary::current(s);
        let catalog = CatalogPathSet::new(s);
        let mut claimed = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = std::mem::take(&mut claimed.pending);
        let mut keep = Vec::with_capacity(pending.len());
        for p in pending {
            if !p.library.same_as(&current) {
                keep.push(p);
                continue;
            }
            let key = crate::import_move::compare_key(&p.path);
            if claimed.by_path.get(&key).is_some_and(|owners| !owners.is_empty()) {
                keep.push(p);
                continue;
            }
            if catalog.contains(&p.path) {
                continue;
            }
            #[cfg(test)]
            before_unlink(&p.path);
            let _ = std::fs::remove_file(&p.path);
        }
        claimed.pending = keep;
    }

    fn release(&self, owner: u64) {
        let mut claimed = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(paths) = claimed.by_owner.remove(&owner) else { return };
        for key in paths {
            let empty = claimed.by_path.get_mut(&key).is_some_and(|owners| {
                owners.remove(&owner);
                owners.is_empty()
            });
            if empty {
                claimed.by_path.remove(&key);
            }
        }
    }
}

/// One prepared batch's claims. Dropping the batch releases them (after a commit, its catalog
/// records are the ownership; a discarded batch leaves no references behind).
pub(crate) struct ImportClaim {
    owner: u64,
    claims: ImportClaims,
}

impl std::fmt::Debug for ImportClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportClaim").field("owner", &self.owner).finish()
    }
}

impl ImportClaim {
    fn new(claims: ImportClaims) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self { owner: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), claims }
    }

    fn add(&self, path: &Path) {
        self.claims.add(self.owner, path);
    }
}

impl Drop for ImportClaim {
    fn drop(&mut self) {
        self.claims.release(self.owner);
    }
}

/// What a batch needs to run the file-system half again for an item whose reason for being
/// skipped disappeared before commit (a duplicate permanently deleted after preparation).
#[derive(Debug, Clone)]
pub(super) struct Reprepare {
    opts: ImportOptions,
    now: String,
}

/// The outcome of [`ImportJob::prepare`] for one batch, in file order.
#[derive(Debug, Default)]
pub struct Prepared {
    pub scanned: usize,
    /// A Cancel left files of the batch undone (they have no item): the batch is not the whole of
    /// what was asked. A Cancel that came after the last file was prepared leaves this `false`.
    pub cut_short: bool,
    /// What [`ImportJob::prepare`]'s folder walk left out.
    pub skipped: super::types::Skipped,
    pub(super) items: Vec<PreparedItem>,
    /// Paths this batch references, held until it commits or is dropped.
    pub(super) claims: Option<ImportClaim>,
    /// The library the batch was prepared in; its cleanup is only valid against that catalog.
    pub(super) library: Option<ImportLibrary>,
    /// The options and clock to prepare a vanished duplicate again at commit.
    pub(super) reprepare: Option<Reprepare>,
}

#[derive(Debug)]
pub(super) enum PreparedItem {
    /// A Local (browsed) record imported for real; with what its file is now when the file was replaced since it was
    /// browsed (the record is brought up to date).
    Promote(PhotoId, Option<Box<ProbeInfo>>),
    Duplicate {
        path: String,
        existing: Option<PhotoId>,
        reason: &'static str,
        hash: Option<String>,
        /// What the file itself says, when it was read ([`Duplicate::file`]).
        file: Option<Box<FileFacts>>,
    },
    Failed(String, String),
    Kept(Kept),
    Ready(Box<ReadyFile>),
}

#[derive(Debug)]
pub(super) struct ReadyFile {
    pub(super) path: String,
    pub(super) stored: String,
    pub(super) info: ProbeInfo,
    pub(super) sidecar: Option<crate::sidecar::SidecarData>,
    pub(super) placed: Option<crate::import_move::Placed>,
    /// This batch made `stored` with Copy (including a DNG converted from it), rather than adding
    /// a file that was already there.
    pub(super) copied: bool,
    /// [`ImportOptions::backup`]: its backup copy, or why it has none. `None`: no backup asked for.
    pub(super) backup: Option<Result<String, String>>,
    /// Backup files this batch created. An identical file already at the backup's place is not
    /// listed: an abandoned import must not remove it.
    pub(super) created_backups: Vec<String>,
    /// The Recently Deleted photo this copy was made to restore: its own file is gone, so the
    /// record is relinked to `stored` (a durable library copy) instead of the import's source.
    pub(super) restores: Option<PhotoId>,
}

impl Prepared {
    pub(super) fn owner(&self) -> Option<u64> {
        self.claims.as_ref().map(|c| c.owner)
    }

    /// Remember every path this batch may leave a catalog record pointing at, so another
    /// import's abandoned-batch cleanup cannot unlink it before this batch commits.
    fn claim_item(&self, item: &PreparedItem) {
        let (Some(claim), PreparedItem::Ready(r)) = (&self.claims, item) else { return };
        claim.add(Path::new(&r.path));
        claim.add(Path::new(&r.stored));
        if let Some(placed) = &r.placed {
            claim.add(&placed.dst);
            for sidecar in &placed.sidecars {
                claim.add(&sidecar.dst);
            }
        }
        if let Some(Ok(backup)) = &r.backup {
            claim.add(Path::new(backup));
        }
        for backup in &r.created_backups {
            claim.add(Path::new(backup));
        }
    }

    fn library_for(&self, s: &Session) -> ImportLibrary {
        self.library.clone().unwrap_or_else(|| ImportLibrary::current(s))
    }

    /// Remove `path` if no catalog record points at it and no other live prepared import owns it.
    /// The catalog check is inside the claims lock, with the unlink: a concurrent catalog commit
    /// cannot make the path referenced between the check and removal.
    fn cleanup_remove(&self, s: &Session, catalog: &CatalogPathSet<'_>, path: &Path) {
        #[cfg(test)]
        cleanup_pause(path);
        let library = self.library_for(s);
        s.import_claims.remove_unclaimed(&library, path, self.owner(), || catalog.contains(path));
    }

    /// Undo what the batch did on disk that only a commit would make permanent: files placed by a
    /// Move (their sources were never touched). Copies stay, like copies of a failed commit.
    pub fn rollback(&self) {
        for it in &self.items {
            if let PreparedItem::Ready(r) = it
                && let Some(pl) = &r.placed
            {
                for sc in pl.sidecars.iter().filter(|sc| sc.created) {
                    self.remove_unclaimed(&sc.dst);
                }
                self.remove_unclaimed(&pl.dst);
            }
        }
    }

    fn remove_unclaimed(&self, path: &Path) {
        #[cfg(test)]
        cleanup_pause(path);
        let library = self.library.clone().unwrap_or_default();
        match &self.claims {
            Some(claim) => {
                claim.claims.remove_unclaimed(&library, path, Some(claim.owner), || false);
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Queue the files of a batch prepared in another library: only that library's catalog can
    /// say whether another import has since referenced one of them.
    fn defer_to_origin(&self, s: &Session, library: &ImportLibrary) {
        for item in &self.items {
            let PreparedItem::Ready(r) = item else { continue };
            if let Some(pl) = &r.placed {
                for sc in pl.sidecars.iter().filter(|sc| sc.created) {
                    s.import_claims.defer(library, &sc.dst);
                }
                s.import_claims.defer(library, &pl.dst);
            }
            if r.copied {
                s.import_claims.defer(library, Path::new(&r.stored));
            }
            for backup in &r.created_backups {
                s.import_claims.defer(library, Path::new(backup));
            }
        }
    }

    /// Undo everything this batch created for an import that will never reach the catalog: Move
    /// destinations and their sidecars, copies made into the library, and backup copies this batch
    /// made. Files that were already there (an added photo, an identical backup) are left alone.
    /// A path another import has already cataloged or prepared is left alone too: it is that
    /// import's photo now, or will be when its batch commits. If the library has been switched,
    /// the removals wait until the original library is open again.
    pub(crate) fn discard_uncommitted(&self, s: &Session) {
        let library = self.library_for(s);
        if !library.same_as(&ImportLibrary::current(s)) {
            self.defer_to_origin(s, &library);
            return;
        }
        let catalog = CatalogPathSet::new(s);
        for item in &self.items {
            let PreparedItem::Ready(r) = item else { continue };
            if let Some(pl) = &r.placed {
                rollback_unless_cataloged(s, &catalog, pl, self.owner(), &library);
            }
            if r.copied {
                self.cleanup_remove(s, &catalog, Path::new(&r.stored));
            }
            for backup in &r.created_backups {
                self.cleanup_remove(s, &catalog, Path::new(backup));
            }
        }
    }

    /// Entries in the batch (after expanding folders).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Recheck Add-only entries against the owner catalog immediately before commit.
    /// Preparation may have run while another import added the same path or content.
    pub fn revalidate_add(&mut self, s: &Session) {
        self.revalidate_against(s, false);
    }

    /// Recheck a prepared batch against the catalog immediately before commit, disposing of
    /// copies made for entries that have become duplicates. An import prepared on a worker may
    /// have copied a photo into the library while another import added the same bytes.
    pub(crate) fn revalidate_for_commit(&mut self, s: &Session) {
        self.reprepare_vanished_duplicates(s);
        self.revalidate_against(s, true);
    }

    /// A duplicate can be permanently deleted between preparation and commit. Its staged file
    /// was never copied into the library, so keeping the stale `Duplicate` would report an id
    /// that no longer exists and then delete the only downloaded bytes. Prepare those files
    /// again against the catalog as it is now; the batch carries the original options because
    /// the `ImportJob` may have stayed on a worker thread.
    fn reprepare_vanished_duplicates(&mut self, s: &Session) {
        let Some(context) = self.reprepare.clone() else { return };
        let mut slots = Vec::new();
        let mut paths = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            if let PreparedItem::Duplicate { path, existing: Some(id), .. } = item
                && s.catalog.photo(*id).is_none()
            {
                slots.push(index);
                paths.push(path.clone());
            }
        }
        if paths.is_empty() {
            return;
        }
        let mut job = match ImportJob::snapshot(s, context.opts) {
            Ok(job) => job,
            Err(e) => {
                log::warn!("import: preparing a vanished duplicate again: {e}");
                return;
            }
        };
        job.now = context.now;
        let mut fresh = job.prepare_files(paths, &std::sync::atomic::AtomicBool::new(false));
        fresh.library = self.library.clone();
        if slots.len() != fresh.items.len() {
            // One input gives one outcome; if that ever changes, keep the original duplicate
            // rather than attaching an outcome to the wrong staged file.
            fresh.discard_uncommitted(s);
            log::warn!("import: preparing {} vanished duplicates returned {} items", slots.len(), fresh.items.len());
            return;
        }
        // Keep the new copies claimed by this batch after the fresh batch's own claim drops.
        if self.claims.is_some() {
            for item in &fresh.items {
                self.claim_item(item);
            }
        } else {
            self.claims = fresh.claims.take();
        }
        for (index, item) in slots.into_iter().zip(fresh.items) {
            self.items[index] = item;
        }
    }

    fn revalidate_against(&mut self, s: &Session, discard_created: bool) {
        // Preparation passes over Recently Deleted for `on_deleted: fresh`; revalidation must
        // not turn the resulting Ready item back into a duplicate of the trashed record.
        let fresh = self.reprepare.as_ref().is_some_and(|r| r.opts.on_deleted == OnDeleted::Fresh);
        let mut paths = HashMap::new();
        let mut hashes = HashMap::new();
        for photo in s.catalog.photos() {
            if photo.deleted && fresh {
                continue;
            }
            if let Source::File { path } = &photo.source {
                paths.insert(normalize_import_path(path), photo.id);
            }
            // A Local-only browse record isn't an in-library copy, so its bytes don't block an import
            // (the same rule as `look_up_library`); its path still counts above.
            if !photo.local
                && let Some(hash) = &photo.content_hash
            {
                hashes.insert(hash.clone(), photo.id);
            }
        }
        let owner = self.owner();
        let library = self.library_for(s);
        let catalog = CatalogPathSet::new(s);
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            let PreparedItem::Ready(ready) = item else {
                items.push(item);
                continue;
            };
            let ReadyFile { path, stored, info, sidecar, placed, copied, backup, created_backups, restores } = *ready;
            if let Some(target) = restores {
                let photo = s.catalog.photo(target);
                if photo.is_some_and(|p| p.deleted) && trashed_file_is_gone(&s.catalog, target) {
                    // The record still needs the durable copy this batch made for it.
                    items.push(PreparedItem::Ready(Box::new(ReadyFile {
                        path,
                        stored,
                        info,
                        sidecar,
                        placed,
                        copied,
                        backup,
                        created_backups,
                        restores,
                    })));
                    continue;
                }
                if photo.is_some() {
                    // Its original is back, or another import restored it: the copy is not
                    // needed, and the ordinary restore/duplicate path reports the outcome.
                    if let Some(placed) = &placed {
                        rollback_unless_cataloged(s, &catalog, placed, owner, &library);
                    } else if discard_created && copied {
                        self.cleanup_remove(s, &catalog, Path::new(&stored));
                    }
                    if discard_created {
                        for backup in &created_backups {
                            self.cleanup_remove(s, &catalog, Path::new(backup));
                        }
                    }
                    items.push(PreparedItem::Duplicate {
                        path,
                        existing: Some(target),
                        reason: "content",
                        hash: info.content_hash,
                        file: Some(Box::new(FileFacts {
                            meta: info.meta,
                            captured: info.captured,
                            orientation: info.orientation,
                            stated_orientation: info.stated_orientation,
                            sidecar,
                            proraw_local_tone: info.proraw_local_tone,
                        })),
                    });
                    continue;
                }
                // The trashed record is gone: the copy becomes an ordinary new photo.
            }
            let existing_path = paths.get(&normalize_import_path(&stored)).copied().or_else(|| paths.get(&normalize_import_path(&path)).copied());
            let existing_hash = info.content_hash.as_ref().and_then(|hash| hashes.get(hash).copied());
            if let Some(existing) = existing_path.or(existing_hash) {
                if let Some(placed) = &placed {
                    rollback_unless_cataloged(s, &catalog, placed, owner, &library);
                } else if discard_created && copied {
                    // only a copy this batch made, and only when no catalog record or other
                    // prepared import points at it
                    self.cleanup_remove(s, &catalog, Path::new(&stored));
                }
                if discard_created {
                    for backup in &created_backups {
                        self.cleanup_remove(s, &catalog, Path::new(backup));
                    }
                }
                items.push(PreparedItem::Duplicate {
                    path,
                    existing: Some(existing),
                    reason: if existing_path.is_some() { "path" } else { "content" },
                    hash: info.content_hash,
                    file: Some(Box::new(FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                    })),
                });
            } else {
                items.push(PreparedItem::Ready(Box::new(ReadyFile {
                    path,
                    stored,
                    info,
                    sidecar,
                    placed,
                    copied,
                    backup,
                    created_backups,
                    restores: None,
                })));
            }
        }
        self.items = items;
    }
}

/// Why `backup` can't be an import's backup folder ([`ImportOptions::backup`]), if it can't: the
/// import doesn't copy or move (`transfer`: as asked; `mode`: in effect, Add in a library that keeps
/// its files in its own storage), or the folder is the destination `root`, inside it, or holds it —
/// a backup there could land on the main copies themselves and be counted as made.
pub fn backup_folder_error(mode: ImportMode, transfer: bool, root: Option<&Path>, backup: &Path) -> Option<String> {
    if !transfer {
        return Some("a backup copy is made only when the photos are copied or moved (mode copy or move)".into());
    }
    if mode == ImportMode::Add {
        return Some("this library keeps its photos in its own storage, so no backup copy can be made".into());
    }
    let root = root?;
    // (compared resolved: absolute, links and `..` followed, also for a folder that doesn't exist yet,
    // so `<root>/../bk` beside the destination is no overlap)
    let (b, r) = (crate::import_move::compare_key(backup), crate::import_move::compare_key(root));
    (b.starts_with(&r) || r.starts_with(&b))
        .then(|| format!("the backup folder {} must be outside the destination {} and not contain it", backup.display(), root.display()))
}

/// Why `opts.backup` can't be this import's backup folder in `s`, if it can't ([`backup_folder_error`]
/// with the mode and destination the import will use). `None` without a backup folder.
pub fn backup_refusal(s: &Session, opts: &ImportOptions) -> Option<String> {
    let backup = opts.backup.as_deref().map(str::trim).filter(|b| !b.is_empty())?;
    let transfer = matches!(opts.mode, ImportMode::Copy | ImportMode::Move);
    let mode = if cfg!(target_arch = "wasm32") && transfer && s.library.as_ref().is_some_and(|l| !l.on_disk) { ImportMode::Add } else { opts.mode };
    let root = opts
        .destination
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Originals")));
    backup_folder_error(mode, transfer, root.as_deref(), Path::new(backup))
}

fn normalize_import_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) { path.to_lowercase() } else { path }
}

/// Undo a Move's placements, except files another import has cataloged or prepared since: those
/// are its photos now (or will be), not this batch's to unlink.
fn rollback_unless_cataloged(
    s: &Session,
    catalog: &CatalogPathSet<'_>,
    placed: &crate::import_move::Placed,
    owner: Option<u64>,
    library: &ImportLibrary,
) {
    for sc in placed.sidecars.iter().filter(|sc| sc.created) {
        remove_unless_cataloged(s, catalog, &sc.dst, owner, library);
    }
    remove_unless_cataloged(s, catalog, &placed.dst, owner, library);
}

fn remove_unless_cataloged(s: &Session, catalog: &CatalogPathSet<'_>, path: &Path, owner: Option<u64>, library: &ImportLibrary) {
    #[cfg(test)]
    cleanup_pause(path);
    s.import_claims.remove_unclaimed(library, path, owner, || catalog.contains(path));
}

/// A failed commit's Moves, for [`super::commit`]. All placements share one catalog-path pass.
pub(crate) fn rollback_failed_commit(s: &Session, catalog: &CatalogPathSet<'_>, placed: &crate::import_move::Placed, owner: Option<u64>) {
    let library = ImportLibrary::current(s);
    rollback_unless_cataloged(s, catalog, placed, owner, &library);
}

impl ImportJob {
    /// Snapshot what an import with `opts` needs from the session (no file-system calls). Takes
    /// the probes a preceding scan left ([`Session::import_probes`]).
    pub fn new(s: &mut Session, opts: ImportOptions) -> crate::Result<Self> {
        let mut job = Self::snapshot(s, opts)?;
        job.cache = std::mem::take(&mut s.import_probes);
        Ok(job)
    }

    /// [`ImportJob::new`] without taking the session's probe cache, for a batch that has to
    /// prepare a file again from a session borrowed immutably at commit.
    fn snapshot(s: &Session, opts: ImportOptions) -> crate::Result<Self> {
        // a recipe is checked before any file is read or placed, not when the photos are committed
        crate::cmd::check_recipe(&opts.recipe).map_err(|e| crate::cmd::bad("library.import", e))?;
        let mode = opts.mode;
        let transfer = matches!(mode, ImportMode::Copy | ImportMode::Move);
        let non_disk = s.library.as_ref().is_some_and(|l| !l.on_disk);
        // The browser build keeps the bytes of every added file in its own storage already, so
        // "copy" there means "add". Native stores given without a folder have no Originals/ to
        // copy or move into: silently adding would leave photos outside the library's storage.
        if transfer && non_disk && !cfg!(target_arch = "wasm32") {
            return Err(crate::EngineError::Other(
                "copying or moving needs a library stored on disk, not one that keeps photos only in its own storage".into(),
            ));
        }
        let mode = if transfer && non_disk { ImportMode::Add } else { mode };
        if mode == ImportMode::Move && opts.local {
            return Err(crate::EngineError::Other("browsing a folder never moves its files".into()));
        }
        let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // where copies go: the chosen folder, else the library's Originals/
        let copy_root = opts
            .destination
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| lib_dir.as_ref().map(|l| l.join("Originals")));
        if matches!(mode, ImportMode::Copy | ImportMode::Move) && copy_root.is_none() {
            return Err(crate::EngineError::Other("copying or moving needs a destination folder or an open library".into()));
        }
        let backup_root = opts.backup.as_deref().map(str::trim).filter(|b| !b.is_empty()).map(PathBuf::from);
        if let Some(e) = backup_refusal(s, &opts) {
            return Err(crate::cmd::bad("library.import", e));
        }
        let fresh = opts.on_deleted == OnDeleted::Fresh;
        Ok(ImportJob {
            seq: Some(opts.rename_start.max(1)),
            opts,
            mode,
            lib_dir,
            copy_root,
            backup_root,
            library: Some((s.catalog.clone(), fresh)),
            library_identity: ImportLibrary::current(s),
            stem_rivals: None,
            by_path: HashMap::new(),
            local_sizes: HashMap::new(),
            by_hash: HashMap::new(),
            trashed_missing: std::collections::HashSet::new(),
            restore_handled: std::collections::HashSet::new(),
            probe: s.media.file_probe.clone(),
            file_bytes: s.media.file_bytes.clone(),
            claims: s.import_claims.clone(),
            cache: HashMap::new(),
            naming: s.xmp.naming,
            region_frame: s.xmp.region_frame,
            listed: ListedFolders::default(),
            now: (s.clock)(),
            total: Default::default(),
            done: Default::default(),
            read_total: Default::default(),
            read_done: Default::default(),
        })
    }

    /// The file-system half of importing `paths`: expand folders, skip known paths, probe, skip
    /// duplicates by content, read sidecars, copy or place (Move) the files — several at once,
    /// with the names and outcomes of one after another. Nothing in the catalog changes. Stops
    /// before the next file once `cancel` is set.
    pub fn prepare(&mut self, paths: &[String], cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        let found = self.expand_report(paths);
        let mut prepared = self.prepare_files(found.files, cancel);
        prepared.skipped = super::types::Skipped { unreadable: found.unreadable, unsupported: found.unsupported };
        prepared
    }

    /// Hand the job the folders the review that started it listed ([`ScanOutput::listed`]).
    #[must_use]
    pub fn with_listed(mut self, listed: ListedFolders) -> Self {
        self.listed = listed;
        self
    }

    /// Expand `paths` (folders recursively, the library's data folders skipped) into the files an
    /// import would handle; counted in [`ImportJob::total`].
    pub fn expand(&mut self, paths: &[String]) -> Vec<String> {
        self.expand_report(paths).files
    }

    /// [`ImportJob::expand`], with what the folder walk left out.
    fn expand_report(&mut self, paths: &[String]) -> super::Expansion {
        // (a file the review listed is a file: no round trip to a share to ask)
        let mut listed = std::mem::take(&mut self.listed);
        let mut walked = ListedFolders::default();
        // (the folders' times are looked at now, not as an earlier batch found them)
        listed.new_batch();
        let found = expand_report_knowing(
            paths,
            self.lib_dir.as_deref(),
            crate::walk::Limits::default(),
            Some(&mut |dir, names, complete, modified| {
                walked.note(dir, names, complete, modified);
                true
            }),
            true,
            &|p| listed.is_known_file(p),
        );
        listed.absorb(walked);
        listed.forget_files();
        self.listed = listed;
        self.total.fetch_add(found.files.len(), std::sync::atomic::Ordering::Relaxed);
        found
    }

    /// When the import started ([`Session::clock`]), for [`commit_prepared`].
    pub fn now(&self) -> &str {
        &self.now
    }

    /// What the library held when the import was set up, by path and by content: made once, with
    /// the first files (on the thread that prepares them), from the library as it was then. The
    /// snapshot comes back: the files the import is adding are ranked against it for the ownership
    /// of the shared stem sidecars they read ([`crate::sidecar::ImportStems`]).
    fn look_up_library(&mut self) -> Option<lightcraft_catalog::Catalog> {
        let (library, fresh) = self.library.take()?;
        for p in library.photos() {
            // a trashed photo is replaced by a fresh import, so it doesn't count as a duplicate
            if p.deleted && fresh {
                continue;
            }
            if let Source::File { path } = &p.source {
                self.by_path.insert(path.clone(), (p.id, p.local, p.content_hash.clone()));
                if p.local {
                    self.local_sizes.insert(path.clone(), p.file_size);
                }
                // A copy import that matches this trashed photo by content has no durable file
                // to relink to: its source may be a staging folder that goes away after commit.
                if p.deleted && !fresh && !cfg!(target_arch = "wasm32") && !Path::new(path).exists() {
                    self.trashed_missing.insert(p.id);
                }
            }
            // (a copy that was only browsed in Local isn't in the library)
            if !p.local
                && let Some(h) = &p.content_hash
            {
                self.by_hash.insert(h.clone(), Some(p.id));
            }
        }
        Some(library)
    }

    /// The batch's files the library already knows of, by path: a duplicate, a browsed file promoted (or a replaced
    /// one probed again, noted in `changed`), the others left in `todo` to be probed.
    fn sort_by_library(
        &mut self,
        files: Vec<String>,
        verdicts: Vec<Option<BrowsedFile>>,
        local: bool,
        out: &mut Prepared,
        changed: &mut HashMap<String, PhotoId>,
        todo: &mut Vec<String>,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        for (f, verdict) in files.into_iter().zip(verdicts) {
            match self.by_path.get(f.as_str()).cloned() {
                Some((id, true, hash)) if !local => match verdict {
                    // ✕ before its size was looked at: nothing is decided about it, so it isn't promoted
                    Some(BrowsedFile::Unchecked) => {}
                    Some(BrowsedFile::Changed) => {
                        changed.insert(f.clone(), id);
                        todo.push(f);
                    }
                    Some(BrowsedFile::Unchanged) | None => {
                        out.items.push(self.promote_browsed(f, id, hash));
                        self.done.fetch_add(1, Relaxed);
                    }
                },
                Some((id, _, _)) => {
                    out.items.push(PreparedItem::Duplicate { path: f, existing: Some(id), reason: "path", hash: None, file: None });
                    self.done.fetch_add(1, Relaxed);
                }
                None => todo.push(f),
            }
        }
    }

    /// A browsed file this import brings into the library (its size unchanged): a duplicate of a library photo with
    /// the same content, or promoted (and from then on the library's).
    fn promote_browsed(&mut self, f: String, id: PhotoId, hash: Option<String>) -> PreparedItem {
        // a library photo with the same content comes first, and a file promoted earlier
        // (here or in a previous batch) counts as the library's from then on
        if let Some(h) = &hash {
            if let Some(existing) = self.by_hash.get(h) {
                return PreparedItem::Duplicate { path: f, existing: *existing, reason: "content", hash, file: None };
            }
            self.by_hash.insert(h.clone(), Some(id));
        }
        // a file that was only browsed (Local) joins the library when it is imported for real
        self.by_path.insert(f, (id, false, hash));
        PreparedItem::Promote(id, None)
    }

    /// Whether this import would copy `path` into the library (rather than add it where it is).
    fn copies_into_library(&self, path: &str) -> bool {
        self.mode == ImportMode::Copy
            && self.copy_root.as_deref().is_some_and(|root| !crate::import_move::inside(Path::new(path), root))
            && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(path), l))
    }

    /// A copy import that matches a Recently Deleted photo by content needs a durable library
    /// file when the record's own file is gone: the import's source may be a staging folder that
    /// is removed after the commit. Plan that copy once per photo, and only when the import will
    /// restore (not skip or replace) the trashed record. A non-copy match restores through its
    /// own path, so it needs no copy; a failed copy is retried by a later match.
    fn restore_target(&mut self, existing: Option<PhotoId>, path: &str) -> Option<PhotoId> {
        if self.opts.on_deleted != OnDeleted::Restore {
            return None;
        }
        let id = existing?;
        if !self.trashed_missing.contains(&id) || self.restore_handled.contains(&id) {
            return None;
        }
        if !self.copies_into_library(path) {
            self.restore_handled.insert(id);
            return None;
        }
        Some(id)
    }

    /// [`ImportJob::prepare`] for files [`ImportJob::expand`] returned.
    pub fn prepare_files(&mut self, files: Vec<String>, cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        use std::sync::atomic::Ordering::Relaxed;
        // the library as it was, kept for the ownership of the shared stem sidecars below
        if let Some(library) = self.look_up_library() {
            self.stem_rivals = Some(crate::sidecar::StemRivals::of_library(&library));
        }
        self.listed.new_batch();
        let opts = self.opts.clone();
        let mode = self.mode;
        let mut out = Prepared {
            scanned: files.len(),
            claims: Some(ImportClaim::new(self.claims.clone())),
            library: Some(self.library_identity.clone()),
            reprepare: Some(Reprepare { opts: self.opts.clone(), now: self.now.clone() }),
            ..Default::default()
        };
        // Claim the inputs before any probing: another import's abandoned-batch cleanup may run
        // while this worker is still reading, and an Add batch's catalog record points at its input.
        if let Some(claim) = &out.claims {
            for file in &files {
                claim.add(Path::new(file));
            }
        }
        let mut todo = Vec::new();
        // browsed files replaced since: probed again with `todo`, their records brought up to date as they join the library
        let mut changed: HashMap<String, PhotoId> = HashMap::new();
        // the sizes of the browsed files this import would promote, looked at together before they are decided one by one
        // (a file promoted in an earlier batch isn't asked about again; one path twice in a batch is, and its second answer is unused)
        let is_browsed = |f: &String| !opts.local && matches!(self.by_path.get(f.as_str()), Some((_, true, _)));
        let browsed: Vec<(&str, u64)> =
            files.iter().filter(|f| is_browsed(f)).map(|f| (f.as_str(), self.local_sizes.get(f.as_str()).copied().unwrap_or(0))).collect();
        let mut looked_at = browsed_files_changed(&browsed, cancel).into_iter();
        let verdicts: Vec<Option<BrowsedFile>> = files.iter().map(|f| is_browsed(f).then(|| looked_at.next()).flatten()).collect();
        self.sort_by_library(files, verdicts, opts.local, &mut out, &mut changed, &mut todo);

        // files a preceding scan already probed are not read again (a network share is slow to read),
        // as long as they are still there, as they were: a file gone or changed since is probed again
        let cached = reusable_probes(&todo, &mut self.cache, cancel, |seen, info| {
            // (the web's files are not std::fs files: kept as probed)
            cfg!(target_arch = "wasm32") || matches!(seen, Seen::At { is_file: true, len } if len == info.file_size)
        });
        let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
        // Reading the files is the slow part of adding them where they are: it is counted on its
        // own, and `cancel` stops it too (a large library takes long enough to want both).
        self.read_total.fetch_add(missing.len(), Relaxed);
        let mut fresh = probe_all(self.probe.as_ref(), &missing, &self.read_done, cancel).into_iter();
        let probed: Vec<Result<ProbeInfo, String>> =
            cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
        crate::memory::release();
        // Who owns the shared stem sidecar (`IMG_0001.xmp`) among the library's files and the ones
        // arriving with this import: a JPEG or a TIFF arriving beside its raw reads its own sidecar
        // and never the raw's packet (issue #1905), in this batch or a later one.
        let arriving = || todo.iter().zip(&probed).filter_map(|(path, info)| info.as_ref().ok().map(|i| (path.as_str(), i.kind)));
        let rivals = self.stem_rivals.get_or_insert_default();
        let stems = crate::sidecar::ImportStems::against(rivals, arriving());
        rivals.add(arriving());
        // The sidecar of every file that was probed, looked up for the batch at once: each is a few
        // names asked of the disk, which on a network share made a folder of thousands of photos wait
        // a round trip per name, one name after another.
        let asked: Vec<&str> = todo.iter().zip(&probed).filter(|(_, p)| p.is_ok()).map(|(f, _)| f.as_str()).collect();
        // (a file whose content the library has is skipped below as a duplicate: it asks the disk
        // nothing, unless the import makes a record of it from its file and sidecar, #2589)
        let skipped = !opts.local && !opts.read_duplicates;
        let known: std::collections::HashSet<&str> = todo
            .iter()
            .zip(&probed)
            .filter(|(_, p)| skipped && p.as_ref().is_ok_and(|i| i.content_hash.as_ref().is_some_and(|h| self.by_hash.contains_key(h))))
            .map(|(f, _)| f.as_str())
            .collect();
        let mut found =
            sidecars_of(&asked, cancel, |f| if known.contains(f) { None } else { self.listed.find_for_import(&stems, self.naming, f) }).into_iter();
        // Files are planned one by one, in order (duplicates, sidecars, names, folders); their
        // copies or moves — the slow part, reading and writing every byte and verifying it — are
        // collected and run on several threads (issue #367), then their outcomes take their places.
        let mut plan = Plan::default();
        for (path, info) in todo.into_iter().zip(probed) {
            if cancel.load(Relaxed) {
                out.cut_short = true;
                break;
            }
            let mut info = match info {
                Ok(i) => i,
                Err(e) => {
                    log::warn!("import {path}: {e}");
                    self.done.fetch_add(1, Relaxed);
                    plan.slots.push(Slot::Item(PreparedItem::Failed(path, e)));
                    continue;
                }
            };
            // (this file's place in the lookups above: files that failed to probe have none)
            let found_sidecar = found.next().flatten();
            // a copy of a file whose transfer is still pending: a duplicate only if that one succeeds
            if !opts.local
                && let Some(h) = &info.content_hash
                && plan.pending_hashes.contains(h)
            {
                self.run_plan(&mut plan, &mut out, cancel);
                if cancel.load(Relaxed) {
                    out.cut_short = true;
                    break;
                }
            }
            // same bytes as a library photo: skipped below, once its capture time is known (and,
            // when the import makes a record of it, once it is read as a file import reads it)
            let duplicate_of =
                info.content_hash.as_ref().filter(|_| !opts.local).and_then(|h| self.by_hash.get(h).map(|existing| (h.clone(), *existing)));
            // a browsed file replaced since it was browsed, and not a copy of what the library has: its record takes what the
            // file is now (size, dimensions, content) as it joins the library
            if duplicate_of.is_none()
                && let Some(id) = changed.remove(&path)
            {
                if let Some(h) = &info.content_hash {
                    self.by_hash.insert(h.clone(), Some(id));
                }
                self.by_path.insert(path, (id, false, info.content_hash.clone()));
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(PreparedItem::Promote(id, Some(Box::new(info)))));
                continue;
            }
            // the XMP sidecar (or a file's embedded XMP), read before copying: its capture time files
            // and names the copy when the file itself has none (a skipped duplicate needs only that time)
            let raw = info.kind == MediaKind::Raw;
            let skip_sidecar = duplicate_of.is_some() && info.captured.is_some() && !opts.read_duplicates;
            let target = crate::crs::Target::for_file(info.kind, &info.format, info.preview_only.is_some(), &info.meta.camera);
            let frame = self.region_frame;
            info.reframe_regions(frame);
            let mut embedded_sidecar = if skip_sidecar {
                None
            } else {
                info.xmp.as_deref().and_then(|x| match crate::sidecar::parse_sidecar_with(x, target, frame) {
                    Ok(sc) => Some(sc),
                    Err(e) => {
                        log::warn!("import {path}: embedded XMP: {e}");
                        None
                    }
                })
            };
            // Embedded XMP on a rendered file (JPEG, TIFF, PNG, WebP, HEIF, PSD, JPEG XL) has develop adjustments
            // already baked into the pixels; only raws/DNGs keep foreign develop settings from embedded XMP.
            if !raw && let Some(sc) = &mut embedded_sidecar {
                sc.develop = None;
                sc.warnings.clear();
            }
            let external_sidecar = if skip_sidecar {
                None
            } else {
                found_sidecar.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|x| {
                    match crate::sidecar::parse_sidecar_with(&x, target, frame) {
                        Ok(sc) => Some(sc),
                        Err(e) => {
                            log::warn!("import {path}: XMP: {e}");
                            None
                        }
                    }
                })
            };
            let sidecar = match (embedded_sidecar, external_sidecar) {
                (Some(mut embedded), Some(external)) => {
                    embedded.override_with(external);
                    Some(embedded)
                }
                (Some(embedded), None) => Some(embedded),
                (None, Some(external)) => Some(external),
                (None, None) => None,
            };
            if info.captured.is_none() {
                info.captured = sidecar.as_ref().and_then(|sc| sc.captured.clone());
            }
            // no date in the file or its sidecar: the file's own date, as Lightroom does
            if info.captured.is_none() {
                info.captured = info.file_modified.clone();
            }
            let mut restores = None;
            if let Some((hash, existing)) = duplicate_of {
                restores = self.restore_target(existing, &path);
                if restores.is_none() {
                    self.done.fetch_add(1, Relaxed);
                    plan.slots.push(Slot::Item(PreparedItem::Duplicate {
                        path,
                        existing,
                        reason: "content",
                        hash: Some(hash),
                        file: Some(Box::new(FileFacts {
                            meta: info.meta,
                            captured: info.captured,
                            orientation: info.orientation,
                            stated_orientation: info.stated_orientation,
                            sidecar,
                            proraw_local_tone: info.proraw_local_tone,
                        })),
                    }));
                    continue;
                }
            }
            let stored = match (mode, &self.copy_root) {
                (ImportMode::Copy | ImportMode::Move, Some(root))
                    if !crate::import_move::inside(Path::new(&path), root)
                        && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(&path), l)) =>
                {
                    // the templates see the photo as it will be catalogued (undated: the import time)
                    let own = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let mut q = Photo::new(PhotoId(0), Source::File { path: path.clone() }, &own, &info.format, 0, 0, &self.now);
                    q.captured = info.captured.clone();
                    q.meta = info.meta.clone();
                    if let Some(sc) = &sidecar {
                        crate::sidecar::merge_into(&mut q, sc, &self.now);
                    }
                    let name = if let Some(template) = opts.rename.as_deref().filter(|t| !t.trim().is_empty()) {
                        let Some(seq) = self.seq else {
                            self.done.fetch_add(1, Relaxed);
                            plan.slots.push(Slot::Item(PreparedItem::Failed(
                                path,
                                "rename sequence exhausted; choose a lower renameStart or leave rename blank".into(),
                            )));
                            continue;
                        };
                        self.seq = seq.checked_add(1);
                        Some(crate::rename::expand(template, &q, seq))
                    } else {
                        None
                    };
                    let folders = opts.organize.folders(&q);
                    let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
                    let backup = self.backup_root.clone().map(|b| (root.to_path_buf(), b));
                    // the name this file gets depends on what a pending transfer of a like-named file
                    // into the same folder ends up with: that one goes first
                    let as_named = name.as_deref().unwrap_or(if own.is_empty() { "photo" } else { own.as_str() });
                    let family = (dir.to_string_lossy().to_lowercase(), name_family(as_named));
                    if plan.pending_families.contains(&family) {
                        self.run_plan(&mut plan, &mut out, cancel);
                        if cancel.load(Relaxed) {
                            out.cut_short = true;
                            break;
                        }
                    }
                    let how = if mode == ImportMode::Move && !crate::import_move::is_symlink(Path::new(&path)) {
                        How::Place { name: name.unwrap_or(own), owns_stem: stems.owns(&path) }
                    } else {
                        if mode == ImportMode::Move {
                            let reason = "a symbolic link: the file it points to was copied, the link and its target stay";
                            plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                        }
                        How::Copy { name }
                    };
                    // Copy as DNG: the copied raw becomes a DNG (the copy is ours to replace)
                    let dng = opts.convert_dng && mode == ImportMode::Copy && raw && !info.format.eq_ignore_ascii_case("DNG");
                    plan.slots.push(Slot::Transfer);
                    // (transfers of one folder and name family can take each other's names, so they never run together)
                    plan.pending_families.insert(family);
                    plan.pending_hashes.extend(info.content_hash.clone());
                    plan.transfers.push(Transfer { path, info, sidecar, dir, how, dng, backup, restore: restores });
                    continue;
                }
                (ImportMode::Move, _) => {
                    let reason = "already inside the destination or the library: added where it is";
                    plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                    path.clone()
                }
                _ => path.clone(),
            };
            if let Some(h) = &info.content_hash {
                self.by_hash.insert(h.clone(), restores);
            }
            self.done.fetch_add(1, Relaxed);
            // (a file already inside the destination or the library is added where it is: nothing was copied to back up)
            let backup = self
                .backup_root
                .as_ref()
                .map(|_| Err("already inside the destination or the library: added where it is, so no backup copy was made".into()));
            plan.slots.push(Slot::Item(PreparedItem::Ready(Box::new(ReadyFile {
                path,
                stored,
                info,
                sidecar,
                placed: None,
                copied: false,
                backup,
                created_backups: Vec::new(),
                restores,
            }))));
        }
        self.run_plan(&mut plan, &mut out, cancel);
        // (`cut_short` says whether a Cancel stopped a file from being prepared: the flag itself may
        // have been set after the last one was)
        out
    }

    /// Run the transfers `plan` collected (on several threads) and append its items to `out` in
    /// file order. Transfers not started because `cancel` was set leave no item.
    fn run_plan(&mut self, plan: &mut Plan, out: &mut Prepared, cancel: &std::sync::atomic::AtomicBool) {
        plan.pending_hashes.clear();
        plan.pending_families.clear();
        let mut done = run_transfers(std::mem::take(&mut plan.transfers), self.file_bytes.as_ref(), cancel, &self.done).into_iter();
        for slot in std::mem::take(&mut plan.slots) {
            let item = match slot {
                Slot::Item(it) => it,
                Slot::Transfer => match done.next().flatten() {
                    Some(it) => it,
                    None => {
                        out.cut_short = true;
                        continue;
                    }
                },
            };
            if let PreparedItem::Ready(r) = &item {
                if let Some(id) = r.restores {
                    self.restore_handled.insert(id);
                }
                if let Some(h) = &r.info.content_hash {
                    self.by_hash.insert(h.clone(), r.restores);
                }
            }
            out.claim_item(&item);
            out.items.push(item);
        }
    }
}

/// Identity of a candidate preview at the bounded requested edge, without constructing a job.
pub fn candidate_thumb_key(c: &ImportCandidate, edge: usize) -> u64 {
    lightcraft_preview::Hasher128::new().str(&c.path).u64(c.file_size).u64(edge.clamp(64, 1024) as u64).finish().0 as u64
}

impl Session {
    /// A thumbnail for an import candidate (not in the catalog): a raw's embedded preview, else a
    /// small render of the file. `slot` makes the job's photo id unique (`u64::MAX - slot`).
    pub fn candidate_thumb_job(&mut self, c: &ImportCandidate, edge: usize, slot: u64) -> Option<crate::media::QuickJob> {
        if c.error.is_some() {
            return None;
        }
        let id = PhotoId(u64::MAX - slot);
        let mut p = Photo::new(id, Source::File { path: c.path.clone() }, &c.name, &c.format, c.width.max(1), c.height.max(1), "");
        p.kind = c.kind;
        if let Some(info) = self.import_probes.get(&c.path) {
            p.as_shot_wb = info.as_shot_wb;
            p.embedded_lens = info.embedded_lens.map(Box::new);
            p.proraw_local_tone = info.proraw_local_tone;
            p.preview_only = info.preview_only.clone();
        }
        p.develop = std::sync::Arc::new(p.import_defaults());
        let edge = edge.clamp(64, 1024);
        let level = crate::media::SourceLevel::for_size(edge);
        let source = self.media.origin_ref(&p.source, level.max_edge());
        let key = candidate_thumb_key(c, edge);
        // A small original already supplies all its detail; do not enlarge it to the bucket.
        let native_edge = c.width.max(c.height) as usize;
        let render_edge = if native_edge > 0 { edge.min(native_edge) } else { edge };
        let small = crate::media::RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: None,
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: crate::media::source_info(&p),
            settings: p.develop.clone(),
            request: lightcraft_pipeline::RenderRequest::fit(render_edge, render_edge),
            key,
            cache: None,
            stages: None,
            view_cache: None,
            original_keys: Default::default(),
            display: None,
            on_screen: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            ai_defringe: None,
            curve_input: None,
            cache_only: None,
        };
        let embedded = match (&self.media.preview_loader, c.kind) {
            (Some(l), MediaKind::Raw) => Some((c.path.clone(), l.clone(), edge)),
            _ => None,
        };
        let minimum_embedded_edge = (c.preview_only.is_none() && p.preview_only.is_none()).then_some(render_edge);
        Some(crate::media::QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded,
            embedded_cache: None,
            embedded_on_disk: false,
            minimum_embedded_edge,
            small: Some(Box::new(small)),
            cache_only: None,
            tone_reference: None,
        })
    }

    /// Use the system clock for import/edit times (native hosts).
    pub fn with_system_clock(mut self) -> Self {
        self.clock = Box::new(system_clock);
        self
    }
}

#[cfg(test)]
mod tests;
