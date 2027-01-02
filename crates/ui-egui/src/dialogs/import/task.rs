use super::scan::{busy_importing, importing, running};
use super::{ImportDialog, ImportUprightMode, ImportWarning, ImportWarningCode, LightcraftApp, Ordering, Value, json, recipe_items};
use crate::{auto_import_undo_tag, strip_auto_import_undo_tag};

/// Most files prepared in one frame in the browser build, the size of [`lightcraft_engine::import::batch_size`] there.
/// The build has no worker, so [`lightcraft_engine::import::ImportJob::prepare_files`] runs on the UI thread, and a
/// file may end with a thumbnail decode for Auto white balance. A frame prepares files one at a time (files that share
/// a stem together, [`stem_groups`]) until [`FRAME_BUDGET`] is spent or this many are done, and the files of one frame
/// join the catalog together.
#[cfg(target_arch = "wasm32")]
const BATCH: usize = 8;

/// Identifies one Auto Import while it tags its own undo steps (see [`ImportTask::undo_group`]).
static NEXT_UNDO_GROUP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Key of the stem a file maps to (the path without its extension, case-insensitive, folding `\` to `/` on
/// Windows-style paths to match [`lightcraft_engine::sidecar`]'s stem grouping).
fn stem_key(path: &str) -> String {
    let sep = |c: u8| c == b'\\' || c == b'/';
    let bytes = path.as_bytes();
    let windows = matches!(bytes, &[d, b':', s, ..] if d.is_ascii_alphabetic() && sep(s)) || matches!(bytes, &[a, b, ..] if sep(a) && sep(b));
    let folded: std::borrow::Cow<'_, str> = if windows && path.contains('\\') { path.replace('\\', "/").into() } else { path.into() };
    std::path::Path::new(folded.as_ref()).with_extension("").to_string_lossy().to_lowercase()
}

/// `files` in groups that share a stem (the path without its extension, case-insensitive), in the order each group first
/// appears. A group is prepared in one call, so a JPEG or TIFF listed before its raw does not take the raw's stem
/// sidecar: a later call can't take it back ([`lightcraft_engine::import::ImportJob::prepare_files`]).
pub(super) fn stem_groups(files: Vec<String>) -> std::collections::VecDeque<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in files {
        let g = *at.entry(stem_key(&f)).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(f);
    }
    groups.into()
}

/// Pack whole [`stem_groups`] into batches of up to `batch_size` files (at least 1) without splitting any group across
/// two batches. A single group larger than `batch_size` stays intact as its own batch.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(super) fn stem_batches(files: Vec<String>, batch_size: usize) -> Vec<Vec<String>> {
    let target = batch_size.max(1);
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    for group in stem_groups(files) {
        if !batch.is_empty() && batch.len().saturating_add(group.len()) > target {
            batches.push(std::mem::take(&mut batch));
        }
        batch.extend(group);
        if batch.len() >= target {
            batches.push(std::mem::take(&mut batch));
        }
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// Time a frame may spend preparing files in the browser: under a 16.7 ms frame at 60 Hz, leaving room for drawing.
/// A frame overruns it by at most one group of files; files that decode nothing take 8 per frame.
#[cfg(target_arch = "wasm32")]
const FRAME_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

/// A running import (see the module docs). The file-system work — expanding folders, probing,
/// reading sidecars, copying or placing files — runs on a worker thread
/// ([`lightcraft_engine::import::ImportJob`]); each batch it readies is added to the catalog on the
/// UI thread between frames, so a slow drive never stalls the window.
#[derive(Debug, Default)]
pub struct ImportTask {
    /// Files and folders to import (handed to the worker when the task starts).
    queue: Vec<String>,
    pub total: usize,
    pub done: usize,
    pub(super) params: Value,
    /// What the review that started this import listed, for its job.
    listed: Option<lightcraft_engine::import::ListedFolders>,
    /// What a copy waits for before it starts.
    check: Option<CopyCheck>,
    pub imported: usize,
    /// Brought back from Recently Deleted (`onDeleted: restore`).
    pub restored: usize,
    pub duplicates: usize,
    /// The library photos the skipped duplicates match (shown when nothing new was added).
    existing: Vec<u64>,
    pub failed: usize,
    /// Photos in batches the library failed to add as a whole (the files themselves are fine): new ones, and deleted
    /// ones it would have restored (a set: files in several batches can match one).
    refused: usize,
    refused_restores: std::collections::HashSet<u64>,
    /// The first reason for that.
    refusal: Option<String>,
    /// The first reason of a refused batch that had no photo to add or restore (it only confirmed duplicates, say), so
    /// that nothing counts it.
    refusal_alone: Option<String>,
    /// The first failed save after the library had taken a batch (its changes not on disk yet). The batch need not have
    /// added a photo: it may only have confirmed duplicates.
    after_adding: Option<String>,
    /// The first other error after the library had taken a batch (the destination album deleted during the import, say).
    step_failed: Option<String>,
    /// Automatic copies the destination could not take (files still unfinished after their commit).
    /// A non-photo in the watched folder fails its probe but is skipped on purpose, so it is not counted.
    placement_failed: usize,
    /// The first failed automatic copy, with its recovery instructions.
    auto_error: Option<(String, String)>,
    /// Move: originals moved, and sources left in place (reported by the engine with a reason).
    pub moved: usize,
    pub kept: usize,
    /// With a backup folder: photos backed up, and photos imported without a backup copy.
    pub backed_up: usize,
    pub no_backup: usize,
    /// Photos that kept their own profile: the import's preset names one made for another camera (`keptOwnProfile`).
    pub kept_own_profile: usize,
    /// Structured diagnostics from foreign XMP develop settings.
    pub warnings: Vec<ImportWarning>,
    /// Copy as DNG: why each raw was copied as it is instead.
    not_converted: Vec<String>,
    /// Why each imported photo that converts a negative has no measurement of its scan.
    not_measured: Vec<String>,
    undo0: usize,
    /// Auto Import: marks its undo entries so the end folds only its own steps, even when another
    /// caller committed in between (and even when the history is at its cap).
    undo_group: Option<u64>,
    first: Option<u64>,
    /// Reading a folder for the Local view: the photos stay out of the library, and nothing is
    /// selected or announced as added.
    pub(super) browse: bool,
    /// Cancel was pressed: no further files are started; batches already readied are added.
    pub cancelled: bool,
    /// Auto Import (the watched folder): the selection stays as it is, a short toast when done.
    auto: bool,
    /// Auto Import: the selection to keep.
    keep_selection: Option<lightcraft_engine::Selection>,
    /// The selection and source as the import last left them: a change between frames is the
    /// user choosing another photo or view, which the end of the import doesn't take away.
    left: Option<(lightcraft_engine::Selection, lightcraft_engine::LibrarySource)>,
    /// The user chose another photo or view while the import ran.
    moved_on: bool,
    run: Option<ImportRun>,
    cleanup: lightcraft_engine::import::ImportCleanup,
    cleanup_started: bool,
    cleanup_warning: bool,
    #[cfg(not(target_arch = "wasm32"))]
    cleanup_result: Option<std::sync::mpsc::Receiver<usize>>,
    /// The import's row in the activity stack (its ✕ and `activity.cancel` set the run's cancel flag).
    guard: Option<lightcraft_engine::activity::TaskGuard>,
}

/// A copy starts once the library's drive has said that it takes writes, and the library is in a format that can hold the
/// photos. The review comes back if either fails.
#[derive(Debug)]
struct CopyCheck {
    /// The question to the drive (`None`: answered).
    writes: Option<lightcraft_catalog::WriteCheck>,
    opts: lightcraft_engine::import::ImportOptions,
    upgrading: bool,
    /// Why the copy can't start, while an upgrade of the library is still under way.
    refused: Option<String>,
    review: Box<ImportDialog>,
}

impl CopyCheck {
    /// The outcome, once there is one (never waits for the drive).
    fn poll(&mut self, session: &mut lightcraft_engine::Session) -> Option<Result<(), String>> {
        if let Some(why) = self.refused.take() {
            return Some(Err(why));
        }
        if let Some(writes) = &self.writes {
            // (an upgrade that ends before the drive answers still tells whether it went through)
            self.upgrading |= session.upgrade_under_way_for(&self.opts);
            if let Err(e) = writes.poll()? {
                return Some(Err(e.to_string()));
            }
            self.writes = None;
        }
        match session.upgrade_for_import(&self.opts, &mut self.upgrading) {
            Ok(done) => done.then_some(Ok(())),
            Err(e) => Some(Err(e.to_string())),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AutoRetries {
    library: u64,
    files: std::collections::HashMap<String, Retry>,
}

#[derive(Clone, Debug, Default)]
struct Retry {
    after: f64,
    delay: f64,
    notice: Option<String>,
}

impl AutoRetries {
    fn for_library(&mut self, session: &lightcraft_engine::Session) {
        if self.library != session.library_generation() {
            self.library = session.library_generation();
            self.files.clear();
        }
    }

    /// Retry once on the next scan, then wait longer between attempts. Announce
    /// each new failure without repeating a toast for an unchanged arrival.
    fn record(&mut self, paths: Vec<String>, session: &lightcraft_engine::Session, now: f64, detail: Option<&(String, String)>) -> bool {
        self.for_library(session);
        let mut new = false;
        for path in paths {
            let reason = detail.filter(|(file, _)| file == &path).map(|(_, reason)| reason);
            let retry = self.files.entry(path).or_default();
            new |= retry.delay == 0.0;
            if let Some(reason) = reason
                && retry.notice.as_ref() != Some(reason)
            {
                new = true;
                retry.notice = Some(reason.clone());
            }
            retry.after = now + retry.delay;
            retry.delay = (retry.delay * 2.0).clamp(30.0, 300.0);
        }
        new
    }

    /// A file that disappeared, changed size or completed loses its delay.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn filter(&mut self, listing: &mut Vec<(String, u64)>, session: &lightcraft_engine::Session, now: f64) {
        self.for_library(session);
        if self.files.is_empty() {
            return;
        }
        let mut previous = std::mem::take(&mut self.files);
        listing.retain(|(path, size)| {
            if let Some(retry) = previous.remove(path)
                && session.auto_import_seen.get(path) == Some(size)
            {
                let ready = now >= retry.after;
                self.files.insert(path.clone(), retry);
                return ready;
            }
            true
        });
    }
}

impl ImportTask {
    // Keep this import in the activity stack while the worker checks the
    // retained files and removes unused copies. No network reads on tick.
    fn cleanup_done(&mut self, session: &mut lightcraft_engine::Session) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(rx) = &self.cleanup_result {
            match rx.try_recv() {
                Ok(failed) => self.cleanup_warning = failed != 0,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    log::warn!("import cleanup worker stopped before reporting");
                    self.cleanup_warning = true;
                }
            }
            return true;
        }
        let Some(job) = std::mem::take(&mut self.cleanup).job(session) else { return true };
        let work = move || {
            let failures = job();
            for (path, reason) in &failures {
                log::warn!("import: kept {path}: {reason}");
            }
            failures.len()
        };
        #[cfg(target_arch = "wasm32")]
        {
            self.cleanup_warning = work() != 0;
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            if let Err(e) = std::thread::Builder::new().name("lc-import-cleanup".into()).spawn(move || {
                let _ = tx.send(work());
            }) {
                log::warn!("import: could not start duplicate cleanup: {e}");
                self.cleanup_warning = true;
                return true;
            }
            self.cleanup_result = Some(rx);
            false
        }
    }

    /// Whether it has its row in the activity list yet (it gets one on its first tick).
    pub fn listed(&self) -> bool {
        self.guard.is_some()
    }

    /// An import of `paths` (files or folders) with `library.import` params (without `paths`).
    pub fn new(paths: Vec<String>, params: Value, undo0: usize, browse: bool) -> Self {
        ImportTask { total: paths.len(), queue: paths, params, undo0, browse, ..Default::default() }
    }

    /// An Auto Import (see [`ImportTask::auto`]).
    pub fn auto(mut self) -> Self {
        self.auto = true;
        self.undo_group = Some(NEXT_UNDO_GROUP.fetch_add(1, Ordering::Relaxed));
        self
    }

    /// `{done, total, imported, cancelled}` for `ui.inspect`.
    pub fn status(&self) -> Value {
        json!({"done": self.done, "total": self.total, "imported": self.imported, "cancelled": self.cancelled})
    }
}

/// Where an import's batches are readied: a worker thread, or (browser build: no threads, and no
/// slow drives) inline, one batch per frame.
enum Runner {
    #[cfg(not(target_arch = "wasm32"))]
    Thread(std::sync::mpsc::Receiver<lightcraft_engine::import::Prepared>),
    #[cfg(target_arch = "wasm32")]
    Inline { job: Box<lightcraft_engine::import::ImportJob>, queue: Vec<String>, files: Option<std::collections::VecDeque<Vec<String>>> },
}

struct ImportRun {
    runner: Runner,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    opts: lightcraft_engine::import::ImportOptions,
    now: String,
    album: Option<u64>,
    album_name: Option<String>,
}

impl std::fmt::Debug for ImportRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportRun").field("cancel", &self.cancel.load(Ordering::Relaxed)).finish()
    }
}

impl Drop for ImportRun {
    /// A dropped import (replaced, or the app closing) stops its worker at the next file.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl ImportRun {
    fn start(
        job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        album: Option<u64>,
        album_name: Option<String>,
        ctx: &egui::Context,
    ) -> Result<Self, String> {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (total, done) = (job.total.clone(), job.done.clone());
        let (opts, now) = (job.opts.clone(), job.now().to_string());
        let runner = Self::spawn(job, queue, cancel.clone(), ctx)?;
        Ok(ImportRun { runner, cancel, total, done, opts, now, album, album_name })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn(
        mut job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ctx: &egui::Context,
    ) -> Result<Runner, String> {
        // (bounded: the worker waits while the UI has batches to commit, so the reads and copies it holds stay a few batches)
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let ctx = ctx.clone();
        let work = move || {
            let files = job.expand(&queue);
            for batch in stem_batches(files, lightcraft_engine::import::batch_size()) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let prepared = match lightcraft_engine::guard::catch("import", || job.prepare_files(batch, &cancel)) {
                    Ok(p) => p,
                    Err(_) => break, // logged; the files readied so far are added
                };
                if let Err(unsent) = tx.send(prepared) {
                    // the import was dropped: nothing will add these, so take back what a Move placed
                    unsent.0.rollback();
                    break;
                }
                ctx.request_repaint();
            }
            ctx.request_repaint();
        };
        std::thread::Builder::new().name("lc-import".into()).spawn(work).map(|_| Runner::Thread(rx)).map_err(|e| format!("could not start: {e}"))
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn(
        job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        _cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        _ctx: &egui::Context,
    ) -> Result<Runner, String> {
        Ok(Runner::Inline { job: Box::new(job), queue, files: None })
    }

    /// Readied batches (at most a few per frame). `None` once the worker is done.
    fn next_batches(&mut self) -> Option<Vec<lightcraft_engine::import::Prepared>> {
        match &mut self.runner {
            #[cfg(not(target_arch = "wasm32"))]
            Runner::Thread(rx) => {
                let mut out = Vec::new();
                while out.len() < 4 {
                    match rx.try_recv() {
                        Ok(p) => out.push(p),
                        Err(std::sync::mpsc::TryRecvError::Empty) => return Some(out),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return if out.is_empty() { None } else { Some(out) },
                    }
                }
                Some(out)
            }
            #[cfg(target_arch = "wasm32")]
            Runner::Inline { job, queue, files } => {
                if self.cancel.load(Ordering::Relaxed) {
                    return None;
                }
                if files.is_none() {
                    *files = Some(stem_groups(job.expand(queue)));
                    return Some(Vec::new());
                }
                let Some(files) = files.as_mut() else { return None };
                if files.is_empty() {
                    return None;
                }
                let start = web_time::Instant::now();
                // one commit per frame: the files prepared in it join the catalog together
                let mut out = lightcraft_engine::import::Prepared::default();
                let mut n = 0;
                while n < BATCH && (n == 0 || start.elapsed() < FRAME_BUDGET) {
                    let Some(group) = files.pop_front() else { break };
                    n += group.len();
                    // (files that share a stem go in one call, so a raw keeps its stem sidecar from a TIFF listed before it)
                    out.absorb(job.prepare_files(group, &self.cancel));
                }
                Some(vec![out])
            }
        }
    }
}

/// Start importing the dialog's checked files (the dialog's OK / `ui.dialog.confirm`). Refused while another
/// import runs: replacing `app.import` would stop its worker.
pub fn start(app: &mut LightcraftApp, d: &ImportDialog) -> Result<Value, String> {
    busy_importing(app)?;
    // a Lightroom catalog import owns the catalog until it ends (its photos may share a file's content), as for a drop
    if app.lightroom.is_some() {
        return Err(crate::i18n::tr("Finish Lightroom catalog import before adding photos").to_string());
    }
    if !d.in_library(app) {
        return Err("another library was opened since the photos were scanned: nothing was imported".into());
    }
    // a browse scan that finishes starts its own import, replacing this one
    if importing(app) || app.scan.as_ref().is_some_and(|t| t.browse) {
        return Err(crate::i18n::tr("An import is running").to_string());
    }
    let queue = d.selected_paths();
    if queue.is_empty() {
        return Err("no photos selected".into());
    }
    let undo0 = app.session.undo.len();
    let mode = match (d.copy, d.move_files) {
        (false, _) => "add",
        (true, false) => "copy",
        (true, true) => "move",
    };
    let mut params = json!({"mode": mode, "keywords": d.keywords()});
    if !d.recipe.is_empty() {
        params["recipe"] = recipe_items(&d.recipe);
    }
    if !d.on_deleted.is_empty() {
        params["onDeleted"] = json!(d.on_deleted);
    }
    if let Some(a) = d.album {
        params["album"] = json!(a);
    }
    if !d.preset.is_empty() {
        params["preset"] = json!(d.preset);
    }
    if !d.metadata_preset.is_empty() {
        params["metadataPreset"] = json!(d.metadata_preset);
    }
    if d.copy {
        if !d.destination.trim().is_empty() {
            params["destination"] = json!(d.destination.trim());
        }
        if let Some(o) = d.organize_param()? {
            params["organize"] = json!(o);
        }
        if d.organize != "flat" && d.missing_date != lightcraft_engine::import::MissingDate::File {
            params["missingDate"] = json!(d.missing_date);
        }
        if !d.rename.trim().is_empty() {
            params["rename"] = json!(d.rename.trim());
            params["renameStart"] = json!(1);
        }
        if d.needs_event(app) {
            if d.event.trim().is_empty() {
                return Err(crate::i18n::tr("Enter an event name for this import.").to_owned());
            }
            params["event"] = json!(d.event.trim());
        }
        if d.dng && !d.move_files {
            params["dng"] = json!(true);
        }
        if !d.backup.trim().is_empty() {
            params["backup"] = json!(d.backup.trim());
        }
    }
    let new_album = d.new_album.as_deref().map(str::trim).filter(|_| d.album.is_none());
    if new_album == Some("") {
        return Err(crate::i18n::tr("Enter a name for the new album.").to_owned());
    }
    // (the album is made with the first photos, so an import that is refused leaves none)
    if let Some(name) = new_album {
        params["albumName"] = json!(name);
    }
    let mut check = params.clone();
    check["paths"] = json!(queue);
    let opts = lightcraft_engine::cmd::library::import_params(&app.session, &check).map_err(|e| e.to_string())?.opts;
    // (nothing is copied or moved for a library that can't be saved: if the app ended, no library would know the files)
    let check = if d.copy { app.session.check_catalog_saves().map_err(|e| e.to_string())? } else { None };
    let total = queue.len();
    let mut task = ImportTask::new(queue, params, undo0, false);
    task.listed = app.review_listed.take();
    task.check = check.map(|writes| CopyCheck { writes: Some(writes), opts, upgrading: false, refused: None, review: Box::new(d.clone()) });
    app.import = Some(task);
    app.renderer.forget_imports();
    Ok(json!({"importing": total}))
}

/// Start importing `paths` (files or folders) in the background, e.g. dropped on the window.
pub fn start_paths(app: &mut LightcraftApp, paths: Vec<String>) -> Result<Value, String> {
    busy_importing(app)?;
    if running(app) {
        return Err(crate::i18n::tr("An import is running").to_string());
    }
    let undo0 = app.session.undo.len();
    let total = paths.len();
    app.import = Some(ImportTask::new(paths, json!({"mode": "add"}), undo0, false));
    Ok(json!({"importing": total}))
}

/// The import looks at `check` again in a moment, and has its row in the activity list until then.
fn wait_for_check(app: &mut LightcraftApp, ctx: &egui::Context, mut task: ImportTask, check: CopyCheck) {
    let start = || app.session.activity.start("import", "Importing", lightcraft_engine::activity::Cancel::Flag(Default::default()));
    task.guard.get_or_insert_with(start);
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    task.check = Some(check);
    app.import = Some(task);
}

/// An import that won't start stays until the library's upgrade is done, and with it its row and what an import refuses
/// (`can_switch_library`): a switch would wait for the drive on the window's thread.
fn stay_for_upgrade(app: &mut LightcraftApp, ctx: &egui::Context, task: ImportTask, check: CopyCheck) {
    wait_for_check(app, ctx, task, check);
    if let Some(guard) = app.import.as_ref().and_then(|task| task.guard.as_ref()) {
        guard.label("Updating the library to the current format");
        guard.set_cancellable(false);
    }
}

/// Advance the import in progress (called every frame): start its worker, then add the batches it
/// has readied to the catalog.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(mut task) = app.import.take() else { return };
    if let Some(mut check) = task.check.take() {
        // (before the answer: both can have come since the last frame)
        if task.guard.as_ref().is_some_and(|g| g.is_cancelled()) {
            task.cancelled = true;
            if app.session.upgrade_under_way() {
                stay_for_upgrade(app, ctx, task, check);
            } else {
                finish(app, ctx, task);
            }
            return;
        }
        match check.poll(&mut app.session) {
            None => {
                wait_for_check(app, ctx, task, check);
                return;
            }
            Some(Err(e)) if app.session.upgrade_under_way() => {
                check.refused = Some(e);
                stay_for_upgrade(app, ctx, task, check);
                return;
            }
            Some(Err(e)) => {
                log::warn!("import: the library can't be saved: {e}");
                app.toast(ctx, crate::i18n::tr_format!("Import failed: {e}", e = e));
                // (what was chosen in the review is still there for another try)
                app.review_pending_listed = task.listed.take();
                app.review_pending = Some(crate::state::Dialog::Import { opts: check.review });
                return;
            }
            // (what was edited while this waited stays its own undo step)
            Some(Ok(())) => task.undo0 = app.session.undo.len(),
        }
    }
    if task.run.is_none() {
        if task.browse {
            // A folder browsed meanwhile joins the view once the synchronize is over: each would ready its files
            // against the library as it was, so both could add the same file.
            if busy_importing(app).is_err() {
                app.import = Some(task);
                return;
            }
            // (what the synchronize did while this waited stays its own undo step)
            task.undo0 = app.session.undo.len();
        }
        let mut p = task.params.clone();
        p["paths"] = json!(task.queue);
        let started = lightcraft_engine::cmd::library::import_params(&app.session, &p)
            .and_then(|req| Ok((lightcraft_engine::import::ImportJob::new(&mut app.session, req.opts)?, req.album, req.album_name)))
            .map(|(job, album, name)| {
                (
                    match task.listed.take() {
                        Some(l) => job.with_listed(l),
                        None => job,
                    },
                    album,
                    name,
                )
            })
            .map_err(|e| e.to_string())
            .and_then(|(job, album, name)| ImportRun::start(job, std::mem::take(&mut task.queue), album, name, ctx));
        if task.auto {
            task.keep_selection = Some(app.session.selection.clone());
        }
        match started {
            Ok(run) => {
                let label = if task.browse { "Reading folder" } else { "Importing" };
                let guard = app.session.activity.start("import", label, lightcraft_engine::activity::Cancel::Flag(run.cancel.clone()));
                if task.auto {
                    // the watched folder started it, not the person: it does not keep the Mac awake
                    guard.set_automatic();
                }
                task.guard = Some(guard);
                task.run = Some(run);
            }
            Err(e) => {
                let unfinished = app.session.finish_auto_import(task.params["watchBatch"].as_u64());
                if !unfinished.is_empty() && !app.auto_import_retries.record(unfinished, &app.session, app.tick_now(), None) {
                    return;
                }
                log::warn!("import: {e}");
                app.toast(ctx, crate::i18n::tr_format!("Import failed: {e}", e = e));
                return;
            }
        }
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let Some(run) = task.run.as_mut() else { return };
    // While Move Files to Trash is at work, the readied batches wait here and go in afterwards: a
    // batch may restore a photo whose file is leaving.
    let batches = if app.trash_run.is_some() { Some(Vec::new()) } else { run.next_batches() };
    let finished = batches.is_none();
    // (here the frames do the work, so the next one follows at once)
    #[cfg(target_arch = "wasm32")]
    if !finished {
        ctx.request_repaint();
    }
    if task.left.as_ref().is_some_and(|(sel, source)| *sel != app.session.selection || *source != app.session.source) {
        task.moved_on = true;
    }
    for prepared in batches.into_iter().flatten() {
        commit_batch(app, &mut task, prepared);
        // arriving photos don't take over the selection
        if let Some(sel) = &task.keep_selection {
            app.session.selection = sel.clone();
        }
        // a Local folder still on screen: its first photo becomes active once there is one (#1447)
        if task.browse && app.session.source == lightcraft_engine::LibrarySource::Folder {
            app.session.keep_active_in_view();
        }
    }
    task.left = Some((app.session.selection.clone(), app.session.source));
    if let Some(run) = &task.run {
        task.total = run.total.load(Ordering::Relaxed).max(task.total);
        task.done = run.done.load(Ordering::Relaxed);
    }
    if let Some(guard) = &task.guard {
        guard.progress(task.done as u64, task.total as u64);
        // ✕ in the stack (or `activity.cancel`): no further files are started
        if guard.is_cancelled() {
            task.cancelled = true;
        }
    }
    if finished && !task.cleanup_started {
        // Close the import undo group before the user can edit during cleanup.
        close_undo_group(app, &task);
        task.cleanup_started = true;
        if let Some(guard) = &task.guard {
            guard.set_cancellable(false);
        }
    }
    if !finished || !task.cleanup_done(&mut app.session) {
        app.import = Some(task);
        return;
    }
    finish(app, ctx, task);
}

/// Run one import's catalog commits, marking its new undo entries when it is an Auto Import.
/// `Session::commits` counts every commit, including those the full history drops, so the new
/// entries are exactly the last `commits - before` entries.
fn commit_tracked<T>(app: &mut LightcraftApp, group: Option<u64>, f: impl FnOnce(&mut lightcraft_engine::Session) -> T) -> T {
    let before = app.session.commits();
    let result = f(&mut app.session);
    let Some(group) = group else { return result };
    let new = app.session.commits().wrapping_sub(before) as usize;
    let tag = auto_import_undo_tag(group);
    for entry in app.session.undo.iter_mut().rev().take(new) {
        entry.label.push_str(&tag);
    }
    result
}

/// Add one readied batch to the catalog (an undo step merged into the import's at the end).
fn commit_batch(app: &mut LightcraftApp, task: &mut ImportTask, prepared: lightcraft_engine::import::Prepared) {
    let Some(run) = task.run.as_ref() else { return };
    let n = prepared.len();
    let unreadable = prepared.unreadable();
    let (opts, now, album, album_name) = (&run.opts, run.now.as_str(), run.album, run.album_name.clone());
    // (kept outside the command, which can still fail when the photos are in the library already)
    let (mut added, mut attempted) = (None, None);
    let r = commit_tracked(app, task.undo_group, |s| {
        s.execute_fn("library.import", |s| {
            let report = lightcraft_engine::import::commit_batch(s, opts, now, prepared, &mut task.cleanup).map_err(|refused| {
                attempted = Some(refused.report);
                refused.error
            })?;
            added = serde_json::to_value(&report).ok();
            let v = lightcraft_engine::cmd::library::import_batch_done(s, report, album, album_name.as_deref())?;
            added = Some(v.clone());
            Ok(v)
        })
    });
    match (r, added) {
        (Ok(v), _) => note_report(app, task, &v),
        (Err(e), Some(v)) if !task.auto => {
            log::warn!("import: after adding the photos: {e}");
            note_report(app, task, &v);
            if matches!(e, lightcraft_engine::EngineError::NotSaved(_)) {
                task.after_adding.get_or_insert_with(|| e.to_string());
            } else {
                task.step_failed.get_or_insert_with(|| e.to_string());
                // (a command that failed already doesn't return its save's error too)
                if let Some((_, why)) = app.session.unsaved_catalog() {
                    task.after_adding.get_or_insert_with(|| why.to_string());
                }
            }
        }
        (Err(e), _) => {
            log::warn!("import: {e}");
            if task.auto {
                task.failed += n;
                task.placement_failed += n;
            } else {
                let why = e.to_string();
                task.refusal.get_or_insert_with(|| why.clone());
                // (no report: the commit didn't get as far as looking at the files, so only the ones that failed to be
                // read are known)
                let Some(report) = attempted else {
                    task.failed += unreadable;
                    task.refused += n - unreadable;
                    if n == unreadable {
                        task.refusal_alone.get_or_insert(why);
                    }
                    return;
                };
                // a batch that would have added no photo (duplicates confirmed, say) is refused without a photo to count
                if report.imported.is_empty() && report.restored.is_empty() {
                    task.refusal_alone.get_or_insert(why);
                }
                task.refused += report.imported.len();
                task.refused_restores.extend(report.restored);
                task.failed += report.failed.len();
                task.duplicates += report.duplicates.len();
                // (one can match a photo of the refused batch itself, which doesn't exist)
                let known = |id: &u64| app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).is_some();
                task.existing.extend(report.duplicates.iter().filter_map(|d| d.existing).filter(known));
            }
        }
    }
}

/// Count what a batch did, from its report `v`.
fn note_report(app: &LightcraftApp, task: &mut ImportTask, v: &Value) {
    // a new album (named in the params) is created with the first photos; later batches join it
    if let (Some(a), Some(run)) = (v["album"].as_u64(), task.run.as_mut()) {
        run.album = Some(a);
    }
    let len = |k: &str| v[k].as_array().map_or(0, Vec::len);
    task.imported += len("imported");
    task.restored += len("restored");
    // (a batch refused before can have had a file of the same photo)
    for id in v["restored"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
        task.refused_restores.remove(&id);
    }
    task.duplicates += len("duplicates");
    task.existing.extend(v["duplicates"].as_array().into_iter().flatten().filter_map(|d| d["existing"].as_u64()));
    task.failed += len("failed");
    if task.auto {
        // only a copy still unfinished after the commit is a placement failure
        for entry in v["failed"].as_array().into_iter().flatten() {
            let (Some(path), Some(reason)) = (entry[0].as_str(), entry[1].as_str()) else { continue };
            if app.session.auto_import_seen.get(path) == Some(&u64::MAX) {
                continue;
            }
            task.placement_failed += 1;
            if task.auto_error.is_none() {
                task.auto_error = Some((path.to_owned(), reason.to_owned()));
            }
        }
    }
    task.moved += len("moved");
    task.kept += len("kept");
    task.backed_up += len("backups");
    task.no_backup += len("backupFailed");
    task.kept_own_profile = task.kept_own_profile.saturating_add(crate::app::kept_own_profile_count(v));
    for k in v["backupFailed"].as_array().into_iter().flatten() {
        log::warn!("import: no backup copy of {}: {}", k["path"].as_str().unwrap_or(""), k["reason"].as_str().unwrap_or(""));
    }
    let warnings: Vec<ImportWarning> =
        v["warnings"].as_array().into_iter().flatten().filter_map(|warning| serde_json::from_value(warning.clone()).ok()).collect();
    log_warnings(&warnings);
    task.warnings.extend(warnings);
    for k in v["notConverted"].as_array().into_iter().flatten() {
        let reason = k["reason"].as_str().unwrap_or_default();
        log::warn!("import: {} is not a DNG: {reason}", k["path"].as_str().unwrap_or(""));
        task.not_converted.push(reason.to_string());
    }
    for n in v["notMeasured"].as_array().into_iter().flatten() {
        let reason = n["reason"].as_str().unwrap_or_default();
        log::warn!("import: the scan of photo {} was not measured: {reason}", n["id"]);
        task.not_measured.push(reason.to_string());
    }
    for k in v["kept"].as_array().into_iter().flatten() {
        log::warn!("import: kept {}: {}", k["path"].as_str().unwrap_or(""), k["reason"].as_str().unwrap_or(""));
    }
    if task.first.is_none() {
        task.first = ["imported", "restored"].iter().find_map(|k| v[*k].as_array().and_then(|a| a.first()).and_then(Value::as_u64));
    }
}

/// Every XMP warning in the log with its photo (#3050): the toast counts photos without naming them
/// and caps its lines and fields, so the log (Help ▸ Open Log Folder) keeps the whole list.
pub(crate) fn log_warnings(warnings: &[ImportWarning]) {
    for w in warnings {
        log::warn!("import: XMP warning {:?} for {}: profile {:?}, mode {:?}, fields {:?}", w.code, w.path, w.profile, w.mode, w.fields);
    }
}

fn xmp_warning_text(warning: &ImportWarning) -> String {
    let path = &warning.path;
    match warning.code {
        ImportWarningCode::CameraProfile => crate::i18n::tr_format!(
            "XMP profile \"{profile}\" was not applied for {path}; colors may differ from Lightroom.",
            profile = warning.profile.as_deref().unwrap_or_default(),
            path = path,
        ),
        ImportWarningCode::UprightGeometry => match warning.mode.unwrap_or(ImportUprightMode::Unknown) {
            ImportUprightMode::Off => crate::i18n::tr_format!(
                "Lightroom geometry for {path} was not preserved; saved transform is ignored because Upright is Off.",
                path = path,
            ),
            ImportUprightMode::Guided => crate::i18n::tr_format!(
                "Lightroom geometry for {path} was not preserved; Guided Upright saved transform is unsupported.",
                path = path,
            ),
            ImportUprightMode::Auto => crate::i18n::tr_format!(
                "Lightroom geometry was not preserved for {path}; {mode} will be recalculated.",
                path = path,
                mode = crate::i18n::tr("Auto")
            ),
            ImportUprightMode::Level => crate::i18n::tr_format!(
                "Lightroom geometry was not preserved for {path}; {mode} will be recalculated.",
                path = path,
                mode = crate::i18n::tr("Level")
            ),
            ImportUprightMode::Vertical => crate::i18n::tr_format!(
                "Lightroom geometry was not preserved for {path}; {mode} will be recalculated.",
                path = path,
                mode = crate::i18n::tr("Vertical")
            ),
            ImportUprightMode::Full => crate::i18n::tr_format!(
                "Lightroom geometry was not preserved for {path}; {mode} will be recalculated.",
                path = path,
                mode = crate::i18n::tr("Full")
            ),
            ImportUprightMode::Unknown => {
                crate::i18n::tr_format!("Lightroom geometry for {path} was not preserved; saved Upright transform is unsupported.", path = path,)
            }
        },
        ImportWarningCode::UnmappedXmp => {
            crate::i18n::tr_format!("XMP adjustments were not imported for {path}: {fields}.", path = path, fields = field_list(&warning.fields),)
        }
        ImportWarningCode::SkippedXmpMetadata => {
            crate::i18n::tr_format!("Non-rendering XMP metadata was skipped for {path}: {fields}.", path = path, fields = field_list(&warning.fields),)
        }
    }
}

/// The most warning lines the finish toast shows before a "+N more" line (#3050): the overlay
/// must not grow with the import.
const MAX_WARNING_LINES: usize = 6;

/// The most field names one warning line lists before "+N more", for one photo or several.
const MAX_WARNING_FIELDS: usize = 8;

/// Warnings that say the same thing about different photos, one entry per distinct message in
/// first-seen order: the warning to render and how many photos it covers. A profile groups by
/// name, Upright by what its line says, unmapped fields by the field set; a group of one keeps its photo's
/// path in [`xmp_warning_text`].
fn grouped_warnings(warnings: &[ImportWarning]) -> Vec<(&ImportWarning, usize)> {
    let mut by_key: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut groups: Vec<(&ImportWarning, usize)> = Vec::new();
    for w in warnings {
        let key = match w.code {
            ImportWarningCode::CameraProfile => format!("profile:{}", w.profile.as_deref().unwrap_or_default()),
            ImportWarningCode::UprightGeometry => match w.mode.unwrap_or(ImportUprightMode::Unknown) {
                // a counted line names the mode only where it will be recalculated; Off, Guided and an
                // unknown mode all read "unsupported or ignored", so they are one line
                mode @ (ImportUprightMode::Auto | ImportUprightMode::Level | ImportUprightMode::Vertical | ImportUprightMode::Full) => {
                    format!("upright:{mode:?}")
                }
                _ => "upright:unsupported".to_owned(),
            },
            // the two unmapped buckets hold disjoint fields, so they share one set-shaped key
            ImportWarningCode::UnmappedXmp | ImportWarningCode::SkippedXmpMetadata => {
                let mut fields = w.fields.clone();
                fields.sort_unstable();
                format!("xmp:{}", fields.join("\u{1f}"))
            }
        };
        match by_key.get(&key) {
            Some(&i) => groups[i].1 = groups[i].1.saturating_add(1),
            None => {
                by_key.insert(key, groups.len());
                groups.push((w, 1));
            }
        }
    }
    groups
}

/// The field names one warning line lists: in the grouping key's canonical order, capped with
/// "+N more" (#3050).
fn field_list(fields: &[String]) -> String {
    let mut fields = fields.to_vec();
    fields.sort_unstable();
    let mut list = fields.iter().take(MAX_WARNING_FIELDS).map(String::as_str).collect::<Vec<_>>().join(", ");
    if fields.len() > MAX_WARNING_FIELDS {
        list.push_str(", ");
        list.push_str(&crate::i18n::tr_format!("+{n} more", n = fields.len() - MAX_WARNING_FIELDS));
    }
    list
}

/// One line for a group of `n` photos the same warning covers: a single photo keeps the detailed
/// per-photo message with its path; several collapse into the count instead of repeating (#3050).
fn warning_line(w: &ImportWarning, n: usize) -> String {
    if n == 1 {
        return xmp_warning_text(w);
    }
    // a group here has two photos or more: "photos" is literal (a `{s}` capture breaks once a catalog
    // translates the message, `build.rs` moving its text into a macro)
    match w.code {
        ImportWarningCode::CameraProfile => crate::i18n::tr_format!(
            "XMP profile \"{profile}\" was not applied for {n} photos; colors may differ from Lightroom.",
            n = n,
            profile = w.profile.as_deref().unwrap_or_default(),
        ),
        ImportWarningCode::UprightGeometry => {
            let recalculated = |mode: &str| {
                crate::i18n::tr_format!("Lightroom geometry was not preserved for {n} photos; {mode} will be recalculated.", n = n, mode = mode,)
            };
            match w.mode.unwrap_or(ImportUprightMode::Unknown) {
                ImportUprightMode::Auto => recalculated(crate::i18n::tr("Auto")),
                ImportUprightMode::Level => recalculated(crate::i18n::tr("Level")),
                ImportUprightMode::Vertical => recalculated(crate::i18n::tr("Vertical")),
                ImportUprightMode::Full => recalculated(crate::i18n::tr("Full")),
                _ => crate::i18n::tr_format!(
                    "Lightroom geometry for {n} photos was not preserved; the saved transform is unsupported or ignored.",
                    n = n,
                ),
            }
        }
        ImportWarningCode::UnmappedXmp => {
            crate::i18n::tr_format!("XMP adjustments were not imported for {n} photos: {fields}.", n = n, fields = field_list(&w.fields),)
        }
        ImportWarningCode::SkippedXmpMetadata => {
            crate::i18n::tr_format!("Non-rendering XMP metadata was skipped for {n} photos: {fields}.", n = n, fields = field_list(&w.fields),)
        }
    }
}

pub(crate) fn xmp_warnings_text(warnings: &[ImportWarning]) -> String {
    let mut groups = grouped_warnings(warnings);
    // render-affecting warnings outrank bookkeeping before the cap bites, or six early
    // metadata groups can push a lost adjustment into "+N more" (#4338 review); the sort is
    // stable, so first-seen import order holds inside each class
    groups.sort_by_key(|(w, _)| matches!(w.code, ImportWarningCode::SkippedXmpMetadata));
    let mut lines: Vec<String> = groups.iter().take(MAX_WARNING_LINES).map(|(w, n)| warning_line(w, *n)).collect();
    if groups.len() > MAX_WARNING_LINES {
        lines.push(crate::i18n::tr_format!("+{n} more", n = groups.len() - MAX_WARNING_LINES));
    }
    crate::i18n::tr_format!("Import warnings ({n}):\n{warnings}", n = warnings.len(), warnings = lines.join("\n"),)
}

/// The name of the import's one undo step.
fn undo_label(task: &ImportTask) -> String {
    if task.imported == 0 && task.restored > 0 {
        crate::i18n::tr_format!("Restore {} Photo{}", task.restored, crate::i18n::plural_s(task.restored))
    } else if task.restored > 0 {
        crate::i18n::tr_format!("Add {} Photo{}, restore {}", task.imported, crate::i18n::plural_s(task.imported), task.restored)
    } else {
        crate::i18n::tr_format!("Add {} Photo{}", task.imported, crate::i18n::plural_s(task.imported))
    }
}

/// Where a merged block of Auto Import steps can sit without moving past an intervening step
/// that touches any of the same photos or albums (`None` leaves the steps separate). Auto Import's
/// earlier steps also never move after a step that edits a stack or an album's photos: it may need
/// a photo they added without its undo entry naming it.
fn auto_undo_target(undo: &[lightcraft_engine::UndoEntry], is_own: impl Fn(&lightcraft_engine::UndoEntry) -> bool) -> Option<usize> {
    let first = undo.iter().position(&is_own)?;
    let last = undo.iter().rposition(&is_own)?;
    let n = undo.iter().filter(|entry| is_own(entry)).count();
    // Only the steps from the first own one to the last are moved past each other.
    let span = &undo[first..=last];
    if span.len() == n {
        // Nothing intervenes, so there is nothing to compare.
        return Some(first);
    }
    let end = span.len() - 1;
    let mut range = 1..end;
    // What each of those steps touches, collected once: every pair below only compares these.
    let touched: Vec<lightcraft_engine::UndoTouch> = span.iter().map(|entry| lightcraft_engine::UndoTouch::of(&entry.op)).collect();
    let can_place_at_first =
        range.clone().all(|i| is_own(&span[i]) || (i + 1..=end).all(|later| !is_own(&span[later]) || !touched[i].overlaps(&touched[later])));
    if can_place_at_first {
        return Some(first);
    }
    let can_place_at_last = range.all(|i| {
        is_own(&span[i])
            || !lightcraft_engine::undo_op_may_need_unnamed_photos(&span[i].op)
                && (0..i).all(|earlier| !is_own(&span[earlier]) || !touched[i].overlaps(&touched[earlier]))
    });
    can_place_at_last.then(|| last + 1 - n)
}

/// Fold Auto Import's tagged undo entries into one, leaving every other caller's entries alone.
/// The entries can be interleaved and the history can be at its cap, so they are moved together
/// for [`Session::merge_undo`] and the merged step goes where [`auto_undo_target`] places it; the
/// steps stay apart when it returns `None`.
fn merge_auto_undo(app: &mut LightcraftApp, task: &ImportTask, label: &str) {
    let Some(group) = task.undo_group else { return };
    let tag = auto_import_undo_tag(group);
    let is_own = |entry: &lightcraft_engine::UndoEntry| entry.label.ends_with(&tag);
    let n = app.session.undo.iter().filter(|entry| is_own(entry)).count();
    if n >= 2
        && let Some(target) = auto_undo_target(&app.session.undo, is_own)
    {
        let old_len = app.session.undo.len();
        let mut was_own = Vec::with_capacity(old_len);
        let mut rest = Vec::with_capacity(old_len - n);
        let mut own = Vec::with_capacity(n);
        for entry in std::mem::take(&mut app.session.undo) {
            let mine = is_own(&entry);
            was_own.push(mine);
            if mine { own.push(entry) } else { rest.push(entry) }
        }
        app.session.undo = rest;
        app.session.undo.extend(own);
        app.session.merge_undo(n, label);
        let merged = app.session.undo.len() == old_len - n + 1 && app.session.undo.last().is_some_and(|entry| entry.label == label);
        if merged {
            if let Some(entry) = app.session.undo.pop() {
                app.session.undo.insert(target.min(app.session.undo.len()), entry);
            }
        } else {
            // merge_undo refuses folder moves and partly applied file steps: put the original
            // order back, without the tags.
            let own = app.session.undo.split_off(old_len - n);
            let mut rest = std::mem::take(&mut app.session.undo).into_iter();
            let mut own = own.into_iter();
            app.session.undo = was_own.into_iter().filter_map(|mine| if mine { own.next() } else { rest.next() }).collect();
        }
    }
    for entry in app.session.undo.iter_mut().chain(app.session.redo.iter_mut()) {
        strip_auto_import_undo_tag(&mut entry.label);
    }
}

/// Fold the import's catalog commits into one undo step.
fn close_undo_group(app: &mut LightcraftApp, task: &ImportTask) {
    let label = undo_label(task);
    if task.undo_group.is_some() {
        // Auto Import commits on several frames, so other callers may have committed in between:
        // merge only its own steps, including when the history is at its cap.
        merge_auto_undo(app, task, &label);
    } else {
        let steps = app.session.undo.len().saturating_sub(task.undo0);
        app.session.merge_undo(steps, &label);
    }
}

/// The import is done (or cancelled): one undo step, show and select the first photo (unless the
/// user chose another meanwhile), say what happened.
fn finish(app: &mut LightcraftApp, ctx: &egui::Context, task: ImportTask) {
    let unfinished = app.session.finish_auto_import(task.params["watchBatch"].as_u64());
    if task.auto || task.browse {
        if task.auto && !task.cancelled && task.placement_failed > 0 {
            let other_failures = task.placement_failed > unfinished.len();
            let first = app.auto_import_retries.record(unfinished, &app.session, app.tick_now(), task.auto_error.as_ref());
            if !first && !other_failures && task.imported == 0 && task.warnings.is_empty() {
                return;
            }
        }
        quiet_finish(app, ctx, &task);
        return;
    }
    if let Some(f) = task.first.filter(|_| !task.moved_on) {
        // a view the new photos aren't in (an album, Picks, a Local folder) would leave the active
        // photo off screen: show All Photos, as Lightroom shows the import's own collection (#1446)
        if !app.session.visible().contains(&lightcraft_catalog::PhotoId(f)) {
            let _ = app.run("library.source", json!({"kind": "all"}));
        }
        let _ = app.run("library.select", json!({"ids": [f]}));
    }
    // nothing new, only files the library already has: show where they are (Recently Deleted is
    // easy to miss, and the side panel that lists it starts collapsed)
    if task.imported == 0
        && task.restored == 0
        && task.failed == 0
        && task.refusal.is_none()
        && task.after_adding.is_none()
        && task.step_failed.is_none()
        && !task.cleanup_warning
        && task.warnings.is_empty()
        && !task.cancelled
        && show_existing(app, ctx, &task.existing)
    {
        return;
    }
    let mut msg = import_summary(app, &task);
    let notes = import_notes(&task);
    if notes.is_empty() {
        app.toast(ctx, msg);
    } else {
        msg.push_str("\n\n");
        msg.push_str(&notes);
        app.toast_for(ctx, msg, 8.0);
    }
}

/// What an import has to warn about, one paragraph each: photos the library failed to add or to save (or a change it
/// refused with no photo in it), another step that failed after adding, XMP settings that were not carried over, raws
/// that were not copied as DNG, and scans that were converted without a measurement. Empty when there is nothing. A
/// browse adds nothing to the library, so it doesn't speak of adding.
fn import_notes(task: &ImportTask) -> String {
    let count = task.refused + task.refused_restores.len();
    let refused = task.refusal.as_ref().filter(|_| count > 0).map(|why| {
        let plural = crate::i18n::plural_s(count);
        if task.browse {
            crate::i18n::tr_format!("{count} photo{} could not be shown: {why}", plural, count = count, why = why)
        } else {
            crate::i18n::tr_format!("Adding {count} photo{} to the library failed: {why}", plural, count = count, why = why)
        }
    });
    // a refused batch with no photo to count still says that the library refused it (and why, unless that was said above)
    let alone = task
        .refusal_alone
        .as_ref()
        .filter(|why| refused.is_none() || task.refusal.as_ref() != Some(*why))
        .map(|why| crate::i18n::tr_format!("The library refused a change: {why}", why = why));
    let after = task.after_adding.as_ref().map(|why| {
        if task.browse {
            crate::i18n::tr_format!("What was read from the folder could not be saved: {why}", why = why)
        } else {
            crate::i18n::tr_format!("A library change made during the import could not be saved: {why}", why = why)
        }
    });
    let step = task.step_failed.as_ref().map(|why| {
        if task.browse {
            crate::i18n::tr_format!("A step after reading the folder failed: {why}", why = why)
        } else {
            crate::i18n::tr_format!("A step of the import failed: {why}", why = why)
        }
    });
    let warnings = (!task.warnings.is_empty()).then(|| xmp_warnings_text(&task.warnings));
    refused
        .into_iter()
        .chain(alone)
        .chain(after)
        .chain(step)
        .chain(warnings)
        .chain(not_converted_text(&task.not_converted))
        .chain(not_measured_text(&task.not_measured))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The toast for the raws Copy as DNG copied as they are: how many, and why when that is the same for all.
fn not_converted_text(reasons: &[String]) -> Option<String> {
    let why = reasons.first()?;
    let count = reasons.len();
    let s = crate::i18n::plural_s(count);
    Some(if reasons.iter().all(|r| r == why) {
        crate::i18n::tr_format!("{count} raw photo{} copied without converting to DNG: {why}", s, count = count, why = why)
    } else {
        crate::i18n::tr_format!("{count} raw photo{} copied without converting to DNG. See the log for details.", s, count = count)
    })
}

/// The toast for the photos an import converted without a measurement: the reason for one, the count for several.
pub(crate) fn not_measured_text(reasons: &[String]) -> Option<String> {
    match reasons {
        [] => None,
        [why] => Some(crate::i18n::tr_format!("The scan could not be measured, so the film preset's levels are used: {why}", why = why)),
        _ => Some(crate::i18n::tr_format!(
            "{count} frame{} could not be measured, so the film preset's levels are used.",
            crate::i18n::plural_s(reasons.len()),
            count = reasons.len()
        )),
    }
}

/// The end of an automatic import or of one that only browses: a toast only when there is something to warn about.
/// Photos that kept their own profile (a sidecar or preset named one made for another camera) are such a thing for
/// both: they didn't get all they were given.
fn quiet_finish(app: &mut LightcraftApp, ctx: &egui::Context, task: &ImportTask) {
    if task.cleanup_warning {
        app.toast_error(ctx, crate::i18n::tr("Duplicate cleanup was incomplete. See the log for details."));
    }
    let notes = import_notes(task);
    if task.auto && task.placement_failed > 0 {
        let mut msg = crate::i18n::tr_format!("Auto Import: {} added, {} failed", task.imported, task.placement_failed);
        msg.push_str(&kept_own_profile_text(task));
        if let Some((_, reason)) = &task.auto_error {
            msg.push('\n');
            msg.push_str(reason);
        }
        if !notes.is_empty() {
            msg.push_str("\n\n");
            msg.push_str(&notes);
        }
        app.toast_for(ctx, msg, 8.0);
    } else if !notes.is_empty() {
        // A browse's unreadable photos are said first, as without notes; the notes are about the photos read (#6289).
        let failed = not_readable_text(task).map(|t| format!("{t}\n\n")).unwrap_or_default();
        let kept = crate::app::kept_own_profile_text(task.kept_own_profile).map(|t| format!("{t}\n\n")).unwrap_or_default();
        app.toast_for(ctx, failed + &kept + &notes, 8.0);
    } else if task.auto && task.imported > 0 {
        let added = crate::i18n::tr_format!("Auto Import: added {} photo{}", task.imported, crate::i18n::plural_s(task.imported));
        app.toast(ctx, added + &kept_own_profile_text(task));
    } else if let Some(failed) = not_readable_text(task) {
        app.toast(ctx, failed + &kept_own_profile_text(task));
    } else if let Some(kept) = crate::app::kept_own_profile_text(task.kept_own_profile) {
        // (a browse adds nothing to the library: the count is said alone, not as photos imported)
        app.toast(ctx, kept);
    }
}

/// How many photos a browse could not read. An Auto Import skips files that are not photos on purpose, so it says none.
fn not_readable_text(task: &ImportTask) -> Option<String> {
    (!task.auto && task.failed > 0).then(|| crate::i18n::tr_format!("{} photo{} not readable", task.failed, crate::i18n::plural_s(task.failed)))
}

/// What an import did, in a sentence.
fn import_summary(app: &LightcraftApp, task: &ImportTask) -> String {
    let mut msg = if task.cancelled {
        crate::i18n::tr_format!("Import cancelled · {} photo{} added", task.imported, crate::i18n::plural_s(task.imported))
    } else if task.imported == 0 && task.restored > 0 {
        crate::i18n::tr_format!("Restored {} photo{} from Recently Deleted", task.restored, crate::i18n::plural_s(task.restored))
    } else {
        crate::i18n::tr_format!("Imported {} photo{}", task.imported, crate::i18n::plural_s(task.imported))
    };
    if task.restored > 0 && (task.imported > 0 || task.cancelled) {
        msg.push_str(&crate::i18n::tr_format!(" · {} restored from Recently Deleted", task.restored));
    }
    if task.params["mode"] == "move" {
        msg.push_str(&crate::i18n::tr_format!(" · {} moved", task.moved));
        if task.kept > 0 {
            msg.push_str(&crate::i18n::tr_format!(" · {} original{} left at the source", task.kept, crate::i18n::plural_s(task.kept)));
        }
    }
    if task.params["backup"].is_string() {
        msg.push_str(&crate::i18n::tr_format!(" · {} backed up", task.backed_up));
        if task.no_backup > 0 {
            msg.push_str(&crate::i18n::tr_format!(" · {} without a backup copy", task.no_backup));
        }
    }
    if task.duplicates > 0 {
        msg.push_str(&crate::i18n::tr_format!(" · {} duplicate{} skipped", task.duplicates, crate::i18n::plural_s(task.duplicates)));
        let deleted = deleted_of(app, &task.existing).len();
        if deleted > 0 {
            msg.push_str(&crate::i18n::tr_format!(" ({} in Recently Deleted)", deleted));
        }
    }
    if task.failed > 0 {
        msg.push_str(&crate::i18n::tr_format!(" · {} not readable", task.failed));
    }
    if task.cleanup_warning {
        msg.push_str(crate::i18n::tr(" · Duplicate cleanup was incomplete. See the log for details."));
    }

    msg.push_str(&kept_own_profile_text(task));
    msg
}

/// The photos that kept their own profile, as the summary says it (empty when none did): their preset's profile is
/// made for another camera, so the import didn't give them all of it.
fn kept_own_profile_text(task: &ImportTask) -> String {
    crate::app::kept_own_profile_text(task.kept_own_profile).map(|t| format!(" · {t}")).unwrap_or_default()
}

/// The photos among `ids` that are in Recently Deleted (each once).
fn deleted_of(app: &LightcraftApp, ids: &[u64]) -> Vec<u64> {
    let mut v: Vec<u64> =
        ids.iter().copied().filter(|&id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Select the library photos an import skipped as duplicates of, in Recently Deleted (side panel
/// opened, with how to get them back) or in All Photos, and say so. `false` when there are none.
fn show_existing(app: &mut LightcraftApp, ctx: &egui::Context, existing: &[u64]) -> bool {
    let deleted = deleted_of(app, existing);
    let (kind, mut ids) = if deleted.is_empty() { ("all", existing.to_vec()) } else { ("recentlyDeleted", deleted) };
    ids.sort_unstable();
    ids.dedup();
    ids.retain(|&id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some());
    if ids.is_empty() || app.run("library.source", json!({"kind": kind})).is_err() {
        return false;
    }
    let _ = app.run("library.select", json!({"ids": ids}));
    app.ui.left_panel = true;
    let n = ids.len();
    let plural = if n == 1 { "" } else { "s" };
    let msg = if kind == "all" {
        crate::i18n::tr_format!("Already in the library: {} photo{} selected in All Photos", n, plural)
    } else {
        crate::i18n::tr_format!(
            "Already in the library, in Recently Deleted: {} photo{} selected · right-click → Restore, or Delete Permanently to import afresh",
            n,
            plural
        )
    };
    app.toast_for(ctx, msg, 6.0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{AlbumId, Op, Photo, PhotoId, Source};
    use lightcraft_engine::Session;

    // `lightcraft_engine::UNDO_LIMIT` is private; this is its value.
    const UNDO_CAP: usize = 1000;

    fn photo(id: u64, name: &str) -> Photo {
        Photo::new(PhotoId(id), Source::File { path: format!("/{name}") }, name, "JPEG", 48, 32, "2026-01-02T03:04:05")
    }

    fn auto_task() -> ImportTask {
        let mut task = ImportTask::new(Vec::new(), json!({}), 0, false).auto();
        task.imported = 1;
        task
    }

    fn add_photo(session: &mut Session, id: u64, name: &str, label: &str) {
        session.commit(label, Op::AddPhoto { photo: Box::new(photo(id, name)) }).unwrap();
    }

    /// Auto Import adds a photo, creates an album, and adds the photo to it in several commits.
    /// An unrelated commit lands between them. Only Auto Import's commits become one undo step.
    #[test]
    fn auto_import_merges_only_its_own_undo_entries() {
        let mut app = LightcraftApp::new(Session::new(), crate::Services::default());
        let task = auto_task();
        commit_tracked(&mut app, task.undo_group, |s| {
            add_photo(s, 1, "auto.jpg", "Add 1 Photo");
            s.execute("album.create", &json!({"name": "Auto Album"})).unwrap();
        });
        add_photo(&mut app.session, 2, "other.jpg", "Unrelated");
        let album = app.session.catalog.albums().find(|a| a.name == "Auto Album").unwrap().id;
        commit_tracked(&mut app, task.undo_group, |s| {
            s.selection = lightcraft_engine::Selection::single(PhotoId(1));
            s.execute("album.addPhotos", &json!({"id": album.0, "ids": [1]})).unwrap();
        });
        close_undo_group(&mut app, &task);

        let labels = app.session.undo.iter().map(|e| e.label.as_str()).collect::<Vec<_>>();
        assert_eq!(labels, ["Add 1 Photo", "Unrelated"], "the interleaved commit stays separate");
        assert!(app.session.catalog.album(album).unwrap().photos.contains(&PhotoId(1)));

        app.session.undo_step().unwrap();
        assert!(app.session.catalog.photo(PhotoId(2)).is_none(), "the unrelated step undoes first");
        assert!(app.session.catalog.photo(PhotoId(1)).is_some());
        app.session.undo_step().unwrap();
        assert!(app.session.catalog.photo(PhotoId(1)).is_none(), "one undo removes the imported photo");
        assert!(app.session.catalog.album(album).is_none(), "and the album it created");
    }

    /// At the undo cap, committing does not grow `undo.len()`, so the old length-based merge
    /// found zero steps. The tagged steps still merge, with their album membership, while the
    /// unrelated commit after them stays a separate step.
    #[test]
    fn auto_import_merges_its_own_undo_entries_at_the_history_cap() {
        let mut app = LightcraftApp::new(Session::new(), crate::Services::default());
        let album = app.session.execute("album.create", &json!({"name": "Destination"})).unwrap()["id"].as_u64().unwrap();
        for i in 0..UNDO_CAP {
            add_photo(&mut app.session, 10_000 + i as u64, &format!("old-{i}.jpg"), "Old");
        }
        assert_eq!(app.session.undo.len(), UNDO_CAP, "the history is at its cap");
        let task = auto_task();
        commit_tracked(&mut app, task.undo_group, |s| add_photo(s, 1, "auto.jpg", "Add 1 Photo"));
        add_photo(&mut app.session, 2, "other.jpg", "Unrelated");
        commit_tracked(&mut app, task.undo_group, |s| {
            s.selection = lightcraft_engine::Selection::single(PhotoId(1));
            s.execute("album.addPhotos", &json!({"id": album, "ids": [1]})).unwrap();
        });
        assert_eq!(app.session.undo.len(), UNDO_CAP, "commits at the cap do not grow the history");
        close_undo_group(&mut app, &task);

        let labels = app.session.undo.iter().map(|e| e.label.as_str()).collect::<Vec<_>>();
        assert_eq!(labels.len(), UNDO_CAP - 1, "two Auto Import steps became one");
        assert_eq!(&labels[labels.len() - 2..], ["Add 1 Photo", "Unrelated"]);
        assert!(app.session.catalog.album(AlbumId(album)).unwrap().photos.contains(&PhotoId(1)));

        app.session.undo_step().unwrap();
        assert!(app.session.catalog.photo(PhotoId(2)).is_none(), "the unrelated step undoes first");
        assert!(app.session.catalog.photo(PhotoId(1)).is_some());
        app.session.undo_step().unwrap();
        assert!(app.session.catalog.photo(PhotoId(1)).is_none(), "one undo removes the imported photo");
        assert!(!app.session.catalog.album(AlbumId(album)).unwrap().photos.contains(&PhotoId(1)), "and its album membership");
    }

    /// Auto Import adds photo A to an album, a manual edit adds photo B to the same album, and
    /// Auto Import adds photo C to it. Folding A and C around B would make undoing B drop C from
    /// the album, so the steps stay separate and in order (#7211).
    #[test]
    fn auto_import_does_not_merge_across_overlapping_album_edit() {
        let mut app = LightcraftApp::new(Session::new(), crate::Services::default());
        let album = AlbumId(app.session.execute("album.create", &json!({"name": "Shared"})).unwrap()["id"].as_u64().unwrap());
        let task = auto_task();
        commit_tracked(&mut app, task.undo_group, |s| {
            add_photo(s, 1, "a.jpg", "Add 1 Photo");
            s.execute("album.addPhotos", &json!({"id": album.0, "ids": [1]})).unwrap();
        });
        add_photo(&mut app.session, 2, "b.jpg", "Add B");
        app.session.execute("album.addPhotos", &json!({"id": album.0, "ids": [2]})).unwrap();
        commit_tracked(&mut app, task.undo_group, |s| {
            add_photo(s, 3, "c.jpg", "Add 1 Photo");
            s.execute("album.addPhotos", &json!({"id": album.0, "ids": [3]})).unwrap();
        });
        close_undo_group(&mut app, &task);

        assert!(app.session.undo.iter().all(|e| crate::undo_label_text(&e.label) == e.label), "auto-import tags are stripped");
        assert_eq!(app.session.undo.len(), 7, "overlapping album edit prevents folding across it");
        let photos = &app.session.catalog.album(album).unwrap().photos;
        assert!(photos.contains(&PhotoId(1)) && photos.contains(&PhotoId(2)) && photos.contains(&PhotoId(3)));

        // Undo removes C's album add first; A and B stay.
        app.session.undo_step().unwrap();
        let photos = &app.session.catalog.album(album).unwrap().photos;
        assert!(photos.contains(&PhotoId(1)) && photos.contains(&PhotoId(2)) && !photos.contains(&PhotoId(3)));
        // Undo removes C itself.
        app.session.undo_step().unwrap();
        assert!(app.session.catalog.photo(PhotoId(3)).is_none());
        // Undo removes only B from the album; A stays.
        app.session.undo_step().unwrap();
        let photos = &app.session.catalog.album(album).unwrap().photos;
        assert!(photos.contains(&PhotoId(1)) && !photos.contains(&PhotoId(2)));
    }

    /// Auto Import adds photo A, a manual edit stacks it with B, and another adds B to the album
    /// Auto Import then adds C to. The stack needs A, though its undo entry doesn't name it, so A's
    /// step must not move after it (#7211).
    #[test]
    fn auto_import_does_not_merge_past_a_stack_of_its_photo() {
        let mut app = LightcraftApp::new(Session::new(), crate::Services::default());
        let album = app.session.execute("album.create", &json!({"name": "Shared"})).unwrap()["id"].as_u64().unwrap();
        let task = auto_task();
        commit_tracked(&mut app, task.undo_group, |s| add_photo(s, 1, "a.jpg", "Add 1 Photo"));
        add_photo(&mut app.session, 2, "b.jpg", "Add B");
        app.session.selection = lightcraft_engine::Selection::single(PhotoId(1));
        app.session.execute("stack.group", &json!({"ids": [1, 2], "top": 1})).unwrap();
        app.session.execute("album.addPhotos", &json!({"id": album, "ids": [2]})).unwrap();
        commit_tracked(&mut app, task.undo_group, |s| {
            add_photo(s, 3, "c.jpg", "Add 1 Photo");
            s.execute("album.addPhotos", &json!({"id": album, "ids": [3]})).unwrap();
        });
        close_undo_group(&mut app, &task);

        let steps = app.session.undo.len();
        assert_eq!(steps, 7, "the stack edit keeps Auto Import's steps apart");
        let stack_before = app.session.catalog.stack_of(PhotoId(1)).unwrap().photos.clone();
        let album_before = app.session.catalog.album(AlbumId(album)).unwrap().photos.clone();

        // Every step can be undone and then redone, and redoing restores the stack and album.
        for _ in 0..steps {
            app.session.undo_step().unwrap();
        }
        for _ in 0..steps {
            app.session.redo_step().unwrap();
        }
        let stack = &app.session.catalog.stack_of(PhotoId(1)).unwrap().photos;
        assert!(stack.contains(&PhotoId(1)) && stack.contains(&PhotoId(2)));
        assert_eq!(stack, &stack_before);
        assert_eq!(app.session.catalog.album(AlbumId(album)).unwrap().photos, album_before);
    }
}

#[cfg(test)]
mod kept_profile_tests {
    use super::*;

    /// An Auto Import whose photos kept their own profile says so also when it has XMP warnings to show. Before, the
    /// warnings-only toast left the count out, so those photos were passed over.
    #[test]
    fn an_auto_import_with_warnings_says_which_photos_kept_their_profile() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false).auto();
        (task.imported, task.kept_own_profile) = (2, 1);
        task.warnings.push(ImportWarning {
            path: "/photos/a.jpg".into(),
            code: ImportWarningCode::UnmappedXmp,
            profile: None,
            mode: None,
            fields: vec!["Foo".into()],
        });
        quiet_finish(&mut app, &ctx, &task);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains("kept its own profile") && toast.contains("Import warnings"), "{toast}");
        // A failed placement can occur in the same batch as a retained profile and XMP warnings.
        let reason = "The destination is read-only";
        (task.failed, task.placement_failed) = (1, 1);
        task.auto_error = Some(("b.jpg".into(), reason.into()));
        app.ui.toast = None;
        quiet_finish(&mut app, &ctx, &task);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains(reason) && toast.contains("kept its own profile") && toast.contains("Import warnings"), "{toast}");
        // a sidecar or other non-photo that failed its probe is skipped on purpose: no failure toast
        let mut skipped = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false).auto();
        (skipped.imported, skipped.failed) = (1, 1);
        app.ui.toast = None;
        quiet_finish(&mut app, &ctx, &skipped);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains("added 1 photo") && !toast.contains("failed"), "{toast}");
    }

    /// A deleted photo with files in two batches, the first refused and the second not, was restored: it isn't reported
    /// as refused too.
    #[test]
    fn a_photo_restored_after_a_refused_batch_counts_once() {
        let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false);
        (task.refusal, task.refused_restores) = (Some("disk full".into()), [7, 8].into());
        assert!(import_notes(&task).contains("Adding 2 photos to the library failed: disk full"));
        note_report(&app, &mut task, &json!({"restored": [7]}));
        assert!(import_notes(&task).contains("Adding 1 photo to the library failed"), "{}", import_notes(&task));
        note_report(&app, &mut task, &json!({"restored": [8]}));
        assert_eq!((import_notes(&task).as_str(), task.restored), ("", 2));
        assert!(import_summary(&app, &task).contains("Restored 2 photos"));
    }

    /// A refused batch that would have added no photo (it only confirmed duplicates) still says that the library refused
    /// it, and a failed save after a batch is said even when nothing else is new.
    #[test]
    fn a_refusal_without_a_photo_and_a_failed_save_are_still_said() {
        let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false);
        (task.refusal, task.refusal_alone) = (Some("disk full".into()), Some("disk full".into()));
        let notes = import_notes(&task);
        assert!(notes.contains("The library refused a change: disk full") && !notes.contains("Adding"), "{notes}");
        // with photos counted for the same reason, it is said once
        task.refused = 1;
        let notes = import_notes(&task);
        assert!(notes.contains("Adding 1 photo to the library failed: disk full") && !notes.contains("refused a change"), "{notes}");
        task.refusal_alone = Some("read only".into());
        assert!(import_notes(&task).contains("refused a change: read only"));

        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "/a.jpg".into() },
            "a.jpg",
            "JPEG",
            48,
            32,
            "2026-01-02T03:04:05",
        );
        app.session.commit("Add 1 Photo", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let mut saved = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false);
        saved.after_adding = Some("no space".into());
        saved.duplicates = 1;
        saved.existing = vec![1];
        finish(&mut app, &ctx, saved);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        // (nothing was added, and the note doesn't say otherwise)
        assert!(toast.contains("Imported 0 photos") && toast.contains("could not be saved: no space"), "{toast}");
        assert!(!toast.contains("were added"), "{toast}");
    }

    /// A library folder that takes no more changes while the flag is set.
    struct Full(lightcraft_catalog::MemStore, std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Full {
        fn check(&self) -> std::io::Result<()> {
            if self.1.load(Ordering::Relaxed) { Err(std::io::Error::other("disk full")) } else { Ok(()) }
        }
    }

    impl lightcraft_catalog::Store for Full {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.0.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.check()?;
            self.0.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.check()?;
            self.0.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.0.truncate(name, len)
        }
        fn describe(&self) -> String {
            "full".into()
        }
    }

    /// The destination album is deleted between two batches: the photos of the second are added and that they can't join
    /// the album is a failed step, not a failed save. A save that fails as well is still said.
    #[test]
    fn an_album_deleted_between_batches_is_not_reported_as_a_failed_save() {
        for full in [false, true] {
            let dir = std::env::temp_dir().join(format!("lc-ui-import-album-gone-{full}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let count = lightcraft_engine::import::batch_size() + 1;
            for n in 0..count {
                let data = (0..40 * 30).map(|i| [(i % 40 * 6) as u8, 90, n as u8, 255]).collect();
                let img = lightcraft_raster::Rgba8 { width: 40, height: 30, data };
                let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default());
                std::fs::write(dir.join(format!("photo{n:02}.png")), png.unwrap()).unwrap();
            }
            let failing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut session = lightcraft_engine::Session::new();
            let stores = lightcraft_engine::library::LibraryStores {
                dir: dir.join("library"),
                catalog: Box::new(Full(lightcraft_catalog::MemStore::new(), failing.clone())),
                files: Box::new(lightcraft_catalog::MemStore::new()),
                on_disk: false,
            };
            session.open_library_in(stores, false).unwrap();
            let mut app = LightcraftApp::new(session.with_fs(), crate::Services { png: None, ..Default::default() });
            let ctx = egui::Context::default();
            let params = json!({"mode": "add", "paths": [dir.to_string_lossy()], "albumName": "Holiday"});
            let request = lightcraft_engine::cmd::library::import_params(&app.session, &params).unwrap();
            let job = lightcraft_engine::import::ImportJob::new(&mut app.session, request.opts).unwrap();
            let mut run = ImportRun::start(job, request.paths, request.album, request.album_name, &ctx).unwrap();
            let mut batches = Vec::new();
            let started = std::time::Instant::now();
            while let Some(ready) = run.next_batches() {
                batches.extend(ready);
                assert!(started.elapsed() < std::time::Duration::from_secs(60), "the files are readied");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(batches.len(), 2);
            let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false);
            task.run = Some(run);
            let mut batches = batches.into_iter();
            commit_batch(&mut app, &mut task, batches.next().unwrap());
            let album = app.session.catalog.albums().next().expect("made with the first photos").id;
            app.session.execute("album.delete", &json!({"id": album.0})).unwrap();
            failing.store(full, Ordering::Relaxed);
            for batch in batches {
                commit_batch(&mut app, &mut task, batch);
            }
            finish(&mut app, &ctx, task);
            let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
            assert!(toast.contains(&format!("Imported {count} photos")), "{toast}");
            assert!(toast.contains("A step of the import failed:") && toast.contains("no such album"), "{toast}");
            assert_eq!(toast.contains("could not be saved") && toast.contains("disk full"), full, "{toast}");
            assert_eq!(toast.contains("could not be saved"), full, "{toast}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Browsing a folder whose sidecars name a profile made for another camera says how many photos kept their own,
    /// with warnings or without, and never as photos imported (issue #5773). Before, only an Auto Import said it, so a
    /// browse with nothing else to warn about said nothing at all.
    #[test]
    fn browsing_a_folder_says_which_photos_kept_their_profile() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let toast_of = |app: &mut LightcraftApp, browse: &ImportTask| {
            app.ui.toast = None;
            quiet_finish(app, &ctx, browse);
            app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
        };
        let mut browse = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, true);
        (browse.imported, browse.kept_own_profile) = (3, 2);
        let toast = toast_of(&mut app, &browse);
        assert!(toast.contains("2 photos kept their own profile") && !toast.contains("dded") && !toast.contains("mported"), "{toast}");
        browse.warnings.push(ImportWarning {
            path: "/photos/a.jpg".into(),
            code: ImportWarningCode::UnmappedXmp,
            profile: None,
            mode: None,
            fields: vec!["Foo".into()],
        });
        let toast = toast_of(&mut app, &browse);
        assert!(toast.contains("2 photos kept their own profile") && toast.contains("Import warnings"), "{toast}");
        (browse.warnings, browse.failed) = (Vec::new(), 1);
        let toast = toast_of(&mut app, &browse);
        assert!(toast.contains("1 photo not readable") && toast.contains("2 photos kept their own profile"), "{toast}");
        // what the library refused or could not save (nothing is added to it by looking at a folder)
        (browse.failed, browse.kept_own_profile) = (0, 0);
        (browse.refused, browse.refusal, browse.after_adding) = (2, Some("disk full".into()), Some("no space".into()));
        let toast = toast_of(&mut app, &browse);
        assert!(toast.contains("2 photos could not be shown: disk full") && toast.contains("saved: no space"), "{toast}");
        assert!(!toast.contains("dd") && !toast.contains("library"), "{toast}");
        // nothing to say: no toast
        (browse.refused, browse.refusal, browse.after_adding) = (0, None, None);
        assert_eq!(toast_of(&mut app, &browse), "");
        // another step that failed isn't called a failed save
        browse.step_failed = Some("no such album".into());
        let toast = toast_of(&mut app, &browse);
        assert!(toast.contains("A step after reading the folder failed: no such album") && !toast.contains("saved"), "{toast}");
    }

    /// A browse with warnings and photos it could not read says both: the count first, then the rest. Before, the
    /// warnings took the toast and the unreadable photos went unmentioned (#6289).
    #[test]
    fn a_browse_with_warnings_still_says_which_photos_were_not_readable() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let mut browse = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, true);
        (browse.imported, browse.failed, browse.kept_own_profile) = (3, 2, 1);
        browse.warnings.push(ImportWarning {
            path: "/photos/a.jpg".into(),
            code: ImportWarningCode::UnmappedXmp,
            profile: None,
            mode: None,
            fields: vec!["Foo".into()],
        });
        browse.not_converted.push("no infrared in a DNG".into());
        browse.not_measured.push("too dark".into());
        quiet_finish(&mut app, &ctx, &browse);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        let at = |text: &str| toast.find(text).unwrap_or_else(|| panic!("no “{text}” in {toast}"));
        let order =
            [at("2 photos not readable"), at("kept its own profile"), at("Import warnings"), at("no infrared in a DNG"), at("could not be measured")];
        assert!(order.is_sorted(), "the count, then the kept profile, the warnings, the DNG note and the scan note: {toast}");
    }

    /// A paired JPEG and raw whose shared stem lands on a batch boundary stay in the same batch: the raw keeps the
    /// shared `<stem>.xmp` sidecar and the JPEG does not take it first (#7748).
    #[test]
    fn stem_batches_keeps_a_stem_group_together_across_a_batch_boundary() {
        let batch_size = 4;
        let mut files: Vec<String> = (0..batch_size - 1).map(|n| format!("/p/a{n:02}.jpg")).collect();
        files.push("/p/z_pair.JPG".into());
        files.push("/p/z_pair.NEF".into());
        let batches = stem_batches(files, batch_size);
        assert_eq!(batches, [vec!["/p/a00.jpg", "/p/a01.jpg", "/p/a02.jpg"], vec!["/p/z_pair.JPG", "/p/z_pair.NEF"]]);
        // A single stem group larger than the batch size stays intact as one batch without looping.
        let wide = ["/p/big.DNG", "/p/big.JPG", "/p/big.NEF", "/p/big.TIF", "/p/next.JPG"].map(String::from).to_vec();
        assert_eq!(stem_batches(wide, 2), [vec!["/p/big.DNG", "/p/big.JPG", "/p/big.NEF", "/p/big.TIF"], vec!["/p/next.JPG"]]);
        // Mixed Windows separators on the same stem stay in one group.
        let mixed = [r"C:\p\a0.jpg", r"C:\p\z_pair.JPG", "C:/p/z_pair.NEF"].map(String::from).to_vec();
        assert_eq!(stem_batches(mixed, 2), [vec![r"C:\p\a0.jpg"], vec![r"C:\p\z_pair.JPG", "C:/p/z_pair.NEF"]]);
        // A zero target is clamped to 1 and never loops.
        assert_eq!(stem_batches(vec!["/p/a.JPG".into(), "/p/a.NEF".into()], 0), [vec!["/p/a.JPG", "/p/a.NEF"]]);
    }

    /// Background import batches whole stem groups so a paired JPEG listed right before a batch boundary never claims
    /// its raw's shared `<stem>.xmp` sidecar before the raw is prepared in the next batch (#7748).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn background_import_keeps_paired_jpeg_from_taking_raws_stem_sidecar_across_batch_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let batch_size = lightcraft_engine::import::batch_size();
        let write_jpeg = |name: &str, width: usize, shade: u8| {
            let data = (0..width * 12).map(|i| [(i % width * 8) as u8, shade, 255 - shade, 255]).collect();
            let img = lightcraft_raster::Rgba8 { width, height: 12, data };
            let sub = lightcraft_codecs::ChromaSubsampling::S444;
            let jpg = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 95, sub, &Default::default()).unwrap();
            std::fs::write(dir.path().join(name), jpg).unwrap();
        };
        for n in 0..batch_size - 1 {
            write_jpeg(&format!("a{n:02}.jpg"), 16 + n, (n * 15) as u8);
        }
        write_jpeg("z_pair.JPG", 16 + batch_size, 250);
        let meta = lightcraft_meta::Metadata::default();
        let raw = lightcraft_raw::write_rendered_dng(8, 8, &[0.5; 8 * 8 * 3], &lightcraft_color::SRGB, &meta, None).unwrap();
        std::fs::write(dir.path().join("z_pair.NEF"), raw).unwrap();
        let xmp = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(5), ..Default::default() }, None);
        std::fs::write(dir.path().join("z_pair.xmp"), xmp).unwrap();

        let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let params = json!({"mode": "add", "paths": [dir.path().to_string_lossy()]});
        let request = lightcraft_engine::cmd::library::import_params(&app.session, &params).unwrap();
        let job = lightcraft_engine::import::ImportJob::new(&mut app.session, request.opts).unwrap();
        let mut run = ImportRun::start(job, request.paths, request.album, request.album_name, &ctx).unwrap();
        let mut batches = Vec::new();
        let started = std::time::Instant::now();
        while let Some(ready) = run.next_batches() {
            batches.extend(ready);
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "the files are readied");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(batches.len(), 2, "the import spans two batches with the pair kept together");
        let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), 0, false);
        task.run = Some(run);
        for batch in batches {
            commit_batch(&mut app, &mut task, batch);
        }
        finish(&mut app, &ctx, task);

        assert_eq!(app.session.catalog.len(), batch_size + 1);
        let raw_photo = app.session.catalog.photos().find(|p| p.file_name.eq_ignore_ascii_case("z_pair.NEF")).unwrap();
        let jpg_photo = app.session.catalog.photos().find(|p| p.file_name.eq_ignore_ascii_case("z_pair.JPG")).unwrap();
        assert_eq!(raw_photo.kind, lightcraft_catalog::MediaKind::Raw);
        assert_eq!(jpg_photo.kind, lightcraft_catalog::MediaKind::Image);
        assert_eq!(raw_photo.rating, 5, "the raw keeps the shared stem sidecar rating");
        assert_eq!(jpg_photo.rating, 0, "the paired JPEG does not take the raw's stem sidecar");
    }
}
