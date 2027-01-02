//! Upgrading photos catalogued by their older content hash to SHA-256 (issue #5232).
//!
//! A photo's content is known by the SHA-256 of its file. A library made before that has photos known by the older
//! 128-bit hash, and what was made from their files (Smart Previews, cached thumbnails, AI Denoise pictures, AI
//! Defringe corrections) is named after it. Nothing is hashed, renamed or made again when such a library opens.
//! This job upgrades its photos one by one, at low priority; `library.upgradeContentHashes` is the same thing
//! asked for. How far it got is the catalog itself: the photos left are those that still have the older hash.
//!
//! **Upgrading one photo** (several per batch, each step for the whole batch):
//! 1. *Read.* Its file is read once, taking the older hash and the SHA-256 together. The SHA-256 is stored only
//!    when the older hash is the photo's and the size is the one on record: a file edited since is another content
//!    (Reload from Disk takes that), and the photo stays as it is, remembered in [`RECORD_FILE`] and not read again.
//! 2. *Record the SHA-256* beside the older hash ([`Op::SetHashes`]), and wait for the catalog's log to be on disk.
//!    Everything is still named after the older hash.
//! 3. *Name.* What the photo has gets the name made from the SHA-256 **too**: a Smart Preview a second name for the
//!    same file (a hard link; a copy on a disk without them), an AI Denoise picture and an AI Defringe correction a
//!    copy that says the new key (their files hold their key). Nothing is decoded or rendered.
//! 4. *Clear the older hash*, and wait for the log again. From here everything is looked up by the SHA-256.
//! 5. *Tidy.* The old names are removed (unless another photo still on the older hash has the same content), and
//!    the photo's cached thumbnails are renamed.
//!
//! Stopped anywhere, by a crash too, every name the catalog asks for is there: before 4 the old names, after it
//! the new ones. A photo left with both hashes is taken up at step 3 by the next run, without reading its file.
//! What a crash can cost: old names left behind between 4 and 5 (space, until the caches are cleared), and that
//! batch's thumbnails, which are then rendered when next shown.
//!
//! - **Several files are read at once**, on [`workers`] threads: hashing, not the disk, is what limits one. One
//!   thread while the user is around (with a rest between files), none while they drag, type or scroll.
//! - **Nothing is woken or fetched.** A photo on a disk that isn't connected is passed over without asking the disk
//!   about each file; a file that is gone, or that a cloud client keeps online only ([`crate::cloud_files`]), is
//!   passed over without being opened. They are looked at again the next time. They stay on the older hash: a
//!   SHA-256 is never guessed.
//! - **Commits** are bookkeeping ([`Session::apply_digests`]): no undo step, no sidecar write.
//! - **Runs** with a row in the activity stack ("Upgrading content hashes", n of N files, ✕ stops it), at the pace
//!   the UI's per-frame `contentHashes.pump` gives.
//! - **Starts** by itself once per library opening (from the pump, so only in the app) when photos are left, and on
//!   demand with `library.upgradeContentHashes`. Stopped with its ✕, it stays stopped on this computer (a note
//!   beside the library, [`STOPPED_FILE`]) until the command is run. Quitting does not ask about it
//!   ([`crate::activity::GOES_ON_LATER`]): it loses nothing.
//!
//! While any photo is known by the older hash alone, files that come in (an import, a folder scan) have that hash
//! taken too, in the read that takes their SHA-256, so that they are matched with those photos
//! ([`Session::older_hash_wanted`]); it is not stored for them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_preview::{ContentId, Hash128};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::content::base_hash;
use crate::faces_index::Scanned;
use crate::focus_scan::Pace;
use crate::{Result, Session};

/// The record of photos whose file is not the content on record, beside the library.
pub(crate) const RECORD_FILE: &str = "sha256-skipped.bin";
const RECORD_MAGIC: [u8; 4] = *b"LCSH";
const RECORD_TAG: &str = "1";
/// The note that the user stopped the upgrade on this computer (its name follows), beside the library: the job
/// then does not start by itself until `library.upgradeContentHashes` is asked for. Not in the catalog: another
/// computer that opens the library goes on with it.
pub(crate) const STOPPED_FILE: &str = "sha256-upgrade-stopped";
/// Files committed at once.
pub(crate) const COMMIT_EVERY: usize = 200;
/// What has been read is committed at least this often.
const COMMIT_AFTER: Duration = Duration::from_secs(3);
/// The rest between files while the user is around (`light` pace).
const LIGHT_REST: Duration = Duration::from_millis(40);
/// How often a waiting worker looks at its pace again.
const PAUSE_POLL: Duration = Duration::from_millis(50);
/// Results taken in per pump (the rest wait for the next frame).
const MAX_DRAIN: usize = 5000;
/// The piece of a file read at once; the pace and the stop are looked at between pieces.
const PIECE: usize = 1 << 20;

/// Files read at once on a machine with `cores` threads: a quarter of them, four at most (one thread reads and
/// hashes about a third of what a fast disk gives, and more would take the cores interactive work wants).
pub(crate) fn workers(cores: usize) -> usize {
    (cores / 4).clamp(1, 4)
}

/// How many of the workers read at `pace`: all of them when the user is away, one while they are around.
fn reading(pace: u8, workers: usize) -> usize {
    match pace {
        p if p == Pace::Pause as u8 => 0,
        p if p == Pace::Light as u8 => 1,
        _ => workers,
    }
}

/// Why a photo stays on the older hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Its file is not where the catalog has it.
    Missing,
    /// Its disk isn't connected.
    Offline,
    /// A cloud client keeps the file online only: it is not on this computer.
    NotLocal,
    /// The file is not the content on record (edited since, or another file under the name).
    Changed,
    /// The file is there and could not be read.
    Unreadable,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Reason::Missing => "missing",
            Reason::Offline => "offline",
            Reason::NotLocal => "notLocal",
            Reason::Changed => "changed",
            Reason::Unreadable => "unreadable",
        }
    }
}

/// A file to read and the photos it is the original of.
struct File {
    path: String,
    photos: Vec<PhotoId>,
    /// The sizes on record for those photos (0: none on record). A file of none of these sizes is not read.
    sizes: Vec<u64>,
}

/// What a worker says about one file.
enum Outcome {
    /// Read to its end: its content and how many bytes that was.
    Read {
        content: ContentId,
        bytes: u64,
    },
    Skipped(Reason),
}

/// What a run did (the last one is kept for the pump's status and `library.upgradeContentHashes {wait}`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Summary {
    /// Files (a photo and its virtual copies share one).
    pub total: u64,
    pub done: u64,
    /// Photos now known by their SHA-256 alone.
    pub upgraded: u64,
    /// Photos left on the older hash, and why.
    pub skipped: Vec<(u64, Reason)>,
    pub bytes: u64,
    pub seconds: f64,
    pub cancelled: bool,
}

impl Summary {
    fn json(&self) -> Value {
        json!({
            "files": self.total,
            "filesDone": self.done,
            "upgraded": self.upgraded,
            "skipped": skipped_json(&self.skipped),
            "bytesRead": self.bytes,
            "seconds": self.seconds,
            "cancelled": self.cancelled,
        })
    }
}
/// `[{id, reason}]`.
fn skipped_json(skipped: &[(u64, Reason)]) -> Value {
    skipped.iter().map(|(id, why)| json!({"id": id, "reason": why.name()})).collect()
}

struct Job {
    identity: Arc<()>,
    cancel: Arc<AtomicBool>,
    pace: Arc<AtomicU8>,
    rx: mpsc::Receiver<(usize, Outcome)>,
    /// Its row in the activity stack (dropping the job removes it).
    guard: TaskGuard,
    files: Vec<(String, Vec<PhotoId>)>,
    /// Photos that have both hashes already (a run cut short between its steps): finished without a read.
    halfway: Vec<PhotoId>,
    /// Every photo the job was started for.
    covers: HashSet<u64>,
    /// Files read and not yet committed: the file's place in `files` and what it holds.
    pending: Vec<(usize, ContentId, u64)>,
    /// Photos whose file is seen not to be the one on record, not yet noted in the record.
    changed: Vec<u64>,
    committed_at: Instant,
    started: Instant,
    summary: Summary,
}

impl Drop for Job {
    fn drop(&mut self) {
        // the workers stop before their next piece (and when they can't hand a result over)
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The job's state in the session.
pub(crate) struct ContentHashes {
    record: Scanned,
    /// The library opening the record and the automatic start belong to.
    library: Option<Arc<()>>,
    auto_checked: bool,
    job: Option<Job>,
    last: Option<Summary>,
    /// The pace the UI last gave (a job started between two pumps starts at it).
    pub(crate) pace: Pace,
    /// Tests: stop a batch as a crash would, after naming (3) or after clearing the older hash (4).
    #[cfg(test)]
    pub(crate) cut_after: u8,
    /// Tests: read on this many threads instead of [`workers`].
    #[cfg(test)]
    pub(crate) workers: Option<usize>,
}

impl Default for ContentHashes {
    fn default() -> Self {
        ContentHashes {
            record: Scanned::new(RECORD_MAGIC, RECORD_TAG),
            library: None,
            auto_checked: false,
            job: None,
            last: None,
            pace: Pace::Normal,
            #[cfg(test)]
            cut_after: 0,
            #[cfg(test)]
            workers: None,
        }
    }
}

/// Follow the session's library: another one (or none) drops a running job and loads that library's record.
fn follow_library(s: &mut Session) {
    if s.content_hashes.library.as_ref().is_some_and(|l| Arc::ptr_eq(l, &s.library_identity)) {
        return;
    }
    s.content_hashes.job = None;
    s.content_hashes.auto_checked = false;
    let path = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(RECORD_FILE));
    s.content_hashes.record.reset(path);
    s.content_hashes.library = Some(Arc::clone(&s.library_identity));
}

/// Where the note that the user stopped the upgrade on this computer is kept ([`STOPPED_FILE`]).
fn stopped_note(s: &Session) -> Option<PathBuf> {
    let host: String = lightcraft_catalog::lock::host_name().chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let name = if host.is_empty() { STOPPED_FILE.to_string() } else { format!("{STOPPED_FILE}.{host}") };
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(name))
}

/// Whether `ph` is still named after its older hash: a photo of the library (in Recently Deleted too, which imports
/// compare with; not one only browsed in Local, which is read again when it is imported) that has one.
fn named_after_older_hash(ph: &Photo) -> bool {
    !ph.local && ph.content_hash.is_some()
}

/// The file to read for `ph`, when it is to be read: on the older hash, with no SHA-256 yet, its original a file.
fn wanted(ph: &Photo) -> Option<&str> {
    if !named_after_older_hash(ph) || ph.sha256.is_some() {
        return None;
    }
    match &ph.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// How many photos are still on the older hash (`library.info`'s `onOlderContentHash`, the command's `remaining`).
pub(crate) fn remaining(s: &Session) -> usize {
    s.catalog.photos().filter(|ph| named_after_older_hash(ph)).count()
}

/// What a run has to do: the files to read, in path order (neighbours on disk together; one for all the photos
/// that share it), and the photos to finish without a read. `only`: these photos (and whoever shares their files).
/// Photos found changed before are left out unless asked for by name.
fn candidates(s: &Session, only: Option<&HashSet<u64>>) -> (Vec<File>, Vec<PhotoId>) {
    let mut by_path: HashMap<&str, File> = HashMap::new();
    let mut halfway = Vec::new();
    fn file(ph: &Photo) -> Option<&str> {
        match &ph.source {
            Source::File { path } => Some(path),
            Source::Demo { .. } => None,
        }
    }
    // (a file is one content for every photo that has it: a virtual copy left on the older hash beside an original
    // known by its SHA-256 would no longer be matched with it)
    let files: Option<HashSet<&str>> = only.map(|ids| s.catalog.photos().filter(|ph| ids.contains(&ph.id.0)).filter_map(|ph| file(ph)).collect());
    let asked = |ph: &Photo| match (only, &files) {
        (Some(ids), Some(files)) => ids.contains(&ph.id.0) || file(ph).is_some_and(|path| files.contains(path)),
        _ => true,
    };
    for ph in s.catalog.photos().filter(|ph| named_after_older_hash(ph) && asked(ph)) {
        if ph.sha256.is_some() {
            halfway.push(ph.id);
        }
        let Some(path) = wanted(ph) else { continue };
        if only.is_none() && s.content_hashes.record.contains(ph.id.0) {
            continue;
        }
        let file = by_path.entry(path).or_insert_with(|| File { path: path.to_string(), photos: Vec::new(), sizes: Vec::new() });
        file.photos.push(ph.id);
        file.sizes.push(ph.file_size);
    }
    let mut out: Vec<File> = by_path.into_values().collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    (out, halfway)
}

/// The photos a run of `list` and `halfway` is for.
fn photos_of(list: &[File], halfway: &[PhotoId]) -> HashSet<u64> {
    list.iter().flat_map(|f| &f.photos).chain(halfway).map(|id| id.0).collect()
}

/// Wait while worker `me` is not to read at the pace. `false` when the job is stopped.
fn may_go_on(cancel: &AtomicBool, pace: &AtomicU8, me: usize, workers: usize) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if me < reading(pace.load(Ordering::Relaxed), workers) {
            return true;
        }
        std::thread::sleep(PAUSE_POLL);
    }
}

/// Whether the disk `path` is on is connected, asked once per disk (`known`): the files of one that isn't are not
/// asked for one by one. The startup disk, and a path that names no disk, need no asking.
fn disk_connected(path: &str, known: &mut HashMap<String, bool>) -> bool {
    let Some(mount) = lightcraft_catalog::folders::mount_of(path).filter(|m| m != "/") else { return true };
    *known.entry(mount).or_insert_with_key(|mount| std::fs::metadata(mount).is_ok_and(|m| m.is_dir()))
}

/// Read `file` if it is there, on this computer and of a size on record. `None` when the job is stopped meanwhile.
fn read(file: &File, go_on: &dyn Fn() -> bool, disks: &mut HashMap<String, bool>) -> Option<Outcome> {
    use std::io::Read;
    if !disk_connected(&file.path, disks) {
        return Some(Outcome::Skipped(Reason::Offline));
    }
    // (asking about a file wakes nothing and downloads nothing; opening one a cloud client keeps online only would)
    let Ok(meta) = std::fs::metadata(&file.path) else { return Some(Outcome::Skipped(Reason::Missing)) };
    if !meta.is_file() {
        return Some(Outcome::Skipped(Reason::Missing));
    }
    if crate::cloud_files::is_placeholder(&meta) {
        return Some(Outcome::Skipped(Reason::NotLocal));
    }
    if !file.sizes.iter().any(|size| *size == 0 || *size == meta.len()) {
        return Some(Outcome::Skipped(Reason::Changed));
    }
    let Ok(mut f) = std::fs::File::open(&file.path) else { return Some(Outcome::Skipped(Reason::Unreadable)) };
    // (the older hash with it: it says whether these are the bytes the catalog knew)
    let mut hasher = lightcraft_preview::ContentHasher::new(true);
    let mut piece = vec![0u8; PIECE];
    let mut bytes = 0u64;
    loop {
        if !go_on() {
            return None;
        }
        match f.read(&mut piece) {
            Ok(0) => return Some(Outcome::Read { content: hasher.finish(), bytes }),
            Ok(n) => {
                hasher.update(piece.get(..n)?);
                bytes = bytes.saturating_add(n as u64);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                log::debug!("SHA-256 of {}: {e}", file.path);
                return Some(Outcome::Skipped(Reason::Unreadable));
            }
        }
    }
}

/// Start reading `list` on worker threads (`threads` of them; they take the files in turn).
fn start(s: &mut Session, list: Vec<File>, halfway: Vec<PhotoId>, pace: Pace, threads: usize) -> std::result::Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let pace = Arc::new(AtomicU8::new(pace as u8));
    let (tx, rx) = mpsc::channel();
    let files: Vec<(String, Vec<PhotoId>)> = list.iter().map(|f| (f.path.clone(), f.photos.clone())).collect();
    let total = list.len() as u64;
    let covers = photos_of(&list, &halfway);
    let (list, next) = (Arc::new(list), Arc::new(AtomicUsize::new(0)));
    let threads = threads.clamp(1, list.len().max(1));
    for me in 0..threads {
        let (stop, pace, tx, list, next) = (cancel.clone(), pace.clone(), tx.clone(), list.clone(), next.clone());
        std::thread::Builder::new()
            .name(format!("content-hashes-{me}"))
            .spawn(move || {
                let cancel = stop;
                let go_on = || may_go_on(&cancel, &pace, me, threads);
                let mut disks = HashMap::new();
                loop {
                    if !go_on() {
                        return;
                    }
                    if pace.load(Ordering::Relaxed) == Pace::Light as u8 {
                        std::thread::sleep(LIGHT_REST);
                    }
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = list.get(at) else { return };
                    let Some(outcome) = read(file, &go_on, &mut disks) else { return };
                    if tx.send((at, outcome)).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| {
                // (the workers already started wait on their pace, which nothing would set again)
                cancel.store(true, Ordering::Relaxed);
                format!("could not start upgrading content hashes: {e}")
            })?;
    }
    let guard = s.activity.start("contentHashes", "Upgrading content hashes", Cancel::Flag(cancel.clone()));
    guard.progress(0, total);
    let now = Instant::now();
    s.content_hashes.job = Some(Job {
        identity: Arc::clone(&s.library_identity),
        cancel,
        pace,
        rx,
        guard,
        files,
        halfway,
        covers,
        pending: Vec::new(),
        changed: Vec::new(),
        committed_at: now,
        started: now,
        summary: Summary { total, ..Default::default() },
    });
    Ok(())
}

/// What one photo had under its older hash, for [`finish`]'s last step.
struct Named {
    id: PhotoId,
    /// What its things were named after ([`crate::media::content_key`]).
    old_key: String,
    old_files: Vec<PathBuf>,
    thumbs: Vec<Hash128>,
    denoised: bool,
}

/// The keys of photo `id`'s cached grid thumbnails, as its record stands.
fn thumb_keys(s: &mut Session, id: PhotoId) -> Vec<Hash128> {
    let key = |b: &usize| s.thumb_job(id, *b).and_then(|job| job.cache).map(|(_, key)| key);
    crate::media::THUMB_SIZES.iter().filter_map(key).collect()
}

/// Step 3 for one photo: what it has gets the name `new` (the photo without its older hash) gives it, too.
fn name_products(s: &mut Session, old: &Photo, new: &Photo) -> std::result::Result<Named, String> {
    let thumbs = thumb_keys(s, old.id);
    let mut old_files = Vec::new();
    if let Some(dir) = s.media.smart_dir.clone() {
        old_files.extend(crate::smart::also_named(&dir, old, new).map_err(|e| format!("its Smart Preview: {e}"))?);
    }
    let denoised = s.denoise_also_named(old, new).map_err(|e| format!("its denoised picture: {e}"))?;
    let defringe = s.aidefringe_also_named(old, new).map_err(|e| format!("its AI Defringe correction: {e}"))?;
    Ok(Named {
        id: old.id,
        old_key: crate::media::content_key(old),
        denoised: denoised.is_some(),
        old_files: old_files.into_iter().chain(denoised).chain(defringe).collect(),
        thumbs,
    })
}

/// Wait until every change made so far is in the catalog's log on disk. What was applied just now is still in the
/// session's queue, which the log has not seen ([`Session::persist`] hands it over; [`Session::flush_log`] alone
/// waits only for what the log was handed before).
fn on_disk(s: &mut Session) -> Result<()> {
    s.persist()?;
    s.flush_log()
}

/// Steps 2 to 5 for the photos of `ids` that have both hashes. Returns how many are now known by SHA-256 alone.
fn finish(s: &mut Session, ids: &[PhotoId]) -> u64 {
    let photos: Vec<Arc<Photo>> =
        ids.iter().filter_map(|id| s.catalog.photo(*id)).filter(|ph| named_after_older_hash(ph) && ph.sha256.is_some()).cloned().collect();
    if photos.is_empty() {
        return 0;
    }
    // 2. the SHA-256 is on disk before anything has a name made from it
    if let Err(e) = on_disk(s) {
        log::warn!("content hashes: the catalog could not be saved, so nothing is renamed yet: {e}");
        return 0;
    }
    // 3. the new names, beside the old ones
    let mut named = Vec::new();
    let mut clears = Vec::new();
    // (which models there are says what a denoised picture is named: read before one is looked for, as nothing
    // else has in a session that only runs this command)
    s.denoise_refresh_active(false);
    for old in &photos {
        let mut new = (**old).clone();
        new.content_hash = None;
        match name_products(s, old, &new) {
            Ok(n) => {
                named.push(n);
                clears.push(Op::SetHashes { id: old.id, content_hash: None, sha256: old.sha256.clone() });
                // a converted DNG's record of its raw names the DNG too: by the SHA-256 now, or the raw would no
                // longer be known as imported (the raw keeps the hash it was recorded under: it isn't read)
                if let (Some(origin), Some(older), Some(sha256)) = (&old.dng_origin, &old.content_hash, &old.sha256)
                    && origin.1 == *older
                {
                    clears.push(Op::SetDngOrigin { id: old.id, origin: Some(Box::new((origin.0.clone(), sha256.clone()))) });
                }
            }
            // (it keeps both hashes, and the next run takes it up here)
            Err(e) => log::warn!("content hashes: {} stays on its older hash: {e}", old.file_name),
        }
    }
    #[cfg(test)]
    if s.content_hashes.cut_after == 3 {
        return 0;
    }
    // 4. from here the photos are looked up by their SHA-256
    s.apply_digests(clears);
    named.retain(|n| s.catalog.photo(n.id).is_some_and(|ph| ph.content_hash.is_none()));
    let upgraded = named.len() as u64;
    #[cfg(test)]
    if s.content_hashes.cut_after == 4 {
        return upgraded;
    }
    if let Err(e) = on_disk(s) {
        // (the old names stay until the catalog that no longer asks for them is on disk)
        log::warn!("content hashes: the catalog could not be saved, so the old names are kept: {e}");
        return upgraded;
    }
    // 5. the old names go, except those another photo still on the older hash has the same content under
    let old_keys: HashSet<&str> = named.iter().map(|n| n.old_key.as_str()).collect();
    let shared: HashSet<String> = s
        .catalog
        .photos()
        .filter(|ph| named_after_older_hash(ph))
        .map(|ph| crate::media::content_key(ph))
        .filter(|key| old_keys.contains(key.as_str()))
        .collect();
    if named.iter().any(|n| n.denoised) {
        s.denoise_reindex();
    }
    for n in &named {
        let keep = shared.contains(&n.old_key);
        if !keep {
            for file in &n.old_files {
                let _ = std::fs::remove_file(file);
            }
        }
        let now = thumb_keys(s, n.id);
        if let Some(disk) = s.media.rendered.disk() {
            for (from, to) in n.thumbs.iter().zip(&now) {
                disk.rename(*from, *to, keep);
            }
        }
        // (Find Similar's signature of the picture, which is what it was)
        let signature = if keep { s.signatures.get(&n.old_key).copied() } else { s.signatures.remove(&n.old_key) };
        if let (Some(signature), Some(ph)) = (signature, s.catalog.photo(n.id)) {
            s.signatures.insert(crate::media::content_key(ph), signature);
        }
    }
    upgraded
}

/// Commit what has been read: the SHA-256 of each photo whose content on record is what its file holds (one system
/// op for the batch), a note of the photos whose file holds something else, and then the rest of the upgrade for
/// the batch ([`finish`]).
fn commit(s: &mut Session) {
    let Some(job) = s.content_hashes.job.as_mut() else { return };
    let pending = std::mem::take(&mut job.pending);
    let mut changed = std::mem::take(&mut job.changed);
    let mut to_finish = std::mem::take(&mut job.halfway);
    job.committed_at = Instant::now();
    if !Arc::ptr_eq(&job.identity, &s.library_identity) {
        return;
    }
    let mut fills = Vec::new();
    for (at, content, bytes) in pending {
        let Some((path, photos)) = job.files.get(at) else { continue };
        let older = content.legacy.map(|h| h.to_string());
        for id in photos {
            // deleted for good, moved, relinked, reloaded or given a SHA-256 meanwhile: leave it
            let Some(ph) = s.catalog.photo(*id).filter(|ph| wanted(ph) == Some(path.as_str())) else { continue };
            let on_record = ph.content_hash.as_deref().map(base_hash) == older.as_deref() && (ph.file_size == 0 || ph.file_size == bytes);
            if on_record {
                fills.push(Op::SetHashes { id: *id, content_hash: ph.content_hash.clone(), sha256: Some(content.sha256.clone()) });
                to_finish.push(*id);
            } else {
                job.summary.skipped.push((id.0, Reason::Changed));
                changed.push(id.0);
            }
        }
    }
    for id in changed {
        s.content_hashes.record.insert(id);
    }
    if let Err(e) = s.content_hashes.record.save() {
        log::warn!("could not save the list of photos whose files have changed: {e}");
    }
    s.apply_digests(fills);
    let upgraded = finish(s, &to_finish);
    if let Some(job) = s.content_hashes.job.as_mut() {
        job.summary.upgraded += upgraded;
    }
}

/// Take in what the workers have read, commit when a batch is due, and end the job when it is done or cancelled.
/// Returns whether a job is still running.
fn step(s: &mut Session, pace: Pace) -> bool {
    let Some(job) = s.content_hashes.job.as_mut() else { return false };
    job.pace.store(pace as u8, Ordering::Relaxed);
    let mut finished = job.cancel.load(Ordering::Relaxed);
    let mut last = None;
    for _ in 0..MAX_DRAIN {
        match job.rx.try_recv() {
            Ok((at, outcome)) => {
                job.summary.done += 1;
                last = Some(at);
                match outcome {
                    Outcome::Read { content, bytes } => {
                        job.summary.bytes = job.summary.bytes.saturating_add(bytes);
                        job.pending.push((at, content, bytes));
                    }
                    Outcome::Skipped(why) => {
                        let photos = job.files.get(at).map(|(_, photos)| photos.as_slice()).unwrap_or_default();
                        job.summary.skipped.extend(photos.iter().map(|id| (id.0, why)));
                        if why == Reason::Changed {
                            job.changed.extend(photos.iter().map(|id| id.0));
                        }
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => break,
            // the workers ended (all read, cancelled, or they could not go on)
            Err(mpsc::TryRecvError::Disconnected) => {
                finished = true;
                break;
            }
        }
    }
    finished |= job.summary.done >= job.summary.total;
    job.guard.progress(job.summary.done, job.summary.total);
    if let Some(name) = last.and_then(|at| job.files.get(at)).and_then(|(path, _)| std::path::Path::new(path).file_name()) {
        job.guard.detail(&name.to_string_lossy());
    }
    // (a commit waits for the catalog's log to be on disk: while the user is around, only when a batch is full)
    let due = job.pending.len() >= COMMIT_EVERY || (pace == Pace::Normal && !job.pending.is_empty() && job.committed_at.elapsed() >= COMMIT_AFTER);
    if finished || due {
        commit(s);
    }
    if finished && let Some(job) = s.content_hashes.job.take() {
        let mut summary = job.summary.clone();
        summary.cancelled = job.cancel.load(Ordering::Relaxed) && summary.done < summary.total;
        summary.seconds = job.started.elapsed().as_secs_f64();
        log::info!(
            "content hashes: {} of {} files read ({} photos upgraded to SHA-256, {} left as they are, {} MB) in {:.1} s",
            summary.done,
            summary.total,
            summary.upgraded,
            summary.skipped.len(),
            summary.bytes / (1 << 20),
            summary.seconds
        );
        // stopped by the user: it stays stopped on this computer until it is asked for (for this opening of the
        // library, and by the note for the next ones)
        if summary.cancelled
            && let Some(note) = stopped_note(s)
            && let Err(e) = std::fs::write(&note, b"")
        {
            log::warn!("could not note that the upgrade was stopped: {e}");
        }
        s.content_hashes.last = Some(summary);
        return false;
    }
    true
}

/// `ended`: this call is the one that ended a run, and says what it did. Every other says only whether one is
/// running: this answer is made on every frame, and a run's list of photos can be long.
fn status(s: &Session, ended: bool) -> Value {
    let running = s.content_hashes.job.as_ref().map(|j| json!({"done": j.summary.done, "total": j.summary.total, "upgraded": j.summary.upgraded}));
    let mut status = json!({"active": running.is_some(), "running": running});
    if ended && let Some(last) = &s.content_hashes.last {
        status["last"] = last.json();
    }
    status
}

fn threads(s: &Session) -> usize {
    #[cfg(test)]
    if let Some(n) = s.content_hashes.workers {
        return n;
    }
    let _ = s;
    workers(std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// `contentHashes.pump {pace?}`: cheap to call every frame.
pub(crate) fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    follow_library(s);
    let pace = Pace::parse(p.get("pace").and_then(Value::as_str));
    s.content_hashes.pace = pace;
    let was_running = s.content_hashes.job.is_some();
    if !step(s, pace) && !s.content_hashes.auto_checked {
        // once per library opening: start by itself when photos are left on the older hash
        s.content_hashes.auto_checked = true;
        let ((list, halfway), threads) = (candidates(s, None), threads(s));
        let stopped = stopped_note(s).is_some_and(|note| note.exists());
        if !stopped
            && !(list.is_empty() && halfway.is_empty())
            && let Err(e) = start(s, list, halfway, pace, threads)
        {
            log::warn!("{e}");
        }
    }
    let ended = was_running && s.content_hashes.job.is_none();
    Ok(status(s, ended))
}

/// `library.upgradeContentHashes {wait?, ids?}`.
pub(crate) fn run(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.upgradeContentHashes";
    follow_library(s);
    let wait = p.get("wait").and_then(Value::as_bool) == Some(true);
    let only: Option<HashSet<u64>> = match p.get("ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(ids)) => Some(ids.iter().map(|id| id.as_u64().ok_or_else(|| crate::cmd::bad(C, "ids: photo ids"))).collect::<Result<_>>()?),
        Some(_) => return Err(crate::cmd::bad(C, "ids: a list of photo ids")),
    };
    let asked = |ph: &Photo| !ph.local && only.as_ref().is_none_or(|ids| ids.contains(&ph.id.0));
    // (the photos named in the request that this call, or the job it waits for, has to upgrade)
    let named: Vec<PhotoId> = match &only {
        Some(_) => s.catalog.photos().filter(|ph| asked(ph) && named_after_older_hash(ph)).map(|ph| ph.id).collect(),
        None => Vec::new(),
    };
    let already_done = s.catalog.photos().filter(|ph| asked(ph) && ph.content_hash.is_none() && ph.sha256.is_some()).count();
    let answer = |s: &Session, running: bool, last: Option<&Summary>| {
        // (a job that was asked for more than this request answers for what was asked here)
        let upgraded = match (&only, last) {
            (_, None) => 0,
            (None, Some(last)) => last.upgraded,
            (Some(_), Some(_)) => named.iter().filter(|id| s.catalog.photo(**id).is_some_and(|ph| !named_after_older_hash(ph))).count() as u64,
        };
        let skipped: Vec<(u64, Reason)> =
            last.map_or(&[][..], |l| &l.skipped).iter().filter(|(id, _)| only.as_ref().is_none_or(|ids| ids.contains(id))).copied().collect();
        json!({
            "upgraded": upgraded,
            "alreadyDone": already_done,
            "skipped": skipped_json(&skipped),
            "remaining": remaining(s),
            "running": running,
            "cancelled": last.is_some_and(|l| l.cancelled),
        })
    };
    // a job that is running for other photos is no answer to this request
    if s.content_hashes.job.is_some() {
        let (list, halfway) = candidates(s, only.as_ref());
        let wanted = photos_of(&list, &halfway);
        if s.content_hashes.job.as_ref().is_some_and(|job| !wanted.is_subset(&job.covers)) {
            if !wait {
                return Err(crate::cmd::bad(C, "an upgrade of other photos is running: ask again when it is done, or pass `wait`"));
            }
            while step(s, Pace::Normal) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    // asked for: a stop the user made earlier no longer holds
    if let Some(note) = stopped_note(s) {
        let _ = std::fs::remove_file(note);
    }
    if s.content_hashes.job.is_none() {
        let (list, halfway) = candidates(s, only.as_ref());
        // (photos found changed before are not read again by a run over the whole library: they are told as they were)
        let known: Vec<(u64, Reason)> = s
            .catalog
            .photos()
            .filter(|ph| asked(ph) && only.is_none() && wanted(ph).is_some() && s.content_hashes.record.contains(ph.id.0))
            .map(|ph| (ph.id.0, Reason::Changed))
            .collect();
        if list.is_empty() && halfway.is_empty() {
            let last = Summary { skipped: known, ..Default::default() };
            return Ok(answer(s, false, Some(&last)));
        }
        let (pace, threads) = (if wait { Pace::Normal } else { s.content_hashes.pace }, threads(s));
        start(s, list, halfway, pace, threads).map_err(|e| crate::cmd::bad(C, e))?;
        if let Some(job) = s.content_hashes.job.as_mut() {
            job.summary.skipped = known;
        }
        // a run asked for counts as this library opening's automatic one
        s.content_hashes.auto_checked = true;
    }
    if !wait {
        return Ok(answer(s, true, None));
    }
    // a script's call: upgrade them all now (the batches still commit as they come)
    while step(s, Pace::Normal) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let last = s.content_hashes.last.clone();
    Ok(answer(s, false, last.as_ref()))
}
