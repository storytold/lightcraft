//! Synchronizing a folder while it is still being scanned.
//!
//! The scan lists the whole folder and reads every new file before its dialog can say what changed, which on a
//! network share takes many minutes. Who knows what to do about the changes orders the synchronize meanwhile
//! ([`EarlySync::order`]): the scan's thread goes on as the synchronize ([`super::scan_or_synchronize`]). New
//! photos are handed over folder by folder while the rest is listed; what the scan listed and read is not listed or
//! read again.
//!
//! What is done is what the finished scan would have led to, except when files change during the listing, and that a
//! listed raw which is not imported as new still keeps `IMG.xmp` from a new JPEG beside it. Only a file that is new
//! whatever the rest of the folder holds is imported before the end. One that could be a photo of the folder under
//! another name (a photo not found *yet* may still turn up) waits until the listing is over, and so do relinking,
//! removing and reading sidecars.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use lightcraft_catalog::{MediaKind, Photo};

use super::{Listing, SyncBasis, SyncChoice, SyncProgress, SyncStep, base_hash, is_new, size_key};
use crate::import::{ImportCandidate, ImportJob, ScanInput, ScanOutput, ScanProgress, batch_size, is_supported, scan_files};
use crate::media::{FileProbe, ProbeInfo};
use crate::walk::EntryKind;

/// Takes each step as it is ready; `false`: nobody takes them any more (the synchronize then stops).
pub type SendStep = Box<dyn FnMut(SyncStep) -> bool + Send>;

/// What a synchronize of a folder that is being scanned needs from the session ([`super::SyncJob::start_early`]).
pub struct EarlyWork {
    /// The import of the new files, when they are to be imported.
    pub(super) job: Option<ImportJob>,
    pub(super) choice: SyncChoice,
    /// The session's probes, as [`super::SyncWork`] takes them for the sidecars.
    pub(super) probe: Option<FileProbe>,
    pub(super) full_probe: Option<FileProbe>,
}

pub(super) struct Order {
    pub(super) work: EarlyWork,
    pub(super) send: SendStep,
}

#[derive(Default)]
enum State {
    #[default]
    Scanning,
    Ordered(Box<Order>),
    /// The scan took the order, or ended without one.
    Closed,
}

/// Where a running scan is asked to synchronize (see the module docs).
#[derive(Default)]
pub struct EarlySync {
    state: Mutex<State>,
    /// `state` is `Ordered`: what the scan looks at between two files.
    ordered: AtomicBool,
}

impl EarlySync {
    /// Have the scan synchronize from here on, handing each step to `send`. `false`: the scan is over already, and
    /// what it found is, or is about to be, with who started it.
    pub fn order(&self, work: EarlyWork, send: SendStep) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*state, State::Scanning) {
            return false;
        }
        *state = State::Ordered(Box::new(Order { work, send }));
        self.ordered.store(true, Ordering::Release);
        true
    }

    /// The scan's thread ended in a panic: an order it didn't take is dropped, and with it who it sends to.
    pub fn abandon(&self) {
        drop(self.close());
    }

    pub(super) fn ordered(&self) -> bool {
        self.ordered.load(Ordering::Acquire)
    }

    /// An order that brings new photos in is there: only then are files read while the folder is listed. Without it
    /// nothing comes in early, and a file read then, and replaced by a moved photo before the listing is over, would
    /// not be looked at again.
    pub(super) fn importing(&self) -> bool {
        self.ordered() && matches!(&*self.state.lock().unwrap_or_else(PoisonError::into_inner), State::Ordered(order) if order.work.job.is_some())
    }

    /// The order, if one was made; none can be made any more.
    pub(super) fn close(&self) -> Option<Box<Order>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.ordered.store(false, Ordering::Release);
        match std::mem::replace(&mut *state, State::Closed) {
            State::Ordered(order) => Some(order),
            State::Scanning | State::Closed => None,
        }
    }
}

/// An ordered synchronize while files are still being found and read.
pub(super) struct Running<'a> {
    pub(super) order: Box<Order>,
    /// The library as the scan sees it, and the probes the scan has (read by it, or by an earlier one).
    scan: ScanInput,
    progress: &'a SyncProgress,
    /// Files of the folder's own photos: never new.
    own: HashSet<&'a Path>,
    /// What tells a moved file: the contents of the folder's photos, and the size and dimensions of those whose
    /// content isn't on record.
    contents: HashSet<&'a str>,
    sizes: HashSet<(u64, u32, u32)>,
    /// Files looked at already: the finished walk names them again.
    handled: HashSet<String>,
    waiting: VecDeque<String>,
    /// Files read together. Each time takes a pass over the library's photos, so a large library reads more at once.
    chunk: usize,
    /// The files that were not imported yet, for the end.
    rest: ScanOutput,
    /// Folders whose files the import was told of ([`Running::rank_beside`]).
    ranked: HashSet<PathBuf>,
}

impl<'a> Running<'a> {
    pub(super) fn new(order: Box<Order>, scan: ScanInput, basis: &'a SyncBasis, progress: &'a SyncProgress) -> Self {
        let photos = || basis.seen.iter().map(|p| &**p);
        let chunk = batch_size().saturating_mul((scan.library().len() / 50_000).clamp(1, 32));
        Running {
            order,
            scan,
            progress,
            own: photos().filter_map(Photo::library_file).map(Path::new).collect(),
            contents: photos().filter_map(|p| p.content_hash.as_deref()).map(base_hash).collect(),
            sizes: photos().filter(|p| p.content_hash.is_none()).filter_map(|p| size_key(p.file_size, p.width, p.height)).collect(),
            handled: HashSet::new(),
            waiting: VecDeque::new(),
            chunk,
            rest: ScanOutput::default(),
            ranked: HashSet::new(),
        }
    }

    /// Take over what was read of the files before the order came, so none is read again.
    pub(super) fn take_read(&mut self, mut out: ScanOutput) {
        // Files of photos in Recently Deleted: nothing is imported for them, and a second look would read them again
        // (a scan sets their probes aside), so what was found of them is kept as it is.
        for c in out.candidates {
            // (one the order stopped the scan before reading is "refused" too, for want of the read: it is looked at
            // again, or it would pass for a file a moved photo could be)
            let found = if c.restore_refused.is_some() { out.probes.contains_key(&c.path) } else { c.duplicate.as_deref() == Some("path") };
            if c.error.is_none() && found {
                self.rest.probes.extend(out.probes.remove_entry(&c.path));
                self.handled.insert(c.path.clone());
                self.rest.candidates.push(c);
            }
        }
        self.scan.keep_probes(out.probes);
    }

    fn stopped(&self) -> bool {
        self.progress.files.cancel.load(Ordering::Relaxed)
    }

    /// Look at `files`, of folders in `listing`, importing the new ones; what doesn't fill a batch waits for more.
    /// `false`: cancelled, or nobody takes the photos any more.
    pub(super) fn add(&mut self, files: Vec<String>, listing: &Listing) -> bool {
        self.rank_beside(&files, listing);
        for f in files {
            if !self.own.contains(Path::new(&f)) && self.handled.insert(f.clone()) {
                self.waiting.push_back(f);
            }
        }
        while self.waiting.len() >= self.chunk && !self.stopped() {
            // (from the front of a queue: a flat folder of many thousand files arrives at once)
            let files = self.waiting.drain(..self.chunk).collect();
            self.look_at(files);
        }
        !self.stopped()
    }

    /// Tell the import every file listed beside `files`, before any of them is read: who may read `IMG_1.xmp`
    /// (the raw `IMG_1.NEF` before the JPEG) is then the same wherever a batch ends. A folder is told once.
    fn rank_beside(&mut self, files: &[String], listing: &Listing) {
        let Some(job) = &mut self.order.work.job else { return };
        for file in files {
            let Some(folder) = Path::new(file).parent().filter(|f| !self.ranked.contains(*f)) else { continue };
            let Some((folder, listed)) = listing.folders.get_key_value(folder) else { continue };
            self.ranked.insert(folder.clone());
            let beside: Vec<String> = listed
                .names
                .iter()
                .filter(|(name, kind)| !matches!(kind, EntryKind::Folder) && is_supported(Path::new(name)))
                .map(|(name, _)| folder.join(name).to_string_lossy().into_owned())
                // (the library's own files it has already)
                .filter(|f| !self.own.contains(Path::new(f)))
                .collect();
            job.rank_against(beside.iter().map(|f| (f.as_str(), kind_by_name(f))));
        }
    }

    /// Every file of the folder is known: look at those not looked at yet. The order, and what is left for the end.
    pub(super) fn finish(mut self, files: Vec<String>, listing: &Listing) -> (Box<Order>, ScanOutput) {
        self.forget_replaced();
        let total = files.iter().filter(|f| !self.own.contains(Path::new(f))).count();
        let to_come = files.iter().filter(|f| !self.own.contains(Path::new(f)) && !self.handled.contains(*f)).count();
        self.progress.files.done.store(total.saturating_sub(to_come + self.waiting.len()), Ordering::Relaxed);
        self.progress.files.total.store(total, Ordering::Relaxed);
        if self.add(files, listing) {
            let files = std::mem::take(&mut self.waiting).into();
            self.look_at(files);
        }
        (self.order, self.rest)
    }

    /// A file held back because it may be a moved photo was read while the listing went on, and may have been replaced,
    /// moved or removed since. One that is not there at the size it was read at is forgotten, to be looked at again with
    /// the rest: nothing is relinked on the strength of what is no longer there.
    fn forget_replaced(&mut self) {
        let mut replaced = HashSet::new();
        for c in &self.rest.candidates {
            if self.stopped() {
                break;
            }
            // (a deleted photo's file is left as it was found: a second look would read it every time)
            if c.restore_refused.is_none()
                && self.may_be_moved(c, &self.rest.probes)
                && let Some(read) = self.rest.probes.get(&c.path)
                && !std::fs::metadata(&c.path).is_ok_and(|m| m.len() == read.file_size)
            {
                replaced.insert(c.path.clone());
            }
        }
        self.rest.candidates.retain(|c| !replaced.contains(&c.path));
        for path in &replaced {
            self.rest.probes.remove(path);
            self.handled.remove(path);
        }
    }

    fn look_at(&mut self, files: Vec<String>) {
        let n = files.len();
        let progress = ScanProgress { cancel: self.progress.files.cancel.clone(), ..Default::default() };
        let mut out = scan_files(self.scan.part(&files), files, &progress);
        // (a Cancel that cut the reading short leaves these files undone)
        let mut all = progress.done.load(Ordering::Relaxed) >= progress.total.load(Ordering::Relaxed);
        let (new, rest): (Vec<_>, Vec<_>) = out.candidates.into_iter().partition(|c| is_new(c) && !self.may_be_moved(c, &out.probes));
        self.rest.candidates.extend(rest);
        if let Some(job) = &mut self.order.work.job {
            job.keep_probes(new.iter().filter_map(|c| out.probes.remove_entry(&c.path)));
            let mut new: VecDeque<String> = new.into_iter().map(|c| c.path).collect();
            while !new.is_empty() {
                if self.progress.files.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let batch = new.drain(..batch_size().min(new.len())).collect();
                let prepared = job.prepare_files(batch, &self.progress.files.cancel);
                all &= !prepared.cut_short;
                if !(self.order.send)(SyncStep::Import(Box::new(prepared))) {
                    self.progress.files.cancel.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
        self.rest.probes.extend(out.probes);
        if all {
            self.progress.files.done.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Whether `c` can turn out to be a photo of the folder whose file was moved ([`super::match_moved`]).
    fn may_be_moved(&self, c: &ImportCandidate, probes: &HashMap<String, ProbeInfo>) -> bool {
        probes.get(&c.path).and_then(|i| i.content_hash.as_deref()).is_some_and(|h| self.contents.contains(base_hash(h)))
            || size_key(c.file_size, c.width, c.height).is_some_and(|k| self.sizes.contains(&k))
    }
}

/// Whether the supported file `file` is a raw, by its name (no image format): all the ranking of shared sidecars
/// asks before the file is read.
fn kind_by_name(file: &str) -> MediaKind {
    let image = Path::new(file).extension().and_then(|e| e.to_str()).and_then(lightcraft_codecs::Format::from_extension);
    if image.is_some() { MediaKind::Image } else { MediaKind::Raw }
}
