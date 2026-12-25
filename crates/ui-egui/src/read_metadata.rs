//! Read Metadata from File in the app: the sidecars and originals are read on a worker thread (thousands of photos, or
//! a slow network share, froze the window: issue #6837), with a row in the activity stack that counts the photos and
//! can stop. What was read is committed here through the session's command wrapper as one undo step, also when the read
//! was stopped halfway; a photo edited meanwhile keeps its edit.
//!
//! From a menu the command answers at once. A request from the control channel gets the command's own result, when the
//! read ends. With `wait: true` either runs the engine's command in place.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use lightcraft_engine::cmd::xmp;
use lightcraft_engine::{EngineError, guard};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::command_error::CommandError;
use crate::control::{self, Outcome};

pub const COMMAND: &str = "photo.readMetadataFromFile";

/// The activity stack's label, the one a folder's read has.
pub const LABEL: &str = "Reading metadata from files";

/// Start reading: `end` runs on the UI thread with the command's result, or why there is none. How many photos are
/// read; `None` hands the command to the engine (`wait: true`, or no photo to read: it answers at once).
fn start(
    app: &mut LightcraftApp,
    p: &Value,
    end: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<Value, CommandError>) + Send + 'static,
) -> Option<Result<usize, String>> {
    let running = app.tasks.is_running_for(LABEL, app.session.library_generation());
    let busy = || Some(Err(format!("{COMMAND}: metadata is already being read: let it finish, or stop it in the activity stack")));
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return if running { busy() } else { None };
    }
    // as `Session::execute` does before the commands it runs
    if let Err(e) = app.session.check_interaction_param(COMMAND, p) {
        return Some(Err(e.to_string()));
    }
    let plan = match xmp::plan_read(&app.session, p) {
        Ok(plan) if plan.is_empty() => return None,
        Ok(plan) => plan,
        // named as `Session::execute` names a shared parameter check's refusal
        Err(EngineError::BadParams { cmd, msg }) if cmd.is_empty() => {
            return Some(Err(EngineError::BadParams { cmd: COMMAND.into(), msg }.to_string()));
        }
        Err(e) => return Some(Err(e.to_string())),
    };
    if running {
        return busy();
    }
    let count = plan.len();
    let library = app.session.library_generation();
    let mut params = p.clone();
    // (the journal keeps no interaction serial: it names nothing once the interaction has ended)
    if let Some(o) = params.as_object_mut() {
        o.remove("interaction");
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let (flag, stop) = (cancel.clone(), cancel.clone());
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = count as u64;
        task.progress(0, total);
        guard::catch(LABEL, || {
            let found = xmp::read_files(&plan, &flag, &|done| task.progress(done as u64, total));
            (plan, found)
        })
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, read: Result<(xmp::ReadPlan, Vec<xmp::FileRead>), String>| {
        if app.session.library_generation() != library {
            let why = format!("{COMMAND}: another library was opened before the metadata was read");
            return end(app, ctx, Err(why.into()));
        }
        // as the command: one undo step, the journal (also when the save after it fails) and the durable save
        let r = read.map_err(CommandError::from).and_then(|(plan, found)| {
            let apply = |s: &mut lightcraft_engine::Session| {
                let v = xmp::apply_read(s, plan, found)?;
                s.record_call(COMMAND, params.clone());
                Ok(v)
            };
            app.session.execute_fn(COMMAND, apply).map_err(CommandError::from)
        });
        app.after_command(COMMAND, &params, &r);
        end(app, ctx, r);
    };
    if let Err(e) = crate::tasks::spawn_tracked(app, LABEL, "readMetadata", cancel, work, done) {
        return Some(Err(e));
    }
    // (another library opened meanwhile has no use for the rest of the files)
    crate::tasks::follow(app, library, move |_, open| {
        if open != library {
            stop.store(true, Ordering::Relaxed);
        }
    });
    Some(Ok(count))
}

/// `photo.readMetadataFromFile` in the window → `{background: true, count}`; `None` hands it to the engine.
pub fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    let library = app.session.library_generation();
    let started = start(app, p, move |app, ctx, r| {
        // (a read of the library that was left has nothing to say about this one)
        if let Err(e) = r
            && app.session.library_generation() == library
        {
            app.toast_error(ctx, e.message);
        }
    })?;
    Some(started.map(|count| json!({"background": true, "count": count})))
}

/// `photo.readMetadataFromFile` from the control channel: `reply` gets the command's result when the read ends.
/// `None`: the request is run like any other.
pub fn ask(app: &mut LightcraftApp, p: &Value, reply: Sender<Value>) -> Option<Outcome> {
    let started = start(app, p, move |_, _, r| {
        // (a caller that gave up has no one to send to; what was read is committed all the same)
        let _ = reply.send(match r {
            Ok(v) => control::success(v),
            Err(e) => control::failure(e.message),
        });
    })?;
    Some(match started {
        Ok(_) => Outcome::Later,
        Err(e) => Outcome::Done(control::failure(e)),
    })
}
