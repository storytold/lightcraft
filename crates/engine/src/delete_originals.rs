//! Irreversible removal of originals and their catalog records.

use std::collections::HashSet;
use std::path::Path;

use lightcraft_catalog::{Catalog, Op, PhotoId, Source, StackId};

use crate::trash_job::EraseIdentity;
use crate::{EngineError, Result, Session, UndoEntry, changed_photos, cmd, single_photo};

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

impl Session {
    /// Check the entire batch in one catalog pass, both before asking and before erasing.
    pub fn check_originals(&self, originals: &[DiskOriginal]) -> Result<()> {
        let mut paths = HashSet::new();
        let mut files = HashSet::new();
        let mut ids = HashSet::new();
        let shared = |path: &str| cmd::bad("photo.deleteFromDisk", format!("The original {path} is referenced by another library photo"));
        for DiskOriginal { id, path, .. } in originals {
            if !Path::new(path).is_absolute()
                || !ids.insert(*id)
                || !self.catalog.photo(*id).is_some_and(|p| matches!(&p.source, Source::File { path: current } if current == path))
            {
                return Err(cmd::bad("photo.deleteFromDisk", format!("{path}: invalid, duplicate or changed catalog original")));
            }
            if !paths.insert(path.as_str()) || file_key(Path::new(path)).is_some_and(|key| !files.insert(key)) {
                return Err(shared(path));
            }
        }
        for photo in self.catalog.photos().filter(|p| !ids.contains(&p.id)) {
            if let Source::File { path } = &photo.source
                && (paths.contains(path.as_str()) || file_key(Path::new(path)).is_some_and(|key| files.contains(&key)))
            {
                return Err(shared(path));
            }
        }
        self.catalog.check_removal_memberships(&ids)?;
        Ok(())
    }

    /// Unlink confirmed originals and remove their catalog records under the same guards.
    pub fn delete_originals(&mut self, originals: &[DiskOriginal]) -> Result<DeletionReport> {
        const COMMAND: &str = "photo.deleteFromDisk";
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
            s.check_originals(originals)?;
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
                let mut ops = vec![catalog.delete_photos_permanently_ops(&removed)];
                ops.extend(
                    catalog
                        .albums()
                        .filter(|album| album.cover.is_some_and(|id| gone.contains(&id)))
                        .map(|album| Op::SetAlbumCover { id: album.id, cover: None }),
                );
                let op = Op::Batch { ops };
                let applied = Catalog::apply_new(catalog, op.clone());
                committed = Some((op, gone));
                applied
            },
            true,
            None,
        );
        let Some((op, mut gone)) = committed else { return applied.map(|_| ()) };
        match &applied {
            Ok(_) => {}
            Err(EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })) => gone.retain(|id| self.catalog.photo(*id).is_none()),
            Err(_) => return applied.map(|_| ()),
        }
        self.forget_removed_history(&op, &gone);
        self.pending_log.push(op);
        applied.map(|_| ())
    }

    fn forget_removed_history(&mut self, op: &Op, gone: &HashSet<PhotoId>) {
        let mut affected_stacks = HashSet::new();
        stack_history(op, gone, &mut affected_stacks);
        let mut undo = std::mem::take(&mut self.undo);
        let mut stack_ids = Vec::with_capacity(undo.len());
        let mut drop_entry = Vec::with_capacity(undo.len());
        for entry in &mut undo {
            let mut ids = HashSet::new();
            let mut affected = stack_history(&entry.op, gone, &mut ids);
            for op in &entry.retry_inverse {
                affected |= stack_history(op, gone, &mut ids) || !changed_photos(op).is_disjoint(gone);
            }
            affected |= !retain_surviving_photo_edits(entry, gone);
            if affected {
                affected_stacks.extend(ids.iter().copied());
            }
            stack_ids.push(ids);
            drop_entry.push(affected);
        }
        // An earlier stack operation can name only its ID. Follow IDs across steps that
        // merged or split stacks, including stacks no longer present in the catalog.
        loop {
            let count = affected_stacks.len();
            for (ids, affected) in stack_ids.iter().zip(&mut drop_entry) {
                if !*affected && !ids.is_disjoint(&affected_stacks) {
                    *affected = true;
                    affected_stacks.extend(ids.iter().copied());
                }
            }
            if count == affected_stacks.len() {
                break;
            }
        }
        let mut recovery = Vec::new();
        for (mut entry, affected) in undo.into_iter().zip(drop_entry) {
            if affected {
                self.pending_sidecar_repairs.append(&mut entry.retry_sidecars);
                if let Some(step) = entry.trash {
                    recovery.extend(step.into_recovery_groups());
                }
            } else {
                remove_album_references(&mut entry.op, gone);
                for op in &mut entry.retry_inverse {
                    remove_album_references(op, gone);
                }
                self.undo.push(entry);
            }
        }
        self.retain_trash_restores(recovery);
        let redo = std::mem::take(&mut self.redo);
        self.discard_redo(redo);
    }
}

/// A batch of independent photo edits can still be undone for the photos left.
fn retain_surviving_photo_edits(entry: &mut UndoEntry, gone: &HashSet<PhotoId>) -> bool {
    if changed_photos(&entry.op).is_disjoint(gone) {
        return true;
    }
    if entry.folder.is_none()
        && entry.trash.is_none()
        && entry.retry_inverse.is_empty()
        && entry.retry_sidecars.is_empty()
        && entry.preserve_faces.is_none()
        && let Op::Batch { ops } = &mut entry.op
        && ops.iter().all(|op| single_photo(op, 0).is_some())
    {
        ops.retain(|op| !single_photo(op, 0).is_some_and(|id| gone.contains(&id)));
        return !ops.is_empty();
    }
    false
}

fn stack_history(op: &Op, gone: &HashSet<PhotoId>, ids: &mut HashSet<StackId>) -> bool {
    let mut affects_removed = false;
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        let (id, photos) = match op {
            Op::AddStack { stack } => (stack.id, stack.photos.as_slice()),
            Op::SetStack { id, photos, .. } => (*id, photos.as_slice()),
            Op::RemoveStack { id } => (*id, &[][..]),
            Op::Batch { ops } => {
                pending.extend(ops);
                continue;
            }
            _ => continue,
        };
        ids.insert(id);
        affects_removed |= photos.iter().any(|id| gone.contains(id));
    }
    affects_removed
}

fn remove_album_references(op: &mut Op, gone: &HashSet<PhotoId>) {
    match op {
        Op::AddAlbum { album } => {
            album.photos.retain(|id| !gone.contains(id));
            album.photo_order.retain(|id| !gone.contains(id));
            album.cover = album.cover.filter(|id| !gone.contains(id));
        }
        Op::SetAlbumPhotos { photos, .. } | Op::SetAlbumPhotoOrder { order: photos, .. } => photos.retain(|id| !gone.contains(id)),
        Op::SetAlbumCover { cover, .. } => *cover = cover.filter(|id| !gone.contains(id)),
        Op::Batch { ops } => ops.iter_mut().for_each(|op| remove_album_references(op, gone)),
        _ => {}
    }
}
