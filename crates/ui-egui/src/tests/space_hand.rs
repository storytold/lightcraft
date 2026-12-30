//! Headless tests of Space held over a tool on the photo (issue #1895): the view's hand pans and
//! click-zooms while the tool (Remove, a mask brush, Crop) gets neither, a quick tap still toggles
//! the zoom, and a held key's auto-repeat never toggles it again.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{RightPanel, Zoom};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn detail(panel: Option<&str>) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.settings.gpu = false;
    // Space and click zoom go straight to the ratio, not to the camera's focus point
    app.ui.settings.zoom_to_focus = false;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    if let Some(panel) = panel {
        let r = h.request("engine.execute", json!({"command": panel}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.step();
    h
}

fn space(h: &mut Headless, action: &str) {
    let r = h.request("ui.key", json!({"key": "Space", "action": action}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// A point `dx`, `dy` (screen points) from the middle of the canvas, in the normalized image
/// coordinates `ui.pointer` takes: zoomed in, the photo's own middle can be off screen.
fn at(h: &Headless, dx: f32, dy: f32) -> (f32, f32) {
    let (img, canvas) = (h.app.image_rect.unwrap(), h.app.canvas_rect.unwrap());
    let q = canvas.center() + egui::vec2(dx, dy);
    ((q.x - img.left()) / img.width(), (q.y - img.top()) / img.height())
}

/// A drag of 120 × 40 points across the middle of the canvas.
fn drag(h: &mut Headless) {
    let p: Vec<(f32, f32)> = [(0.0, 0.0), (20.0, 5.0), (60.0, 20.0), (120.0, 40.0)].iter().map(|&(x, y)| at(h, x, y)).collect();
    pointer(
        h,
        json!([
            {"kind": "down", "x": p[0].0, "y": p[0].1},
            {"kind": "drag", "x": p[1].0, "y": p[1].1},
            {"kind": "drag", "x": p[2].0, "y": p[2].1},
            {"kind": "drag", "x": p[3].0, "y": p[3].1},
            {"kind": "up", "x": p[3].0, "y": p[3].1}
        ]),
    );
}

fn click(h: &mut Headless, (x, y): (f32, f32)) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]));
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn zoom_in(h: &mut Headless) {
    h.app.run("view.navigate", json!({"zoom": {"percent": 200.0}, "pan": [0.5, 0.5]})).unwrap();
    h.step();
    h.step();
    let (img, canvas) = (h.app.image_rect.unwrap(), h.app.canvas_rect.unwrap());
    assert!(img.width() > canvas.width(), "not zoomed: {img:?} in {canvas:?}");
}

fn hand_shown(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(id, _)| id == "loupe:hand")
}

#[test]
fn a_held_space_toggles_the_zoom_once_however_long_it_repeats() {
    // no tool: the press toggles at once, as before; the key's auto-repeat used to flip it back
    // and forth for as long as it was held
    let mut h = detail(None);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    space(&mut h, "down");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    assert!(h.app.space_hand.is_none(), "no tool: no hand");
    // further presses of a key that is down are the system's auto-repeat
    for _ in 0..3 {
        space(&mut h, "down");
    }
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "a repeat toggled the zoom");
    space(&mut h, "up");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "the release toggled the zoom");
    // the next press is a new one
    space(&mut h, "press");
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
}

#[test]
fn toggle_zoom_given_space_in_the_keymap_takes_the_hand_and_toggles_once() {
    // with Space as Toggle Zoom's own shortcut the Space alias yields to it: the binding gets the
    // same hand over a tool and the same once-per-press
    let mut h = detail(None);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "view.zoomToggle", Some("Space")).unwrap();
    space(&mut h, "down");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    for _ in 0..3 {
        space(&mut h, "down");
    }
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "a repeat toggled the zoom");
    space(&mut h, "up");
    let r = h.request("engine.execute", json!({"command": "panel.remove"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    zoom_in(&mut h);
    space(&mut h, "down");
    assert!(h.app.space_hand.is_some(), "the binding did not take the hand");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "the press zoomed");
    space(&mut h, "up");
}

#[test]
fn space_held_over_the_healing_brush_pans_and_paints_no_spot() {
    let mut h = detail(Some("panel.remove"));
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    zoom_in(&mut h);
    let spots = develop(&h).spots.len();
    let pan = h.app.ui.pan;
    space(&mut h, "down");
    assert!(h.app.space_hand.is_some());
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "the press zoomed");
    pointer(&mut h, json!([{"kind": "move", "x": 0.5, "y": 0.5}]));
    assert!(hand_shown(&h));
    assert_eq!(h.last_cursor, egui::CursorIcon::Grab);
    drag(&mut h);
    assert_eq!(develop(&h).spots.len(), spots, "the drag painted a spot");
    assert_ne!(h.app.ui.pan, pan, "the drag did not pan");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0));
    // letting go after a drag is not a tap: the zoom stays
    space(&mut h, "up");
    assert!(h.app.space_hand.is_none());
    assert!(!hand_shown(&h));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "the release toggled the zoom");
    // the tool has its pointer back: the same drag paints a spot and leaves the view alone
    let pan = h.app.ui.pan;
    drag(&mut h);
    assert_eq!(develop(&h).spots.len(), spots + 1, "the brush did not paint after the release");
    assert_eq!(h.app.ui.pan, pan);
}

#[test]
fn the_space_hand_zooms_at_the_pointer_without_resizing_the_brush_or_toggling_on_release() {
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, vec2};

    for (unit, dy) in [(MouseWheelUnit::Line, 1.0), (MouseWheelUnit::Point, 40.0)] {
        let mut h = detail(Some("panel.remove"));
        zoom_in(&mut h);
        let point = h.app.canvas_rect.unwrap().center() + vec2(60.0, 30.0);
        h.events.push(Event::PointerMoved(point));
        h.step();
        let size = h.app.ui.remove_size;
        let wheel = |source| Event::MouseWheel { unit, delta: vec2(0.0, dy), phase: TouchPhase::Move, source, modifiers: Modifiers::NONE };
        space(&mut h, "down");
        let before = h.app.image_rect.unwrap();
        let anchor = (point - before.min) / before.size();
        h.events.push(wheel(MouseWheelSource::Unknown));
        h.step();
        let after = h.app.image_rect.unwrap();
        assert!(after.width() > before.width(), "{unit:?} did not zoom");
        assert!(((point - after.min) / after.size() - anchor).length() < 0.001, "lost the point under the cursor");
        space(&mut h, "up");
        assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0), "release toggled the zoom");
        assert_eq!(h.app.ui.remove_size, size);
        if unit == MouseWheelUnit::Point {
            h.events.push(wheel(MouseWheelSource::Momentum));
            h.step();
            assert_eq!(h.app.ui.remove_size, size, "momentum resized the brush");
        }
        h.events.push(wheel(MouseWheelSource::Unknown));
        h.step();
        assert!(h.app.ui.remove_size > size, "the wheel did not return to the brush");
        // The brush wheel can still be gliding when Space goes down again.
        let view = (h.app.ui.zoom, h.app.ui.pan);
        space(&mut h, "down");
        assert_eq!((h.app.ui.zoom, h.app.ui.pan), view, "the brush's scroll leaked into the hand");
    }
}

#[test]
fn space_held_click_zooms_to_the_point_clicked_and_back() {
    let mut h = detail(Some("panel.remove"));
    let spots = develop(&h).spots.len();
    space(&mut h, "down");
    pointer(&mut h, json!([{"kind": "move", "x": 0.25, "y": 0.3}]));
    assert_eq!(h.last_cursor, egui::CursorIcon::ZoomIn, "at Fit the hand zooms in");
    click(&mut h, (0.25, 0.3));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    let (u, v) = h.app.ui.pan;
    assert!((u - 0.25).abs() < 0.02 && (v - 0.3).abs() < 0.02, "zoomed to {:?}, not the point clicked", h.app.ui.pan);
    // zoomed in, a click goes back to Fit
    for _ in 0..30 {
        h.step();
    }
    let middle = at(&h, 0.0, 0.0);
    click(&mut h, middle);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    space(&mut h, "up");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the release toggled the zoom");
    assert_eq!(develop(&h).spots.len(), spots, "a click painted a spot");
}

#[test]
fn a_click_down_and_up_within_one_frame_is_not_a_tap() {
    // a real mouse can deliver the press and the release in the same frame: no button is down
    // then, yet the click zoomed, and letting go of Space quickly must not zoom back
    let mut h = detail(Some("panel.remove"));
    space(&mut h, "down");
    pointer(&mut h, json!([{"kind": "move", "x": 0.25, "y": 0.3}]));
    let img = h.app.image_rect.unwrap();
    let pos = egui::pos2(img.left() + 0.25 * img.width(), img.top() + 0.3 * img.height());
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
    }
    // the framework runtime gives each pass at most one press, as its last pointer event (its
    // one-press rule): the release that came with it reaches the next frame
    h.step();
    h.step();
    let zoomed = Zoom::Percent(100.0);
    assert_eq!(h.app.ui.zoom, zoomed, "the click did not zoom");
    space(&mut h, "up");
    assert!(h.app.space_hand.is_none());
    assert_eq!(h.app.ui.zoom, zoomed, "the release toggled the zoom back");
}

#[test]
fn a_tap_over_a_tool_toggles_on_release_and_a_long_hold_does_not() {
    let mut h = detail(Some("panel.remove"));
    let spots = develop(&h).spots.len();
    space(&mut h, "press");
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "a tap did not toggle the zoom");
    assert!(h.app.space_hand.is_none());
    space(&mut h, "down");
    space(&mut h, "up");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "a quick press and release did not toggle back");
    // held a while with no click, then let go: changed one's mind, nothing happens
    space(&mut h, "down");
    let steps = (crate::space_hand::TAP * 60.0).ceil() as usize + 10;
    for _ in 0..steps {
        h.step();
    }
    // the key's auto-repeat in the meantime keeps the hand
    space(&mut h, "down");
    assert!(h.app.space_hand.is_some(), "a repeat ended the hand");
    space(&mut h, "up");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "a long hold toggled the zoom");
    assert_eq!(develop(&h).spots.len(), spots);
}

#[test]
fn space_held_over_a_mask_brush_paints_nothing() {
    let mut h = detail(Some("panel.masking"));
    let r = h.request("ui.clickWidget", json!({"id": "maskNew:brush"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"brushSize": 0.15, "brushFeather": 0.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    zoom_in(&mut h);
    let before = develop(&h);
    let pan = h.app.ui.pan;
    space(&mut h, "down");
    drag(&mut h);
    space(&mut h, "up");
    assert_eq!(develop(&h), before, "the drag painted the mask");
    assert_ne!(h.app.ui.pan, pan, "the drag did not pan");
    assert!(h.app.brush_live.is_none());
}

#[test]
fn space_held_over_the_crop_tool_pans_and_leaves_the_crop() {
    let mut h = detail(Some("panel.crop"));
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.8, 0.9]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    zoom_in(&mut h);
    let before = develop(&h);
    let pan = h.app.ui.pan;
    space(&mut h, "down");
    drag(&mut h);
    space(&mut h, "up");
    assert_eq!(develop(&h), before, "the drag moved the crop");
    assert_ne!(h.app.ui.pan, pan, "the drag did not pan");
}

#[test]
fn space_held_with_a_convert_negative_selector_armed_lends_the_hand() {
    for tool in ["negBase", "negGray"] {
        // the selectors are armed from the Advanced Convert Negative panel, which puts them away otherwise
        let mut h = detail(None);
        h.app.run("develop.negative", json!({"advanced": true})).unwrap();
        h.app.run("panel.negative", json!({})).unwrap();
        h.step();
        h.app.ui.tool = tool.into();
        zoom_in(&mut h);
        assert_eq!(h.app.ui.tool, tool, "the panel put the selector away");
        space(&mut h, "down");
        assert!(h.app.space_hand.is_some(), "{tool}: no hand");
        assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "{tool}: the press zoomed");
        space(&mut h, "up");
    }
}

fn over_brush() -> Headless {
    let mut h = detail(Some("panel.remove"));
    zoom_in(&mut h);
    h.events.push(egui::Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
    h.step();
    h
}

fn scroll(dy: f32, phase: egui::TouchPhase, source: egui::MouseWheelSource) -> egui::Event {
    let unit = if source == egui::MouseWheelSource::Wheel { egui::MouseWheelUnit::Line } else { egui::MouseWheelUnit::Point };
    egui::Event::MouseWheel { unit, delta: egui::vec2(0.0, dy), phase, source, modifiers: egui::Modifiers::NONE }
}

fn key_event(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE }
}

fn space_key(pressed: bool) -> egui::Event {
    key_event(egui::Key::Space, pressed)
}

#[test]
fn the_first_hand_notch_zooms_by_the_same_amount_even_during_a_brush_glide() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let zoom = |after_brush, press_with_notch| {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        if after_brush {
            h.events.push(scroll(-1.0, Move, Wheel));
            h.step();
            assert!(h.app.ui.remove_size < size);
        }
        let size = h.app.ui.remove_size;
        if press_with_notch {
            h.events.push(space_key(true));
        } else {
            space(&mut h, "down");
        }
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        let first = h.app.ui.zoom;
        assert!(matches!(first, Zoom::Percent(p) if p > 200.0));
        for _ in 0..24 {
            h.step();
        }
        assert_eq!(h.app.ui.remove_size, size);
        (first, h.app.ui.zoom)
    };
    for together in [true, false] {
        assert_eq!(zoom(true, together), zoom(false, together));
    }
}

#[test]
fn scrolling_before_space_up_in_one_frame_is_not_a_tap_or_a_brush_edit() {
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    h.events.extend([scroll(1.0, egui::TouchPhase::Move, egui::MouseWheelSource::Wheel), space_key(false)]);
    h.step();
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0), "{:?}", h.app.ui.zoom);
    assert_eq!(h.app.ui.remove_size, size);
    h.events.push(scroll(1.0, egui::TouchPhase::Move, egui::MouseWheelSource::Wheel));
    h.step();
    assert!(h.app.space_hand.is_none());
    assert!(h.app.ui.remove_size > size, "the next notch goes to the brush");
}

// A fresh labelled swipe after the hand pans by its own movement, even in
// the same frame as the tail of the old gesture or a separate wheel turn.
fn check_swipe_pan(h: &mut Headless, dy: f32) {
    let (zoom, before) = (h.app.ui.zoom, h.app.image_rect.unwrap().min);
    h.step();
    let moved = h.app.image_rect.unwrap().min - before;
    assert_eq!(h.app.ui.zoom, zoom);
    assert!((moved - egui::vec2(0.0, dy)).abs().max_elem() <= 1.0, "swipe {dy}, moved {moved:?}");
}

fn hand_momentum(release_first: bool, phase: egui::TouchPhase) {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{Move, Start};
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    for event in [scroll(0.0, Start, Trackpad), scroll(32.0, Move, Trackpad)] {
        h.events.push(event);
        h.step();
    }
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0));
    let end = scroll(0.0, phase, Trackpad);
    let mut events = [end, space_key(false)];
    if release_first {
        events.reverse();
    }
    for event in events {
        h.events.push(event);
        h.step();
    }
    let (pan, zoom) = (h.app.ui.pan, h.app.ui.zoom);
    h.events.extend([scroll(0.0, Start, Momentum), scroll(12.0, Move, Momentum)]);
    h.step();
    assert_eq!(h.app.ui.remove_size, size, "momentum resized the brush");
    assert_eq!(h.app.ui.pan, pan, "momentum panned the photo");
    assert_ne!(h.app.ui.zoom, zoom, "the zoom lost its momentum");
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(4.0, 0.0),
        phase: Move,
        source: Momentum,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    assert_eq!(h.app.ui.pan, pan, "sideways drift at the end of a zoom panned the photo");
    h.events.extend([scroll(0.0, Start, Trackpad), scroll(12.0, Move, Trackpad)]);
    check_swipe_pan(&mut h, 12.0);
    assert_eq!(h.app.ui.remove_size, size);
}

#[test]
fn hand_momentum_after_a_quiet_frame_does_not_pan() {
    hand_momentum(false, egui::TouchPhase::End);
}

#[test]
fn end_and_cancel_after_space_up_do_not_give_momentum_to_the_brush() {
    for phase in [egui::TouchPhase::End, egui::TouchPhase::Cancel] {
        hand_momentum(true, phase);
    }
}

fn trackpad_zoom(panel: &str) -> Headless {
    use egui::{
        MouseWheelSource::Trackpad,
        TouchPhase::{Move, Start},
    };
    let mut h = detail(Some(panel));
    zoom_in(&mut h);
    h.events.push(egui::Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
    space(&mut h, "down");
    h.events.extend([scroll(0.0, Start, Trackpad), scroll(32.0, Move, Trackpad)]);
    h.step();
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0));
    h
}

#[test]
fn a_panel_scroll_cannot_carry_an_earlier_hand_zoom_back_to_the_photo() {
    for panel in ["panel.crop", "panel.remove"] {
        panel_momentum(panel);
    }
}

fn panel_momentum(tool: &str) {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{End, Move, Start};
    let mut h = trackpad_zoom(tool);
    let size = h.app.ui.remove_size;
    h.events.push(scroll(0.0, End, Trackpad));
    h.step();
    space(&mut h, "up");
    let view = (h.app.ui.zoom, h.app.ui.pan);
    let panel = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1;
    h.events.push(egui::Event::PointerMoved(panel.center()));
    h.step();
    h.events.extend([scroll(0.0, Start, Trackpad), scroll(-25.0, Move, Trackpad)]);
    h.step();
    h.events.push(scroll(0.0, End, Trackpad));
    h.step();
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), view, "scrolling the panel moved the photo");
    h.events.push(egui::Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
    h.step();
    h.events.extend([scroll(0.0, Start, Momentum), scroll(-12.0, Move, Momentum)]);
    h.step();
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), view, "panel momentum moved the photo");
    assert_eq!(h.app.ui.remove_size, size, "panel momentum resized the brush");
}

#[test]
fn sideways_trackpad_motion_keeps_the_hand_zoom_until_a_new_gesture() {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{End, Move, Start};
    let mut h = trackpad_zoom("panel.crop");
    let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
    let sideways = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(8.0, 0.0),
        phase: Move,
        source: Trackpad,
        modifiers: egui::Modifiers::NONE,
    };
    h.events.push(sideways.clone());
    h.step();
    h.events.push(scroll(0.0, End, Trackpad));
    h.step();
    h.events.extend([scroll(0.0, Start, Momentum), scroll(12.0, Move, Momentum)]);
    h.step();
    assert_ne!(h.app.ui.zoom, zoom, "sideways drift cancelled the zoom's momentum");
    assert_eq!(h.app.ui.pan, pan, "drift during zoom panned the photo");
    h.events.push(scroll(0.0, End, Momentum));
    h.step();
    let zoom = h.app.ui.zoom;
    h.events.extend([scroll(0.0, Start, Trackpad), sideways]);
    h.step();
    assert_ne!(h.app.ui.pan, pan, "a new horizontal gesture should pan");
    assert_eq!(h.app.ui.zoom, zoom);
}

fn trackpad_move(dx: f32, dy: f32) -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(dx, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn grid_scroll_momentum_does_not_navigate_or_resize_the_brush_on_return() {
    use egui::MouseWheelSource::{Momentum, Trackpad, Wheel};
    use egui::TouchPhase::{End, Move, Start};
    let mut h = trackpad_zoom("panel.remove");
    h.events.push(scroll(0.0, End, Trackpad));
    space(&mut h, "up");

    h.app.ui.thumb_size = 480.0;
    h.app.run("view.photoGrid", json!({})).unwrap();
    let first = h.app.session.visible_cloned()[0].0;
    h.app.run("library.select", json!({"ids": [first]})).unwrap();
    assert!(h.settle(T));
    let grid = h.app.widgets.iter().find(|(id, _)| id == "grid:scroll").unwrap().1;
    h.events.push(egui::Event::PointerMoved(grid.center()));
    h.step();
    let y = h.app.grid_scroll.unwrap();
    h.events.extend([scroll(0.0, Start, Trackpad), scroll(-64.0, Move, Trackpad)]);
    h.step();
    h.events.push(scroll(0.0, End, Trackpad));
    h.step();
    h.step();
    assert!(h.app.grid_scroll.unwrap() > y, "the swipe did not scroll the grid");

    h.app.run("view.detail", json!({})).unwrap();
    if h.app.ui.right != RightPanel::Remove {
        h.app.run("panel.remove", json!({})).unwrap();
    }
    zoom_in(&mut h);
    h.events.push(egui::Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
    h.step();
    let view = (h.app.ui.zoom, h.app.ui.pan);
    let size = h.app.ui.remove_size;
    h.events.extend([scroll(0.0, Start, Momentum), scroll(-24.0, Move, Momentum)]);
    h.step();
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), view, "grid momentum moved the photo");
    assert_eq!(h.app.ui.remove_size, size, "grid momentum resized the brush");
    h.events.push(scroll(1.0, Move, Wheel));
    h.step();
    assert!(h.app.ui.remove_size > size, "a fresh notch did not reach the brush");
}

#[test]
fn hand_zoom_momentum_does_not_spend_the_next_space_tap() {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{End, Move, Start};
    let mut h = trackpad_zoom("panel.remove");
    h.events.push(scroll(0.0, End, Trackpad));
    space(&mut h, "up");

    let zoom = h.app.ui.zoom;
    h.events.extend([scroll(0.0, Start, Momentum), scroll(12.0, Move, Momentum)]);
    h.step();
    assert_ne!(h.app.ui.zoom, zoom, "the preceding zoom lost its momentum");
    h.events.extend([space_key(true), scroll(12.0, Move, Momentum)]);
    h.step();
    h.events.extend([space_key(false), scroll(8.0, Move, Momentum)]);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "momentum prevented the new tap from toggling to Fit");
    h.events.push(scroll(4.0, Move, Momentum));
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the previous gesture restarted after the tap");
}

#[test]
fn horizontal_scroll_and_pinch_before_space_up_navigate_in_the_same_frame() {
    for (event, pinching) in [(trackpad_move(32.0, 0.0), false), (egui::Event::Zoom(1.15), true)] {
        let mut h = over_brush();
        let pan = h.app.ui.pan;
        let size = h.app.ui.remove_size;
        space(&mut h, "down");
        h.events.extend([event, space_key(false)]);
        h.step();
        h.step();
        if pinching {
            assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0), "the pinch did not zoom");
        } else {
            assert_ne!(h.app.ui.pan, pan, "the swipe did not pan");
            assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "the release toggled the zoom");
        }
        assert_eq!(h.app.ui.remove_size, size);
    }
}

#[test]
fn the_space_hand_scroll_zooms_visible_photo_in_the_canvas_margin() {
    use egui::MouseWheelSource::Wheel;
    use egui::TouchPhase::Move;
    for (panel, inset) in [("panel.remove", 12.0), ("panel.crop", 36.0)] {
        let mut h = detail(Some(panel));
        zoom_in(&mut h);
        let canvas = h.app.canvas_rect.unwrap();
        let point = egui::pos2(canvas.left() + inset, canvas.center().y);
        assert!(h.app.image_rect.unwrap().contains(point), "{panel}: no photo under the cursor");
        h.events.push(egui::Event::PointerMoved(point));
        h.step();
        space(&mut h, "down");
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        let zoom = h.app.ui.zoom;
        assert!(matches!(zoom, Zoom::Percent(p) if p > 200.0), "{panel}: the margin did not zoom");
        h.events.push(space_key(false));
        h.step();
        assert!(matches!((zoom, h.app.ui.zoom), (Zoom::Percent(a), Zoom::Percent(b)) if b > a), "{panel}: the glide stopped on release");
    }
}

#[test]
fn a_horizontal_trackpad_pan_stays_a_pan_when_it_drifts_vertically() {
    use egui::MouseWheelSource::Trackpad;
    use egui::TouchPhase::Start;
    let mut h = over_brush();
    let zoom = h.app.ui.zoom;
    space(&mut h, "down");
    h.events.push(scroll(0.0, Start, Trackpad));
    for (dx, dy) in [(20.0, 0.0), (25.0, 1.0), (25.0, 0.0)] {
        let x = h.app.ui.pan.0;
        h.events.push(trackpad_move(dx, dy));
        h.step();
        assert_ne!(h.app.ui.pan.0, x, "({dx}, {dy}) did not pan horizontally");
        assert_eq!(h.app.ui.zoom, zoom, "({dx}, {dy}) zoomed");
    }
    space(&mut h, "up");
    assert_eq!(h.app.ui.zoom, zoom, "the release toggled the zoom");
}

#[test]
fn sideways_wheel_input_during_an_ordinary_zoom_keeps_the_anchor() {
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, vec2};
    let mut h = detail(None);
    zoom_in(&mut h);
    let point = h.app.canvas_rect.unwrap().center() + vec2(60.0, 30.0);
    h.events.push(Event::PointerMoved(point));
    h.step();
    let wheel = |x, y| Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(x, y),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    h.events.push(wheel(0.0, 1.0));
    h.step();
    for events in [vec![wheel(1.0, 0.0)], vec![wheel(0.0, 1.0), wheel(0.0, -1.0)]] {
        let before = h.app.image_rect.unwrap();
        h.events.extend(events);
        h.step();
        let after = h.app.image_rect.unwrap();
        assert!(after.width() > before.width(), "the vertical glide stopped");
        assert!(((point - after.min) / after.size() - (point - before.min) / before.size()).length() < 0.001);
    }
    for _ in 0..30 {
        h.step();
    }
    let pan = h.app.ui.pan;
    h.events.push(wheel(1.0, 0.0));
    h.step();
    assert_ne!(h.app.ui.pan, pan, "horizontal scrolling still pans after the glide");
}

#[test]
fn unlabelled_point_scroll_does_not_spill_from_the_hand_into_the_brush() {
    use egui::{MouseWheelSource::Unknown, TouchPhase::Move};
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(true), scroll(18.0, Move, Unknown)]);
    h.step();
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 200.0));
    h.events.push(space_key(false));
    h.step();
    for dy in [12.0, 6.0, 3.0] {
        h.events.push(scroll(dy, Move, Unknown));
        h.step();
        assert_eq!(h.app.ui.remove_size, size, "unlabelled inertia resized the brush");
    }
    h.time += 0.5;
    h.events.push(scroll(18.0, Move, Unknown));
    h.step();
    assert!(h.app.ui.remove_size > size, "a new scroll belongs to the brush");
}

#[test]
fn the_same_trackpad_swipe_cannot_edit_the_brush_after_space_up() {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{End, Move, Start};
    let mut h = trackpad_zoom("panel.remove");
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(false), scroll(14.0, Move, Trackpad)]);
    h.step();
    assert_eq!(h.app.ui.remove_size, size, "fingers are still down");
    h.events.push(scroll(0.0, End, Trackpad));
    h.step();
    h.events.extend([scroll(0.0, Start, Momentum), scroll(-24.0, Move, Momentum)]);
    h.step();
    assert_eq!(h.app.ui.remove_size, size);
    h.events.extend([scroll(-16.0, Move, Momentum), scroll(0.0, End, Momentum), scroll(0.0, Start, Trackpad), scroll(8.0, Move, Trackpad)]);
    check_swipe_pan(&mut h, 8.0);
    assert_eq!(h.app.ui.remove_size, size);
}

#[test]
fn the_latest_swipe_in_a_frame_chooses_its_own_axis() {
    use egui::{
        MouseWheelSource::Trackpad,
        TouchPhase::{Cancel, End, Start},
    };
    for finish in [End, Cancel] {
        let mut h = trackpad_zoom("panel.remove");
        let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
        h.events.extend([trackpad_move(0.0, 8.0), scroll(0.0, finish, Trackpad), scroll(0.0, Start, Trackpad), trackpad_move(32.0, 0.0)]);
        h.step();
        assert_ne!(h.app.ui.pan.0, pan.0, "the finished zoom swallowed the new pan");
        assert_eq!(h.app.ui.zoom, zoom);
        h.events.push(trackpad_move(20.0, 1.0));
        h.step();
        assert_eq!(h.app.ui.zoom, zoom, "the pan lost its axis");
        let pan = h.app.ui.pan;
        h.events.extend([trackpad_move(8.0, 0.0), scroll(0.0, finish, Trackpad), scroll(0.0, Start, Trackpad), trackpad_move(0.0, 16.0)]);
        h.step();
        assert_ne!(h.app.ui.zoom, zoom, "the finished pan swallowed the new zoom");
        let (x, y) = h.app.ui.pan;
        assert!((x - pan.0).abs() < 0.00001 && (y - pan.1).abs() < 0.00001, "zoom drifted off centre");
    }
}

fn modified_scroll(unit: egui::MouseWheelUnit, dx: f32, dy: f32, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::MouseWheel { unit, delta: egui::vec2(dx, dy), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers }
}

#[test]
fn brush_leaves_sideways_and_option_scroll_to_the_photo() {
    use egui::MouseWheelUnit::{Line, Point};
    for (unit, dx) in [(Line, 1.0), (Point, 16.0)] {
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::ALT] {
            let mut h = over_brush();
            space(&mut h, "down");
            h.time += 0.5;
            space(&mut h, "up");
            let (pan, zoom, size) = (h.app.ui.pan, h.app.ui.zoom, h.app.ui.remove_size);
            h.events.push(modified_scroll(unit, dx, 0.0, modifiers));
            h.step();
            assert_eq!(h.app.ui.pan.0 != pan.0, !modifiers.alt);
            assert_eq!(h.app.ui.pan.1 != pan.1, modifiers.alt);
            assert_eq!((h.app.ui.zoom, h.app.ui.remove_size), (zoom, size));
        }
    }
}

#[test]
fn hand_uses_the_effective_point_scroll_axis() {
    for (dx, dy, modifiers) in [(0.0, 16.0, egui::Modifiers::SHIFT), (16.0, 0.0, egui::Modifiers::ALT)] {
        let mut h = over_brush();
        space(&mut h, "down");
        let (pan, zoom) = (h.app.ui.pan, h.app.ui.zoom);
        h.events.push(modified_scroll(egui::MouseWheelUnit::Point, dx, dy, modifiers));
        h.step();
        assert_eq!(h.app.ui.pan.0 != pan.0, modifiers.shift);
        assert_eq!(h.app.ui.zoom != zoom, modifiers.alt);
    }
}

#[test]
fn opposite_notches_across_space_up_zoom_and_resize_independently() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let run = |both| {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        space(&mut h, "down");
        h.events.extend([scroll(1.0, Move, Wheel), space_key(false)]);
        if both {
            h.events.push(scroll(-1.0, Move, Wheel));
        }
        h.step();
        if both {
            assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON);
        } else {
            assert_eq!(h.app.ui.remove_size, size);
        }
        let first = h.app.ui.zoom;
        assert!(matches!(first, Zoom::Percent(z) if z > 200.0));
        for _ in 0..24 {
            h.step();
        }
        (first, h.app.ui.zoom)
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn the_first_space_press_and_release_can_share_a_frame_with_both_notches() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let run = |together| {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        h.events.push(space_key(true));
        if !together {
            h.step();
        }
        h.events.extend([scroll(1.0, Move, Wheel), space_key(false), scroll(-1.0, Move, Wheel)]);
        h.step();
        assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON);
        let first = h.app.ui.zoom;
        assert!(matches!(first, Zoom::Percent(z) if z > 200.0));
        for _ in 0..24 {
            h.step();
        }
        assert!(h.app.space_hand.is_none());
        (first, h.app.ui.zoom)
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn remapping_space_keeps_both_notches_with_the_brush() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = over_brush();
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "edit.undo", Some("Space")).unwrap();
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(true), scroll(1.0, Move, Wheel), space_key(false), scroll(-1.0, Move, Wheel)]);
    h.step();
    assert!(h.app.space_hand.is_none());
    assert_eq!(h.app.ui.remove_size, size, "the two brush notches should cancel");
}

#[test]
fn a_retained_hand_does_not_take_a_notch_before_the_next_press() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    h.events.extend([scroll(1.0, Move, Wheel), space_key(false)]);
    h.step();
    let zoom = h.app.ui.zoom;
    h.events.extend([scroll(-1.0, Move, Wheel), space_key(true), scroll(1.0, Move, Wheel), space_key(false)]);
    h.step();
    assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON);
    assert!(matches!((zoom, h.app.ui.zoom), (Zoom::Percent(a), Zoom::Percent(b)) if b > a));
}

#[test]
fn a_final_hand_move_before_release_and_finger_lift_cannot_edit_the_brush() {
    use egui::{
        MouseWheelSource::Trackpad,
        TouchPhase::{Cancel, End, Move, Start},
    };
    for finish in [End, Cancel] {
        let mut h = trackpad_zoom("panel.remove");
        let (size, undo) = (h.app.ui.remove_size, h.app.session.undo.len());
        h.events.extend([scroll(14.0, Move, Trackpad), space_key(false), scroll(0.0, finish, Trackpad)]);
        h.step();
        assert_eq!(h.app.ui.remove_size, size);
        assert!(h.app.session.interaction.is_none());
        assert_eq!(h.app.session.undo.len(), undo);
        h.events.extend([scroll(0.0, Start, Trackpad), scroll(14.0, Move, Trackpad)]);
        check_swipe_pan(&mut h, 14.0);
        assert_eq!(h.app.ui.remove_size, size);
        assert_eq!(h.app.session.undo.len(), undo);
    }
}

#[test]
fn labelled_hand_momentum_after_a_fresh_notch_does_not_add_to_the_brush_edit() {
    use egui::{
        MouseWheelSource::{Momentum, Wheel},
        TouchPhase::Move,
    };
    let mut h = trackpad_zoom("panel.remove");
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(false), scroll(-1.0, Move, Wheel), scroll(24.0, Move, Momentum)]);
    h.step();
    assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON);
}

#[test]
fn pressing_space_again_in_one_frame_returns_the_wheel_to_the_hand() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let run = |repress: bool, spot: bool, between: bool| {
        let mut h = over_brush();
        if spot {
            h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
            h.step();
            assert_eq!(h.app.session.active_spot, Some(0));
        }
        space(&mut h, "down");
        let (size, settings, undo) = (h.app.ui.remove_size, develop(&h), h.app.session.undo.len());
        h.events.push(scroll(1.0, Move, Wheel));
        if repress {
            h.events.push(space_key(false));
            if between {
                h.events.push(scroll(-1.0, Move, Wheel));
            }
            h.events.push(space_key(true));
        }
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        let first = h.app.ui.zoom;
        assert!(matches!(first, Zoom::Percent(z) if z > 200.0));
        let expected = if between { size / 1.1 } else { size };
        assert!((h.app.ui.remove_size - expected).abs() < f32::EPSILON);
        assert!(h.app.session.interaction.is_none());
        space(&mut h, "up");
        for _ in 0..24 {
            h.step();
        }
        assert_eq!(develop(&h), settings);
        assert_eq!(h.app.session.undo.len(), undo);
        (first, h.app.ui.zoom)
    };
    for spot in [true, false] {
        let uninterrupted = run(false, spot, false);
        assert_eq!(run(true, spot, false), uninterrupted, "both notches should zoom");
        if !spot {
            assert_eq!(run(true, false, true), uninterrupted, "only the middle notch should resize the brush");
        }
    }
}

#[test]
fn unlabelled_hand_glide_does_not_spend_a_new_tap_or_resize_after_it() {
    use egui::{MouseWheelSource::Unknown, TouchPhase::Move};
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(true), scroll(18.0, Move, Unknown)]);
    h.step();
    h.events.push(space_key(false));
    h.step();
    h.events.extend([space_key(true), scroll(6.0, Move, Unknown)]);
    h.step();
    h.events.extend([scroll(4.0, Move, Unknown), space_key(false)]);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    h.events.push(scroll(2.0, Move, Unknown));
    h.step();
    assert_eq!((h.app.ui.zoom, h.app.ui.remove_size), (Zoom::Fit, size));
    h.time += 0.5;
    h.events.push(scroll(12.0, Move, Unknown));
    h.step();
    assert!(h.app.ui.remove_size > size);
}

fn unknown_move(unit: egui::MouseWheelUnit, dy: f32) -> egui::Event {
    modified_scroll(unit, 0.0, dy, egui::Modifiers::NONE)
}

#[test]
fn unlabelled_line_and_page_glides_do_not_edit_the_brush_or_the_selected_spot() {
    use egui::MouseWheelUnit::{Line, Page};
    for unit in [Line, Page] {
        for spot in [false, true] {
            let mut h = over_brush();
            if spot {
                h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
                h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
                h.step();
                assert_eq!(h.app.session.active_spot, Some(0));
            }
            let (size, settings, undo) = (h.app.ui.remove_size, develop(&h), h.app.session.undo.len());
            space(&mut h, "down");
            h.events.push(unknown_move(unit, 3.0));
            h.step();
            assert!(matches!(h.app.ui.zoom, Zoom::Percent(z) if z > 200.0));
            h.events.push(space_key(false));
            for dy in [2.0, 1.0, 1.0, 0.5, 0.25, 0.125] {
                h.events.push(unknown_move(unit, dy));
                h.step();
                assert_eq!(h.app.ui.remove_size, size, "{unit:?} tail resized brush");
                assert!(h.app.session.interaction.is_none(), "{unit:?} tail started an edit");
                assert_eq!(h.app.session.active_spot, spot.then_some(0));
            }
            // Let egui finish smoothing so the spot overlay is drawn again.
            for _ in 0..32 {
                h.step();
            }
            assert_eq!(develop(&h), settings);
            assert_eq!(h.app.session.undo.len(), undo);
            if spot {
                let pin = h.app.widgets.iter().find(|(id, _)| id == "spotPin:0").unwrap().1;
                assert!(pin.contains(h.app.canvas_rect.unwrap().center()), "{unit:?} {pin:?} {:?}", h.app.canvas_rect);
            }
            h.events.push(unknown_move(unit, 1.0));
            h.step();
            if spot {
                assert!(develop(&h).spots[0].size > settings.spots[0].size, "{unit:?} fresh notch missed the spot");
            } else {
                assert!(h.app.ui.remove_size > size);
            }
        }
    }
}

#[test]
fn a_fresh_unlabelled_reversal_reaches_the_brush_during_the_glide() {
    use egui::MouseWheelUnit::{Line, Page, Point};
    for unit in [Point, Line, Page] {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        h.events.extend([space_key(true), unknown_move(unit, 4.0)]);
        h.step();
        h.events.push(space_key(false));
        h.step();
        h.events.extend([unknown_move(unit, 2.0), unknown_move(unit, -1.0)]);
        h.step();
        assert!(h.app.ui.remove_size < size, "{unit:?} did not isolate the new direction");
    }
}

#[test]
fn unlabelled_release_frame_keeps_inertia_but_returns_a_physical_notch_immediately() {
    use egui::{
        MouseWheelSource::Wheel,
        MouseWheelUnit::{Line, Page},
        TouchPhase::Move,
    };
    for unit in [Line, Page] {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        space(&mut h, "down");
        h.events.extend([unknown_move(unit, 2.0), space_key(false), unknown_move(unit, 0.5)]);
        h.step();
        assert_eq!(h.app.ui.remove_size, size);
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
    }
}

#[test]
fn a_run_of_whole_lines_still_belongs_to_the_hand_on_release() {
    use egui::MouseWheelUnit::Line;
    for release_with_move in [true, false] {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        h.events.extend([space_key(true), unknown_move(Line, 1.0)]);
        h.step();
        if !release_with_move {
            h.events.push(unknown_move(Line, 1.0));
            h.step();
        }
        h.events.push(space_key(false));
        if !release_with_move {
            h.step();
        }
        for _ in 0..3 {
            h.events.push(unknown_move(Line, 1.0));
            h.step();
            assert_eq!(h.app.ui.remove_size, size);
        }
    }
}

#[test]
fn leaving_the_canvas_before_space_up_keeps_the_notch_in_raw_input() {
    use egui::{Event, MouseWheelSource::Wheel, TouchPhase::Move};
    for (gone, spot) in [(false, false), (true, false), (false, true)] {
        let mut h = over_brush();
        if spot {
            h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
            h.step();
        }
        let settings = develop(&h);
        let canvas = h.app.canvas_rect.unwrap();
        let sidebar = canvas.right_center() + egui::vec2(40.0, 0.0);
        let (size, undo) = (h.app.ui.remove_size, h.app.session.undo.len());
        space(&mut h, "down");
        h.time += 0.5;
        let leave = if gone { Event::PointerGone } else { Event::PointerMoved(sidebar) };
        let notch = scroll(-1.0, Move, Wheel);
        h.events.extend([leave, space_key(false), notch.clone()]);
        h.step();
        assert!(h.view.ctx.input(|i| i.raw.events.contains(&notch)), "the hand swallowed the notch");
        assert_eq!(h.app.ui.remove_size, size, "gone={gone} spot={spot}");
        assert_eq!(h.app.session.active_spot, spot.then_some(0));
        assert_eq!(develop(&h), settings);
        assert!(h.app.session.interaction.is_none());
        assert_eq!(h.app.session.undo.len(), undo);
    }
}

#[test]
fn a_labelled_point_wheel_after_space_up_only_resizes_the_brush() {
    use egui::{MouseWheelSource::Wheel, MouseWheelUnit::Point, TouchPhase::Move};
    let run = |both| {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        let line = h.view.ctx.options(|o| o.input_options.line_scroll_speed);
        space(&mut h, "down");
        h.events.extend([scroll(1.0, Move, Wheel), space_key(false)]);
        if both {
            h.events.push(egui::Event::MouseWheel {
                unit: Point,
                delta: egui::vec2(0.0, -line),
                phase: Move,
                source: Wheel,
                modifiers: egui::Modifiers::NONE,
            });
        }
        h.step();
        let expected = if both { size / 1.1 } else { size };
        assert!((h.app.ui.remove_size - expected).abs() < f32::EPSILON);
        let first = h.app.ui.zoom;
        assert!(matches!(first, Zoom::Percent(z) if z > 200.0));
        for _ in 0..24 {
            h.step();
        }
        (first, h.app.ui.zoom)
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn shift_during_an_unlabelled_glide_is_not_itself_a_new_gesture() {
    use egui::{
        Modifiers,
        MouseWheelUnit::{Line, Page},
    };
    for unit in [Line, Page] {
        let mut h = over_brush();
        let (size, feather) = (h.app.ui.remove_size, h.app.ui.remove_feather);
        space(&mut h, "down");
        let start = h.time;
        h.events.push(unknown_move(unit, 2.0));
        h.step();
        space(&mut h, "up");
        let shift = modified_scroll(unit, 0.0, 1.0, Modifiers::SHIFT);
        h.time = start + 0.149;
        h.events.push(shift.clone());
        h.step();
        assert_eq!((h.app.ui.remove_size, h.app.ui.remove_feather), (size, feather));
        h.time = start + 0.149 + 0.151;
        h.events.push(shift);
        h.step();
        assert_eq!((h.app.ui.remove_size, h.app.ui.remove_feather), (size, feather + 5.0));
    }
}

#[test]
fn a_change_of_unit_returns_same_direction_unknown_input_to_the_brush_immediately() {
    use egui::MouseWheelUnit::{Line, Page, Point};
    for unit in [Line, Page] {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        space(&mut h, "down");
        h.events.push(unknown_move(Point, 12.0));
        h.step();
        space(&mut h, "up");
        h.events.push(unknown_move(unit, 1.0));
        h.step();
        assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
    }
}

#[test]
fn a_hand_glide_crossing_the_sidebar_cannot_edit_the_brush_or_spot_on_return() {
    use egui::{
        Event::PointerMoved,
        MouseWheelUnit::{Line, Page, Point},
    };
    for unit in [Line, Page, Point] {
        for spot in [true, false] {
            let mut h = over_brush();
            if spot {
                h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
                h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
                h.step();
            }
            let canvas = h.app.canvas_rect.unwrap().center();
            let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
            let (size, settings, undo) = (h.app.ui.remove_size, develop(&h), h.app.session.undo.len());
            space(&mut h, "down");
            let start = h.time;
            h.events.push(unknown_move(unit, 3.0));
            h.step();
            h.events.push(space_key(false));
            h.step();
            let view = (h.app.ui.zoom, h.app.ui.pan);
            h.time = start + 0.1;
            h.events.extend([PointerMoved(sidebar), unknown_move(unit, 2.0)]);
            h.step();
            assert_eq!((h.app.ui.zoom, h.app.ui.pan), view);
            // Within 150 ms of the panel move but not of the last move over the photo.
            h.time = start + 0.2;
            h.events.extend([PointerMoved(canvas), unknown_move(unit, 0.5)]);
            h.step();
            assert_eq!(develop(&h), settings);
            assert_eq!(h.app.ui.remove_size, size, "{unit:?} spot={spot}");
            assert!(h.app.session.interaction.is_none());
            assert_eq!(h.app.session.active_spot, spot.then_some(0));
            for _ in 0..32 {
                h.step();
            }
            assert_eq!(develop(&h), settings);
            assert_eq!(h.app.session.undo.len(), undo);
            h.events.push(unknown_move(unit, 1.0));
            h.step();
            if spot {
                assert!(develop(&h).spots[0].size > settings.spots[0].size);
            } else {
                assert!(h.app.ui.remove_size > size);
            }
        }
    }
}

#[test]
fn a_release_notch_stays_on_the_spot_before_the_pointer_moves() {
    let mut h = over_brush();
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    for x in [0.45, 0.55] {
        h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
    }
    h.step();
    let [a, b] = ["spotPin:0", "spotPin:1"].map(|pin| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center());
    h.events.push(egui::Event::PointerMoved(a));
    h.step();
    let before = develop(&h);
    space(&mut h, "down");
    h.time += 0.5;
    h.events.extend([space_key(false), scroll(1.0, egui::TouchPhase::Move, egui::MouseWheelSource::Wheel), egui::Event::PointerMoved(b)]);
    h.step();
    let after = develop(&h);
    assert_eq!(after.spots[1], before.spots[1], "the later pointer position stole the notch");
    assert!(after.spots[0].size > before.spots[0].size);
    assert_eq!(h.app.session.active_spot, Some(0));
}

#[test]
fn a_release_notch_after_hand_zoom_hits_the_spot_now_under_the_pointer() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = detail(Some("panel.remove"));
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    h.app.run("view.navigate", json!({"zoom": {"percent": 50.0}, "pan": [0.5, 0.5]})).unwrap();
    h.step();
    // Zooming about a point to the left brings A to B's former position.
    for dx in [120.0, 169.0] {
        let (x, y) = at(&h, dx, 0.0);
        h.app.run("spot.add", json!({"mode": "heal", "points": [[x, y]], "size": 0.002, "source": [0.0, 0.12]})).unwrap();
    }
    let canvas = h.app.canvas_rect.unwrap();
    h.events.push(PointerMoved(canvas.center() - egui::vec2(240.0, 0.0)));
    h.step();
    let pins = |h: &Headless| ["spotPin:0", "spotPin:1"].map(|pin| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center());
    let [a, b] = pins(&h);
    assert!(a.distance(b) > 40.0);
    let before = develop(&h);
    let undo = h.app.session.undo.len();
    space(&mut h, "down");
    h.events.push(scroll(2.0, Move, Wheel));
    h.step();
    let sidebar = canvas.right_center() + egui::vec2(40.0, 0.0);
    h.events.extend([PointerMoved(b), space_key(false), scroll(1.0, Move, Wheel), PointerMoved(sidebar)]);
    h.step();
    let [new_a, new_b] = pins(&h);
    assert!(new_a.distance(b) < 2.0 && new_b.distance(b) > 40.0);
    let after = develop(&h);
    assert_eq!(after.spots[1], before.spots[1], "the pre-zoom outline stole the notch");
    assert!(after.spots[0].size > before.spots[0].size);
    h.time += 0.7;
    h.step();
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).spots, before.spots);
}

#[test]
fn a_notch_before_space_down_is_not_hand_input_when_space_stays_down() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    for during in [false, true] {
        let mut h = over_brush();
        let size = h.app.ui.remove_size;
        let zoom = h.app.ui.zoom;
        h.events.extend([scroll(-1.0, Move, Wheel), space_key(true)]);
        if during {
            h.events.push(scroll(1.0, Move, Wheel));
        }
        h.step();
        assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON);
        if during {
            assert!(matches!((zoom, h.app.ui.zoom), (Zoom::Percent(a), Zoom::Percent(b)) if b > a));
        } else {
            assert_eq!(h.app.ui.zoom, zoom);
        }
        h.events.push(space_key(false));
        h.step();
        assert_eq!(h.app.ui.zoom == Zoom::Fit, !during);
    }
}

#[test]
fn a_notch_before_space_down_uses_the_final_hover_in_its_frame() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for held in [false, true] {
        let mut h = detail(Some("panel.remove"));
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        for x in [0.33, 0.57] {
            h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
        }
        h.app.run("spot.select", json!({"index":0})).unwrap();
        h.step();
        let [a, b] = ["spotPin:0", "spotPin:1"].map(|pin| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center());
        h.events.push(PointerMoved(a));
        h.step();
        let before = develop(&h);
        let undo = h.app.session.undo.len();
        h.events.extend([scroll(1.0, Move, Wheel), space_key(true)]);
        if !held {
            h.events.push(space_key(false));
        }
        h.events.push(PointerMoved(b));
        h.step();
        let after = develop(&h);
        assert_eq!(after.spots[0], before.spots[0]);
        assert!(after.spots[1].size > before.spots[1].size);
        assert_eq!(h.app.session.active_spot, Some(1));
        if held {
            h.events.push(space_key(false));
        }
        h.time += 0.7;
        h.step();
        assert_eq!(h.app.session.undo.len(), undo + 1);
        h.app.run("edit.undo", json!({})).unwrap();
        assert_eq!(develop(&h).spots, before.spots);
    }
}

#[test]
fn returning_from_the_sidebar_does_not_redirect_a_release_notch() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for on_photo in [false, true] {
        let mut h = detail(Some("panel.remove"));
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        for x in [0.33, 0.57] {
            h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
        }
        let sidebar = h.app.canvas_rect.unwrap().right_center() + egui::vec2(40.0, 0.0);
        h.events.push(PointerMoved(sidebar));
        h.step();
        space(&mut h, "down");
        h.time += 0.5;
        let before = develop(&h);
        let [a, b] = ["spotPin:0", "spotPin:1"].map(|pin| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center());
        if on_photo {
            h.events.push(PointerMoved(a));
        }
        h.events.extend([space_key(false), scroll(1.0, Move, Wheel), PointerMoved(b)]);
        h.step();
        let after = develop(&h);
        assert_eq!(after.spots[1], before.spots[1]);
        if on_photo {
            assert!(after.spots[0].size > before.spots[0].size);
        } else {
            assert_eq!(after.spots, before.spots);
        }
    }
}

#[test]
fn a_notch_before_space_down_still_requires_hover_at_frame_end() {
    use egui::{Event, MouseWheelSource::Wheel, TouchPhase::Move};
    for (leave, after) in [(true, false), (true, true), (false, false)] {
        let mut h = detail(Some("panel.remove"));
        let canvas = h.app.canvas_rect.unwrap();
        h.events.push(Event::PointerMoved(canvas.center()));
        h.step();
        let size = h.app.ui.remove_size;
        let first = scroll(1.0, Move, Wheel);
        h.events.extend([first.clone(), space_key(true), space_key(false)]);
        if after {
            h.events.extend([scroll(-1.0, Move, Wheel), Event::PointerGone]);
        } else if leave {
            h.events.push(Event::PointerMoved(canvas.right_center() + egui::vec2(40.0, 0.0)));
        }
        h.step();
        assert!(!h.view.ctx.input(|i| i.raw.events.contains(&first)), "the photo notch leaked to another control");
        h.step();
        assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
        let expected = if after {
            size / 1.1
        } else if leave {
            size
        } else {
            size * 1.1
        };
        assert!((h.app.ui.remove_size - expected).abs() < f32::EPSILON);
    }
}

#[test]
fn a_release_notch_cannot_switch_between_remove_and_the_mask_brush() {
    use egui::{Event::PointerMoved, Key, MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = detail(Some("panel.masking"));
    for id in ["maskNew:brush", "icon:remove"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    let canvas = h.app.canvas_rect.unwrap();
    let size = h.app.ui.brush_size;
    h.events.push(PointerMoved(canvas.center()));
    h.step();
    space(&mut h, "down");
    h.time += 0.5;
    // H closes Remove and restores the previous Masking brush before the tool pass.
    h.events.extend([
        space_key(false),
        scroll(1.0, Move, Wheel),
        PointerMoved(canvas.right_center() + egui::vec2(40.0, 0.0)),
        key_event(Key::H, true),
        key_event(Key::H, false),
    ]);
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    assert_eq!(h.app.ui.tool, "brush");
    assert_eq!(h.app.ui.brush_size, size);
}

#[test]
fn a_release_notch_cannot_use_an_outline_moved_by_keyboard() {
    use egui::{Event, Key, Modifiers, MouseWheelSource::Wheel, TouchPhase::Move};
    for (handle, pin) in [("spot:0:target", "spotPin:0"), ("spot:0:source", "spotSource:0")] {
        let mut h = detail(Some("panel.remove"));
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        h.app.run("spot.add", json!({"mode":"heal", "points":[[0.5,0.5]], "size":0.005, "source":[0.0,0.2]})).unwrap();
        h.step();
        let position = |h: &Headless| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center();
        let old = position(&h);
        let before = develop(&h);
        h.events.push(Event::PointerMoved(old));
        h.step();
        space(&mut h, "down");
        h.view.ctx.memory_mut(|m| m.request_focus(crate::canvas_keys::id(handle)));
        h.step();
        h.time += 0.5;
        h.events.push(Event::ModifiersChanged(Modifiers::SHIFT));
        for pressed in [true, false] {
            h.events.push(Event::Key { key: Key::ArrowDown, physical_key: None, pressed, repeat: false, modifiers: Modifiers::SHIFT });
        }
        h.step();
        let moved = develop(&h);
        assert_ne!(before.spots, moved.spots);
        let sidebar = h.app.canvas_rect.unwrap().right_center() + egui::vec2(40.0, 0.0);
        h.events.extend([Event::ModifiersChanged(Modifiers::NONE), space_key(false), scroll(1.0, Move, Wheel), Event::PointerMoved(sidebar)]);
        h.step();
        assert!(position(&h).distance(old) > 20.0);
        assert_eq!(develop(&h).spots, moved.spots);
        h.app.run("edit.undo", json!({})).unwrap();
        assert_eq!(develop(&h).spots, before.spots);
    }
}

#[test]
fn a_release_notch_cannot_resize_the_spot_that_replaces_a_deleted_one() {
    use egui::{Event::PointerMoved, Key::Delete, MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = detail(Some("panel.remove"));
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    for x in [0.33, 0.57] {
        h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
    }
    h.app.run("spot.select", json!({"index":0})).unwrap();
    h.step();
    let a = h.app.widgets.iter().find(|(id, _)| id == "spotPin:0").unwrap().1.center();
    h.events.push(PointerMoved(a));
    h.step();
    let before = develop(&h);
    let undo = h.app.session.undo.len();
    let sidebar = h.app.canvas_rect.unwrap().right_center() + egui::vec2(40.0, 0.0);
    space(&mut h, "down");
    h.time += 0.5;
    h.events.extend([space_key(false), scroll(1.0, Move, Wheel), PointerMoved(sidebar), key_event(Delete, true), key_event(Delete, false)]);
    h.step();
    h.time += 0.7;
    h.step();
    assert_eq!(develop(&h).spots, before.spots[1..]);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).spots, before.spots);
}

#[test]
fn consecutive_hand_zooms_keep_each_released_notch_on_the_spot() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = over_brush();
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    h.app.run("spot.add", json!({"mode":"heal", "points":[[0.5,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
    h.step();
    let before = develop(&h);
    for _ in 0..2 {
        let size = develop(&h).spots[0].size;
        h.events.extend([space_key(true), scroll(1.0, Move, Wheel), space_key(false), scroll(1.0, Move, Wheel)]);
        h.step();
        assert!(develop(&h).spots[0].size > size);
    }
    h.time += 0.7;
    h.step();
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).spots, before.spots);
}

#[test]
fn a_release_notch_cannot_use_an_outline_from_before_a_crop_change() {
    use egui::{Event::PointerMoved, Key, MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = detail(Some("panel.remove"));
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    h.app.run("crop.set", json!({"rect":[0.15,0.2,0.75,0.8]})).unwrap();
    h.app.run("spot.add", json!({"mode":"heal", "points":[[0.33,0.5]], "size":0.02, "source":[0.0,0.2]})).unwrap();
    h.step();
    let pin = |h: &Headless| h.app.widgets.iter().find(|(id, _)| id == "spotPin:0").unwrap().1.center();
    let old = h.app.image_rect.unwrap();
    let a = pin(&h);
    h.events.push(PointerMoved(a));
    h.step();
    let original = develop(&h);
    for key in [Key::C, Key::X] {
        h.events.extend([key_event(key, true), key_event(key, false)]);
        h.step();
    }
    let cropped = develop(&h);
    assert_ne!(cropped.crop, original.crop);
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    // Zoom on the first frame back in Remove skips drawing the new outlines.
    h.events.extend([key_event(Key::H, true), key_event(Key::H, false), scroll(1.0, Move, Wheel)]);
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    let stale = egui::emath::RectTransform::from_to(old, h.app.image_rect.unwrap()) * a;
    let sidebar = h.app.canvas_rect.unwrap().right_center() + egui::vec2(40.0, 0.0);
    h.events.extend([PointerMoved(stale), space_key(false), scroll(1.0, Move, Wheel), PointerMoved(sidebar)]);
    h.step();
    assert!(pin(&h).distance(stale) > 24.0);
    assert_eq!(develop(&h).spots, cropped.spots);
    assert_eq!(h.app.ui.remove_size, size);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).crop, original.crop);
}

#[test]
fn leaving_after_a_release_notch_keeps_the_brush_adjustment() {
    let mut h = over_brush();
    let sidebar = h.app.canvas_rect.unwrap().right_center() + egui::vec2(40.0, 0.0);
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    h.time += 0.5;
    h.events.extend([space_key(false), scroll(1.0, egui::TouchPhase::Move, egui::MouseWheelSource::Wheel), egui::Event::PointerMoved(sidebar)]);
    h.step();
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
}

#[test]
fn fresh_panel_input_ends_the_old_hand_contact() {
    use egui::{Event::PointerMoved, MouseWheelUnit::Line};
    let mut h = over_brush();
    let canvas = h.app.canvas_rect.unwrap().center();
    let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
    let size = h.app.ui.remove_size;
    space(&mut h, "down");
    h.events.push(unknown_move(Line, 3.0));
    h.step();
    h.events.extend([space_key(false), PointerMoved(sidebar), unknown_move(Line, -2.0)]);
    h.step();
    h.events.extend([PointerMoved(canvas), unknown_move(Line, 1.0)]);
    h.step();
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
}

#[test]
fn a_release_notch_cannot_edit_the_next_photo() {
    use egui::{Event, Key, Modifiers, MouseWheelSource::Wheel, PointerButton, TouchPhase::Move};
    for filmstrip in [false, true] {
        let mut h = over_brush();
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        let ids = h.app.session.visible_cloned();
        let (a, b) = (ids[0], ids[1]);
        for (id, size) in [(b, 0.03), (a, 0.04)] {
            h.app.run("library.select", json!({"ids": [id.0]})).unwrap();
            h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": size, "source": [0.0, 0.2]})).unwrap();
            h.step();
        }
        zoom_in(&mut h);
        h.events.push(Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
        h.step();
        space(&mut h, "down");
        h.time += 0.5;
        let before = [a, b].map(|id| h.app.session.develop_of(id).unwrap());
        let undo = h.app.session.undo.len();
        h.events.extend([space_key(false), scroll(1.0, Move, Wheel)]);
        if filmstrip {
            let film = format!("film:{}", b.0);
            let pos = h.app.widgets.iter().find(|(id, _)| id == &film).unwrap().1.center();
            h.events.push(Event::PointerMoved(pos));
            for pressed in [true, false] {
                h.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            }
            // The click completes next frame. The notch still belongs to A.
            h.step();
            assert_eq!(h.app.session.active(), Some(a));
            assert!(develop(&h).spots[0].size > before[0].spots[0].size);
        } else {
            // The shortcut changes the photo before the brush sees the notch.
            h.events.push(Event::Key {
                key: Key::ArrowRight,
                physical_key: Some(Key::ArrowRight),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
        h.step();
        assert_eq!(h.app.session.active(), Some(b));
        assert_eq!(develop(&h).spots, before[1].spots);
        if !filmstrip {
            assert_eq!(h.app.session.develop_of(a).unwrap().spots, before[0].spots);
            assert!(h.app.session.interaction.is_none());
            h.time += 0.6;
            h.step();
            assert_eq!(h.app.session.undo.len(), undo);
        }
    }
}

#[test]
fn leaving_the_navigator_only_applies_notches_over_the_photo() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for (release, on_photo) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut h = over_brush();
        let nav = h.app.widgets.iter().find(|(id, _)| id == "canvas:navigator").unwrap().1.center();
        h.events.push(PointerMoved(nav));
        h.step();
        if release {
            space(&mut h, "down");
            h.time += 0.5;
            h.events.push(space_key(false));
        }
        let (size, zoom) = (h.app.ui.remove_size, h.app.ui.zoom);
        let mut turn = [PointerMoved(h.app.canvas_rect.unwrap().center()), scroll(1.0, Move, Wheel)];
        if !on_photo {
            turn.reverse();
        }
        h.events.extend(turn);
        if !release {
            h.events.push(space_key(true));
        }
        h.step();
        assert_eq!(h.app.ui.zoom, zoom, "release={release}, on_photo={on_photo}");
        let expected = if on_photo { size * 1.1 } else { size };
        assert!((h.app.ui.remove_size - expected).abs() < f32::EPSILON, "release={release}, on_photo={on_photo}");
    }
}

#[test]
fn a_release_notch_over_the_navigator_is_not_a_brush_edit() {
    use egui::{Event, MouseWheelSource::Wheel, TouchPhase::Move};
    for move_first in [true, false] {
        let mut h = over_brush();
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.02, "source": [0.0, 0.2]})).unwrap();
        h.step();
        let pin = h.app.widgets.iter().find(|(id, _)| id == "spotPin:0").unwrap().1.center();
        h.events.push(Event::PointerMoved(pin));
        h.step();
        space(&mut h, "down");
        h.time += 0.5;
        let nav = h.app.widgets.iter().find(|(id, _)| id == "canvas:navigator").unwrap().1;
        let (size, settings, undo) = (h.app.ui.remove_size, develop(&h), h.app.session.undo.len());
        let notch = scroll(1.0, Move, Wheel);
        if move_first {
            h.events.extend([Event::PointerMoved(nav.center()), space_key(false), notch.clone()]);
            h.step();
            assert_eq!(h.app.ui.remove_size, size);
            assert_eq!(h.app.session.active_spot, Some(0));
            assert_eq!(develop(&h), settings);
            assert!(h.app.session.interaction.is_none());
            assert_eq!(h.app.session.undo.len(), undo);
            assert!(h.view.ctx.input(|i| i.raw.events.contains(&notch)));
        } else {
            // Moving onto the Navigator after a notch over the photo must keep that edit.
            h.events.extend([space_key(false), notch, Event::PointerMoved(nav.center())]);
            h.step();
            assert!(develop(&h).spots[0].size > settings.spots[0].size);
        }
    }
}

#[test]
fn a_zero_trackpad_start_does_not_swallow_an_ordinary_brush_notch() {
    use egui::{
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{Move, Start},
    };
    let mut h = over_brush();
    let (size, zoom, pan) = (h.app.ui.remove_size, h.app.ui.zoom, h.app.ui.pan);
    h.events.extend([scroll(1.0, Move, Wheel), scroll(0.0, Start, Trackpad)]);
    h.step();
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan));
    h.events.push(trackpad_move(24.0, 0.0));
    h.step();
    assert_ne!(h.app.ui.pan.0, pan.0);
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
}

#[test]
fn consecutive_hand_zooms_follow_the_newly_selected_spot_and_its_source() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = detail(Some("panel.remove"));
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    let image = h.app.image_rect.unwrap();
    let radius = 0.052 * image.width() / image.size().max_elem();
    for (x, dy) in [(0.42, 0.2), (0.5, -0.2)] {
        h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":radius, "source":[0.0,dy]})).unwrap();
    }
    h.app.run("spot.select", json!({"index":0})).unwrap();
    h.events.push(PointerMoved(h.app.image_rect.unwrap().center()));
    h.step();
    let before = develop(&h);
    let undo = h.app.session.undo.len();
    // Only B, then both spots (closer to A), then B's source. Zoom skips the overlay redraw.
    for (x, y) in [(0.5, 0.5), (0.455, 0.5), (0.5, 0.3)] {
        let q = h.app.image_rect.unwrap().lerp_inside(egui::vec2(x, y));
        let size = develop(&h).spots[1].size;
        h.events.extend([PointerMoved(q), space_key(true), scroll(1.0, Move, Wheel), space_key(false), scroll(1.0, Move, Wheel)]);
        h.step();
        let after = develop(&h);
        assert_eq!(h.app.session.active_spot, Some(1), "at {x}, {y}");
        assert_eq!(after.spots[0], before.spots[0]);
        assert!(after.spots[1].size > size);
    }
    h.time += 0.7;
    h.step();
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(develop(&h).spots, before.spots);
}

#[test]
fn the_next_notch_uses_the_visible_spots_at_their_new_positions() {
    use crate::state::ToolOverlay::{Always, Never, Selected};
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for (mode, old, target) in
        [(Never, false, false), (Selected, false, true), (Selected, false, false), (Always, true, false), (Always, false, false)]
    {
        let mut h = detail(Some("panel.remove"));
        h.app.ui.tool_overlay = Always;
        for x in [0.3, 0.5] {
            h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.009, "source":[0.0,-0.2]})).unwrap();
        }
        h.app.run("spot.select", json!({"index":0})).unwrap();
        let image = h.app.image_rect.unwrap();
        h.events.push(PointerMoved(image.center()));
        h.step();
        // Zoom skips the overlay. The release notch selects B and exposes its source.
        let previous = image.lerp_inside(egui::vec2(0.5, 0.3));
        h.events.extend([space_key(true), scroll(4.0, Move, Wheel), space_key(false), scroll(1.0, Move, Wheel)]);
        h.step();
        assert_eq!(h.app.session.active_spot, Some(1));
        let before = develop(&h);
        let image = h.app.image_rect.unwrap();
        let source = image.lerp_inside(egui::vec2(0.5, 0.3));
        assert!(source.distance(previous) > 20.0);
        let q = if target {
            image.lerp_inside(egui::vec2(0.3, 0.5))
        } else if old {
            previous
        } else {
            source
        };
        h.events.push(PointerMoved(q));
        if mode != Always {
            h.app.run("view.toolOverlay", json!({"mode":mode.name()})).unwrap();
            h.events.extend([space_key(true), scroll(1.0, Move, Wheel), space_key(false)]);
        } else if !old {
            // A simultaneous pinch skips the overlay for one more direct notch.
            h.events.push(egui::Event::Zoom(1.15));
        }
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        let after = develop(&h);
        assert_eq!(after.spots[0], before.spots[0]);
        if mode == Never || target || old {
            assert_eq!(after.spots[1], before.spots[1]);
        } else {
            assert!(after.spots[1].size > before.spots[1].size);
            if mode == Always {
                let current = h.app.image_rect.unwrap().lerp_inside(egui::vec2(0.5, 0.3));
                h.events.extend([PointerMoved(current), scroll(1.0, Move, Wheel)]);
                h.step();
                assert!(develop(&h).spots[1].size > after.spots[1].size);
            }
        }
    }
}

#[test]
fn a_wheel_notch_after_release_leaves_labelled_momentum_with_the_hand() {
    use egui::{
        MouseWheelSource::{Momentum, Trackpad, Wheel},
        TouchPhase::{End, Move, Start},
    };
    for later in [false, true] {
        for spot in [false, true] {
            let mut h = over_brush();
            if spot {
                h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
                h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
                h.step();
            }
            space(&mut h, "down");
            h.events.extend([scroll(0.0, Start, Trackpad), scroll(32.0, Move, Trackpad)]);
            h.step();
            h.events.extend([scroll(0.0, End, Trackpad), space_key(false)]);
            h.step();
            let size = |h: &Headless| if spot { develop(h).spots[0].size } else { f64::from(h.app.ui.remove_size) };
            let (before, zoom, pan) = (size(&h), h.app.ui.zoom, h.app.ui.pan);
            h.events.push(scroll(-1.0, Move, Wheel));
            if later {
                h.step();
                assert!(size(&h) < before);
            }
            h.events.extend([scroll(0.0, Start, Momentum), scroll(24.0, Move, Momentum)]);
            h.step();
            assert!((size(&h) - before / 1.1).abs() < f64::from(f32::EPSILON), "spot={spot}, later={later}");
            assert!(matches!((zoom, h.app.ui.zoom), (Zoom::Percent(a), Zoom::Percent(b)) if b > a));
            assert_eq!(h.app.ui.pan, pan);
            let edited = size(&h);
            h.events.extend([scroll(12.0, Move, Momentum), scroll(0.0, End, Momentum)]);
            h.step();
            assert_eq!(size(&h), edited);
            h.events.extend([scroll(0.0, Start, Trackpad), scroll(16.0, Move, Trackpad)]);
            check_swipe_pan(&mut h, 16.0);
            assert_eq!(size(&h), edited);
        }
    }
}

#[test]
fn a_sidebar_notch_during_the_hold_neither_navigates_nor_spends_a_tap() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for panel in ["panel.remove", "panel.crop"] {
        for tap in [false, true] {
            for release_in_batch in [true, false] {
                let mut h = detail(Some(panel));
                zoom_in(&mut h);
                let center = h.app.canvas_rect.unwrap().center();
                let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
                h.events.push(PointerMoved(center));
                h.step();
                space(&mut h, "down");
                if !tap {
                    h.time += 0.5;
                }
                let (size, zoom) = (h.app.ui.remove_size, h.app.ui.zoom);
                h.events.extend([PointerMoved(sidebar), scroll(1.0, Move, Wheel), PointerMoved(center)]);
                if !release_in_batch {
                    h.step();
                    assert_eq!(h.app.ui.zoom, zoom);
                }
                h.events.push(space_key(false));
                h.step();
                h.step();
                assert_eq!(h.app.ui.zoom, if tap { Zoom::Fit } else { zoom }, "{panel}, tap={tap}, release_in_batch={release_in_batch}");
                assert_eq!(h.app.ui.remove_size, size);
            }
        }
    }
}

#[test]
fn logic_only_replay_applies_a_captured_notch_once() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    let mut h = over_brush();
    space(&mut h, "down");
    h.time += 0.5;
    let size = h.app.ui.remove_size;
    let mut raw = egui::RawInput { events: vec![space_key(false), scroll(1.0, Move, Wheel)], ..Default::default() };
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().occluded = Some(true);
    for _ in 0..2 {
        h.app.raw_input_hook(&h.view.ctx, &mut raw);
        let _ = h.view.ctx.run_logic(&raw, |ctx| h.app.logic(ctx));
        assert_eq!(h.app.ui.remove_size, size);
    }
    h.events.extend(raw.events);
    h.step();
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
    let resized = h.app.ui.remove_size;
    h.step();
    assert_eq!(h.app.ui.remove_size, resized);
}

#[test]
fn a_zero_move_cannot_hide_a_reversal_after_space_up() {
    use egui::{MouseWheelSource::Unknown, TouchPhase::Move};
    let mut h = over_brush();
    let size = h.app.ui.remove_size;
    h.events.extend([space_key(true), scroll(18.0, Move, Unknown)]);
    h.step();
    h.events.push(space_key(false));
    h.step();
    h.events.push(scroll(0.0, Move, Unknown));
    h.step();
    assert_eq!(h.app.ui.remove_size, size);
    h.events.push(scroll(-12.0, Move, Unknown));
    h.step();
    assert!(h.app.ui.remove_size < size);
}

#[test]
fn a_glide_before_a_new_trackpad_start_does_not_spend_a_space_tap() {
    use egui::{
        MouseWheelSource::Trackpad,
        TouchPhase::{Move, Start},
    };
    for release_now in [true, false] {
        for moved in [false, true] {
            let mut h = trackpad_zoom("panel.remove");
            let size = h.app.ui.remove_size;
            h.events.push(space_key(false));
            h.step();
            h.events.push(space_key(true));
            h.step();
            h.events.extend([scroll(6.0, Move, Trackpad), scroll(0.0, Start, Trackpad)]);
            if moved {
                h.events.push(scroll(16.0, Move, Trackpad));
            }
            if !release_now {
                h.step();
            }
            h.events.push(space_key(false));
            h.step();
            assert_eq!(h.app.ui.zoom == Zoom::Fit, !moved, "release_now={release_now}, moved={moved}");
            assert_eq!(h.app.ui.remove_size, size);
        }
    }
}

#[test]
fn a_glide_across_the_sidebar_does_not_add_momentum_to_a_fresh_notch() {
    use egui::{
        Event::PointerMoved,
        MouseWheelSource::{Momentum, Trackpad, Wheel},
        TouchPhase::{End, Move, Start},
    };
    for spot in [false, true] {
        for lifted in [false, true] {
            let mut h = over_brush();
            if spot {
                h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
                h.app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]})).unwrap();
                h.step();
            }
            let canvas = h.app.canvas_rect.unwrap().center();
            let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
            let size = |h: &Headless| if spot { develop(h).spots[0].size } else { f64::from(h.app.ui.remove_size) };
            let (before, undo) = (size(&h), h.app.session.undo.len());
            space(&mut h, "down");
            h.events.extend([scroll(0.0, Start, Trackpad), scroll(32.0, Move, Trackpad)]);
            h.step();
            if lifted {
                h.events.push(scroll(0.0, End, Trackpad));
            }
            h.events.push(space_key(false));
            h.step();
            let view = (h.app.ui.zoom, h.app.ui.pan);
            h.events.extend([PointerMoved(sidebar), scroll(12.0, Move, if lifted { Momentum } else { Trackpad })]);
            h.step();
            h.events.extend([PointerMoved(canvas), scroll(-1.0, Move, Wheel), scroll(24.0, Move, Momentum)]);
            h.step();
            assert!((size(&h) - before / 1.1).abs() < f64::from(f32::EPSILON), "spot={spot}, lifted={lifted}");
            h.events.extend([scroll(8.0, Move, Momentum), scroll(0.0, End, Momentum)]);
            h.step();
            assert_eq!((h.app.ui.zoom, h.app.ui.pan), view);
            h.events.push(PointerMoved(sidebar));
            h.step();
            assert_eq!(h.app.session.undo.len(), undo + usize::from(spot));
            if spot {
                h.app.run("edit.undo", json!({})).unwrap();
                assert_eq!(size(&h), before);
            }
        }
    }
}

#[test]
fn a_moving_horizontal_swipe_does_not_swallow_an_ordinary_brush_notch() {
    use egui::{
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{Move, Start},
    };
    let mut h = over_brush();
    let (size, zoom, pan) = (h.app.ui.remove_size, h.app.ui.zoom, h.app.ui.pan);
    h.events.extend([scroll(1.0, Move, Wheel), scroll(0.0, Start, Trackpad), trackpad_move(24.0, 0.0)]);
    h.step();
    assert_ne!(h.app.ui.pan.0, pan.0);
    assert_eq!(h.app.ui.zoom, zoom);
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON, "size {} before {size}", h.app.ui.remove_size);
}

#[test]
fn a_sidebar_wheel_turn_does_not_give_pending_hand_momentum_to_the_brush() {
    use egui::{
        Event::PointerMoved,
        MouseWheelSource::{Momentum, Trackpad, Wheel},
        TouchPhase::{End, Move, Start},
    };
    let mut h = trackpad_zoom("panel.remove");
    let canvas = h.app.canvas_rect.unwrap().center();
    let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
    h.events.extend([scroll(0.0, End, Trackpad), space_key(false)]);
    h.step();
    let (size, zoom, pan) = (h.app.ui.remove_size, h.app.ui.zoom, h.app.ui.pan);
    h.events.extend([PointerMoved(sidebar), scroll(1.0, Move, Wheel)]);
    h.step();
    assert_eq!(h.app.ui.remove_size, size);
    h.events.extend([PointerMoved(canvas), scroll(-1.0, Move, Wheel), scroll(24.0, Move, Momentum)]);
    h.step();
    assert!((h.app.ui.remove_size - size / 1.1).abs() < f32::EPSILON, "size {} before {size}", h.app.ui.remove_size);
    h.events.extend([scroll(8.0, Move, Momentum), scroll(-1.0, Move, Wheel), scroll(0.0, End, Momentum)]);
    h.step();
    assert!((h.app.ui.remove_size - size / 1.1_f32.powi(2)).abs() < f32::EPSILON);
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan));
    let resized = h.app.ui.remove_size;
    h.events.extend([scroll(0.0, Start, Trackpad), scroll(18.0, Move, Trackpad)]);
    check_swipe_pan(&mut h, 18.0);
    assert_eq!(h.app.ui.remove_size, resized);
}

#[test]
fn a_new_swipe_keeps_its_modifiers_without_the_previous_wheel_delta() {
    use egui::{
        Modifiers,
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{Move, Start},
    };
    for key in [Modifiers::SHIFT, Modifiers::COMMAND] {
        let mut h = over_brush();
        h.events.push(scroll(1.0, Move, Wheel));
        h.step();
        let (size, zoom, pan) = (h.app.ui.remove_size, h.app.ui.zoom, h.app.ui.pan);
        let mut start = scroll(0.0, Start, Trackpad);
        if let egui::Event::MouseWheel { modifiers, .. } = &mut start {
            *modifiers = key;
        }
        h.events.push(start);
        h.step();
        assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan));
        // Let go of the key with the fingers still down.
        h.events.push(scroll(16.0, Move, Trackpad));
        h.step();
        assert_eq!(h.app.ui.remove_size, size);
        assert_eq!(h.app.ui.zoom != zoom, key.command);
        assert_eq!(h.app.ui.pan.0 != pan.0, key.shift);
        assert_eq!(h.app.ui.pan.1, pan.1);
    }
}

#[test]
fn an_idle_trackpad_start_preserves_the_wheel_zoom_in_detail_and_compare() {
    use egui::{
        Event::PointerMoved,
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{Move, Start},
    };
    for compare in [false, true] {
        let run = |start: bool| {
            let mut h = detail(None);
            let mut point = h.app.canvas_rect.unwrap().center();
            if compare {
                h.app.run("view.compare", json!({})).unwrap();
                h.step();
                h.step();
                point = h.app.widgets.iter().find(|(id, _)| id.starts_with("cull:") && !id.ends_with(":label")).unwrap().1.center();
            }
            h.app.run("view.navigate", json!({"zoom": {"percent": 200.0}, "pan": [0.5, 0.5]})).unwrap();
            h.step();
            h.events.push(PointerMoved(point + egui::vec2(40., 25.)));
            h.step();
            h.events.push(scroll(1., Move, Wheel));
            if start {
                h.events.push(scroll(0., Start, Trackpad));
            }
            h.step();
            let first = (h.app.ui.zoom, h.app.ui.pan);
            for _ in 0..15 {
                h.step();
            }
            (first, h.app.ui.zoom, h.app.ui.pan)
        };
        let wheel = run(false);
        assert!(matches!(wheel.1, Zoom::Percent(z) if z > 200.), "compare={compare} {wheel:?}");
        assert_eq!(run(true), wheel, "compare={compare}");
    }
}

#[test]
fn leaving_the_photo_after_a_hand_notch_preserves_its_anchor_and_spends_the_tap() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for panel in ["panel.remove", "panel.crop"] {
        let run = |leave, separate| {
            let mut h = detail(Some(panel));
            zoom_in(&mut h);
            let at = h.app.canvas_rect.unwrap().center() + egui::vec2(60., 30.);
            let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
            let size = h.app.ui.remove_size;
            h.events.push(PointerMoved(at));
            h.step();
            space(&mut h, "down");
            h.events.push(scroll(1., Move, Wheel));
            if leave {
                h.events.push(PointerMoved(sidebar));
            }
            if separate {
                h.step();
            }
            h.events.push(space_key(false));
            for _ in 0..20 {
                h.step();
            }
            assert_eq!(h.app.ui.remove_size, size);
            assert!(h.app.space_hand.is_none());
            (h.app.ui.zoom, h.app.ui.pan)
        };
        for separate in [false, true] {
            let wheel = run(false, separate);
            assert!(matches!(wheel.0, Zoom::Percent(z) if z > 200.));
            assert_eq!(run(true, separate), wheel, "{panel} separate={separate}");
        }
    }
}

#[test]
fn a_remapped_space_does_not_discard_a_sidebar_turn() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for action in ["view.zoomToggle", "edit.undo"] {
        let mut h = over_brush();
        crate::shortcuts::assign(&mut h.app.ui.settings.keymap, action, Some("Space")).unwrap();
        let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
        let notch = scroll(-1., Move, Wheel);
        h.events.extend([space_key(true), scroll(1., Move, Wheel), PointerMoved(sidebar), notch.clone()]);
        h.step();
        let hand = action == "view.zoomToggle";
        assert_eq!(h.app.space_hand.is_some(), hand);
        assert_eq!(h.view.ctx.input(|i| i.raw.events.contains(&notch)), !hand, "{action}");
    }
}

fn stationary_start(keys: egui::Modifiers) -> egui::Event {
    let mut start = scroll(0., egui::TouchPhase::Start, egui::MouseWheelSource::Trackpad);
    if let egui::Event::MouseWheel { modifiers, .. } = &mut start {
        *modifiers = keys;
    }
    start
}

#[test]
fn a_stationary_start_outlasts_wheel_smoothing_but_not_the_contact() {
    use egui::{
        Event::PointerMoved,
        Modifiers,
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{Cancel, End, Move, Start},
    };
    for finish in [None, Some(End), Some(Cancel), Some(Start)] {
        let mut h = detail(None);
        zoom_in(&mut h);
        h.events.push(PointerMoved(h.app.canvas_rect.unwrap().center()));
        h.step();
        h.events.push(scroll(1., Move, Wheel));
        h.step();
        h.events.push(stationary_start(Modifiers::SHIFT));
        h.step();
        for _ in 0..30 {
            h.step();
        }
        assert!(!h.view.ctx.input(|i| i.is_scrolling()));
        let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
        if let Some(phase) = finish {
            h.events.push(scroll(0., phase, Trackpad));
        }
        h.events.push(scroll(16., Move, Trackpad));
        h.step();
        assert_eq!(h.app.ui.zoom, zoom);
        assert_eq!(h.app.ui.pan.0 != pan.0, finish.is_none(), "{finish:?}");
        assert_eq!(h.app.ui.pan.1 != pan.1, finish.is_some(), "{finish:?}");
    }
}

#[test]
fn the_hand_chooses_the_axis_with_the_keys_held_at_trackpad_start() {
    for together in [false, true] {
        for key in [egui::Modifiers::SHIFT, egui::Modifiers::ALT] {
            let mut h = detail(Some("panel.crop"));
            zoom_in(&mut h);
            h.events.push(egui::Event::PointerMoved(h.app.canvas_rect.unwrap().center()));
            space(&mut h, "down");
            let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
            h.events.push(stationary_start(key));
            if !together {
                h.step();
            }
            // Release the modifier before moving. egui keeps it for this contact.
            h.events.push(if key.shift { trackpad_move(0., 16.) } else { trackpad_move(16., 0.) });
            h.step();
            assert_eq!(h.app.ui.pan.0 != pan.0, key.shift);
            assert_eq!(h.app.ui.pan.1, pan.1);
            assert_eq!(h.app.ui.zoom != zoom, key.alt);
        }
    }
}

#[test]
fn a_hand_turn_discards_a_sidebar_notch_only_in_the_same_batch() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    let run = |mixed: bool| {
        let mut h = over_brush();
        let at = h.app.canvas_rect.unwrap().center() + egui::vec2(60., 30.);
        let sidebar = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1.center();
        let size = h.app.ui.remove_size;
        let notch = scroll(-1., Move, Wheel);
        space(&mut h, "down");
        h.events.extend([PointerMoved(at), scroll(1., Move, Wheel), PointerMoved(sidebar)]);
        if mixed {
            h.events.push(notch.clone());
        }
        h.events.push(space_key(false));
        h.step();
        assert!(!h.view.ctx.input(|i| i.raw.events.contains(&notch)));
        for _ in 0..20 {
            h.step();
        }
        let view = (h.app.ui.zoom, h.app.ui.pan);
        h.events.push(notch.clone());
        h.step();
        assert!(h.view.ctx.input(|i| i.raw.events.contains(&notch)));
        assert_eq!(h.app.ui.remove_size, size);
        view
    };
    let photo_only = run(false);
    assert!(matches!(photo_only.0, Zoom::Percent(z) if z > 200.));
    assert_eq!(run(true), photo_only);
}

#[test]
fn a_complete_swipe_in_the_notch_frame_still_pans_the_photo() {
    use egui::{
        MouseWheelSource::{Trackpad, Wheel},
        TouchPhase::{End, Move, Start},
    };
    let mut h = over_brush();
    let (size, zoom, min) = (h.app.ui.remove_size, h.app.ui.zoom, h.app.image_rect.unwrap().min);
    h.events.extend([scroll(1., Move, Wheel), scroll(0., Start, Trackpad), trackpad_move(24., 0.), scroll(0., End, Trackpad)]);
    h.step();
    assert_eq!(h.app.ui.zoom, zoom);
    assert!((h.app.ui.remove_size - size * 1.1).abs() < f32::EPSILON);
    let pan = h.app.image_rect.unwrap().min - min;
    assert!((pan - egui::vec2(24., 0.)).length() < 1., "{pan:?}");
}

#[test]
fn a_swipe_before_space_down_pans_without_spending_the_tap() {
    for movement in [trackpad_move(0., 16.), trackpad_move(16., 0.)] {
        let mut h = over_brush();
        let (zoom, pan, size) = (h.app.ui.zoom, h.app.ui.pan, h.app.ui.remove_size);
        h.events.extend([stationary_start(egui::Modifiers::NONE), movement, space_key(true)]);
        h.step();
        assert_eq!(h.app.ui.zoom, zoom);
        assert_ne!(h.app.ui.pan, pan);
        h.events.push(space_key(false));
        h.step();
        assert_eq!(h.app.ui.zoom, Zoom::Fit);
        assert_eq!(h.app.ui.remove_size, size);
    }

    // Only the movement counts. The finger can already be resting on the trackpad.
    let mut h = over_brush();
    let zoom = h.app.ui.zoom;
    h.events.extend([stationary_start(egui::Modifiers::NONE), space_key(true), trackpad_move(0., 16.)]);
    h.step();
    assert_ne!(h.app.ui.zoom, zoom);
    h.events.push(space_key(false));
    h.step();
    assert_ne!(h.app.ui.zoom, Zoom::Fit);
}

#[test]
fn a_release_notch_cannot_map_remove_spots_through_the_uncropped_view() {
    use egui::{Event::PointerMoved, MouseWheelSource::Wheel, TouchPhase::Move};
    for zoom in [false, true] {
        let mut h = detail(Some("panel.remove"));
        h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
        h.app.run("crop.set", json!({"rect":[0.35,0.1,0.65,0.9]})).unwrap();
        for x in [0.455, 0.391] {
            h.app.run("spot.add", json!({"mode":"heal", "points":[[x,0.5]], "size":0.008, "source":[0.0,0.2]})).unwrap();
        }
        h.step();
        h.step();
        let [a, b] = ["spotPin:0", "spotPin:1"].map(|pin| h.app.widgets.iter().find(|(id, _)| id == pin).unwrap().1.center());
        let cropped = h.app.image_rect.unwrap();
        h.events.push(PointerMoved(b));
        h.step();
        let before = develop(&h);
        h.app.run("panel.crop", json!({})).unwrap();
        h.step();
        space(&mut h, "down");
        h.time += 0.5;
        // Mapping the old outlines as if only the zoom changed puts A on top of B.
        let wrong = egui::emath::RectTransform::from_to(cropped, h.app.image_rect.unwrap()) * a;
        assert!(wrong.distance(b) < 2. && a.distance(b) > 20.);
        h.app.run("panel.remove", json!({})).unwrap();
        let (active, size, undo) = (h.app.session.active_spot, h.app.ui.remove_size, h.app.session.undo.len());
        if zoom {
            h.events.extend([PointerMoved(cropped.center()), scroll(4., Move, Wheel)]);
        }
        h.events.extend([PointerMoved(b), space_key(false), scroll(1., Move, Wheel)]);
        h.step();
        assert_eq!(develop(&h).spots, before.spots);
        assert_eq!(h.app.session.active_spot, active);
        assert_eq!(h.app.ui.remove_size, size);
        assert_eq!(h.app.session.undo.len(), undo);

        // A zoom skips drawing the overlay. Even then the next direct notch
        // must find B at its new position.
        let now = egui::emath::RectTransform::from_to(cropped, h.app.image_rect.unwrap()) * b;
        if zoom {
            assert!(now.distance(b) > 20.);
        }
        h.events.extend([PointerMoved(now), scroll(1., Move, Wheel)]);
        h.step();
        let after = develop(&h);
        assert_eq!(after.spots[0], before.spots[0]);
        assert!(after.spots[1].size > before.spots[1].size);
        h.time += 0.7;
        h.step();
        assert_eq!(h.app.session.undo.len(), undo + 1);
        h.app.run("edit.undo", json!({})).unwrap();
        assert_eq!(develop(&h).spots, before.spots);
    }
}

#[test]
fn a_wheel_turn_after_space_down_is_independent_of_an_earlier_swipe() {
    use egui::{MouseWheelSource::Wheel, TouchPhase::Move};
    enum Start {
        Idle,
        Retained,
        Release,
        TurnAndRelease,
    }
    for start in [Start::Idle, Start::Retained, Start::Release, Start::TurnAndRelease] {
        let run = |prior: Option<egui::Event>| {
            let mut h = over_brush();
            let size = h.app.ui.remove_size;
            if !matches!(start, Start::Idle) {
                space(&mut h, "down");
                if !matches!(start, Start::Release) {
                    h.events.push(scroll(1., Move, Wheel));
                }
                h.events.push(space_key(false));
                if matches!(start, Start::Retained) {
                    h.step();
                    assert!(h.app.space_hand.is_some());
                }
            }
            let before = h.app.ui.zoom;
            if let Some(movement) = prior {
                h.events.extend([stationary_start(egui::Modifiers::NONE), movement]);
            }
            h.events.extend([space_key(true), scroll(1., Move, Wheel)]);
            h.step();
            let initial = h.app.ui.zoom;
            assert_ne!(initial, before);
            h.events.push(space_key(false));
            for _ in 0..35 {
                h.step();
            }
            assert_eq!(h.app.ui.remove_size, size);
            (initial, h.app.ui.zoom)
        };
        let wheel = run(None);
        for movement in [trackpad_move(0., 16.), trackpad_move(0., -16.), trackpad_move(16., 0.)] {
            assert_eq!(run(Some(movement)), wheel);
        }
    }
}
