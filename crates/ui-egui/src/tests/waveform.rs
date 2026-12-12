//! The Waveform under the histogram (Window ▸ Waveform): shown only when asked for, on together with the
//! vectorscope (as tabs: tests/scope_tabs.rs), measured while it is in front, and set by `view.waveform`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Scope;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with the Edit panel on a selected photo.
#[track_caller]
fn edit_panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settled(SETTLE, "after ui.set");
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
    assert!(h.app.renderer.scope_measurements.is_empty(), "nothing measured while it is off");
    let r = run(&mut h, "view.waveform", json!({}));
    assert_eq!(r["result"]["show"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| widget(h, "waveform").is_some() && measured_waveform(h).is_some()), "the waveform is drawn and measured");
    let scope = widget(&h, "waveform").expect("the waveform is on screen");
    let histogram = widget(&h, "histogram").expect("the histogram is on screen");
    assert!(scope.top() >= histogram.bottom(), "under the histogram: {scope:?} {histogram:?}");
    let measured = measured_waveform(&h).expect("measured");
    assert!(measured.luma.total > 0);
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let node = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|l| l == "Waveform")).expect("a Waveform node");
    assert!(node.supports_action(egui::accesskit::Action::Focus), "keyboard-focusable");
    assert_eq!(node.live(), Some(egui::accesskit::Live::Polite), "what the plot says is announced");
    assert!(node.value().is_some_and(|v| !v.is_empty()), "the plot says in words what it shows");
    let r = run(&mut h, "view.waveform", json!({}));
    assert_eq!(r["result"]["show"], false, "toggled off: {r}");
    h.settled(SETTLE, "after view.waveform");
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
        assert_eq!(h.app.ui.scopes.front(), Some(Scope::Waveform));
    }
    run(&mut h, "view.waveform", json!({"gain": 1, "graticule": true}));
    h.settled(SETTLE, "after view.waveform");
    let r = h.request("ui.clickWidget", json!({"id": "button:waveformSettings"}), T);
    assert_eq!(r["ok"], true, "the settings button is on screen: {r}");
    h.settled(SETTLE, "after clicking button:waveformSettings");
    let text = h.painted_text();
    assert!(
        ["Channels", "Points", "Guides", "Graticule", "Clipping", "Gain"].iter().all(|w| text.iter().any(|t| t == w)),
        "the menu is open: {text:?}"
    );
}

/// The scopes are on together (a later one comes to the front), turning one off leaves the other, and the
/// Window menu's checks follow what is on.
#[test]
fn the_waveform_and_the_vectorscope_are_on_together() {
    let mut h = edit_panel();
    let checked = |h: &Headless, c: &str| crate::panels::scopes::command_checked(&h.app.ui, c);
    run(&mut h, "view.vectorscope", json!({"show": true}));
    assert_eq!((checked(&h, "view.vectorscope"), checked(&h, "view.waveform")), (Some(true), Some(false)));
    let r = run(&mut h, "view.waveform", json!({"show": true}));
    assert_eq!((r["result"]["show"].as_bool(), r["result"]["front"].as_bool()), (Some(true), Some(true)), "{r}");
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Waveform), "the one turned on last is in front");
    assert_eq!(h.app.ui.scopes.on(), [Scope::Vectorscope, Scope::Waveform], "in the order they were turned on");
    assert_eq!((checked(&h, "view.vectorscope"), checked(&h, "view.waveform")), (Some(true), Some(true)));
    assert!(
        h.step_until(SETTLE, |h| widget(h, "vectorscope").is_none() && widget(h, "waveform").is_some() && measured_waveform(h).is_some()),
        "only the one in front is drawn and measured"
    );
    run(&mut h, "view.vectorscope", json!({"show": false}));
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Waveform), "turning the other off leaves it");
    run(&mut h, "view.vectorscope", json!({}));
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Vectorscope), "turned on, it comes to the front");
    assert!(h.app.ui.scopes.is_on(Scope::Waveform), "the waveform stays on");
    assert!(
        h.step_until(SETTLE, |h| {
            widget(h, "waveform").is_none()
                && widget(h, "vectorscope").is_some()
                && h.app.renderer.scope_measurement(Scope::Vectorscope).is_some_and(|m| m.vectorscope(1).is_some())
        }),
        "the vectorscope is drawn and measured"
    );
}

/// The measured waveform of the active photo, once there is one.
fn measured_waveform(h: &Headless) -> Option<Arc<lightcraft_raster::scope::Waveform>> {
    h.app.renderer.scope_measurement(Scope::Waveform)?.waveform().cloned()
}

/// `channels` is kept and reported, a value that is none of them errors and changes nothing.
#[test]
fn the_channels_round_trip_and_a_bad_one_changes_nothing() {
    let mut h = edit_panel();
    run(&mut h, "view.waveform", json!({"show": true}));
    assert_eq!(h.app.ui.waveform.channels, crate::state::WaveformChannels::Luma, "luma is the default");
    let r = run(&mut h, "view.waveform", json!({"channels": "rgb"}));
    assert_eq!(r["result"]["channels"], "rgb", "{r}");
    assert_eq!(r["result"]["show"], true, "a setting alone keeps it shown: {r}");
    assert_eq!(h.app.ui.waveform.channels, crate::state::WaveformChannels::Rgb);
    let set = h.app.ui.waveform;
    for bad in [json!({"channels": "cyan"}), json!({"channels": 3}), json!({"channels": "red", "gain": 3})] {
        let r = run(&mut h, "view.waveform", bad.clone());
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.waveform, set, "{bad} changed nothing");
    }
}

/// Switching channels draws the grids the measurement already holds: it is not measured again, and the
/// plot's description says what it now shows.
#[test]
fn switching_channels_does_not_measure_again_and_is_described() {
    let mut h = edit_panel();
    run(&mut h, "view.waveform", json!({"show": true}));
    assert!(h.step_until(SETTLE, |h| measured_waveform(h).is_some()), "the waveform is measured");
    let before = measured_waveform(&h).expect("measured");
    h.view.ctx.enable_accesskit();
    let described = |h: &mut Headless| {
        h.step();
        h.step();
        let tree = h.view.accesskit.clone().expect("an accessibility tree");
        let node = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|l| l == "Waveform")).expect("a Waveform node");
        format!("{:?} {:?}", node.label(), node.description())
    };
    assert!(described(&mut h).contains("Brightness"), "luma says brightness");
    for (channels, words) in [("red", "Red values"), ("rgb", "Red, green and blue values")] {
        let r = run(&mut h, "view.waveform", json!({"channels": channels}));
        assert_eq!(r["ok"], true, "{r}");
        let said = described(&mut h);
        for _ in 0..5 {
            h.step();
        }
        assert!(said.contains(words), "{channels}: {said}");
        let now = measured_waveform(&h).expect("still measured");
        assert!(Arc::ptr_eq(&before, &now), "{channels}: not measured again");
    }
}
