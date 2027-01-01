//! The exports that wait their turn, kept across restarts in the library's `export-queue.json` (issue #7310).
//!
//! An export asked for while another runs waits in the app's memory, its photos already prepared. What is kept of it
//! here is enough to prepare it again: each photo's settings as they were when it was queued, the names worked out
//! then, the options and the destination. A batch read from the file is *held*: it is listed, and starts only when the
//! person asks. A batch of this session that still waits is *waiting*: its record goes when the export leaves the line.
//! A held batch that is started while another export runs is waiting again; quitting holds every waiting one.
//!
//! The file is hostile input: it is read under a size cap, a damaged one is set aside, batches are checked one by one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::options::DestinationMode;
use super::params::never_in_a_name;
use super::prepare::prepare_kept;
use super::{Destination, ExportOptions, PreparedExport};

/// The file's name, in the library folder.
pub const FILE: &str = "export-queue.json";
/// The format this build writes, and the newest it reads. A batch's options are read as `app.export` reads its
/// params, unknown keys refused: a change that adds an export option raises this, so that an older build leaves the
/// file alone instead of taking its batches for damaged ones.
pub const VERSION: u64 = 1;
/// The most batches kept: as many as the app lets wait in line.
pub const MAX_HELD_BATCHES: usize = crate::activity::MAX_WAITING;
/// The most photos of a batch kept. A batch is written and, when it is listed, checked photo by photo.
pub const MAX_BATCH_PHOTOS: usize = 10_000;
/// The longest file read or written, in bytes. The file is written whole each time a batch starts or stops waiting,
/// and takes several times its length in memory while it is read.
pub const MAX_FILE_BYTES: usize = 32 << 20;
/// The largest batch id: what every JSON reader holds exactly.
const MAX_ID: u64 = (1 << 53) - 1;
/// The most waiting batches remembered of libraries that were closed meanwhile; past it the oldest are forgotten, and
/// show as held when their library opens again.
const MAX_AWAY: usize = 10 * MAX_HELD_BATCHES;

/// A kept batch: what it takes to export it as it was queued.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptBatch {
    /// Its number in this library, never given again.
    pub id: u64,
    /// When it was queued (RFC 3339, UTC).
    pub queued_at: String,
    #[serde(with = "as_params")]
    pub options: ExportOptions,
    /// The destination ([`Destination`]).
    pub dir: String,
    pub exact: Option<String>,
    /// The destination folder was there when it was queued (an export makes one that wasn't).
    pub dir_existed: bool,
    /// What was said about the `{album}` of its subfolder.
    pub warning: Option<String>,
    pub photos: Vec<KeptPhoto>,
}

/// A batch's options in the file: the params of `app.export`, held to all that the command refuses.
mod as_params {
    use super::{Deserialize, ExportOptions, Serialize, Value};

    pub(super) fn serialize<S: serde::Serializer>(o: &ExportOptions, s: S) -> Result<S::Ok, S::Error> {
        o.to_json().serialize(s)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ExportOptions, D::Error> {
        ExportOptions::from_params(&Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

/// A photo of a [`KeptBatch`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptPhoto {
    pub photo: PhotoId,
    /// The names worked out when it was queued, as in [`PreparedExport`].
    pub file_name: String,
    pub subfolder: String,
    pub source_dir: Option<String>,
    /// The original's path then: what names a photo that has left the library.
    pub original: Option<String>,
    /// The settings it is exported with. `None`: the photo had left the library already.
    pub settings: Option<Arc<DevelopSettings>>,
}

impl KeptBatch {
    pub fn destination(&self) -> Destination {
        Destination { dir: self.dir.clone(), exact: self.exact.clone() }
    }

    /// Why this can't be a batch of ours: what a file from elsewhere is checked for, and what isn't written either.
    fn check(&self) -> Result<(), String> {
        if !(1..=MAX_ID).contains(&self.id) {
            return Err("its number is out of range".into());
        }
        if self.photos.is_empty() {
            return Err("it has no photos".into());
        }
        if self.photos.len() > MAX_BATCH_PHOTOS {
            return Err(format!("it has {} photos, and at most {MAX_BATCH_PHOTOS} are kept", self.photos.len()));
        }
        self.destination().validate_count(self.photos.len())?;
        if chrono::DateTime::parse_from_rfc3339(&self.queued_at).is_err() {
            return Err("its time isn't a date".into());
        }
        // (the subfolder is cleaned where it is used; the name is joined to the folder as it is)
        match self.photos.iter().find(|p| !is_plain_name(&p.file_name)) {
            Some(p) => Err(format!("`{}` isn't a file name", p.file_name)),
            None => Ok(()),
        }
    }
}

/// A name that stays in the folder it is joined to, as [`ExportOptions::file_name_for`] makes them.
fn is_plain_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(never_in_a_name)
}

/// Photo `p` with the settings an export was queued with in place of its own.
pub(crate) fn as_queued(p: &Photo, settings: &Arc<DevelopSettings>) -> Photo {
    Photo { develop: settings.clone(), ..p.clone() }
}

/// What stands in the way of a kept batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProblemKind {
    /// The photo isn't in the library any more.
    PhotoGone,
    /// The photo's original can't be found.
    OriginalMissing,
    /// The folder it goes to was there when it was queued and is gone.
    DestinationMissing,
}

/// A [`ProblemKind`] of a batch: which photo (none for a folder) and the path that is missing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub kind: ProblemKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo: Option<PhotoId>,
    pub path: String,
}

struct Entry {
    batch: Arc<KeptBatch>,
    /// The cancel flag of the export of this session that stands behind it: it is waiting
    /// ([`crate::Session::hold_export`], [`crate::Session::resume_held_export`]). `None`: it is held.
    waiting: Option<Arc<AtomicBool>>,
}

/// A waiting batch whose library was closed while it waited.
struct Away {
    library: PathBuf,
    id: u64,
    cancel: Arc<AtomicBool>,
    /// It left the line since: its record goes when the library opens again.
    released: bool,
}

/// The kept batches of the open library, in the order queued.
#[derive(Default)]
pub struct ExportQueue {
    entries: Vec<Entry>,
    /// The highest id given: no id is given twice, in the library or, of batches that wait, in this session.
    last_id: u64,
    away: Vec<Away>,
    /// Why the library's file wasn't read, or can't be written.
    not_read: Option<String>,
}

/// The batches of a file, and how many were left out.
pub(crate) struct ReadQueue {
    batches: Vec<KeptBatch>,
    next_id: u64,
    pub(crate) dropped: usize,
}

/// Why a file that is JSON isn't read.
pub(crate) enum Unread {
    /// A newer version wrote it.
    Newer(u64),
    Damaged(&'static str),
}

/// Read the content of a file, batch by batch.
pub(crate) fn read(mut file: Value) -> Result<ReadQueue, Unread> {
    match file.get("version").and_then(Value::as_u64) {
        Some(1..=VERSION) => {}
        Some(newer) if newer > VERSION => return Err(Unread::Newer(newer)),
        _ => return Err(Unread::Damaged("it has no version")),
    }
    let next_id = file.get("nextId").and_then(Value::as_u64).filter(|n| *n <= MAX_ID).unwrap_or(1);
    let Some(Value::Array(items)) = file.get_mut("batches").map(Value::take) else {
        return Err(Unread::Damaged("it has no list of batches"));
    };
    let total = items.len();
    let mut seen = HashSet::new();
    let batches: Vec<KeptBatch> = items
        .into_iter()
        .filter_map(|v| serde_json::from_value::<KeptBatch>(v).ok())
        .filter(|b| b.check().is_ok() && seen.insert(b.id))
        .take(MAX_HELD_BATCHES)
        .collect();
    Ok(ReadQueue { dropped: total - batches.len(), batches, next_id })
}

impl ExportQueue {
    /// The library in `closed` is left: what waits is remembered for when it opens again, the rest is its file's.
    pub(crate) fn leave(&mut self, closed: Option<&Path>) {
        let waiting = std::mem::take(&mut self.entries).into_iter().filter_map(|e| Some((e.batch.id, e.waiting?)));
        if let Some(library) = closed {
            self.away.extend(waiting.map(|(id, cancel)| Away { library: library.to_path_buf(), id, cancel, released: false }));
        }
        let excess = self.away.len().saturating_sub(MAX_AWAY);
        self.away.drain(..excess);
        self.not_read = None;
    }

    /// Take over the batches of the library in `dir`. One that waited when that library was closed waits still, and one
    /// that left the line since is dropped. Returns whether any was, so the file is out of date.
    pub(crate) fn adopt(&mut self, dir: &Path, read: ReadQueue) -> bool {
        let highest = read.batches.iter().map(|b| b.id).max().unwrap_or(0);
        self.last_id = self.last_id.max(highest).max(read.next_id.saturating_sub(1));
        self.entries = read.batches.into_iter().map(|b| Entry { batch: Arc::new(b), waiting: None }).collect();
        let before = self.entries.len();
        for away in self.away.extract_if(.., |a| a.library == dir) {
            if away.released {
                self.entries.retain(|e| e.batch.id != away.id);
            } else if let Some(e) = self.entries.iter_mut().find(|e| e.batch.id == away.id) {
                e.waiting = Some(away.cancel);
            }
        }
        self.entries.len() != before
    }

    pub(crate) fn set_not_read(&mut self, why: String) {
        self.not_read = Some(why);
    }

    /// Why the library's file wasn't read or can't be written: nothing is kept then.
    pub fn not_read(&self) -> Option<&str> {
        self.not_read.as_deref()
    }

    /// The file's content.
    pub(crate) fn to_file(&self) -> Result<Vec<u8>, String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct File<'a> {
            version: u64,
            next_id: u64,
            batches: Vec<&'a KeptBatch>,
        }
        let batches = self.entries.iter().map(|e| e.batch.as_ref()).collect();
        let file = File { version: VERSION, next_id: self.last_id.saturating_add(1), batches };
        let bytes = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!("the waiting exports take more than the {} MB that are kept", MAX_FILE_BYTES >> 20));
        }
        Ok(bytes)
    }

    /// Every waiting batch is held from now on: its export is about to be stopped, not given up ([`crate::Session::cancel_tasks_for_quit`]).
    /// The file says nothing of the difference.
    pub(crate) fn hold_waiting(&mut self) {
        for e in &mut self.entries {
            e.waiting = None;
        }
        self.away.clear();
    }

    /// The batches in the order queued, and whether each still waits in this session.
    pub fn batches(&self) -> impl Iterator<Item = (&Arc<KeptBatch>, bool)> {
        self.entries.iter().map(|e| (&e.batch, e.waiting.is_some()))
    }

    /// Remove the entries `gone` picks; returns them.
    fn remove(&mut self, mut gone: impl FnMut(&Entry) -> bool) -> Vec<Entry> {
        self.entries.extract_if(.., |e| gone(e)).collect()
    }
}

fn kept_photo(item: &PreparedExport) -> KeptPhoto {
    KeptPhoto {
        photo: item.photo,
        file_name: item.file_name.clone(),
        subfolder: item.subfolder.clone(),
        source_dir: item.source_dir.clone(),
        original: item.original.clone(),
        settings: item.settings.clone(),
    }
}

/// Now, to the second (RFC 3339, UTC).
fn now() -> String {
    let since = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_secs()).ok().and_then(|s| chrono::DateTime::from_timestamp(s, 0)).unwrap_or_default().to_rfc3339()
}

/// The one folder a batch goes to; `None` when each photo goes to its original's.
fn destination_folder(to: &Destination, o: &ExportOptions) -> Option<String> {
    match &to.exact {
        Some(path) => Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()),
        None => (o.destination_mode == DestinationMode::SpecificFolder).then(|| to.dir.clone()),
    }
    .filter(|d| !d.is_empty())
}

impl crate::Session {
    /// The exports kept in the open library.
    pub fn export_queue(&self) -> &ExportQueue {
        &self.export_queue
    }

    /// Keep an export that starts to wait its turn: the photos as `items` were prepared, going to `to`; `cancel` is the
    /// flag that takes it out of the line. Returns the batch's id for [`Self::release_export`]. An error says why it is
    /// not kept, with nothing changed: the export waits all the same, and is lost when the app quits.
    pub fn hold_export(
        &mut self,
        items: &[PreparedExport],
        o: &ExportOptions,
        to: &Destination,
        warning: Option<&str>,
        cancel: Arc<AtomicBool>,
    ) -> Result<u64, String> {
        if let Some(why) = self.export_queue.not_read() {
            return Err(why.to_string());
        }
        if self.export_queue.entries.len() >= MAX_HELD_BATCHES {
            return Err(format!("at most {MAX_HELD_BATCHES} waiting exports are kept"));
        }
        // (said before each photo's record is made)
        if items.len() > MAX_BATCH_PHOTOS {
            return Err(format!("it has {} photos, and at most {MAX_BATCH_PHOTOS} are kept", items.len()));
        }
        // (what the file would be refused for, or would not give back, isn't written to it)
        if ExportOptions::from_params(&o.to_json()).map_err(|e| e.to_string())? != *o {
            return Err("its options can't be written exactly".into());
        }
        let before = self.export_queue.last_id;
        let exists = self.media.availability.probe();
        let batch = KeptBatch {
            id: before.saturating_add(1),
            queued_at: now(),
            options: o.clone(),
            dir: to.dir.clone(),
            exact: to.exact.clone(),
            dir_existed: !cfg!(target_arch = "wasm32") && destination_folder(to, o).is_some_and(|d| exists(&d)),
            warning: warning.map(str::to_string),
            photos: items.iter().map(kept_photo).collect(),
        };
        batch.check()?;
        let id = batch.id;
        self.export_queue.last_id = id;
        self.export_queue.entries.push(Entry { batch: Arc::new(batch), waiting: Some(cancel) });
        if let Err(e) = self.write_export_queue() {
            self.export_queue.entries.pop();
            self.export_queue.last_id = before;
            return Err(e);
        }
        Ok(id)
    }

    /// The waiting export `id` left the line: it started, was taken out, or could not start. Its record goes, also when
    /// its library was closed meanwhile (then once that opens again in this run of the app). Nothing happens to a batch
    /// that is held, which only [`Self::take_held_export`] and `export.queue.clear` remove; one that waits again
    /// ([`Self::resume_held_export`]) is released like any other.
    pub fn release_export(&mut self, id: u64) {
        if !self.export_queue.remove(|e| e.batch.id == id && e.waiting.is_some()).is_empty() {
            self.save_export_queue();
        } else if let Some(away) = self.export_queue.away.iter_mut().find(|a| a.id == id) {
            away.released = true;
        }
    }

    /// The held batches, in the order queued.
    pub fn held_exports(&self) -> Vec<Arc<KeptBatch>> {
        self.export_queue.batches().filter(|(_, waiting)| !waiting).map(|(b, _)| b.clone()).collect()
    }

    /// Prepare a kept batch to export it as it was queued, whatever was edited since ([`super::prepare_batch`] for the
    /// rest). The batch stays kept: [`Self::take_held_export`] once its export starts, [`Self::resume_held_export`] when
    /// that has to wait its turn.
    pub fn prepare_held_export(&mut self, batch: &KeptBatch) -> Result<Vec<PreparedExport>, String> {
        prepare_kept(self, batch)
    }

    /// The held batch `id` waits behind an export of this session again, its record as it was; `cancel` is the flag that
    /// takes it out of the line, and [`Self::release_export`] says that it left. `false` when no such batch is held.
    /// Nothing is written: the file says nothing of the difference.
    pub fn resume_held_export(&mut self, id: u64, cancel: Arc<AtomicBool>) -> bool {
        let Some(e) = self.export_queue.entries.iter_mut().find(|e| e.batch.id == id && e.waiting.is_none()) else { return false };
        e.waiting = Some(cancel);
        true
    }

    /// The held batch `id` starts: its record goes. `None` when no such batch is held.
    pub fn take_held_export(&mut self, id: u64) -> Option<Arc<KeptBatch>> {
        let taken = self.export_queue.remove(|e| e.batch.id == id && e.waiting.is_none()).pop()?;
        self.save_export_queue();
        Some(taken.batch)
    }

    /// Remove the batch `id`, or all; a waiting one is taken out of the line too. Returns how many there were.
    pub(crate) fn clear_exports(&mut self, id: Option<u64>) -> usize {
        let cleared = self.export_queue.remove(|e| id.is_none_or(|id| e.batch.id == id));
        for cancel in cleared.iter().filter_map(|e| e.waiting.as_ref()) {
            cancel.store(true, Ordering::Relaxed);
        }
        if !cleared.is_empty() {
            self.save_export_queue();
        }
        cleared.len()
    }

    /// What stands in the way of `batch` now: photos that left the library, originals and folders that can't be found.
    /// Asks the disk about each, so it can take a moment on a slow one. In the browser only the photos are looked at.
    pub fn export_problems(&self, batch: &KeptBatch) -> Vec<Problem> {
        let on_disk = !cfg!(target_arch = "wasm32");
        let exists = self.media.availability.probe();
        let gone = |kind, photo, path: &str| Problem { kind, photo, path: path.to_string() };
        let mut problems = Vec::new();
        if on_disk
            && batch.dir_existed
            && let Some(dir) = destination_folder(&batch.destination(), &batch.options)
            && !exists(&dir)
        {
            problems.push(gone(ProblemKind::DestinationMissing, None, &dir));
        }
        let beside_originals = batch.exact.is_none() && batch.options.destination_mode == DestinationMode::SameAsOriginal;
        let mut folders = HashSet::new();
        for kept in batch.photos.iter().take(MAX_BATCH_PHOTOS) {
            let Some(p) = self.catalog.photo(kept.photo).filter(|p| !p.deleted) else {
                problems.push(gone(ProblemKind::PhotoGone, Some(kept.photo), kept.original.as_deref().unwrap_or(&kept.file_name)));
                continue;
            };
            if !on_disk {
                continue;
            }
            if let Source::File { path } = &p.source
                && !exists(path)
            {
                problems.push(gone(ProblemKind::OriginalMissing, Some(kept.photo), path));
            }
            if beside_originals
                && let Some(dir) = kept.source_dir.as_deref().filter(|d| folders.insert(*d))
                && !exists(dir)
            {
                problems.push(gone(ProblemKind::DestinationMissing, None, dir));
            }
        }
        problems
    }
}
