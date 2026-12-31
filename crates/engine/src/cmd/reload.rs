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
//! the bytes it read. When only reads that keep the catalog's names (the preview-only recheck) came later, a
//! superseded Reload also gives the photos with those bytes the camera and lens names the file states.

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
    /// Photos whose promotion from preview-only to sensor decoding waits (their old Smart Preview could not be
    /// replaced, or the promotion step's check does not cover them: [`Item::promotion`]), with why. They take the file's other facts and stay preview-only.
    pub(crate) held: std::collections::HashMap<PhotoId, String>,
    /// What the promotion step checked ([`upgrade_job`], the preview-only recheck): [`Item::read_ops`] promotes a
    /// photo only on this evidence. `None` when no such step ran.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) promotion: Option<Promotion>,
    /// The read keeps every camera and lens name the catalog has (the preview-only recheck): a metadata target's are
    /// only filled where empty, and the other photos keep theirs. Otherwise a metadata target takes the names the file
    /// states, and another photo's name follows the file where it was the shared one. [`Item::read_ops`] also sets it
    /// for a read that took no names, so that it does not count as one ([`Tickets`]).
    pub(crate) keep_names: bool,
    family: PhotoId,
    library: u64,
    /// The [`plan`] it came from, in the order reloads were started (see [`Tickets`]).
    pub ticket: u64,
}

/// The evidence a promotion step leaves for [`Item::read_ops`]: the Smart Previews folder it checked (its epoch)
/// and the photos it cleared there.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Promotion {
    folder: u64,
    cleared: HashSet<PhotoId>,
}

impl Item {
    /// A photo is promoted from preview-only only when the step's check covers it and the folder is still the one it
    /// checked; any other (a virtual copy made since, every photo once the folder changed) is held for the next
    /// Reload or recheck, with why.
    #[cfg(not(target_arch = "wasm32"))]
    fn hold_unchecked(&mut self, s: &Session, info: &ProbeInfo) {
        let Some(promotion) = &self.promotion else { return };
        if info.preview_only.is_some() || s.media.smart_dir.is_none() {
            return;
        }
        let moved = s.media.smart_folder_epoch.load(Ordering::SeqCst) != promotion.folder;
        for id in &self.source_targets {
            if self.held.contains_key(id)
                || (!moved && promotion.cleared.contains(id))
                || s.catalog.photo(*id).is_none_or(|p| p.preview_only.is_none())
            {
                continue;
            }
            let why =
                if moved { "The Smart Previews folder changed. Try again." } else { "Not checked by this read: Reload it again to decode the raw." };
            self.held.insert(*id, why.to_owned());
        }
    }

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

    pub(super) fn source_is_current(&self, tickets: &Tickets) -> bool {
        tickets.applied.get(&(self.family, self.path.clone())).is_none_or(|latest| *latest <= self.ticket)
    }

    /// Newer source facts win for the whole family. A verified older read may still fill gaps in
    /// the independently selected metadata if it read the bytes recorded for that photo, and take the camera and lens
    /// names if no later read took them. Returns whether the read is the family's latest.
    pub(crate) fn read_ops(&mut self, s: &Session, id: PhotoId, info: &ProbeInfo, ops: &mut Vec<Op>, changed: &mut Vec<PhotoId>) -> bool {
        self.metadata_targets.retain(|id| self.source_targets.contains(id));
        let newer_metadata = |id: &PhotoId| s.reload_tickets.metadata_applied.get(id).is_some_and(|latest| *latest > self.ticket);
        if self.source_is_current(&s.reload_tickets) {
            self.metadata_targets.retain(|id| !newer_metadata(id));
            #[cfg(not(target_arch = "wasm32"))]
            self.hold_unchecked(s, info);
            let targets = self.source_targets.iter().map(|id| crate::cmd::convert::ReloadTarget {
                id: *id,
                held: self.held.contains_key(id),
                keep_unhashed: true,
            });
            let member = |id| match (self.metadata_targets.contains(&id), self.keep_names) {
                (true, false) => crate::cmd::convert::Member::Chosen,
                (true, true) => crate::cmd::convert::Member::Fills,
                (false, true) => crate::cmd::convert::Member::Keeps,
                (false, false) => crate::cmd::convert::Member::Follows,
            };
            let named = crate::cmd::convert::reload_ops_for_targets(&s.catalog, id, info, ops, changed, targets, member);
            self.keep_names |= !named;
            return true;
        }

        let newer_names = s.reload_tickets.names_applied.get(&(self.family, self.path.clone())).is_some_and(|latest| *latest > self.ticket);
        let take_names = !self.keep_names && !newer_names;
        // a later read that kept the names (a recheck) leaves every selected photo to take them
        if !take_names {
            self.metadata_targets.retain(|id| !newer_metadata(id));
        }
        let chosen = |id| self.metadata_targets.contains(&id);
        let named = crate::cmd::convert::superseded_read_ops(&s.catalog, info, ops, changed, &self.source_targets, chosen, take_names);
        self.keep_names = !named;
        self.metadata_targets.retain(|id| {
            info.content_hash.is_some()
                && s.catalog.photo(*id).is_some_and(|photo| crate::cmd::convert::hash_after(photo, info) == photo.content_hash.as_deref())
        });
        false
    }
}

/// Which Reload or recheck each same-file family last took its file information from, so an older read
/// cannot replace a newer one, and which last took its camera and lens names (a recheck takes none). A relink must not
/// carry freshness to another file (session memory).
#[derive(Debug, Default)]
pub struct Tickets {
    last: u64,
    applied: std::collections::BTreeMap<(PhotoId, String), u64>,
    names_applied: std::collections::BTreeMap<(PhotoId, String), u64>,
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
        let key = (item.family, item.path);
        if !item.keep_names {
            let latest = tickets.names_applied.entry(key.clone()).or_default();
            *latest = (*latest).max(item.ticket);
        }
        let latest = tickets.applied.entry(key).or_default();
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
            items.push(Item {
                id,
                path: path.clone(),
                metadata_targets: vec![id],
                source_targets: vec![id],
                held: Default::default(),
                #[cfg(not(target_arch = "wasm32"))]
                promotion: None,
                keep_names: false,
                family,
                library,
                ticket,
            });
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

/// The worker step after [`probe`] for photos Reload may promote from preview-only to sensor decoding:
/// any Smart Preview the photo has (from the embedded preview, or an old one without decoder facts) stops fitting, so a verified
/// sensor proxy replaces it first. A photo whose proxy cannot be replaced is held back ([`Item::held`]): the
/// probe still counts, and [`apply`] gives the photo the file's other facts but leaves it preview-only, with the
/// reason as a warning. Cancellation stops new replacements, and a photo left without its replacement is held
/// back the same way. Prepared on the session's thread (it only captures file references), run on the worker.
#[cfg(not(target_arch = "wasm32"))]
pub fn upgrade_job(
    s: &mut Session,
    items: &[Item],
) -> impl FnOnce(&mut [Item], &mut [std::result::Result<ProbeInfo, String>], &AtomicBool) + Send + use<> {
    let (folder, upgrades) = file_upgrades(s, items, false);
    move |items, results, cancel| {
        for item in items.iter_mut() {
            item.promotion = Some(Promotion { folder, cleared: HashSet::new() });
        }
        for (i, id, upgrade) in upgrades {
            if let (Some(item), Some(Ok(info))) = (items.get_mut(i), results.get(i)) {
                match upgrade(info, cancel) {
                    Ok(()) => {
                        item.promotion.get_or_insert_with(|| Promotion { folder, cleared: HashSet::new() }).cleared.insert(id);
                    }
                    Err(reason) => {
                        item.held.insert(id, reason);
                    }
                }
            }
        }
    }
}

/// Without Smart Previews on disk there is nothing to replace.
#[cfg(target_arch = "wasm32")]
pub fn upgrade_job(
    _: &mut Session,
    _: &[Item],
) -> impl FnOnce(&mut [Item], &mut [std::result::Result<ProbeInfo, String>], &AtomicBool) + Send + use<> {
    |_, _, _| {}
}

#[cfg(not(target_arch = "wasm32"))]
fn file_upgrades(
    s: &mut Session,
    items: &[Item],
    with_orf: bool,
) -> (u64, Vec<(usize, PhotoId, impl FnOnce(&ProbeInfo, &AtomicBool) -> std::result::Result<(), String> + Send + use<>)>) {
    // the folder the jobs below capture (this thread advances it, so it is the same value)
    let folder = s.media.smart_folder_epoch.load(Ordering::SeqCst);
    let mut items = items.to_vec();
    include_same_file_copies(s, items.iter_mut());
    let mut upgrades = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        for id in item.source_targets {
            if let Some(job) = super::previews::promotion_upgrade(s, id, with_orf, None) {
                upgrades.push((i, id, job));
            }
        }
    }
    (folder, upgrades)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn recheck_upgrades(
    s: &mut Session,
    items: &[Item],
) -> impl FnOnce(&mut [(Item, std::result::Result<ProbeInfo, String>)]) -> Vec<(PhotoId, String)> + Send + use<> {
    let (folder, upgrades) = file_upgrades(s, items, true);
    move |results| {
        let cancel = AtomicBool::new(false);
        let mut deferred = Vec::new();
        for (item, _) in results.iter_mut() {
            item.promotion = Some(Promotion { folder, cleared: HashSet::new() });
        }
        for (i, id, upgrade) in upgrades {
            if let Some((item, Ok(info))) = results.get_mut(i).map(|(item, result)| (item, &*result)) {
                match upgrade(info, &cancel) {
                    Ok(()) => {
                        item.promotion.get_or_insert_with(|| Promotion { folder, cleared: HashSet::new() }).cleared.insert(id);
                    }
                    Err(reason) => {
                        deferred.push((id, reason.clone()));
                        item.held.insert(id, reason);
                    }
                }
            }
        }
        deferred
    }
}

/// What Reload read, changed, or couldn't read.
#[derive(Debug, Default)]
pub struct Reloaded {
    pub reloaded: Vec<PhotoId>,
    /// Current targets whose probes succeeded, including photos whose facts were unchanged.
    pub checked: Vec<PhotoId>,
    pub failed: Vec<ReadFailure>,
    /// Why a photo that took its file's facts stayed preview-only (its old Smart Preview could not be replaced
    /// yet), one text per reason. The photo is not a failure: Reload or a recheck promotes it once that works.
    pub warnings: Vec<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct ReadFailure {
    pub id: PhotoId,
    pub path: String,
    pub error: String,
}

impl Reloaded {
    /// `{reloaded: [ids], failed?: [{id, path, error}], warnings?: [why]}`.
    pub fn to_json(&self) -> Value {
        let mut value = json!({"reloaded": self.reloaded});
        if !self.failed.is_empty() {
            value["failed"] = json!(self.failed);
        }
        if !self.warnings.is_empty() {
            value["warnings"] = json!(self.warnings);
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
            // Only photos still preview-only wait: another step may have promoted one meanwhile.
            let waiting = |id: &PhotoId| item.source_targets.contains(id) && s.catalog.photo(*id).is_some_and(|p| p.preview_only.is_some());
            let mut why: Vec<String> = item.held.iter().filter(|(id, _)| waiting(id)).map(|(_, why)| why.clone()).collect();
            why.sort();
            why.dedup();
            for why in why {
                if !out.warnings.contains(&why) {
                    out.warnings.push(why);
                }
            }
        } else {
            out.checked.extend(item.metadata_targets.iter().copied());
        }
        accepted.push(item);
    }
    let result = if ops.is_empty() { Ok(()) } else { s.commit_with_read_invalidation("Reload Changed Files", Op::Batch { ops }, false) };
    finish_reads(&mut s.reload_tickets, accepted, result)?;
    Ok(out)
}
