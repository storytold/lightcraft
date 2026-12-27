use super::commit::{How, Plan, Slot, Transfer, commit_prepared, name_family, run_transfers, system_clock};
use super::files::{BrowsedFile, Seen, browsed_files_changed, expand_report_knowing, probe_all, reusable_probes, sidecars_of};
use super::scan::{ContentRanks, index_hash};
use super::types::{FileFacts, ImportCandidate, ImportMode, ImportOptions, ImportReport, Kept, OnDeleted};
use super::{HashMap, ListedFolders, MediaKind, Path, PathBuf, Photo, PhotoId, ProbeInfo, Session, Source};

/// Import files/folders. See the module docs.
pub fn import(s: &mut Session, paths: &[String], mode: ImportMode) -> crate::Result<ImportReport> {
    import_with(s, paths, &ImportOptions { mode, ..Default::default() })
}

/// Import files/folders with options (preset, keywords). See the module docs.
///
/// The file-system half ([`ImportJob::prepare`]: expanding folders, probing, reading sidecars,
/// copying / placing files) and the catalog half ([`commit_prepared`]) are separate so the app can
/// run the first on a worker thread; here both run in turn.
pub fn import_with(s: &mut Session, paths: &[String], opts: &ImportOptions) -> crate::Result<ImportReport> {
    let mut job = ImportJob::new(s, opts.clone())?;
    let prepared = job.prepare(paths, &std::sync::atomic::AtomicBool::new(false));
    // probes a scan left for files not imported now stay for a later import
    s.import_probes.extend(std::mem::take(&mut job.cache));
    commit_prepared(s, &job.opts, &job.now, prepared)
}

/// Everything the file-system half of an import needs, detached from the session so it can run
/// on another thread (a network share or a card can take minutes). Built by [`ImportJob::new`];
/// [`ImportJob::prepare`] may be called for several batches in turn (renamed copies keep counting,
/// duplicates are found across batches); each batch is then [`commit_prepared`] on the session.
pub struct ImportJob {
    pub opts: ImportOptions,
    /// The mode in effect (Copy / Move become Add in a library without its own folder).
    mode: ImportMode,
    lib_dir: Option<PathBuf>,
    copy_root: Option<PathBuf>,
    /// [`ImportOptions::backup`], when the import copies or moves.
    backup_root: Option<PathBuf>,
    /// The library as it was when the import was set up, until it is looked up
    /// ([`ImportJob::look_up_library`], with the first files): setting an import up is the
    /// session's thread, and a table of a library of millions of photos takes seconds. With it,
    /// whether a photo in Recently Deleted is passed over (an import that replaces such photos,
    /// as the options said when the import was set up).
    pub(super) library: Option<(lightcraft_catalog::Catalog, bool)>,
    /// The library's files and the ones earlier batches brought in, by stem: what each batch's
    /// files are ranked against for the shared stem sidecars ([`crate::sidecar::ImportStems::against`]).
    /// Made with the first files, from the library as it was then.
    stem_rivals: Option<crate::sidecar::StemRivals>,
    /// path → (photo, a Local browse record?)
    pub(super) by_path: HashMap<String, (PhotoId, bool, Option<String>)>,
    /// path → the size the record of a browsed (Local) file has: a file of another size has been replaced since
    /// it was browsed ([`super::files::browsed_files_changed`])
    local_sizes: HashMap<String, u64>,
    /// content hash → the photo that has it (`None`: a file earlier in this import)
    pub(super) by_hash: HashMap<String, Option<PhotoId>>,
    /// Files to import although their content is known ([`ImportOptions::import_anyway`]), by
    /// [`normalize_import_path`].
    anyway: std::collections::HashSet<String>,
    /// With [`ImportJob::anyway`] files: the library's files, to tell a file the library has under
    /// another spelling of its path (`a/./b.jpg`, a link) from a copy, until
    /// [`ImportJob::same_file_in_library`] first needs them as `anyway_keys`. All of them, whatever
    /// content their records name: a record's content can be stale (its file replaced since).
    anyway_records: Vec<(String, PhotoId)>,
    /// Those files by [`crate::import_move::compare_key`] (made once, for the first file to import anyway).
    anyway_keys: Option<HashMap<PathBuf, PhotoId>>,
    /// A Move's: the library's records (trashed and browsed ones too) with their files, until
    /// [`ImportJob::note_sources_in_use`] first needs them as `record_keys`.
    move_records: Vec<(PhotoId, String)>,
    /// Those records by their file's [`crate::import_move::compare_key`] (made once, for the first batch with a
    /// source to remove).
    record_keys: Option<HashMap<PathBuf, Vec<PhotoId>>>,
    /// The folders those keys and the sources' were worked out from, each looked at once.
    file_keys: crate::import_move::FileKeys,
    pub(super) probe: Option<crate::media::FileProbe>,
    file_bytes: Option<crate::merge::ByteReader>,
    /// Probes from a preceding scan (not read again).
    pub(super) cache: HashMap<String, ProbeInfo>,
    pub(super) naming: crate::sidecar::SidecarNaming,
    /// How face regions that don't say how the photo was turned are read ([`crate::sidecar::XmpPrefs::region_frame`]).
    pub(super) region_frame: lightcraft_meta::RegionFrame,
    /// The `.xmp` names in the folders [`ImportJob::expand`] listed.
    pub(super) listed: ListedFolders,
    now: String,
    /// Next rename number; `None` once the final representable value has been reserved.
    seq: Option<usize>,
    /// Files found so far (folders expanded) and handled so far, for progress.
    pub total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Of those, the files that have to be read first (not probed by a preceding scan) and the
    /// ones read so far: the step before they are handled.
    pub read_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub read_done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// How the files that may end on a preset's Auto white balance are read ([`super::auto_read`]).
    auto_reader: super::auto_read::AutoReader,
    /// How the scans a converting import measures are read ([`super::negative_read`]).
    scan_reader: super::negative_read::ScanReader,
}

/// The outcome of [`ImportJob::prepare`] for one batch, in file order.
#[derive(Debug, Default)]
pub struct Prepared {
    pub scanned: usize,
    /// A Cancel left files of the batch undone (they have no item): the batch is not the whole of
    /// what was asked. A Cancel that came after the last file was prepared leaves this `false`.
    pub cut_short: bool,
    /// What [`ImportJob::prepare`]'s folder walk left out.
    pub skipped: super::types::Skipped,
    /// Files imported although their content is in the library ([`ImportOptions::import_anyway`]),
    /// by [`normalize_import_path`].
    pub(super) anyway: std::collections::HashSet<String>,
    pub(super) items: Vec<PreparedItem>,
    /// A Move's sources that are also a library record's file under another spelling of its path
    /// (`a/./b.jpg`, a link to it or a linked folder) → every record that had it when the batch was
    /// prepared: the commit never removes a source while one of those records is still in the library
    /// with that file (looked up by id in the library as it is after the commit).
    pub(crate) in_use: HashMap<PathBuf, Vec<PhotoId>>,
}

#[derive(Debug)]
pub(super) enum PreparedItem {
    /// A Local (browsed) record imported for real; with what its file is now when the file was replaced since it was
    /// browsed (the record is brought up to date).
    Promote(PhotoId, Option<Box<ProbeInfo>>),
    Duplicate {
        path: String,
        existing: Option<PhotoId>,
        reason: &'static str,
        hash: Option<String>,
        /// What the file itself says, when it was read ([`Duplicate::file`]).
        file: Option<Box<FileFacts>>,
    },
    Failed(String, String),
    /// The file was readable but the destination could not accept it.
    TransferFailed(String, String),
    /// A file a Cancel stopped before its Auto white balance or scan was read: what the import wrote for it is removed,
    /// and it is neither imported nor reported as a failure (the file is as good as it was).
    Cancelled,
    Kept(Kept),
    Ready(Box<ReadyFile>),
}

#[derive(Debug)]
pub(super) struct ReadyFile {
    pub(super) path: String,
    pub(super) stored: String,
    pub(super) info: ProbeInfo,
    pub(super) sidecar: Option<crate::sidecar::SidecarData>,
    pub(super) placed: Option<crate::import_move::Placed>,
    /// [`ImportOptions::backup`]: its backup copy, or why it has none. `None`: no backup asked for.
    pub(super) backup: Option<Result<String, String>>,
    /// What this import wrote at the destination for the file and a cancelled import removes: a Copy's photo and each
    /// backup copy this import made (not a backup that was already there). A Move's photo is `placed`.
    pub(super) written: Vec<crate::import_move::Written>,
    /// The file's thumbnail source, read for the Auto white balance of a preset ([`super::auto_read`]); `None` when
    /// no preset of the import names Auto and the file's sidecar does not select Auto alone, or the file did not decode.
    pub(super) auto_read: Option<super::auto_read::AutoRead>,
    /// The measurement of the scan, when the settings the file is predicted to end with convert a negative without one
    /// ([`super::negative_read`]).
    pub(super) scan: Option<super::negative_read::ScanRead>,
}

impl ReadyFile {
    /// Remove what this import put on disk for the file, each only while it is still the file this import wrote: a
    /// Move's placed copy, a Copy's photo, the backup copies made.
    pub(super) fn undo_disk(&self) {
        if let Some(pl) = &self.placed {
            crate::import_move::rollback(pl);
        }
        crate::import_move::remove_written(&self.written);
    }
}

impl Prepared {
    /// Forget the thumbnail sources read for Auto white balance, as when no file decoded.
    #[cfg(test)]
    pub(crate) fn forget_auto_reads(&mut self) {
        for it in &mut self.items {
            if let PreparedItem::Ready(r) = it {
                r.auto_read = None;
            }
        }
    }

    /// Per ready file with an Auto read: whether its Auto is that of a converted negative.
    #[cfg(test)]
    pub(crate) fn auto_reads_converting(&self) -> Vec<bool> {
        self.items.iter().filter_map(|it| if let PreparedItem::Ready(r) = it { r.auto_read.as_ref().map(|a| a.converts()) } else { None }).collect()
    }

    /// Per ready file with an Auto read: whether its pixels were kept (a negative conversion may need them).
    #[cfg(test)]
    pub(crate) fn auto_reads_with_pixels(&self) -> Vec<bool> {
        self.items.iter().filter_map(|it| if let PreparedItem::Ready(r) = it { r.auto_read.as_ref().map(|a| a.has_pixels()) } else { None }).collect()
    }

    /// Read the Auto white balance pixels of the batch again, as [`ImportJob::prepare`] does with `cancel` as it is now:
    /// whether a Cancel left a file unread.
    #[cfg(test)]
    pub(crate) fn read_autos(&mut self, job: &ImportJob, cancel: &std::sync::atomic::AtomicBool) -> bool {
        job.auto_reader.read(&mut self.items, cancel)
    }

    #[cfg(test)]
    pub(crate) fn read_scans(&mut self, job: &ImportJob, cancel: &std::sync::atomic::AtomicBool) -> bool {
        job.scan_reader.read(&job.auto_reader, &mut self.items, cancel)
    }

    /// Undo what the batch did on disk that only a commit would make permanent: files placed by a
    /// Move (their sources were never touched). Copies stay, like copies of a failed commit.
    pub fn rollback(&self) {
        for it in &self.items {
            if let PreparedItem::Ready(r) = it
                && let Some(pl) = &r.placed
            {
                crate::import_move::rollback(pl);
            }
        }
    }

    /// Entries in the batch (after expanding folders).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Recheck Add-only entries against the owner catalog immediately before commit.
    /// Preparation may have run while another import added the same path or content.
    pub fn revalidate_add(&mut self, s: &Session) {
        let mut paths = HashMap::new();
        let mut hashes = HashMap::new();
        let mut ranks = ContentRanks::default();
        for photo in s.catalog.photos() {
            if let Source::File { path } = &photo.source {
                paths.insert(normalize_import_path(path), photo.id);
            }
            if let Some(hash) = &photo.content_hash {
                ranks.index(&mut hashes, hash, photo.deleted, photo.id);
            }
        }
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            let PreparedItem::Ready(ready) = item else {
                items.push(item);
                continue;
            };
            let ReadyFile { path, stored, info, sidecar, placed, backup, written, auto_read, scan } = *ready;
            let existing_path = paths.get(&normalize_import_path(&stored)).copied().or_else(|| paths.get(&normalize_import_path(&path)).copied());
            let anyway = self.anyway.contains(&normalize_import_path(&path));
            let existing_hash = info.content_hash.as_ref().filter(|_| !anyway).and_then(|hash| hashes.get(hash).copied());
            if let Some(existing) = existing_path.or(existing_hash) {
                if let Some(placed) = &placed {
                    crate::import_move::rollback(placed);
                }
                items.push(PreparedItem::Duplicate {
                    path,
                    existing: Some(existing),
                    reason: if existing_path.is_some() { "path" } else { "content" },
                    hash: info.content_hash,
                    file: Some(Box::new(FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                    })),
                });
            } else {
                items.push(PreparedItem::Ready(Box::new(ReadyFile { path, stored, info, sidecar, placed, backup, written, auto_read, scan })));
            }
        }
        self.items = items;
    }
}

/// Why `backup` can't be an import's backup folder ([`ImportOptions::backup`]), if it can't: the
/// import doesn't copy or move (`transfer`: as asked; `mode`: in effect, Add in a library that keeps
/// its files in its own storage), or the folder is the destination `root`, inside it, or holds it —
/// a backup there could land on the main copies themselves and be counted as made.
pub fn backup_folder_error(mode: ImportMode, transfer: bool, root: Option<&Path>, backup: &Path) -> Option<String> {
    if !transfer {
        return Some("a backup copy is made only when the photos are copied or moved (mode copy or move)".into());
    }
    if mode == ImportMode::Add {
        return Some("this library keeps its photos in its own storage, so no backup copy can be made".into());
    }
    let root = root?;
    // (compared resolved: absolute, links and `..` followed, also for a folder that doesn't exist yet,
    // so `<root>/../bk` beside the destination is no overlap)
    let (b, r) = (crate::import_move::compare_key(backup), crate::import_move::compare_key(root));
    (b.starts_with(&r) || r.starts_with(&b))
        .then(|| format!("the backup folder {} must be outside the destination {} and not contain it", backup.display(), root.display()))
}

/// Why `opts.backup` can't be this import's backup folder in `s`, if it can't ([`backup_folder_error`]
/// with the mode and destination the import will use). `None` without a backup folder.
pub fn backup_refusal(s: &Session, opts: &ImportOptions) -> Option<String> {
    let backup = opts.backup.as_deref().map(str::trim).filter(|b| !b.is_empty())?;
    let transfer = matches!(opts.mode, ImportMode::Copy | ImportMode::Move);
    let mode = if transfer && s.library.as_ref().is_some_and(|l| !l.on_disk) { ImportMode::Add } else { opts.mode };
    let root = opts
        .destination
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Originals")));
    backup_folder_error(mode, transfer, root.as_deref(), Path::new(backup))
}

pub(super) fn normalize_import_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) { path.to_lowercase() } else { path }
}

impl ImportJob {
    /// Snapshot what an import with `opts` needs from the session (no file-system calls). Takes
    /// the probes a preceding scan left ([`Session::import_probes`]).
    pub fn new(s: &mut Session, mut opts: ImportOptions) -> crate::Result<Self> {
        // a recipe is checked before any file is read or placed, not when the photos are committed
        crate::cmd::check_recipe(&opts.recipe).map_err(|e| crate::cmd::bad("library.import", e))?;
        let mode = opts.mode;
        let anyway = std::mem::take(&mut opts.import_anyway).iter().map(|p| normalize_import_path(p)).collect();
        // Only a library on disk has an `Originals/` folder. The browser build keeps the bytes of
        // every added file in its own storage already, so "copy" there means "add".
        let transfer = matches!(mode, ImportMode::Copy | ImportMode::Move);
        let mode = if transfer && s.library.as_ref().is_some_and(|l| !l.on_disk) { ImportMode::Add } else { mode };
        if mode == ImportMode::Move && opts.local {
            return Err(crate::EngineError::Other("browsing a folder never moves its files".into()));
        }
        let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // where copies go: the chosen folder, else the library's Originals/
        let copy_root = opts
            .destination
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| lib_dir.as_ref().map(|l| l.join("Originals")));
        if matches!(mode, ImportMode::Copy | ImportMode::Move) && copy_root.is_none() {
            return Err(crate::EngineError::Other("copying or moving needs a destination folder or an open library".into()));
        }
        let backup_root = opts.backup.as_deref().map(str::trim).filter(|b| !b.is_empty()).map(PathBuf::from);
        if let Some(e) = backup_refusal(s, &opts) {
            return Err(crate::cmd::bad("library.import", e));
        }
        let fresh = opts.on_deleted == OnDeleted::Fresh;
        let auto_reader = super::auto_read::AutoReader::new(s, &opts);
        let scan_reader = super::negative_read::ScanReader::new(s, &opts);
        Ok(ImportJob {
            seq: Some(opts.rename_start.max(1)),
            opts,
            mode,
            lib_dir,
            copy_root,
            backup_root,
            library: Some((s.catalog.clone(), fresh)),
            stem_rivals: None,
            by_path: HashMap::new(),
            local_sizes: HashMap::new(),
            by_hash: HashMap::new(),
            anyway,
            anyway_records: Vec::new(),
            anyway_keys: None,
            move_records: Vec::new(),
            record_keys: None,
            file_keys: crate::import_move::FileKeys::default(),
            probe: s.media.file_probe.clone(),
            file_bytes: s.media.file_bytes.clone(),
            cache: std::mem::take(&mut s.import_probes),
            naming: s.xmp.naming,
            region_frame: s.xmp.region_frame,
            listed: ListedFolders::default(),
            now: (s.clock)(),
            total: Default::default(),
            done: Default::default(),
            read_total: Default::default(),
            read_done: Default::default(),
            auto_reader,
            scan_reader,
        })
    }

    /// The file-system half of importing `paths`: expand folders, skip known paths, probe, skip
    /// duplicates by content, read sidecars, copy or place (Move) the files — several at once,
    /// with the names and outcomes of one after another. Nothing in the catalog changes. Stops
    /// before the next file once `cancel` is set.
    pub fn prepare(&mut self, paths: &[String], cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        let found = self.expand_report(paths);
        let mut prepared = self.prepare_files(found.files, cancel);
        prepared.skipped = super::types::Skipped { unreadable: found.unreadable, unsupported: found.unsupported };
        prepared
    }

    /// Hand the job the folders the review that started it listed ([`ScanOutput::listed`]).
    #[must_use]
    pub fn with_listed(mut self, listed: ListedFolders) -> Self {
        self.listed = listed;
        self
    }

    /// Expand `paths` (folders recursively, the library's data folders skipped) into the files an
    /// import would handle; counted in [`ImportJob::total`].
    pub fn expand(&mut self, paths: &[String]) -> Vec<String> {
        self.expand_report(paths).files
    }

    /// [`ImportJob::expand`], with what the folder walk left out.
    fn expand_report(&mut self, paths: &[String]) -> super::Expansion {
        // (a file the review listed is a file: no round trip to a share to ask)
        let mut listed = std::mem::take(&mut self.listed);
        let mut walked = ListedFolders::default();
        // (the folders' times are looked at now, not as an earlier batch found them)
        listed.new_batch();
        let found = expand_report_knowing(
            paths,
            self.lib_dir.as_deref(),
            crate::walk::Limits::default(),
            Some(&mut |dir, names, complete, modified| {
                walked.note(dir, names, complete, modified);
                true
            }),
            true,
            &|p| listed.is_known_file(p),
        );
        listed.absorb(walked);
        listed.forget_files();
        self.listed = listed;
        self.total.fetch_add(found.files.len(), std::sync::atomic::Ordering::Relaxed);
        found
    }

    /// When the import started ([`Session::clock`]), for [`commit_prepared`].
    pub fn now(&self) -> &str {
        &self.now
    }

    /// What the library held when the import was set up, by path and by content: made once, with
    /// the first files (on the thread that prepares them), from the library as it was then. The
    /// snapshot comes back: the files the import is adding are ranked against it for the ownership
    /// of the shared stem sidecars they read ([`crate::sidecar::ImportStems`]).
    fn look_up_library(&mut self) -> Option<lightcraft_catalog::Catalog> {
        let (library, fresh) = self.library.take()?;
        let mut trashed = std::collections::HashSet::new();
        let mut ranks = ContentRanks::default();
        let moves = self.mode == ImportMode::Move && !self.opts.local;
        for p in library.photos() {
            if moves && let Source::File { path } = &p.source {
                self.move_records.push((p.id, path.clone()));
            }
            // a trashed photo is replaced by a fresh import, so it doesn't count as a duplicate
            if p.deleted && fresh {
                if !self.cache.is_empty()
                    && let Source::File { path } = &p.source
                {
                    trashed.insert(Path::new(path));
                }
                continue;
            }
            if let Source::File { path } = &p.source {
                self.by_path.insert(path.clone(), (p.id, p.local, p.content_hash.clone()));
                if p.local {
                    self.local_sizes.insert(path.clone(), p.file_size);
                } else if !self.anyway.is_empty() {
                    self.anyway_records.push((path.clone(), p.id));
                }
            }
            // (a copy that was only browsed in Local isn't in the library)
            if super::scan::in_library_by_content(p)
                && let Some(h) = &p.content_hash
            {
                ranks.index(&mut self.by_hash, h, p.deleted, Some(p.id));
            }
        }
        // Review matches path components. A replacement of the same size
        // must be read again even if the caller used a spelling such as a/./b.
        if !trashed.is_empty() {
            self.cache.retain(|file, _| !trashed.contains(Path::new(file)));
        }
        Some(library)
    }

    /// The batch's files the library already knows of, by path: a duplicate, a browsed file promoted (or a replaced
    /// one probed again, noted in `changed`), the others left in `todo` to be probed.
    fn sort_by_library(
        &mut self,
        files: Vec<String>,
        verdicts: Vec<Option<BrowsedFile>>,
        local: bool,
        out: &mut Prepared,
        changed: &mut HashMap<String, PhotoId>,
        todo: &mut Vec<String>,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        for (f, verdict) in files.into_iter().zip(verdicts) {
            match self.by_path.get(f.as_str()).cloned() {
                Some((id, true, hash)) if !local => match verdict {
                    // ✕ before its size was looked at: nothing is decided about it, so it isn't promoted
                    Some(BrowsedFile::Unchecked) => {}
                    Some(BrowsedFile::Changed) => {
                        changed.insert(f.clone(), id);
                        todo.push(f);
                    }
                    Some(BrowsedFile::Unchanged) | None => {
                        out.items.push(self.promote_browsed(f, id, hash));
                        self.done.fetch_add(1, Relaxed);
                    }
                },
                Some((id, _, _)) => {
                    out.items.push(PreparedItem::Duplicate { path: f, existing: Some(id), reason: "path", hash: None, file: None });
                    self.done.fetch_add(1, Relaxed);
                }
                None => todo.push(f),
            }
        }
    }

    /// A Move's sources that a library record has as its file under another spelling of its path, in
    /// `out.in_use`: worked out here, off the session's thread, with one look at each folder of the
    /// library ([`crate::import_move::FileKeys`]), by record id: the commit looks each one up in the library
    /// as it is then (purged, still there, or since pointed at another file). The library can't gain such a
    /// record between here and the commit: this import's own records are its destinations.
    fn note_sources_in_use(&mut self, out: &mut Prepared) {
        let sources: Vec<PathBuf> = out
            .items
            .iter()
            .filter_map(|it| match it {
                PreparedItem::Ready(r) => r.placed.as_ref().map(|p| p.src.clone()),
                _ => None,
            })
            .collect();
        if sources.is_empty() {
            return;
        }
        let keys = &mut self.file_keys;
        let records = self.record_keys.get_or_insert_with(|| {
            let mut by_key: HashMap<PathBuf, Vec<PhotoId>> = HashMap::new();
            for (id, path) in std::mem::take(&mut self.move_records) {
                if let Some(key) = keys.key(Path::new(&path)) {
                    by_key.entry(key).or_default().push(id);
                }
            }
            by_key
        });
        for src in sources {
            if let Some(ids) = keys.key(&src).and_then(|key| records.get(&key)) {
                out.in_use.insert(src, ids.clone());
            }
        }
    }

    /// Whether `path` is imported although its content is known
    /// ([`ImportOptions::import_anyway`]; noted in `anyway`), or `Err` with the library photo whose
    /// file it is under another spelling of its path: that photo, never a copy of it.
    fn import_anyway(&mut self, local: bool, path: &str, anyway: &mut std::collections::HashSet<String>) -> Result<bool, PhotoId> {
        let key = normalize_import_path(path);
        if local || !self.anyway.contains(&key) {
            return Ok(false);
        }
        if let Some(existing) = self.same_file_in_library(path) {
            return Err(existing);
        }
        anyway.insert(key);
        Ok(true)
    }

    /// The library photo whose file `path` is (another spelling of its path: `.` or `..` parts, a
    /// link), told by the file itself and not by content: the content a record names is what its
    /// file had when it was last read, and the file may have been replaced since.
    fn same_file_in_library(&mut self, path: &str) -> Option<PhotoId> {
        let keys = &mut self.file_keys;
        let records = self.anyway_keys.get_or_insert_with(|| {
            let mut by_key = HashMap::new();
            for (path, id) in std::mem::take(&mut self.anyway_records) {
                if let Some(key) = keys.key(Path::new(&path)) {
                    by_key.entry(key).or_insert(id);
                }
            }
            by_key
        });
        keys.key(Path::new(path)).and_then(|key| records.get(&key).copied())
    }

    /// A browsed file this import brings into the library (its size unchanged): a duplicate of a library photo with
    /// the same content, or promoted (and from then on the library's).
    fn promote_browsed(&mut self, f: String, id: PhotoId, hash: Option<String>) -> PreparedItem {
        // a library photo with the same content comes first, and a file promoted earlier
        // (here or in a previous batch) counts as the library's from then on
        // (a browsed Duplicate's own `:dup<id>` hash: a photo of its own, never a copy of another)
        if let Some(h) = hash.as_deref().filter(|h| crate::sync::base_hash(h).len() == h.len()) {
            if let Some(existing) = self.by_hash.get(h) {
                return PreparedItem::Duplicate { path: f, existing: *existing, reason: "content", hash, file: None };
            }
            index_hash(&mut self.by_hash, h, Some(id));
        }
        // a file that was only browsed (Local) joins the library when it is imported for real
        self.by_path.insert(f, (id, false, hash));
        PreparedItem::Promote(id, None)
    }

    /// [`ImportJob::prepare`] for files [`ImportJob::expand`] returned.
    pub fn prepare_files(&mut self, files: Vec<String>, cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        use std::sync::atomic::Ordering::Relaxed;
        // the library as it was, kept for the ownership of the shared stem sidecars below
        if let Some(library) = self.look_up_library() {
            self.stem_rivals = Some(crate::sidecar::StemRivals::of_library(&library));
        }
        self.listed.new_batch();
        let opts = self.opts.clone();
        let mode = self.mode;
        let mut out = Prepared { scanned: files.len(), ..Default::default() };
        let mut todo = Vec::new();
        // browsed files replaced since: probed again with `todo`, their records brought up to date as they join the library
        let mut changed: HashMap<String, PhotoId> = HashMap::new();
        // the sizes of the browsed files this import would promote, looked at together before they are decided one by one
        // (a file promoted in an earlier batch isn't asked about again; one path twice in a batch is, and its second answer is unused)
        let is_browsed = |f: &String| !opts.local && matches!(self.by_path.get(f.as_str()), Some((_, true, _)));
        let browsed: Vec<(&str, u64)> =
            files.iter().filter(|f| is_browsed(f)).map(|f| (f.as_str(), self.local_sizes.get(f.as_str()).copied().unwrap_or(0))).collect();
        let mut looked_at = browsed_files_changed(&browsed, cancel).into_iter();
        let verdicts: Vec<Option<BrowsedFile>> = files.iter().map(|f| is_browsed(f).then(|| looked_at.next()).flatten()).collect();
        self.sort_by_library(files, verdicts, opts.local, &mut out, &mut changed, &mut todo);

        // files a preceding scan already probed are not read again (a network share is slow to read),
        // as long as they are still there, as they were: a file gone or changed since is probed again
        let cached = reusable_probes(&todo, &mut self.cache, cancel, |seen, info| {
            // (the web's files are not std::fs files: kept as probed)
            cfg!(target_arch = "wasm32") || matches!(seen, Seen::At { is_file: true, len } if len == info.file_size)
        });
        let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
        // Reading the files is the slow part of adding them where they are: it is counted on its
        // own, and `cancel` stops it too (a large library takes long enough to want both).
        self.read_total.fetch_add(missing.len(), Relaxed);
        let mut fresh = probe_all(self.probe.as_ref(), &missing, &self.read_done, cancel).into_iter();
        let probed: Vec<Result<ProbeInfo, String>> =
            cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
        crate::memory::release();
        // Who owns the shared stem sidecar (`IMG_0001.xmp`) among the library's files and the ones
        // arriving with this import: a JPEG or a TIFF arriving beside its raw reads its own sidecar
        // and never the raw's packet (issue #1905), in this batch or a later one.
        let arriving = || todo.iter().zip(&probed).filter_map(|(path, info)| info.as_ref().ok().map(|i| (path.as_str(), i.kind)));
        let rivals = self.stem_rivals.get_or_insert_default();
        let stems = crate::sidecar::ImportStems::against(rivals, arriving());
        rivals.add(arriving());
        // The sidecar of every file that was probed, looked up for the batch at once: each is a few
        // names asked of the disk, which on a network share made a folder of thousands of photos wait
        // a round trip per name, one name after another.
        let asked: Vec<&str> = todo.iter().zip(&probed).filter(|(_, p)| p.is_ok()).map(|(f, _)| f.as_str()).collect();
        // (a file whose content the library has is skipped below as a duplicate: it asks the disk
        // nothing, unless the import makes a record of it from its file and sidecar, #2589)
        let skipped = !opts.local && !opts.read_duplicates;
        let known: std::collections::HashSet<&str> = todo
            .iter()
            .zip(&probed)
            .filter(|(f, p)| {
                skipped
                    && !self.anyway.contains(&normalize_import_path(f))
                    && p.as_ref().is_ok_and(|i| i.content_hash.as_ref().is_some_and(|h| self.by_hash.contains_key(h)))
            })
            .map(|(f, _)| f.as_str())
            .collect();
        let mut found =
            sidecars_of(&asked, cancel, |f| if known.contains(f) { None } else { self.listed.find_for_import(&stems, self.naming, f) }).into_iter();
        // Files are planned one by one, in order (duplicates, sidecars, names, folders); their
        // copies or moves — the slow part, reading and writing every byte and verifying it — are
        // collected and run on several threads (issue #367), then their outcomes take their places.
        let mut plan = Plan::default();
        for (path, info) in todo.into_iter().zip(probed) {
            if cancel.load(Relaxed) {
                out.cut_short = true;
                break;
            }
            let mut info = match info {
                Ok(i) => i,
                Err(e) => {
                    log::warn!("import {path}: {e}");
                    self.done.fetch_add(1, Relaxed);
                    plan.slots.push(Slot::Item(PreparedItem::Failed(path, e)));
                    continue;
                }
            };
            // (this file's place in the lookups above: files that failed to probe have none)
            let found_sidecar = found.next().flatten();
            let anyway = match self.import_anyway(opts.local, &path, &mut out.anyway) {
                Ok(anyway) => anyway,
                Err(existing) => {
                    self.done.fetch_add(1, Relaxed);
                    plan.slots.push(Slot::Item(PreparedItem::Duplicate { path, existing: Some(existing), reason: "path", hash: None, file: None }));
                    continue;
                }
            };
            // a copy of a file whose transfer is still pending: a duplicate only if that one succeeds
            if !opts.local
                && !anyway
                && let Some(h) = &info.content_hash
                && plan.pending_hashes.contains(h)
            {
                self.run_plan(&mut plan, &mut out, cancel);
                if cancel.load(Relaxed) {
                    out.cut_short = true;
                    break;
                }
            }
            // same bytes as a library photo: skipped below, once its capture time is known (and,
            // when the import makes a record of it, once it is read as a file import reads it)
            let duplicate_of = info
                .content_hash
                .as_ref()
                .filter(|_| !opts.local && !anyway)
                .and_then(|h| self.by_hash.get(h).map(|existing| (h.clone(), *existing)));
            // a browsed file replaced since it was browsed, and not a copy of what the library has: its record takes what the
            // file is now (size, dimensions, content) as it joins the library
            if duplicate_of.is_none()
                && let Some(id) = changed.remove(&path)
            {
                if let Some(h) = &info.content_hash {
                    index_hash(&mut self.by_hash, h, Some(id));
                }
                self.by_path.insert(path, (id, false, info.content_hash.clone()));
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(PreparedItem::Promote(id, Some(Box::new(info)))));
                continue;
            }
            // the XMP sidecar (or a file's embedded XMP), read before copying: its capture time files
            // and names the copy when the file itself has none (a skipped duplicate needs only that time)
            let raw = info.kind == MediaKind::Raw;
            let skip_sidecar = duplicate_of.is_some() && info.captured.is_some() && !opts.read_duplicates;
            let target = crate::crs::Target::for_file(info.kind, &info.format, info.preview_only.is_some(), &info.meta.camera);
            let frame = self.region_frame;
            info.reframe_regions(frame);
            let mut embedded_sidecar = if skip_sidecar {
                None
            } else {
                info.xmp.as_deref().and_then(|x| match crate::sidecar::parse_sidecar_with(x, target, frame) {
                    Ok(sc) => Some(sc),
                    Err(e) => {
                        log::warn!("import {path}: embedded XMP: {e}");
                        None
                    }
                })
            };
            // Embedded XMP on a rendered file (JPEG, TIFF, PNG, WebP, HEIF, PSD, JPEG XL) has develop adjustments
            // already baked into the pixels; only raws/DNGs keep foreign develop settings from embedded XMP.
            if !raw && let Some(sc) = &mut embedded_sidecar {
                sc.develop = None;
                sc.warnings.clear();
            }
            let external_sidecar = if skip_sidecar {
                None
            } else {
                found_sidecar.and_then(|f| crate::sidecar::read_import_sidecar(f.as_ref())).and_then(|x| {
                    match crate::sidecar::parse_sidecar_with(&x, target, frame) {
                        Ok(sc) => Some(sc),
                        Err(e) => {
                            log::warn!("import {path}: XMP: {e}");
                            None
                        }
                    }
                })
            };
            let sidecar = match (embedded_sidecar, external_sidecar) {
                (Some(mut embedded), Some(external)) => {
                    embedded.override_with(external);
                    Some(embedded)
                }
                (Some(embedded), None) => Some(embedded),
                (None, Some(external)) => Some(external),
                (None, None) => None,
            };
            if info.captured.is_none() {
                info.captured = sidecar.as_ref().and_then(|sc| sc.captured.clone());
            }
            let has_capture = info.captured.is_some();
            // no date in the file or its sidecar: the file's own date, as Lightroom does
            if info.captured.is_none() {
                info.captured = info.file_modified.clone();
            }
            if let Some((hash, existing)) = duplicate_of {
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(PreparedItem::Duplicate {
                    path,
                    existing,
                    reason: "content",
                    hash: Some(hash),
                    file: Some(Box::new(FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                    })),
                }));
                continue;
            }
            let stored = match (mode, &self.copy_root) {
                (ImportMode::Copy | ImportMode::Move, Some(root))
                    if !crate::import_move::inside(Path::new(&path), root)
                        && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(&path), l)) =>
                {
                    // the templates see the photo as it will be catalogued (undated: the import time)
                    let own = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let mut q = Photo::new(PhotoId(0), Source::File { path: path.clone() }, &own, &info.format, 0, 0, &self.now);
                    q.captured = info.captured.clone();
                    q.meta = info.meta.clone();
                    if let Some(sc) = &sidecar {
                        // (the templates read no develop setting: `q`'s are dropped, so no profile list is needed)
                        crate::sidecar::merge_into(&mut q, sc, &[], &self.now);
                    }
                    let name = if let Some(template) = opts.rename.as_deref().filter(|t| !t.trim().is_empty()) {
                        let Some(seq) = self.seq else {
                            self.done.fetch_add(1, Relaxed);
                            plan.slots.push(Slot::Item(PreparedItem::Failed(
                                path,
                                "rename sequence exhausted; choose a lower renameStart or leave rename blank".into(),
                            )));
                            continue;
                        };
                        self.seq = seq.checked_add(1);
                        Some(super::file_name(template, &q, seq, &opts.event))
                    } else {
                        None
                    };
                    let folders = opts.organize.import_folders(&q, &opts.event, has_capture, opts.missing_date);
                    let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
                    let root = root.to_path_buf();
                    let backup = self.backup_root.clone();
                    // the name this file gets depends on what a pending transfer of a like-named file
                    // into the same folder ends up with: that one goes first
                    let as_named = name.as_deref().unwrap_or(if own.is_empty() { "photo" } else { own.as_str() });
                    let family = (dir.to_string_lossy().to_lowercase(), name_family(as_named));
                    if plan.pending_families.contains(&family) {
                        self.run_plan(&mut plan, &mut out, cancel);
                        if cancel.load(Relaxed) {
                            out.cut_short = true;
                            break;
                        }
                    }
                    let how = if let Some(watch) = &opts.watch {
                        // The earlier copy can also have been added manually.
                        let previous = watch.previous(&path).filter(|old| !matches!(self.by_path.get(&old.stored), Some((_, false, _))));
                        let calendar = matches!(opts.organize, super::Organize::ByDay | super::Organize::ByMonth | super::Organize::YearMonth);
                        How::Watched { previous, calendar }
                    } else if mode == ImportMode::Move && !crate::import_move::is_symlink(Path::new(&path)) {
                        How::Place { name: name.unwrap_or(own), owns_stem: stems.owns(&path) }
                    } else {
                        if mode == ImportMode::Move {
                            let reason = "a symbolic link: the file it points to was copied, the link and its target stay";
                            plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                        }
                        How::Copy { name }
                    };
                    // Copy as DNG: the copied raw becomes a DNG (the copy is ours to replace)
                    let dng = opts.convert_dng && mode == ImportMode::Copy && raw && !info.format.eq_ignore_ascii_case("DNG");
                    plan.slots.push(Slot::Transfer);
                    // (transfers of one folder and name family can take each other's names, so they never run together)
                    plan.pending_families.insert(family);
                    plan.pending_hashes.extend(info.content_hash.clone());
                    plan.transfers.push(Transfer { path, info, sidecar, root, dir, how, dng, backup });
                    continue;
                }
                (ImportMode::Move, _) => {
                    let reason = "already inside the destination or the library: added where it is";
                    plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                    path.clone()
                }
                _ => path.clone(),
            };
            if let Some(h) = &info.content_hash {
                self.by_hash.entry(h.clone()).or_insert(None);
            }
            self.done.fetch_add(1, Relaxed);
            // (a file already inside the destination or the library is added where it is: nothing was copied to back up)
            let backup = self
                .backup_root
                .as_ref()
                .map(|_| Err("already inside the destination or the library: added where it is, so no backup copy was made".into()));
            plan.slots.push(Slot::Item(PreparedItem::Ready(Box::new(ReadyFile {
                path,
                stored,
                info,
                sidecar,
                placed: None,
                backup,
                written: Vec::new(),
                auto_read: None,
                scan: None,
            }))));
        }
        self.run_plan(&mut plan, &mut out, cancel);
        // (the slow part of Auto white balance for the preset's photos: here, not in the commit on the session's thread)
        out.cut_short |= self.auto_reader.read(&mut out.items, cancel);
        // (and the measurement of the scans the import converts, which Auto white balance is worked out after)
        out.cut_short |= self.scan_reader.read(&self.auto_reader, &mut out.items, cancel);
        self.note_sources_in_use(&mut out);
        // (`cut_short` says whether a Cancel stopped a file from being prepared: the flag itself may
        // have been set after the last one was)
        out
    }

    /// Run the transfers `plan` collected (on several threads) and append its items to `out` in
    /// file order. Transfers not started because `cancel` was set leave no item.
    fn run_plan(&mut self, plan: &mut Plan, out: &mut Prepared, cancel: &std::sync::atomic::AtomicBool) {
        plan.pending_hashes.clear();
        plan.pending_families.clear();
        let mut done = run_transfers(std::mem::take(&mut plan.transfers), self.file_bytes.as_ref(), cancel, &self.done).into_iter();
        for slot in std::mem::take(&mut plan.slots) {
            let item = match slot {
                Slot::Item(it) => it,
                Slot::Transfer => match done.next().flatten() {
                    Some(it) => it,
                    None => {
                        out.cut_short = true;
                        continue;
                    }
                },
            };
            if let PreparedItem::Ready(r) = &item
                && let Some(h) = &r.info.content_hash
            {
                self.by_hash.entry(h.clone()).or_insert(None);
            }
            out.items.push(item);
        }
    }
}

/// Identity of a candidate preview at the bounded requested edge, without constructing a job.
pub fn candidate_thumb_key(c: &ImportCandidate, edge: usize) -> u64 {
    lightcraft_preview::Hasher128::new().str(&c.path).u64(c.file_size).u64(edge.clamp(64, 1024) as u64).finish().0 as u64
}

impl Session {
    /// A thumbnail for an import candidate (not in the catalog): a raw's embedded preview, else a
    /// small render of the file. `slot` makes the job's photo id unique (`u64::MAX - slot`).
    pub fn candidate_thumb_job(&mut self, c: &ImportCandidate, edge: usize, slot: u64) -> Option<crate::media::QuickJob> {
        if c.error.is_some() {
            return None;
        }
        let id = PhotoId(u64::MAX - slot);
        let mut p = Photo::new(id, Source::File { path: c.path.clone() }, &c.name, &c.format, c.width.max(1), c.height.max(1), "");
        p.kind = c.kind;
        if let Some(info) = self.import_probes.get(&c.path) {
            p.as_shot_wb = info.as_shot_wb;
            p.embedded_lens = info.embedded_lens.map(Box::new);
            p.proraw_local_tone = info.proraw_local_tone;
            p.preview_only = info.preview_only.clone();
        }
        p.develop = std::sync::Arc::new(p.import_defaults());
        let edge = edge.clamp(64, 1024);
        let level = crate::media::SourceLevel::for_size(edge);
        let source = self.media.origin_ref(&p.source, level.max_edge());
        let key = candidate_thumb_key(c, edge);
        // A small original already supplies all its detail; do not enlarge it to the bucket.
        let native_edge = c.width.max(c.height) as usize;
        let render_edge = if native_edge > 0 { edge.min(native_edge) } else { edge };
        let small = crate::media::RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: None,
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.media.with_profiles_for(&p, crate::media::source_info(&p)),
            settings: p.develop.clone(),
            request: lightcraft_pipeline::RenderRequest::fit(render_edge, render_edge),
            key,
            cache: None,
            stages: None,
            view_cache: None,
            original_keys: Default::default(),
            display: None,
            on_screen: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            ai_defringe: None,
            curve_input: None,
            cache_only: None,
            source_edge: None,
        };
        let embedded = match (&self.media.preview_loader, c.kind) {
            (Some(l), MediaKind::Raw) => Some((c.path.clone(), l.clone(), edge)),
            _ => None,
        };
        let minimum_embedded_edge = (c.preview_only.is_none() && p.preview_only.is_none()).then_some(render_edge);
        Some(crate::media::QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded,
            embedded_cache: None,
            embedded_on_disk: false,
            minimum_embedded_edge,
            small: Some(Box::new(small)),
            cache_only: None,
            tone_reference: None,
        })
    }

    /// Use the system clock for import/edit times (native hosts).
    pub fn with_system_clock(mut self) -> Self {
        self.clock = Box::new(system_clock);
        self
    }
}

#[cfg(test)]
mod tests;
