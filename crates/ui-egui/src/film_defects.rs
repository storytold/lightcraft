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
pub(crate) const RUNNING: &str = "Find Film Defects is already running";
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
    let wait = p.get("wait").and_then(Value::as_bool) == Some(true);
    let report = p.get("add").and_then(Value::as_bool) == Some(false);
    if wait || report {
        if app.tasks.is_running(LABEL) {
            return Some(Err(crate::i18n::tr(RUNNING).to_string()));
        }
        // a report changes nothing, so it is allowed during an adjustment; a search that adds would hold the window for
        // its whole run and then be refused
        if !report && app.session.active().is_some_and(|id| being_adjusted(app, id)) {
            return Some(Err(crate::i18n::tr(ADJUSTING).to_string()));
        }
        return None;
    }
    if !SUPPORTED {
        return Some(Err(crate::i18n::tr(UNSUPPORTED_IN_BROWSER).to_string()));
    }
    Some(start(app, p))
}

/// The engine's check of a named `interaction` (`Session::dispatch`): it must be the live one.
fn check_interaction(app: &LightcraftApp, p: &Value) -> Result<(), String> {
    app.session.check_interaction_param(ID, p).map_err(|e| e.to_string())
}

const ADJUSTING: &str = "Find Film Defects was not applied because the photo is being adjusted; try again";

/// Whether an interaction (a slider drag, say) is open on photo `id`.
fn being_adjusted(app: &LightcraftApp, id: lightcraft_catalog::PhotoId) -> bool {
    app.session.interaction.as_ref().is_some_and(|i| i.photo == id)
}

fn start(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.tasks.is_running(LABEL) {
        return Err(crate::i18n::tr(RUNNING).to_string());
    }
    check_interaction(app, p)?;
    let plan = engine::plan(&mut app.session, p, ID).map_err(|e| e.to_string())?;
    // (refused before the search: whether the adjustment is over when it ends depends on how long it takes)
    if being_adjusted(app, plan.id) {
        return Err(crate::i18n::tr(ADJUSTING).to_string());
    }
    let scope = p.get("interaction").cloned().unwrap_or_default();
    let read = read_from(app, &plan);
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
            // the call belongs to the interaction it named, on any photo: it adds nothing once that one is over
            let found = found.and_then(|found| check_interaction(app, &json!({"interaction": scope})).map(|()| found));
            let result = found.and_then(|found| apply(app, &plan, &read, found));
            finish(app, ctx, plan.id, plan.library, result);
        },
    )?;
    Ok(json!({"pending": true}))
}

/// Tells how a search ended, in a toast and in the status text (`ui.inspect` reads that: the command itself answered only
/// `pending`). What went wrong or is left to heal stays long enough to read. When another photo is shown by now, the message
/// names the searched one, unless the library (`library`, its generation when the search began) is not the open one: photo
/// ids belong to a catalog, so the id names nothing there.
fn finish(app: &mut LightcraftApp, ctx: &egui::Context, id: lightcraft_catalog::PhotoId, library: u64, result: Result<Outcome, String>) {
    let (message, brief) = match result {
        Ok(outcome) => (outcome.message(), outcome.complete()),
        Err(e) if e == "cancelled" => (crate::i18n::tr("Find Film Defects stopped").to_string(), true),
        Err(e) => {
            log::warn!("{ID}: {e}");
            (if e == engine::SMART_PREVIEW_ONLY { crate::i18n::tr(engine::SMART_PREVIEW_ONLY).to_string() } else { e }, false)
        }
    };
    let elsewhere = app.session.active() != Some(id) && app.session.library_generation() == library;
    let message = match app.session.catalog.photo(id).filter(|_| elsewhere) {
        Some(p) => format!("{}: {message}", p.file_name),
        None => message,
    };
    app.ui.status = message.clone();
    if brief {
        app.toast(ctx, message);
    } else {
        app.toast_error(ctx, message);
    }
}

/// What a finished search did: the spots it added and those past the photo's spot area limit (counts of spots), and what
/// it found and did not heal (counts of film defects).
struct Outcome {
    added: usize,
    over_limit: usize,
    covered: usize,
    unsourced: usize,
    capped: usize,
    truncated: bool,
}

impl Outcome {
    /// Nothing that was found is left to heal.
    fn complete(&self) -> bool {
        self.over_limit == 0 && self.unsourced == 0 && self.capped == 0 && !self.truncated
    }

    /// Everything the user has to know: the spots added, or why none was, and what is left to heal.
    fn message(&self) -> String {
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let mut out = Vec::new();
        if self.added > 0 {
            out.push(crate::i18n::tr_format!("Added {n} healing spot{}", s(self.added), n = self.added));
        }
        if self.over_limit > 0 {
            let n = self.over_limit;
            out.push(crate::i18n::tr_format!("{n} healing spot{} past the spot area limit not added", s(n), n = n));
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

/// What the search read of a photo besides its settings.
#[derive(Clone, Debug, PartialEq)]
struct Read {
    /// Where the file is, its size and its content hash: Reload from Disk updates the last two when the file was replaced.
    file: (lightcraft_catalog::Source, u64, Option<String>),
    /// The lens profile the catalog holds, which places the spots: choosing another one, or a new lens database, changes it
    /// and not the settings. (The file's own correction is in it only when the photo has spots: noted in the catalog, it
    /// can change which of them render and so which findings they cover; it changes nothing else the search read.) The
    /// renders' key for it ([`lightcraft_engine::media::render_lens_key`]).
    lens: u64,
    /// The imported camera profile the scan is decoded with.
    camera_profile: Option<String>,
    deleted: bool,
}

fn read_from(app: &LightcraftApp, plan: &engine::Plan) -> Option<Read> {
    app.session.catalog.photo(plan.id).map(|p| Read {
        file: (p.source.clone(), p.file_size, p.content_hash.clone()),
        lens: lightcraft_engine::media::render_lens_key(p, &plan.settings),
        camera_profile: app.session.media.camera_profile_of(p).map(|(tag, _)| tag),
        deleted: p.deleted,
    })
}

/// Writes the spots unless the library, the photo's settings or anything else the search read of it ([`Read`]) changed
/// meanwhile. Other photos' edits do not matter.
fn apply(app: &mut LightcraftApp, plan: &engine::Plan, read: &Option<Read>, found: engine::Detected) -> Result<Outcome, String> {
    let moved = app.session.develop_of(plan.id).is_none_or(|now| now != plan.settings);
    if app.session.library_generation() != plan.library || read_from(app, plan) != *read || moved {
        return Err(crate::i18n::tr("Find Film Defects was not applied because the photo changed; try again").to_string());
    }
    // (the engine refuses this too, in words for a caller that gave it parameters)
    if !found.spots.is_empty() && being_adjusted(app, plan.id) {
        return Err(crate::i18n::tr(ADJUSTING).to_string());
    }
    let (covered, unsourced, capped, truncated) = (found.duplicates, found.unsourced, found.capped, found.truncated);
    let counts = std::cell::Cell::new((0, 0));
    app.session
        .execute_fn(ID, |s| {
            let r = engine::apply(s, plan, found)?;
            let count = |k: &str| usize::try_from(r[k].as_u64().unwrap_or(0)).unwrap_or(usize::MAX);
            counts.set((count("added"), count("overLimit")));
            Ok(r)
        })
        .map_err(|e| e.to_string())?;
    let (added, over_limit) = counts.get();
    Ok(Outcome { added, over_limit, covered, unsourced, capped, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a test waits for a search to end before it calls the search lost: other tests may keep the machine
    /// busy meanwhile, so the bound only catches a search that never ends.
    const SEARCH_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

    /// Two small scans with dark specks. (The search reads its photo at full size: a demo photo has 24 megapixels, which
    /// take about a minute to make on a small machine.)
    fn app() -> LightcraftApp {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        const SIZE: (usize, usize) = (320, 240);
        let mut s = lightcraft_engine::Session::new();
        s.media.file_loader = Some(Arc::new(|_, _, _| {
            let mut scan = lightcraft_raster::Rgb32f::new(SIZE.0, SIZE.1);
            for (i, px) in scan.data.iter_mut().enumerate() {
                let (x, y) = ((i % SIZE.0) as f32, (i / SIZE.0) as f32);
                let speck = [(75.0f32, 165.0f32), (160.0, 120.0), (240.0, 55.0)].iter().any(|(cx, cy)| (x - cx).hypot(y - cy) < 4.0);
                *px = [if speck { 0.05 } else { 0.3 + 0.001 * y }; 3];
            }
            Ok((scan, Default::default()))
        }));
        s.media.reduced_loader = None;
        for id in [1, 2] {
            let name = format!("scan-{id}.tif");
            let source = Source::File { path: name.clone() };
            let photo = Photo::new(PhotoId(id), source, &name, "TIFF", SIZE.0 as u32, SIZE.1 as u32, "2026-01-01T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.selection = lightcraft_engine::Selection::single(PhotoId(1));
        LightcraftApp::new(s, crate::Services::default())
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
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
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
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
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

    /// A search that names an interaction adds nothing once that one is cancelled, however soon the result is there. On the
    /// photo being adjusted it does not start at all; on another photo it ends with its interaction.
    #[test]
    fn a_search_in_a_cancelled_interaction_adds_nothing() {
        for cancel in [true, false] {
            let mut app = app();
            let id = app.session.active().unwrap();
            let other = app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
            app.session.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
            let search = json!({"interaction": app.session.interaction_serial(), "sensitivity": 100, "pxPerMm": 250});
            assert_eq!(app.run(ID, search.clone()).unwrap_err(), crate::i18n::tr(ADJUSTING));
            assert!(!app.tasks.is_running(LABEL));

            app.session.selection = lightcraft_engine::Selection::single(other);
            app.run(ID, search).unwrap();
            crate::tasks::wait_until_ready(&mut app, LABEL);
            if cancel {
                app.session.execute("develop.cancelInteraction", &json!({})).unwrap();
            }
            let undo = app.session.undo.len();
            let ctx = egui::Context::default();
            assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
            let added = !app.session.develop_of(other).unwrap().spots.is_empty();
            assert_eq!((added, app.session.undo.len() > undo), (!cancel, !cancel), "{}", app.ui.status);
            if cancel {
                assert!(app.ui.status.contains("has ended"), "{}", app.ui.status);
            }
        }
    }

    /// A stop that arrives after the worker finished, before the UI polls, adds nothing.
    #[test]
    fn a_stop_after_the_result_is_ready_adds_nothing() {
        let mut app = app();
        let id = app.session.active().unwrap();
        app.run(ID, json!({"area": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}, "sensitivity": 100, "pxPerMm": 250})).unwrap();
        crate::tasks::wait_until_ready(&mut app, LABEL);
        let row = app.session.activity.list().into_iter().find(|t| t.kind == "filmDefects").unwrap();
        app.session.activity.cancel(row.id).unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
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
        app.run(ID, json!({"area": {"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55}})).unwrap();
        let mut d = (*app.session.develop_of(b).unwrap_or_default()).clone();
        d.light.exposure += 0.5;
        app.session.set_develop(b, d, "Edit").unwrap();
        let ctx = egui::Context::default();
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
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
        let message =
            |added, over_limit, covered, unsourced, capped, truncated| Outcome { added, over_limit, covered, unsourced, capped, truncated }.message();
        let mut seen = std::collections::HashSet::new();
        for added in [0, 41] {
            for over_limit in [0, 85] {
                for covered in [0, 52] {
                    for unsourced in [0, 63] {
                        for capped in [0, 74] {
                            for truncated in [false, true] {
                                let o = Outcome { added, over_limit, covered, unsourced, capped, truncated };
                                let m = o.message();
                                for n in [added, over_limit, unsourced, capped] {
                                    assert!(n == 0 || m.contains(&n.to_string()), "{n} is told: {m}");
                                }
                                let none = message(0, 0, 0, 0, 0, false);
                                assert_eq!(m.contains(&none), [added, over_limit, covered, unsourced, capped] == [0; 5], "{m}");
                                // (spots left out by the limit are left to heal: the message stays up)
                                assert!(over_limit == 0 || !o.complete(), "{m}");
                                // (what is covered is told only when there is nothing else to tell)
                                if covered == 0 || (added, over_limit, unsourced, capped) == (0, 0, 0, 0) {
                                    assert!(seen.insert(m.clone()), "told twice: {m}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// What a search gives that found `spots` dots to heal and `duplicates` covered ones.
    fn detected(spots: usize, duplicates: usize) -> engine::Detected {
        let at = |x: f64, y: f64| lightcraft_geom::Point::new(x, y);
        let spot = |i: usize| engine::Planned { points: vec![at(0.2 + 0.1 * i as f64, 0.5)], size: 0.005, source: at(0.03, 0.0), finding: i };
        engine::Detected {
            spots: (0..spots).map(spot).collect(),
            findings: spots,
            skipped: Default::default(),
            capped: 0,
            duplicates,
            unsourced: 0,
            truncated: false,
        }
    }

    /// The spots of a search are added as one undo step, also when another photo was edited meanwhile.
    #[test]
    fn the_spots_are_added_as_one_undo_step() {
        let mut app = app();
        let id = app.session.active().unwrap();
        let other = app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
        let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
        let read = read_from(&app, &plan);
        let mut d = (*app.session.develop_of(other).unwrap()).clone();
        d.light.exposure += 0.5;
        app.session.set_develop(other, d, "Edit").unwrap();
        let undo = app.session.undo.len();
        assert_eq!(apply(&mut app, &plan, &read, detected(3, 0)).unwrap().added, 3);
        assert_eq!((app.session.develop_of(id).unwrap().spots.len(), app.session.undo.len()), (3, undo + 1));
        app.session.execute("edit.undo", &json!({})).unwrap();
        assert!(app.session.develop_of(id).unwrap().spots.is_empty());
    }

    /// A search whose spots would pass the photo's spot area limit adds none of them and says so: the message does not
    /// claim nothing was found, and stays up as one that leaves something to heal (#2556).
    #[test]
    fn spots_past_the_area_limit_are_told() {
        let mut app = app();
        let id = app.session.active().unwrap();
        let mut d = (*app.session.develop_of(id).unwrap()).clone();
        let big = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.05, 0.05)], size: 0.25, ..Default::default() };
        d.spots = vec![big; 400];
        app.session.set_develop(id, d, "Spots").unwrap();
        let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
        let read = read_from(&app, &plan);
        let (spots, undo) = (app.session.develop_of(id).unwrap().spots.len(), app.session.undo.len());
        let outcome = apply(&mut app, &plan, &read, detected(3, 0)).unwrap();
        assert_eq!((outcome.added, outcome.over_limit), (0, 3));
        assert_eq!((app.session.develop_of(id).unwrap().spots.len(), app.session.undo.len()), (spots, undo));
        let m = outcome.message();
        assert!(m.contains('3') && !m.contains(crate::i18n::tr("No film defects found")) && !outcome.complete(), "{m}");
    }

    /// Everything the search read of the photo besides its settings is checked before the spots are added. The lens profile
    /// places them: another one chosen while corrections are on refuses the result. The file's own correction, which the
    /// catalog can note at any time, does not, unless the photo has spots: their area, which decides which of them render
    /// and so which findings were taken as covered, is measured with it (#2556).
    #[test]
    fn a_result_for_another_lens_or_a_deleted_photo_is_refused() {
        use lightcraft_catalog::Op;
        use lightcraft_develop::{EmbeddedLens, LensSource};
        let lens = |source, center: f64| {
            let warp = lightcraft_develop::EmbeddedWarp { center: lightcraft_geom::Point::new(center, center), ..Default::default() };
            Some(Box::new(EmbeddedLens { source, warp: Some(warp), ..Default::default() }))
        };
        let spot = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.9, 0.9)], size: 0.01, ..Default::default() };
        let refused_with =
            |spots: Vec<lightcraft_develop::Spot>, before: Option<Box<EmbeddedLens>>, change: &dyn Fn(lightcraft_catalog::PhotoId) -> Op| {
                let mut app = app();
                let id = app.session.active().unwrap();
                let mut d = (*app.session.develop_of(id).unwrap()).clone();
                d.optics.lens_profile = true;
                d.spots = spots.clone();
                app.session.set_develop(id, d, "Lens corrections").unwrap();
                app.session.catalog.apply(Op::SetEmbeddedLens { id, lens: before }).unwrap();
                let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
                let read = read_from(&app, &plan);
                app.session.catalog.apply(change(id)).unwrap();
                let r = apply(&mut app, &plan, &read, detected(2, 0));
                assert_eq!(app.session.develop_of(id).unwrap().spots == spots, r.is_err());
                r.is_err()
            };
        let refused = |before, change: &dyn Fn(lightcraft_catalog::PhotoId) -> Op| refused_with(Vec::new(), before, change);
        let chosen = |v: f64| lens(LensSource::Chosen, v);
        assert!(refused(chosen(0.01), &|id| Op::SetEmbeddedLens { id, lens: chosen(0.05) }), "another profile chosen");
        assert!(refused(None, &|id| Op::SetEmbeddedLens { id, lens: lens(LensSource::Database, 0.05) }), "the database's profile looked up");
        assert!(!refused(None, &|id| Op::SetEmbeddedLens { id, lens: lens(LensSource::File, 0.05) }), "the file's own correction noted");
        let noted = |id| Op::SetEmbeddedLens { id, lens: lens(LensSource::File, 0.05) };
        assert!(refused_with(vec![spot.clone()], None, &noted), "the file's own correction noted on a photo with spots");
        assert!(!refused_with(vec![spot], None, &|id| Op::SetDeleted { id, deleted: false, deleted_at: None }), "a photo with spots, unchanged");
        assert!(refused(None, &|id| Op::SetDeleted { id, deleted: true, deleted_at: None }), "deleted");
    }

    /// While the photo is being adjusted the spots are not added, and the message is for the user, not for a caller.
    #[test]
    fn a_result_during_an_adjustment_is_refused_in_plain_words() {
        let mut app = app();
        let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
        let read = read_from(&app, &plan);
        app.session.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        let e = apply(&mut app, &plan, &read, detected(1, 0)).err().unwrap();
        assert!(!e.contains("parameters") && !e.contains(ID), "{e}");
        // (automation reads the same words)
        let ctx = egui::Context::default();
        finish(&mut app, &ctx, plan.id, plan.library, Err(e.clone()));
        assert_eq!((app.ui.status.as_str(), app.ui.toast.as_ref().map(|t| t.0.as_str())), (e.as_str(), Some(e.as_str())));
    }

    /// A search that ends while another photo is shown says which photo it is about.
    #[test]
    fn a_search_that_ends_on_another_photo_names_its_own() {
        let mut app = app();
        let id = app.session.active().unwrap();
        let name = app.session.catalog.photo(id).unwrap().file_name.clone();
        let other = app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
        let ctx = egui::Context::default();
        let library = app.session.library_generation();
        for (shown, named) in [(id, false), (other, true)] {
            app.session.selection = lightcraft_engine::Selection::single(shown);
            for text in ["cancelled", "unreadable"] {
                finish(&mut app, &ctx, id, library, Err(text.to_string()));
                assert_eq!(app.ui.status.contains(&name), named, "{}", app.ui.status);
                // photo ids belong to a catalog: after a library switch the id names no photo of the one that ran
                finish(&mut app, &ctx, id, library + 1, Err(text.to_string()));
                assert!(!app.ui.status.contains(&name) && !app.ui.status.starts_with(':'), "{}", app.ui.status);
            }
        }
    }

    /// A search whose findings all have spots already says so.
    #[test]
    fn a_search_that_finds_only_covered_defects_says_so() {
        let mut app = app();
        let plan = engine::plan(&mut app.session, &json!({}), ID).unwrap();
        let read = read_from(&app, &plan);
        let [none, covered] = [0, 3].map(|n| apply(&mut app, &plan, &read, detected(0, n)).unwrap().message());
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
        assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, SEARCH_WAIT));
        assert!(app.run(ID, json!({"add": false})).is_ok());
    }

    /// `wait: true` is refused up front while the photo is being adjusted, as the search that adds is; a report is not.
    #[test]
    fn wait_true_is_refused_during_an_adjustment_and_a_report_is_not() {
        let mut app = app();
        app.session.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        let area = json!({"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55});
        assert_eq!(app.run(ID, json!({"wait": true, "area": area})).unwrap_err(), crate::i18n::tr(ADJUSTING));
        assert_eq!(app.run(ID, json!({"wait": true, "add": true})).unwrap_err(), crate::i18n::tr(ADJUSTING));
        assert!(app.run(ID, json!({"add": false})).is_ok());
        assert!(app.run(ID, json!({"wait": true, "add": false, "area": area})).is_ok());
    }

    /// `wait: true` runs the engine's command in place.
    #[test]
    fn wait_true_runs_in_place() {
        let mut app = app();
        let reply = app.run(ID, json!({"wait": true, "area": {"x0": 0.45, "y0": 0.45, "x1": 0.55, "y1": 0.55}})).unwrap();
        assert!(reply.get("pending").is_none() && reply["added"].is_u64() && reply["spots"].is_array(), "{reply}");
        assert!(!app.tasks.is_running(LABEL));
    }
}
