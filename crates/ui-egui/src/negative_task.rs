//! Batch Convert Negative and Measure Selection as a Roll read their frames on a worker thread (a selection of
//! raws used to freeze the window), with a row in the activity stack that counts the frames and can stop. The
//! result is written back on the UI thread as one undo step, unless the library, the history or a frame's
//! settings moved meanwhile. Agents get the same with `wait: true`, which runs the engine's command in place.

use std::sync::{Arc, atomic::AtomicBool};

use lightcraft_engine::cmd::negative::{ConvertPlan, RollPlan};
use serde_json::{Value, json};

use crate::{CommandError, LightcraftApp};

/// The activity row of a conversion of several photos, and its kind.
pub const CONVERT_LABEL: &str = "Converting negatives";
const CONVERT_KIND: &str = "convertNegatives";
/// The activity row of a roll measurement, and its kind.
pub const ROLL_LABEL: &str = "Measuring the roll";
const ROLL_KIND: &str = "measureRoll";

/// `develop.negative` of several photos and `develop.negativeRoll` from the app: the frames are read in the
/// background → `{pending: true, photos, frames}` for a conversion, `{pending: true, frames}` for a roll. `None` hands
/// the command to the engine, which answers it in place: with `wait: true`, when the call is not a conversion of
/// several photos, or when its list names one photo more than once (a single photo).
pub(crate) fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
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
            Some(run) if !is_set(&stopped) => finish(app, ctx, id, &params, |s| run.apply(s)),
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
        Some(run) if !is_set(&stopped) => finish(app, ctx, id, &params, |s| run.apply(s)),
        _ => app.toast(ctx, crate::i18n::tr("Converting negatives stopped, nothing was changed")),
    };
    Some(
        crate::tasks::spawn_tracked(app, CONVERT_LABEL, CONVERT_KIND, cancel, work, done)
            .map(|()| json!({"pending": true, "photos": photos, "frames": frames})),
    )
}

/// Whether the row's ✕ (or `activity.cancel`) was used: a job stopped after its last frame writes nothing either.
fn is_set(flag: &AtomicBool) -> bool {
    flag.load(std::sync::atomic::Ordering::Relaxed)
}

/// Writes a finished job through the session's command wrapper (one undo step, saved, sidecars written) and tells the
/// user what came of it, as the command does when it runs in place.
fn finish(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    id: &str,
    params: &Value,
    apply: impl FnOnce(&mut lightcraft_engine::Session) -> lightcraft_engine::Result<Value>,
) {
    let r = app.session.execute_fn(id, |s| {
        // the interaction the call named may have ended while the frames were read (issue #7246)
        s.check_interaction_param(id, params)?;
        apply(s)
    });
    let r = r.map_err(CommandError::from);
    app.after_command(id, params, &r);
    if let Err(e) = r {
        app.toast_error(ctx, e.message);
    }
}
