//! A Constrain Crop shortcut announces the new setting even when the Geometry panel is closed.

use std::time::Duration;

use egui::accesskit::{Live, TreeUpdate};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn tree(h: &Headless) -> &TreeUpdate {
    h.view.accesskit.as_ref().expect("AccessKit is on")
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
    let r =
        h.request("engine.execute", json!({"command": "app.setShortcut", "params": {"id": "geometry.constrainCrop", "shortcut": "Alt+Shift+K"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "none"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(!constrained(&h));
    let focus = tree(&h).focus;

    for (enabled, message) in [(true, "Constrain Crop On"), (false, "Constrain Crop Off")] {
        let r = h.request("ui.key", json!({"key": "K", "alt": true, "shift": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!(constrained(&h), enabled);
        assert!(tree(&h).nodes.iter().any(|(_, node)| node.live() == Some(Live::Polite) && node.value() == Some(message)), "{message}");
        assert_eq!(tree(&h).focus, focus, "the toast does not take focus");
    }
    h.app.session.execute("edit.undo", &json!({})).unwrap();
    assert!(constrained(&h), "each press is one undo step");
    h.settle(T);
}
