//! Headless tests of a press that outlives its photo (issue #7085): the arrow keys, or anything else, can change
//! the active photo while the button is down, and what began on one photo must not edit the next.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn loupe(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, panel, json!({}));
    h.step();
    h
}

fn pointer(h: &mut Headless, kind: &str, x: f64, y: f64) {
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn next_photo(h: &mut Headless) {
    let before = h.app.session.active();
    exec(h, "library.next", json!({}));
    assert_ne!(h.app.session.active(), before, "stepped to another photo");
    h.step();
}

fn develop(h: &Headless, id: lightcraft_catalog::PhotoId) -> lightcraft_develop::DevelopSettings {
    h.app.session.develop_of(id).map(|d| (*d).clone()).unwrap_or_default()
}

#[test]
fn a_press_begun_on_one_photo_adds_nothing_to_either() {
    for panel in ["panel.remove", "panel.redeye"] {
        // dragging before and after the switch, dragging only after it, and not moving at all
        for (before, after) in [(true, true), (false, true), (false, false)] {
            let case = format!("{panel}, drag before {before}, after {after}");
            let mut h = loupe(panel);
            let first = h.app.session.active().expect("a photo");
            pointer(&mut h, "down", 0.4, 0.4);
            if before {
                pointer(&mut h, "drag", 0.45, 0.45);
                pointer(&mut h, "drag", 0.5, 0.5);
            }
            next_photo(&mut h);
            let second = h.app.session.active().expect("a photo");
            let end = if after { 0.6 } else { 0.4 };
            if after {
                pointer(&mut h, "drag", 0.55, 0.55);
                pointer(&mut h, "drag", end, end);
            }
            pointer(&mut h, "up", end, end);
            h.step();
            for id in [first, second] {
                let d = develop(&h, id);
                assert!(d.spots.is_empty() && d.red_eye.is_empty(), "{case}: {:?} {:?}", d.spots, d.red_eye);
            }
            assert!(h.app.gesture.is_none(), "{case}: nothing is left being drawn");

            // the next press is the new photo's own
            pointer(&mut h, "down", 0.4, 0.4);
            pointer(&mut h, "drag", 0.5, 0.5);
            pointer(&mut h, "drag", 0.6, 0.6);
            pointer(&mut h, "up", 0.6, 0.6);
            let d = develop(&h, second);
            assert_eq!(d.spots.len() + d.red_eye.len(), 1, "{case}: a fresh stroke lands");
        }
    }
}

#[test]
fn a_spot_drag_cut_off_by_a_photo_change_leaves_the_next_photo_alone() {
    let mut h = loupe("panel.remove");
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    let spot = json!({"mode": "heal", "points": [[0.4, 0.4]], "size": 0.04, "source": [0.0, 0.2]});
    let first = h.app.session.active().expect("a photo");
    exec(&mut h, "spot.add", spot.clone());
    next_photo(&mut h);
    let second = h.app.session.active().expect("a photo");
    exec(&mut h, "spot.add", spot);
    let untouched = develop(&h, second).spots;
    exec(&mut h, "library.previous", json!({}));
    assert_eq!(h.app.session.active(), Some(first));
    h.step();

    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.45, 0.45);
    pointer(&mut h, "drag", 0.5, 0.5);
    assert!(h.app.session.interaction.is_some(), "the spot is being dragged");
    next_photo(&mut h);
    assert_eq!(h.app.session.active(), Some(second));
    pointer(&mut h, "drag", 0.55, 0.55);
    pointer(&mut h, "drag", 0.6, 0.6);
    pointer(&mut h, "up", 0.6, 0.6);
    assert_eq!(develop(&h, second).spots, untouched, "the next photo's spot stays where it was");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}
