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

/// The demo library in Detail with the Edit panel (the histogram sits first) on a selected photo.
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
        h.settled(SETTLE, "the UI");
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
    h.settled(SETTLE, "after view.vectorscope");
    assert!(widget(&h, "vectorscope").is_some());
}
