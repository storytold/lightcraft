//! Irreversible removal of originals and their catalog records.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{Aspects, Catalog, CatalogError, Op, PhotoId, Source};

use crate::trash_job::EraseIdentity;
use crate::{EngineError, Result, Session, cmd};

mod history;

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

    fn unlink(&self) -> std::result::Result<(), String> {
        let approved = self.identity.as_ref().map_err(Clone::clone)?;
        let current = Self::read(Path::new(&self.path)).map_err(|e| e.to_string())?;
        if *approved != current {
            return Err("The original file changed since the confirmation was opened".into());
        }
        std::fs::remove_file(&self.path).map_err(|e| e.to_string())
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

fn is_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x0400 != 0
        }
        #[cfg(not(windows))]
        {
            meta.is_symlink()
        }
    })
}

fn basename(path: &Path) -> Option<String> {
    path.file_name().map(|name| name.to_string_lossy().to_lowercase())
}

// A regular entry can be replaced by a differently named link while the UI is
// waiting for the scan. Check its parent once per folder, not once per photo.
#[derive(PartialEq)]
struct FolderStamp {
    key: FileKey,
    modified: std::time::SystemTime,
}

fn folder_stamp(path: &Path) -> io::Result<Option<FolderStamp>> {
    let meta = match path.metadata() {
        Ok(meta) => meta,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let key = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let key = file_key(path)?;
    Ok(Some(FolderStamp { key, modified: meta.modified()? }))
}

#[derive(Default)]
struct DeletionAliases {
    /// Paths that may start resolving to a selected original after the background scan.
    owners: HashSet<String>,
    folders: HashMap<PathBuf, Option<FolderStamp>>,
    /// Historical paths that resolved to a selected file before it was unlinked.
    history: HashMap<PhotoId, Vec<String>>,
}

impl DeletionAliases {
    fn recheck_owners(&self, selected: &HashSet<FileKey>) -> std::result::Result<(), CatalogError> {
        if selected.is_empty() {
            return Ok(());
        }
        for path in &self.owners {
            match file_key(Path::new(path)) {
                Ok(key) if selected.contains(&key) => return Err(CatalogError::Invalid(shared_original(path))),
                Ok(_) => {}
                Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
                Err(error) => return Err(CatalogError::Invalid(format!("Could not check whether {path} shares an original: {error}"))),
            }
        }
        for (folder, stamp) in &self.folders {
            if !folder_stamp(folder).is_ok_and(|current| current == *stamp) {
                return Err(CatalogError::Invalid(format!("Folder {} changed during the check. Check the originals again.", folder.display())));
            }
        }
        Ok(())
    }
}

fn shared_original(path: &str) -> String {
    format!("The original {path} is referenced by another library photo")
}

/// Catalog paths copied on the session thread for a background filesystem check.
pub struct DiskDeletionCheck {
    library: u64,
    revision: u64,
    paths: Vec<(PhotoId, String)>,
    historical_paths: HashSet<String>,
}

/// The originals and catalog revision covered by a completed alias check.
pub struct CheckedDiskDeletion {
    library: u64,
    revision: u64,
    originals: Arc<[DiskOriginal]>,
    aliases: DeletionAliases,
}

impl CheckedDiskDeletion {
    pub fn into_originals(self) -> Arc<[DiskOriginal]> {
        self.originals
    }
}

impl DiskDeletionCheck {
    /// Capture the originals to show in the confirmation and check for other references.
    pub fn capture(mut self, targets: Vec<(PhotoId, String)>, cancelled: impl Fn() -> bool) -> Result<CheckedDiskDeletion> {
        let originals = targets
            .into_iter()
            .map(|(id, path)| {
                check_cancelled(&cancelled)?;
                Ok(DiskOriginal::capture(id, path))
            })
            .collect::<Result<Vec<_>>>()?;
        // Only the approval check needs historical aliases for undo cleanup.
        self.historical_paths.clear();
        self.verify(originals.into(), cancelled)
    }

    /// Scan the current paths for aliases, preserving the identities approved with the prompt.
    pub fn verify(self, originals: Arc<[DiskOriginal]>, cancelled: impl Fn() -> bool) -> Result<CheckedDiskDeletion> {
        let aliases = check_aliases(&originals, self.paths.iter().map(|(id, path)| (*id, path.as_str())), self.historical_paths, &cancelled)?;
        Ok(CheckedDiskDeletion { library: self.library, revision: self.revision, originals, aliases })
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

fn check_aliases<'a>(
    originals: &[DiskOriginal],
    paths: impl Iterator<Item = (PhotoId, &'a str)>,
    historical_paths: HashSet<String>,
    cancelled: &impl Fn() -> bool,
) -> Result<DeletionAliases> {
    let mut selected_paths = HashSet::new();
    let mut selected_keys = HashMap::new();
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    let shared = |path: &str| cmd::bad(COMMAND, shared_original(path));
    for DiskOriginal { id, path, .. } in originals {
        check_cancelled(cancelled)?;
        ids.insert(*id);
        let original = Path::new(path);
        names.extend(basename(original));
        if !selected_paths.insert(path.as_str()) || file_key(original).is_ok_and(|key| selected_keys.insert(key, *id).is_some()) {
            return Err(shared(path));
        }
    }

    let mut aliases = DeletionAliases::default();
    for (_, path) in paths.filter(|(id, _)| !ids.contains(id)) {
        check_cancelled(cancelled)?;
        let reference = Path::new(path);
        // Record the folder before inspecting the entry. Check links themselves too:
        // a change to their target may leave the containing folder untouched.
        if let Some(parent) = reference.parent()
            && !aliases.folders.contains_key(parent)
        {
            let stamp = folder_stamp(parent).map_err(|e| cmd::bad(COMMAND, format!("Cannot check {}: {e}", parent.display())))?;
            aliases.folders.insert(parent.to_owned(), stamp);
        }
        if selected_paths.contains(path) || file_key(reference).is_ok_and(|key| selected_keys.contains_key(&key)) {
            return Err(shared(path));
        }
        if basename(reference).is_some_and(|name| names.contains(&name)) || is_link(reference) {
            aliases.owners.insert(path.to_owned());
        }
    }
    for path in historical_paths {
        check_cancelled(cancelled)?;
        if !selected_paths.contains(path.as_str())
            && let Ok(key) = file_key(Path::new(&path))
            && let Some(id) = selected_keys.get(&key)
        {
            aliases.history.entry(*id).or_default().push(path);
        }
    }
    check_cancelled(cancelled)?;
    Ok(aliases)
}

impl Session {
    pub fn disk_deletion_check(&self) -> DiskDeletionCheck {
        DiskDeletionCheck {
            library: self.library_generation(),
            revision: self.catalog.revision,
            paths: file_paths(&self.catalog).map(|(id, path)| (id, path.to_owned())).collect(),
            historical_paths: self.historical_original_paths(),
        }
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
        check_aliases(originals, file_paths(&self.catalog), HashSet::new(), &|| false).map(|_| ())
    }

    /// Synchronous engine entry point for callers without a window.
    pub fn delete_originals(&mut self, originals: &[DiskOriginal]) -> Result<DeletionReport> {
        self.delete_originals_with(originals, |s| {
            s.check_original_records(originals)?;
            check_aliases(originals, file_paths(&s.catalog), s.historical_original_paths(), &|| false)
        })
    }

    /// Commit a background check while its catalog references and approved identities still match.
    pub fn delete_checked_originals(&mut self, checked: CheckedDiskDeletion) -> Result<DeletionReport> {
        let originals = checked.originals.clone();
        self.delete_originals_with(&originals, |s| {
            s.validate_checked_deletion(&checked)?;
            Ok(checked.aliases)
        })
    }

    fn delete_originals_with(&mut self, originals: &[DiskOriginal], check: impl FnOnce(&Self) -> Result<DeletionAliases>) -> Result<DeletionReport> {
        if cfg!(target_arch = "wasm32") {
            return Err(cmd::bad(COMMAND, "deleting originals from disk requires the desktop app"));
        }
        if originals.is_empty() {
            return Ok(DeletionReport::default());
        }

        let mut removed = 0;
        let mut failures = Vec::new();
        let result = self.execute_fn(COMMAND, |s| {
            s.refuse_while_trashing(COMMAND)?;
            let aliases = check(s)?;
            let before = s.visible_shared().1;
            s.end_interaction()?;
            let ids: Vec<_> = originals.iter().map(|o| o.id).collect();
            let availability = s.media.availability.clone();
            s.remove_irreversibly_with(&ids, &aliases.history, || {
                let mut selected = HashSet::new();
                let mut eligible = Vec::new();
                for original in originals {
                    match file_key(Path::new(&original.path)) {
                        Ok(key) => {
                            if !selected.insert(key) {
                                return Err(CatalogError::Invalid(shared_original(&original.path)));
                            }
                            eligible.push(original);
                        }
                        Err(error) => failures.push(format!("{}: {error}", original.path)),
                    }
                }
                aliases.recheck_owners(&selected)?;

                let mut gone = Vec::new();
                for original in eligible {
                    match original.unlink() {
                        Ok(()) => {
                            gone.push(original.id);
                            availability.invalidate(&original.path);
                        }
                        Err(e) => failures.push(format!("{}: {e}", original.path)),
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
        self.remove_irreversibly_with(ids, &HashMap::new(), || Ok(remove_files()))
    }

    fn remove_irreversibly_with(
        &mut self,
        ids: &[PhotoId],
        historical_aliases: &HashMap<PhotoId, Vec<String>>,
        remove_files: impl FnOnce() -> std::result::Result<Vec<PhotoId>, CatalogError>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let candidates = Op::Batch { ops: ids.iter().map(|id| Op::RemovePhoto { id: *id }).collect() };
        let mut committed = None;
        let applied = self.apply_through(
            candidates,
            |catalog, _| {
                let removed = remove_files()?;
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
        self.forget_removed_history(&op, &gone, &erased_paths);
        self.pending_log.push(op);
        applied.map(|_| ())
    }
}
