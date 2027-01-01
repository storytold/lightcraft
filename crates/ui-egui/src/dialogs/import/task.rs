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

/// Unique identifiers for Auto Import groups and ordinary imports’ last steps.
static NEXT_UNDO_GROUP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// `files` in groups that share a stem (the path without its extension, case-insensitive), in the order each group first
/// appears. A group is prepared in one call, so a TIFF listed before its raw does not take the raw's stem sidecar: a
/// later call can't take it back ([`lightcraft_engine::import::ImportJob::prepare_files`]).
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn stem_groups(files: Vec<String>) -> std::collections::VecDeque<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in files {
        let key = std::path::Path::new(&f).with_extension("").to_string_lossy().to_lowercase();
        let g = *at.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(f);
    }
    groups.into()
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
    pub imported: usize,
    /// Brought back from Recently Deleted (`onDeleted: restore`).
    pub restored: usize,
    pub duplicates: usize,
    /// The library photos the skipped duplicates match (shown when nothing new was added).
    existing: Vec<u64>,
    pub failed: usize,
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
    /// Cumulative (added, restored, commits without a report) at each history
    /// boundary. Even a failed save can leave an undoable batch in memory.
    undo_counts: std::collections::VecDeque<(usize, usize, usize)>,
    /// Only the last import entry carries the hidden tag. A temporary commit leaves it in place.
    undo_tail: Option<String>,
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
    pub fn new(paths: Vec<String>, params: Value, browse: bool) -> Self {
        ImportTask { total: paths.len(), queue: paths, params, browse, ..Default::default() }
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
            for chunk in files.chunks(lightcraft_engine::import::batch_size()) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let prepared = match lightcraft_engine::guard::catch("import", || job.prepare_files(chunk.to_vec(), &cancel)) {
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
    // the params are checked before a new album is created, so a refused import leaves no album
    let mut check = params.clone();
    check["paths"] = json!(queue);
    lightcraft_engine::cmd::library::import_params(&app.session, &check).map_err(|e| e.to_string())?;
    // The review can create the destination album before the worker starts.
    let before = (app.session.commits(), 0);
    if let Some(name) = new_album {
        let r = app.session.execute("album.create", &json!({"name": name})).map_err(|e| e.to_string())?;
        if let Some(a) = r["id"].as_u64() {
            params["album"] = json!(a);
        }
    }
    let total = queue.len();
    let mut task = ImportTask::new(queue, params, false);
    task.record_batch(&mut app.session, before, true);
    task.listed = app.review_listed.take();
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
    let total = paths.len();
    app.import = Some(ImportTask::new(paths, json!({"mode": "add"}), false));
    Ok(json!({"importing": total}))
}

/// Advance the import in progress (called every frame): start its worker, then add the batches it
/// has readied to the catalog.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(mut task) = app.import.take() else { return };
    if task.run.is_none() {
        if task.browse {
            // A folder browsed meanwhile joins the view once the synchronize is over: each would ready its files
            // against the library as it was, so both could add the same file.
            if busy_importing(app).is_err() {
                app.import = Some(task);
                return;
            }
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

impl ImportTask {
    fn begin_batch(&mut self, s: &mut lightcraft_engine::Session) -> (u64, usize) {
        if self.auto {
            return (s.commits(), 0);
        }
        // The engine checks which edits can move past this run. Close an
        // interrupted run before its counts change.
        let gap = match self.undo_tail.as_deref().and_then(|tag| s.import_undo_gap(tag, self.undo_counts.len().saturating_sub(1))) {
            Some((newer, true)) => {
                // Keep the suffix that still ends at the marked step. The sort gap
                // counts towards capacity but has no photos of its own.
                self.trim_undo(s.undo.len() - newer);
                let steps = self.undo_counts.len().saturating_sub(1);
                if let Some((left, at)) = s.fold_import_undo(steps, newer, 3, || undo_label(self)) {
                    // A switch kept above the group is now part of the gap, not
                    // the anchor. Switches below it contribute no photos.
                    let base = self.undo_counts.front().copied().unwrap_or_default();
                    let total = self.undo_counts.back().copied().unwrap_or_default();
                    self.undo_counts.clear();
                    self.undo_counts.resize(at + 1, base);
                    self.undo_counts.push_back(total);
                    let gap = newer + left - (at + 1);
                    if let Some(tag) = &self.undo_tail
                        && let Some(entry) = s.undo.iter_mut().rev().nth(gap)
                    {
                        entry.label.push_str(tag);
                    }
                    gap
                } else {
                    newer
                }
            }
            _ => {
                self.close_undo(s);
                self.undo_counts.clear();
                self.undo_counts.push_back((self.imported, self.restored, 0));
                self.undo_tail = None;
                0
            }
        };
        (s.commits(), gap)
    }

    fn record_batch(&mut self, s: &mut lightcraft_engine::Session, before: (u64, usize), reported: bool) {
        // Count only this synchronous batch's commits. Between frames even a
        // temporary background commit can advance the counter without leaving a step.
        let added = usize::try_from(s.commits().wrapping_sub(before.0)).unwrap_or(0);
        if self.auto || added == 0 {
            return;
        }
        let tag = self.undo_tail.get_or_insert_with(|| auto_import_undo_tag(NEXT_UNDO_GROUP.fetch_add(1, Ordering::Relaxed)));
        // Even after reserving room, the delivery can evict the old tail
        // when nearly all of history is intervening edits. Count only the
        // surviving import prefix, never a rating that took its place.
        let above = added.saturating_add(before.1);
        let available = if let Some(old) = s.undo.iter_mut().rev().nth(above)
            && old.label.ends_with(tag.as_str())
        {
            strip_auto_import_undo_tag(&mut old.label);
            s.undo.len().saturating_sub(above)
        } else {
            0
        };
        if let Some(last) = s.undo.last_mut() {
            last.label.push_str(tag);
        }
        // With no marked prefix, the last cumulative count becomes the
        // baseline for this delivery. All intervening edits stay outside.
        self.trim_undo(available);
        let steps = self.undo_counts.len().saturating_sub(1);
        let gap = if steps == 0 { 0 } else { s.place_import_edits(steps, before.1, added) };
        // The photo commit comes first. Optional album commits change membership, not the counts.
        let prior = self.undo_counts.back().copied().unwrap_or_default();
        self.undo_counts.resize(self.undo_counts.len().max(1) + gap, prior);
        // NotSaved leaves the photos and their history intact, but returns no
        // counts. Keep that uncertainty only while the photo step survives.
        let total = (self.imported, self.restored, prior.2 + usize::from(!reported));
        self.undo_counts.extend(std::iter::repeat_n(total, added));
        self.trim_undo(s.undo.len());
    }

    fn trim_undo(&mut self, available: usize) {
        let lost = self.undo_counts.len().saturating_sub(available + 1);
        self.undo_counts.drain(..lost);
    }

    fn close_undo(&self, s: &mut lightcraft_engine::Session) {
        let Some(tag) = self.undo_tail.as_deref() else { return };
        if let Some((newer, _)) = s.import_undo_gap(tag, self.undo_counts.len().saturating_sub(1)) {
            let end = s.undo.len() - newer;
            let steps = self.undo_counts.len().saturating_sub(1).min(end);
            let start = self.undo_counts.len().saturating_sub(steps + 1);
            // The marked steps, not the success totals, determine membership.
            // A single surviving step already has its own command label.
            if steps > 1
                && let Some(&base) = self.undo_counts.get(start)
            {
                let _ = s.fold_import_undo(steps, newer, 0, || undo_label_from(self, base));
            }
        }
        if let Some(entry) = s.undo.iter_mut().rev().chain(&mut s.redo).find(|entry| entry.label.ends_with(tag)) {
            strip_auto_import_undo_tag(&mut entry.label);
        }
    }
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
    let before = task.begin_batch(&mut app.session);
    let Some(run) = task.run.as_ref() else { return };
    let n = prepared.len();
    let (opts, now, album, album_name) = (&run.opts, run.now.as_str(), run.album, run.album_name.clone());
    let r = commit_tracked(app, task.undo_group, |s| {
        s.execute_fn("library.import", |s| {
            let report = lightcraft_engine::import::commit_batch(s, opts, now, prepared, &mut task.cleanup)?;
            lightcraft_engine::cmd::library::import_batch_done(s, report, album, album_name.as_deref())
        })
    });
    let reported = r.is_ok();
    match r {
        Ok(v) => {
            // a new album (named in the params) is created with the first photos; later batches join it
            if let (Some(a), Some(run)) = (v["album"].as_u64(), task.run.as_mut()) {
                run.album = Some(a);
            }
            let len = |k: &str| v[k].as_array().map_or(0, Vec::len);
            task.imported += len("imported");
            task.restored += len("restored");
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
            task.kept_own_profile = task.kept_own_profile.saturating_add(crate::app::kept_own_profile_count(&v));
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
        Err(e) => {
            log::warn!("import: {e}");
            task.failed += n;
            if task.auto {
                task.placement_failed += n;
            }
        }
    }
    task.record_batch(&mut app.session, before, reported);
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
    undo_label_from(task, task.undo_counts.front().copied().unwrap_or_default())
}

fn undo_label_from(task: &ImportTask, base: (usize, usize, usize)) -> String {
    if task.undo_counts.back().is_some_and(|total| total.2 != base.2 || *total == base) {
        return crate::i18n::tr("Import").to_string();
    }
    let imported = task.imported - base.0;
    let restored = task.restored - base.1;
    if imported == 0 && restored > 0 {
        crate::i18n::tr_format!("Restore {} Photo{}", restored, crate::i18n::plural_s(restored))
    } else if restored > 0 {
        crate::i18n::tr_format!("Add {} Photo{}, restore {}", imported, crate::i18n::plural_s(imported), restored)
    } else {
        crate::i18n::tr_format!("Add {} Photo{}", imported, crate::i18n::plural_s(imported))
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
    if task.undo_group.is_some() {
        // Auto Import commits on several frames, so other callers may have committed in between:
        // merge only its own steps, including when the history is at its cap.
        merge_auto_undo(app, task, &undo_label(task));
    } else {
        task.close_undo(&mut app.session);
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

/// What an import has to warn about, one paragraph each: XMP settings that were not carried over, raws that were not
/// copied as DNG, and scans that were converted without a measurement. Empty when there is nothing.
fn import_notes(task: &ImportTask) -> String {
    let warnings = (!task.warnings.is_empty()).then(|| xmp_warnings_text(&task.warnings));
    warnings.into_iter().chain(not_converted_text(&task.not_converted)).chain(not_measured_text(&task.not_measured)).collect::<Vec<_>>().join("\n\n")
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
fn not_measured_text(reasons: &[String]) -> Option<String> {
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod undo_tests {
    use super::*;
    use lightcraft_engine::{Session, catalog::Op, import::ImportJob};

    #[test]
    fn two_batches_take_one_undo_when_the_history_is_full_or_fills_mid_import() {
        let dir = tempfile::tempdir().unwrap();
        for history in [999, 1000] {
            let mut s = Session::new();
            // Fill the older history cheaply, then make an edit whose effect must survive the import's Undo.
            for _ in 1..history {
                s.commit("Older", Op::Batch { ops: Vec::new() }).unwrap();
            }
            s.execute("album.create", &json!({"name": "Before"})).unwrap();
            assert_eq!(s.undo.len(), history);
            let prior = s.catalog.albums().count();
            s.media.file_probe = Some(std::sync::Arc::new(|p: &str| {
                Ok(lightcraft_engine::media::ProbeInfo {
                    width: 60,
                    height: 40,
                    format: "JPEG".into(),
                    content_hash: Some(p.into()),
                    ..Default::default()
                })
            }));
            let mut job = ImportJob::new(&mut s, Default::default()).unwrap();
            let mut app = LightcraftApp::new(s, crate::Services { png: None, ..Default::default() });
            let mut task = ImportTask::new(vec![], json!({"mode": "add"}), false);
            // Supply the batches in order without depending on the speed of the worker.
            let (tx, rx) = std::sync::mpsc::channel();
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            for name in ["one.jpg", "two.jpg"] {
                let path = dir.path().join(name);
                std::fs::write(&path, name).unwrap();
                tx.send(job.prepare_files(vec![path.to_string_lossy().into_owned()], &cancel)).unwrap();
            }
            tx.send(Default::default()).unwrap();
            drop(tx);
            task.run = Some(ImportRun {
                runner: Runner::Thread(rx),
                cancel,
                total: job.total.clone(),
                done: job.done.clone(),
                now: job.now().to_string(),
                opts: job.opts.clone(),
                album: None,
                album_name: None,
            });
            let (done, cleanup) = std::sync::mpsc::channel();
            task.cleanup_result = Some(cleanup);
            let ctx = egui::Context::default();
            app.import = Some(task);
            tick(&mut app, &ctx);
            assert_eq!(app.session.catalog.len(), 2);
            // The final batch arrived, but the worker's disconnect has not been observed yet.
            let id = app.session.catalog.photos().next().unwrap().id;
            app.session.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
            app.import.as_mut().unwrap().cancelled = history == 999;
            tick(&mut app, &ctx);
            assert!(app.import.as_ref().unwrap().cleanup_started);
            app.session.execute("album.create", &json!({"name": "During cleanup"})).unwrap();
            done.send(0).unwrap();
            tick(&mut app, &ctx);
            assert!(app.import.is_none());
            let s = &mut app.session;
            s.undo_step().unwrap();
            assert_eq!(s.catalog.len(), 2, "the edit during cleanup has its own step");
            s.undo_step().unwrap();
            assert_eq!(s.catalog.len(), 2, "the rating after the last batch stayed above the import");
            assert_eq!(s.catalog.photo(id).unwrap().rating, 0);
            s.undo_step().unwrap();
            assert!(s.catalog.is_empty(), "both batches left together from {history} steps");
            assert_eq!(s.catalog.albums().count(), prior, "the earlier edit stayed");
            s.undo_step().unwrap();
            assert_eq!(s.catalog.albums().count(), prior - 1, "the previous step was independent");
            s.redo_step().unwrap();
            s.redo_step().unwrap();
            assert_eq!((s.catalog.len(), s.catalog.albums().count()), (2, prior));
            s.redo_step().unwrap();
            assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
        }
    }

    fn add_batch_photo(s: &mut Session) -> lightcraft_engine::catalog::PhotoId {
        use lightcraft_engine::catalog::{Photo, Source};
        let id = s.catalog.alloc_photo_id();
        let photo = Photo::new(id, Source::Demo { scene: 1 }, &format!("{}.jpg", id.0), "JPEG", 60, 40, "2026-01-01T00:00:00");
        assert!(s.commit("Batch", Op::AddPhoto { photo: Box::new(photo) }).is_ok());
        id
    }

    fn batch(s: &mut Session, task: &mut ImportTask) {
        let before = task.begin_batch(s);
        add_batch_photo(s);
        task.imported += 1;
        task.record_batch(s, before, true);
    }

    #[test]
    fn committed_batches_without_save_reports_undo_together_below_a_later_edit() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        for _ in 0..2 {
            let start = task.begin_batch(&mut s);
            add_batch_photo(&mut s);
            // A journal error follows the catalog commit, so there is no report.
            task.failed += 1;
            task.record_batch(&mut s, start, false);
        }
        assert_eq!((task.imported, task.restored), (0, 0));
        s.execute("album.create", &json!({"name": "Independent"})).unwrap();
        batch(&mut s, &mut task); // begin_batch must close the interrupted group
        task.close_undo(&mut s);
        assert_eq!(s.undo.len(), 3);
        assert_eq!(s.undo_step().unwrap(), "Batch", "a single later step keeps its name");
        assert_eq!(s.catalog.len(), 2);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), 2);
        assert_eq!(s.catalog.albums().count(), 0);
        assert_eq!(s.undo_step().unwrap(), crate::i18n::tr("Import"));
        assert!(s.catalog.is_empty());
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), 2);
        s.redo_step().unwrap();
        assert_eq!(s.catalog.albums().count(), 1);
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), 3);
    }

    #[test]
    fn a_missing_report_survives_an_early_fold_but_a_refused_batch_adds_nothing() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        let refused = task.begin_batch(&mut s);
        task.record_batch(&mut s, refused, false);
        assert!(s.undo.is_empty());
        let start = task.begin_batch(&mut s);
        add_batch_photo(&mut s);
        task.record_batch(&mut s, start, false);
        for _ in 0..998 {
            batch(&mut s, &mut task);
        }
        assert_eq!(lightcraft_engine::undo_label_text(&s.undo[0].label), crate::i18n::tr("Import"));
        task.close_undo(&mut s);
        assert_eq!(s.undo_step().unwrap(), crate::i18n::tr("Import"));
        assert!(s.catalog.is_empty());
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), 999);
    }

    #[test]
    fn a_reorder_between_batches_keeps_its_own_sort_and_undo() {
        for (batches, reorders, evicted) in [(1, 1, 0), (997, 1, 0), (997, 4, 1)] {
            let mut s = Session::with_demo();
            let ids: Vec<_> = s.visible_cloned().iter().take(4).map(|p| p.0).collect();
            let album = s.execute("album.create", &json!({"name": "Story"})).unwrap()["id"].as_u64().unwrap();
            s.selection = lightcraft_engine::Selection::single(lightcraft_engine::catalog::PhotoId(ids[0]));
            s.execute("album.addPhotos", &json!({"id": album, "ids": ids})).unwrap();
            s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
            s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
            let before = s.visible_cloned();
            let sort = s.sort;
            let count = s.catalog.len();
            let mut task = ImportTask::default();
            for _ in 0..batches {
                batch(&mut s, &mut task);
            }
            for i in 0..reorders {
                s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
                s.execute("album.orderPhotos", &json!({"ids": [before[i % 3].0]})).unwrap();
            }
            let moved = s.visible_cloned();
            assert_ne!(before, moved);
            // The next delivery can commit the photos, album creation and membership.
            let start = task.begin_batch(&mut s);
            add_batch_photo(&mut s);
            s.commit("Create destination", Op::Batch { ops: Vec::new() }).unwrap();
            s.commit("Join destination", Op::Batch { ops: Vec::new() }).unwrap();
            task.imported += 1;
            task.record_batch(&mut s, start, true);
            task.close_undo(&mut s);
            let end = s.catalog.to_snapshot();
            let expected = undo_label(&ImportTask { imported: batches + 1 - evicted, ..Default::default() });
            assert_eq!(s.undo_step().unwrap(), expected);
            assert_eq!(s.catalog.len(), count + evicted);
            assert_eq!(s.visible_cloned(), moved);
            for _ in 0..reorders {
                s.undo_step().unwrap();
            }
            assert_eq!((s.sort, s.visible_cloned()), (sort, before));
            for _ in 0..=reorders {
                s.redo_step().unwrap();
            }
            assert_eq!(s.catalog.to_snapshot(), end);
        }
    }

    #[test]
    fn a_move_that_changes_the_destination_album_stays_between_its_imports() {
        let mut s = Session::with_demo();
        let ids: Vec<_> = s.visible_cloned().iter().take(4).map(|p| p.0).collect();
        let album = s.execute("album.create", &json!({"name": "Destination"})).unwrap()["id"].as_u64().unwrap();
        s.selection = lightcraft_engine::Selection::single(lightcraft_engine::catalog::PhotoId(ids[0]));
        s.execute("album.addPhotos", &json!({"id": album, "ids": ids})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
        let mut task = ImportTask::default();
        let count = s.catalog.len();
        for i in 0..2 {
            if i == 1 {
                let first = s.visible_cloned()[0].0;
                s.execute("album.orderPhotos", &json!({"ids": [first]})).unwrap();
            }
            let start = task.begin_batch(&mut s);
            let id = add_batch_photo(&mut s);
            s.execute("album.addPhotos", &json!({"id": album, "ids": [id.0]})).unwrap();
            task.imported += 1;
            task.record_batch(&mut s, start, true);
        }
        let end = s.catalog.to_snapshot();
        let history = s.undo.len();
        task.close_undo(&mut s);
        assert_eq!(s.undo.len(), history, "neither side can cross the order change");
        s.undo_step().unwrap();
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), count + 1);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), count + 1);
        s.undo_step().unwrap();
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), count);
        for _ in 0..5 {
            s.redo_step().unwrap();
        }
        assert_eq!(s.catalog.to_snapshot(), end);
    }

    #[test]
    fn four_ratings_at_capacity_leave_one_undo_for_every_surviving_batch() {
        for (edits, another_batch) in [(4usize, false), (4, true), (16, false)] {
            let mut s = Session::new();
            let mut task = ImportTask::default();
            for _ in 0..997 {
                batch(&mut s, &mut task);
            }
            let id = s.catalog.photos().next().unwrap().id;
            s.selection = lightcraft_engine::Selection::single(id);
            // The fourth rating evicts batch one. A longer pause can evict more.
            let ratings: Vec<_> = (0..edits).map(|i| (i % 5 + 1) as u8).collect();
            for rating in &ratings {
                s.execute("photo.rate", &json!({"ids": [id.0], "rating": rating})).unwrap();
            }
            assert_eq!(s.undo.len(), 1000);
            if another_batch {
                batch(&mut s, &mut task);
            }
            task.close_undo(&mut s);
            let end = s.catalog.to_snapshot();
            let expected = undo_label(&ImportTask { imported: 1000 - edits + usize::from(another_batch), ..Default::default() });
            // The rated photo's original step has already left history. If a batch
            // followed, its independent ratings are below the combined import.
            if another_batch {
                assert_eq!(s.undo_step().unwrap(), expected);
            }
            for &rating in ratings.iter().rev() {
                assert_eq!(s.catalog.photo(id).unwrap().rating, rating);
                s.undo_step().unwrap();
                assert_eq!(s.catalog.len(), if another_batch { edits - 3 } else { 997 }, "the rating has its own step");
            }
            assert_eq!(s.catalog.photo(id).unwrap().rating, 0);
            if !another_batch {
                assert_eq!(s.undo_step().unwrap(), expected);
            }
            assert_eq!(s.catalog.len(), edits - 3, "only the evicted photos remain");
            assert!(s.catalog.photo(id).is_some());
            for _ in 0..=edits {
                s.redo_step().unwrap();
            }
            assert_eq!(s.catalog.to_snapshot(), end);
        }
    }

    #[test]
    fn a_delivery_that_evicts_the_marked_batch_never_takes_a_rating_with_it() {
        // One commit can displace the import. Three can also displace the
        // oldest rating. A shorter gap keeps the original import in the group.
        for (edits, album, surviving_photos, kept) in [(999usize, false, 1, 999), (998, true, 1, 997), (996, true, 2, 996)] {
            let mut s = Session::new();
            let id = add_batch_photo(&mut s);
            s.undo.clear();
            s.selection = lightcraft_engine::Selection::single(id);
            let mut task = ImportTask::default();
            batch(&mut s, &mut task);
            let ratings: Vec<_> = (0..edits).map(|i| (i % 5 + 1) as u8).collect();
            for rating in &ratings {
                s.execute("photo.rate", &json!({"ids": [id.0], "rating": rating})).unwrap();
            }
            let refused = task.begin_batch(&mut s);
            task.record_batch(&mut s, refused, false);
            assert_eq!(s.undo.len(), edits + 1, "a refused delivery leaves the previous marker in place");
            let before = task.begin_batch(&mut s);
            let new = add_batch_photo(&mut s);
            if album {
                let a = s.execute("album.create", &json!({"name": "Destination"})).unwrap()["id"].as_u64().unwrap();
                s.execute("album.addPhotos", &json!({"id": a, "ids": [new.0]})).unwrap();
            }
            task.imported += 1;
            task.record_batch(&mut s, before, true);
            task.close_undo(&mut s);
            let end = s.catalog.to_snapshot();
            let expected = if album { undo_label(&ImportTask { imported: surviving_photos, ..Default::default() }) } else { "Batch".to_string() };
            assert_eq!(s.undo.len(), kept + 1);
            assert_eq!(s.undo_step().unwrap(), expected);
            assert_eq!(s.catalog.len(), 3 - surviving_photos);
            assert!(s.catalog.photo(new).is_none());
            assert_eq!(s.catalog.albums().count(), 0);
            for &rating in ratings.iter().rev().take(kept) {
                assert_eq!(s.catalog.photo(id).unwrap().rating, rating);
                s.undo_step().unwrap();
            }
            assert_eq!(s.catalog.photo(id).unwrap().rating, if kept == edits { 0 } else { 1 });
            assert!(s.undo.is_empty());
            for _ in 0..=kept {
                s.redo_step().unwrap();
            }
            assert_eq!(s.catalog.to_snapshot(), end);
        }
    }

    #[test]
    fn an_evicted_tail_cannot_merge_the_replacement_history() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        for _ in 0..1000 {
            s.commit("Independent", Op::Batch { ops: Vec::new() }).unwrap();
        }
        task.close_undo(&mut s);
        assert_eq!(s.undo.len(), 1000);
        assert!(s.undo.iter().all(|entry| entry.label == "Independent"));
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        task.close_undo(&mut s);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), 2);
        assert_eq!(s.undo_step().unwrap(), "Independent");
    }

    #[test]
    fn undo_then_a_replacement_edit_on_a_full_stack_never_absorbs_that_edit() {
        let mut s = Session::with_demo();
        for _ in s.undo.len()..1000 {
            s.commit("Older", Op::Batch { ops: Vec::new() }).unwrap();
        }
        let count = s.catalog.len();
        let mut task = ImportTask::default();
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        s.undo_step().unwrap();
        s.execute("album.create", &json!({"name": "Replacement"})).unwrap();
        task.close_undo(&mut s);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), count + 1);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), count);
    }

    #[test]
    fn a_rating_of_an_existing_photo_stays_separate_below_one_import() {
        let mut s = Session::with_demo();
        let id = s.catalog.photos().find(|p| p.rating != 3).unwrap().id;
        let count = s.catalog.len();
        let history = s.undo.len();
        let initial = s.catalog.photo(id).unwrap().rating;
        let mut task = ImportTask::default();
        for _ in 0..2 {
            batch(&mut s, &mut task);
        }
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
        let rating = s.undo.last().unwrap().label.clone();
        let duplicate = task.begin_batch(&mut s);
        task.record_batch(&mut s, duplicate, true);
        assert_eq!(s.undo.last().unwrap().label, rating, "no new photos, no history change");
        for _ in 0..3 {
            batch(&mut s, &mut task);
        }
        task.close_undo(&mut s);
        let end = s.catalog.to_snapshot();
        assert_eq!(s.undo.len(), history + 2);
        assert_eq!(s.undo_step().unwrap(), undo_label(&ImportTask { imported: 5, ..Default::default() }));
        assert_eq!(s.catalog.len(), count);
        assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
        assert_eq!(s.undo_step().unwrap(), rating);
        assert_eq!(s.catalog.photo(id).unwrap().rating, initial);
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), count);
        assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
        s.redo_step().unwrap();
        assert_eq!(s.catalog.to_snapshot(), end);
    }

    #[test]
    fn a_rating_of_an_imported_photo_cannot_move_below_the_step_that_added_it() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        let id = s.catalog.photos().next().unwrap().id;
        let first = undo_label(&task);
        s.selection = lightcraft_engine::Selection::single(id);
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
        batch(&mut s, &mut task);
        task.close_undo(&mut s);
        let end = s.catalog.to_snapshot();
        assert_eq!(s.undo_step().unwrap(), "Batch");
        assert_eq!(s.catalog.len(), 2);
        assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().rating, 0);
        assert_eq!(s.undo_step().unwrap(), first);
        assert!(s.catalog.is_empty());
        for _ in 0..3 {
            s.redo_step().unwrap();
        }
        assert_eq!(s.catalog.to_snapshot(), end);
    }

    #[test]
    fn a_temporary_commit_at_capacity_does_not_move_the_end_of_the_import() {
        let mut s = Session::new();
        for _ in 0..999 {
            s.commit("Older", Op::Batch { ops: Vec::new() }).unwrap();
        }
        s.execute("album.create", &json!({"name": "Before"})).unwrap();
        let mut task = ImportTask::default();
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        // Background mask completion sets aside the oldest step, commits and
        // removes its temporary edit, then puts the oldest back (segment.rs).
        let oldest = s.undo.remove(0);
        s.commit("Temporary", Op::Batch { ops: Vec::new() }).unwrap();
        assert!(s.undo.pop().is_some());
        s.undo.insert(0, oldest);
        task.close_undo(&mut s);
        assert_eq!(s.undo_step().unwrap(), undo_label(&task));
        assert!(s.catalog.is_empty());
        assert_eq!(s.catalog.albums().count(), 1);
        s.undo_step().unwrap();
        assert_eq!(s.catalog.albums().count(), 0);
        s.redo_step().unwrap();
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), 2);
    }

    #[test]
    fn a_failed_undo_that_leaves_history_intact_does_not_split_the_import() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        batch(&mut s, &mut task);
        batch(&mut s, &mut task);
        let invalid = Op::RemovePhoto { id: lightcraft_engine::catalog::PhotoId(u64::MAX) };
        let valid = std::mem::replace(&mut s.undo.last_mut().unwrap().op, invalid);
        assert!(s.undo_step().is_err());
        assert_eq!(s.catalog.len(), 2);
        s.undo.last_mut().unwrap().op = valid;
        batch(&mut s, &mut task);
        task.close_undo(&mut s);
        assert_eq!(s.undo_step().unwrap(), undo_label(&task));
        assert!(s.catalog.is_empty());
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), 3);
    }

    #[test]
    fn an_import_longer_than_history_keeps_its_first_batch() {
        let mut s = Session::new();
        let mut task = ImportTask::default();
        for _ in 0..1001 {
            batch(&mut s, &mut task);
        }
        assert_ne!(lightcraft_engine::undo_label_text(&s.undo[0].label), undo_label(&task));
        s.execute("album.create", &json!({"name": "After the last batch"})).unwrap();
        task.close_undo(&mut s);
        assert_eq!(s.undo.len(), 2);
        assert_eq!(lightcraft_engine::undo_label_text(&s.undo[0].label), undo_label(&task));
        s.undo_step().unwrap();
        assert_eq!(s.catalog.len(), task.imported);
        assert_eq!(s.undo_step().unwrap(), undo_label(&task));
        assert!(s.catalog.is_empty());
        s.redo_step().unwrap();
        assert_eq!(s.catalog.len(), task.imported);
    }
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
        let mut task = ImportTask::new(Vec::new(), json!({}), false).auto();
        task.imported = 1;
        task
    }

    fn add_photo(session: &mut Session, id: u64, name: &str, label: &str) {
        assert!(session.commit(label, Op::AddPhoto { photo: Box::new(photo(id, name)) }).is_ok());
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
        let mut task = ImportTask::new(Vec::new(), json!({"mode": "add"}), false).auto();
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
        let mut skipped = ImportTask::new(Vec::new(), json!({"mode": "add"}), false).auto();
        (skipped.imported, skipped.failed) = (1, 1);
        app.ui.toast = None;
        quiet_finish(&mut app, &ctx, &skipped);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains("added 1 photo") && !toast.contains("failed"), "{toast}");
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
        let mut browse = ImportTask::new(Vec::new(), json!({"mode": "add"}), true);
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
        // nothing to say: no toast
        (browse.failed, browse.kept_own_profile) = (0, 0);
        assert_eq!(toast_of(&mut app, &browse), "");
    }

    /// A browse with warnings and photos it could not read says both: the count first, then the rest. Before, the
    /// warnings took the toast and the unreadable photos went unmentioned (#6289).
    #[test]
    fn a_browse_with_warnings_still_says_which_photos_were_not_readable() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let ctx = egui::Context::default();
        let mut browse = ImportTask::new(Vec::new(), json!({"mode": "add"}), true);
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
}
