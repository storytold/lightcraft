//! Headless tests of the Remove tool's brush stroke (issue #2359): points are recorded at a spacing, not one per
//! frame, and a stroke can be grabbed anywhere along it.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn remove_tool() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    for (req, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.remove"}))] {
        let r = h.request(req, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    // spots show and can be grabbed whatever the pointer does
    let r = h.request("engine.execute", json!({"command": "view.toolOverlay", "params": {"mode": "always"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.remove_size = 0.04;
    h
}

fn pointer(h: &mut Headless, kind: &str, x: f64, y: f64) {
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn spots(h: &Headless) -> Vec<lightcraft_develop::Spot> {
    h.app.session.develop_of(h.app.session.active().expect("active photo")).unwrap_or_default().spots.clone()
}

#[test]
fn a_brushed_stroke_stores_points_at_a_spacing_and_ignores_a_held_pointer() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.3, 0.5);
    // 40 frames of 0.002 of the photo's width each: about 1.4 px at this size, a point every r/4 = 8 px
    for i in 1..=40 {
        pointer(&mut h, "drag", 0.3 + 0.002 * f64::from(i), 0.5);
    }
    // held still for a while: no point per frame
    for _ in 0..15 {
        pointer(&mut h, "drag", 0.38, 0.5);
    }
    pointer(&mut h, "up", 0.38, 0.5);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "one spot");
    let p = &s[0].points;
    assert!((3..=12).contains(&p.len()), "a stroke of ~64 px with a point every ~8 px is a handful of points, got {}", p.len());
    assert!((p[0].x - 0.3).abs() < 0.02, "starts where the button went down: {:?}", p[0]);
    let end = p[p.len() - 1];
    assert!((end.x - 0.38).abs() < 0.003 && (end.y - 0.5).abs() < 0.003, "reaches where the pointer was released: {end:?}");
}

#[test]
fn a_click_is_still_a_single_point_spot() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.6, 0.4);
    pointer(&mut h, "up", 0.6, 0.4);
    let s = spots(&h);
    assert_eq!((s.len(), s[0].points.len()), (1, 1));
}

#[test]
fn a_stroke_is_grabbed_anywhere_along_it() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5], [0.34, 0.5], [0.38, 0.5], [0.42, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&h)[0].points.len(), 4);
    // the third point is 0.08 of the width (about 60 px) from the pin: grabbing there moves the spot, adds none
    pointer(&mut h, "move", 0.38, 0.5);
    pointer(&mut h, "down", 0.38, 0.5);
    pointer(&mut h, "drag", 0.38, 0.55);
    pointer(&mut h, "drag", 0.38, 0.6);
    pointer(&mut h, "up", 0.38, 0.6);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "grabbed the stroke instead of painting a new spot");
    assert!((s[0].points[0].y - 0.6).abs() < 0.03 && (s[0].points[0].x - 0.3).abs() < 0.01, "{:?}", s[0].points);
    assert_eq!(s[0].points.len(), 4);
}

fn wheel(h: &mut Headless, dy: f32, modifiers: egui::Modifiers) {
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    });
    h.step();
}

#[test]
fn the_wheel_over_the_photo_sizes_and_feathers_the_brush_instead_of_zooming() {
    let mut h = remove_tool();
    let c = h.app.image_rect.expect("photo drawn").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    h.step();
    let (zoom, size, feather) = (h.app.ui.zoom, h.app.ui.remove_size, h.app.ui.remove_feather);
    wheel(&mut h, 2.0, egui::Modifiers::NONE);
    for _ in 0..30 {
        h.step();
    }
    assert!((h.app.ui.remove_size / size - 1.21).abs() < 0.01, "two notches up: ×1.1², got {} from {size}", h.app.ui.remove_size);
    assert_eq!(h.app.ui.zoom, zoom, "the wheel doesn't zoom while the Remove tool is open");
    wheel(&mut h, -1.0, egui::Modifiers::SHIFT);
    assert_eq!(h.app.ui.remove_feather, feather - 5.0, "Shift+wheel feathers");
}

#[test]
fn a_smooth_scrolling_mouse_sizes_the_brush_too() {
    // macOS reports a smooth-scrolling wheel in points, not lines
    let mut h = remove_tool();
    let c = h.app.image_rect.expect("photo drawn").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    h.step();
    let (zoom, pan, size, feather) = (h.app.ui.zoom, h.app.ui.pan, h.app.ui.remove_size, h.app.ui.remove_feather);
    let line = h.view.ctx.options(|o| o.input_options.line_scroll_speed);
    for (y, modifiers) in [(line, egui::Modifiers::NONE), (line, egui::Modifiers::NONE), (-line, egui::Modifiers::SHIFT)] {
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers,
        });
        h.step();
    }
    for _ in 0..30 {
        h.step();
    }
    assert!((h.app.ui.remove_size / size - 1.21).abs() < 0.01, "two lines' worth of points: ×1.1², got {} from {size}", h.app.ui.remove_size);
    assert_eq!(h.app.ui.remove_feather, feather - 5.0, "Shift+scroll feathers");
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan), "nor does it zoom or pan");
}

/// A two-finger swipe, and the glide after it, pan the zoomed photo both ways with a brush open, and change neither the
/// brush nor the spot under the pointer (issue #7215).
#[test]
fn a_swipe_pans_the_zoomed_photo_and_leaves_the_brush_and_the_spots_alone() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.5, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    for (right, tool) in [("remove", "heal"), ("masking", "brush")] {
        let r = h.request("ui.set", json!({"right": right, "tool": tool, "zoom": {"percent": 200.0}, "pan": [0.5, 0.5]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        // (the photo's middle, where the spot is)
        pointer(&mut h, "move", 0.5, 0.5);
        for source in ["trackpad", "momentum"] {
            let before = (h.app.ui.remove_size, h.app.ui.remove_feather, h.app.ui.brush_size, spots(&h));
            let photo = h.app.image_rect.expect("photo drawn");
            let r = h.request("ui.scroll", json!({"source": source, "dx": 30.0, "dy": -20.0}), T);
            assert_eq!(r["ok"], true, "{r}");
            for _ in 0..30 {
                h.step();
            }
            let moved = h.app.image_rect.expect("photo drawn").min - photo.min;
            assert!(moved.x > 1.0 && moved.y < -1.0, "{right}, {source}: the photo follows the fingers, moved {moved:?}");
            assert_eq!((h.app.ui.remove_size, h.app.ui.remove_feather, h.app.ui.brush_size, spots(&h)), before, "{right}, {source}");
        }
    }
}

/// A wheel notch or a swipe's event, with its points or lines.
fn scroll(unit: egui::MouseWheelUnit, delta: egui::Vec2, source: egui::MouseWheelSource, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::MouseWheel { unit, delta, phase: egui::TouchPhase::Move, source, modifiers }
}

/// Three events of a trackpad swipe, a frame each, then frames enough for any glide to end.
fn swipe_three_times(h: &mut Headless, modifiers: egui::Modifiers) {
    for _ in 0..3 {
        h.events.push(scroll(egui::MouseWheelUnit::Point, egui::vec2(4.0, -3.0), egui::MouseWheelSource::Trackpad, modifiers));
        h.step();
    }
    for _ in 0..30 {
        h.step();
    }
}

/// A swipe that starts while a wheel notch is still gliding pans by its own movement: none of the glide with it. Shift
/// and ⌥ turn it onto one axis, as they do without the notch.
#[test]
fn a_swipe_during_a_wheel_notchs_glide_pans_without_the_glide() {
    for (modifiers, fingers) in [
        (egui::Modifiers::NONE, egui::vec2(12.0, -9.0)),
        (egui::Modifiers::SHIFT, egui::vec2(3.0, 0.0)),
        (egui::Modifiers::ALT, egui::vec2(0.0, 3.0)),
    ] {
        let mut h = remove_tool();
        let r = h.request("ui.set", json!({"zoom": {"percent": 200.0}, "pan": [0.5, 0.5]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        pointer(&mut h, "move", 0.5, 0.5);
        let photo = h.app.image_rect.expect("photo drawn").min;
        let size = h.app.ui.remove_size;
        // a notch up, then at once a swipe down and to the right: the glide would push the photo the other way
        h.events.push(scroll(egui::MouseWheelUnit::Line, egui::vec2(0.0, 1.0), egui::MouseWheelSource::Wheel, egui::Modifiers::NONE));
        h.step();
        swipe_three_times(&mut h, modifiers);
        let moved = h.app.image_rect.expect("photo drawn").min - photo;
        assert!((moved - fingers).abs().max_elem() <= 1.0, "{modifiers:?}: the photo moves as far as the fingers, moved {moved:?}");
        assert!(h.app.ui.remove_size > size, "the notch still sized the brush");
    }
}

/// A notch that was zooming the photo is over once a swipe starts, also when the Remove tool was opened in between: the
/// swipe pans, and neither it nor what is left of the glide zooms.
#[test]
fn a_swipe_during_a_wheel_zooms_glide_pans_and_does_not_zoom() {
    for open_remove in [false, true] {
        let mut h = remove_tool();
        let r = h.request("ui.set", json!({"right": "edit", "zoom": {"percent": 200.0}, "pan": [0.5, 0.5]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        pointer(&mut h, "move", 0.5, 0.5);
        let before = h.app.ui.zoom;
        h.events.push(scroll(egui::MouseWheelUnit::Line, egui::vec2(0.0, 1.0), egui::MouseWheelSource::Wheel, egui::Modifiers::NONE));
        h.step();
        let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
        assert_ne!(zoom, before, "the notch zooms");
        if open_remove {
            h.app.ui.right = crate::state::RightPanel::Remove;
        }
        swipe_three_times(&mut h, egui::Modifiers::NONE);
        assert_eq!(h.app.ui.zoom, zoom, "Remove opened: {open_remove}");
        let photo = h.app.image_rect.expect("photo drawn").size();
        let moved = egui::vec2((pan.0 - h.app.ui.pan.0) * photo.x, (pan.1 - h.app.ui.pan.1) * photo.y);
        assert!((moved - egui::vec2(12.0, -9.0)).abs().max_elem() <= 1.0, "Remove opened: {open_remove}, moved {moved:?}");
    }
}

#[test]
fn the_wheel_sizes_the_spot_under_the_pointer_and_elsewhere_the_next_stroke() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "feather": 40.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    // away from the spot just added (still selected): the brush changes, the spot doesn't
    pointer(&mut h, "move", 0.7, 0.5);
    let brush = h.app.ui.remove_size;
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    assert!((h.app.ui.remove_size / brush - 1.1).abs() < 0.01, "the next stroke's brush grows");
    assert_eq!(spots(&h)[0].size, 0.04, "the selected spot keeps its size");
    assert_eq!(h.app.session.active_spot, None, "and is let go, so the brush no longer shows its settings");
    h.step();
    assert!((h.app.ui.remove_size / brush - 1.1).abs() < 0.01, "the brush keeps its new size");
    // over the spot: that spot changes (and is selected again)
    pointer(&mut h, "move", 0.3, 0.5);
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    wheel(&mut h, -1.0, egui::Modifiers::SHIFT);
    let s = spots(&h);
    assert!((s[0].size / 0.04 - 1.1).abs() < 0.01, "the spot under the pointer grows, got {}", s[0].size);
    assert_eq!(s[0].feather, 35.0, "and Shift+wheel feathers it");
    assert_eq!(h.app.session.active_spot, Some(0));
}

#[test]
fn notches_on_consecutive_frames_all_count_and_undo_as_one_step() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "feather": 40.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.3, 0.5);
    // a spun wheel: a notch on each of four frames
    for _ in 0..4 {
        wheel(&mut h, 1.0, egui::Modifiers::NONE);
    }
    let grown = spots(&h)[0].size;
    assert!((grown / 0.04 - 1.1f64.powi(4)).abs() < 0.01, "four notches: ×1.1⁴, got {grown}");
    // the gesture ends off the spot; one undo takes back all of it
    pointer(&mut h, "move", 0.7, 0.5);
    assert!(h.app.session.interaction.is_none(), "the wheel gesture is committed");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&h)[0].size, 0.04, "one undo step for the whole gesture");
}

#[test]
fn leaving_the_loupe_ends_a_wheel_gesture() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.3, 0.5);
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    assert!(h.app.session.interaction.is_some(), "the wheel gesture is open");
    // straight to the grid, where the loupe (and its wheel handling) no longer draws
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.session.interaction.is_none(), "the wheel gesture is committed, so no later edit joins it");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&h)[0].size, 0.04, "and is one undo step");
}

#[test]
fn the_wheel_sizes_the_spot_the_pointer_has_just_moved_onto() {
    let mut h = remove_tool();
    for x in [0.3, 0.7] {
        let r = h.request(
            "engine.execute",
            json!({"command": "spot.add", "params": {"mode": "heal", "points": [[x, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
            T,
        );
        assert_eq!(r["ok"], true, "{r}");
    }
    pointer(&mut h, "move", 0.3, 0.5);
    // in one frame the pointer moves onto the other spot and the wheel turns
    let img = h.app.image_rect.expect("photo drawn");
    let to = egui::pos2(img.min.x + 0.7 * img.width(), img.min.y + 0.5 * img.height());
    h.events.push(egui::Event::PointerMoved(to));
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    let s = spots(&h);
    assert_eq!(s[0].size, 0.04, "the spot the pointer left keeps its size");
    assert!((s[1].size / 0.04 - 1.1).abs() < 0.01, "the spot under the pointer grows, got {}", s[1].size);
}

#[test]
fn a_spot_the_wheel_has_grown_is_grabbed_out_to_its_new_edge() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.5, 0.5]], "size": 0.02, "feather": 0.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.5, 0.5);
    // grow it to twice its size, then, in the next frame, move to where only the grown spot reaches and turn on
    for _ in 0..8 {
        wheel(&mut h, 1.0, egui::Modifiers::NONE);
    }
    let grown = spots(&h)[0].size;
    assert!(grown > 0.04, "{grown}");
    let img = h.app.image_rect.expect("photo drawn");
    let long = img.width().max(img.height());
    // between the outline drawn before the last notch and the grown one (3 pt outside the radius, no feather)
    let between = (grown / 1.1 + grown) as f32 / 2.0 * long + 3.0;
    let to = egui::pos2(img.center().x + between, img.center().y);
    h.events.push(egui::Event::PointerMoved(to));
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    assert!((spots(&h)[0].size / grown - 1.1).abs() < 0.01, "the grown spot is still under the pointer: {}", spots(&h)[0].size);
    assert_eq!(h.app.session.active_spot, Some(0), "and stays selected (the brush isn't resized instead)");
}

/// An undo while a pin is dragged can put another spot in the dragged one's place in the list (issue #7122). The drag is
/// over then: the rest of it moves nothing, paints no spot and adds no undo step. A script that deletes a spot does the same.
#[test]
fn a_pin_drag_ends_when_the_spots_change_under_it() {
    for undo in [true, false] {
        let mut h = remove_tool();
        let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
            let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
            assert_eq!(r["ok"], true, "{command}: {r}");
            h.step();
        };
        for x in [0.2, 0.4, 0.6] {
            run(&mut h, "spot.add", json!({"mode": "heal", "points": [[x, 0.4]], "size": 0.03}));
        }
        let all = spots(&h);
        if undo {
            run(&mut h, "spot.delete", json!({"index": 0}));
        }
        // the second spot of the list, which is the last one after the deletion
        let (second, x) = if undo { (&all[2], 0.6) } else { (&all[1], 0.4) };
        pointer(&mut h, "down", x, 0.4);
        pointer(&mut h, "drag", x, 0.5);
        pointer(&mut h, "drag", x, 0.6);
        let moved = spots(&h);
        assert!(moved[1].points[0].y > second.points[0].y + 0.1, "the drag moves its spot: {:?}", moved[1]);
        let expected = if undo {
            // the move so far, then the deletion
            run(&mut h, "edit.undo", json!({}));
            run(&mut h, "edit.undo", json!({}));
            all.clone()
        } else {
            run(&mut h, "spot.delete", json!({"index": 0}));
            moved[1..].to_vec()
        };
        assert_eq!(spots(&h), expected, "undo: {undo}");
        pointer(&mut h, "drag", x, 0.7);
        let steps = h.app.session.undo.len();
        pointer(&mut h, "drag", x, 0.8);
        pointer(&mut h, "up", x, 0.8);
        assert_eq!(spots(&h), expected, "undo: {undo}");
        assert_eq!(h.app.session.undo.len(), steps, "undo: {undo}");
        // the next press drags again
        let q = expected[0].points[0];
        pointer(&mut h, "down", q.x, q.y);
        pointer(&mut h, "drag", q.x, q.y - 0.05);
        pointer(&mut h, "drag", q.x, q.y - 0.1);
        pointer(&mut h, "up", q.x, q.y - 0.1);
        assert!(spots(&h)[0].points[0].y < q.y - 0.05, "undo: {undo}");
    }
}

/// The spot that takes the dragged one's place in the list can lie where that one was, with another size: the drag and the
/// wheel leave it alone.
#[test]
fn a_pin_drag_leaves_a_larger_spot_at_the_same_place_alone() {
    let mut h = remove_tool();
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.step();
    };
    for size in [0.03, 0.06] {
        run(&mut h, "spot.add", json!({"mode": "heal", "points": [[0.4, 0.4]], "size": size}));
    }
    run(&mut h, "spot.select", json!({"index": 0}));
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    // both are at one place again, but for the size, when the dragged one goes
    let mut d = (*h.app.session.develop_of(h.app.session.active().unwrap()).unwrap()).clone();
    let dragged = d.spots[0].clone();
    d.spots[1] = lightcraft_develop::Spot { size: d.spots[1].size, ..dragged };
    d.spots.remove(0);
    let left = d.spots.clone();
    h.app.session.set_develop(h.app.session.active().unwrap(), d, "spot").unwrap();
    assert!(h.app.session.interaction.is_some(), "the drag's undo step is still open");
    pointer(&mut h, "drag", 0.4, 0.6);
    turn(&mut h);
    pointer(&mut h, "drag", 0.4, 0.7);
    pointer(&mut h, "up", 0.4, 0.7);
    assert_eq!(spots(&h), left);
}

/// Another tool chosen while a pin is held ends the drag: the wheel sizes that tool's brush, and no spot.
#[test]
fn a_tool_chosen_while_a_pin_is_held_gets_the_wheel() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    let steps = h.app.session.undo.len();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    let held = spots(&h);
    h.app.run("tool.brush", json!({})).expect("the Masking brush");
    h.step();
    assert!(h.app.ui.right == RightPanel::Masking && h.app.ui.tool == "brush");
    let brush = h.app.ui.brush_size;
    turn(&mut h);
    assert!(h.app.ui.brush_size > brush, "the wheel is the brush's");
    // back before the release: the rest of the drag moves nothing
    h.app.run("panel.remove", json!({})).expect("the Remove tool");
    h.step();
    pointer(&mut h, "drag", 0.4, 0.6);
    turn(&mut h);
    pointer(&mut h, "up", 0.4, 0.6);
    assert_eq!(spots(&h), held);
    assert_eq!(h.app.session.undo.len(), steps + 1, "the drag up to the other tool");
}

/// Turning the wheel while a pin is dragged resizes the spot, and the drag goes on, all as one undo step.
#[test]
fn the_wheel_resizes_a_dragged_spot_and_the_drag_goes_on() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    let (before, steps) = (spots(&h)[0].clone(), h.app.session.undo.len());
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    h.app.synthetic.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, 1.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
        source: egui::MouseWheelSource::Unknown,
    });
    h.step();
    h.step();
    let turned = spots(&h)[0].clone();
    assert!(turned.size > before.size, "{turned:?}");
    pointer(&mut h, "drag", 0.4, 0.6);
    pointer(&mut h, "drag", 0.4, 0.7);
    pointer(&mut h, "up", 0.4, 0.7);
    let after = spots(&h)[0].clone();
    assert!(after.points[0].y > turned.points[0].y + 0.1, "{turned:?} {after:?}");
    assert_eq!(h.app.session.undo.len(), steps + 1);
}

/// The wheel turned while a pin is dragged is for the dragged spot, also when another one is selected and in the way.
#[test]
fn the_wheel_in_a_pin_drag_leaves_another_spot_alone() {
    let mut h = remove_tool();
    for x in [0.3, 0.6] {
        let r = h.request("engine.execute", json!({"command": "spot.add", "params": {"mode": "heal", "points": [[x, 0.4]], "size": 0.04}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.step();
    pointer(&mut h, "down", 0.3, 0.4);
    pointer(&mut h, "drag", 0.45, 0.4);
    pointer(&mut h, "drag", 0.6, 0.4);
    let r = h.request("engine.execute", json!({"command": "spot.select", "params": {"index": 1}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let before = spots(&h);
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    let after = spots(&h);
    assert!(after[0].size > before[0].size, "{before:?} {after:?}");
    assert_eq!(after[1], before[1]);
    pointer(&mut h, "up", 0.6, 0.4);
}

/// A pin drag that begins in the frame of a wheel turn goes on: the turn's undo step ends, not the drag's.
#[test]
fn a_wheel_turn_as_a_pin_drag_begins_does_not_end_it() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    let (before, steps) = (spots(&h)[0].clone(), h.app.session.undo.len());
    pointer(&mut h, "down", 0.4, 0.4);
    // the turn and the first movement in one frame
    let photo = h.app.image_rect.expect("the photo is shown");
    h.events.push(egui::Event::PointerMoved(photo.lerp_inside(egui::vec2(0.4, 0.42))));
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    assert!(spots(&h)[0].size > before.size, "the wheel turned in that frame");
    pointer(&mut h, "drag", 0.4, 0.6);
    pointer(&mut h, "drag", 0.4, 0.7);
    pointer(&mut h, "up", 0.4, 0.7);
    assert!(spots(&h)[0].points[0].y > before.points[0].y + 0.2, "{:?}", spots(&h)[0]);
    assert_eq!(h.app.session.undo.len(), steps + 2, "the turn and the drag");
}

/// One notch of the wheel where the pointer is.
fn turn(h: &mut Headless) {
    h.app.synthetic.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, 1.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
        source: egui::MouseWheelSource::Unknown,
    });
    h.step();
    h.step();
}

/// A drag let go of in the full-screen preview, where the Remove tool doesn't see the release, is over: the wheel and
/// the brush work at once.
#[test]
fn a_pin_drag_let_go_of_in_the_full_screen_preview_is_over() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    h.app.run("view.fullScreenPreview", json!({})).expect("preview");
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: egui::Pos2::ZERO,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.app.run("view.fullScreenPreview", json!({})).expect("preview");
    h.settle(T);
    let before = spots(&h);
    pointer(&mut h, "move", 0.4, 0.5);
    turn(&mut h);
    assert!(spots(&h)[0].size > before[0].size, "{before:?}");
    // (the full-screen preview puts the brush away)
    h.app.ui.tool = "remove".into();
    pointer(&mut h, "down", 0.7, 0.3);
    pointer(&mut h, "drag", 0.72, 0.3);
    pointer(&mut h, "drag", 0.75, 0.3);
    pointer(&mut h, "up", 0.75, 0.3);
    assert_eq!(spots(&h).len(), before.len() + 1, "the first stroke paints");
}

/// A headless screenshot is drawn without a pointer: it ends neither a pin drag nor the wheel's step on a spot.
#[test]
fn a_screenshot_leaves_a_pin_drag_and_a_wheel_step_alone() {
    let mut h = remove_tool();
    let ctx = h.view.ctx.clone();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    let steps = h.app.session.undo.len();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    let held = spots(&h);
    h.app.headless_screenshot(&ctx, false);
    pointer(&mut h, "drag", 0.4, 0.6);
    assert_ne!(spots(&h), held, "the drag goes on");
    pointer(&mut h, "up", 0.4, 0.6);
    assert_eq!(h.app.session.undo.len(), steps + 1, "one undo step for the drag");
    turn(&mut h);
    let step = h.app.session.interaction_serial();
    assert!(step.is_some(), "the wheel's step is open");
    h.app.headless_screenshot(&ctx, false);
    assert_eq!(h.app.session.interaction_serial(), step);
}

/// Once something else has ended a drag, the wheel leaves the spots and the brush alone until the button is up.
#[test]
fn the_wheel_waits_for_the_release_of_an_ended_drag() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    let r = h.request("engine.execute", json!({"command": "develop.endInteraction", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let (ended, steps) = (spots(&h), h.app.session.undo.len());
    turn(&mut h);
    turn(&mut h);
    // away from every spot too, where the wheel sizes the brush
    let brush = h.app.ui.remove_size;
    pointer(&mut h, "drag", 0.8, 0.5);
    turn(&mut h);
    assert_eq!((h.app.ui.remove_size, h.app.session.active_spot), (brush, Some(0)));
    pointer(&mut h, "drag", 0.4, 0.5);
    assert_eq!(spots(&h), ended);
    assert_eq!(h.app.session.undo.len(), steps);
    pointer(&mut h, "up", 0.4, 0.5);
    turn(&mut h);
    assert!(spots(&h)[0].size > ended[0].size, "{ended:?}");
}

/// A drag belongs to the photo it began on: another one made active meanwhile keeps its spots, also when one of them is
/// where the dragged one was.
#[test]
fn a_pin_drag_leaves_another_photos_equal_spot_alone() {
    let mut h = remove_tool();
    let a = h.app.session.active().expect("active photo");
    let b = h.app.session.visible_cloned().into_iter().find(|&id| id != a).expect("a second photo");
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "up", 0.4, 0.4);
    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.4, 0.45);
    pointer(&mut h, "drag", 0.4, 0.5);
    let dragged = spots(&h);
    let mut d = (*h.app.session.develop_of(b).expect("settings")).clone();
    d.spots = dragged.clone();
    h.app.session.set_develop(b, d, "spot").expect("set");
    assert!(h.app.session.interaction.is_some(), "the drag goes on");
    h.app.session.selection = lightcraft_engine::Selection::single(b);
    h.step();
    pointer(&mut h, "drag", 0.4, 0.6);
    pointer(&mut h, "drag", 0.4, 0.7);
    pointer(&mut h, "up", 0.4, 0.7);
    assert_eq!(h.app.session.active(), Some(b));
    assert_eq!(spots(&h), dragged);
    assert_eq!(h.app.session.develop_of(a).expect("settings").spots, dragged);
}

/// Back to another album's photo ends the stroke held: neither photo gets it, whether the button comes up in the frame
/// of Back or goes on dragging first. The next press paints on the photo now shown.
#[test]
fn back_during_a_stroke_leaves_both_photos_alone() {
    let execute = |command: &str, params: serde_json::Value| json!({"command": command, "params": params});
    for released_with_back in [false, true] {
        let mut h = remove_tool();
        let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
            let r = h.request("engine.execute", execute(command, params), T);
            assert_eq!(r["ok"], true, "{command}: {r}");
            r["result"].clone()
        };
        let photos = h.app.session.visible_cloned();
        let (left, held) = (photos[0], photos[1]);
        let albums = [left, held].map(|id| run(&mut h, "album.create", json!({"name": format!("Album {}", id.0), "ids": [id.0]}))["id"].clone());
        for album in albums {
            run(&mut h, "library.source", json!({"kind": "album", "id": album}));
        }
        assert_eq!((h.app.session.active(), h.app.ui.view), (Some(held), crate::state::ViewMode::Detail));
        let edits = |h: &Headless| [left, held].map(|id| h.app.session.develop_of(id).expect("settings").spots.clone());
        let (before, steps) = (edits(&h), h.app.session.undo.len());

        pointer(&mut h, "down", 0.3, 0.5);
        pointer(&mut h, "drag", 0.35, 0.5);
        pointer(&mut h, "drag", 0.4, 0.5);
        assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Spot { .. })), "a stroke is held");
        let reply = h.send("engine.execute", execute("view.historyBack", json!({}))).expect("sent");
        if released_with_back {
            let pos = h.app.image_rect.expect("photo drawn").center();
            let button = egui::PointerButton::Primary;
            h.events.push(egui::Event::PointerButton { pos, button, pressed: false, modifiers: egui::Modifiers::NONE });
        }
        h.step();
        assert_eq!(reply.try_recv().expect("answered")["ok"], true);
        assert_eq!((h.app.session.active(), h.app.ui.view), (Some(left), crate::state::ViewMode::Detail));
        if !released_with_back {
            pointer(&mut h, "drag", 0.45, 0.5);
            pointer(&mut h, "drag", 0.5, 0.5);
            pointer(&mut h, "up", 0.5, 0.5);
        }
        h.step();
        assert_eq!(edits(&h), before, "released with Back: {released_with_back}");
        assert_eq!(h.app.session.undo.len(), steps);

        pointer(&mut h, "down", 0.6, 0.4);
        pointer(&mut h, "drag", 0.65, 0.4);
        pointer(&mut h, "drag", 0.7, 0.4);
        pointer(&mut h, "up", 0.7, 0.4);
        let after = edits(&h);
        assert_eq!((after[0].len(), &after[1]), (before[0].len() + 1, &before[1]), "a fresh press paints on the photo on show");
        assert!(after[0].last().is_some_and(|spot| spot.points.len() > 1), "as a stroke");
        assert_eq!(h.app.session.undo.len(), steps + 1);
    }
}
