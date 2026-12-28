use std::{collections::HashSet, path::Path};

use lightcraft_catalog::{Op, PhotoId, Source, StackId};

use crate::{Session, UndoEntry, changed_photos, single_photo};

impl Session {
    pub(super) fn forget_removed_history(&mut self, op: &Op, gone: &HashSet<PhotoId>, erased_paths: &HashSet<String>) {
        let erased: HashSet<_> = erased_paths.iter().map(Path::new).collect();
        let mut unavailable = gone.clone();
        let mut affected_stacks = HistoryReferences::of(std::iter::once(op), &erased).stacks;
        let undo = std::mem::take(&mut self.undo);
        let references: Vec<_> =
            undo.iter().map(|entry| HistoryReferences::of(std::iter::once(&entry.op).chain(&entry.retry_inverse), &erased)).collect();
        let mut affected = vec![false; undo.len()];

        // A dropped step may have been the only way to restore another absent photo or
        // stack. Earlier steps naming that record cannot run after the restore is gone.
        loop {
            let count = unavailable.len() + affected_stacks.len();
            for (references, affected) in references.iter().zip(&mut affected) {
                if !*affected
                    && (references.erased_source || !references.photos.is_disjoint(&unavailable) || !references.stacks.is_disjoint(&affected_stacks))
                {
                    *affected = true;
                    affected_stacks.extend(references.stacks.iter().copied());
                    unavailable.extend(references.restores.iter().copied().filter(|id| self.catalog.photo(*id).is_none()));
                }
            }
            if count == unavailable.len() + affected_stacks.len() {
                break;
            }
        }

        let mut recovery = Vec::new();
        for (mut entry, affected) in undo.into_iter().zip(affected) {
            if affected && !retain_surviving_photo_edits(&mut entry, &unavailable, &affected_stacks) {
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

#[derive(Default)]
struct HistoryReferences {
    photos: HashSet<PhotoId>,
    stacks: HashSet<StackId>,
    restores: Vec<PhotoId>,
    erased_source: bool,
}

impl HistoryReferences {
    fn of<'a>(ops: impl Iterator<Item = &'a Op>, erased: &HashSet<&Path>) -> Self {
        let mut references = Self::default();
        let was_erased = |source: &Source| matches!(source, Source::File { path } if erased.contains(Path::new(path)));
        for op in ops {
            references.photos.extend(changed_photos(op));
            for step in steps(op) {
                match step {
                    Op::AddPhoto { photo } => {
                        references.restores.push(photo.id);
                        references.erased_source |= was_erased(&photo.source);
                    }
                    // Relink changes only the catalog. SetFile moves the file back to its
                    // former path, so an empty destination is safe for that operation.
                    Op::Relink { source, .. } => references.erased_source |= was_erased(source),
                    Op::AddStack { stack } => {
                        references.stacks.insert(stack.id);
                        references.photos.extend(stack.photos.iter().copied());
                    }
                    Op::SetStack { id, photos, .. } => {
                        references.stacks.insert(*id);
                        references.photos.extend(photos.iter().copied());
                    }
                    Op::RemoveStack { id } => {
                        references.stacks.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        references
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

/// Independent photo edits can still be undone for the photos left. A Recently Deleted
/// step can include stack changes alongside the per-photo deletions.
fn retain_surviving_photo_edits(entry: &mut UndoEntry, unavailable: &HashSet<PhotoId>, stacks: &HashSet<StackId>) -> bool {
    if entry.folder.is_some()
        || entry.trash.is_some()
        || !entry.retry_inverse.is_empty()
        || !entry.retry_sidecars.is_empty()
        || entry.preserve_faces.is_some()
        || !steps(&entry.op).all(|op| match op {
            Op::SetDeleted { .. } | Op::AddStack { .. } | Op::SetStack { .. } | Op::RemoveStack { .. } => true,
            _ => single_photo(op, 0).is_some(),
        })
    {
        return false;
    }

    fn retain(op: &mut Op, unavailable: &HashSet<PhotoId>, stacks: &HashSet<StackId>) -> bool {
        match op {
            Op::Batch { ops } => {
                ops.retain_mut(|op| retain(op, unavailable, stacks));
                !ops.is_empty()
            }
            Op::SetDeleted { id, .. } => !unavailable.contains(id),
            Op::AddStack { stack } => !stacks.contains(&stack.id),
            Op::SetStack { id, .. } | Op::RemoveStack { id } => !stacks.contains(id),
            _ => !single_photo(op, 0).is_some_and(|id| unavailable.contains(&id)),
        }
    }

    retain(&mut entry.op, unavailable, stacks)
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
