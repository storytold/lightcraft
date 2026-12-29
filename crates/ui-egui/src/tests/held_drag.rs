//! A pointer drag whose undo step something else has ended moves nothing more, though the button is still down.

use crate::headless::Headless;
use crate::{LightcraftApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn settings(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("an active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

/// Detail with the drag's control on screen.
fn showing(drag: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1400.0, 2400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let (section, flyout) = if drag == "wheel:midtones" { ("color", "grading") } else { ("light", "curve") };
    if !h.app.ui.section_open(section) {
        h.app.ui.toggle_section(section);
    }
    if !h.app.ui.flyout_open(flyout) {
        h.app.ui.toggle_flyout(flyout);
    }
    match drag {
        "targeted" => h.app.ui.tool = "tat:sat".into(),
        "parametric" | "master" => h.app.ui.curve_channel = drag.into(),
        "lensBlurArea:center" => {
            exec(&mut h, "develop.merge", json!({"settings": {"lens_blur": {"enabled": true, "shape": "round"}}}));
            h.app.ui.tool = "lensBlurShape".into();
        }
        "lumRange:0" => {
            exec(&mut h, "panel.masking", json!({}));
            exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
        }
        _ => {}
    }
    h.settle(T);
    h
}

/// Where the drag's press goes, and each move after it.
fn hand(h: &Headless, drag: &str) -> (egui::Pos2, egui::Vec2) {
    let at = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} on screen"));
    match drag {
        "targeted" => (h.app.image_rect.expect("the photo").center(), egui::vec2(0.0, -12.0)),
        "parametric" | "master" => (at("curve").center(), egui::vec2(0.0, -9.0)),
        "lumRange:0" => (at(drag).lerp_inside(egui::vec2(0.2, 0.5)), egui::vec2(12.0, 0.0)),
        _ => (at(drag).center(), egui::vec2(9.0, 0.0)),
    }
}

fn button(h: &mut Headless, pos: egui::Pos2, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
    h.step();
}

fn press(h: &mut Headless, pos: egui::Pos2) {
    h.events.push(egui::Event::PointerMoved(pos));
    button(h, pos, true);
}

fn slide(h: &mut Headless, pos: &mut egui::Pos2, by: egui::Vec2) {
    for _ in 0..3 {
        *pos += by;
        h.events.push(egui::Event::PointerMoved(*pos));
        h.step();
    }
}

/// Redo while a drag is held ends the drag as a step of its own. The rest of the movement and the release change nothing
/// and add no undo step, and the next press drags again.
#[test]
fn a_drag_ended_by_redo_edits_nothing_more() {
    for drag in ["targeted", "lensBlurArea:center", "parametric", "master", "wheel:midtones", "lumRange:0"] {
        let mut h = showing(drag);
        exec(&mut h, "photo.rate", json!({"rating": 4}));
        exec(&mut h, "edit.undo", json!({}));
        h.step();
        let before = settings(&h);
        let (mut pos, by) = hand(&h, drag);
        press(&mut h, pos);
        slide(&mut h, &mut pos, by);
        let moved = settings(&h);
        assert_ne!(moved, before, "{drag}: the drag edits");
        exec(&mut h, "edit.redo", json!({}));
        let steps = h.app.session.undo.len();
        slide(&mut h, &mut pos, by);
        button(&mut h, pos, false);
        h.step();
        assert_eq!(settings(&h), moved, "{drag}: the rest of the drag edits nothing");
        assert_eq!(h.app.session.undo.len(), steps, "{drag}: and adds no undo step");
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(settings(&h), moved, "{drag}: undo takes the redone rating back");
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(settings(&h), before, "{drag}: and then the drag");
        h.settle(T);
        let (mut pos, by) = hand(&h, drag);
        press(&mut h, pos);
        slide(&mut h, &mut pos, by);
        button(&mut h, pos, false);
        h.step();
        assert_ne!(settings(&h), before, "{drag}: the next press drags again");
        assert!(h.app.session.interaction.is_none(), "{drag}: and its release lets go");
    }
}
