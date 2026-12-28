//! The file size at the top of the Export dialog.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);

fn dialog() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h
}

fn bytes(h: &mut Headless) -> u64 {
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some()), "no size");
    h.app.export_size.shown().unwrap().as_ref().unwrap().bytes
}

fn set(h: &mut Headless, change: impl FnOnce(&mut lightcraft_engine::export::ExportOptions)) {
    let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog else { panic!("the dialog closed") };
    change(opts);
    h.step();
}

/// The size follows the settings that change it: the old one goes at once, so it is never shown for other settings, and
/// the file's name and place leave it alone.
#[test]
fn the_size_follows_the_settings_that_change_it() {
    let mut h = dialog();
    let first = bytes(&mut h);
    assert!(crate::control::widget_rect(&h.app, "label:exportFileSize").is_some());
    set(&mut h, |o| o.naming = "{name}-web".into());
    assert!(h.app.export_size.shown().is_some(), "a name doesn't change the size");
    set(&mut h, |o| o.quality = 20);
    assert!(h.app.export_size.shown().is_none(), "the size of the old quality is gone");
    assert!(bytes(&mut h) < first);
}

/// An estimate there was no memory for is tried again, and its size takes the place of the refusal.
#[test]
fn a_retry_replaces_the_refusal_with_a_size() {
    let mut h = dialog();
    let first = bytes(&mut h);
    h.app.export_size.refuse();
    h.step();
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_ok)), "the refusal stays");
    assert_eq!(bytes(&mut h), first);
}

/// Closing the dialog drops the estimate with its render, in the full-screen preview too.
#[test]
fn closing_the_dialog_drops_the_estimate() {
    for full_screen in [false, true] {
        let mut h = dialog();
        bytes(&mut h);
        if full_screen {
            h.app.run("view.fullScreenPreview", json!({})).unwrap();
        }
        h.app.ui.dialog = None;
        h.step();
        h.step();
        assert!(h.app.export_size.shown().is_none(), "full screen: {full_screen}");
    }
}

/// A batch is projected from its first photo, so sorting the grid while the dialog is open starts over.
#[test]
fn sorting_the_grid_starts_a_batch_over() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(T);
    h.app.run("library.sort", json!({"key": "fileName", "ascending": true})).unwrap();
    let ids: Vec<u64> = h.app.session.visible().iter().take(3).map(|id| id.0).collect();
    h.app.run("library.select", json!({"ids": ids})).unwrap();
    h.app.run("dialog.export", json!({})).unwrap();
    bytes(&mut h);
    h.app.run("library.sort", json!({"key": "fileName", "ascending": false})).unwrap();
    h.step();
    assert!(h.app.export_size.shown().is_none(), "the size projected from the old first photo is gone");
    bytes(&mut h);
}
