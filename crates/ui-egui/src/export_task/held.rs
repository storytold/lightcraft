//! The exports kept in the library's `export-queue.json` (issue #7310): File → Start Waiting Exports
//! (`app.exportWaiting`) starts the held ones, in the order they were queued, and the toast when a library opens says
//! that there are some. Nothing here starts one by itself.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_engine::export::queue::{KeptBatch, Problem, ProblemKind};
use serde_json::{Value, json};

use super::{check_room, drop_cancelled, exports_waiting_or_running, start_now, wait_in_line};
use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};

/// How long the toasts about held exports stay, in seconds: they say where to look.
const TOAST_SECONDS: f64 = 15.0;

/// The held batches of the open library (`ui.inspect` → `export.held`). Asked every frame by the menus.
pub(crate) fn held(app: &LightcraftApp) -> usize {
    app.session.export_queue().batches().filter(|(_, waiting)| !waiting).count()
}

/// UI command `app.exportWaiting {id?, anyway?}`: start the held batches, oldest first, or only batch `id`. The reply is
/// `{batches: [{id, state, …}]}`, `state` being what became of each:
/// - `started` (`total` photos): it runs now and is no longer kept;
/// - `waiting` (`total`, `queued`): behind another export, still kept under its id;
/// - `blocked` (`problems`, as in `export.queue`): a photo, original or folder is missing. Still held; `anyway: true`
///   starts it all the same, and the photos that can't be exported fail one by one;
/// - `noRoom`, `failed` (`error`): still held.
///
/// The ones still held are said in a toast too.
pub(crate) fn start_held(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    // (a mistyped `id` must not start everything)
    if let Some(key) = p.as_object().and_then(|o| o.keys().find(|k| !matches!(k.as_str(), "id" | "anyway"))) {
        return Err(format!("app.exportWaiting: unknown parameter `{key}` (only id, anyway)"));
    }
    let id = match p.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("app.exportWaiting: `id` must be a batch number")?),
    };
    let anyway = match p.get("anyway") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or("app.exportWaiting: `anyway` must be true or false")?,
    };
    app.services.write_shared.as_ref().ok_or("no background writer")?;
    let mut batches = app.session.held_exports();
    if let Some(id) = id {
        batches.retain(|b| b.id == id);
        if batches.is_empty() {
            return Err(format!("app.exportWaiting: no export {id} is held (see export.queue)"));
        }
    }
    drop_cancelled(app);
    let mut replies = Vec::with_capacity(batches.len());
    let mut still_held = Vec::new();
    for batch in &batches {
        let mut reply = match start_batch(app, batch, anyway) {
            Ok(reply) => reply,
            Err(why) => {
                still_held.push(why.text());
                why.reply()
            }
        };
        reply["id"] = json!(batch.id);
        replies.push(reply);
    }
    match still_held.as_slice() {
        [] => {}
        [why] => app.toast_for(ctx, tr_format!("A waiting export did not start and is still kept: {why}", why = why), TOAST_SECONDS),
        [first, ..] => app.toast_for(
            ctx,
            tr_format!("{n} waiting exports did not start and are still kept: {why}", n = still_held.len(), why = first),
            TOAST_SECONDS,
        ),
    }
    Ok(json!({"batches": replies}))
}

/// Why a batch is still held.
enum StillHeld {
    Blocked(Vec<Problem>),
    NoRoom(String),
    Failed(String),
}

impl StillHeld {
    fn reply(&self) -> Value {
        match self {
            StillHeld::Blocked(problems) => json!({"state": "blocked", "problems": problems}),
            StillHeld::NoRoom(error) => json!({"state": "noRoom", "error": error}),
            StillHeld::Failed(error) => json!({"state": "failed", "error": error}),
        }
    }

    /// For the toast: the first of its problems.
    fn text(&self) -> String {
        match self {
            StillHeld::Blocked(problems) => problems.first().map(problem_text).unwrap_or_default(),
            StillHeld::NoRoom(error) | StillHeld::Failed(error) => error.clone(),
        }
    }
}

fn problem_text(problem: &Problem) -> String {
    match problem.kind {
        ProblemKind::PhotoGone => tr_format!("{path} is no longer in the library", path = problem.path),
        ProblemKind::OriginalMissing | ProblemKind::DestinationMissing => tr_format!("{path} can't be found", path = problem.path),
    }
}

/// Start one held batch, or put it in line behind the exports before it.
fn start_batch(app: &mut LightcraftApp, batch: &KeptBatch, anyway: bool) -> Result<Value, StillHeld> {
    if !anyway {
        let problems = app.session.export_problems(batch);
        if !problems.is_empty() {
            return Err(StillHeld::Blocked(problems));
        }
    }
    check_room(app).map_err(StillHeld::NoRoom)?;
    // (as for a new export that waits: what it could never do is said now, not when its turn comes)
    app.session.check_after_export(&batch.options).map_err(StillHeld::Failed)?;
    let items = app.session.prepare_held_export(batch).map_err(StillHeld::Failed)?;
    let (total, opts, to, warning) = (items.len(), batch.options.clone(), batch.destination(), batch.warning.clone());
    let mut reply = if exports_waiting_or_running(app) {
        let cancel = Arc::new(AtomicBool::new(false));
        if !app.session.resume_held_export(batch.id, cancel.clone()) {
            return Err(StillHeld::Failed(format!("export {} is not held", batch.id)));
        }
        wait_in_line(app, items, opts, to, warning, cancel, Some(batch.id));
        json!({"state": "waiting", "total": total, "queued": app.export_queue.len()})
    } else {
        start_now(app, items, opts, to, None, warning).map_err(StillHeld::Failed)?;
        app.session.take_held_export(batch.id);
        json!({"state": "started", "total": total})
    };
    if let Some(warning) = &batch.warning {
        reply["warning"] = json!(warning);
    }
    Ok(reply)
}

/// A library was opened: say that exports from an earlier session wait in it, and how to start them.
pub(crate) fn library_opened(app: &mut LightcraftApp, ctx: &egui::Context) {
    let text = match held(app) {
        0 => return,
        1 => tr("1 export from last time is waiting. File → Start Waiting Exports runs it.").to_string(),
        n => tr_format!("{n} exports from last time are waiting. File → Start Waiting Exports runs them.", n = n),
    };
    app.toast_for(ctx, text, TOAST_SECONDS);
}

/// For the quit prompt, after "Quitting stops them.": the waiting exports that quitting keeps. `None` without any.
pub(crate) fn kept_note(app: &LightcraftApp) -> Option<String> {
    let waiting = app.export_queue.iter().filter(|q| q.kept.is_some() && !q.cancel.load(std::sync::atomic::Ordering::Relaxed));
    match waiting.count() {
        0 => None,
        1 => Some(tr("1 waiting export is kept for the next start.").to_string()),
        n => Some(tr_format!("{n} waiting exports are kept for the next start.", n = n)),
    }
}
