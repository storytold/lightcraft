//! Apple Photos sync (macOS): a rendered copy of chosen photos is kept in the Mac's Photos library, and replaced when
//! the photo is edited again, so Photos (and iCloud Photos behind it) shows the photos as they look in LightCraft.
//! Unlike Export → Add to Apple Photos ([`crate::apple_photos`]), which hands exported files over once, this
//! remembers which picture in Photos is which photo's copy.
//!
//! - **Which photos.** A photo gets a copy when the user asks for it (`applePhotos.keep`) or when it matches the rule in
//!   the settings ([`Auto`]: edited, picked or rated photos). A photo that has a copy keeps it, and the copy follows the
//!   photo, until `applePhotos.remove` takes it out. Removing also keeps the rule from adding it again.
//! - **What is sent.** The photo rendered with its edits through the export pipeline ([`Settings`]: format, quality,
//!   size), with its metadata. Each copy is stamped ([`stamp`]) with what its pixels were made from: the develop
//!   settings, the original's content and the render settings. A photo whose stamp differs from its copy's is out of
//!   date ([`Status::Outdated`]); metadata alone does not make it so, as Photos reads a picture's metadata only when it
//!   is added.
//! - **Where it is kept.** `apple-photos.json` beside the library ([`RECORD_FILE`]), not in the catalog: the ids are
//!   those of this Mac's Photos library and mean nothing anywhere else. Each run first asks Photos which copies are
//!   still there: one deleted in Photos is forgotten, and made again in the same run while its photo is still part of
//!   the sync (LightCraft decides what is in Photos; `applePhotos.remove` is how a photo leaves).
//! - **Offline originals** are left waiting, without an error, until their drive is back.
//! - **Runs** off the caller's thread, one photo after another, with a row in the activity stack ("Syncing with Apple
//!   Photos", n of N, ✕ stops it). The per-frame `applePhotos.pump` takes in what the worker has done, hands it the
//!   next photos (each prepared from the photo as it is then) and, with [`Settings::automatic`] (on unless turned off),
//!   starts a run for the photos that are waiting.
//! - **When an automatic run sends a photo.** The pump is told which photo the user has open for editing: that one is
//!   sent once it has been left, or [`SETTLE_SECS`] after its last change. Another photo edited since the library was
//!   opened is sent [`LEAVE_SECS`] after its last edit; what was left over from before is sent at once. A photo that
//!   failed, or whose run was stopped, is not tried again by itself until it changes; after a run that could not go on,
//!   automatic runs wait for one the user starts.
//! - **Permission.** The first run asks the user for the Photos library through macOS; an automatic run never asks, it
//!   waits until a run the user started has been allowed. It never deletes: macOS asks the user to confirm that.
//!
//! The Photos library is behind [`Library`]: [`System`] in the app (`lightcraft-applephotos`, PhotoKit), a fake in
//! tests. Not in the web build.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

pub use lightcraft_applephotos::{Access, Error as PhotosError, Replacement};
use lightcraft_catalog::{Flag, MediaKind, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use web_time::Instant;

use crate::Session;
use crate::activity::{Cancel, TaskGuard};
use crate::export::{ExportFormat, ExportOptions, PreparedExport, Resize, ResizeMode};

/// The record of the copies, beside the library.
pub const RECORD_FILE: &str = "apple-photos.json";
const RECORD_VERSION: u32 = 1;
/// How long the open photo's last change must be past before an automatic run sends it while the user stays on it:
/// a photo still being worked on is not sent after every slider.
pub const SETTLE_SECS: i64 = 120;
/// The same for a photo that is not open: edits that come one after another (quick develop keys) make one send.
pub const LEAVE_SECS: i64 = 5;
/// How often an idle pump looks for photos an automatic run should send.
pub const AUTO_EVERY: Duration = Duration::from_secs(5);
/// Photos handed to the worker ahead of the one it is on.
const AHEAD: usize = 2;
/// Changes when a render of the same settings would come out differently for sync's own reasons (how it names or tags
/// the file): every copy is then out of date once.
const RENDER_VERSION: u8 = 1;

/// The Photos library a sync talks to. Calls wait for Photos, so they are made on the sync's worker.
pub trait Library: Send + Sync {
    /// Whether the app may use the library; `ask` lets macOS put its question to the user (the first time only).
    fn access(&self, ask: bool) -> Result<Access, PhotosError>;
    /// For each picture id, whether the picture is still in the library.
    fn present(&self, ids: &[String]) -> Result<Vec<bool>, PhotosError>;
    /// The id of the album named `title` (`known`: the id it had last time), made when there is none.
    fn album(&self, known: Option<&str>, title: &str) -> Result<String, PhotosError>;
    /// Add the picture in `file`, into the album with that id; returns the picture's id.
    fn add(&self, file: &Path, album: Option<&str>) -> Result<String, PhotosError>;
    /// Give pictures new content, all or none.
    fn replace(&self, items: &[Replacement]) -> Result<(), PhotosError>;
    /// Delete pictures (the user confirms in macOS).
    fn delete(&self, ids: &[String]) -> Result<(), PhotosError>;
}

/// The Mac's own Photos library (PhotoKit).
pub struct System;

impl Library for System {
    fn access(&self, ask: bool) -> Result<Access, PhotosError> {
        if ask { lightcraft_applephotos::request_access() } else { lightcraft_applephotos::access() }
    }
    fn present(&self, ids: &[String]) -> Result<Vec<bool>, PhotosError> {
        lightcraft_applephotos::present(ids)
    }
    fn album(&self, known: Option<&str>, title: &str) -> Result<String, PhotosError> {
        lightcraft_applephotos::album(known, title)
    }
    fn add(&self, file: &Path, album: Option<&str>) -> Result<String, PhotosError> {
        lightcraft_applephotos::add(file, album)
    }
    fn replace(&self, items: &[Replacement]) -> Result<(), PhotosError> {
        lightcraft_applephotos::replace(items)
    }
    fn delete(&self, ids: &[String]) -> Result<(), PhotosError> {
        lightcraft_applephotos::delete(ids)
    }
}

/// Why there is no Photos library in this session.
pub fn unavailable() -> &'static str {
    if cfg!(target_os = "macos") {
        "Apple Photos isn't connected in this session (it is in the desktop app)"
    } else {
        "Apple Photos is only available on macOS"
    }
}

/// Which photos get a copy without being asked for one by one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Auto {
    /// Only the photos the user chose.
    #[default]
    Chosen,
    /// Photos with edits.
    Edited,
    /// Photos flagged as picks.
    Picked,
    /// Photos rated [`Settings::min_rating`] stars or more.
    Rated,
}

impl Auto {
    pub const ALL: [Auto; 4] = [Auto::Chosen, Auto::Edited, Auto::Picked, Auto::Rated];

    pub fn name(self) -> &'static str {
        match self {
            Auto::Chosen => "chosen",
            Auto::Edited => "edited",
            Auto::Picked => "picked",
            Auto::Rated => "rated",
        }
    }

    pub fn parse(name: &str) -> Option<Auto> {
        Auto::ALL.into_iter().find(|a| a.name() == name)
    }
}

/// The formats a copy can be rendered in: what Photos shows as an ordinary picture.
pub fn formats() -> &'static [ExportFormat] {
    &[ExportFormat::Jpeg]
}

/// A library's Apple Photos sync settings (`prefs.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Send new and changed photos without being asked.
    pub automatic: bool,
    /// Which photos get a copy by the rule.
    pub add: Auto,
    /// The least rating for [`Auto::Rated`] (1 to 5).
    pub min_rating: u8,
    /// The Photos album new copies go into, made when missing (empty: none).
    pub album: String,
    pub format: ExportFormat,
    /// 1 to 100.
    pub quality: u8,
    /// The copy's long edge in pixels (`None`: the photo's own size). Smaller photos are not enlarged.
    pub long_edge: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            automatic: true,
            add: Auto::Chosen,
            min_rating: 1,
            album: "LightCraft".into(),
            format: default_format(),
            quality: 90,
            long_edge: None,
        }
    }
}

fn default_format() -> ExportFormat {
    formats().first().copied().unwrap_or(ExportFormat::Jpeg)
}

impl Settings {
    /// Values a hand-edited or newer `prefs.json` could hold, brought into range.
    pub fn sanitized(mut self) -> Settings {
        self.min_rating = self.min_rating.clamp(1, 5);
        self.quality = self.quality.clamp(1, 100);
        self.long_edge = self.long_edge.filter(|e| *e > 0).map(|e| e.clamp(256, 65_535));
        if !formats().contains(&self.format) {
            self.format = default_format();
        }
        self.album = self.album.trim().chars().filter(|c| !c.is_control()).take(200).collect();
        self
    }

    pub fn is_default(&self) -> bool {
        *self == Settings::default()
    }

    /// How a copy is rendered.
    pub fn export_options(&self) -> ExportOptions {
        ExportOptions {
            format: self.format,
            quality: self.quality,
            resize: self.long_edge.map(|e| Resize { mode: ResizeMode::LongEdge, value: e as f32, height: e, dont_enlarge: true }),
            naming: "{name}".into(),
            ..Default::default()
        }
    }

    /// What of these settings a copy's pixels depend on.
    fn render_key(&self) -> u64 {
        let mut h = Fnv::new();
        h.bytes(&[RENDER_VERSION, self.quality]);
        h.bytes(self.format.extension().as_bytes());
        h.bytes(&self.long_edge.unwrap_or(0).to_le_bytes());
        h.0
    }

    fn matches(&self, p: &Photo) -> bool {
        match self.add {
            Auto::Chosen => false,
            Auto::Edited => p.is_edited(),
            Auto::Picked => p.flag == Flag::Pick,
            Auto::Rated => p.rating >= self.min_rating.max(1),
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "automatic": self.automatic,
            "add": self.add.name(),
            "minRating": self.min_rating,
            "album": self.album,
            "format": self.format.extension(),
            "quality": self.quality,
            "longEdge": self.long_edge,
            "formats": formats().iter().map(|f| f.extension()).collect::<Vec<_>>(),
        })
    }
}

/// 64-bit FNV-1a: the same on every build and platform, unlike `std`'s hasher.
struct Fnv(u64);

impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn bytes(&mut self, buf: &[u8]) {
        for b in buf {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

impl std::io::Write for Fnv {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A hash of develop settings (the costly part of a photo's [`look_key`]).
fn develop_key(develop: &DevelopSettings) -> u64 {
    let mut h = Fnv::new();
    // (serialising settings can't fail; if it ever did, the key would still tell a photo's states apart by the rest)
    let _ = serde_json::to_writer(&mut h, develop);
    h.0
}

/// What a photo's rendered pixels come from, apart from the render settings: its develop settings (`develop`, their
/// [`develop_key`]) and its original.
fn look_key(develop: u64, p: &Photo) -> u64 {
    let mut h = Fnv::new();
    h.bytes(&develop.to_le_bytes());
    match &p.content_hash {
        Some(hash) => h.bytes(hash.as_bytes()),
        None => {
            h.bytes(&p.file_size.to_le_bytes());
            h.bytes(&p.width.to_le_bytes());
            h.bytes(&p.height.to_le_bytes());
        }
    }
    h.0
}

/// The stamp of the copy `p` would get now under `settings`.
pub fn stamp(p: &Photo, settings: &Settings) -> String {
    format!("{:016x}{:016x}", settings.render_key(), look_key(develop_key(&p.develop), p))
}

/// A photo's copy in Photos.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyRecord {
    /// The picture's id in this Mac's Photos library.
    pub asset: String,
    /// What it was rendered from ([`stamp`]).
    pub stamp: String,
    /// When it was last sent (the session's clock, ISO 8601 local time).
    pub at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AlbumRecord {
    id: String,
    title: String,
}

/// `apple-photos.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Record {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    album: Option<AlbumRecord>,
    /// By photo id.
    copies: BTreeMap<u64, CopyRecord>,
    /// Photos the user chose: they get a copy whatever the rule.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    kept: BTreeSet<u64>,
    /// Photos the user removed: they get none, whatever the rule.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    left_out: BTreeSet<u64>,
}

/// How a photo stands with Photos.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Status {
    /// Not part of the sync.
    #[default]
    None,
    /// It should have a copy and has none yet.
    Waiting,
    /// Its copy shows an earlier state of the photo.
    Outdated,
    /// Its copy shows the photo as it is.
    Current,
    /// The last try to send it failed.
    Failed,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::None => "none",
            Status::Waiting => "waiting",
            Status::Outdated => "outdated",
            Status::Current => "current",
            Status::Failed => "failed",
        }
    }
}

/// What a run did (the last one is kept for `applePhotos.status`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub total: u64,
    pub done: u64,
    pub added: u64,
    pub updated: u64,
    pub removed: u64,
    pub failed: u64,
    pub cancelled: bool,
    /// Why the run could not go on (no access to the Photos library, …).
    pub stopped: Option<String>,
    /// The first photo's error, to say with the count.
    pub first_error: Option<String>,
    pub seconds: f64,
    /// Started by itself ([`Settings::automatic`]).
    pub automatic: bool,
}

impl Summary {
    pub fn json(&self) -> Value {
        json!({
            "total": self.total,
            "done": self.done,
            "added": self.added,
            "updated": self.updated,
            "removed": self.removed,
            "failed": self.failed,
            "cancelled": self.cancelled,
            "stopped": self.stopped,
            "firstError": self.first_error,
            "seconds": self.seconds,
            "automatic": self.automatic,
        })
    }
}

/// What the session hands the worker.
enum Work {
    /// Render the photo and add it, or replace `asset` with it.
    Copy { photo: PhotoId, stamp: String, asset: Option<String>, export: Box<PreparedExport> },
    /// Delete these photos' copies.
    Remove(Vec<(PhotoId, String)>),
}

/// What the worker says.
enum Outcome {
    /// These photos' copies are no longer in Photos.
    Missing(Vec<PhotoId>),
    /// The library may be used and the copies were looked for: said once, before any work is answered.
    Ready,
    /// The album new copies go into.
    Album(String),
    Added {
        photo: PhotoId,
        asset: String,
        stamp: String,
    },
    Replaced {
        photo: PhotoId,
        stamp: String,
    },
    Failed {
        photo: PhotoId,
        error: String,
    },
    Removed(Vec<PhotoId>),
    NotRemoved {
        photos: Vec<PhotoId>,
        error: String,
    },
    /// Nothing more can be done: why.
    Stopped(String),
}

struct Job {
    identity: Arc<()>,
    cancel: Arc<AtomicBool>,
    /// `None` once everything has been handed over (the worker ends when it has done it).
    tx: Option<mpsc::Sender<Work>>,
    rx: mpsc::Receiver<Outcome>,
    /// Its row in the activity stack (dropping the job removes it).
    guard: TaskGuard,
    /// Photos not yet handed to the worker.
    queue: VecDeque<PhotoId>,
    /// Handed over and not answered yet.
    out: usize,
    /// The photos among them.
    flying: HashSet<PhotoId>,
    /// The worker has looked at the Photos library ([`Outcome::Ready`]): until then the run is not over, even with
    /// nothing to send.
    ready: bool,
    /// Photos whose copy is no longer in Photos: they are added again instead of replaced. Their record stays until
    /// then, so a library that is away for a while loses nothing.
    missing: HashSet<PhotoId>,
    started: Instant,
    summary: Summary,
}

impl Drop for Job {
    fn drop(&mut self) {
        // the worker stops before its next photo
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The sync's state in the session.
#[derive(Default)]
pub(crate) struct PhotosSync {
    pub(crate) settings: Settings,
    /// The library opening the record belongs to.
    library: Option<Arc<()>>,
    path: Option<PathBuf>,
    record: Record,
    unsaved: bool,
    job: Option<Job>,
    last: Option<Summary>,
    /// Runs that have ended in this library opening (a front end says how each went when this moves on).
    finished: u64,
    /// Each photo's last failed try (this session's; a success or a removal clears it).
    failures: HashMap<PhotoId, Failure>,
    /// Each photo's [`develop_key`], with the settings it was worked out from.
    looks: HashMap<PhotoId, (Arc<DevelopSettings>, u64)>,
    /// Counts up whenever a photo's [`Status`] may have changed for a reason of the sync's own (a copy made, the
    /// settings): with the catalog's revision, what a cache of statuses is good for.
    revision: u64,
    /// Asked for while a run was going on: run again when it ends.
    again: bool,
    /// Copies to delete when the run that is going on ends.
    remove_next: Vec<PhotoId>,
    /// The catalog and sync revisions an automatic check last found nothing to send at, and when to look again.
    auto_idle: Option<(u64, u64)>,
    auto_next: Option<Instant>,
    /// Whether the last look at the Photos library's permission allowed automatic runs.
    allowed: Option<bool>,
    /// When the library was opened (the session's clock): edits from before are left over, not being worked on.
    pub(crate) opened: String,
    /// The photo the front end has open for editing.
    open: Option<Open>,
    /// Photos a stopped run didn't send, with their [`stamp`] then: an automatic run leaves them until they change.
    skipped: HashMap<PhotoId, String>,
    /// An automatic run could not go on: no more of them until the user starts one.
    halted: bool,
}

/// The photo the user is working on.
struct Open {
    id: PhotoId,
    stamp: String,
    /// When it was last seen to change in this session.
    changed: Option<String>,
}

/// A try to send a photo that failed.
struct Failure {
    error: String,
    /// The photo's [`stamp`] then: an automatic run tries again once it is another.
    stamp: String,
}

impl PhotosSync {
    fn touched(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.auto_idle = None;
    }

    /// The stamp `p`'s copy would get now. The develop settings are hashed once per state of the photo.
    fn stamp(&mut self, p: &Photo) -> String {
        let develop = match self.looks.get(&p.id) {
            Some((settings, key)) if Arc::ptr_eq(settings, &p.develop) => *key,
            _ => {
                let key = develop_key(&p.develop);
                self.looks.insert(p.id, (p.develop.clone(), key));
                key
            }
        };
        format!("{:016x}{:016x}", self.settings.render_key(), look_key(develop, p))
    }

    /// Whether `p` should have a copy.
    fn wanted(&self, p: &Photo) -> bool {
        if !eligible(p) || self.record.left_out.contains(&p.id.0) {
            return false;
        }
        self.record.copies.contains_key(&p.id.0) || self.record.kept.contains(&p.id.0) || self.settings.matches(p)
    }

    /// Whether this library uses the sync at all.
    fn in_use(&self) -> bool {
        self.settings.add != Auto::Chosen || !self.record.kept.is_empty() || !self.record.copies.is_empty()
    }

    /// Whether an automatic run leaves `p`, whose stamp is `stamp`, for later at `now`: it is being worked on, or
    /// trying again by itself would repeat a failure or undo a stop.
    fn held(&self, p: &Photo, stamp: &str, now: &str) -> bool {
        let (changed, wait) = match &self.open {
            Some(open) if open.id == p.id => (open.changed.as_deref(), SETTLE_SECS),
            _ => (p.edited.as_deref().filter(|at| *at >= self.opened.as_str()), LEAVE_SECS),
        };
        // (a change dated in the future, a clock set back: it has settled)
        changed.and_then(|at| seconds_since(now, at)).is_some_and(|age| (0..wait).contains(&age))
            || self.failures.get(&p.id).is_some_and(|f| f.stamp == stamp)
            || self.skipped.get(&p.id).is_some_and(|s| s == stamp)
    }

    fn status(&mut self, p: &Photo) -> Status {
        if !self.wanted(p) {
            return Status::None;
        }
        if self.failures.contains_key(&p.id) {
            return Status::Failed;
        }
        if !self.record.copies.contains_key(&p.id.0) {
            return Status::Waiting;
        }
        let now = self.stamp(p);
        if self.record.copies.get(&p.id.0).is_some_and(|copy| copy.stamp == now) { Status::Current } else { Status::Outdated }
    }

    fn save(&mut self) {
        if !self.unsaved {
            return;
        }
        self.unsaved = false;
        let Some(path) = &self.path else { return };
        self.record.version = RECORD_VERSION;
        let written = serde_json::to_vec_pretty(&self.record).map_err(|e| e.to_string()).and_then(|bytes| {
            let part = path.with_extension("json.part");
            std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, path)).map_err(|e| e.to_string())
        });
        if let Err(e) = written {
            log::warn!("could not save {}: {e}", path.display());
        }
    }
}

/// A photo that can have a copy: in the library, and a still picture.
fn eligible(p: &Photo) -> bool {
    p.in_library() && p.kind != MediaKind::Video
}

fn read_record(path: &Path) -> Record {
    let Ok(bytes) = std::fs::read(path) else { return Record::default() };
    match serde_json::from_slice::<Record>(&bytes) {
        Ok(r) if r.version <= RECORD_VERSION => r,
        Ok(r) => {
            log::warn!("{}: written by a newer LightCraft (version {}); the copies it lists are left alone", path.display(), r.version);
            Record::default()
        }
        Err(e) => {
            log::warn!("{}: {e}", path.display());
            Record::default()
        }
    }
}

/// Follow the session's library: another one (or none) drops a running job and loads that library's record.
fn follow_library(s: &mut Session) {
    if s.photos_sync.library.as_ref().is_some_and(|l| Arc::ptr_eq(l, &s.library_identity)) {
        return;
    }
    let st = &mut s.photos_sync;
    st.job = None;
    st.last = None;
    st.finished = 0;
    st.failures.clear();
    st.looks.clear();
    st.again = false;
    st.remove_next.clear();
    st.auto_next = None;
    st.allowed = None;
    st.open = None;
    st.skipped.clear();
    st.halted = false;
    st.unsaved = false;
    st.path = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(RECORD_FILE));
    st.record = st.path.as_deref().map(read_record).unwrap_or_default();
    st.library = Some(Arc::clone(&s.library_identity));
    st.touched();
}

/// How photo `id` stands with Photos.
pub fn status(s: &mut Session, id: PhotoId) -> Status {
    follow_library(s);
    let Some(p) = s.catalog.photo(id).cloned() else { return Status::None };
    s.photos_sync.status(&p)
}

/// A number that changes whenever a photo's [`status`] may have, with the catalog's revision.
pub fn revision(s: &Session) -> u64 {
    s.photos_sync.revision
}

/// Photo `id`'s copy, when it has one.
pub fn copy_of(s: &Session, id: PhotoId) -> Option<&CopyRecord> {
    s.photos_sync.record.copies.get(&id.0)
}

/// Why the last try to send photo `id` failed, if it did.
pub fn failure(s: &Session, id: PhotoId) -> Option<&str> {
    s.photos_sync.failures.get(&id).map(|f| f.error.as_str())
}

/// Whether a run is going on.
pub fn running(s: &Session) -> bool {
    s.photos_sync.job.is_some()
}

fn seconds_since(now: &str, then: &str) -> Option<i64> {
    let parse = |t: &str| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S").ok();
    Some((parse(now)? - parse(then)?).num_seconds())
}

/// Whether the run going on started by itself and holds nothing the user asked for: quitting needn't ask about it.
pub fn running_by_itself(s: &Session) -> bool {
    let st = &s.photos_sync;
    st.job.as_ref().is_some_and(|j| j.summary.automatic) && !st.again && st.remove_next.is_empty()
}

/// Follow which photo is open for editing, and when it was last seen to change.
fn track_open(s: &mut Session, id: Option<PhotoId>) {
    let photo = id.and_then(|id| s.catalog.photo(id).cloned());
    let now = (s.clock)();
    let st = &mut s.photos_sync;
    let Some(p) = photo else {
        if st.open.take().is_some() {
            st.auto_next = None;
        }
        return;
    };
    let stamp = st.stamp(&p);
    match &mut st.open {
        Some(open) if open.id == p.id => {
            if open.stamp != stamp {
                (open.stamp, open.changed) = (stamp, Some(now));
            }
        }
        _ => {
            let changed = p.edited.clone().filter(|at| *at >= st.opened);
            st.open = Some(Open { id: p.id, stamp, changed });
            // (the photo left behind may be due now)
            st.auto_next = None;
        }
    }
}

/// The photos to send: those of `only` (or of the whole library) that should have a copy and have none or an outdated
/// one, in catalog order. With `settled` (an automatic run), without those it leaves for later
/// ([`PhotosSync::held`]).
fn due(s: &mut Session, only: Option<&[PhotoId]>, settled: bool) -> Vec<PhotoId> {
    let now = (s.clock)();
    let st = &mut s.photos_sync;
    let offline = &s.media.availability;
    let mut out = Vec::new();
    let mut look = |p: &Arc<Photo>| {
        if !st.wanted(p) || is_offline(offline, p) {
            return;
        }
        let stamp = st.stamp(p);
        let current = st.record.copies.get(&p.id.0).is_some_and(|c| c.stamp == stamp);
        if !current && !(settled && st.held(p, &stamp, &now)) {
            out.push(p.id);
        }
    };
    match only {
        Some(ids) => ids.iter().filter_map(|id| s.catalog.photo(*id)).for_each(&mut look),
        None => s.catalog.photos().for_each(&mut look),
    }
    out.dedup();
    out
}

/// Whether `p`'s original is known to be offline (a cached answer; unknown counts as online): it waits for its drive.
fn is_offline(availability: &crate::availability::Availability, p: &Photo) -> bool {
    matches!(&p.source, Source::File { path } if availability.is_offline(path))
}

/// How many photos stand how.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub current: usize,
    pub outdated: usize,
    pub waiting: usize,
    pub failed: usize,
}

pub fn counts(s: &mut Session) -> Counts {
    follow_library(s);
    let st = &mut s.photos_sync;
    let mut c = Counts::default();
    for p in s.catalog.photos() {
        match st.status(p) {
            Status::None => {}
            Status::Current => c.current += 1,
            Status::Outdated => c.outdated += 1,
            Status::Waiting => c.waiting += 1,
            Status::Failed => c.failed += 1,
        }
    }
    c
}

/// Where a run's worker writes each photo's rendered file before Photos takes it: a folder of the run's own.
fn staging_dir() -> PathBuf {
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("lightcraft-photos-sync-{}-{run}", std::process::id()))
}

fn fatal(e: &PhotosError) -> bool {
    matches!(e, PhotosError::NoAccess(_) | PhotosError::NotPackaged | PhotosError::Unsupported)
}

/// What a run's worker starts with.
struct Plan {
    /// macOS may put its question about the Photos library to the user.
    ask: bool,
    album: Option<AlbumRecord>,
    /// Every copy on record: the photo and its picture's id.
    copies: Vec<(PhotoId, String)>,
}

/// The worker: looks whether the library may be used and which copies are still in it, then does each piece of work it
/// is handed until the session hangs up or stops it.
fn work(lib: Arc<dyn Library>, plan: Plan, cancel: Arc<AtomicBool>, rx: mpsc::Receiver<Work>, tx: mpsc::Sender<Outcome>) {
    let Plan { ask, album, copies } = plan;
    let say = |o: Outcome| tx.send(o).is_ok();
    match lib.access(ask) {
        Ok(Access::Allowed) => {}
        Ok(other) => {
            say(Outcome::Stopped(PhotosError::NoAccess(other).to_string()));
            return;
        }
        Err(e) => {
            say(Outcome::Stopped(e.to_string()));
            return;
        }
    }
    // copies deleted in Photos since they were made: the session plans them again
    let (photos, assets): (Vec<PhotoId>, Vec<String>) = copies.into_iter().unzip();
    match lib.present(&assets) {
        Ok(there) => {
            let missing: Vec<PhotoId> = photos.into_iter().zip(there).filter(|(_, there)| !there).map(|(photo, _)| photo).collect();
            if !missing.is_empty() && !say(Outcome::Missing(missing)) {
                return;
            }
        }
        Err(e) if fatal(&e) => {
            say(Outcome::Stopped(e.to_string()));
            return;
        }
        // (not knowing is no reason to stop: a copy that is gone is found out when it is replaced)
        Err(e) => log::warn!("Apple Photos sync: could not look for the copies: {e}"),
    }
    if !say(Outcome::Ready) {
        return;
    }
    let dir = staging_dir();
    // looked up when the first photo is added: a run that only replaces or removes needs no album
    let mut album_id: Option<Option<String>> = None;
    for piece in rx {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match piece {
            Work::Remove(list) => {
                let (photos, assets): (Vec<PhotoId>, Vec<String>) = list.into_iter().unzip();
                let said = match lib.delete(&assets) {
                    Ok(()) => say(Outcome::Removed(photos)),
                    Err(e) if fatal(&e) => say(Outcome::Stopped(e.to_string())),
                    Err(e) => say(Outcome::NotRemoved { photos, error: e.to_string() }),
                };
                if !said {
                    break;
                }
            }
            Work::Copy { photo, stamp, asset, export } => {
                let file = match render(*export, &dir, photo) {
                    Ok(file) => file,
                    Err(error) => {
                        if !say(Outcome::Failed { photo, error }) {
                            break;
                        }
                        continue;
                    }
                };
                let replaced = match &asset {
                    Some(id) => match lib.replace(&[Replacement { id: id.clone(), file: file.clone() }]) {
                        Ok(()) => Some(Ok(())),
                        // deleted in Photos since: it is added again below
                        Err(PhotosError::Gone(_)) => None,
                        Err(e) => Some(Err(e)),
                    },
                    None => None,
                };
                let result = match replaced {
                    Some(Ok(())) => Ok(Outcome::Replaced { photo, stamp }),
                    Some(Err(e)) => Err(e),
                    None => {
                        let into = match &album_id {
                            Some(id) => Ok(id.clone()),
                            None => match &album {
                                None => Ok(None),
                                Some(a) => lib.album(Some(a.id.as_str()).filter(|id| !id.is_empty()), &a.title).map(Some),
                            },
                        };
                        into.and_then(|into| {
                            if album_id.is_none() {
                                if let Some(id) = &into {
                                    say(Outcome::Album(id.clone()));
                                }
                                album_id = Some(into.clone());
                            }
                            lib.add(&file, into.as_deref()).map(|asset| Outcome::Added { photo, asset, stamp })
                        })
                    }
                };
                let _ = std::fs::remove_file(&file);
                let said = match result {
                    Ok(outcome) => say(outcome),
                    Err(e) if fatal(&e) => say(Outcome::Stopped(e.to_string())) && false,
                    Err(e) => say(Outcome::Failed { photo, error: e.to_string() }),
                };
                if !said {
                    break;
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Render one photo to a file of its own in `dir`.
fn render(export: PreparedExport, dir: &Path, photo: PhotoId) -> Result<PathBuf, String> {
    let exported = crate::guard::catch("rendering a photo for Apple Photos", || export.run_within_memory())??;
    // (a folder per photo: two photos can share a file name)
    let folder = dir.join(photo.0.to_string());
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let file = folder.join(&exported.file_name);
    std::fs::write(&file, &exported.bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// Start a run that sends `photos` and deletes the copies of `remove`.
fn start(s: &mut Session, photos: Vec<PhotoId>, remove: Vec<PhotoId>, automatic: bool) -> Result<(), String> {
    let lib = s.photos_library.clone().ok_or_else(|| unavailable().to_string())?;
    let st = &s.photos_sync;
    let title = st.settings.album.clone();
    let album = (!title.is_empty()).then(|| {
        // the album found last time, while it is still the one the settings name
        let id = st.record.album.as_ref().filter(|a| a.title == title).map(|a| a.id.clone()).unwrap_or_default();
        AlbumRecord { id, title }
    });
    let removals: Vec<(PhotoId, String)> = remove.iter().filter_map(|id| st.record.copies.get(&id.0).map(|c| (*id, c.asset.clone()))).collect();
    let copies = st.record.copies.iter().map(|(id, c)| (PhotoId(*id), c.asset.clone())).collect();
    let plan = Plan { ask: !automatic, album, copies };
    let cancel = Arc::new(AtomicBool::new(false));
    let (work_tx, work_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let worker_cancel = cancel.clone();
    std::thread::Builder::new()
        .name("apple-photos-sync".into())
        .spawn(move || work(lib, plan, worker_cancel, work_rx, tx))
        .map_err(|e| format!("could not start the Apple Photos sync: {e}"))?;
    let guard = s.activity.start("applePhotosSync", "Syncing with Apple Photos", Cancel::Flag(cancel.clone()));
    if automatic {
        guard.set_automatic();
    } else {
        s.photos_sync.halted = false;
    }
    let total = (photos.len() + removals.len()) as u64;
    guard.progress(0, total);
    let mut out = 0;
    if !removals.is_empty() {
        out = removals.len();
        // (the worker is alive: it was just started)
        let _ = work_tx.send(Work::Remove(removals));
    }
    s.photos_sync.job = Some(Job {
        identity: Arc::clone(&s.library_identity),
        cancel,
        tx: Some(work_tx),
        rx,
        guard,
        queue: photos.into(),
        out,
        flying: HashSet::new(),
        ready: false,
        missing: HashSet::new(),
        started: Instant::now(),
        summary: Summary { total, automatic, ..Default::default() },
    });
    Ok(())
}

/// Hand the worker its next photos, each prepared from the photo as it is now. A photo that needs nothing any more
/// (edited back, removed, deleted meanwhile) is counted as done.
fn feed(s: &mut Session, job: &mut Job) {
    let options = s.photos_sync.settings.export_options();
    let now = (s.clock)();
    while job.out < AHEAD {
        let Some(id) = job.queue.pop_front() else { break };
        let Some(p) = s.catalog.photo(id).cloned() else {
            job.summary.done += 1;
            continue;
        };
        let st = &mut s.photos_sync;
        let stamp = st.stamp(&p);
        let copy = st.record.copies.get(&id.0).cloned();
        let gone = job.missing.contains(&id);
        // (an automatic run leaves a photo the user has started on since it was planned)
        let left = job.summary.automatic && st.held(&p, &stamp, &now);
        if left || !st.wanted(&p) || (!gone && copy.as_ref().is_some_and(|c| c.stamp == stamp)) {
            job.summary.done += 1;
            continue;
        }
        // (gone offline since the run was planned: it waits, as if it had not been planned)
        if is_offline(&s.media.availability, &p) {
            job.summary.done += 1;
            continue;
        }
        match crate::export::prepare_export(s, id, &options, 1) {
            Ok(export) => {
                let piece = Work::Copy { photo: id, stamp, asset: copy.map(|c| c.asset).filter(|_| !gone), export: Box::new(export) };
                match job.tx.as_ref().map(|tx| tx.send(piece)) {
                    Some(Ok(())) => {
                        job.out += 1;
                        job.flying.insert(id);
                    }
                    // the worker is gone: what it said last says why
                    _ => {
                        job.queue.clear();
                        job.summary.done += 1;
                    }
                }
            }
            Err(e) => fail(s, job, id, e),
        }
    }
}

fn fail(s: &mut Session, job: &mut Job, photo: PhotoId, error: String) {
    log::warn!("Apple Photos sync: photo {}: {error}", photo.0);
    job.summary.done += 1;
    job.summary.failed += 1;
    job.summary.first_error.get_or_insert_with(|| error.clone());
    job.flying.remove(&photo);
    let stamp = s.catalog.photo(photo).cloned().map(|p| s.photos_sync.stamp(&p)).unwrap_or_default();
    s.photos_sync.failures.insert(photo, Failure { error, stamp });
    s.photos_sync.touched();
}

/// Take in one thing the worker said.
fn take(s: &mut Session, job: &mut Job, outcome: Outcome) {
    let now = (s.clock)();
    let st = &mut s.photos_sync;
    match outcome {
        Outcome::Missing(photos) => {
            for photo in photos {
                // (one already with the worker finds out by itself, when its picture can't be replaced)
                if job.flying.contains(&photo) || !job.missing.insert(photo) {
                    continue;
                }
                if !job.queue.contains(&photo) {
                    job.queue.push_back(photo);
                    job.summary.total += 1;
                }
            }
        }
        Outcome::Ready => job.ready = true,
        Outcome::Album(id) => {
            let title = st.settings.album.clone();
            st.record.album = Some(AlbumRecord { id, title });
            st.unsaved = true;
        }
        Outcome::Added { photo, asset, stamp } => {
            job.out = job.out.saturating_sub(1);
            job.flying.remove(&photo);
            job.missing.remove(&photo);
            job.summary.done += 1;
            job.summary.added += 1;
            st.record.copies.insert(photo.0, CopyRecord { asset, stamp, at: now });
            st.failures.remove(&photo);
            st.unsaved = true;
            st.touched();
        }
        Outcome::Replaced { photo, stamp } => {
            job.out = job.out.saturating_sub(1);
            job.flying.remove(&photo);
            job.summary.done += 1;
            job.summary.updated += 1;
            if let Some(copy) = st.record.copies.get_mut(&photo.0) {
                (copy.stamp, copy.at) = (stamp, now);
            }
            st.failures.remove(&photo);
            st.unsaved = true;
            st.touched();
        }
        Outcome::Failed { photo, error } => {
            job.out = job.out.saturating_sub(1);
            fail(s, job, photo, error);
        }
        Outcome::Removed(photos) => {
            job.out = job.out.saturating_sub(photos.len());
            job.summary.done += photos.len() as u64;
            job.summary.removed += photos.len() as u64;
            for photo in photos {
                st.record.copies.remove(&photo.0);
                st.record.kept.remove(&photo.0);
                st.record.left_out.insert(photo.0);
                st.failures.remove(&photo);
            }
            st.unsaved = true;
            st.touched();
        }
        Outcome::NotRemoved { photos, error } => {
            job.out = job.out.saturating_sub(photos.len());
            job.summary.done += photos.len() as u64;
            job.summary.failed += photos.len() as u64;
            job.summary.first_error.get_or_insert(error);
        }
        Outcome::Stopped(why) => {
            log::warn!("Apple Photos sync stopped: {why}");
            job.summary.stopped = Some(why);
            job.queue.clear();
            job.out = 0;
            job.tx = None;
        }
    }
}

/// Take in what the worker has done, hand it more, and end the run when it is over. Returns whether one still runs.
fn step(s: &mut Session) -> bool {
    let Some(mut job) = s.photos_sync.job.take() else { return false };
    if !Arc::ptr_eq(&job.identity, &s.library_identity) {
        return false;
    }
    let mut gone = false;
    loop {
        match job.rx.try_recv() {
            Ok(outcome) => take(s, &mut job, outcome),
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                gone = true;
                break;
            }
        }
    }
    let cancelled = job.cancel.load(Ordering::Relaxed);
    if !cancelled && !gone && job.summary.stopped.is_none() {
        feed(s, &mut job);
    }
    if job.ready && job.queue.is_empty() && job.out == 0 {
        // nothing more to hand over: the worker ends when it has said everything
        job.tx = None;
    }
    let over = gone || cancelled || (job.tx.is_none() && job.out == 0);
    if over {
        // what the worker said last: why it stopped, when it ended before it could be handed anything
        while let Ok(outcome) = job.rx.try_recv() {
            take(s, &mut job, outcome);
        }
    }
    job.guard.progress(job.summary.done, job.summary.total);
    // (after every change: a copy made and not written down would be made twice)
    s.photos_sync.save();
    if !over {
        s.photos_sync.job = Some(job);
        return true;
    }
    let mut summary = job.summary.clone();
    summary.cancelled = cancelled && summary.done < summary.total;
    if summary.cancelled {
        for id in job.queue.iter().chain(&job.flying) {
            if let Some(p) = s.catalog.photo(*id) {
                let stamp = s.photos_sync.stamp(p);
                s.photos_sync.skipped.insert(*id, stamp);
            }
        }
    }
    summary.seconds = job.started.elapsed().as_secs_f64();
    log::info!(
        "Apple Photos sync: {} added, {} updated, {} removed, {} failed of {} in {:.1} s{}",
        summary.added,
        summary.updated,
        summary.removed,
        summary.failed,
        summary.total,
        summary.seconds,
        summary.stopped.as_deref().map(|w| format!(" (stopped: {w})")).unwrap_or_default()
    );
    if summary.stopped.is_some() {
        s.photos_sync.allowed = Some(false);
        s.photos_sync.halted |= summary.automatic;
    } else if summary.added + summary.updated + summary.removed > 0 {
        s.photos_sync.allowed = Some(true);
    }
    s.photos_sync.last = Some(summary);
    s.photos_sync.finished += 1;
    drop(job);
    follow_up(s);
    s.photos_sync.job.is_some()
}

/// What was asked for while a run went on: do it now.
fn follow_up(s: &mut Session) {
    let st = &mut s.photos_sync;
    let remove = std::mem::take(&mut st.remove_next);
    let again = std::mem::take(&mut st.again);
    if st.last.as_ref().is_some_and(|l| l.stopped.is_some() || l.cancelled) || (remove.is_empty() && !again) {
        return;
    }
    let photos = if again { due(s, None, false) } else { Vec::new() };
    if photos.is_empty() && remove.is_empty() {
        return;
    }
    if let Err(e) = start(s, photos, remove, false) {
        log::warn!("{e}");
    }
}

/// Start an automatic run when it is time and photos are waiting. Never asks for the Photos library: until a run the
/// user started was allowed, it only looks whether the library may be used.
fn automatic(s: &mut Session) {
    let st = &s.photos_sync;
    if !st.settings.automatic || st.halted || st.job.is_some() || st.path.is_none() || !st.in_use() {
        return;
    }
    let Some(lib) = s.photos_library.clone() else { return };
    let now = Instant::now();
    if st.auto_next.is_some_and(|at| now < at) {
        return;
    }
    s.photos_sync.auto_next = Some(now + AUTO_EVERY);
    // (photos settle with time alone, so an unchanged library is looked at again while any waits)
    let key = (s.catalog.revision, s.photos_sync.revision);
    if s.photos_sync.auto_idle == Some(key) {
        return;
    }
    if due(s, None, false).is_empty() {
        s.photos_sync.auto_idle = Some(key);
        return;
    }
    let photos = due(s, None, true);
    if photos.is_empty() {
        return;
    }
    if s.photos_sync.allowed != Some(true) {
        let allowed = matches!(lib.access(false), Ok(Access::Allowed));
        s.photos_sync.allowed = Some(allowed);
        if !allowed {
            return;
        }
    }
    if let Err(e) = start(s, photos, Vec::new(), true) {
        log::warn!("{e}");
    }
}

fn status_json(s: &mut Session) -> Value {
    let c = counts(s);
    let st = &s.photos_sync;
    let running = st.job.as_ref().map(|j| json!({"done": j.summary.done, "total": j.summary.total, "automatic": j.summary.automatic}));
    json!({
        "available": s.photos_library.is_some() && st.path.is_some(),
        "active": running.is_some(),
        "running": running,
        "last": st.last.as_ref().map(Summary::json),
        "copies": st.record.copies.len(),
        "current": c.current,
        "outdated": c.outdated,
        "waiting": c.waiting,
        "failed": c.failed,
        "album": st.record.album.as_ref().map(|a| a.title.clone()),
    })
}

/// `applePhotos.pump {open?}`: cheap to call every frame.
pub(crate) fn pump(s: &mut Session, p: &Value) -> crate::Result<Value> {
    follow_library(s);
    track_open(s, p.get("open").and_then(Value::as_u64).map(PhotoId));
    let active = step(s);
    if !active {
        automatic(s);
    }
    let st = &s.photos_sync;
    let job = st.job.as_ref();
    Ok(json!({
        "active": job.is_some(),
        "done": job.map(|j| j.summary.done),
        "total": job.map(|j| j.summary.total),
        "revision": st.revision,
        "finished": st.finished,
        "automatic": st.settings.automatic,
        "watching": st.settings.automatic && st.in_use() && s.photos_library.is_some(),
        "last": st.last.as_ref().map(Summary::json),
    }))
}

fn ready(s: &mut Session, cmd: &str) -> crate::Result<()> {
    follow_library(s);
    if s.photos_library.is_none() {
        return Err(crate::cmd::bad(cmd, unavailable()));
    }
    if s.photos_sync.path.is_none() {
        return Err(crate::cmd::bad(cmd, "Apple Photos sync needs a library saved on this Mac"));
    }
    Ok(())
}

/// Wait for the run that is going on (a script's call).
fn wait(s: &mut Session) {
    while step(s) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer(s: &mut Session, queued: usize, wait_for_it: bool) -> Value {
    if wait_for_it {
        wait(s);
    }
    let st = &s.photos_sync;
    json!({"queued": queued, "running": st.job.is_some(), "last": st.last.as_ref().map(Summary::json)})
}

/// `applePhotos.sync {ids?, wait?}`: send what is waiting (of `ids`, or of the whole library), and make again the
/// copies that were deleted in Photos.
pub(crate) fn sync(s: &mut Session, p: &Value) -> crate::Result<Value> {
    const C: &str = "applePhotos.sync";
    ready(s, C)?;
    let only = match p.get("ids") {
        None | Some(Value::Null) => None,
        Some(_) => Some(s.targets(p)?),
    };
    let wait_for_it = p.get("wait").and_then(Value::as_bool) == Some(true);
    let photos = due(s, only.as_deref(), false);
    if let Some(job) = &mut s.photos_sync.job {
        // (what was asked for is said when it ends, also by a run that started by itself)
        job.summary.automatic = false;
        s.photos_sync.again |= !photos.is_empty();
        return Ok(answer(s, photos.len(), wait_for_it));
    }
    // (with nothing to send, a sync of the whole library still looks whether its copies are all in Photos)
    if photos.is_empty() && (only.is_some() || s.photos_sync.record.copies.is_empty()) {
        return Ok(answer(s, 0, false));
    }
    let queued = photos.len();
    start(s, photos, Vec::new(), false).map_err(|e| crate::cmd::bad(C, e))?;
    Ok(answer(s, queued, wait_for_it))
}

/// `applePhotos.keep {ids?, wait?}`: give these photos a copy, whatever the rule, and send them now.
pub(crate) fn keep(s: &mut Session, p: &Value) -> crate::Result<Value> {
    const C: &str = "applePhotos.keep";
    ready(s, C)?;
    let ids = s.targets(p)?;
    let chosen: Vec<PhotoId> = ids.iter().copied().filter(|id| s.catalog.photo(*id).is_some_and(|p| eligible(p))).collect();
    if chosen.is_empty() {
        return Err(crate::cmd::bad(C, "no photo to keep in Apple Photos (videos and photos outside the library have no copy)"));
    }
    let st = &mut s.photos_sync;
    for id in &chosen {
        st.record.left_out.remove(&id.0);
        st.record.kept.insert(id.0);
        st.failures.remove(id);
    }
    st.unsaved = true;
    st.touched();
    st.save();
    let wait_for_it = p.get("wait").and_then(Value::as_bool) == Some(true);
    let photos = due(s, Some(&chosen), false);
    if let Some(job) = &mut s.photos_sync.job {
        job.summary.automatic = false;
        s.photos_sync.again |= !photos.is_empty();
        return Ok(answer(s, photos.len(), wait_for_it));
    }
    if photos.is_empty() {
        return Ok(answer(s, 0, false));
    }
    let queued = photos.len();
    start(s, photos, Vec::new(), false).map_err(|e| crate::cmd::bad(C, e))?;
    Ok(answer(s, queued, wait_for_it))
}

/// `applePhotos.remove {ids?, wait?}`: delete these photos' copies from Photos (macOS asks the user) and keep them out
/// of the sync. A photo without a copy is only kept out.
pub(crate) fn remove(s: &mut Session, p: &Value) -> crate::Result<Value> {
    const C: &str = "applePhotos.remove";
    ready(s, C)?;
    let ids = s.targets(p)?;
    let st = &mut s.photos_sync;
    let (with_copy, without): (Vec<PhotoId>, Vec<PhotoId>) = ids.iter().copied().partition(|id| st.record.copies.contains_key(&id.0));
    let mut changed = false;
    for id in &without {
        // (only what the sync would otherwise pick up needs remembering)
        let part = st.record.kept.remove(&id.0) || s.catalog.photo(*id).is_some_and(|p| eligible(p) && st.settings.matches(p));
        if part {
            st.record.left_out.insert(id.0);
            st.failures.remove(id);
            changed = true;
        }
    }
    if changed {
        st.unsaved = true;
        st.touched();
        st.save();
    }
    let wait_for_it = p.get("wait").and_then(Value::as_bool) == Some(true);
    if with_copy.is_empty() {
        return Ok(answer(s, 0, false));
    }
    let queued = with_copy.len();
    if s.photos_sync.job.is_some() {
        s.photos_sync.remove_next.extend(with_copy);
        return Ok(answer(s, queued, wait_for_it));
    }
    start(s, Vec::new(), with_copy, false).map_err(|e| crate::cmd::bad(C, e))?;
    Ok(answer(s, queued, wait_for_it))
}

/// `applePhotos.status {id?}`.
pub(crate) fn status_cmd(s: &mut Session, p: &Value) -> crate::Result<Value> {
    follow_library(s);
    let mut v = status_json(s);
    if let Some(id) = p.get("id").and_then(Value::as_u64).map(PhotoId) {
        let state = status(s, id);
        let copy = copy_of(s, id).map(|c| json!({"asset": c.asset, "at": c.at}));
        v["photo"] = json!({"id": id.0, "status": state.name(), "copy": copy, "error": failure(s, id)});
    }
    v["settings"] = s.photos_sync.settings.json();
    Ok(v)
}

/// `applePhotos.settings {…}`: change the library's sync settings; without params, read them.
pub(crate) fn settings(s: &mut Session, p: &Value) -> crate::Result<Value> {
    const C: &str = "applePhotos.settings";
    follow_library(s);
    let mut next = s.photos_sync.settings.clone();
    let text = |key: &str| -> crate::Result<Option<&str>> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or_else(|| crate::cmd::bad(C, format!("`{key}` must be text"))),
        }
    };
    if let Some(v) = p.get("automatic") {
        next.automatic = v.as_bool().ok_or_else(|| crate::cmd::bad(C, "`automatic` must be true or false"))?;
    }
    if let Some(name) = text("add")? {
        next.add = Auto::parse(name).ok_or_else(|| crate::cmd::bad(C, "`add` must be chosen, edited, picked or rated"))?;
    }
    if let Some(v) = p.get("minRating") {
        let n = v.as_u64().filter(|n| (1..=5).contains(n)).ok_or_else(|| crate::cmd::bad(C, "`minRating` must be 1 to 5"))?;
        next.min_rating = n as u8;
    }
    if let Some(album) = text("album")? {
        next.album = album.to_string();
    }
    if let Some(name) = text("format")? {
        next.format = ExportFormat::parse(name).filter(|f| formats().contains(f)).ok_or_else(|| {
            crate::cmd::bad(C, format!("`format` must be one of: {}", formats().iter().map(|f| f.extension()).collect::<Vec<_>>().join(", ")))
        })?;
    }
    if let Some(v) = p.get("quality") {
        let n = v.as_u64().filter(|n| (1..=100).contains(n)).ok_or_else(|| crate::cmd::bad(C, "`quality` must be 1 to 100"))?;
        next.quality = n as u8;
    }
    if let Some(v) = p.get("longEdge") {
        next.long_edge = match v {
            Value::Null => None,
            v => Some(
                v.as_u64()
                    .filter(|n| (1..=65_535).contains(n))
                    .ok_or_else(|| crate::cmd::bad(C, "`longEdge` must be a number of pixels, or null for full size"))? as u32,
            ),
        };
    }
    let next = next.sanitized();
    if next != s.photos_sync.settings {
        let before = std::mem::replace(&mut s.photos_sync.settings, next);
        s.photos_sync.touched();
        s.photos_sync.halted = false;
        s.save_prefs_or_undo(|s| s.photos_sync.settings = before)?;
    }
    Ok(s.photos_sync.settings.json())
}

/// Let the next pump look for photos an automatic run should send, without waiting for [`AUTO_EVERY`].
#[cfg(test)]
pub(crate) fn look_now(s: &mut Session) {
    s.photos_sync.auto_next = None;
}
