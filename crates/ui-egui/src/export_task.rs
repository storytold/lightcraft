//! Background export: the Export dialog, File → Export with Preset and Export with Previous hand
//! their batch to a worker thread so the window stays responsive. Photos are prepared on the UI
//! thread ([`lightcraft_engine::export::prepare_export`]: cheap, needs the session) and rendered,
//! encoded and written on the worker (several side by side: [`run_batch_with_history_cancellable`]); its row in the
//! activity stack shows the count, the file in progress and ✕ (issue #345).
//!
//! Needs [`crate::Services::write_shared`] (a thread-safe writer); without it (web) the batch runs
//! synchronously as before.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use lightcraft_engine::activity::{Cancel, MAX_WAITING, TaskGuard};
use lightcraft_engine::export::{
    AfterExport, BatchStep, Destination, ExportOptions, HistoryExport, PreparedExport, PublishedBatch, run_batch_with_history_cancellable,
};
use serde_json::{Value, json};

use crate::LightcraftApp;

mod clipboard;
pub(crate) use clipboard::{can_copy_photo, clipboard_option, copy_photo, is_copying};

pub struct ExportTask {
    pub total: usize,
    /// Photos started so far and the file in progress.
    pub progress: Arc<Mutex<(usize, String)>>,
    pub cancel: Arc<AtomicBool>,
    rx: Receiver<ExportOutcome>,
    /// The export's row in the activity stack (`activity.cancel` sets `cancel`).
    guard: TaskGuard,
    /// Why the files' folder isn't what the settings suggest (English, the translation key): `{album}` in the
    /// subfolder came out empty ([`lightcraft_engine::export::subfolder_album_warning`]). Said when the batch ends.
    warning: Option<String>,
    /// The JPEG quality asked for when a file-size limit is set: the toast says when the limit
    /// settled below it ([`limit_quality_note`]).
    limit_from: Option<u8>,
}

struct ExportOutcome {
    files: Result<Vec<Value>, String>,
    photos: Option<Value>,
    cancelled: bool,
    history: Vec<HistoryExport>,
}

impl ExportTask {
    /// `{total, done, current}` for `ui.inspect`.
    pub fn status(&self) -> Value {
        let (done, current) = self.progress.lock().map(|g| g.clone()).unwrap_or_default();
        json!({"total": self.total, "done": done, "current": current})
    }
}

/// An image export asked for while another runs (issue #2965): it waits its turn instead of being
/// refused, and starts when the exports before it have ended. Its photos are prepared when it is asked
/// for, so it exports them as they were then. Its row in the activity stack says it is waiting; ✕ there
/// drops it.
pub struct Queued {
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    /// The `{album}` warning worked out when it was asked for, said when it ends (as [`ExportTask`] does).
    warning: Option<String>,
    cancel: Arc<AtomicBool>,
    /// The waiting row; dropped (gone from the stack) when the export starts or is dropped.
    row: TaskGuard,
}

/// Start exporting `items` in the background, then do `after` with the files written (Add to Apple
/// Photos; `None`: work it out from `opts` when the export starts). Errors per photo are collected, not
/// fatal. `warning` is added to what the finished export says. While another export runs, it is queued
/// behind it ([`Queued`]) and `{queued: n}` says how many are waiting with it; a waiting export works out
/// `after` from `opts` when it starts, so it reserves Apple Photos only then (the export in front of it may
/// hold it), and keeps `warning` until it ends.
pub fn start(
    app: &mut LightcraftApp,
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: Option<AfterExport>,
    warning: Option<String>,
) -> Result<Value, String> {
    if exports_waiting_or_running(app) {
        app.services.write_shared.as_ref().ok_or("no background writer")?;
        // ✕ pressed on waiting exports since the last frame: they no longer count
        app.export_queue.retain(|q| !q.cancel.load(Ordering::Relaxed));
        check_room(app)?;
        let total = items.len();
        let cancel = Arc::new(AtomicBool::new(false));
        // English, like every row's label (the panel translates it); the count is its progress, "0 of n"
        let guard = app.session.activity.start("export", "Waiting to export", Cancel::Flag(cancel.clone()));
        guard.progress(0, total as u64);
        app.export_queue.push_back(Queued { items, opts, to, warning, cancel, row: guard });
        return Ok(json!({"background": true, "total": total, "queued": app.export_queue.len()}));
    }
    start_now(app, items, opts, to, after, warning)
}

/// Each waiting export holds its prepared photos: as many wait as the activity line takes, no more. Asked before an
/// export is prepared too, as preparing commits an edit in progress.
pub(crate) fn check_room(app: &LightcraftApp) -> Result<(), String> {
    if waiting(app) >= MAX_WAITING {
        return Err(format!("{MAX_WAITING} exports are waiting already"));
    }
    Ok(())
}

/// Why Print to PDF or a contact sheet can't start now: an export runs, or one waits its turn (it would jump it).
pub(crate) fn export_busy(app: &LightcraftApp) -> Option<&'static str> {
    if app.export.is_some() {
        Some("an export is already running")
    } else if waiting(app) > 0 {
        Some("an export is waiting its turn (see the activity stack)")
    } else {
        None
    }
}

/// An export runs, or one waits its turn (also while nothing runs: the front one may be waiting for Apple Photos).
/// A new background export then queues behind them, in the order asked for (issue #2965), and leaves its Apple
/// Photos reservation until it starts.
pub(crate) fn exports_waiting_or_running(app: &LightcraftApp) -> bool {
    app.export.is_some() || waiting(app) > 0
}

/// The exports waiting their turn, not counting those whose ✕ was pressed (`ui.inspect` → `export.queued`).
pub fn waiting(app: &LightcraftApp) -> usize {
    app.export_queue.iter().filter(|q| !q.cancel.load(Ordering::Relaxed)).count()
}

/// Another Apple Photos import holds Photos (the web build has none).
fn photos_busy(app: &LightcraftApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return app.session.apple_photos_imports.running().is_some();
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
}

/// The next queued export that hasn't been dropped, started now. One that adds to Apple Photos waits while
/// another import holds Photos (its row says so; [`poll`] tries again). The library may have grown while it
/// waited, so what it writes is checked against the originals as they are now, and still against those of the
/// library it was asked for in (another may be open by now). One that can't start says why in `export.last`
/// (`error`) and in a toast that stays longer, one for all that failed in this pass, and the one after it is tried.
fn start_next(app: &mut LightcraftApp, ctx: &egui::Context) {
    app.export_queue.retain(|q| !q.cancel.load(Ordering::Relaxed));
    let mut failed: Vec<String> = Vec::new();
    while let Some(q) = app.export_queue.front() {
        if q.opts.add_to_photos && photos_busy(app) {
            q.row.detail(crate::i18n::tr("waiting for Apple Photos"));
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            break;
        }
        let Some(Queued { mut items, opts, to, warning, .. }) = app.export_queue.pop_front() else { break };
        let total = items.len();
        lightcraft_engine::export::refresh_guards(&mut items, app.session.original_guard());
        match start_now(app, items, opts, to, None, warning.clone()) {
            Ok(_) => break,
            Err(e) => {
                // automation was told `queued` for it: `export.last` says it never ran
                let mut last = json!({"files": [], "total": total, "cancelled": false, "error": e});
                if let Some(w) = warning {
                    last["warning"] = json!(w);
                }
                app.last_export_result = Some(last);
                failed.push(e);
            }
        }
    }
    match failed.as_slice() {
        [] => {}
        [e] => app.toast_for(ctx, crate::i18n::tr_format!("A waiting export could not start: {e}", e = e), 15.0),
        [first, ..] => app.toast_for(ctx, crate::i18n::tr_format!("{n} waiting exports could not start: {e}", n = failed.len(), e = first), 15.0),
    }
}

fn start_now(
    app: &mut LightcraftApp,
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: Option<AfterExport>,
    warning: Option<String>,
) -> Result<Value, String> {
    // a queued export reserves Apple Photos now, when the one before it has let go of it
    let after = match after {
        Some(after) => after,
        None => app.session.after_export(&opts)?,
    };
    let write = app.services.write_shared.clone().ok_or("no background writer")?;
    let publish_new = app.services.publish_new;
    let total = items.len();
    let limit_from = opts.limit_kb.map(|_| opts.quality);
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (p, c) = (progress.clone(), cancel.clone());
    let guard = app.session.activity.start("export", "Exporting", Cancel::Flag(cancel.clone()));
    guard.progress(0, total as u64);
    let row = guard.handle();
    // translated here: the language is the UI thread's, and the worker would show English
    let adding = crate::i18n::tr("Adding to Apple Photos…").to_string();
    let work = move || {
        let mut w = |path: &str, bytes: &[u8]| write(path, bytes);
        let disk = lightcraft_engine::export::Disk { publish_new, ..lightcraft_engine::export::Disk::native() };
        let PublishedBatch { files, history, .. } = run_batch_with_history_cancellable(items, &opts, &to, &mut w, disk, false, &mut |step| {
            if let BatchStep::Photo { done, name } = step
                && let Ok(mut g) = p.lock()
            {
                *g = (done, name.to_string());
            }
            !c.load(Ordering::Relaxed)
        });
        let photos = files.as_ref().ok().and_then(|files| {
            if !after.is_none() {
                // Photos can't be stopped once asked: no ✕ from here, before the last look at
                // the cancel flag, so a cancel either stops the export before Photos or is refused
                row.set_cancellable(false);
                if let Ok(mut g) = p.lock() {
                    g.1 = adding;
                }
            }
            after.run(files, c.load(Ordering::Relaxed))
        });
        let _ = tx.send(ExportOutcome { files, photos, cancelled: c.load(Ordering::Relaxed), history });
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("export".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    app.export = Some(ExportTask { total, progress, cancel, rx, guard, warning, limit_from });
    Ok(json!({"background": true, "total": total}))
}

/// Export a single paginated PDF with the same activity row and cancellation as image exports.
pub fn start_contact_sheet(app: &mut LightcraftApp, params: &Value) -> Result<Value, String> {
    // also while an image export waits its turn (for Apple Photos): the PDF would jump the queue
    if let Some(why) = export_busy(app) {
        return Err(why.into());
    }
    let path = params.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or("missing path")?.to_string();
    app.session.check_write_target(&path)?;
    let guard = app.session.original_guard();
    let mut prepared = lightcraft_engine::contact_sheet::prepare(&mut app.session, params)?;
    let history = std::mem::take(&mut prepared.history);
    let total = prepared.len();
    let write = app.services.write_shared.clone();
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    let (tx, rx) = channel();
    let work = move || {
        let result = prepared
            .run(&mut |done, name| {
                if let Ok(mut g) = p.lock() {
                    *g = (done, name.to_string());
                }
                !c.load(Ordering::Relaxed)
            })
            .and_then(|doc| {
                if c.load(Ordering::Relaxed) {
                    return Err("Contact sheet cancelled".into());
                }
                guard.check(std::path::Path::new(&path))?;
                match write {
                    Some(write) => write(&path, &doc.bytes)?,
                    None => lightcraft_engine::export::write_file(&path, &doc.bytes)?,
                }
                Ok(vec![json!({"path": path, "pages": doc.pages, "photos": doc.photos, "bytes": doc.bytes.len(), "contactSheet": true})])
            });
        // a PDF isn't something Photos imports: contact sheets never add to Apple Photos
        let history = if result.is_ok() { history } else { Vec::new() };
        let _ = tx.send(ExportOutcome { files: result, photos: None, cancelled: c.load(Ordering::Relaxed), history });
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("contact-sheet".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    let row = app.session.activity.start("export", "Exporting contact sheet", Cancel::Flag(cancel.clone()));
    row.progress(0, total as u64);
    app.export = Some(ExportTask { total, progress, cancel, rx, guard: row, warning: None, limit_from: None });
    Ok(json!({"background": true, "total": total}))
}

/// Print the session's current print (`print.get`) to a PDF (`path`) or, when its job says so, to
/// JPEG files in `folder` (#4675), in the background, with the same activity row and cancellation
/// as the other exports.
pub fn start_print(app: &mut LightcraftApp, params: &Value) -> Result<Value, String> {
    use lightcraft_engine::print::{PrintOutput, compose, output};
    // also while an image export waits its turn (for Apple Photos): the PDF would jump the queue
    if let Some(why) = export_busy(app) {
        return Err(why.into());
    }
    let mut settings = app.session.print.clone();
    let jpeg = settings.job.output == PrintOutput::Jpeg;
    let key = if jpeg { "folder" } else { "path" };
    let path = params.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or(format!("missing {key}"))?.to_string();
    let name = if jpeg {
        if cfg!(target_arch = "wasm32") {
            return Err("JPEG files need a folder, which the web build can't write".into());
        }
        // a printer profile JPEG files can't hold fails before anything renders
        lightcraft_engine::print_color::PrintColorJob::new(&settings.job.color).and_then(|c| c.jpeg_ready())?;
        let name = match params.get("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(n)) => Some(n.as_str()),
            Some(v) => return Err(format!("`name` must be text, not {v}")),
        };
        // quality for this print only, as print.exportJpeg takes it
        if let Some(q) = output::jpeg_quality(params.get("quality"))? {
            settings.job.jpeg_quality = q;
        }
        Some(output::jpeg_name(name, &path)?)
    } else {
        None
    };
    app.session.check_write_target(&path)?;
    let guard = app.session.original_guard();
    let ids = app.session.targets_in_shown_order(params).map_err(|e| e.to_string())?;
    let prepared = compose::prepare(&mut app.session, &settings, &ids)?;
    let total = prepared.len();
    let title = std::path::Path::new(&path).file_stem().and_then(|n| n.to_str()).unwrap_or("Print").to_string();
    let write = app.services.write_shared.clone();
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    let (tx, rx) = channel();
    let photos = ids.len();
    let work = move || {
        let result = prepared
            .run(&mut |done, name| {
                if let Ok(mut g) = p.lock() {
                    *g = (done, name.to_string());
                }
                !c.load(Ordering::Relaxed)
            })
            .and_then(|pages| {
                if c.load(Ordering::Relaxed) {
                    return Err("Print cancelled".into());
                }
                if let Some(name) = &name {
                    let written =
                        output::write_jpegs(&pages, &settings.job, std::path::Path::new(&path), name, &guard, &|| c.load(Ordering::Relaxed))?;
                    return Ok(vec![json!({"folder": path, "files": written.files, "pages": pages.len(), "photos": photos, "bytes": written.bytes, "warnings": written.warnings, "print": true})]);
                }
                let bytes = output::write(&pages, &settings.job, &title)?;
                guard.check(std::path::Path::new(&path))?;
                match write {
                    Some(write) => write(&path, &bytes)?,
                    None => lightcraft_engine::export::write_file(&path, &bytes)?,
                }
                Ok(vec![json!({"path": path, "pages": pages.len(), "photos": photos, "bytes": bytes.len(), "print": true})])
            });
        let _ = tx.send(ExportOutcome { files: result, photos: None, cancelled: c.load(Ordering::Relaxed), history: Vec::new() });
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("print".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    let row = app.session.activity.start("export", if jpeg { "Printing to JPEG files" } else { "Printing to PDF" }, Cancel::Flag(cancel.clone()));
    row.progress(0, total as u64);
    app.export = Some(ExportTask { total, progress, cancel, rx, guard: row, warning: None, limit_from: None });
    Ok(json!({"background": true, "total": total}))
}

/// The toast's account of [`AfterExport::run`]'s Apple Photos outcome.
pub fn apple_photos_note(outcome: &Value) -> String {
    if let Some(e) = outcome.get("error").and_then(Value::as_str) {
        return crate::i18n::tr_format!("not added to Apple Photos: {e}", e = e);
    }
    if let Some(why) = outcome.get("skipped").and_then(Value::as_str) {
        if outcome.get("cancelled").and_then(Value::as_bool) == Some(true) {
            return crate::i18n::tr("not added to Apple Photos (cancelled)").to_string();
        }
        return crate::i18n::tr_format!("not added to Apple Photos: {e}", e = why);
    }
    let n = outcome.get("imported").and_then(Value::as_u64).unwrap_or(0);
    let mut m = match outcome.get("album").and_then(Value::as_str) {
        Some(album) => crate::i18n::tr_format!("{n} added to Apple Photos album “{album}”", n = n, album = album),
        None => crate::i18n::tr_format!("{n} added to Apple Photos", n = n),
    };
    if let Some(w) = outcome.get("warning").and_then(Value::as_str) {
        m += &format!(" ({w})");
    }
    m
}

/// Below this JPEG quality a file-size limit leaves smooth areas such as skies blotchy (issue #3033).
/// The Export dialog's warning estimates the same thing beforehand from the bits per pixel
/// (`lightcraft_engine::export::TIGHT_LIMIT_BITS_PER_PIXEL`); this reports what the encode did.
const LOW_LIMIT_QUALITY: u64 = 40;

/// The toast's account of a file-size limit set with quality `requested`: the lowest quality it
/// settled on across `files`, and what to do when that is low. None when the limit lowered no file.
pub fn limit_quality_note(files: &[Value], requested: u8) -> Option<String> {
    let q = files.iter().filter_map(|f| f.get("quality").and_then(Value::as_u64)).filter(|&q| q < u64::from(requested)).min()?;
    Some(if q < LOW_LIMIT_QUALITY {
        crate::i18n::tr_format!("JPEG quality {q} to fit the size limit (a smaller size or a larger limit keeps more quality)", q = q)
    } else {
        crate::i18n::tr_format!("JPEG quality {q} to fit the size limit", q = q)
    })
}

/// Per frame: when an Apple Photos import that no export task reports finishes (`app.export`
/// without `background`, `export.addToPhotos`), say how it went.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll_photos(app: &mut LightcraftApp, ctx: &egui::Context) {
    let jobs = app.session.apple_photos_imports.all();
    if jobs.iter().any(|j| !j.finished()) {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    for job in jobs {
        if job.take_announcement() {
            let outcome = job.json();
            let msg = apple_photos_note(&outcome);
            if outcome.get("error").is_some() {
                app.toast_for(ctx, msg, 15.0);
            } else {
                app.toast(ctx, msg);
            }
        }
    }
}

/// No Apple Photos on the web.
#[cfg(target_arch = "wasm32")]
pub fn poll_photos(_: &mut LightcraftApp, _: &egui::Context) {}

/// The first of a finished export's `warnings`, and how many more there are, after " · ".
pub(crate) fn warnings_note(warnings: &Value) -> String {
    let all: Vec<&str> = warnings.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    match all.as_slice() {
        [] => String::new(),
        [one] => format!(" · {one}"),
        [first, rest @ ..] => format!(" · {first} (and {} more)", rest.len()),
    }
}

/// What the written files lost that the photos have: transparency, from a Smart Preview, or an exposure offset, in a DNG.
pub(crate) fn loss_note(files: &[Value]) -> Option<String> {
    let warned = |key: &str| files.iter().any(|f| f[key].is_string());
    let transparency = warned("transparencyWarning").then(|| {
        crate::i18n::tr("Exports from Smart Previews may have lost transparency. Reconnect the originals and export again to preserve transparency.")
    });
    let exposure = warned("exposureWarning").then(|| {
        crate::i18n::tr("DNGs can't keep the exposure offset some of these photos get with their camera profile. Opened with it, they look darker.")
    });
    transparency.into_iter().chain(exposure).map(str::to_string).reduce(|a, b| format!("{a} · {b}"))
}

/// The part of [`export_summary`] on the files that were left as they are. Update says why it left one, Skip needn't.
fn left_summary(files: &[Value]) -> String {
    let count = |why: &[&str]| files.iter().filter(|f| f.get("skipped").is_some() && why.contains(&f["reason"].as_str().unwrap_or_default())).count();
    let (up_to_date, kept, skipped) = (count(&["upToDate"]), count(&["changed", "unknown"]), count(&[""]));
    let mut m = String::new();
    if up_to_date > 0 {
        m += &crate::i18n::tr_format!(" · {n} already up to date", n = up_to_date);
    }
    if kept > 0 {
        m += &crate::i18n::tr_format!(" · {n} kept: no record of this library writing the file, or changed since", n = kept);
    }
    if skipped > 0 {
        m += &crate::i18n::tr_format!(" · {skipped} skipped (file exists)", skipped = skipped);
    }
    m
}

/// What a finished export says: how many files were written, skipped or failed, the quality a size
/// limit (set with quality `limit_from`) settled on, and any Smart Preview or Apple Photos note.
pub(crate) fn export_summary(files: &[Value], photos: Option<&Value>, total: usize, cancelled: bool, limit_from: Option<u8>) -> String {
    let sheet = files.first().filter(|f| f["contactSheet"] == true);
    let ok = files.iter().filter(|f| f.get("path").is_some()).count();
    let failed: Vec<&Value> = files.iter().filter(|f| f.get("error").is_some()).collect();
    let mut m = crate::i18n::tr_format!("Exported {ok} of {total} photo{}", if total == 1 { "" } else { "s" }, ok = ok, total = total);
    if let Some(sheet) = sheet {
        m = format!("Exported contact sheet: {} photos, {} pages", sheet["photos"], sheet["pages"]);
    }
    if let Some(print) = files.first().filter(|f| f["print"] == true) {
        let to = if print.get("folder").is_some() { "JPEG files" } else { "PDF" };
        m = format!("Printed to {to}: {} photos, {} pages", print["photos"], print["pages"]);
        m += &warnings_note(&print["warnings"]);
    }
    m += &left_summary(files);
    if let Some(first) = failed.first() {
        m += &crate::i18n::tr_format!(" · {} failed: {}", failed.len(), first["error"].as_str().unwrap_or("error"));
    }
    if let Some(note) = limit_from.and_then(|q| limit_quality_note(files, q)) {
        m += " · ";
        m += &note;
    }
    if let Some(note) = loss_note(files) {
        m += " · ";
        m += &note;
    }
    if cancelled {
        m += " · cancelled";
    }
    if let Some(photos) = photos {
        m += " · ";
        m += &apple_photos_note(photos);
    }
    m
}

/// Per frame: keep the activity row up to date; when the batch finishes, report it.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = &app.export else {
        // nothing running, but an export waits (for Apple Photos): see whether it can start now
        if !app.export_queue.is_empty() {
            start_next(app, ctx);
        }
        return;
    };
    match task.rx.try_recv() {
        Ok(ExportOutcome { files, photos, cancelled, history }) => {
            let total = task.total;
            let warning = task.warning.clone();
            let limit_from = task.limit_from;
            app.export = None;
            // Photos refused (permission, not installed…), or the files not where the subfolder suggests: leave
            // it on screen longer
            let photos_failed = photos.as_ref().is_some_and(|p| p.get("error").is_some());
            let warned = files.as_ref().is_ok_and(|files| warning.is_some() || loss_note(files).is_some());
            let save_error = app.session.record_history_exports(history).err();
            let mut msg = match files {
                Ok(files) => {
                    let mut m = export_summary(&files, photos.as_ref(), total, cancelled, limit_from);
                    let counts = lightcraft_engine::export::counts(&files);
                    let mut last = json!({"files": files, "counts": counts, "cancelled": cancelled, "applePhotos": photos});
                    if let Some(w) = &warning {
                        m += " · ";
                        m += crate::i18n::tr(w);
                        last["warning"] = json!(w);
                    }
                    if let Some(error) = &save_error {
                        last["notSaved"] = json!(error.to_string());
                    }
                    app.last_export_result = Some(last);
                    m
                }
                Err(e) => e,
            };
            if let Some(error) = &save_error {
                msg += &crate::i18n::tr_format!(" · History boundary not saved: {error}", error = error);
            }
            if photos_failed || warned || save_error.is_some() {
                app.toast_for(ctx, msg, 15.0);
            } else {
                app.toast(ctx, msg);
            }
            // after this export's toast, so a waiting export that can't start is the one shown
            start_next(app, ctx);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            let (done, current) = task.progress.lock().map(|g| g.clone()).unwrap_or_default();
            task.guard.progress(done as u64, task.total as u64);
            task.guard.detail(&current);
            // a waiting export whose ✕ was pressed leaves the queue (and its row the stack)
            app.export_queue.retain(|q| !q.cancel.load(Ordering::Relaxed));
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            app.export = None;
            app.toast(ctx, crate::i18n::tr("Export stopped unexpectedly"));
            start_next(app, ctx);
        }
    }
}

#[cfg(test)]
mod contact_sheet_tests {
    use super::*;
    use crate::pick::{PickKind, PickRequest};
    use crate::state::Dialog;
    use std::time::{Duration, Instant};

    #[test]
    fn contact_sheet_menu_dialog_picker_and_background_export() {
        let asked = Arc::new(Mutex::new(Vec::<PickRequest>::new()));
        let requests = asked.clone();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let written = bytes.clone();
        let services = crate::Services {
            picker: Some(Box::new(move |req| {
                requests.lock().unwrap().push(req);
                let (tx, rx) = channel();
                tx.send(Ok(vec!["Contact Sheet.pdf".into()])).unwrap();
                Ok(rx)
            })),
            write_shared: Some(Arc::new(move |path, data| {
                assert_eq!(path, "Contact Sheet.pdf");
                *written.lock().unwrap() = data.to_vec();
                Ok(())
            })),
            ..Default::default()
        };
        // Exercise the menu/picker/background PDF workflow with a small procedural original.
        // A full-size demo makes this test's deadline depend on unrelated concurrent renders.
        let demo = lightcraft_engine::Session::with_demo();
        let id = demo.active().unwrap();
        let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
        photo.width = 96;
        photo.height = 64;
        let mut session = lightcraft_engine::Session::new();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        let mut app = LightcraftApp::new(session, services);
        app.run("dialog.contactSheet", json!({})).unwrap();
        let Some(Dialog::ContactSheet { options }) = app.ui.dialog.as_mut() else { panic!("no contact sheet settings") };
        options.paper = "letter".into();
        options.landscape = true;
        let dialog = app.ui.dialog.take().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut app, &dialog).unwrap();
        assert_eq!(app.pending_picks.len(), 1);
        let ctx = egui::Context::default();
        crate::pick::poll(&mut app, &ctx);
        assert!(app.pending_picks.is_empty());
        assert!(app.export.is_some(), "picker did not start export: {:?}", app.ui.toast);
        // a hang guard, not a speed check: the render queues behind other tests' demo scenes (generated one at a
        // time process-wide), which on a loaded machine takes minutes
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            // Poll the real worker without starting unrelated gallery renders each frame.
            poll(&mut app, &ctx);
            if app.export.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "export did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = app.last_export_result.as_ref().unwrap_or_else(|| panic!("export failed: {:?}", app.ui.toast));
        let req = asked.lock().unwrap();
        assert_eq!(req[0].kind, PickKind::Save);
        assert_eq!(req[0].filter.as_ref().unwrap().1, &["pdf"]);
        assert_eq!(req[0].file_name.as_deref(), Some("Contact Sheet.pdf"));
        let b = bytes.lock().unwrap();
        assert!(b.starts_with(b"%PDF-1.4"));
        assert!(String::from_utf8_lossy(&b).contains("/MediaBox [0 0 792.00 612.00]"));
        assert_eq!(result["files"][0]["photos"], 1);
    }

    #[test]
    fn contact_sheet_export_shows_a_row_and_its_cross_stops_it() {
        let mut app = LightcraftApp::new(
            lightcraft_engine::Session::with_demo(),
            crate::Services { write_shared: Some(Arc::new(|_, _| Ok(()))), ..Default::default() },
        );
        let ids: Vec<_> = app.session.catalog.photos().take(24).map(|p| p.id.0).collect();
        start_contact_sheet(&mut app, &json!({"path": "Sheet.pdf", "ids": ids})).unwrap();
        let rows = app.session.activity.list();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].total), ("export", "Exporting contact sheet", 24));
        assert!(rows[0].cancellable);
        app.session.activity.cancel(rows[0].id).unwrap();
        assert!(app.export.as_ref().unwrap().cancel.load(Ordering::Relaxed), "the stack's ✕ stops the sheet");
        let task = app.export.take().unwrap();
        assert!(task.rx.recv_timeout(Duration::from_secs(20)).unwrap().files.is_err(), "a stopped sheet is not written");
        drop(task);
        assert!(app.session.activity.list().is_empty(), "the row goes with the export");
    }

    #[test]
    fn cancelled_contact_sheet_never_calls_writer() {
        let mut app = LightcraftApp::new(
            lightcraft_engine::Session::with_demo(),
            crate::Services { write_shared: Some(Arc::new(|_, _| panic!("cancelled export wrote a file"))), ..Default::default() },
        );
        let ids: Vec<_> = app.session.catalog.photos().take(24).map(|p| p.id.0).collect();
        start_contact_sheet(&mut app, &json!({"path": "Cancelled.pdf", "ids": ids})).unwrap();
        app.export.as_ref().unwrap().cancel.store(true, Ordering::Relaxed);
        let task = app.export.take().unwrap();
        assert!(task.rx.recv_timeout(Duration::from_secs(20)).unwrap().files.is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finished print or slideshow says what it left at a `.prev` name (#4676): the first
    /// warning, and how many more.
    #[test]
    fn export_warnings_read_well() {
        assert_eq!(warnings_note(&json!([])), "");
        assert_eq!(warnings_note(&Value::Null), "");
        assert_eq!(warnings_note(&json!(["a.jpg.prev: kept"])), " · a.jpg.prev: kept");
        assert_eq!(warnings_note(&json!(["a", "b", "c"])), " · a (and 2 more)");
        let print = json!({"folder": "/out", "files": [], "pages": 2, "photos": 3, "bytes": 1, "warnings": ["a", "b"], "print": true});
        assert_eq!(export_summary(&[print], None, 3, false, None), "Printed to JPEG files: 3 photos, 2 pages · a (and 1 more)");
    }

    /// `{album}` in the subfolder with no album shown: the Export dialog's background export, Export with Previous and
    /// Export with Preset each say so when they finish, and the results keep the `warning`. Nothing is written: the
    /// writer only records the paths.
    #[test]
    fn background_exports_say_when_the_album_subfolder_is_empty() {
        use std::time::{Duration, Instant};
        let written = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths = written.clone();
        let services = crate::Services {
            write_shared: Some(Arc::new(move |path: &str, _: &[u8]| {
                paths.lock().unwrap().push(path.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        // one small procedural photo: a full-size demo makes the wait depend on unrelated renders
        let demo = lightcraft_engine::Session::with_demo();
        let id = demo.active().unwrap();
        let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
        (photo.width, photo.height) = (96, 64);
        let mut session = lightcraft_engine::Session::new();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        let mut app = LightcraftApp::new(session, services);
        let ctx = egui::Context::default();
        // Export with Previous only repeats an export whose folder exists; the writer is a fake, so nothing goes in it.
        let out = tempfile::tempdir().unwrap();
        let dir = out.path().to_path_buf();
        let finish = |app: &mut LightcraftApp| {
            // a hang guard, not a speed check
            let deadline = Instant::now() + Duration::from_secs(300);
            while app.export.is_some() {
                poll(app, &ctx);
                assert!(Instant::now() < deadline, "export did not finish");
                std::thread::sleep(Duration::from_millis(10));
            }
            let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
            (app.last_export_result.take().unwrap_or_else(|| panic!("export failed: {toast}")), toast)
        };

        // the Export dialog's way
        let p = json!({"dir": dir.to_string_lossy(), "subfolder": "{album}", "longEdge": 32, "format": "png", "background": true});
        let r = app.run("app.export", p).unwrap();
        let warning = r["warning"].as_str().expect("the started export says it").to_string();
        let (last, toast) = finish(&mut app);
        assert_eq!(last["warning"].as_str(), Some(warning.as_str()), "{last}");
        assert!(toast.contains(&warning), "{toast}");
        let first = written.lock().unwrap()[0].clone();
        assert_eq!(std::path::Path::new(&first).parent(), Some(dir.as_path()), "the export path is unchanged");

        // Export with Previous
        let started = app.run("app.exportPrevious", json!({})).unwrap();
        assert_eq!(started["background"], true, "{started}");
        // the folder check runs on a worker; the export starts when it has answered
        assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(20)), "the folder check did not finish");
        assert!(app.export.is_some(), "the export started, not the replacement dialog");
        let (last, toast) = finish(&mut app);
        assert_eq!(last["warning"].as_str(), Some(warning.as_str()), "{last}");
        assert!(toast.contains(&warning), "{toast}");

        // Export with Preset (as the File menu runs it)
        let preset = json!({"subfolder": "{album}", "longEdge": 32, "format": "png"});
        app.session.execute("export.savePreset", &json!({"name": "Album folders", "params": preset})).unwrap();
        app.run("app.export", json!({"preset": "Album folders", "background": true})).unwrap();
        let (last, toast) = finish(&mut app);
        assert_eq!(last["warning"].as_str(), Some(warning.as_str()), "{last}");
        assert!(toast.contains(&warning), "{toast}");

        // asked for while another export runs: it waits its turn (issue #2965) and still says so when it ends
        let plain = json!({"dir": dir.to_string_lossy(), "longEdge": 32, "format": "png", "background": true});
        let r = app.run("app.export", plain).unwrap();
        assert!(r.get("warning").is_none(), "{r}");
        let p = json!({"dir": dir.to_string_lossy(), "subfolder": "{album}", "longEdge": 32, "format": "png", "background": true});
        let r = app.run("app.export", p).unwrap();
        assert_eq!(r["queued"], json!(1), "it waits: {r}");
        assert_eq!(r["warning"].as_str(), Some(warning.as_str()), "{r}");
        let (last, toast) = finish(&mut app);
        assert_eq!(last["warning"].as_str(), Some(warning.as_str()), "the waiting export's own result: {last}");
        assert!(toast.contains(&warning), "{toast}");
    }

    /// The library's disk doesn't answer when its record of exports is opened for the first time: the export has its row and
    /// its ✕ by then, and the window goes on.
    #[test]
    fn an_export_is_a_task_before_the_library_s_record_is_opened() {
        use lightcraft_catalog::fault;
        use std::time::{Duration, Instant};
        // (a hang guard, not a speed check)
        const LIMIT: Duration = Duration::from_secs(300);
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        // one small procedural photo: a full-size demo makes the wait depend on unrelated renders
        let demo = lightcraft_engine::Session::with_demo();
        let id = demo.active().unwrap();
        let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
        (photo.width, photo.height) = (96, 64);
        let mut session = lightcraft_engine::Session::new();
        session.open_library(&library, false).unwrap();
        session.commit("Import", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        let services = crate::Services { write_shared: Some(Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
        let mut app = LightcraftApp::new(session, services);
        let ctx = egui::Context::default();

        let window = std::thread::current().id();
        let (opens, opened) = channel();
        let (answer, answered) = channel::<()>();
        let answered = Mutex::new(answered);
        let pause = move |step: fault::Step| -> std::io::Result<()> {
            if step == fault::Step::ExportRecord {
                let here = std::thread::current().id() == window;
                let _ = opens.send(here);
                if !here {
                    let _ = answered.lock().unwrap().recv_timeout(LIMIT);
                }
            }
            Ok(())
        };
        fault::install(&library, Arc::new(pause));
        let out = dir.path().join("out");
        app.run("app.export", json!({"dir": out.to_string_lossy(), "longEdge": 32, "format": "png", "background": true})).unwrap();
        assert!(!opened.recv_timeout(LIMIT).expect("the record is opened"), "on the window's thread");
        poll(&mut app, &ctx);
        assert!(app.export.is_some(), "the export waits for the disk");
        let rows = app.session.activity.list();
        assert!(rows.iter().any(|row| row.kind == "export" && row.cancellable), "{rows:?}");
        assert!(!library.join("exports.jsonl").exists());

        answer.send(()).unwrap();
        let deadline = Instant::now() + LIMIT;
        while app.export.is_some() {
            poll(&mut app, &ctx);
            assert!(Instant::now() < deadline, "export did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        fault::remove(&library);
        assert!(library.join("exports.jsonl").exists());
    }

    /// Without a background writer (the web) Export with Preset runs here, and what it says afterwards keeps the
    /// `{album}` warning. Nothing is written: the writer only records the paths.
    #[test]
    fn a_foreground_preset_export_still_says_the_album_subfolder_is_empty() {
        let written = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths = written.clone();
        let services = crate::Services {
            write: Some(Box::new(move |path: &str, _: &[u8]| {
                paths.lock().unwrap().push(path.to_string());
                Ok(())
            })),
            write_shared: None,
            ..Default::default()
        };
        let demo = lightcraft_engine::Session::with_demo();
        let id = demo.active().unwrap();
        let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
        (photo.width, photo.height) = (96, 64);
        let mut session = lightcraft_engine::Session::new();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        let mut app = LightcraftApp::new(session, services);
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir().join(format!("lc-album-warning-here-{}", std::process::id()));
        let preset = json!({"subfolder": "{album}", "longEdge": 32, "format": "png"});
        app.session.execute("export.savePreset", &json!({"name": "Album folders", "params": preset})).unwrap();

        let r = app.run("app.export", json!({"preset": "Album folders", "dir": dir.to_string_lossy(), "background": true})).unwrap();
        assert!(r.get("background").is_none(), "ran here: {r}");
        let warning = r["warning"].as_str().expect("the export says it").to_string();
        crate::panels::grid::preset_export_done(&mut app, &ctx, Ok(r), None);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains(crate::i18n::tr(&warning)), "{toast}");
        assert_eq!(written.lock().unwrap().len(), 1);
    }

    /// Without a background writer (the web), a photo of an Export with Preset that fails is still named by what the
    /// menu says afterwards, which replaces the export's own toast.
    #[test]
    fn a_foreground_preset_export_names_the_photo_that_failed() {
        let mut tried = 0;
        let services = crate::Services {
            write: Some(Box::new(move |_: &str, _: &[u8]| {
                tried += 1;
                if tried == 2 { Err("the disk said no".into()) } else { Ok(()) }
            })),
            write_shared: None,
            ..Default::default()
        };
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        let ctx = egui::Context::default();
        let ids: Vec<u64> = app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
        app.session.execute("export.savePreset", &json!({"name": "Small", "params": {"longEdge": 32, "format": "png"}})).unwrap();

        let r = app.run("app.export", json!({"preset": "Small", "ids": ids, "dir": "/lc-test-out", "background": true})).unwrap();
        crate::panels::grid::preset_export_done(&mut app, &ctx, Ok(r), None);
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains("2 of 3") && toast.contains("the disk said no"), "{toast}");
    }

    /// Issue #3033: the toast says which quality a size limit settled on (the lowest of the batch)
    /// and, when it is low, what keeps more; nothing when the limit lowered nothing.
    #[test]
    fn a_size_limit_quality_reads_well() {
        assert_eq!(limit_quality_note(&[json!({"path": "a.jpg"})], 90), None);
        assert_eq!(limit_quality_note(&[json!({"path": "a.jpg", "quality": 90})], 90), None, "the limit changed nothing");
        let fine = limit_quality_note(&[json!({"path": "a.jpg", "quality": 90}), json!({"path": "b.jpg", "quality": 72})], 90);
        assert_eq!(fine.as_deref(), Some("JPEG quality 72 to fit the size limit"));
        let low = limit_quality_note(&[json!({"path": "a.jpg", "quality": 12}), json!({"error": "disk full"})], 90);
        assert_eq!(low.as_deref(), Some("JPEG quality 12 to fit the size limit (a smaller size or a larger limit keeps more quality)"));
    }

    /// The whole toast line: the size limit's note comes before " · cancelled" and only with a limit.
    #[test]
    fn the_export_summary_names_the_size_limit_quality() {
        let files = [json!({"path": "a.jpg", "quality": 72})];
        assert_eq!(export_summary(&files, None, 1, false, None), "Exported 1 of 1 photo");
        assert_eq!(export_summary(&files, None, 1, false, Some(90)), "Exported 1 of 1 photo · JPEG quality 72 to fit the size limit");
        assert_eq!(export_summary(&files, None, 2, true, Some(90)), "Exported 1 of 2 photos · JPEG quality 72 to fit the size limit · cancelled");
    }

    /// Update leaves files for two reasons, and only one of them is for the person to look into.
    #[test]
    fn the_export_summary_tells_up_to_date_files_from_kept_ones() {
        let left = |why: &str| json!({"skipped": "a.jpg", "reason": why});
        let up_to_date = export_summary(&[left("upToDate"), left("upToDate")], None, 2, false, None);
        assert!(up_to_date.contains("2 already up to date") && !up_to_date.contains("kept"), "{up_to_date}");
        let kept = export_summary(&[left("changed"), left("unknown"), left("upToDate")], None, 3, false, None);
        assert!(kept.contains("2 kept") && kept.contains("1 already up to date"), "{kept}");
    }

    /// The toast's Apple Photos part (issue #236): the count and album, a partial import's
    /// warning, an error with what to do, a cancelled export.
    #[test]
    fn apple_photos_outcomes_read_well() {
        assert_eq!(apple_photos_note(&json!({"imported": 3, "requested": 3, "ids": [], "album": null})), "3 added to Apple Photos");
        assert_eq!(apple_photos_note(&json!({"imported": 1, "album": "Trip"})), "1 added to Apple Photos album “Trip”");
        let partial = apple_photos_note(&json!({"imported": 1, "requested": 2, "warning": "Photos added 1 of 2 files"}));
        assert_eq!(partial, "1 added to Apple Photos (Photos added 1 of 2 files)");
        let denied = apple_photos_note(
            &json!({"error": "LightCraft isn't allowed to control Photos. Allow it in System Settings › Privacy & Security › Automation"}),
        );
        assert!(denied.starts_with("not added to Apple Photos: ") && denied.contains("Automation"), "{denied}");
        assert_eq!(apple_photos_note(&json!({"skipped": "the export was cancelled", "cancelled": true})), "not added to Apple Photos (cancelled)");
        assert_eq!(apple_photos_note(&json!({"skipped": "the export wrote no files"})), "not added to Apple Photos: the export wrote no files");
        // decided on the `cancelled` flag, not the words (#1046): reworded it is still a cancel, and a
        // reason that only mentions the word is shown as it is
        assert_eq!(apple_photos_note(&json!({"skipped": "Export abgebrochen", "cancelled": true})), "not added to Apple Photos (cancelled)");
        assert_eq!(
            apple_photos_note(&json!({"skipped": "an earlier, cancelled request is still running"})),
            "not added to Apple Photos: an earlier, cancelled request is still running"
        );
    }
}
