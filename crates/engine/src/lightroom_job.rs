//! Lightroom catalog import in batches: read off the owner thread, added on it.
//!
//! [`LightroomJob::new`] takes only an in-memory session snapshot. On a worker,
//! [`LightroomJob::start`] reads the catalog, stages its recovery archive and loads the import
//! index; each [`LightroomJob::next_batch`] then probes the originals of the next photos — from
//! their headers, so a raw's pixel data is never read — and parses their XMP and maps their develop
//! settings. On the owner thread [`LightroomImport::commit`] adds each batch as it arrives: photos
//! appear while the rest is read. Cancel keeps accepted batches. After a crash, masters are
//! matched by path and virtual copies are matched once their batch's import index is written. [`LightroomImport::finish`] adds the collections,
//! makes the import one undo step, and returns the archive-index write for a worker.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use lightcraft_catalog::{MediaKind, Photo, PhotoId, Source};
use serde_json::Value;

use crate::import::{ImportJob, ImportMode, ImportOptions, Prepared};
use crate::lightroom_catalog::{self, CatalogImport, CatalogPhoto, ImportIndex, LightroomApply, MappedPhoto, Shape, catalog_photo, key};

const COMMAND: &str = "library.importLightroom";
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
/// Catalog photos per batch: each batch is added in one short owner-thread step.
pub const BATCH: usize = 256;

fn error(message: impl Into<String>) -> crate::EngineError {
    crate::EngineError::BadParams { cmd: COMMAND.into(), msg: message.into() }
}

/// The import was cancelled ([`crate::ErrorKind::Cancelled`]: not a failure). The message is the
/// one it always had, so control-channel and MCP clients see the same `error` text.
fn cancelled() -> crate::EngineError {
    crate::EngineError::Cancelled(error("Lightroom import cancelled").to_string())
}

/// Save the recovery archive. It is best-effort: nothing reads it back during import, so an archive
/// that can't be saved costs the archive (with a warning naming the folder), not the import. A
/// folder that can't be written to at all is refused first, for the import index's sake.
/// That warning goes first: the result window lists only the first few, and catalog warnings
/// (one per unreadable record) can be many.
fn stage_archive(archive_dir: Option<&Path>, data: &mut CatalogImport) -> crate::Result<Option<PathBuf>> {
    use crate::lightroom_archive::{Kept, MAX_ARCHIVE_BYTES};
    let Some(dir) = archive_dir else { return Ok(None) };
    // The import index, unlike the archive, is required, and it is written only after the photos
    // are imported. Refuse here, before anything changes, a folder it can't be written to (a link
    // would take it outside the library), rather than import and then fail, where a retry could
    // duplicate virtual copies.
    require_index_folder(dir).map_err(|e| crate::EngineError::Other(format!("cannot import into this library: {e}")))?;
    let limit = MAX_ARCHIVE_BYTES >> 20;
    // the archive is saved: the report names it, and the leftover is a warning of its own
    let saved = |data: &mut CatalogImport, stored: crate::lightroom_archive::Stored| {
        if let Some(problem) = stored.cleanup_failed {
            data.warnings.insert(
                0,
                format!("Lightroom source archive saved as {}, but cleaning up {} failed: {problem}", stored.path.display(), dir.display()),
            );
        }
        Some(stored.path)
    };
    Ok(match crate::lightroom_archive::store_best_effort(dir, data) {
        Ok(Kept::All(stored)) => saved(data, stored),
        Ok(Kept::WithoutSettings(stored)) => {
            let path = saved(data, stored);
            data.warnings.insert(0, format!("Lightroom source archive exceeded {limit} MiB; archived without history-step and snapshot settings"));
            path
        }
        Ok(Kept::Nothing) => {
            data.warnings.insert(0, format!("Lightroom source archive exceeded {limit} MiB; archive skipped"));
            None
        }
        Err(e) => {
            data.warnings.insert(0, format!("Lightroom source archive not saved in {}: {e}; archive skipped", dir.display()));
            None
        }
    })
}

/// Check that `lightroom-index.json` can be written in `dir` (creating the folder, as the archive
/// would): a real folder, not a link or a file, in which a file can be created and removed. The
/// probe is a plain exclusive create, never a hard link, so volumes without them (exFAT, #3114) pass.
fn require_index_folder(dir: &Path) -> Result<(), String> {
    if let Err(e) = std::fs::symlink_metadata(dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("cannot read {}: {e}", dir.display()));
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create the folder {}: {e}", dir.display()))?;
    }
    crate::lightroom_archive::require_real_directory(dir)?;
    let unwritable = |e: std::io::Error| format!("the Lightroom import index can't be written in {} ({e}); make the folder writable", dir.display());
    let pid = std::process::id();
    for slot in 0..64 {
        let probe = dir.join(format!(".lightroom-index-probe-{pid}-{slot}.tmp"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(file) => {
                drop(file);
                return std::fs::remove_file(&probe).map_err(unwritable);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(unwritable(e)),
        }
    }
    Err(format!("no free name to check that {} is writable", dir.display()))
}

/// Memory identity of the library which owns a prepared completion.
///
/// Each successful open/close refreshes session identity, including reopening the same path.
/// The owner check deliberately does not compare catalog revisions: ordinary edits while preparation
/// runs must survive and are merged by the owner commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LightroomLibraryToken {
    library_dir: Option<PathBuf>,
    identity: Arc<()>,
}

impl LightroomLibraryToken {
    fn capture(s: &crate::Session) -> Self {
        Self {
            library_dir: s.library.as_ref().filter(|library| library.on_disk).map(|library| library.dir.clone()),
            identity: Arc::clone(&s.library_identity),
        }
    }

    /// Whether `s` still refers to the library which started preparation.
    pub fn matches(&self, s: &crate::Session) -> bool {
        Arc::ptr_eq(&self.identity, &s.library_identity)
            && self.library_dir == s.library.as_ref().filter(|library| library.on_disk).map(|library| library.dir.clone())
    }

    pub fn library_dir(&self) -> Option<&Path> {
        self.library_dir.as_deref()
    }
}

/// What reading the catalog gives the owner thread before the first batch ([`LightroomImport::begin`]).
pub struct LightroomStart {
    apply: LightroomApply,
    archive_path: Option<PathBuf>,
    excluded_images: usize,
    photos: usize,
    token: LightroomLibraryToken,
    now: String,
    progress: LightroomProgress,
}

impl LightroomStart {
    pub fn source(&self) -> &str {
        self.apply.source()
    }

    pub fn photo_count(&self) -> usize {
        self.photos
    }

    pub fn token(&self) -> &LightroomLibraryToken {
        &self.token
    }

    #[cfg(test)]
    pub(crate) fn archive_path(&self) -> Option<&Path> {
        self.archive_path.as_deref()
    }
}

/// The next photos of an import, probed and mapped, for [`LightroomImport::commit`]. Nothing in the
/// library has changed yet.
pub struct LightroomBatch {
    photos: Vec<MappedPhoto>,
    normal: Prepared,
    missing_sources: HashSet<String>,
    cloud_only: usize,
    token: LightroomLibraryToken,
}

impl LightroomBatch {
    /// The in-place additions for the import queue to check before commit.
    pub fn additions(&mut self) -> &mut Prepared {
        &mut self.normal
    }

    pub fn len(&self) -> usize {
        self.photos.len()
    }

    #[cfg(test)]
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.photos.iter().map(|photo| photo.src.path.as_str())
    }

    #[cfg(test)]
    pub(crate) fn cloud_only(&self) -> usize {
        self.cloud_only
    }

    pub fn is_empty(&self) -> bool {
        self.photos.is_empty()
    }

    pub fn token(&self) -> &LightroomLibraryToken {
        &self.token
    }

    /// Undo the batch's file placement (none for an import that adds files where they are).
    pub fn rollback(&self) {
        self.normal.rollback();
    }
}

/// Index write returned by owner commit.  `finish` is intended for a worker after the owner has
/// returned, and performs the only archive-index filesystem operation in this pipeline.
pub struct LightroomArchiveFinalization {
    path: Option<PathBuf>,
    bytes: Option<Vec<u8>>,
}

impl LightroomArchiveFinalization {
    pub fn finish(self) -> crate::Result<()> {
        let (Some(path), Some(bytes)) = (self.path, self.bytes) else { return Ok(()) };
        let failed =
            |e: &dyn std::fmt::Display| crate::EngineError::Other(format!("could not write the Lightroom import index {}: {e}", path.display()));
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(failed(&"it exceeds 16 MiB"));
        }
        // the archive refuses a linked `Interop` folder; now that its failure no longer stops the
        // import, the index must refuse it too, or it would be written outside the library
        if let Some(dir) = path.parent() {
            crate::lightroom_archive::require_real_directory(dir).map_err(|e| failed(&e))?;
        }
        lightcraft_catalog::safe_file::write_atomic(&path, &bytes).map_err(|e| failed(&e))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

/// Owner-thread catalog result.  The report is ready for the UI immediately; index finalization
/// can remain on the worker while its task stays alive.
pub struct LightroomCompletion {
    pub report: Value,
    pub finalization: LightroomArchiveFinalization,
}

/// Alias used by hosts that call the result a commit.
pub type LightroomCommit = LightroomCompletion;

/// The step of preparing a Lightroom import that is under way ([`LightroomProgress::step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightroomStep {
    /// Reading the catalog's tables.
    Catalog,
    /// Reading the photos the catalog names (headers, content hash): nearly all of the time.
    ReadPhotos,
    /// Listing the folders of those photos, to know which sidecars are there.
    Folders,
    /// Looking for the XMP sidecars of the photos that were read.
    Sidecars,
    /// Adding the photos read (batch by batch, as they arrive) and then the collections.
    AddPhotos,
}

/// Progress of a Lightroom import step by step, shared by its worker ([`LightroomJob`]) and owner
/// ([`LightroomImport`]) and watched by the host.
#[derive(Clone, Default)]
pub struct LightroomProgress {
    /// Catalog tables to read and read so far ([`lightroom_catalog::read_with_progress`]).
    pub catalog_total: Arc<AtomicUsize>,
    pub catalog_done: Arc<AtomicUsize>,
    read_total: Arc<AtomicUsize>,
    /// Probes counted by the file import, plus completed rows that needed no probe.
    read_done: Arc<AtomicUsize>,
    read_skipped: Arc<AtomicUsize>,
    prepared_masters: Arc<AtomicUsize>,
    probe_total: Arc<AtomicUsize>,
    /// The whole catalog's master and photo counts are known.
    counted: Arc<AtomicBool>,
    folder_total: Arc<AtomicUsize>,
    folder_done: Arc<AtomicUsize>,
    sidecar_total: Arc<AtomicUsize>,
    sidecar_done: Arc<AtomicUsize>,
    add_total: Arc<AtomicUsize>,
    add_done: Arc<AtomicUsize>,
    /// The catalog is read: the photos are next.
    photos: Arc<AtomicBool>,
}

impl LightroomProgress {
    const CATALOG_SHARE: f32 = 0.05;
    const READ_SHARE: f32 = 0.85;
    const PREPARE_SHARE: f32 = 0.06;

    /// The step under way, with how much of it is done and its total (0 while not yet known).
    pub fn step(&self) -> (LightroomStep, usize, usize) {
        let load = |n: &AtomicUsize| n.load(Ordering::Relaxed);
        if !self.photos.load(Ordering::Relaxed) {
            return (LightroomStep::Catalog, load(&self.catalog_done), load(&self.catalog_total));
        }
        if !self.counted.load(Ordering::Acquire) {
            return (LightroomStep::ReadPhotos, 0, 0);
        }
        let (folder_done, folder_total) = (load(&self.folder_done), load(&self.folder_total));
        let (sidecar_done, sidecar_total) = (load(&self.sidecar_done), load(&self.sidecar_total));
        let probes = load(&self.read_done);
        let (read_done, read_total) = (probes + load(&self.read_skipped), load(&self.read_total));
        // The probe count sees the active batch, while the photos count spans the whole catalog.
        if probes >= load(&self.probe_total) {
            if folder_done < folder_total {
                return (LightroomStep::Folders, folder_done, folder_total);
            }
            if sidecar_done < sidecar_total {
                return (LightroomStep::Sidecars, sidecar_done, sidecar_total);
            }
        }
        if read_done < read_total || load(&self.prepared_masters) < read_total {
            (LightroomStep::ReadPhotos, read_done, read_total)
        } else {
            (LightroomStep::AddPhotos, load(&self.add_done), load(&self.add_total))
        }
    }

    /// The whole preparation, 0..=1.
    pub fn fraction(&self) -> f32 {
        let load = |n: &AtomicUsize| n.load(Ordering::Relaxed);
        let portion = |done: usize, total: usize| (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
        if !self.photos.load(Ordering::Relaxed) {
            return Self::CATALOG_SHARE * portion(load(&self.catalog_done), load(&self.catalog_total));
        }
        if !self.counted.load(Ordering::Acquire) {
            return Self::CATALOG_SHARE;
        }
        // Folder and sidecar totals grow with each batch. Use the fixed catalog totals for the
        // overall fraction and count every batch's preparation when its masters are ready.
        let read_total = load(&self.read_total);
        let read_done = load(&self.read_done) + load(&self.read_skipped);
        let prepared = load(&self.prepared_masters);
        let add_total = load(&self.add_total);
        let add = portion(load(&self.add_done), add_total);
        let read = if read_total == 0 { 1.0 } else { portion(read_done, read_total) };
        let prepare = if read_total == 0 { 1.0 } else { portion(prepared, read_total) };
        let add_share = 1.0 - Self::CATALOG_SHARE - Self::READ_SHARE - Self::PREPARE_SHARE;
        (Self::CATALOG_SHARE + Self::READ_SHARE * read + Self::PREPARE_SHARE * prepare + add_share * add).min(1.0)
    }
}

/// The worker half of a Lightroom import ([`LightroomJob::start`], then [`LightroomJob::next_batch`]).
pub struct LightroomJob {
    file_types: Option<lightroom_catalog::FileTypes>,
    placeholder: fn(&Path) -> bool,
    region_frame: lightcraft_meta::RegionFrame,
    path: PathBuf,
    update_existing: bool,
    import: ImportJob,
    token: LightroomLibraryToken,
    archive_dir: Option<PathBuf>,
    /// Photos already in the library, by path: the shape each catalog record's mapping is for.
    existing: HashMap<String, Shape>,
    progress: LightroomProgress,
    /// The photos still to prepare, masters ahead of their virtual copies.
    queue: VecDeque<CatalogPhoto>,
    /// Predicted shapes for masters named by virtual copies, once their rows are prepared.
    shapes: HashMap<i64, Option<Shape>>,
    /// The originals looked for so far (by [`key`]).
    seen: HashSet<String>,
}

impl LightroomJob {
    /// Snapshot session state only.  This constructor performs no filesystem work.
    pub fn new(s: &mut crate::Session, path: PathBuf, update_existing: bool) -> crate::Result<Self> {
        let mut import = ImportJob::new(s, options())?;
        import.list_folders = true;
        let progress = LightroomProgress {
            read_done: Arc::clone(&import.read_done),
            probe_total: Arc::clone(&import.read_total),
            folder_total: Arc::clone(&import.folder_total),
            folder_done: Arc::clone(&import.folder_done),
            sidecar_total: Arc::clone(&import.sidecar_total),
            sidecar_done: Arc::clone(&import.sidecar_done),
            ..LightroomProgress::default()
        };
        let archive_dir = s.library.as_ref().filter(|library| library.on_disk).map(|library| library.dir.join("Interop"));
        let existing = s
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter_map(|p| match &p.source {
                Source::File { path } => Some((key(path), Shape::of(p))),
                _ => None,
            })
            .collect();
        Ok(Self {
            file_types: None,
            placeholder: crate::cloud_files::path_is_placeholder,
            region_frame: s.xmp.region_frame,
            path,
            update_existing,
            import,
            token: LightroomLibraryToken::capture(s),
            archive_dir,
            existing,
            progress,
            queue: VecDeque::new(),
            shapes: HashMap::new(),
            seen: HashSet::new(),
        })
    }

    /// Restrict this job to the chosen original formats, before any original is probed.
    pub fn with_file_types(mut self, types: Option<lightroom_catalog::FileTypes>) -> Self {
        self.file_types = types;
        self
    }

    /// Tests: tell online-only placeholders by `placeholder` (a test can't make a real one).
    #[cfg(test)]
    pub(crate) fn with_placeholder_check(mut self, placeholder: fn(&Path) -> bool) -> Self {
        self.placeholder = placeholder;
        self
    }

    /// The import's progress, to watch from another thread while the job runs.
    pub fn progress(&self) -> LightroomProgress {
        self.progress.clone()
    }

    pub fn token(&self) -> &LightroomLibraryToken {
        &self.token
    }

    /// Finish an owner commit's deferred archive-index write on a worker.
    pub fn finish_archive(finalization: LightroomArchiveFinalization) -> crate::Result<()> {
        finalization.finish()
    }

    /// Read and validate the catalog, stage its recovery archive and load the import index (off the
    /// owner thread). Progress: the catalog's tables, then one unit per photo.
    pub fn start(&mut self, cancel: &AtomicBool) -> crate::Result<LightroomStart> {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if let Some(dir) = self.archive_dir.as_deref() {
            // A backup is unpacked here before the archive is staged.
            require_index_folder(dir).map_err(|e| crate::EngineError::Other(format!("cannot import into this library: {e}")))?;
        }
        // (reading stops with a message when `cancel` is set: the flag says it was cancelled)
        let mut data = lightroom_catalog::read_source(
            &self.path,
            self.archive_dir.as_deref(),
            cancel,
            &self.progress.catalog_total,
            &self.progress.catalog_done,
        )
        .map_err(|e| if cancel.load(Ordering::Relaxed) { cancelled() } else { error(e) })?;
        lightroom_catalog::validate_for_job(&data).map_err(error)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let selected = self.file_types.as_ref().map(|types| data.selected_masters(types)).transpose().map_err(error)?;
        let index_path = self.archive_dir.as_ref().map(|dir| dir.join("lightroom-index.json"));
        let index = lightroom_catalog::load_index(index_path.as_deref())?;
        // Keep the full catalog in the recovery archive, including images outside this import's selection.
        let archive_path = stage_archive(self.archive_dir.as_deref(), &mut data)?;
        let excluded_images = selected.map_or(0, |ids| data.keep_masters(ids));
        self.ready(data, index, archive_path, excluded_images, cancel)
    }

    fn ready(
        &mut self,
        mut data: CatalogImport,
        index: ImportIndex,
        archive_path: Option<PathBuf>,
        excluded_images: usize,
        cancel: &AtomicBool,
    ) -> crate::Result<LightroomStart> {
        let mut photos = std::mem::take(&mut data.photos);
        self.plan_stem_sidecars(&photos, cancel)?;
        photos.sort_by_key(|p| lightroom_catalog::number_for_job(&p.image, "masterImage") != 0);
        // history and snapshots were for the archive only
        for p in &mut photos {
            p.history = Vec::new();
            p.snapshots = Vec::new();
        }
        let n = photos.len();
        let masters = photos.iter().filter(|p| lightroom_catalog::number_for_job(&p.image, "masterImage") == 0).count();
        // the catalog step's last unit (validation, archive, index), then the photos
        self.progress.read_total.store(masters, Ordering::Relaxed);
        self.progress.add_total.store(n, Ordering::Relaxed);
        self.progress.counted.store(true, Ordering::Release);
        self.progress.catalog_done.fetch_add(1, Ordering::Relaxed);
        self.progress.photos.store(true, Ordering::Relaxed);
        self.shapes = photos
            .iter()
            .filter_map(|p| {
                let master = lightroom_catalog::number_for_job(&p.image, "masterImage");
                (master != 0).then_some((master, None))
            })
            .collect();
        let apply = LightroomApply::new(data, &photos, self.update_existing, index);
        self.queue = photos.into();
        Ok(LightroomStart {
            apply,
            archive_path,
            excluded_images,
            photos: n,
            token: self.token.clone(),
            now: self.import.now().to_string(),
            progress: self.progress.clone(),
        })
    }

    /// Rank only selected originals that could contend for the same stem packet. Unique
    /// stems wait for their own batch, and contenders need only availability checks here.
    fn plan_stem_sidecars(&mut self, photos: &[CatalogPhoto], cancel: &AtomicBool) -> crate::Result<()> {
        let mut first = HashMap::new();
        let mut seen = HashSet::new();
        let mut contenders = Vec::new();
        for p in photos.iter().filter(|p| is_master(p) && p.original == lightroom_catalog::Original::Local) {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if !seen.insert(key(&p.path)) {
                continue;
            }
            match first.entry(crate::sidecar::stem_key(&p.path)) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(Some(p));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    contenders.extend(entry.get_mut().take());
                    contenders.push(p);
                }
            }
        }
        for p in contenders {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if p.original_is_file() && !(self.placeholder)(Path::new(&p.path)) {
                self.import.stem_rivals.plan(&p.path, predicted_kind(p));
            }
        }
        Ok(())
    }

    /// Probe and map the next photos (off the owner thread); `None` once every photo was prepared.
    /// Stops at the next original once `cancel` is set.
    pub fn next_batch(&mut self, cancel: &AtomicBool) -> Option<crate::Result<LightroomBatch>> {
        if self.queue.is_empty() {
            return None;
        }
        if cancel.load(Ordering::Relaxed) {
            return Some(Err(cancelled()));
        }
        let n = self.queue.len().min(BATCH);
        let photos: Vec<CatalogPhoto> = self.queue.drain(..n).collect();
        let before = self.progress.read_done.load(Ordering::Relaxed);
        // Each original is looked for once. A missing one is not read: its catalog record is
        // enough for a placeholder, and probing it would only add failed I/O and errors.
        let (mut paths, mut missing_sources, mut cloud_only, mut masters) = (Vec::new(), HashSet::new(), 0, 0usize);
        let revision = self.import.slideshow_revision.try_read().ok().map(|n| *n);
        let mut local_missing = Vec::new();
        for p in photos.iter().filter(|p| is_master(p)) {
            if cancel.load(Ordering::Relaxed) {
                return Some(Err(cancelled()));
            }
            masters += 1;
            let k = key(&p.path);
            self.import.stem_rivals.consume(&p.path, || predicted_kind(p));
            if !self.seen.insert(k.clone()) {
                continue;
            }
            if !p.original_is_file() {
                // A publisher can briefly leave the public name empty while replacing a JPEG.
                if p.original == lightroom_catalog::Original::Local {
                    local_missing.push(p.path.clone());
                }
                missing_sources.insert(k);
            } else if (self.placeholder)(Path::new(&p.path)) {
                cloud_only += 1;
            } else {
                paths.push(p.path.clone());
            }
        }
        let mut normal = if paths.is_empty() { Prepared::default() } else { self.import.prepare_files(paths, cancel) };
        normal.lightroom_revision = Some(revision.unwrap_or(0));
        normal.lightroom_missing = local_missing;
        if cancel.load(Ordering::Relaxed) {
            normal.rollback();
            return Some(Err(cancelled()));
        }
        // the shape of each photo-to-be: the library's photo, else the probed file, else the catalog's record
        let mut probe = Photo::new(PhotoId(0), Source::File { path: String::new() }, "", "", 0, 0, "");
        let probed: HashMap<String, Shape> = normal
            .readied()
            .map(|(path, info)| {
                probe.kind = info.kind;
                probe.format.clone_from(&info.format);
                probe.preview_only.clone_from(&info.preview_only);
                probe.meta.camera.clone_from(&info.meta.camera);
                (probe.width, probe.height) = (info.width, info.height);
                (key(path), Shape::of(&probe))
            })
            .collect();
        let mut mapped = Vec::with_capacity(photos.len());
        for src in photos {
            let master = lightroom_catalog::number_for_job(&src.image, "masterImage");
            let from_catalog = || Shape::of(&catalog_photo(&src, PhotoId(0), ""));
            let shape = if master == 0 {
                let k = key(&src.path);
                let shape = self.existing.get(&k).or_else(|| probed.get(&k)).copied().unwrap_or_else(from_catalog);
                if let Some(predicted) = self.shapes.get_mut(&src.source_id) {
                    *predicted = Some(shape);
                }
                shape
            } else {
                self.shapes.get(&master).copied().flatten().unwrap_or_else(from_catalog)
            };
            mapped.push(MappedPhoto::new(src, shape, self.region_frame));
        }
        // (an original already in the library is not read, but is done with)
        let probed = self.progress.read_done.load(Ordering::Relaxed) - before;
        self.progress.read_skipped.fetch_add(masters.saturating_sub(probed), Ordering::Relaxed);
        self.progress.prepared_masters.fetch_add(masters, Ordering::Relaxed);
        Some(Ok(LightroomBatch { photos: mapped, normal, missing_sources, cloud_only, token: self.token.clone() }))
    }
}

/// The owner half of a Lightroom import: batches added as they arrive, then the collections.
pub struct LightroomImport {
    apply: LightroomApply,
    archive_path: Option<PathBuf>,
    excluded_images: usize,
    token: LightroomLibraryToken,
    steps: lightroom_catalog::ImportSteps,
    photos: usize,
    now: String,
    progress: LightroomProgress,
}

impl LightroomImport {
    /// Begin adding `start`'s import to the session whose library started its job.
    pub fn begin(s: &crate::Session, start: LightroomStart) -> crate::Result<Self> {
        if !start.token.matches(s) {
            return Err(error("Lightroom import belongs to a different open library"));
        }
        start.apply.preflight(&s.catalog)?;
        Ok(Self {
            apply: start.apply,
            archive_path: start.archive_path,
            excluded_images: start.excluded_images,
            token: start.token,
            steps: lightroom_catalog::ImportSteps::default(),
            photos: start.photos,
            now: start.now,
            progress: start.progress,
        })
    }

    pub fn token(&self) -> &LightroomLibraryToken {
        &self.token
    }

    /// Photos added so far, and in all.
    pub fn progress(&self) -> (usize, usize) {
        (self.apply.len(), self.photos)
    }

    /// Number of records added to the library, including photos promoted from Local.
    pub fn imported(&self) -> usize {
        self.apply.imported()
    }

    /// Add one batch (its undo steps fold into the import's: [`lightroom_catalog::ImportSteps`]). No source,
    /// archive or index filesystem work; source XMP sidecars are never rewritten.
    ///
    /// A batch with virtual copies returns the import index's write, for the caller to run (on a
    /// worker, after the one before it) once the batch is saved: importing again after a crash
    /// finds a master by its path, but a virtual copy only through the index, and would add it
    /// again. (Copies come after every master, so this is the import's last few batches.)
    pub fn commit(&mut self, s: &mut crate::Session, mut batch: LightroomBatch) -> crate::Result<Option<LightroomArchiveFinalization>> {
        if !self.token.matches(s) || !batch.token.matches(s) {
            batch.normal.rollback();
            return Err(error("Lightroom import belongs to a different open library"));
        }
        // a command-scoped import must never rewrite source XMP sidecars (direct depth-0 callers
        // don't set this transient flag, so it can't affect a later command)
        if s.depth > 0 {
            s.skip_auto_write = true;
        }
        batch.normal.lightroom_revision.get_or_insert(0);
        batch.normal.verify_add(s);
        if batch.normal.readied().next().is_some() {
            batch.normal.revalidate_add(s);
        }
        let n = batch.photos.len();
        let copies = batch.photos.iter().any(|m| lightroom_catalog::number_for_job(&m.src.image, "masterImage") != 0);
        let Self { steps, apply, now, .. } = self;
        let commits = s.commits();
        let before = steps.run(s, |s| {
            // A duplicate-only batch can add its first record in apply.batch.
            // Cover both commits, but never wait for the publisher or hold a
            // read lock while verifying files.
            let revision = s.slideshow_revision.clone();
            let _claim = if batch.normal.scanned == 0 && batch.normal.lightroom_missing.is_empty() {
                None
            } else {
                Some(revision.try_read().map_err(|_| error("Slideshow export changed files during import. Try importing again."))?)
            };
            let before = s.before_steps(2);
            let files = match crate::import::commit_prepared(s, &options(), now, batch.normal) {
                Ok(files) => files,
                Err(e) => {
                    s.step_kept(before);
                    return Err(e);
                }
            };
            let file_step = s.committed_step(&before);
            if let Err(e) = apply.batch(s, batch.photos, files, &batch.missing_sources, batch.cloud_only) {
                if let Some(step) = file_step {
                    if let Err(back) = s.take_back(step, before) {
                        return Err(crate::EngineError::Other(format!("{e}; the photos it added could not be taken back: {back}")));
                    }
                } else {
                    s.step_kept(before);
                }
                return Err(e);
            }
            Ok(before)
        })?;
        s.step_kept(before);
        if s.commits() != commits {
            steps.record_top(s);
        }
        self.progress.add_done.fetch_add(n, Ordering::Relaxed);
        if !copies || self.token.library_dir().is_none() {
            return Ok(None);
        }
        self.index_write().map(Some)
    }

    /// The import index's write: the identities of the photos added so far (none for a library
    /// that isn't on disk).
    fn index_write(&self) -> crate::Result<LightroomArchiveFinalization> {
        let path = self.token.library_dir().map(|dir| dir.join("Interop/lightroom-index.json"));
        let bytes = if path.is_some() { Some(serde_json::to_vec(&self.apply.index).map_err(|e| error(e.to_string()))?) } else { None };
        Ok(LightroomArchiveFinalization { path, bytes })
    }

    /// Finish the import: its collections become albums when `complete` (every batch was added;
    /// a cancelled import adds them when imported again), and the report. The archive-index write (the photos added, so importing again continues) is
    /// returned for a worker.
    pub fn finish(mut self, s: &mut crate::Session, complete: bool) -> crate::Result<LightroomCompletion> {
        // (another library's undo steps and albums are not this import's to touch)
        if !self.token.matches(s) {
            return Err(error("Lightroom import belongs to a different open library"));
        }
        if s.depth > 0 {
            s.skip_auto_write = true;
        }
        let Self { steps, apply, archive_path, excluded_images, .. } = &mut self;
        let (report, before) = steps.run(s, |s| {
            let before = s.before_step();
            match apply.finish(s, complete, archive_path.as_deref(), *excluded_images) {
                Ok(report) => Ok((report, before)),
                Err(e) => {
                    s.step_kept(before);
                    Err(e)
                }
            }
        })?;
        s.step_kept(before);
        Ok(LightroomCompletion { report, finalization: self.index_write()? })
    }
}

fn is_master(photo: &CatalogPhoto) -> bool {
    lightroom_catalog::number_for_job(&photo.image, "masterImage") == 0
}

/// Rank from the original's extension before probing it. Sidecar ranking only distinguishes
/// raws from other media, including raws whose file probe can read only the embedded preview.
fn predicted_kind(photo: &CatalogPhoto) -> MediaKind {
    let ext = Path::new(&photo.path).extension().and_then(|ext| ext.to_str()).unwrap_or("");
    let raw = [
        "dng", "cr2", "cr3", "nef", "nrw", "arw", "sr2", "srf", "raf", "orf", "ori", "rw2", "rwl", "raw", "pef", "srw", "iiq", "crw", "mrw", "x3f",
        "kdc", "mos", "erf", "3fr", "fff", "mef",
    ];
    if raw.iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)) { MediaKind::Raw } else { MediaKind::Image }
}

fn options() -> ImportOptions {
    ImportOptions {
        mode: ImportMode::Add,
        on_deleted: crate::import::OnDeleted::Skip,
        headers_only: true,
        read_duplicates: true,
        ..Default::default()
    }
}

/// Drive the same pipeline for a synchronous command, making each copy batch durable before its
/// identities are published. A native writer may have only queued the log when persist returns.
pub(crate) fn run_sync(s: &mut crate::Session, job: &mut LightroomJob) -> crate::Result<Value> {
    let cancel = AtomicBool::new(false);
    let start = job.start(&cancel)?;
    drive_sync(s, job, start)
}

fn drive_sync(s: &mut crate::Session, job: &mut LightroomJob, start: LightroomStart) -> crate::Result<Value> {
    let cancel = AtomicBool::new(false);
    let mut import = LightroomImport::begin(s, start)?;
    if let Err(e) = add_batches(s, job, &mut import, &cancel) {
        // Batches already added stay, as one undo step with their index (as for a cancelled
        // import, which importing again continues), without collections. A failure of the
        // finishing itself adds nothing to the error the caller gets.
        if import.progress().0 > 0
            && let Ok(completion) = import.finish(s, false)
        {
            let _ = save_index(s, completion.finalization);
        }
        return Err(e);
    }
    let completion = import.finish(s, true)?;
    save_index(s, completion.finalization)?;
    Ok(completion.report)
}

/// Add every batch, making each one durable (and a copy batch's identities) before the next.
fn add_batches(s: &mut crate::Session, job: &mut LightroomJob, import: &mut LightroomImport, cancel: &AtomicBool) -> crate::Result<()> {
    while let Some(batch) = job.next_batch(cancel) {
        let index = import.commit(s, batch?)?;
        if import.token().library_dir().is_some() {
            s.persist()?;
        }
        if let Some(index) = index {
            s.flush_log()?;
            index.finish()?;
        }
    }
    Ok(())
}

fn save_index(s: &mut crate::Session, index: LightroomArchiveFinalization) -> crate::Result<()> {
    if index.path().is_some() {
        s.persist()?;
        s.flush_log()?;
    }
    index.finish()
}

#[cfg(test)]
pub(crate) fn run_fixture(s: &mut crate::Session, mut data: CatalogImport, update_existing: bool) -> crate::Result<Value> {
    lightroom_catalog::refuse_non_media(&mut data);
    lightroom_catalog::validate_for_job(&data).map_err(error)?;
    let mut job = LightroomJob::new(s, PathBuf::from(&data.source), update_existing)?;
    let index_path = job.archive_dir.as_ref().map(|dir| dir.join("lightroom-index.json"));
    let index = lightroom_catalog::load_index(index_path.as_deref())?;
    let archive = stage_archive(job.archive_dir.as_deref(), &mut data)?;
    let start = job.ready(data, index, archive, 0, &AtomicBool::new(false))?;
    drive_sync(s, &mut job, start)
}

/// Prepare synthetic or real batches before committing them in tests that interleave edits with
/// worker preparation. The production API passes each batch to the owner as soon as it is ready.
#[cfg(test)]
pub(crate) struct TestPrepared {
    start: LightroomStart,
    batches: Vec<LightroomBatch>,
}

#[cfg(test)]
impl LightroomJob {
    pub(crate) fn prepare(&mut self, cancel: &AtomicBool) -> crate::Result<TestPrepared> {
        let start = self.start(cancel)?;
        let mut batches = Vec::new();
        while let Some(batch) = self.next_batch(cancel) {
            batches.push(batch?);
        }
        Ok(TestPrepared { start, batches })
    }
}

#[cfg(test)]
pub(crate) fn commit_prepared(s: &mut crate::Session, prepared: TestPrepared) -> crate::Result<LightroomCompletion> {
    let mut import = LightroomImport::begin(s, prepared.start)?;
    for batch in prepared.batches {
        if let Some(index) = import.commit(s, batch)? {
            save_index(s, index)?;
        }
    }
    import.finish(s, true)
}
#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::Op;
    use std::collections::BTreeMap;

    fn image(id: i64, extra: &[(&str, Value)]) -> BTreeMap<String, Value> {
        let mut image = BTreeMap::from([
            ("id_local".into(), serde_json::json!(id)),
            ("fileFormat".into(), serde_json::json!("JPG")),
            ("fileWidth".into(), serde_json::json!(1)),
            ("fileHeight".into(), serde_json::json!(1)),
        ]);
        for (k, v) in extra {
            image.insert((*k).into(), v.clone());
        }
        image
    }

    fn photo(id: i64, path: &str, extra: &[(&str, Value)]) -> CatalogPhoto {
        CatalogPhoto {
            source_id: id,
            uuid: format!("fixture-{id}"),
            path: path.into(),
            image: image(id, extra),
            settings: String::new(),
            untouched: false,
            caption: String::new(),
            xmp: String::new(),
            keywords: Vec::new(),
            history: Vec::new(),
            snapshots: Vec::new(),
            original: lightroom_catalog::Original::Local,
        }
    }

    fn empty_data() -> CatalogImport {
        CatalogImport {
            source: "fixture.lrcat".into(),
            catalog_id: None,
            catalog_path: None,
            photos: Vec::new(),
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
            keywords_read: true,
            captions_read: true,
        }
    }

    fn start(s: &crate::Session, count: usize) -> LightroomStart {
        start_with_photos(s, empty_data(), &[], count)
    }

    fn start_with_photos(s: &crate::Session, data: CatalogImport, photos: &[CatalogPhoto], count: usize) -> LightroomStart {
        LightroomStart {
            apply: LightroomApply::new(data, photos, false, ImportIndex::default()),
            archive_path: None,
            excluded_images: 0,
            photos: count,
            token: LightroomLibraryToken::capture(s),
            now: "2026-01-01T00:00:00".into(),
            progress: LightroomProgress::default(),
        }
    }

    /// A batch of photos whose originals are missing (as a worker hands it over).
    fn batch(s: &crate::Session, photos: Vec<CatalogPhoto>) -> LightroomBatch {
        let missing_sources = photos.iter().map(|p| key(&p.path)).collect();
        let photos = photos
            .into_iter()
            .map(|p| {
                let shape = Shape::of(&catalog_photo(&p, PhotoId(0), ""));
                MappedPhoto::new(p, shape, s.xmp.region_frame)
            })
            .collect();
        LightroomBatch { photos, normal: Prepared::default(), missing_sources, cloud_only: 0, token: LightroomLibraryToken::capture(s) }
    }

    fn import_all(s: &mut crate::Session, batches: Vec<Vec<CatalogPhoto>>) -> LightroomCompletion {
        let n = batches.iter().map(Vec::len).sum();
        let mut import = LightroomImport::begin(s, start(s, n)).unwrap();
        for photos in batches {
            let b = batch(s, photos);
            import.commit(s, b).unwrap();
        }
        import.finish(s, true).unwrap()
    }

    /// One count for the whole import read "14 of 24554" while the photos were read, then twice
    /// the number of photos: each step has its own count, and the whole only moves forward.
    #[test]
    fn progress_names_each_step_with_its_own_count() {
        let p = LightroomProgress::default();
        let set = |n: &AtomicUsize, v: usize| n.store(v, Ordering::Relaxed);
        assert_eq!(p.step(), (LightroomStep::Catalog, 0, 0));
        assert_eq!(p.fraction(), 0.0);
        set(&p.catalog_total, 14);
        set(&p.catalog_done, 7);
        assert_eq!(p.step(), (LightroomStep::Catalog, 7, 14));
        let mut last = p.fraction();
        assert!(last > 0.0);
        let mut forward = |p: &LightroomProgress| {
            let f = p.fraction();
            assert!(f >= last && f <= 1.0, "{f} after {last}");
            last = f;
        };
        set(&p.catalog_done, 14);
        p.photos.store(true, Ordering::Relaxed);
        assert_eq!(p.step(), (LightroomStep::ReadPhotos, 0, 0), "the photos are not counted yet");
        forward(&p);
        set(&p.add_total, 101);
        set(&p.add_done, 1);
        assert_eq!(p.step(), (LightroomStep::ReadPhotos, 0, 0), "a photo the library has, while the others are not counted yet");
        forward(&p);
        set(&p.read_total, 100);
        set(&p.probe_total, 100);
        set(&p.folder_total, 10);
        set(&p.sidecar_total, 100);
        p.counted.store(true, Ordering::Relaxed);
        set(&p.read_done, 40);
        assert_eq!(p.step(), (LightroomStep::ReadPhotos, 40, 100));
        forward(&p);
        set(&p.read_done, 100);
        set(&p.folder_done, 4);
        assert_eq!(p.step(), (LightroomStep::Folders, 4, 10));
        forward(&p);
        set(&p.folder_done, 10);
        set(&p.sidecar_done, 60);
        assert_eq!(p.step(), (LightroomStep::Sidecars, 60, 100), "not \"0 of 100\" added while the sidecars are looked for");
        forward(&p);
        set(&p.sidecar_done, 100);
        set(&p.prepared_masters, 100);
        set(&p.add_done, 25);
        assert_eq!(p.step(), (LightroomStep::AddPhotos, 25, 101));
        forward(&p);
        set(&p.add_done, 101);
        forward(&p);
        assert!(p.fraction() > 0.999);
        // every photo already in the library: nothing to read
        let known = LightroomProgress::default();
        known.photos.store(true, Ordering::Relaxed);
        set(&known.add_total, 5);
        set(&known.add_done, 5);
        known.counted.store(true, Ordering::Relaxed);
        assert_eq!(known.step(), (LightroomStep::AddPhotos, 5, 5));
    }

    #[test]
    fn cancelled_import_before_any_batch_leaves_the_catalog_unchanged() {
        let mut session = crate::Session::new();
        let before = session.catalog.to_snapshot();
        let import = LightroomImport::begin(&session, start(&session, 3)).unwrap();
        let completion = import.finish(&mut session, false).unwrap();
        assert_eq!(completion.report["cancelled"], true);
        assert_eq!(completion.report["photos"], 0);
        assert_eq!(session.catalog.to_snapshot(), before);
        assert!(session.undo.is_empty());
    }

    /// Cancelling while the catalog is read is [`crate::ErrorKind::Cancelled`] whatever the message
    /// says, and a failure that is not a cancellation is not one, even when its text says "cancelled".
    #[test]
    fn a_cancelled_read_is_cancelled_by_kind() {
        let mut session = crate::Session::new();
        let mut job = LightroomJob::new(&mut session, PathBuf::from("/nonexistent/cancelled.lrcat"), false).unwrap();
        let Err(e) = job.start(&AtomicBool::new(true)) else { panic!("cancelled before it started") };
        assert_eq!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
        // the `error` text clients see is unchanged
        assert_eq!(e.to_string(), "invalid parameters for `library.importLightroom`: Lightroom import cancelled");
        let Err(e) = job.start(&AtomicBool::new(false)) else { panic!("no such catalog") };
        assert_ne!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
    }

    #[test]
    fn library_identity_rejects_late_batches_after_reopen() {
        let mut session = crate::Session::new();
        let token = LightroomLibraryToken::capture(&session);
        assert!(token.matches(&session));
        let mut import = LightroomImport::begin(&session, start(&session, 1)).unwrap();
        session.library_identity = Arc::new(());
        assert!(!token.matches(&session));
        let b = batch(&session, vec![photo(1, "/missing/late.jpg", &[])]);
        assert!(import.commit(&mut session, b).is_err());
        assert!(session.catalog.is_empty());
        session.commit("other library's step", lightcraft_catalog::Op::Batch { ops: Vec::new() }).unwrap();
        session.commit("and another", lightcraft_catalog::Op::Batch { ops: Vec::new() }).unwrap();
        assert!(import.finish(&mut session, false).is_err());
        assert_eq!(session.undo.len(), 2, "the other library's undo steps stay as they are");
        assert!(LightroomImport::begin(&session, LightroomStart { token, ..start(&session, 1) }).is_err());
    }

    #[test]
    fn reimport_preserves_current_edit_and_uses_one_undo_per_import() {
        let mut session = crate::Session::new();
        let path = "/missing/lightroom-job-edit.jpg";
        let first = import_all(&mut session, vec![vec![photo(1, path, &[("rating", serde_json::json!(4))])]]);
        assert_eq!(first.report["mapping"]["1"].as_u64(), Some(1));
        assert_eq!(session.undo.len(), 1);
        let id = PhotoId(1);
        let mut personal = lightcraft_develop::DevelopSettings::default();
        personal.light.exposure = 1.5;
        session.set_develop(id, personal, "Personal").unwrap();
        let before = session.catalog.photo(id).map(|photo| photo.develop.clone());
        import_all(&mut session, vec![vec![photo(1, path, &[("rating", serde_json::json!(5))])]]);
        assert_eq!(session.catalog.photo(id).map(|photo| photo.develop.clone()), before);
        assert_eq!(session.catalog.photo(id).map(|photo| photo.rating), Some(5));
        assert_eq!(session.undo.len(), 3);
    }

    /// A photo outside the import, to take undo steps on.
    fn rated_photo(session: &mut crate::Session) -> PhotoId {
        let p = Photo::new(session.catalog.alloc_photo_id(), Source::File { path: "/missing/other.jpg".into() }, "other.jpg", "JPEG", 1, 1, "now");
        let id = p.id;
        session.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }

    /// The import is one undo step even with the undo stack at its cap, where its length stops
    /// growing: counting steps by that length merged nothing (review of #1735).
    #[test]
    fn a_full_undo_stack_still_gets_one_step() {
        let mut session = crate::Session::new();
        let other = rated_photo(&mut session);
        for i in 0..1000 {
            session.commit("earlier", Op::SetRating { id: other, rating: (i % 5) as u8 }).unwrap();
        }
        assert_eq!(session.undo.len(), 1000);
        let mut import = LightroomImport::begin(&session, start(&session, 3)).unwrap();
        for i in 1..=3 {
            let b = batch(&session, vec![photo(i, &format!("/missing/full-{i}.jpg"), &[])]);
            import.commit(&mut session, b).unwrap();
        }
        import.finish(&mut session, true).unwrap();
        assert_eq!(session.catalog.len(), 4);
        assert_eq!(session.undo.last().map(|e| e.label.as_str()), Some("Import Lightroom Catalog"));
        assert_eq!(session.undo.get(session.undo.len() - 2).map(|e| e.label.as_str()), Some("earlier"));
        session.undo_step().unwrap();
        assert_eq!(session.catalog.len(), 1, "one undo takes the whole import back");
    }

    #[test]
    fn file_batches_and_collections_only_displace_one_entry_at_the_undo_cap() {
        let (dir, source) = catalog_with_original("file-steps-at-cap");
        let path = dir.0.join("Photos/test.ARW");
        let second = dir.0.join("Photos/second.jpg");
        std::fs::write(&second, b"another original").unwrap();
        let mut s = crate::Session::new();
        s.media.header_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "JPEG".into(), width: 20, height: 10, ..Default::default() })));
        let id = rated_photo(&mut s);
        for i in 0..crate::UNDO_LIMIT {
            s.commit(&format!("earlier {i}"), Op::SetRating { id, rating: (i % 5) as u8 }).unwrap();
        }
        let earlier = undo_labels(&s);
        let mut data = empty_data();
        data.photos.push(photo(1, &path.to_string_lossy(), &[]));
        for i in 1..BATCH {
            data.photos.push(photo(i as i64 + 1, &dir.0.join(format!("missing-{i}.jpg")).to_string_lossy(), &[]));
        }
        data.photos.push(photo(BATCH as i64 + 1, &second.to_string_lossy(), &[]));
        data.collections.push(BTreeMap::from([("id_local".into(), 7.into()), ("name".into(), "Keepers".into())]));
        let cancel = AtomicBool::new(false);
        let mut job = LightroomJob::new(&mut s, source, false).unwrap();
        let start = job.ready(data, ImportIndex::default(), None, 0, &cancel).unwrap();
        assert_eq!(drive_sync(&mut s, &mut job, start).unwrap()["collections"], 1);
        assert_eq!(s.catalog.len(), BATCH + 2);
        assert_eq!(s.undo.len(), crate::UNDO_LIMIT);
        assert_eq!(&undo_labels(&s)[..crate::UNDO_LIMIT - 1], &earlier[1..]);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), 1);
        assert!(s.catalog.albums().next().is_none());
    }

    #[test]
    fn undo_of_many_batches_replays_from_the_log() {
        let (dir, _) = catalog_with_original("undo-many-batches");
        let library = dir.0.join("Library");
        let mut s = crate::Session::new();
        s.open_library(&library, false).unwrap();
        let other = rated_photo(&mut s);
        const BATCHES: usize = 80;
        let mut import = LightroomImport::begin(&s, start(&s, BATCHES * 2)).unwrap();
        for i in 0..BATCHES as i64 {
            let imported = photo(i * 2, &format!("/missing/undo-many-{i}.jpg"), &[]);
            let repeated = photo(i * 2 + 1, "/missing/other.jpg", &[("rating", 4.into())]);
            let batch = batch(&s, vec![imported, repeated]);
            import.commit(&mut s, batch).unwrap();
        }
        import.finish(&mut s, true).unwrap();
        s.persist().unwrap();
        s.flush_log().unwrap();
        assert_eq!(s.catalog.len(), BATCHES + 1);
        assert_eq!(s.catalog.photo(other).unwrap().rating, 4);
        s.undo_step().unwrap();
        s.persist().unwrap();
        s.flush_log().unwrap();
        drop(s); // Leave the undo in the log, without a close-time snapshot.
        let mut reopened = crate::Session::new();
        let load = reopened.open_library(library, false).unwrap();
        assert!(load.replayed > BATCHES && load.torn_bytes == 0 && load.failed == 0, "{load:?}");
        assert_eq!(reopened.catalog.len(), 1);
        assert_eq!(reopened.catalog.photo(other).unwrap().rating, 0);
    }

    /// An edit made while the import runs stays its own undo step: it isn't merged into the
    /// import's, and the import goes on in a new step after it (review of #1735).
    #[test]
    fn an_edit_during_the_import_stays_its_own_step() {
        let mut session = crate::Session::new();
        let mut import = LightroomImport::begin(&session, start(&session, 2)).unwrap();
        let b = batch(&session, vec![photo(1, "/missing/edit-1.jpg", &[])]);
        import.commit(&mut session, b).unwrap();
        let first = session.catalog.photos().next().map(|p| p.id).unwrap();
        session.commit("Rate", Op::SetRating { id: first, rating: 4 }).unwrap();
        let b = batch(&session, vec![photo(2, "/missing/edit-2.jpg", &[])]);
        import.commit(&mut session, b).unwrap();
        import.finish(&mut session, true).unwrap();
        let labels: Vec<_> = session.undo.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Import Lightroom Catalog", "Rate", "Import Lightroom Catalog"]);
        session.undo_step().unwrap();
        assert_eq!(session.catalog.len(), 1, "the second part of the import is undone");
        assert_eq!(session.catalog.photo(first).map(|p| p.rating), Some(4), "the edit is not");
        session.undo_step().unwrap();
        assert_eq!(session.catalog.photo(first).map(|p| p.rating), Some(0), "then the edit");
        session.undo_step().unwrap();
        assert_eq!(session.catalog.len(), 0);
    }

    /// An undo during the import ends the import's step: the next batch starts a new one instead
    /// of folding into whatever is on top of the stack now.
    #[test]
    fn an_undo_during_the_import_is_not_folded_into_it() {
        let mut session = crate::Session::new();
        let other = rated_photo(&mut session);
        session.undo.clear();
        session.commit("Rate", Op::SetRating { id: other, rating: 1 }).unwrap();
        let mut import = LightroomImport::begin(&session, start(&session, 2)).unwrap();
        let b = batch(&session, vec![photo(1, "/missing/undo-1.jpg", &[])]);
        import.commit(&mut session, b).unwrap();
        session.undo_step().unwrap();
        let b = batch(&session, vec![photo(2, "/missing/undo-2.jpg", &[])]);
        import.commit(&mut session, b).unwrap();
        import.finish(&mut session, true).unwrap();
        let labels: Vec<_> = session.undo.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Rate", "Import Lightroom Catalog"], "the earlier step stays its own");
    }

    #[test]
    fn batches_add_photos_as_they_come_and_one_undo_takes_all_back() {
        let mut session = crate::Session::new();
        // the virtual copy's master is in the first batch, the copy in the last
        let mut first: Vec<_> = (1..=BATCH as i64).map(|i| photo(i, &format!("/missing/batch-{i}.jpg"), &[])).collect();
        first[0].image.insert("rating".into(), serde_json::json!(3));
        let copy = photo(9999, "/missing/batch-1.jpg", &[("masterImage", serde_json::json!(1)), ("copyName", serde_json::json!("Mono"))]);
        let mut import = LightroomImport::begin(&session, start(&session, BATCH + 1)).unwrap();
        let b = batch(&session, first);
        import.commit(&mut session, b).unwrap();
        assert_eq!(session.catalog.len(), BATCH, "the first batch is in the library before the next arrives");
        assert_eq!(import.progress(), (BATCH, BATCH + 1));
        let b = batch(&session, vec![copy]);
        import.commit(&mut session, b).unwrap();
        let completion = import.finish(&mut session, true).unwrap();
        assert_eq!(completion.report["photos"], BATCH + 1);
        let copy = session.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
        assert_eq!(copy.copy_of, Some(PhotoId(completion.report["mapping"]["1"].as_u64().unwrap())));
        assert_eq!(session.undo.len(), 1);
        session.undo_step().unwrap();
        assert!(session.catalog.is_empty());
    }

    #[test]
    fn a_cancelled_import_keeps_what_was_added_without_collections() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = crate::Session::new();
        session.open_library(&dir, false).unwrap();
        require_index_folder(&dir.join("Interop")).unwrap();
        let mut s0 = start(&session, 2);
        let collections = vec![BTreeMap::from([
            ("id_local".into(), serde_json::json!(7)),
            ("name".into(), serde_json::json!("Keepers")),
            ("creationId".into(), serde_json::json!("collection")),
        ])];
        let members = vec![BTreeMap::from([("collection".into(), serde_json::json!(7)), ("image".into(), serde_json::json!(1))])];
        s0.apply.set_collections(collections, members);
        let mut import = LightroomImport::begin(&session, s0).unwrap();
        let b = batch(&session, vec![photo(1, "/missing/kept.jpg", &[])]);
        import.commit(&mut session, b).unwrap();
        let completion = import.finish(&mut session, false).unwrap();
        assert_eq!(completion.report["cancelled"], true);
        assert_eq!((completion.report["photos"].as_u64(), completion.report["collections"].as_u64()), (Some(1), Some(0)));
        assert_eq!(session.catalog.len(), 1);
        assert!(session.catalog.albums().next().is_none());
        // the identity of what was added is kept, so importing again continues
        let index_path = completion.finalization.path().unwrap().to_path_buf();
        save_index(&mut session, completion.finalization).unwrap();
        let index = lightroom_catalog::load_index(Some(&index_path)).unwrap();
        assert_eq!(index.photos.get("fixture-1"), Some(&1));
        // (the library's journal writes its snapshot on a thread of its own: dropping the session waits for it)
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A synchronous import whose later batch fails keeps the batches already added, as a cancelled one does: one
    /// undo step, no collections, and their identities in the import index (so importing again continues).
    #[test]
    fn a_later_batch_failing_keeps_the_earlier_batches_with_their_index() {
        let (dir, source) = catalog_with_original("later-batch-fails");
        let library = dir.0.join("library");
        let mut s = crate::Session::new();
        s.open_library(&library, false).unwrap();
        require_index_folder(&library.join("Interop")).unwrap();
        let mut data = empty_data();
        data.photos = (1..=BATCH as i64).map(|i| photo(i, &dir.0.join(format!("missing-{i}.jpg")).to_string_lossy(), &[])).collect();
        data.collections.push(BTreeMap::from([("id_local".into(), 7.into()), ("name".into(), "Keepers".into())]));
        let cancel = AtomicBool::new(false);
        let mut job = LightroomJob::new(&mut s, source, false).unwrap();
        let start = job.ready(data, ImportIndex::default(), None, 0, &cancel).unwrap();
        // a virtual copy whose master the import does not know fails the batch after the first
        let copy = photo(BATCH as i64 + 1, &dir.0.join("copy.jpg").to_string_lossy(), &[("masterImage", serde_json::json!(999_999))]);
        job.queue.push_back(copy);
        let e = drive_sync(&mut s, &mut job, start).unwrap_err().to_string();
        assert!(e.contains("missing master"), "{e}");
        assert_eq!(s.catalog.len(), BATCH, "the first batch stays");
        assert!(s.catalog.albums().next().is_none(), "no collections");
        assert_eq!(s.undo.len(), 1, "one undo step");
        let index = lightroom_catalog::load_index(Some(&library.join("Interop/lightroom-index.json"))).unwrap();
        assert_eq!(index.photos.len(), BATCH, "the index lists the photos added");
        assert_eq!(index.photos.get("fixture-1"), Some(&1));
        // (the library's journal writes its snapshot on a thread of its own: dropping the session waits for it)
        drop(s);
    }

    /// Importing again after a crash finds a master by its path, but a virtual copy only through
    /// the import index: a batch of copies hands back the index's write, so a crash before the
    /// import finishes doesn't add the saved copies a second time.
    #[test]
    fn a_crash_after_a_batch_of_copies_keeps_them_matched() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-crash-copies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = crate::Session::new();
        session.open_library(&dir, false).unwrap();
        require_index_folder(&dir.join("Interop")).unwrap();
        let master = || photo(1, "/missing/crash.jpg", &[]);
        let copy = || photo(2, "/missing/crash.jpg", &[("masterImage", serde_json::json!(1)), ("copyName", serde_json::json!("Mono"))]);
        let initial = start_with_photos(&session, empty_data(), &[master(), copy()], 2);
        let mut import = LightroomImport::begin(&session, initial).unwrap();
        let b = batch(&session, vec![master()]);
        assert!(import.commit(&mut session, b).unwrap().is_none(), "masters are found again by their path");
        let b = batch(&session, vec![copy()]);
        let write = import.commit(&mut session, b).unwrap().expect("a batch of copies writes the index");
        let index_path = write.path().unwrap().to_path_buf();
        save_index(&mut session, write).unwrap();
        // the app stops here: `finish` never runs
        drop(import);
        drop(session);
        let mut session = crate::Session::new();
        session.open_library(&dir, false).unwrap();
        assert_eq!(session.catalog.len(), 2);
        let mut again = start_with_photos(&session, empty_data(), &[master(), copy()], 2);
        again.apply.index = lightroom_catalog::load_index(Some(&index_path)).unwrap();
        let mut import = LightroomImport::begin(&session, again).unwrap();
        for photos in [vec![master()], vec![copy()]] {
            let b = batch(&session, photos);
            import.commit(&mut session, b).unwrap();
        }
        let completion = import.finish(&mut session, true).unwrap();
        assert_eq!(session.catalog.len(), 2, "the saved copy is matched, not added again: {}", completion.report);
        assert_eq!(completion.report["imported"], 0);
        // (the library's journal writes its snapshot on a thread of its own: dropping the session waits for it)
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_history_archive_keeps_the_import_successful_with_warning() {
        let archive_dir = std::env::temp_dir().join(format!("lightcraft-lr-prepared-scale-{}", std::process::id()));
        let mut data = empty_data();
        data.photos = (0..5_000)
            .map(|source_id| {
                let mut p = photo(source_id, &format!("/missing/scale-{source_id}.jpg"), &[]);
                p.history = vec![BTreeMap::from([("text".into(), serde_json::json!(format!("history-{source_id}-{}", "x".repeat(8 * 1024))))])];
                p
            })
            .collect();
        let archive_path = stage_archive(Some(&archive_dir), &mut data).unwrap();
        assert!(archive_path.is_some());
        let mut session = crate::Session::new();
        let photos = std::mem::take(&mut data.photos);
        let mut s0 = start_with_photos(&session, data, &photos, photos.len());
        s0.archive_path = archive_path;
        let mut import = LightroomImport::begin(&session, s0).unwrap();
        for chunk in photos.chunks(BATCH) {
            let b = batch(&session, chunk.to_vec());
            import.commit(&mut session, b).unwrap();
        }
        let completion = import.finish(&mut session, true).unwrap();
        assert_eq!(completion.report["photos"], 5_000);
        assert!(completion.report["warnings"].as_array().is_some_and(|warnings| {
            warnings.iter().any(|warning| warning == "Lightroom source archive exceeded 32 MiB; archived without history-step and snapshot settings")
        }));
        assert_eq!(session.catalog.len(), 5_000);
        assert_eq!(session.undo.len(), 1);
        std::fs::remove_dir_all(archive_dir).unwrap();
    }

    #[test]
    fn execute_fn_import_does_not_rewrite_source_sidecar() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-job-sidecar-{}", std::process::id()));
        let path = dir.join("source.jpg");
        let sidecar = dir.join("source.xmp");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"fixture").unwrap();
        std::fs::write(&sidecar, b"original sidecar").unwrap();
        let original = std::fs::read(&sidecar).unwrap();
        let mut session = crate::Session::new();
        session.xmp.auto_write = true;
        let mut import = LightroomImport::begin(&session, start(&session, 1)).unwrap();
        let result = session.execute_fn("library.importLightroom", |s| {
            let b = batch(s, vec![photo(1, &path.to_string_lossy(), &[("rating", serde_json::json!(5))])]);
            import.commit(s, b)?;
            Ok(Value::Null)
        });
        assert!(result.is_ok());
        let result = session.execute_fn("library.importLightroom", |s| Ok(import.finish(s, true)?.report));
        assert!(result.is_ok());
        assert_eq!(std::fs::read(&sidecar).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A catalog of real files on disk read end to end: reading counts its tables, then each
    /// original as it is probed; a cancel between batches stops the worker.
    #[test]
    fn job_reads_in_batches_and_counts_each_original() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-job-batches-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = crate::Session::new();
        let probes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&probes);
        session.media.header_probe = Some(Arc::new(move |path: &str| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(crate::media::ProbeInfo {
                format: "JPEG".into(),
                width: 4,
                height: 3,
                file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                ..Default::default()
            })
        }));
        let mut job = LightroomJob::new(&mut session, dir.join("none.lrcat"), false).unwrap();
        let photos: Vec<_> = (1..=(BATCH + 2) as i64)
            .map(|i| {
                let path = dir.join(format!("p{i}.jpg"));
                std::fs::write(&path, b"jpeg").unwrap();
                photo(i, &path.to_string_lossy(), &[])
            })
            .collect();
        let n = photos.len();
        job.queue = photos.into();
        job.progress.read_total.store(n, Ordering::Relaxed);
        job.progress.add_total.store(n, Ordering::Relaxed);
        job.progress.counted.store(true, Ordering::Release);
        job.progress.photos.store(true, Ordering::Relaxed);
        let cancel = AtomicBool::new(false);
        let first = job.next_batch(&cancel).unwrap().unwrap();
        assert_eq!(first.len(), BATCH);
        assert_eq!(probes.load(Ordering::Relaxed), BATCH, "the header probe describes the originals");
        assert_eq!(job.progress().step(), (LightroomStep::ReadPhotos, BATCH, n), "each original counts as it is read");
        cancel.store(true, Ordering::Relaxed);
        let Some(Err(e)) = job.next_batch(&cancel) else { panic!("a cancel stops before the next batch") };
        assert_eq!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
        cancel.store(false, Ordering::Relaxed);
        let mut import = LightroomImport::begin(&session, LightroomStart { progress: job.progress(), ..start(&session, n) }).unwrap();
        import.commit(&mut session, first).unwrap();
        let second = job.next_batch(&cancel).unwrap().unwrap();
        assert_eq!(second.len(), 2);
        assert_eq!(job.progress().step(), (LightroomStep::AddPhotos, BATCH, n), "every original read: the adding is counted");
        import.commit(&mut session, second).unwrap();
        assert_eq!(job.progress().step(), (LightroomStep::AddPhotos, n, n));
        assert!(job.next_batch(&cancel).is_none());
        let report = import.finish(&mut session, true).unwrap().report;
        assert_eq!((report["photos"].as_u64(), report["imported"].as_u64()), (Some(n as u64), Some(n as u64)));
        assert!(session.catalog.photos().all(|p| (p.width, p.height) == (4, 3) && p.content_hash.is_none()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancellation_before_commit_leaves_owner_catalog_unchanged() {
        let mut s = crate::Session::new();
        let before = s.catalog.to_snapshot();
        let mut job = LightroomJob::new(&mut s, "fixture.lrcat".into(), false).unwrap();
        job.queue.push_back(photo(1, "/missing/cancelled.jpg", &[]));
        let Some(Err(e)) = job.next_batch(&AtomicBool::new(true)) else { panic!("cancelled batch was prepared") };
        assert_eq!(e.kind(), crate::ErrorKind::Cancelled);
        assert_eq!(s.catalog.to_snapshot(), before);
        assert!(s.undo.is_empty());
    }

    #[test]
    fn library_identity_rejects_late_completion_after_reopen() {
        let mut session = crate::Session::new();
        let token = LightroomLibraryToken::capture(&session);
        assert!(token.matches(&session));
        session.library_identity = Arc::new(());
        session.sync_frames = Default::default();
        assert!(!token.matches(&session));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_withdrawn_slide_is_not_added_as_an_offline_lightroom_original() {
        let dir = crate::tests::TestDir::new("lightroom-pending-add");
        let file = dir.join("slide.jpg");
        let path = file.to_string_lossy().into_owned();
        for withdrawn in [true, false] {
            let mut s = crate::Session::new().with_fs();
            crate::tests_xmp::write_jpeg(&file, None);
            let mut job = crate::import::ImportJob::new(&mut s, ImportOptions::default()).unwrap();
            let mut prepared = batch(&s, vec![photo(1, &path, &[])]);
            prepared.missing_sources.clear();
            prepared.normal = job.prepare(std::slice::from_ref(&path), &AtomicBool::new(false));
            *s.slideshow_revision.write().unwrap() += 1;
            if withdrawn {
                std::fs::remove_file(&file).unwrap();
            }
            let prepared = TestPrepared { start: start(&s, 1), batches: vec![prepared] };
            let result = commit_prepared(&mut s, prepared);
            if withdrawn {
                assert!(s.catalog.photos().next().is_none());
                assert!(result.is_err());
                assert!(s.undo.is_empty());
            } else {
                result.unwrap();
                assert!(s.catalog.photos().next().unwrap().content_hash.is_some());
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod slideshow_sources {
        use super::*;
        use crate::lightroom_catalog::tests::{native_catalog, photo_tables};
        use crate::lightroom_sqlite::Value as Sql;
        use std::{fs, sync::mpsc};

        fn job(s: &mut crate::Session, root: &Path) -> LightroomJob {
            let source = root.join("test.lrcat");
            let mut tables = photo_tables((root.to_str().unwrap(), ""));
            tables[2].2[2] = Sql::Text("slide.jpg".into());
            tables[3].2[3] = Sql::Text("JPG".into());
            fs::write(&source, native_catalog(&tables)).unwrap();
            LightroomJob::new(s, source, false).unwrap()
        }

        fn through_queue(s: &crate::Session, batch: LightroomBatch, cancel: &Arc<AtomicBool>) -> LightroomBatch {
            let (tx, rx) = mpsc::channel();
            assert!(tx.send(batch).is_ok());
            let mut queue = crate::import::ImportQueue::new(rx, |batch| Some(batch.additions()));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                match queue.try_recv(s, cancel) {
                    Ok(batch) => return batch,
                    Err(mpsc::TryRecvError::Empty) if std::time::Instant::now() < until => std::thread::yield_now(),
                    _ => panic!("missing Lightroom batch"),
                }
            }
        }

        #[test]
        fn a_duplicate_must_still_match_when_lightroom_adds_its_own_record() {
            for (late_match, queued) in [(false, true), (true, true), (false, false)] {
                for (before_queue, replace) in [(true, true), (false, true), (true, false)] {
                    let dir = crate::tests::TestDir::new("lightroom-duplicate");
                    let root = dir.join("lr");
                    fs::create_dir_all(root.join("Photos")).unwrap();
                    let slide = root.join("Photos").join("slide.jpg");
                    let other = root.join("other.jpg");
                    crate::tests_xmp::write_jpeg(&other, None);
                    let bytes = fs::read(&other).unwrap();
                    fs::write(&slide, &bytes).unwrap();
                    let hash = lightcraft_preview::hash_bytes(&bytes).to_string();
                    let mut s = crate::Session::new().with_fs();
                    let mut original = Photo::new(
                        s.catalog.alloc_photo_id(),
                        Source::File { path: other.to_string_lossy().into() },
                        "other.jpg",
                        "JPEG",
                        32,
                        24,
                        "now",
                    );
                    original.file_size = bytes.len() as u64;
                    original.content_hash = Some(hash.clone());
                    let add = |s: &mut crate::Session| s.commit("existing", Op::AddPhoto { photo: Box::new(original.clone()) }).unwrap();
                    if !late_match {
                        add(&mut s);
                    }
                    let cancel = Arc::new(AtomicBool::new(false));
                    let mut job = job(&mut s, &root);
                    let mut import = LightroomImport::begin(&s, job.start(&cancel).unwrap()).unwrap();
                    let batch = job.next_batch(&cancel).unwrap().unwrap();
                    assert_eq!(batch.normal.readied().count(), usize::from(late_match));
                    let change = || {
                        if replace {
                            crate::tests_xmp::write_jpeg(&slide, Some("2025-01-03T13:14:15"));
                            assert_ne!(fs::read(&slide).unwrap(), bytes);
                        }
                    };
                    if before_queue {
                        *s.slideshow_revision.write().unwrap() += 1;
                        change();
                    }
                    let batch = if queued { through_queue(&s, batch, &cancel) } else { batch };
                    if late_match {
                        add(&mut s);
                    }
                    if !before_queue {
                        *s.slideshow_revision.write().unwrap() += 1;
                        change();
                    }
                    let before = s.catalog.to_snapshot();
                    let undo = s.undo.len();
                    let result = import.commit(&mut s, batch);
                    if replace {
                        assert!(result.is_err_and(|e| e.to_string().contains("Try importing")));
                        import.finish(&mut s, false).unwrap();
                        assert_eq!(s.catalog.to_snapshot(), before);
                        assert_eq!(s.undo.len(), undo);
                    } else {
                        result.unwrap();
                        import.finish(&mut s, true).unwrap();
                        let copy = s.catalog.photos().find(|p| p.id != original.id).unwrap();
                        assert_eq!(copy.content_hash.as_ref(), Some(&hash));
                        assert_eq!(copy.library_file(), slide.to_str());
                    }
                    assert_eq!(fs::read(&other).unwrap(), bytes);
                }
            }
        }

        #[test]
        fn a_missing_local_original_is_rechecked_when_a_slide_is_published() {
            for (published, before_queue) in [(true, true), (true, false), (false, true)] {
                let dir = crate::tests::TestDir::new("lightroom-missing");
                let root = dir.join("lr");
                fs::create_dir_all(root.join("Photos")).unwrap();
                let slide = root.join("Photos").join("slide.jpg");
                let cancel = Arc::new(AtomicBool::new(false));
                let mut s = crate::Session::new().with_fs();
                let mut job = job(&mut s, &root);
                let mut import = LightroomImport::begin(&s, job.start(&cancel).unwrap()).unwrap();
                let batch = job.next_batch(&cancel).unwrap().unwrap();
                let revision = s.slideshow_revision.clone();
                let publish = || {
                    let mut writer = revision.write().unwrap();
                    *writer += 1;
                    if published {
                        crate::tests_xmp::write_jpeg(&slide, None);
                    }
                };
                if before_queue {
                    publish();
                }
                let batch = through_queue(&s, batch, &cancel);
                if !before_queue {
                    publish();
                }
                let result = import.commit(&mut s, batch);
                if published {
                    assert!(result.is_err_and(|e| e.to_string().contains("Try importing")));
                    assert!(s.catalog.photos().next().is_none());
                    assert!(s.undo.is_empty());
                } else {
                    result.unwrap();
                    assert_eq!(import.finish(&mut s, true).unwrap().report["missing"].as_array().unwrap().len(), 1);
                }
            }
        }

        #[test]
        fn a_gap_during_jpeg_replacement_is_not_a_missing_lightroom_original() {
            for at_probe in [false, true] {
                let dir = crate::tests::TestDir::new("lightroom-gap");
                let root = dir.join("lr");
                fs::create_dir_all(root.join("Photos")).unwrap();
                let slide = root.join("Photos").join("slide.jpg");
                crate::tests_xmp::write_jpeg(&slide, None);
                let mut s = crate::Session::new().with_fs();
                let cancel = Arc::new(AtomicBool::new(false));
                let mut job = job(&mut s, &root);
                let mut import = LightroomImport::begin(&s, job.start(&cancel).unwrap()).unwrap();
                let revision = s.slideshow_revision.clone();
                let mut publishing = revision.write().unwrap();
                *publishing += 1;
                if at_probe {
                    // The initial lookup succeeded. Move the file before the worker opens it.
                    job = job.with_placeholder_check(|p| {
                        fs::rename(p, p.with_extension("saved")).unwrap();
                        false
                    });
                } else {
                    fs::rename(&slide, slide.with_extension("saved")).unwrap();
                }
                let batch = job.next_batch(&cancel).unwrap();
                fs::rename(slide.with_extension("saved"), &slide).unwrap();
                drop(publishing);
                let result = batch.map(|batch| through_queue(&s, batch, &cancel)).and_then(|batch| import.commit(&mut s, batch));
                assert!(result.is_err_and(|e| e.to_string().contains("Try importing")));
                import.finish(&mut s, false).unwrap();
                assert!(s.catalog.photos().next().is_none());
                assert!(s.undo.is_empty());

                // Retrying reads the restored JPEG. A genuinely absent original
                // still gets its ordinary offline entry.
                if !at_probe {
                    fs::remove_file(&slide).unwrap();
                }
                let mut retry = self::job(&mut s, &root);
                let report = run_sync(&mut s, &mut retry).unwrap();
                assert_eq!(report["missing"].as_array().unwrap().len(), usize::from(!at_probe));
                assert_eq!(s.catalog.photos().next().unwrap().content_hash.is_some(), at_probe);
            }
        }
    }

    #[test]
    fn prepared_reimport_preserves_current_edit_and_uses_one_undo_per_import() {
        let mut session = crate::Session::new();
        let path = "/missing/lightroom-job-edit.jpg";
        let prepare = |s: &crate::Session, rating| TestPrepared {
            start: start(s, 1),
            batches: vec![batch(s, vec![photo(1, path, &[("rating", serde_json::json!(rating))])])],
        };
        let prepared = prepare(&session, 4);
        let first = commit_prepared(&mut session, prepared).unwrap();
        assert_eq!(first.report["mapping"]["1"].as_u64(), Some(1));
        assert_eq!(session.undo.len(), 1);
        let id = lightcraft_catalog::PhotoId(1);
        let mut personal = lightcraft_develop::DevelopSettings::default();
        personal.light.exposure = 1.5;
        session.set_develop(id, personal, "Personal").unwrap();
        let before = session.catalog.photo(id).map(|photo| photo.develop.clone());
        let prepared = prepare(&session, 5);
        commit_prepared(&mut session, prepared).unwrap();
        assert_eq!(session.catalog.photo(id).map(|photo| photo.develop.clone()), before);
        assert_eq!(session.catalog.photo(id).map(|photo| photo.rating), Some(5));
        assert_eq!(session.undo.len(), 3);
    }

    #[test]
    fn repeated_master_rows_keep_their_own_copy_settings_across_batches() {
        let mut s = crate::Session::new();
        let path = "/missing/repeated-rows.jpg";
        let mut first = photo(1, path, &[]);
        first.settings = "s = { Exposure2012 = 1.25 }".into();
        let mut second = photo(2, path, &[]);
        second.settings = "s = { Exposure2012 = 2.25 }".into();
        let mut untouched = photo(3, path, &[]);
        untouched.untouched = true;
        let copy_first = photo(4, path, &[("masterImage", serde_json::json!(1))]);
        let copy_second = photo(5, path, &[("masterImage", serde_json::json!(2))]);
        let photos = [first, second, untouched, copy_first, copy_second];
        let start = start_with_photos(&s, empty_data(), &photos, photos.len());
        let mut import = LightroomImport::begin(&s, start).unwrap();
        for p in photos {
            let b = batch(&s, vec![p]);
            import.commit(&mut s, b).unwrap();
        }
        assert_eq!(import.imported(), 3);
        let report = import.finish(&mut s, true).unwrap().report;
        let id = |n: &str| PhotoId(report["mapping"][n].as_u64().unwrap());
        let exposure = |n| s.catalog.photo(id(n)).unwrap().develop.light.exposure;
        assert_eq!(id("1"), id("2"));
        assert_eq!(id("1"), id("3"));
        assert_eq!(exposure("3"), 0.0);
        assert_eq!(exposure("4"), 1.25);
        assert_eq!(exposure("5"), 2.25);
        assert_eq!(report["preservedExistingEdits"], 0);
        assert_eq!(s.undo.len(), 1);
        s.undo_step().unwrap();
        assert!(s.catalog.is_empty());
    }

    #[test]
    fn jpeg_in_an_earlier_batch_reads_its_own_sidecar_beside_a_preview_only_raw() {
        for (case, expected_jpeg) in [("present", 0.5), ("missing", 1.5), ("cloud", 1.5)] {
            let (dir, source) = catalog_with_original(&format!("later-stem-owner-{case}"));
            let raw = dir.0.join("Photos/test.ARW");
            let jpeg = raw.with_extension("jpg");
            std::fs::write(&jpeg, b"jpeg fixture").unwrap();
            if case == "missing" {
                std::fs::remove_file(&raw).unwrap();
            }
            let xmp = |exposure| {
                format!(
                    r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="{exposure}"/></rdf:RDF></x:xmpmeta>"#
                )
            };
            std::fs::write(raw.with_extension("xmp"), xmp(1.5)).unwrap();
            std::fs::write(jpeg.with_extension("jpg.xmp"), xmp(0.5)).unwrap();

            let mut s = crate::Session::new();
            let probed = Arc::new(AtomicUsize::new(0));
            let count = probed.clone();
            s.media.header_probe = Some(Arc::new(move |path| {
                count.fetch_add(1, Ordering::Relaxed);
                let is_raw = path.ends_with(".ARW");
                Ok(crate::media::ProbeInfo {
                    format: if is_raw { "ARW" } else { "JPEG" }.into(),
                    kind: if is_raw { MediaKind::Raw } else { MediaKind::Image },
                    width: 20,
                    height: 10,
                    preview_only: is_raw.then(|| "fixture: use embedded preview".into()),
                    ..Default::default()
                })
            }));
            let mut job = LightroomJob::new(&mut s, source, false).unwrap();
            if case == "cloud" {
                job = job.with_placeholder_check(|path| path.extension().is_some_and(|ext| ext == "ARW"));
            }
            let mut data = empty_data();
            data.photos.push(photo(1, &jpeg.to_string_lossy(), &[]));
            for i in 1..BATCH {
                data.photos.push(photo(i as i64 + 1, &dir.0.join(format!("missing-{i}.jpg")).to_string_lossy(), &[]));
            }
            let raw_id = BATCH as i64 + 1;
            data.photos.push(photo(raw_id, &raw.to_string_lossy(), &[("fileFormat", "RAW".into())]));
            let cancel = AtomicBool::new(false);
            let start = job.ready(data, ImportIndex::default(), None, 0, &cancel).unwrap();
            assert_eq!(probed.load(Ordering::Relaxed), 0, "ranking performs no file probes");
            let mut import = LightroomImport::begin(&s, start).unwrap();
            let first = job.next_batch(&cancel).unwrap().unwrap();
            import.commit(&mut s, first).unwrap();
            let p = s.catalog.photos().find(|p| p.file_name == "test.jpg").unwrap();
            assert_eq!(p.develop.light.exposure, expected_jpeg, "{case}");
            assert_eq!(probed.load(Ordering::Relaxed), 1, "the raw belongs to the later batch");
            let last = job.next_batch(&cancel).unwrap().unwrap();
            import.commit(&mut s, last).unwrap();
            let report = import.finish(&mut s, true).unwrap().report;
            let id = PhotoId(report["mapping"][raw_id.to_string().as_str()].as_u64().unwrap());
            let p = s.catalog.photo(id).unwrap();
            assert_eq!(p.develop.light.exposure, if case == "present" { 1.5 } else { 0.0 }, "{case}");
            assert_eq!(probed.load(Ordering::Relaxed), if case == "present" { 2 } else { 1 });
        }
    }

    #[test]
    fn a_rejected_batch_takes_back_its_file_step_without_publishing_its_index() {
        let (_dir, source) = catalog_with_original("rejected-batch");
        let path = source.parent().unwrap().join("Photos/test.ARW").to_string_lossy().into_owned();
        let mut s = crate::Session::new();
        let id = rated_photo(&mut s);
        s.commit("Rate", Op::SetRating { id, rating: 4 }).unwrap();
        s.undo_step().unwrap();
        let before_log = s.pending_log.clone();
        let before_undo = undo_labels(&s);
        s.media.header_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
        let mut job = LightroomJob::new(&mut s, source, false).unwrap();
        let start = start(&s, 2);
        let mut import = LightroomImport::begin(&s, start).unwrap();
        // The file step adds the first record, but no catalog step can apply this copy without
        // its earlier master. The rejected batch's source identities must never enter the index.
        job.queue = [photo(1, &path, &[]), photo(2, &path, &[("masterImage", serde_json::json!(99))])].into();
        let b = job.next_batch(&AtomicBool::new(false)).unwrap().unwrap();
        let Err(e) = import.commit(&mut s, b) else { panic!("missing virtual-copy master") };
        assert!(e.to_string().contains("missing master"), "{e}");
        assert_eq!(s.catalog.len(), 1);
        assert_eq!(s.pending_log, before_log);
        assert_eq!(undo_labels(&s), before_undo);
        assert!(import.apply.index.photos.is_empty());
        assert_eq!(import.imported(), 0);
        s.redo_step().unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
    }

    #[test]
    fn oversized_archive_keeps_prepared_import_successful_with_warning() {
        for (in_history, warning, archived) in [
            (true, "Lightroom source archive exceeded 32 MiB; archived without history-step and snapshot settings", true),
            (false, "Lightroom source archive exceeded 32 MiB; archive skipped", false),
        ] {
            let archive_dir = std::env::temp_dir().join(format!("lightcraft-lr-prepared-scale-{in_history}-{}", std::process::id()));
            let mut data = empty_data();
            data.photos = (0..5_000)
                .map(|source_id| {
                    let image = std::collections::BTreeMap::from([
                        ("id_local".into(), serde_json::json!(source_id)),
                        ("fileFormat".into(), serde_json::json!("JPG")),
                        ("fileWidth".into(), serde_json::json!(1)),
                        ("fileHeight".into(), serde_json::json!(1)),
                    ]);
                    let bulk = format!("history-{source_id}-{}", "x".repeat(8 * 1024));
                    lightroom_catalog::CatalogPhoto {
                        source_id,
                        uuid: format!("scale-{source_id}"),
                        path: format!("/missing/scale-{source_id}.jpg"),
                        image,
                        settings: if in_history { String::new() } else { bulk.clone() },
                        untouched: false,
                        xmp: String::new(),
                        keywords: Vec::new(),
                        history: vec![std::collections::BTreeMap::from([(
                            "text".into(),
                            serde_json::json!(if in_history { bulk } else { String::new() }),
                        )])],
                        snapshots: Vec::new(),
                        original: lightroom_catalog::Original::Local,
                        caption: String::new(),
                    }
                })
                .collect();
            let archive_path = stage_archive(Some(&archive_dir), &mut data).unwrap();
            assert_eq!(archive_path.is_some(), archived, "{warning}");
            let mut session = crate::Session::new();
            let mut job = LightroomJob::new(&mut session, PathBuf::from(&data.source), false).unwrap();
            let ready = job.ready(data, ImportIndex::default(), archive_path, 0, &AtomicBool::new(false)).unwrap();
            let completion = drive_sync(&mut session, &mut job, ready).unwrap();
            assert_eq!(completion["photos"], 5_000);
            assert!(
                completion["warnings"].as_array().is_some_and(|warnings| warnings.iter().any(|w| w == warning)),
                "the report should say: {warning}"
            );
            assert_eq!(session.catalog.len(), 5_000);
            std::fs::remove_dir_all(archive_dir).unwrap();
        }
    }

    fn album_step(s: &mut crate::Session, name: &str) -> lightcraft_catalog::AlbumId {
        let id = s.catalog.alloc_album_id();
        s.commit(name, lightcraft_catalog::Op::AddAlbum { album: lightcraft_catalog::Album::new(id, name) }).unwrap();
        id
    }

    fn undo_labels(s: &crate::Session) -> Vec<String> {
        s.undo.iter().map(|e| e.label.clone()).collect()
    }

    /// The take-back a failed import uses reverses its own step and nothing older: a step committed, merged or undone
    /// after it means the top of the undo stack may be someone else's, and it refuses.
    #[test]
    fn a_take_back_refuses_once_its_step_is_no_longer_the_last() {
        type Change = fn(&mut crate::Session);
        let changes: [(&str, Change); 3] = [
            ("committed", |s| {
                album_step(s, "later");
            }),
            ("merged", |s| s.merge_undo(2, "merged")),
            ("undone", |s| {
                s.undo_step().unwrap();
            }),
        ];
        for (what, change) in changes {
            let mut s = crate::Session::new();
            album_step(&mut s, "mine");
            let before = s.before_step();
            album_step(&mut s, "import");
            let step = s.committed_step(&before).unwrap();
            change(&mut s);
            let (albums, undo) = (s.catalog.albums().count(), undo_labels(&s));
            let e = s.take_back(step, before).unwrap_err();
            assert!(e.to_string().contains("no longer the last one"), "{what}: {e}");
            assert_eq!((s.catalog.albums().count(), undo_labels(&s)), (albums, undo), "{what}: nothing was taken back");
        }
        // no step, or two, since: nothing to take back
        let mut s = crate::Session::new();
        let before = s.before_step();
        assert!(s.committed_step(&before).is_none());
        album_step(&mut s, "one");
        album_step(&mut s, "two");
        assert!(s.committed_step(&before).is_none());
        s.step_kept(before);
    }

    /// The step leaves the queue for the library's log when it hasn't been written, so neither it nor its reversal
    /// reaches the disk; once written, its reversal is logged after it, as an undo's is.
    #[test]
    fn a_take_back_drops_an_unwritten_step_and_logs_the_reversal_of_a_written_one() {
        for written in [false, true] {
            let mut s = crate::Session::new();
            album_step(&mut s, "mine");
            let before = s.before_step();
            let id = album_step(&mut s, "import");
            let step = s.committed_step(&before).unwrap();
            let log = if written { s.drain_log() } else { Vec::new() };
            s.take_back(step, before).unwrap();
            assert!(s.catalog.album(id).is_none());
            assert_eq!(undo_labels(&s), ["mine"], "written: {written}");
            assert!(s.redo.is_empty(), "nothing to redo");
            let queued = s.drain_log();
            if written {
                assert_eq!(log.len(), 2);
                assert!(matches!(queued.as_slice(), [lightcraft_catalog::Op::RemoveAlbum { id: removed }] if *removed == id), "{queued:?}");
            } else {
                assert!(matches!(queued.as_slice(), [lightcraft_catalog::Op::AddAlbum { album }] if album.name == "mine"), "{queued:?}");
            }
        }
    }

    /// A step whose reversal the catalog refuses stays on the undo stack, and the error says why.
    #[test]
    fn a_step_that_cannot_be_taken_back_stays_on_the_undo_stack() {
        let mut s = crate::Session::new();
        let before = s.before_step();
        let id = album_step(&mut s, "import");
        let step = s.committed_step(&before).unwrap();
        // the album goes behind the step's back: its reversal (removing it) has nothing to remove
        s.apply_system(lightcraft_catalog::Op::RemoveAlbum { id }).unwrap();
        assert!(s.take_back(step, before).is_err());
        assert_eq!(undo_labels(&s), ["import"]);
    }

    /// A take-back leaves the history as it was: the redo steps a commit clears and the oldest undo step it pushes out
    /// at the cap come back. A step that is kept drops them, as any commit does.
    #[test]
    fn a_take_back_brings_back_the_history_the_step_pushed_out() {
        let labels = |entries: &[crate::UndoEntry]| entries.iter().map(|e| e.label.clone()).collect::<Vec<_>>();
        for kept in [false, true] {
            let mut s = crate::Session::new();
            for i in 0..crate::UNDO_LIMIT {
                album_step(&mut s, &format!("a{i}"));
            }
            // one step undone leaves a redo; one more commit's worth of room is then refilled to the cap, without
            // clearing that redo, by putting the undone step back on the undo stack as a copy
            s.undo_step().unwrap();
            let last = s.undo.last().cloned().unwrap();
            s.undo.push(last);
            assert_eq!((s.undo.len(), s.redo.len()), (crate::UNDO_LIMIT, 1));
            let (undo, redo) = (labels(&s.undo), labels(&s.redo));
            let before = s.before_step();
            let id = album_step(&mut s, "import");
            if kept {
                assert!(s.committed_step(&before).is_some());
                s.step_kept(before);
                let mut want = undo[1..].to_vec();
                want.push("import".into());
                assert_eq!(labels(&s.undo), want, "only the oldest step is dropped");
                assert!(s.redo.is_empty(), "the commit cleared the redo history");
            } else {
                let step = s.committed_step(&before).unwrap();
                s.take_back(step, before).unwrap();
                assert!(s.catalog.album(id).is_none());
                assert_eq!((labels(&s.undo), labels(&s.redo)), (undo, redo));
            }
        }
    }

    /// The archive is best-effort: a folder it can't be written to costs the archive, not the import.
    #[test]
    fn an_archive_that_cannot_be_written_is_a_warning_naming_its_folder() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-archive-unwritable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let interop = dir.join("Interop");
        std::fs::create_dir_all(&interop).unwrap();
        // one more entry than the archive scans (`MAX_SCAN`)
        for i in 0..=1024 {
            std::fs::write(interop.join(format!("other-{i}")), b"").unwrap();
        }
        let mut data = empty_data();
        // more catalog warnings than the result window lists: the archive's must still be seen
        data.warnings = (0..10).map(|i| format!("record {i}: unreadable XMP")).collect();
        assert_eq!(stage_archive(Some(&interop), &mut data).unwrap(), None);
        assert_eq!(data.warnings.len(), 11);
        assert!(data.warnings[0].starts_with("Lightroom source archive not saved in "), "{}", data.warnings[0]);
        assert!(data.warnings[0].contains(&*interop.to_string_lossy()), "{}", data.warnings[0]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An archive that is saved but whose cleanup fails afterwards (here an old archive can't be
    /// retired) is still the import's archive: the report names it, and the cleanup is a warning.
    #[test]
    fn a_saved_archive_whose_cleanup_fails_is_reported_with_a_warning() {
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-archive-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let interop = dir.join("Interop");
        std::fs::create_dir_all(&interop).unwrap();
        let mut data = empty_data();
        // an older archive, then this catalog's, then enough others to retire the older one
        std::fs::write(interop.join("lightroom-import-0.lca"), b"older").unwrap();
        let saved = crate::lightroom_archive::store(&interop, &data).unwrap().path;
        assert_eq!(saved, interop.join("lightroom-import-1.lca"));
        for i in 2..=crate::lightroom_archive::MAX_MANAGED_ARCHIVES {
            std::fs::write(interop.join(format!("lightroom-import-{i}.lca")), format!("other {i}")).unwrap();
        }
        // retiring the older archive needs this name, which is taken
        std::fs::write(interop.join(format!(".lightroom-retire-{}-0.tmp", std::process::id())), b"taken").unwrap();
        assert_eq!(stage_archive(Some(&interop), &mut data).unwrap(), Some(saved.clone()));
        assert!(saved.is_file());
        assert_eq!(data.warnings.len(), 1, "{:?}", data.warnings);
        let warning = &data.warnings[0];
        assert!(warning.starts_with(&format!("Lightroom source archive saved as {}, but cleaning up", saved.display())), "{warning}");
        assert!(warning.contains("retention temporary path already exists"), "{warning}");
        assert_eq!(std::fs::read(interop.join("lightroom-import-0.lca")).unwrap(), b"older", "the older archive is kept");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A failed index write is an I/O error naming the file, not "invalid parameters".
    #[test]
    fn an_index_write_failure_names_the_index_file() {
        let path = std::env::temp_dir().join(format!("lightcraft-lr-index-missing-{}", std::process::id())).join("lightroom-index.json");
        let e = LightroomArchiveFinalization { path: Some(path.clone()), bytes: Some(b"{}".to_vec()) }.finish().unwrap_err();
        assert!(matches!(e, crate::EngineError::Other(_)), "{e:?}");
        assert!(e.to_string().starts_with(&format!("could not write the Lightroom import index {}", path.display())), "{e}");
    }

    /// A linked `Interop` folder (which the archive already refuses) must not receive the index:
    /// it would land outside the library and could replace a file there.
    #[cfg(unix)]
    #[test]
    fn an_index_write_refuses_a_linked_interop_folder() {
        let root = std::env::temp_dir().join(format!("lightcraft-lr-index-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (library, outside) = (root.join("library"), root.join("outside"));
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("lightroom-index.json"), b"not ours").unwrap();
        std::os::unix::fs::symlink(&outside, library.join("Interop")).unwrap();
        let path = library.join("Interop/lightroom-index.json");
        let e = LightroomArchiveFinalization { path: Some(path), bytes: Some(b"{}".to_vec()) }.finish().unwrap_err();
        assert!(e.to_string().contains("is a link or a file, not a folder"), "{e}");
        assert_eq!(std::fs::read(outside.join("lightroom-index.json")).unwrap(), b"not ours");
        // preparation refuses the link before anything is imported
        let mut data = empty_data();
        let e = stage_archive(Some(&library.join("Interop")), &mut data).unwrap_err();
        assert!(e.to_string().contains("is a link or a file, not a folder"), "{e}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A catalog whose one photo has `Photos/test.ARW` as its original, in a folder removed when the guard drops
    /// (after a failed assertion as well).
    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn catalog_with_original(name: &str) -> (Fixture, PathBuf) {
        use crate::lightroom_catalog::tests::{native_catalog, photo_tables};
        let dir = std::env::temp_dir().join(format!("lightcraft-lr-job-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let guard = Fixture(dir.clone());
        std::fs::write(dir.join("Photos/test.ARW"), b"raw bytes the import must not read").unwrap();
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
        (guard, source)
    }

    /// A new photo whose default preset names a profile made for another camera keeps its own profile in the import's
    /// file step; the catalogue, which gives it no other profile, leaves it so, and the import's report counts it. Before,
    /// the catalogue step started every photo it found in the library as not kept, and the file step's count was lost.
    #[test]
    fn a_new_photo_that_kept_its_own_profile_in_the_file_step_is_reported() {
        let (_dir, source) = catalog_with_original("kept-profile");
        let mut s = crate::Session::new();
        s.lut_profiles.push(crate::cmd::lut_profiles::LutProfile {
            id: "lut:job-kept-s1".into(),
            name: "Job Kept S1".into(),
            group: "Job Kept".into(),
            file: String::new(),
            look: Some(crate::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
            imported_as: None,
        });
        let preset = lightcraft_develop::Preset {
            id: "user.job-kept".into(),
            name: "Job kept".into(),
            group: "User Presets".into(),
            settings: serde_json::json!({"profile": {"id": "lut:job-kept-s1", "amount": 80}, "light": {"exposure": 0.3}}),
            favorite: false,
            builtin: false,
        };
        let pid = s.add_presets(vec![preset]).into_iter().next().unwrap();
        (s.import_defaults.raw_preset, s.import_defaults.other_preset) = (Some(pid.clone()), Some(pid));
        s.media.file_probe = Some(Arc::new(|_| {
            let meta = lightcraft_catalog::Meta { camera: "Testmaker Synthetic X2".into(), ..Default::default() };
            Ok(crate::media::ProbeInfo {
                format: "ARW".into(),
                width: 20,
                height: 10,
                kind: lightcraft_catalog::MediaKind::Raw,
                meta,
                ..Default::default()
            })
        }));
        let mut job = LightroomJob::new(&mut s, source, false).unwrap().with_placeholder_check(|_| false);
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let report = commit_prepared(&mut s, prepared).unwrap().report;
        let id = lightcraft_catalog::PhotoId(report["mapping"]["1"].as_u64().unwrap());
        let photo = s.catalog.photo(id).unwrap();
        assert_ne!(photo.develop.profile.id, "lut:job-kept-s1", "keeps its own profile: {report}");
        assert!(photo.develop.light.exposure > 0.0, "and takes the rest of the preset: {report}");
        assert_eq!(report["keptOwnProfile"], 1, "{report}");
    }

    /// A catalog names its originals one by one: looking for their sidecars asked the disk about a dozen names for each,
    /// uncounted, and an import of 31,000 photos stood at "0 of 31503" (#6971). Their folders are listed instead.
    #[test]
    fn the_disk_is_not_asked_about_a_sidecar_the_originals_folder_does_not_have() {
        let (dir, source) = catalog_with_original("listed-folder");
        crate::import::tests_listed_folders::settle(&dir.0);
        let mut s = crate::Session::new();
        s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
        let mut job = LightroomJob::new(&mut s, source, false).unwrap().with_placeholder_check(|_| false);
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        assert_eq!(job.import.listed.asked.load(Ordering::Relaxed), 0);
        commit_prepared(&mut s, prepared).unwrap();
        assert_eq!(job.progress().step(), (LightroomStep::AddPhotos, 1, 1), "the original was read, looked up and added");
    }

    /// An online-only original (a Dropbox placeholder) is not read, so not downloaded (#4549): the photo comes from
    /// the catalog's record and is not reported missing, and the report counts it. A file that is here is read.
    #[test]
    fn an_online_only_original_is_not_read_and_not_missing() {
        use std::sync::atomic::AtomicUsize;
        for (online_only, probes) in [(true, 0), (false, 1)] {
            let (_dir, source) = catalog_with_original(if online_only { "online-only" } else { "local" });
            let mut s = crate::Session::new();
            let probed = Arc::new(AtomicUsize::new(0));
            let count = probed.clone();
            s.media.file_probe = Some(Arc::new(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })
            }));
            let check: fn(&Path) -> bool = if online_only { |_| true } else { |_| false };
            let mut job = LightroomJob::new(&mut s, source, false).unwrap().with_placeholder_check(check);
            let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
            let report = commit_prepared(&mut s, prepared).unwrap().report;
            assert_eq!(probed.load(Ordering::Relaxed), probes, "online only {online_only}: {report}");
            assert_eq!(report["cloudOnly"].as_u64(), Some(u64::from(online_only)), "{report}");
            assert_eq!(report["missing"].as_array().map(Vec::len), Some(0), "not missing: {report}");
            let id = lightcraft_catalog::PhotoId(report["mapping"]["1"].as_u64().unwrap());
            assert_eq!(s.catalog.photo(id).unwrap().rating, 5, "the catalog's record: {report}");
        }
    }

    /// Two catalogue rows for one online original the import adds (#6300): the file step commits the original before
    /// the catalogue rows run, so the second row finds it in the library. Whether the second row is untouched or has
    /// other edits, and whether `updateExisting` is on or off, the photo ends with the second row's develop state
    /// (settings, edit mark and sidecar-read profile) as that row alone leaves it, not the first row's; the second
    /// row's metadata still applies on top.
    #[test]
    fn two_rows_for_one_new_online_original_end_as_the_last_row() {
        use crate::lightroom_catalog::tests::native_catalog_rows;
        use crate::lightroom_sqlite::Value::{Integer as I, Null as N, Text as T};

        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-0.75"/>
</rdf:RDF></x:xmpmeta>"#;

        let import = |name: &str, include_first: bool, include_second: bool, second_untouched: bool, update_existing: bool, split: bool| {
            let dir = std::env::temp_dir().join(format!("lightcraft-lr-job-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("Photos")).unwrap();
            let _guard = Fixture(dir.clone());
            std::fs::write(dir.join("Photos/test.ARW"), b"raw bytes the import must not read").unwrap();

            let mut images = Vec::new();
            let mut develops = Vec::new();
            let mut metadata = Vec::new();
            if include_first {
                images.push(vec![I(1), T("row-one".into()), I(1), T("ARW".into()), I(20), I(10), I(5), I(1)]);
                develops.push(vec![N, I(1), T("s = { Exposure2012 = -0.75 }".into()), I(1)]);
                metadata.push(vec![N, I(1), T(packet.into())]);
            }
            if include_second {
                images.push(vec![I(2), T("row-two".into()), I(1), T("ARW".into()), I(20), I(10), I(3), I(0)]);
                let (settings, flag) = if second_untouched { ("", -1) } else { ("s = { Contrast2012 = 20 }", 1) };
                develops.push(vec![N, I(2), T(settings.into()), I(flag)]);
            }
            let tables = vec![
                (
                    "AgLibraryRootFolder",
                    "id_local INTEGER PRIMARY KEY, absolutePath, name, relativePathFromCatalog",
                    vec![vec![N, T(dir.to_str().unwrap().into()), T("Photos".into()), T("".into())]],
                ),
                ("AgLibraryFolder", "id_local INTEGER PRIMARY KEY, rootFolder, pathFromRoot", vec![vec![N, I(1), T("Photos/".into())]]),
                ("AgLibraryFile", "id_local INTEGER PRIMARY KEY, folder, idx_filename", vec![vec![N, I(1), T("test.ARW".into())]]),
                ("Adobe_images", "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick", images),
                ("Adobe_imageDevelopSettings", "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx", develops),
                ("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", metadata),
            ];
            let source = dir.join("source.lrcat");
            std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();

            let mut s = crate::Session::new();
            s.media.file_probe = Some(Arc::new(|_| {
                Ok(crate::media::ProbeInfo {
                    format: "ARW".into(),
                    width: 20,
                    height: 10,
                    kind: lightcraft_catalog::MediaKind::Raw,
                    ..Default::default()
                })
            }));
            let mut job = LightroomJob::new(&mut s, source, update_existing).unwrap().with_placeholder_check(|_| false);
            let cancel = AtomicBool::new(false);
            let start = job.start(&cancel).unwrap();
            let mut import = LightroomImport::begin(&s, start).unwrap();
            if split {
                let mut tail = job.queue.split_off(1);
                import.commit(&mut s, job.next_batch(&cancel).unwrap().unwrap()).unwrap();
                job.queue.append(&mut tail);
            }
            while let Some(batch) = job.next_batch(&cancel) {
                import.commit(&mut s, batch.unwrap()).unwrap();
            }
            let report = import.finish(&mut s, true).unwrap().report;
            let key = if include_second { "2" } else { "1" };
            let id = lightcraft_catalog::PhotoId(report["mapping"][key].as_u64().unwrap());
            if include_first && include_second {
                assert_eq!(report["mapping"]["1"].as_u64(), Some(id.0), "both rows share one record: {report}");
                assert_eq!(report["imported"], 1, "{report}");
            }
            let photo = s.catalog.photo(id).unwrap();
            ((*photo.develop).clone(), photo.edited.is_some(), photo.sidecar_read_profile.clone(), photo.rating)
        };

        for (second_untouched, update_existing) in [(true, false), (true, true), (false, false), (false, true)] {
            let label = format!("{}-{}", if second_untouched { "untouched" } else { "edited" }, if update_existing { "update" } else { "keep" });
            let first = import(&format!("first-{label}"), true, false, second_untouched, update_existing, false);
            let alone = import(&format!("alone-{label}"), false, true, second_untouched, update_existing, false);
            let both = import(&format!("both-{label}"), true, true, second_untouched, update_existing, false);
            let split = import(&format!("split-{label}"), true, true, second_untouched, update_existing, true);

            assert_eq!(first.0.light.exposure, -0.75, "{label}: first row sets exposure");
            assert!(first.1, "{label}: first row marks the photo edited");
            assert!(first.2.is_some(), "{label}: first row records the sidecar-read profile");
            assert_eq!(both, alone, "{label}: photo ends as the second row alone");
            assert_eq!(split, alone, "{label}: the same result across a batch boundary");
            assert_eq!(both.3, 3, "{label}: second row's rating applies");
            if second_untouched {
                assert_eq!(both.0.light.exposure, 0.0, "{label}: untouched second row clears exposure");
                assert!(!both.1, "{label}: untouched second row is unedited");
                assert_eq!(both.2, None, "{label}: untouched second row clears the sidecar-read profile");
            } else {
                assert_eq!(both.0.light.exposure, 0.0, "{label}: edited second row replaces exposure");
                assert_ne!(both.0.light.contrast, lightcraft_develop::DevelopSettings::default().light.contrast, "{label}: second row sets contrast");
            }
        }
    }
}
