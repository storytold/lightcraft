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
fn quick_copy_transfers_masks_without_changing_the_copy_dialog_choice() {
    let (mut h, ids) = edited();
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    let source = h.app.session.develop_of(PhotoId(ids[0])).unwrap();
    exec(&mut h, "develop.copy", json!({"groups":["light"]}));
    key(&mut h, json!({"key":"C","cmd":true}));
    assert!(h.app.ui.dialog.is_none());
    // Later edits to the source must not follow the copy.
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": -0.5}}));
    exec(&mut h, "library.select", json!({"ids":[ids[1]]}));
    let before = h.app.session.develop_of(PhotoId(ids[1])).unwrap();
    assert_ne!(before.masks, source.masks);
    key(&mut h, json!({"key":"V","cmd":true}));
    let pasted = h.app.session.develop_of(PhotoId(ids[1])).unwrap();
    assert_eq!(pasted.masks, source.masks);
    assert_eq!(pasted.light.exposure, source.light.exposure);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(h.app.session.develop_of(PhotoId(ids[1])).unwrap(), before);

    key(&mut h, json!({"key":"V","cmd":true,"shift":true}));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups.iter().any(|g| g == "masks")));
    for id in ["pasteGroup:none", "pasteGroup:masks", "button:dialogOk"] {
        let r = h.request("ui.clickWidget", json!({"id":id}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    let partial = h.app.session.develop_of(PhotoId(ids[1])).unwrap();
    assert_eq!(partial.masks, source.masks);
    assert_eq!(partial.light.exposure, before.light.exposure);
    copy_dialog(&mut h);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::CopySettings { groups }) if groups == &["light"]));
}

#[test]
fn remapped_copy_and_the_edit_menu_copy_all_but_previous_uses_the_checklist() {
    let (mut h, ids) = edited();
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    let source = h.app.session.develop_of(PhotoId(ids[0])).unwrap();
    exec(&mut h, "develop.copy", json!({"groups": ["light"]}));
    let chosen = h.app.session.copy_groups.clone();
    let target = PhotoId(ids[1]);
    let before = h.app.session.develop_of(target).unwrap();
    assert_ne!(before.masks, source.masks);
    // A clipboard can retain the whole source even for a selective copy. Check
    // what a plain paste actually applies, independent of how it is stored.
    let check_paste = |h: &mut Headless, all: bool| {
        let expected = if all { &lightcraft_develop::SettingsGroup::ALL[..] } else { &chosen[..] };
        assert_eq!(h.app.session.copy_groups, expected);
        exec(h, "develop.paste", json!({"ids": [ids[1]]}));
        let pasted = h.app.session.develop_of(target).unwrap();
        assert_eq!(pasted.light.exposure, source.light.exposure);
        assert_eq!(&pasted.masks, if all { &source.masks } else { &before.masks });
        exec(h, "edit.undo", json!({}));
        assert_eq!(h.app.session.develop_of(target).unwrap(), before);
        // Undo activates the photo it changed. Copy from the source again.
        exec(h, "library.select", json!({"ids": [ids[0]]}));
    };
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "develop.copy", Some("F9")).unwrap();
    key(&mut h, json!({"key": "C", "cmd": true}));
    check_paste(&mut h, false);
    key(&mut h, json!({"key": "F9"}));
    check_paste(&mut h, true);
    exec(&mut h, "develop.copy", json!({}));
    check_paste(&mut h, false);
    let r = h.request("ui.menu.invoke", json!({"command": "develop.copy"}), T);
    assert_eq!(r["ok"], true, "{r}");
    check_paste(&mut h, false);

    // Replaying the actual Edit menu item includes its explicit Copy All parameters.
    let tree = h.request("ui.menu.tree", json!({}), T);
    let edit = tree["result"].as_array().unwrap().iter().find(|menu| menu["label"] == "Edit").unwrap();
    let copy = edit["children"].as_array().unwrap().iter().find(|item| item["id"] == "develop.copy").unwrap();
    let r = h.request("ui.menu.invoke", json!({"command": copy["id"], "params": copy["params"]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["groups"], json!(lightcraft_develop::SettingsGroup::ALL));
    check_paste(&mut h, true);
    exec(&mut h, "library.select", json!({"ids": [ids[1]]}));
    key(&mut h, json!({"key": "V", "cmd": true, "alt": true}));
    let after = h.app.session.develop_of(target).unwrap();
    assert_eq!(after.light.exposure, source.light.exposure);
    assert_eq!(after.masks, before.masks);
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
