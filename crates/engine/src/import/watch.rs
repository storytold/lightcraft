//! A scan can import now or hand the same work to a background importer.
//! While either owns an arrival, later scans must not place it a second time.
use super::job::PreparedItem;
use super::{HashMap, Path, Session};

#[derive(Default)]
pub(crate) struct WatchedCopies {
    next: u64,
    pending: HashMap<String, u64>,
    // A copy survives rejection of the catalog batch. Remember only our own
    // placements so a retry never adopts an unrelated file at the destination.
    placed: HashMap<String, Placement>,
}

#[derive(Clone, Debug)]
pub(super) struct Placement {
    pub(super) stored: String,
    hash: Option<lightcraft_preview::Hash128>,
}

/// The part of a scan's reservation needed by the file worker.
#[derive(Clone, Debug)]
pub struct WatchBatch {
    id: u64,
    previous: HashMap<String, Placement>,
}

impl WatchedCopies {
    pub(crate) fn change_library(&mut self) {
        // Keep the reservation counter. A late handoff from the old library
        // must never claim a new batch with the same paths.
        self.pending.clear();
        self.placed.clear();
    }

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
    pub(super) fn previous(&self, path: &str) -> Option<Placement> {
        self.previous.get(path).cloned()
    }

    /// Stage the placements before consuming the batch. Only commit marks the
    /// source as done. Failed transfers and cancelled work stay eligible.
    pub(super) fn stage(&self, s: &mut Session, items: &[PreparedItem]) -> Vec<String> {
        let mut finished = Vec::new();
        for item in items {
            let path = match item {
                PreparedItem::Ready(file) => &file.path,
                PreparedItem::UnverifiedDngPath { path, .. } | PreparedItem::Duplicate { path, .. } | PreparedItem::Failed(path, _) => path,
                PreparedItem::TransferFailed(..) | PreparedItem::Cancelled(_) | PreparedItem::Kept(_) | PreparedItem::Promote(..) => continue,
            };
            if s.watched_copies.pending.get(path) == Some(&self.id) {
                if let PreparedItem::Ready(file) = item
                    && file.path != file.stored
                {
                    let hash = file.info.content_hash.as_deref().and_then(lightcraft_preview::Hash128::parse);
                    s.watched_copies.placed.insert(path.clone(), Placement { stored: file.stored.clone(), hash });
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

/// A date preset can put a year or day on a linked drive, as it did before
/// custom layouts. Never take that shortcut for arbitrary path components.
fn numeric_folders(root: &Path, dir: &Path) -> bool {
    dir.strip_prefix(root).is_ok_and(|relative| {
        !relative.as_os_str().is_empty()
            && relative.iter().all(|part| part.to_str().is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'-')))
    })
}

/// Finish a copy in its original location even if the layout for future
/// arrivals changed. Only reuse an independent copy that we placed.
pub(super) fn copy(
    source: &str,
    root: &Path,
    dir: &Path,
    previous: Option<Placement>,
    probe_hash: Option<&str>,
    calendar: bool,
    reserved: &dyn Fn(&Path) -> bool,
) -> Result<String, String> {
    if let Some(old) = previous {
        let file = Path::new(&old.stored);
        let current = Path::new(source);
        if file.starts_with(root)
            && !reserved(file)
            && independent(file)
            && (file.parent().is_some_and(|parent| numeric_folders(root, parent))
                || root.canonicalize().is_ok_and(|base| file.canonicalize().is_ok_and(|p| p.starts_with(base))))
            && !crate::import_move::same_file(current, file)
        {
            let expect = probe_hash.and_then(lightcraft_preview::Hash128::parse);
            let error = |e| format!("Cannot verify the previous Auto Import copy {}: {e}", file.display());
            if (old.hash.is_none() || expect.is_none() || old.hash == expect)
                && crate::import_move::same_probed_bytes(current, file, expect.or(old.hash)).map_err(error)?
            {
                return Ok(old.stored);
            }
            // A new photo can arrive under the same name. Don't disown a
            // previous copy that still needs to be added to the library.
            if old.hash.is_none() || Some(crate::import_move::hash_file(file).map_err(error)?) == old.hash {
                return Err(format!("An earlier copy is still waiting. Add {} to the library or move it aside before retrying.", file.display()));
            }
            // Someone replaced the destination. Leave their file alone and
            // let copy_into choose a free name for this arrival.
        }
    }
    if !calendar || !numeric_folders(root, dir) {
        crate::import_move::prepare_directory(root, dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // (only now: an earlier placement comes before an arrival that is already in its own place, and a
    // custom folder that is a link out of the root is refused for that arrival too)
    if Path::new(source).file_name().is_some_and(|name| crate::import_move::is_at(Path::new(source), dir, name)) {
        return Ok(source.to_string());
    }
    super::files::copy_into(dir, source, None, probe_hash, reserved).map(|(path, _)| path)
}

fn independent(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1
    }
    #[cfg(windows)]
    {
        crate::read_file::open_regular(path).and_then(|file| winapi_util::file::information(&file)).is_ok_and(|info| info.number_of_links() == 1)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}
