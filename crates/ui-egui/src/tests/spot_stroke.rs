//! Headless tests of the Remove tool's brush stroke (issue #2359): points are recorded at a spacing, not one per
//! frame, and a stroke can be grabbed anywhere along it.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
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
    // macOS reports a Magic Mouse, a smooth-scrolling wheel and a trackpad in points, not lines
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
            source: egui::MouseWheelSource::Unknown,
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

/// Spots past the area that renders (here from settings set without a command, as a sidecar, paste, sync or preset
/// brings them, or from a crop tightened after retouching) are counted in one line of the Remove panel (#2556).
#[test]
fn the_remove_panel_counts_spots_past_the_area_limit() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 1.0)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.02, 0.0)),
        ..Default::default()
    };
    // (each covers a 10% crop about the centre)
    let dot = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.5, 0.5)],
        size: 0.025,
        source_offset: Some(lightcraft_geom::Point::new(0.2, 0.0)),
        ..Default::default()
    };
    let shown = |h: &mut Headless| {
        h.step();
        h.step();
        h.painted_text().iter().any(|t| t.contains("past the spot area limit"))
    };
    let tight = lightcraft_geom::Rect::new(0.45, 0.45, 0.55, 0.55);
    for (spots, crop, left_out) in [
        (vec![stroke.clone(); 3], lightcraft_geom::Rect::UNIT, false),
        (vec![stroke; 1000], lightcraft_geom::Rect::UNIT, true),
        (vec![dot.clone(); 400], lightcraft_geom::Rect::UNIT, false),
        (vec![dot; 400], tight, true),
    ] {
        let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
        let count = spots.len();
        d.spots = spots;
        d.crop.geometry.rect = crop;
        h.app.session.set_develop(id, d, "spots").expect("set");
        assert_eq!(shown(&mut h), left_out, "{count} spots, crop {crop:?}");
    }
}

/// A spot edit the photo's spot area limit refuses says why, as a toast: here the Size slider of the selected spot
/// (#2556).
#[test]
fn a_refused_spot_edit_says_why() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 1.0)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.02, 0.0)),
        ..Default::default()
    };
    let small = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.5, 0.5)], size: 0.01, ..stroke.clone() };
    // a small spot first, then strokes across the photo and small spots until no other would fit: growing the first
    // one leaves the last out
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let view = h.app.session.spot_view(id, &d);
    d.spots = vec![small.clone()];
    let mut total = small.area_in(&view);
    for spot in [stroke, small] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    h.app.session.set_develop(id, d, "spots").expect("set");
    assert_eq!(h.app.session.spots_rendered(id, &h.app.session.develop_of(id).expect("settings")).1, 0);
    h.app.ui.toast = None;
    assert!(h.app.run("spot.update", json!({"index": 0, "size": 0.25})).is_err());
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("spots that render now"), "{toast:?}");
}

/// Find Dust Spots on a photo at its spot area limit says in the app how many of the spots it found it did not add,
/// not "No dust spots found" (#2556).
#[test]
fn find_dust_at_the_spot_area_limit_says_how_many_it_did_not_add() {
    let (w, h) = (900usize, 600usize);
    // soft dark spots on a smooth sky, as sensor dust leaves them
    let dust = [(180.0f32, 140.0f32), (600.0, 300.0)];
    let mut sky = lightcraft_raster::Rgb32f::filled(w, h, [0.0, 0.0, 0.0]);
    for (i, px) in sky.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        let mut v = 0.5 + 0.3 * (y / h as f32);
        for (cx, cy) in dust {
            v -= 0.07 * (-((x - cx).powi(2) + (y - cy).powi(2)) / 50.0).exp();
        }
        *px = [v * v, v * v, (v * 1.15).min(1.0).powi(2)];
    }
    let mut s = lightcraft_engine::Session::new();
    let id = s.catalog.alloc_photo_id();
    let photo = lightcraft_catalog::Photo::new(
        id,
        lightcraft_catalog::Source::Demo { scene: 0 },
        "Sky.jpg",
        "JPEG",
        w as u32,
        h as u32,
        "2026-12-01T00:00:00",
    );
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).expect("add photo");
    let sky = std::sync::Arc::new(sky);
    for level in [lightcraft_engine::SourceLevel::Thumb, lightcraft_engine::SourceLevel::Preview, lightcraft_engine::SourceLevel::Full] {
        s.media.insert(id, level, sky.clone());
    }
    s.selection = lightcraft_engine::Selection::single(id);
    let mut hl = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    for (req, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.remove"}))] {
        let r = hl.request(req, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let find = |hl: &mut Headless| {
        hl.app.ui.toast = None;
        let r = hl.request("ui.clickWidget", json!({"id": "button:findDust"}), T);
        assert_eq!(r["ok"], true, "{r}");
        hl.step();
        hl.step();
        hl.app.ui.toast.clone().map(|t| t.0).unwrap_or_default()
    };
    // first on the bare photo: the dust is found and healed
    let healed = find(&mut hl);
    assert!(!spots(&hl).is_empty() && !healed.contains("limit"), "{healed:?}");
    // then with the photo's spot area full of strokes across it (with no spots of its own over the dust)
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 1.0), lightcraft_geom::Point::new(1.0, 0.95)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.0, -0.02)),
        ..Default::default()
    };
    let mut d = (*hl.app.session.develop_of(id).expect("settings")).clone();
    let view = hl.app.session.spot_view(id, &d);
    d.spots.clear();
    let dot = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.95, 0.97)], ..stroke.clone() };
    let mut total = 0.0;
    for spot in [stroke, dot] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    let full = d.spots.len();
    hl.app.session.set_develop(id, d, "spots").expect("set");
    let refused = find(&mut hl);
    assert_eq!(spots(&hl).len(), full, "none added past the limit");
    assert!(refused.contains("past the spot area limit"), "{refused:?}");
}

/// A pin dragged across a stretch where the spot area limit refuses the move catches up with the pointer once it
/// leaves that stretch: the refused steps are not lost (#2556).
#[test]
fn a_pin_dragged_past_a_refused_stretch_ends_under_the_pointer() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    // a large spot at the left edge, half off the photo: in the middle its box is all on the photo and counts more,
    // which leaves the last of the spots after it out, so a move there is refused
    let edge = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.02, 0.5)],
        size: 0.1,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.3)),
        ..Default::default()
    };
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 0.02)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.05)),
        ..Default::default()
    };
    let small = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.5, 0.03)], size: 0.005, ..stroke.clone() };
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let view = h.app.session.spot_view(id, &d);
    d.spots = vec![edge.clone()];
    let mut total = edge.area_in(&view);
    for spot in [stroke, small] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    h.app.session.set_develop(id, d, "spots").expect("set");
    let refused = h.app.run("spot.update", json!({"index": 0, "move": [0.48, 0.0]}));
    assert!(refused.is_err(), "the middle is past the limit");
    pointer(&mut h, "move", 0.02, 0.5);
    pointer(&mut h, "down", 0.02, 0.5);
    for i in 1..=50 {
        pointer(&mut h, "drag", 0.02 + 0.0194 * f64::from(i), 0.5);
    }
    pointer(&mut h, "up", 0.99, 0.5);
    let at = spots(&h)[0].points[0];
    assert!((at.x - 0.99).abs() < 0.01 && (at.y - 0.5).abs() < 0.01, "the pin is under the pointer: {at:?}");
}

/// A pin drag belongs to the photo it started on: another photo made active while the button is held ends the drag
/// (its undo step closed) and nothing moves or is added on that photo, by index or by the held pointer (#2556).
#[test]
fn a_pin_drag_ends_when_another_photo_becomes_active() {
    let mut h = remove_tool();
    let a = h.app.session.active().expect("active photo");
    let b = h.app.session.visible_cloned().into_iter().find(|&id| id != a).expect("a second photo");
    let dot = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.3, 0.5)],
        size: 0.04,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.2)),
        ..Default::default()
    };
    for id in [a, b] {
        let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
        d.spots = vec![dot.clone()];
        h.app.session.set_develop(id, d, "spot").expect("set");
    }
    pointer(&mut h, "move", 0.3, 0.5);
    pointer(&mut h, "down", 0.3, 0.5);
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.3 + 0.02 * f64::from(i), 0.5);
    }
    let moved = spots(&h)[0].points[0];
    assert!(moved.x > 0.35, "the drag moves the pin on its photo: {moved:?}");
    h.app.run("library.select", json!({"ids": [b.0], "active": b.0})).expect("select");
    h.step();
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.4 + 0.04 * f64::from(i), 0.6);
    }
    pointer(&mut h, "up", 0.6, 0.6);
    assert_eq!(h.app.session.active(), Some(b));
    assert_eq!(spots(&h), vec![dot], "nothing moves or is added on the other photo");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
    let kept = h.app.session.develop_of(a).expect("settings").spots.clone();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].points[0], moved, "the first photo keeps where the drag left it");
}

/// A pin held still after the spot area limit refused its step sends nothing more until the pointer moves: the
/// refused step is not sent again every frame (renewing its message), and a move with the release, here far past the
/// refused stretch, still makes it up (#2556).
#[test]
fn a_pin_held_still_after_a_refused_step_does_not_send_it_again() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    let edge = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.02, 0.5)],
        size: 0.1,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.3)),
        ..Default::default()
    };
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 0.02)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.05)),
        ..Default::default()
    };
    let small = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.5, 0.03)], size: 0.005, ..stroke.clone() };
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let view = h.app.session.spot_view(id, &d);
    d.spots = vec![edge.clone()];
    let mut total = edge.area_in(&view);
    for spot in [stroke, small] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    h.app.session.set_develop(id, d, "spots").expect("set");
    assert!(h.app.run("spot.update", json!({"index": 0, "move": [0.48, 0.0]})).is_err(), "the middle is past the limit");
    pointer(&mut h, "move", 0.02, 0.5);
    pointer(&mut h, "down", 0.02, 0.5);
    for i in 1..=25 {
        pointer(&mut h, "drag", 0.02 + 0.0194 * f64::from(i), 0.5);
    }
    let held = spots(&h)[0].points[0];
    assert!(held.x < 0.45, "the pin was held back in the middle: {held:?}");
    assert!(h.app.ui.toast.is_some(), "the refused step said why");
    // held still: no step is sent, so the message is not renewed (nor shown again once dismissed)
    h.app.ui.toast = None;
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.ui.toast.is_none(), "nothing is sent while the pointer is held still: {:?}", h.app.ui.toast);
    assert_eq!(spots(&h)[0].points[0], held);
    // the pointer jumps past the stretch and lets go in the same frame
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.99, "y": 0.5}, {"kind": "up", "x": 0.99, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let at = spots(&h)[0].points[0];
    assert!((at.x - 0.99).abs() < 0.01 && (at.y - 0.5).abs() < 0.01, "the release makes up what was refused: {at:?}");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

/// The Size slider of a spot, held still after the spot area limit refused its value, does not send that value again
/// every frame (renewing the message), as a pin drag does not (#2556).
#[test]
fn a_size_slider_held_still_after_a_refused_value_does_not_send_it_again() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 1.0)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.02, 0.0)),
        ..Default::default()
    };
    let small = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.5, 0.5)], size: 0.01, ..stroke.clone() };
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let view = h.app.session.spot_view(id, &d);
    d.spots = vec![small.clone()];
    let mut total = small.area_in(&view);
    for spot in [stroke, small] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    h.app.session.set_develop(id, d, "spots").expect("set");
    h.app.run("spot.select", json!({"index": 0})).expect("select");
    h.step();
    h.step();
    let track = crate::control::widget_rect(&h.app, "slider:ui.removeSize").expect("the Size slider");
    let thumb = crate::control::widget_rect(&h.app, "sliderThumb:ui.removeSize").map_or(track.left_center(), |r| r.center());
    let press = |pressed: bool, at: egui::Pos2| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    h.events.push(egui::Event::PointerMoved(thumb));
    h.step();
    h.events.push(press(true, thumb));
    h.step();
    let to = egui::pos2(track.right() - 4.0, thumb.y);
    for i in 1..=4 {
        h.events.push(egui::Event::PointerMoved(thumb + (to - thumb) * (i as f32 / 4.0)));
        h.step();
    }
    assert!((spots(&h)[0].size - 0.01).abs() < 1e-9, "the larger size is refused: {}", spots(&h)[0].size);
    assert!(h.app.ui.toast.is_some(), "the refused value said why");
    h.app.ui.toast = None;
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.ui.toast.is_none(), "nothing is sent while the pointer is held still: {:?}", h.app.ui.toast);
    h.events.push(press(false, to));
    h.step();
    assert!(h.app.session.interaction.is_none(), "the slider's undo step is closed");
}

/// Three small spots apart from each other, each with its source below it, on the active photo.
fn three_spots(h: &mut Headless) -> Vec<lightcraft_develop::Spot> {
    let id = h.app.session.active().expect("active photo");
    let dot = |x: f64, y: f64| lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(x, y)],
        size: 0.02,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.15)),
        ..Default::default()
    };
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    d.spots = vec![dot(0.2, 0.3), dot(0.5, 0.3), dot(0.8, 0.3)];
    h.app.session.set_develop(id, d, "spots").expect("set");
    spots(h)
}

fn execute(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// A pin drag ends when the spot it names by index is no longer the one it last wrote, whatever changed it while the
/// button is held (`change`): after it, the held pointer moves nothing, and the drag's undo step is closed (#2556,
/// #7122). `source`: the source end of the second spot is dragged, else its pin.
fn a_drag_ends_when_its_spot_changes(source: bool, change: impl FnOnce(&mut Headless)) {
    let mut h = remove_tool();
    three_spots(&mut h);
    execute(&mut h, "spot.select", json!({"index": 1}));
    let (x, y) = if source { (0.5, 0.45) } else { (0.5, 0.3) };
    pointer(&mut h, "move", x, y);
    pointer(&mut h, "down", x, y);
    for i in 1..=4 {
        pointer(&mut h, "drag", x + 0.01 * f64::from(i), y);
    }
    let moved = spots(&h);
    let (target, offset) = (moved[1].points[0], moved[1].source_offset.expect("source"));
    if source {
        assert!(offset.x > 0.03, "the drag moves the source: {offset:?}");
    } else {
        assert!(target.x > 0.53, "the drag moves the pin: {target:?}");
    }
    change(&mut h);
    let after = spots(&h);
    for i in 1..=5 {
        pointer(&mut h, "drag", x + 0.04 + 0.03 * f64::from(i), y + 0.02 * f64::from(i));
    }
    pointer(&mut h, "up", x + 0.2, y + 0.1);
    assert_eq!(spots(&h), after, "no spot moves once the drag's spot is gone from its index");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

#[test]
fn a_pin_drag_ends_when_its_spot_is_deleted() {
    // the Delete key deletes the selected spot (the dragged one): the third takes its index
    a_drag_ends_when_its_spot_changes(false, |h| execute(h, "spot.delete", json!({})));
}

#[test]
fn a_pin_drag_ends_when_a_spot_before_it_is_deleted_over_the_control_channel() {
    a_drag_ends_when_its_spot_changes(false, |h| execute(h, "spot.delete", json!({"index": 0})));
}

#[test]
fn a_pin_drag_ends_when_its_spot_is_changed_over_the_control_channel() {
    a_drag_ends_when_its_spot_changes(false, |h| execute(h, "spot.update", json!({"index": 1, "size": 0.03})));
}

#[test]
fn a_source_drag_ends_when_a_spot_before_it_is_deleted() {
    a_drag_ends_when_its_spot_changes(true, |h| execute(h, "spot.delete", json!({"index": 0})));
}

#[test]
fn a_pin_drag_ends_with_undo() {
    a_drag_ends_when_its_spot_changes(false, |h| execute(h, "edit.undo", json!({})));
}

/// Issue #7122: a spot deleted before the drag, and its deletion undone while the button is held, takes the dragged
/// spot's index back: the rest of the drag moves neither it nor the dragged spot.
#[test]
fn undoing_a_delete_mid_drag_moves_no_other_spot() {
    let mut h = remove_tool();
    let all = three_spots(&mut h);
    execute(&mut h, "spot.delete", json!({"index": 0}));
    // the third spot is second now
    execute(&mut h, "spot.select", json!({"index": 1}));
    pointer(&mut h, "move", 0.8, 0.3);
    pointer(&mut h, "down", 0.8, 0.3);
    for i in 1..=3 {
        pointer(&mut h, "drag", 0.8 + 0.01 * f64::from(i), 0.3);
    }
    for _ in 0..3 {
        if spots(&h).len() == 3 {
            break;
        }
        execute(&mut h, "edit.undo", json!({}));
    }
    let after = spots(&h);
    assert_eq!(after.len(), 3, "the deletion is undone");
    assert_eq!(after[1], all[1], "the second spot is the one deleted before the drag's: as it was");
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.83 + 0.02 * f64::from(i), 0.3 + 0.03 * f64::from(i));
    }
    pointer(&mut h, "up", 0.95, 0.45);
    assert_eq!(spots(&h), after, "nothing moves after the undo");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

#[test]
fn a_pin_drag_ends_with_redo() {
    let mut h = remove_tool();
    three_spots(&mut h);
    // a step to redo: the first spot deleted, then undone
    execute(&mut h, "spot.delete", json!({"index": 0}));
    execute(&mut h, "edit.undo", json!({}));
    assert_eq!(spots(&h).len(), 3);
    execute(&mut h, "spot.select", json!({"index": 1}));
    pointer(&mut h, "move", 0.5, 0.3);
    pointer(&mut h, "down", 0.5, 0.3);
    for i in 1..=3 {
        pointer(&mut h, "drag", 0.5 + 0.01 * f64::from(i), 0.3);
    }
    let r = h.request("engine.execute", json!({"command": "edit.redo"}), T);
    h.step();
    let after = spots(&h);
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.53 + 0.02 * f64::from(i), 0.3 + 0.03 * f64::from(i));
    }
    pointer(&mut h, "up", 0.65, 0.45);
    assert_eq!(spots(&h), after, "nothing moves after the redo ({r})");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

/// Spots added after the dragged one (Find Dust, a stroke over the control channel) leave it at its index: the drag
/// goes on with it, and moves nothing else.
#[test]
fn a_pin_drag_goes_on_when_spots_are_added_after_it() {
    let mut h = remove_tool();
    three_spots(&mut h);
    execute(&mut h, "spot.select", json!({"index": 1}));
    pointer(&mut h, "move", 0.5, 0.3);
    pointer(&mut h, "down", 0.5, 0.3);
    for i in 1..=3 {
        pointer(&mut h, "drag", 0.5 + 0.01 * f64::from(i), 0.3);
    }
    let found = h.request("engine.execute", json!({"command": "spot.findDust"}), T);
    h.step();
    execute(&mut h, "spot.add", json!({"points": [[0.3, 0.8]], "size": 0.02}));
    let before = spots(&h);
    assert!(before.len() > 3, "a spot was added: {found}");
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.53 + 0.02 * f64::from(i), 0.3);
    }
    pointer(&mut h, "up", 0.63, 0.3);
    let now = spots(&h);
    let p = now[1].points[0];
    assert!((p.x - 0.63).abs() < 0.01 && (p.y - 0.3).abs() < 0.01, "the dragged spot follows the pointer: {p:?}");
    for (i, (a, b)) in before.iter().zip(&now).enumerate() {
        if i != 1 {
            assert_eq!(a, b, "spot {i} does not move");
        }
    }
    assert_eq!(now.len(), before.len());
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

/// A pin dragged into a stretch the spot area limit refuses, then back to where its last allowed move left it, sends
/// nothing there (it is where the pointer is), and from there it follows the pointer again: nothing refused before is
/// added to the next move (#2556).
#[test]
fn a_pin_dragged_back_from_a_refused_stretch_follows_the_pointer() {
    let mut h = remove_tool();
    let id = h.app.session.active().expect("active photo");
    let edge = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.02, 0.5)],
        size: 0.1,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.3)),
        ..Default::default()
    };
    let stroke = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 0.02)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.0, 0.05)),
        ..Default::default()
    };
    let small = lightcraft_develop::Spot { points: vec![lightcraft_geom::Point::new(0.5, 0.03)], size: 0.005, ..stroke.clone() };
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let view = h.app.session.spot_view(id, &d);
    d.spots = vec![edge.clone()];
    let mut total = edge.area_in(&view);
    for spot in [stroke, small] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            d.spots.push(spot.clone());
        }
    }
    h.app.session.set_develop(id, d, "spots").expect("set");
    pointer(&mut h, "move", 0.02, 0.5);
    pointer(&mut h, "down", 0.02, 0.5);
    // a move right enlarges the part of the edge spot on the photo, which the limit refuses from the first step
    let start = spots(&h)[0].points[0];
    for x in [0.1, 0.2, 0.3] {
        pointer(&mut h, "drag", x, 0.5);
    }
    assert_eq!(spots(&h)[0].points[0], start, "the pin was held back");
    assert!(h.app.ui.toast.is_some(), "the refused move said why");
    h.app.ui.toast = None;
    // back over the pin, where the button went down: nothing to send
    pointer(&mut h, "drag", 0.02, 0.5);
    assert!(h.app.ui.toast.is_none(), "nothing is refused where the pin is: {:?}", h.app.ui.toast);
    assert_eq!(spots(&h)[0].points[0], start);
    // and from there the pin follows the pointer to the left (off the photo, which the limit allows), with nothing of
    // the refused stretch added
    for x in [0.005, 0.015, 0.0] {
        pointer(&mut h, "drag", x, 0.5);
        let at = spots(&h)[0].points[0];
        assert!((at.x - start.x - (x - 0.02)).abs() < 0.002 && (at.y - start.y).abs() < 0.002, "the pin is under the pointer at {x}: {at:?}");
    }
    assert!(h.app.ui.toast.is_none(), "no move back is refused: {:?}", h.app.ui.toast);
    pointer(&mut h, "up", 0.0, 0.5);
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
    // only a refusal by the limit says why: another error (a stale index) stays as quiet as before
    assert!(h.app.run("spot.update", json!({"index": 9999, "size": 0.02})).is_err());
    assert!(h.app.ui.toast.is_none(), "no message for an index that names no spot: {:?}", h.app.ui.toast);
}
