//! Return presses OK in Copy Settings (⇧⌘C) and Paste Selected Settings (⇧⌘V); Esc cancels (#735).

use std::time::Duration;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::headless::Headless;
use crate::state::Dialog;

const SETTLE: Duration = Duration::from_secs(120);
const T: Duration = Duration::from_secs(10);

/// The demo library with an edited first photo selected; returns the first two photos' ids.
fn edited() -> (Headless, [u64; 2]) {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let ids = [ids[0], ids[1]];
    exec(&mut h, "library.select", json!({"ids": [ids[0]]}));
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0, "color.vibrance": 30}}));
    (h, ids)
}

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn key(h: &mut Headless, k: Value) {
    let r = h.request("ui.key", k.clone(), T);
    assert_eq!(r["ok"], true, "{k}: {r}");
    h.settle(SETTLE);
}

fn copy_dialog(h: &mut Headless) {
    key(h, json!({"key": "C", "cmd": true, "shift": true}));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::CopySettings { .. })), "dialog not open: {:?}", h.app.ui.dialog);
}

/// Copies light and colour from the first photo, selects the second and opens ⇧⌘V.
fn paste_dialog(h: &mut Headless, ids: [u64; 2]) {
    exec(h, "develop.copy", json!({"groups": ["light", "color"]}));
    exec(h, "library.select", json!({"ids": [ids[1]]}));
    key(h, json!({"key": "V", "cmd": true, "shift": true}));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::PasteSettings { .. })), "dialog not open: {:?}", h.app.ui.dialog);
}

fn exposure(h: &Headless, id: u64) -> f64 {
    h.app.session.develop_of(PhotoId(id)).map(|d| d.light.exposure).unwrap_or_default()
}

#[test]
fn return_copies_the_chosen_settings() {
    let (mut h, _) = edited();
    copy_dialog(&mut h);
    assert!(h.app.session.clipboard.is_none());
    key(&mut h, json!({"key": "Enter"}));
    assert!(h.app.ui.dialog.is_none(), "Return closes the dialog");
    assert!(h.app.session.clipboard.is_some(), "Return copies the settings");
}

#[test]
fn escape_closes_copy_settings_without_copying() {
    let (mut h, _) = edited();
    copy_dialog(&mut h);
    key(&mut h, json!({"key": "Escape"}));
    assert!(h.app.ui.dialog.is_none(), "Esc closes the dialog");
    assert!(h.app.session.clipboard.is_none(), "Esc copies nothing");
}

#[test]
fn return_pastes_into_the_selected_photos() {
    let (mut h, ids) = edited();
    paste_dialog(&mut h, ids);
    key(&mut h, json!({"key": "Enter"}));
    assert!(h.app.ui.dialog.is_none(), "Return closes the dialog");
    assert_eq!(exposure(&h, ids[1]), 1.0, "Return pastes the settings");
}

#[test]
fn escape_closes_paste_settings_without_pasting() {
    let (mut h, ids) = edited();
    paste_dialog(&mut h, ids);
    key(&mut h, json!({"key": "Escape"}));
    assert!(h.app.ui.dialog.is_none(), "Esc closes the dialog");
    assert_eq!(exposure(&h, ids[1]), 0.0, "Esc pastes nothing");
}

/// #4511: the bottom bar's clear button forgets the copied settings, so its main button
/// goes back to Copy Edit Settings and the edited photo can be copied again.
#[test]
fn bottom_bar_clear_button_returns_to_copy() {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.view = crate::state::ViewMode::Detail;
    let mut h = Headless::new(app, [1600.0, 900.0], 1.0);
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0}}));
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "icon:clearCopied"), "nothing to clear before a copy");
    let r = h.request("ui.clickWidget", json!({"id": "button:copySettings"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.clipboard.is_some());
    let r = h.request("ui.clickWidget", json!({"id": "icon:clearCopied"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.clipboard.is_none());
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "icon:clearCopied"), "the clear button leaves with the copied settings");
}

/// The clear button never costs the Paste button its place: at the narrowest width where Paste
/// still shows while settings are copied, the × is the part left out (#4709 review).
#[test]
fn a_narrow_bottom_bar_drops_the_clear_button_before_paste() {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.view = crate::state::ViewMode::Detail;
    let mut h = Headless::new(app, [1600.0, 900.0], 1.0);
    exec(&mut h, "develop.copy", json!({}));
    h.settle(SETTLE);
    let shown = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(shown(&h, "icon:clearCopied"), "a wide bar has room for the clear button");
    // narrow in steps smaller than the clear button, down to where Paste goes too
    let mut narrowest = None;
    for width in (600..=1600).rev().step_by(4) {
        h.size = egui::vec2(width as f32, 900.0);
        h.step();
        h.step();
        if !shown(&h, "button:copySettings") {
            break;
        }
        assert!(!shown(&h, "icon:clearCopied") || shown(&h, "icon:copyGear"), "the gear stays beside the clear button at {width}");
        narrowest = Some(width);
    }
    let narrowest = narrowest.expect("Paste shows at some width");
    h.size = egui::vec2(narrowest as f32, 900.0);
    h.step();
    h.step();
    assert!(shown(&h, "button:copySettings"), "Paste still shows at {narrowest}");
    assert!(!shown(&h, "icon:clearCopied"), "the clear button gave way first at {narrowest}");
}
