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

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_preview::Hash128;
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
    /// replaced), with why. They take the file's other facts and stay preview-only.
    pub(crate) held: std::collections::HashMap<PhotoId, String>,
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

    pub(super) fn source_is_current(&self, tickets: &Tickets) -> bool {
        tickets.files().applied.get(&(self.family, self.path.clone())).is_none_or(|latest| latest.0 <= self.ticket)
    }

    /// Newer source facts win for the whole family. A verified older read may still fill gaps in
    /// the independently selected metadata if it read the bytes recorded for that photo, and take the camera and lens
    /// names if no later read took them. Returns whether the read is the family's latest.
    pub(crate) fn read_ops(&mut self, s: &Session, id: PhotoId, info: &ProbeInfo, ops: &mut Vec<Op>, changed: &mut Vec<PhotoId>) -> bool {
        self.metadata_targets.retain(|id| self.source_targets.contains(id));
        let newer_metadata = |id: &PhotoId| s.reload_tickets.metadata_applied.get(id).is_some_and(|latest| *latest > self.ticket);
        if self.source_is_current(&s.reload_tickets) {
            self.metadata_targets.retain(|id| !newer_metadata(id));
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
    files: std::sync::Arc<std::sync::Mutex<FileReads>>,
    /// Keys of pictures to drop from the preview cache ([`FileReads::strangers`]).
    strangers: Vec<Hash128>,
    names_applied: std::collections::BTreeMap<(PhotoId, String), u64>,
    metadata_applied: std::collections::BTreeMap<PhotoId, u64>,
    invalidated: std::collections::BTreeMap<PhotoId, u64>,
}

/// A picture that a job is putting in the preview cache: the photo, its file and [`ReadWatch::read`] of the job, and the key.
type Writing = (PhotoId, (PhotoId, String), u64, Hash128);

/// A read's number in [`Tickets`], and the tick at which it was noted ([`lightcraft_preview::next_tick`]): what was learnt of
/// the file before may be of a picture that was in its place.
type Noted = (u64, u64);

/// What [`Tickets`] shares with the render jobs under way ([`ReadWatch`]), by a file's first photo and its path.
#[derive(Debug, Default)]
struct FileReads {
    /// The Reload or recheck that the file's photos last took their file information from.
    applied: std::collections::BTreeMap<(PhotoId, String), Noted>,
    /// When each photo was last pointed at its file (a relink, a rename, the undo of either), counted with the reads. Apart
    /// from [`Self::applied`]: it supersedes no Reload of the photos that were at that file before.
    linked: std::collections::BTreeMap<PhotoId, Noted>,
    /// How often each photo got other facts of its file (its size or content) or was pointed at one: a job made before
    /// that is for other facts than the photo has ([`ReadWatch::starts_now`]).
    new_facts: std::collections::BTreeMap<PhotoId, u64>,
    /// The preview cache keys that got a picture of another shape than the photo's since: it shows what was in the
    /// file's place, and may not answer for the photo once the file was read again.
    strangers: std::collections::BTreeMap<(PhotoId, String), Vec<Hash128>>,
    /// What is being written right now ([`ReadWatch::keeps`]).
    writing: Vec<Writing>,
}

impl FileReads {
    /// [`Tickets::last_read`] of photo `id`, whose file is `file`.
    fn last(&self, id: PhotoId, file: &(PhotoId, String)) -> u64 {
        self.last_noted(id, file).0
    }

    fn last_noted(&self, id: PhotoId, file: &(PhotoId, String)) -> Noted {
        let read = self.applied.get(file).copied().unwrap_or_default();
        read.max(self.linked.get(&id).copied().unwrap_or_default())
    }

    /// Take the keys to drop now that `file` was read again, or a photo that had it was pointed at another: its
    /// [`Self::strangers`], and what is being written by jobs that this made outdated. (The cache refuses such a write once
    /// its key is dropped, or drops what it wrote.)
    fn take_outdated(&mut self, file: &(PhotoId, String)) -> Vec<Hash128> {
        let mut gone = self.strangers.remove(file).unwrap_or_default();
        let (outdated, writing): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.writing).into_iter().partition(|(id, file, read, _)| self.last(*id, file) != *read);
        self.writing = writing;
        gone.extend(outdated.into_iter().map(|(.., key)| key));
        gone
    }
}

/// How [`FileReads`] names the file of photo `p`; `None` for a demo photo.
pub(crate) fn file_of(p: &Photo) -> Option<(PhotoId, String)> {
    if let Source::File { path } = &p.source { Some((p.copy_of.unwrap_or(p.id), path.clone())) } else { None }
}

/// Tells a render job whether its photo's file was read again, or the photo pointed at another file, since the job was
/// made. What the job decoded may then be a picture that was in the photo's place meanwhile, also when the photo's facts,
/// and so the job's keys, are as before.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadWatch {
    files: std::sync::Arc<std::sync::Mutex<FileReads>>,
    /// The photo, and its file when the job was made.
    photo: Option<(PhotoId, (PhotoId, String))>,
    read: u64,
    /// [`FileReads::new_facts`] of the photo when the job was made.
    new_facts: u64,
}

impl ReadWatch {
    fn files(&self) -> std::sync::MutexGuard<'_, FileReads> {
        self.files.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn last(&self, files: &FileReads) -> u64 {
        self.photo.as_ref().map_or(0, |(id, file)| files.last(*id, file))
    }

    /// Whether the photo still has the facts of its file that the job was made for. An undo or redo changes them too, without
    /// a read.
    fn same_facts(&self, files: &FileReads) -> bool {
        self.photo.as_ref().is_none_or(|(id, _)| files.new_facts.get(id).copied().unwrap_or(0) == self.new_facts)
    }

    fn outdated_in(&self, files: &FileReads) -> bool {
        self.last(files) != self.read || !self.same_facts(files)
    }

    pub(crate) fn outdated(&self) -> bool {
        self.outdated_in(&self.files())
    }

    /// The job starts to read the file only now: the reads until now that found the file as the photo has it don't make it
    /// outdated. One that found another size or content does, as the job was made for the ones before, and so does a
    /// relink: the job reads the file the photo had then. Returns the last read that counts for it.
    pub(crate) fn starts_now(&mut self) -> Noted {
        let files = self.files();
        let (last, tick) = self.photo.as_ref().map_or_else(Noted::default, |(id, file)| files.last_noted(*id, file));
        let as_made = self.same_facts(&files);
        drop(files);
        if as_made {
            self.read = last;
        }
        (self.read, tick)
    }

    /// The job is about to put its picture in the cache under `key`, in a write announced there before
    /// ([`lightcraft_preview::PreviewCache::announced`]); [`Self::kept`] follows. `false`: the file was read again, so it
    /// must not. If that happens after this, whoever read the file drops the picture ([`FileReads::take_outdated`]); the
    /// job can't, as a newer one may be there under the same key by then.
    pub(crate) fn keeps(&self, key: Hash128) -> bool {
        let mut files = self.files();
        if self.outdated_in(&files) {
            return false;
        }
        if let Some((id, file)) = &self.photo {
            files.writing.push((*id, file.clone(), self.read, key));
        }
        true
    }

    /// The job put its picture under `key`, one of another shape than the photo's when it is a `stranger`. `false`: the
    /// file was read again meanwhile, and the picture is dropped. Otherwise `still` runs before the file can be read
    /// again, so before a newer picture can be there under the key.
    pub(crate) fn kept(&self, key: Hash128, stranger: bool, still: impl FnOnce()) -> bool {
        let mut files = self.files();
        if self.outdated_in(&files) {
            return false;
        }
        let own = |(id, file, read, written): &Writing| {
            *written == key && *read == self.read && self.photo.as_ref().is_some_and(|(photo, at)| photo == id && at == file)
        };
        if let Some(at) = files.writing.iter().position(own) {
            files.writing.swap_remove(at);
        }
        still();
        if let Some((_, file)) = self.photo.as_ref().filter(|_| stranger) {
            let strangers = files.strangers.entry(file.clone()).or_default();
            if !strangers.contains(&key) {
                strangers.push(key);
            }
        }
        true
    }
}

impl Tickets {
    fn files(&self) -> std::sync::MutexGuard<'_, FileReads> {
        self.files.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What tells a render job of photo `p` that its file was read again.
    pub(crate) fn watch(&self, p: &Photo) -> ReadWatch {
        let new_facts = self.files().new_facts.get(&p.id).copied().unwrap_or(0);
        ReadWatch { files: self.files.clone(), photo: file_of(p).map(|file| (p.id, file)), read: self.last_read(p), new_facts }
    }

    /// These photos got other facts of their file, or were pointed at one ([`FileReads::new_facts`]). Called before the read
    /// or relink itself is noted, so that no job takes that up with the facts from before. What is being written for the photos
    /// goes with [`drop_strangers`]: an undo or redo brings no read that would drop it.
    pub(crate) fn new_facts(&mut self, photos: Vec<PhotoId>) {
        let mut files = self.files();
        for id in &photos {
            *files.new_facts.entry(*id).or_default() += 1;
        }
        let (outdated, writing): (Vec<_>, Vec<_>) = std::mem::take(&mut files.writing).into_iter().partition(|(id, ..)| photos.contains(id));
        files.writing = writing;
        drop(files);
        self.strangers.extend(outdated.into_iter().map(|(.., key)| key));
    }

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

    /// The Reload or recheck that photo `p` last took its file information from, or the relink that gave it its file when
    /// that came later; 0 before any. A decode started before it may be of the file that was there then, also when the
    /// photo's facts stayed as they were: the file was put back, or the photo relinked to a copy of it.
    pub(crate) fn last_read(&self, p: &Photo) -> u64 {
        file_of(p).map_or(0, |file| self.files().last(p.id, &file))
    }
}

/// These photos were pointed at a file, each listed with the one it had: what was read of that one before no longer
/// counts for the photo, and the pictures kept of what was in its place go.
pub(crate) fn relinked(s: &mut Session, photos: Vec<(PhotoId, (PhotoId, String))>) {
    for (id, had) in photos {
        let now = s.reload_tickets.next();
        let gone = {
            let mut files = s.reload_tickets.files();
            files.linked.insert(id, (now, lightcraft_preview::next_tick()));
            files.take_outdated(&had)
        };
        s.reload_tickets.strangers.extend(gone);
    }
    drop_strangers(s);
}

/// Drop the kept pictures that [`finish_reads`] found to be of what was in a photo's place before.
pub(crate) fn drop_strangers(s: &mut Session) {
    let cache = &s.media.rendered;
    for key in std::mem::take(&mut s.reload_tickets.strangers) {
        cache.remove_at(cache.generation(), key);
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
        let gone = {
            let mut files = tickets.files();
            let latest = files.applied.entry(key.clone()).or_default();
            *latest = (*latest).max((item.ticket, lightcraft_preview::next_tick()));
            files.take_outdated(&key)
        };
        tickets.strangers.extend(gone);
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
/// an old Smart Preview without decoder facts could hold the embedded preview's pixels, so a verified
/// sensor proxy replaces it first. A photo whose proxy cannot be replaced is held back ([`Item::held`]): the
/// probe still counts, and [`apply`] gives the photo the file's other facts but leaves it preview-only, with the
/// reason as a warning. Cancellation stops new replacements, and a photo left without its replacement is held
/// back the same way. Prepared on the session's thread (it only captures file references), run on the worker.
#[cfg(not(target_arch = "wasm32"))]
pub fn upgrade_job(
    s: &mut Session,
    items: &[Item],
) -> impl FnOnce(&mut [Item], &mut [std::result::Result<ProbeInfo, String>], &AtomicBool) + Send + use<> {
    let upgrades = file_upgrades(s, items, false);
    move |items, results, cancel| {
        for (i, id, upgrade) in upgrades {
            if let (Some(item), Some(Ok(info))) = (items.get_mut(i), results.get(i))
                && let Err(reason) = upgrade(info, cancel)
            {
                item.held.insert(id, reason);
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
) -> Vec<(usize, PhotoId, impl FnOnce(&ProbeInfo, &AtomicBool) -> std::result::Result<(), String> + Send + use<>)> {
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
    upgrades
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn recheck_upgrades(
    s: &mut Session,
    items: &[Item],
) -> impl FnOnce(&mut [(Item, std::result::Result<ProbeInfo, String>)]) -> Vec<(PhotoId, String)> + Send + use<> {
    let upgrades = file_upgrades(s, items, true);
    move |results| {
        let cancel = AtomicBool::new(false);
        let mut deferred = Vec::new();
        for (i, id, upgrade) in upgrades {
            if let Some((item, Ok(info))) = results.get_mut(i).map(|(item, result)| (item, &*result))
                && let Err(reason) = upgrade(info, &cancel)
            {
                deferred.push((id, reason.clone()));
                item.held.insert(id, reason);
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
    let mut current: Vec<PhotoId> = Vec::new();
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
            current.extend(item.source_targets.iter().copied());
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
    let before = super::recheck::raw_decodes(&s.catalog, &out.reloaded);
    let result = if ops.is_empty() { Ok(()) } else { s.commit_with_read_invalidation("Reload Changed Files", Op::Batch { ops }, false) };
    let finished = finish_reads(&mut s.reload_tickets, accepted, result);
    drop_strangers(s);
    finished?;
    // a RAW+JPEG pair whose raw decodes now (or no longer) shows the right photo on top; one undo step with the reload
    let retop = super::recheck::retop_ops(&s.catalog, &before);
    if !retop.is_empty() {
        s.commit_with_read_invalidation("Reload Changed Files", Op::Batch { ops: retop }, false)?;
        s.merge_undo(2, "Reload Changed Files");
        super::organize::fix_selection(s);
    }
    // (what a step changes is forgotten with it)
    forget_reads(s, current, &[]);
    Ok(out)
}

/// Forget what was decoded of the files of photos `current`, read just now, where that changed the photo (`updated`) or
/// was another picture: a file put back as the catalog has it changes no facts. What was learnt of a file whose read a
/// later one has overtaken stays: it is of the file as that one found it.
pub(super) fn forget_reads(s: &mut Session, current: Vec<PhotoId>, updated: &[PhotoId]) {
    let overtaken: Vec<PhotoId> = updated.iter().copied().filter(|id| !current.contains(id)).collect();
    let differs = |id: &PhotoId| s.catalog.photo(*id).is_some_and(|p| s.media.decoded_shape_differs(p));
    // (all of them listed first: virtual copies share what is known, and it is gone for the next with the first)
    let outdated: Vec<PhotoId> = current.into_iter().filter(|id| updated.contains(id) || differs(id)).collect();
    for id in outdated {
        s.media.forget_read(id);
    }
    for id in overtaken {
        s.media.forget_pixels(id);
    }
}
