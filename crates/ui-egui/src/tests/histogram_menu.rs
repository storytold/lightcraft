//! The histogram's scope menu: a right click, the Menu key or Shift+F10 opens it, its rows show and hide the scopes
//! (what Window ▸ Vectorscope does), and a right click does not toggle the clipping warnings.

use std::time::Duration;

use egui::{Modifiers, PointerButton, Pos2};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const ROW: &str = "histogramMenu:vectorscope";

#[test]
fn histogram_settings_preserve_a_visible_channel_and_never_toggle_on_replay() {
    let mut h = edit_panel();
    let r = h.request("ui.set", json!({"histogramMode":"lab", "labChannels":[false,true,false]}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"histogramMode":"rgb", "labChannels":[false,false,false]}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.histogram_mode, crate::state::HistogramMode::Lab);
    assert_eq!(h.app.ui.lab_channels, [false, true, false]);

    let settings = json!({"show":true, "mode":"rgb", "b":true});
    let first = h.app.run("view.setHistogram", settings.clone()).unwrap();
    assert_eq!(h.app.run("view.setHistogram", settings).unwrap(), first);
    assert_eq!(h.app.run("view.setHistogram", json!({})).unwrap(), first);
    assert!(h.app.ui.histogram);
    assert_eq!(h.app.ui.histogram_mode, crate::state::HistogramMode::Rgb);
    assert_eq!(h.app.ui.lab_channels, [false, true, true]);
    let toggle = h.request("engine.execute", json!({"command":"view.histogram"}), T);
    assert_eq!(toggle["ok"], true, "{toggle}");
    assert!(toggle["result"].is_null(), "legacy toggle response: {toggle}");
    assert!(!h.app.ui.histogram);
}

#[test]
fn lab_histogram_follows_edits_and_shares_the_scope_preview() {
    use crate::state::{HistogramMode, Scope};
    let mut h = edit_panel();
    h.view.ctx.enable_accesskit();
    focus_histogram(&mut h);
    key(&mut h, "F10", true);
    let row = center(&h, "histogram:lab");
    click(&mut h, row, PointerButton::Primary);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.histogram_mode, HistogramMode::Lab);
    let hist = |h: &Headless| h.app.renderer.lab_measurement().unwrap().lab.as_ref().unwrap().clone();
    let before = hist(&h);
    assert!(before.total > 0);
    let toggle = center(&h, "histogram:lab:a");
    click(&mut h, toggle, PointerButton::Primary);
    assert_eq!(h.app.ui.lab_channels, [true, false, true]);
    assert!(
        h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.label() == Some("a*") && n.toggled() == Some(egui::accesskit::Toggled::False))
    );
    assert!(h.app.run("view.histogram", json!({"mode":"rgb","l":false,"b":false})).is_err());
    assert_eq!(h.app.ui.histogram_mode, HistogramMode::Lab);
    assert_eq!(h.app.ui.lab_channels, [true, false, true]);
    h.app.run("view.waveform", json!({"show":true})).unwrap();
    h.app.run("develop.set", json!({"control":"color.saturation","value":-100})).unwrap();
    h.settle(SETTLE);
    let after = hist(&h);
    assert!(after.a[128] > before.a[128] && after.b[128] > before.b[128]);
    let wave = h.app.renderer.scope_measurement(Scope::Waveform).unwrap();
    assert_eq!(wave.key, h.app.renderer.lab_measurement().unwrap().key);
    h.app.run("view.histogram", json!({"mode":"rgb"})).unwrap();
    h.settle(SETTLE);
    assert!(widget(&h, "histogram:shadows").is_some());
    assert!(widget(&h, "histogram:lab:b").is_none());

    // Undo with only the vectorscope open, then reuse the original Lab-only
    // measurement. The newer waveform entry still holds the desaturated edit.
    h.app.run("view.waveform", json!({"show":false})).unwrap();
    h.app.run("view.vectorscope", json!({"show":true})).unwrap();
    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    h.app.run("view.vectorscope", json!({"show":false})).unwrap();
    h.app.run("view.histogram", json!({"mode":"lab"})).unwrap();
    h.settle(SETTLE);
    assert_eq!(hist(&h), before);
}

/// The demo library in Detail with the Edit panel (the histogram sits first) on a selected photo.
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

fn center(h: &Headless, id: &str) -> Pos2 {
    widget(h, id).unwrap_or_else(|| panic!("no widget {id} on screen")).center()
}

fn click(h: &mut Headless, at: Pos2, button: PointerButton) {
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    for _ in 0..3 {
        h.step();
    }
}

/// A key pressed through the automation interface (`ui.key`), as a script or an agent sends it.
fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

fn histogram_id(h: &Headless) -> egui::Id {
    h.app.widget_hits.iter().find(|(name, _)| name == "histogram").map(|(_, hit)| hit.id).expect("the histogram's hit")
}

/// The focused control: egui's focus sits on the framework's arena root, which keeps the focused stop itself.
fn focused(h: &Headless) -> Option<egui::Id> {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id)
}

/// The scope menu is the framework's: a layer of its that takes keys is open.
fn menu_open(h: &Headless) -> bool {
    craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
}

/// Tab until the histogram has the keyboard focus.
fn focus_histogram(h: &mut Headless) {
    let id = histogram_id(h);
    let mut seen = Vec::new();
    for _ in 0..80 {
        if focused(h) == Some(id) {
            return;
        }
        key(h, "Tab", false);
        if let Some(f) = focused(h) {
            seen.push(h.app.widget_hits.iter().find(|(_, hit)| hit.id == f).map_or_else(|| format!("{f:?}"), |(name, _)| name.clone()));
        }
    }
    panic!("Tab never reached the histogram; it visited {seen:?}");
}

/// A right click opens the menu and leaves the clipping warnings alone; a left click still flips them.
#[test]
fn a_right_click_opens_the_menu_and_a_left_click_still_toggles_clipping() {
    let mut h = edit_panel();
    let before = h.app.ui.show_clipping;
    assert!(!menu_open(&h));
    let at = center(&h, "histogram");
    click(&mut h, at, PointerButton::Secondary);
    assert!(menu_open(&h), "the scope menu is open");
    assert_eq!(h.app.ui.show_clipping, before, "a right click is not a click");
    key(&mut h, "Escape", false);
    assert!(!menu_open(&h));
    let at = center(&h, "histogram");
    click(&mut h, at, PointerButton::Primary);
    assert_ne!(h.app.ui.show_clipping, before, "a left click still toggles it");
}

/// The row shows the scope, agrees with the Window menu's check, says so, and hides it again.
#[test]
fn the_row_toggles_the_scope_and_the_window_menu_agrees() {
    let mut h = edit_panel();
    for expect in [true, false] {
        let at = center(&h, "histogram");
        click(&mut h, at, PointerButton::Secondary);
        let row = center(&h, ROW);
        click(&mut h, row, PointerButton::Primary);
        assert_eq!(!h.app.ui.scopes.is_empty(), expect);
        assert_eq!(crate::panels::scopes::command_checked(&h.app.ui, "view.vectorscope"), Some(expect), "the Window menu agrees");
        let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains("Vectorscope"), "the choice is announced: {toast:?}");
        h.settle(SETTLE);
        assert_eq!(widget(&h, "vectorscope").is_some(), expect);
    }
}

/// The menu offers a Waveform row too, which turns the waveform on.
#[test]
fn the_menu_offers_the_waveform() {
    let mut h = edit_panel();
    let at = center(&h, "histogram");
    click(&mut h, at, PointerButton::Secondary);
    let row = center(&h, "histogramMenu:waveform");
    click(&mut h, row, PointerButton::Primary);
    assert_eq!(h.app.ui.scopes.front(), Some(crate::state::Scope::Waveform));
    assert_eq!(crate::panels::scopes::command_checked(&h.app.ui, "view.waveform"), Some(true));
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Waveform"), "the choice is announced: {toast:?}");
}

/// From the keyboard: Shift+F10 on the focused histogram opens the menu; Escape closes it and the focus is back.
#[test]
fn shift_f10_opens_the_menu_and_escape_returns_the_focus() {
    let mut h = edit_panel();
    focus_histogram(&mut h);
    let id = histogram_id(&h);
    key(&mut h, "F10", true);
    assert!(menu_open(&h), "Shift+F10 opens the scope menu");
    key(&mut h, "Escape", false);
    assert!(!menu_open(&h));
    assert_eq!(focused(&h), Some(id), "the focus is back on the histogram");
}

/// The scope shows whether or not the histogram itself is hidden.
#[test]
fn the_scope_shows_with_the_histogram_hidden() {
    let mut h = edit_panel();
    h.app.ui.histogram = false;
    let r = h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscope").is_some());
}
