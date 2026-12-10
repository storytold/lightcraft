//! The Waveform under the histogram (Window ▸ Waveform): shown only when asked for, one scope at a
//! time with the vectorscope, measured for the scope that is shown, and set by `view.waveform`.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Scope;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with the Edit panel on a selected photo.
fn edit_panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    h.request("engine.execute", json!({"command": command, "params": params}), T)
}

/// With no params it toggles; on, it sits under the histogram and measures the active photo; the
/// plot is a keyboard-focusable node named for its visible label; off, it is gone.
#[test]
fn the_waveform_shows_under_the_histogram_only_when_asked_for() {
    let mut h = edit_panel();
    assert!(widget(&h, "waveform").is_none());
    assert!(h.app.renderer.scope_measurement.is_none(), "nothing measured while it is off");
    let r = run(&mut h, "view.waveform", json!({}));
    assert_eq!(r["result"]["show"], true, "{r}");
    h.settle(SETTLE);
    let scope = widget(&h, "waveform").expect("the waveform is on screen");
    let histogram = widget(&h, "histogram").expect("the histogram is on screen");
    assert!(scope.top() >= histogram.bottom(), "under the histogram: {scope:?} {histogram:?}");
    let measured = h.app.renderer.scope_measurement.as_ref().expect("measured");
    assert_eq!(measured.scope, Scope::Waveform);
    assert!(measured.waveform().is_some_and(|w| w.total > 0));
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let node = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|l| l.starts_with("Waveform"))).expect("a Waveform node");
    assert!(node.supports_action(egui::accesskit::Action::Focus), "keyboard-focusable");
    assert_eq!(node.live(), Some(egui::accesskit::Live::Polite), "what the plot says is announced");
    assert!(node.value().is_some_and(|v| !v.is_empty()), "the plot says in words what it shows");
    let r = run(&mut h, "view.waveform", json!({}));
    assert_eq!(r["result"]["show"], false, "toggled off: {r}");
    h.settle(SETTLE);
    assert!(widget(&h, "waveform").is_none());
}

/// Its settings: each set by `view.waveform` leaves it shown and is kept, a bad gain changes nothing and
/// errors, and the header's button opens the menu that sets them.
#[test]
fn the_settings_round_trip_and_a_bad_gain_changes_nothing() {
    let mut h = edit_panel();
    run(&mut h, "view.waveform", json!({"show": true}));
    let r = run(&mut h, "view.waveform", json!({"color": false, "graticule": false, "clipping": false, "gain": 2}));
    assert_eq!(r["result"]["show"], true, "a setting alone keeps it shown: {r}");
    assert_eq!(r["result"]["gain"], 2.0, "{r}");
    let set = h.app.ui.waveform;
    assert!(!set.color && !set.graticule && !set.clipping && set.gain_factor() == 2.0);
    for bad in [json!({"gain": 3}), json!({"gain": "high"}), json!({"color": "yes", "gain": 4}), json!({"show": "yes"})] {
        let r = run(&mut h, "view.waveform", bad.clone());
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.waveform, set, "{bad} changed nothing");
        assert_eq!(h.app.ui.scope, Some(Scope::Waveform));
    }
    run(&mut h, "view.waveform", json!({"gain": 1, "graticule": true}));
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:waveformSettings"}), T);
    assert_eq!(r["ok"], true, "the settings button is on screen: {r}");
    h.settle(SETTLE);
    let text = h.painted_text();
    assert!(["Points", "Guides", "Graticule", "Clipping", "Gain"].iter().all(|w| text.iter().any(|t| t == w)), "the menu is open: {text:?}");
}

/// One scope is shown at a time: showing either hides the other, hiding one that isn't shown leaves the
/// other, and the Window menu's checks follow.
#[test]
fn the_waveform_and_the_vectorscope_replace_each_other() {
    let mut h = edit_panel();
    let checked = |h: &Headless, c: &str| crate::panels::scopes::command_checked(&h.app.ui, c);
    run(&mut h, "view.vectorscope", json!({"show": true}));
    assert_eq!((checked(&h, "view.vectorscope"), checked(&h, "view.waveform")), (Some(true), Some(false)));
    run(&mut h, "view.waveform", json!({"show": true}));
    assert_eq!(h.app.ui.scope, Some(Scope::Waveform));
    assert_eq!((checked(&h, "view.vectorscope"), checked(&h, "view.waveform")), (Some(false), Some(true)));
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscope").is_none() && widget(&h, "waveform").is_some());
    run(&mut h, "view.vectorscope", json!({"show": false}));
    assert_eq!(h.app.ui.scope, Some(Scope::Waveform), "hiding the other leaves it");
    run(&mut h, "view.vectorscope", json!({}));
    assert_eq!(h.app.ui.scope, Some(Scope::Vectorscope));
    h.settle(SETTLE);
    assert!(widget(&h, "waveform").is_none() && widget(&h, "vectorscope").is_some());
    // the measurement follows the scope that is shown
    let measured = h.app.renderer.scope_measurement.as_ref().expect("measured");
    assert_eq!(measured.scope, Scope::Vectorscope);
    assert!(measured.vectorscope(1).is_some());
    // the waveform measured before is kept with it, so switching back needs no new measurement
    let before = h.app.renderer.scope_measurement.clone().expect("measured");
    assert!(before.has(Scope::Waveform), "the waveform was kept");
    run(&mut h, "view.waveform", json!({"show": true}));
    let after = h.app.renderer.scope_measurement.as_ref().expect("measured");
    assert!(after.has(Scope::Waveform), "switching back has its measurement at once");
}
