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

/// The demo grid with its first three photos selected and every rating cleared, the pointer resting on the fourth.
/// Returns the first four photos and where the pointer is.
fn over_the_fourth() -> (Headless, [PhotoId; 4], egui::Pos2) {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let visible = h.app.session.visible_cloned();
    let ids = [visible[0], visible[1], visible[2], visible[3]];
    exec(&mut h, "photo.rate", json!({"ids": ids.map(|id| id.0), "rating": 0}));
    exec(&mut h, "library.select", json!({"ids": [ids[0].0, ids[1].0, ids[2].0], "active": ids[0].0}));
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
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

fn tap(key: egui::Key) -> [egui::Event; 2] {
    [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
}

fn ratings(h: &Headless, ids: [PhotoId; 4]) -> [u8; 4] {
    ids.map(|id| h.app.session.catalog.photo(id).expect("a demo photo").rating)
}

#[test]
fn enter_or_space_in_the_clicks_pass_opens_the_photo_clicked() {
    for key in [egui::Key::Enter, egui::Key::Space] {
        let (mut h, ids, at) = over_the_fourth();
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
        let (mut h, ids, at) = over_the_fourth();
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
