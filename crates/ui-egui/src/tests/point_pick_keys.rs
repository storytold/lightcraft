//! The point pickers on the photo by keyboard: an armed picker has a cursor that Tab reaches, the
//! arrows move, and Return picks at, as a click at the same point does.

use std::sync::Arc;
use std::time::Duration;

use egui::accesskit::{NodeId, Role};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services, canvas_keys};

const T: Duration = Duration::from_secs(20);

/// Detail view with the Edit panel open on the sections that hold the pickers' buttons, and the
/// AccessKit tree switched on.
fn edit() -> Headless {
    edit_at_height(1100.0)
}

fn edit_at_height(height: f32) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, height], 1.0);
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

/// The cursor's place in percent, as its accessible value gives it ("x 50%, y 50%").
fn place(h: &Headless) -> (i64, i64) {
    let value = cursor_node(h).expect("the cursor is in the tree").1;
    let n: Vec<i64> = value.split(|c: char| !c.is_ascii_digit()).filter(|t| !t.is_empty()).map(|t| t.parse().expect("a number")).collect();
    (n[0], n[1])
}

/// One Shift+arrow step, as a fraction of the photo.
const BIG: f64 = canvas_keys::BIG_STEP;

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
    let (x0, y0) = place(&h);
    key(&mut h, "right", true);
    let (x1, y1) = place(&h);
    assert!(x1 > x0 && y1 == y0, "Shift+Right moves it right: ({x0}, {y0}) to ({x1}, {y1})");
    key(&mut h, "down", false);
    let (x2, y2) = place(&h);
    assert!(y2 > y1 && x2 == x1, "Down moves it down: ({x1}, {y1}) to ({x2}, {y2})");
    assert!(y2 - y1 < x1 - x0, "an arrow moves it less than Shift+arrow");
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
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5 + BIG, "fy": 0.5 + BIG}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_eq!(c.app.ui.tool, "");
    assert_eq!(by_keys, develop(&c).wb, "the same pick as a click one Shift step right and down of the center");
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
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5 - BIG, "fy": 0.5 - BIG}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_ne!(by_keys, develop(&edit()).channel_mixer, "the pick set the mixer");
    assert_eq!(by_keys, develop(&c).channel_mixer, "the same pick as a click one Shift step left and up of the center");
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

fn grading_edit() -> Headless {
    let mut h = edit_at_height(1600.0);
    h.app.ui.grading_mode = "shadows".into();
    if !h.app.ui.flyout_open("grading") {
        h.app.ui.toggle_flyout("grading");
    }
    h.app.run("develop.set", json!({"values": {"grading.shadows.lum": -15}})).unwrap();
    h.step();
    h.step();
    h
}

fn arm_grading_with_mouse(h: &mut Headless) {
    for id in ["icon:gradingColor", "gradingColor:photo"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
    }
    assert_eq!(h.app.ui.tool, "gradingPicker");
}

#[test]
fn the_grading_picker_survives_ui_updates_but_not_losing_its_photo() {
    let mut h = grading_edit();
    let photo = h.app.session.active().unwrap();
    arm_grading_with_mouse(&mut h);
    let r = h.request("ui.set", json!({"histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool, "gradingPicker");

    h.app.run("library.select", json!({"ids": []})).unwrap();
    assert!(h.app.session.active().is_none());
    h.app.run("library.select", json!({"ids": [photo.0]})).unwrap();
    assert!(h.app.ui.tool.is_empty());

    arm_grading_with_mouse(&mut h);
    h.app.session = lightcraft_engine::Session::with_demo();
    assert_eq!(h.app.session.active(), Some(photo), "the new library reuses the ID");
    h.step();
    assert!(h.app.ui.tool.is_empty());
}

#[test]
fn the_grading_eyedropper_opens_detail_and_only_stays_armed_there() {
    let mut h = grading_edit();
    let before = develop(&h).grading;
    let undo = h.app.session.undo.len();
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    arm_grading_with_mouse(&mut h);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    let swatch = crate::control::widget_hit(&h.app, "icon:gradingColor").unwrap().id.accesskit_id();
    let tree = h.view.accesskit.as_ref().unwrap();
    let (_, node) = tree.nodes.iter().find(|(id, _)| *id == swatch).unwrap();
    assert_eq!(node.description(), Some("Color Grading eyedropper is active"));
    assert!(cursor_node(&h).is_some());

    for (i, leave) in [json!({"fullscreen": true}), json!({"view": "photoGrid"})].into_iter().enumerate() {
        if i > 0 {
            arm_grading_with_mouse(&mut h);
        }
        let r = h.request("ui.set", leave, T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.app.ui.tool.is_empty());
        assert!(h.app.ui.grading_pick_target.is_none());
        let r = h.request("ui.set", json!({"view": "detail", "fullscreen": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let center = h.app.image_rect.unwrap().center();
        click_at(&mut h, center);
        assert_eq!(develop(&h).grading, before);
        assert_eq!(h.app.session.undo.len(), undo);
    }
}

#[test]
fn the_grading_eyedropper_can_be_opened_and_used_by_keyboard() {
    let mut h = grading_edit();
    let swatch = crate::control::widget_hit(&h.app, "icon:gradingColor").unwrap().id;
    for _ in 0..200 {
        if crate::text_field::has_focus_id(&h.view.ctx, swatch) {
            break;
        }
        key(&mut h, "tab", false);
    }
    assert_focus_on_button(&h, "Shadows Color");
    key(&mut h, "enter", false);
    for _ in 0..8 {
        if focused_node(&h).1 == "Pick Color from Photo" {
            break;
        }
        key(&mut h, "down", false);
    }
    assert_eq!(focused_node(&h).1, "Pick Color from Photo");
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "gradingPicker");
    tab_to_cursor(&mut h);
    assert_eq!(cursor_node(&h).unwrap().0, "Color Grading sample point");
    key(&mut h, "right", true);
    let point = cursor_at(&h);
    let before = develop(&h).grading;
    let undo = h.app.session.undo.len();
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "");
    assert!(cursor_node(&h).is_none());
    assert_focus_on_button(&h, "Shadows Color");
    let picked = develop(&h).grading;
    assert_ne!(picked, before);
    assert_eq!(picked.shadows.lum, before.shadows.lum);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).grading, before);

    let mut mouse = grading_edit();
    arm_grading_with_mouse(&mut mouse);
    click_at(&mut mouse, point);
    assert_eq!(mouse.app.ui.tool, "");
    assert_eq!(develop(&mouse).grading, picked);
}

#[test]
fn leaving_the_grading_target_or_pressing_escape_cancels_the_pick() {
    let mut h = grading_edit();
    let before = develop(&h).grading;
    arm_grading_with_mouse(&mut h);
    tab_to_cursor(&mut h);
    key(&mut h, "escape", false);
    assert_eq!(h.app.ui.tool, "");
    assert!(cursor_node(&h).is_none());
    assert_focus_on_button(&h, "Shadows Color");
    assert_eq!(develop(&h).grading, before);

    arm_grading_with_mouse(&mut h);
    h.app.ui.grading_mode = "highlights".into();
    h.step();
    let center = h.app.image_rect.unwrap().center();
    click_at(&mut h, center);
    assert_eq!(h.app.ui.tool, "");
    assert_eq!(develop(&h).grading, before);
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
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5 + BIG, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.step();
    assert_eq!(by_keys, develop(&c).wb, "the pick is a click where the arrow took the cursor");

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
    let (x, y) = place(&h);
    assert!((x, y) != (50, 50) && y == 50, "the value is the moved place in the same frame: ({x}, {y})");
    let moved = cursor_at(&h).x - before.x;
    let step = BIG as f32 * img.width();
    assert!((moved - step).abs() < 1.5, "the stand-in moved {moved} of {step} in the same frame");
}

const SETTLE: Duration = Duration::from_secs(120);

/// The toast on screen, or "".
fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// Detail view with Convert Negative on, in Advanced, its panel open (the Film Base and Gray Point
/// selectors' rows show), and the AccessKit tree switched on.
fn negative_advanced() -> Headless {
    let mut h = edit();
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:negativeMode-advanced"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Negative);
    h
}

fn base(h: &Headless) -> Option<[f64; 3]> {
    develop(h).negative.base
}

/// The Film Base and Gray Point selectors have the cursor too: Return picks the base where the
/// cursor is, as a click there does.
#[test]
fn the_film_base_selector_by_keyboard_picks_the_base_at_the_cursor() {
    let mut h = negative_advanced();
    assert!(base(&h).is_none());
    arm(&mut h, "negBase");
    tab_to_cursor(&mut h);
    assert_eq!(cursor_node(&h).expect("the cursor").0, "Film Base selector point");
    key(&mut h, "left", true);
    key(&mut h, "left", true);
    key(&mut h, "enter", false);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "one pick, then the selector is put away");
    let by_keys = base(&h).expect("Return picked the film base");
    assert_focus_on_button(&h, "Film Base");

    let mut c = negative_advanced();
    arm(&mut c, "negBase");
    let r = c.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5 - 2.0 * BIG, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    c.settle(SETTLE);
    assert_eq!(base(&c), Some(by_keys), "the same base as a click two Shift steps left of the center");

    let mut g = negative_advanced();
    arm(&mut g, "negGray");
    tab_to_cursor(&mut g);
    assert_eq!(cursor_node(&g).expect("the cursor").0, "Gray Point selector point");
    key(&mut g, "enter", false);
    g.settle(SETTLE);
    assert!(develop(&g).negative.gray.is_some(), "the Gray Point selector picks too");
}

/// Without the Convert Negative panel open the selectors do not act, by keyboard as by click.
#[test]
fn the_film_base_selector_does_nothing_by_keyboard_when_the_panel_is_closed() {
    let mut h = negative_advanced();
    arm(&mut h, "negBase");
    tab_to_cursor(&mut h);
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.step();
    h.step();
    assert_eq!(h.app.ui.tool, "", "the selector is put away with its panel");
    assert!(cursor_node(&h).is_none());
    key(&mut h, "enter", false);
    h.settle(SETTLE);
    assert!(base(&h).is_none(), "nothing was picked");
}

/// A photo whose file is gone: its pixels cannot be read, so every pick fails.
fn unreadable() -> Headless {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = lightcraft_engine::Session::new();
    let p = Photo::new(
        PhotoId(1),
        Source::File { path: "/lightcraft-no-such-dir/IMG_001.jpg".into() },
        "IMG_001.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut d = (*s.develop_of(PhotoId(1)).unwrap()).clone();
    d.negative.enabled = true;
    d.negative.advanced = true;
    d.set_section_enabled("negative", true);
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "x".into(), edited: None }).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1100.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    h
}

/// A pick that fails says so, as the Channel Mixer's does, for every picker.
#[test]
fn a_failed_pick_is_toasted() {
    for (tool, right) in [
        ("wbPicker", crate::state::RightPanel::Edit),
        ("negBase", crate::state::RightPanel::Negative),
        ("negGray", crate::state::RightPanel::Negative),
    ] {
        let mut h = unreadable();
        h.app.ui.right = right;
        h.app.ui.tool = tool.into();
        h.step();
        h.step();
        h.app.ui.toast = None;
        tab_to_cursor(&mut h);
        key(&mut h, "enter", false);
        assert_eq!(h.app.ui.tool, "", "{tool}: the pick ended the tool");
        assert!(!toast(&h).is_empty(), "{tool}: the failure is toasted");
    }
    // a command's own refusal: Point Color holds at most eight samples
    let mut h = edit();
    for _ in 0..8 {
        let r = h.request("engine.execute", json!({"command": "pointColor.pick", "params": {"x": 0.5, "y": 0.5}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.app.ui.tool = "pointColor".into();
    h.step();
    h.step();
    h.app.ui.toast = None;
    tab_to_cursor(&mut h);
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "");
    assert!(toast(&h).contains("at most"), "{}", toast(&h));
}

/// A picker that ends under another tool's overlay (the Lens Blur shape tool, with the Edit panel
/// still open) does not move the focus to its button when the overlay is put away.
#[test]
fn a_picker_ended_under_another_tool_does_not_take_the_focus_later() {
    let mut h = edit();
    arm(&mut h, "wbPicker");
    tab_to_cursor(&mut h);
    h.app.ui.tool = "lensBlurShape".into();
    h.step();
    h.step();
    h.app.ui.tool.clear();
    h.step();
    h.step();
    h.step();
    assert_ne!(focused_node(&h).1, "White Balance Selector", "the focus stays where the user left it");
}

/// In a side-by-side or top/bottom Before / After layout the keyboard cursor stays on the After
/// view, wherever the mouse is.
#[test]
fn the_cursor_stays_on_the_after_view_whichever_view_the_pointer_is_over() {
    for mode in [crate::state::BeforeAfter::SideBySide, crate::state::BeforeAfter::TopBottom] {
        let mut h = edit();
        h.app.ui.before_after = mode;
        h.step();
        h.step();
        arm(&mut h, "wbPicker");
        tab_to_cursor(&mut h);
        let (img, canvas) = (h.app.image_rect.expect("After view on screen"), h.app.canvas_rect.expect("canvas"));
        let shift = match mode {
            crate::state::BeforeAfter::SideBySide => egui::vec2(img.left() + img.right() - 2.0 * canvas.center().x, 0.0),
            _ => egui::vec2(0.0, img.top() + img.bottom() - 2.0 * canvas.center().y),
        };
        assert!(shift.length() > 100.0, "{mode:?}: two views");
        let mut at = Vec::new();
        for over in [img.center(), img.center() - shift] {
            h.app.synthetic.push(egui::Event::PointerMoved(over));
            h.step();
            h.step();
            at.push(cursor_at(&h));
        }
        assert!(img.contains(at[0]), "{mode:?}: the cursor {:?} is on the After view {img:?}", at[0]);
        assert_eq!(at[0], at[1], "{mode:?}: the cursor does not follow the pointer to the Before view");
    }
}

/// Return held down past the pick (its key repeats arrive while the focus is back on the button
/// that armed the picker) does not arm the picker again.
#[test]
fn a_held_return_does_not_arm_the_picker_again() {
    for held in [egui::Key::Enter, egui::Key::Space] {
        let ev = |pressed: bool, repeat: bool| egui::Event::Key { key: held, physical_key: None, pressed, repeat, modifiers: egui::Modifiers::NONE };
        let mut h = edit();
        arm(&mut h, "wbPicker");
        tab_to_cursor(&mut h);
        h.app.synthetic.push(ev(true, false));
        h.step();
        assert_eq!(h.app.ui.tool, "", "{held:?}: the pick ended the tool");
        for _ in 0..5 {
            h.app.synthetic.push(ev(true, true));
            h.step();
            assert_eq!(h.app.ui.tool, "", "{held:?}: a key repeat did not arm the picker again");
        }
        h.app.synthetic.push(ev(false, false));
        h.step();
        h.step();
        assert_eq!(h.app.ui.tool, "", "{held:?}: nor did the release");
        assert_focus_on_button(&h, "White Balance Selector");
    }
}

/// #7294: the vignette's center is chosen by keyboard as by a click, and Center on Crop puts it back.
#[test]
fn the_vignettes_center_is_chosen_on_the_photo_and_put_back() {
    let mut h = edit();
    h.app.ui.open_sections = vec!["effects".into()];
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "vignette.amount", "value": -50}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(has(&h, "icon:vignetteCenter"));
    assert!(!has(&h, "button:vignetteCenterReset"), "nothing to put back yet");
    arm(&mut h, "vignetteCenter");
    tab_to_cursor(&mut h);
    key(&mut h, "right", true);
    key(&mut h, "enter", false);
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    let by_keys = develop(&h).vignette.center.expect("a chosen center");
    let r = h.request("engine.execute", json!({"command": "develop.vignetteCenter", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(develop(&h).vignette.center, None);

    // (a drag in progress on the photo ends first, or the pick would be a part of it)
    use crate::panels::detail::Gesture;
    let start = lightcraft_geom::Point::new(0.5, 0.5);
    let shape = lightcraft_develop::MaskShape::Linear { start, end: lightcraft_geom::Point::new(0.5, 0.7) };
    for held in [
        Gesture::Targeted { at: start, acc: 0.0 },
        Gesture::MaskHandle { mask: 1, comp: 0, handle: 0, original_shape: shape },
        Gesture::LensBlurArea { handle: 0, original: lightcraft_develop::FocusArea { center: start, rx: 0.2, ry: 0.2 } },
    ] {
        h.app.run("develop.beginInteraction", json!({"label": "Drag"})).unwrap();
        h.app.gesture = Some(held);
        arm(&mut h, "vignetteCenter");
        assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the drag is finished");
    }
    // a click on the canvas beside the photo chooses nothing, and the picker waits for one on it
    let beside = h.app.image_rect.expect("the photo on screen").left_center() - egui::vec2(12.0, 0.0);
    click_at(&mut h, beside);
    assert_eq!((h.app.ui.tool.as_str(), develop(&h).vignette.center), ("vignetteCenter", None));
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5 + BIG, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    let by_click = develop(&h).vignette.center.expect("a chosen center");
    assert!((by_click.x - by_keys.x).abs() < 0.01 && (by_click.y - by_keys.y).abs() < 0.01, "{by_click:?}, {by_keys:?}");

    let r = h.request("ui.clickWidget", json!({"id": "button:vignetteCenterReset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(develop(&h).vignette.center, None);
    assert!(!has(&h, "button:vignetteCenterReset"));
}
