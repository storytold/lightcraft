//! A Constrain Crop shortcut announces the new setting even when the Geometry panel is closed.

use std::time::Duration;

use egui::accesskit::{Live, NodeId, TreeUpdate};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn tree(h: &Headless) -> &TreeUpdate {
    h.view.accesskit.as_ref().expect("AccessKit is on")
}

fn live(h: &Headless, text: &str) -> Option<NodeId> {
    tree(h).nodes.iter().find(|(_, n)| n.live() == Some(Live::Polite) && n.value() == Some(text)).map(|(id, _)| *id)
}

fn constrained(h: &Headless) -> bool {
    let session = &h.app.session;
    session.develop_of(session.active().unwrap()).unwrap().geometry.constrain_crop
}

#[test]
fn the_constrain_crop_shortcut_announces_its_new_state() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();
    assert!(crate::shortcuts::find_bindable("geometry.constrainCrop").is_some());
    h.app.run("app.setShortcut", json!({"id": "geometry.constrainCrop", "shortcut": "Alt+Shift+K"})).unwrap();
    let r = h.request("ui.set", json!({"view": "detail", "right": "none"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(!constrained(&h));
    let focus = tree(&h).focus;

    let mut previous = None;
    for (enabled, message) in [(true, "Constrain Crop On"), (false, "Constrain Crop Off")] {
        let r = h.request("ui.key", json!({"key": "K", "alt": true, "shift": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!(constrained(&h), enabled);
        let node = live(&h, message).expect("the shortcut announces the new setting");
        assert_ne!(Some(node), previous, "each toast gets its own live node");
        previous = Some(node);
        h.step();
        assert_eq!(live(&h, message), Some(node), "a repaint keeps the same live node");
        assert_eq!(tree(&h).focus, focus, "the toast does not take focus");
    }
    h.app.session.execute("edit.undo", &json!({})).unwrap();
    assert!(constrained(&h), "each press is one undo step");
    h.settle(T);
}

#[test]
fn the_same_toast_shown_again_is_read_out_again() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let ctx = h.view.ctx.clone();
    h.app.toast(&ctx, "Nothing to paint");
    h.step();
    h.step();
    let first = live(&h, "Nothing to paint").expect("the toast is a live node");
    h.app.toast(&ctx, "Nothing to paint");
    h.step();
    h.step();
    let again = live(&h, "Nothing to paint").expect("the toast is still read out");
    assert_ne!(again, first, "the same text shown again is a new node, so screen readers announce it again");
}

/// Auto Import tags its undo steps with an invisible marker while it runs; the Undo and Redo keys still say plain "Undo"
/// and "Redo" for such a step, not an error with its label.
#[test]
fn undo_and_redo_keys_on_an_auto_import_step_give_the_plain_toast() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let id = h.app.session.execute("album.create", &json!({"name": "A"})).unwrap()["id"].as_u64().unwrap();
    h.app.session.execute("album.delete", &json!({"ids": [id]})).unwrap();
    let tag = crate::auto_import_undo_tag(3);
    h.app.session.undo.last_mut().unwrap().label.push_str(&tag);
    h.settle(T);
    let toast = |h: &Headless| h.app.ui.toast.as_ref().map(|(t, _, _, _)| t.clone()).unwrap_or_default();
    let r = h.request("ui.key", json!({"key": "Z", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(toast(&h), "Undo", "the tagged step's label is not an error message");
    assert!(h.app.session.redo.last().is_some_and(|e| e.label.contains(&tag)), "the step moved with its tag");
    let r = h.request("ui.key", json!({"key": "Z", "cmd": true, "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(toast(&h), "Redo");
}
