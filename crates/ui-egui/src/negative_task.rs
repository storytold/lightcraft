//! Batch Convert Negative and Measure Selection as a Roll read their frames on a worker thread (a selection of
//! raws used to freeze the window), with a row in the activity stack that counts the frames and can stop. The
//! result is written back on the UI thread as one undo step, unless the library, the history or a frame's
//! settings moved meanwhile. Agents get the same with `wait: true`, which runs the engine's command in place.
//! Paste, Paste from Previous and Sync do the same when they bring a conversion without its measurement onto photos
//! that have none, which measures each photo's scan.

use std::sync::{Arc, atomic::AtomicBool};

use lightcraft_engine::cmd::negative::{ConvertPlan, RollPlan};
use lightcraft_engine::cmd::paste::PastePlan;
use serde_json::{Value, json};

use crate::{CommandError, LightcraftApp};

/// The activity row of a conversion of several photos, and its kind.
pub const CONVERT_LABEL: &str = "Converting negatives";
const CONVERT_KIND: &str = "convertNegatives";
/// The activity row of a roll measurement, and its kind.
pub const ROLL_LABEL: &str = "Measuring the roll";
const ROLL_KIND: &str = "measureRoll";
/// The activity row of a paste or sync that measures the conversion it brings, and its kind.
pub const PASTE_LABEL: &str = "Measuring pasted negatives";
const PASTE_KIND: &str = "pasteNegatives";

/// `develop.negative` of several photos and `develop.negativeRoll` from the app: the frames are read in the
/// background → `{pending: true, photos, frames}` for a conversion, `{pending: true, frames}` for a roll. `None` hands
/// the command to the engine, which answers it in place: with `wait: true`, when the call is not a conversion of
/// several photos, or when its list names one photo more than once (a single photo).
pub(crate) fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(id) = ["develop.paste", "develop.pastePrevious", "develop.sync"].into_iter().find(|c| *c == id) {
        return paste(app, id, p);
    }
    let roll = id == "develop.negativeRoll";
    if !(roll || id == "develop.negative") || p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    // (a single photo, with or without a list, answers at once with its own result)
    if !roll && p.get("photos").and_then(Value::as_array).is_none_or(|photos| photos.len() < 2) {
        return None;
    }
    start(app, if roll { "develop.negativeRoll" } else { "develop.negative" }, p, roll)
}

fn start(app: &mut LightcraftApp, id: &'static str, p: &Value, roll: bool) -> Option<Result<Value, String>> {
    if app.tasks.is_running(CONVERT_LABEL) || app.tasks.is_running(ROLL_LABEL) {
        return Some(Err(crate::i18n::tr("A negative conversion or roll measurement is already running").to_string()));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopped = cancel.clone();
    let params = p.clone();
    if roll {
        let plan = match RollPlan::new(&mut app.session, p) {
            Ok(plan) => plan,
            Err(e) => return Some(Err(e.to_string())),
        };
        let frames = plan.frames();
        let work = move |task: lightcraft_engine::activity::TaskHandle| plan.run(&flag, &|done, total| task.progress(done, total));
        let done = move |app: &mut LightcraftApp, ctx: &egui::Context, run: Option<lightcraft_engine::cmd::negative::RollRun>| match run {
            Some(run) if !is_set(&stopped) => {
                finish(app, ctx, id, &params, |s| run.apply(s));
            }
            _ => app.toast(ctx, crate::i18n::tr("Measuring the roll stopped, nothing was changed")),
        };
        return Some(
            crate::tasks::spawn_tracked(app, ROLL_LABEL, ROLL_KIND, cancel, work, done).map(|()| json!({"pending": true, "frames": frames})),
        );
    }
    let plan = match ConvertPlan::new(&mut app.session, p) {
        Ok(plan) => plan,
        Err(e) => return Some(Err(e.to_string())),
    };
    if plan.photos() < 2 {
        // (a list that names one photo twice: the engine answers it at once)
        return None;
    }
    let (photos, frames) = (plan.photos(), plan.reads());
    let work = move |task: lightcraft_engine::activity::TaskHandle| plan.run(&flag, &|done, total| task.progress(done, total));
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, run: Option<lightcraft_engine::cmd::negative::ConvertRun>| match run {
        Some(run) if !is_set(&stopped) => {
            finish(app, ctx, id, &params, |s| run.apply(s));
        }
        _ => app.toast(ctx, crate::i18n::tr("Converting negatives stopped, nothing was changed")),
    };
    Some(
        crate::tasks::spawn_tracked(app, CONVERT_LABEL, CONVERT_KIND, cancel, work, done)
            .map(|()| json!({"pending": true, "photos": photos, "frames": frames})),
    )
}

/// A paste or sync from the app that measures scans: they are read in the background → `{pending: true, frames}`.
/// `None` hands the command to the engine, which answers it in place: with `wait: true`, when it measures nothing, or
/// when it is refused (the engine says why, with the kind of error). A second paste or sync while one measures is
/// refused: it would change what the first one is about to write. The call is journaled when it starts, in its place
/// among the calls around it (they may change the selection it pastes onto), and taken out again when it writes nothing.
fn paste(app: &mut LightcraftApp, id: &'static str, p: &Value) -> Option<Result<Value, String>> {
    if app.tasks.is_running(PASTE_LABEL) {
        let why = crate::i18n::tr("A paste is still measuring its frames: wait for it, or stop it in the activity list").to_string();
        // (said here: this refusal never reaches `after_command`, which says a paste's other refusals, and the menus
        // and shortcuts drop a paste's error)
        app.toast_error_now(why.clone());
        return Some(Err(why));
    }
    // (an ended or replaced `interaction` serial: the engine refuses the call with the kind of error it has)
    if app.session.check_interaction_param(id, p).is_err() {
        return None;
    }
    // the serial is the check's, not the paste's: the call is planned and journaled without it, as the engine does
    let p = &without_interaction(p);
    // (most pastes bring no conversion to measure: they go to the engine without a plan built here first)
    if p.get("wait").and_then(Value::as_bool) == Some(true) || !PastePlan::may_measure(&app.session, id, p) {
        return None;
    }
    let plan = PastePlan::new(&mut app.session, id, p).ok()?;
    let frames = plan.frames();
    if frames == 0 {
        return None;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let work = move |task: lightcraft_engine::activity::TaskHandle| plan.run(&flag, &|done, total| task.progress(done, total));
    Some(measure_paste(app, id, p, cancel, work).map(|()| json!({"pending": true, "frames": frames})))
}

/// Start the worker of a paste that measures (`work`, which stops at `cancel`) and journal the call `id` with `p`. The
/// entry is taken out again when the paste writes nothing: it was stopped, refused, or its worker died.
pub(crate) fn measure_paste(
    app: &mut LightcraftApp,
    id: &'static str,
    p: &Value,
    cancel: Arc<AtomicBool>,
    work: impl FnOnce(lightcraft_engine::activity::TaskHandle) -> Option<lightcraft_engine::cmd::paste::PasteRun> + Send + 'static,
) -> Result<(), String> {
    let (stopped, params) = (cancel.clone(), p.clone());
    // (`None` outside: the worker died, a panic the hook has logged. It wrote nothing, as a stopped one)
    let work = move |task| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(task))).ok();
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, run: Option<Option<lightcraft_engine::cmd::paste::PasteRun>>| match run {
        Some(Some(run)) if !is_set(&stopped) => {
            // (a paste written but not saved yet stays applied, and the next save retries it: it keeps its entry)
            if !finish(app, ctx, id, &params, |s| run.apply(s)) {
                app.session.forget_call(id, &params);
            }
        }
        None => {
            app.session.forget_call(id, &params);
            app.toast_error(ctx, crate::i18n::tr("Measuring the pasted negatives failed, nothing was changed").to_string());
        }
        Some(_) => {
            app.session.forget_call(id, &params);
            app.toast(ctx, crate::i18n::tr("Measuring the pasted negatives stopped, nothing was changed"));
        }
    };
    crate::tasks::spawn_tracked(app, PASTE_LABEL, PASTE_KIND, cancel, work, done)?;
    // (the call the engine would have recorded, had it run in place)
    app.session.record_call(id, p.clone());
    Ok(())
}

/// `p` without the `interaction` serial it names, as [`lightcraft_engine::Session::execute`] runs and journals a call.
fn without_interaction(p: &Value) -> Value {
    let mut p = p.clone();
    if let Some(o) = p.as_object_mut() {
        o.remove("interaction");
    }
    p
}

/// Whether the row's ✕ (or `activity.cancel`) was used: a job stopped after its last frame writes nothing either.
fn is_set(flag: &AtomicBool) -> bool {
    flag.load(std::sync::atomic::Ordering::Relaxed)
}

/// Writes a finished job through the session's command wrapper (one undo step, saved, sidecars written) and tells the
/// user what came of it, as the command does when it runs in place. Whether the change was applied: it was too when
/// only saving it failed.
fn finish(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    id: &str,
    params: &Value,
    apply: impl FnOnce(&mut lightcraft_engine::Session) -> lightcraft_engine::Result<Value>,
) -> bool {
    let r = app.session.execute_fn(id, apply).map_err(CommandError::from);
    app.after_command(id, params, &r);
    match r {
        Ok(_) => true,
        Err(e) => {
            // (a change that could not be saved yet stays applied in memory, and the next save retries it)
            let applied = e.kind == crate::ErrorKind::NotSaved;
            app.toast_error(ctx, e.message);
            applied
        }
    }
}
