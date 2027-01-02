//! Background Lightroom catalog inspection and import.
//!
//! Reading a catalog, probing its originals and staging its archive can take minutes on a
//! removable or network drive.  This task keeps that work off the owner thread: a worker reads the
//! catalog and prepares its photos in batches, each batch is added on the owner thread as it
//! arrives (photos appear while the rest is read; a cancel keeps what was added), then the archive
//! index is finished on a worker.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use lightcraft_engine::activity::{Cancel, TaskGuard};
use lightcraft_engine::lightroom_job::{LightroomArchiveFinalization, LightroomProgress, LightroomStep};
use serde_json::{Value, json};

use crate::LightcraftApp;

#[derive(Clone, Copy)]
enum Kind {
    Inspect,
    Import,
}

enum Message {
    Inspected(Result<Value, String>),
    /// The catalog was read: what adding its photos needs.
    Started(Result<Box<lightcraft_engine::lightroom_job::LightroomStart>, String>),
    /// The next photos, ready to be added.
    Batch(Result<Box<lightcraft_engine::lightroom_job::LightroomBatch>, String>),
    /// Every batch was handed over.
    Read,
    Finalized(Result<(), IndexError>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    Committing,
    Finalizing,
}

/// A result belongs to one dialog, even if another task finishes before it paints again.
pub(crate) type InspectionResult = Arc<std::sync::OnceLock<Value>>;

/// A filtered import into a new library, waiting for the catalog's type counts: the library is made
/// only when some original matches the filter.
struct NewLibraryImport {
    req: crate::lightroom_destination::Request,
    location: PathBuf,
    name: String,
    generation: u64,
    /// Only a confirmation from the destination window has a draft to return to.
    destination: Option<crate::state::Dialog>,
}

/// A Lightroom task in flight.  The receiver is polled from the egui owner thread; the activity stack shows it.
pub struct LightroomTask {
    kind: Kind,
    check_id: Option<u64>,
    /// When the dialog that asked closes, its inspection can stop.
    inspection_result: Option<std::sync::Weak<std::sync::OnceLock<Value>>>,
    /// Set on a type count that decides whether a new library is made for a filtered import.
    new_library: Option<Box<NewLibraryImport>>,
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    progress: LightroomProgress,
    rx: mpsc::Receiver<Message>,
    phase: Phase,
    cancelled: bool,
    guard: TaskGuard,
    /// The import being added (from the worker's `Started` on).
    import: Option<lightcraft_engine::lightroom_job::LightroomImport>,
    index_writer: Option<IndexWriter>,
    /// The completion report while the worker finishes the index.
    pending: Option<Value>,
    /// Photos added by batches accepted by the catalog.
    added: usize,
}

impl LightroomTask {
    /// Keep a confirmed draft while the type check runs, in case the destination needs correcting.
    pub(crate) fn keep_destination(&mut self, dialog: &crate::state::Dialog) {
        if let Some(next) = &mut self.new_library {
            next.destination = Some(dialog.clone());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn new(
        s: &lightcraft_engine::Session,
        kind: Kind,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
        progress: LightroomProgress,
        rx: mpsc::Receiver<Message>,
    ) -> Self {
        let label = match kind {
            Kind::Inspect => "Reading Lightroom catalog",
            Kind::Import => "Importing Lightroom catalog",
        };
        let guard = s.activity.start("lightroom", label, Cancel::Flag(cancel.clone()));
        let task = Self {
            kind,
            path,
            cancel,
            progress,
            rx,
            phase: Phase::Reading,
            cancelled: false,
            guard,
            check_id: None,
            inspection_result: None,
            new_library: None,
            import: None,
            index_writer: None,
            pending: None,
            added: 0,
        };
        task.refresh();
        task
    }

    /// Move to `phase`; reading (and adding batch by batch) can stop, the final step runs to the end.
    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.guard.set_cancellable(phase == Phase::Reading);
        self.refresh();
    }

    /// Bring the activity row up to date: while reading, the step under way and its own count
    /// (reading the photos takes nearly all of an import, so it is counted, not waited out);
    /// then what is being done.
    fn refresh(&self) {
        let (step, done, total) = self.progress.step();
        let detail = match (self.phase, self.kind, step) {
            (Phase::Reading, Kind::Inspect, _) => "",
            (Phase::Reading, Kind::Import, LightroomStep::Catalog) => crate::i18n::tr("Reading Lightroom catalog…"),
            (Phase::Reading, Kind::Import, LightroomStep::ReadPhotos) => crate::i18n::tr("Reading photos…"),
            (Phase::Reading, Kind::Import, LightroomStep::Folders) => crate::i18n::tr("Listing folders…"),
            (Phase::Reading, Kind::Import, LightroomStep::Sidecars) => crate::i18n::tr("Looking for sidecar files…"),
            (Phase::Reading, Kind::Import, LightroomStep::AddPhotos) => crate::i18n::tr("Adding photos…"),
            (Phase::Committing, ..) => crate::i18n::tr("Adding Lightroom photos…"),
            (Phase::Finalizing, ..) => crate::i18n::tr("Saving Lightroom import index…"),
        };
        if self.phase == Phase::Reading {
            self.guard.progress(done as u64, total as u64);
        } else {
            self.guard.progress(0, 0);
        }
        self.guard.detail(detail);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn status(&self) -> Value {
        let kind = match self.kind {
            Kind::Inspect => "inspect",
            Kind::Import => "import",
        };
        let phase = match self.phase {
            Phase::Reading => "reading",
            Phase::Committing => "committing",
            Phase::Finalizing => "finalizing",
        };
        let (step, done, total) = self.progress.step();
        let step = match step {
            LightroomStep::Catalog => "catalog",
            LightroomStep::ReadPhotos => "readPhotos",
            LightroomStep::Folders => "folders",
            LightroomStep::Sidecars => "sidecars",
            LightroomStep::AddPhotos => "addPhotos",
        };
        json!({
            "running": true,
            "kind": kind,
            "path": self.path,
            "phase": phase,
            "step": step,
            "done": done,
            "total": total,
            "fraction": self.progress.fraction(),
            "added": self.added,
            "cancelled": self.cancelled || (self.phase == Phase::Reading && self.cancel.load(Ordering::Relaxed)),
        })
    }

    fn cancel(&mut self) {
        if self.phase == Phase::Reading {
            self.cancelled = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for LightroomTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Why a browser build doesn't import a Lightroom catalog.
pub(crate) const UNSUPPORTED_IN_BROWSER: &str =
    "Lightroom catalog import is unavailable in browser builds; open the catalog in the native LightCraft app";

#[cfg(target_arch = "wasm32")]
fn unsupported_wasm() -> Result<Value, String> {
    Err(UNSUPPORTED_IN_BROWSER.into())
}

/// Tests: a catalog import that never ends while the returned value lives, so a drop meets it pending.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn stall_import(app: &mut LightcraftApp) -> Box<dyn std::any::Any> {
    let (tx, rx) = mpsc::channel::<Message>();
    let task = LightroomTask::new(
        &app.session,
        Kind::Import,
        PathBuf::from("catalog.lrcat"),
        Arc::new(AtomicBool::new(false)),
        LightroomProgress::default(),
        rx,
    );
    app.lightroom = Some(task);
    Box::new(tx)
}

/// Whether a Lightroom task currently owns the catalog transition.
pub fn is_running(app: &LightcraftApp) -> bool {
    app.lightroom.is_some()
}

/// Whether a Lightroom catalog is being imported (an inspection adds nothing).
pub(crate) fn is_importing(app: &LightcraftApp) -> bool {
    app.lightroom.as_ref().is_some_and(|task| matches!(task.kind, Kind::Import))
}

#[cfg(not(target_arch = "wasm32"))]
fn busy(app: &LightcraftApp) -> Result<(), String> {
    if app.lightroom.is_some() {
        return Err("a Lightroom catalog task is already running".into());
    }
    if app.import.is_some() || app.scan.is_some() {
        return Err("an import is running".into());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_inspect(
    inspection: lightcraft_engine::lightroom_job::LightroomInspection,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<Message>,
    ctx: egui::Context,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lc-lightroom-inspect".into())
        .spawn(move || {
            let result = lightcraft_engine::guard::catch("Lightroom inspect", || inspection.run(&cancel)).and_then(|r| {
                r.map_err(|e| match e {
                    lightcraft_engine::EngineError::BadParams { msg, .. } => msg,
                    e => e.to_string(),
                })
            });
            let _ = tx.send(Message::Inspected(result));
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start Lightroom inspect: {e}"))
}

/// Batches a worker may have ready before the owner thread added them.
#[cfg(not(target_arch = "wasm32"))]
const BATCHES_AHEAD: usize = 2;

#[cfg(not(target_arch = "wasm32"))]
fn spawn_prepare(
    mut job: lightcraft_engine::lightroom_job::LightroomJob,
    cancel: Arc<AtomicBool>,
    tx: mpsc::SyncSender<Message>,
    ctx: egui::Context,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lc-lightroom-import".into())
        .spawn(move || {
            let started =
                lightcraft_engine::guard::catch("Lightroom import", || job.start(&cancel)).and_then(|r| r.map(Box::new).map_err(|e| e.to_string()));
            let ok = started.is_ok();
            if tx.send(Message::Started(started)).is_err() || !ok {
                ctx.request_repaint();
                return;
            }
            ctx.request_repaint();
            loop {
                let next = lightcraft_engine::guard::catch("Lightroom import", || job.next_batch(&cancel))
                    .unwrap_or_else(|e| Some(Err(lightcraft_engine::EngineError::Other(e))));
                let Some(batch) = next else {
                    let _ = tx.send(Message::Read);
                    break;
                };
                let failed = batch.is_err();
                match tx.send(Message::Batch(batch.map(Box::new).map_err(|e| e.to_string()))) {
                    // The owner dropped the task (for example while closing): staged copies/moves
                    // must be put back even though no UI receiver remains to accept the result.
                    Err(mpsc::SendError(Message::Batch(Ok(batch)))) => {
                        batch.rollback();
                        break;
                    }
                    Err(_) => break,
                    Ok(()) if failed => break,
                    Ok(()) => {}
                }
                ctx.request_repaint();
            }
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start Lightroom import: {e}"))
}

enum IndexError {
    Catalog(String),
    Write(String),
}

type IndexResult = Result<(), IndexError>;
type IndexJob = Box<dyn FnOnce() -> IndexResult + Send>;

#[derive(Default)]
struct IndexQueue {
    next: Option<IndexJob>,
    finished: Option<(mpsc::Sender<Message>, egui::Context)>,
    closed: bool,
}

/// One writer per import. Each snapshot includes all earlier identities, so a newer one can
/// replace one waiting to run. Completion arrives after the outstanding write and final snapshot.
struct IndexWriter {
    queue: Arc<(std::sync::Mutex<IndexQueue>, std::sync::Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl IndexWriter {
    #[cfg(not(target_arch = "wasm32"))]
    fn start() -> Result<Self, String> {
        let queue: Arc<(std::sync::Mutex<IndexQueue>, std::sync::Condvar)> = Arc::default();
        let shared = queue.clone();
        let worker = std::thread::Builder::new()
            .name("lc-lightroom-index".into())
            .spawn(move || {
                let (lock, ready) = &*shared;
                let mut result = Ok(());
                loop {
                    let job = {
                        let queue = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        let mut queue =
                            ready.wait_while(queue, |queue| queue.next.is_none() && !queue.closed).unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(job) = queue.next.take() else {
                            if let Some((tx, ctx)) = queue.finished.take() {
                                let _ = tx.send(Message::Finalized(result));
                                ctx.request_repaint();
                            }
                            return;
                        };
                        job
                    };
                    result = lightcraft_engine::guard::catch("Lightroom import index", job).unwrap_or_else(|e| Err(IndexError::Write(e)));
                    if let Err(IndexError::Catalog(e) | IndexError::Write(e)) = &result {
                        log::warn!("Lightroom import index: {e}");
                    }
                }
            })
            .map_err(|e| format!("could not start Lightroom import index writer: {e}"))?;
        Ok(Self { queue, worker: Some(worker) })
    }

    fn write(&self, job: IndexJob) {
        let (lock, ready) = &*self.queue;
        lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner).next = Some(job);
        ready.notify_one();
    }

    /// Keep any waiting snapshot if finishing produced no usable replacement.
    fn finish(&self, final_write: Option<IndexJob>, tx: mpsc::Sender<Message>, ctx: egui::Context) {
        let (lock, ready) = &*self.queue;
        let mut queue = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if final_write.is_some() {
            queue.next = final_write;
        }
        queue.finished = Some((tx, ctx));
        queue.closed = true;
        ready.notify_one();
    }

    fn close(&self) {
        let (lock, ready) = &*self.queue;
        lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner).closed = true;
        ready.notify_one();
    }

    fn drain(mut self) {
        self.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for IndexWriter {
    fn drop(&mut self) {
        self.close();
    }
}

/// Stop accepting batches and finish the index writes already queued before closing a library.
pub fn drain_index_before_close(app: &mut LightcraftApp) {
    if let Some(mut task) = app.lightroom.take() {
        let writer = task.index_writer.take();
        drop(task);
        if let Some(writer) = writer {
            writer.drain();
        }
    }
}

/// Request the log flush on the owner, then wait for it on the worker before writing identities.
fn index_job(session: &mut lightcraft_engine::Session, index: LightroomArchiveFinalization) -> Result<IndexJob, String> {
    let flush = session.flush_log_later().map_err(|e| e.to_string())?;
    Ok(Box::new(move || {
        flush().map_err(|e| IndexError::Catalog(e.to_string()))?;
        index.finish().map_err(|e| IndexError::Write(e.to_string()))
    }))
}

// JSON can escape each byte of a text chunk into as many as six wire bytes. Leave room under
// the connected client's 64 MiB limit for that expansion and the control reply envelope.
const CHECK_PAGE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) enum CheckResult {
    Inline(Value),
    Paged { summary: Value, report: String },
}

impl CheckResult {
    fn new(value: Value) -> Self {
        let report = value.to_string();
        if report.len() <= CHECK_PAGE_BYTES {
            return Self::Inline(value);
        }
        let preview = &value["migrationPreview"];
        let count = |list: &Value| list.as_array().map(Vec::len);
        let mut summary = json!({
            "checkId": value["checkId"],
            "photos": value["photos"],
            "collections": value["collections"],
            "fileTypeCount": value["fileTypes"].as_object().map(serde_json::Map::len),
            "warningCount": count(&value["warnings"]),
            "skippedCount": count(&value["skipped"]),
            "missingCount": count(&value["missing"]),
            "migrationPreview": {
                "additions": preview["additions"],
                "existing": preview["existing"],
                "warningCount": count(&preview["warnings"]),
                "blockingErrorCount": count(&preview["blockingErrors"]),
            },
        });
        for field in ["path", "fileTypes"] {
            if let Some(value) = value.get(field).filter(|value| value.to_string().len() <= CHECK_PAGE_BYTES) {
                summary[field] = value.clone();
            }
        }
        Self::Paged { summary, report }
    }

    fn page(&self, offset: usize) -> Option<Value> {
        match self {
            Self::Inline(value) => (offset == 0).then(|| value.clone()),
            Self::Paged { summary, report } => {
                if offset >= report.len() || !report.is_char_boundary(offset) {
                    return None;
                }
                let end = report.floor_char_boundary(offset.saturating_add(CHECK_PAGE_BYTES));
                let mut reply = summary.clone();
                reply["reportPage"] = json!({
                    "offset": offset,
                    "text": &report[offset..end],
                    "nextOffset": (end < report.len()).then_some(end),
                });
                Some(reply)
            }
        }
    }
}

/// A dialog takes its own result. Control checks keep their pages by ID and publish the first page
/// to synchronous callers, deferred waiters and legacy status requests.
fn store_result(app: &mut LightcraftApp, task: &LightroomTask, mut value: Value) {
    if let Some(id) = task.check_id {
        value["checkId"] = json!(id);
        let report = CheckResult::new(value);
        value = report.page(0).unwrap_or_default();
        if app.lightroom_checks.len() == 4 {
            app.lightroom_checks.pop_front();
        }
        app.lightroom_checks.push_back((id, report));
    }
    for waiting in std::mem::take(&mut app.lightroom_waiting) {
        let _ = waiting.send(crate::control::success(value.clone()));
    }
    if let Some(result) = &task.inspection_result {
        app.lightroom_last.get_or_insert_with(|| value.clone());
        if let Some(result) = result.upgrade() {
            let _ = result.set(value);
        }
    } else {
        app.lightroom_last = Some(value);
    }
}

/// Describe the outcome for the toast and result dialog.
fn result_message(kind: Kind, value: &Value) -> String {
    let mut message = if let Some(e) = value.get("error").and_then(Value::as_str) {
        let warning = value.get("indexWarning").and_then(Value::as_str).map_or(String::new(), |w| format!("; index warning: {w}"));
        if matches!(kind, Kind::Inspect) {
            crate::i18n::tr_format!("Lightroom inspection failed: {e}{warning}", e = e, warning = warning)
        } else {
            crate::i18n::tr_format!("Lightroom import failed: {e}{warning}", e = e, warning = warning)
        }
    } else if value.get("cancelled").and_then(Value::as_bool).unwrap_or(false) {
        match value["imported"].as_u64().filter(|n| *n > 0 && matches!(kind, Kind::Import)) {
            // what was added stays: importing the catalog again continues
            Some(imported) => crate::i18n::tr_format!("Lightroom import cancelled · {imported} photos added", imported = imported),
            None => {
                crate::i18n::tr(if matches!(kind, Kind::Inspect) { "Lightroom inspection cancelled" } else { "Lightroom import cancelled" }).into()
            }
        }
    } else if matches!(kind, Kind::Inspect) && value.get("migrationPreview").is_some() {
        crate::i18n::tr("The check before import is complete.").to_owned()
    } else if matches!(kind, Kind::Inspect) && value.get("missing").is_none() {
        crate::i18n::tr("File types counted without checking the originals.").to_owned()
    } else if matches!(kind, Kind::Inspect) {
        let photos = value["photos"].as_u64().unwrap_or(0);
        let collections = value["collections"].as_u64().unwrap_or(0);
        let missing = value["missing"].as_array().map_or(0, Vec::len);
        crate::i18n::tr_format!(
            "Lightroom catalog inspected: {photos} photos, {collections} collections, {missing} missing",
            photos = photos,
            collections = collections,
            missing = missing
        )
    } else {
        let report = value.get("report").unwrap_or(value);
        let imported = report["imported"].as_u64().unwrap_or(0);
        let failed = report["failed"].as_array().map_or(0, Vec::len);
        let warning = value.get("indexWarning").and_then(Value::as_str);
        if let Some(warning) = warning {
            crate::i18n::tr_format!(
                "Lightroom import complete: {imported} photos added; index warning: {warning}",
                imported = imported,
                warning = warning
            )
        } else if failed == 0 {
            crate::i18n::tr_format!("Lightroom import complete: {imported} photos added", imported = imported)
        } else {
            crate::i18n::tr_format!("Lightroom import complete: {imported} photos added, {failed} failed", imported = imported, failed = failed)
        }
    };
    let cancelled = value["cancelled"] == true;
    if cancelled
        && value.get("error").is_none()
        && let Some(warning) = value["indexWarning"].as_str()
    {
        message = crate::i18n::tr_format!("{message} · Import index warning: {warning}", message = message, warning = warning);
    }
    message
}

/// The task is over: keep its result (with the catalog's `path`) for `status` and say how it went.
fn terminal(app: &mut LightcraftApp, ctx: &egui::Context, task: &LightroomTask, mut value: Value) {
    let kind = task.kind;
    if let Some(o) = value.as_object_mut() {
        o.entry("path").or_insert_with(|| json!(task.path));
        if !o.contains_key("migrationPreview")
            && let Some(library) = app.session.library.as_ref().filter(|l| l.on_disk)
        {
            o.entry("library").or_insert_with(|| json!(library.dir.to_string_lossy()));
        }
    }
    let message = result_message(kind, &value);
    let cancelled = value["cancelled"] == true;
    if matches!(kind, Kind::Import) && (!cancelled || value.get("indexWarning").is_some() || value.get("error").is_some()) {
        app.lightroom_results.push(result_dialog(&value, &message, &app.session.catalog));
        show_result(app);
    }
    let imported = matches!(kind, Kind::Import) && !cancelled && value.get("error").is_none();
    let missing_after_import = missing_after_import(imported, &value);
    // a count that only decides whether a new library is made goes on to the import when an original matches
    settle(app, ctx, task, value, message);
    // several catalogs chosen: the next one merges into the library this one went into; a cancelled or failed
    // import, or another library open by now, ends the batch. Only the end of the import the batch follows moves it.
    let batch = if matches!(kind, Kind::Import) { app.lightroom_queue.take_if(|b| std::path::Path::new(&b.after) == task.path) } else { None };
    if let Some(batch) = batch.filter(|_| imported) {
        if batch.library != app.session.library_generation() {
            app.toast_for(ctx, crate::i18n::tr("Another library was opened: the other Lightroom catalogs were not imported").to_string(), 6.0);
        } else if let Some((next, rest)) = batch.rest.split_first() {
            let req = crate::lightroom_destination::Request { into: Some(crate::lightroom_destination::Destination::Open), ..Default::default() };
            if let Err(e) = import_batch(app, next, rest, &req) {
                app.toast_for(ctx, crate::i18n::tr_format!("{next} was not imported: {e}", next = next, e = e), 6.0);
            }
        }
    }
    search_after_import(app, ctx, missing_after_import);
}

/// The originals a finished import couldn't find (not every photo missing in the library): `None` when it didn't
/// import or found them all.
fn missing_after_import(imported: bool, value: &Value) -> Option<Vec<Value>> {
    if !imported {
        return None;
    }
    value.get("report").unwrap_or(value)["missing"].as_array().filter(|m| !m.is_empty()).cloned()
}

/// Settings ▸ Missing photos: the originals the import couldn't find are looked for on the other drives (once the
/// batch's other catalogs are in, when several were chosen).
fn search_after_import(app: &mut LightcraftApp, ctx: &egui::Context, missing: Option<Vec<Value>>) {
    if let Some(paths) = missing.filter(|_| app.ui.settings.missing_other_drives_auto) {
        search_other_drives(app, ctx, paths);
    }
}

/// Settings ▸ Missing photos: look for `paths` (originals an import couldn't find) on the other drives, now or, while
/// a search for missing photos runs (it took its photos before this import) or a batch's next catalog is imported,
/// as soon as that ends. Each frame calls it with none to start what waits. Paths of a library that is no longer
/// open are dropped. A search that can't start says so, and points to the menu item.
pub(crate) fn search_other_drives(app: &mut LightcraftApp, ctx: &egui::Context, paths: Vec<Value>) {
    let library = app.session.library_generation();
    if app.other_drives_waiting_in != library {
        app.other_drives_waiting.clear();
        app.other_drives_waiting_in = library;
    }
    app.other_drives_waiting.extend(paths);
    if app.other_drives_waiting.is_empty()
        || app.lightroom.is_some()
        || app.tasks.is_running("Find Missing Photos on Other Drives")
        || app.tasks.is_running("Find Missing Photos")
    {
        return;
    }
    let paths = std::mem::take(&mut app.other_drives_waiting);
    if let Some(Err(e)) = crate::menus::run_ui_command(app, "file.findMissingOnOtherDrives", &json!({"paths": paths})) {
        log::warn!("the search on other drives after a Lightroom import didn't start: {e}");
        app.toast_error(
            ctx,
            crate::i18n::tr_format!(
                "The imported photos that are missing weren't looked for on the other drives ({e}): use File → Find Missing Photos on Other Drives",
                e = e
            ),
        );
    }
}

/// Whether the counted originals (`fileTypes` of a types-only inspection) hold one of the wanted types.
fn some_original_matches(counts: &Value, req: &crate::lightroom_destination::Request) -> bool {
    match (counts.get("fileTypes").and_then(Value::as_object), &req.file_types) {
        (Some(counts), Some(types)) => types.iter().any(|ext| counts.contains_key(ext)),
        _ => true,
    }
}

/// Free the catalog slot and report the result. A type count that decides whether a new library is
/// made reports nothing when it finds a match: the library and its import follow.
fn settle(app: &mut LightcraftApp, ctx: &egui::Context, task: &LightroomTask, mut value: Value, mut message: String) {
    if let Some(next) = new_library_next(task, &mut value, &mut message) {
        let path = task.path.to_string_lossy();
        let Err(e) = start_new_library(app, &path, next) else { return };
        value = json!({"error": e, "path": task.path});
        message = crate::i18n::tr_format!("{next} was not imported: {e}", next = path, e = e);
    }
    // A failed check or refused folder can be corrected just like a synchronous
    // refusal. Never replace another dialog or return to an old library.
    if value.get("error").is_some()
        && app.ui.dialog.is_none()
        && let Some(dialog) = task.new_library.as_ref().and_then(|next| next.destination.as_ref())
        && crate::lightroom_destination::keeps_open_on_error(app, dialog)
    {
        app.ui.dialog = Some(dialog.clone());
    }
    store_result(app, task, value);
    app.toast_for(ctx, message, 6.0);
}

/// The new library a finished type count leads to: `None` when this was no such count, it failed or
/// was cancelled, or no original matches (then `value` and `message` become that refusal).
fn new_library_next<'a>(task: &'a LightroomTask, value: &mut Value, message: &mut String) -> Option<&'a NewLibraryImport> {
    let next = task.new_library.as_deref().filter(|_| value.get("error").is_none() && value.get("cancelled") != Some(&Value::Bool(true)))?;
    if some_original_matches(value, &next.req) {
        return Some(next);
    }
    let why = "no originals in the catalog match the selected file types";
    *value = json!({"error": why, "path": task.path});
    *message = crate::i18n::tr_format!("Lightroom import failed: {e}{warning}", e = why, warning = "");
    None
}

/// Make the library and start the import once the type count has found a match.
fn start_new_library(app: &mut LightcraftApp, path: &str, next: &NewLibraryImport) -> Result<Value, String> {
    if next.generation == app.session.library_generation() {
        crate::lightroom_destination::create_and_import(app, path, &next.req, &next.location, &next.name)
    } else {
        Err(crate::i18n::tr("Another library was opened: the catalog was not imported").to_owned())
    }
}

/// `into: "new"` with a type filter: count the catalog's types on the worker first, and make the new
/// library, open it and import only when an original matches (see [`terminal`]). Reading the catalog
/// can take long, so it must not stall the window; its activity row can stop it.
pub(crate) fn check_types_then_new_library(
    app: &mut LightcraftApp,
    path: &str,
    req: &crate::lightroom_destination::Request,
    location: &std::path::Path,
    name: &str,
) -> Result<Value, String> {
    let mut started = app.run("library.inspectLightroom", json!({"path": path, "typesOnly": true}))?;
    let generation = app.session.library_generation();
    let task = app.lightroom.as_mut().ok_or_else(|| crate::i18n::tr("The file types could not be read.").to_owned())?;
    task.new_library =
        Some(Box::new(NewLibraryImport { req: req.clone(), location: location.to_path_buf(), name: name.to_owned(), generation, destination: None }));
    if let Some(o) = started.as_object_mut() {
        o.insert("checking".into(), json!("fileTypes"));
    }
    Ok(started)
}

/// Catalogs chosen together, waiting for the import of `after` to end: then the first of `rest` is imported into
/// the library `after` went into (`library`, its generation), followed by the others.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub after: String,
    pub library: u64,
    pub rest: Vec<String>,
}

/// Import `first` as `req` says and the `rest` after it, one by one into the same library: once `first`'s import
/// starts they wait for it ([`Batch`]); while its destination window asks, the window keeps them, and closing it
/// drops them. A refused request changes no batch.
pub(crate) fn import_batch(
    app: &mut LightcraftApp,
    first: &str,
    rest: &[String],
    req: &crate::lightroom_destination::Request,
) -> Result<Value, String> {
    if !rest.is_empty() && req.file_types.is_some() {
        return Err(crate::i18n::tr("Choose one catalog at a time to filter by file type.").to_owned());
    }
    let r = crate::lightroom_destination::import(app, first, req)?;
    if !rest.is_empty() {
        if app.lightroom.as_ref().is_some_and(|t| t.path == std::path::Path::new(first)) {
            app.lightroom_queue = Some(Batch { after: first.to_string(), library: app.session.library_generation(), rest: rest.to_vec() });
        } else if let Some(crate::state::Dialog::LightroomDestination { catalog, then, .. }) = app.ui.dialog.as_mut()
            && catalog == first
        {
            *then = rest.to_vec();
        }
    }
    Ok(r)
}

fn show_result(app: &mut LightcraftApp) {
    if app.ui.dialog.is_none() && !app.lightroom_results.is_empty() {
        app.ui.dialog = Some(app.lightroom_results.remove(0));
    }
}

/// The lasting result window for an inspect or import: counts, failures, missing originals, the
/// skipped images (one line, in the UI language) and at most eight warnings. Show in Library goes
/// to the lowest mapped photo that is not in Recently Deleted, where All Photos can show it.
fn result_dialog(value: &Value, summary: &str, catalog: &lightcraft_catalog::Catalog) -> crate::state::Dialog {
    let report = value.get("report").unwrap_or(value);
    let mut details = Vec::new();
    if let Some(photos) = report["photos"].as_u64() {
        details.push(crate::i18n::tr_format!(
            "{photos} catalog records processed; {collections} collections.",
            photos = photos,
            collections = report["collections"].as_u64().unwrap_or(0)
        ));
    }
    if let Some(failures) = report["failed"].as_array() {
        details
            .extend(failures.iter().take(4).map(|failure| format!("{}: {}", failure[0].as_str().unwrap_or(""), failure[1].as_str().unwrap_or(""))));
    }
    let missing = report["missing"].as_array().map_or(0, Vec::len);
    if missing > 0 {
        details.push(crate::i18n::tr_format!(
            "{missing} originals are missing. Their catalog records are available; use Find Missing Photos to relink them.",
            missing = missing
        ));
    }
    let in_trash = report["inRecentlyDeleted"].as_u64().unwrap_or(0);
    if in_trash > 0 {
        details.push(crate::i18n::tr_format!(
            "{in_trash} catalog photos are in this library's Recently Deleted and stay there; restore them from Recently Deleted to see them.",
            in_trash = in_trash
        ));
    }
    // images whose catalog records are incomplete come as data (`skipped`), said here in the UI
    // language; their ids are in the report for the CLI and agents
    let skipped = report["skipped"].as_array().map_or(0, Vec::len);
    if skipped > 0 {
        details.push(crate::i18n::tr_format!(
            "{skipped} catalog images were not imported because their records in the catalog are incomplete.",
            skipped = skipped
        ));
    }
    // photos that kept their own profile (made for another camera), said as a file import says it
    details.extend(crate::app::kept_own_profile_text(crate::app::kept_own_profile_count(value)));
    if let Some(warning) = value.get("indexWarning").and_then(Value::as_str) {
        details.push(warning.to_string());
    }
    if let Some(warnings) = report["warnings"].as_array() {
        // Results can contain one warning per image; keep the dialog bounded.
        details.extend(warnings.iter().take(8).filter_map(Value::as_str).map(str::to_string));
        if warnings.len() > 8 {
            details.push(crate::i18n::tr_format!("{count} more warnings.", count = warnings.len() - 8));
        }
    }
    // a catalog photo can map to a library photo left in Recently Deleted (#2589), which All
    // Photos doesn't show
    let live = |id: &u64| catalog.photo(lightcraft_catalog::PhotoId(*id)).is_some_and(|p| !p.deleted);
    let first = (value.get("error").is_none() && value["cancelled"] != true)
        .then(|| report["mapping"].as_object()?.values().filter_map(Value::as_u64).filter(live).min())
        .flatten();
    crate::state::Dialog::LightroomResult {
        summary: summary.to_string(),
        library: report["library"].as_str().or_else(|| value["library"].as_str()).map(str::to_string),
        details,
        first,
    }
}

/// Use the ordinary inspection command and its cancellable activity. Keep a
/// private completion for the dialog and leave an earlier status result intact.
pub(crate) fn inspect_for_dialog(app: &mut LightcraftApp, params: Value) -> Result<InspectionResult, String> {
    let previous = app.lightroom_last.take();
    let started = app.run("library.inspectLightroom", params);
    app.lightroom_last = previous;
    started?;
    let task = app.lightroom.as_mut().ok_or_else(|| crate::i18n::tr("Catalog inspection did not start.").to_owned())?;
    let result = InspectionResult::default();
    task.inspection_result = Some(Arc::downgrade(&result));
    // The dialog owns this check: its result is not kept for polling, so it has no handle to poll.
    task.check_id = None;
    Ok(result)
}

pub(crate) fn cancel_dialog_inspection(app: &mut LightcraftApp, result: &InspectionResult) {
    if app.lightroom.as_ref().and_then(|task| task.inspection_result.as_ref()).is_some_and(|pending| pending.ptr_eq(&Arc::downgrade(result))) {
        let _ = app.run("library.inspectLightroom", json!({"status": true, "cancel": true}));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn start_inspect(app: &mut LightcraftApp, path: PathBuf, params: &Value, ctx: &egui::Context) -> Result<Value, String> {
    busy(app)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let inspection = lightcraft_engine::lightroom_job::LightroomInspection::new(&app.session, path.clone(), params).map_err(|e| e.to_string())?;
    let progress = inspection.progress();
    let (tx, rx) = mpsc::channel();
    spawn_inspect(inspection, cancel.clone(), tx, ctx.clone())?;
    app.lightroom_last = None;
    let mut task = LightroomTask::new(&app.session, Kind::Inspect, path.clone(), cancel, progress, rx);
    let mut result = json!({"running": true, "kind": "inspect", "path": path});
    if params["migrationPreview"] == true {
        // A handle from an earlier run of the desktop must not name a check of this one, so the numbers start
        // from the start time (below 2^53, which JSON clients keep exactly).
        static NEXT_CHECK: std::sync::OnceLock<std::sync::atomic::AtomicU64> = std::sync::OnceLock::new();
        let first = || {
            let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            std::sync::atomic::AtomicU64::new(((millis & 0xFFFF_FFFF) << 16) | 1)
        };
        let id = NEXT_CHECK.get_or_init(first).fetch_add(1, Ordering::Relaxed);
        task.check_id = Some(id);
        result["checkId"] = json!(id);
    }
    app.lightroom = Some(task);
    Ok(result)
}

#[cfg(not(target_arch = "wasm32"))]
fn start_import(app: &mut LightcraftApp, path: PathBuf, params: &Value, ctx: &egui::Context) -> Result<Value, String> {
    busy(app)?;
    crate::import::busy_synchronizing(app)?;
    let update_existing = params.get("updateExisting").and_then(Value::as_bool).unwrap_or(false);
    let types = lightcraft_engine::lightroom_catalog::parse_file_types(params)?;
    let job = lightcraft_engine::lightroom_job::LightroomJob::new(&mut app.session, path.clone(), update_existing)
        .map_err(|e| e.to_string())?
        .with_file_types(types);
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = job.progress();
    let (tx, rx) = mpsc::sync_channel(BATCHES_AHEAD);
    let index_writer = IndexWriter::start()?;
    spawn_prepare(job, cancel.clone(), tx, ctx.clone())?;
    let mut task = LightroomTask::new(&app.session, Kind::Import, path.clone(), cancel, progress, rx);
    task.index_writer = Some(index_writer);
    app.lightroom_last = None;
    app.lightroom = Some(task);
    Ok(json!({"running": true, "kind": "import", "path": path}))
}

/// Run Lightroom UI commands before the generic engine dispatcher.
pub fn command(app: &mut LightcraftApp, id: &str, p: &Value, ctx: &egui::Context) -> Result<Value, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, id, p, ctx);
        return unsupported_wasm();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = p.get("path").and_then(Value::as_str).map(PathBuf::from);
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
        let status = p.get("status").and_then(Value::as_bool).unwrap_or(false) || path.is_none();
        if let Some(check) = p.get("checkId") {
            if id != "library.inspectLightroom" || !status {
                return Err("checkId requires a library.inspectLightroom status request".into());
            }
            let check = check.as_u64().ok_or("checkId must be a check number")?;
            return check_status(app, ctx, p, check, wait);
        }
        if p.get("reportOffset").is_some() {
            return Err("reportOffset requires a library.inspectLightroom checkId".into());
        }
        if status {
            if p.get("cancel").and_then(Value::as_bool).unwrap_or(false)
                && let Some(task) = app.lightroom.as_mut()
            {
                task.cancel();
            }
            if wait && app.lightroom.is_some() {
                return wait_for(app, ctx, std::time::Duration::from_secs(600));
            }
            return Ok(app.lightroom.as_ref().map(LightroomTask::status).or_else(|| app.lightroom_last.clone()).unwrap_or(Value::Null));
        }
        let Some(path) = path else { return Err("missing `path`".into()) };
        let result = if id == "library.inspectLightroom" { start_inspect(app, path, p, ctx) } else { start_import(app, path, p, ctx) }?;
        if wait {
            return wait_for(app, ctx, std::time::Duration::from_secs(600));
        }
        Ok(result)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn check_status(app: &mut LightcraftApp, ctx: &egui::Context, params: &Value, check: u64, wait: bool) -> Result<Value, String> {
    let offset = match params.get("reportOffset") {
        Some(value) => value.as_u64().and_then(|offset| usize::try_from(offset).ok()).ok_or("reportOffset must be a nonnegative byte offset")?,
        None => 0,
    };
    if let Some(task) = app.lightroom.as_mut().filter(|task| task.check_id == Some(check)) {
        if offset != 0 {
            return Err("report pages are available after the check finishes".into());
        }
        if params["cancel"] == true {
            task.cancel();
        }
        if wait {
            return wait_for(app, ctx, std::time::Duration::from_secs(600));
        }
        let mut status = task.status();
        status["checkId"] = json!(check);
        return Ok(status);
    }
    let (_, result) = app.lightroom_checks.iter().find(|(id, _)| *id == check).ok_or_else(|| format!("unknown or expired check {check}"))?;
    result.page(offset).ok_or_else(|| format!("invalid reportOffset for check {check}"))
}

/// A control request with `wait`: the command runs without waiting, and when its task is still running the answer goes to
/// `reply` when it ends, so the window keeps drawing meanwhile (#6003). `wait_for` is for callers that have no window.
#[cfg(not(target_arch = "wasm32"))]
pub fn ask(app: &mut LightcraftApp, id: &str, p: &Value, reply: std::sync::mpsc::Sender<Value>) -> crate::control::Outcome {
    use crate::control::{Outcome, failure, success};
    let mut now = p.clone();
    now["wait"] = json!(false);
    match app.run(id, now) {
        Ok(v) if v["running"] == true => {
            app.lightroom_waiting.push(reply);
            Outcome::Later
        }
        // (nothing running: the same answer `wait_for` gives, the last result, or what the command said)
        Ok(v) => Outcome::Done(success(v)),
        Err(e) => Outcome::Done(failure(e)),
    }
}

/// Poll owner-thread work: add each batch as it arrives, finish the import, then its archive index. Only the first
/// pass of a host frame does so (pass index 0, as `import_tick_allowed` says).
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    search_other_drives(app, ctx, Vec::new());
    show_result(app);
    let Some(mut task) = app.lightroom.take() else { return };
    if task.inspection_result.as_ref().is_some_and(|result| result.strong_count() == 0) && !task.cancelled {
        task.cancel();
    }
    // Batches are committed at most once per host frame, as the folder import's are (the same
    // pass-0 rule as `import_tick_allowed`): a later pass of the same frame, after a discarded
    // first one, leaves the messages for the next frame.
    if ctx.current_pass_index() != 0 {
        task.refresh();
        app.lightroom = Some(task);
        return;
    }
    for _ in 0..BATCHES_PER_FRAME {
        let message = match task.rx.try_recv() {
            Ok(message) => message,
            Err(mpsc::TryRecvError::Empty) => {
                task.refresh();
                app.lightroom = Some(task);
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let error = "Lightroom worker stopped unexpectedly".to_string();
                if task.phase == Phase::Finalizing {
                    finish_result(app, ctx, &mut task, Err(IndexError::Write(error)));
                } else {
                    let error = (!task.cancel.load(Ordering::Relaxed)).then_some(error);
                    finish(app, ctx, task, false, error);
                }
                return;
            }
        };
        let Some(next) = receive(app, ctx, task, message) else {
            ctx.request_repaint();
            return;
        };
        task = next;
    }
    task.refresh();
    app.lightroom = Some(task);
    ctx.request_repaint();
}

/// Batches added per frame at most.
const BATCHES_PER_FRAME: usize = 4;

/// Act on one message; the task while it goes on.
fn receive(app: &mut LightcraftApp, ctx: &egui::Context, mut task: LightroomTask, message: Message) -> Option<LightroomTask> {
    // The task's cancel flag says whether it was cancelled (the worker only stops for it), not an
    // error's words: a real failure that mentions "cancelled" is still reported as a failure.
    let cancelled = |task: &LightroomTask| task.cancel.load(Ordering::Relaxed);
    match message {
        Message::Inspected(result) => {
            match result {
                Ok(report) if !task.cancel.load(Ordering::Relaxed) => terminal(app, ctx, &task, report),
                Ok(_) => terminal(app, ctx, &task, json!({"cancelled": true})),
                Err(_) if cancelled(&task) => terminal(app, ctx, &task, json!({"cancelled": true})),
                Err(e) => terminal(app, ctx, &task, json!({"error": e})),
            }
            None
        }
        Message::Started(result) => {
            let start = match result {
                Ok(start) => start,
                Err(_) if cancelled(&task) => {
                    terminal(app, ctx, &task, json!({"cancelled": true}));
                    return None;
                }
                Err(e) => {
                    terminal(app, ctx, &task, json!({"error": e}));
                    return None;
                }
            };
            if task.cancel.load(Ordering::Relaxed) {
                terminal(app, ctx, &task, json!({"cancelled": true}));
                return None;
            }
            match lightcraft_engine::lightroom_job::LightroomImport::begin(&app.session, *start) {
                Ok(import) => {
                    task.import = Some(import);
                    Some(task)
                }
                Err(e) => {
                    terminal(app, ctx, &task, json!({"error": e.to_string()}));
                    None
                }
            }
        }
        Message::Batch(Ok(batch)) => {
            if task.cancel.load(Ordering::Relaxed) || !batch.token().matches(&app.session) {
                batch.rollback();
                let error = (!task.cancel.load(Ordering::Relaxed)).then(|| "Lightroom import belongs to a different open library".to_string());
                finish(app, ctx, task, false, error);
                return None;
            }
            let Some(import) = task.import.as_mut() else {
                batch.rollback();
                terminal(app, ctx, &task, json!({"error": "Lightroom batch before the catalog was read"}));
                return None;
            };
            let mut index = None;
            let added = app.session.execute_fn("library.importLightroom", |s| {
                index = import.commit(s, *batch)?;
                Ok(Value::Null)
            });
            if let Err(e) = added {
                finish(app, ctx, task, false, Some(e.to_string()));
                return None;
            }
            task.added = import.imported();
            if let Some(index) = index {
                let saved = task
                    .index_writer
                    .as_ref()
                    .ok_or_else(|| "Lightroom import index worker is unavailable".to_string())
                    .and_then(|writer| index_job(&mut app.session, index).map(|job| writer.write(job)));
                if let Err(error) = saved {
                    finish(app, ctx, task, false, Some(error));
                    return None;
                }
            }
            Some(task)
        }
        Message::Batch(Err(e)) => {
            let error = (!cancelled(&task)).then_some(e);
            finish(app, ctx, task, false, error);
            None
        }
        Message::Read => {
            // (a cancel after the last batch still leaves the collections for the next import)
            let complete = !cancelled(&task);
            finish(app, ctx, task, complete, None);
            None
        }
        Message::Finalized(result) => {
            finish_result(app, ctx, &mut task, result);
            None
        }
    }
}

fn finish_result(app: &mut LightcraftApp, ctx: &egui::Context, task: &mut LightroomTask, result: IndexResult) {
    let mut value = task.pending.take().unwrap_or_default();
    if let Err(error) = result {
        if value.get("report").is_none() {
            value = json!({"report": value});
        }
        match error {
            IndexError::Catalog(error) => {
                if let Some(original) = value["error"].as_str() {
                    value["error"] = json!(format!("{original}; {error}"));
                } else {
                    value["error"] = json!(error);
                }
            }
            IndexError::Write(error) => value["indexWarning"] = json!(error),
        }
    }
    if task.cancelled {
        value["cancelled"] = json!(true);
        value["imported"] = json!(task.added);
    }
    terminal(app, ctx, task, value);
}

/// Finish the import and wait for the worker before reporting. A rejected batch may still have
/// changes queued in memory, so never publish a new snapshot for an import stopped by an error.
fn finish(app: &mut LightcraftApp, ctx: &egui::Context, mut task: LightroomTask, complete: bool, error: Option<String>) {
    let Some(import) = task.import.take() else {
        let value = match error {
            Some(e) => json!({"error": e}),
            None => json!({"cancelled": true}),
        };
        terminal(app, ctx, &task, value);
        return;
    };
    task.cancelled = !complete && error.is_none() && task.cancel.load(Ordering::Relaxed);
    // Stop the reader and drop its receiver before starting finalization; it may be blocked sending
    // another batch. Lightroom adds originals in place, so queued batches have no staged files.
    if !complete {
        task.cancel.store(true, Ordering::Relaxed);
    }
    let (tx, rx) = mpsc::channel();
    task.rx = rx;
    task.enter(Phase::Committing);
    let mut finalization = None;
    let finished = app.session.execute_fn("library.importLightroom", |s| {
        let completion = import.finish(s, complete)?;
        finalization = Some(completion.finalization);
        Ok(completion.report)
    });
    let (report, mut error) = match finished {
        Ok(report) => (report, error),
        Err(e) => (Value::Null, error.or_else(|| Some(e.to_string()))),
    };
    let final_write = match finalization.filter(|_| error.is_none()) {
        Some(index) => match index_job(&mut app.session, index) {
            Ok(job) => Some(job),
            Err(e) => {
                error = Some(e);
                None
            }
        },
        None => None,
    };
    task.pending = Some(match error {
        Some(e) => json!({"report": report, "error": e}),
        None => report,
    });
    task.enter(Phase::Finalizing);
    if let Some(writer) = task.index_writer.as_ref() {
        writer.finish(final_write, tx, ctx.clone());
        app.lightroom = Some(task);
    } else {
        finish_result(app, ctx, &mut task, Err(IndexError::Write("Lightroom import index worker is unavailable".into())));
    }
}

/// Wait for a task in control/headless mode while still applying owner-thread completion.
#[cfg(not(target_arch = "wasm32"))]
pub fn wait_for(app: &mut LightcraftApp, ctx: &egui::Context, timeout: std::time::Duration) -> Result<Value, String> {
    let start = std::time::Instant::now();
    // A dialog's check keeps its result for the dialog, so an earlier result in `lightroom_last` is not its answer.
    let private = app.lightroom.as_ref().and_then(|task| task.inspection_result.clone());
    while app.lightroom.is_some() {
        tick(app, ctx);
        if start.elapsed() >= timeout {
            return Err("timed out waiting for Lightroom task".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if let Some(value) = private.and_then(|result| result.upgrade()).and_then(|result| result.get().cloned()) {
        return Ok(value);
    }
    Ok(app.lightroom_last.clone().unwrap_or(Value::Null))
}

#[cfg(target_arch = "wasm32")]
pub fn wait_for(_app: &mut LightcraftApp, _ctx: &egui::Context, _timeout: std::time::Duration) -> Result<Value, String> {
    unsupported_wasm()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::lightroom_catalog::CatalogImport;

    /// A task as `start_import` makes it, fed by a channel the test holds instead of a worker.
    fn fake_import(h: &crate::headless::Headless) -> (LightroomTask, mpsc::Sender<Message>, Arc<AtomicBool>, LightroomProgress) {
        let (tx, rx) = mpsc::channel();
        let (cancel, progress) = (Arc::new(AtomicBool::new(false)), LightroomProgress::default());
        let task = LightroomTask::new(&h.app.session, Kind::Import, "fixture.lrcat".into(), cancel.clone(), progress.clone(), rx);
        (task, tx, cancel, progress)
    }

    fn demo() -> crate::headless::Headless {
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        // no render left running at exit (see tests_activity::demo)
        h.settle(std::time::Duration::from_secs(20));
        h
    }

    #[test]
    fn cancelling_a_dialog_check_only_stops_its_inspection() {
        let mut h = demo();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut task = LightroomTask::new(&h.app.session, Kind::Inspect, "fixture.lrcat".into(), cancel.clone(), Default::default(), rx);
        let result = InspectionResult::default();
        task.inspection_result = Some(Arc::downgrade(&result));
        h.app.lightroom = Some(task);
        cancel_dialog_inspection(&mut h.app, &InspectionResult::default());
        assert!(!cancel.load(Ordering::Relaxed));
        cancel_dialog_inspection(&mut h.app, &result);
        assert!(cancel.load(Ordering::Relaxed));
        tx.send(Message::Inspected(Ok(json!({"migrationPreview": {}})))).unwrap();
        h.step();
        assert_eq!(result.get().unwrap()["cancelled"], true, "a result already on its way still ends as cancelled");
    }

    #[test]
    fn shared_status_keeps_a_dialog_report_that_fits_the_transport() {
        let mut h = demo();
        let ctx = h.view.ctx.clone();
        let (tx, rx) = mpsc::channel();
        let mut task = LightroomTask::new(&h.app.session, Kind::Inspect, "fixture.lrcat".into(), Arc::default(), Default::default(), rx);
        let dialog = InspectionResult::default();
        task.inspection_result = Some(Arc::downgrade(&dialog));
        h.app.lightroom = Some(task);
        let (reply, waiting) = mpsc::channel();
        assert!(matches!(ask(&mut h.app, "library.inspectLightroom", &json!({"status": true, "wait": true}), reply), crate::control::Outcome::Later));

        let warning = "a missing original".repeat(CHECK_PAGE_BYTES / "a missing original".len() + 1);
        let report = json!({"path": "fixture.lrcat", "migrationPreview": {"warnings": [warning]}});
        assert!(report.to_string().len() > CHECK_PAGE_BYTES);
        assert!(crate::control::success(report.clone()).to_string().len() < 64 * 1024 * 1024);
        tx.send(Message::Inspected(Ok(report.clone()))).unwrap();
        tick(&mut h.app, &ctx);

        let waited = waiting.try_recv().unwrap();
        let polled = command(&mut h.app, "library.inspectLightroom", &json!({"status": true}), &ctx).unwrap();
        assert!(waited["result"] == report, "a waiter receives the full report when it fits the transport");
        assert!(polled == report, "shared status receives the full report when it fits the transport");
        assert!(dialog.get() == Some(&report), "the dialog retains its result");
        assert!(h.app.lightroom_checks.is_empty(), "a dialog check has no control check ID");
    }

    #[test]
    fn connected_checks_page_a_report_larger_than_the_transport_limit() {
        const TRANSPORT_LIMIT: usize = 64 * 1024 * 1024;
        let mut h = demo();
        let ctx = h.view.ctx.clone();
        let (tx, rx) = mpsc::channel();
        let mut task = LightroomTask::new(&h.app.session, Kind::Inspect, "fixture.lrcat".into(), Arc::default(), Default::default(), rx);
        task.check_id = Some(91);
        h.app.lightroom = Some(task);
        let (reply, waiting) = mpsc::channel();
        assert!(matches!(
            ask(&mut h.app, "library.inspectLightroom", &json!({"status": true, "checkId": 91, "wait": true}), reply),
            crate::control::Outcome::Later
        ));

        let component = "é".repeat(166);
        let paths: Vec<_> = (0..100_000).map(|i| format!("/offline/{component}/{i}.arw")).collect();
        let warnings: Vec<_> = paths.iter().enumerate().map(|(i, path)| format!("image {i}: original is missing ({path})")).collect();
        let mut report = json!({"path": "fixture.lrcat", "photos": paths.len(), "collections": 2,
            "fileTypes": {"arw": paths.len()}, "warnings": ["a source warning"], "skipped": [], "missing": paths,
            "migrationPreview": {"additions": paths.len(), "existing": 0, "warnings": warnings, "blockingErrors": ["a blocking error"]}});
        report["checkId"] = json!(91);
        let original = report.to_string();
        assert!(original.len() > TRANSPORT_LIMIT);
        tx.send(Message::Inspected(Ok(report))).unwrap();
        tick(&mut h.app, &ctx);
        let first = waiting.try_recv().unwrap();
        let poll = |app: &mut LightcraftApp, check, offset| {
            command(app, "library.inspectLightroom", &json!({"status": true, "checkId": check, "reportOffset": offset}), &ctx)
        };
        let mut page = poll(&mut h.app, 91, 0).unwrap();
        assert_eq!(first["result"], page);
        assert_eq!(page["migrationPreview"]["warningCount"], paths.len());
        assert_eq!(page["migrationPreview"]["blockingErrorCount"], 1);
        assert_eq!(page["missingCount"], paths.len());
        assert_eq!(page["collections"], 2);
        assert!(poll(&mut h.app, 92, 0).is_err());
        assert!(poll(&mut h.app, 91, original.len()).is_err());
        let mut restored = String::new();
        loop {
            assert!(crate::control::success(page.clone()).to_string().len() < TRANSPORT_LIMIT);
            assert_eq!(page["reportPage"]["offset"], restored.len());
            restored.push_str(page["reportPage"]["text"].as_str().unwrap());
            let Some(next) = page["reportPage"]["nextOffset"].as_u64() else { break };
            page = poll(&mut h.app, 91, next as usize).unwrap();
        }
        assert!(restored == original, "the pages reconstruct the original report byte for byte");
    }

    /// Index writes after batches of virtual copies run one at a time, in order; a newer one
    /// replaces one still waiting, so however fast batches come only one waits (review of #1735).
    #[test]
    fn index_writes_keep_their_order_and_only_the_newest_waits() {
        let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
        let job = |n: u32, ran: &Arc<std::sync::Mutex<Vec<u32>>>| {
            let ran = ran.clone();
            Box::new(move || {
                ran.lock().unwrap().push(n);
                Ok(())
            }) as IndexJob
        };
        let writer = IndexWriter::start().unwrap();
        let (release, gate) = mpsc::channel::<()>();
        let (running, started) = mpsc::channel::<()>();
        let first = job(1, &ran);
        writer.write(Box::new(move || {
            running.send(()).unwrap();
            gate.recv().unwrap();
            first()
        }));
        started.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        writer.write(job(2, &ran));
        let (done, finished) = mpsc::channel::<()>();
        let third = job(3, &ran);
        writer.write(Box::new(move || {
            let result = third();
            done.send(()).unwrap();
            result
        }));
        release.send(()).unwrap();
        finished.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(*ran.lock().unwrap(), [1, 3], "the newest replaced the one waiting");

        // the final write holds everything: a write still waiting is dropped for it
        let (release, gate) = mpsc::channel::<()>();
        let (running, started) = mpsc::channel::<()>();
        let fourth = job(4, &ran);
        writer.write(Box::new(move || {
            running.send(()).unwrap();
            gate.recv().unwrap();
            fourth()
        }));
        started.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        writer.write(job(5, &ran));
        let (tx, rx) = mpsc::channel();
        writer.finish(Some(job(6, &ran)), tx, egui::Context::default());
        assert!(rx.try_recv().is_err(), "finalization waits for the running write");
        release.send(()).unwrap();
        assert!(matches!(rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(Message::Finalized(Ok(())))));
        assert_eq!(*ran.lock().unwrap(), [1, 3, 4, 6]);

        // If finalization cannot publish a replacement, finish the last accepted snapshot.
        let writer = IndexWriter::start().unwrap();
        let (release, gate) = mpsc::channel::<()>();
        let (running, started) = mpsc::channel::<()>();
        let seventh = job(7, &ran);
        writer.write(Box::new(move || {
            running.send(()).unwrap();
            gate.recv().unwrap();
            seventh()
        }));
        started.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        writer.write(job(8, &ran));
        let (tx, rx) = mpsc::channel();
        writer.finish(None, tx, egui::Context::default());
        release.send(()).unwrap();
        assert!(matches!(rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(Message::Finalized(Ok(())))));
        assert_eq!(*ran.lock().unwrap(), [1, 3, 4, 6, 7, 8]);
    }

    /// Several catalogs chosen (`file.importLightroom {paths}`): when one import ends, the next catalog starts,
    /// merging into the library the first went into.
    #[test]
    fn the_next_chosen_catalog_starts_when_an_import_ends() {
        let dir = std::env::temp_dir().join(format!("lc-ui-lrqueue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let next = dir.join("Second.lrcat");
        std::fs::write(&next, b"not really SQLite").unwrap();
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("Library"), false).unwrap();
        let app = crate::LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        h.step();
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        let library = h.app.session.library_generation();
        h.app.lightroom_queue = Some(Batch { after: "fixture.lrcat".into(), library, rest: vec![next.to_string_lossy().into_owned()] });
        tx.send(Message::Finalized(Ok(()))).unwrap();
        h.step();
        assert!(h.app.lightroom_queue.is_none(), "the queued catalog was taken");
        assert!(h.app.lightroom.as_ref().is_some_and(|t| t.path == next), "the queued catalog is importing");
        assert!(h.step_until(std::time::Duration::from_secs(20), |h| h.app.lightroom.is_none()), "its import never ended");
        let last = h.app.lightroom_last.clone().unwrap_or_default();
        assert_eq!(last["path"], serde_json::json!(next.to_string_lossy()), "{last}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings ▸ Missing photos: the search for what an import couldn't find waits while a Lightroom import runs
    /// (the batch's next catalog), and starts once it ends.
    #[test]
    fn the_search_after_an_import_waits_for_the_next_catalog() {
        let dir = std::env::temp_dir().join(format!("lc-ui-lrsearch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("Library"), false).unwrap();
        let app = crate::LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        h.step();
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        let gone = serde_json::json!(dir.join("gone.png").to_string_lossy());
        search_other_drives(&mut h.app, &egui::Context::default(), vec![gone.clone()]);
        for _ in 0..3 {
            h.step();
        }
        assert_eq!(h.app.other_drives_waiting, vec![gone], "waits while the catalog imports");
        tx.send(Message::Finalized(Ok(()))).unwrap();
        assert!(h.step_until(std::time::Duration::from_secs(20), |h| h.app.other_drives_waiting.is_empty()), "never started");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// While a batch's destination window asks, another import that succeeds (started elsewhere: an agent, the
    /// control channel) starts none of the catalogs waiting in the window.
    #[test]
    fn another_import_ending_starts_none_of_an_unconfirmed_batch() {
        let dir = std::env::temp_dir().join(format!("lc-ui-lrunconfirmed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("First.lrcat"), dir.join("Second.lrcat"));
        for c in [&first, &second] {
            std::fs::write(c, b"not really SQLite").unwrap();
        }
        let (first, second) = (first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned());
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("Library"), false).unwrap();
        let app = crate::LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        h.step();
        assert_eq!(h.app.run("file.importLightroom", json!({"paths": [first, second.clone()]})).unwrap()["asking"], true);
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        tx.send(Message::Finalized(Ok(()))).unwrap();
        h.step();
        assert!(h.app.lightroom.is_none() && h.app.lightroom_queue.is_none(), "nothing of the waiting batch started");
        assert!(
            matches!(&h.app.ui.dialog, Some(crate::state::Dialog::LightroomDestination { then, .. }) if *then == vec![second]),
            "the window still asks, with the rest: {:?}",
            h.app.ui.dialog
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lightroom_row_is_cancellable_until_finalizing() {
        let mut h = demo();
        let (task, tx, cancel, progress) = fake_import(&h);
        h.app.lightroom = Some(task);
        progress.catalog_total.store(10, Ordering::Relaxed);
        progress.catalog_done.store(3, Ordering::Relaxed);
        h.step();
        let rows = h.app.session.activity.list();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].kind, rows[0].label.as_str()), ("lightroom", "Importing Lightroom catalog"));
        assert_eq!((rows[0].done, rows[0].total), (3, 10));
        assert!(rows[0].cancellable, "reading the catalog can stop");
        h.app.lightroom.as_mut().unwrap().enter(Phase::Committing);
        let row = h.app.session.activity.list().remove(0);
        assert!(!row.cancellable, "the final catalog commit runs to the end");
        assert!(h.app.session.activity.cancel(row.id).is_err());
        assert!(!cancel.load(Ordering::Relaxed));
        h.app.lightroom.as_mut().unwrap().enter(Phase::Finalizing);
        let row = h.app.session.activity.list().remove(0);
        assert!(!row.cancellable, "index finalization runs to the end");
        h.app.lightroom.as_mut().unwrap().cancel();
        assert!(h.app.session.activity.cancel(row.id).is_err());
        assert!(!cancel.load(Ordering::Relaxed));
        tx.send(Message::Finalized(Ok(()))).unwrap();
        h.step();
        assert!(h.app.lightroom.is_none());
        assert!(h.app.session.activity.list().is_empty(), "the row goes with the task");
    }

    /// #6003: a control request that waits for the task returns at once and is answered when the task ends, so the window
    /// is not held for the length of the import.
    #[test]
    fn a_control_request_that_waits_is_answered_when_the_task_ends() {
        let mut h = demo();
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        let (reply, answer) = mpsc::channel();
        let out = ask(&mut h.app, "library.importLightroom", &json!({"status": true, "wait": true}), reply);
        assert!(matches!(out, crate::control::Outcome::Later), "it waited on the window's thread");
        assert!(answer.try_recv().is_err(), "nothing is answered while the task runs");
        tx.send(Message::Finalized(Ok(()))).unwrap();
        h.step();
        let answered = answer.try_recv().expect("answered when the task ended");
        assert_eq!(answered["ok"], json!(true), "{answered}");
        assert!(h.app.lightroom_waiting.is_empty());
    }

    #[test]
    fn lightroom_cancel_from_the_stack_stops_the_read() {
        let mut h = demo();
        let (task, tx, cancel, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        h.step();
        let id = h.app.session.activity.list()[0].id;
        h.app.session.activity.cancel(id).unwrap();
        assert!(cancel.load(Ordering::Relaxed), "the worker sees the stack's ✕");
        tx.send(Message::Started(Err("cancelled".into()))).unwrap();
        h.step();
        assert!(h.app.lightroom.is_none());
        assert_eq!(h.app.lightroom_last, Some(serde_json::json!({"cancelled": true, "path": "fixture.lrcat"})));
        assert!(h.app.session.activity.list().is_empty());
    }

    /// Whether the task was cancelled is the task's flag, not an error's words (#1046): a cancel
    /// reads as one whatever the message says, and a failure that mentions "cancelled" is a failure.
    #[test]
    fn lightroom_cancel_is_the_flag_not_the_words() {
        let mut h = demo();
        let (task, tx, cancel, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        cancel.store(true, Ordering::Relaxed);
        tx.send(Message::Started(Err("Lightroom-Import abgebrochen".into()))).unwrap();
        h.step();
        assert_eq!(h.app.lightroom_last, Some(serde_json::json!({"cancelled": true, "path": "fixture.lrcat"})));

        for message in [
            Message::Started(Err("the drive was ejected: copy cancelled by the system".into())),
            Message::Batch(Err("the drive was ejected: copy cancelled by the system".into())),
            Message::Inspected(Err("cancelled".into())),
        ] {
            let (task, tx, _, _) = fake_import(&h);
            h.app.lightroom = Some(task);
            tx.send(message).unwrap();
            h.step();
            let last = h.app.lightroom_last.clone().unwrap_or_default();
            assert!(last.get("cancelled").is_none() && last["error"].as_str().is_some_and(|e| e.contains("cancelled")), "{last}");
        }
    }

    #[test]
    fn lightroom_result_stays_readable_and_shows_photos_hidden_by_a_filter() {
        let mut h = demo();
        let id = h.app.session.catalog.photos().next().unwrap().id.0;
        h.app.session.source = lightcraft_engine::LibrarySource::Picks;
        h.app.session.filter.text = "no-photo-has-this-name".into();
        h.app.session.filter.only = vec![lightcraft_catalog::PhotoId(u64::MAX)];
        h.app.session.filter.labels = vec![lightcraft_catalog::ColorLabel::Red];
        h.app.session.filter.virtual_copy = Some(true);
        h.app.session.filter.unlabeled = true;
        h.app.session.filter.flags = vec![lightcraft_catalog::Flag::Reject];
        h.app.session.filter.rule_set = Some(lightcraft_catalog::RuleSet {
            mode: lightcraft_catalog::rules::Match::All,
            rules: vec![lightcraft_catalog::rules::Rule::Field { field: "rating".into(), op: "is".into(), value: json!(5) }],
        });
        let (task, _tx, _, _) = fake_import(&h);
        let value = json!({"photos": 1, "imported": 1, "collections": 0, "missing": ["D:/Photos/a.NEF"], "mapping": {"1": id}, "library": "C:/Pictures/LightCraft Library"});
        terminal(&mut h.app, &h.view.ctx, &task, value);
        assert!(h.app.ui.toast.as_ref().unwrap().0.contains("1 photos added"));
        h.step();
        h.step();
        let text = h.painted_text().join(" ");
        assert!(text.contains("Destination library"), "{text}");
        assert!(text.contains("C:/Pictures/LightCraft Library"), "{text}");
        assert!(text.contains("1 originals are missing"), "{text}");
        assert!(text.contains("Show in Library"), "{text}");
        // The activity and toast can go away; the modal result remains until dismissed.
        h.app.ui.toast = None;
        h.step();
        assert!(h.app.ui.dialog.is_some());
        let dialog = h.app.ui.dialog.clone().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut h.app, &dialog).unwrap();
        assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::All);
        assert_eq!(h.app.session.filter, lightcraft_catalog::Filter::default());
        assert_eq!(h.app.session.selection.active.map(|p| p.0), Some(id));
        assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
        assert!(!h.app.session.visible().is_empty());
    }

    /// Show in Library goes to a photo All Photos shows: not a master left in Recently Deleted
    /// whose new virtual copy the import added (#2589), and nowhere when no mapped photo is shown.
    #[test]
    fn show_in_library_skips_photos_in_recently_deleted() {
        use lightcraft_catalog::{Op, Photo, Source};
        let mut s = lightcraft_engine::Session::new();
        let mut add = |deleted: bool| {
            let id = s.catalog.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "a.jpg", "JPEG", 2, 2, "now");
            p.deleted = deleted;
            s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
            id.0
        };
        let (trashed, live) = (add(true), add(false));
        assert!(trashed < live);
        let first = |mapping: Value| {
            let crate::state::Dialog::LightroomResult { first, .. } = result_dialog(&json!({"report": {"mapping": mapping}}), "done", &s.catalog)
            else {
                panic!("not a Lightroom result")
            };
            first
        };
        assert_eq!(first(json!({"1": trashed, "2": live})), Some(live));
        assert_eq!(first(json!({"1": trashed})), None, "only a photo in Recently Deleted: no Show in Library");
        assert_eq!(first(json!({"1": live + 100})), None, "no longer in the library");
    }

    #[test]
    fn lightroom_failure_stays_readable_without_offering_a_success_action() {
        let mut h = demo();
        let (task, _tx, _, _) = fake_import(&h);
        terminal(&mut h.app, &h.view.ctx, &task, json!({"error": "catalog or WAL exceeds 1 GiB import limit"}));
        h.step();
        h.step();
        assert!(h.painted_text().join(" ").contains("exceeds 1 GiB import limit"));
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::LightroomResult { first: None, .. })));
        assert!(!h.app.widgets.iter().any(|(id, _)| id == "button:dialogCancel"));
    }

    #[test]
    fn lightroom_result_waits_for_an_existing_dialog() {
        let mut h = demo();
        h.app.ui.dialog = Some(crate::state::Dialog::About);
        let (task, _tx, _, _) = fake_import(&h);
        terminal(&mut h.app, &h.view.ctx, &task, json!({"error": "catalog could not be read"}));
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::About)));
        assert_eq!(h.app.lightroom_results.len(), 1);
        h.app.ui.dialog = None;
        tick(&mut h.app, &h.view.ctx);
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::LightroomResult { .. })));
        assert!(h.app.lightroom_results.is_empty());
    }

    /// The catalogs of a batch finish one after another while the first result is still open: each keeps its own
    /// result, shown in turn.
    #[test]
    fn every_finished_import_keeps_its_result() {
        let mut h = demo();
        let summary = |h: &crate::headless::Headless| match &h.app.ui.dialog {
            Some(crate::state::Dialog::LightroomResult { summary, .. }) => summary.clone(),
            other => panic!("no result window: {other:?}"),
        };
        for error in ["first catalog damaged", "second catalog damaged", "third catalog damaged"] {
            let (task, _tx, _, _) = fake_import(&h);
            terminal(&mut h.app, &h.view.ctx, &task, json!({"error": error}));
        }
        let mut seen = Vec::new();
        for _ in 0..3 {
            tick(&mut h.app, &h.view.ctx);
            seen.push(summary(&h));
            h.app.ui.dialog = None;
        }
        for (shown, error) in seen.iter().zip(["first catalog damaged", "second catalog damaged", "third catalog damaged"]) {
            assert!(shown.contains(error), "{shown} should be about {error}");
        }
        tick(&mut h.app, &h.view.ctx);
        assert!(h.app.ui.dialog.is_none() && h.app.lightroom_results.is_empty());
    }

    #[test]
    fn skipped_images_are_one_line() {
        let value = json!({"report": {"photos": 3, "collections": 0, "warnings": ["w1", "w2"], "skipped": [
            {"image": 7, "reason": "missingFile"},
            {"image": 8, "reason": "missingRoot"},
            {"image": 9, "reason": "masterSkipped"},
        ]}});
        crate::i18n::set_language(crate::i18n::Locale::En);
        let crate::state::Dialog::LightroomResult { details: en, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a Lightroom result")
        };
        assert_eq!(en.len(), 4, "{en:?}");
        assert_eq!(en[1], "3 catalog images were not imported because their records in the catalog are incomplete.");
        assert_eq!(&en[2..], ["w1", "w2"]);
    }

    /// The photos a catalog import left with their own profile (its count is in the report) are one line, said as a
    /// file import says it. Before, the result window never said so.
    #[test]
    fn photos_that_kept_their_own_profile_are_one_line() {
        crate::i18n::set_language(crate::i18n::Locale::En);
        let value = json!({"report": {"photos": 3, "collections": 0, "keptOwnProfile": 2}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a catalog import result")
        };
        let line = crate::app::kept_own_profile_text(2).unwrap();
        assert!(details.contains(&line), "{details:?}");
        assert!(line.starts_with("2 photos kept their own profile"), "{line}");
        let value = json!({"report": {"photos": 3, "collections": 0}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a catalog import result")
        };
        assert_eq!(details.len(), 1, "no line when none did: {details:?}");
    }

    #[test]
    fn photos_left_in_recently_deleted_are_one_line() {
        let value = json!({"report": {"photos": 3, "collections": 0, "inRecentlyDeleted": 2}});
        crate::i18n::set_language(crate::i18n::Locale::En);
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a Lightroom result")
        };
        assert_eq!(details.len(), 2, "{details:?}");
        assert!(details[1].starts_with("2 catalog photos are in this library's Recently Deleted"), "{details:?}");
        let value = json!({"report": {"photos": 3, "collections": 0, "inRecentlyDeleted": 0}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a Lightroom result")
        };
        assert_eq!(details.len(), 1, "no line when none are: {details:?}");
    }

    #[test]
    fn skipped_images_do_not_take_the_warning_slots() {
        let warnings: Vec<_> = (0..10).map(|i| format!("w{i}")).collect();
        let skipped: Vec<_> = (0..500).map(|i| json!({"image": i, "reason": "missingFile"})).collect();
        let value = json!({"report": {"warnings": warnings, "skipped": skipped}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", &Default::default()) else {
            panic!("not a Lightroom result")
        };
        // one line for the skipped images, then the usual eight warnings and the rest counted
        assert_eq!(details.len(), 10, "{details:?}");
        assert!(details[0].starts_with("500 catalog images were not imported"));
        assert_eq!(details[9], "2 more warnings.");
    }

    #[test]
    fn inspect_report_keeps_empty_catalog_shape() {
        let report = CatalogImport {
            source: "synthetic.lrcat".into(),
            catalog_id: None,
            catalog_path: None,
            photos: Vec::new(),
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            warnings: vec!["warning".into()],
            skipped: Vec::new(),
            keywords_read: true,
            captions_read: true,
        }
        .inspection(false);
        assert_eq!(report["photos"], 0);
        assert_eq!(report["collections"], 0);
        assert_eq!(report["missing"], serde_json::json!([]));
        assert_eq!(report["warnings"], serde_json::json!(["warning"]));
    }
}
