use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use lightcraft_catalog::{Op, PhotoId, Source, StackId};

use crate::{Session, UndoEntry, changed_photos, single_photo};

/// The caller has already checked that the paths identify the same file. Resolve
/// links before comparing directory entries: a separate hard link survives unlink.
pub(super) fn erased_by_unlink(original: &Path, historical: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // A single directory entry means every other spelling reaches that entry.
        if original.metadata().is_ok_and(|meta| meta.nlink() == 1) {
            return true;
        }
    }
    let (Ok(original), Ok(historical)) = (original.canonicalize(), historical.canonicalize()) else { return false };
    if original == historical {
        return true;
    }
    #[cfg(unix)]
    {
        same_entry_with_other_spelling(&original, &historical).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn same_entry_with_other_spelling(original: &Path, historical: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;

    let name = original.file_name()?.to_str()?.to_lowercase();
    if name != historical.file_name()?.to_str()?.to_lowercase() {
        return Some(false);
    }
    let parent = original.parent()?;
    let a = parent.metadata().ok()?;
    let b = historical.parent()?.metadata().ok()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Some(false);
    }
    // Canonicalization can preserve case on a case-insensitive volume. Distinguish
    // two actual hard links with case-equivalent names from two spellings of one.
    let mut found = false;
    for entry in parent.read_dir().ok()? {
        if entry.ok()?.file_name().to_str().is_some_and(|n| n.to_lowercase() == name) {
            if found {
                return Some(false);
            }
            found = true;
        }
    }
    Some(found)
}

impl Session {
    pub(super) fn historical_original_paths(&self) -> HashSet<String> {
        self.undo
            .iter()
            .flat_map(|entry| std::iter::once(&entry.op).chain(&entry.retry_inverse))
            .flat_map(steps)
            .filter_map(original_path)
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn forget_removed_history(&mut self, op: &Op, gone: &HashSet<PhotoId>, erased_paths: &HashSet<String>) {
        let mut unavailable = gone.clone();
        let mut affected_stacks = HistoryReferences::of(std::iter::once(op)).stacks;
        let undo = std::mem::take(&mut self.undo);
        let references: Vec<_> = undo.iter().map(|entry| HistoryReferences::of(std::iter::once(&entry.op).chain(&entry.retry_inverse))).collect();
        let names: HashSet<_> = references.iter().flat_map(|refs| &refs.sources).filter_map(|(_, path)| path.file_name()).collect();
        let relevant = |path: &Path| path.file_name().is_some_and(|name| names.contains(name));
        let mut missing = MissingOriginals::default();
        for path in erased_paths.iter().map(Path::new).filter(|path| relevant(path)) {
            missing.add(path);
        }
        let split_restores: Vec<_> = undo.iter().zip(&references).map(|(entry, refs)| can_split_restores(entry, refs)).collect();
        let mut affected = vec![false; undo.len()];

        // When a whole step must be dropped, it may take away the only way to restore
        // another absent photo or stack. Follow those dependencies to older history.
        loop {
            let count = (unavailable.len(), affected_stacks.len(), missing.paths.len());
            for ((refs, &split), affected) in references.iter().zip(&split_restores).zip(&mut affected) {
                // An inverse for an unavailable photo cannot move its file back.
                // Its old location is relevant only while no other file occupies it.
                for &(id, path) in &refs.rename_targets {
                    if unavailable.contains(&id) && relevant(path) {
                        missing.add(path);
                    }
                }
                let mut erased_source = false;
                for &(restored, path) in &refs.sources {
                    if missing.contains(path) {
                        erased_source = true;
                        unavailable.extend(restored.filter(|id| self.catalog.photo(*id).is_none()));
                    }
                }
                if erased_source || !refs.photos.is_disjoint(&unavailable) || !refs.stacks.is_disjoint(&affected_stacks) {
                    if split {
                        affected_stacks.extend(
                            refs.stack_snapshots.iter().filter(|(_, photos)| photos.iter().any(|id| unavailable.contains(id))).map(|(id, _)| *id),
                        );
                    } else if !*affected {
                        affected_stacks.extend(refs.stacks.iter().copied());
                        unavailable.extend(refs.restores.iter().copied().filter(|id| self.catalog.photo(*id).is_none()));
                    }
                    *affected = true;
                }
            }
            if count == (unavailable.len(), affected_stacks.len(), missing.paths.len()) {
                break;
            }
        }

        let mut recovery = Vec::new();
        for ((mut entry, affected), split) in undo.into_iter().zip(affected).zip(split_restores) {
            if affected && !retain_surviving_photo_edits(&mut entry, &unavailable, &affected_stacks, &mut missing, split) {
                self.pending_sidecar_repairs.append(&mut entry.retry_sidecars);
                if let Some(step) = entry.trash {
                    recovery.extend(step.into_recovery_groups());
                }
            } else {
                remove_album_references(&mut entry.op, &unavailable);
                for op in &mut entry.retry_inverse {
                    remove_album_references(op, &unavailable);
                }
                self.undo.push(entry);
            }
        }
        self.retain_trash_restores(recovery);
        let redo = std::mem::take(&mut self.redo);
        self.discard_redo(redo);
    }
}

/// Missing leaf entries, keyed both by their recorded paths and by the
/// resolved parent directory with the same leaf name. Resolve only parents
/// of historical paths with a matching name, and cache them for this pass.
#[derive(Default)]
struct MissingOriginals {
    paths: HashSet<PathBuf>,
    checked: HashSet<PathBuf>,
    folders: HashMap<OsString, HashSet<PathBuf>>,
    resolved: HashMap<PathBuf, Option<PathBuf>>,
}

impl MissingOriginals {
    fn add(&mut self, path: &Path) {
        if !self.checked.insert(path.to_owned()) || !path.metadata().is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            return;
        }
        self.paths.insert(path.to_owned());
        if let Some((name, parent)) = path.file_name().zip(path.parent())
            && let Some(parent) = self.resolved.entry(parent.to_owned()).or_insert_with(|| parent.canonicalize().ok())
        {
            self.folders.entry(name.to_owned()).or_default().insert(parent.clone());
        }
    }

    fn contains(&mut self, path: &Path) -> bool {
        if self.paths.contains(path) {
            return true;
        }
        let Some((name, parent)) = path.file_name().zip(path.parent()) else { return false };
        let Some(folders) = self.folders.get(name) else { return false };
        self.resolved.entry(parent.to_owned()).or_insert_with(|| parent.canonicalize().ok()).as_ref().is_some_and(|p| folders.contains(p))
    }
}

#[derive(Default)]
struct HistoryReferences<'a> {
    photos: HashSet<PhotoId>,
    stacks: HashSet<StackId>,
    restores: Vec<PhotoId>,
    sources: Vec<(Option<PhotoId>, &'a Path)>,
    rename_targets: Vec<(PhotoId, &'a Path)>,
    stack_snapshots: Vec<(StackId, &'a [PhotoId])>,
}

impl<'a> HistoryReferences<'a> {
    fn of(ops: impl Iterator<Item = &'a Op>) -> Self {
        let mut references = Self::default();
        for op in ops {
            references.photos.extend(changed_photos(op));
            for step in steps(op) {
                if let Some(path) = original_path(step) {
                    let restored = if let Op::AddPhoto { photo } = step { Some(photo.id) } else { None };
                    references.sources.push((restored, Path::new(path)));
                }
                match step {
                    Op::AddPhoto { photo } => references.restores.push(photo.id),
                    Op::SetFile { id, source: Source::File { path }, .. } => references.rename_targets.push((*id, Path::new(path))),
                    Op::AddStack { stack } => references.add_stack(stack.id, &stack.photos),
                    Op::SetStack { id, photos, .. } => references.add_stack(*id, photos),
                    Op::RemoveStack { id } => {
                        references.stacks.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        references
    }

    fn add_stack(&mut self, id: StackId, photos: &'a [PhotoId]) {
        self.stacks.insert(id);
        self.photos.extend(photos.iter().copied());
        self.stack_snapshots.push((id, photos));
    }
}

fn original_path(op: &Op) -> Option<&str> {
    let source = match op {
        Op::AddPhoto { photo } => &photo.source,
        // Relink changes only the catalog. SetFile moves the original back to the path.
        Op::Relink { source, .. } => source,
        _ => return None,
    };
    match source {
        Source::File { path } => Some(path),
        _ => None,
    }
}

fn steps(op: &Op) -> impl Iterator<Item = &Op> {
    let mut pending = vec![op];
    std::iter::from_fn(move || {
        while let Some(op) = pending.pop() {
            if let Op::Batch { ops } = op {
                pending.extend(ops);
            } else {
                return Some(op);
            }
        }
        None
    })
}

fn catalog_only(entry: &UndoEntry) -> bool {
    entry.folder.is_none()
        && entry.trash.is_none()
        && entry.retry_inverse.is_empty()
        && entry.retry_sidecars.is_empty()
        && entry.preserve_faces.is_none()
}

/// The inverse of a catalog-only permanent deletion restores photos first and then their
/// relationships. Each stack snapshot contains at least one of the photos being put back.
/// General stack edits may need several stack ops to run together and remain indivisible.
fn can_split_restores(entry: &UndoEntry, refs: &HistoryReferences<'_>) -> bool {
    if refs.restores.is_empty() || !catalog_only(entry) {
        return false;
    }
    let restores: HashSet<_> = refs.restores.iter().copied().collect();
    refs.stack_snapshots.iter().all(|(_, photos)| photos.iter().any(|id| restores.contains(id)))
        && steps(&entry.op).all(|op| {
            matches!(
                op,
                Op::AddPhoto { .. }
                    | Op::AddStack { .. }
                    | Op::SetStack { .. }
                    | Op::SetAlbumPhotos { .. }
                    | Op::SetAlbumPhotoOrder { .. }
                    | Op::SetAlbumCover { .. }
            )
        })
}

/// Independent photo edits can still be undone for the photos left. A Recently Deleted
/// step can include stack changes alongside the per-photo deletions.
fn retain_surviving_photo_edits(
    entry: &mut UndoEntry,
    unavailable: &HashSet<PhotoId>,
    stacks: &HashSet<StackId>,
    missing: &mut MissingOriginals,
    split: bool,
) -> bool {
    if !split
        && (!catalog_only(entry)
            || !steps(&entry.op).all(|op| match op {
                Op::SetDeleted { .. } | Op::AddStack { .. } | Op::SetStack { .. } | Op::RemoveStack { .. } => true,
                _ => single_photo(op, 0).is_some(),
            }))
    {
        return false;
    }

    fn retain(op: &mut Op, unavailable: &HashSet<PhotoId>, stacks: &HashSet<StackId>, missing: &mut MissingOriginals) -> bool {
        match op {
            Op::Batch { ops } => {
                ops.retain_mut(|op| retain(op, unavailable, stacks, missing));
                !ops.is_empty()
            }
            Op::AddPhoto { photo } => {
                !unavailable.contains(&photo.id) && !matches!(&photo.source, Source::File { path } if missing.contains(Path::new(path)))
            }
            Op::SetDeleted { id, .. } => !unavailable.contains(id),
            Op::AddStack { stack } => !stacks.contains(&stack.id),
            Op::SetStack { id, .. } | Op::RemoveStack { id } => !stacks.contains(id),
            _ => !single_photo(op, 0).is_some_and(|id| unavailable.contains(&id)),
        }
    }

    retain(&mut entry.op, unavailable, stacks, missing) && (!split || steps(&entry.op).any(|op| matches!(op, Op::AddPhoto { .. })))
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
