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
                Ok(outcome) => outcome.message(),
                Err(e) if e == "cancelled" => crate::i18n::tr("Find Film Defects stopped").to_string(),
                Err(e) => e,
            };
            app.toast(ctx, message);
        },
    )?;
    Ok(json!({"pending": true}))
}

/// What a finished search did: the spots it added, and what it found and did not heal (counts of film defects).
struct Outcome {
    added: usize,
    covered: usize,
    unsourced: usize,
    capped: usize,
    truncated: bool,
}

impl Outcome {
    /// Everything the user has to know: the spots added, or why none was, and what is left to heal.
    fn message(&self) -> String {
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let mut out = Vec::new();
        if self.added > 0 {
            out.push(crate::i18n::tr_format!("Added {n} healing spot{}", s(self.added), n = self.added));
        }
        if self.unsourced > 0 {
            out.push(crate::i18n::tr_format!("No clean place to heal from near {n} film defect{}", s(self.unsourced), n = self.unsourced));
        }
        if self.capped > 0 {
            out.push(crate::i18n::tr_format!("{n} more film defect{} than one search heals: search again", s(self.capped), n = self.capped));
        }
        if out.is_empty() {
            let none = if self.covered > 0 { "All detected film defects are already covered" } else { "No film defects found" };
            out.push(crate::i18n::tr(none).to_string());
        }
        if self.truncated {
            out.push(crate::i18n::tr("The scan has too many marks for one search: search a smaller crop").to_string());
        }
        out.join(". ")
    }
}

/// Where a photo's file is, its size and its content hash: Reload from Disk updates the last two when
/// the file was replaced.
type PhotoFile = (lightcraft_catalog::Source, u64, Option<String>);

fn photo_file(app: &LightcraftApp, plan: &engine::Plan) -> Option<PhotoFile> {
    app.session.catalog.photo(plan.id).map(|p| (p.source.clone(), p.file_size, p.content_hash.clone()))
}

/// Writes the spots unless the library, the photo's settings or the photo's file changed meanwhile.
/// Other photos' edits do not matter.
fn apply(app: &mut LightcraftApp, plan: &engine::Plan, file: &Option<PhotoFile>, found: engine::Detected) -> Result<Outcome, String> {
    let moved = app.session.develop_of(plan.id).is_none_or(|now| now != plan.settings);
    if app.session.library_generation() != plan.library || photo_file(app, plan) != *file || moved {
        return Err(crate::i18n::tr("Find Film Defects was not applied because the photo changed; try again").to_string());
    }
    let (covered, unsourced, capped, truncated) = (found.duplicates, found.unsourced, found.capped, found.truncated);
    let added = std::cell::Cell::new(0);
    app.session
        .execute_fn(ID, |s| {
            let r = engine::apply(s, plan, found)?;
            added.set(r["added"].as_u64().unwrap_or(0) as usize);
            Ok(r)
        })
        .map_err(|e| e.to_string())?;
    Ok(Outcome { added: added.get(), covered, unsourced, capped, truncated })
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

    /// The message tells every way a search can end apart, and leaves out nothing that is still to heal.
    #[test]
    fn the_message_tells_every_outcome_apart() {
        let message = |added, covered, unsourced, capped, truncated| Outcome { added, covered, unsourced, capped, truncated }.message();
        let mut seen = std::collections::HashSet::new();
        for added in [0, 41] {
            for covered in [0, 52] {
                for unsourced in [0, 63] {
                    for capped in [0, 74] {
                        for truncated in [false, true] {
                            let m = message(added, covered, unsourced, capped, truncated);
                            for n in [added, unsourced, capped] {
                                assert!(n == 0 || m.contains(&n.to_string()), "{n} is told: {m}");
                            }
                            let none = message(0, 0, 0, 0, false);
                            assert_eq!(m.contains(&none), [added, covered, unsourced, capped] == [0; 4], "{m}");
                            // (what is covered is told only when there is nothing else to tell)
                            if covered == 0 || (added, unsourced, capped) == (0, 0, 0) {
                                assert!(seen.insert(m.clone()), "told twice: {m}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A search whose findings all have spots already says so.
    #[test]
    fn a_search_that_finds_only_covered_defects_says_so() {
        let mut app = app();
        let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
        let file = photo_file(&app, &plan);
        let found = |duplicates| engine::Detected {
            spots: Vec::new(),
            findings: 0,
            skipped: Default::default(),
            capped: 0,
            duplicates,
            unsourced: 0,
            truncated: false,
        };
        let [none, covered] = [0, 3].map(|n| apply(&mut app, &plan, &file, found(n)).unwrap().message());
        assert_eq!(none, crate::i18n::tr("No film defects found"));
        assert_ne!(covered, none);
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
