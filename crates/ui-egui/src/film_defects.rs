//! Find Film Defects from the Remove panel: the scan is read and searched off the UI thread
//! (`docs/background-tasks.md`), and the spots are added as one undo step when it ends.
use crate::LightcraftApp;
use lightcraft_engine::cmd::film_defects as engine;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

pub(crate) const LABEL: &str = "Finding film defects";
const ID: &str = "spot.findFilmDefects";

/// `spot.findFilmDefects` from the app: start reading and searching → `{pending: true}`. `None`
/// hands the command to the engine, which runs it in place (`wait: true`).
pub(crate) fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    Some(start(app, p))
}

fn start(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.tasks.is_running(LABEL) {
        return Err("Find Film Defects is already running".into());
    }
    let plan = engine::plan(&mut app.session, p, ID).map_err(|e| e.to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    crate::tasks::spawn_tracked(
        app,
        LABEL,
        "filmDefects",
        cancel,
        move |task| {
            let found = engine::run(&plan, &flag, &|done, total| task.progress(done as u64, total as u64));
            (plan, found)
        },
        |app, ctx, (plan, found)| {
            let message = match found.and_then(|found| apply(app, &plan, found)) {
                Ok(0) => crate::i18n::tr("No film defects found").to_string(),
                Ok(n) => crate::i18n::tr_format!("Healed {n} film defect{}", if n == 1 { "" } else { "s" }, n = n),
                Err(e) if e == "cancelled" => crate::i18n::tr("Find Film Defects stopped").to_string(),
                Err(e) => e,
            };
            app.toast(ctx, message);
        },
    )?;
    Ok(json!({"pending": true}))
}

/// Writes the spots unless the library, the history or the photo's settings moved meanwhile.
fn apply(app: &mut LightcraftApp, plan: &engine::Plan, found: engine::Detected) -> Result<usize, String> {
    let moved = app.session.develop_of(plan.id).is_none_or(|now| now != plan.settings);
    if app.session.library_generation() != plan.library || app.session.commits() != plan.commits || moved {
        return Err(crate::i18n::tr("Find Film Defects was not applied because the photo changed; try again").to_string());
    }
    if !plan.add {
        return Ok(0);
    }
    let added = std::cell::Cell::new(0);
    app.session
        .execute_fn(ID, |s| {
            let r = engine::apply(s, plan, found)?;
            added.set(r["added"].as_u64().unwrap_or(0) as usize);
            Ok(r)
        })
        .map_err(|e| e.to_string())?;
    Ok(added.get())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn app() -> LightcraftApp {
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default())
    }

    /// The search runs on a worker: the command answers `pending`, nothing changes while it runs, and
    /// a photo edited meanwhile does not take the result.
    #[test]
    fn the_search_is_deferred_and_a_photo_edited_meanwhile_takes_nothing() {
        let mut app = app();
        let id = app.session.active().unwrap();
        let before = app.session.commits();
        let reply = app.run(ID, json!({"area": {"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55}})).unwrap();
        assert_eq!(reply["pending"], true);
        assert_eq!(app.session.commits(), before, "the worker cannot edit the session");
        assert!(app.tasks.is_running(LABEL));
        assert_eq!(app.session.activity.list().iter().filter(|t| t.kind == "filmDefects").count(), 1);
        app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 1.25})).unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, std::time::Duration::from_secs(60)));
        assert!(app.session.develop_of(id).unwrap().spots.is_empty());
        assert!(app.ui.toast.is_some());
        assert!(app.session.activity.list().iter().all(|t| t.kind != "filmDefects"), "the row ends with the job");
    }

    /// `wait: true` runs the engine's command in place.
    #[test]
    fn wait_true_runs_in_place() {
        let mut app = app();
        let reply = app.run(ID, json!({"wait": true, "add": false})).unwrap();
        assert!(reply.get("pending").is_none() && reply["added"] == 0, "{reply}");
        assert!(!app.tasks.is_running(LABEL));
    }
}
