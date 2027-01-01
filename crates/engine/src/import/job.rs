use super::claims::{ImportClaim, ImportClaims, ImportLibrary};
use super::commit::{AsDng, How, Plan, Slot, Transfer, commit_prepared, name_family, presets_give_country_code, run_transfers, system_clock};
use super::files::{BrowsedFile, Seen, browsed_files_changed, expand_report_knowing, probe_all, reusable_probes, sidecars_of};
#[cfg(not(target_arch = "wasm32"))]
use super::leftovers::Leftover;
use super::paths::{CatalogPaths, LinkFolders, LinkTargets};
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
    /// Library files, earlier imports in this job and, when known, selected files from later batches.
    pub(crate) stem_rivals: crate::sidecar::StemRivals,
    /// path → (photo, a Local browse record?)
    pub(super) by_path: HashMap<String, (PhotoId, bool, Option<String>)>,
    /// The catalog's original paths, including missing and deleted originals, at the start of this job.
    catalog_paths: std::sync::Arc<CatalogPaths>,
    /// The paths placed or added by earlier files of this job.
    stored_paths: CatalogPaths,
    /// Incoming paths allowed to replace their original catalog record on a Fresh import.
    fresh_paths: std::collections::HashSet<String>,
    links: Option<LinkFolders>,
    transfer_catalog: Option<(std::sync::Arc<()>, u64)>,
    /// path → the recorded size and format of a browsed (Local) file
    local_files: HashMap<String, (u64, String)>,
    /// content hash → the photo that has it (`None`: a file earlier in this import)
    pub(super) by_hash: HashMap<String, Option<PhotoId>>,
    /// The deleted photos a Restore import can bring back, with the path and content each had.
    /// Filled by [`ImportJob::look_up_library`], on the thread that prepares the files.
    restore_sources: HashMap<PhotoId, RestoreSource>,
    restore_index: Option<std::sync::Arc<RestorePaths>>,
    pub(super) probe: Option<crate::media::FileProbe>,
    /// Header-only Add still uses the full probe when checking a known deleted path or changed Local file.
    header_probe: Option<crate::media::FileProbe>,
    #[cfg(not(target_arch = "wasm32"))]
    unhashed: HashMap<u64, Vec<(PhotoId, String)>>,
    #[cfg(not(target_arch = "wasm32"))]
    hashed: HashMap<PhotoId, Option<OnDemandHash>>,
    file_bytes: Option<crate::merge::ByteReader>,
    /// The session's prepared-import claims, shared with the thread this job moves to.
    claims: ImportClaims,
    /// The library this job prepares into: it can differ from the session's current one by the time a batch comes back.
    /// Its folder is resolved with the first files, on the thread that prepares them.
    library_identity: ImportLibrary,
    /// Probes from a preceding scan (not read again). Taken back by the caller when the import ends.
    pub(crate) cache: HashMap<String, ProbeInfo>,
    pub(super) naming: crate::sidecar::SidecarNaming,
    /// How face regions that don't say how the photo was turned are read ([`crate::sidecar::XmpPrefs::region_frame`]).
    pub(super) region_frame: lightcraft_meta::RegionFrame,
    /// The `.xmp` names in the folders [`ImportJob::expand`] listed.
    pub(crate) listed: ListedFolders,
    /// List the folders of files named one by one before their sidecars are looked for: a Lightroom catalog names its
    /// photos so, thousands in a folder.
    pub(crate) list_folders: bool,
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
    /// Whether the counts below and [`ImportJob::read_total`] are known for the files being prepared.
    pub(crate) counted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The folders to list for their sidecars once the files were read ([`ImportJob::list_folders`]), and the ones listed.
    pub(crate) folder_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) folder_done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The files whose sidecars are looked for after that, and the ones looked up so far.
    pub(crate) sidecar_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) sidecar_done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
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
    pub(super) items: Vec<PreparedItem>,
    pub(super) restore_checks: HashMap<PhotoId, RestoreCheck>,
    pub(super) replacements: HashMap<String, RestoreCheck>,
    pub(super) held_paths: Option<Box<RestorePaths>>,
    pub(super) transfer_catalog: Option<Box<TransferCatalog>>,
    /// Deleted DNGs whose input raw is being converted again in this batch.
    pub(super) regenerate: HashMap<String, PhotoId>,
    /// Content read on demand for originals that had no recorded hash.
    pub(super) hashes: HashMap<PhotoId, OnDemandHash>,
    /// Paths this batch references, held until it commits or is dropped.
    pub(super) claims: Option<ImportClaim>,
    /// The library the batch was prepared in; its cleanup is only valid against that catalog.
    pub(super) library: Option<ImportLibrary>,
    /// Copy as DNG: the import defaults that decided which raws are converted. The commit gives the photos their import
    /// look from them, not from defaults changed since: a DNG can't hold an infrared look chosen after it was made.
    pub(super) start: Option<std::sync::Arc<super::defaults::StartDefaults>>,
    /// [`ImportOptions::temporary_sources`]: the files imported from are downloads the import removes itself.
    pub(super) temporary_sources: bool,
}

/// A hash read on the worker, bound to the file that supplied it.
#[derive(Debug, Clone)]
pub(super) struct OnDemandHash {
    pub(super) path: String,
    pub(super) hash: String,
    pub(super) stamp: RestoreStamp,
}

#[derive(Debug)]
pub(super) struct TransferCatalog {
    pub(super) library: std::sync::Arc<()>,
    pub(super) revision: u64,
    pub(super) paths: std::sync::Arc<CatalogPaths>,
    pub(super) links: Option<LinkFolders>,
    pub(super) in_place_checks: HashMap<String, RestoreCheck>,
}

/// A relink must not claim another photo's file, even under a different name. Resolve
/// identities once on the preparation thread, then check each replacement at commit.
#[derive(Debug, Default)]
pub(super) struct RestorePaths {
    /// The original job's index is shared across chunks. A commit adds only
    /// paths acquired after the import started.
    base: Option<std::sync::Arc<RestorePaths>>,
    checked_links: bool,
    directories: HashMap<PathBuf, Option<std::time::SystemTime>>,
    links: Vec<String>,
    paths: std::collections::HashSet<String>,
    identities: std::collections::HashSet<RestoreIdentity>,
}

#[derive(Debug, Hash, Eq, PartialEq)]
enum RestoreIdentity {
    #[cfg(unix)]
    Inode(u64, u64),
    #[cfg(windows)]
    FileId(u64, [u8; 16]),
    #[cfg(not(unix))]
    Resolved(String),
}

impl RestoreIdentity {
    fn of(path: &str) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(path).ok()?;
            Some(Self::Inode(meta.dev(), meta.ino()))
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            if let Ok(file) = crate::read_file::open_for_read(path)
                && let Some((volume, id)) = lightcraft_catalog::safe_file::open_file_id(&file)
            {
                return Some(Self::FileId(volume, id));
            }
            Some(Self::Resolved(std::fs::canonicalize(path).ok()?.to_string_lossy().to_lowercase()))
        }
    }
}

impl RestorePaths {
    fn changed_at(dir: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(dir).ok()?.modified().ok()
    }

    fn add(&mut self, path: String) {
        if let Some(dir) = Path::new(&path).parent() {
            self.directories.entry(dir.to_owned()).or_insert_with(|| Self::changed_at(dir));
        }
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            self.links.push(path.clone());
        }
        self.identities.extend(RestoreIdentity::of(&path));
        self.paths.insert(path);
    }

    // A name replaced by a symlink can point to a single-link candidate.
    // Recheck the affected directories on the cancellable worker, once per
    // chunk. Leave the shared index untouched while older chunks use it.
    fn for_batch(base: std::sync::Arc<Self>) -> Self {
        let changed: std::collections::HashSet<_> = base
            .directories
            .iter()
            .filter(|(dir, stamp)| stamp.is_none() || Self::changed_at(dir) != **stamp)
            .map(|(dir, _)| dir.as_path())
            .collect();
        let mut batch = Self::default();
        if !changed.is_empty() {
            batch.identities.extend(
                base.paths
                    .iter()
                    .filter(|path| Path::new(path).parent().is_some_and(|p| changed.contains(p)))
                    .filter_map(|path| RestoreIdentity::of(path)),
            );
        }
        // A link in another directory can change without disturbing this
        // directory's timestamp. Always refresh names that were themselves links.
        batch.identities.extend(base.links.iter().filter_map(|path| RestoreIdentity::of(path)));
        batch.base = Some(base);
        batch
    }

    /// The catalog owner may have added paths after the worker took its snapshot.
    pub(super) fn include_changes(&mut self, s: &Session) {
        for photo in s.catalog.photos() {
            if let Source::File { path } = &photo.source
                && !self.paths.contains(path)
                && !self.base.as_ref().is_some_and(|base| base.paths.contains(path))
            {
                self.add(path.clone());
            }
        }
    }

    pub(super) fn contains(&mut self, path: &str) -> bool {
        if self.paths.contains(path) || self.base.as_ref().is_some_and(|base| base.paths.contains(path)) {
            return true;
        }
        let Some(id) = RestoreIdentity::of(path) else { return true };
        if self.identities.contains(&id) || self.base.as_ref().is_some_and(|base| base.identities.contains(&id)) {
            return true;
        }
        // A known name can have become a hard link to this replacement since
        // preparation. Only a multiply linked candidate needs this extra pass.
        if !self.checked_links && lightcraft_catalog::safe_file::has_multiple_links(Path::new(path)) {
            self.checked_links = true;
            let known = self.base.iter().flat_map(|base| &base.paths).chain(&self.paths);
            self.identities.extend(known.filter_map(|name| RestoreIdentity::of(name)));
        }
        self.identities.contains(&id)
    }
}

#[derive(Debug, Clone)]
struct RestoreSource {
    path: String,
    hash: String,
    format: String,
}

impl RestoreSource {
    fn regenerate_dng(&self, input: &str, hash: &str, cancel: &std::sync::atomic::AtomicBool) -> Result<(bool, Option<RestoreCheck>), RestoreError> {
        // A modern record knows both hashes. Match its verified conversion by output.
        if self.hash != hash {
            let (path, expected) = (self.path.clone(), self.hash.clone());
            return cancellable_restore(cancel, move || {
                let check = check_file(path, expected);
                // Keep a fallback output ready in case the old path changes before commit.
                (true, Some(check))
            });
        }
        // A legacy record stores just the raw hash. If the original is present, compare
        // its sensor data with a fresh conversion before repairing it in place.
        let (original, input) = (self.path.clone(), input.to_owned());
        cancellable_restore(cancel, move || {
            (std::fs::metadata(original).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) && !is_dng_file(&input), None)
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RestoreCheck {
    pub(super) path: String,
    pub(super) hash: String,
    pub(super) stamp: Option<RestoreStamp>,
    content_matches: Option<bool>,
    pub(super) legacy_dng: Option<Box<ProbeInfo>>,
    pub(super) is_dng: bool,
    // Windows does not expose the file change time through stable Rust. Hold the original
    // open without write or delete sharing from verification through catalog reconciliation.
    #[cfg(windows)]
    _read_guard: Option<std::sync::Arc<std::fs::File>>,
}

impl RestoreCheck {
    /// Reuse a definite worker verdict while it still describes this source.
    pub(super) fn content_matches(&self, path: &str, hash: &str, stamp: RestoreStamp) -> Option<bool> {
        self.content_matches.filter(|_| self.path == path && self.hash == hash && self.stamp == Some(stamp))
    }

    pub(super) fn in_place_matches(&self, path: &str, hash: &str) -> bool {
        let Some(stamp) = restore_stamp(path) else { return false };
        #[cfg(not(windows))]
        {
            self.content_matches(path, hash, stamp) == Some(true)
        }
        #[cfg(windows)]
        {
            self.content_matches(path, hash, stamp) == Some(true)
                && self._read_guard.as_deref().and_then(lightcraft_catalog::safe_file::open_file_id).is_none_or(|id| {
                    crate::read_file::open_regular(path).is_ok_and(|file| lightcraft_catalog::safe_file::open_file_id(&file) == Some(id))
                })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RestoreStamp {
    pub(crate) len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(unix)]
    born: Option<std::time::SystemTime>,
    #[cfg(windows)]
    created: u64,
}

impl RestoreStamp {
    pub(crate) fn from_metadata(meta: std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        if meta.ino() == 0 {
            return None;
        }
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(unix)]
            born: meta.created().ok(),
            #[cfg(windows)]
            created: meta.creation_time(),
        })
    }
}

pub(crate) fn restore_stamp(path: &str) -> Option<RestoreStamp> {
    RestoreStamp::from_metadata(std::fs::metadata(path).ok()?)
}

/// Identity from the transfer's own file handle, so another file at its destination is never
/// considered a redundant copy just because the path or bytes match.
#[derive(Debug)]
pub(crate) struct CopyOutput {
    stamp: Option<RestoreStamp>,
    #[cfg(any(unix, windows))]
    verified_hash: Option<String>,
    #[cfg(windows)]
    guard: Option<std::fs::File>,
}

impl CopyOutput {
    pub(crate) fn new(file: std::fs::File, expected: Option<&str>, path: &str) -> Self {
        #[cfg(not(windows))]
        let _ = path;
        #[cfg(windows)]
        let identity = lightcraft_catalog::safe_file::open_file_id(&file);
        #[cfg(windows)]
        let guard = {
            use std::os::windows::fs::OpenOptionsExt;
            // Last-write time settles when the writer closes. Deny writes, check identity
            // during the worker's readback and through the catalog decision.
            drop(file);
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 4) // FILE_SHARE_READ | FILE_SHARE_DELETE
                .open(path)
                .ok()
                .filter(|f| identity.is_some() && lightcraft_catalog::safe_file::open_file_id(f) == identity)
        };
        #[cfg(windows)]
        let stamp = guard.as_ref().and_then(|f| f.metadata().ok()).and_then(RestoreStamp::from_metadata);
        #[cfg(windows)]
        let verified_hash =
            expected.filter(|h| guard.as_ref().zip(stamp).is_some_and(|(file, stamp)| verified_bytes(file, stamp, h))).map(str::to_owned);
        #[cfg(windows)]
        let stamp = stamp.filter(|_| expected.is_none() || verified_hash.is_some());
        #[cfg(not(windows))]
        let stamp = file.metadata().ok().and_then(RestoreStamp::from_metadata);
        // Publishing an output can change its ctime. Bind the stamp available after publication
        // to the verified bytes on the worker, before the catalog thread sees the DNG.
        #[cfg(unix)]
        let verified_hash = {
            use std::io::Seek;
            let mut file = &file;
            expected.filter(|hash| stamp.is_some_and(|stamp| file.rewind().is_ok() && verified_bytes(file, stamp, hash))).map(str::to_owned)
        };
        #[cfg(unix)]
        let stamp = stamp.filter(|_| expected.is_none() || verified_hash.is_some());
        #[cfg(not(any(unix, windows)))]
        let _ = expected;
        Self {
            stamp,
            #[cfg(any(unix, windows))]
            verified_hash,
            #[cfg(windows)]
            guard,
        }
    }

    /// Claim the directory entry before unlinking it. A replacement that raced the original
    /// check is restored without overwriting a later arrival, or reported at its recovery path.
    pub(super) fn remove(self, path: &str, expected: Option<&str>, still_unused: impl Fn() -> bool) -> std::io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::{fs, io};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let source = Path::new(path);
        // Keep only the stamp between preparation and commit, even for a whole card in
        // one batch. Pin the inode again for this one removal, including the rename.
        #[cfg(unix)]
        let guard = lightcraft_catalog::safe_file::open_regular(source, fs::OpenOptions::new().read(true))?
            .ok_or_else(|| io::Error::other("the copy disappeared before cleanup"))?;
        if !self.is_current(path, expected) || !still_unused() {
            return Err(io::Error::other("the copy changed before cleanup"));
        }
        // Reading a matching file after a metadata change is fine. Removing it needs
        // stronger evidence: the reopened handle itself must carry the original stamp.
        #[cfg(unix)]
        if RestoreStamp::from_metadata(guard.metadata()?) != self.stamp || !lightcraft_catalog::safe_file::names_handle(source, &guard) {
            return Err(io::Error::other("the copy changed before cleanup"));
        }
        let parent = source.parent().ok_or_else(|| io::Error::other("missing parent directory"))?;
        let dir = parent.join(format!(".lc-clean-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
        builder.create(&dir)?;
        let claimed = dir.join("copy");
        let result = fs::rename(source, &claimed).and_then(|_| {
            #[cfg(unix)]
            let ours = lightcraft_catalog::safe_file::names_handle(&claimed, &guard)
                && expected.is_some_and(|hash| {
                    guard.metadata().ok().and_then(RestoreStamp::from_metadata).is_some_and(|stamp| verified_bytes(&guard, stamp, hash))
                })
                && lightcraft_catalog::safe_file::names_handle(&claimed, &guard);
            #[cfg(windows)]
            let ours = self.guard.as_ref().is_some_and(|file| lightcraft_catalog::safe_file::names_handle(&claimed, file));
            #[cfg(not(any(unix, windows)))]
            let ours = false;
            if ours && still_unused() && fs::remove_file(&claimed).is_ok() {
                return Ok(());
            }
            if fs::hard_link(&claimed, source).is_ok() && fs::remove_file(&claimed).is_ok() {
                Err(io::Error::other("cleanup skipped, the file was kept"))
            } else {
                Err(io::Error::other(format!("cleanup skipped, file kept at {}", claimed.display())))
            }
        });
        drop(self);
        let _ = fs::remove_dir(dir);
        result
    }

    pub(crate) fn is_current(&self, path: &str, expected: Option<&str>) -> bool {
        // In particular, a symlink to the file we wrote is not an output that we own.
        let Some(stamp) = copy_path_stamp(path) else { return false };
        #[cfg(unix)]
        {
            let unchanged = Some(stamp) == self.stamp;
            // A change time moved by a chmod, an extended attribute or a sync tool makes no other file:
            // the same inode is still ours when its bytes are the verified ones.
            let same_file =
                self.stamp.is_some_and(|old| (old.identity.0, old.identity.1, old.born) == (stamp.identity.0, stamp.identity.1, stamp.born));
            match expected {
                None => unchanged,
                Some(hash) => {
                    same_file
                        && ((unchanged && self.verified_hash.as_deref() == Some(hash))
                            || crate::read_file::open_for_read(path)
                                .is_ok_and(|file| verified_bytes(&file, stamp, hash) && copy_path_stamp(path) == Some(stamp)))
                }
            }
        }
        #[cfg(windows)]
        {
            let Some(mut file) = self.guard.as_ref() else { return false };
            self.stamp == Some(stamp)
                && expected.is_none_or(|hash| {
                    use std::io::Seek;
                    self.verified_hash
                        .as_deref()
                        .map_or_else(|| file.rewind().is_ok() && verified_bytes(file, stamp, hash), |verified| verified == hash)
                })
                && lightcraft_catalog::safe_file::names_handle(Path::new(path), file)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (self.stamp, stamp, expected);
            false
        }
    }
}

pub(crate) fn copy_path_stamp(path: &str) -> Option<RestoreStamp> {
    std::fs::symlink_metadata(path).ok().and_then(RestoreStamp::from_metadata)
}

#[cfg(any(unix, windows))]
fn verified_bytes(file: &std::fs::File, stamp: RestoreStamp, hash: &str) -> bool {
    use std::io::Read;
    let file_stamp = || file.metadata().ok().and_then(RestoreStamp::from_metadata);
    file_stamp() == Some(stamp) && crate::cmd::missing::hash_reader(file.take(stamp.len)).as_deref() == Some(hash) && file_stamp() == Some(stamp)
}

#[derive(Debug)]
pub(super) enum RestoreTarget {
    Decide { format: Option<String> },
    Keep,
    Relink(Option<CopyOutput>),
}

impl Prepared {
    /// Add the files of a later batch to this one, to commit them together. For the browser build's frames (and tests)
    /// only: the Restore checks and DNG regenerations of `other` are not carried over. They do nothing in a browser
    /// library, which adds files where they are; elsewhere each batch is committed on its own.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn absorb(&mut self, other: Prepared) {
        self.items.extend(other.items);
        self.scanned += other.scanned;
        self.cut_short |= other.cut_short;
        self.skipped.unreadable += other.skipped.unreadable;
        self.skipped.unsupported += other.skipped.unsupported;
    }
}

#[derive(Debug)]
pub(super) enum PreparedItem {
    /// A Local (browsed) record imported for real; with what its file is now when the file was replaced since it was
    /// browsed (the record is brought up to date).
    Promote(PhotoId, Option<Box<ProbeInfo>>),
    /// A deleted DNG at its old path with a different hash. A matching input raw can prove that
    /// the record old versions wrote (with the raw's hash) actually belongs to this DNG.
    UnverifiedDngPath {
        id: PhotoId,
        path: String,
        hash: Option<String>,
    },
    Duplicate {
        path: String,
        existing: Option<PhotoId>,
        reason: &'static str,
        hash: Option<String>,
        restore: RestoreTarget,
        /// What the file itself says, when it was read ([`Duplicate::file`]).
        file: Option<Box<FileFacts>>,
    },
    Failed(String, String),
    /// The file was readable but the destination could not accept it.
    TransferFailed(String, String),
    /// A file a Cancel stopped before its Auto white balance or scan was read: what the import wrote for it is removed,
    /// and it is neither imported nor reported as a failure (the file is as good as it was). Holds what of it stays on disk.
    Cancelled(Vec<Kept>),
    Kept(Kept),
    Ready(Box<ReadyFile>),
}

#[derive(Debug)]
pub(super) struct ReadyFile {
    pub(super) path: String,
    pub(super) stored: String,
    pub(super) info: ProbeInfo,
    /// Copy as DNG keeps the input identity for later duplicate lookups. In
    /// Fresh mode it also picks the trashed photos of the input raw that the import replaces.
    pub(super) input_hash: Option<String>,
    pub(super) copy: Option<CopyOutput>,
    pub(super) generated_dng: bool,
    /// Copy as DNG: the copied raw that stays beside the DNG, with why (the report keeps it).
    pub(super) raw_left: Option<Kept>,
    /// Copy as DNG: why the photo is the copied raw instead (the report says so).
    pub(super) not_converted: Option<String>,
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
    /// The paths this import put on disk for the photo: a Move's placed copy and its created sidecars, a Copy's photo and
    /// the backup copies made.
    fn on_disk_paths(&self) -> impl Iterator<Item = &std::path::Path> {
        let placed = self.placed.iter().flat_map(|pl| {
            let sidecars = pl.sidecars.iter().filter(|sc| sc.created).map(|sc| sc.dst.as_path());
            sidecars.chain([pl.dst.as_path()])
        });
        placed.chain(self.written.iter().map(|w| w.path.as_path()))
    }

    /// The files this import put on disk for the photo, with their identities as written.
    #[cfg(not(target_arch = "wasm32"))]
    fn on_disk(&self, temporary: bool) -> impl Iterator<Item = Leftover> {
        let placed = self.placed.iter().flat_map(|pl| {
            let sidecars = pl.sidecars.iter().filter(|sc| sc.created).map(|sc| (&sc.src, &sc.dst, &sc.made));
            sidecars.chain([(&pl.src, &pl.dst, &pl.made)])
        });
        let placed =
            placed.filter_map(move |(src, dst, made)| Some(Leftover::Placed { src: src.clone(), dst: dst.clone(), made: made.clone()?, temporary }));
        placed.chain(self.written.iter().map(move |w| Leftover::Written(w.clone().with_temporary_original(temporary))))
    }

    /// Remove what this import put on disk for the file, each only while it is still the file this import wrote: a
    /// Move's placed copy, a Copy's photo, the backup copies made. When the file imported from is gone or holds something
    /// else by now, what the import wrote may be all that is left of the photo: it stays. Returns the files that stay.
    pub(super) fn undo_disk(&self) -> Vec<std::path::PathBuf> {
        let mut left = self.placed.as_ref().map(crate::import_move::rollback).unwrap_or_default();
        left.extend(crate::import_move::remove_written(&self.written));
        left
    }
}

/// Take the ready file at `items[i]` out of a batch that a Cancel cut short: what the import wrote for it is removed, and so
/// is the note right before it of what a Move does with the file. What can't be removed is reported. The other items keep
/// their places. The file's content hashes are added to `gone`, for [`cancel_copies`].
pub(super) fn cancel_file(items: &mut [PreparedItem], i: usize, gone: &mut std::collections::HashSet<String>) -> Option<Box<ReadyFile>> {
    let PreparedItem::Ready(r) = std::mem::replace(items.get_mut(i)?, PreparedItem::Cancelled(Vec::new())) else { return None };
    let mut r = r;
    let left = r.undo_disk().into_iter().map(|p| Kept {
        path: p.to_string_lossy().to_string(),
        reason: "the import was cancelled, but this file or its original changed since, or its original is gone or could not be read: it stays"
            .into(),
    });
    let left: Vec<Kept> = left.chain(r.raw_left.take()).collect();
    if let Some(slot) = items.get_mut(i) {
        *slot = PreparedItem::Cancelled(left);
    }
    if let Some(note) = i.checked_sub(1).and_then(|j| items.get_mut(j))
        && matches!(note, PreparedItem::Kept(k) if k.path == r.path)
    {
        *note = PreparedItem::Cancelled(Vec::new());
    }
    gone.extend(r.info.content_hash.iter().chain(&r.input_hash).cloned());
    Some(r)
}

/// A file skipped as a copy of an earlier one of the batch that a Cancel then took out (`gone`: the content of those,
/// from [`cancel_file`]) matches no photo: like that one, it is neither imported nor reported.
pub(super) fn cancel_copies(items: &mut [PreparedItem], gone: &std::collections::HashSet<String>) {
    for item in items {
        if matches!(item, PreparedItem::Duplicate { existing: None, hash: Some(h), .. } if gone.contains(h)) {
            *item = PreparedItem::Cancelled(Vec::new());
        }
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
                let _ = crate::import_move::rollback(pl);
            }
        }
    }

    /// What the batch wrote at the destination.
    #[cfg(test)]
    pub(crate) fn readied_copies(&self) -> impl Iterator<Item = &Path> {
        self.items.iter().filter_map(|it| if let PreparedItem::Ready(r) = it { Some(r) } else { None }).flat_map(|r| r.on_disk_paths())
    }

    /// The files readied to be added, and what their probes found.
    pub(crate) fn readied(&self) -> impl Iterator<Item = (&str, &ProbeInfo)> {
        self.items.iter().filter_map(|it| match it {
            PreparedItem::Ready(r) => Some((r.path.as_str(), &r.info)),
            _ => None,
        })
    }

    /// Remember every path this batch may leave a catalog record pointing at, so another import's abandoned-batch
    /// cleanup cannot remove it before this batch commits.
    fn claim_outputs(&self) {
        let Some(claim) = &self.claims else { return };
        for item in &self.items {
            let PreparedItem::Ready(r) = item else { continue };
            claim.add(Path::new(&r.stored));
            for path in r.on_disk_paths() {
                claim.add(path);
            }
        }
    }

    /// Undo everything this batch wrote for an import that will never reach the catalog, each file only while it is
    /// still the one written. A file another import has cataloged or prepared since is left alone: it is that import's
    /// photo now, or will be when its batch commits. If the library has been switched, the removals wait until the
    /// original library is open again. The files are read and removed as the session polls.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn discard_uncommitted(&self, s: &mut Session) {
        let library = self.library.clone().unwrap_or_else(|| ImportLibrary::unresolved(s));
        let ready = self.items.iter().filter_map(|it| if let PreparedItem::Ready(r) = it { Some(r) } else { None });
        let files = ready.flat_map(|r| r.on_disk(self.temporary_sources));
        s.import_leftovers.add(&library, self.claims.as_ref().map(|c| c.owner), files);
    }

    /// A duplicate can be permanently deleted between preparation and commit. Reporting it as a duplicate would then
    /// drop the only copy of a temporary download, so those files are prepared again against the catalog as it is now.
    pub(crate) fn reprepare_vanished_duplicates(&mut self, s: &mut Session, opts: &ImportOptions) -> crate::Result<()> {
        let gone =
            |s: &Session, it: &PreparedItem| matches!(it, PreparedItem::Duplicate { existing: Some(id), .. } if s.catalog.photo(*id).is_none());
        let paths: Vec<String> = self
            .items
            .iter()
            .filter(|it| gone(s, it))
            .filter_map(|it| if let PreparedItem::Duplicate { path, .. } = it { Some(path.clone()) } else { None })
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        // the job first: a failure here leaves these items in the batch, to be reported with the rest
        let mut job = ImportJob::new(s, opts.clone())?;
        self.items.retain(|it| !gone(s, it));
        let fresh = job.prepare_files(paths, &std::sync::atomic::AtomicBool::new(false));
        s.import_probes.extend(std::mem::take(&mut job.cache));
        self.items.extend(fresh.items);
        self.restore_checks.extend(fresh.restore_checks);
        self.replacements.extend(fresh.replacements);
        self.regenerate.extend(fresh.regenerate);
        self.hashes.extend(fresh.hashes);
        // (an index built for only one of the two halves does not cover the other: the commit makes its own)
        self.held_paths = None;
        self.claim_outputs();
        Ok(())
    }

    /// Entries in the batch (after expanding folders).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Entries that could not be read or transferred: they fail whatever the library does with the rest.
    pub fn unreadable(&self) -> usize {
        self.items.iter().filter(|item| matches!(item, PreparedItem::Failed(..) | PreparedItem::TransferFailed(..))).count()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Recheck Add-only entries against the owner catalog immediately before commit.
    /// Preparation may have run while another import added the same path or content.
    pub fn revalidate_add(&mut self, s: &Session) {
        let mut paths = HashMap::new();
        let mut hashes = HashMap::new();
        for photo in s.catalog.photos() {
            if let Source::File { path } = &photo.source {
                paths.insert(normalize_import_path(path), photo.id);
            }
            if let Some(hash) = &photo.content_hash {
                hashes.insert(hash.clone(), photo.id);
            }
        }
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            let PreparedItem::Ready(ready) = item else {
                items.push(item);
                continue;
            };
            let ReadyFile {
                path,
                stored,
                info,
                input_hash,
                copy,
                generated_dng,
                raw_left,
                not_converted,
                sidecar,
                placed,
                backup,
                written,
                auto_read,
                scan,
            } = *ready;
            let existing_path = paths.get(&normalize_import_path(&stored)).copied().or_else(|| paths.get(&normalize_import_path(&path)).copied());
            let existing_hash = info.content_hash.iter().chain(&input_hash).find_map(|hash| hashes.get(hash).copied());
            if let Some(existing) = existing_path.or(existing_hash) {
                if let Some(placed) = &placed {
                    let _ = crate::import_move::rollback(placed);
                }
                items.push(PreparedItem::Duplicate {
                    path,
                    existing: Some(existing),
                    reason: if existing_path.is_some() { "path" } else { "content" },
                    hash: info.content_hash,
                    restore: RestoreTarget::Decide { format: Some(info.format) },
                    file: Some(Box::new(FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                        camera_detail: info.camera_detail,
                    })),
                });
            } else {
                items.push(PreparedItem::Ready(Box::new(ReadyFile {
                    path,
                    stored,
                    info,
                    input_hash,
                    copy,
                    generated_dng,
                    raw_left,
                    not_converted,
                    sidecar,
                    placed,
                    backup,
                    written,
                    auto_read,
                    scan,
                })));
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
    // so `<root>/../bk` beside the destination is no overlap; and by filesystem identity, so a second
    // mount of the destination with the same device and inode (or file ID) counts too; a mount of a
    // folder inside the destination, or one reporting other numbers, is not detected)
    crate::import_move::folders_overlap(backup, root)
        .then(|| format!("the backup folder {} must be outside the destination {} and not contain it", backup.display(), root.display()))
}

impl ImportMode {
    /// Only a library on disk has an Originals folder. Browser libraries
    /// already keep every added file in their own storage.
    pub(crate) fn for_library(self, s: &Session) -> Self {
        if s.library.as_ref().is_some_and(|l| !l.on_disk) { Self::Add } else { self }
    }
}

/// Why `opts.backup` can't be this import's backup folder in `s`, if it can't ([`backup_folder_error`]
/// with the mode and destination the import will use). `None` without a backup folder.
pub fn backup_refusal(s: &Session, opts: &ImportOptions) -> Option<String> {
    let backup = opts.backup.as_deref().map(str::trim).filter(|b| !b.is_empty())?;
    let transfer = matches!(opts.mode, ImportMode::Copy | ImportMode::Move);
    let mode = opts.mode.for_library(s);
    let root = opts
        .destination
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Originals")));
    backup_folder_error(mode, transfer, root.as_deref(), Path::new(backup))
}

pub(super) fn normalize_import_path(path: &str) -> String {
    if cfg!(windows) { path.replace('\\', "/").to_lowercase() } else { path.to_owned() }
}

fn is_dng_file(path: &str) -> bool {
    crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES)
        .is_ok_and(|bytes| lightcraft_raw::probe(&bytes) == Some(lightcraft_raw::RawFormat::Dng))
}

pub(crate) fn check_dng_redo(path: String, hash: String, image: &crate::cmd::convert::DngImage) -> Option<(RestoreStamp, RestoreCheck, String)> {
    let before = copy_path_stamp(&path)?;
    let checked = check_file(path, hash);
    if checked.stamp != Some(before) {
        return None;
    }
    let actual = if checked.content_matches? {
        checked.hash.clone()
    } else {
        // Only conversion history can accept a metadata edit. Restore still requires
        // the recorded file bytes even if the replacement develops identically.
        let bytes = crate::read_file::read_regular(&checked.path, crate::read_file::MAX_MEDIA_BYTES).ok()?;
        let raw = lightcraft_raw::decode(&bytes).ok()?;
        if raw.format != lightcraft_raw::RawFormat::Dng || crate::cmd::convert::DngImage::of(&raw) != *image {
            return None;
        }
        lightcraft_preview::hash_bytes(&bytes).to_string()
    };
    (copy_path_stamp(&checked.path) == Some(before)).then_some((before, checked, actual))
}

fn check_file(path: String, hash: String) -> RestoreCheck {
    #[cfg(windows)]
    let read_guard = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).ok()
    };
    let stamp = restore_stamp(&path);
    #[cfg(windows)]
    let stamp = stamp.filter(|_| read_guard.is_some());
    let content_matches = stamp.and_then(|_| crate::cmd::missing::file_hash(&path)).map(|actual| actual == hash);
    let stamp = stamp.filter(|stamp| content_matches.is_some() && restore_stamp(&path) == Some(*stamp));
    RestoreCheck {
        path,
        hash,
        stamp,
        content_matches,
        legacy_dng: None,
        is_dng: false,
        #[cfg(windows)]
        _read_guard: read_guard.map(std::sync::Arc::new),
    }
}

#[cfg(not(windows))]
fn check_in_place_file(path: String, hash: String) -> RestoreCheck {
    check_file(path, hash)
}

#[cfg(windows)]
fn check_in_place_file(path: String, hash: String) -> RestoreCheck {
    use std::os::windows::fs::OpenOptionsExt;
    // Deny writes until commit. With a stable identity we can allow a file to be moved or
    // replaced and recognize that the path no longer reaches the verified handle.
    let guard = std::fs::OpenOptions::new().read(true).share_mode(1 | 4).open(&path).ok();
    if guard.as_ref().and_then(lightcraft_catalog::safe_file::open_file_id).is_none() {
        drop(guard);
        return check_file(path, hash);
    }
    let stamp = guard.as_ref().and_then(|file| file.metadata().ok()).and_then(RestoreStamp::from_metadata);
    let content_matches = guard.as_ref().zip(stamp).map(|(file, stamp)| verified_bytes(file, stamp, &hash));
    RestoreCheck { path, hash, stamp, content_matches, legacy_dng: None, is_dng: false, _read_guard: guard.map(std::sync::Arc::new) }
}

/// Decode for a key derived from an earlier probe only while the file still matches.
/// Keep the same read guard as Restore on Windows and check the stamp after the decoder returns.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn with_verified_source<T>(path: &str, hash: &str, read: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    with_verified_source_or(path, hash, None, read)
}

/// [`with_verified_source`], failing with `differs` (when given) for a readable file whose content is not `hash`: that
/// does not pass by trying again, unlike a file that is unavailable or changing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn with_verified_source_or<T>(
    path: &str,
    hash: &str,
    differs: Option<&str>,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let check = check_file(path.to_owned(), hash.to_owned());
    let changed = || "original changed or became unavailable after probing; try again".to_string();
    if let (Some(differs), Some(false), Some(_)) = (differs, check.content_matches, check.stamp) {
        return Err(differs.to_owned());
    }
    let stamp = check.stamp.filter(|_| check.content_matches == Some(true)).ok_or_else(changed)?;
    let value = read()?;
    if restore_stamp(path) != Some(stamp) {
        return Err(changed());
    }
    Ok(value)
}

type RestoreResult = (RestoreCheck, Option<RestoreCheck>);

fn verify_restore(
    source: RestoreSource,
    incoming: Option<(String, String)>,
    previous: Option<RestoreCheck>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<RestoreResult, RestoreError> {
    let work = move || {
        let RestoreSource { path, hash, format } = source;
        let mut original =
            previous.filter(|c| c.stamp.is_some() && c.stamp == restore_stamp(&path)).unwrap_or_else(|| check_file(path.clone(), hash.clone()));
        let mut replacement = None;
        if original.content_matches != Some(true)
            && let Some((input, input_format)) = incoming
        {
            let mut candidate = check_file(input.clone(), hash.clone());
            if format.eq_ignore_ascii_case("DNG")
                && !input_format.is_empty()
                && !input_format.eq_ignore_ascii_case("DNG")
                && candidate.content_matches == Some(true)
                && !cfg!(target_arch = "wasm32")
            {
                candidate.is_dng = is_dng_file(&input);
                if !candidate.is_dng && original.legacy_dng.is_none() && original.stamp.is_some() {
                    original.legacy_dng = probe_legacy_dng(&path, &input, &hash).filter(|_| original.stamp == restore_stamp(&path)).map(Box::new);
                }
            }
            replacement = Some(candidate);
        }
        (original, replacement)
    };
    cancellable_restore(cancel, work)
}

enum RestoreError {
    Cancelled,
    Failed(String),
}

/// A blocked share must not hold the import open after Cancel. The verification thread
/// owns only read-only inputs. Dropping its receiver discards any late result.
fn cancellable_restore<T: Send + 'static>(
    cancel: &std::sync::atomic::AtomicBool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, RestoreError> {
    use std::sync::atomic::Ordering::Relaxed;
    if cancel.load(Relaxed) {
        return Err(RestoreError::Cancelled);
    }
    #[cfg(target_arch = "wasm32")]
    {
        Ok(work())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::mpsc::{RecvTimeoutError, sync_channel};
        let (tx, rx) = sync_channel(1);
        std::thread::Builder::new()
            .name("lc-restore-check".into())
            .spawn(move || {
                let _ = tx.send(work());
            })
            .map_err(|e| RestoreError::Failed(format!("could not start Restore verification: {e}")))?;
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(40)) {
                Ok(result) => return Ok(result),
                Err(_) if cancel.load(Relaxed) => return Err(RestoreError::Cancelled),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(RestoreError::Failed("Restore verification stopped unexpectedly".into())),
            }
        }
    }
}

/// Older Copy as DNG records kept the input hash. Repair the record only when the input still
/// has that hash and the DNG still contains the input's sensor samples.
fn probe_legacy_dng(path: &str, input: &str, hash: &str) -> Option<ProbeInfo> {
    use crate::read_file::{MAX_MEDIA_BYTES, read_regular};
    let input_len = std::fs::metadata(input).ok()?.len();
    let dng_len = std::fs::metadata(path).ok()?.len();
    let weight = usize::try_from(input_len.saturating_add(dng_len)).unwrap_or(usize::MAX).saturating_mul(6);
    let _permit = crate::memory::work_gate().acquire(weight);
    let bytes = read_regular(input, MAX_MEDIA_BYTES).ok()?;
    if lightcraft_preview::hash_bytes(&bytes).to_string() != hash {
        return None;
    }
    let source = lightcraft_raw::decode(&bytes).ok()?;
    let dng_bytes = read_regular(path, MAX_MEDIA_BYTES).ok()?;
    let reference = restore_reference(source, bytes, &dng_bytes)?;
    let dng = lightcraft_raw::decode(&dng_bytes).ok()?;
    if dng.format != lightcraft_raw::RawFormat::Dng || !crate::cmd::convert::same_dng_image(&reference, &dng) {
        return None;
    }
    drop((reference, dng));
    crate::files::probe_bytes(path, &dng_bytes).ok()
}

fn restore_reference(mut source: lightcraft_raw::RawImage, bytes: Vec<u8>, dng: &[u8]) -> Option<lightcraft_raw::RawImage> {
    // Older Copy as DNG fitted these already balanced samples without AnalogBalance.
    // The saved header only selects the converter. All tags and samples must still match its output.
    if lightcraft_raw::is_supported_downsized_sony_arw(source.format, source.cpp, source.metadata.model.as_deref(), source.wb_multipliers)
        && source.color.analog_balance.is_some()
        && lightcraft_raw::dng_lacks_analog_balance(dng)
    {
        source.color.analog_balance = None;
    }
    crate::camera_preview::with_starting_colour(&mut source, &bytes);
    drop(bytes);
    let reference = lightcraft_raw::write_dng(&source, &Default::default()).ok()?;
    drop(source);
    lightcraft_raw::decode(&reference).ok()
}

fn import_sidecar(
    path: &str,
    info: &mut ProbeInfo,
    found_sidecar: Option<std::path::PathBuf>,
    frame: lightcraft_meta::RegionFrame,
    skip_sidecar: bool,
) -> (Option<crate::sidecar::SidecarData>, bool) {
    let raw = info.kind == MediaKind::Raw;
    let target = crate::crs::Target::for_file(info.kind, &info.format, info.preview_only.is_some(), &info.meta.camera);
    info.reframe_regions(frame);
    let sidecar = if skip_sidecar {
        None
    } else {
        let mut embedded = info
            .xmp
            .as_deref()
            .and_then(|x| crate::sidecar::parse_sidecar_with(x, target, frame).inspect_err(|e| log::warn!("import {path}: embedded XMP: {e}")).ok());
        // Rendered files already have their embedded adjustments baked into the pixels.
        if !raw && let Some(sc) = &mut embedded {
            sc.develop = None;
            sc.upright = None;
            sc.warnings.clear();
        }
        let external = found_sidecar
            .and_then(|f| crate::sidecar::read_import_sidecar(&f))
            .and_then(|x| crate::sidecar::parse_sidecar_with(&x, target, frame).inspect_err(|e| log::warn!("import {path}: XMP: {e}")).ok());
        let mut sidecar = match (embedded, external) {
            (Some(mut embedded), Some(external)) => {
                embedded.override_with(external);
                Some(embedded)
            }
            (embedded, external) => embedded.or(external),
        };
        // the crop and Lightroom's saved Upright are on the stored image
        if let Some(sc) = &mut sidecar {
            sc.prepare_frame(info.stored_frame());
        }
        sidecar
    };
    if info.captured.is_none() {
        info.captured = sidecar.as_ref().and_then(|sc| sc.captured.clone());
    }
    let has_capture = info.captured.is_some();
    if !has_capture {
        info.captured = info.file_modified.clone();
    }
    (sidecar, has_capture)
}

/// A file of the batch whose content the library already has.
struct MatchedSource<'a> {
    path: &'a str,
    info: &'a ProbeInfo,
    /// A browsed file replaced since it was browsed.
    changed: bool,
}

/// Whether a copy or move with `opts` puts something in the library that an older format can't hold: a country code, or
/// what a DNG was converted from.
pub(crate) fn needs_newer_format(s: &Session, opts: &ImportOptions) -> bool {
    let mode = opts.mode.for_library(s);
    (matches!(mode, ImportMode::Copy | ImportMode::Move) && presets_give_country_code(s, opts)) || (mode == ImportMode::Copy && opts.convert_dng)
}

/// Whether [`ImportJob::new`] would first have to upgrade the library's format for a copy or move with `opts`.
pub(crate) fn needs_upgrade(s: &Session, opts: &ImportOptions) -> bool {
    let Some(journal) = s.library.as_ref().map(|l| l.journal()) else { return false };
    let mode = opts.mode.for_library(s);
    let code = matches!(mode, ImportMode::Copy | ImportMode::Move) && journal.needs_snapshot_for_country_code();
    (code && presets_give_country_code(s, opts)) || (mode == ImportMode::Copy && opts.convert_dng && journal.needs_snapshot_for_dng_origin())
}

impl ImportJob {
    /// Snapshot what an import with `opts` needs from the session. Takes the probes a preceding scan left
    /// ([`Session::import_probes`]). Reads no file to be imported; a copy or move whose metadata preset gives a
    /// country code, and a copy as DNG, upgrade a library in an older format first.
    pub fn new(s: &mut Session, opts: ImportOptions) -> crate::Result<Self> {
        // a recipe is checked before any file is read or placed, not when the photos are committed
        crate::cmd::check_recipe(&opts.recipe).map_err(|e| crate::cmd::bad("library.import", e))?;
        let mode = opts.mode.for_library(s);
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
        // refused before any file is copied or moved when the library can't be upgraded to hold a preset's country
        // code (an import that adds in place is checked when its photos are committed)
        if matches!(mode, ImportMode::Copy | ImportMode::Move) && presets_give_country_code(s, &opts) {
            s.prepare_country_code_save()?;
        }
        // (nor converted, when it can't hold where a DNG came from)
        if mode == ImportMode::Copy && opts.convert_dng {
            s.prepare_dng_save()?;
        }
        let fresh = opts.on_deleted == OnDeleted::Fresh;
        let auto_reader = super::auto_read::AutoReader::new(s, &opts);
        let scan_reader = super::negative_read::ScanReader::new(s, &opts);
        let header_probe = if opts.headers_only && mode == ImportMode::Add { s.media.header_probe.clone() } else { None };
        Ok(ImportJob {
            seq: Some(opts.rename_start.max(1)),
            opts,
            mode,
            lib_dir,
            copy_root,
            backup_root,
            library: Some((s.catalog.clone(), fresh)),
            stem_rivals: crate::sidecar::StemRivals::default(),
            by_path: HashMap::new(),
            catalog_paths: Default::default(),
            stored_paths: CatalogPaths::default(),
            fresh_paths: Default::default(),
            links: None,
            transfer_catalog: matches!(mode, ImportMode::Copy | ImportMode::Move).then(|| (s.library_identity.clone(), s.catalog.revision)),
            local_files: HashMap::new(),
            by_hash: HashMap::new(),
            restore_sources: HashMap::new(),
            restore_index: None,
            probe: s.media.file_probe.clone(),
            header_probe,
            #[cfg(not(target_arch = "wasm32"))]
            unhashed: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            hashed: HashMap::new(),
            file_bytes: s.media.file_bytes.clone(),
            claims: s.import_claims.clone(),
            library_identity: ImportLibrary::unresolved(s),
            cache: std::mem::take(&mut s.import_probes),
            naming: s.xmp.naming,
            region_frame: s.xmp.region_frame,
            listed: ListedFolders::default(),
            list_folders: false,
            now: (s.clock)(),
            total: Default::default(),
            done: Default::default(),
            read_total: Default::default(),
            read_done: Default::default(),
            counted: Default::default(),
            folder_total: Default::default(),
            folder_done: Default::default(),
            sidecar_total: Default::default(),
            sidecar_done: Default::default(),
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
        prepared.skipped = super::types::Skipped { unreadable: found.unreadable, unsupported: found.unsupported, inaccessible: found.inaccessible };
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
        let mut paths = CatalogPaths::default();
        for p in library.photos() {
            if self.transfer_catalog.is_some()
                && let Source::File { path } = &p.source
            {
                paths.add(path);
                if p.deleted && fresh {
                    self.fresh_paths.insert(path.clone());
                }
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
            let original = super::scan::library_original(&library, p);
            if let Source::File { path } = &p.source {
                if original.is_none_or(|o| o.source != p.source) {
                    self.by_path.insert(path.clone(), (p.id, p.local, p.content_hash.clone()));
                }
                if p.local {
                    self.local_files.insert(path.clone(), (p.file_size, p.format.clone()));
                }
                #[cfg(not(target_arch = "wasm32"))]
                if self.header_probe.is_none()
                    && !self.opts.local
                    && !p.local
                    && !p.deleted
                    && p.content_hash.is_none()
                    && p.file_size > 0
                    && p.copy_of.is_none()
                {
                    let candidates = self.unhashed.entry(p.file_size).or_default();
                    if candidates.len() <= MAX_UNHASHED_SAME_SIZE {
                        candidates.push((p.id, path.clone()));
                    }
                }
            }
            // (a copy that was only browsed in Local isn't in the library)
            if !p.local
                && let Some(h) = &p.content_hash
            {
                if let Some(raw) = p.imported_raw_hash()
                    && super::scan::conversion_named_instead(&library, p.id, self.by_hash.get(raw).copied().flatten())
                {
                    self.by_hash.insert(raw.to_owned(), Some(p.id));
                }
                // (a virtual copy counts as its original, which the library has)
                let owner = super::scan::content_owner(&library, p);
                if super::scan::named_instead(&library, owner, self.by_hash.get(h).copied().flatten()) {
                    self.by_hash.insert(h.clone(), Some(owner));
                }
                if p.deleted
                    && self.opts.on_deleted == OnDeleted::Restore
                    && let Source::File { path } = &p.source
                    && let Some(hash) = crate::cmd::missing::stored_hash(p)
                {
                    // (the file's own hash: a Duplicate's stored hash carries a `:dup<id>` suffix its file doesn't)
                    self.restore_sources.insert(p.id, RestoreSource { path: path.clone(), hash: hash.to_owned(), format: p.format.clone() });
                }
            }
        }
        // Restoring a deleted master updates its same-source virtual copies too, so it is named in the place of one.
        for master in self.restore_sources.keys() {
            if let Some(h) = library.photo(*master).and_then(|p| p.content_hash.as_ref())
                && let Some(Some(owner)) = self.by_hash.get_mut(h)
                && library.photo(*owner).is_some_and(|p| p.copy_of == Some(*master))
            {
                *owner = *master;
            }
        }
        // Review matches path components. A replacement of the same size
        // must be read again even if the caller used a spelling such as a/./b.
        if !trashed.is_empty() {
            self.cache.retain(|file, _| !trashed.contains(Path::new(file)));
        }
        self.catalog_paths = std::sync::Arc::new(paths);
        Some(library)
    }

    /// The batch's files the library already knows of, by path: a duplicate, a browsed file promoted (or a replaced
    /// one probed again, noted in `changed`), the others left in `todo` to be probed.
    fn sort_by_library(
        &mut self,
        files: Vec<String>,
        cancel: &std::sync::atomic::AtomicBool,
        out: &mut Prepared,
    ) -> (Vec<String>, HashMap<String, PhotoId>) {
        use std::sync::atomic::Ordering::Relaxed;
        let local = self.opts.local;
        let is_browsed = |f: &String| !local && matches!(self.by_path.get(f.as_str()), Some((_, true, _)));
        let browsed: Vec<(&str, u64)> =
            files.iter().filter(|f| is_browsed(f)).map(|f| (f.as_str(), self.local_files.get(f.as_str()).map_or(0, |(size, _)| *size))).collect();
        let mut looked_at = browsed_files_changed(&browsed, cancel).into_iter();
        let verdicts: Vec<Option<BrowsedFile>> = files.iter().map(|f| is_browsed(f).then(|| looked_at.next()).flatten()).collect();
        let mut todo = Vec::new();
        let mut changed = HashMap::new();
        let adding = self.opts.mode == ImportMode::Add && !local;
        for (f, verdict) in files.into_iter().zip(verdicts) {
            // a camera's staged file is not added in place (`library.import` refuses one named to it; this is
            // for those a folder holds): the system clears the temp folder
            if adding && !matches!(self.by_path.get(f.as_str()), Some((_, false, _))) && crate::camera_import::holds_staged(Path::new(&f)) {
                out.items.push(PreparedItem::Failed(f, crate::camera_import::ADD_REFUSED.into()));
                self.done.fetch_add(1, Relaxed);
                continue;
            }
            match self.by_path.get(f.as_str()).cloned() {
                // A known deleted path is only a candidate. Its bytes might belong to another photo now.
                Some((id, _, _)) if !local && self.restore_sources.contains_key(&id) => {
                    self.cache.remove(&f);
                    todo.push(f);
                }
                Some((id, true, hash)) if !local => match verdict {
                    // ✕ before its size was looked at: nothing is decided about it, so it isn't promoted
                    Some(BrowsedFile::Unchecked) => {}
                    Some(BrowsedFile::Changed | BrowsedFile::Unchanged) if self.opts.convert_dng => {
                        // Size alone cannot justify discarding a generated output.
                        self.cache.remove(&f);
                        changed.insert(f.clone(), id);
                        todo.push(f);
                    }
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
                    out.items.push(PreparedItem::Duplicate {
                        path: f,
                        existing: Some(id),
                        reason: "path",
                        hash: None,
                        restore: RestoreTarget::Decide { format: None },
                        file: None,
                    });
                    self.done.fetch_add(1, Relaxed);
                }
                None => todo.push(f),
            }
        }
        (todo, changed)
    }

    /// A browsed file this import brings into the library (its size unchanged): a duplicate of a library photo with
    /// the same content, or promoted (and from then on the library's).
    fn promote_browsed(&mut self, f: String, id: PhotoId, hash: Option<String>) -> PreparedItem {
        // a library photo with the same content comes first, and a file promoted earlier
        // (here or in a previous batch) counts as the library's from then on
        if let Some(h) = &hash {
            if let Some(existing) = self.by_hash.get(h) {
                let format = self.local_files.get(&f).map(|(_, format)| format.clone());
                return PreparedItem::Duplicate {
                    path: f,
                    existing: *existing,
                    reason: "content",
                    hash,
                    restore: RestoreTarget::Decide { format },
                    file: None,
                };
            }
            self.by_hash.insert(h.clone(), Some(id));
        }
        // a file that was only browsed (Local) joins the library when it is imported for real
        self.by_path.insert(f, (id, false, hash));
        PreparedItem::Promote(id, None)
    }

    fn can_transfer(&self, path: &str) -> bool {
        let path = Path::new(path);
        // a camera's staged file never stays in the temp folder (even under a home-folder destination)
        crate::camera_import::is_staged(path) || !self.copy_root.iter().chain(&self.lib_dir).any(|dir| crate::import_move::inside(path, dir))
    }

    /// Count the steps that follow the reading of `files`, before it starts, so that none is new when it ends. The
    /// folders to list are returned.
    fn count_sidecar_steps(&self, files: &[String], cancel: &std::sync::atomic::AtomicBool) -> Vec<PathBuf> {
        use std::sync::atomic::Ordering::Relaxed;
        let folders = if cfg!(not(target_arch = "wasm32")) && self.opts.headers_only && self.mode == ImportMode::Add {
            self.listed.folders_to_list(files, cancel)
        } else if self.list_folders {
            self.listed.unlisted(files)
        } else {
            Vec::new()
        };
        self.folder_total.fetch_add(folders.len(), Relaxed);
        self.sidecar_total.fetch_add(files.len(), Relaxed);
        // (`Release`: a poll that sees the flag sees the totals above, see `LightroomProgress::step`)
        self.counted.store(true, std::sync::atomic::Ordering::Release);
        folders
    }

    /// The sidecar of each of `files`, counted in [`ImportJob::sidecar_done`]; none is looked for beside those in `known`.
    pub(super) fn sidecars(
        &self,
        files: &[&str],
        known: &std::collections::HashSet<&str>,
        stems: &crate::sidecar::ImportStems,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Vec<Option<PathBuf>> {
        sidecars_of(files, cancel, |f| {
            let sidecar = if known.contains(f) { None } else { self.listed.find_for_import(stems, self.naming, f) };
            self.sidecar_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            sidecar
        })
    }

    /// Claim the inputs before any probing: another import's abandoned-batch cleanup may run while this worker is
    /// still reading, and an Add batch's catalog record points at its input.
    fn claim_inputs(&self, files: &[String]) -> ImportClaim {
        let claim = ImportClaim::new(self.claims.clone());
        for file in files {
            claim.add(Path::new(file));
        }
        claim
    }

    /// Whether `source`, which has the bytes of the deleted photo `id`, is transferred although the library has them,
    /// so that Restore can put the photo on the new file.
    fn copies_for_restore(
        &self,
        source: MatchedSource<'_>,
        hash: &str,
        id: PhotoId,
        cancel: &std::sync::atomic::AtomicBool,
        out: &mut Prepared,
        originals: &mut HashMap<String, (PhotoId, String)>,
    ) -> std::result::Result<bool, RestoreError> {
        let MatchedSource { path, info, changed } = source;
        let Some(old) = self.restore_sources.get(&id) else { return Ok(false) };
        if self.mode != ImportMode::Copy || !self.can_transfer(path) {
            return Ok(false);
        }
        let onto_dng = old.format.eq_ignore_ascii_case("DNG") && !info.format.eq_ignore_ascii_case("DNG");
        // Only a transfer can regenerate a missing DNG. A Local promotion or in-place Add
        // keeps the duplicate match so Restore must verify the old DNG or report a failure.
        if self.opts.convert_dng && info.kind == MediaKind::Raw && onto_dng && !changed {
            let (regenerate, check) = old.regenerate_dng(path, hash, cancel)?;
            if let Some(check) = check {
                if check.stamp.is_some() && check.content_matches == Some(true) {
                    originals.insert(path.to_owned(), (id, hash.to_owned()));
                }
                out.restore_checks.insert(id, check);
            }
            if regenerate {
                out.regenerate.insert(hash.to_owned(), id);
            }
            return Ok(regenerate);
        }
        // A temporary download that matches a deleted photo whose own file is gone or changed: the photo can't be
        // restored onto the download, so it is copied, and the commit restores the photo onto the copy.
        if self.opts.temporary_sources && old.hash == hash && !onto_dng {
            let (original, expected) = (old.path.clone(), hash.to_owned());
            let check = cancellable_restore(cancel, move || check_file(original, expected))?;
            let intact = check.content_matches == Some(true);
            out.restore_checks.insert(id, check);
            return Ok(!intact);
        }
        Ok(false)
    }

    /// Search catalog links even for an entirely external batch. An alias can name a file anywhere.
    fn index_links(&mut self, cancel: &std::sync::atomic::AtomicBool) -> Option<LinkTargets> {
        let folders = match &self.links {
            Some(folders) => folders.clone(),
            None => LinkFolders::new(&self.catalog_paths, cancel)?,
        };
        let targets = folders.survey(cancel)?;
        self.links = Some(folders);
        Some(targets)
    }

    /// Why a file a Copy or Move would file as `dir`/`name` is added where it is instead.
    fn stays(&self, path: &str, dir: &Path, name: &str, links: &LinkTargets) -> Option<String> {
        let source = Path::new(path);
        if self.mode == ImportMode::Move {
            let fresh = self.fresh_paths.contains(path) && !self.by_path.contains_key(path);
            if self.catalog_paths.names_source(source, fresh) || self.stored_paths.names_source(source, false) {
                return Some("a library photo already uses this file: added where it is".into());
            }
            if let Some(reason) = links.keep_reason(source, fresh) {
                return Some(format!("{reason}: added where it is"));
            }
        }
        // copying or moving a file onto itself would only make a second name (Auto Import asks in
        // `watch::copy`, after any earlier placement)
        (self.opts.watch.is_none() && crate::import_move::is_at(source, dir, name) && !crate::camera_import::is_staged(source))
            .then(|| "already at the destination: added where it is".into())
    }

    /// The name the rename template gives `q`, if there is one.
    fn renamed(&mut self, q: &Photo) -> Result<Option<String>, String> {
        let Some(template) = self.opts.rename.as_deref().filter(|t| !t.trim().is_empty()) else { return Ok(None) };
        let Some(seq) = self.seq else { return Err("rename sequence exhausted; choose a lower renameStart or leave rename blank".into()) };
        self.seq = seq.checked_add(1);
        Ok(Some(super::file_name(template, q, seq, &self.opts.event)))
    }

    fn transfer_how(&self, path: &str, name: Option<String>, own: String, owns_stem: bool) -> How {
        if let Some(watch) = &self.opts.watch {
            // The earlier copy can also have been added manually.
            let previous = watch.previous(path).filter(|old| !matches!(self.by_path.get(&old.stored), Some((_, false, _))));
            let calendar = matches!(self.opts.organize, super::Organize::ByDay | super::Organize::ByMonth | super::Organize::YearMonth);
            How::Watched { previous, calendar }
        } else if self.mode == ImportMode::Move && !crate::import_move::is_symlink(Path::new(path)) {
            How::Place { name: name.unwrap_or(own), owns_stem }
        } else {
            How::Copy { name }
        }
    }

    fn transfer_links(
        &mut self,
        mode: ImportMode,
        todo: &[String],
        cancel: &std::sync::atomic::AtomicBool,
        out: &mut Prepared,
    ) -> Option<LinkTargets> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut targets = LinkTargets::default();
        if !todo.is_empty() {
            if cancel.load(Relaxed) {
                out.cut_short = true;
                return None;
            }
            if mode == ImportMode::Move {
                let Some(indexed) = self.index_links(cancel) else {
                    out.cut_short = true;
                    return None;
                };
                targets = indexed;
            }
            if let Some((library, revision)) = &self.transfer_catalog {
                out.transfer_catalog = Some(Box::new(TransferCatalog {
                    library: library.clone(),
                    revision: *revision,
                    paths: self.catalog_paths.clone(),
                    links: self.links.clone(),
                    in_place_checks: HashMap::new(),
                }));
            }
        }
        Some(targets)
    }

    /// [`ImportJob::prepare`] for files [`ImportJob::expand`] returned.
    pub fn prepare_files(&mut self, files: Vec<String>, cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        use std::sync::atomic::Ordering::Relaxed;
        // the library as it was, kept for the ownership of the shared stem sidecars below
        if let Some(library) = self.look_up_library() {
            self.stem_rivals.add_library(&library);
            self.library_identity = self.library_identity.resolve();
        }
        self.listed.new_batch();
        let opts = self.opts.clone();
        let mode = self.mode;
        let claim = self.claim_inputs(&files);
        let mut out = Prepared {
            scanned: files.len(),
            claims: Some(claim),
            library: Some(self.library_identity.clone()),
            temporary_sources: opts.temporary_sources,
            start: (opts.convert_dng && mode == ImportMode::Copy).then(|| self.scan_reader.start.clone()),
            ..Default::default()
        };
        let mut originals = HashMap::new();
        let (todo, mut changed) = self.sort_by_library(files, cancel, &mut out);
        if cancel.load(Relaxed) && !todo.is_empty() {
            out.cut_short = true;
            return out;
        }

        // files a preceding scan already probed are not read again (a network share is slow to read),
        // as long as they are still there, as they were: a file gone or changed since is probed again
        let cached = reusable_probes(&todo, &mut self.cache, cancel, |seen, info| {
            // (the web's files are not std::fs files: kept as probed)
            cfg!(target_arch = "wasm32")
                || (matches!(seen, Seen::At { is_file: true, len, .. } if len == info.file_size)
                    && (!matches!(mode, ImportMode::Copy | ImportMode::Move)
                        || info.content_hash.as_deref().and_then(lightcraft_preview::Hash128::parse).is_some()))
        });
        let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
        // Reading the files is the slow part of adding them where they are: it is counted on its
        // own, and `cancel` stops it too (a large library takes long enough to want both).
        self.read_total.fetch_add(missing.len(), Relaxed);
        let folders = self.count_sidecar_steps(&todo, cancel);
        let probe = self.probe_for_batch(&missing, &changed);
        let mut fresh = probe_all(probe.as_ref(), &missing, &self.read_done, cancel).into_iter();
        let probed: Vec<Result<ProbeInfo, String>> =
            cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
        crate::memory::release();
        let Some(links) = self.transfer_links(mode, &todo, cancel, &mut out) else { return out };
        self.listed.list(&folders, &self.folder_done, cancel);
        let (stems, found) = self.batch_sidecars(&todo, &probed, cancel);
        let mut found = found.into_iter();
        // Files are planned one by one, in order (duplicates, sidecars, names, folders); their
        // copies or moves — the slow part, reading and writing every byte and verifying it — are
        // collected and run on several threads (issue #367), then their outcomes take their places.
        let mut plan = Plan::default();
        'files: for (path, info) in todo.into_iter().zip(probed) {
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
            if let Some(item) = self.changed_deleted_path(&path, &info) {
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(item));
                continue;
            }
            // a copy of a file whose transfer is still pending: a duplicate only if that one succeeds
            if !opts.local
                && let Some(h) = &info.content_hash
                && plan.pending_hashes.contains(h)
            {
                self.run_plan(&mut plan, &mut out, cancel);
                if cancel.load(Relaxed) {
                    out.cut_short = true;
                    break;
                }
            }
            let mut duplicate_of = self.duplicate_for(&path, &info, &mut out.hashes, cancel);
            if cancel.load(Relaxed) {
                out.cut_short = true;
                break;
            }
            if let Some((hash, Some(id))) = &duplicate_of {
                let source = MatchedSource { path: &path, info: &info, changed: changed.contains_key(&path) };
                match self.copies_for_restore(source, hash, *id, cancel, &mut out, &mut originals) {
                    Ok(true) => duplicate_of = None,
                    Ok(false) => {}
                    Err(RestoreError::Cancelled) => {
                        out.cut_short = true;
                        break;
                    }
                    Err(RestoreError::Failed(error)) => {
                        self.done.fetch_add(1, Relaxed);
                        plan.slots.push(Slot::Item(PreparedItem::Failed(path, error)));
                        continue;
                    }
                }
            }
            // a browsed file replaced since it was browsed, and not a copy of what the library has: its record takes what the
            // file is now (size, dimensions, content) as it joins the library
            if duplicate_of.is_none()
                && let Some(id) = changed.remove(&path)
            {
                if let Some(h) = &info.content_hash {
                    self.by_hash.insert(h.clone(), Some(id));
                }
                self.by_path.insert(path, (id, false, info.content_hash.clone()));
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(PreparedItem::Promote(id, Some(Box::new(info)))));
                continue;
            }
            // the XMP sidecar (or a file's embedded XMP), read before copying: its capture time files
            // and names the copy when the file itself has none (a skipped duplicate needs only that time)
            let skip_sidecar = duplicate_of.is_some() && info.captured.is_some() && !opts.read_duplicates;
            let (sidecar, has_capture) = import_sidecar(&path, &mut info, found_sidecar, self.region_frame, skip_sidecar);
            if let Some((hash, existing)) = duplicate_of {
                self.done.fetch_add(1, Relaxed);
                plan.slots.push(Slot::Item(PreparedItem::Duplicate {
                    path,
                    existing,
                    reason: "content",
                    hash: Some(hash),
                    restore: RestoreTarget::Decide { format: Some(info.format) },
                    file: Some(Box::new(FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                        camera_detail: info.camera_detail,
                    })),
                }));
                continue;
            }
            let stored = match (mode, &self.copy_root) {
                (ImportMode::Copy | ImportMode::Move, Some(root)) => 'transfer: {
                    // the templates see the photo as it will be catalogued (undated: the import time)
                    let own = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let mut q = Photo::new(PhotoId(0), Source::File { path: path.clone() }, &own, &info.format, 0, 0, &self.now);
                    q.captured = info.captured.clone();
                    q.meta = info.meta.clone();
                    if let Some(sc) = &sidecar {
                        // (the templates read no develop setting: `q`'s are dropped, so no profile list is needed)
                        crate::sidecar::merge_into(&mut q, sc, &[], &self.now);
                    }
                    let root = root.to_path_buf();
                    let name = match self.renamed(&q) {
                        Ok(name) => name,
                        Err(e) => {
                            self.done.fetch_add(1, Relaxed);
                            plan.slots.push(Slot::Item(PreparedItem::Failed(path, e)));
                            continue 'files;
                        }
                    };
                    let folders = opts.organize.import_folders(&q, &opts.event, has_capture, opts.missing_date);
                    let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
                    let backup = self.backup_root.clone();
                    // the name this file gets depends on what a pending transfer of a like-named file
                    // into the same folder ends up with: that one goes first
                    let as_named = name.as_deref().unwrap_or(if own.is_empty() { "photo" } else { own.as_str() });
                    if let Some(reason) = self.stays(&path, &dir, as_named, &links) {
                        if !self.plan_in_place(&mut plan, &mut out, &path, info.content_hash.as_deref(), reason, cancel) {
                            break 'files;
                        }
                        break 'transfer path.clone();
                    }
                    let family = (dir.to_string_lossy().to_lowercase(), name_family(as_named));
                    if plan.pending_families.contains(&family) {
                        self.run_plan(&mut plan, &mut out, cancel);
                        if cancel.load(Relaxed) {
                            out.cut_short = true;
                            break 'files;
                        }
                    }
                    let how = self.transfer_how(&path, name, own, stems.owns(&path));
                    if mode == ImportMode::Move && matches!(how, How::Copy { .. }) {
                        let reason = "a symbolic link: the file it points to was copied, the link and its target stay";
                        plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                    }
                    // Copy as DNG: the copied raw becomes a DNG (the copy is ours to replace)
                    let asked = opts.convert_dng && mode == ImportMode::Copy;
                    // (Before shows the import look, which a preset or sidecar can leave out of the settings; a raw that
                    // brings a deleted DNG back is converted anyway: that photo keeps its own settings)
                    let restores = info.content_hash.as_ref().is_some_and(|hash| out.regenerate.contains_key(hash));
                    let dng = AsDng::of(
                        asked,
                        &info,
                        || !restores && self.scan_reader.uses_infrared(&path, &info, sidecar.as_ref()),
                        || !restores && self.scan_reader.uses_camera_offset(&path, &info, sidecar.as_ref()),
                    );
                    plan.slots.push(Slot::Transfer);
                    // (transfers of one folder and name family can take each other's names, so they never run together)
                    plan.pending_families.insert(family);
                    plan.pending_hashes.extend(info.content_hash.clone());
                    plan.transfers.push(Transfer { path, info, sidecar, root, dir, how, dng, backup });
                    continue 'files;
                }
                _ => path.clone(),
            };
            if let Some(h) = &info.content_hash {
                self.by_hash.insert(h.clone(), None);
            }
            self.done.fetch_add(1, Relaxed);
            // (a file added where it is: nothing was copied to back up)
            let backup = self.backup_root.as_ref().map(|_| Err("added where it is, so no backup copy was made".into()));
            plan.slots.push(Slot::Item(PreparedItem::Ready(Box::new(ReadyFile {
                path,
                stored,
                info,
                input_hash: None,
                copy: None,
                generated_dng: false,
                raw_left: None,
                not_converted: None,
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
        // (`cut_short` says whether a Cancel stopped a file from being prepared: the flag itself may
        // have been set after the last one was)
        self.release_input_aliases(&out);
        Self::restore_intact_outputs(&mut out, originals, cancel);
        self.verify_promotion_owners(&mut out, cancel);
        self.prepare_restore_checks(&mut out, cancel);
        out.claim_outputs();
        out
    }

    fn plan_in_place(
        &self,
        plan: &mut Plan,
        out: &mut Prepared,
        path: &str,
        hash: Option<&str>,
        reason: String,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> bool {
        if !Self::verify_in_place(out, path, hash, cancel) {
            return false;
        }
        if self.mode == ImportMode::Move {
            plan.slots.push(Slot::Item(PreparedItem::Kept(Kept { path: path.to_owned(), reason })));
        }
        true
    }

    /// Verify originals left at their own path, including watched arrivals that needed no copy.
    /// Commit checks the file stamp again and keeps the Windows read guard alive until then.
    /// A cancelled read leaves the file unprepared. A failed read is refused during commit.
    fn verify_in_place(out: &mut Prepared, path: &str, hash: Option<&str>, cancel: &std::sync::atomic::AtomicBool) -> bool {
        let (Some(hash), Some(snapshot)) = (hash, out.transfer_catalog.as_mut()) else { return true };
        let (source, expected) = (path.to_owned(), hash.to_owned());
        match cancellable_restore(cancel, move || check_in_place_file(source, expected)) {
            Ok(check) => {
                snapshot.in_place_checks.insert(path.to_owned(), check);
            }
            Err(RestoreError::Cancelled) => {
                out.cut_short = true;
                return false;
            }
            Err(RestoreError::Failed(reason)) => log::warn!("import {path}: {reason}"),
        }
        true
    }

    fn release_input_aliases(&mut self, out: &Prepared) {
        // Input hashes are aliases only while this batch can resolve them to a verified
        // output. A later batch may have to generate that output again to restore it.
        let outputs: std::collections::HashSet<_> = out
            .items
            .iter()
            .filter_map(|item| match item {
                PreparedItem::Ready(r) => r.info.content_hash.as_deref(),
                _ => None,
            })
            .collect();
        for item in &out.items {
            if let PreparedItem::Ready(r) = item
                && let Some(alias) = &r.input_hash
                && !outputs.contains(alias.as_str())
                && self.by_hash.get(alias) == Some(&None)
            {
                self.by_hash.remove(alias);
            }
        }
    }

    fn restore_intact_outputs(out: &mut Prepared, mut originals: HashMap<String, (PhotoId, String)>, cancel: &std::sync::atomic::AtomicBool) {
        if originals.is_empty() {
            return;
        }
        // A failed copy can mean either a bad destination or a RAW that no
        // longer matches the scan. Only the former permits an in-place Restore.
        out.items.retain_mut(|item| {
            let (PreparedItem::Failed(path, reason) | PreparedItem::TransferFailed(path, reason)) = item else { return true };
            let Some((id, hash)) = originals.remove(path) else { return true };
            let (source, expected) = (path.clone(), hash.clone());
            match cancellable_restore(cancel, move || check_file(source, expected)) {
                Ok(check) if check.stamp.is_some() && check.content_matches == Some(true) => {
                    *item = PreparedItem::Duplicate {
                        path: std::mem::take(path),
                        existing: Some(id),
                        reason: "content",
                        hash: Some(hash),
                        restore: RestoreTarget::Keep,
                        file: None,
                    }
                }
                Ok(_) => {}
                Err(RestoreError::Failed(error)) => *reason = error,
                Err(RestoreError::Cancelled) => {
                    out.cut_short = true;
                    return false;
                }
            }
            true
        });
    }

    /// A Local promotion can make a new DNG redundant. Verify only those owners,
    /// on the worker, so a change before commit cannot lose the new conversion.
    fn verify_promotion_owners(&self, out: &mut Prepared, cancel: &std::sync::atomic::AtomicBool) {
        let hashes: std::collections::HashSet<_> = out
            .items
            .iter()
            .filter_map(|item| match item {
                PreparedItem::Ready(r) if r.generated_dng => r.info.content_hash.as_ref(),
                _ => None,
            })
            .collect();
        if hashes.is_empty() {
            return;
        }
        let owners: HashMap<_, _> = self
            .by_path
            .iter()
            .filter_map(|(path, (id, _, hash))| {
                let hash = hash.as_ref()?;
                hashes.contains(hash).then_some((*id, (path, hash)))
            })
            .collect();
        let mut skipped = std::collections::HashSet::new();
        out.items.retain_mut(|item| {
            let PreparedItem::Promote(id, _) = item else { return true };
            let Some(&(path, hash)) = owners.get(id) else { return true };
            let (source, expected) = (path.clone(), hash.clone());
            match cancellable_restore(cancel, move || check_file(source, expected)) {
                Ok(check) => {
                    out.restore_checks.insert(*id, check);
                }
                Err(RestoreError::Cancelled) => {
                    skipped.insert(*id);
                    out.cut_short = true;
                    return false;
                }
                Err(RestoreError::Failed(reason)) => {
                    skipped.insert(*id);
                    *item = PreparedItem::Failed(path.clone(), reason);
                }
            }
            true
        });
        super::commit::reassign_twins(out, &skipped);
    }

    /// Verify only the old originals this batch matched, on the preparation worker.
    fn prepare_restore_checks(&mut self, out: &mut Prepared, cancel: &std::sync::atomic::AtomicBool) {
        let mut shared = self.restore_index.take();
        out.items.retain_mut(|item| {
            let (id, incoming) = match item {
                PreparedItem::Duplicate { path, existing, reason: "content" | "path", hash, restore: RestoreTarget::Decide { format }, .. } => (
                    existing.or_else(|| self.by_hash.get(hash.as_ref()?).copied().flatten()),
                    format.as_ref().map(|format| (path.clone(), format.clone())),
                ),
                PreparedItem::Ready(r) => {
                    let origin = r.input_hash.as_ref().or(r.info.content_hash.as_ref()).and_then(|hash| out.regenerate.get(hash).copied());
                    (origin.or_else(|| r.info.content_hash.as_ref().and_then(|hash| self.by_hash.get(hash).copied().flatten())), None)
                }
                _ => (None, None),
            };
            let Some(id) = id else { return true };
            let Some(source) = self.restore_sources.get(&id) else { return true };
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                out.cut_short = true;
                return false;
            }
            let previous = out.restore_checks.get(&id).cloned();
            let result = verify_restore(source.clone(), incoming, previous, cancel);
            let needs_paths = matches!(item, PreparedItem::Ready(_)) || matches!(&result, Ok((_, Some(_))));
            let mut failed = |error| match error {
                RestoreError::Cancelled => {
                    out.cut_short = true;
                    false
                }
                RestoreError::Failed(reason) => {
                    *item = PreparedItem::Failed(source.path.clone(), reason);
                    true
                }
            };
            let (check, replacement) = match result {
                Ok(pair) => pair,
                Err(error) => return failed(error),
            };
            if needs_paths && shared.is_none() {
                let paths: Vec<_> = self.by_path.keys().cloned().collect();
                let running = std::sync::Arc::new(());
                let active = std::sync::Arc::downgrade(&running);
                let indexed = cancellable_restore(cancel, move || {
                    let mut index = RestorePaths::default();
                    for path in paths {
                        if active.strong_count() == 0 {
                            break;
                        }
                        index.add(path);
                    }
                    index
                });
                match indexed {
                    Ok(paths) => shared = Some(std::sync::Arc::new(paths)),
                    Err(error) => return failed(error),
                }
            }
            if needs_paths
                && out.held_paths.is_none()
                && let Some(base) = shared.clone()
            {
                match cancellable_restore(cancel, move || RestorePaths::for_batch(base)) {
                    Ok(paths) => out.held_paths = Some(Box::new(paths)),
                    Err(error) => return failed(error),
                }
            }
            out.restore_checks.insert(id, check);
            if let Some(replacement) = replacement {
                out.replacements.insert(replacement.path.clone(), replacement);
            }
            true
        });
        self.restore_index = shared;
    }

    /// Run the transfers `plan` collected (on several threads) and append its items to `out` in
    /// file order. Transfers not started because `cancel` was set leave no item, and neither they nor failed ones leave the
    /// note of what a Move did with the file.
    fn run_plan(&mut self, plan: &mut Plan, out: &mut Prepared, cancel: &std::sync::atomic::AtomicBool) {
        plan.pending_hashes.clear();
        plan.pending_families.clear();
        // Queued in-place entries own their names even if a writer removes one before placement.
        if self.transfer_catalog.is_some() {
            for slot in &plan.slots {
                if let Slot::Item(PreparedItem::Ready(r)) = slot {
                    self.stored_paths.add_stored(&r.stored);
                }
            }
        }
        let reserved = |path: &Path| self.catalog_paths.reserves(path) || self.stored_paths.reserves(path);
        let mut paths = plan.transfers.iter().map(|t| t.path.clone()).collect::<Vec<_>>().into_iter();
        let mut done = run_transfers(std::mem::take(&mut plan.transfers), self.file_bytes.as_ref(), cancel, &self.done, &reserved).into_iter();
        let mut cancelled = std::collections::HashSet::new();
        for slot in std::mem::take(&mut plan.slots) {
            let transferred = matches!(slot, Slot::Transfer);
            let item = match slot {
                Slot::Item(it) => it,
                Slot::Transfer => {
                    let (path, result) = (paths.next(), done.next().flatten());
                    if !matches!(result, Some(PreparedItem::Ready(_)))
                        && matches!(out.items.last(), Some(PreparedItem::Kept(k)) if Some(&k.path) == path.as_ref())
                    {
                        out.items.pop();
                    }
                    let Some(it) = result else {
                        out.cut_short = true;
                        continue;
                    };
                    it
                }
            };
            if let PreparedItem::Ready(r) = &item {
                if transferred && r.path == r.stored && !Self::verify_in_place(out, &r.path, r.info.content_hash.as_deref(), cancel) {
                    let i = out.items.len();
                    out.items.push(item);
                    cancel_file(&mut out.items, i, &mut cancelled);
                    continue;
                }
                for h in r.info.content_hash.iter().chain(&r.input_hash) {
                    self.by_hash.entry(h.clone()).or_insert(None);
                }
                if self.transfer_catalog.is_some() && transferred {
                    self.stored_paths.add_stored(&r.stored);
                }
            }
            out.items.push(item);
        }
        if !cancelled.is_empty() {
            cancel_copies(&mut out.items, &cancelled);
        }
    }

    /// A known deleted path and a changed Local file need a full probe even during a header-only Add.
    fn probe_for_batch(&self, missing: &[String], changed: &HashMap<String, PhotoId>) -> Option<crate::media::FileProbe> {
        match (&self.header_probe, &self.probe) {
            (Some(header), Some(whole)) => {
                let (header, whole) = (header.clone(), whole.clone());
                let verify: std::collections::HashSet<String> = missing
                    .iter()
                    .filter(|path| {
                        changed.contains_key(*path) || self.by_path.get(*path).is_some_and(|(id, _, _)| self.restore_sources.contains_key(id))
                    })
                    .cloned()
                    .collect();
                Some(std::sync::Arc::new(move |path: &str| if verify.contains(path) { whole(path) } else { header(path) }))
            }
            (header, whole) => header.clone().or_else(|| whole.clone()),
        }
    }

    /// A deleted photo keeps priority at its own verified path. Otherwise use the normal
    /// content index before reading a same-size original that still has no hash.
    fn duplicate_for(
        &mut self,
        path: &str,
        info: &ProbeInfo,
        filled: &mut HashMap<PhotoId, OnDemandHash>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Option<(String, Option<PhotoId>)> {
        let hash = info.content_hash.as_ref().filter(|_| !self.opts.local)?;
        let own_deleted =
            self.by_path.get(path).and_then(|(id, _, _)| self.restore_sources.get(id).filter(|source| source.hash == hash.as_str()).map(|_| *id));
        let owner = own_deleted
            .map(Some)
            .or_else(|| self.by_hash.get(hash).copied())
            .or_else(|| self.unhashed_duplicate(hash, info.file_size, filled, cancel).map(Some))?;
        Some((hash.clone(), owner))
    }

    /// A new file at a known deleted photo's path cannot restore that photo unless its
    /// content matches. DNG can still verify a same-format replacement on the owner.
    fn changed_deleted_path(&self, path: &str, info: &ProbeInfo) -> Option<PreparedItem> {
        if self.opts.local {
            return None;
        }
        let (id, _, _) = self.by_path.get(path)?;
        let source = self.restore_sources.get(id)?;
        if info.content_hash.as_deref() == Some(&source.hash) {
            return None;
        }
        let path = path.to_owned();
        Some(if source.format.eq_ignore_ascii_case("DNG") && info.format.eq_ignore_ascii_case("DNG") {
            PreparedItem::UnverifiedDngPath { id: *id, path, hash: info.content_hash.clone() }
        } else {
            PreparedItem::Failed(path, "the file at this deleted photo's path has changed".into())
        })
    }

    fn batch_sidecars(
        &mut self,
        files: &[String],
        probed: &[Result<ProbeInfo, String>],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> (crate::sidecar::ImportStems, Vec<Option<PathBuf>>) {
        // Who owns the shared stem sidecar (`IMG_0001.xmp`) among the library's files and the ones
        // arriving with this import: a JPEG or a TIFF arriving beside its raw reads its own sidecar
        // and never the raw's packet (issue #1905), in this batch or a later one.
        let arriving = || files.iter().zip(probed).filter_map(|(path, info)| info.as_ref().ok().map(|i| (path.as_str(), i.kind)));
        let rivals = &mut self.stem_rivals;
        let stems = crate::sidecar::ImportStems::against(rivals, arriving());
        rivals.add(arriving());
        // The sidecar of every file that was probed, looked up for the batch at once: each is a few
        // names asked of the disk, which on a network share made a folder of thousands of photos wait
        // a round trip per name, one name after another.
        let asked: Vec<&str> = files.iter().zip(probed).filter(|(_, p)| p.is_ok()).map(|(f, _)| f.as_str()).collect();
        // (a file whose content the library has is skipped below as a duplicate: it asks the disk
        // nothing, unless the import makes a record of it from its file and sidecar, #2589)
        let skipped = !self.opts.local && !self.opts.read_duplicates;
        let known: std::collections::HashSet<&str> = files
            .iter()
            .zip(probed)
            .filter(|(_, p)| skipped && p.as_ref().is_ok_and(|i| i.content_hash.as_ref().is_some_and(|h| self.by_hash.contains_key(h))))
            .map(|(f, _)| f.as_str())
            .collect();
        // (a file that failed to probe has no sidecar to look for)
        self.sidecar_done.fetch_add(files.len().saturating_sub(asked.len()), std::sync::atomic::Ordering::Relaxed);
        let found = self.sidecars(&asked, &known, &stems, cancel);
        (stems, found)
    }

    /// Compare a new file only with small groups of unhashed originals of the same size.
    fn unhashed_duplicate(
        &mut self,
        hash: &str,
        size: u64,
        filled: &mut HashMap<PhotoId, OnDemandHash>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Option<PhotoId> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::Ordering::Relaxed;
            let candidates = self.unhashed.get(&size).filter(|c| c.len() <= MAX_UNHASHED_SAME_SIZE)?;
            for (id, path) in candidates {
                if cancel.load(Relaxed) {
                    break;
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = self.hashed.entry(*id) {
                    let read = hash_file(path, size, cancel);
                    if cancel.load(Relaxed) {
                        break;
                    }
                    let record = read.map(|(hash, stamp)| OnDemandHash { path: path.clone(), hash, stamp });
                    if let Some(record) = &record {
                        filled.insert(*id, record.clone());
                    }
                    entry.insert(record);
                }
                if let Some(Some(record)) = self.hashed.get(id)
                    && record.hash == hash
                    && restore_stamp(path) == Some(record.stamp)
                {
                    filled.entry(*id).or_insert_with(|| record.clone());
                    return Some(*id);
                }
            }
            None
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (hash, size, filled, cancel);
            None
        }
    }
}

/// Above this many candidates at one size, skip the comparison entirely.
#[cfg(not(target_arch = "wasm32"))]
const MAX_UNHASHED_SAME_SIZE: usize = 16;

/// The content hash of the file at `path` (as a probe computes it), if it can be read and is
/// still `size` bytes long: a file that changed since the photo was added would get a hash of
/// other content than its record's size and dimensions describe. Read a piece at a time (in
/// little memory), and given up (`None`) once `cancel` is set.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn hash_file(path: &str, size: u64, cancel: &std::sync::atomic::AtomicBool) -> Option<(String, RestoreStamp)> {
    use std::io::Read;
    use std::sync::atomic::Ordering::Relaxed;
    if cancel.load(Relaxed) {
        return None;
    }
    let mut file = crate::read_file::open_regular(path).ok()?;
    let stamp = RestoreStamp::from_metadata(file.metadata().ok()?)?;
    if stamp.len != size {
        return None;
    }
    let mut hasher = lightcraft_preview::Hasher128::new();
    let mut piece = vec![0u8; HASH_PIECE];
    let mut read = 0u64;
    loop {
        if cancel.load(Relaxed) {
            return None;
        }
        let n = match file.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        hasher.update(piece.get(..n)?);
        read = read.saturating_add(n as u64);
        if read > size {
            return None;
        }
    }
    (read == size && !cancel.load(Relaxed) && RestoreStamp::from_metadata(file.metadata().ok()?) == Some(stamp))
        .then(|| (hasher.finish().to_string(), stamp))
}

/// How much of a file [`hash_file`] reads at a time.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const HASH_PIECE: usize = 1 << 20;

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
            profiles: None,
            source_key: None,
            last_read: 0,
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
            needs_look: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            ai_defringe: None,
            curve_input: None,
            cache_only: None,
            source_edge: None,
            shapes: Default::default(),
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
            shapes: Default::default(),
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
