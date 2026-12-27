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

/// `]` (the bigger brush) pressed while a pin is held resizes the dragged spot, and the drag goes on: the pin moves
/// with the pointer, nothing else moves, and the resize and the move are one undo step, as before the limit (#2556).
#[test]
fn a_bracket_key_resizes_a_dragged_spot_and_the_drag_goes_on() {
    let mut h = remove_tool();
    let before = three_spots(&mut h);
    execute(&mut h, "spot.select", json!({"index": 1}));
    let steps = h.app.session.undo.len();
    pointer(&mut h, "move", 0.5, 0.3);
    pointer(&mut h, "down", 0.5, 0.3);
    for i in 1..=4 {
        pointer(&mut h, "drag", 0.5 + 0.01 * f64::from(i), 0.3);
    }
    h.app.run("brush.larger", json!({})).expect("brush.larger");
    h.step();
    let grown = spots(&h)[1].clone();
    assert!(grown.size > before[1].size, "the key resized the held spot: {grown:?}");
    let from = grown.points[0];
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.54 + 0.03 * f64::from(i), 0.3 + 0.02 * f64::from(i));
        let at = spots(&h)[1].points[0];
        let want = (from.x + 0.03 * f64::from(i), from.y + 0.02 * f64::from(i));
        assert!((at.x - want.0).abs() < 0.002 && (at.y - want.1).abs() < 0.002, "the pin moves with the pointer to {want:?}: {at:?}");
    }
    pointer(&mut h, "up", 0.69, 0.4);
    let after = spots(&h);
    assert_eq!(after[1].size, grown.size, "the drag kept the new size");
    assert_eq!((&after[0], &after[2]), (&before[0], &before[2]), "no other spot moves");
    assert_eq!(h.app.session.undo.len(), steps + 1, "the resize joined the drag's undo step");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

/// The wheel turned over a held pin resizes its spot, and the drag goes on as before the limit: the pin moves with the
/// pointer (#2556).
#[test]
fn the_wheel_over_a_dragged_spot_leaves_the_drag_going() {
    let mut h = remove_tool();
    let before = three_spots(&mut h);
    execute(&mut h, "spot.select", json!({"index": 1}));
    pointer(&mut h, "move", 0.5, 0.3);
    pointer(&mut h, "down", 0.5, 0.3);
    for i in 1..=4 {
        pointer(&mut h, "drag", 0.5 + 0.01 * f64::from(i), 0.3);
    }
    wheel(&mut h, 1.0, egui::Modifiers::NONE);
    h.step();
    let turned = spots(&h)[1].clone();
    assert!(turned.size != before[1].size, "the wheel resized the held spot: {turned:?}");
    let from = turned.points[0];
    for i in 1..=5 {
        pointer(&mut h, "drag", 0.54 + 0.03 * f64::from(i), 0.3 + 0.02 * f64::from(i));
    }
    pointer(&mut h, "up", 0.69, 0.4);
    let after = spots(&h);
    let at = after[1].points[0];
    assert!((at.x - from.x - 0.15).abs() < 0.002 && (at.y - from.y - 0.1).abs() < 0.002, "the pin moved with the pointer: {at:?}");
    assert_eq!((&after[0], &after[2]), (&before[0], &before[2]), "no other spot moves");
    assert!(h.app.session.interaction.is_none(), "no undo step is left open");
}

/// A large spot at the left edge, half off the photo, then spots up to the spot area limit: a move of the edge spot to
/// the right puts more of it on the photo, which the limit refuses; a move left or along the edge it allows.
fn spots_at_the_limit(h: &mut Headless) -> Vec<lightcraft_develop::Spot> {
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
    assert!(h.app.run("spot.update", json!({"index": 0, "move": [0.05, 0.0]})).is_err(), "a move right is past the limit");
    h.app.ui.toast = None;
    spots(h)
}

/// A pin drag that the spot area limit refuses ends there (#2556): the pin stays where the limit last let it go, the
/// moves before are one undo step, the message says why once, and the button still held does nothing until it is let
/// go: moving on or back, holding still, or a stroke where the pointer is let go. Pressing the pin again drags it on.
#[test]
fn a_pin_drag_the_limit_refuses_ends_there() {
    let mut h = remove_tool();
    let before = spots_at_the_limit(&mut h);
    let steps = h.app.session.undo.len();
    pointer(&mut h, "move", 0.02, 0.5);
    pointer(&mut h, "down", 0.02, 0.5);
    // down along the edge, which the limit allows
    for y in [0.52, 0.54] {
        pointer(&mut h, "drag", 0.02, y);
    }
    let kept = spots(&h)[0].points[0];
    assert!((kept.y - 0.54).abs() < 0.002, "the pin follows the pointer while the limit allows it: {kept:?}");
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
    // a step to the right, refused: the drag ends
    pointer(&mut h, "drag", 0.1, 0.54);
    assert_eq!(spots(&h)[0].points[0], kept, "the pin stays where the limit last let it go");
    assert!(h.app.ui.toast.is_some(), "the refused move said why");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed at the refusal");
    assert_eq!(h.app.session.undo.len(), steps + 1, "the moves before the refusal are one undo step");
    h.app.ui.toast = None;
    // the button still held: on, back over the pin, along the edge, held still, then let go away from every spot
    for (x, y) in [(0.3, 0.54), (0.02, 0.54), (0.02, 0.6), (0.02, 0.6), (0.3, 0.8)] {
        pointer(&mut h, "drag", x, y);
    }
    for _ in 0..3 {
        h.step();
    }
    pointer(&mut h, "up", 0.3, 0.8);
    let after = spots(&h);
    assert_eq!(after.len(), before.len(), "no spot is added by the pointer let go");
    assert_eq!(after[0].points[0], kept, "nothing moves the pin after the drag ended");
    assert_eq!(&after[1..], &before[1..], "nothing moves another spot");
    assert!(h.app.ui.toast.is_none(), "the message is not said again: {:?}", h.app.ui.toast);
    assert_eq!(h.app.session.undo.len(), steps + 1, "no other undo step");
    assert!(h.app.session.interaction.is_none());
    // pressing the pin again drags it on
    pointer(&mut h, "move", kept.x, kept.y);
    pointer(&mut h, "down", kept.x, kept.y);
    for y in [kept.y + 0.02, kept.y + 0.04] {
        pointer(&mut h, "drag", kept.x, y);
    }
    pointer(&mut h, "up", kept.x, kept.y + 0.04);
    let on = spots(&h)[0].points[0];
    assert!((on.y - kept.y - 0.04).abs() < 0.002 && (on.x - kept.x).abs() < 0.002, "a new press drags the pin on: {on:?}");
    assert_eq!(h.app.session.undo.len(), steps + 2);
}

/// A pin drag refused at its first step leaves no undo step, and Delete pressed after the refusal with the button still
/// held removes the dragged spot and moves no other one when the pointer moves on (#2556).
#[test]
fn delete_after_a_refused_pin_drag_moves_no_other_spot() {
    let mut h = remove_tool();
    let before = spots_at_the_limit(&mut h);
    let steps = h.app.session.undo.len();
    pointer(&mut h, "move", 0.02, 0.5);
    pointer(&mut h, "down", 0.02, 0.5);
    pointer(&mut h, "drag", 0.3, 0.5);
    assert_eq!(spots(&h), before, "the first step was refused");
    assert_eq!(h.app.session.undo.len(), steps, "a drag that moved nothing leaves no undo step");
    let r = h.request("ui.key", json!({"key": "Delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(spots(&h), before[1..].to_vec(), "Delete removed the dragged spot");
    for x in [0.31, 0.4, 0.5] {
        pointer(&mut h, "drag", x, 0.5);
    }
    pointer(&mut h, "up", 0.5, 0.5);
    assert_eq!(spots(&h), before[1..].to_vec(), "no other spot moves");
    assert!(h.app.session.interaction.is_none());
}
