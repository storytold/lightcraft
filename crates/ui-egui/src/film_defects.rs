//! Find Film Defects from the Remove panel: the scan is read and searched off the UI thread
//! (`docs/background-tasks.md`), and the spots are added as one undo step when it ends.
use crate::LightcraftApp;
use lightcraft_engine::cmd::film_defects as engine;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) const LABEL: &str = "Finding film defects";
const ID: &str = "spot.findFilmDefects";
const RUNNING: &str = "Find Film Defects is already running";
/// Why the browser build does not search in the background: it has no worker for it, so the search would hold the
/// page until it ends, with no progress and no way to stop it.
pub(crate) const UNSUPPORTED_IN_BROWSER: &str = "Find Film Defects needs the desktop app.";
/// Whether this build can search in the background.
pub(crate) const SUPPORTED: bool = cfg!(not(target_arch = "wasm32"));

/// `spot.findFilmDefects` from the app: start reading and searching → `{pending: true}`. `None`
/// hands the command to the engine, which runs it in place: `wait: true`, and `add: false` (a report
/// of the findings has nothing to apply later, so it answers with them). Both are refused while a search
/// runs: they would hold the UI thread and read the same scan a second time. The browser build refuses the background
/// search ([`UNSUPPORTED_IN_BROWSER`]).
pub(crate) fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) || p.get("add").and_then(Value::as_bool) == Some(false) {
        return app.tasks.is_running(LABEL).then(|| Err(crate::i18n::tr(RUNNING).to_string()));
    }
    if !SUPPORTED {
        return Some(Err(crate::i18n::tr(UNSUPPORTED_IN_BROWSER).to_string()));
    }
    Some(start(app, p))
}

/// The engine's check of a named `interaction` (`Session::dispatch`): it must be the live one.
fn check_interaction(app: &LightcraftApp, p: &Value) -> Result<(), String> {
    let Some(v) = p.get("interaction").filter(|v| !v.is_null()) else { return Ok(()) };
    let serial = v.as_u64().ok_or("`interaction` must be a non-negative integer")?;
    match app.session.interaction_serial() {
        Some(current) if current == serial => Ok(()),
        Some(current) if serial != 0 => Err(format!("interaction {serial} was replaced by interaction {current}")),
        _ => Err(format!("unknown interaction {serial}")),
    }
}

fn start(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.tasks.is_running(LABEL) {
        return Err(crate::i18n::tr(RUNNING).to_string());
    }
    check_interaction(app, p)?;
    let plan = engine::plan(&mut app.session, p, ID).map_err(|e| e.to_string())?;
    let file = photo_file(app, &plan);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopped = cancel.clone();
    crate::tasks::spawn_tracked(
        app,
        LABEL,
        "filmDefects",
        cancel,
        move |task| {
            let found = engine::run(&plan, &flag, &|done, total| task.progress(done as u64, total as u64));
            (plan, found)
        },
        move |app, ctx, (plan, found)| {
            // a stop that came after the worker finished still stops the apply
            let found = if stopped.load(Ordering::Relaxed) { Err("cancelled".to_string()) } else { found };
            let message = match found.and_then(|found| apply(app, &plan, &file, found)) {
                Ok((added, unsourced)) => outcome(added, unsourced),
                Err(e) if e == "cancelled" => crate::i18n::tr("Find Film Defects stopped").to_string(),
                Err(e) => e,
            };
            app.toast(ctx, message);
        },
    )?;
    Ok(json!({"pending": true}))
}

/// What a finished search says: how many spots it added (a long scratch takes several), or why none.
fn outcome(added: usize, unsourced: usize) -> String {
    match (added, unsourced) {
        (0, 0) => crate::i18n::tr("No film defects found").to_string(),
        (0, _) => crate::i18n::tr("Film defects were found, but none has a clean place near it to heal from").to_string(),
        (n, _) => crate::i18n::tr_format!("Added {n} healing spot{}", if n == 1 { "" } else { "s" }, n = n),
    }
}

/// Where a photo's file is, its size and its content hash: Reload from Disk updates the last two when
/// the file was replaced.
type PhotoFile = (lightcraft_catalog::Source, u64, Option<String>);

fn photo_file(app: &LightcraftApp, plan: &engine::Plan) -> Option<PhotoFile> {
    app.session.catalog.photo(plan.id).map(|p| (p.source.clone(), p.file_size, p.content_hash.clone()))
}

/// Writes the spots unless the library, the photo's settings or the photo's file changed meanwhile.
/// Other photos' edits do not matter. Returns how many spots were added, and how many had no clean place to heal from.
fn apply(app: &mut LightcraftApp, plan: &engine::Plan, file: &Option<PhotoFile>, found: engine::Detected) -> Result<(usize, usize), String> {
    let moved = app.session.develop_of(plan.id).is_none_or(|now| now != plan.settings);
    if app.session.library_generation() != plan.library || photo_file(app, plan) != *file || moved {
        return Err(crate::i18n::tr("Find Film Defects was not applied because the photo changed; try again").to_string());
    }
    let unsourced = found.unsourced;
    let added = std::cell::Cell::new(0);
    app.session
        .execute_fn(ID, |s| {
            let r = engine::apply(s, plan, found)?;
            added.set(r["added"].as_u64().unwrap_or(0) as usize);
            Ok(r)
        })
        .map_err(|e| e.to_string())?;
    Ok((added.get(), unsourced))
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

    /// A photo whose file was replaced and reloaded meanwhile does not take what the old pixels gave.
    #[test]
    fn a_photo_reloaded_meanwhile_takes_nothing() {
        let mut app = app();
        let id = app.session.active().unwrap();
        app.run(ID, json!({"area": {"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55}})).unwrap();
        let p = app.session.catalog.photo(id).unwrap().clone();
        let reloaded = lightcraft_catalog::Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: Some("replaced".into()),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        };
        app.session.catalog.apply(reloaded).unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, std::time::Duration::from_secs(60)));
        let refused = crate::i18n::tr("Find Film Defects was not applied because the photo changed; try again");
        assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(refused));
        assert!(app.session.develop_of(id).unwrap().spots.is_empty());
    }

    /// A named `interaction` is checked as the engine route checks it: an unknown one starts nothing.
    #[test]
    fn an_unknown_interaction_starts_nothing() {
        let mut app = app();
        for bad in [json!(0), json!(7), json!("x")] {
            let err = app.run(ID, json!({"interaction": bad})).unwrap_err();
            assert!(err.contains("interaction"), "{err}");
            assert!(!app.tasks.is_running(LABEL));
            assert!(app.session.activity.list().iter().all(|t| t.kind != "filmDefects"));
        }
    }

    /// A stop that arrives after the worker finished, before the UI polls, adds nothing.
    #[test]
    fn a_stop_after_the_result_is_ready_adds_nothing() {
        let mut app = app();
        let id = app.session.active().unwrap();
        app.run(ID, json!({"area": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}, "sensitivity": 100})).unwrap();
        crate::tasks::wait_until_ready(&mut app, LABEL);
        let row = app.session.activity.list().into_iter().find(|t| t.kind == "filmDefects").unwrap();
        app.session.activity.cancel(row.id).unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, std::time::Duration::from_secs(60)));
        assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(crate::i18n::tr("Find Film Defects stopped")));
        assert!(app.session.develop_of(id).unwrap().spots.is_empty());
        assert!(app.session.activity.list().iter().all(|t| t.kind != "filmDefects"));
    }

    /// Editing another photo meanwhile does not discard the result.
    #[test]
    fn an_edit_of_another_photo_meanwhile_keeps_the_result() {
        let mut app = app();
        let a = app.session.active().unwrap();
        let b = app.session.catalog.photos().map(|p| p.id).find(|id| *id != a).unwrap();
        app.run(ID, json!({})).unwrap();
        let mut d = (*app.session.develop_of(b).unwrap_or_default()).clone();
        d.light.exposure += 0.5;
        app.session.set_develop(b, d, "Edit").unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, std::time::Duration::from_secs(60)));
        let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap();
        assert!(!toast.contains("not applied"), "{toast}");
    }

    /// A report-only call answers in place with the findings and starts no task.
    #[test]
    fn add_false_answers_in_place() {
        let mut app = app();
        let reply = app.run(ID, json!({"add": false})).unwrap();
        assert!(reply.get("pending").is_none() && reply["added"] == 0 && reply["spots"].is_array(), "{reply}");
        assert!(!app.tasks.is_running(LABEL));
    }

    /// Defects that could not be healed are not reported as none found.
    #[test]
    fn defects_without_a_source_are_not_reported_as_none_found() {
        let (none, unhealed, some) = (outcome(0, 0), outcome(0, 3), outcome(2, 3));
        assert!(unhealed != none && unhealed != some && some.contains('2'), "{none} / {unhealed} / {some}");
    }

    /// A run in place is refused while a search runs in the background.
    #[test]
    fn a_run_in_place_is_refused_during_a_search() {
        let mut app = app();
        app.run(ID, json!({"area": {"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55}})).unwrap();
        for p in [json!({"wait": true}), json!({"add": false})] {
            assert_eq!(app.run(ID, p).unwrap_err(), RUNNING);
        }
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, std::time::Duration::from_secs(60)));
        assert!(app.run(ID, json!({"add": false})).is_ok());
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
