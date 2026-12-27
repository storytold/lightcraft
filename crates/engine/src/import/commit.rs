use super::defaults::{LookDefaults, apply_import_defaults_with};
use super::files::copy_into;
use super::job::{CopyOutput, Prepared, PreparedItem, ReadyFile, RestoreCheck, RestorePaths, RestoreTarget, normalize_import_path, restore_stamp};
use super::types::{BackupCopy, Duplicate, FileFacts, ImportOptions, ImportReport, Kept, Moved, NotMeasured, OnDeleted};
use super::{HashMap, MediaKind, Op, Path, PathBuf, Photo, PhotoId, ProbeInfo, Session, Source};

/// A batch's items in file order while its transfers are pending ([`ImportJob::run_plan`]).
#[derive(Default)]
pub(super) struct Plan {
    pub(super) slots: Vec<Slot>,
    pub(super) transfers: Vec<Transfer>,
    /// The content hashes and name families of [`Plan::transfers`], so each new file is checked against them in
    /// constant time rather than by scanning the pending transfers.
    pub(super) pending_hashes: std::collections::HashSet<String>,
    pub(super) pending_families: std::collections::HashSet<(String, String)>,
}

pub(super) enum Slot {
    Item(PreparedItem),
    /// The outcome of the next of [`Plan::transfers`].
    Transfer,
}

/// A file to copy or move into `dir`, planned in order and run on any thread ([`run_transfer`]).
pub(super) struct Transfer {
    pub(super) path: String,
    pub(super) info: ProbeInfo,
    pub(super) sidecar: Option<crate::sidecar::SidecarData>,
    pub(super) root: PathBuf,
    pub(super) dir: PathBuf,
    pub(super) how: How,
    pub(super) dng: AsDng,
    /// [`ImportOptions::backup`]: the backup folder.
    pub(super) backup: Option<PathBuf>,
}

/// Copy as DNG, for one file.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum AsDng {
    /// Not asked for, or not a raw to convert.
    No,
    Yes,
    /// Asked for, but the photo's settings or its import look (Before) use the infrared look, which a DNG cannot hold:
    /// the raw is copied as it is.
    LosesInfrared,
}

impl AsDng {
    /// Whether the file of `info` becomes a DNG when that is `asked` for. `infrared`: the photo uses the infrared look.
    pub(super) fn of(asked: bool, info: &ProbeInfo, infrared: impl FnOnce() -> bool) -> Self {
        if !asked || info.kind != MediaKind::Raw || info.format.eq_ignore_ascii_case("DNG") {
            Self::No
        } else if infrared() {
            Self::LosesInfrared
        } else {
            Self::Yes
        }
    }
}

pub(super) enum How {
    /// Auto Import may already have placed this file before a catalog error.
    Watched { previous: Option<super::watch::Placement>, calendar: bool },
    /// A verified copy, under `name` (default: the file's own).
    Copy { name: Option<String> },
    /// Move: placed (linked or copied) without touching the source; with the shared stem sidecar
    /// when the file owns it ([`crate::import_move::place`]).
    Place { name: String, owns_stem: bool },
}

/// The names a file called `name` could end up with, as one key: the transfers number a taken name
/// `IMG-1.JPG`, `IMG-2.JPG`…, and Copy as DNG names its DNG `IMG.dng`, `IMG-2.dng`…, so `IMG.JPG`,
/// `IMG-1.jpg` and `img.dng` are all `img` (case-insensitive: so are some file systems).
pub(super) fn name_family(name: &str) -> String {
    let mut stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    };
    while let Some((head, tail)) = stem.rsplit_once('-')
        && !head.is_empty()
        && !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        stem = head;
    }
    stem.to_lowercase()
}

/// Threads for `jobs` file reads (probes, copies) at once.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn workers(jobs: usize) -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8).min(jobs.max(1))
}

/// Files per batch for a caller that prepares an import in batches ([`ImportJob::prepare_files`]):
/// enough to keep every probe and copy thread busy (a batch waits for its slowest file), few
/// enough that each batch soon joins the catalog.
pub fn batch_size() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        workers(usize::MAX).saturating_mul(2).clamp(8, 16)
    }
    #[cfg(target_arch = "wasm32")]
    {
        8
    }
}

/// Run `transfers` (several at once where threads exist); their outcomes in order, `None` for one
/// not started because `cancel` was set. `done` counts each one finished.
pub(super) fn run_transfers(
    transfers: Vec<Transfer>,
    file_bytes: Option<&crate::merge::ByteReader>,
    cancel: &std::sync::atomic::AtomicBool,
    done: &std::sync::atomic::AtomicUsize,
) -> Vec<Option<PreparedItem>> {
    use std::sync::atomic::Ordering::Relaxed;
    let one = |t: Transfer| {
        if cancel.load(Relaxed) {
            return None;
        }
        let path = t.path.clone();
        // last-resort guard: a panic is this file's failure, not the import's
        let item = crate::guard::catch("import", || run_transfer(t, file_bytes)).unwrap_or_else(|e| PreparedItem::TransferFailed(path, e));
        done.fetch_add(1, Relaxed);
        Some(item)
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = workers(transfers.len());
        if n > 1 {
            let mut results: Vec<Option<PreparedItem>> = std::iter::repeat_with(|| None).take(transfers.len()).collect();
            let queue = std::sync::Mutex::new(transfers.into_iter().enumerate());
            let out = std::sync::Mutex::new(&mut results);
            // (the tests' injected faults hold for the workers too)
            #[cfg(test)]
            let fault = crate::import_move::injected_fault();
            let work = &|| {
                #[cfg(test)]
                crate::import_move::inject(fault);
                loop {
                    let next = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).next();
                    let Some((i, t)) = next else { break };
                    let r = one(t);
                    if let Some(slot) = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(i) {
                        *slot = r;
                    }
                }
            };
            std::thread::scope(|sc| {
                let handles: Vec<_> =
                    (0..n).filter_map(|i| std::thread::Builder::new().name(format!("lc-import-copy-{i}")).spawn_scoped(sc, work).ok()).collect();
                if handles.is_empty() {
                    // no thread to be had: copy here, one after another
                    work();
                }
                for h in handles {
                    if h.join().is_err() {
                        log::error!("import: a copy worker stopped unexpectedly");
                    }
                }
            });
            return results;
        }
    }
    transfers.into_iter().map(one).collect()
}

/// Copy or move one planned file (and Copy as DNG); its item.
fn run_transfer(t: Transfer, file_bytes: Option<&crate::merge::ByteReader>) -> PreparedItem {
    let Transfer { path, mut info, sidecar, root, dir, how, dng, backup } = t;
    let mut input_hash = None;
    let mut placed = None;
    let mut copy = None;
    let mut generated_dng = false;
    let mut raw_left = None;
    let mut not_converted = (dng == AsDng::LosesInfrared).then(|| "DNG cannot preserve the Infrared camera look".to_string());
    let dng = dng == AsDng::Yes;
    let copied = matches!(how, How::Copy { .. });
    let mut stored = match how {
        How::Place { name, owns_stem } => match crate::import_move::place(Path::new(&path), &dir, &name, owns_stem) {
            Ok(pl) => {
                let dst = pl.dst.to_string_lossy().to_string();
                placed = Some(pl);
                dst
            }
            Err(e) => return PreparedItem::TransferFailed(path, e),
        },
        How::Watched { previous, calendar } => match super::watch::copy(&path, &root, &dir, previous, info.content_hash.as_deref(), calendar) {
            Ok(p) => p,
            Err(e) => return PreparedItem::TransferFailed(path, e),
        },
        How::Copy { name } => match copy_into(&dir, &path, name.as_deref(), info.content_hash.as_deref()) {
            Ok((p, file)) => {
                // Copy as DNG may remove this raw after conversion. Ordinary transfers
                // only need to establish that the copy holds the source bytes.
                #[cfg(windows)]
                if dng && let Err(e) = lightcraft_catalog::safe_file::require_new_output_id(Path::new(&p), &file) {
                    return PreparedItem::TransferFailed(path, e.to_string());
                }
                // copy_into already verified the bytes. Bind a second readback to a
                // stamp only for conversion. Other copies are rechecked on demand.
                let expected = if dng { info.content_hash.as_deref() } else { None };
                copy = Some(CopyOutput::new(file, expected, &p));
                p
            }
            Err(e) => return PreparedItem::TransferFailed(path, e),
        },
    };
    if dng {
        // decoding the raw twice and encoding it takes several times the file's size in memory
        let weight = usize::try_from(info.file_size).unwrap_or(usize::MAX).saturating_mul(6);
        let _permit = crate::memory::work_gate().acquire(weight);
        use crate::cmd::convert::CopyDngError;
        match crate::cmd::convert::write_dng_with(file_bytes, &stored, info.content_hash.as_deref()) {
            Ok((dng, output, file)) => {
                // The DNG is published and verified: the photo is imported with it. The raw copy goes
                // only while it is still the file we wrote; one that stays is reported, not failed.
                let left = copy
                    .take()
                    .ok_or_else(|| std::io::Error::other("missing copy identity"))
                    .and_then(|copy| copy.remove(&stored, info.content_hash.as_deref(), || true))
                    .err()
                    .map(|e| format!("could not remove the copied raw: {e}. The photo uses the DNG at {dng}"));
                raw_left = left.map(|reason| Kept { path: stored.clone(), reason });
                stored = dng;
                copy = Some(CopyOutput::new(file, output.content_hash.as_deref(), &stored));
                generated_dng = true;
                // Keep input metadata and XMP, but describe the bytes actually stored. The alias
                // lets later imports recognise the raw without changing the DNG hash.
                input_hash = info.content_hash.clone().filter(|h| Some(h) != output.content_hash.as_ref());
                info = ProbeInfo {
                    width: output.width,
                    height: output.height,
                    format: output.format,
                    kind: output.kind,
                    file_size: output.file_size,
                    content_hash: output.content_hash,
                    preview_only: output.preview_only,
                    ..info
                };
            }
            Err(CopyDngError::Conversion(e)) if copy.as_ref().is_some_and(|c| c.is_current(&stored, info.content_hash.as_deref())) => {
                log::warn!("import {path}: copy as DNG: {e}");
                not_converted = Some(e);
            }
            Err(_) => return PreparedItem::Failed(path, format!("the copied raw at {stored} changed before conversion; it was left untouched")),
        }
    }
    let mut written = Vec::new();
    if copied {
        written.extend(crate::import_move::Written::of(Path::new(&stored)));
    }
    let backup = backup.map(|to| back_up(&path, &stored, placed.as_ref(), &root, &to, info.content_hash.as_deref(), &mut written));
    PreparedItem::Ready(Box::new(ReadyFile {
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
        auto_read: None,
        scan: None,
    }))
}

/// The backup copy of a file an import put at `stored` inside `root` — with a Move's sidecars beside
/// it, so the backup holds what the destination does ([`crate::import_move::backup_copy`]); its path,
/// or why it has none. `probe_hash` is the content hash of `stored` as the import read it (`None`:
/// compared byte for byte). A backup place that is the file imported from (`source`), the main copy
/// (`stored`) or one of their sidecars is no backup: the identical file found there is that file
/// itself, and a Move removes the original.
fn back_up(
    source: &str,
    stored: &str,
    placed: Option<&crate::import_move::Placed>,
    root: &Path,
    to: &Path,
    probe_hash: Option<&str>,
    written: &mut Vec<crate::import_move::Written>,
) -> Result<String, String> {
    let expect = probe_hash.and_then(lightcraft_preview::Hash128::parse);
    let same = |a: &Path, b: &Path| crate::import_move::compare_key(a) == crate::import_move::compare_key(b);
    let is_source = |p: &Path| {
        same(p, Path::new(source))
            || same(p, Path::new(stored))
            || placed.is_some_and(|pl| pl.sidecars.iter().any(|sc| same(p, &sc.src) || same(p, &sc.dst)))
    };
    let refuse = |p: &Path| format!("the backup's place {} is the file being imported or its copy: no backup copy was made", p.display());
    let (copy, made) = crate::import_move::backup_copy(Path::new(stored), root, to, expect)?;
    if made {
        written.extend(crate::import_move::Written::of(&copy));
    }
    if is_source(&copy) {
        return Err(refuse(&copy));
    }
    for sc in placed.map(|p| p.sidecars.as_slice()).unwrap_or_default() {
        let (c, made) = crate::import_move::backup_copy(&sc.dst, root, to, None)?;
        if made {
            written.extend(crate::import_move::Written::of(&c));
        }
        if is_source(&c) {
            return Err(refuse(&c));
        }
    }
    Ok(copy.to_string_lossy().to_string())
}

fn has_verified_content(path: &str, hash: Option<&str>, check: Option<&RestoreCheck>) -> bool {
    let (Some(hash), Some(stamp)) = (hash, restore_stamp(path)) else { return false };
    if let Some(matches) = check.and_then(|check| check.content_matches(path, hash, stamp)) {
        return matches;
    }
    crate::cmd::missing::file_hash(path).as_deref() == Some(hash) && restore_stamp(path) == Some(stamp)
}

/// Restore follows the matching content when the old name is missing or has been reused.
fn trashed_file_differs(photo: &Photo, hash: Option<&str>, check: Option<&RestoreCheck>) -> bool {
    let Source::File { path } = &photo.source else { return false };
    if cfg!(target_arch = "wasm32") || hash.is_none() || crate::cmd::missing::stored_hash(photo) != hash {
        return false;
    }
    // A changed stamp can still name the same bytes, and the catalog may have changed since preparation.
    !has_verified_content(path, hash, check)
}

/// What a new record takes from its file, as a file import gives it: the file's metadata and
/// capture time, the import defaults, then its XMP sidecar. Returns the sidecar when it said
/// anything (labels read through the library's label names). The import look comes from `look`.
///
/// `kept` says whether the photo kept its own profile because the profile the default preset or the sidecar carried
/// is made for another camera ([`crate::presets::kept_own_profile`], through the steps by
/// [`crate::presets::still_kept`]), for the import's `keptOwnProfile`.
pub(crate) fn start_from_file(
    s: &Session,
    look: LookDefaults<'_>,
    p: &mut Photo,
    file: FileFacts,
    now: &str,
    kept: &mut bool,
) -> Option<crate::sidecar::SidecarData> {
    let FileFacts { meta, captured, orientation, stated_orientation, sidecar, camera_detail, .. } = file;
    p.meta = meta;
    p.captured = captured;
    *kept = apply_import_defaults_with(s, look, p, camera_detail.as_ref());
    let sc = sidecar.map(|sc| sc.resolve_label(&s.catalog)).filter(|sc| *sc != crate::sidecar::SidecarData::default())?;
    // the photo is upright as the file's own orientation turns it, when the file states one
    // (after the check above: an orientation alone isn't a sidecar that said something)
    // (regions read as drawn on the photo as stored turn only by an orientation the photo is shown by)
    let orientation = if sc.stored_regions { stated_orientation } else { orientation.or(sc.orientation) };
    let sc = crate::sidecar::SidecarData { orientation, ..sc };
    let before = p.develop.profile.clone();
    let merged = crate::sidecar::merge_into(p, &sc, &s.lut_profiles, now);
    *kept = crate::presets::still_kept(*kept, &before, &p.develop.profile, merged.kept_own_profile);
    Some(sc)
}

impl Session {
    /// An older sidecar or preset can enable denoise without naming a model. Remember
    /// the effective default for those settings, including the intermediate import looks.
    pub(crate) fn pin_import_denoisers(&self, photo: &mut Photo, default: &mut Option<lightcraft_develop::DenoiseModelPin>) {
        if !crate::denoise::eligible(photo) {
            return;
        }
        for settings in photo.settings_holders_mut() {
            if settings.enhance.needs_denoise_model() {
                let pin = default.get_or_insert_with(|| self.denoise_assignment_pin());
                std::sync::Arc::make_mut(settings).enhance.denoise_model = Some(pin.clone());
            }
        }
    }
}

// A transfer can reuse its input file; aliases must not turn that original into a disposable copy.
fn same_import_file(a: &str, b: &str) -> bool {
    normalize_import_path(a) == normalize_import_path(b)
        || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

#[derive(Debug)]
struct RedundantCopy {
    path: String,
    output: Option<CopyOutput>,
    hash: Option<String>,
    owner: PhotoId,
    owner_hash: Option<String>,
}

/// Redundant files from committed batches. The desktop collects these until
/// the last batch, then runs the readback and removal on a worker.
#[derive(Debug, Default)]
pub struct ImportCleanup {
    copies: Vec<RedundantCopy>,
    checks: HashMap<PhotoId, RestoreCheck>,
    /// Move: the originals of the batches committed so far, not yet removed.
    moves: Option<MoveFiles>,
}

impl ImportCleanup {
    /// Move: take the originals the committed batches left to remove ([`MoveFiles::run`], off the
    /// UI thread). `None`: there are none.
    pub fn take_moves(&mut self) -> Option<MoveFiles> {
        self.moves.take()
    }

    /// Snapshot the catalog decision without touching the file system.
    pub fn job(self, s: &mut Session) -> Option<impl FnOnce() -> Vec<(String, String)> + Send + use<>> {
        self.job_with(s, false)
    }

    /// [`ImportCleanup::job`]; `claim_held`: it runs at once, on a thread that already holds the library's claim (the
    /// window's [`commit_prepared`]), and takes none of its own.
    fn job_with(self, s: &mut Session, claim_held: bool) -> Option<impl FnOnce() -> Vec<(String, String)> + Send + use<>> {
        if self.copies.is_empty() {
            return None;
        }
        let current = std::sync::Arc::downgrade(&s.cleanup_identity);
        let (send, changes) = std::sync::mpsc::channel();
        s.cleanup_changes.push(send);
        // Local, deleted and virtual photos can all reference the output.
        let mut candidates: std::collections::HashSet<_> = self.copies.iter().map(|copy| normalize_import_path(&copy.path)).collect();
        let mut references = Vec::new();
        for photo in s.catalog.photos() {
            if let Source::File { path } = &photo.source {
                candidates.remove(&normalize_import_path(path));
                references.push(path.clone());
            }
        }
        let pending: Vec<_> = self
            .copies
            .into_iter()
            .filter(|copy| candidates.contains(&normalize_import_path(&copy.path)))
            .map(|copy| {
                let owner = s
                    .catalog
                    .photo(copy.owner)
                    .filter(|p| !p.deleted && crate::cmd::missing::stored_hash(p) == copy.owner_hash.as_deref())
                    .and_then(|photo| Some((photo.library_file()?.to_owned(), crate::cmd::missing::stored_hash(photo)?.to_owned())));
                (copy, owner)
            })
            .collect();
        Some(move || {
            let mut failed = Vec::new();
            // Resolve once on the worker. A Local record can refer to this
            // output through an alias of its containing directory.
            let mut paths: std::collections::HashSet<_> = pending.iter().filter_map(|(copy, _)| std::fs::canonicalize(&copy.path).ok()).collect();
            for name in references {
                if paths.is_empty() {
                    break;
                }
                if let Ok(path) = std::fs::canonicalize(name) {
                    paths.remove(&path);
                }
            }
            let mut changed = std::collections::HashSet::new();
            for (mut copy, owner) in pending {
                let Ok(resolved) = std::fs::canonicalize(&copy.path) else {
                    failed.push((copy.path, "the duplicate output could not be located".into()));
                    continue;
                };
                if !paths.contains(&resolved) {
                    continue;
                }
                let check = self.checks.get(&copy.owner);
                let result = copy.remove(owner, check, &current, claim_held, |id| {
                    // Drain while holding the final removal guard. Changes to other photos
                    // matter only when they introduced a path to one of these outputs.
                    for (photo, path) in changes.try_iter() {
                        changed.insert(photo);
                        if let Some(path) = path.and_then(|name| std::fs::canonicalize(name).ok()) {
                            paths.remove(&path);
                        }
                    }
                    if changed.contains(&id) {
                        return Err("the retained photo changed; the duplicate output was kept".into());
                    }
                    Ok(paths.contains(&resolved))
                });
                if let Err(error) = result {
                    failed.push((copy.path, error));
                }
            }
            failed
        })
    }
}

impl RedundantCopy {
    fn remove(
        &mut self,
        owner: Option<(String, String)>,
        check: Option<&RestoreCheck>,
        current: &std::sync::Weak<crate::CleanupClaim>,
        claim_held: bool,
        still_unused: impl FnOnce(PhotoId) -> Result<bool, String>,
    ) -> Result<(), String> {
        let Some((path, hash)) = owner else {
            return Err("the owner is unavailable; the redundant output was kept".into());
        };
        if same_import_file(&path, &self.path) {
            return Ok(());
        }
        let retained = restore_stamp(&path);
        if retained.is_none() || !has_verified_content(&path, Some(&hash), check) {
            return Err("the retained source changed; the redundant output was kept".into());
        }
        let token = current.upgrade().ok_or("the library closed; the duplicate output was kept")?;
        // (the claim guards no data: one a caught panic poisoned still serializes)
        let _claim = (!claim_held).then(|| token.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if token.retired() {
            return Err("the library was closed or another one opened; the duplicate output was kept".into());
        }
        if !still_unused(self.owner)? {
            return Ok(());
        }
        self.output
            .take()
            .ok_or_else(|| std::io::Error::other("unknown copy identity"))
            .and_then(|output| output.remove(&self.path, self.hash.as_deref(), || restore_stamp(&path) == retained))
            .map_err(|e| format!("could not remove the duplicate output: {e}"))
    }
}

// Reconcile hashes learned after conversion, including ordinary files later in the batch.
// Only the catalog owner decides whether a redundant output is disposable or restores a missing file.
fn ready_duplicate(
    s: &Session,
    opts: &ImportOptions,
    added: &mut HashMap<String, PhotoId>,
    restored: &std::collections::HashSet<PhotoId>,
    checks: &HashMap<PhotoId, RestoreCheck>,
    cleanup: &mut Vec<RedundantCopy>,
    ready: ReadyFile,
) -> PreparedItem {
    let existing = ready.info.content_hash.as_ref().and_then(|h| added.get(h).copied());
    let Some(id) = existing else { return PreparedItem::Ready(Box::new(ready)) };
    let photo = s.catalog.photo(id);
    // A preceding item may already have planned this photo's replacement in the pending batch.
    let pending = restored.contains(&id);
    let same_path = photo.is_some_and(|p| match &p.source {
        Source::File { path } => same_import_file(path, &ready.stored),
        _ => false,
    });
    let restoring = opts.on_deleted == OnDeleted::Restore && photo.is_some_and(|p| p.deleted);
    let relocate = !pending && restoring && photo.is_some_and(|p| trashed_file_differs(p, ready.info.content_hash.as_deref(), checks.get(&id)));
    if relocate && same_path {
        return PreparedItem::Failed(ready.path, format!("the verified output at {} changed before Restore", ready.stored));
    }
    if !relocate
        && !same_path
        && let Some(placed) = &ready.placed
    {
        crate::import_move::rollback(placed);
    }
    added.extend(ready.input_hash.iter().map(|h| (h.clone(), id)));
    let restore = if relocate {
        RestoreTarget::Relink(ready.copy)
    } else {
        // Add entries retain their original path, including aliases.
        if ready.placed.is_none() && !same_path && !same_import_file(&ready.path, &ready.stored) {
            cleanup.push(RedundantCopy {
                path: ready.stored.clone(),
                output: ready.copy,
                hash: ready.info.content_hash.clone(),
                owner: id,
                owner_hash: ready.info.content_hash.clone(),
            });
        }
        RestoreTarget::Keep
    };
    PreparedItem::Duplicate {
        path: if relocate { ready.stored } else { ready.path },
        existing: Some(id),
        reason: "content",
        hash: ready.info.content_hash,
        restore,
        file: Some(Box::new(FileFacts {
            meta: ready.info.meta,
            captured: ready.info.captured,
            orientation: ready.info.orientation,
            stated_orientation: ready.info.stated_orientation,
            sidecar: ready.sidecar,
            proraw_local_tone: ready.info.proraw_local_tone,
            camera_detail: ready.info.camera_detail,
        })),
    }
}

fn invalid_generated_output(ready: &ReadyFile) -> bool {
    ready.generated_dng
        && !ready.info.content_hash.as_deref().is_some_and(|hash| ready.copy.as_ref().is_some_and(|copy| copy.is_current(&ready.stored, Some(hash))))
}

fn report_unverified_dng_paths(s: &Session, report: &mut ImportReport, paths: Vec<(PhotoId, String, Option<String>)>) {
    report.failed.extend(paths.into_iter().filter_map(|(id, path, hash)| {
        let restored_here = s.catalog.photo(id).is_some_and(|photo| {
            photo.content_hash.is_some() && photo.content_hash == hash && photo.library_file().is_some_and(|source| same_import_file(source, &path))
        });
        (!restored_here).then_some((path, "this DNG could not be verified as the deleted photo's original; it was left untouched".into()))
    }));
}

fn replacement_is_current(path: &str, hash: Option<&str>, output: Option<&CopyOutput>, replacement: Option<&RestoreCheck>) -> bool {
    match output {
        Some(copy) => copy.is_current(path, hash),
        None => match replacement {
            Some(check) => hash.zip(restore_stamp(path)).is_some_and(|(hash, stamp)| check.content_matches(path, hash, stamp) == Some(true)),
            None => has_verified_content(path, hash, None),
        },
    }
}

fn restore_legacy_dng(s: &Session, photo: &Photo, check: Option<&RestoreCheck>, ops: &mut Vec<Op>) -> Option<()> {
    let Source::File { path } = &photo.source else { return None };
    let check = check.filter(|check| check.path == *path && photo.content_hash.as_deref() == Some(check.hash.as_str()))?;
    let info = check.legacy_dng.as_ref()?;
    if check.stamp != restore_stamp(path) && !has_verified_content(path, info.content_hash.as_deref(), None) {
        return None;
    }
    for sibling in s.catalog.photos().filter(|p| crate::cmd::convert::shares_reload_source(p, photo)) {
        repair_dng_facts(sibling, info, &check.hash, ops);
    }
    Some(())
}

fn repair_dng_facts(photo: &Photo, info: &ProbeInfo, raw_hash: &str, ops: &mut Vec<Op>) {
    ops.extend(crate::cmd::convert::content_facts_op(photo.id, photo, &info.format, info));
    if photo.copy_of.is_none()
        && let Some(output) = &info.content_hash
    {
        ops.push(Op::SetDngOrigin { id: photo.id, origin: Some(Box::new((raw_hash.to_owned(), output.clone()))) });
    }
    let camera = if info.meta.camera.is_empty() { &photo.meta.camera } else { &info.meta.camera };
    ops.extend(crate::cmd::convert::reload_wb_op(photo, info, camera, true));
    let lens = crate::cmd::convert::converted_lens(photo, info);
    if lens.as_ref() != photo.embedded_lens.as_deref() {
        ops.push(Op::SetEmbeddedLens { id: photo.id, lens: lens.map(Box::new) });
    }
}

struct DuplicateSource<'a> {
    path: &'a str,
    reason: &'a str,
    replacement: Option<&'a RestoreCheck>,
    hash: Option<&'a str>,
}

/// Append a duplicate's Restore only after verifying the file it will reference.
fn restore_duplicate(
    s: &Session,
    photo: &Photo,
    source: DuplicateSource<'_>,
    target: &RestoreTarget,
    check: Option<&RestoreCheck>,
    held_paths: &mut Option<Box<RestorePaths>>,
    ops: &mut Vec<Op>,
) -> Result<(), &'static str> {
    let DuplicateSource { path, reason, hash, replacement } = source;
    if reason == "path" {
        if !cfg!(target_arch = "wasm32")
            && let Some(expected) = crate::cmd::missing::stored_hash(photo)
            && !has_verified_content(path, Some(expected), check)
        {
            return Err("the file at this deleted photo's path has changed");
        }
    } else if hash.is_some() && hash == photo.imported_raw_hash() {
        let Source::File { path: stored } = &photo.source else { return Err("the converted photo has no DNG file") };
        if !has_verified_content(stored, photo.content_hash.as_deref(), check) {
            return Err("the original DNG is missing or changed; the photo stays deleted");
        }
    } else if reason == "content" {
        let differs = || trashed_file_differs(photo, hash, check);
        let relink = match target {
            RestoreTarget::Decide { format: Some(format) }
                if !cfg!(target_arch = "wasm32")
                    && photo.format.eq_ignore_ascii_case("DNG")
                    && !format.is_empty()
                    && !format.eq_ignore_ascii_case("DNG")
                    && differs()
                    && !replacement.is_some_and(|c| c.is_dng) =>
            {
                restore_legacy_dng(s, photo, check, ops).ok_or("the existing DNG could not be verified against this raw; the photo stays deleted")?;
                false
            }
            RestoreTarget::Decide { .. } => differs(),
            RestoreTarget::Keep if differs() => return Err("the original changed before Restore; the duplicate output was kept"),
            RestoreTarget::Keep => false,
            RestoreTarget::Relink(_) => true,
        };
        if relink {
            let copy = match target {
                RestoreTarget::Relink(copy) => copy.as_ref(),
                _ => None,
            };
            if matches!(&photo.source, Source::File { path: existing } if same_import_file(existing, path))
                || !replacement_is_current(path, hash, copy, replacement)
            {
                return Err("the replacement file changed before Restore");
            }
            let paths = held_paths.get_or_insert_with(|| {
                // A matching original may disappear *after* preparation. Even then,
                // look its replacements up against one index shared by the batch.
                let mut paths = Box::<RestorePaths>::default();
                paths.include_changes(s);
                paths
            });
            if paths.contains(path) {
                // A matching browsed twin can restore a catalog record whose original is offline,
                // but the twin must keep its own path. Keep changed originals and unavailable
                // generated replacements in the trash instead of pointing at different bytes.
                let missing = matches!(&photo.source, Source::File { path: original }
                    if std::fs::metadata(original).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
                if !missing || !matches!(target, RestoreTarget::Decide { .. }) {
                    return Err("the matching file already belongs to another photo; the photo stays deleted");
                }
            } else {
                ops.push(crate::cmd::missing::relink_op(photo.id, path));
                if photo.imported_raw_hash().is_some() {
                    // The replacement is byte-identical to this family's recorded DNG.
                    let siblings = s.catalog.photos().filter(|p| {
                        p.copy_of == Some(photo.id) && p.content_hash == photo.content_hash && crate::cmd::convert::shares_reload_source(p, photo)
                    });
                    ops.extend(siblings.map(|p| crate::cmd::missing::relink_op(p.id, path)));
                }
            }
        }
    }
    ops.push(Op::SetDeleted { id: photo.id, deleted: false });
    Ok(())
}

fn promotion_hash<'a>(s: &'a Session, id: PhotoId, fresh: Option<&'a ProbeInfo>) -> Option<&'a str> {
    let photo = s.catalog.photo(id).filter(|p| !p.deleted)?;
    match fresh {
        Some(info) if photo.local => info.content_hash.as_deref(),
        _ => photo.content_hash.as_deref(),
    }
}

fn promote_photo(s: &Session, id: PhotoId, fresh: Option<&ProbeInfo>, ops: &mut Vec<Op>) {
    if !s.catalog.photo(id).is_some_and(|p| p.local && !p.deleted) {
        return;
    }
    if let Some(info) = fresh {
        let targets = s.catalog.photos().filter(|p| p.id == id || p.copy_of == Some(id)).map(|p| p.id);
        crate::cmd::convert::reload_ops(&s.catalog, id, info, ops, &mut Vec::new(), targets, |target| target == id);
    }
    ops.push(Op::SetLocal { id, local: false });
}

/// Record hashes a transfer can match, using the new content for browsed files that will be promoted.
fn prepared_hashes(s: &Session, opts: &ImportOptions, items: &[PreparedItem]) -> HashMap<String, PhotoId> {
    let converted = items.iter().filter_map(|it| match it {
        PreparedItem::Ready(r) if r.generated_dng && !opts.local => r.info.content_hash.as_deref(),
        _ => None,
    });
    let mut hashes =
        super::scan::library_hashes(s.catalog.photos().filter(|p| !(p.local || p.deleted && opts.on_deleted == OnDeleted::Fresh)), converted);
    // A same-source virtual copy also has the DNG hash. Match the deleted master,
    // just as preparation did when it found the incoming raw's alias.
    if opts.on_deleted == OnDeleted::Restore {
        for (hash, owner) in &mut hashes {
            if let Some(copy) = s.catalog.photo(*owner)
                && let Some(master) = copy.copy_of.and_then(|id| s.catalog.photo(id))
                && master.deleted
                && master.imported_raw_hash().is_some()
                && master.content_hash.as_ref() == Some(hash)
                && crate::cmd::convert::shares_reload_source(copy, master)
            {
                *owner = master.id;
            }
        }
    }
    for item in items {
        if let PreparedItem::Promote(id, fresh) = item
            && let Some(hash) = promotion_hash(s, *id, fresh.as_deref())
        {
            hashes.entry(hash.to_owned()).or_insert(*id);
        }
    }
    hashes
}

/// Deleted records that Fresh can replace, indexed by their last known hash and path.
fn fresh_replacement_targets(s: &Session, on_deleted: OnDeleted) -> (HashMap<String, PhotoId>, HashMap<String, PhotoId>) {
    let (mut hashes, mut paths) = (HashMap::new(), HashMap::new());
    if on_deleted == OnDeleted::Fresh {
        for photo in s.catalog.photos().filter(|p| p.deleted) {
            if let Some(hash) = &photo.content_hash {
                hashes.insert(hash.clone(), photo.id);
            }
            if let Source::File { path } = &photo.source {
                paths.insert(path.clone(), photo.id);
            }
        }
    }
    (hashes, paths)
}

/// A missing legacy DNG can be replaced only by the verified conversion of its known raw.
fn restore_regenerated(
    s: &Session,
    ready: &ReadyFile,
    regenerate: &HashMap<String, PhotoId>,
    owners: &HashMap<String, PhotoId>,
    restored: &std::collections::HashSet<PhotoId>,
    ops: &mut Vec<Op>,
) -> Option<PhotoId> {
    let input = ready.input_hash.as_ref()?;
    let id = *regenerate.get(input)?;
    if !ready.generated_dng || restored.contains(&id) || owners.contains_key(ready.info.content_hash.as_ref()?) {
        return None;
    }
    let photo = s.catalog.photo(id)?;
    let Source::File { path: old } = &photo.source else { return None };
    if !photo.deleted || !photo.format.eq_ignore_ascii_case("DNG") || crate::cmd::missing::stored_hash(photo) != Some(input) {
        return None;
    }
    if !same_import_file(old, &ready.stored) && !std::fs::metadata(old).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return None;
    }
    ops.extend(crate::cmd::convert::clear_lens_stamps(&s.catalog, [id]));
    for sibling in s.catalog.photos().filter(|p| crate::cmd::convert::shares_reload_source(p, photo)) {
        ops.push(crate::cmd::missing::relink_op(sibling.id, &ready.stored));
        repair_dng_facts(sibling, &ready.info, input, ops);
    }
    ops.push(Op::SetDeleted { id, deleted: false });
    Some(id)
}

/// Convert to DNG can embed edits that Copy as DNG omits. If the outputs differ,
/// the verified raw alias may still restore the original DNG, never replace it.
fn restore_by_origin(s: &Session, ready: ReadyFile, id: PhotoId, cleanup: &mut Vec<RedundantCopy>, check: Option<&RestoreCheck>) -> PreparedItem {
    let Some(raw) = ready.input_hash.or_else(|| ready.info.content_hash.clone()).filter(|hash| {
        s.catalog.photo(id).is_some_and(|photo| {
            photo.deleted
                && photo.imported_raw_hash() == Some(hash.as_str())
                && !trashed_file_differs(photo, crate::cmd::missing::stored_hash(photo), check)
        })
    }) else {
        return PreparedItem::Failed(ready.path, format!("the DNG could not be restored; the copy at {} was kept", ready.stored));
    };
    cleanup.push(RedundantCopy {
        path: ready.stored,
        output: ready.copy,
        hash: ready.info.content_hash,
        owner: id,
        owner_hash: s.catalog.photo(id).and_then(|photo| crate::cmd::missing::stored_hash(photo)).map(str::to_owned),
    });
    PreparedItem::Duplicate { path: ready.path, existing: Some(id), reason: "content", hash: Some(raw), restore: RestoreTarget::Keep, file: None }
}

fn existing_hashes(s: &Session) -> HashMap<String, PhotoId> {
    let mut index = HashMap::new();
    for photo in s.catalog.photos().filter(|p| !p.local) {
        if let Some(hash) = &photo.content_hash {
            index.entry(hash.clone()).or_insert(photo.id);
        }
    }
    index
}

/// Whether the metadata presets an import with `opts` applies (the import defaults', then its own) give a country
/// code to every photo it adds.
pub(super) fn presets_give_country_code(s: &Session, opts: &ImportOptions) -> bool {
    let mut meta = lightcraft_catalog::Meta::default();
    for name in s.import_defaults.metadata_preset.iter().chain(&opts.metadata_preset) {
        if let Some(mp) = s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(name)) {
            crate::cmd::metadata::apply_to(&mut meta, &mp.fields);
        }
    }
    !meta.country_code.is_empty()
}

fn apply_import_metadata(s: &Session, opts: &ImportOptions, p: &mut Photo) {
    if let Some(mp) = opts.metadata_preset.as_ref().and_then(|n| s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
        crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
    }
    for k in &opts.keywords {
        let k = lightcraft_catalog::keywords::clean(k);
        if !k.is_empty() && !p.meta.keywords.iter().any(|x| x.eq_ignore_ascii_case(&k)) {
            p.meta.keywords.push(k);
        }
    }
}

struct TransferBatch<'a> {
    owners: HashMap<String, PhotoId>,
    restored: std::collections::HashSet<PhotoId>,
    cleanup: Vec<RedundantCopy>,
    checks: &'a HashMap<PhotoId, RestoreCheck>,
    regenerate: &'a HashMap<String, PhotoId>,
    /// The files this batch wrote into the library (copies, conversions), as named: new files, never anyone's
    /// original, whether they become new photos or restore deleted ones.
    fresh: std::collections::HashSet<String>,
}

impl TransferBatch<'_> {
    /// Check the output of each conversion before it can become a new photo, a
    /// duplicate, or a replacement for a deleted DNG. A complete legacy repair
    /// contributes operations directly and needs no further reconciliation.
    fn reconcile(
        &mut self,
        s: &Session,
        opts: &ImportOptions,
        mut it: PreparedItem,
        ops: &mut Vec<Op>,
        report: &mut ImportReport,
    ) -> Option<PreparedItem> {
        // a raw copy that stays beside its DNG is reported whatever becomes of the photo
        if let PreparedItem::Ready(r) = &mut it {
            report.kept.extend(r.raw_left.take());
            if normalize_import_path(&r.stored) != normalize_import_path(&r.path) {
                self.fresh.insert(normalize_import_path(&r.stored));
            }
        }
        Some(match it {
            PreparedItem::Ready(r) if invalid_generated_output(&r) => {
                PreparedItem::Failed(r.path, format!("the converted output at {} changed before import", r.stored))
            }
            PreparedItem::Ready(r) if !opts.local => {
                let (path, stored, backup) = (r.path.clone(), r.stored.clone(), r.backup.clone());
                if let Some(id) = restore_regenerated(s, &r, self.regenerate, &self.owners, &self.restored, ops) {
                    self.restored.insert(id);
                    report.restored.push(id.0);
                    self.owners.extend(r.info.content_hash.into_iter().chain(r.input_hash).map(|h| (h, id)));
                    note_backup(report, &path, &stored, backup);
                    return None;
                }
                let origin = r.input_hash.as_ref().or(r.info.content_hash.as_ref()).and_then(|h| self.regenerate.get(h));
                let item = if let Some(id) = origin
                    && (!r.generated_dng || r.info.content_hash.as_ref().and_then(|h| self.owners.get(h)) != Some(id))
                {
                    restore_by_origin(s, *r, *id, &mut self.cleanup, self.checks.get(id))
                } else {
                    ready_duplicate(s, opts, &mut self.owners, &self.restored, self.checks, &mut self.cleanup, *r)
                };
                // a file that is no new photo keeps the backup copy made of it: the report says so
                if !matches!(item, PreparedItem::Ready(_)) {
                    note_backup(report, &path, &stored, backup);
                }
                item
            }
            it => it,
        })
    }
}

fn check_promotions(s: &Session, prepared: &mut Prepared) {
    let mut skipped = std::collections::HashSet::new();
    for item in &mut prepared.items {
        let PreparedItem::Promote(id, fresh) = item else { continue };
        let Some(check) = prepared.restore_checks.get(id) else { continue };
        let same_path = s.catalog.photo(*id).is_some_and(|photo| matches!(&photo.source, Source::File { path } if *path == check.path));
        if !same_path || !has_verified_content(&check.path, promotion_hash(s, *id, fresh.as_deref()), Some(check)) {
            skipped.insert(*id);
            *item = PreparedItem::Failed(check.path.clone(), "the Local file changed before import; recheck it and try again".into());
        }
    }
    reassign_twins(prepared, &skipped);
}

pub(super) fn reassign_twins(prepared: &mut Prepared, skipped: &std::collections::HashSet<PhotoId>) {
    if skipped.is_empty() {
        return;
    }
    // A twin may precede the conversion that now owns its content. Resolve
    // affected duplicates only after the remaining owners have been committed.
    let mut twins = Vec::new();
    let mut items = Vec::with_capacity(prepared.items.len());
    for mut item in std::mem::take(&mut prepared.items) {
        if let PreparedItem::Duplicate { existing, reason: "content", .. } = &mut item
            && existing.is_some_and(|id| skipped.contains(&id))
        {
            *existing = None;
            twins.push(item);
        } else {
            items.push(item);
        }
    }
    items.extend(twins);
    prepared.items = items;
}

/// The catalog half of an import: add the photos [`ImportJob::prepare`] readied (one undoable op;
/// a Move's sources are removed once it is saved). On a failed commit a Move's placed files are
/// taken back.
///
/// On the window's thread ([`Session::never_wait_for_claim`]) it never waits for a worker removing files: it takes the
/// library's claim once, without waiting, and holds it through the commit and its own removals; while a worker holds
/// it, it takes back what a Move placed and answers "try again" at once (see [`try_commit_prepared`]).
pub fn commit_prepared(s: &mut Session, opts: &ImportOptions, now: &str, prepared: Prepared) -> crate::Result<ImportReport> {
    if s.never_wait_for_claim && !s.cleanup_claim_held {
        return match try_commit_prepared(s, opts, now, prepared)? {
            PreparedCommit::Committed(report) => Ok(report),
            PreparedCommit::Busy(back) => {
                // nothing was catalogued: take the moves back (their sources were never touched)
                back.rollback();
                Err(claim_busy())
            }
        };
    }
    let mut cleanup = ImportCleanup::default();
    let report = commit_batch(s, opts, now, prepared, &mut cleanup)?;
    Ok(finish_prepared(s, report, cleanup, false))
}

/// What [`try_commit_prepared`] did with a batch.
#[derive(Debug)]
pub enum PreparedCommit {
    Committed(ImportReport),
    /// A worker removing files holds the library's claim: nothing was done, and nothing taken back.
    Busy(Prepared),
}

/// [`commit_prepared`] for a thread that must not wait: it takes the library's claim without waiting and holds it
/// through the commit, a Move's removals and the duplicate removal, so none of them waits either. While a worker holds
/// the claim the batch comes back untouched ([`PreparedCommit::Busy`]); folder sync commits it on a later frame.
pub fn try_commit_prepared(s: &mut Session, opts: &ImportOptions, now: &str, prepared: Prepared) -> crate::Result<PreparedCommit> {
    if s.cleanup_claim_held {
        let mut cleanup = ImportCleanup::default();
        let report = commit_batch_held(s, opts, now, prepared, &mut cleanup)?;
        return Ok(PreparedCommit::Committed(finish_prepared(s, report, cleanup, true)));
    }
    let claim = std::sync::Arc::clone(&s.cleanup_identity);
    // (it guards no data: one a caught panic poisoned still serializes)
    let _held = match claim.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Ok(PreparedCommit::Busy(prepared)),
    };
    let holding = HoldingClaim::new(s);
    let mut cleanup = ImportCleanup::default();
    let report = commit_batch_held(holding.0, opts, now, prepared, &mut cleanup)?;
    Ok(PreparedCommit::Committed(finish_prepared(holding.0, report, cleanup, true)))
}

/// A batch's own removals once it is in: a Move's originals, then its redundant duplicate copies.
fn finish_prepared(s: &mut Session, mut report: ImportReport, mut cleanup: ImportCleanup, claim_held: bool) -> ImportReport {
    if let Some(moves) = cleanup.take_moves() {
        let mut done = MovesDone::default();
        moves.run_into(&|| false, claim_held, &mut done);
        report.moved.extend(done.moved);
        report.kept.extend(done.kept);
    }
    if let Some(job) = cleanup.job_with(s, claim_held) {
        report.failed.extend(job());
    }
    report
}

/// The answer to an import, or a change it makes, refused while a worker holds the library's claim.
pub(crate) fn claim_busy() -> crate::EngineError {
    crate::EngineError::Other("An import is removing files it no longer needs. Try again in a moment.".into())
}

/// What [`try_commit_batch`] did with a batch.
#[derive(Debug)]
pub enum BatchCommit {
    Committed(ImportReport),
    /// A worker removing files for the library's photos (a Move's originals, duplicate copies) holds the library's
    /// claim for a moment: nothing was done, and nothing taken back; commit the batch again later.
    Busy(Prepared),
}

/// How long [`commit_batch`] waits for a worker's claim (held across a few looks at the drive and one removal).
#[cfg(not(target_arch = "wasm32"))]
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Like [`commit_prepared`], leaving duplicate verification and removal to
/// [`ImportCleanup::job`] after the last batch, and a Move's originals to
/// [`ImportCleanup::take_moves`]: this reads none of the photos' files. While a worker holds the library's claim it
/// waits a moment (see [`try_commit_batch`], for a thread that draws), and gives up, taking back what a Move placed,
/// only if the claim stays held.
pub fn commit_batch(
    s: &mut Session,
    opts: &ImportOptions,
    now: &str,
    prepared: Prepared,
    cleanup: &mut ImportCleanup,
) -> crate::Result<ImportReport> {
    #[cfg(not(target_arch = "wasm32"))]
    let mut deadline = None;
    let mut next = Some(prepared);
    while let Some(prepared) = next.take() {
        let back = match try_commit_batch(s, opts, now, prepared, cleanup)? {
            BatchCommit::Committed(report) => return Ok(report),
            BatchCommit::Busy(back) => back,
        };
        #[cfg(not(target_arch = "wasm32"))]
        if std::time::Instant::now() < *deadline.get_or_insert_with(|| std::time::Instant::now() + CLAIM_WAIT) {
            std::thread::sleep(std::time::Duration::from_millis(2));
            next = Some(back);
            continue;
        }
        // nothing was catalogued: take the moves back (their sources were never touched)
        back.rollback();
    }
    Err(claim_busy())
}

/// Add a readied batch to the catalog, as [`commit_batch`] does, holding the library's claim throughout, so its own
/// changes never fail for a worker removing files; while a worker holds it, the batch comes back untouched
/// ([`BatchCommit::Busy`]) instead of waiting, for a thread that must not block (the window commits it on a later
/// frame). Nothing else waits for the claim meanwhile: the workers do, for as long as the commit takes.
pub fn try_commit_batch(
    s: &mut Session,
    opts: &ImportOptions,
    now: &str,
    prepared: Prepared,
    cleanup: &mut ImportCleanup,
) -> crate::Result<BatchCommit> {
    if s.cleanup_claim_held {
        return commit_batch_held(s, opts, now, prepared, cleanup).map(BatchCommit::Committed);
    }
    let claim = std::sync::Arc::clone(&s.cleanup_identity);
    // (it guards no data: one a caught panic poisoned still serializes)
    let _held = match claim.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Ok(BatchCommit::Busy(prepared)),
    };
    let holding = HoldingClaim::new(s);
    commit_batch_held(holding.0, opts, now, prepared, cleanup).map(BatchCommit::Committed)
}

/// Marks the session as holding its cleanup claim (the catalog changes made meanwhile take none of their own) for as
/// long as it lives, whatever way the commit ends.
struct HoldingClaim<'a>(&'a mut Session);

impl<'a> HoldingClaim<'a> {
    fn new(s: &'a mut Session) -> Self {
        s.cleanup_claim_held = true;
        HoldingClaim(s)
    }
}

impl Drop for HoldingClaim<'_> {
    fn drop(&mut self) {
        self.0.cleanup_claim_held = false;
    }
}

fn commit_batch_held(
    s: &mut Session,
    opts: &ImportOptions,
    now: &str,
    mut prepared: Prepared,
    cleanup: &mut ImportCleanup,
) -> crate::Result<ImportReport> {
    check_promotions(s, &mut prepared);
    let now = now.to_string();
    let mut report = ImportReport { scanned: prepared.scanned, skipped: prepared.skipped, ..Default::default() };
    let mut default_denoiser = None;
    let mut ops = Vec::new();
    let mut unverified_dng_paths = Vec::new();
    // Move: placed at the destination, sources untouched until the records are committed
    // (with its backup: where it was made, or why it wasn't, so the source stays)
    let mut placed: Vec<MovePlaced> = Vec::new();
    // Current converted outputs, then this batch's additions and input aliases. Keep only the
    // hashes this batch asks about, even for a library of millions of photos.
    let mut batch = TransferBatch {
        owners: prepared_hashes(s, opts, &prepared.items),
        restored: Default::default(),
        cleanup: Vec::new(),
        checks: &prepared.restore_checks,
        regenerate: &prepared.regenerate,
        fresh: Default::default(),
    };
    // Fresh: trashed photos a new import replaces (by content or by file), each removed once
    let (trash_hash, trash_path) = fresh_replacement_targets(s, opts.on_deleted);
    let mut purge: Vec<PhotoId> = Vec::new();
    let mut purged: std::collections::HashSet<PhotoId> = Default::default();
    let mut existing_by_hash = None;
    let finished = opts.watch.as_ref().map(|batch| batch.stage(s, &prepared.items)).unwrap_or_default();
    let mut held_paths = prepared.held_paths;
    if let Some(paths) = &mut held_paths {
        paths.include_changes(s);
    }
    for item in prepared.items {
        let Some(it) = batch.reconcile(s, opts, item, &mut ops, &mut report) else { continue };
        match it {
            PreparedItem::Promote(id, fresh) => {
                promote_photo(s, id, fresh.as_deref(), &mut ops);
                note_no_backup_in_place(s, opts, id, &mut report);
                // "Import as new": a trashed photo with the same content is replaced, as for a new file
                let content = promotion_hash(s, id, fresh.as_deref());
                if let Some(old) = content.and_then(|h| trash_hash.get(h))
                    && purged.insert(*old)
                {
                    purge.push(*old);
                }
                report.imported.push(id.0);
                report.promoted.insert(id.0);
            }
            PreparedItem::UnverifiedDngPath { id, path, hash } => unverified_dng_paths.push((id, path, hash)),
            PreparedItem::Duplicate { path, existing, reason, hash, restore, file } => {
                let existing = existing.or_else(|| {
                    let h = hash.as_ref()?;
                    batch.owners.get(h).copied().or_else(|| {
                        let index = existing_by_hash.get_or_insert_with(|| existing_hashes(s));
                        index.get(h).copied()
                    })
                });
                if existing.is_none() && reason == "content" && opts.convert_dng {
                    report.failed.push((path, "the matching conversion was not imported".into()));
                    continue;
                }
                let trashed = existing.filter(|id| s.catalog.photo(*id).is_some_and(|p| p.deleted));
                match trashed {
                    // (browsing a folder in Local only looks: it never restores)
                    Some(id) if opts.on_deleted == OnDeleted::Restore && !opts.local => {
                        if !batch.restored.contains(&id) {
                            let Some(photo) = s.catalog.photo(id) else { continue };
                            let source =
                                DuplicateSource { path: &path, reason, hash: hash.as_deref(), replacement: prepared.replacements.get(&path) };
                            match restore_duplicate(s, photo, source, &restore, prepared.restore_checks.get(&id), &mut held_paths, &mut ops) {
                                Ok(()) => {
                                    batch.restored.insert(id);
                                    report.restored.push(id.0);
                                }
                                Err(reason) => report.failed.push((path, reason.into())),
                            }
                        }
                    }
                    _ => {
                        report.duplicates.push(Duplicate { path, existing: existing.map(|i| i.0), reason, existing_deleted: trashed.is_some(), file })
                    }
                }
            }
            PreparedItem::Failed(path, e) | PreparedItem::TransferFailed(path, e) => report.failed.push((path, e)),
            PreparedItem::Cancelled => {}
            PreparedItem::Kept(k) => report.kept.push(k),
            PreparedItem::Ready(r) => {
                let ReadyFile { path, stored, info, input_hash, sidecar, placed: pl, backup, auto_read, scan, not_converted, .. } = *r;
                let not_converted = not_converted.map(|reason| Kept { path: stored.clone(), reason });
                // (whether the file's own sidecar states a white balance, asked before `start_from_file` takes it)
                let sidecar_wb = sidecar.as_ref().is_some_and(|sc| sc.names_wb());
                let sidecar_auto = sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone());
                let backed_up = note_backup(&mut report, &path, &stored, backup);
                let id = s.catalog.alloc_photo_id();
                placed.extend(pl.map(|placed| MovePlaced { id, placed, backup: backed_up }));
                for h in info.content_hash.iter().chain(&input_hash) {
                    batch.owners.insert(h.clone(), id);
                }
                for old in info.content_hash.iter().chain(&input_hash).filter_map(|h| trash_hash.get(h)).chain(trash_path.get(&stored)) {
                    if purged.insert(*old) {
                        purge.push(*old);
                    }
                }
                // a copy is catalogued under its new name
                let name = Path::new(&stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let mut p = Photo::new(id, Source::File { path: stored }, &name, &info.format, info.width, info.height, &now);
                p.kind = info.kind;
                p.file_size = info.file_size;
                p.as_shot_wb = info.as_shot_wb;
                p.dng_origin = input_hash.zip(info.content_hash.clone()).map(Box::new);
                p.content_hash = info.content_hash;
                p.embedded_lens = info.embedded_lens.map(Box::new);
                p.proraw_local_tone = info.proraw_local_tone;
                p.set_preview_only(info.preview_only.clone());
                // (the photo kept its own profile: a preset's or its sidecar's is made for another camera)
                let mut kept_own_profile = false;
                let look = prepared.start.as_deref().map_or_else(|| LookDefaults::of(s), |start| start.look());
                if let Some(sc) = start_from_file(
                    s,
                    look,
                    &mut p,
                    FileFacts {
                        meta: info.meta,
                        captured: info.captured,
                        orientation: info.orientation,
                        stated_orientation: info.stated_orientation,
                        sidecar,
                        proraw_local_tone: info.proraw_local_tone,
                        camera_detail: info.camera_detail,
                    },
                    &now,
                    &mut kept_own_profile,
                ) {
                    report.sidecars += 1;
                    report.warnings.extend(sc.warnings.into_iter().map(|mut warning| {
                        warning.path = path.clone();
                        warning
                    }));
                }
                apply_import_metadata(s, opts, &mut p);
                // Where the white balance came from: an Auto a preset brought carries the numbers of the photo the preset
                // was saved from, and is this photo's Auto only once worked out on its pixels (below). A sidecar's
                // (read after the default preset) and the recipe's are the photo's own.
                let mut preset_auto = PresetAutos::after_defaults(look, &p, sidecar_wb, sidecar_auto);
                if let Some(preset) = &opts.preset {
                    let fits = |id: &str| crate::presets::profile_fits(&s.lut_profiles, id, crate::presets::photo_camera(&p.meta));
                    let (d, preset_kept) =
                        crate::presets::apply_preset_to_photo(preset, &p.develop, None, 1.0, &crate::media::source_info(&p), &fits);
                    kept_own_profile = crate::presets::still_kept(kept_own_profile, &p.develop.profile, &d.profile, preset_kept);
                    let d = std::sync::Arc::new(d);
                    preset_auto.after_preset(preset, &d);
                    let label = format!("Preset: {}", preset.name);
                    p.develop = d.clone();
                    p.edited = Some(now.clone());
                    preset_auto.note_step(&p);
                    p.history.push(lightcraft_catalog::HistoryStep { label, settings: d, start: false });
                }
                // the batch-edit recipe goes on top of everything above (sidecar, camera default,
                // preset): only the controls it names change, through the same specs the sliders use
                if !opts.recipe.is_empty() {
                    let mut d = (*p.develop).clone();
                    for (id, v) in &opts.recipe {
                        // (`ImportJob::new` refused any id `set` would not write, and `set` clamps to the range)
                        lightcraft_develop::controls::set(&mut d, id, *v);
                        preset_auto.develop &= !id.starts_with("wb.");
                    }
                    kept_own_profile = crate::presets::still_kept(kept_own_profile, &p.develop.profile, &d.profile, false);
                    let d = std::sync::Arc::new(d);
                    p.develop = d.clone();
                    p.edited = Some(now.clone());
                    preset_auto.note_step(&p);
                    p.history.push(lightcraft_catalog::HistoryStep { label: "Import adjustments".into(), settings: d, start: false });
                }
                report.imported.push(id.0);
                report.not_converted.extend(not_converted);
                report.kept_own_profile += usize::from(kept_own_profile);
                if kept_own_profile {
                    report.kept_own_profile_photos.insert(id.0);
                }
                s.pin_import_denoisers(&mut p, &mut default_denoiser);
                // (before the Auto white balance: it is worked out on the positive, which the measurement shapes)
                report.not_measured.extend(super::negative_read::store(s, scan, &mut p).map(|reason| NotMeasured { id: id.0, reason }));
                preset_auto.work_out(s, &mut p, auto_read.as_ref());
                p.local = opts.local;
                if opts.local {
                    // the state as browsed, after every change the import made: a later change keeps the record from
                    // being forgotten
                    p.set_local_baseline();
                }
                ops.push(Op::AddPhoto { photo: Box::new(p) });
            }
        }
    }
    // (built against the catalog as it is: one op list for all of them, ahead of the additions)
    if !purge.is_empty() {
        ops.insert(0, s.catalog.delete_photos_permanently_ops(&purge));
    }
    // before `log0`: the upgrade a country code or a DNG's origin needs saves the queue, which empties it
    let upgraded = s.prepare_additions(&ops);
    let log0 = s.pending_log.len();
    let (verb, n) = if report.imported.is_empty() && !report.restored.is_empty() {
        ("Restore", report.restored.len())
    } else {
        ("Add", report.imported.len().max(1))
    };
    let committed = if ops.is_empty() {
        Ok(())
    } else {
        // (the copies this batch wrote are new files: adding them, or restoring a photo to one, waits for no Move's
        // claim, whatever they are named)
        let placing = Placing::new(s, std::mem::take(&mut batch.fresh));
        upgraded.and_then(|()| placing.0.commit(&format!("{verb} {n} Photo{}", if n == 1 { "" } else { "s" }), Op::Batch { ops }))
    };
    if let Err(e) = committed {
        // nothing was catalogued: take the moves back (their sources were never touched)
        placed.iter().for_each(|p| crate::import_move::rollback(&p.placed));
        return Err(e);
    }
    // A failed Restore must leave any verified duplicate available. Remove unused copies only
    // after the catalog publishes its choice, and only when their original identity still matches.
    for copy in batch.cleanup {
        if let Some(check) = prepared.restore_checks.get(&copy.owner) {
            cleanup.checks.insert(copy.owner, check.clone());
        }
        cleanup.copies.push(copy);
    }
    report_unverified_dng_paths(s, &mut report, unverified_dng_paths);

    // A failed catalog commit must not mark the source as complete.
    s.complete_watched_copies(finished);
    if !placed.is_empty() {
        finish_moves(s, placed, log0, &mut report, cleanup);
    }
    Ok(report)
}

/// Which of a new photo's settings hold an Auto white balance that a preset brought: the numbers of the photo the preset
/// was saved from. Each is replaced by the Auto of the photo's pixels, worked out on that settings' own conversion.
#[derive(Default)]
struct PresetAutos {
    /// The photo's settings.
    develop: bool,
    /// Its import look (a default preset's result).
    look: bool,
    /// The History steps (indexes) that carry the settings' white balance.
    steps: Vec<usize>,
}

impl PresetAutos {
    /// After the default preset and the sidecar: `p` has the import look the default preset gave, then the sidecar's
    /// settings (`sidecar_wb`: it states a white balance of its own; `sidecar_auto`: it selects Auto without numbers).
    fn after_defaults(look: LookDefaults<'_>, p: &Photo, sidecar_wb: bool, sidecar_auto: bool) -> Self {
        let mut autos = PresetAutos::default();
        let default_auto = look.preset(&p.meta.camera, p.develops_raw()).is_some_and(crate::presets::preset_brings_auto_wb);
        if default_auto && p.import_look.as_ref().is_some_and(|l| l.wb.mode == lightcraft_develop::WbMode::Auto) {
            autos.look = true;
            autos.develop = !sidecar_wb && p.develop.wb.mode == lightcraft_develop::WbMode::Auto;
        }
        if sidecar_auto && p.develop.wb.mode == lightcraft_develop::WbMode::Auto {
            autos.develop = true;
        }
        autos
    }

    /// After the import's own preset gave the photo settings `d`: its Auto replaces the settings' white balance; one
    /// that names other white balance numbers is the preset's own.
    fn after_preset(&mut self, preset: &lightcraft_develop::Preset, d: &lightcraft_develop::DevelopSettings) {
        if crate::presets::preset_brings_auto_wb(preset) && d.wb.mode == lightcraft_develop::WbMode::Auto {
            self.develop = true;
        } else if crate::presets::preset_names_wb(preset) {
            self.develop = false;
        }
    }

    /// The History step the photo's settings are about to be pushed as carries their white balance.
    fn note_step(&mut self, p: &Photo) {
        if self.develop {
            self.steps.push(p.history.len());
        }
    }

    /// Replace those Auto white balances by the photo's own, worked out on the thumbnail source the import's worker read
    /// ([`super::auto_read`]): nothing is decoded here. Each holder (the settings, the import look, a History step) is
    /// measured when the read is the source its own camera profile develops from; one without such a read keeps the
    /// preset's numbers.
    fn work_out(&self, s: &Session, p: &mut Photo, read: Option<&super::auto_read::AutoRead>) {
        use std::sync::Arc;
        if !(self.develop || self.look || !self.steps.is_empty()) {
            return;
        }
        let id = p.id.0;
        let own = |d: &Arc<lightcraft_develop::DevelopSettings>, p: &Photo, what: &str| {
            let mut d = (**d).clone();
            if !read.is_some_and(|r| r.apply(s, p, &mut d)) {
                log::warn!("Auto white balance on imported photo {id}: no read of the source its {what} develop from, the preset's numbers stay");
                return None;
            }
            Some(d.wb)
        };
        if self.develop
            && let Some(wb) = own(&p.develop, p, "settings")
        {
            Arc::make_mut(&mut p.develop).wb = wb;
        }
        if self.look
            && let Some(look) = p.import_look.clone()
            && let Some(wb) = own(&look, p, "import look")
            && let Some(look) = &mut p.import_look
        {
            Arc::make_mut(look).wb = wb;
        }
        // (a step recorded while the settings were on the preset's Auto keeps it even when the settings left it since)
        for i in &self.steps {
            if let Some(step) = p.history.get(*i).map(|st| st.settings.clone())
                && let Some(wb) = own(&step, p, "History step")
                && let Some(step) = p.history.get_mut(*i)
            {
                Arc::make_mut(&mut step.settings).wb = wb;
            }
        }
    }
}

/// A file's backup outcome into the report; the outcome again, for a Move to check before it removes
/// the original (`None`: no backup was asked for).
fn note_backup(report: &mut ImportReport, path: &str, stored: &str, backup: Option<Result<String, String>>) -> Option<Result<PathBuf, String>> {
    Some(match backup? {
        Ok(to) => {
            report.backups.push(BackupCopy { path: stored.to_string(), to: to.clone() });
            Ok(PathBuf::from(to))
        }
        Err(reason) => {
            report.backup_failed.push(Kept { path: path.to_string(), reason: reason.clone() });
            Err(reason)
        }
    })
}

/// A photo browsed in Local joins the library where it is, even in a Copy or Move import: with a
/// backup folder, the report says it has no backup copy.
fn note_no_backup_in_place(s: &Session, opts: &ImportOptions, id: PhotoId, report: &mut ImportReport) {
    if opts.backup.as_deref().is_some_and(|b| !b.trim().is_empty())
        && matches!(opts.mode, super::ImportMode::Copy | super::ImportMode::Move)
        && let Some(Source::File { path }) = s.catalog.photo(id).map(|p| &p.source)
    {
        let reason = "a photo browsed in Local is added where it is, so no backup copy was made".to_string();
        report.backup_failed.push(Kept { path: path.clone(), reason });
    }
}

/// A Move's photo placed at the destination: its catalog id, and its backup (where it was made, or
/// why it wasn't, so the source stays).
#[derive(Debug)]
struct MovePlaced {
    id: PhotoId,
    placed: crate::import_move::Placed,
    backup: Option<Result<PathBuf, String>>,
}

/// Move, after the commit: save the library, then hand the placed photos to [`ImportCleanup`], whose
/// [`MoveFiles`] removes each source whose destination is still intact. Nothing is removed when the
/// library can't be saved: saved is on disk, not just handed to the catalog log's thread, which
/// looks at the folder only when it writes (issue #3240), so the log is flushed first. No photo's
/// file is read here: the comparisons are the worker's (issue #5353).
fn finish_moves(s: &mut Session, placed: Vec<MovePlaced>, log0: usize, report: &mut ImportReport, cleanup: &mut ImportCleanup) {
    // (saving here clears the pending ops, so the sidecars `execute` would auto-write are written here)
    let auto: Vec<Op> = if s.xmp.auto_write { s.pending_log.get(log0..).map(<[Op]>::to_vec).unwrap_or_default() } else { Vec::new() };
    let before = s.pending_log.len();
    if let Err(e) = s.persist().and_then(|()| s.flush_log()) {
        for m in placed {
            let reason = format!("the library could not be saved ({e}): the original stays; the photo uses the copy at {}", m.placed.dst.display());
            report.kept.push(Kept { path: m.placed.src.to_string_lossy().to_string(), reason });
        }
        return;
    }
    // (the batch only adds its moved photos, which no sidecar follows: the sidecars written here are other photos')
    if s.pending_log.len() < before && !auto.is_empty() {
        s.auto_write_sidecars(&auto);
    }
    let moves = cleanup.moves.get_or_insert_with(|| {
        // from here on, an undo, a removal or a relink of these photos keeps their originals
        let (send, changes) = std::sync::mpsc::channel();
        s.move_changes.push(send);
        MoveFiles { placed: Vec::new(), library: std::sync::Arc::downgrade(&s.cleanup_identity), changes }
    });
    // (a change that takes one of these photos away, or gives any photo a file named like one of these, waits for the
    // claim)
    for m in &placed {
        s.move_waiting.photos.insert(m.id);
        s.move_waiting.names.insert(move_key(&m.placed.src.to_string_lossy()));
        s.move_waiting.copies.insert(normalize_import_path(&m.placed.dst.to_string_lossy()));
    }
    moves.placed.extend(placed);
}

/// The photos and the originals' file names of a Move's removals still to come, while any [`MoveFiles`] lives: a
/// catalog change that takes one of these photos away, gives a photo a file with one of these names (in any folder,
/// whatever the case: a symlinked folder, another mount or a case-insensitive card names the same file another way),
/// or relinks or renames any photo (a link of any name can lead to an original) waits for the claim
/// ([`Session::move_claim`]). The UI can't look at the drive to tell; the worker decides by file identity. Any other
/// change does not wait, nor do the copies the committing batch itself wrote (`placing`), nor restores to them.
#[derive(Debug, Default)]
pub(crate) struct MoveWaiting {
    pub(crate) photos: std::collections::HashSet<PhotoId>,
    pub(crate) names: std::collections::HashSet<String>,
    /// The files (as named) the batch being committed copied into the library: new files, never a waiting original.
    pub(crate) placing: std::collections::HashSet<String>,
    /// The copies of the photos whose originals wait (as named): a virtual copy of one has its file, no original.
    pub(crate) copies: std::collections::HashSet<String>,
}

impl MoveWaiting {
    pub(crate) fn clear(&mut self) {
        self.photos.clear();
        self.names.clear();
        self.placing.clear();
        self.copies.clear();
    }

    /// Might a photo with the file `path` refer to a waiting original (the same file name, whatever the folder or case)?
    pub(crate) fn names(&self, path: &str) -> bool {
        self.names.contains(&move_key(path)) && !self.placed(path)
    }

    /// Might a photo relinked or renamed to `path` refer to a waiting original? While any original waits, any path but
    /// a copy the batch being committed wrote might: a link of any name can lead to one.
    pub(crate) fn may_lead_to(&self, path: &str) -> bool {
        !self.names.is_empty() && !self.placed(path)
    }

    /// Is `path` a copy the batch being committed wrote, or the copy of a photo whose original waits?
    pub(crate) fn placed(&self, path: &str) -> bool {
        let path = normalize_import_path(path);
        self.placing.contains(&path) || self.copies.contains(&path)
    }
}

/// Marks the files the batch being committed wrote as [`MoveWaiting::placing`] for as long as it lives, and forgets
/// them when dropped, whatever way the commit ends.
struct Placing<'a>(&'a mut Session);

impl<'a> Placing<'a> {
    fn new(s: &'a mut Session, fresh: std::collections::HashSet<String>) -> Self {
        s.move_waiting.placing = fresh;
        Placing(s)
    }
}

impl Drop for Placing<'_> {
    fn drop(&mut self) {
        self.0.move_waiting.placing.clear();
    }
}

/// How [`MoveWaiting`] compares files: by file name only, case-folded.
fn move_key(path: &str) -> String {
    let path = normalize_import_path(path);
    path.rsplit(['/', '\\']).next().unwrap_or(&path).to_lowercase()
}

/// A file a photo was given since a Move's commit, as its worker looked at it with the claim let go.
#[derive(Debug)]
struct Reported {
    /// As named.
    path: String,
    /// Its file name, case-folded ([`move_key`]).
    key: String,
    /// Which file it leads to (`None`: it could not be looked at).
    id: Option<crate::import_move::FileId>,
    /// Its size and modification time, through links (`None`: they could not be read).
    look: Option<(u64, Option<std::time::SystemTime>)>,
    /// Nothing is there (it leads to no file, so to no original but, by name, one it names); `false` when it could be
    /// looked at, or the look failed another way (no permission, a drive not answering), when it might be any original.
    missing: bool,
}

impl Reported {
    fn look(path: &str) -> Reported {
        let (id, look, missing) = match std::fs::metadata(path) {
            Ok(m) => (Some(crate::import_move::FileId::from_meta(&m)), Some((m.len(), m.modified().ok())), false),
            Err(e) => (None, None, e.kind() == std::io::ErrorKind::NotFound),
        };
        Reported { path: normalize_import_path(path), key: move_key(path), id, look, missing }
    }
}

/// The size and modification time of the file `path` leads to (`None`: they could not be read).
fn size_and_time(path: &Path) -> Option<(u64, Option<std::time::SystemTime>)> {
    std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()))
}

/// At most this many rounds of resolving newly relinked paths before an original is kept (the library kept changing).
const MOVE_RESOLVE_ROUNDS: usize = 64;

/// Move: the originals of committed and saved batches, to remove once each copy (and its backup) is
/// compared again with them, while its photo is still in the same open library with the same file.
/// [`MoveFiles::run`] reads every file and touches no catalog: run it off the UI thread. Dropped
/// without running, it removes nothing.
#[derive(Debug)]
pub struct MoveFiles {
    placed: Vec<MovePlaced>,
    /// The session's claim: marked retired once the library is closed or another is opened (and gone once nothing
    /// else holds it).
    library: std::sync::Weak<crate::CleanupClaim>,
    /// The photos that left the library or their file since the commit, with the file each has now.
    changes: std::sync::mpsc::Receiver<(PhotoId, Option<String>)>,
}

/// What [`MoveFiles::run`] did.
#[derive(Debug, Default)]
pub struct MovesDone {
    pub moved: Vec<Moved>,
    pub kept: Vec<Kept>,
    /// How many of its originals the run is through with (removed or kept), whatever the sidecars did: after a panic
    /// that escaped it, the rest were left in place unchecked.
    pub checked: usize,
}

impl MoveFiles {
    /// The number of photos whose originals it may remove.
    pub fn len(&self) -> usize {
        self.placed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.placed.is_empty()
    }

    /// Remove each original whose copy, and backup when it has one, still holds the same bytes, and whose photo is
    /// still in the library that imported it, with the same file. Once `stopped` says so no further original is
    /// removed: the rest stay and are listed as kept.
    pub fn run(self, stopped: &dyn Fn() -> bool) -> MovesDone {
        let mut done = MovesDone::default();
        self.run_into(stopped, false, &mut done);
        done
    }

    /// [`MoveFiles::run`], recording into `done` as it goes, so a caller that catches a panic still knows what was
    /// removed. `claim_held`: this thread holds the library's claim throughout (the window's [`commit_prepared`]) and
    /// takes none of its own, so it never waits for one.
    pub fn run_into(self, stopped: &dyn Fn() -> bool, claim_held: bool, done: &mut MovesDone) {
        let MoveFiles { placed, library, changes } = self;
        let mut changed = std::collections::HashSet::new();
        // the files photos were given (relinked, renamed, added, restored) since the commit
        let mut reported: Vec<Reported> = Vec::new();
        // sidecars go once every photo is finished: a pair sharing one would keep it for each other
        let mut gone = Vec::new();
        for MovePlaced { id, placed: p, backup } in placed {
            let from = p.src.to_string_lossy().to_string();
            let removed = crate::guard::catch("import move", || {
                let stays = |why: &str| format!("{why}: the original stays; the photo uses the copy at {}", p.dst.display());
                if stopped() {
                    return Err(stays("the import was stopped before the original was removed"));
                }
                // a card is never wiped while the photo has one copy only: the backup is looked at again now,
                // as the destination is (a backup drive can be unplugged while the library is saved)
                let mut compared = match &backup {
                    Some(Err(why)) => return Err(stays(&format!("it has no backup copy ({why})"))),
                    Some(Ok(to)) => crate::import_move::backup_compared(&p, to).map_err(|why| stays(&format!("it has no backup copy ({why})")))?,
                    None => crate::import_move::Compared::default(),
                };
                compared.extend(crate::import_move::verify_copy(&p)?);
                // (resolved before the claim: the catalog's changes don't wait for this drive)
                let names: Vec<String> = [Some(p.src.clone()), std::fs::canonicalize(&p.src).ok()]
                    .into_iter()
                    .flatten()
                    .map(|n| normalize_import_path(&n.to_string_lossy()))
                    .collect();
                // which file the original is (the link itself, and the file it leads to): another photo's file is
                // compared by identity, as a folder link, another mount or a case-insensitive drive names it another way
                let original: Vec<crate::import_move::FileId> =
                    [crate::import_move::FileId::of(&p.src), crate::import_move::FileId::followed(&p.src)].into_iter().flatten().collect();
                if original.is_empty() {
                    return Err(stays("it could not be looked at again"));
                }
                let (key, look) = (move_key(&from), size_and_time(&p.src));
                // (unlinking the original never harms the photo's own copy: a virtual copy made of it since reports it)
                let own = normalize_import_path(&p.dst.to_string_lossy());
                let claim = library.upgrade().ok_or_else(|| stays("the library was closed or another one opened"))?;
                // the catalog's changes wait while the photo is checked and the original removed; the paths they name
                // are resolved with the claim let go, so they wait for no drive but the removal itself
                let mut rounds = 0;
                let held = loop {
                    // (it guards no data: one a caught panic poisoned still serializes)
                    let held = (!claim_held).then(|| claim.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                    if claim.retired() {
                        return Err(stays("the library was closed, or another library was opened"));
                    }
                    let mut fresh = Vec::new();
                    for (photo, path) in changes.try_iter() {
                        changed.insert(photo);
                        fresh.extend(path);
                    }
                    if fresh.is_empty() {
                        break held;
                    }
                    drop(held);
                    rounds += 1;
                    if rounds > MOVE_RESOLVE_ROUNDS {
                        return Err(stays("the library kept changing while the original was checked"));
                    }
                    reported.extend(fresh.iter().map(|path| Reported::look(path)));
                };
                if changed.contains(&id) {
                    return Err(stays("the photo was undone, removed or relinked in the library"));
                }
                let others = || reported.iter().filter(|r| r.path != own);
                // the same file: by name, by identity, or (keep when in doubt: another mount of a share has other
                // identities) by its file name, unless it is readable and differs from the original in size or time
                let same_name = |r: &Reported| r.key == key && !matches!((r.look, look), (Some(a), Some(b)) if a != b);
                if others().any(|r| names.contains(&r.path) || r.id.as_ref().is_some_and(|id| original.contains(id)) || same_name(r)) {
                    return Err(stays("another photo in the library uses it now"));
                }
                if others().any(|r| r.id.is_none() && !r.missing) {
                    return Err(stays("a file another photo in the library was given could not be looked at, so it might be this one"));
                }
                if stopped() {
                    return Err(stays("the import was stopped before the original was removed"));
                }
                let removed = crate::import_move::remove_source(&p, &compared);
                drop(held);
                removed
            });
            match removed {
                Ok(Ok(())) => {
                    let sidecars = p.sidecars.iter().map(|sc| sc.dst.to_string_lossy().to_string()).collect();
                    done.moved.push(Moved { from, to: p.dst.to_string_lossy().to_string(), sidecars });
                    gone.push((p, backup.and_then(Result::ok)));
                }
                Ok(Err(reason)) | Err(reason) => {
                    log::warn!("import: move {from}: {reason}");
                    done.kept.push(Kept { path: from, reason });
                }
            }
            done.checked += 1;
        }
        // (a removed photo's sidecars follow it even after a stop: they are compared the same way)
        for (p, backup) in &gone {
            match crate::guard::catch("import move", || crate::import_move::finish_sidecars(p, backup.as_deref())) {
                Ok(kept) => done.kept.extend(kept.into_iter().map(|(path, reason)| Kept { path, reason })),
                Err(why) => done.kept.extend(p.sidecars.iter().map(|sc| Kept { path: sc.src.to_string_lossy().to_string(), reason: why.clone() })),
            }
        }
    }
}

/// The current local time as ISO 8601 (`YYYY-MM-DDTHH:MM:SS`, UTC on targets without a clock
/// offset); for [`Session::clock`] on native hosts.
pub fn system_clock() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        local_civil(secs)
    }
    #[cfg(target_arch = "wasm32")]
    {
        "2026-01-01T00:00:00".to_string()
    }
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SS` (UTC), proleptic Gregorian.
pub fn civil(secs: i64) -> String {
    lightcraft_catalog::dates::civil(secs)
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SS` in the host's time zone: the local civil time every date
/// the catalog stores is in (`captured`, `imported`, an album's `created`, an edit's `edited`).
///
/// The offset is the one in force *at that instant*, not today's, so a photo from July keeps
/// summer time when it is read in January. A host whose zone cannot be read falls back to UTC, as
/// the web build does (issue #2284: a file with no capture date was dated by its modification time
/// in UTC, which put an evening photo on the next day).
#[cfg(not(target_arch = "wasm32"))]
pub fn local_civil(secs: i64) -> String {
    civil_in(secs, &system_zone())
}

/// The host's zone. It holds the whole rule set, so each instant still gets the offset that was in
/// force then. jiff keeps the zone it read for five minutes (a cheap shared handle, so an import
/// does not re-read the system database per file) and reads it again after that, so a host whose
/// zone is changed while LightCraft runs dates its files in the new zone from then on, not in the
/// one it started in.
#[cfg(not(target_arch = "wasm32"))]
fn system_zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::system()
}

/// [`local_civil`] in a given zone. `jiff::TimeZone::system` falls back to a zone that behaves
/// like UTC when the host has none to read, and an instant outside the range it can represent
/// (far outside the range of a file date) keeps its UTC reading rather than failing an import.
#[cfg(not(target_arch = "wasm32"))]
fn civil_in(secs: i64, zone: &jiff::tz::TimeZone) -> String {
    let offset = jiff::Timestamp::from_second(secs).map(|t| i64::from(zone.to_offset_info(t).offset().seconds())).unwrap_or(0);
    civil(secs.saturating_add(offset))
}

#[cfg(target_arch = "wasm32")]
pub fn local_civil(secs: i64) -> String {
    civil(secs)
}

/// The instant at which the host's zone reads `civil` (`YYYY-MM-DDTHH:MM:SS`): the inverse of
/// [`local_civil`]. Tests pin a file's modification time with it, so that an undated file takes
/// the local date they mean whatever zone the machine is in.
#[cfg(not(target_arch = "wasm32"))]
pub fn local_instant(civil: &str) -> Option<i64> {
    instant_in(civil, &system_zone())
}

/// [`local_instant`] in a given zone. `None` when the text is not a civil date-time, or when the
/// zone has no such moment: an hour a spring-forward removes is not a time anything happened at,
/// and jiff's ordinary conversion would answer with the instant an hour later, which reads back as
/// a different time and so is not an inverse at all. An hour a fall-back repeats takes the first
/// of the two.
#[cfg(not(target_arch = "wasm32"))]
fn instant_in(civil: &str, zone: &jiff::tz::TimeZone) -> Option<i64> {
    let when: jiff::civil::DateTime = civil.trim().parse().ok()?;
    let ambiguous = zone.to_ambiguous_zoned_datetime(when);
    match ambiguous.offset() {
        jiff::tz::AmbiguousOffset::Gap { .. } => None,
        _ => ambiguous.earlier().ok().map(|z| z.timestamp().as_second()),
    }
}

#[cfg(target_arch = "wasm32")]
pub fn local_instant(civil: &str) -> Option<i64> {
    lightcraft_catalog::dates::iso_seconds(civil)
}

// (the clock is the host's only natively: the web build's is UTC, and has no jiff)
#[cfg(all(test, not(target_arch = "wasm32")))]
mod clock_tests {
    use super::*;

    /// Issue #2284: an instant becomes the civil time the host's own zone shows for it, with the
    /// offset in force *then*. The reported case is a JPEG with no capture date whose modification
    /// time is 2026-10-18 20:15:11 in UTC-5: dated by `civil` it read 01:15 the next day.
    #[test]
    fn local_civil_reads_the_hosts_zone_at_that_instant() {
        let zone = jiff::tz::TimeZone::system();
        // the report, then one in each half of the year (so a zone with DST uses both offsets),
        // one on a year boundary, and one before the epoch
        for iso in ["2026-10-19T01:15:11Z", "2026-07-04T12:00:00Z", "2026-01-15T23:30:00Z", "2027-01-01T00:00:00Z", "1969-12-31T23:59:59Z"] {
            let secs = lightcraft_meta::DateTime::parse_iso(iso).expect("a test timestamp").unix_seconds();
            let zoned = jiff::Timestamp::from_second(secs).expect("in range").to_zoned_datetime(zone.clone());
            assert_eq!(local_civil(secs), zoned.strftime("%Y-%m-%dT%H:%M:%S").to_string(), "{iso}");
        }
    }

    /// The reported numbers, against a fixed UTC-5 zone, so they are checked on any host: a CI
    /// runner set to UTC would make the test above agree with itself and prove nothing.
    #[test]
    fn an_evening_in_utc_minus_5_stays_that_evening() {
        let secs = lightcraft_meta::DateTime::parse_iso("2026-10-19T01:15:11Z").expect("a test timestamp").unix_seconds();
        assert_eq!(civil(secs), "2026-10-19T01:15:11", "the UTC reading the file used to be dated by");
        let zone = jiff::tz::TimeZone::fixed(jiff::tz::offset(-5));
        assert_eq!(civil_in(secs, &zone), "2026-10-18T20:15:11");
        // and the other way, so the sign cannot be read backwards
        assert_eq!(civil_in(secs, &jiff::tz::TimeZone::fixed(jiff::tz::offset(2))), "2026-10-19T03:15:11");
    }

    /// `local_instant` undoes `local_civil`, so a fixture can pin a file to a local date.
    #[test]
    fn local_instant_is_the_inverse_of_local_civil() {
        for iso in ["2026-01-14T05:58:48", "2026-07-04T12:00:00", "2026-10-18T20:15:11"] {
            let secs = local_instant(iso).expect("a local instant");
            assert_eq!(local_civil(secs), iso);
        }
        assert_eq!(local_instant("not a date"), None);
    }

    /// The hour a spring-forward removes is no instant at all, so there is nothing to answer with:
    /// jiff's ordinary conversion returns the hour after the gap, which would pin a file to a time
    /// it does not read back as. The hour a fall-back repeats takes the first of the two.
    #[test]
    fn a_local_time_a_spring_forward_removed_has_no_instant() {
        let Ok(zone) = jiff::tz::TimeZone::get("America/New_York") else {
            lightcraft_testkit::skip!(System, "no IANA time zone database to read America/New_York from");
            return;
        };
        // 2026-03-08: 02:00 becomes 03:00, so nothing happened at 02:30
        assert_eq!(instant_in("2026-03-08T02:30:00", &zone), None);
        // the hours either side of the gap are ordinary, and round-trip
        for iso in ["2026-03-08T01:30:00", "2026-03-08T03:30:00"] {
            let secs = instant_in(iso, &zone).expect("either side of the gap");
            assert_eq!(civil_in(secs, &zone), iso);
        }
        // 2026-11-01: 02:00 becomes 01:00, so 01:30 happens twice; the first is the one in summer
        // time, 05:30 UTC, and it reads back as what was asked for
        let fold = instant_in("2026-11-01T01:30:00", &zone).expect("the repeated hour");
        assert_eq!(fold, lightcraft_meta::DateTime::parse_iso("2026-11-01T05:30:00Z").expect("a test timestamp").unix_seconds());
        assert_eq!(civil_in(fold, &zone), "2026-11-01T01:30:00");
    }

    /// Whatever the host's zone, what it produces is a date the rest of the catalog can read back,
    /// and it differs from UTC only by a whole number of minutes no larger than a real offset.
    #[test]
    fn local_civil_is_a_catalog_date_within_a_real_offset_of_utc() {
        let secs = lightcraft_meta::DateTime::parse_iso("2026-10-19T01:15:11Z").expect("a test timestamp").unix_seconds();
        let local = local_civil(secs);
        let read = lightcraft_catalog::dates::iso_seconds(&local).expect("a date the catalog can read");
        let shift = read - secs;
        assert_eq!(shift % 60, 0, "{local}");
        assert!(shift.abs() <= 18 * 3600, "{local}");
        assert_eq!(lightcraft_catalog::dates::normalize_iso(&local).as_deref(), Some(local.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn restore_preparation_keeps_the_verdict_for_a_reused_original_path() {
        let dir = crate::tests::TestDir::new("restore-worker-verdict");
        let original = dir.join("original.dng").to_string_lossy().into_owned();
        let incoming = dir.join("incoming.dng").to_string_lossy().into_owned();
        let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        std::fs::write(&original, &dng).unwrap();
        std::fs::write(&incoming, &dng).unwrap();
        let mut s = Session::new().with_fs();
        let opts = ImportOptions::default();
        let report = crate::import::import_with(&mut s, std::slice::from_ref(&original), &opts).unwrap();
        let id = PhotoId(report.imported[0]);
        s.catalog.apply(Op::SetDeleted { id, deleted: true }).unwrap();
        let hash = s.catalog.photo(id).unwrap().content_hash.clone().unwrap();
        std::fs::write(&original, b"a different file now occupies this path").unwrap();

        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let batch = job.prepare(std::slice::from_ref(&incoming), &std::sync::atomic::AtomicBool::new(false));
        let check = &batch.restore_checks[&id];
        let observed = restore_stamp(&original).unwrap();
        assert_eq!(check.content_matches(&original, &hash, observed), Some(false));
        assert_eq!(check.content_matches(&original, &hash, restore_stamp(&incoming).unwrap()), None);

        let report = commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
        assert_eq!(report.restored, [id.0]);
        assert_eq!(s.catalog.photo(id).unwrap().library_file(), Some(incoming.as_str()));
        assert_eq!(std::fs::read(original).unwrap(), b"a different file now occupies this path");
    }

    #[test]
    fn an_in_place_edit_before_capturing_the_dng_stamp_does_not_become_verified() {
        let dir = crate::tests::TestDir::new("changed-before-dng-stamp");
        let path = dir.join("output.dng");
        let bytes = b"verified contents";
        let hash = lightcraft_preview::hash_bytes(bytes).to_string();
        let (_, file) = lightcraft_catalog::safe_file::write_new_unique_open(&mut std::iter::once(path.clone()), bytes).unwrap();
        std::fs::write(&path, b"modified contents").unwrap();
        let output = CopyOutput::new(file, Some(&hash), &path.to_string_lossy());
        assert!(!output.is_current(&path.to_string_lossy(), Some(&hash)));
        assert_eq!(std::fs::read(&path).unwrap(), b"modified contents");
    }

    #[test]
    fn review_ordinary_dng_deduplicates_after_a_converted_output() {
        mixed_dng_outputs(true);
    }

    #[test]
    fn review_converted_output_deduplicates_after_an_ordinary_dng() {
        mixed_dng_outputs(false);
    }

    #[test]
    fn redundant_dng_is_kept_if_the_restored_source_changes() {
        let dir = crate::tests::TestDir::new("redundant-dng-after-restore");
        let path = dir.join("retained.dng").to_string_lossy().into_owned();
        let copy = dir.join("redundant.dng").to_string_lossy().into_owned();
        let content = b"verified DNG";
        let hash = lightcraft_preview::hash_bytes(content).to_string();
        std::fs::write(&path, content).unwrap();
        std::fs::write(&copy, content).unwrap();
        let output = CopyOutput::new(std::fs::File::open(&copy).unwrap(), Some(&hash), &copy);
        let mut s = Session::new();
        let id = s.catalog.alloc_photo_id();
        let mut photo = Photo::new(id, Source::File { path: path.clone() }, "retained.dng", "DNG", 1, 1, "");
        photo.content_hash = Some(hash.clone());
        photo.deleted = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let cleanup = RedundantCopy { path: copy.clone(), output: Some(output), hash: Some(hash.clone()), owner: id, owner_hash: Some(hash) };
        s.commit("Restore", Op::SetDeleted { id, deleted: false }).unwrap();
        let job = ImportCleanup { copies: vec![cleanup], ..Default::default() }.job(&mut s).unwrap();
        std::fs::write(path, b"replaced since restore").unwrap();
        let failures = std::thread::spawn(job).join().unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), content);
        assert_eq!(failures.len(), 1);
    }

    #[test]
    fn a_local_photo_can_acquire_the_redundant_output_before_cleanup() {
        let dir = crate::tests::TestDir::new("local-before-cleanup");
        let mut s = Session::new();
        let bytes = b"same pixels";
        let hash = lightcraft_preview::hash_bytes(bytes).to_string();
        let mut add = |name: &str, local| {
            let path = dir.join(name).to_string_lossy().into_owned();
            std::fs::write(&path, bytes).unwrap();
            let id = s.catalog.alloc_photo_id();
            let mut photo = Photo::new(id, Source::File { path: path.clone() }, name, "DNG", 1, 1, "");
            photo.content_hash = Some(hash.clone());
            photo.local = local;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            (id, path)
        };
        let (owner, _) = add("library.dng", false);
        let (_, path) = add("local.dng", true);
        let mut verify = |path: &str| {
            let output = CopyOutput::new(std::fs::File::open(path).unwrap(), Some(&hash), path);
            let copy = RedundantCopy { path: path.to_owned(), output: Some(output), hash: Some(hash.clone()), owner, owner_hash: Some(hash.clone()) };
            let job = ImportCleanup { copies: vec![copy], ..Default::default() }.job(&mut s).unwrap();
            assert!(job().is_empty());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        };
        verify(&path);
        #[cfg(unix)]
        {
            let alias = dir.join("alias");
            std::os::unix::fs::symlink(&*dir, &alias).unwrap();
            verify(&alias.join("local.dng").to_string_lossy());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_new_reference_during_cleanup_protects_only_its_output() {
        let dir = crate::tests::TestDir::new("cleanup-new-reference");
        let mut s = Session::new();
        let bytes = b"same pixels";
        let hash = lightcraft_preview::hash_bytes(bytes).to_string();
        let retained = dir.join("retained.dng");
        std::fs::write(&retained, bytes).unwrap();
        let owner = s.catalog.alloc_photo_id();
        let mut p = Photo::new(owner, Source::File { path: retained.to_string_lossy().into() }, "retained.dng", "DNG", 1, 1, "");
        p.content_hash = Some(hash.clone());
        s.commit("Import", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let copy = |name| {
            let path = dir.join(name).to_string_lossy().into_owned();
            std::fs::write(&path, bytes).unwrap();
            let output = CopyOutput::new(std::fs::File::open(&path).unwrap(), None, &path);
            RedundantCopy { path, output: Some(output), hash: Some(hash.clone()), owner, owner_hash: Some(hash.clone()) }
        };
        let copies = vec![copy("referenced.dng"), copy("unused.dng")];
        let work = ImportCleanup { copies, ..Default::default() }.job(&mut s).unwrap();
        let source = Source::File { path: dir.join("referenced.dng").to_string_lossy().into() };
        let p = Photo::new(s.catalog.alloc_photo_id(), source, "referenced.dng", "DNG", 1, 1, "");
        s.commit("Import another photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        assert!(work().is_empty());
        assert_eq!(std::fs::read(dir.join("referenced.dng")).unwrap(), bytes);
        assert!(!dir.join("unused.dng").exists());
    }

    /// Duplicate cleanup that takes the claim after the library was closed (the claim retired while it still held on
    /// to it): the redundant copy stays, as the library that knew it is gone.
    #[test]
    fn a_redundant_copy_stays_once_the_library_was_closed() {
        let dir = crate::tests::TestDir::new("cleanup-after-close");
        let mut s = Session::new().with_fs();
        s.open_library(dir.join("library"), false).unwrap();
        let bytes = b"same pixels";
        let hash = lightcraft_preview::hash_bytes(bytes).to_string();
        let retained = dir.join("retained.dng");
        std::fs::write(&retained, bytes).unwrap();
        let owner = s.catalog.alloc_photo_id();
        let mut p = Photo::new(owner, Source::File { path: retained.to_string_lossy().into() }, "retained.dng", "DNG", 1, 1, "");
        p.content_hash = Some(hash.clone());
        s.commit("Import", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let path = dir.join("unused.dng").to_string_lossy().into_owned();
        std::fs::write(&path, bytes).unwrap();
        let output = CopyOutput::new(std::fs::File::open(&path).unwrap(), None, &path);
        let copy = RedundantCopy { path: path.clone(), output: Some(output), hash: Some(hash.clone()), owner, owner_hash: Some(hash) };
        let claim = s.cleanup_claim();
        let work = ImportCleanup { copies: vec![copy], ..Default::default() }.job(&mut s).unwrap();
        s.close_library().unwrap();
        let failed = work();
        drop(claim);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the copy stays: {failed:?}");
        assert!(failed.iter().any(|(_, why)| why.contains("closed")), "{failed:?}");
    }

    #[test]
    fn cleanup_requires_the_owners_hash_at_reconciliation() {
        let dir = crate::tests::TestDir::new("relinked-owner");
        let retained = dir.join("current.dng");
        let copy = dir.join("original.dng").to_string_lossy().into_owned();
        std::fs::write(&retained, b"current").unwrap();
        std::fs::write(&copy, b"original").unwrap();
        let mut s = Session::new();
        let owner = s.catalog.alloc_photo_id();
        let mut photo = Photo::new(owner, Source::File { path: retained.to_string_lossy().into() }, "current.dng", "DNG", 1, 1, "");
        photo.content_hash = Some(lightcraft_preview::hash_bytes(b"current").to_string());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let hash = lightcraft_preview::hash_bytes(b"original").to_string();
        let output = CopyOutput::new(std::fs::File::open(&copy).unwrap(), Some(&hash), &copy);
        let item = RedundantCopy { path: copy.clone(), output: Some(output), hash: Some(hash.clone()), owner, owner_hash: Some(hash) };
        let work = ImportCleanup { copies: vec![item], ..Default::default() }.job(&mut s).unwrap();
        assert!(!work().is_empty());
        assert_eq!(std::fs::read(copy).unwrap(), b"original");
    }

    fn mixed_dng_outputs(converted_first: bool) {
        for copied in [false, true] {
            let dir = std::env::temp_dir().join(format!("lc-ready-dng-{converted_first}-{copied}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let raw = dir.join("input.orf");
            let original = dir.join("ordinary.dng");
            let converted = dir.join("converted.dng");
            let stored = if copied { dir.join("copied.dng") } else { original.clone() };
            std::fs::write(&raw, b"input raw").unwrap();
            for file in [&original, &converted, &stored] {
                std::fs::write(file, b"same DNG output").unwrap();
            }
            let info = ProbeInfo {
                kind: lightcraft_catalog::MediaKind::Raw,
                format: "DNG".into(),
                width: 2,
                height: 2,
                file_size: 15,
                content_hash: Some(lightcraft_preview::hash_bytes(b"same DNG output").to_string()),
                ..Default::default()
            };
            let ready = |path: PathBuf, stored: PathBuf, input_hash: Option<String>| {
                let generated_dng = input_hash.is_some();
                PreparedItem::Ready(Box::new(ReadyFile {
                    path: path.to_string_lossy().into(),
                    stored: stored.to_string_lossy().into(),
                    info: info.clone(),
                    input_hash,
                    generated_dng,
                    raw_left: None,
                    not_converted: None,
                    copy: (!same_import_file(&path.to_string_lossy(), &stored.to_string_lossy()))
                        .then(|| CopyOutput::new(std::fs::File::open(&stored).unwrap(), info.content_hash.as_deref(), &stored.to_string_lossy())),
                    sidecar: None,
                    placed: None,
                    backup: None,
                    written: Vec::new(),
                    auto_read: None,
                    scan: None,
                }))
            };
            let mut items =
                vec![ready(raw.clone(), converted.clone(), Some("input raw hash".into())), ready(dir.join("./ordinary.dng"), stored.clone(), None)];
            if !converted_first {
                items.reverse();
            }
            let mut s = Session::new();
            let opts = ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() };
            let r = commit_prepared(&mut s, &opts, "", Prepared { scanned: 2, items, ..Default::default() }).unwrap();
            assert!(r.failed.is_empty(), "{r:?}");
            assert_eq!((r.imported.len(), r.duplicates.len()), (1, 1), "{r:?}");
            assert_eq!(r.duplicates[0].existing, Some(r.imported[0]));
            assert_eq!(std::fs::read(&original).unwrap(), b"same DNG output", "an in-place original or alias is never removed");
            assert_eq!(std::fs::read(&raw).unwrap(), b"input raw");
            if !converted_first {
                assert!(!converted.exists(), "remove the redundant converted output");
            } else if copied {
                assert!(!stored.exists(), "remove the redundant copied output");
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
