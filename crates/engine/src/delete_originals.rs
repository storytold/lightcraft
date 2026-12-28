//! Irreversible removal of originals and their catalog records.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::Arc;

use lightcraft_catalog::{Aspects, Catalog, CatalogError, Op, PhotoId, Source};

use crate::trash_job::EraseIdentity;
use crate::{EngineError, Result, Session, cmd};

mod history;
#[cfg(any(unix, windows))]
mod staged_unlink;

const COMMAND: &str = "photo.deleteFromDisk";

#[derive(Clone, Debug, PartialEq)]
pub struct DiskOriginal {
    pub id: PhotoId,
    pub path: String,
    identity: std::result::Result<EraseIdentity, String>,
}

impl DiskOriginal {
    pub fn capture(id: PhotoId, path: String) -> Self {
        let identity = Self::read(Path::new(&path)).map_err(|e| e.to_string());
        Self { id, path, identity }
    }

    fn read(path: &Path) -> std::io::Result<EraseIdentity> {
        let meta = path.symlink_metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x0400 != 0 {
                return Err(std::io::Error::other("not a regular file"));
            }
        }
        if !meta.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        EraseIdentity::of(path, &meta).ok_or_else(|| std::io::Error::other("cannot identify original file"))
    }

    fn unlink(&self, checked_key: &FileKey) -> std::result::Result<(), String> {
        #[cfg(any(unix, windows))]
        {
            staged_unlink::unlink(self, checked_key)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = checked_key;
            Err("Verified file deletion is unavailable on this platform".into())
        }
    }
}

#[derive(Debug, Default)]
pub struct DeletionReport {
    pub deleted: usize,
    pub failed: Vec<String>,
    pub not_saved: Option<String>,
}

#[cfg(unix)]
type FileKey = (u64, u64);
#[cfg(not(unix))]
type FileKey = std::path::PathBuf;

// Follow aliases when looking for other owners, but never follow a link when unlinking.
#[cfg(unix)]
fn file_key(path: &Path) -> io::Result<FileKey> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_key(path: &Path) -> io::Result<FileKey> {
    path.canonicalize()
}

struct ScannedOriginals {
    /// File keys (or lookup failures) in the same order as the checked originals.
    keys: Vec<std::result::Result<FileKey, String>>,
    historical_aliases: HashMap<PhotoId, Vec<String>>,
}

fn shared_original(path: &str) -> String {
    format!("The original {path} is referenced by another library photo")
}

/// Catalog paths copied on the session thread for a background filesystem check.
pub struct DiskDeletionCheck {
    library: u64,
    revision: u64,
    paths: Vec<(PhotoId, String)>,
    /// Only an approval scan can authorize removal, and only for these originals.
    approval: Option<(Arc<[DiskOriginal]>, HashSet<String>)>,
}

/// The originals and catalog revision covered by a completed alias check.
pub struct CheckedDiskDeletion {
    library: u64,
    revision: u64,
    originals: Arc<[DiskOriginal]>,
    approved: bool,
}

impl CheckedDiskDeletion {
    pub fn into_originals(self) -> Arc<[DiskOriginal]> {
        self.originals
    }
}

impl DiskDeletionCheck {
    /// Capture the originals to show in the confirmation and check for other references.
    pub fn capture(self, targets: Vec<(PhotoId, String)>, cancelled: impl Fn() -> bool) -> Result<CheckedDiskDeletion> {
        let originals = targets
            .into_iter()
            .map(|(id, path)| {
                check_cancelled(&cancelled)?;
                Ok(DiskOriginal::capture(id, path))
            })
            .collect::<Result<Vec<_>>>()?;
        self.verify(originals.into(), cancelled)
    }

    /// Scan the current paths for aliases, preserving the identities approved with the prompt.
    pub fn verify(self, originals: Arc<[DiskOriginal]>, cancelled: impl Fn() -> bool) -> Result<CheckedDiskDeletion> {
        let history = match self.approval {
            Some((approved, paths)) if approved == originals => Some(paths),
            Some(_) => return Err(cmd::bad(COMMAND, "The originals differ from the approved deletion")),
            None => None,
        };
        let approved = history.is_some();
        scan_originals(&originals, self.paths.iter().map(|(id, path)| (*id, path.as_str())), history.unwrap_or_default(), &cancelled)?;
        Ok(CheckedDiskDeletion { library: self.library, revision: self.revision, originals, approved })
    }
}

fn file_paths(catalog: &Catalog) -> impl Iterator<Item = (PhotoId, &str)> {
    catalog.photos().filter_map(|p| match &p.source {
        Source::File { path } => Some((p.id, path.as_str())),
        _ => None,
    })
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(EngineError::Cancelled("Checking originals for deletion was stopped".into()));
    }
    Ok(())
}

fn scan_originals<'a>(
    originals: &[DiskOriginal],
    paths: impl Iterator<Item = (PhotoId, &'a str)>,
    historical_paths: HashSet<String>,
    cancelled: &impl Fn() -> bool,
) -> Result<ScannedOriginals> {
    let mut selected_paths = HashSet::new();
    let mut selected_ids = HashSet::new();
    let mut keys = Vec::with_capacity(originals.len());
    let shared = |path: &str| cmd::bad(COMMAND, shared_original(path));
    for original in originals {
        check_cancelled(cancelled)?;
        selected_ids.insert(original.id);
        if !selected_paths.insert(original.path.as_str()) {
            return Err(shared(&original.path));
        }
        keys.push(file_key(Path::new(&original.path)).map_err(|e| e.to_string()));
    }
    let mut selected_keys = HashMap::new();
    for (original, key) in originals.iter().zip(&keys) {
        if let Ok(key) = key
            && selected_keys.insert(key, original).is_some()
        {
            return Err(shared(&original.path));
        }
    }

    let mut historical_aliases = HashMap::<_, Vec<_>>::new();
    for path in historical_paths {
        check_cancelled(cancelled)?;
        if selected_paths.contains(path.as_str()) || selected_keys.is_empty() {
            continue;
        }
        let key = match file_key(Path::new(&path)) {
            Ok(key) => key,
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => continue,
            Err(e) => return Err(cmd::bad(COMMAND, format!("Could not check Undo history for {path}: {e}"))),
        };
        if let Some(original) = selected_keys.get(&key)
            && history::erased_by_unlink(Path::new(&original.path), Path::new(&path))
        {
            historical_aliases.entry(original.id).or_default().push(path);
        }
    }

    for (_, path) in paths.filter(|(id, _)| !selected_ids.contains(id)) {
        check_cancelled(cancelled)?;
        check_owner(path, &selected_paths, &selected_keys)?;
    }
    check_cancelled(cancelled)?;
    Ok(ScannedOriginals { keys, historical_aliases })
}

fn check_owner(path: &str, selected_paths: &HashSet<&str>, selected_keys: &HashMap<&FileKey, &DiskOriginal>) -> lightcraft_catalog::Result<()> {
    if selected_paths.contains(path) {
        return Err(CatalogError::Invalid(shared_original(path)));
    }
    if selected_keys.is_empty() {
        return Ok(());
    }
    match file_key(Path::new(path)) {
        Ok(key) if selected_keys.contains_key(&key) => Err(CatalogError::Invalid(shared_original(path))),
        Ok(_) => Ok(()),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(()),
        Err(e) => Err(CatalogError::Invalid(format!("Could not check whether {path} shares an original: {e}"))),
    }
}

/// The worker holds the session's file lease until the catalog records the outcome.
#[must_use = "finish the deletion on the originating session"]
pub struct CompletedDiskDeletion {
    token: Arc<()>,
    _lease: crate::trash_job::TrashLease,
    removed: Vec<PhotoId>,
    failures: Vec<String>,
    aliases: HashMap<PhotoId, Vec<String>>,
    history: history::LostOriginals,
}

fn erase(originals: &[DiskOriginal], scanned: &ScannedOriginals, failures: &mut Vec<String>) -> Vec<PhotoId> {
    let mut removed = Vec::new();
    for (original, key) in originals.iter().zip(&scanned.keys) {
        match key.as_ref().map_err(Clone::clone).and_then(|key| original.unlink(key)) {
            Ok(()) => removed.push(original.id),
            Err(e) => failures.push(format!("{}: {e}", original.path)),
        }
    }
    removed
}

impl Session {
    pub fn disk_deletion_check(&self) -> DiskDeletionCheck {
        DiskDeletionCheck {
            library: self.library_generation(),
            revision: self.catalog.revision,
            paths: file_paths(&self.catalog).map(|(id, path)| (id, path.to_owned())).collect(),
            approval: None,
        }
    }

    /// Snapshot ownership and history for the background check of these approved originals.
    pub fn disk_deletion_approval(&self, originals: Arc<[DiskOriginal]>) -> DiskDeletionCheck {
        let mut check = self.disk_deletion_check();
        check.approval = Some((originals, self.historical_original_paths()));
        check
    }

    /// Compare live catalog references with the check made off the session thread.
    pub fn validate_checked_deletion(&self, checked: &CheckedDiskDeletion) -> Result<()> {
        if self.library_generation() != checked.library {
            return Err(cmd::bad(COMMAND, "The library changed since the confirmation was opened. No files were deleted."));
        }
        if self.catalog.revision != checked.revision
            && !self.catalog.photos_changed_since(checked.revision, Aspects::FILE.with(Aspects::PRESENCE)).is_some_and(|changed| changed.is_empty())
        {
            return Err(cmd::bad(COMMAND, "The library's file references changed during the check. No files were deleted."));
        }
        self.check_original_records(&checked.originals)
    }

    fn check_original_records(&self, originals: &[DiskOriginal]) -> Result<()> {
        let mut ids = HashSet::new();
        for DiskOriginal { id, path, .. } in originals {
            if !Path::new(path).is_absolute()
                || !ids.insert(*id)
                || !self.catalog.photo(*id).is_some_and(|p| matches!(&p.source, Source::File { path: current } if current == path))
            {
                return Err(cmd::bad(COMMAND, format!("{path}: invalid, duplicate or changed catalog original")));
            }
        }
        self.catalog.check_removal_memberships(&ids)?;
        Ok(())
    }

    /// Synchronously check catalog records and filesystem aliases.
    pub fn check_originals(&self, originals: &[DiskOriginal]) -> Result<()> {
        self.check_original_records(originals)?;
        scan_originals(originals, file_paths(&self.catalog), HashSet::new(), &|| false).map(|_| ())
    }

    pub(crate) fn disk_deletion_active(&self) -> bool {
        self.disk_deletion.strong_count() > 0
    }

    pub(crate) fn refuse_during_disk_deletion(&self) -> Result<()> {
        if self.disk_deletion_active() {
            return Err(cmd::bad(COMMAND, "Originals are being deleted from disk. Try again when deletion finishes."));
        }
        Ok(())
    }

    /// Reserve file ownership on the session thread. A worker cannot carry borrowed mutex
    /// guards back across frames, so exclude competing cleanup and discard jobs throughout.
    pub fn prepare_disk_deletion(&mut self, checked: CheckedDiskDeletion) -> Result<impl FnOnce() -> Result<CompletedDiskDeletion> + Send + use<>> {
        if cfg!(target_arch = "wasm32") || !checked.approved {
            return Err(cmd::bad(COMMAND, "An approved desktop deletion is required"));
        }
        self.validate_checked_deletion(&checked)?;
        self.refuse_while_trashing(COMMAND)?;
        self.end_interaction()?;
        if Arc::weak_count(&self.cleanup_identity) != 0 || Arc::strong_count(&self.cleanup_identity) != 1 {
            return Err(cmd::bad(COMMAND, "Duplicate cleanup is in progress. Try again when it finishes."));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.preview_build.as_ref().is_some_and(|b| b.running() && b.discard_retention.is_some()) {
            return Err(cmd::bad(COMMAND, "Wait for Discard Smart Previews to finish."));
        }
        let lease = crate::trash_job::TrashLease::take(self, COMMAND)?;
        let token = Arc::new(());
        self.disk_deletion = Arc::downgrade(&token);
        let originals = checked.originals;
        let paths = self.disk_deletion_check().paths;
        let historical = self.historical_original_paths();
        let probe = self.history_probe();
        Ok(move || {
            let history = probe(&originals, &historical);
            let scanned = scan_originals(&originals, paths.iter().map(|(id, path)| (*id, path.as_str())), historical, &|| false)?;
            let mut failures = Vec::new();
            let removed = erase(&originals, &scanned, &mut failures);
            Ok(CompletedDiskDeletion { token, _lease: lease, removed, failures, aliases: scanned.historical_aliases, history })
        })
    }

    pub fn finish_disk_deletion(&mut self, done: CompletedDiskDeletion) -> Result<DeletionReport> {
        if !self.disk_deletion.ptr_eq(&Arc::downgrade(&done.token)) {
            return Err(cmd::bad(COMMAND, "This disk deletion belongs to a different session"));
        }
        // Exclusive session access now spans the handoff to the regular catalog guards.
        drop(done.token);
        let removed = done.removed;
        self.commit_disk_deletion(&removed, &done.aliases, done.history, done.failures, |_, _| Ok(removed.clone()))
    }

    pub fn delete_checked_originals(&mut self, checked: CheckedDiskDeletion) -> Result<DeletionReport> {
        let work = self.prepare_disk_deletion(checked)?;
        self.finish_disk_deletion(work()?)
    }

    /// Synchronous engine entry point for callers without a window.
    pub fn delete_originals(&mut self, originals: &[DiskOriginal]) -> Result<DeletionReport> {
        if cfg!(target_arch = "wasm32") {
            return Err(cmd::bad(COMMAND, "deleting originals from disk requires the desktop app"));
        }
        self.refuse_while_trashing(COMMAND)?;
        self.check_original_records(originals)?;
        self.end_interaction()?;
        let ids: Vec<_> = originals.iter().map(|o| o.id).collect();
        let scanned = scan_originals(originals, std::iter::empty(), self.historical_original_paths(), &|| false)?;
        self.commit_disk_deletion(&ids, &scanned.historical_aliases, Default::default(), Vec::new(), |catalog, failures| {
            let selected_ids: HashSet<_> = ids.iter().copied().collect();
            let selected_paths = originals.iter().map(|original| original.path.as_str()).collect();
            let selected_keys = originals.iter().zip(&scanned.keys).filter_map(|(original, key)| Some((key.as_ref().ok()?, original))).collect();
            for (_, path) in file_paths(catalog).filter(|(id, _)| !selected_ids.contains(id)) {
                check_owner(path, &selected_paths, &selected_keys)?;
            }
            Ok(erase(originals, &scanned, failures))
        })
    }

    fn commit_disk_deletion(
        &mut self,
        ids: &[PhotoId],
        aliases: &HashMap<PhotoId, Vec<String>>,
        history: history::LostOriginals,
        mut failures: Vec<String>,
        remove: impl FnOnce(&Catalog, &mut Vec<String>) -> lightcraft_catalog::Result<Vec<PhotoId>>,
    ) -> Result<DeletionReport> {
        let mut removed = 0;
        let result = self.execute_fn(COMMAND, |s| {
            let before = s.visible_shared().1;
            let availability = s.media.availability.clone();
            s.remove_irreversibly_with(ids, aliases, history, |catalog| {
                let gone = remove(catalog, &mut failures)?;
                for id in &gone {
                    if let Some(Source::File { path }) = catalog.photo(*id).map(|p| &p.source) {
                        availability.invalidate(path);
                    }
                }
                removed = gone.len();
                Ok(gone)
            })?;
            if removed > 0 {
                cmd::library::select_after_deletion(s, &before);
            }
            Ok(serde_json::Value::Null)
        });
        self.start_waiting();
        let not_saved = match result {
            Err(e @ EngineError::NotSaved(_)) if removed > 0 => Some(e.to_string()),
            Err(e) => return Err(e),
            Ok(_) => None,
        };
        Ok(DeletionReport { deleted: removed, failed: failures, not_saved })
    }

    /// Obtain the normal file coordination guards for all candidates before deciding which
    /// records can leave. The apply callback runs with both guards held.
    pub(crate) fn remove_irreversibly(&mut self, ids: &[PhotoId], remove_files: impl FnOnce() -> Vec<PhotoId>) -> Result<()> {
        self.remove_irreversibly_with(ids, &HashMap::new(), Default::default(), |_| Ok(remove_files()))
    }

    fn remove_irreversibly_with(
        &mut self,
        ids: &[PhotoId],
        historical_aliases: &HashMap<PhotoId, Vec<String>>,
        history: history::LostOriginals,
        remove_files: impl FnOnce(&Catalog) -> lightcraft_catalog::Result<Vec<PhotoId>>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let candidates = Op::Batch { ops: ids.iter().map(|id| Op::RemovePhoto { id: *id }).collect() };
        let mut committed = None;
        let applied = self.apply_through(
            candidates,
            |catalog, _| {
                let removed = remove_files(catalog)?;
                if removed.is_empty() {
                    return Ok(Op::Batch { ops: Vec::new() });
                }
                let gone: HashSet<_> = removed.iter().copied().collect();
                let mut erased_paths: HashSet<String> = removed
                    .iter()
                    .filter_map(|id| match &catalog.photo(*id)?.source {
                        Source::File { path } => Some(path.clone()),
                        _ => None,
                    })
                    .collect();
                erased_paths.extend(removed.iter().filter_map(|id| historical_aliases.get(id)).flatten().cloned());
                let mut ops = vec![catalog.delete_photos_permanently_ops(&removed)];
                ops.extend(
                    catalog
                        .albums()
                        .filter(|album| album.cover.is_some_and(|id| gone.contains(&id)))
                        .map(|album| Op::SetAlbumCover { id: album.id, cover: None }),
                );
                let op = Op::Batch { ops };
                let applied = Catalog::apply_new(catalog, op.clone());
                committed = Some((op, gone, erased_paths));
                applied
            },
            true,
            None,
        );
        let Some((op, mut gone, erased_paths)) = committed else { return applied.map(|_| ()) };
        match &applied {
            Ok(_) => {}
            Err(EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })) => gone.retain(|id| self.catalog.photo(*id).is_none()),
            Err(_) => return applied.map(|_| ()),
        }
        self.forget_removed_history(&op, &gone, &erased_paths, history);
        self.pending_log.push(op);
        applied.map(|_| ())
    }
}
