//! Irreversible removal of originals and their catalog records.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use lightcraft_catalog::{Aspects, Catalog, Op, PhotoId, Source};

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

// Follow aliases when looking for other owners, but never follow a link when unlinking.
#[cfg(unix)]
fn file_key(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_key(path: &Path) -> Option<std::path::PathBuf> {
    path.canonicalize().ok()
}

/// Catalog paths copied on the session thread for a background filesystem check.
pub struct DiskDeletionCheck {
    library: u64,
    revision: u64,
    paths: Vec<(PhotoId, String)>,
}

/// The originals and catalog revision covered by a completed alias check.
pub struct CheckedDiskDeletion {
    library: u64,
    revision: u64,
    originals: Arc<[DiskOriginal]>,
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
        check_aliases(&originals, self.paths.iter().map(|(id, path)| (*id, path.as_str())), &cancelled)?;
        Ok(CheckedDiskDeletion { library: self.library, revision: self.revision, originals })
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

fn check_aliases<'a>(originals: &[DiskOriginal], paths: impl Iterator<Item = (PhotoId, &'a str)>, cancelled: &impl Fn() -> bool) -> Result<()> {
    let mut selected_paths = HashSet::new();
    let mut files = HashSet::new();
    let mut ids = HashSet::new();
    let shared = |path: &str| cmd::bad(COMMAND, format!("The original {path} is referenced by another library photo"));
    for DiskOriginal { id, path, .. } in originals {
        check_cancelled(cancelled)?;
        ids.insert(*id);
        if !selected_paths.insert(path.as_str()) || file_key(Path::new(path)).is_some_and(|key| !files.insert(key)) {
            return Err(shared(path));
        }
    }
    for (_, path) in paths.filter(|(id, _)| !ids.contains(id)) {
        check_cancelled(cancelled)?;
        if selected_paths.contains(path) || file_key(Path::new(path)).is_some_and(|key| files.contains(&key)) {
            return Err(shared(path));
        }
    }
    check_cancelled(cancelled)
}

impl Session {
    pub fn disk_deletion_check(&self) -> DiskDeletionCheck {
        DiskDeletionCheck {
            library: self.library_generation(),
            revision: self.catalog.revision,
            paths: file_paths(&self.catalog).map(|(id, path)| (id, path.to_owned())).collect(),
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
        check_aliases(originals, file_paths(&self.catalog), &|| false)
    }

    /// Synchronous engine entry point for callers without a window.
    pub fn delete_originals(&mut self, originals: &[DiskOriginal]) -> Result<DeletionReport> {
        self.delete_originals_with(originals, |s| s.check_originals(originals))
    }

    /// Commit a background check while its catalog references and approved identities still match.
    pub fn delete_checked_originals(&mut self, checked: CheckedDiskDeletion) -> Result<DeletionReport> {
        self.delete_originals_with(&checked.originals, |s| s.validate_checked_deletion(&checked))
    }

    fn delete_originals_with(&mut self, originals: &[DiskOriginal], check: impl FnOnce(&Self) -> Result<()>) -> Result<DeletionReport> {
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
            check(s)?;
            let before = s.visible_shared().1;
            s.end_interaction()?;
            let ids: Vec<_> = originals.iter().map(|o| o.id).collect();
            let availability = s.media.availability.clone();
            s.remove_irreversibly(&ids, || {
                let mut gone = Vec::new();
                for original in originals {
                    match original.unlink() {
                        Ok(()) => {
                            gone.push(original.id);
                            availability.invalidate(&original.path);
                        }
                        Err(e) => failures.push(format!("{}: {e}", original.path)),
                    }
                }
                removed = gone.len();
                gone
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
        if ids.is_empty() {
            return Ok(());
        }
        let candidates = Op::Batch { ops: ids.iter().map(|id| Op::RemovePhoto { id: *id }).collect() };
        let mut committed = None;
        let applied = self.apply_through(
            candidates,
            |catalog, _| {
                let removed = remove_files();
                if removed.is_empty() {
                    return Ok(Op::Batch { ops: Vec::new() });
                }
                let gone: HashSet<_> = removed.iter().copied().collect();
                let erased_paths: HashSet<String> = removed
                    .iter()
                    .filter_map(|id| match &catalog.photo(*id)?.source {
                        Source::File { path } => Some(path.clone()),
                        _ => None,
                    })
                    .collect();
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
