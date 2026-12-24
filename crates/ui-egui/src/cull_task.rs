//! Assisted Culling in the app. It reads every photo it is given, which on the UI thread left the
//! window not responding until the last one was read (issue #1251). The photos are read on worker
//! threads instead, under a row in the activity stack that counts them and can stop. Nothing is
//! changed until all of them are read; a stopped run changes nothing.
//!
//! From the dialog the command answers at once and says how it ended in a toast. A request from the
//! control channel gets the command's usual answer when culling ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use lightcraft_engine::EngineError;
use lightcraft_engine::cmd::cull;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::control::{self, Outcome};

/// The activity stack's label (the command's name, already translated).
pub const LABEL: &str = "Assisted Culling";

/// How a run ended.
enum End {
    /// The command's answer.
    Done(Value),
    /// Nothing was changed: why.
    Dropped(&'static str),
    Failed(String),
}

/// Start culling for `p`: `end` runs on the UI thread when it is over. How many photos it has to
/// read, or why it can't start.
fn start(app: &mut LightcraftApp, p: &Value, end: impl FnOnce(&mut LightcraftApp, &egui::Context, End) + Send + 'static) -> Result<usize, String> {
    cull::no_cull_running(&app.session).map_err(|why| format!("photo.analyze: {why}"))?;
    let (what, reads) = cull::plan(&mut app.session, p).map_err(|e| match e {
        // named as `Session::execute` names a shared parameter check's refusal
        EngineError::BadParams { cmd, msg } if cmd.is_empty() => EngineError::BadParams { cmd: "photo.analyze".into(), msg }.to_string(),
        e => e.to_string(),
    })?;
    let count = reads.len();
    let library = app.session.library_generation();
    let cancel = Arc::new(AtomicBool::new(false));
    let (flag, stopped) = (cancel.clone(), cancel.clone());
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = count as u64;
        task.progress(0, total);
        lightcraft_engine::guard::catch(LABEL, || cull::measure(reads, &flag, &|done| task.progress(done as u64, total)))
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, measured: Result<Vec<cull::Measured>, String>| {
        let ended = match measured {
            _ if app.session.library_generation() != library => End::Dropped("another library was opened before culling ended"),
            _ if stopped.load(Ordering::Relaxed) => End::Dropped("culling was stopped"),
            Err(e) => End::Failed(e),
            Ok(measured) => match app.session.execute_fn("photo.analyze", |s| cull::apply(s, &what, measured)) {
                Ok(answer) => End::Done(answer),
                Err(e) => End::Failed(e.to_string()),
            },
        };
        end(app, ctx, ended);
    };
    crate::tasks::spawn_tracked(app, LABEL, cull::KIND, cancel, work, done)?;
    Ok(count)
}

/// `photo.analyze` from the dialog: start reading → `{background: true, count}`. A toast says how it ended.
pub fn command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let count = start(app, p, |app, ctx, end| match end {
        End::Done(answer) => {
            let n = answer["photos"].as_array().map_or(0, Vec::len);
            let count = |key: &str| answer[key].as_u64().unwrap_or(0);
            let (picked, rejected) = (count("picked"), count("rejected"));
            app.toast(
                ctx,
                crate::i18n::tr_format!(
                    "Assisted Culling: {n} scored, {picked} picked, {rejected} rejected",
                    n = n,
                    picked = picked,
                    rejected = rejected
                ),
            );
        }
        // (whoever stopped it knows; another library has nothing to do with this one)
        End::Dropped(_) => {}
        End::Failed(e) => app.toast_error(ctx, e),
    })?;
    Ok(json!({"background": true, "count": count}))
}

/// `photo.analyze` from the control channel: `reply` gets the command's answer when culling ends.
pub fn ask(app: &mut LightcraftApp, p: &Value, reply: Sender<Value>) -> Outcome {
    let started = start(app, p, move |_, _, end| {
        let answer = match end {
            End::Done(answer) => control::success(answer),
            End::Dropped(why) => control::failure(format!("photo.analyze: {why}")),
            End::Failed(e) => control::failure(e),
        };
        // (a caller that gave up has no one to send to)
        let _ = reply.send(answer);
    });
    match started {
        Ok(_) => Outcome::Later,
        Err(e) => Outcome::Done(control::failure(e)),
    }
}

/// Another library was opened: stop culling the one before.
pub fn library_changed(app: &LightcraftApp) {
    for row in app.session.activity.list().into_iter().filter(|r| r.kind == cull::KIND) {
        // (a row that has just ended can't be stopped: nothing to do)
        let _ = app.session.activity.cancel(row.id);
    }
}
