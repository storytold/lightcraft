//! Headless tests of the editable keymap (Help ▸ Keyboard Shortcuts): a changed shortcut fires
//! its command and not the old one's, the editor records a key press without running it, Esc
//! cancels recording without closing the dialog, and the keymap survives a save/load of `ui.json`.
//! It also covers the H key: H toggles the mask pins while the Masking panel shows (it opens
//! Remove everywhere else, and only an unmodified H does).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{Dialog, RightPanel, ViewMode};
use crate::tests_fixtures::SyntheticLibrary;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    detail(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services))
}

fn detail(app: LightcraftApp) -> Headless {
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn key(h: &mut Headless, k: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": k, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

#[test]
fn rebound_shortcut_fires_and_the_old_key_does_not() {
    let mut h = demo();
    let r = h.app.run("app.setShortcut", json!({"id": "view.survey", "shortcut": "Shift+K"})).unwrap();
    assert_eq!(r["shortcut"], "Shift+K", "{r}");
    // the old key (N) no longer opens Survey…
    key(&mut h, "N", false);
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    // …the new one does, and menus show it
    key(&mut h, "K", true);
    assert_eq!(h.app.ui.view, ViewMode::Survey);
    let entry = crate::menus::menu_entries(&h.app).into_iter().find(|e| e.id == "view.survey").unwrap();
    assert_eq!(entry.shortcut.as_deref(), Some("Shift+K"));
    // the keymap is saved with the UI state
    let saved = serde_json::to_string(&h.app.ui).unwrap();
    let back = serde_json::from_str::<crate::UiState>(&saved).unwrap();
    assert_eq!(back.settings.keymap.get("view.survey").map(String::as_str), Some("Shift+K"));
}

#[test]
fn perspective_shortcuts_leave_guided_and_undo_only_the_last_correction() {
    use lightcraft_develop::Upright;
    let library = SyntheticLibrary::new("keymap-perspective");
    let mut h = detail(library.app());
    let id = h.app.session.active().unwrap();
    h.app.run("app.shortcuts", json!({})).unwrap();
    h.step();
    h.step();
    click(&mut h, "check:shortcuts.showAll");
    click(&mut h, "field:shortcutsSearch");
    assert_eq!(h.request("ui.text", json!({"text":"perspective"}), T)["ok"], true);
    h.step();
    h.step();
    click(&mut h, "button:shortcut-geometry.upright.full");
    key(&mut h, "K", true);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "geometry.upright.full"), Some("Shift+K"));
    assert_eq!(h.request("ui.dialog.cancel", json!({}), T)["ok"], true);
    assert!(h.app.ui.dialog.is_none());
    h.app.run("app.setShortcut", json!({"id":"geometry.upright.off","shortcut":"Shift+O"})).unwrap();
    h.app.run("tool.guidedUpright", json!({})).unwrap();
    assert_eq!(h.app.ui.tool, "guidedUpright");
    key(&mut h, "K", true);
    let full = h.app.session.develop_of(id).unwrap().geometry.clone();
    assert_eq!(full.upright, Upright::Full);
    assert!(full.upright_transform.is_some());
    assert!(h.app.ui.tool.is_empty(), "a drag must no longer place perspective guides");
    key(&mut h, "O", true);
    let off = h.app.session.develop_of(id).unwrap().geometry.clone();
    assert_eq!(off.upright, Upright::Off);
    assert!(off.upright_transform.is_none());
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(h.app.session.develop_of(id).unwrap().geometry, full);
}

#[test]
fn the_editor_records_a_key_and_esc_cancels_without_closing() {
    let mut h = demo();
    h.app.run("app.shortcuts", json!({})).unwrap();
    h.step();
    h.step();
    // the list is longer than the dialog: narrow it so the row is on screen
    click(&mut h, "field:shortcutsSearch");
    assert_eq!(h.request("ui.text", json!({"text": "compare"}), T)["ok"], true);
    h.step();
    h.step();
    // record Shift+J for Compare: the key press is taken, not run
    click(&mut h, "button:shortcut-view.compare");
    assert_eq!(h.app.recording_shortcut.as_deref(), Some("view.compare"));
    key(&mut h, "J", true);
    assert_eq!(h.app.recording_shortcut, None);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.compare"), Some("Shift+J"));
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
    // Esc while recording cancels; the dialog stays open and nothing changes
    click(&mut h, "button:shortcut-view.compare");
    key(&mut h, "Escape", false);
    assert_eq!(h.app.recording_shortcut, None);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.compare"), Some("Shift+J"));
    // the next Esc closes it; the new key works
    key(&mut h, "Escape", false);
    assert!(h.app.ui.dialog.is_none());
    key(&mut h, "J", true);
    assert_eq!(h.app.ui.view, ViewMode::Compare);
    // Reset All restores the declared keys
    h.app.run("app.resetShortcuts", json!({})).unwrap();
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.compare"), Some("Shift+C"));
}

#[test]
fn a_key_given_to_a_command_overrides_a_fixed_key() {
    let mut h = demo();
    let before = h.app.session.active().and_then(|id| h.app.session.catalog.photo(id)).map(|p| p.rating);
    // 3 (rate ★★★) now opens Survey instead
    h.app.run("app.setShortcut", json!({"id": "view.survey", "shortcut": "3"})).unwrap();
    key(&mut h, "3", false);
    assert_eq!(h.app.ui.view, ViewMode::Survey);
    let after = h.app.session.active().and_then(|id| h.app.session.catalog.photo(id)).map(|p| p.rating);
    assert_eq!(before, after, "the rating key must not fire too");
}

/// A declared key that yields to another command's saved key can be taken back with ↺.
#[test]
fn restore_takes_back_a_declared_key_another_command_holds() {
    use crate::shortcuts::shortcut_of;
    let mut h = demo();
    h.app.ui.settings.keymap.insert("photo.increaseRating".into(), "P".into());
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "photo.pick"), None);
    h.app.run("app.shortcuts", json!({})).unwrap();
    h.step();
    h.step();
    click(&mut h, "check:shortcuts.showAll");
    click(&mut h, "field:shortcutsSearch");
    assert_eq!(h.request("ui.text", json!({"text": "flag as pick"}), T)["ok"], true);
    h.step();
    h.step();
    click(&mut h, "button:shortcutReset-photo.pick");
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "photo.pick"), Some("P"));
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "photo.increaseRating"), None);
    assert!(h.app.ui.settings.keymap.is_empty(), "{:?}", h.app.ui.settings.keymap);
}

/// Open the editor, filtered to `search`, and start recording for `id`.
fn record(h: &mut Headless, search: &str, id: &str) {
    if h.app.ui.dialog.is_none() {
        h.app.run("app.shortcuts", json!({})).unwrap();
        h.step();
        h.step();
        click(h, "field:shortcutsSearch");
        assert_eq!(h.request("ui.text", json!({"text": search}), T)["ok"], true);
        h.step();
        h.step();
    }
    click(h, &format!("button:shortcut-{id}"));
    assert_eq!(h.app.recording_shortcut.as_deref(), Some(id));
}

/// Pressing ⌘ (a key event of its own) before S used to record `Cmd+SuperLeft`, so no ⌘ shortcut
/// could be set; ⌘C/⌘X/⌘V arrive as copy/cut/paste events, not keys, and were ignored.
#[test]
fn modifiers_wait_for_their_key_and_clipboard_keys_record() {
    let mut h = demo();
    record(&mut h, "survey", "view.survey");
    let r = h.request("ui.key", json!({"key": "SuperLeft", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.recording_shortcut.as_deref(), Some("view.survey"), "still waiting after ⌘ alone");
    let r = h.request("ui.key", json!({"key": "K", "cmd": true, "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.recording_shortcut, None);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.survey"), Some("Cmd+Shift+K"));
    // ⌘⌥C: the windowing layer sends a Copy event with the modifiers held
    record(&mut h, "survey", "view.survey");
    let m = egui::Modifiers { alt: true, ..egui::Modifiers::COMMAND };
    h.app.synthetic.push(egui::Event::Key { key: egui::Key::AltLeft, physical_key: None, pressed: true, repeat: false, modifiers: m });
    h.app.synthetic.push(egui::Event::Copy);
    h.step();
    h.step();
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.survey"), Some("Cmd+Alt+C"));
    // a saved modifier-only shortcut (from the bug) means no shortcut
    assert_eq!(crate::shortcuts::parse("Cmd+SuperLeft"), None);
}

/// On Windows and Linux the windowing layer turns Ctrl+C / Ctrl+V into clipboard events, not key
/// presses: outside a text field they still copy the edit settings, and with ⇧ open Paste Selected
/// Settings.
#[test]
fn clipboard_events_run_the_copy_and_paste_shortcuts() {
    let mut h = demo();
    assert!(h.app.session.clipboard.is_none());
    h.events.push(egui::Event::Copy);
    h.settle(SETTLE);
    assert!(h.app.session.clipboard.is_some(), "Ctrl+C copied the edit settings");
    let shift_cmd = egui::Modifiers::SHIFT | egui::Modifiers::COMMAND;
    h.events.extend([egui::Event::ModifiersChanged(shift_cmd), egui::Event::Paste("text".into())]);
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::PasteSettings { .. })), "⇧Ctrl+V: {:?}", h.app.ui.dialog);
}

/// Windows also pastes with ⇧Insert and cuts with ⇧Delete: the clipboard events they become are
/// the plain Paste / Cut, not ⇧Ctrl+V (Paste Selected Settings).
#[test]
fn shift_insert_pastes_plainly() {
    let mut h = demo();
    h.events.push(egui::Event::Copy);
    h.settle(SETTLE);
    let undo = h.app.session.undo.len();
    h.events.extend([egui::Event::ModifiersChanged(egui::Modifiers::SHIFT), egui::Event::Paste("text".into())]);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.dialog, None, "no Paste Selected Settings");
    assert_eq!(h.app.session.undo.len(), undo + 1, "the settings were pasted");
}

/// ⌘⌥⇧C / ⌘⌥⇧V (Ctrl+Alt+Shift+C / V) copy and paste metadata, as in Lightroom Classic's Library,
/// both as key presses and as the clipboard events Windows and Linux turn them into; the edit
/// settings clipboard is left alone.
#[test]
fn cmd_alt_shift_c_and_v_copy_and_paste_metadata() {
    let mut h = demo();
    let ids: Vec<_> = h.app.session.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    let title = |h: &Headless, id| h.app.session.catalog.photo(id).unwrap().meta.title.clone();
    h.app.run("library.select", json!({"ids": [a.0]})).unwrap();
    h.app.run("photo.setMeta", json!({"title": "Dawn", "creator": "Me"})).unwrap();
    h.app.run("library.select", json!({"ids": [b.0]})).unwrap();
    h.app.run("photo.setMeta", json!({"title": "Other"})).unwrap();
    let chord = json!({"cmd": true, "alt": true, "shift": true});
    let press = |h: &mut Headless, k: &str| {
        let mut p = chord.clone();
        p["key"] = json!(k);
        let r = h.request("ui.key", p, T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };

    h.app.run("library.select", json!({"ids": [a.0]})).unwrap();
    press(&mut h, "C");
    assert_eq!(h.app.session.meta_clipboard.as_ref().map(|m| m["title"].clone()), Some(json!("Dawn")), "the key copied the metadata");
    h.app.run("library.select", json!({"ids": [b.0]})).unwrap();
    press(&mut h, "V");
    assert_eq!(title(&h, b), "Dawn", "the key pasted the metadata");
    assert_eq!(h.app.session.catalog.photo(b).unwrap().meta.creator, "Me");

    h.app.session.meta_clipboard = None;
    h.app.run("photo.setMeta", json!({"title": "Other"})).unwrap();
    let all = egui::Modifiers::COMMAND | egui::Modifiers::ALT | egui::Modifiers::SHIFT;
    h.app.run("library.select", json!({"ids": [a.0]})).unwrap();
    h.events.extend([egui::Event::ModifiersChanged(all), egui::Event::Copy]);
    h.settle(SETTLE);
    assert!(h.app.session.meta_clipboard.is_some(), "the Copy event with ⌥⇧ held copied the metadata");
    h.app.run("library.select", json!({"ids": [b.0]})).unwrap();
    h.events.extend([egui::Event::ModifiersChanged(all), egui::Event::Paste("text".into())]);
    h.settle(SETTLE);
    assert_eq!(title(&h, b), "Dawn", "the Paste event with ⌥⇧ held pasted the metadata");
    assert!(h.app.session.clipboard.is_none(), "no edit settings were copied");
    assert_eq!(h.app.ui.dialog, None, "no Paste Selected Settings");
}
/// The opening release can carry both physical shortcut keys and the replacement text.
#[test]
fn opening_numeric_release_keeps_keys_in_the_editor() {
    use egui::{Event, Key, Modifiers, PointerButton};

    let library = SyntheticLibrary::new("keymap-numeric-release");
    for terminal in [Key::Enter, Key::Escape] {
        let mut h = detail(library.app());
        h.app.run("photo.rate", json!({"rating": 0})).unwrap();
        h.app.run("develop.set", json!({"values": {"light.exposure": 0.7}})).unwrap();
        h.app.run("app.setShortcut", json!({"id": "photo.increaseRating", "shortcut": "Enter"})).unwrap();
        let r = h.request("ui.set", json!({"view": "detail", "right": "edit", "openSections": ["light"], "histogram": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.settle(SETTLE));
        assert!(h.app.fonts_ready);
        assert!(h.app.recording_shortcut.is_none() && h.app.ui.name_edit.is_none());
        assert!(h.app.native_shortcuts.is_empty() && h.app.synthetic.is_empty() && h.events.is_empty());
        assert!(!h.view.ctx.egui_wants_keyboard_input());
        assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "photo.increaseRating"), Some("Enter"));
        let active = h.app.session.active().unwrap();
        let selection = h.app.session.selection.ids.clone();
        let (view, right, tool) = (h.app.ui.view, h.app.ui.right, h.app.ui.tool.clone());
        assert!(h.app.ui.dialog.is_none());
        assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, 0);
        assert!((h.app.session.develop_of(active).unwrap().light.exposure - 0.7).abs() < 1e-9);
        let (undo, redo) = (h.app.session.undo.len(), h.app.session.redo.len());
        let pos = h.app.widgets.iter().rev().find(|(id, _)| id == "sliderValue:light.exposure").unwrap().1.center();
        h.events.push(Event::PointerMoved(pos));
        h.step();
        h.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        assert!(h.view.ctx.egui_wants_keyboard_input(), "the press focuses the editor before app shortcuts run");
        h.events.extend([
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
            Event::Key { key: Key::Num2, physical_key: Some(Key::Num2), pressed: true, repeat: false, modifiers: Modifiers::NONE },
            Event::Text("2".into()),
            Event::Key { key: terminal, physical_key: Some(terminal), pressed: true, repeat: false, modifiers: Modifiers::NONE },
        ]);
        h.step();
        // Observe the consuming frame directly, then exactly one empty frame: no request drains.
        for next_frame in [false, true] {
            if next_frame {
                assert!(h.events.is_empty() && h.app.synthetic.is_empty());
                h.step();
            }
            let expected = if terminal == Key::Enter { 2.0 } else { 0.7 };
            assert!((h.app.session.develop_of(active).unwrap().light.exposure - expected).abs() < 1e-9, "{terminal:?}, next={next_frame}");
            assert_eq!(h.app.session.undo.len(), undo + usize::from(terminal == Key::Enter), "{terminal:?}, next={next_frame}");
            assert_eq!(h.app.session.redo.len(), redo);
            assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, 0, "neither Num2 nor the saved Enter shortcut leaked");
            assert_eq!(h.app.session.active(), Some(active));
            assert_eq!(h.app.session.selection.ids, selection);
            assert_eq!((h.app.ui.view, h.app.ui.right, &h.app.ui.tool), (view, right, &tool));
            assert!(h.app.ui.dialog.is_none());
            if next_frame {
                // The key came in the pass that opened the editor, before the editor had the keyboard; the editor gives it
                // back on the next pass (no hand presses another key within that frame).
                assert!(!h.view.ctx.egui_wants_keyboard_input());
                assert!(h.app.widgets.iter().all(|(id, _)| id != "sliderField:light.exposure"), "the editor is gone");
                assert!(h.app.widgets.iter().any(|(id, _)| id == "sliderValue:light.exposure"));
            }
        }
    }
}

/// Press `key` with the named modifiers held (`cmd`, `shift`, `alt`, `ctrl`).
fn press(h: &mut Headless, key: &str, mods: &[&str]) {
    let mut p = json!({ "key": key });
    for m in mods {
        p[*m] = json!(true);
    }
    let r = h.request("ui.key", p, T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn view(h: &mut Headless, p: serde_json::Value) {
    let r = h.request("ui.set", p, T);
    assert_eq!(r["ok"], true, "{r}");
}

/// Make `id` the only selected, active photo.
fn select(h: &mut Headless, id: lightcraft_catalog::PhotoId) {
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
}

/// The demo library in Photo Grid with its middle photo selected: the photos in view, and that one.
fn grid_demo() -> (Headless, Vec<lightcraft_catalog::PhotoId>, lightcraft_catalog::PhotoId) {
    let mut h = demo();
    view(&mut h, json!({ "view": "photoGrid" }));
    let vis = h.app.session.visible_cloned();
    assert!(vis.len() > 2, "{vis:?}");
    let middle = vis[vis.len() / 2];
    select(&mut h, middle);
    (h, vis, middle)
}

/// Count how often the folder picker is asked for; every ask is cancelled.
fn count_folder_picks(h: &mut Headless) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    h.app.services.pick_folder = Some(Box::new(move || {
        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        None
    }));
    calls
}

/// The declared key of Open Library. Visualize HDR has none by default: ⇧H cycles the Tool Overlay
/// (issue #224); the user can give Visualize HDR a key in the keymap.
#[test]
fn open_library_and_visualize_hdr_keys_are_declared() {
    use crate::shortcuts::{Keymap, parse, shortcut_of};

    let keymap = Keymap::new();
    assert_eq!(shortcut_of(&keymap, "app.openLibrary"), Some("Cmd+O"));
    assert!(parse("Cmd+O").is_some());
    assert_eq!(shortcut_of(&keymap, "view.visualizeHdr"), None);
}

/// Opening a library uses the same folder picker as File > Open Library. Cancelling it
/// leaves the current photo and library intact.
#[test]
fn cmd_o_opens_the_library_picker_once() {
    let mut h = demo();
    let calls = count_folder_picks(&mut h);
    let active = h.app.session.active();
    let photos = h.app.session.catalog.len();
    press(&mut h, "O", &["cmd"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "one picker for Cmd+O");
    assert_eq!(h.app.session.active(), active);
    assert_eq!(h.app.session.catalog.len(), photos);
}

/// Home / End make the first / last photo of the view the active one, only in the library grids,
/// and yield to a key the user gave to another command.
#[test]
fn home_and_end_select_the_ends_of_the_grid() {
    let (mut h, vis, _) = grid_demo();
    let (first, last) = (vis[0], *vis.last().unwrap());

    press(&mut h, "Home", &[]);
    assert_eq!(h.app.session.active(), Some(first), "Home goes to the first photo");
    assert_eq!(h.app.session.selection.ids, vec![first], "and selects only it");
    press(&mut h, "End", &[]);
    assert_eq!(h.app.session.active(), Some(last), "End goes to the last photo");
    assert_eq!(h.app.session.selection.ids, vec![last]);

    view(&mut h, json!({ "view": "squareGrid" }));
    press(&mut h, "Home", &[]);
    assert_eq!(h.app.session.active(), Some(first), "the Square Grid has the keys too");

    select(&mut h, last);
    view(&mut h, json!({ "view": "detail" }));
    press(&mut h, "Home", &[]);
    assert_eq!(h.app.session.active(), Some(last), "Home is a grid key");

    view(&mut h, json!({ "view": "photoGrid" }));
    let r = h.app.run("app.setShortcut", json!({"id": "view.survey", "shortcut": "Home"})).unwrap();
    assert_eq!(r["shortcut"], "Home", "{r}");
    press(&mut h, "Home", &[]);
    assert_eq!(h.app.ui.view, ViewMode::Survey, "the user's Home binding fires");
    assert_eq!(h.app.session.active(), Some(last), "the grid key stayed out of the way");
}

/// Shift+Left / Shift+Right in a grid add the previous / next photo of the view to the selection and
/// make it active, stop at either end, stay out of the loupe and yield to the user's keymap.
#[test]
fn shift_arrows_extend_the_grid_selection() {
    let (mut h, vis, middle) = grid_demo();
    let at = vis.iter().position(|p| *p == middle).unwrap();
    let (previous, next) = (vis[at - 1], vis[at + 1]);

    press(&mut h, "Right", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![middle, next], "Shift+Right adds the next photo");
    assert_eq!(h.app.session.active(), Some(next), "the added photo becomes active");
    // Shift+Left steps back onto a photo that is already selected: the selection stays, the active moves
    press(&mut h, "Left", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![middle, next]);
    assert_eq!(h.app.session.active(), Some(middle));
    press(&mut h, "Left", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![middle, next, previous], "Shift+Left adds the previous photo");
    assert_eq!(h.app.session.active(), Some(previous));

    // the ends of the view do nothing
    select(&mut h, vis[0]);
    press(&mut h, "Left", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![vis[0]], "Shift+Left on the first photo is a no-op");
    let last = *vis.last().unwrap();
    select(&mut h, last);
    press(&mut h, "Right", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![last], "Shift+Right on the last photo is a no-op");

    // outside a grid it is not the extension key
    select(&mut h, middle);
    view(&mut h, json!({ "view": "detail" }));
    press(&mut h, "Right", &["shift"]);
    assert_eq!(h.app.session.selection.ids, vec![middle], "the loupe has no grid extension key");

    // a key the user gave to a command wins
    view(&mut h, json!({ "view": "photoGrid" }));
    h.app.run("app.setShortcut", json!({"id": "view.survey", "shortcut": "Shift+Right"})).unwrap();
    press(&mut h, "Right", &["shift"]);
    assert_eq!(h.app.ui.view, ViewMode::Survey, "the user's Shift+Right binding fires");
    assert_eq!(h.app.session.selection.ids, vec![middle], "the grid key stayed out of the way");
}

/// A text field with the keyboard focus keeps every one of these keys.
#[test]
fn navigation_open_library_and_hdr_keys_wait_for_a_text_field() {
    let (mut h, vis, middle) = grid_demo();
    let calls = count_folder_picks(&mut h);
    let picks = || calls.load(std::sync::atomic::Ordering::SeqCst);
    let keys: [(&str, &[&str]); 6] = [("Home", &[]), ("End", &[]), ("Right", &["shift"]), ("Left", &["shift"]), ("O", &["cmd"]), ("H", &["shift"])];

    // with no text field focused, each of them acts
    press(&mut h, "Home", &[]);
    assert_eq!(h.app.session.active(), Some(vis[0]));
    press(&mut h, "End", &[]);
    assert_eq!(h.app.session.active(), vis.last().copied());
    select(&mut h, middle);
    press(&mut h, "Right", &["shift"]);
    assert_eq!(h.app.session.selection.ids.len(), 2, "Shift+Right extends");
    press(&mut h, "O", &["cmd"]);
    assert_eq!(picks(), 1, "Cmd+O asks for a folder");
    select(&mut h, middle);

    // with the search box focused, none does
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.view.ctx.egui_wants_keyboard_input(), "the search box has the keyboard");
    let before = (h.app.session.active(), h.app.session.selection.ids.clone(), h.app.ui.hdr_visualize, h.app.ui.view, picks());
    for (key, mods) in keys {
        press(&mut h, key, mods);
        let after = (h.app.session.active(), h.app.session.selection.ids.clone(), h.app.ui.hdr_visualize, h.app.ui.view, picks());
        assert_eq!(after, before, "{mods:?}+{key} reached the shortcuts while the search box had the focus");
    }
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn preview_navigation_rejects_replaced_interactions_before_switching_photos() {
    let library = SyntheticLibrary::with_photos("keymap-preview-interaction", 4);
    let mut h = detail(library.app());
    let vis = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[vis[0],vis[2]],"active":vis[0]})).unwrap();
    view(&mut h, json!({"fullscreen":true}));
    let first = h.app.run("develop.beginInteraction", json!({"label":"Exposure"})).unwrap();
    let current = h.app.run("develop.beginInteraction", json!({"label":"Contrast"})).unwrap();
    let live = current["interaction"].as_u64().unwrap();
    h.app.run("develop.set", json!({"control":"light.contrast","value":25.0,"interaction":live})).unwrap();
    for cmd in ["library.next", "library.previous", "library.down", "library.up"] {
        let rejected = h.app.run(cmd, json!({"interaction":first["interaction"]}));
        assert!(rejected.is_err(), "{cmd}: {rejected:?}");
        assert_eq!(h.app.session.interaction_serial(), Some(live));
        assert_eq!(h.app.session.active(), Some(vis[0]));
        assert!(h.app.ui.previewing_selection());
    }
    h.app.run("library.next", json!({"interaction":live})).unwrap();
    assert_eq!(h.app.session.active(), Some(vis[2]));
}

#[test]
fn full_screen_preview_steps_through_the_selected_photos_in_view_order() {
    let library = SyntheticLibrary::with_photos("keymap-preview-selection", 6);
    let mut h = detail(library.app());
    let vis = h.app.session.visible_cloned();
    let chosen = [vis[4], vis[0], vis[2]];
    for mode in ["photoGrid", "squareGrid", "detail"] {
        view(&mut h, json!({"view":mode}));
        h.app.run("library.select", json!({"ids":chosen, "active":vis[2]})).unwrap();
        if mode == "detail" {
            view(&mut h, json!({"fullscreen":true}));
        } else {
            h.app.run("view.fullScreenPreview", json!({})).unwrap();
        }
        view(&mut h, json!({"filmstrip":false}));
        press(&mut h, "Right", &[]);
        assert_eq!(h.app.session.active(), Some(vis[4]));
        press(&mut h, "Right", &[]);
        assert_eq!(h.app.session.active(), Some(vis[4]), "stop at the last selected photo");
        let r = h.request("engine.execute", json!({"command":"library.previous"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.session.active(), Some(vis[2]), "a command follows the same route as an arrow");
        press(&mut h, "Up", &[]);
        assert_eq!(h.app.session.active(), Some(vis[0]), "a cached grid row must not intercept Up");
        h.app.run("library.down", json!({"rows":2})).unwrap();
        assert_eq!(h.app.session.active(), Some(vis[4]));
        press(&mut h, "Left", &[]);
        press(&mut h, "Left", &[]);
        assert_eq!(h.app.session.active(), Some(vis[0]));
        press(&mut h, "Escape", &[]);
        assert!(!h.app.ui.fullscreen);
        assert_eq!(h.app.session.selection.ids, chosen);
        press(&mut h, "Right", &[]);
        assert_eq!(h.app.session.active(), Some(vis[1]), "ordinary navigation resumes");
        h.app.run("view.fullScreenPreview", json!({})).unwrap();
        press(&mut h, "Right", &[]);
        assert_eq!(h.app.session.active(), Some(vis[2]), "a single photo leaves the whole view available");
        h.app.run("view.fullScreenPreview", json!({})).unwrap();
    }
}

#[test]
fn slideshow_keeps_the_preview_selection_until_it_changes_slides() {
    let library = SyntheticLibrary::with_photos("keymap-preview-slideshow", 6);
    let mut h = detail(library.app());
    let vis = h.app.session.visible_cloned();
    let chosen = [vis[4], vis[0], vis[2]];
    h.app.run("library.select", json!({"ids":chosen, "active":vis[0]})).unwrap();
    let playback = json!({"manual":true,"randomOrder":false,"fadeDuration":0});
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    assert!(h.app.run("view.slideshow", json!({"seed":"invalid"})).is_err());
    assert_eq!(h.app.session.selection.ids, [vis[0]], "a failed start leaves preview in control");
    h.app.run("view.slideshow", playback.clone()).unwrap();
    h.app.run("slideshow.end", json!({})).unwrap();
    assert_eq!(h.app.session.selection.ids, chosen);
    assert_eq!(h.app.session.active(), Some(vis[0]));

    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    h.app.run("view.slideshow", playback).unwrap();
    h.app.run("slideshow.next", json!({})).unwrap();
    h.app.run("slideshow.end", json!({})).unwrap();
    assert_eq!(h.app.session.selection.ids, [vis[1]], "playback follows the full view");
}

#[test]
fn preview_confirms_and_deletes_only_the_displayed_photo() {
    let library = SyntheticLibrary::with_photos("keymap-preview-delete", 5);
    let mut h = detail(library.app());
    let vis = h.app.session.visible_cloned();
    let chosen = [vis[0], vis[2], vis[4]];
    h.app.run("library.select", json!({"ids":chosen})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    press(&mut h, "Delete", &[]);
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    assert_eq!(h.request("ui.dialog.cancel", json!({}), T)["ok"], true);
    press(&mut h, "Right", &[]);
    assert_eq!(h.app.session.active(), Some(vis[2]));
    h.app.ui.settings.confirm_delete = false;
    press(&mut h, "Delete", &[]);
    for &photo in &vis {
        assert_eq!(h.app.session.catalog.photo(photo).unwrap().deleted, photo == vis[2]);
    }
    assert_eq!(h.app.session.active(), Some(vis[4]), "the next frame is still in the shortlist");
    press(&mut h, "Escape", &[]);
    assert_eq!(h.app.session.selected(), vec![vis[0], vis[4]]);
}

#[test]
fn preview_removes_only_the_visible_album_member_and_leaves_the_library_intact() {
    let library = SyntheticLibrary::with_photos("keymap-preview-album", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    let album = h.app.run("album.create", json!({"name":"Shortlist", "ids":ids})).unwrap();
    h.app.run("library.source", json!({"kind":"album","id":album["id"]})).unwrap();
    let shown = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[shown[0],shown[2]]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    press(&mut h, "Right", &[]);
    press(&mut h, "Delete", &[]);
    assert_eq!(h.app.session.active(), Some(shown[0]));
    assert_eq!(h.app.session.visible_cloned(), vec![shown[0], shown[1], shown[3]]);
    press(&mut h, "Delete", &[]);
    assert!(!h.app.ui.fullscreen, "the preview ends with its last album member");
    assert_eq!(h.app.session.visible_cloned(), vec![shown[1], shown[3]]);
    assert!(shown.iter().all(|id| !h.app.session.catalog.photo(*id).unwrap().deleted));
}

#[test]
fn preview_preserves_the_other_trashed_photos_on_permanent_delete() {
    let library = SyntheticLibrary::with_photos("keymap-preview-trash", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    h.app.run("photo.delete", json!({"ids":ids})).unwrap();
    h.app.run("library.source", json!({"kind":"recentlyDeleted"})).unwrap();
    let trash = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[trash[0],trash[2]]})).unwrap();
    view(&mut h, json!({"fullscreen":true}));
    press(&mut h, "Right", &[]);
    assert_eq!(h.app.session.active(), Some(trash[2]));
    press(&mut h, "Delete", &[]);
    for &photo in &trash {
        assert_eq!(h.app.session.catalog.photo(photo).is_none(), photo == trash[2]);
    }
}

#[test]
fn closing_preview_does_not_extend_a_one_photo_delete_prompt_to_the_shortlist() {
    let library = SyntheticLibrary::with_photos("keymap-preview-pending-delete", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    let chosen = [ids[0], ids[2]];
    h.app.run("library.select", json!({"ids":chosen})).unwrap();
    h.app.ui.settings.confirm_delete = true;
    view(&mut h, json!({"fullscreen":true}));
    press(&mut h, "Delete", &[]);
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::ConfirmDelete { count: 1 }));
    view(&mut h, json!({"fullscreen":false}));
    assert_eq!(h.app.session.selected(), chosen);
    assert!(h.app.ui.dialog.is_none(), "the confirmation was only for the displayed frame");
    assert!(chosen.into_iter().all(|id| !h.app.session.catalog.photo(id).unwrap().deleted));
}

fn preview_with_store(store: &super::unsaved::Flaky) -> Headless {
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "flaky".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    detail(LightcraftApp::new(session, Services { png: None, ..Default::default() }))
}

#[test]
fn opening_preview_invalidates_a_shortlist_delete_confirmation() {
    let library = SyntheticLibrary::with_photos("keymap-preview-shortlist-delete", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[ids[0],ids[2]]})).unwrap();
    h.app.ui.settings.confirm_delete = true;
    press(&mut h, "Delete", &[]);
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 2 }));
    view(&mut h, json!({"fullscreen":true}));
    assert_eq!(h.app.session.selected(), vec![ids[0]]);
    assert!(h.app.ui.dialog.is_none(), "the confirmation was for the whole shortlist");
}

#[test]
fn opening_preview_keeps_the_shortlist_if_an_edit_cannot_be_saved() {
    let store = super::unsaved::Flaky::default();
    let mut h = preview_with_store(&store);
    let ids = h.app.session.visible_cloned();
    let chosen = [ids[0], ids[2]];
    h.app.run("library.select", json!({"ids":chosen, "active":ids[2]})).unwrap();
    h.app.run("develop.beginInteraction", json!({"label":"Contrast"})).unwrap();
    h.app.run("develop.set", json!({"control":"light.contrast","value":25.0})).unwrap();
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = h.request("ui.set", json!({"fullscreen":true}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.app.session.selected(), chosen);
    assert_eq!(h.app.session.active(), Some(ids[2]));
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    view(&mut h, json!({"fullscreen":true}));
    assert!(h.app.ui.previewing_selection());
    view(&mut h, json!({"fullscreen":false}));
    assert_eq!(h.app.session.selected(), chosen);
}

#[test]
fn a_failed_preview_exit_does_not_open_an_editing_tool_behind_the_photo() {
    let store = super::unsaved::Flaky::default();
    let mut h = preview_with_store(&store);
    let ids = h.app.session.visible_cloned();
    h.app.run("photo.rate", json!({"ids":[ids[1]],"rating":4})).unwrap();
    h.app.run("photo.rate", json!({"ids":[ids[0]],"rating":1})).unwrap();
    h.app.run("library.select", json!({"ids":&ids[..2]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    h.app.run("develop.set", json!({"control":"light.contrast","value":25.0})).unwrap();
    h.app.session.filter.rating = 3;
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let tab = h.app.ui.mixer_tab.clone();
    let panel = h.app.ui.right;
    let before = h.app.session.develop_of(ids[0]);
    for (command, args) in [("view.colorMixer", json!({"tab":"point"})), ("photo.convertNegative", json!({})), ("view.back", json!({}))] {
        assert!(h.app.run(command, args).is_err(), "{command} accepted a failed handoff");
        assert!(h.app.ui.previewing_selection());
        assert_eq!(h.app.session.selected(), vec![ids[0]]);
        assert_eq!(h.app.session.develop_of(ids[0]), before);
        assert_eq!(h.app.ui.mixer_tab, tab);
        assert_eq!(h.app.ui.right, panel);
    }
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    h.app.run("view.colorMixer", json!({})).unwrap();
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.app.session.active(), Some(ids[1]));
}

#[test]
fn a_negative_selector_cannot_follow_a_preview_to_another_eligible_photo() {
    let store = super::unsaved::Flaky::default();
    let mut h = preview_with_store(&store);
    let ids = h.app.session.visible_cloned();
    for &id in &ids[..2] {
        h.app.run("library.select", json!({"ids":[id]})).unwrap();
        h.app.run("develop.negative", json!({"advanced":true,"measure":false})).unwrap();
        assert!(crate::panels::negative::selectors_available(&h.app));
    }
    h.app.run("photo.rate", json!({"ids":[ids[1]],"rating":4})).unwrap();
    h.app.run("photo.rate", json!({"ids":[ids[0]],"rating":1})).unwrap();
    h.app.run("library.select", json!({"ids":&ids[..2],"active":ids[0]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    h.app.run("library.filter", json!({"rating":3})).unwrap();
    assert_eq!(h.app.session.active(), Some(ids[0]));
    assert!(h.app.run("tool.negBase", json!({})).is_err());
    assert!(h.app.ui.tool.is_empty());
    assert_eq!(h.app.session.active(), Some(ids[1]));
    h.app.run("tool.negBase", json!({})).unwrap();
    assert_eq!(h.app.ui.tool, "negBase");
}

#[test]
fn closing_preview_can_retry_if_leaving_the_active_photo_cannot_save_a_version() {
    let store = super::unsaved::Flaky::default();
    let mut h = preview_with_store(&store);
    let ids = h.app.session.visible_cloned();
    let remaining = [ids[1], ids[2]];
    h.app.run("photo.rate", json!({"ids":remaining,"rating":4})).unwrap();
    h.app.run("photo.rate", json!({"ids":[ids[0]],"rating":1})).unwrap();
    h.app.run("library.select", json!({"ids":&ids[..3]})).unwrap();
    view(&mut h, json!({"fullscreen":true}));
    h.app.run("develop.set", json!({"control":"light.contrast","value":25.0})).unwrap();
    // The filter changed while the edited frame was still on screen.
    h.app.session.filter.rating = 3;
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(crate::panels::compare::finish_preview(&mut h.app).is_err());
    assert!(h.app.ui.previewing_selection());
    assert_eq!(h.app.session.selected(), vec![ids[0]]);
    // The automatic version was queued on the first attempt. A second
    // selection may have nothing new to write while that version is pending.
    assert!(crate::panels::compare::finish_preview(&mut h.app).is_err());
    assert!(h.app.ui.previewing_selection());
    assert_eq!(h.app.session.selected(), vec![ids[0]]);
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::panels::compare::finish_preview(&mut h.app).unwrap();
    assert_eq!(h.app.session.selected(), remaining);
    assert!(!h.app.ui.fullscreen);
}

#[test]
fn closing_preview_can_retry_after_the_last_develop_edit_fails_to_save() {
    let store = super::unsaved::Flaky::default();
    let mut h = preview_with_store(&store);
    let ids = h.app.session.visible_cloned();
    let chosen = [ids[0], ids[2]];
    h.app.run("library.select", json!({"ids":chosen})).unwrap();
    view(&mut h, json!({"fullscreen":true}));
    h.app.run("develop.beginInteraction", json!({"label":"Contrast"})).unwrap();
    h.app.run("develop.set", json!({"control":"light.contrast","value":25.0})).unwrap();
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = h.request("ui.set", json!({"fullscreen":false}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(h.app.ui.previewing_selection());
    assert_eq!(h.app.session.selected(), vec![chosen[0]]);
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    view(&mut h, json!({"fullscreen":false}));
    assert_eq!(h.app.session.selection.ids, chosen);
    assert!(!h.app.ui.fullscreen);
}

#[test]
fn preview_rotation_targets_only_the_shown_frame_and_restores_the_shortlist() {
    let library = SyntheticLibrary::with_photos("keymap-preview-rotate", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    let chosen = [ids[2], ids[0]];
    h.app.run("library.select", json!({"ids":chosen,"active":ids[0]})).unwrap();
    let settings = |h: &Headless, id| h.app.session.develop_of(id).unwrap();
    let (a, b) = (settings(&h, ids[0]), settings(&h, ids[2]));
    view(&mut h, json!({"fullscreen":true}));
    press(&mut h, "Right", &[]);
    h.app.run("photo.rotateRight", json!({})).unwrap();
    assert_eq!(settings(&h, ids[0]), a);
    assert_ne!(settings(&h, ids[2]), b);
    view(&mut h, json!({"fullscreen":false}));
    assert_eq!(h.app.session.selection.ids, chosen);
    assert_eq!(h.app.session.active(), Some(ids[2]));
}

#[test]
fn preview_follows_the_shortlist_when_toggling_the_open_target_album() {
    let library = SyntheticLibrary::with_photos("keymap-preview-target", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    let album = h.app.run("album.create", json!({"name":"Target","ids":ids})).unwrap();
    h.app.run("album.setTarget", json!({"id":album["id"]})).unwrap();
    h.app.run("library.source", json!({"kind":"album","id":album["id"]})).unwrap();
    let shown = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[shown[0],shown[2]]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    h.app.run("album.toggleTarget", json!({})).unwrap();
    assert_eq!(h.app.session.active(), Some(shown[2]));
    assert_eq!(h.app.session.selected(), vec![shown[2]]);
    h.app.run("album.toggleTarget", json!({})).unwrap();
    assert!(!h.app.ui.fullscreen, "the last shortlisted photo has left the album");
}

#[test]
fn preview_ends_when_an_explicit_selection_targets_another_photo() {
    let library = SyntheticLibrary::with_photos("keymap-preview-split", 3);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[ids[0],ids[2]]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    let r = h.request("engine.execute", json!({"command":"library.select","params":{"ids":[ids[1]],"active":ids[0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.ui.fullscreen, "the displayed photo is no longer the edit target");
    assert_eq!(h.app.session.selected(), vec![ids[1]], "keep the explicit selection");
}

#[test]
fn preview_keeps_the_next_edit_on_the_shortlist_when_a_rating_cannot_be_saved() {
    let store = super::unsaved::Flaky::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "flaky".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let ids = app.session.visible_cloned();
    app.run("photo.rate", json!({"ids":ids,"rating":4})).unwrap();
    app.run("library.filter", json!({"rating":3})).unwrap();
    let shown = app.session.visible_cloned();
    app.run("library.select", json!({"ids":[shown[0],shown[2]]})).unwrap();
    app.run("view.fullScreenPreview", json!({})).unwrap();
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(app.run("photo.rate", json!({"rating":1})).is_err());
    assert!(!app.session.visible().contains(&shown[0]), "the rating took effect in memory");
    assert_eq!(app.session.active(), Some(shown[2]));
    assert_eq!(app.session.selected(), vec![shown[2]]);
}

#[test]
fn rating_a_preview_out_of_the_filter_keeps_the_next_action_on_the_shortlist() {
    let library = SyntheticLibrary::with_photos("keymap-preview-rated-out", 4);
    let mut h = detail(library.app());
    let ids = h.app.session.visible_cloned();
    h.app.run("photo.rate", json!({"ids":ids, "rating":4})).unwrap();
    h.app.run("library.filter", json!({"rating":3})).unwrap();
    h.app.run("library.select", json!({"ids":[ids[0],ids[2]]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    press(&mut h, "1", &[]);
    assert_eq!(h.app.session.active(), Some(ids[2]));
    press(&mut h, "Escape", &[]);
    assert_eq!(h.app.session.selected(), vec![ids[2]]);
}

#[test]
fn full_screen_preview_rates_only_the_active_photo_and_advances_inside_the_selection() {
    let library = SyntheticLibrary::with_photos("keymap-preview-rating", 4);
    let mut h = detail(library.app());
    let vis = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids":[vis[0],vis[2]]})).unwrap();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    press(&mut h, "5", &["shift"]);
    assert_eq!(h.app.session.active(), Some(vis[2]));
    assert_eq!(h.app.session.catalog.photo(vis[0]).unwrap().rating, 5);
    assert_eq!(h.app.session.catalog.photo(vis[2]).unwrap().rating, 0);
    press(&mut h, "Up", &[]);
    assert_eq!(h.app.session.active(), Some(vis[0]));
}

/// Home / End and Shift+Left / Shift+Right belong to the grid: while the full-screen preview covers it
/// they leave the selection alone.
#[test]
fn grid_navigation_keys_do_nothing_in_the_full_screen_preview() {
    let (mut h, vis, middle) = grid_demo();
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    assert!(h.app.ui.fullscreen);
    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid, "the grid is the view behind the preview");
    for (key, mods) in [("Home", &[][..]), ("End", &[][..]), ("Right", &["shift"][..]), ("Left", &["shift"][..])] {
        press(&mut h, key, mods);
        assert_eq!(h.app.session.active(), Some(middle), "{mods:?}+{key} moved the active photo in the full-screen preview");
        assert_eq!(h.app.session.selection.ids, vec![middle], "{mods:?}+{key} changed the selection in the full-screen preview");
    }
    // back in the grid the keys work again
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    assert!(!h.app.ui.fullscreen);
    press(&mut h, "Home", &[]);
    assert_eq!(h.app.session.active(), Some(vis[0]));
}

/// A dialog owns the keyboard: Cmd+O does not ask for a folder behind it.
#[test]
fn cmd_o_does_not_fire_while_a_dialog_is_open() {
    let mut h = demo();
    let calls = count_folder_picks(&mut h);
    h.app.run("app.shortcuts", json!({})).unwrap();
    h.step();
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
    press(&mut h, "O", &["cmd"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0, "Cmd+O reached the shortcuts behind a dialog");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
    // with the dialog closed the same key asks for a folder
    h.app.ui.dialog = None;
    press(&mut h, "O", &["cmd"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// The crop aspect lock is a first-class row of Help - Keyboard Shortcuts: A, listed in the
/// editor like any other command, sharing the key with Visualize Spots as a contextual pair.
#[test]
fn lock_aspect_ratio_is_a_listed_row_on_a() {
    use crate::shortcuts::{CONTEXTUAL, Keymap, bindable, shortcut_of};
    let b = bindable().iter().find(|b| b.id == "crop.lockAspect").expect("crop.lockAspect is mappable");
    assert_eq!(b.label, "Lock Aspect Ratio");
    assert_eq!(b.default, Some("A"));
    assert_eq!(shortcut_of(&Keymap::new(), "crop.lockAspect"), Some("A"));
    assert!(CONTEXTUAL.contains(&("view.visualizeSpots", "crop.lockAspect")), "A is disambiguated by context");
    // the editor lists it: the row is on screen and records keys for it
    let mut h = demo();
    record(&mut h, "lock", "crop.lockAspect");
    key(&mut h, "Escape", false);
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "crop.lockAspect"), Some("A"), "Esc cancels the recording: A stays");
    key(&mut h, "Escape", false);
    assert!(h.app.ui.dialog.is_none());
}

/// A is the aspect lock while the Crop panel is open — Visualize Spots, the other A, must not take
/// the panel or turn its view on — and outside the panel A opens Visualize Spots as usual. The lock
/// is the tool's own (a fresh photo starts locked to its shape and the toggle may only record
/// "free", leaving the raw develop aspect untouched), so the test reads `crop_tool_aspect`.
#[test]
fn a_is_the_aspect_lock_under_crop_and_visualize_spots_elsewhere() {
    use crate::state::RightPanel;
    let mut h = demo();
    let aspect = |h: &Headless| h.app.crop_tool_aspect();
    let spots_before = h.app.ui.visualize_spots;
    h.app.run("panel.crop", json!({})).unwrap();
    h.step();
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    let before = aspect(&h);
    key(&mut h, "A", false);
    assert_eq!(h.app.ui.right, RightPanel::Crop, "Visualize Spots must not take the panel");
    assert_eq!(h.app.ui.visualize_spots, spots_before, "nor turn its view on");
    assert_ne!(aspect(&h), before, "A toggles the aspect lock");
    key(&mut h, "A", false);
    assert_eq!(aspect(&h), before, "A toggles it back");
    // outside the panel the same key is Visualize Spots again
    h.app.ui.right = RightPanel::None;
    key(&mut h, "A", false);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "A opens Remove with the visualization");
    assert!(h.app.ui.visualize_spots, "Visualize Spots is on");
    assert_eq!(aspect(&h), before, "and the aspect is untouched");
}

/// Open the right-hand panel `command` and check it is the active one.
fn open_panel(h: &mut Headless, command: &str, panel: RightPanel) {
    // the panel commands toggle: don't switch off a panel that is already open
    if h.app.ui.right != panel {
        h.app.run(command, json!({})).unwrap();
    }
    h.step();
    h.step();
    assert_eq!(h.app.ui.right, panel, "{command}");
}

/// H toggles the mask pins while the Masking panel shows; it opens Remove everywhere else.
#[test]
fn h_toggles_the_mask_pins_while_masking() {
    let mut h = demo();
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    assert!(h.app.ui.mask_pins, "pins are shown by default");
    key(&mut h, "H", false);
    assert!(!h.app.ui.mask_pins, "H hides the pins");
    key(&mut h, "H", false);
    assert!(h.app.ui.mask_pins, "H shows them again");
    // the same toggle as View ▸ Show Mask Pins
    h.app.run("view.maskPins", json!({"show": false})).unwrap();
    key(&mut h, "H", false);
    assert!(h.app.ui.mask_pins);
}

#[test]
fn h_while_masking_does_not_open_remove() {
    let mut h = demo();
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    for _ in 0..2 {
        key(&mut h, "H", false);
        assert_eq!(h.app.ui.right, RightPanel::Masking, "H stays in Masking");
        assert_ne!(h.app.ui.tool, "remove");
    }
}

#[test]
fn h_opens_remove_when_another_panel_is_active() {
    for (command, panel) in [("panel.edit", RightPanel::Edit), ("panel.crop", RightPanel::Crop), ("panel.redeye", RightPanel::RedEye)] {
        let mut h = demo();
        open_panel(&mut h, command, panel);
        let pins = h.app.ui.mask_pins;
        key(&mut h, "H", false);
        assert_eq!(h.app.ui.right, RightPanel::Remove, "H from {panel:?}");
        assert_eq!(h.app.ui.tool, "remove");
        assert_eq!(h.app.ui.mask_pins, pins, "H outside Masking leaves the pins alone");
    }
}

/// Remove stays on whatever key the keymap gives it: only an unmodified H press is overridden in
/// Masking, so a reassigned Remove key still opens Remove there and leaves the pins alone.
#[test]
fn a_remapped_remove_key_still_opens_remove_while_masking() {
    let mut h = demo();
    let r = h.app.run("app.setShortcut", json!({"id": "panel.remove", "shortcut": "J"})).unwrap();
    assert_eq!(r["shortcut"], "J", "{r}");
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    let pins = h.app.ui.mask_pins;
    key(&mut h, "J", false);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "the reassigned Remove key opens Remove in Masking");
    assert_eq!(h.app.ui.tool, "remove");
    assert_eq!(h.app.ui.mask_pins, pins, "the reassigned key leaves the pins alone");
}

/// H stays the mask-pin key while Masking is open even after Remove moved to another key: only an
/// explicit assignment of H itself takes the toggle away. J keeps opening Remove, and outside
/// Masking the now unbound H does nothing.
#[test]
fn h_still_toggles_the_pins_when_remove_moves_to_another_key() {
    let mut h = demo();
    h.app.run("app.setShortcut", json!({"id": "panel.remove", "shortcut": "J"})).unwrap();
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    assert!(h.app.ui.mask_pins, "pins are shown by default");
    key(&mut h, "H", false);
    assert!(!h.app.ui.mask_pins, "H toggles the pins after Remove moved away");
    key(&mut h, "H", false);
    assert!(h.app.ui.mask_pins);
    assert_eq!(h.app.ui.right, RightPanel::Masking, "H does not open Remove");
    // J keeps opening Remove while Masking is open
    key(&mut h, "J", false);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "J opens Remove");
    assert_eq!(h.app.ui.tool, "remove");
    // outside Masking the unbound H does nothing
    open_panel(&mut h, "panel.edit", RightPanel::Edit);
    key(&mut h, "H", false);
    assert_eq!(h.app.ui.right, RightPanel::Edit, "unbound H does nothing outside Masking");
    assert!(h.app.ui.mask_pins, "and it leaves the pins alone");
}

/// The full-screen preview shows no panels (the Masking panel state stays behind it): H keeps
/// opening Remove there instead of toggling the invisible panel's pins.
#[test]
fn h_keeps_its_binding_in_the_full_screen_preview() {
    let mut h = demo();
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    assert!(h.app.ui.fullscreen);
    key(&mut h, "H", false);
    assert!(h.app.ui.fullscreen, "H does not leave the full-screen preview");
    assert_eq!(h.app.ui.right, RightPanel::Remove, "H opens Remove in the full-screen preview");
    assert_eq!(h.app.ui.tool, "remove");
    assert!(h.app.ui.mask_pins, "the pins are untouched");
}

/// A minimized Tools window hides the Masking panel (the panel state stays Masking behind it):
/// H keeps opening Remove there instead of toggling the invisible panel's pins.
#[test]
fn h_keeps_its_binding_when_the_masking_panel_is_not_exposed() {
    use crate::docking::Panel;
    let mut h = demo();
    open_panel(&mut h, "panel.masking", RightPanel::Masking);
    h.app.run("ui.dock", json!({"operation": "float", "panel": "tools", "rect": [400, 100, 320, 500]})).unwrap();
    h.app.run("ui.dock", json!({"action": {"SetMinimized": {"panel": "tools", "minimized": true}}})).unwrap();
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Masking, "the panel state stays Masking");
    assert!(!crate::docking::exposed(&h.app, Panel::Tools), "the minimized window hides the panel");
    key(&mut h, "H", false);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "H opens Remove while the panel is hidden");
    assert_eq!(h.app.ui.tool, "remove");
    assert!(h.app.ui.mask_pins, "the pins are untouched");
}

/// The rating keys (0–5) are rows of the editor like any other command: a key recorded for one rates with it
/// and the digit it had stops, and Reset All gives the digit back.
#[test]
fn a_rating_row_records_a_key_that_rates_and_the_digit_stops() {
    use crate::shortcuts::shortcut_of;
    let mut h = demo();
    let id = h.app.session.active().expect("the demo has an active photo");
    let rating = |h: &Headless| h.app.session.catalog.photo(id).unwrap().rating;
    record(&mut h, "photo.rate3", "photo.rate3");
    key(&mut h, "F3", false);
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "photo.rate3"), Some("F3"));
    close_editor(&mut h);
    // F3 rates; the 3 is free
    h.app.run("photo.rate", json!({"rating": 1})).unwrap();
    key(&mut h, "3", false);
    assert_eq!(rating(&h), 1);
    key(&mut h, "F3", false);
    assert_eq!(rating(&h), 3);
    // Reset All gives the 3 back and takes F3 away
    h.app.run("app.resetShortcuts", json!({})).unwrap();
    h.app.run("photo.rate", json!({"rating": 1})).unwrap();
    key(&mut h, "F3", false);
    assert_eq!(rating(&h), 1);
    key(&mut h, "3", false);
    assert_eq!(rating(&h), 3);
}

/// The color-label keys (6–9) are rows of the editor too.
#[test]
fn a_label_row_records_a_key_that_labels_and_the_digit_stops() {
    use crate::shortcuts::shortcut_of;
    use lightcraft_catalog::ColorLabel;
    let mut h = demo();
    let id = h.app.session.active().expect("the demo has an active photo");
    let label = |h: &Headless| h.app.session.catalog.photo(id).unwrap().label;
    record(&mut h, "photo.labelRed", "photo.labelRed");
    key(&mut h, "F6", false);
    assert_eq!(shortcut_of(&h.app.ui.settings.keymap, "photo.labelRed"), Some("F6"));
    close_editor(&mut h);
    // F6 labels; the 6 is free
    h.app.run("photo.label", json!({"label": "blue"})).unwrap();
    key(&mut h, "6", false);
    assert_eq!(label(&h), Some(ColorLabel::Blue));
    key(&mut h, "F6", false);
    assert_eq!(label(&h), Some(ColorLabel::Red));
    // given Alt+6, the sixth keyword's key, the label takes it from the keyword set
    // (set by command: on Windows and Linux the editor can't record an Alt+digit, the runtime reads one as Alt-code
    // entry there, #5115)
    h.app.run("app.setShortcut", json!({"id": "photo.labelRed", "shortcut": "Alt+6"})).unwrap();
    h.app.run("photo.label", json!({"label": "blue"})).unwrap();
    press(&mut h, "6", &["alt"]);
    h.step();
    assert_eq!(label(&h), Some(ColorLabel::Red));
}

/// Close Help ▸ Keyboard Shortcuts after a recording: the editor keeps the keyboard focus there, so the first Esc
/// gives the focus up and the second closes the dialog.
fn close_editor(h: &mut Headless) {
    key(h, "Escape", false);
    assert!(!h.view.ctx.egui_wants_keyboard_input(), "the first Esc gives the focus up");
    key(h, "Escape", false);
    assert!(h.app.ui.dialog.is_none());
}
