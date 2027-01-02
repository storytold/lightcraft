//! Synchronize Folder: bring a folder of the library up to date with what is on disk, as
//! Lightroom Classic's Synchronize Folder does.
//!
//! A [scan](scan_with) compares the folder (and the folders inside it) with the library and finds
//! three kinds of change, touching nothing:
//!
//! - **new** files: supported files the library doesn't have, by path or by content (the import
//!   scan's duplicate rules, [`crate::import::scan_with`]);
//! - **missing** photos: library photos in the folder whose file is gone (the Missing Photos rule,
//!   [`lightcraft_catalog::Photo::library_file`]);
//! - **metadata** updates: photos whose XMP sidecar file was saved after the photo came into the
//!   library or was last edited here, and says something the library doesn't (rating, flag,
//!   label, metadata, capture time or develop settings). Reading one makes the sidecar win, as
//!   Read Metadata from File does. Embedded XMP in a raw is not a sidecar and is not looked at.
//!
//! [`synchronize`] then imports the new files (in place), relinks the moved photos, moves the
//! missing photos to Recently Deleted and reads the metadata updates — each only when chosen — as
//! one undo step. It runs in halves ([`SyncJob`]) so that, in the app, every file it reads is
//! read on a worker thread and only the catalog changes happen on the UI thread — with what every
//! command does after them there: the library's durable save and, with XMP auto-write on, the
//! sidecars of the photos whose metadata was read.
//!
//! The scan runs without the session ([`SyncInput`] + [`scan_with`]), so the app can run it on a
//! worker thread: a folder on a sleeping network share must never stall a frame.
//!
//! Limits of telling an update from a sidecar that is merely older:
//! - a sidecar the library itself wrote (auto-write on) agrees with it and is never an update;
//! - the library records when a photo came in and when its develop settings last changed, not
//!   when its rating, flag, label or metadata did: a sidecar another app saved, followed by such
//!   a change made here (with auto-write off), is listed as an update, and reading it puts the
//!   older value back. Reading updates is therefore never the default;
//! - times are compared as the clock the session runs with; headless sessions (CLI, MCP) start
//!   with a fixed clock, so their own times say little;
//! - a sidecar is found as Read Metadata from File finds it, including the other naming
//!   scheme's file (`IMG_1.xmp` for `IMG_1.JPG` beside `IMG_1.CR3`).
//!
//! The walk for new files stops at the import's limits on depth and entries (logged), or when the
//! scan is cancelled.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lightcraft_catalog::{Catalog, Filter, Op, Photo, PhotoId, Sort, Source};
use serde::{Deserialize, Serialize};

use crate::import::{ImportCandidate, ImportMode, ImportOptions, ScanInput, ScanProgress};
use crate::media::ProbeInfo;
use crate::sidecar::{SidecarLookup, SidecarNaming};
use crate::{EngineError, Result, Session};

/// How much to check at a path already in the library. Both modes can probe new
/// files for duplicate detection, relinking and unreadable files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    #[default]
    Full,
    Fast,
}

/// The largest XMP sidecar read when looking for metadata updates; a bigger one is skipped.
const MAX_SIDECAR_BYTES: u64 = 16 * 1024 * 1024;

/// Reuse a scan's frame probe only while the file's size and modification time still match.
#[derive(Clone, Debug, Default)]
pub(crate) struct FrameProbes {
    frames: Arc<Mutex<HashMap<String, (FileStamp, ProbeInfo)>>>,
    held: Arc<Mutex<HashMap<PhotoId, HeldCrop>>>,
}

#[derive(Clone, Debug)]
struct HeldCrop {
    path: String,
    source: Option<FileStamp>,
    crop: serde_json::Value,
}

/// A file's size and modification time, as the worker saw them before it probed the file. A held crop
/// is acknowledged for that state of the file, whatever the file is by the time the step is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
}

impl FileStamp {
    pub(crate) fn read(path: &str) -> Option<Self> {
        Self::of(&std::fs::metadata(path).ok()?).ok()
    }

    pub(crate) fn of(meta: &std::fs::Metadata) -> std::io::Result<Self> {
        Ok(Self { len: meta.len(), modified: meta.modified()? })
    }
}

impl FrameProbes {
    fn acknowledged(&self, id: PhotoId, path: &str, crop: &serde_json::Value) -> bool {
        let source = FileStamp::read(path);
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .is_some_and(|held| held.path == path && held.source == source && &held.crop == crop)
    }

    /// Remember that `crop` of photo `id` was held with its file as `source` (a stamp taken on the worker, before the
    /// file's frame was probed). Without a stamp nothing says which file was checked, so the crop stays unacknowledged.
    fn acknowledge(&self, id: PhotoId, path: String, source: Option<FileStamp>, crop: serde_json::Value) {
        let Some(source) = source else { return };
        let mut held = self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        held.insert(id, HeldCrop { path, source: Some(source), crop });
    }

    fn probe(&self, probe: Option<crate::media::FileProbe>) -> Option<crate::media::FileProbe> {
        let probe = probe?;
        let cache = self.clone();
        Some(Arc::new(move |path| {
            let stamp = FileStamp::read(path);
            if let Some(stamp) = &stamp
                && let Some((saved, info)) = cache.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(path)
                && saved == stamp
            {
                return Ok(info.clone());
            }
            let info = probe(path)?;
            if let Some(stamp) = stamp
                && FileStamp::read(path).as_ref() == Some(&stamp)
                && info.stored_frame().is_some()
            {
                let mut frames = cache.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                // Keep geometry only, even when a custom host supplied its full import probe.
                // Entries belong to catalogued sources and are dropped on a library switch.
                let geometry = ProbeInfo { width: info.width, height: info.height, frame_orientation: info.frame_orientation, ..Default::default() };
                frames.insert(path.to_string(), (stamp, geometry));
            }
            Ok(info)
        }))
    }
}

/// How far a scan is: the folders and files listed so far (the walk, which comes first and on a
/// network share can take minutes), the folder's files probed ([`ScanProgress`], whose `cancel`
/// stops the whole scan, walk included) and the library's photos checked.
#[derive(Default)]
pub struct SyncProgress {
    pub files: ScanProgress,
    pub checked: std::sync::atomic::AtomicUsize,
    pub to_check: std::sync::atomic::AtomicUsize,
    /// Folders and files (photos or not) the walk has listed.
    pub folders_listed: std::sync::atomic::AtomicUsize,
    pub files_listed: std::sync::atomic::AtomicUsize,
    /// The walk is over (or there was nothing to walk).
    pub listed: std::sync::atomic::AtomicBool,
}

impl SyncProgress {
    /// (done, of how many), both halves together.
    pub fn counts(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let done = self.files.done.load(Relaxed).saturating_add(self.checked.load(Relaxed));
        (done, self.files.total.load(Relaxed).saturating_add(self.to_check.load(Relaxed)))
    }

    /// While a scan lists the folder (before any file can be checked): the folders and files
    /// listed so far. `None` once the listing is over.
    pub fn listing(&self) -> Option<(usize, usize)> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        // (Acquire pairs with the Release store of `listed`: once the listing is seen to be
        // over, so is what was stored before it, and the counts that follow are the final ones)
        (!self.listed.load(Acquire)).then(|| (self.folders_listed.load(Relaxed), self.files_listed.load(Relaxed)))
    }
}

/// What a scan of a folder needs, taken from the session so it can run on a worker thread.
pub struct SyncInput {
    folder: String,
    /// Which scan it is, in the order they began ([`FolderScans`]).
    number: u64,
    scan: ScanInput,
    /// The library's photos in the folder.
    ids: Vec<PhotoId>,
    /// How the library names sidecars; how each photo's is named is worked out by the scan (a
    /// pass over the library, which the session's thread does not wait for).
    naming: SidecarNaming,
    /// How the library reads face regions that don't say how the photo was turned.
    region_frame: lightcraft_meta::RegionFrame,
    /// The library as it is now (the one the scan looks files up in): for those photos, their
    /// sidecars' names and the colour label names a sidecar may use.
    labels: Arc<Catalog>,
    /// The session's file probe lets sidecars use the file's orientation for crops and saved Upright.
    probe: Option<crate::media::FileProbe>,
    frames: FrameProbes,
    /// The library's imported profiles, which a sidecar's settings are read in as Read Metadata from File reads them
    /// ([`crate::sidecar::merge_into`]).
    luts: Arc<[crate::cmd::lut_profiles::LutProfile]>,
    /// [`Session::detector_region_edits`] of the folder's photos when the scan began.
    detector_edits: HashMap<PhotoId, u64>,
    /// Probe every unknown file, or only candidates for a missing photo's file.
    look_for_new: bool,
}

/// What changed in a folder since it came into the library.
#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderChanges {
    /// The folder, as asked for.
    pub path: String,
    pub mode: SyncMode,
    /// In Fast mode, originals with a sidecar in the listing. This does not
    /// imply the sidecar is newer, readable or different from the library.
    pub sidecars: usize,
    /// Files to import.
    pub new: Vec<ImportCandidate>,
    /// Files whose content the library already has (under another path).
    pub duplicates: usize,
    /// Supported files that couldn't be read.
    pub unreadable: Vec<ImportCandidate>,
    /// Photos whose file is gone.
    pub missing: Vec<FolderPhoto>,
    /// Originals present at their catalog path with a different byte length.
    pub changed: Vec<FolderPhoto>,
    /// Photos whose sidecar has news.
    pub metadata: Vec<FolderPhoto>,
    /// Photos whose file was renamed or moved within the folder (found by its content).
    pub moved: Vec<FolderMoved>,
    /// The folder itself is not there (moved or renamed whole, or on a disk that isn't
    /// connected): nothing else is reported, rather than every photo as missing.
    pub offline: bool,
    /// The probes of the new files, kept for the import that follows.
    #[serde(skip)]
    probes: HashMap<String, ProbeInfo>,
    #[serde(skip)]
    frames: FrameProbes,
    /// The folder's photos as the scan saw them: the scan is current while they are the same
    /// records (any change to one replaces it in the catalog).
    ///
    /// What the app fills in by itself is left out of that comparison ([`same_for_sync`]), so background work such as
    /// detection keeps the scan current; but a change to detector-made regions through an undo step (a user's resize or removal, Detect Faces, an undo or a redo) does not:
    /// `detector_edits` is [`Session::detector_region_edits`] of the scanned photos when the scan began, and the
    /// scan is current only while they are still that (edits to other photos don't matter).
    #[serde(skip)]
    seen: Vec<Arc<Photo>>,
    #[serde(skip)]
    detector_edits: HashMap<PhotoId, u64>,
    /// The imported profiles the scan read the sidecars in ([`SyncInput`]'s): whether a sidecar has news depends on
    /// them (a profile it names, made for another camera or not there yet), so the scan is current only while the
    /// library's profiles are still these.
    #[serde(skip)]
    luts: Arc<[crate::cmd::lut_profiles::LutProfile]>,
    /// [`SyncInput`]'s number.
    #[serde(skip)]
    number: u64,
    /// See [`FolderChanges::asked_with`].
    #[serde(skip)]
    asked_with: Option<PhotosAsked>,
}

/// Photos as they were when a synchronize was asked for, with their [`Session::detector_region_edits`]: one that is
/// different by the time its sidecar would be taken was edited meanwhile, and one that is not among them joined the
/// folder since: neither has its sidecar taken.
#[derive(Clone, Debug, Default)]
pub struct PhotosAsked(HashMap<PhotoId, (Arc<Photo>, u64)>);

/// The folder scans of a session. Several can run at once, and one can end after another that began later.
#[derive(Default)]
pub(crate) struct FolderScans {
    begun: u64,
    /// The number of the last one kept ([`Session::keep_folder_changes`]).
    kept: u64,
    /// The number of the newest one that ended, by folder.
    ended: HashMap<String, u64>,
}

/// A photo of the folder and its file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderPhoto {
    pub id: u64,
    pub path: String,
}

/// A photo whose file is now somewhere else in the folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderMoved {
    pub id: u64,
    pub from: String,
    pub to: String,
}

/// What [`synchronize`] does with the changes found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncChoice {
    pub import_new: bool,
    pub relink_moved: bool,
    pub remove_missing: bool,
    pub read_metadata: bool,
}

impl Default for SyncChoice {
    /// Lightroom Classic's defaults: import the new files, leave the rest to be looked at; and
    /// photos whose file moved follow it (nothing is lost, and undo puts them back).
    fn default() -> Self {
        SyncChoice { import_new: true, relink_moved: true, remove_missing: false, read_metadata: false }
    }
}

/// What [`synchronize`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub imported: usize,
    pub relinked: usize,
    pub removed: usize,
    pub read: usize,
    /// (path or photo, why) for what couldn't be done.
    pub failed: Vec<(String, String)>,
    /// What sidecars said that couldn't be carried over in full (as for import).
    pub warnings: Vec<crate::import::ImportWarning>,
    /// Another library was opened before the end: what was left of the work was dropped.
    pub library_changed: bool,
    /// Photos whose sidecar was read and that kept their own profile (the one it names is made for another camera).
    /// Counted here too because a step that can't be saved returns an error instead of a command's result.
    pub kept_own_profile: usize,
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

impl SyncInput {
    /// The scan of folder `path`: a folder the library holds photos in (or one made through
    /// LightCraft, which may still be empty), not the startup disk. A
    /// whole disk or share, or a folder that holds disks (`/Volumes`, `/mnt`…), only with `disk`
    /// (as for Remove Disk from Library: its missing photos can be a whole disk's).
    pub fn new(s: &mut Session, path: &str, disk: bool) -> Result<SyncInput> {
        let path = path.trim();
        if path.is_empty() {
            return Err(invalid("missing `path`"));
        }
        if lightcraft_catalog::folders::is_startup_disk(path) {
            return Err(invalid("choose a folder, not the whole startup disk"));
        }
        let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
        let ids = s.catalog.query(&f, &Sort::default());
        if ids.is_empty() && !s.catalog.holds_made_folder(path) {
            return Err(invalid(format!("{path}: no photo in the library was imported from it")));
        }
        // (a folder made through LightCraft above the mounts, empty, has no photo to show its disks)
        if !disk
            && (lightcraft_catalog::folders::is_disk_root(path)
                || lightcraft_catalog::folders::holds_disks(path)
                || crate::cmd::library::covers_other_disks(s, path, &ids))
        {
            return Err(invalid(format!("{path} is a whole disk or holds disks: pass `disk: true` to synchronize it")));
        }
        let (scan, _) = ScanInput::new(s, &[path.to_string()]);
        let labels = scan.library();
        let frames = s.sync_frames.clone();
        let probe = frames.probe(s.media.frame_probe.clone().or_else(|| s.media.file_probe.clone()));
        let detector_edits = ids.iter().filter_map(|id| s.detector_region_edits.get(id).map(|n| (*id, *n))).collect();
        let luts = s.lut_profiles.clone().into();
        s.folder_scans.begun += 1;
        let number = s.folder_scans.begun;
        Ok(SyncInput {
            folder: path.to_string(),
            number,
            scan,
            ids,
            naming: s.xmp.naming,
            region_frame: s.xmp.region_frame,
            labels,
            luts,
            detector_edits,
            probe,
            frames,
            look_for_new: true,
        })
    }

    /// Limit new-file probes to possible matches for missing photos. `new`, `duplicates` and
    /// `unreadable` will be incomplete.
    #[must_use]
    pub fn for_missing(mut self) -> SyncInput {
        self.look_for_new = false;
        self
    }

    /// The folder, as asked for.
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The probes of earlier scans this input took from the session ([`SyncInput::new`]), to hand back
    /// when the scan never ran (its worker thread couldn't start), as [`ScanInput::take_probes`] does.
    pub fn take_probes(&mut self) -> HashMap<String, ProbeInfo> {
        self.scan.take_probes()
    }
}

/// Find what changed in the folder (see the module docs). Reads the disk, never the session.
///
/// When looking for new files, the scan probes them alongside the checks of the library's photos.
/// A scan for missing photos checks the library's photos first to narrow the search for moved files.
/// Stops early when `progress.files.cancel` is set.
pub fn scan_with(input: SyncInput, progress: &SyncProgress) -> FolderChanges {
    scan_with_mode(input, progress, SyncMode::Full)
}

/// Like [`scan_with`], with an explicit choice of checks for known photos.
pub fn scan_with_mode(input: SyncInput, progress: &SyncProgress, mode: SyncMode) -> FolderChanges {
    let SyncInput { folder, number, scan, ids, naming, region_frame, labels, luts, detector_edits, probe, frames, look_for_new } = input;
    let seen: Vec<Arc<Photo>> = ids.iter().filter_map(|id| labels.photo(*id)).map(Arc::clone).collect();
    if !cfg!(target_arch = "wasm32") && !Path::new(&folder).is_dir() {
        progress.listed.store(true, std::sync::atomic::Ordering::Release);
        return FolderChanges { path: folder, number, mode, seen, detector_edits, luts, offline: true, ..Default::default() };
    }
    // (how each photo's sidecar is named: a pass over the library, made here and not while the
    // session waits, and not at all for a folder that is not there)
    let namings = crate::sidecar::lookups_in(&labels, naming, region_frame, &ids);
    let photos: Vec<(Arc<Photo>, SidecarLookup)> =
        ids.iter().zip(namings).filter_map(|(id, naming)| labels.photo(*id).map(|p| (Arc::clone(p), naming))).collect();
    // The folder is walked once, and its listing answers for the library's photos in it: on a
    // network share that is one request for a folder's names where it was several for each
    // photo. Then both halves wait on the disk at once: the new files are probed (on their own
    // threads) beside the checks of the photos, which ask the disk only what the listing can't say.
    // (how many photos there are to check is known before the walk; while the walk runs, the
    // folders and files it listed tell how far it is)
    progress.to_check.store(photos.len(), std::sync::atomic::Ordering::Relaxed);
    let mut listing = Listing { mode, ..Default::default() };
    let known = (mode == SyncMode::Fast).then(|| seen.iter().filter_map(|p| p.library_file().map(Path::new)).collect());
    let (files, _) = crate::import::expand_noting(
        std::slice::from_ref(&folder),
        scan.skip(),
        crate::walk::Limits::default(),
        Some(&mut |dir, names, complete, _| {
            use std::sync::atomic::Ordering::Relaxed;
            progress.folders_listed.fetch_add(1, Relaxed);
            let files = names.iter().filter(|(_, kind)| matches!(kind, crate::walk::EntryKind::File(_))).count();
            progress.files_listed.fetch_add(files, Relaxed);
            listing.note(dir, names, complete, || progress.files.cancel.load(Relaxed))
        }),
        known.as_ref(),
    );
    drop(known);
    progress.listed.store(true, std::sync::atomic::Ordering::Release);
    // ✕ during the listing: its result is not used, so nothing more is asked of the disk (the files' cached probes
    // would each be checked against the file, a round trip per file on a network share)
    if progress.files.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return FolderChanges { path: folder, number, mode, seen, detector_edits, luts, ..Default::default() };
    }
    let check = || check_photos(&photos, (&labels, &luts), &listing, probe.as_ref(), &frames, progress);
    let (out, checks) = if look_for_new {
        // (no threads on the web: one after the other there)
        #[cfg(target_arch = "wasm32")]
        {
            (crate::import::scan_files(scan, files, &progress.files), check())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::scope(|sc| {
                let checks = sc.spawn(check);
                let out = crate::import::scan_files(scan, files, &progress.files);
                // (a check that panicked counts as nothing found; the scan still reports the rest)
                (out, checks.join().unwrap_or_default())
            })
        }
    } else {
        #[cfg(target_arch = "wasm32")]
        let checks = check();
        // (a check that panicked counts as nothing found here too)
        #[cfg(not(target_arch = "wasm32"))]
        let checks = std::thread::scope(|sc| sc.spawn(check).join().unwrap_or_default());
        let files = same_size_as_missing(files, &photos, &checks, &listing, &progress.files.cancel);
        (crate::import::scan_files(scan, files, &progress.files), checks)
    };
    log::debug!(
        "synchronize: {} folders listed; the disk was asked {} times about the library's photos",
        listing.folders.len(),
        listing.asked.load(std::sync::atomic::Ordering::Relaxed)
    );
    let mut changes = FolderChanges { path: folder, number, mode, seen, detector_edits, luts: luts.clone(), frames, ..Default::default() };
    for ((p, _), (check, replaced)) in photos.iter().zip(checks) {
        let Some(file) = p.library_file() else { continue };
        let found = FolderPhoto { id: p.id.0, path: file.to_string() };
        if replaced {
            changes.changed.push(found.clone());
        }
        match check {
            Check::Missing => changes.missing.push(found),
            Check::News => changes.metadata.push(found),
            Check::Sidecar => changes.sidecars += 1,
            Check::Nothing => {}
        }
    }
    let moved_from = match_moved(&changes.missing, &out.candidates, &out.probes, &labels);
    for c in out.candidates {
        if moved_from.values().any(|to| *to == c.path) {
            continue;
        }
        match (c.duplicate.as_deref(), &c.error) {
            (Some("path"), _) => {}
            (Some(_), _) => changes.duplicates += 1,
            // (a deleted photo's file, as the library has it: not new)
            (None, None) if c.restore_refused.is_some() => {}
            (None, Some(_)) => changes.unreadable.push(c),
            // (a file only looked at in Local is not in the library yet: it is new)
            (None, None) => changes.new.push(ImportCandidate { existing: None, local: false, ..c }),
        }
    }
    let missing = std::mem::take(&mut changes.missing);
    for m in missing {
        match moved_from.get(&m.path) {
            Some(to) => changes.moved.push(FolderMoved { id: m.id, from: m.path, to: to.clone() }),
            None => changes.missing.push(m),
        }
    }
    changes.probes = out.probes;
    changes
}

/// A missing photo with a hash but no recorded size can match any size. A photo with neither
/// cannot match a move. Present photos' files are skipped before checking any sizes.
fn same_size_as_missing(
    files: Vec<String>,
    photos: &[(Arc<Photo>, SidecarLookup)],
    checks: &[(Check, bool)],
    listing: &Listing,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<String> {
    use std::collections::HashSet;
    use std::sync::atomic::Ordering::Relaxed;

    let missing = || photos.iter().zip(checks).filter(|(_, (check, _))| *check == Check::Missing).map(|((p, _), _)| p);
    // Compare as paths, as `library_files` does for equivalent separator spellings.
    let known: HashSet<&Path> = photos
        .iter()
        .zip(checks)
        .filter(|(_, (check, _))| *check != Check::Missing)
        .filter_map(|((p, _), _)| p.library_file())
        .map(Path::new)
        .collect();
    let files = files.into_iter().take_while(|_| !cancel.load(Relaxed)).filter(|f| !known.contains(Path::new(f)));
    if missing().any(|p| p.file_size == 0 && p.content_hash.is_some()) {
        return files.collect();
    }
    let sizes: HashSet<u64> = missing().map(|p| p.file_size).filter(|n| *n > 0).collect();
    if sizes.is_empty() {
        return Vec::new();
    }
    files
        .filter(|f| {
            let path = Path::new(f);
            match listing.kind(path) {
                Some(Some(crate::walk::EntryKind::File(Some(size)))) => sizes.contains(&size),
                _ => std::fs::metadata(path).is_ok_and(|m| sizes.contains(&m.len())),
            }
        })
        .collect()
}

/// Whether a photo is the same as far as synchronizing goes: its file, its place in the library
/// and what a sidecar is compared with. What the app fills in by itself, without an undo step, is
/// ignored, so background work neither makes a scan stale nor counts as an edit: detector-made
/// regions (unnamed, marked as detector output), the focus point ([`crate::focus_scan`]) and what a
/// lens lookup adds ([`crate::cmd::lens_refresh`]: a lens name where there was none, and Lens
/// Corrections turned on with the first profile it finds; a user's develop edit also sets `edited`,
/// which is compared). A change to detector regions that went through the undo history is caught by
/// [`Session::detector_region_edits`] instead, not here.
fn same_for_sync(a: &Arc<Photo>, b: &Arc<Photo>) -> bool {
    if Arc::ptr_eq(a, b) {
        return true;
    }
    let unnamed_lens = a.meta.lens.trim().is_empty();
    let meta = |p: &Photo| {
        let mut meta = p.meta.clone();
        meta.regions.retain(|r| !crate::cmd::face_detect::detector_made(r));
        meta.focus = None;
        if unnamed_lens {
            meta.lens.clear();
        }
        meta
    };
    let found_profile = a.embedded_lens.is_none() && b.embedded_lens.is_some() && !a.develop.optics.lens_profile;
    let same_develop = || {
        a.develop == b.develop
            || found_profile && {
                let mut d = (*b.develop).clone();
                d.optics.lens_profile = false;
                d == *a.develop
            }
    };
    (&a.source, a.deleted, a.local, a.copy_of, &a.content_hash, a.file_size, a.rating, a.flag, a.label, &a.captured, &a.edited)
        == (&b.source, b.deleted, b.local, b.copy_of, &b.content_hash, b.file_size, b.rating, b.flag, b.label, &b.captured, &b.edited)
        && same_develop()
        && meta(a) == meta(b)
}

/// The content a hash stands for: a Duplicate's own hash is the original's plus `:dup<id>`.
fn base_hash(h: &str) -> &str {
    h.split(':').next().unwrap_or(h)
}

/// Missing photos' files found elsewhere in the folder (old path → new path): the file was
/// renamed or moved, and the photo (with its edits) follows it rather than going missing.
///
/// By content first: each missing file's hash claims one file with that content (two missing
/// files with the same content claim two). A photo with no hash on record (taken over from a
/// Lightroom catalog) is matched by file size and dimensions, and only when exactly one missing
/// file and exactly one unclaimed file of the folder agree on them.
fn match_moved(
    missing: &[FolderPhoto],
    candidates: &[ImportCandidate],
    probes: &HashMap<String, ProbeInfo>,
    labels: &Catalog,
) -> HashMap<String, String> {
    // distinct missing files (a photo's virtual copies share its file), with what is known of them
    let mut files: Vec<(&str, Option<&Photo>)> = Vec::new();
    let mut seen_paths: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for m in missing {
        if seen_paths.insert(m.path.as_str()) {
            files.push((m.path.as_str(), labels.photo(PhotoId(m.id)).map(|p| &**p)));
        }
    }
    let mut by_hash: HashMap<&str, std::collections::VecDeque<&str>> = HashMap::new();
    for (path, p) in &files {
        if let Some(h) = p.and_then(|p| p.content_hash.as_deref()) {
            by_hash.entry(base_hash(h)).or_default().push_back(path);
        }
    }
    let usable = |c: &&ImportCandidate| c.error.is_none() && c.duplicate.as_deref() != Some("path") && !c.local;
    let mut moved: HashMap<String, String> = HashMap::new();
    for c in candidates.iter().filter(usable) {
        let hash = probes.get(&c.path).and_then(|i| i.content_hash.as_deref());
        if let Some(from) = hash.and_then(|h| by_hash.get_mut(base_hash(h))).and_then(std::collections::VecDeque::pop_front) {
            moved.insert(from.to_string(), c.path.clone());
        }
    }
    let key = |size: u64, w: u32, h: u32| (size > 0 && w > 0 && h > 0).then_some((size, w, h));
    let mut hashless: HashMap<(u64, u32, u32), Vec<&str>> = HashMap::new();
    for (path, p) in &files {
        if let Some(p) = p.filter(|p| p.content_hash.is_none())
            && let Some(k) = key(p.file_size, p.width, p.height)
        {
            hashless.entry(k).or_default().push(path);
        }
    }
    let mut found: HashMap<(u64, u32, u32), Vec<&str>> = HashMap::new();
    let taken: std::collections::HashSet<&str> = moved.values().map(String::as_str).collect();
    for c in candidates.iter().filter(usable).filter(|c| !taken.contains(c.path.as_str())) {
        if let Some(k) = key(c.file_size, c.width, c.height) {
            found.entry(k).or_default().push(c.path.as_str());
        }
    }
    for (k, from) in hashless {
        if let ([from], Some([to])) = (from.as_slice(), found.get(&k).map(Vec::as_slice)) {
            moved.insert(from.to_string(), to.to_string());
        }
    }
    moved
}

/// What checking one photo of the folder found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Check {
    #[default]
    Nothing,
    Missing,
    News,
    Sidecar,
}

/// The listings of the folders a scan walked: what is in each, by name. It answers "is this file
/// there" for the library's photos and their sidecars without asking the disk, which on a
/// network share is a round trip for every name (and a photo without a sidecar took five).
///
/// It answers only what holds on any file system. A name is there when the folder lists exactly
/// that name ([`asks_the_disk`] aside). It is not there when the folder was listed to its end,
/// every name in the folder is ASCII, the name asked about is plain ASCII ([`plain_name`]), and
/// no name in the folder is that name in another case. Anything else is not answered, and the
/// disk is asked as before: a name that differs in case only, a link, a folder that was not
/// walked or not to its end, and every name that is not listed in a folder that holds a name
/// outside ASCII. (File systems hold names outside ASCII equal in more ways than can be listed
/// here: by case, where the capital sharp s is `SS`; by how accents are written; and some pass
/// over marks altogether.)
///
/// Where the listing and a look-up would differ, the listing is the folder as the scan saw it:
/// a file it lists is there though it could not be opened by its path (a folder that may be
/// listed but not searched, a path longer than the system takes), and a share that drops after
/// the walk does not turn every photo the listing answers for into a missing one.
#[derive(Default)]
pub(crate) struct Listing {
    mode: SyncMode,
    folders: HashMap<PathBuf, Listed>,
    /// How often the disk was asked after all (for the tests, and the log).
    pub(crate) asked: std::sync::atomic::AtomicUsize,
}

/// One folder's listing.
struct Listed {
    /// name → what it is.
    names: HashMap<String, crate::walk::EntryKind>,
    /// The names, lower-cased (only kept for a folder whose names are all ASCII): what a plain
    /// name asked about could be in another case.
    lower: std::collections::HashSet<String>,
    /// Every entry was read, and every name is ASCII: a plain name that is not listed, in any
    /// case, is not there.
    sure: bool,
}

/// Whether the disk is asked about `name` whatever the listing holds: a name Windows takes for
/// a device (`NUL`, `aux.jpg`: there in every folder, or not openable where it is listed).
pub(crate) fn asks_the_disk(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_lowercase();
    // (`COM` and `LPT` with any one digit, the superscript ones Windows also takes among them)
    let numbered = ["com", "lpt"].iter().any(|port| {
        let mut rest = stem.strip_prefix(port).unwrap_or_default().chars();
        matches!((rest.next(), rest.next()), (Some(d), None) if d.is_ascii_digit() || ['\u{b9}', '\u{b2}', '\u{b3}'].contains(&d))
    });
    numbered || ["con", "prn", "aux", "nul", "conin$", "conout$", "clock$"].contains(&stem.as_str())
}

/// Whether `name` can only be found under itself in some case: ASCII, and nothing in it that a
/// file system resolves another way (a short name with `~`, a stream after `:`, dots or spaces
/// at its end, which Windows drops).
pub(crate) fn plain_name(name: &str) -> bool {
    name.is_ascii() && !name.contains(['~', ':']) && !name.ends_with(['.', ' ']) && !name.is_empty()
}

impl Listing {
    /// Take the listing of `folder` from the walk ([`crate::walk::files_in_noting`]).
    /// Return false on cancellation so the walk stops before the next folder.
    fn note(
        &mut self,
        folder: &Path,
        entries: Vec<(std::ffi::OsString, crate::walk::EntryKind)>,
        complete: bool,
        mut cancelled: impl FnMut() -> bool,
    ) -> bool {
        let mut sure = complete;
        let mut names = HashMap::with_capacity(entries.len());
        let mut lower = std::collections::HashSet::new();
        for (name, kind) in entries {
            if cancelled() {
                return false;
            }
            match name.into_string() {
                Ok(name) => {
                    sure &= name.is_ascii();
                    lower.insert(name.to_ascii_lowercase());
                    // Linux directory entries have no length. Capture it while this folder is still online,
                    // and reuse any size the walk already read for the platform's hidden-file check.
                    let kind = match kind {
                        crate::walk::EntryKind::File(None) if crate::import::is_supported(Path::new(&name)) && !asks_the_disk(&name) => {
                            let size = std::fs::symlink_metadata(folder.join(&name)).ok().filter(|m| m.is_file()).map(|m| m.len());
                            crate::walk::EntryKind::File(size)
                        }
                        kind => kind,
                    };
                    names.insert(name, kind);
                }
                // (a name that is no text is not one a photo's path can be compared with)
                Err(_) => sure = false,
            }
        }
        if !sure {
            lower.clear();
        }
        self.folders.insert(folder.to_path_buf(), Listed { names, lower, sure });
        !cancelled()
    }

    /// What the listing of `path`'s folder says of it: its kind when it is listed under exactly
    /// this name, `Some(None)` when it is surely not there, `None` when the listing can't say.
    fn kind(&self, path: &Path) -> Option<Option<crate::walk::EntryKind>> {
        let name = path.file_name()?.to_str()?;
        // (the path ends in that name: no `/.` or separator after it, which the disk would resolve)
        if !path.to_str()?.ends_with(name) {
            return None;
        }
        if asks_the_disk(name) {
            return None;
        }
        let folder = self.folders.get(path.parent()?)?;
        if let Some(kind) = folder.names.get(name) {
            return Some(Some(*kind));
        }
        (folder.sure && plain_name(name) && !folder.lower.contains(&name.to_ascii_lowercase())).then_some(None)
    }

    /// `Path::exists`, where the listing can say.
    pub(crate) fn exists(&self, path: &Path) -> Option<bool> {
        match self.kind(path)? {
            Some(crate::walk::EntryKind::Other) => None,
            Some(_) => Some(true),
            None => Some(false),
        }
    }

    /// `Path::is_file`, where the listing can say.
    pub(crate) fn is_file(&self, path: &Path) -> Option<bool> {
        match self.kind(path)? {
            Some(crate::walk::EntryKind::Other) => None,
            Some(kind) => Some(matches!(kind, crate::walk::EntryKind::File(_))),
            None => Some(false),
        }
    }

    fn size_changed(&self, path: &Path, recorded: u64) -> bool {
        use crate::walk::EntryKind;
        let known = match self.kind(path) {
            Some(Some(EntryKind::File(Some(size)))) => Some(size != recorded),
            Some(None | Some(EntryKind::Folder)) => Some(false),
            _ => None,
        };
        self.or_ask(known, || std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() != recorded))
    }

    /// The listing's answer, or the disk's where it has none.
    fn or_ask(&self, answer: Option<bool>, ask: impl FnOnce() -> bool) -> bool {
        answer.unwrap_or_else(|| {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ask()
        })
    }
}

fn check_photo(
    p: &Photo,
    naming: SidecarLookup,
    library: Library<'_>,
    listing: &Listing,
    probe: Option<&crate::media::FileProbe>,
    frames: &FrameProbes,
) -> Check {
    let Some(path) = p.library_file() else { return Check::Nothing };
    let file = Path::new(path);
    if !listing.or_ask(listing.exists(file), || file.exists()) {
        Check::Missing
    } else if p.copy_of.is_some() {
        Check::Nothing
    } else if listing.mode == SyncMode::Fast {
        // Unlike the original, a sidecar absent from an incomplete listing
        // can safely wait for a Full scan.
        if naming.candidates(path).any(|c| listing.is_file(&c) == Some(true)) { Check::Sidecar } else { Check::Nothing }
    } else if sidecar_has_news(library, p, naming, listing, probe, frames) {
        Check::News
    } else {
        Check::Nothing
    }
}

/// [`check_photo`] for each photo, in order, on several threads (each file is a wait on the
/// disk, not work for the CPU). Photos not reached before a cancel count as nothing found.
fn check_photos(
    photos: &[(Arc<Photo>, SidecarLookup)],
    library: Library<'_>,
    listing: &Listing,
    probe: Option<&crate::media::FileProbe>,
    frames: &FrameProbes,
    progress: &SyncProgress,
) -> Vec<(Check, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    progress.to_check.store(photos.len(), Relaxed);
    let cancel = &progress.files.cancel;
    let check = |p: &Photo, naming: SidecarLookup| {
        let c = check_photo(p, naming, library, listing, probe, frames);
        let replaced = listing.mode == SyncMode::Full
            && c != Check::Missing
            && p.copy_of.is_none()
            && p.file_size > 0
            && p.library_file().is_some_and(|path| listing.size_changed(Path::new(path), p.file_size));
        progress.checked.fetch_add(1, Relaxed);
        (c, replaced)
    };
    if cfg!(target_arch = "wasm32") {
        return vec![(Check::Nothing, false); photos.len()];
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = crate::import::workers(photos.len());
        if n > 1 {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let found = std::sync::Mutex::new(vec![(Check::Nothing, false); photos.len()]);
            std::thread::scope(|sc| {
                for _ in 0..n {
                    sc.spawn(|| {
                        while !cancel.load(Relaxed) {
                            let i = next.fetch_add(1, Relaxed);
                            let Some((p, naming)) = photos.get(i) else { break };
                            let c = check(p, *naming);
                            if let Some(slot) = found.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(i) {
                                *slot = c;
                            }
                        }
                    });
                }
            });
            return found.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
    photos.iter().map(|(p, naming)| if cancel.load(Relaxed) { (Check::Nothing, false) } else { check(p, *naming) }).collect()
}

/// [`scan_with`] on the calling thread.
pub fn scan(s: &mut Session, path: &str, disk: bool) -> Result<FolderChanges> {
    scan_with(SyncInput::new(s, path, disk)?, &SyncProgress::default()).there()
}

impl FolderChanges {
    /// These changes, or an error when the folder was not there to be scanned.
    pub fn there(self) -> Result<FolderChanges> {
        if self.offline { Err(not_there(&self.path)) } else { Ok(self) }
    }

    /// The folder's photos as they were when the scan began.
    pub fn photos(&self) -> PhotosAsked {
        PhotosAsked(self.seen.iter().map(|p| (p.id, (Arc::clone(p), self.detector_edits.get(&p.id).copied().unwrap_or(0)))).collect())
    }

    /// For a synchronize that had to scan more than once: its `photos` when the first scan began. An edit made since
    /// then is kept, and a photo that joined the folder since keeps what it has.
    #[must_use]
    pub fn asked_with(self, photos: PhotosAsked) -> FolderChanges {
        FolderChanges { asked_with: Some(photos), ..self }
    }
}

fn not_there(path: &str) -> EngineError {
    invalid(format!("{path} is not there (moved, renamed, or on a disk that isn't connected)"))
}

impl Session {
    /// Keep what a scan found for [`Session::take_folder_changes`]. A scan that ends after one that began later doesn't
    /// take its place: of the same folder it is out of date, which is an error; of another one it is only not kept.
    pub fn keep_folder_changes(&mut self, changes: FolderChanges) -> Result<()> {
        let folder = lightcraft_catalog::query::folder_key(&changes.path);
        let newest = self.folder_scans.ended.entry(folder).or_default();
        if *newest > changes.number {
            return Err(invalid(format!("{}: a newer scan of the folder ended before this one: scan again", changes.path)));
        }
        *newest = changes.number;
        if changes.number >= self.folder_scans.kept {
            self.folder_scans.kept = changes.number;
            self.folder_changes = Some(changes);
        }
        Ok(())
    }

    /// The last scan ([`Session::folder_changes`]) if it is of folder `path` and still current:
    /// the folder is still in the folder list (it holds photos, or was made through LightCraft and
    /// not removed from the library since), it holds the same photos, none of them changed, and the
    /// library's imported profiles (which the scan read the sidecars in) are the ones it had. What
    /// the person was shown is what gets done. Used once. (Changes elsewhere in the library don't
    /// matter.) What the app fills in by itself doesn't
    /// count, regions the background detector made among it, but any change to those regions through an undo step (a user's resize or
    /// removal, a manual Detect Faces, an undo or a redo) does, also when it came while the scan ran.
    pub fn take_folder_changes(&mut self, path: &str) -> Option<FolderChanges> {
        let c = self.folder_changes.take()?;
        if lightcraft_catalog::query::folder_key(&c.path) != lightcraft_catalog::query::folder_key(path) {
            return None;
        }
        let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
        let mut now: Vec<PhotoId> = self.catalog.query(&f, &Sort::default());
        let mut then: Vec<PhotoId> = c.seen.iter().map(|p| p.id).collect();
        now.sort();
        then.sort();
        // (the scan read the sidecars in the profiles the library had: an import or deletion since changes what is news)
        // (an empty made folder removed from the library since holds the same photos, none, but a new scan of it
        // would be refused)
        let unchanged = *c.luts == *self.lut_profiles
            && now == then
            && (!now.is_empty() || self.catalog.holds_made_folder(path))
            && c.seen.iter().all(|p| c.detector_edits.get(&p.id).copied().unwrap_or(0) == region_edits(self, p.id))
            && c.seen.iter().all(|p| self.catalog.photo(p.id).is_some_and(|q| same_for_sync(p, q)));
        unchanged.then_some(c)
    }
}

/// The library a sidecar is read in: its colour label names and its imported profiles.
type Library<'a> = (&'a Catalog, &'a [crate::cmd::lut_profiles::LutProfile]);

/// Whether `p`'s XMP sidecar file was saved after the library last had its say about the photo
/// (imported, or edited here) and says something the library doesn't.
fn sidecar_has_news(
    (labels, luts): Library<'_>,
    p: &Photo,
    naming: SidecarLookup,
    listing: &Listing,
    probe: Option<&crate::media::FileProbe>,
    frames: &FrameProbes,
) -> bool {
    let Source::File { path } = &p.source else { return false };
    // ([`crate::sidecar::find_sidecar`], each name looked up in the listing before the disk)
    // (a name the listing holds is read for its date next, and one that can't be read is passed
    // over for the next name, as a name that is no file was)
    let found = naming.candidates(path).find_map(|c| {
        let there = listing.or_ask(listing.is_file(&c), || c.is_file());
        let meta = there.then(|| std::fs::metadata(&c).ok()).flatten().filter(std::fs::Metadata::is_file)?;
        Some((c, meta))
    });
    let Some((file, meta)) = found else { return false };
    if meta.len() > MAX_SIDECAR_BYTES {
        return false;
    }
    let saved = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    let Some(saved) = saved.and_then(|s| i64::try_from(s).ok()) else { return false };
    let seen = [Some(p.imported.as_str()), p.edited.as_deref()].into_iter().flatten().filter_map(lightcraft_catalog::stacks::iso_seconds).max();
    if seen.is_some_and(|t| saved <= t) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&file) else { return false };
    let Ok(sc) = crate::sidecar::parse_sidecar_with(&text, crate::crs::Target::for_photo(p), naming.region_frame) else { return false };
    let mut sc = sc.with_file_orientation(path);
    // A held crop cannot be compared with the catalog's oriented crop. Report it as news so
    // synchronizing can say why the crop was left unverified.
    if let Some(held) = framed(&mut sc, path, probe)
        && !frames.acknowledged(p.id, path, &held)
    {
        return true;
    }
    let sc = sc.resolve_label(labels);
    let mut q = p.clone();
    // (read as Read Metadata from File reads it: the same profiles, the same camera rule; else a sidecar the read
    // changes nothing from would be news at every synchronize)
    crate::sidecar::merge_into(&mut q, &sc, luts, "");
    (q.rating, q.flag, q.label, &q.meta, &q.captured, &q.develop) != (p.rating, p.flag, p.label, &p.meta, &p.captured, &p.develop)
}

/// Act on `changes` as `choice` says, as one undo step ("Synchronize Folder"). A missing photo
/// whose file is back by now is left alone. Once the import is in, a part that fails is
/// reported in `failed` and the rest is still done (and still one step).
pub fn synchronize(s: &mut Session, changes: FolderChanges, choice: SyncChoice) -> Result<SyncReport> {
    let (work, mut commit) = SyncJob::start(s, changes, choice)?;
    let mut steps = Vec::new();
    work.run(&SyncProgress::default(), |step| {
        steps.push(step);
        true
    });
    for step in steps {
        commit.apply(s, step);
    }
    Ok(commit.finish(s))
}

/// Synchronizing in halves, so no file is touched on the UI thread: [`SyncJob::start`] takes what
/// it needs from the session (no file-system call); the [`SyncWork`] does every file read (the
/// import's probes, whether files are still where the scan found them, the sidecars) and hands
/// over [`SyncStep`]s — on a worker thread in the app; [`SyncCommit::apply`] puts each into the
/// catalog and [`SyncCommit::finish`] makes them one undo step.
pub struct SyncJob;

/// The file-system half of a synchronize (see [`SyncJob`]).
pub struct SyncWork {
    /// The import of the new files, and the files.
    import: Option<(crate::import::ImportJob, Vec<String>)>,
    /// (moved photo, the sidecars beside its file that it had read or saved)
    moved: Vec<(FolderMoved, Vec<crate::sidecar::FoundSidecar>)>,
    missing: Vec<FolderPhoto>,
    /// (photo as it was asked about, its file, sidecar naming, white balance target)
    sidecars: Vec<(Arc<Photo>, String, SidecarLookup, crate::crs::Target)>,
    /// The session's file probe, for the files' orientations ([`SyncInput`]).
    probe: Option<crate::media::FileProbe>,
    /// The session's full file probe, which hashes the file: whether its content changed.
    full_probe: Option<crate::media::FileProbe>,
}

/// A sidecar's photo whose file changed since the library read it: the file as it is now, and the packet, to
/// read it again for the photo as the reload leaves it.
pub struct SidecarReload {
    info: ProbeInfo,
    text: String,
    /// The white balance target and region frame the packet was read with.
    target: crate::crs::Target,
    region_frame: lightcraft_meta::RegionFrame,
}

impl SidecarReload {
    /// `sc` as photo `base` reads it: a reload can change how the packet's white balance is read.
    fn read_for(&self, base: &Photo, sc: crate::sidecar::SidecarData) -> Result<crate::sidecar::SidecarData> {
        let target = crate::crs::Target::for_photo(base);
        if target == self.target {
            return Ok(sc);
        }
        reparsed(&self.text, target, self.region_frame, &sc, sc.frame).map_err(EngineError::Other)
    }
}

/// Packet `text` parsed again, with the file it is from and the file orientation as `like` (an earlier read of it) has
/// them and in stored frame `frame`. (A frame is prepared once on a parsed packet: preparing can take the crop out of it.)
fn reparsed(
    text: &str,
    target: crate::crs::Target,
    region_frame: lightcraft_meta::RegionFrame,
    like: &crate::sidecar::SidecarData,
    frame: Option<crate::sidecar::StoredFrame>,
) -> std::result::Result<crate::sidecar::SidecarData, String> {
    let mut sc = crate::sidecar::parse_sidecar_with(text, target, region_frame)?;
    sc.orientation = like.orientation;
    sc.beside_file.clone_from(&like.beside_file);
    sc.other_beside.clone_from(&like.other_beside);
    if sc.needs_frame() {
        sc.prepare_frame(frame);
    }
    Ok(sc)
}

/// Look at `photo`'s file `path` as it is now, for a sidecar `sc` read from packet `text`. Only a packet that needs
/// the file's frame is probed (the probe reads and hashes the whole file). `Some` when the content changed; `sc` is
/// then in the frame that probe states.
fn changed_file(
    photo: &Photo,
    path: &str,
    sc: &mut crate::sidecar::SidecarData,
    text: String,
    (target, region_frame): (crate::crs::Target, lightcraft_meta::RegionFrame),
    probe: Option<&crate::media::FileProbe>,
) -> Option<SidecarReload> {
    if !sc.needs_frame() && sc.unframed_crop.is_none() {
        return None;
    }
    let info = probe?(path).ok().filter(|info| crate::sidecar::content_changed(photo, info))?;
    if let Some(frame) = info.stored_frame()
        && sc.frame != Some(frame)
        && let Ok(again) = reparsed(&text, target, region_frame, sc, Some(frame))
    {
        *sc = again;
    }
    Some(SidecarReload { info, text, target, region_frame })
}

/// The catalog half of a synchronize (see [`SyncJob`]).
pub struct SyncCommit {
    opts: ImportOptions,
    now: String,
    /// The library the run was readied for: steps never land in another one (File › Open
    /// Library while the work runs), whose photo ids name other photos.
    library: Arc<()>,
    /// The run's own undo steps so far, and the commit count and undo depth after the last one. They
    /// are merged only while nothing else came in between (an Undo or an edit made meanwhile
    /// stays its own step, and the run's parts stay theirs).
    own: usize,
    after_last: Option<(u64, usize)>,
    interleaved: bool,
    /// The photos whose sidecars are read, as they were when the synchronize was asked for.
    asked_with: PhotosAsked,
    /// The photos whose files changed, until their sidecars are applied.
    reloads: HashMap<PhotoId, SidecarReload>,
    report: SyncReport,
}

/// A piece of work done, for [`SyncCommit::apply`].
pub enum SyncStep {
    /// A batch of new files, readied for the catalog.
    Import(Box<crate::import::Prepared>),
    /// Moved photos whose file is still at its new place, each with the sidecars it had read or saved that are beside the
    /// file there too (one file at both places), as they were seen.
    Relink(Vec<(FolderMoved, Vec<crate::sidecar::FoundSidecar>)>),
    /// Missing photos whose file is still gone.
    Remove(Vec<FolderPhoto>),
    /// The files of sidecars to come whose content changed, sent before them.
    Reloads(Vec<(PhotoId, SidecarReload)>),
    /// Sidecars read ([`SidecarRead`]). A held crop is acknowledged for the file's stamp they carry.
    Sidecars(Vec<SidecarRead>),
}

impl SyncJob {
    /// Ready a synchronize of `changes` as `choice` says. Reads no file.
    pub fn start(s: &mut Session, changes: FolderChanges, choice: SyncChoice) -> Result<(SyncWork, SyncCommit)> {
        if changes.offline {
            return Err(not_there(&changes.path));
        }
        if changes.mode == SyncMode::Fast && choice.read_metadata {
            return Err(invalid("Reading sidecar updates requires a Full scan"));
        }
        let FolderChanges { new, missing, metadata, moved, probes, frames, asked_with, .. } = changes;
        let opts = ImportOptions { mode: ImportMode::Add, ..Default::default() };
        let import = if choice.import_new && !new.is_empty() {
            s.import_probes = probes;
            let job = crate::import::ImportJob::new(s, opts.clone())?;
            Some((job, new.into_iter().map(|c| c.path).collect()))
        } else {
            None
        };
        let now = import.as_ref().map_or_else(|| (s.clock)(), |(j, _)| j.now().to_string());
        // (given by a synchronize that had to scan again: a photo that is not in it joined the folder since the run
        // began, and how it was then is not known, so an edit made to it since can't be told)
        let since_first_scan = asked_with.is_some();
        let mut asked_with = asked_with.unwrap_or_default();
        let mut report = SyncReport::default();
        let sidecars = if choice.read_metadata {
            let namings = s.sidecar_lookups(&metadata.iter().map(|m| PhotoId(m.id)).collect::<Vec<_>>());
            metadata
                .into_iter()
                .zip(namings)
                .filter_map(|(m, naming)| {
                    let p = s.catalog.photo(PhotoId(m.id))?;
                    if since_first_scan && !asked_with.0.contains_key(&p.id) {
                        report.failed.push((m.path, "the photo joined the folder while it was synchronized: its sidecar was not read".into()));
                        return None;
                    }
                    asked_with.0.entry(p.id).or_insert_with(|| (Arc::clone(p), region_edits(s, p.id)));
                    Some((Arc::clone(p), m.path, naming, crate::crs::Target::for_photo(p)))
                })
                .collect()
        } else {
            Vec::new()
        };
        let with_sidecars = |m: FolderMoved| {
            let known = s.catalog.photo(PhotoId(m.id)).map(|p| crate::sidecar::known_sidecars(p.sidecar_read_profile.as_deref(), &m.from));
            (m, known.unwrap_or_default())
        };
        let work = SyncWork {
            import,
            moved: if choice.relink_moved { moved.into_iter().map(with_sidecars).collect() } else { Vec::new() },
            missing: if choice.remove_missing { missing } else { Vec::new() },
            sidecars,
            probe: frames.probe(s.media.frame_probe.clone().or_else(|| s.media.file_probe.clone())),
            full_probe: s.media.file_probe.clone(),
        };
        let commit = SyncCommit {
            opts,
            now,
            library: Arc::clone(&s.library_identity),
            own: 0,
            after_last: None,
            interleaved: false,
            asked_with,
            reloads: HashMap::new(),
            report,
        };
        Ok((work, commit))
    }
}

impl SyncWork {
    /// Do the work, handing each step to `send` (`false`: nobody takes them any more — stop).
    /// Stops before the next piece once `progress.files.cancel` is set; what was handed over
    /// stays handed over.
    pub fn run(self, progress: &SyncProgress, mut send: impl FnMut(SyncStep) -> bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let cancel = &progress.files.cancel;
        let SyncWork { import, moved, missing, sidecars, probe, full_probe } = self;
        let pieces = import.as_ref().map_or(0, |(_, f)| f.len()) + moved.len() + missing.len() + sidecars.len();
        progress.to_check.store(pieces, Relaxed);
        progress.checked.store(0, Relaxed);
        let step = |n: usize| {
            progress.checked.fetch_add(n, Relaxed);
        };
        if let Some((mut job, files)) = import {
            for chunk in files.chunks(crate::import::batch_size()) {
                if cancel.load(Relaxed) {
                    return;
                }
                let prepared = job.prepare_files(chunk.to_vec(), cancel);
                // (a batch Cancel cut short left files undone: it is not counted, so the count
                // says whether everything was done; its files that were ready are still sent. A
                // Cancel after its last file was prepared cut nothing: the batch says so itself)
                if !prepared.cut_short {
                    step(chunk.len());
                }
                // (the files are added in place: a batch nobody takes leaves nothing behind on disk)
                if !send(SyncStep::Import(Box::new(prepared))) {
                    return;
                }
            }
        }
        if cancel.load(Relaxed) {
            return;
        }
        // still where the scan found it, and still gone from where the photo says
        let mut relink = looked_at(moved, cancel, step, |(m, _)| Path::new(&m.to).is_file() && !Path::new(&m.from).exists());
        let mut folders = crate::sidecar::SameFolders::default();
        for (m, sidecars) in &mut relink {
            *sidecars = folders.seen_beside(std::mem::take(sidecars), &m.from, &m.to);
        }
        if !relink.is_empty() && !send(SyncStep::Relink(relink)) {
            return;
        }
        if cancel.load(Relaxed) {
            return;
        }
        let gone = looked_at(missing, cancel, step, |m| !Path::new(&m.path).exists());
        if !gone.is_empty() && !send(SyncStep::Remove(gone)) {
            return;
        }
        let (reloads, read) = read_sidecars(sidecars, cancel, step, probe.as_ref(), full_probe.as_ref());
        if !reloads.is_empty() && !send(SyncStep::Reloads(reloads)) {
            return;
        }
        if !read.is_empty() {
            send(SyncStep::Sidecars(read));
        }
    }
}

/// Sidecars as [`SyncStep::Sidecars`] carries them, and before them those of their files that changed.
type ReadSidecars = (Vec<(PhotoId, SidecarReload)>, Vec<SidecarRead>);

/// A sidecar read: its photo, the photo's file, the file's stamp from before it was probed, and what the sidecar says or
/// why it couldn't be read.
pub type SidecarRead = (PhotoId, String, Option<FileStamp>, std::result::Result<crate::sidecar::SidecarData, String>);

/// Read each photo's sidecar (and look at a file whose frame it needs) until `cancel`, counting each with `step`.
fn read_sidecars(
    sidecars: Vec<(Arc<Photo>, String, SidecarLookup, crate::crs::Target)>,
    cancel: &std::sync::atomic::AtomicBool,
    step: impl Fn(usize),
    probe: Option<&crate::media::FileProbe>,
    full_probe: Option<&crate::media::FileProbe>,
) -> ReadSidecars {
    let mut reloads = Vec::new();
    let mut read = Vec::with_capacity(sidecars.len());
    for (photo, path, naming, target) in sidecars {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        // (before the probe: a file that changes after this is not the one a held crop is acknowledged for)
        let stamp = FileStamp::read(&path);
        let sc = read_sidecar(&path, naming, target, probe).map(|(mut sc, text)| {
            if let Some(reload) = changed_file(&photo, &path, &mut sc, text, (target, naming.region_frame), full_probe) {
                reloads.push((photo.id, reload));
            }
            sc.note_other(&photo, &path, naming);
            sc
        });
        read.push((photo.id, path, stamp, sc));
        step(1);
    }
    (reloads, read)
}

/// Those of `items` that `still` holds for. Each look asks the disk, so a cancel ends it before the next one; the rest are
/// left out, and not counted by `step`.
fn looked_at<T>(items: Vec<T>, cancel: &std::sync::atomic::AtomicBool, step: impl Fn(usize), still: impl Fn(&T) -> bool) -> Vec<T> {
    let asked = |item: &T| {
        step(1);
        still(item)
    };
    items.into_iter().take_while(|_| !cancel.load(std::sync::atomic::Ordering::Relaxed)).filter(asked).collect()
}

/// Read and parse photo file `path`'s XMP sidecar file, its crop and saved Upright in the frame the
/// file has now, as import reads them. Also returns the packet's text.
fn read_sidecar(
    path: &str,
    naming: SidecarLookup,
    target: crate::crs::Target,
    probe: Option<&crate::media::FileProbe>,
) -> std::result::Result<(crate::sidecar::SidecarData, String), String> {
    let file = naming.find(path).ok_or_else(|| "no XMP sidecar".to_string())?;
    let len = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?.len();
    if len > MAX_SIDECAR_BYTES {
        return Err(format!("{}: too large for an XMP sidecar", file.display()));
    }
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut sc = crate::sidecar::parse_sidecar_with(&text, target, naming.region_frame)
        .map(|sc| crate::sidecar::SidecarData { beside_file: crate::sidecar::SidecarEnding::of(&file, path), ..sc.with_file_orientation(path) })
        .map_err(|e| format!("{}: {e}", file.display()))?;
    framed(&mut sc, path, probe);
    Ok((sc, text))
}

/// Give a parsed sidecar of the photo whose file is `path` the frame the file has now, through the
/// session's file probe (only when the packet's crop or saved Upright needs it). Without one, the
/// photo's crop is left as it is and the report says so; returns the crop held that way.
fn framed(sc: &mut crate::sidecar::SidecarData, path: &str, probe: Option<&crate::media::FileProbe>) -> Option<serde_json::Value> {
    if !sc.needs_frame() {
        return None;
    }
    sc.prepare_frame(crate::sidecar::probe_frame(probe, path))
}

/// Whether photo `id` is still the library's photo of file `path`, which the work read (or found gone). Anything can
/// happen to it while the work runs: a photo relinked or removed meanwhile is left as it is, and `failed` says so.
fn still_of(s: &Session, id: PhotoId, path: &str, failed: &mut Vec<(String, String)>) -> bool {
    let same = s.catalog.photo(id).and_then(|p| p.library_file()) == Some(path);
    if !same {
        failed.push((path.to_string(), "the photo was relinked or removed while the folder was synchronized: left as it is".into()));
    }
    same
}

/// How often the user changed photo `id`'s detected regions, which [`same_for_sync`] leaves out.
fn region_edits(s: &Session, id: PhotoId) -> u64 {
    s.detector_region_edits.get(&id).copied().unwrap_or(0)
}

/// Whether photo `id` was edited since the synchronize was asked for: its sidecar would replace an edit it knows nothing
/// of, so it is not taken, and `failed` says so.
fn edited_since(s: &Session, id: PhotoId, path: &str, asked: &PhotosAsked, failed: &mut Vec<(String, String)>) -> bool {
    let then = asked.0.get(&id).zip(s.catalog.photo(id));
    let edited = then.is_some_and(|((then, regions), now)| *regions != region_edits(s, id) || !same_for_sync(then, now));
    if edited {
        failed.push((path.to_string(), "the photo was edited while the folder was synchronized: its sidecar was not read".into()));
    }
    edited
}

impl SyncCommit {
    /// Put a step into the catalog (no file is touched). A part that fails is reported in the
    /// end, and the rest is still done.
    pub fn apply(&mut self, s: &mut Session, step: SyncStep) {
        if !Arc::ptr_eq(&self.library, &s.library_identity) {
            self.report.failed.push((String::new(), "another library was opened: the rest of the synchronize was dropped".into()));
            self.report.library_changed = true;
            return;
        }
        let commits = s.commits();
        if self.after_last.is_some_and(|last| last != (commits, s.undo.len())) {
            self.interleaved = true;
        }
        self.apply_step(s, step);
        if s.commits() != commits {
            self.own += usize::try_from(s.commits().wrapping_sub(commits)).unwrap_or(0);
            self.after_last = Some((s.commits(), s.undo.len()));
        }
    }

    fn apply_step(&mut self, s: &mut Session, step: SyncStep) {
        let report = &mut self.report;
        match step {
            SyncStep::Import(prepared) => match crate::import::commit_prepared(s, &self.opts, &self.now, *prepared) {
                Ok(r) => {
                    report.imported += r.imported.len();
                    report.failed.extend(r.failed);
                    report.warnings.extend(r.warnings);
                }
                Err(e) => report.failed.push((String::new(), e.to_string())),
            },
            SyncStep::Relink(moved) => {
                let (mut ops, mut relinks) = (Vec::new(), Vec::new());
                for (m, sidecars) in moved {
                    if still_of(s, PhotoId(m.id), &m.from, &mut report.failed) {
                        ops.push(crate::cmd::missing::relink_op(PhotoId(m.id), &m.to));
                        relinks.push((PhotoId(m.id), sidecars));
                    }
                }
                let n = ops.len();
                if n > 0 {
                    // (on the app's drawing thread: the work looked at the sidecars)
                    let committed = s.note_found_sidecars(relinks).and_then(|unread| {
                        ops.extend(unread);
                        s.commit("Relink Moved Photos", Op::Batch { ops })
                    });
                    match committed {
                        Ok(()) => report.relinked += n,
                        Err(e) => report.failed.push((String::new(), e.to_string())),
                    }
                }
            }
            SyncStep::Remove(gone) => {
                let ids: Vec<PhotoId> =
                    gone.iter().filter(|m| still_of(s, PhotoId(m.id), &m.path, &mut report.failed)).map(|m| PhotoId(m.id)).collect();
                let now = (s.clock)();
                let mut ops: Vec<Op> = ids.iter().map(|id| s.catalog.delete_op(*id, &now)).collect();
                let n = ops.len();
                if n > 0 {
                    // Like `photo.delete`, take them out of their stacks.
                    ops.extend(s.catalog.remove_from_stacks_ops(&ids));
                    match s.commit("Remove Missing Photos", Op::Batch { ops }) {
                        Ok(()) => report.removed += n,
                        Err(e) => report.failed.push((String::new(), e.to_string())),
                    }
                }
            }
            SyncStep::Reloads(found) => self.reloads.extend(found),
            SyncStep::Sidecars(read) => self.apply_sidecars(s, read),
        }
    }

    /// Apply the sidecars read, as one commit; the files that changed are reloaded with them.
    fn apply_sidecars(&mut self, s: &mut Session, read: Vec<SidecarRead>) {
        let report = &mut self.report;
        // Only count kept profiles if the commit goes through, matching a failed nested command.
        let before = s.take_kept_own_profile();
        let mut ops = Vec::new();
        let mut sources = Vec::new();
        let mut held = Vec::new();
        // an entry's warnings and held crop count only once its metadata is in the library
        let mut warnings = Vec::new();
        for (id, path, stamp, sc) in read {
            let reload = self.reloads.remove(&id);
            if !still_of(s, id, &path, &mut report.failed) || edited_since(s, id, &path, &self.asked_with, &mut report.failed) {
                continue;
            }
            let from = sc.as_ref().ok().and_then(|sc| sc.beside_file.as_ref()?.beside(&path));
            let built = sc.map_err(EngineError::Other).and_then(|sc| {
                // as Read Metadata from File: changed content is reloaded first, for pixels and geometry
                s.sidecar_op_reloading(id, reload.as_ref().map(|r| &r.info), |base, _| match &reload {
                    Some(reload) => reload.read_for(base, sc),
                    None => Ok(sc),
                })
            });
            match built {
                Ok((op, mut found, crop)) => {
                    ops.push(op);
                    sources.extend(from.map(|from| (id, from)));
                    if let Some(crop) = crop {
                        held.push((id, path.clone(), stamp, crop));
                    }
                    for warning in &mut found {
                        warning.path.clone_from(&path);
                    }
                    warnings.extend(found);
                }
                Err(e) => report.failed.push((path, e.to_string())),
            }
        }
        let noted = s.take_kept_own_profile();
        for id in before {
            s.note_kept_own_profile(id);
        }
        let n = ops.len();
        if n > 0 {
            match s.commit_sidecar_reads("Read Metadata from File", ops, &sources) {
                Ok(()) => {
                    report.kept_own_profile += noted.len();
                    for id in noted {
                        s.note_kept_own_profile(id);
                    }
                    report.read += n;
                    report.warnings.extend(warnings);
                    for (id, path, stamp, crop) in held {
                        s.sync_frames.acknowledge(id, path, stamp, crop);
                    }
                }
                Err(e) => report.failed.push((String::new(), e.to_string())),
            }
        }
    }

    /// What was done, as one undo step ("Synchronize Folder").
    pub fn finish(mut self, s: &mut Session) -> SyncReport {
        // a report line once, however many steps came after a library switch
        self.report.failed.dedup();
        let same_library = Arc::ptr_eq(&self.library, &s.library_identity);
        // (also when no step came after the switch to say so)
        self.report.library_changed |= !same_library;
        let ours = same_library && !self.interleaved && self.after_last == Some((s.commits(), s.undo.len()));
        let steps = if ours { self.own.min(s.undo.len()) } else { 0 };
        s.merge_undo(steps, "Synchronize Folder");
        if let Some(last) = s.undo.last_mut().filter(|_| steps == 1) {
            last.label = "Synchronize Folder".into();
        }
        self.report
    }
}

#[cfg(test)]
#[path = "sync/tests_listing.rs"]
mod tests_listing;

#[cfg(test)]
#[path = "sync/tests_browsed.rs"]
mod tests_browsed;
