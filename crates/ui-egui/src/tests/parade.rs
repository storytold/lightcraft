//! The RGB Parade under the histogram (Window ▸ RGB Parade): a scope of its own, on together with the waveform and
//! the vectorscope (as tabs), measured while it is in front, and set by `view.parade`.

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

fn measured(h: &Headless) -> bool {
    h.app.renderer.scope_measurement(Scope::Parade).is_some_and(|m| m.waveform().is_some_and(|w| w.red.total > 0))
}

/// With no params it toggles; on, it sits under the histogram as a scope of its own (the waveform stays off and keeps
/// its channels) and measures the active photo; the plot is a keyboard-focusable node named for its visible label.
#[test]
fn the_parade_is_a_scope_of_its_own() {
    let mut h = edit_panel();
    let channels = h.app.ui.waveform.channels;
    let r = run(&mut h, "view.parade", json!({}));
    assert_eq!(r["result"]["show"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| widget(h, "parade").is_some() && measured(h)), "the parade is drawn and measured");
    assert!(!h.app.ui.scopes.is_on(Scope::Waveform), "the waveform stays off");
    assert_eq!(h.app.ui.waveform.channels, channels, "the waveform's channels are its own");
    let plot = widget(&h, "parade").expect("the parade is on screen");
    let histogram = widget(&h, "histogram").expect("the histogram is on screen");
    assert!(plot.top() >= histogram.bottom(), "under the histogram: {plot:?} {histogram:?}");
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let node = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|l| l == "RGB Parade")).expect("an RGB Parade node");
    assert!(node.supports_action(egui::accesskit::Action::Focus), "keyboard-focusable");
    assert!(node.value().is_some_and(|v| !v.is_empty()), "the plot says in words what it shows");
    let r = run(&mut h, "view.parade", json!({}));
    assert_eq!(r["result"]["show"], false, "toggled off: {r}");
    h.settle(SETTLE);
    assert!(widget(&h, "parade").is_none());
}

/// It stacks with the other two scopes: on last it is in front, `view.scopeFront` brings it forward again, and
/// turning it off leaves the others on.
#[test]
fn the_parade_stacks_with_the_other_scopes() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    run(&mut h, "view.waveform", json!({"show": true}));
    let r = run(&mut h, "view.parade", json!({"show": true}));
    assert_eq!((r["result"]["show"].as_bool(), r["result"]["front"].as_bool()), (Some(true), Some(true)), "{r}");
    assert_eq!(h.app.ui.scopes.on(), [Scope::Vectorscope, Scope::Waveform, Scope::Parade]);
    assert_eq!(crate::panels::scopes::command_checked(&h.app.ui, "view.parade"), Some(true), "the Window menu's check");
    assert!(h.step_until(SETTLE, |h| widget(h, "scopeTab:parade").is_some() && widget(h, "waveform").is_none()), "a tab, in front");
    let r = run(&mut h, "view.scopeFront", json!({"scope": "waveform"}));
    assert_eq!(r["ok"], true, "{r}");
    let r = run(&mut h, "view.scopeFront", json!({"scope": "parade"}));
    assert_eq!(r["result"]["front"], "parade", "{r}");
    // the control channel sees and sets the whole stack, the parade included
    let r = h.request("ui.inspect", json!({}), T);
    assert_eq!(r["result"]["ui"]["scopes"]["on"], json!(["vectorscope", "waveform", "parade"]), "{}", r["result"]["ui"]["scopes"]);
    let r = h.request("ui.set", json!({"scopes": {"on": ["parade", "vectorscope"], "front": "vectorscope"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!((h.app.ui.scopes.on(), h.app.ui.scopes.front()), (&[Scope::Parade, Scope::Vectorscope][..], Some(Scope::Vectorscope)));
    let r = h.request("ui.set", json!({"scopes": {"on": ["vectorscope", "waveform", "parade"], "front": "parade"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    run(&mut h, "view.parade", json!({"show": false}));
    assert_eq!(h.app.ui.scopes.on(), [Scope::Vectorscope, Scope::Waveform], "the others stay on");
    let r = run(&mut h, "view.scopeFront", json!({"scope": "parade"}));
    assert_eq!(r["ok"], false, "off: refused: {r}");
}

/// Its settings: each set by `view.parade` leaves it shown and is kept apart from the waveform's; a bad value
/// changes nothing and errors, odd params never panic; the waveform no longer takes `parade` as channels; and the
/// header's button opens a menu without the waveform's Channels.
#[test]
fn the_parade_settings_round_trip_and_garbage_changes_nothing() {
    let mut h = edit_panel();
    run(&mut h, "view.parade", json!({"show": true}));
    let waveform = h.app.ui.waveform;
    let r = run(&mut h, "view.parade", json!({"graticule": false, "clipping": false, "gain": 2}));
    assert_eq!(r["result"]["show"], true, "a setting alone keeps it shown: {r}");
    let set = h.app.ui.parade;
    assert!(!set.graticule && !set.clipping && set.gain_factor() == 2.0, "{set:?}");
    assert_eq!(h.app.ui.waveform, waveform, "the waveform's settings are its own");
    for bad in [
        json!({"gain": 3}),
        json!({"gain": "high"}),
        json!({"graticule": "yes", "gain": 4}),
        json!({"clipping": 1}),
        json!({"show": "yes"}),
        json!({"space": "cmyk"}),
    ] {
        let r = run(&mut h, "view.parade", bad.clone());
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.parade, set, "{bad} changed nothing");
        assert!(h.app.ui.scopes.is_on(Scope::Parade));
    }
    for odd in [json!(null), json!([1, 2]), json!("parade"), json!({"channels": "rgb", "color": null})] {
        let _ = run(&mut h, "view.parade", odd);
    }
    let r = run(&mut h, "view.waveform", json!({"channels": "parade"}));
    assert_eq!(r["ok"], false, "the waveform's channels are five: {r}");
    run(&mut h, "view.parade", json!({"show": true, "gain": 1, "graticule": true}));
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:paradeSettings"}), T);
    assert_eq!(r["ok"], true, "the settings button is on screen: {r}");
    h.settle(SETTLE);
    let text = h.painted_text();
    assert!(["Guides", "Graticule", "Clipping", "Gain"].iter().all(|w| text.iter().any(|t| t == w)), "the menu is open: {text:?}");
    assert!(!text.iter().any(|t| t == "Channels"), "no Channels: {text:?}");
}

/// `ui.set` reads `scopes` strictly, as before the parade, while a settings file skips a scope name it does not know: an
/// unknown name in `on` or `front` is an error and changes nothing, and `tabs` and `frontTab`, which only the settings
/// file holds, are refused rather than taking the place of `on` and `front`; so is a `scopes` that is not an object.
#[test]
fn ui_set_refuses_an_unknown_scope_and_the_file_only_fields() {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
    let mut h = Headless::new(app, [480.0, 320.0], 1.0);
    let r = h.request("ui.set", json!({"scopes": {"on": ["waveform", "parade"], "front": "parade"}}), T);
    assert_eq!(r["ok"], true, "the parade is a scope ui.set knows: {r}");
    let before = h.app.ui.clone();
    for patch in [
        json!({"scopes": {"on": ["waveform", "parada"]}}),
        json!({"scopes": {"front": "parada"}}),
        json!({"scopes": {"front": 3}}),
        json!({"scopes": {"on": ["vectorscope"], "front": "vectorscope", "tabs": ["waveform"], "frontTab": "waveform"}}),
        json!({"scopes": {"frontTab": "waveform"}}),
        json!({"histogram": !before.histogram, "scopes": {"on": ["parada"]}}),
        // `scopes` that is not an object would replace the object and be read by position
        json!({"histogram": !before.histogram, "scopes": []}),
        json!({"histogram": !before.histogram, "scopes": ["parada"]}),
        json!({"scopes": ["waveform", "parade"]}),
        json!({"scopes": "waveform"}),
        json!({"scopes": null}),
    ] {
        let r = h.request("ui.set", patch.clone(), T);
        assert_eq!(r["ok"], false, "{patch} is refused: {r}");
        assert_eq!(h.app.ui.scopes, before.scopes, "{patch} changes no scope");
        assert_eq!(h.app.ui.histogram, before.histogram, "{patch} changes nothing else");
    }
    let r = h.request("ui.set", json!({"scopes": {"on": ["vectorscope", "parade"], "front": "vectorscope"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!((h.app.ui.scopes.on(), h.app.ui.scopes.front()), (&[Scope::Vectorscope, Scope::Parade][..], Some(Scope::Vectorscope)));
}
