//! Save Metadata to Files and Read Metadata from Files for a whole folder of the library
//! (`folder.saveMetadata`, `folder.readMetadata`): what `photo.saveMetadataToFile` and
//! `photo.readMetadataFromFile` do for the selection, for every library photo of one folder and
//! the folders inside it, with a row in the activity stack (kinds `saveMetadata` and
//! `readMetadata`, "n of N", the file in hand as detail, ✕ stops it). The Folders and Local
//! folder menus' Save/Read Metadata items will use it.
//!
//! - **Scope** is the Folders tree's: the library photos imported from the folder or any folder
//!   inside it (`library.removeFolder`'s rule, `Filter::library_folder`, the path as given). Local-only
//!   records seen while browsing are not library photos and are left alone, as are photos in
//!   Recently Deleted and virtual copies (their settings live only in the library; a read would
//!   put the master's file over the copy's own settings).
//! - **Work is done photo by photo** by a [`FolderMetadataJob`]: the session is needed for every
//!   file (sidecar naming, the repair queues), so the job is paced rather than moved to another
//!   thread, as the focus-point reader is. Only a paced read's look at a photo's files (its packet,
//!   which for a raw with no sidecar is the whole original, the orientation of the file where face
//!   regions need it, and where a sidecar's crop or saved Upright needs the file's frame, a probe of
//!   the original) runs on one worker, which hands the packet over with what it found, so no file is
//!   read twice: the job waits for it, across pumps if it must. The commands run it in two ways. Plainly
//!   (`{path}`), one call plans it, does every photo and ends it: for scripts, the CLI and MCP,
//!   where nothing else runs meanwhile, so the row can't be stopped then. With `background: true`
//!   the call only plans it and returns; a frontend calls `folder.metadataPump` every frame, which
//!   does photos for a few milliseconds and ends the job after the last, so the window keeps
//!   drawing, the row shows its count and its ✕ (or `activity.cancel`) stops the job at the next
//!   pump (a stopped job, or one nobody has pumped for [`IDLE_LIMIT`], is ended by the next folder
//!   command, a read then committing what it had read as its own undo step). One job runs at a time; opening another
//!   library drops it. The work never goes through the automatic sidecar writes: an explicit
//!   save writes its files before it reports.
//!   Which photos share a stem sidecar is worked out again whenever the catalog or the library's
//!   sidecar naming changed since the last photo (a save's own catalog change doesn't count), so a
//!   file imported while a paced job waits is named as the photo commands would name it.
//! - **Cancel** is checked before each photo, and while a worker reads one's original (that photo
//!   is then left undone). A canceled save keeps the sidecars already written. A canceled read
//!   commits what it has read so far as one undo step. Either way the result has
//!   `cancelled: true`, and `done` of `total` says how far it got.
//! - **A file that can't be saved or read** (offline, missing, read-only, not XMP) lands in
//!   `failed` with its photo id and the reason, and the rest go on. So does a photo that was
//!   deleted, moved or edited while a paced job was between two pumps: a read never puts a
//!   sidecar over an edit made after the file was read, and a save never writes a photo that has
//!   left the folder. So does a photo whose file changed, or that was edited, while a worker was
//!   reading its files (the edit stays).
//! - **A read** is one undo step ("Read Metadata from Files"), and never writes the sidecars it
//!   has read, auto-write or not (`Session::skip_auto_write`, as `photo.readMetadataFromFile`
//!   does, issue #934); [`FolderMetadataJob::finish`] must therefore run inside a command.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::task::Poll;
use std::time::Duration;

use lightcraft_catalog::{Filter, Op, Photo, PhotoId, Sort, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::activity::{Cancel, TaskGuard};
use crate::media::FileProbe;
use crate::sidecar::{OriginalProbe, PacketRead, SidecarLookup, SidecarNaming, StemOwners, acquire_packet};
use crate::sync::FileStamp;
use crate::{EngineError, Result, Session};

/// What a job does with each photo's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Write the photo's XMP sidecar.
    Save,
    /// Take the photo's sidecar (or embedded XMP) into the catalog.
    Read,
}

impl Direction {
    fn command(self) -> &'static str {
        match self {
            Direction::Save => "folder.saveMetadata",
            Direction::Read => "folder.readMetadata",
        }
    }
}

/// What a worker found of a photo's files for a read: the packet, and where the packet's crop or saved Upright needs
/// the file's frame, the probe of the original.
struct Fetched {
    /// The original's stamp from before anything was read.
    stamp: Option<FileStamp>,
    /// Whether the original's stamp changed before the worker finished reading.
    stamp_changed: bool,
    /// The packet ([`acquire_packet`]); an error is the reason, as text.
    read: std::result::Result<Option<PacketRead>, String>,
    probe: OriginalProbe,
}

/// Final stamp checks for a paced read running off the UI thread before committing.
struct Validation {
    reads: Vec<Read>,
    lookups: Vec<SidecarLookup>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    result: Receiver<Vec<bool>>,
}

/// A photo's files being read on a worker thread for a read (the packet, its orientation and, where its crop or
/// saved Upright needs the file's frame, a probe of the original): the job is pumped on the session thread, once a
/// frame, and a raw's packet or orientation is read from the whole file.
struct Probing {
    /// The photo as it was when the worker started, which the packet was parsed for.
    photo: Arc<Photo>,
    /// Where the worker was told to look for the sidecar.
    lookup: SidecarLookup,
    result: Receiver<Fetched>,
}

/// What [`FolderMetadataJob::advance`] did.
enum Step {
    /// A photo is done and more are left.
    More,
    /// A worker is still reading the next photo's files: nothing to do until it is done.
    Waiting,
    /// Every photo is done, or the job was stopped.
    Done,
}

/// The sidecar of a photo, read: the file's stamp from before the read, the op, where it was read from and its warnings.
/// `None`: there is none.
type SidecarOp = Option<(Option<FileStamp>, Op, PathBuf, Vec<crate::import::ImportWarning>)>;

/// Why a photo is left unread when it was edited, or updated in the background, after its sidecar was read.
pub(crate) const CHANGED_WHILE_READ: &str =
    "the photo changed while the folder was being read (an edit, an update made in the background, or another sidecar became its own): read it again";

/// Whether the catalog says the same of the photo's file in `a` and `b` (a reload in between changes this).
pub(crate) fn same_file_facts(a: &Photo, b: &Photo) -> bool {
    a.content_hash == b.content_hash && a.file_size == b.file_size && (a.width, a.height) == (b.width, b.height) && a.preview_only == b.preview_only
}

/// The files of `photo` read on a worker thread: [`acquire_packet`], then [`OriginalProbe::for_packet`]. `None` when
/// no thread can be started (the web has none).
fn fetch_on_worker(
    photo: Arc<Photo>,
    path: String,
    lookup: SidecarLookup,
    probes: (Option<FileProbe>, Option<FileProbe>),
    known: Option<(u32, u32, lightcraft_meta::Orientation)>,
) -> Option<Receiver<Fetched>> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lc-folder-read".into())
        .spawn(move || {
            let stamp = FileStamp::read(&path);
            // (a panic is this photo's error, which the job goes on after)
            let (read, probe) = crate::guard::catch("reading the photo's metadata", || {
                let read = acquire_packet(&photo, lookup, lookup.region_frame);
                let probe = match &read {
                    Ok(Some(read)) => OriginalProbe::for_packet(read, probes.0.as_ref(), probes.1.as_ref(), known),
                    _ => OriginalProbe::default(),
                };
                (read, probe)
            })
            .unwrap_or_else(|e| (Err(e), OriginalProbe::default()));
            let stamp_changed = FileStamp::read(&path) != stamp;
            // (nobody is left to tell when the job was stopped or dropped meanwhile)
            let _ = send.send(Fetched { stamp, stamp_changed, read, probe });
        })
        .ok()?;
    Some(receive)
}

/// A photo to do and the file it had when the job was planned (a photo removed, moved or relinked
/// meanwhile is reported in `failed`, not written under another file's name).
struct Item {
    id: PhotoId,
    path: String,
}

/// What the job needs from the whole library, worked out when it is planned and again at the next
/// photo after the catalog changed (per photo it would be a pass over the catalog each).
enum Naming {
    /// The owners of the stems the photos share with other files.
    Save(StemOwners),
    /// Where to look for the sidecar of each item, in order.
    Read(Vec<SidecarLookup>),
}

/// A photo read: its catalog entry as it was then, and what came of the file. The op is dropped
/// at [`FolderMetadataJob::finish`] when the photo is no longer that entry.
struct Read {
    id: PhotoId,
    photo: Arc<Photo>,
    /// The file's stamp from before the read, checked again at [`FolderMetadataJob::finish`] (#7186).
    stamp: Option<FileStamp>,
    /// Where its sidecar was looked for.
    lookup: SidecarLookup,
    op: Op,
    from: String,
    /// What reading its sidecar had to say; reported only when the read is committed.
    warnings: Vec<crate::import::ImportWarning>,
    /// The sidecar named a profile made for another camera, so the photo kept its own: counted as `keptOwnProfile` by
    /// the command that commits the read, not by the pump that happened to read the file.
    kept_own_profile: bool,
}

/// How long a background job may wait without a `folder.metadataPump` before the next folder command ends it:
/// a client that started one and never pumps it (the app doesn't yet) must not block every later folder command.
const IDLE_LIMIT: Duration = Duration::from_secs(60);

/// Whether the photo is still as it was when its sidecar was read, as far as that read goes: the fields a read of a
/// sidecar sets are as they were, and the photo is in the library and has the file it had. Any other change (the
/// engine's own bookkeeping, such as a focus scan or an as-shot white balance read) leaves the read valid.
pub(crate) fn unchanged_for_read(now: &Arc<Photo>, then: &Arc<Photo>) -> bool {
    Arc::ptr_eq(now, then)
        || (now.in_library()
            && now.source == then.source
            && now.rating == then.rating
            && now.flag == then.flag
            && now.label == then.label
            && now.meta == then.meta
            && now.captured == then.captured
            && now.sidecar_read_profile == then.sidecar_read_profile
            && now.develop == then.develop)
}

/// A folder's metadata save or read in progress: planned without touching the disk, advanced one
/// photo per [`FolderMetadataJob::step`], ended by [`FolderMetadataJob::finish`]. Dropping it
/// ends its row in the activity stack and abandons what a read had gathered.
pub struct FolderMetadataJob {
    direction: Direction,
    items: Vec<Item>,
    next: usize,
    task: TaskGuard,
    naming: Naming,
    /// The catalog revision `naming` was worked out at.
    revision: u64,
    /// The library's sidecar naming and region frame `naming` was worked out with (`library.xmpPreferences` changes them
    /// without a catalog change).
    prefs: (SidecarNaming, lightcraft_meta::RegionFrame),
    /// When the job was planned or last pumped ([`IDLE_LIMIT`]).
    last_active: web_time::Instant,
    cancelled: bool,
    written: Vec<String>,
    merged: Vec<String>,
    backups: Vec<Value>,
    reads: Vec<Read>,
    /// The next photo's files, being read for a paced read.
    probing: Option<Probing>,
    /// Final stamp checks running off the UI thread after all photos of a paced read finished.
    validating: Option<Validation>,
    warnings: Vec<crate::import::ImportWarning>,
    failed: Vec<Value>,
}

impl FolderMetadataJob {
    /// The job for the library photos in `folder` and the folders inside it. No file is touched.
    pub fn plan(s: &Session, direction: Direction, folder: &str) -> Result<FolderMetadataJob> {
        let c = direction.command();
        // as given, like every folder command: a folder named with a space at its edge is not its neighbor
        if folder.trim().is_empty() || lightcraft_catalog::query::folder_key(folder).is_empty() {
            return Err(bad(c, "`path` must be a folder from library.folders"));
        }
        let filter = Filter { library_folder: Some(folder.to_string()), ..Default::default() };
        let ids = s.catalog.query(&filter, &Sort::default());
        if ids.is_empty() {
            return Err(bad(c, format!("{folder}: no photo in the library was imported from it")));
        }
        let items: Vec<Item> = ids
            .iter()
            .filter_map(|id| {
                let p = s.catalog.photo(*id)?;
                match &p.source {
                    Source::File { path } if p.copy_of.is_none() => Some(Item { id: *id, path: path.clone() }),
                    _ => None,
                }
            })
            .collect();
        if items.is_empty() {
            return Err(bad(c, format!("{folder}: its photos have no file of their own")));
        }
        let ids: Vec<PhotoId> = items.iter().map(|i| i.id).collect();
        let naming = match direction {
            Direction::Save => Naming::Save(StemOwners::among(&s.catalog, &ids)),
            Direction::Read => Naming::Read(s.sidecar_lookups(&ids)),
        };
        let (kind, label) = match direction {
            Direction::Save => ("saveMetadata", "Saving metadata to files"),
            Direction::Read => ("readMetadata", "Reading metadata from files"),
        };
        let task = s.activity.start(kind, label, Cancel::Yes);
        task.progress(0, items.len() as u64);
        Ok(FolderMetadataJob {
            direction,
            items,
            next: 0,
            task,
            naming,
            revision: s.catalog.revision,
            prefs: (s.xmp.naming, s.xmp.region_frame),
            last_active: web_time::Instant::now(),
            cancelled: false,
            written: Vec::new(),
            merged: Vec::new(),
            backups: Vec::new(),
            reads: Vec::new(),
            probing: None,
            validating: None,
            warnings: Vec::new(),
            failed: Vec::new(),
        })
    }

    /// Makes the job look as if nobody had pumped it for longer than [`IDLE_LIMIT`].
    #[cfg(test)]
    pub(crate) fn pretend_idle(&mut self) {
        if let Some(then) = web_time::Instant::now().checked_sub(IDLE_LIMIT + Duration::from_secs(1)) {
            self.last_active = then;
        }
    }

    /// The photos the folder held when the job was planned.
    pub fn total(&self) -> usize {
        self.items.len()
    }

    /// The photos done so far (failed ones included).
    pub fn done(&self) -> usize {
        self.next
    }

    /// The row in the activity stack.
    pub fn task_id(&self) -> u64 {
        self.task.id()
    }

    /// Does the next photo, reading whatever it takes before it returns. Returns whether there is
    /// more to do: `false` once every photo is done or the row's ✕ was pressed (checked before each
    /// photo, so the one in hand always finishes).
    pub fn step(&mut self, s: &mut Session) -> bool {
        matches!(self.advance(s, false), Step::More)
    }

    /// [`Self::step`]; `paced` for a job pumped once a frame, which doesn't block on a look at an
    /// photo's files: a worker does it, and until it is done this returns [`Step::Waiting`] (a job
    /// stopped meanwhile leaves that photo undone).
    fn advance(&mut self, s: &mut Session, paced: bool) -> Step {
        if self.cancelled {
            return Step::Done;
        }
        if self.task.is_cancelled() {
            self.cancelled = true;
            return Step::Done;
        }
        // a file imported or relinked since may now share a stem with these photos, and the library's naming may have
        // changed: name from the catalog and the preferences as they are
        if self.revision != s.catalog.revision || self.prefs != (s.xmp.naming, s.xmp.region_frame) {
            let ids: Vec<PhotoId> = self.items.iter().map(|i| i.id).collect();
            self.naming = match &self.naming {
                Naming::Save(_) => Naming::Save(StemOwners::among(&s.catalog, &ids)),
                Naming::Read(_) => Naming::Read(s.sidecar_lookups(&ids)),
            };
            self.revision = s.catalog.revision;
            self.prefs = (s.xmp.naming, s.xmp.region_frame);
        }
        let Some(item) = self.items.get(self.next) else { return Step::Done };
        let id = item.id;
        if let Some(name) = std::path::Path::new(&item.path).file_name() {
            self.task.detail(&name.to_string_lossy());
        }
        let in_place = s.catalog.photo(id).is_some_and(|p| p.in_library() && matches!(&p.source, Source::File { path } if *path == item.path));
        if !in_place {
            self.probing = None;
            self.failed.push(json!({"id": id.0, "error": "the photo was deleted, moved or relinked while the folder was being done"}));
        } else {
            match &self.naming {
                Naming::Save(owners) => match s.save_sidecar_with(id, owners) {
                    Ok(r) => {
                        let path = r.path.display().to_string();
                        if r.merged {
                            self.merged.push(path.clone());
                        }
                        if let Some(b) = r.backup {
                            self.backups.push(json!({"path": path, "backup": b.display().to_string()}));
                        }
                        self.written.push(path);
                        // the save's own catalog change (the photo's sidecar read profile) moves no stem: the naming stands
                        self.revision = s.catalog.revision;
                    }
                    Err(e) => {
                        self.revision = s.catalog.revision;
                        self.failed.push(json!({"id": id.0, "error": e.to_string()}));
                    }
                },
                Naming::Read(lookups) => {
                    let lookup = lookups.get(self.next).copied().unwrap_or_else(|| s.sidecar_lookup(id));
                    let photo = s.catalog.photo(id).cloned();
                    let Poll::Ready(read) = self.read_sidecar(s, id, lookup, paced) else { return Step::Waiting };
                    // (the read noted it for the running command; take it back: it counts when the read is committed)
                    let kept = s.take_kept_own_profile();
                    for other in kept.iter().filter(|k| **k != id) {
                        s.note_kept_own_profile(*other);
                    }
                    match (read, photo) {
                        (Ok(Some((stamp, op, from, warnings))), Some(photo)) => {
                            self.reads.push(Read {
                                id,
                                photo,
                                stamp,
                                lookup,
                                op,
                                from: from.display().to_string(),
                                warnings,
                                kept_own_profile: kept.contains(&id),
                            });
                        }
                        (Ok(_), None) | (Ok(None), _) => self.failed.push(json!({"id": id.0, "error": "no XMP sidecar or embedded XMP"})),
                        (Err(e), _) => self.failed.push(json!({"id": id.0, "error": e.to_string()})),
                    }
                }
            }
        }
        self.next = self.next.saturating_add(1);
        self.task.progress(self.next as u64, self.items.len() as u64);
        if self.next < self.items.len() { Step::More } else { Step::Done }
    }

    /// Reads the sidecar of photo `id` as Read Metadata from File does, except that the original is
    /// only probed where the packet's crop or saved Upright needs its frame, and then only read and
    /// hashed where it may have changed ([`OriginalProbe::of`]; a changed file is reloaded, so that
    /// the frame and the pixels agree). A paced read does all of the file work on one worker: the packet
    /// (a raw without a sidecar is read whole for it), the orientation of the file and the probe, and
    /// the step merges what the worker brought, reading nothing again. `Pending` while the worker works.
    fn read_sidecar(&mut self, s: &Session, id: PhotoId, lookup: SidecarLookup, paced: bool) -> Poll<Result<SidecarOp>> {
        let photo = s.catalog.photo(id);
        let fetched = match self.probing.take() {
            None => None,
            Some(probing) => match probing.result.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.probing = Some(probing);
                    return Poll::Pending;
                }
                // (another worker would most likely end the same way, again and again)
                Err(TryRecvError::Disconnected) => {
                    return Poll::Ready(Err(EngineError::Other("reading the photo's files stopped before it was done".into())));
                }
                Ok(fetched) => {
                    // what was read no longer says what the file or the catalog holds
                    let stale = photo.is_none_or(|now| !same_file_facts(now, &probing.photo)) || fetched.stamp_changed;
                    if stale {
                        return Poll::Ready(Err(EngineError::Other("the file changed while it was being read: read it again".into())));
                    }
                    // an edit made while the worker read: the op is built on the photo as it is now, so the sidecar would
                    // replace the edit, and the check at the end would see nothing changed since the read
                    if photo.is_none_or(|now| !unchanged_for_read(now, &probing.photo)) {
                        return Poll::Ready(Err(EngineError::Other(CHANGED_WHILE_READ.into())));
                    }
                    // the packet was read from another place (the sidecar naming changed) or parsed for another photo
                    // (its kind or white balance scale): the files are read again
                    let outdated = photo.is_none_or(|now| {
                        probing.lookup != lookup
                            || now.kind != probing.photo.kind
                            || crate::crs::Target::for_photo(now) != crate::crs::Target::for_photo(&probing.photo)
                    });
                    (!outdated).then_some(fetched)
                }
            },
        };
        let (stamp, read, found) = match fetched {
            Some(Fetched { stamp, read, probe, .. }) => (stamp, read.map_err(EngineError::Other), probe),
            None => {
                if paced
                    && let Some(photo) = photo
                    && let Source::File { path } = &photo.source
                    && let Some(result) = fetch_on_worker(
                        photo.clone(),
                        path.clone(),
                        lookup,
                        (s.media.frame_probe.clone(), s.media.file_probe.clone()),
                        s.known_frame(photo),
                    )
                {
                    self.probing = Some(Probing { photo: photo.clone(), lookup, result });
                    return Poll::Pending;
                }
                let stamp = photo.and_then(|p| match &p.source {
                    Source::File { path } => FileStamp::read(path),
                    _ => None,
                });
                let read = s.read_sidecar_packet(id, lookup);
                let found = match &read {
                    Ok(Some(read)) => {
                        let known = photo.and_then(|p| s.known_frame(p));
                        OriginalProbe::for_packet(read, s.media.frame_probe.as_ref(), s.media.file_probe.as_ref(), known)
                    }
                    _ => OriginalProbe::default(),
                };
                if let Some(Source::File { path }) = photo.map(|p| &p.source)
                    && FileStamp::read(path) != stamp
                {
                    return Poll::Ready(Err(EngineError::Other("the file changed while it was being read: read it again".into())));
                }
                (stamp, read, found)
            }
        };
        match read {
            Ok(Some(read)) => Poll::Ready(s.sidecar_packet_op(id, read, found).map(|(op, from, warnings)| Some((stamp, op, from, warnings)))),
            Ok(None) => Poll::Ready(Ok(None)),
            Err(e) => Poll::Ready(Err(e)),
        }
    }

    /// Spawn a cancellable worker to verify the final file stamps for `self.reads` off the UI
    /// thread. Falls back to finishing inline only if a worker thread cannot be spawned.
    fn start_validation(&mut self, s: &Session) {
        let reads = std::mem::take(&mut self.reads);
        if reads.is_empty() {
            return;
        }
        let lookups = s.sidecar_lookups(&reads.iter().map(|r| r.id).collect::<Vec<_>>());
        let checks: Vec<(String, Option<FileStamp>)> = reads
            .iter()
            .map(|r| {
                let path = match &r.photo.source {
                    Source::File { path } => path.clone(),
                    _ => String::new(),
                };
                (path, r.stamp.clone())
            })
            .collect();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (send, result) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("lc-folder-validate".into())
            .spawn(move || {
                let flags = crate::sync::check_sidecar_stamps(&checks, &worker_cancel);
                let _ = send.send(flags);
            })
            .is_ok()
        {
            self.validating = Some(Validation { reads, lookups, cancel, result });
        } else {
            self.reads = reads;
        }
    }

    #[cfg(test)]
    pub(crate) fn install_blocked_validation(&mut self, s: &Session) -> (Arc<std::sync::atomic::AtomicBool>, std::sync::mpsc::Sender<Vec<bool>>) {
        let reads = std::mem::take(&mut self.reads);
        let lookups = s.sidecar_lookups(&reads.iter().map(|r| r.id).collect::<Vec<_>>());
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (send, result) = std::sync::mpsc::channel();
        self.validating = Some(Validation { reads, lookups, cancel: cancel.clone(), result });
        (cancel, send)
    }

    /// Ends the job: a read commits what it read as one undo step, except for a photo that was
    /// edited, deleted or moved since its file was read, or whose own sidecar is another one now (the naming preference
    /// changed, or a file that owns the shared one was imported): it goes to `failed`. The result is
    /// `{total, done, cancelled, written, merged, backups, failed}` for a save and
    /// `{total, done, cancelled, read, failed, warnings?}` for a read.
    pub fn finish(mut self, s: &mut Session) -> Result<Value> {
        if let Some(v) = self.validating.take() {
            v.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            return self.finish_inner(s, v.reads, v.lookups, Some(&[]));
        }
        let reads = std::mem::take(&mut self.reads);
        let lookups = s.sidecar_lookups(&reads.iter().map(|r| r.id).collect::<Vec<_>>());
        self.finish_inner(s, reads, lookups, None)
    }

    fn finish_inner(mut self, s: &mut Session, reads: Vec<Read>, lookups: Vec<SidecarLookup>, stamps_ok: Option<&[bool]>) -> Result<Value> {
        let (total, done, cancelled) = (self.items.len(), self.next, self.cancelled);
        let mut result = match self.direction {
            Direction::Save => json!({"written": self.written, "merged": self.merged, "backups": self.backups, "failed": self.failed}),
            Direction::Read => {
                let mut ops = Vec::new();
                let mut read = Vec::new();
                let mut kept = Vec::new();
                for (i, (r, lookup)) in reads.into_iter().zip(lookups).enumerate() {
                    let valid = r.lookup == lookup
                        && s.catalog.photo(r.id).is_some_and(|now| {
                            unchanged_for_read(now, &r.photo)
                                && same_file_facts(now, &r.photo)
                                && match stamps_ok {
                                    Some(flags) => flags.get(i).copied().unwrap_or(false),
                                    None => matches!(&now.source, Source::File { path } if FileStamp::read(path) == r.stamp),
                                }
                        });
                    if valid {
                        ops.push(r.op);
                        if r.kept_own_profile {
                            kept.push(r.id);
                        }
                        self.warnings.extend(r.warnings);
                        read.push(json!({"id": r.id.0, "from": r.from}));
                    } else {
                        self.failed.push(json!({"id": r.id.0, "error": CHANGED_WHILE_READ}));
                    }
                }
                if !ops.is_empty() {
                    s.commit_keeping_wb("Read Metadata from Files", Op::Batch { ops })?;
                    // the photos of this read that kept their own profile are said by the command that commits it
                    for id in kept {
                        s.note_kept_own_profile(id);
                    }
                    // the sidecars just read are not written back (see the module docs)
                    s.skip_auto_write = true;
                }
                let mut r = json!({"read": read, "failed": self.failed});
                if !self.warnings.is_empty() {
                    r["warnings"] = serde_json::to_value(&self.warnings).unwrap_or_default();
                }
                r
            }
        };
        result["total"] = json!(total);
        result["done"] = json!(done);
        result["cancelled"] = json!(cancelled);
        Ok(result)
    }
}

/// `folder.saveMetadata` / `folder.readMetadata`: plan, then either hand the job to the session
/// (`background`) or do it all now.
fn run(s: &mut Session, p: &Value, direction: Direction) -> Result<Value> {
    let c = direction.command();
    let folder = str_param(p, "path").ok_or_else(|| bad(c, "missing `path`"))?;
    let background =
        p.get("background").map(|v| v.as_bool().ok_or_else(|| bad(c, "`background` must be true or false"))).transpose()?.unwrap_or(false);
    // a waiting job whose row was stopped, or that nobody has pumped for a while, has nobody left to end it when no
    // frontend pumps: end it here. Its own failure is its result's loss, not this command's.
    if let Some(stopped) = s.folder_metadata.take_if(|j| j.task.is_cancelled() || j.last_active.elapsed() >= IDLE_LIMIT)
        && let Err(e) = stopped.finish(s)
    {
        log::warn!("{c}: ending the earlier folder job failed: {e}");
    }
    if s.folder_metadata.is_some() {
        return Err(bad(c, "a folder's metadata is already being saved or read: let it finish, or stop it in the activity stack"));
    }
    let mut job = FolderMetadataJob::plan(s, direction, folder)?;
    if background {
        let total = job.total();
        s.folder_metadata = Some(job);
        return Ok(json!({"started": true, "total": total}));
    }
    while job.step(s) {}
    job.finish(s)
}

/// Poll an in-flight off-thread validation for `pump` within `budget`.
fn pump_validation(s: &mut Session, mut job: FolderMetadataJob, v: Validation, began: web_time::Instant, budget: Duration) -> Result<Value> {
    if job.task.is_cancelled() {
        job.cancelled = true;
        v.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        return Ok(json!({"running": false, "result": job.finish_inner(s, v.reads, v.lookups, Some(&[]))?}));
    }
    loop {
        match v.result.try_recv() {
            Ok(flags) => return Ok(json!({"running": false, "result": job.finish_inner(s, v.reads, v.lookups, Some(&flags))?})),
            Err(TryRecvError::Disconnected) => {
                return Ok(json!({"running": false, "result": job.finish_inner(s, v.reads, v.lookups, Some(&[]))?}));
            }
            Err(TryRecvError::Empty) if began.elapsed() >= budget => {
                let status = json!({"running": true, "done": job.done(), "total": job.total()});
                job.validating = Some(v);
                s.folder_metadata = Some(job);
                return Ok(status);
            }
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// `folder.metadataPump`: does photos of the background job for about `budgetMs`, and ends it when
/// the last is done or its row was stopped.
fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(10).clamp(0, 1000));
    let Some(mut job) = s.folder_metadata.take() else { return Ok(json!({"running": false})) };
    let began = web_time::Instant::now();
    job.last_active = began;
    if let Some(v) = job.validating.take() {
        return pump_validation(s, job, v, began, budget);
    }
    // (the job is out of the session while it works, so a panic below drops it and its row)
    let more = loop {
        match job.advance(s, true) {
            Step::Done => break false,
            Step::More | Step::Waiting if began.elapsed() >= budget => break true,
            // most looks at a file are short: wait for the worker within the budget
            Step::Waiting => std::thread::sleep(Duration::from_millis(1)),
            Step::More => {}
        }
    };
    if more {
        let status = json!({"running": true, "done": job.done(), "total": job.total()});
        s.folder_metadata = Some(job);
        return Ok(status);
    }
    if job.direction == Direction::Read && !job.reads.is_empty() && !job.task.is_cancelled() {
        job.start_validation(s);
        if job.validating.is_some() {
            let status = json!({"running": true, "done": job.done(), "total": job.total()});
            s.folder_metadata = Some(job);
            return Ok(status);
        }
    }
    Ok(json!({"running": false, "result": job.finish(s)?}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "folder.saveMetadata",
            "Save Metadata to Files",
            [],
            None,
            "{path, background?: false} — as photo.saveMetadataToFile for every library photo imported from the folder or a folder inside it (not Local-only browse records, Recently Deleted or virtual copies), with a row in the activity stack (`saveMetadata`); a photo whose file can't be written lands in `failed` and the rest go on. Plain, it does every photo before it returns → {total, done, cancelled, written: [path], merged: [path], backups: [{path, backup}], failed: [{id, error}]}. With `background: true` it only plans the work → {started, total}; each `folder.metadataPump` call (the caller repeats it; the app doesn't yet) then does it a few milliseconds at a time, and the row's × or `activity.cancel` stops it (the sidecars already written stay); a job nobody pumps for a minute is ended by the next folder command",
            always,
            |s, p| run(s, p, Direction::Save)
        ),
        cmd!(
            "folder.readMetadata",
            "Read Metadata from Files",
            [],
            None,
            "{path, background?: false} — as photo.readMetadataFromFile for every library photo imported from the folder or a folder inside it (not Local-only browse records, Recently Deleted or virtual copies), with a row in the activity stack (`readMetadata`): one undo step, never writes the sidecars it reads, even with auto-write on; a photo without a readable sidecar lands in `failed` and the rest go on, and so does one edited while a background read ran. Plain, it does every photo before it returns → {total, done, cancelled, read: [{id, from}], failed: [{id, error}], warnings?}. With `background: true` it only plans the work → {started, total}; `folder.metadataPump` then does it, and a stopped read (or one nobody pumps for a minute) commits what it had read when the next folder command ends it",
            always,
            |s, p| run(s, p, Direction::Read)
        ),
        cmd!(
            query "folder.metadataPump",
            "Save or Read Folder Metadata in the Background",
            [],
            None,
            "{budgetMs?: 10} → {running: false} when no background job is waiting, {running: true, done, total} while one is, or {running: false, result} with the job's result (as the plain command's) when it ended — cheap enough to call every frame: does photos for about `budgetMs` (0–1000; at least one photo of a save is done; a read's photo is read by a worker, which the call waits for within its budget, so a short budget may only start it: call again) and ends the job after the last, or at the next call after its row was stopped",
            always,
            pump
        ),
    ]
}
