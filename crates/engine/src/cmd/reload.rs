//! Reload from Disk (`photo.reload`), split so the app can read the files on a worker thread: a
//! raw re-decode takes a second or more per file, and a selection of them froze the window while
//! the command ran. [`plan`] lists the photos to re-read (no file-system calls), [`probe`] reads
//! their files without the session (cancellable, with progress), and [`apply`] commits what came
//! of it as one undo step. The command itself (agents, CLI, MCP) does all three at once.
//!
//! Reloads can overlap (the user picks Reload from Disk again while a first one still reads), so
//! each [`plan`] takes a ticket and [`apply`] drops a family's result for a file when a reload planned
//! later has already been applied to that family and file: an older read never replaces a newer one.
//! A superseded read still fills missing metadata on selected targets whose recorded content hash matches
//! the bytes it read.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lightcraft_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use crate::media::{FileProbe, ProbeInfo};
use crate::{Result, Session};

/// One family’s file to re-read, retaining every explicitly selected metadata target.
/// [`apply`] skips targets removed or relinked meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: PhotoId,
    pub path: String,
    /// Explicitly selected photos sharing this probe; each may gain missing metadata.
    pub metadata_targets: Vec<PhotoId>,
    /// Same-file family members, including implicit fallback targets.
    pub(crate) source_targets: Vec<PhotoId>,
    family: PhotoId,
    library: u64,
    /// The [`plan`] it came from, in the order reloads were started (see [`Tickets`]).
    pub ticket: u64,
}

impl Item {
    /// Find a representative of the still-matching targets, including implicit same-file copies.
    pub(crate) fn current_representative(&mut self, s: &Session) -> Option<PhotoId> {
        if self.library != s.library_generation() {
            return None;
        }
        self.source_targets.retain(|id| {
            s.reload_tickets.valid(*id, self.ticket)
                && s.catalog
                    .photo(*id)
                    .is_some_and(|p| p.copy_of.unwrap_or(p.id) == self.family && matches!(&p.source, Source::File { path } if *path == self.path))
        });
        self.source_targets.first().copied()
    }

    fn source_is_current(&self, tickets: &Tickets) -> bool {
        tickets.applied.get(&(self.family, self.path.clone())).is_none_or(|latest| *latest <= self.ticket)
    }

    /// Newer source facts win for the whole family. A verified older read may still fill gaps in
    /// the independently selected metadata if it read the bytes recorded for that photo.
    pub(crate) fn read_ops(&mut self, s: &Session, id: PhotoId, info: &ProbeInfo, ops: &mut Vec<Op>, changed: &mut Vec<PhotoId>) -> bool {
        self.metadata_targets
            .retain(|id| self.source_targets.contains(id) && s.reload_tickets.metadata_applied.get(id).is_none_or(|latest| *latest <= self.ticket));
        if self.source_is_current(&s.reload_tickets) {
            crate::cmd::convert::reload_ops(&s.catalog, id, info, ops, changed, self.source_targets.iter().copied(), |id| {
                self.metadata_targets.contains(&id)
            });
            return true;
        }

        let mut lookup = Vec::new();
        self.metadata_targets.retain(|id| {
            let Some(photo) = s.catalog.photo(*id) else { return false };
            if info.content_hash.is_none() || photo.content_hash != info.content_hash {
                return false;
            }
            let metadata = crate::cmd::convert::fill_missing_meta(*id, photo, info);
            if crate::cmd::convert::lookup_meta_changed(photo, &metadata) {
                lookup.push(*id);
            }
            if !metadata.is_empty() {
                changed.push(*id);
                ops.extend(metadata);
            }
            true
        });
        ops.extend(crate::cmd::convert::clear_lens_stamps(&s.catalog, lookup));
        false
    }
}

/// Which Reload or recheck each same-file family last took its file information from, so an older read
/// cannot replace a newer one. A relink must not carry freshness to another file (session memory).
#[derive(Debug, Default)]
pub struct Tickets {
    last: u64,
    applied: std::collections::BTreeMap<(PhotoId, String), u64>,
    metadata_applied: std::collections::BTreeMap<PhotoId, u64>,
    invalidated: std::collections::BTreeMap<PhotoId, u64>,
}

impl Tickets {
    /// Planning order shared by Reload and automatic raw rechecks.
    pub(crate) fn next(&mut self) -> u64 {
        self.last = self.last.saturating_add(1);
        self.last
    }

    /// A catalog source change supersedes reads already planned for this photo.
    pub(crate) fn invalidate(&mut self, id: PhotoId) {
        self.invalidated.insert(id, self.last);
    }

    /// A new virtual copy shares the source's facts and their freshness.
    pub(crate) fn inherit_copy(&mut self, copy: PhotoId, source: PhotoId) {
        if let Some(cutoff) = self.invalidated.get(&source).copied() {
            self.invalidated.insert(copy, cutoff);
        } else {
            self.invalidated.remove(&copy);
        }
    }

    /// Keep changed file facts without cancelling an untouched sibling's pending read.
    pub(crate) fn valid(&self, id: PhotoId, ticket: u64) -> bool {
        self.invalidated.get(&id).is_none_or(|cutoff| *cutoff < ticket)
    }
}

/// Supersede earlier reads for successful probes, including no-op probes. After a partial
/// rollback, only families with changes still in the catalog supersede earlier reads.
pub(crate) fn finish_reads(tickets: &mut Tickets, accepted: Vec<Item>, result: Result<()>) -> Result<()> {
    let retained = match &result {
        Ok(()) => None,
        Err(crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { remaining, .. })) => {
            let mut ids = HashSet::new();
            remaining.photo_ids(&mut |id| {
                ids.insert(id);
            });
            Some(ids)
        }
        Err(_) => return result,
    };
    for item in accepted {
        if retained.as_ref().is_some_and(|ids| !item.source_targets.iter().any(|id| ids.contains(id))) {
            continue;
        }
        let latest = tickets.applied.entry((item.family, item.path)).or_default();
        *latest = (*latest).max(item.ticket);
        for id in item.metadata_targets {
            if retained.as_ref().is_none_or(|ids| ids.contains(&id)) {
                let latest = tickets.metadata_applied.entry(id).or_default();
                *latest = (*latest).max(item.ticket);
            }
        }
    }
    result
}

/// The files `p` targets (`ids`, else the selection), grouped by family and path under a new
/// ticket. No file-system calls.
pub fn plan(s: &mut Session, p: &Value) -> Result<Vec<Item>> {
    let ids = s.targets(p)?;
    Ok(plan_ids(s, ids))
}

/// Group explicit targets for Reload and automatic rechecks.
pub(crate) fn plan_ids(s: &mut Session, ids: Vec<PhotoId>) -> Vec<Item> {
    let mut groups = std::collections::HashMap::<(PhotoId, &str), usize>::new();
    let mut items: Vec<Item> = Vec::new();
    let mut seen = HashSet::new();
    let ticket = s.reload_tickets.next();
    let library = s.library_generation();
    for id in ids.into_iter().filter(|id| seen.insert(*id)) {
        let Some(ph) = s.catalog.photo(id) else { continue };
        let Source::File { path } = &ph.source else { continue };
        let family = ph.copy_of.unwrap_or(ph.id);
        let key = (family, path.as_str());
        // Sharing a probe must not drop any explicitly selected metadata target.
        if let Some(item) = groups.get(&key).and_then(|index| items.get_mut(*index)) {
            item.metadata_targets.push(id);
        } else {
            groups.insert(key, items.len());
            items.push(Item { id, path: path.clone(), metadata_targets: vec![id], source_targets: vec![id], family, library, ticket });
        }
    }
    items
}

/// Index same-file siblings in one pass at completion, including copies created during the probe.
pub(crate) fn include_same_file_copies<'a>(s: &Session, items: impl Iterator<Item = &'a mut Item>) {
    let mut groups: std::collections::HashMap<_, _> = items
        .filter(|item| item.library == s.library_generation())
        .map(|item| ((item.family, item.path.as_str()), (item.id, &mut item.source_targets)))
        .collect();
    if groups.is_empty() {
        return;
    }
    for ph in s.catalog.photos() {
        if let Source::File { path } = &ph.source
            && let Some((id, targets)) = groups.get_mut(&(ph.copy_of.unwrap_or(ph.id), path.as_str()))
            && ph.id != *id
        {
            targets.push(ph.id);
        }
    }
}

/// The session's file probe, to [`probe`] with on a worker thread (`None` without file access).
pub fn file_probe(s: &Session) -> Option<FileProbe> {
    s.media.file_probe.clone()
}

/// Read each listed photo's file as Reload does, several at once. Doesn't touch the session.
/// `progress(done)` is called while it runs (from this thread); once `cancel` is set no further
/// file is started, and the files not reached come back as errors (left unchanged by [`apply`]).
pub fn probe(
    probe: Option<&FileProbe>,
    items: &[Item],
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Vec<std::result::Result<ProbeInfo, String>> {
    let Some(probe) = probe else {
        progress(items.len());
        return items.iter().map(|item| Err(format!("{}: this session has no file access", item.path))).collect();
    };
    let paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    let done = AtomicUsize::new(0);
    #[cfg(not(target_arch = "wasm32"))]
    let r = std::thread::scope(|sc| {
        let h = sc.spawn(|| crate::import::probe_all(Some(probe), &paths, &done, cancel));
        while !h.is_finished() {
            progress(done.load(Ordering::Relaxed));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // a probe that panicked (already logged): nothing is known about any file
        h.join().unwrap_or_else(|_| paths.iter().map(|p| Err(format!("{p}: could not be read"))).collect())
    });
    #[cfg(target_arch = "wasm32")]
    let r = crate::import::probe_all(Some(probe), &paths, &done, cancel);
    progress(done.load(Ordering::Relaxed));
    r
}

/// What Reload read, changed, or couldn't read.
#[derive(Debug, Default)]
pub struct Reloaded {
    pub reloaded: Vec<PhotoId>,
    /// Current targets whose probes succeeded, including photos whose facts were unchanged.
    pub checked: Vec<PhotoId>,
    pub failed: Vec<ReadFailure>,
}

#[derive(Debug, serde::Serialize)]
pub struct ReadFailure {
    pub id: PhotoId,
    pub path: String,
    pub error: String,
}

impl Reloaded {
    /// `{reloaded: [ids], failed?: [{id, path, error}]}`.
    pub fn to_json(&self) -> Value {
        let mut value = json!({"reloaded": self.reloaded});
        if !self.failed.is_empty() {
            value["failed"] = json!(self.failed);
        }
        value
    }
}

/// Commit [`probe`]'s results as one undo step ("Reload Changed Files"): each selected photo and
/// its same-file family get what their file is now. A file that couldn't be read changes nothing; a photo removed
/// or relinked since it was listed, or already given a newer reload's result, is skipped. Returns
/// both the accepted probes and the photos that changed.
pub fn apply(s: &mut Session, items: Vec<Item>, results: Vec<std::result::Result<ProbeInfo, String>>) -> Result<Reloaded> {
    let mut ops = Vec::new();
    let mut out = Reloaded::default();
    let mut results: Vec<_> = items.into_iter().zip(results).collect();
    include_same_file_copies(s, results.iter_mut().map(|(item, _)| item));
    let mut accepted = Vec::new();
    for (mut item, info) in results {
        let Some(id) = item.current_representative(s) else { continue };
        let info = match info {
            Ok(info) => info,
            Err(error) => {
                if !item.source_is_current(&s.reload_tickets) {
                    continue;
                }
                // Explicitly selected photos are reported even in Recently Deleted; Recently Deleted family members
                // that were not selected are refreshed with their family but not reported.
                let live = |id: &PhotoId| s.catalog.photo(*id).is_some_and(|p| !p.deleted);
                let mut ids: Vec<_> =
                    item.metadata_targets.iter().copied().filter(|id| item.source_targets.contains(id) && s.catalog.photo(*id).is_some()).collect();
                if ids.is_empty() {
                    ids.extend(item.source_targets.iter().copied().find(live));
                }
                out.failed.extend(ids.into_iter().map(|id| ReadFailure { id, path: item.path.clone(), error: error.clone() }));
                continue;
            }
        };
        if item.read_ops(s, id, &info, &mut ops, &mut out.reloaded) {
            out.checked.extend(item.source_targets.iter().copied());
        } else {
            out.checked.extend(item.metadata_targets.iter().copied());
        }
        accepted.push(item);
    }
    let result = if ops.is_empty() { Ok(()) } else { s.commit_with_read_invalidation("Reload Changed Files", Op::Batch { ops }, false) };
    finish_reads(&mut s.reload_tickets, accepted, result)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::Photo;

    #[test]
    fn file_changed_twice_quickly_superseded_older_reload_is_dropped() {
        let mut s = Session::new();
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 100, 100, "2026-01-01T10:00:00");
        ph.captured = Some("2026-01-01T10:00:00".into());
        ph.captured_manual = false;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();

        // Two reloads are planned in rapid succession (e.g. file modified twice quickly)
        let items1 = plan(&mut s, &json!({"ids": [1]})).unwrap();
        let items2 = plan(&mut s, &json!({"ids": [1]})).unwrap();
        assert_eq!(items1[0].ticket, 1);
        assert_eq!(items2[0].ticket, 2);

        let info1 = ProbeInfo {
            width: 200,
            height: 200,
            file_size: 2000,
            format: "JPEG".into(),
            captured: Some("2026-01-01T11:00:00".into()),
            ..Default::default()
        };
        let info2 = ProbeInfo {
            width: 300,
            height: 300,
            file_size: 3000,
            format: "JPEG".into(),
            captured: Some("2026-01-01T12:00:00".into()),
            ..Default::default()
        };

        // Worker probe for ticket 2 completes and applies first:
        let reloaded2 = apply(&mut s, items2, vec![Ok(info2)]).unwrap();
        assert_eq!(reloaded2.reloaded, vec![PhotoId(1)]);
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert_eq!(p.width, 300);
        assert_eq!(p.captured.as_deref(), Some("2026-01-01T12:00:00"));

        // Worker probe for older ticket 1 completes later and attempts to apply:
        let reloaded1 = apply(&mut s, items1, vec![Ok(info1)]).unwrap();
        assert!(reloaded1.reloaded.is_empty(), "older superseded reload must be dropped");

        // The photo retains the latest reload (ticket 2)
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert_eq!(p.width, 300);
        assert_eq!(p.captured.as_deref(), Some("2026-01-01T12:00:00"));
    }

    #[test]
    fn file_changed_twice_quickly_sequential_reloads_apply_latest_state() {
        let mut s = Session::new();
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 100, 100, "2026-01-01T10:00:00");
        ph.captured = Some("2026-01-01T10:00:00".into());
        ph.captured_manual = false;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();

        // Change 1
        let items1 = plan(&mut s, &json!({"ids": [1]})).unwrap();
        let info1 = ProbeInfo {
            width: 200,
            height: 200,
            file_size: 2000,
            format: "JPEG".into(),
            captured: Some("2026-01-01T11:00:00".into()),
            ..Default::default()
        };
        let reloaded1 = apply(&mut s, items1, vec![Ok(info1)]).unwrap();
        assert_eq!(reloaded1.reloaded, vec![PhotoId(1)]);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().captured.as_deref(), Some("2026-01-01T11:00:00"));

        // Change 2 immediately after
        let items2 = plan(&mut s, &json!({"ids": [1]})).unwrap();
        let info2 = ProbeInfo {
            width: 300,
            height: 300,
            file_size: 3000,
            format: "JPEG".into(),
            captured: Some("2026-01-01T12:00:00".into()),
            ..Default::default()
        };
        let reloaded2 = apply(&mut s, items2, vec![Ok(info2)]).unwrap();
        assert_eq!(reloaded2.reloaded, vec![PhotoId(1)]);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().captured.as_deref(), Some("2026-01-01T12:00:00"));
    }

    #[test]
    fn reload_with_manual_capture_time_is_kept_and_without_is_updated() {
        let mut s = Session::new();
        // Photo 1: manual capture time edited by user
        let mut p1 = Photo::new(PhotoId(1), Source::File { path: "/p/1.jpg".into() }, "1.jpg", "JPEG", 100, 100, "2026-01-01T10:00:00");
        p1.captured = Some("2024-05-01T12:00:00".into());
        p1.captured_manual = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p1) }).unwrap();

        // Photo 2: file-derived capture time
        let mut p2 = Photo::new(PhotoId(2), Source::File { path: "/p/2.jpg".into() }, "2.jpg", "JPEG", 100, 100, "2026-01-01T10:00:00");
        p2.captured = Some("2026-01-01T10:00:00".into());
        p2.captured_manual = false;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p2) }).unwrap();

        let items = plan(&mut s, &json!({"ids": [1, 2]})).unwrap();
        let new_probe = ProbeInfo {
            width: 150,
            height: 150,
            file_size: 1500,
            format: "JPEG".into(),
            captured: Some("2026-10-20T17:05:32".into()),
            ..Default::default()
        };

        apply(&mut s, items, vec![Ok(new_probe.clone()), Ok(new_probe)]).unwrap();

        // Photo 1 kept its manual capture time:
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().captured.as_deref(), Some("2024-05-01T12:00:00"));
        assert!(s.catalog.photo(PhotoId(1)).unwrap().captured_manual);

        // Photo 2 updated to file's probe capture time:
        assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().captured.as_deref(), Some("2026-10-20T17:05:32"));
        assert!(!s.catalog.photo(PhotoId(2)).unwrap().captured_manual);
    }
}
