//! Detached Lightroom catalog preparation and owner-thread commit.
//!
//! `LightroomJob::new` takes only an in-memory session snapshot.  `prepare` owns all catalog
//! reading, probing and archive staging, while `commit_prepared` only applies catalog operations
//! to the session that created the job.  Archive index bytes are returned for a worker to finish
//! after the owner has accepted the catalog operation.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use serde_json::Value;

use crate::import::{ImportJob, ImportMode, ImportOptions, Prepared};
use crate::lightroom_catalog::{self, CatalogImport, ImportIndex};

const COMMAND: &str = "library.importLightroom";
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;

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

/// Filesystem-free result of catalog preparation.
pub struct PreparedLightroom {
    excluded_images: usize,
    pub(crate) data: CatalogImport,
    pub(crate) normal: Prepared,
    pub(crate) index: ImportIndex,
    pub(crate) archive_path: Option<PathBuf>,
    pub(crate) token: LightroomLibraryToken,
    pub(crate) missing_sources: HashSet<String>,
    /// Originals that are online-only placeholders of a cloud folder ([`crate::cloud_files`]): not
    /// read, so not downloaded; added from the catalog's record like missing ones, but not missing.
    pub(crate) cloud_only: HashSet<String>,
    pub(crate) update_existing: bool,
    pub(crate) now: String,
    cancelled: bool,
}

impl PreparedLightroom {
    pub fn source(&self) -> &str {
        &self.data.source
    }

    pub fn photo_count(&self) -> usize {
        self.data.photos.len()
    }

    pub fn token(&self) -> &LightroomLibraryToken {
        &self.token
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Roll back any normal-import filesystem placement held by this prepared value.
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
    /// Readying the photos that were read for the catalog.
    AddPhotos,
}

/// Progress of [`LightroomJob::prepare`] step by step, shared with the thread that runs it.
#[derive(Clone, Default)]
pub struct LightroomProgress {
    /// Catalog tables to read and read so far ([`lightroom_catalog::read_with_progress`]).
    pub catalog_total: Arc<AtomicUsize>,
    pub catalog_done: Arc<AtomicUsize>,
    read_total: Arc<AtomicUsize>,
    read_done: Arc<AtomicUsize>,
    /// The counts of the steps after the catalog are known.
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
    /// Reading the photos is nearly all of an import's time; the catalog, the sidecars and readying the photos
    /// take the rest of [`LightroomProgress::fraction`].
    const CATALOG_SHARE: f32 = 0.05;
    const READ_SHARE: f32 = 0.85;
    const FOLDER_SHARE: f32 = 0.03;
    const SIDECAR_SHARE: f32 = 0.03;

    /// The step under way, with how much of it is done and its total (0 while not yet known).
    pub fn step(&self) -> (LightroomStep, usize, usize) {
        let load = |n: &AtomicUsize| n.load(Ordering::Relaxed);
        if !self.photos.load(Ordering::Relaxed) {
            return (LightroomStep::Catalog, load(&self.catalog_done), load(&self.catalog_total));
        }
        // Nothing to read (every photo is already in the library) goes straight to adding, once that is known.
        // The flag is read first, with `Acquire` (it is stored with `Release` after the totals): the totals read
        // below are then the ones it vouches for, and never the 0 they start from.
        let counted = self.counted.load(Ordering::Acquire);
        let (read_done, read_total) = (load(&self.read_done), load(&self.read_total));
        if !counted {
            return (LightroomStep::ReadPhotos, read_done, read_total);
        }
        let (folder_done, folder_total) = (load(&self.folder_done), load(&self.folder_total));
        let (sidecar_done, sidecar_total) = (load(&self.sidecar_done), load(&self.sidecar_total));
        let (add_done, add_total) = (load(&self.add_done), load(&self.add_total));
        if read_done < read_total {
            (LightroomStep::ReadPhotos, read_done, read_total)
        } else if folder_done < folder_total {
            (LightroomStep::Folders, folder_done, folder_total)
        } else if sidecar_done < sidecar_total {
            // (on a slow drive this takes long enough to look stuck when it isn't counted, #6971)
            (LightroomStep::Sidecars, sidecar_done, sidecar_total)
        } else {
            (LightroomStep::AddPhotos, add_done, add_total)
        }
    }

    /// The whole preparation, 0..=1.
    pub fn fraction(&self) -> f32 {
        let (step, done, total) = self.step();
        let part = if total == 0 { 0.0 } else { (done as f32 / total as f32).clamp(0.0, 1.0) };
        match step {
            LightroomStep::Catalog => Self::CATALOG_SHARE * part,
            LightroomStep::ReadPhotos => Self::CATALOG_SHARE + Self::READ_SHARE * part,
            LightroomStep::Folders => Self::CATALOG_SHARE + Self::READ_SHARE + Self::FOLDER_SHARE * part,
            LightroomStep::Sidecars => Self::CATALOG_SHARE + Self::READ_SHARE + Self::FOLDER_SHARE + Self::SIDECAR_SHARE * part,
            LightroomStep::AddPhotos => {
                let before = Self::CATALOG_SHARE + Self::READ_SHARE + Self::FOLDER_SHARE + Self::SIDECAR_SHARE;
                before + (1.0 - before) * part
            }
        }
    }
}

/// A Lightroom import detached from the owner thread.
pub struct LightroomJob {
    file_types: Option<lightroom_catalog::FileTypes>,
    path: PathBuf,
    update_existing: bool,
    import: ImportJob,
    token: LightroomLibraryToken,
    archive_dir: Option<PathBuf>,
    progress: LightroomProgress,
    /// Whether an original is an online-only placeholder ([`crate::cloud_files::path_is_placeholder`]).
    placeholder: fn(&Path) -> bool,
}

impl LightroomJob {
    /// Snapshot session state only.  This constructor performs no filesystem work.
    pub fn new(s: &mut crate::Session, path: PathBuf, update_existing: bool) -> crate::Result<Self> {
        // a photo deleted here stays deleted: the catalog's record is matched, not restored; a
        // duplicate by content becomes a record of its own, so its file and sidecar are read (#2589)
        let opts =
            ImportOptions { mode: ImportMode::Add, on_deleted: crate::import::OnDeleted::Skip, read_duplicates: true, ..ImportOptions::default() };
        let mut import = ImportJob::new(s, opts)?;
        import.list_folders = true;
        let archive_dir = s.library.as_ref().filter(|library| library.on_disk).map(|library| library.dir.join("Interop"));
        let progress = LightroomProgress {
            read_total: Arc::clone(&import.read_total),
            read_done: Arc::clone(&import.read_done),
            counted: Arc::clone(&import.counted),
            folder_total: Arc::clone(&import.folder_total),
            folder_done: Arc::clone(&import.folder_done),
            sidecar_total: Arc::clone(&import.sidecar_total),
            sidecar_done: Arc::clone(&import.sidecar_done),
            add_total: Arc::clone(&import.total),
            add_done: Arc::clone(&import.done),
            ..LightroomProgress::default()
        };
        Ok(Self {
            file_types: None,
            path,
            update_existing,
            import,
            token: LightroomLibraryToken::capture(s),
            archive_dir,
            progress,
            placeholder: crate::cloud_files::path_is_placeholder,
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

    /// The job's progress, to watch from another thread while [`LightroomJob::prepare`] runs.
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

    /// Read/probe/stage all source data off the owner thread.
    pub fn prepare(&mut self, cancel: &AtomicBool) -> crate::Result<PreparedLightroom> {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        // A backup (.zip) is unpacked into this folder while it is read, so refuse a linked or
        // unwritable one first, before anything is unpacked through it.
        if let Some(dir) = self.archive_dir.as_deref() {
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
        let selected = self.file_types.as_ref().map(|types| data.selected_masters(types)).transpose().map_err(error)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let Originals { read: paths, missing: missing_sources, cloud_only } = original_paths(&data, selected.as_ref(), self.placeholder, cancel)?;
        // Catalog entries name files, never folders. Missing originals already have enough
        // catalog metadata for placeholders; probing them again only adds failed I/O and errors.
        // Complete the catalog step before the separate read/add photo progress starts.
        self.progress.catalog_done.fetch_add(1, Ordering::Relaxed);
        self.progress.photos.store(true, Ordering::Relaxed);
        self.import.total.fetch_add(paths.len(), Ordering::Relaxed);
        let normal = self.import.prepare_files(paths, cancel);
        if cancel.load(Ordering::Relaxed) {
            normal.rollback();
            return Err(cancelled());
        }
        // The archive preserves catalog rows, including history for excluded
        // photos. Filtering it would consume a retention slot for every choice.
        let archive_path = stage_archive(self.archive_dir.as_deref(), &mut data)?;
        let excluded_images = selected.map_or(0, |ids| data.keep_masters(ids));
        let index_path = self.archive_dir.as_ref().map(|dir| dir.join("lightroom-index.json"));
        let index = lightroom_catalog::load_index(index_path.as_deref())?;
        Ok(PreparedLightroom {
            excluded_images,
            data,
            normal,
            index,
            archive_path,
            token: self.token.clone(),
            missing_sources,
            cloud_only,
            update_existing: self.update_existing,
            now: self.import.now().to_string(),
            cancelled: cancel.load(Ordering::Relaxed),
        })
    }
}

/// Apply prepared data on the owner thread.  No source, archive or index filesystem work occurs.
pub fn commit_prepared(s: &mut crate::Session, mut prepared: PreparedLightroom) -> crate::Result<LightroomCompletion> {
    if prepared.cancelled {
        prepared.normal.rollback();
        return Err(cancelled());
    }
    if !prepared.token.matches(s) {
        prepared.normal.rollback();
        return Err(error("Lightroom import belongs to a different open library"));
    }
    // A command-scoped Lightroom import must never rewrite source XMP sidecars.  Direct depth-0
    // callers do not set this transient flag, so they cannot affect a later command.
    if s.depth > 0 {
        s.skip_auto_write = true;
    }

    // (set aside first: the undo mark below is taken with the oldest step out, as the import's commits will see it)
    let before = s.before_step();
    let undo0 = s.undo.len();
    // (where the import's records start in the library's log, and whether anything is written to it meanwhile)
    let (log0, saved0) = (s.pending_log.len(), saved_seq(s));
    prepared.normal.revalidate_add(s);
    let options = ImportOptions { mode: ImportMode::Add, on_deleted: crate::import::OnDeleted::Skip, ..ImportOptions::default() };
    let now = prepared.now.clone();
    // A file step that fails may have committed a partly applied step: the history then stays as the command left it.
    let files = match crate::import::commit_prepared(s, &options, &now, prepared.normal) {
        Ok(files) => files,
        Err(e) => {
            s.step_kept(before);
            return Err(e);
        }
    };
    let file_step = s.committed_step(&before);
    // (the upgrade a country code its photos get needs, a metadata preset's, saves the queue before the file step's
    // commit, the edits queued before the import included: the import's records then start the queue)
    let (log0, saved0) = if saved_seq(s) == saved0 { (log0, saved0) } else { (0, saved_seq(s)) };
    let applied = match lightroom_catalog::apply_prepared(
        s,
        prepared.data,
        lightroom_catalog::ApplyPrepared {
            update_existing: prepared.update_existing,
            files,
            index: &mut prepared.index,
            archive_path: prepared.archive_path,
            missing_sources: &prepared.missing_sources,
            undo0,
        },
    ) {
        Ok(applied) => {
            s.step_kept(before);
            if saved_seq(s) == saved0 {
                one_log_record(s, log0);
            }
            applied
        }
        // The file step has made the catalog's originals records, and photos browsed in Local the library's. A catalog
        // the import then can't apply (collections it can't match safely, an album id it can't give) must not leave them
        // so, without the catalog's ratings, flags, edits or collections, while it reports only the error: take that step
        // back, with the redo history and the oldest undo step it would have dropped. It is records only: Add moves and
        // copies no file.
        Err(e) => {
            let Some(step) = file_step else {
                s.step_kept(before);
                return Err(e);
            };
            return Err(match s.take_back(step, before) {
                Ok(()) => e,
                Err(back) => crate::EngineError::Other(format!("{e}; the photos it added could not be taken back: {back}")),
            });
        }
    };
    let mut report = applied.report;
    if let Some(o) = report.as_object_mut() {
        o.insert("excludedImages".into(), serde_json::json!(prepared.excluded_images));
        o.insert("cloudOnly".into(), serde_json::json!(prepared.cloud_only.len()));
    }
    let path = prepared.token.library_dir().map(|dir| dir.join("Interop/lightroom-index.json"));
    let bytes = if path.is_some() { Some(serde_json::to_vec(&applied.index).map_err(|e| error(e.to_string()))?) } else { None };
    Ok(LightroomCompletion { report, finalization: LightroomArchiveFinalization { path, bytes } })
}

/// The sequence number of the last change written to the open library's log.
fn saved_seq(s: &crate::Session) -> Option<u64> {
    s.library.as_ref().map(|lib| lib.journal().seq())
}

/// The records the import queued for the library's log from `log0` on (its file step's, then the catalogue's) become one
/// record, as they are one undo step: a save cut short keeps both or neither. Not when the log was saved between them
/// (the catalogue step's country codes, from its packets, needed the library's upgrade, which saved the file step's
/// record first): a save cut short then keeps the file step's photos with their files' settings, and a retry keeps
/// those over the catalogue's, as edits made in the library. The file step's alone would leave the
/// photos it added with their files' settings, and a retry would take those for edits made in the library and keep
/// them over the catalogue's (#3434).
fn one_log_record(s: &mut crate::Session, log0: usize) {
    if s.pending_log.len() > log0.saturating_add(1) {
        let ops = s.pending_log.split_off(log0);
        s.pending_log.push(lightcraft_catalog::Op::Batch { ops });
    }
}

/// The catalog's originals by what the import does with them.
struct Originals {
    /// Read (probed) as a file import reads them.
    read: Vec<String>,
    /// Not there: offline records.
    missing: HashSet<String>,
    /// There, but online-only placeholders: not read, so a cloud client downloads nothing.
    cloud_only: HashSet<String>,
}

fn original_paths(
    data: &CatalogImport,
    selected: Option<&HashSet<i64>>,
    placeholder: fn(&Path) -> bool,
    cancel: &AtomicBool,
) -> crate::Result<Originals> {
    let mut paths = Vec::new();
    let mut missing = HashSet::new();
    let mut cloud_only = HashSet::new();
    let mut seen = HashSet::new();
    for photo in &data.photos {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if lightroom_catalog::number_for_job(&photo.image, "masterImage") != 0 || selected.is_some_and(|ids| !ids.contains(&photo.source_id)) {
            continue;
        }
        let key = normalize(&photo.path);
        if !seen.insert(key.clone()) {
            continue;
        }
        if !photo.original_is_file() {
            missing.insert(key);
        } else if placeholder(Path::new(&photo.path)) {
            cloud_only.insert(key);
        } else {
            paths.push(photo.path.clone());
        }
    }
    Ok(Originals { read: paths, missing, cloud_only })
}

pub(crate) fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) { path.to_lowercase() } else { path }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn cancelled_prepared(s: &crate::Session) -> PreparedLightroom {
        PreparedLightroom {
            data: empty_data(),
            normal: Prepared::default(),
            index: ImportIndex::default(),
            archive_path: None,
            token: LightroomLibraryToken::capture(s),
            missing_sources: HashSet::new(),
            cloud_only: HashSet::new(),
            excluded_images: 0,
            update_existing: false,
            now: "2026-01-01T00:00:00".into(),
            cancelled: true,
        }
    }

    fn prepared_for(s: &crate::Session, path: &str, rating: i64) -> PreparedLightroom {
        let mut image = std::collections::BTreeMap::new();
        image.insert("id_local".into(), serde_json::json!(1));
        image.insert("rating".into(), serde_json::json!(rating));
        image.insert("pick".into(), serde_json::json!(0));
        image.insert("fileFormat".into(), serde_json::json!("JPG"));
        image.insert("fileWidth".into(), serde_json::json!(1));
        image.insert("fileHeight".into(), serde_json::json!(1));
        PreparedLightroom {
            data: CatalogImport {
                source: "fixture.lrcat".into(),
                catalog_id: None,
                catalog_path: None,
                photos: vec![lightroom_catalog::CatalogPhoto {
                    source_id: 1,
                    uuid: "fixture-photo".into(),
                    path: path.into(),
                    image,
                    settings: String::new(),
                    untouched: false,
                    xmp: String::new(),
                    keywords: Vec::new(),
                    history: Vec::new(),
                    snapshots: Vec::new(),
                    original: lightroom_catalog::Original::Local,
                    caption: String::new(),
                }],
                collections: Vec::new(),
                members: Vec::new(),
                collection_content: Vec::new(),
                warnings: Vec::new(),
                skipped: Vec::new(),
                keywords_read: true,
                captions_read: true,
            },
            normal: Prepared::default(),
            index: ImportIndex::default(),
            archive_path: None,
            token: LightroomLibraryToken::capture(s),
            missing_sources: [normalize(path)].into_iter().collect(),
            cloud_only: HashSet::new(),
            excluded_images: 0,
            update_existing: false,
            now: "2026-01-01T00:00:00".into(),
            cancelled: false,
        }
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
    fn cancellation_before_commit_leaves_owner_catalog_unchanged() {
        let mut session = crate::Session::new();
        let before = session.catalog.to_snapshot();
        let prepared = cancelled_prepared(&session);
        let Err(e) = commit_prepared(&mut session, prepared) else { panic!("a cancelled import commits nothing") };
        assert_eq!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
        assert_eq!(session.catalog.to_snapshot(), before);
        assert!(session.undo.is_empty());
    }

    /// Cancelling while the catalog is read is [`crate::ErrorKind::Cancelled`] whatever the message
    /// says, and a failure that is not a cancellation is not one, even when its text says "cancelled".
    #[test]
    fn a_cancelled_read_is_cancelled_by_kind() {
        let mut session = crate::Session::new();
        let mut job = LightroomJob::new(&mut session, PathBuf::from("/nonexistent/cancelled.lrcat"), false).unwrap();
        let Err(e) = job.prepare(&AtomicBool::new(true)) else { panic!("cancelled before it started") };
        assert_eq!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
        // the `error` text clients see is unchanged
        assert_eq!(e.to_string(), "invalid parameters for `library.importLightroom`: Lightroom import cancelled");
        let Err(e) = job.prepare(&AtomicBool::new(false)) else { panic!("no such catalog") };
        assert_ne!(e.kind(), crate::ErrorKind::Cancelled, "{e}");
    }

    #[test]
    fn library_identity_rejects_late_completion_after_reopen() {
        let mut session = crate::Session::new();
        let token = LightroomLibraryToken::capture(&session);
        assert!(token.matches(&session));
        session.library_identity = Arc::new(());
        assert!(!token.matches(&session));
    }

    #[test]
    fn prepared_reimport_preserves_current_edit_and_uses_one_undo_per_import() {
        let mut session = crate::Session::new();
        let path = "/missing/lightroom-job-edit.jpg";
        let prepared = prepared_for(&session, path, 4);
        let first = commit_prepared(&mut session, prepared).unwrap();
        assert_eq!(first.report["mapping"]["1"].as_u64(), Some(1));
        assert_eq!(session.undo.len(), 1);
        let id = lightcraft_catalog::PhotoId(1);
        let mut personal = lightcraft_develop::DevelopSettings::default();
        personal.light.exposure = 1.5;
        session.set_develop(id, personal, "Personal").unwrap();
        let before = session.catalog.photo(id).map(|photo| photo.develop.clone());
        let prepared = prepared_for(&session, path, 5);
        commit_prepared(&mut session, prepared).unwrap();
        assert_eq!(session.catalog.photo(id).map(|photo| photo.develop.clone()), before);
        assert_eq!(session.catalog.photo(id).map(|photo| photo.rating), Some(5));
        assert_eq!(session.undo.len(), 3);
    }

    /// 5,000 photos with 8 KiB each of history settings (`in_history`) or develop settings: about 40 MiB of JSON. An
    /// archive too big with its history settings is kept without them; one too big even then is skipped. Either
    /// way the import goes on and says so.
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
            let token = LightroomLibraryToken::capture(&session);
            let prepared = PreparedLightroom {
                data,
                normal: Prepared::default(),
                index: ImportIndex::default(),
                archive_path,
                token,
                missing_sources: HashSet::new(),
                cloud_only: HashSet::new(),
                excluded_images: 0,
                update_existing: false,
                now: "2026-01-01T00:00:00".into(),
                cancelled: false,
            };
            let completion = commit_prepared(&mut session, prepared).unwrap();
            assert_eq!(completion.report["photos"], 5_000);
            assert!(
                completion.report["warnings"].as_array().is_some_and(|warnings| warnings.iter().any(|w| w == warning)),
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
        let result = session.execute_fn("library.importLightroom", |s| {
            let prepared = prepared_for(s, &path.to_string_lossy(), 5);
            let completion = commit_prepared(s, prepared)?;
            Ok(completion.report)
        });
        assert!(result.is_ok());
        assert_eq!(std::fs::read(&sidecar).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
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
        job.prepare(&AtomicBool::new(false)).unwrap();
        assert_eq!(job.import.listed.asked.load(Ordering::Relaxed), 0);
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

        let import = |name: &str, include_first: bool, include_second: bool, second_untouched: bool, update_existing: bool| {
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
            let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
            let report = commit_prepared(&mut s, prepared).unwrap().report;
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
            let first = import(&format!("first-{label}"), true, false, second_untouched, update_existing);
            let alone = import(&format!("alone-{label}"), false, true, second_untouched, update_existing);
            let both = import(&format!("both-{label}"), true, true, second_untouched, update_existing);

            assert_eq!(first.0.light.exposure, -0.75, "{label}: first row sets exposure");
            assert!(first.1, "{label}: first row marks the photo edited");
            assert!(first.2.is_some(), "{label}: first row records the sidecar-read profile");
            assert_eq!(both, alone, "{label}: photo ends as the second row alone");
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
