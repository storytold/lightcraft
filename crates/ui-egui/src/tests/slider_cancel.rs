//! A slider drag keeps the engine interaction it began: an abandoned drag cancels that one, and one another
//! client (an automation command) began in the middle of the drag is that client's to finish.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::InteractionOwner;
use crate::widgets::SliderOut;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// The demo library with its first photo selected: the drags below only need a photo to edit.
fn panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

/// One step of an Exposure slider drag, as the framework reports it to the panel.
fn drag(h: &mut Headless, out: SliderOut) {
    let spec = lightcraft_develop::controls::find("light.exposure").expect("the Exposure control");
    crate::panels::edit::apply_slider_out(&mut h.app, spec, out, |app, v| app.run("develop.set", json!({"control": "light.exposure", "value": v})));
}

fn value(h: &Headless, control: &str) -> f64 {
    let photo = h.app.session.active().expect("an active photo");
    let spec = lightcraft_develop::controls::find(control).expect("a known control");
    lightcraft_develop::controls::get(&h.app.session.develop_of(photo).unwrap_or_default(), control).unwrap_or(spec.default)
}

fn settings(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let photo = h.app.session.active().expect("an active photo");
    (*h.app.session.develop_of(photo).unwrap_or_default()).clone()
}

/// Begin a drag on Exposure and move it, as a pointer drag does.
fn drag_to_15(h: &mut Headless) {
    drag(h, SliderOut { drag_started: true, ..Default::default() });
    drag(h, SliderOut { value: Some(1.5), ..Default::default() });
    assert!(h.app.session.interaction.as_ref().is_some_and(|i| i.label == "Exposure"), "the drag owns an interaction");
    assert!(h.app.ui.dragging_interaction.is_some(), "and the slider knows it began it");
}

/// A drag that ends the way a drag can — abandoned, or released — cancels or commits the interaction it began:
/// the settings are the ones from before it, or its own value, in one undo step.
#[test]
fn a_drag_ends_the_interaction_it_began() {
    for abandoned in [true, false] {
        let mut h = panel();
        let before = settings(&h);
        let undo = h.app.session.undo.len();
        drag_to_15(&mut h);
        let out =
            if abandoned { SliderOut { cancelled: true, ..Default::default() } } else { SliderOut { drag_stopped: true, ..Default::default() } };
        drag(&mut h, out);
        assert!(h.app.session.interaction.is_none(), "abandoned={abandoned}: the drag's interaction is closed");
        assert!(
            h.app.ui.dragging_control.is_none() && h.app.ui.dragging_interaction.is_none(),
            "abandoned={abandoned}: and the slider lets go of it"
        );
        if abandoned {
            assert_eq!(settings(&h), before, "an abandoned drag restores the settings from before it");
            assert_eq!(h.app.session.undo.len(), undo, "and records no undo step");
        } else {
            assert_eq!(value(&h, "light.exposure"), 1.5, "a released drag lands where it stopped");
            assert_eq!(h.app.session.undo.len() - undo, 1, "as one undo step");
        }
    }
}

/// An automation client can begin its own interaction in the middle of a drag (`develop.beginInteraction` ends the
/// drag's). The drag has no claim on that one: its cancel leaves the client's settings and live interaction as they
/// are, and its release does not commit the client's edit for it.
#[test]
fn a_drag_leaves_the_interaction_another_client_began() {
    for ending in ["cancel", "release", "hidden"] {
        let mut h = panel();
        drag(&mut h, SliderOut { drag_started: true, ..Default::default() });
        let old = h.app.session.interaction.clone().expect("the drag's interaction");
        // With no intervening edit, the photo, label and original settings are shared.
        h.app.run("develop.beginInteraction", json!({"label": "Exposure"})).expect("the client's interaction");
        let replacement = h.app.session.interaction.clone().expect("the replacement");
        assert_ne!(old.serial, replacement.serial);
        assert_eq!(old.photo, replacement.photo);
        assert_eq!(old.label, replacement.label);
        assert!(std::sync::Arc::ptr_eq(&old.original, &replacement.original));
        h.app.run("develop.set", json!({"control": "light.contrast", "value": 25.0})).expect("the client's edit");
        let undo = h.app.session.undo.len();
        let before = settings(&h);
        drag(&mut h, SliderOut { value: Some(1.5), ..Default::default() });
        assert_eq!(settings(&h), before, "{ending}: an old update cannot edit the replacement");
        match ending {
            "cancel" => drag(&mut h, SliderOut { cancelled: true, ..Default::default() }),
            "release" => drag(&mut h, SliderOut { value: Some(2.0), drag_stopped: true, ..Default::default() }),
            _ => crate::panels::edit::end_hidden_drag(&mut h.app, "light.exposure"),
        }
        assert_eq!(settings(&h), before, "{ending}: the client's settings stand");
        assert_eq!(h.app.session.interaction_serial(), Some(replacement.serial), "{ending}: the client's interaction stays open");
        assert_eq!(h.app.session.undo.len(), undo, "{ending}: and nothing was committed");
        assert!(h.app.ui.dragging_control.is_none() && h.app.ui.dragging_interaction.is_none(), "{ending}: the slider lets go of it");
        // the client's own commit still works, and still is the one undo step
        h.app.run("develop.endInteraction", json!({})).expect("the client's commit");
        assert!(h.app.session.interaction.is_none());
        assert_eq!(h.app.session.undo.len() - undo, 1);
        assert_eq!(value(&h, "light.contrast"), 25.0);
    }
}

#[test]
fn a_rejected_begin_does_not_own_a_live_interaction() {
    let mut h = panel();
    h.app.run("develop.beginInteraction", json!({"label": "Client edit"})).expect("the client's interaction");
    let serial = h.app.session.interaction_serial().expect("the client's serial");
    let before = settings(&h);
    let undo = h.app.session.undo.len();
    let mut spec = *lightcraft_develop::controls::find("light.exposure").expect("the Exposure control");
    // The engine rejects this reserved history label before touching the existing interaction.
    spec.label = lightcraft_catalog::IMPORT_STEP;
    let began = crate::panels::edit::apply_slider_out(
        &mut h.app,
        &spec,
        SliderOut { drag_started: true, value: Some(1.5), ..Default::default() },
        |app, v| app.run("develop.set", json!({"control": spec.id, "value": v})),
    );
    assert!(!began && h.app.ui.dragging_interaction.is_none() && h.app.ui.dragging_control.is_none());
    drag(&mut h, SliderOut { value: Some(2.0), ..Default::default() });
    drag(&mut h, SliderOut { value: Some(2.5), drag_stopped: true, ..Default::default() });
    drag(&mut h, SliderOut { cancelled: true, ..Default::default() });
    crate::panels::edit::end_hidden_drag(&mut h.app, spec.id);
    assert_eq!(settings(&h), before);
    assert_eq!(h.app.session.interaction_serial(), Some(serial));
    assert_eq!(h.app.session.undo.len(), undo);
}

/// A begin can fail after it installed its interaction: it first commits the interaction that was open, and the save
/// of that commit fails (`NotSaved`). The new interaction is the drag's all the same: its values land and its release
/// ends it, so no interaction is left open that nothing owns.
#[test]
fn a_begin_that_errs_after_installing_its_interaction_still_owns_it() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source, fault};
    use lightcraft_engine::Session;

    for ending in ["release", "cancel", "one-shot"] {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().canonicalize().unwrap().join("library");
        fault::write_on_caller(&library_dir, true);
        let mut session = Session::new();
        session.open_library(&library_dir, false).unwrap();
        let photo = Photo::new(PhotoId(1), Source::File { path: "photo.jpg".into() }, "photo.jpg", "JPEG", 100, 80, "2026-10-12");
        session.commit("Import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.persist().unwrap();
        let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
        app.run("library.select", json!({"ids": [1]})).expect("select the photo");
        // an interaction left open with an edit in it: beginning another commits it, which queues a log entry
        app.run("develop.beginInteraction", json!({"label": "Client edit"})).expect("the client's interaction");
        app.run("develop.set", json!({"control": "light.contrast", "value": 25.0})).expect("the client's edit");
        let client = app.session.interaction_serial().expect("the client's serial");
        let spec = lightcraft_develop::controls::find("light.exposure").expect("the Exposure control");
        let mut set = |app: &mut LightcraftApp, v: f64| app.run("develop.set", json!({"control": "light.exposure", "value": v}));
        let one_shot = ending == "one-shot";
        fault::install(&library_dir, std::sync::Arc::new(|_| Err(std::io::Error::other("disk full"))));
        let began = crate::panels::edit::apply_slider_out(
            &mut app,
            spec,
            SliderOut { drag_started: true, drag_stopped: one_shot, value: one_shot.then_some(1.5), ..Default::default() },
            &mut set,
        );
        fault::remove(&library_dir);
        fault::write_on_caller(&library_dir, false);
        assert_ne!(app.session.interaction_serial(), Some(client), "{ending}: the begin replaced the client's interaction");
        if ending == "one-shot" {
            assert!(!began, "{ending}: a typed value is not a live drag");
            assert_eq!(value_in(&app, "light.exposure"), 1.5, "{ending}: the typed value is applied");
        } else {
            assert!(began, "{ending}: the drag is live");
            assert!(app.ui.dragging_interaction.is_some() && app.ui.dragging_control.as_deref() == Some("light.exposure"), "{ending}");
            crate::panels::edit::apply_slider_out(&mut app, spec, SliderOut { value: Some(1.5), ..Default::default() }, &mut set);
            assert_eq!(value_in(&app, "light.exposure"), 1.5, "{ending}: the drag's values are applied");
            let out = if ending == "cancel" {
                SliderOut { cancelled: true, ..Default::default() }
            } else {
                SliderOut { drag_stopped: true, ..Default::default() }
            };
            crate::panels::edit::apply_slider_out(&mut app, spec, out, &mut set);
            let expected = if ending == "cancel" { 0.0 } else { 1.5 };
            assert_eq!(value_in(&app, "light.exposure"), expected, "{ending}");
        }
        assert!(app.session.interaction.is_none(), "{ending}: no interaction is left open without an owner");
        assert!(app.ui.dragging_control.is_none() && app.ui.dragging_interaction.is_none(), "{ending}: and the slider lets go");
    }
}

fn value_in(app: &LightcraftApp, control: &str) -> f64 {
    let photo = app.session.active().expect("an active photo");
    let spec = lightcraft_develop::controls::find(control).expect("a known control");
    lightcraft_develop::controls::get(&app.session.develop_of(photo).unwrap_or_default(), control).unwrap_or(spec.default)
}

#[test]
fn an_old_release_does_not_clear_another_widgets_marker() {
    for old_drag in [false, true] {
        let mut h = panel();
        if old_drag {
            drag(&mut h, SliderOut { drag_started: true, ..Default::default() });
        }
        h.app.run("develop.beginInteraction", json!({"label": "Other widget"})).expect("the other widget's interaction");
        let serial = h.app.session.interaction_serial();
        // A direct adapter can display the same control without having started a shared drag.
        let foreign = if old_drag { "light.contrast" } else { "light.exposure" };
        h.app.ui.dragging_control = Some(foreign.into());
        drag(&mut h, SliderOut { drag_stopped: true, ..Default::default() });
        assert_eq!(h.app.session.interaction_serial(), serial);
        assert_eq!(h.app.ui.dragging_control.as_deref(), Some(foreign));
        assert!(h.app.ui.dragging_interaction.is_none());
    }
}

#[test]
fn a_one_shot_slider_edit_commits_once() {
    let mut h = panel();
    let before = settings(&h);
    let undo = h.app.session.undo.len();
    drag(&mut h, SliderOut { value: Some(2.0), drag_started: true, drag_stopped: true, ..Default::default() });
    assert_eq!(value(&h, "light.exposure"), 2.0);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert!(h.app.session.interaction.is_none() && h.app.ui.dragging_interaction.is_none() && h.app.ui.dragging_control.is_none());
    h.app.session.undo_step().expect("undo the one-shot edit");
    assert_eq!(settings(&h), before);
}

/// The owner identifies one engine interaction, not a control: the interaction a drag began is its own until another
/// begins, and no two interactions share an owner.
#[test]
fn an_owner_names_one_interaction() {
    let mut h = panel();
    drag_to_15(&mut h);
    let owner = h.app.ui.dragging_interaction.as_ref().expect("the drag's owner").owner.clone();
    let live = h.app.session.interaction.clone().expect("the drag's interaction");
    assert!(owner.owns(&live) && owner.is_live(&h.app.session));
    // another client's interaction is not the owner's, though it edits the same photo
    h.app.run("develop.beginInteraction", json!({"label": "Exposure"})).expect("another interaction");
    let other = h.app.session.interaction.clone().expect("the other interaction");
    assert!(!owner.owns(&other), "a later interaction with the same label and photo is another one");
    assert!(!owner.is_live(&h.app.session));
    assert!(InteractionOwner::of(&other).owns(&other));
}

/// A row hidden mid-drag ends the interaction its drag began, and no other: not one another client began over it
/// before any edit (same label, photo and settings), nor one begun after the drag's own begin failed.
#[test]
fn a_hidden_row_ends_only_its_own_interaction() {
    for case in ["own", "replaced", "begin failed"] {
        let mut h = panel();
        let mut spec = *lightcraft_develop::controls::find("effects.glow.direction").expect("the Glow Direction control");
        if case == "begin failed" {
            spec.label = lightcraft_catalog::IMPORT_STEP;
        }
        let began = crate::panels::edit::apply_slider_out(&mut h.app, &spec, SliderOut { drag_started: true, ..Default::default() }, |app, v| {
            app.run("develop.set", json!({"control": spec.id, "value": v}))
        });
        assert_eq!(began, case != "begin failed", "{case}: the slider owns only an interaction it began");
        let serial = h.app.session.interaction_serial();
        if case != "own" {
            h.app.run("develop.beginInteraction", json!({"label": "Direction"})).expect("the client's interaction");
            assert_ne!(h.app.session.interaction_serial(), serial);
        }
        let expected = if case == "own" { None } else { h.app.session.interaction_serial() };
        crate::panels::edit::end_hidden_drag(&mut h.app, spec.id);
        assert_eq!(h.app.session.interaction_serial(), expected, "{case}: only the drag's own interaction ends");
        assert!(h.app.ui.dragging_control.is_none() && h.app.ui.dragging_interaction.is_none(), "{case}: the slider lets go");
    }
}
