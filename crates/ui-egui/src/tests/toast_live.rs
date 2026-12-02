//! A toast reports a change away from the focus (a key's result while its panel is closed), so it
//! is a polite live region that screen readers read out, and it doesn't take the focus.

use std::time::Duration;

use egui::accesskit::{Live, NodeId, TreeUpdate};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn tree(h: &Headless) -> &TreeUpdate {
    h.view.accesskit.as_ref().expect("AccessKit is on")
}

/// The live node that reads `text` (a label node holds its text as its value), if there is one.
fn live(h: &Headless, text: &str) -> Option<NodeId> {
    tree(h).nodes.iter().find(|(_, n)| n.live() == Some(Live::Polite) && n.value() == Some(text)).map(|(id, _)| *id)
}

fn press(h: &mut Headless) {
    let r = h.request("ui.key", json!({"key": "K", "alt": true, "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

#[test]
fn a_shortcut_toast_is_read_out_without_moving_the_focus() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "geometry.constrainCrop", Some("Alt+Shift+K")).unwrap();
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(live(&h, "Constrain Crop On"), None);
    let focus = tree(&h).focus;
    press(&mut h);
    let on = live(&h, "Constrain Crop On").expect("the toast is a live node");
    assert_eq!(tree(&h).focus, focus, "the toast takes no focus");
    press(&mut h);
    assert_eq!(live(&h, "Constrain Crop Off"), Some(on), "the next toast changes the same node's text");
    assert_eq!(tree(&h).focus, focus);
}
