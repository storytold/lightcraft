//! A scan can import now or hand the same work to a background importer.
//! While either owns an arrival, later scans must not place it a second time.
use super::job::PreparedItem;
use super::{HashMap, Path, PathBuf, Session};

#[derive(Default)]
pub(crate) struct WatchedCopies {
    next: u64,
    pending: HashMap<String, u64>,
    // A copy survives rejection of the catalog batch. Remember only our own
    // placements so a retry never adopts an unrelated file at the destination.
    placed: HashMap<String, PathBuf>,
}

/// The part of a scan's reservation needed by the file worker.
#[derive(Clone, Debug)]
pub struct WatchBatch {
    id: u64,
    previous: HashMap<String, PathBuf>,
}

impl WatchedCopies {
    pub(crate) fn pending(&self, path: &str) -> bool {
        self.pending.contains_key(path)
    }

    pub(crate) fn reserve(&mut self, paths: &[String]) -> u64 {
        self.next = self.next.wrapping_add(1);
        self.pending.extend(paths.iter().cloned().map(|p| (p, self.next)));
        self.next
    }

    pub(crate) fn batch(&self, id: u64, paths: &[String]) -> Option<WatchBatch> {
        if paths.is_empty() || paths.iter().any(|p| self.pending.get(p) != Some(&id)) {
            return None;
        }
        let previous = paths.iter().filter_map(|p| self.placed.get(p).map(|dst| (p.clone(), dst.clone()))).collect();
        Some(WatchBatch { id, previous })
    }
}

impl WatchBatch {
    pub(super) fn previous(&self, path: &str) -> Option<PathBuf> {
        self.previous.get(path).cloned()
    }

    /// Stage the placements before consuming the batch. Only commit marks the
    /// source as done. Failed transfers and cancelled work stay eligible.
    pub(super) fn stage(&self, s: &mut Session, items: &[PreparedItem]) -> Vec<String> {
        let mut finished = Vec::new();
        for item in items {
            let path = match item {
                PreparedItem::Ready(file) => &file.path,
                PreparedItem::Duplicate { path, .. } | PreparedItem::Failed(path, _) => path,
                PreparedItem::TransferFailed(..) | PreparedItem::Kept(_) | PreparedItem::Promote(..) => continue,
            };
            if s.watched_copies.pending.get(path) == Some(&self.id) {
                if let PreparedItem::Ready(file) = item
                    && file.path != file.stored
                {
                    s.watched_copies.placed.insert(path.clone(), PathBuf::from(&file.stored));
                }
                finished.push(path.clone());
            }
        }
        finished
    }
}

impl Session {
    /// Release a scan's reservation after the last worker batch, including
    /// cancellation and errors. A later scan can retry anything not committed.
    /// Return the unfinished arrivals so the desktop can space out retries.
    pub fn finish_auto_import(&mut self, batch: Option<u64>) -> Vec<String> {
        let mut unfinished = Vec::new();
        if let Some(id) = batch {
            self.watched_copies.pending.retain(|path, owner| {
                if *owner == id && self.auto_import_seen.get(path) != Some(&u64::MAX) {
                    unfinished.push(path.clone());
                }
                *owner != id
            });
        }
        unfinished
    }

    pub(super) fn complete_watched_copies(&mut self, paths: Vec<String>) {
        for path in paths {
            self.watched_copies.placed.remove(&path);
            self.auto_import_seen.insert(path, u64::MAX);
        }
    }
}

/// Only reuse the exact placement, in the same layout, while it is still an
/// independent regular copy of this arrival. A changed file is left alone.
pub(super) fn reusable(source: &Path, dir: &Path, previous: &Path) -> bool {
    previous.parent() == Some(dir)
        && previous.symlink_metadata().is_ok_and(|m| m.is_file())
        && crate::import_move::same_bytes(source, previous).unwrap_or(false)
}
