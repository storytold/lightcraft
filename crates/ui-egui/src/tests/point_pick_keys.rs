//! The point pickers on the photo by keyboard: an armed picker has a cursor that Tab reaches, the
//! arrows move, and Return picks at, as a click at the same point does.

use std::time::Duration;

use egui::accesskit::{NodeId, Role};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services, canvas_keys};

const T: Duration = Duration::from_secs(20);

/// Detail view with the Edit panel open on the sections that hold the pickers' buttons, and the
/// AccessKit tree switched on.
fn edit() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1100.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.app.ui.open_sections = vec!["color".into(), "channelMixer".into()];
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    h
}

fn arm(h: &mut Headless, tool: &str) {
    let r = h.request("engine.execute", json!({"command": format!("tool.{tool}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn cursor_id() -> egui::Id {
    canvas_keys::id("pick")
}

/// The cursor's node: its name, value and whether the tree's focus is on it.
fn cursor_node(h: &Headless) -> Option<(String, String, bool)> {
    let tree = h.view.accesskit.as_ref()?;
    let id = NodeId(cursor_id().value());
    let (_, node) = tree.nodes.iter().find(|(n, _)| *n == id)?;
    assert_eq!(node.role(), Role::Button, "a stand-in is a button");
    Some((node.label().unwrap_or_default().to_string(), node.value().unwrap_or_default().to_string(), tree.focus == id))
}

/// Tab until the cursor holds the focus.
fn tab_to_cursor(h: &mut Headless) {
    for _ in 0..300 {
        key(h, "tab", false);
        if h.view.ctx.memory(|m| m.focused()) == Some(cursor_id()) {
            return;
        }
    }
    panic!("Tab never reached the picker's cursor");
}

/// The name of the node the tree's focus is on, and its role.
fn focused_node(h: &Headless) -> (Role, String) {
    let tree = h.view.accesskit.as_ref().expect("a tree");
    let (_, node) = tree.nodes.iter().find(|(n, _)| *n == tree.focus).expect("the focused node is in the tree");
    (node.role(), node.label().unwrap_or_default().to_string())
}

/// The keyboard focus is on the button called `name`.
fn assert_focus_on_button(h: &Headless, name: &str) {
    let (role, label) = focused_node(h);
    assert_eq!((role, label.as_str()), (Role::Button, name), "focus goes back to the button that armed the picker");
}

#[test]
fn the_selector_cursor_is_reached_by_tab_moved_by_arrows_and_picks_on_return() {
    let mut h = edit();
    let before = develop(&h).wb;
    assert!(cursor_node(&h).is_none(), "no cursor while no picker is armed");
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let (name, value, focused) = cursor_node(&h).expect("the cursor is in the tree");
    assert_eq!(name, "White Balance selector point");
    assert_eq!(value, "x 50%, y 50%", "it starts at the photo's center");
    assert!(focused, "the tree's focus is on it");
    key(&mut h, "right", true);
    assert_eq!(cursor_node(&h).expect("still there").1, "x 55%, y 50%", "Shift moves it further");
    key(&mut h, "down", false);
    assert!(cursor_node(&h).expect("still there").1.starts_with("x 55%, y 5"), "an arrow moves it a step");
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    assert_ne!(develop(&h).wb, before, "develop.wbPick ran");
    assert!(cursor_node(&h).is_none(), "the cursor is gone with the tool");
    assert_focus_on_button(&h, "White Balance Selector");
}

/// The keyboard pick is the click's pick: the same white balance as a click at the same point.
#[test]
fn the_selector_by_keyboard_gives_what_a_click_at_the_same_point_gives() {
    let mut h = edit();
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    key(&mut h, "right", true);
    key(&mut h, "down", true);
    key(&mut h, "enter", false);
    let by_keys = develop(&h).wb;

    let mut c = edit();
    arm(&mut c, "wbPicker");
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.55, "fy": 0.55}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_eq!(c.app.ui.tool, "");
    assert_eq!(by_keys, develop(&c).wb, "the same pick as a click at 55%, 55%");
    assert_ne!(by_keys, develop(&edit()).wb, "and not the unpicked photo's");
}

#[test]
fn the_mixer_neutral_pick_by_keyboard_gives_what_a_click_gives() {
    let mut h = edit();
    arm(&mut h, "mixerPicker");
    tab_to_cursor(&mut h);
    let (name, ..) = cursor_node(&h).expect("the cursor");
    assert_eq!(name, "Channel Mixer neutral pick point");
    key(&mut h, "left", true);
    key(&mut h, "up", true);
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    assert_focus_on_button(&h, "Click a spot that should be neutral");
    let by_keys = develop(&h).channel_mixer;

    let mut c = edit();
    arm(&mut c, "mixerPicker");
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.45, "fy": 0.45}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_ne!(by_keys, develop(&edit()).channel_mixer, "the pick set the mixer");
    assert_eq!(by_keys, develop(&c).channel_mixer, "the same pick as a click at 45%, 45%");
}

#[test]
fn point_color_has_a_cursor_that_samples_a_color() {
    let mut h = edit();
    let r = h.request("engine.execute", json!({"command": "view.colorMixer", "params": {"tab": "point"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h.app.ui.tool = "pointColor".into();
    h.step();
    h.step();
    tab_to_cursor(&mut h);
    assert_eq!(cursor_node(&h).expect("the cursor").0, "Point Color sample point");
    assert!(develop(&h).point_colors.is_empty());
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "");
    assert_eq!(develop(&h).point_colors.len(), 1, "pointColor.pick added a point");
}

#[test]
fn escape_on_the_cursor_puts_the_picker_away_without_picking() {
    let mut h = edit();
    let before = develop(&h).wb;
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    key(&mut h, "right", true);
    key(&mut h, "escape", false);
    assert_eq!(h.app.ui.tool, "", "Escape disarms the picker");
    assert_eq!(develop(&h).wb, before, "and picks nothing");
    assert!(cursor_node(&h).is_none());
    assert_focus_on_button(&h, "White Balance Selector");
}

#[test]
fn the_arrows_move_the_cursor_and_not_the_photo() {
    let mut h = edit();
    let photo = h.app.session.active();
    assert!(h.app.session.visible_cloned().len() > 1, "there is another photo to step to");
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    for k in ["right", "down", "left", "up"] {
        key(&mut h, k, false);
    }
    assert_eq!(h.app.session.active(), photo, "the arrows did not step to another photo");
    assert_eq!(h.app.ui.tool, "wbPicker", "and Return was not needed to keep it armed");
    assert_eq!(cursor_node(&h).expect("the cursor").1, "x 50%, y 50%", "the arrows came back to the center");
}

/// The cursor's center on screen (its stand-in's rectangle).
fn cursor_at(h: &Headless) -> egui::Pos2 {
    crate::control::widget_rect(&h.app, "canvasHandle:pick").expect("the cursor is on the canvas").center()
}

fn edit_with(commands: &[(&str, serde_json::Value)]) -> Headless {
    let mut h = edit();
    for (command, params) in commands {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.step();
    h.step();
    h
}

fn click_at(h: &mut Headless, q: egui::Pos2) {
    let r = h.request("ui.click", json!({"x": q.x, "y": q.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// With a crop the cursor starts at the center of the displayed photo, and its pick is a click's
/// at the cursor's screen point.
#[test]
fn a_cropped_photo_has_its_cursor_at_the_displayed_center_and_picks_as_a_click_there() {
    let crop = [("crop.set", json!({"rect": [0.6, 0.0, 1.0, 1.0]}))];
    let mut h = edit_with(&crop);
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let img = h.app.image_rect.expect("the photo on screen");
    let at = cursor_at(&h);
    assert!((at - img.center()).length() < 2.0, "the cursor {at:?} starts at the displayed photo's center {:?}", img.center());
    assert_eq!(cursor_node(&h).expect("the cursor").1, "x 50%, y 50%");
    key(&mut h, "enter", false);
    let by_keys = develop(&h).wb;

    let mut c = edit_with(&crop);
    arm(&mut c, "wbPicker");
    click_at(&mut c, at);
    assert_eq!(c.app.ui.tool, "");
    assert_eq!(by_keys, develop(&c).wb, "the same pick as a click at the cursor's point");
}

#[test]
fn on_a_flipped_photo_right_moves_the_cursor_right_on_screen() {
    let mut h = edit_with(&[("photo.flipHorizontal", json!({}))]);
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let before = cursor_at(&h);
    key(&mut h, "right", true);
    assert!(cursor_at(&h).x > before.x + 1.0, "Right moved the cursor from {before:?} to {:?}", cursor_at(&h));
}

/// Zoomed in with the photo's center out of view, the cursor starts and stays on the visible
/// canvas.
#[test]
fn a_zoomed_photo_keeps_the_cursor_on_the_visible_canvas() {
    let mut h = edit();
    h.app.ui.zoom = crate::state::Zoom::Percent(400.0);
    h.app.ui.pan = (0.0, 0.0);
    h.step();
    h.step();
    let (img, canvas) = (h.app.image_rect.expect("photo"), h.app.canvas_rect.expect("canvas"));
    assert!(!canvas.contains(img.center()), "the photo's center is out of view");
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let inside = |h: &Headless| canvas.expand(1.0).contains(cursor_at(h));
    assert!(inside(&h), "the cursor starts on the canvas, at {:?} of {canvas:?}", cursor_at(&h));
    for k in ["right", "down", "left", "up", "left", "up"] {
        for _ in 0..30 {
            key(&mut h, k, true);
        }
        assert!(inside(&h), "after {k} the cursor is on the canvas, at {:?} of {canvas:?}", cursor_at(&h));
    }
}

/// Arming the same picker again starts at the center, after a pick and after Escape.
#[test]
fn a_picker_armed_again_starts_at_the_center() {
    for end in ["enter", "escape"] {
        let mut h = edit();
        arm(&mut h, "wbPicker");
        tab_to_cursor(&mut h);
        key(&mut h, "right", true);
        key(&mut h, "down", true);
        assert_ne!(cursor_node(&h).expect("the cursor").1, "x 50%, y 50%");
        key(&mut h, end, false);
        assert_eq!(h.app.ui.tool, "", "{end} ended the picker");
        arm(&mut h, "wbPicker");
        tab_to_cursor(&mut h);
        assert_eq!(cursor_node(&h).expect("the cursor").1, "x 50%, y 50%", "after {end}");
    }
}

/// An arrow and Return in one frame pick where the arrow moved the cursor.
#[test]
fn an_arrow_and_return_in_one_frame_pick_the_moved_position() {
    // one batch is the events up to the first key release, so the arrow and Return arrive together
    let ev = |k: egui::Key, pressed: bool| egui::Event::Key { key: k, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::SHIFT };
    let mut h = edit();
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let moved = [ev(egui::Key::ArrowRight, true), ev(egui::Key::Enter, true), ev(egui::Key::ArrowRight, false), ev(egui::Key::Enter, false)];
    h.app.synthetic.extend(moved);
    h.step();
    h.step();
    assert_eq!(h.app.ui.tool, "", "the pick ended the tool");
    let by_keys = develop(&h).wb;

    let mut c = edit();
    arm(&mut c, "wbPicker");
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.55, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_eq!(by_keys, develop(&c).wb, "the pick is a click at 55%, 50%, where the arrow took the cursor");

    let mut o = edit();
    arm(&mut o, "wbPicker");
    let r = o.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    o.step();
    assert_ne!(by_keys, develop(&o).wb, "and not the pick at the old position");
}

/// In the frame of an arrow press, the cursor's accessible value and its registered rectangle are at the
/// moved place, not one frame behind.
#[test]
fn the_cursor_stand_in_is_at_the_moved_place_in_the_frame_of_the_arrow() {
    let ev = |pressed: bool| egui::Event::Key {
        key: egui::Key::ArrowRight,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    };
    let mut h = edit();
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    let before = cursor_at(&h);
    let img = h.app.image_rect.expect("the photo on screen");
    h.app.synthetic.extend([ev(true), ev(false)]);
    h.step();
    assert_eq!(cursor_node(&h).expect("the cursor").1, "x 55%, y 50%", "the value is the moved place in the same frame");
    let moved = cursor_at(&h).x - before.x;
    assert!((moved - 0.05 * img.width()).abs() < 1.5, "the stand-in moved {moved} of {} in the same frame", 0.05 * img.width());
}
