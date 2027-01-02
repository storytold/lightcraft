//! Headless tests of a click on a grid photo and a key arriving in the same pass, as when the app is slow: the key acts
//! after the click, on the photo clicked (#7446).

use std::time::Duration;

use serde_json::{Value, json};

use lightcraft_catalog::PhotoId;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// The demo grid with its first `selected` photos selected and every rating cleared, the pointer resting on the fourth.
/// Returns the first four photos and where the pointer is.
fn over_the_fourth(selected: usize) -> (Headless, [PhotoId; 4], egui::Pos2) {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let visible = h.app.session.visible_cloned();
    let ids = [visible[0], visible[1], visible[2], visible[3]];
    exec(&mut h, "photo.rate", json!({"ids": ids.map(|id| id.0), "rating": 0}));
    exec(&mut h, "library.select", json!({"ids": ids[..selected].iter().map(|id| id.0).collect::<Vec<_>>(), "active": ids[0].0}));
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let name = format!("thumb:{}", ids[3].0);
    let at = h.app.widgets.iter().find(|(widget, _)| *widget == name).map(|(_, rect)| rect.center()).expect("the photo is on screen");
    h.events.push(egui::Event::PointerMoved(at));
    h.settle(SETTLE);
    (h, ids, at)
}

fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    button_with(pos, pressed, egui::Modifiers::NONE)
}

fn button_with(pos: egui::Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers }
}

fn key_event(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
}

fn tap(key: egui::Key) -> [egui::Event; 2] {
    [true, false].map(|pressed| key_event(key, pressed, egui::Modifiers::NONE))
}

fn ratings(h: &Headless, ids: [PhotoId; 4]) -> [u8; 4] {
    ids.map(|id| h.app.session.catalog.photo(id).expect("a demo photo").rating)
}

#[test]
fn enter_or_space_in_the_clicks_pass_opens_the_photo_clicked() {
    for key in [egui::Key::Enter, egui::Key::Space] {
        let (mut h, ids, at) = over_the_fourth(3);
        h.events.push(button(at, true));
        h.step();
        h.events.push(button(at, false));
        h.events.extend(tap(key));
        h.settle(SETTLE);
        assert_eq!(h.app.ui.view, ViewMode::Detail, "{key:?}");
        assert_eq!(h.app.session.active(), Some(ids[3]), "{key:?}");
        assert!(ids[..3].iter().all(|id| !h.app.session.selection.contains(*id)), "{key:?}: only the photo clicked is selected");
        h.events.extend(tap(egui::Key::Num5));
        h.settle(SETTLE);
        assert_eq!(ratings(&h, ids), [0, 0, 0, 5], "{key:?}");
    }
}

#[test]
fn a_rating_key_acts_on_the_selection_of_its_place_in_the_batch() {
    for after in [true, false] {
        let (mut h, ids, at) = over_the_fourth(3);
        h.events.push(button(at, true));
        h.step();
        if after {
            h.events.push(button(at, false));
            h.events.extend(tap(egui::Key::Num5));
        } else {
            h.events.extend(tap(egui::Key::Num5));
            h.events.push(button(at, false));
        }
        h.settle(SETTLE);
        assert_eq!(ratings(&h, ids), if after { [0, 0, 0, 5] } else { [5, 5, 5, 0] }, "the key after the release: {after}");
    }
}

/// Shift held for the key behind the click doesn't turn the click into a range selection.
#[test]
fn a_shift_pressed_after_the_click_leaves_it_a_plain_click() {
    let (mut h, ids, at) = over_the_fourth(1);
    let shift = egui::Modifiers::SHIFT;
    h.events.push(button(at, true));
    h.step();
    h.events.extend([button(at, false), egui::Event::ModifiersChanged(shift), key_event(egui::Key::Num5, true, shift)]);
    h.settle(SETTLE);
    h.events.extend([key_event(egui::Key::Num5, false, shift), egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
    h.settle(SETTLE);
    assert_eq!(ratings(&h, ids), [0, 0, 0, 5]);
}

/// Find (Cmd+F) held behind the click opens the search field in the pass after, and the text typed behind it arrives there.
#[test]
fn text_typed_behind_a_held_find_reaches_the_search_field() {
    let (mut h, _, at) = over_the_fourth(1);
    let cmd = egui::Modifiers { command: true, mac_cmd: cfg!(target_os = "macos"), ..egui::Modifiers::NONE };
    h.events.push(button(at, true));
    h.step();
    h.events.push(button(at, false));
    h.events.push(egui::Event::ModifiersChanged(cmd));
    h.events.extend([true, false].map(|pressed| key_event(egui::Key::F, pressed, cmd)));
    h.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.events.push(egui::Event::Text("abc".into()));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:search"), "Find opened the search field");
    assert_eq!(h.app.ui.search, "abc");
}

/// Alt+1 reaches the app by another road than other keys, and keeps its place too.
#[test]
fn a_keyword_set_key_acts_on_the_selection_of_its_place_in_the_batch() {
    const WORD: &str = "grid-click-keyword";
    for after in [true, false] {
        let (mut h, ids, at) = over_the_fourth(3);
        h.app.session.execute("keyword.saveSet", &json!({"name": "Clicked", "keywords": [WORD]})).expect("a keyword set");
        h.settle(SETTLE);
        let alt = egui::Modifiers::ALT;
        h.events.push(button(at, true));
        h.step();
        let release = button_with(at, false, alt);
        let [down, up] = [true, false].map(|pressed| key_event(egui::Key::Num1, pressed, alt));
        h.events.push(egui::Event::ModifiersChanged(alt));
        h.events.extend(if after { [release, down, up] } else { [down, up, release] });
        h.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.settle(SETTLE);
        let tagged = ids.map(|id| h.app.session.catalog.photo(id).expect("a demo photo").meta.keywords.iter().any(|k| k == WORD));
        assert_eq!(tagged, if after { [false, false, false, true] } else { [true, true, true, false] }, "the key after the release: {after}");
    }
}
