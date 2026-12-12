//! Several scopes at once, as tabs under the histogram: the strip appears with two or more on, only the scope in
//! front is measured and draws, the others keep their last plot, the tabs work from the keyboard and say what they
//! are to a screen reader, and the stack of scopes survives a save.

use std::time::Duration;

use egui::accesskit::{Live, Role};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{Scope, UiState};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with the Edit panel on a selected photo, AccessKit on.
#[track_caller]
fn edit_panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.view.ctx.enable_accesskit();
    h.settled(SETTLE, "the UI");
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    h.request("engine.execute", json!({"command": command, "params": params}), T)
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// A key pressed through the automation interface, as a script sends it.
fn key(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name, "shift": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

fn tree(h: &Headless) -> &egui::accesskit::TreeUpdate {
    h.view.accesskit.as_ref().expect("an accessibility tree")
}

/// The scope tabs' nodes: the Tab children of the list named "Scopes" (the dock's own panel tabs are Tab nodes too), else
/// the Tab nodes named for a scope.
fn scope_tab_ids(h: &Headless) -> Vec<egui::accesskit::NodeId> {
    let t = tree(h);
    let is_tab = |id: &egui::accesskit::NodeId| t.nodes.iter().any(|(i, n)| i == id && n.role() == Role::Tab);
    let listed: Vec<_> = t
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::TabList && n.label() == Some("Scopes"))
        .map(|(_, list)| list.children().iter().copied().filter(is_tab).collect())
        .unwrap_or_default();
    if !listed.is_empty() {
        return listed;
    }
    let named = |n: &egui::accesskit::Node| crate::panels::scopes::SCOPES.iter().any(|row| n.label().is_some_and(|l| l.starts_with(row.label)));
    t.nodes.iter().filter(|(_, n)| n.role() == Role::Tab && named(n)).map(|(id, _)| *id).collect()
}

/// The names of the scope tabs, in tree order, and which of them is selected.
fn tab_nodes(h: &Headless) -> Vec<(String, Option<bool>)> {
    let ids = scope_tab_ids(h);
    tree(h).nodes.iter().filter(|(id, _)| ids.contains(id)).map(|(_, n)| (n.label().unwrap_or_default().to_string(), n.is_selected())).collect()
}

/// The name of the node the keyboard focus is on, with its role.
fn focus(h: &Headless) -> Option<(Role, String)> {
    let t = tree(h);
    t.nodes.iter().find(|(id, _)| *id == t.focus).map(|(_, n)| (n.role(), n.label().unwrap_or_default().to_string()))
}

fn on_tab(h: &Headless) -> Option<String> {
    let t = tree(h);
    if !scope_tab_ids(h).contains(&t.focus) {
        return None;
    }
    focus(h).map(|(_, name)| name)
}

/// Tab until the keyboard focus is on one of the scope tabs.
fn focus_strip(h: &mut Headless) {
    for _ in 0..80 {
        if on_tab(h).is_some() {
            return;
        }
        key(h, "Tab");
    }
    panic!("Tab never reached the scope tabs; the focus is on {:?}", focus(h));
}

#[track_caller]
fn settled(h: &mut Headless) {
    h.settled(SETTLE, "the UI");
    h.step();
    h.step();
}

/// One scope has no strip; two have one under the histogram, with a tab per scope in the order they were turned on,
/// each named for its label, the front one selected; turning the front one off brings the other forward, and none on
/// leaves nothing.
#[test]
fn two_scopes_make_tabs_and_one_makes_none() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    settled(&mut h);
    assert!(tab_nodes(&h).is_empty(), "one scope has no tabs");
    assert!(widget(&h, "scopeTab:vectorscope").is_none());
    run(&mut h, "view.waveform", json!({"show": true}));
    settled(&mut h);
    let tabs = tab_nodes(&h);
    assert_eq!(tabs.len(), 2, "a tab per scope: {tabs:?}");
    let named = |label: &str| tabs.iter().find(|t| t.0.starts_with(label)).unwrap_or_else(|| panic!("no {label} tab: {tabs:?}"));
    assert_eq!((named("Vectorscope").1, named("Waveform").1), (Some(false), Some(true)), "the front one is selected: {tabs:?}");
    let (v, w) = (widget(&h, "scopeTab:vectorscope").expect("the vectorscope's tab"), widget(&h, "scopeTab:waveform").expect("the waveform's tab"));
    assert!(v.left() < w.left(), "on screen, in the order they were turned on: {v:?} {w:?}");
    assert!(tree(&h).nodes.iter().any(|(_, n)| n.role() == Role::TabList && n.label() == Some("Scopes")), "the tabs are a list");
    let histogram = widget(&h, "histogram").expect("the histogram");
    let tab = widget(&h, "scopeTab:waveform").expect("the waveform's tab is on screen");
    let plot = widget(&h, "waveform").expect("the front scope's plot");
    assert!(tab.top() >= histogram.bottom() && tab.bottom() <= plot.top() + 1.0, "the strip is between the histogram and the plot");
    assert!(widget(&h, "vectorscope").is_none(), "only the front scope draws");
    run(&mut h, "view.waveform", json!({"show": false}));
    settled(&mut h);
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Vectorscope), "the other comes forward");
    assert!(tab_nodes(&h).is_empty() && widget(&h, "vectorscope").is_some());
    run(&mut h, "view.vectorscope", json!({"show": false}));
    settled(&mut h);
    assert!(h.app.ui.scopes.is_empty() && widget(&h, "vectorscope").is_none() && widget(&h, "waveform").is_none());
}

/// Only the front scope is measured; a scope that comes forward has its last plot at once, from an older frame, and
/// is measured on the newest one next.
#[test]
fn only_the_front_scope_is_measured_and_a_tab_keeps_its_last_plot() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    settled(&mut h);
    assert!(h.app.renderer.scope_measurement(Scope::Waveform).is_none(), "the waveform is off: not measured");
    run(&mut h, "view.waveform", json!({"show": true}));
    settled(&mut h);
    let id = h.app.session.active().expect("a photo");
    assert!(h.app.renderer.scope_measurement(Scope::Waveform).is_some(), "measured while in front");
    assert!(h.app.renderer.scope_measurement(Scope::Vectorscope).is_some(), "the one behind keeps its plot");
    // an edit makes a newer frame: only the one in front is measured on it
    run(&mut h, "develop.set", json!({"control": "color.saturation", "value": 40}));
    settled(&mut h);
    let frame = h.app.renderer.scope_frame.as_ref().map(|f| f.key).expect("rendered");
    let key_of = |h: &Headless, s| h.app.renderer.scope_measurement(s).map(|m| m.key);
    assert_eq!(key_of(&h, Scope::Waveform), Some(frame), "the front scope is on the newest frame");
    assert_ne!(key_of(&h, Scope::Vectorscope), Some(frame), "the one behind is not measured again");
    // brought forward, it is measured at once as far as drawing goes, and catches up
    let r = run(&mut h, "view.scopeFront", json!({"scope": "vectorscope"}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(crate::panels::scopes::measured_now(&h.app, id), "its last plot is drawn, not a wait");
    settled(&mut h);
    assert_eq!(key_of(&h, Scope::Vectorscope), Some(frame), "measured on the newest frame once in front");
}

/// The strip is one Tab stop: the arrows move the focus along the tabs without bringing one forward, Enter brings the
/// one the focus is on forward, and Tab leaves the strip.
#[test]
fn the_tabs_work_from_the_keyboard_and_do_not_trap_the_focus() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    run(&mut h, "view.waveform", json!({"show": true}));
    run(&mut h, "view.scopeFront", json!({"scope": "vectorscope"}));
    settled(&mut h);
    focus_strip(&mut h);
    let first = on_tab(&h).expect("on a tab");
    let scope_of = |name: &str| if name.starts_with("Vectorscope") { Scope::Vectorscope } else { Scope::Waveform };
    let front = h.app.ui.scopes.front();
    // wherever the focus entered, and whichever tab is in front: move to the other tab, show it, and come back
    let left = |h: &Headless, id: &str| widget(h, id).expect("a tab on screen").left();
    let rightmost = if left(&h, "scopeTab:vectorscope") > left(&h, "scopeTab:waveform") { "Vectorscope" } else { "Waveform" };
    let (toward, back) = if first.starts_with(rightmost) { ("ArrowLeft", "ArrowRight") } else { ("ArrowRight", "ArrowLeft") };
    key(&mut h, toward);
    let second = on_tab(&h).expect("still on a tab");
    assert_ne!(first, second, "the arrow moved the focus to another tab");
    assert_eq!(h.app.ui.scopes.front(), front, "moving the focus does not show the tab");
    key(&mut h, "Enter");
    assert_eq!(h.app.ui.scopes.front(), Some(scope_of(&second)), "Enter shows the tab the focus is on");
    key(&mut h, back);
    assert_eq!(on_tab(&h), Some(first.clone()), "the opposite arrow moves the focus back");
    key(&mut h, "Space");
    assert_eq!(h.app.ui.scopes.front(), Some(scope_of(&first)), "Space shows the tab the focus is on");
    key(&mut h, "Tab");
    assert!(on_tab(&h).is_none(), "Tab leaves the strip: the focus is on {:?}", focus(&h));
    assert_eq!(h.app.ui.scopes.front(), Some(scope_of(&first)), "leaving changes nothing");
}

/// A screen reader hears which scope came forward, in a polite live region, also when hiding one leaves a single scope;
/// and a click on a tab does what the command does.
#[test]
fn bringing_a_tab_forward_is_announced() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    run(&mut h, "view.waveform", json!({"show": true}));
    settled(&mut h);
    let says = |h: &Headless| {
        tree(h)
            .nodes
            .iter()
            .map(|(_, n)| n)
            .find(|n| n.live() == Some(Live::Polite) && n.value().or_else(|| n.label()).is_some_and(|l| l.ends_with(" in front")))
            .and_then(|n| n.value().or_else(|| n.label()).map(str::to_owned))
    };
    let first = says(&h).expect("a live region says which scope is in front");
    assert!(first.starts_with("Waveform"), "{first}");
    let r = h.request("ui.clickWidget", json!({"id": "scopeTab:vectorscope"}), T);
    assert_eq!(r["ok"], true, "the tab is on screen: {r}");
    settled(&mut h);
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Vectorscope), "a click brings it forward");
    let after = says(&h).expect("still a live region");
    assert!(after.starts_with("Vectorscope"), "what is said changed with the scope in front: {after}");
    let tabs = tab_nodes(&h);
    assert_eq!(tabs.iter().filter(|t| t.1 == Some(true)).count(), 1, "one tab is selected: {tabs:?}");
    assert!(tabs.iter().any(|t| t.1 == Some(true) && t.0.starts_with("Vectorscope")), "the front one: {tabs:?}");
    run(&mut h, "view.vectorscope", json!({"show": false}));
    settled(&mut h);
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Waveform), "hiding the front one brings the other forward");
    assert!(tab_nodes(&h).is_empty(), "one scope left: no tabs");
    let last = says(&h);
    assert!(last.as_deref().is_some_and(|l| l.starts_with("Waveform")), "the scope that came forward is announced with no tab strip: {last:?}");
}

/// A scope that is off cannot be brought forward, and neither can an unknown one: an error, nothing changed.
#[test]
fn scope_front_refuses_a_scope_that_is_off() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    let before = h.app.ui.scopes.clone();
    for bad in [json!({"scope": "waveform"}), json!({"scope": "parade"}), json!({}), json!({"scope": 3})] {
        let r = run(&mut h, "view.scopeFront", bad.clone());
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.scopes, before, "{bad} changed nothing");
    }
    run(&mut h, "view.waveform", json!({"show": true}));
    let r = run(&mut h, "view.scopeFront", json!({"scope": "vectorscope"}));
    assert_eq!(r["result"]["front"], "vectorscope", "{r}");
    assert_eq!(r["result"]["on"], json!(["vectorscope", "waveform"]), "{r}");
    // `ui.set`'s older `scope` key keeps its meaning: that scope alone, or none
    let r = h.request("ui.set", json!({"scope": "waveform"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!((h.app.ui.scopes.on(), h.app.ui.scopes.front()), (&[Scope::Waveform][..], Some(Scope::Waveform)));
    let r = h.request("ui.set", json!({"scope": null}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.scopes.is_empty());
    let r = h.request("ui.set", json!({"scope": "waveform", "scopes": {"on": ["vectorscope"]}}), T);
    assert_eq!(r["ok"], false, "both keys refused: {r}");
    assert!(h.app.ui.scopes.is_empty(), "and nothing changed");
}

/// The scopes on and the one in front are saved and come back in order; a file from before several scopes
/// loads with its one scope on and in front.
#[test]
fn the_scopes_survive_a_save_and_an_old_file_loads() {
    let mut ui = UiState::default();
    ui.scopes.show(Scope::Waveform);
    ui.scopes.show(Scope::Vectorscope);
    ui.scopes.bring_to_front(Scope::Waveform);
    let saved = serde_json::to_value(&ui).expect("serialize");
    assert!(saved.get("scope").is_none(), "the old field is not written: {saved}");
    let back = serde_json::from_value::<UiState>(saved).expect("deserialize").sanitized();
    assert_eq!(back.scopes.on(), ui.scopes.on(), "the order they were turned on");
    assert_eq!(back.scopes.front(), Some(Scope::Waveform));
    let old = serde_json::from_value::<UiState>(json!({"scope": "vectorscope"})).expect("an old file").sanitized();
    assert_eq!((old.scopes.on(), old.scopes.front()), (&[Scope::Vectorscope][..], Some(Scope::Vectorscope)));
    let none = serde_json::from_value::<UiState>(json!({"scope": null})).expect("an old file with none").sanitized();
    assert!(none.scopes.is_empty());
}
