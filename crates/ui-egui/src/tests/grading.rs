//! Headless tests of the Color Grading flyout (issue #737): the 3-Way / Shadows / Midtones /
//! Highlights / Global tabs, the equal-size wheels, and each wheel's eye that hides its effect for viewing.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use lightcraft_catalog::{Flag, MemStore, Op};
use lightcraft_develop::Mask;
use lightcraft_engine::library::LibraryStores;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    demo_at_width(crate::state::RIGHT_WIDTH.default)
}

fn demo_at_width(right_width: f32) -> Headless {
    demo_at_size(right_width, 2400.0)
}

fn demo_at_size(right_width: f32, height: f32) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.right_width = right_width;
    let mut h = Headless::new(app, [1400.0, height], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    if !h.app.ui.section_open("color") {
        h.app.ui.toggle_section("color");
    }
    if !h.app.ui.flyout_open("grading") {
        h.app.ui.toggle_flyout("grading");
    }
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

#[test]
fn three_way_is_the_default_with_three_equal_wheels() {
    let h = demo();
    assert_eq!(h.app.ui.grading_mode, "3way");
    let sizes: Vec<f32> = ["shadows", "midtones", "highlights"].iter().map(|k| widget(&h, &format!("wheel:{k}")).unwrap().width()).collect();
    assert!(sizes.iter().all(|w| (w - sizes[0]).abs() < 0.5), "{sizes:?}");
    for tab in ["3way", "shadows", "midtones", "highlights"] {
        assert!(widget(&h, &format!("icon:grading-{tab}")).is_some(), "tab {tab}");
    }
}

#[test]
fn each_single_wheel_has_a_color_swatch_and_a_preset_is_one_undo_step() {
    let mut h = demo();
    h.view.ctx.enable_accesskit();
    assert!(widget(&h, "icon:gradingColor").is_none());
    for (key, name) in [("shadows", "Shadows Color"), ("midtones", "Midtones Color"), ("highlights", "Highlights Color"), ("global", "Global Color")]
    {
        click(&mut h, &format!("icon:grading-{key}"));
        let id = crate::control::widget_hit(&h.app, "icon:gradingColor").expect("the single wheel's swatch").id;
        let tree = h.view.accesskit.as_ref().unwrap();
        let node = tree.nodes.iter().find(|(node_id, _)| *node_id == id.accesskit_id()).map(|(_, node)| node).unwrap();
        assert_eq!(node.role(), egui::accesskit::Role::Button);
        assert_eq!(node.label(), Some(name));
    }

    h.app.run("develop.set", json!({"values": {"grading.global.hue": 20, "grading.global.sat": 10, "grading.global.lum": 17}})).unwrap();
    h.step();
    let swatch_value = |h: &Headless| {
        let id = crate::control::widget_hit(&h.app, "icon:gradingColor").unwrap().id;
        h.view.accesskit.as_ref().unwrap().nodes.iter().find(|(node_id, _)| *node_id == id.accesskit_id()).unwrap().1.value().unwrap().to_owned()
    };
    let before = swatch_value(&h);
    let undo = h.app.session.undo.len();
    click(&mut h, "icon:gradingColor");
    click(&mut h, "gradingColor:teal");
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert_eq!(wheel_value(&h, "global"), (180.0, 60.0));
    assert_ne!(swatch_value(&h), before);
    h.app.run("edit.undo", json!({})).unwrap();
    h.step();
    assert_eq!(swatch_value(&h), before);
}

#[test]
fn three_way_targets_are_separate_at_minimum_panel_width() {
    let mut h = demo_at_width(crate::state::RIGHT_WIDTH.min);
    let keys = ["shadows", "midtones", "highlights"];
    // Face the lower handles toward each other, then toward the upper row.
    for hues in [[0.0, 270.0, 180.0], [90.0, 270.0, 90.0]] {
        for (key, hue) in keys.into_iter().zip(hues) {
            set_wheel(&mut h, key, hue, 50.0);
        }
        let targets = keys.map(|key| ["wheel", "wheelHue", "wheelEye"].map(|part| widget(&h, &format!("{part}:{key}")).unwrap()));
        for (i, wheel) in targets.iter().enumerate() {
            for other in targets.iter().skip(i + 1) {
                assert!(wheel.iter().all(|r| other.iter().all(|s| !r.intersects(*s))), "{wheel:?} overlaps {other:?}");
            }
        }
    }
}

#[test]
fn a_range_tab_shows_one_bigger_wheel_and_its_hue_and_saturation() {
    let mut h = demo();
    let small = widget(&h, "wheel:shadows").unwrap().width();
    click(&mut h, "icon:grading-shadows");
    assert_eq!(h.app.ui.grading_mode, "shadows");
    assert!(widget(&h, "wheel:shadows").unwrap().width() > small);
    assert!(widget(&h, "wheel:midtones").is_none() && widget(&h, "wheel:highlights").is_none());
    for c in ["grading.shadows.hue", "grading.shadows.sat", "grading.shadows.lum", "grading.blending", "grading.balance"] {
        assert!(h.app.widgets.iter().any(|(w, _)| w.contains(c)), "slider {c}");
    }
    assert!(!h.app.widgets.iter().any(|(w, _)| w.contains("grading.midtones.lum")));
}

#[test]
fn the_eye_hides_a_wheel_for_viewing_only_and_resets_on_another_photo() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    h.app.session.execute("develop.set", &json!({"values": {"grading.midtones.sat": 50}})).unwrap();
    h.step();
    let r = h.request("ui.hoverWidget", json!({"id": "wheel:midtones"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "wheelEye:midtones");
    assert_eq!(h.app.ui.grading_hidden_for(id), [false, true, false, false]);
    // not an edit
    assert_eq!(h.app.session.catalog.photo(id).unwrap().develop.grading.midtones.sat, 50.0);
    // the eye stays on screen while the wheel is hidden, and shows it again
    h.request("ui.move", json!({"x": 5.0, "y": 5.0}), T);
    h.step();
    assert!(widget(&h, "wheelEye:midtones").is_some());
    click(&mut h, "wheelEye:midtones");
    assert_eq!(h.app.ui.grading_hidden_for(id), [false; 4]);
    // hidden state belongs to one photo
    h.app.ui.set_grading_hidden(id, 0, true);
    let other = lightcraft_catalog::PhotoId(id.0 + 1);
    assert_eq!(h.app.ui.grading_hidden_for(other), [false; 4]);
}

#[test]
fn the_global_tab_shows_one_bigger_wheel_without_blending_or_balance() {
    let mut h = demo();
    let small = widget(&h, "wheel:shadows").unwrap().width();
    assert!(widget(&h, "wheel:global").is_none(), "3-Way has no global wheel");
    click(&mut h, "icon:grading-global");
    assert!(widget(&h, "wheel:global").unwrap().width() > small);
    for key in ["shadows", "midtones", "highlights"] {
        assert!(widget(&h, &format!("wheel:{key}")).is_none(), "{key}");
    }
    let slider = |c: &str| h.app.widgets.iter().any(|(w, _)| w.contains(c));
    for c in ["grading.global.hue", "grading.global.sat", "grading.global.lum"] {
        assert!(slider(c), "slider {c}");
    }
    assert!(!slider("grading.blending") && !slider("grading.balance"));
}

#[test]
fn a_wheels_accessible_name_uses_its_translated_label_not_its_key() {
    let mut h = demo();
    h.view.ctx.enable_accesskit();
    click(&mut h, "icon:grading-global");
    h.step();
    h.step();
    let name = format!("{} {}", crate::i18n::tr("Color wheel"), crate::i18n::tr("Global"));
    let labels: Vec<String> = h.view.accesskit.as_ref().unwrap().nodes.iter().filter_map(|(_, n)| n.label().map(str::to_owned)).collect();
    assert!(labels.contains(&name), "{name:?} not among {labels:?}");
    assert!(!labels.iter().any(|l| l.ends_with(" global")), "the lowercase key is not a name");
}

#[test]
fn dragging_the_global_wheel_edits_only_it_in_one_undo_step_and_a_double_click_resets_it() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    click(&mut h, "icon:grading-global");
    let grading = |h: &Headless| h.app.session.catalog.photo(id).unwrap().develop.grading;
    let before = grading(&h);
    let undo = h.app.session.undo.len();
    let r = h.request("ui.dragWidget", json!({"id": "wheel:global", "dx": 20.0, "dy": -20.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let after = grading(&h);
    assert!(after.global.sat > 0.0 && after.global.hue != before.global.hue, "{:?}", after.global);
    assert_eq!((after.shadows, after.midtones, after.highlights), (before.shadows, before.midtones, before.highlights));
    assert_eq!(h.app.session.undo.len(), undo + 1, "one undo step per drag");
    // not counted into the drag's press
    for _ in 0..60 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": "wheel:global", "count": 2, "fx": 0.7, "fy": 0.3}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((grading(&h).global.hue, grading(&h).global.sat), (0.0, 0.0));
}

#[test]
fn a_global_tint_marks_the_global_tab_until_it_is_cleared() {
    let mut h = demo();
    assert!(widget(&h, "gradingEdited:global").is_none());
    for control in ["grading.global.sat", "grading.global.lum"] {
        for (value, marked) in [(20, true), (0, false)] {
            h.app.session.execute("develop.set", &json!({"values": {control: value}})).unwrap();
            h.step();
            h.step();
            assert_eq!(widget(&h, "gradingEdited:global").is_some(), marked, "{control} = {value}");
        }
    }
}

#[test]
fn the_global_eye_hides_the_global_tint_for_viewing_only() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    h.app.session.execute("develop.set", &json!({"values": {"grading.global.sat": 50}})).unwrap();
    click(&mut h, "icon:grading-global");
    let r = h.request("ui.hoverWidget", json!({"id": "wheel:global"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "wheelEye:global");
    assert_eq!(h.app.ui.grading_hidden_for(id), [false, false, false, true]);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().develop.grading.global.sat, 50.0);
}

#[test]
fn a_hidden_global_wheel_is_marked_on_its_tab_from_every_tab() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    click(&mut h, "icon:grading-global");
    assert!(widget(&h, "gradingHidden:global").is_none());
    let r = h.request("ui.hoverWidget", json!({"id": "wheel:global"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "wheelEye:global");
    assert_eq!(h.app.ui.grading_hidden_for(id), [false, false, false, true]);
    assert!(widget(&h, "gradingHidden:global").is_some(), "marked in the Global tab");
    // 3-Way mounts no Global eye: the tab says so
    click(&mut h, "icon:grading-3way");
    assert!(widget(&h, "wheelEye:global").is_none());
    assert!(widget(&h, "gradingHidden:global").is_some(), "marked in 3-Way");
    // the mark is for the hidden state, not for an edit
    assert!(widget(&h, "gradingEdited:global").is_none());
    click(&mut h, "icon:grading-shadows");
    assert!(widget(&h, "gradingHidden:global").is_some(), "marked in a range tab");
    // showing the wheel again clears it
    h.app.ui.set_grading_hidden(id, 3, false);
    h.step();
    h.step();
    assert!(widget(&h, "gradingHidden:global").is_none());
}

#[test]
fn hovering_a_three_way_wheel_shows_its_hue_and_saturation() {
    let mut h = demo_at_width(crate::state::RIGHT_WIDTH.min);
    for (key, hue, readout) in [("shadows", 220.0, "H 220°  S 100"), ("highlights", 310.0, "H 310°  S 100")] {
        set_wheel(&mut h, key, hue, 100.0);
        assert!(!h.painted_text().iter().any(|t| t == readout), "hidden until hovered");
        let r = h.request("ui.hoverWidget", json!({"id": format!("wheel:{key}")}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let shapes = h.view.painted_shapes();
        let text_rect = |label: &str| {
            shapes.iter().find_map(|shape| match shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect()),
                _ => None,
            })
        };
        let label_rect = text_rect(crate::i18n::tr("Midtones")).unwrap();
        let readout_rect = text_rect(readout).unwrap();
        assert!(readout_rect.top() > label_rect.bottom(), "{key} readout {readout_rect:?} must clear Midtones {label_rect:?}");
    }
}

#[test]
fn wheel_pick_reads_the_angle_and_distance_and_honours_a_lock() {
    use crate::panels::edit::{WheelLock, wheel_pick};
    let close = |a: f32, b: f32| (a - b).abs() < 0.01;
    // free: hue from the angle (screen y points down), saturation from the distance
    let (h, s) = wheel_pick(egui::vec2(0.0, -20.0), 40.0, None);
    assert!(close(h, 90.0) && close(s, 50.0), "{h} {s}");
    // hue locked at 0°: a rough drag up and right keeps the hue; only the part along the spoke counts
    let (h, s) = wheel_pick(egui::vec2(30.0, -12.0), 40.0, Some(WheelLock::Hue(0.0)));
    assert!(close(h, 0.0) && close(s, 75.0), "{h} {s}");
    // past the centre or the rim: clamped to 0..100
    assert_eq!(wheel_pick(egui::vec2(-10.0, 0.0), 40.0, Some(WheelLock::Hue(0.0))).1, 0.0);
    assert_eq!(wheel_pick(egui::vec2(90.0, 0.0), 40.0, Some(WheelLock::Hue(0.0))).1, 100.0);
    assert_eq!(wheel_pick(egui::vec2(90.0, 0.0), 40.0, None).1, 100.0);
    // saturation locked: the hue follows the pointer's angle whatever its distance
    let (h, s) = wheel_pick(egui::vec2(0.0, -39.0), 40.0, Some(WheelLock::Sat(25.0)));
    assert!(close(h, 90.0) && close(s, 25.0), "{h} {s}");
    let (h, s) = wheel_pick(egui::vec2(-3.0, 0.0), 40.0, Some(WheelLock::Sat(25.0)));
    assert!(close(h, 180.0) && close(s, 25.0), "{h} {s}");
    // a degenerate radius doesn't divide by zero
    assert!(wheel_pick(egui::vec2(1.0, 1.0), 0.0, None).1.is_finite());
}

#[test]
fn wheel_pick_never_returns_nan_or_inf() {
    use crate::panels::edit::{WheelLock, wheel_pick};
    let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let locks = [None, Some(WheelLock::Hue(f32::NAN)), Some(WheelLock::Hue(400.0)), Some(WheelLock::Sat(f32::NAN)), Some(WheelLock::Sat(250.0))];
    for lock in locks {
        for x in bad {
            for rad in [0.0, -5.0, f32::NAN, 40.0] {
                for v in [egui::vec2(x, 3.0), egui::vec2(3.0, x), egui::vec2(x, x), egui::vec2(0.0, 0.0)] {
                    let (h, s) = wheel_pick(v, rad, lock);
                    assert!(h.is_finite() && s.is_finite() && (0.0..=100.0).contains(&s), "{v:?} {rad} {lock:?} -> {h} {s}");
                }
            }
        }
    }
    // at the exact centre a saturation lock still answers
    assert_eq!(wheel_pick(egui::Vec2::ZERO, 40.0, Some(WheelLock::Sat(30.0))).1, 30.0);
}

#[test]
fn a_grab_keeps_the_pucks_own_hue_not_the_pointers_angle() {
    use crate::panels::edit::{WheelGrab, WheelLock, WheelMods};
    let shift = WheelMods { keep_hue: true, ..Default::default() };
    // the puck is at 100° / 60 %, the pointer grabs it at 10°: the locked hue is 100°
    let g = WheelGrab::new(shift, 100.0, 60.0, egui::vec2(30.0, -5.0), 40.0);
    assert_eq!(g.lock(), Some(WheelLock::Hue(100.0)));
    // a puck at the centre has no hue yet: the pointer's angle at the grab stands in for it
    let g = WheelGrab::new(shift, 100.0, 0.0, egui::vec2(0.0, -20.0), 40.0);
    match g.lock() {
        Some(WheelLock::Hue(h)) => assert!((h - 90.0).abs() < 0.01, "{h}"),
        other => panic!("{other:?}"),
    }
    // Cmd/Ctrl keeps the puck's saturation; Shift wins when both are down
    let m = crate::panels::edit::WheelMods::from_modifiers(egui::Modifiers { shift: true, command: true, ..Default::default() });
    assert!(m.keep_hue && !m.keep_sat);
    let m = crate::panels::edit::WheelMods::from_modifiers(egui::Modifiers { command: true, ..Default::default() });
    assert_eq!(WheelGrab::new(m, 100.0, 60.0, egui::Vec2::ZERO, 40.0).lock(), Some(WheelLock::Sat(60.0)));
    // nothing held: free
    assert_eq!(WheelGrab::new(WheelMods::default(), 100.0, 60.0, egui::Vec2::ZERO, 40.0).lock(), None);
}

#[test]
fn a_fine_grab_moves_the_puck_a_tenth_as_far_as_the_pointer() {
    use crate::panels::edit::{WheelGrab, WheelMods};
    let fine = WheelMods { fine: true, ..Default::default() };
    // the puck at 0° / 50 % on a wheel of radius 40 sits 20 right of the centre; the pointer
    // grabs it there and moves 10 up: the puck moves 1 up (hue ≈ 2.9°), not 10
    let g = WheelGrab::new(fine, 0.0, 50.0, egui::vec2(20.0, 0.0), 40.0);
    let (h, s) = g.pick(egui::vec2(20.0, -10.0), 40.0);
    assert!((h - (1.0f32 / 20.0).atan().to_degrees()).abs() < 0.01 && (s - 50.0 * (1.0 + 0.0025f32).sqrt()).abs() < 0.1, "{h} {s}");
    // with no travel the puck stays put, wherever the pointer grabbed it
    let g = WheelGrab::new(fine, 120.0, 30.0, egui::vec2(-5.0, 5.0), 40.0);
    let (h, s) = g.pick(egui::vec2(-5.0, 5.0), 40.0);
    assert!((h - 120.0).abs() < 0.01 && (s - 30.0).abs() < 0.01, "{h} {s}");
}

/// A wheel's size on screen: its radius.
fn wheel_radius(h: &Headless, key: &str) -> f32 {
    widget(h, &format!("wheel:{key}")).unwrap().width() / 2.0
}

/// Where a puck at `hue` / `sat` sits, from the centre of a wheel of radius `rad`.
fn puck(hue: f64, sat: f64, rad: f32) -> egui::Vec2 {
    let a = (hue as f32).to_radians();
    egui::vec2(a.cos(), -a.sin()) * rad * (sat as f32 / 100.0)
}

fn wheel_value(h: &Headless, key: &str) -> (f64, f64) {
    let id = h.app.session.active().unwrap();
    let g = h.app.session.catalog.photo(id).unwrap().develop.grading;
    let w = match key {
        "shadows" => g.shadows,
        "midtones" => g.midtones,
        "global" => g.global,
        _ => g.highlights,
    };
    (w.hue, w.sat)
}

fn set_wheel(h: &mut Headless, key: &str, hue: f64, sat: f64) {
    h.app.session.execute("develop.set", &json!({"values": {format!("grading.{key}.hue"): hue, format!("grading.{key}.sat"): sat}})).unwrap();
    h.step();
    h.step();
}

/// Drag the midtones wheel from `from` (an offset from its centre) by `by`, holding `mods`
/// (`shift`, `cmd`, `alt`); the puck's new hue and saturation, and how many undo steps it took.
fn drag_wheel(h: &mut Headless, from: egui::Vec2, by: egui::Vec2, mods: &[&str]) -> ((f64, f64), usize) {
    drag_wheel_of(h, "midtones", from, by, mods)
}

/// [`drag_wheel`] on the wheel `key` (it must be on screen).
fn drag_wheel_of(h: &mut Headless, key: &str, from: egui::Vec2, by: egui::Vec2, mods: &[&str]) -> ((f64, f64), usize) {
    let id = format!("wheel:{key}");
    let w = widget(h, &id).unwrap().width();
    let mut req = json!({"id": id, "fx": 0.5 + from.x / w, "fy": 0.5 + from.y / w, "dx": by.x, "dy": by.y, "steps": 12});
    for m in mods {
        req[*m] = json!(true);
    }
    let undo = h.app.session.undo.len();
    let r = h.request("ui.dragWidget", req, T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    (wheel_value(h, key), h.app.session.undo.len() - undo)
}

/// The distance a puck moved, in points.
fn travelled(rad: f32, a: (f64, f64), b: (f64, f64)) -> f32 {
    (puck(b.0, b.1, rad) - puck(a.0, a.1, rad)).length()
}

#[test]
fn shift_dragging_across_the_tangent_keeps_the_hue_and_moves_saturation() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let a = 30f32.to_radians();
    let radial = egui::vec2(a.cos(), -a.sin());
    let tangent = egui::vec2(-a.sin(), -a.cos());
    // grab the puck and go 10 points outward and 15 round the wheel (rad 40: +25 % saturation)
    let by = (radial * 10.0 + tangent * 15.0) * (rad / 40.0);
    let ((hue, sat), undo) = drag_wheel(&mut h, puck(30.0, 50.0, rad), by, &["shift"]);
    assert!((hue - 30.0).abs() <= 1.0, "hue stays: {hue}");
    assert!((sat - 75.0).abs() <= 1.5, "saturation follows the radial part: {sat}");
    assert_eq!(undo, 1, "one undo step per drag");
    // the same drag unconstrained does swing the hue round, so the lock is what held it
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let ((hue, _), undo) = drag_wheel(&mut h, puck(30.0, 50.0, rad), by, &[]);
    assert!(hue > 50.0, "unlocked, the hue follows the pointer: {hue}");
    assert_eq!(undo, 1);
}

#[test]
fn shift_drag_keeps_the_pucks_hue_wherever_the_pointer_grabs() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    // the puck is at 30°, the pointer grabs the wheel far off that angle (at 120°, and at 250°):
    // the hue stays the puck's own, it doesn't take the angle under the pointer
    for grab_angle in [120.0f64, 250.0] {
        set_wheel(&mut h, "midtones", 30.0, 50.0);
        let from = puck(grab_angle, 60.0, rad);
        let ((hue, sat), undo) = drag_wheel(&mut h, from, egui::vec2(8.0, -6.0) * (rad / 40.0), &["shift"]);
        assert!((hue - 30.0).abs() <= 1.0, "grabbed at {grab_angle}°, the hue is {hue}");
        let a = 30f32.to_radians();
        let end = from + egui::vec2(8.0, -6.0) * (rad / 40.0);
        let along = (end.x * a.cos() - end.y * a.sin()) / rad * 100.0;
        assert!((sat as f32 - along.clamp(0.0, 100.0)).abs() <= 1.5, "saturation is the pointer's part along the spoke: {sat} vs {along}");
        assert_eq!(undo, 1);
    }
}

#[test]
fn shift_drag_from_the_neutral_centre_locks_the_hue_where_the_pointer_grabbed() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    set_wheel(&mut h, "midtones", 0.0, 0.0);
    // no hue yet: the angle of the grab (90°, straight up) stands in for it
    let ((hue, sat), undo) = drag_wheel(&mut h, puck(90.0, 50.0, rad), egui::vec2(6.0, -10.0) * (rad / 40.0), &["shift"]);
    assert!((hue - 90.0).abs() <= 1.0, "{hue}");
    assert!((sat - 75.0).abs() <= 1.5, "{sat}");
    assert_eq!(undo, 1);
}

#[test]
fn cmd_drag_keeps_the_saturation_and_changes_only_the_hue() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    // drag the puck out to 200° at 90 % of the radius: the hue follows, the saturation stays
    let from = puck(30.0, 50.0, rad);
    let to = puck(200.0, 90.0, rad);
    let ((hue, sat), undo) = drag_wheel(&mut h, from, to - from, &["cmd"]);
    assert!((hue - 200.0).abs() <= 1.0, "{hue}");
    assert_eq!(sat, 50.0, "the saturation is held");
    assert_eq!(undo, 1, "one undo step per drag");
    // and the same drag without Cmd takes the pointer's saturation too
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let ((_, sat), _) = drag_wheel(&mut h, from, to - from, &[]);
    assert!((sat - 90.0).abs() <= 1.5, "{sat}");
}

#[test]
fn alt_drag_fine_adjusts_to_a_tenth_of_the_pointers_travel() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    let start = (30.0, 50.0);
    let from = puck(start.0, start.1, rad);
    let by = egui::vec2(20.0, 0.0) * (rad / 40.0);
    set_wheel(&mut h, "midtones", start.0, start.1);
    let (free, undo_free) = drag_wheel(&mut h, from, by, &[]);
    set_wheel(&mut h, "midtones", start.0, start.1);
    let (fine, undo_fine) = drag_wheel(&mut h, from, by, &["alt"]);
    let (free_move, fine_move) = (travelled(rad, start, free), travelled(rad, start, fine));
    let expect = by.length() * 0.1;
    assert!(free_move > by.length() * 0.7, "unmodified: the puck follows the pointer ({free_move})");
    assert!((fine_move - expect).abs() <= 1.5 * (rad / 40.0), "Alt: a tenth of {} is {expect}, moved {fine_move}", by.length());
    assert!(fine_move < free_move / 5.0);
    assert_eq!((undo_free, undo_fine), (1, 1));
}

#[test]
fn alt_works_with_shift_and_cmd_constraints() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    let from = puck(30.0, 50.0, rad);
    let a = 30f32.to_radians();
    // 20 points outward along the spoke, then 20 round the wheel
    let radial = egui::vec2(a.cos(), -a.sin()) * 20.0 * (rad / 40.0);
    let tangent = egui::vec2(-a.sin(), -a.cos()) * 20.0 * (rad / 40.0);
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let ((hue, sat), undo) = drag_wheel(&mut h, from, radial, &["shift", "alt"]);
    assert!((hue - 30.0).abs() <= 1.0, "{hue}");
    assert!((sat - 55.0).abs() <= 1.5, "20 points is 50 %, a tenth of it is 5: {sat}");
    assert_eq!(undo, 1);
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let ((hue, sat), undo) = drag_wheel(&mut h, from, tangent, &["cmd", "alt"]);
    assert_eq!(sat, 50.0);
    // 2 points round a circle 20 points from the centre: 0.1 rad ≈ 5.7°
    assert!((hue - 35.7).abs() <= 1.5, "{hue}");
    assert_eq!(undo, 1);
}

#[test]
fn the_global_wheel_honours_shift_cmd_and_alt_like_the_others() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    click(&mut h, "icon:grading-global");
    let rad = wheel_radius(&h, "global");
    let others = |h: &Headless| {
        let g = h.app.session.catalog.photo(id).unwrap().develop.grading;
        (g.shadows, g.midtones, g.highlights)
    };
    let before = others(&h);
    let from = puck(30.0, 50.0, rad);
    let a = 30f32.to_radians();
    let scale = rad / 40.0;
    // Shift: the puck's hue stays, the saturation follows the part of the drag along the spoke
    set_wheel(&mut h, "global", 30.0, 50.0);
    let by = (egui::vec2(a.cos(), -a.sin()) * 10.0 + egui::vec2(-a.sin(), -a.cos()) * 15.0) * scale;
    let ((hue, sat), undo) = drag_wheel_of(&mut h, "global", from, by, &["shift"]);
    assert!((hue - 30.0).abs() <= 1.0, "hue stays: {hue}");
    assert!((sat - 75.0).abs() <= 1.5, "saturation follows the radial part: {sat}");
    assert_eq!(undo, 1, "one undo step per drag");
    // Cmd: the saturation stays, the hue follows the pointer
    set_wheel(&mut h, "global", 30.0, 50.0);
    let to = puck(200.0, 90.0, rad);
    let ((hue, sat), undo) = drag_wheel_of(&mut h, "global", from, to - from, &["cmd"]);
    assert!((hue - 200.0).abs() <= 1.0, "{hue}");
    assert_eq!(sat, 50.0, "the saturation is held");
    assert_eq!(undo, 1);
    // Alt: a tenth of the pointer's travel
    set_wheel(&mut h, "global", 30.0, 50.0);
    let by = egui::vec2(20.0, 0.0) * scale;
    let ((hue, sat), undo) = drag_wheel_of(&mut h, "global", from, by, &["alt"]);
    let moved = travelled(rad, (30.0, 50.0), (hue, sat));
    assert!((moved - by.length() * 0.1).abs() <= 1.5 * scale, "Alt: a tenth of {} is moved, not {moved}", by.length());
    assert_eq!(undo, 1);
    // none of it touched the other wheels
    assert_eq!(others(&h), before);
}

#[test]
fn double_click_still_resets_the_wheel_with_a_modifier_held() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let r = h.request("ui.clickWidget", json!({"id": "wheel:midtones", "count": 2, "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(wheel_value(&h, "midtones"), (0.0, 0.0));
}

/// The wheels used to look muddy. Painted on screen, the rim of each hue reaches full
/// saturation at normal brightness and the centre is neutral.
#[test]
fn wheel_rim_is_fully_saturated_and_the_centre_neutral() {
    let mut h = demo();
    let img = h.snapshot(SETTLE);
    let r = widget(&h, "wheel:midtones").unwrap();
    let at = |dx: f32, dy: f32| {
        let p = r.center() + egui::vec2(dx, dy) * r.width() / 2.0;
        img[(p.x as usize, p.y as usize)]
    };
    for deg in [0.0f32, 60.0, 120.0, 180.0, 240.0, 300.0] {
        let a = deg.to_radians();
        let p = at(a.cos() * 0.93, -a.sin() * 0.93);
        let (hi, lo) = (p.r().max(p.g()).max(p.b()), p.r().min(p.g()).min(p.b()));
        assert!(hi >= 225 && lo <= 40, "rim at {deg}° is not a vivid hue: {p:?}");
    }
    // just off the centre (the puck sits on it at zero), the disc is still close to neutral
    let p = at(0.12, 0.12);
    let (hi, lo) = (p.r().max(p.g()).max(p.b()), p.r().min(p.g()).min(p.b()));
    assert!(hi - lo <= 40 && lo >= 100, "centre is not a neutral grey: {p:?}");
}

// ------------------------------------------------------------------ the hue handle (issue #6523)

/// Drag the midtones hue handle from where it is to `turn` degrees further round the wheel,
/// holding `mods`; the new hue and saturation, and how many undo steps it took.
fn drag_hue_handle(h: &mut Headless, turn: f32, mods: &[&str]) -> ((f64, f64), usize) {
    let c = widget(h, "wheel:midtones").unwrap().center();
    let v = widget(h, "wheelHue:midtones").unwrap().center() - c;
    let (sin, cos) = turn.to_radians().sin_cos();
    // counter-clockwise on screen (y points down), as hue runs
    let to = egui::vec2(v.x * cos + v.y * sin, v.y * cos - v.x * sin);
    let mut req = json!({"id": "wheelHue:midtones", "dx": to.x - v.x, "dy": to.y - v.y, "steps": 12});
    for m in mods {
        req[*m] = json!(true);
    }
    let undo = h.app.session.undo.len();
    let r = h.request("ui.dragWidget", req, T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    (wheel_value(h, "midtones"), h.app.session.undo.len() - undo)
}

/// The signed shortest turn from hue `a` to hue `b`, in degrees.
fn hue_turn(a: f64, b: f64) -> f64 {
    (b - a + 180.0).rem_euclid(360.0) - 180.0
}

#[test]
fn the_hue_handle_changes_the_hue_and_leaves_the_saturation_alone() {
    let mut h = demo();
    // the last two cross 0°/360°, one each way
    for (hue, turn) in [(100.0, 60.0), (200.0, -60.0), (340.0, 50.0), (20.0, -50.0)] {
        for sat in [0.0, 14.6, 100.0] {
            set_wheel(&mut h, "midtones", hue, sat);
            let ((new_hue, new_sat), undo) = drag_hue_handle(&mut h, turn, &[]);
            let turned = hue_turn(hue, new_hue);
            assert!((turned - f64::from(turn)).abs() <= 1.0, "{hue} by {turn}: turned {turned} to {new_hue}");
            assert!((0.0..360.0).contains(&new_hue), "{new_hue}");
            assert_eq!(new_sat, sat, "{hue} by {turn}");
            assert_eq!(undo, 1, "one undo step per drag");
        }
    }
}

#[test]
fn alt_drag_of_the_hue_handle_turns_about_a_tenth_as_far() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 100.0, 0.0);
    let turn = 100.0;
    let ((free, _), _) = drag_hue_handle(&mut h, turn, &[]);
    set_wheel(&mut h, "midtones", 100.0, 0.0);
    let ((fine, sat), undo) = drag_hue_handle(&mut h, turn, &["alt"]);
    let turned = hue_turn(100.0, fine);
    let expected = hue_turn(100.0, free) * 0.1;
    assert!(expected > 0.0);
    assert!((turned - expected).abs() <= 0.5, "Alt turned {turned}°, expected {expected}° before rounding");
    assert_eq!((sat, undo), (0.0, 1));
}

#[test]
fn the_hue_handle_leaves_the_eye_and_the_puck_usable() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    set_wheel(&mut h, "midtones", 225.0, 40.0);
    let r = h.request("ui.hoverWidget", json!({"id": "wheel:midtones"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "wheelEye:midtones");
    assert_eq!(h.app.ui.grading_hidden_for(id), [false, true, false, false]);
    assert_eq!(wheel_value(&h, "midtones"), (225.0, 40.0));
    // a saturated puck under the handle's side of the wheel is still the wheel's to drag
    set_wheel(&mut h, "midtones", 45.0, 100.0);
    let rad = wheel_radius(&h, "midtones");
    let from = puck(45.0, 100.0, rad);
    let ((_, sat), undo) = drag_wheel(&mut h, from, -from * 0.5, &[]);
    assert!(sat < 90.0, "dragged inward: {sat}");
    assert_eq!(undo, 1);
}

#[test]
fn dragging_from_the_eye_and_hue_handle_overlap_leaves_the_wheel_alone() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    set_wheel(&mut h, "midtones", 225.0, 40.0);
    let eye = widget(&h, "wheelEye:midtones").unwrap();
    let handle = widget(&h, "wheelHue:midtones").unwrap();
    let overlap = eye.intersect(handle);
    assert!(overlap.is_positive(), "the eye and handle must overlap for this drag");
    let undo = h.app.session.undo.len();
    let from = overlap.center();
    let to = from + egui::vec2(14.0, 14.0);
    pointer_event(&mut h, egui::Event::PointerMoved(from));
    button(&mut h, from, true);
    pointer_event(&mut h, egui::Event::PointerMoved(to));
    h.step();
    button(&mut h, to, false);
    assert_eq!(wheel_value(&h, "midtones"), (225.0, 40.0));
    assert_eq!(h.app.session.undo.len(), undo);
    assert_eq!(h.app.ui.grading_hidden_for(id), [false; 4]);
}

// ------------------------------------------------------------------ the held pointer (issue #1899)

fn pointer_event(h: &mut Headless, e: egui::Event) {
    h.events.push(e);
    h.step();
}

fn button(h: &mut Headless, at: egui::Pos2, pressed: bool) {
    let e = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    pointer_event(h, e);
}

/// Press the midtones wheel at `at` and move the pointer 10 to the right, far enough to make it
/// a drag; where the pointer is then.
fn start_wheel_drag(h: &mut Headless, at: egui::Pos2) -> egui::Pos2 {
    pointer_event(h, egui::Event::PointerMoved(at));
    button(h, at, true);
    let to = at + egui::vec2(10.0, 0.0);
    pointer_event(h, egui::Event::PointerMoved(to));
    h.step();
    to
}

fn cursor_moves(h: &Headless) -> Vec<egui::Pos2> {
    h.window_commands
        .iter()
        .filter_map(|c| match c {
            egui::ViewportCommand::CursorPosition(p) => Some(*p),
            _ => None,
        })
        .collect()
}

#[test]
fn a_held_wheel_follows_the_mouses_motion_not_where_the_pointer_sits() {
    use crate::panels::edit::wheel_pick;
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    set_wheel(&mut h, "midtones", 0.0, 0.0);
    let c = widget(&h, "wheel:midtones").unwrap().center();
    let held = start_wheel_drag(&mut h, c + egui::vec2(rad * 0.4, 0.0));
    // the pointer stays where it is (macOS locks it there) while the mouse goes on moving up
    for _ in 0..5 {
        pointer_event(&mut h, egui::Event::MouseMoved(egui::vec2(0.0, -rad * 0.1)));
    }
    let (hue, sat) = wheel_value(&h, "midtones");
    let (want_hue, want_sat) = wheel_pick(held + egui::vec2(0.0, -rad * 0.5) - c, rad, None);
    assert!((hue - want_hue.round() as f64).abs() <= 1.0 && (sat - want_sat.round() as f64).abs() <= 1.0, "{hue} {sat} vs {want_hue} {want_sat}");
    assert!(hue > 30.0, "the puck went up with the mouse: {hue}");
    button(&mut h, held, false);
}

#[test]
fn a_wheel_drag_hides_the_pointer_and_releasing_puts_it_back_where_it_was_pressed() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    set_wheel(&mut h, "midtones", 0.0, 0.0);
    let press = widget(&h, "wheel:midtones").unwrap().center() + egui::vec2(rad * 0.3, rad * 0.2);
    let at = start_wheel_drag(&mut h, press);
    let far = at + egui::vec2(-rad * 0.6, -rad * 0.9);
    pointer_event(&mut h, egui::Event::PointerMoved(far));
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "hidden while the wheel is dragged");
    assert!(cursor_moves(&h).is_empty(), "nothing moves the pointer before the release");
    button(&mut h, far, false);
    h.step();
    assert_eq!(cursor_moves(&h), [press], "back where the button went down");
    assert_ne!(h.last_cursor, egui::CursorIcon::None, "shown again");
    #[cfg(target_os = "macos")]
    assert_eq!(
        h.window_commands.iter().filter(|c| matches!(c, egui::ViewportCommand::CursorGrab(_))).collect::<Vec<_>>(),
        [&egui::ViewportCommand::CursorGrab(egui::CursorGrab::Locked), &egui::ViewportCommand::CursorGrab(egui::CursorGrab::None)],
        "locked for the drag, unlocked at the end"
    );
    // a click is not a drag: the pointer stays visible where it is
    h.window_commands.clear();
    let r = h.request("ui.clickWidget", json!({"id": "wheel:midtones"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.window_commands.is_empty(), "{:?}", h.window_commands);
}

#[test]
fn escape_or_losing_focus_gives_the_pointer_back_mid_drag() {
    let esc = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    for let_go in [esc, egui::Event::WindowFocused(false)] {
        let mut h = demo();
        let rad = wheel_radius(&h, "midtones");
        set_wheel(&mut h, "midtones", 0.0, 0.0);
        let press = widget(&h, "wheel:midtones").unwrap().center() + egui::vec2(rad * 0.3, 0.0);
        let at = start_wheel_drag(&mut h, press);
        assert_eq!(h.last_cursor, egui::CursorIcon::None, "{let_go:?}: hidden while dragged");
        pointer_event(&mut h, let_go.clone());
        h.step();
        assert_ne!(h.last_cursor, egui::CursorIcon::None, "{let_go:?}: shown again");
        assert_eq!(cursor_moves(&h), [press], "{let_go:?}: back where it was pressed");
        // the rest of the drag no longer moves the puck, and the pointer stays visible
        let before = wheel_value(&h, "midtones");
        pointer_event(&mut h, egui::Event::PointerMoved(at + egui::vec2(-rad * 0.5, -rad * 0.5)));
        assert_eq!(wheel_value(&h, "midtones"), before, "{let_go:?}");
        assert_ne!(h.last_cursor, egui::CursorIcon::None, "{let_go:?}");
        button(&mut h, at, false);
        h.step();
        assert_eq!(cursor_moves(&h), [press], "{let_go:?}: given back once");
    }
}

#[test]
fn a_wheel_that_goes_away_mid_drag_gives_the_pointer_back() {
    let mut h = demo();
    let rad = wheel_radius(&h, "midtones");
    let press = widget(&h, "wheel:midtones").unwrap().center() + egui::vec2(rad * 0.3, 0.0);
    start_wheel_drag(&mut h, press);
    assert_eq!(h.last_cursor, egui::CursorIcon::None);
    // the flyout closes under the drag: no wheel is drawn to let go of the pointer itself
    h.app.ui.toggle_flyout("grading");
    h.step();
    h.step();
    assert!(widget(&h, "wheel:midtones").is_none());
    assert_ne!(h.last_cursor, egui::CursorIcon::None);
    assert_eq!(cursor_moves(&h), [press]);
}

#[test]
fn closing_grading_finishes_an_off_centre_hue_drag() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 90.0, 45.0);
    let undo = h.app.session.undo.len();
    let centre = widget(&h, "wheel:midtones").unwrap().center();
    let press = widget(&h, "wheelHue:midtones").unwrap().center() + egui::vec2(5.0, 0.0);
    let at = start_wheel_drag(&mut h, press);
    let angle = |p: egui::Pos2| (centre.y - p.y).atan2(p.x - centre.x).to_degrees();
    let expected = 90.0 + f64::from(angle(at) - angle(press));
    let (hue, sat) = wheel_value(&h, "midtones");
    assert!((hue - expected).abs() <= 0.5, "{hue} vs {expected}");
    assert_eq!(sat, 45.0);
    assert!(h.app.session.interaction_serial().is_some());
    h.app.ui.toggle_flyout("grading");
    h.step();
    h.step();
    assert!(h.app.session.interaction_serial().is_none());
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

/// A headless screenshot draws the window offscreen, in a copy of its memory that carries the held
/// drag but not the pass that drew the wheel: that frame must not end the drag the window's pointer holds.
#[test]
fn the_offscreen_frame_does_not_end_a_held_hue_drag() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 90.0, 45.0);
    let press = widget(&h, "wheelHue:midtones").unwrap().center();
    start_wheel_drag(&mut h, press);
    assert!(h.app.session.interaction_serial().is_some());
    // no wheel is drawn this pass, as in the offscreen copy where nothing holds the pointer down
    h.app.ui.toggle_flyout("grading");
    h.app.drawing_offscreen = true;
    h.step();
    h.step();
    h.app.drawing_offscreen = false;
    assert!(h.app.session.interaction_serial().is_some(), "the offscreen frame left the drag alone");
    h.step();
    h.step();
    assert!(h.app.session.interaction_serial().is_none(), "the window's own frame lets go of it");
}

#[test]
fn scrolling_the_panel_under_a_still_pointer_leaves_a_dragged_hue_alone() {
    // tall enough to show the wheel, short enough that the Edit panel has somewhere to scroll
    let mut h = demo_at_size(crate::state::RIGHT_WIDTH.default, 1500.0);
    set_wheel(&mut h, "midtones", 90.0, 45.0);
    let press = widget(&h, "wheelHue:midtones").unwrap().center();
    start_wheel_drag(&mut h, press);
    let before = wheel_value(&h, "midtones");
    let grab_centre = widget(&h, "wheel:midtones").unwrap().center();
    let top = widget(&h, "wheel:midtones").unwrap().top();
    pointer_event(
        &mut h,
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -60.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        },
    );
    for _ in 0..30 {
        h.step();
    }
    assert!(widget(&h, "wheel:midtones").unwrap().top() < top, "the panel must scroll for this test");
    assert_eq!(wheel_value(&h, "midtones"), before);
    // the drag is still alive: moving the pointer turns the hue by the angle it travels about the
    // centre the wheel had at the grab, not the scrolled one
    let to = press + egui::vec2(-30.0, 0.0);
    pointer_event(&mut h, egui::Event::PointerMoved(to));
    h.step();
    let angle = |p: egui::Pos2| (grab_centre.y - p.y).atan2(p.x - grab_centre.x).to_degrees();
    let expected = 90.0 + f64::from(angle(to) - angle(press));
    let (hue, sat) = wheel_value(&h, "midtones");
    assert!((hue - expected).abs() <= 0.5, "{hue} vs {expected}");
    assert_ne!(hue, before.0);
    assert_eq!(sat, 45.0);
}

#[test]
fn hue_drag_leaves_a_replacement_interaction_alone() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 90.0, 45.0);
    let press = widget(&h, "wheelHue:midtones").unwrap().center();
    let at = start_wheel_drag(&mut h, press);
    let before = wheel_value(&h, "midtones");
    h.app.run("develop.beginInteraction", json!({"label":"Other edit"})).unwrap();
    let other = h.app.session.interaction_serial().unwrap();
    let to = at + egui::vec2(20.0, 0.0);
    pointer_event(&mut h, egui::Event::PointerMoved(to));
    button(&mut h, to, false);
    h.step();
    assert_eq!(wheel_value(&h, "midtones"), before);
    assert_eq!(h.app.session.interaction_serial(), Some(other));
}

/// Right-click the wheel `key`, which opens its menu.
fn open_wheel_menu(h: &mut Headless, key: &str) {
    let r = h.request("ui.clickWidget", json!({"id": format!("wheel:{key}"), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
    assert!(widget(h, "wheelMenu:copy").is_some(), "the menu of {key} is open");
}

/// Whether the open menu's Paste row is disabled.
fn paste_disabled(h: &Headless) -> bool {
    let hit = h.app.widget_hits.iter().find(|(name, _)| name == "wheelMenu:paste").map(|(_, hit)| hit.id).expect("a Paste row");
    let nodes = &h.view.accesskit.as_ref().unwrap().nodes;
    nodes.iter().find(|(id, _)| *id == hit.accesskit_id()).map(|(_, n)| n.is_disabled()).expect("the Paste row's node")
}

#[test]
fn a_right_click_on_the_hue_handle_or_eye_leaves_the_wheels_menu_closed() {
    let mut h = demo();
    // the range tab's larger wheel: the eye reaches over its square too
    click(&mut h, "icon:grading-midtones");
    set_wheel(&mut h, "midtones", 45.0, 40.0);
    for id in ["wheelHue:midtones", "wheelEye:midtones"] {
        let over = widget(&h, id).unwrap().intersect(widget(&h, "wheel:midtones").unwrap());
        assert!(over.is_positive(), "{id} lies over the wheel's square: {over:?}");
        let p = over.center();
        let r = h.request("ui.click", json!({"x": p.x, "y": p.y, "button": "right"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..3 {
            h.step();
        }
        assert!(widget(&h, "wheelMenu:copy").is_none(), "a right click on {id} opens no wheel menu");
    }
    open_wheel_menu(&mut h, "midtones");
}

#[test]
fn a_wheels_menu_copies_one_wheel_onto_another_in_one_undo_step() {
    let mut h = demo();
    h.view.ctx.enable_accesskit();
    let id = h.app.session.active().unwrap();
    let grading = |h: &Headless| h.app.session.catalog.photo(id).unwrap().develop.grading;
    h.app
        .session
        .execute("develop.set", &json!({"values": {"grading.shadows.hue": 200, "grading.shadows.sat": 40, "grading.shadows.lum": -12}}))
        .unwrap();
    h.step();
    h.step();
    let before = grading(&h);
    let undo = h.app.session.undo.len();
    open_wheel_menu(&mut h, "shadows");
    assert_eq!((grading(&h), h.app.session.undo.len()), (before, undo), "a right click edits nothing");
    assert!(h.app.session.interaction.is_none());
    assert!(paste_disabled(&h), "nothing is copied yet");
    click(&mut h, "wheelMenu:copy");
    open_wheel_menu(&mut h, "highlights");
    assert!(!paste_disabled(&h));
    click(&mut h, "wheelMenu:paste");
    assert_eq!(grading(&h).highlights, before.shadows);
    assert_eq!(grading(&h).shadows, before.shadows);
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

fn press_key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

/// The focused stop. egui's focus sits on the framework's arena root, which keeps the focused stop itself.
fn focused_stop(h: &Headless) -> Option<egui::Id> {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id)
}

/// Tab until the wheel `key` has the focus; its hit's id. The walk passes the sliders before it.
fn tab_to_wheel(h: &mut Headless, key: &str) -> egui::Id {
    let name = format!("wheel:{key}");
    let wheel = h.app.widget_hits.iter().find(|(n, _)| *n == name).map(|(_, hit)| hit.id).expect("the wheel's hit");
    for _ in 0..200 {
        if focused_stop(h) == Some(wheel) {
            break;
        }
        press_key(h, "Tab", false);
    }
    assert_eq!(focused_stop(h), Some(wheel), "Tab reaches the wheel");
    wheel
}

#[test]
fn shift_f10_on_a_focused_wheel_opens_its_menu() {
    let mut h = demo();
    tab_to_wheel(&mut h, "midtones");
    assert!(widget(&h, "wheelMenu:copy").is_none());
    press_key(&mut h, "F10", true);
    assert!(widget(&h, "wheelMenu:copy").is_some(), "Shift+F10 opens the menu");
}

#[test]
fn arrows_adjust_only_the_focused_wheel_and_tab_leaves_it() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let others = |h: &Headless| ["shadows", "highlights", "global"].map(|key| wheel_value(h, key));
    let before = others(&h);
    let active = h.app.session.active();
    let readout = |h: &Headless, text: &str| h.painted_text().iter().any(|painted| painted == text);
    assert!(!readout(&h, "H 30°  S 50"), "no readout at rest");
    let wheel = tab_to_wheel(&mut h, "midtones");
    assert!(readout(&h, "H 30°  S 50"), "3-Way shows the focused wheel's values");
    for (name, shift, expected) in
        [("ArrowRight", false, (31.0, 50.0)), ("ArrowUp", false, (31.0, 51.0)), ("ArrowLeft", true, (26.0, 51.0)), ("ArrowDown", true, (26.0, 46.0))]
    {
        press_key(&mut h, name, shift);
        assert_eq!(wheel_value(&h, "midtones"), expected, "{name} shift={shift}");
        assert_eq!(focused_stop(&h), Some(wheel), "{name} keeps the focus");
        assert_eq!(h.app.session.active(), active, "{name} stays on the photo");
    }
    assert_eq!(others(&h), before);
    press_key(&mut h, "Tab", false);
    assert_ne!(focused_stop(&h), Some(wheel), "Tab leaves the wheel");
}

/// Issue #7094: the wheel has no use for Cmd/Ctrl or Alt with an arrow, so those stay the app's shortcuts
/// (but Alt+Up and Alt+Down, which the framework reads as closing and opening a list on every control).
#[test]
fn an_arrow_shortcut_works_while_a_wheel_has_the_focus() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "photo.reject", Some("Alt+Right")).unwrap();
    let wheel = tab_to_wheel(&mut h, "midtones");
    let photo = h.app.session.active().unwrap();
    for (key, held, flag) in [("ArrowUp", "cmd", Flag::Pick), ("ArrowRight", "alt", Flag::Reject)] {
        let r = h.request("ui.key", json!({"key": key, held: true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(h.app.session.catalog.photo(photo).unwrap().flag, flag, "{held}+{key}");
        assert_eq!(wheel_value(&h, "midtones"), (30.0, 50.0), "{held}+{key} leaves the wheel's color");
        assert_eq!(focused_stop(&h), Some(wheel));
    }
}

#[test]
fn arrows_wrap_the_hue_and_stop_at_the_saturation_limit() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 359.0, 100.0);
    let wheel = tab_to_wheel(&mut h, "midtones");
    let undo = h.app.session.undo.len();
    press_key(&mut h, "ArrowRight", false);
    assert_eq!(wheel_value(&h, "midtones"), (0.0, 100.0));
    press_key(&mut h, "ArrowLeft", false);
    assert_eq!(wheel_value(&h, "midtones"), (359.0, 100.0));
    assert_eq!(h.app.session.undo.len(), undo + 2, "each press is its own undo step");
    press_key(&mut h, "ArrowUp", false);
    assert_eq!(wheel_value(&h, "midtones"), (359.0, 100.0));
    assert_eq!(h.app.session.undo.len(), undo + 2, "nothing to undo at the limit");
    assert_eq!(focused_stop(&h), Some(wheel));
}

#[test]
fn a_focused_wheels_accessible_value_follows_the_arrows() {
    let mut h = demo();
    h.view.ctx.enable_accesskit();
    set_wheel(&mut h, "midtones", 30.0, 50.0);
    let wheel = tab_to_wheel(&mut h, "midtones");
    let value = |h: &Headless| {
        let nodes = &h.view.accesskit.as_ref().unwrap().nodes;
        let node = nodes.iter().find(|(id, _)| *id == wheel.accesskit_id()).map(|(_, n)| n).expect("the wheel's node");
        assert_eq!(node.label(), Some(format!("{} {}", crate::i18n::tr("Color wheel"), crate::i18n::tr("Midtones")).as_str()));
        node.value().expect("a value").to_owned()
    };
    h.step();
    let before = value(&h);
    assert!(before.contains("30") && before.contains("50"), "{before}");
    press_key(&mut h, "ArrowRight", false);
    let after = value(&h);
    assert!(after != before && after.contains("31"), "{after}");
}

#[test]
fn an_arrow_step_that_could_not_be_saved_stays_on_the_wheel() {
    // the second case: an old mask goes onto the photo as the step begins, so the begin's save fails too
    for old_mask in [false, true] {
        let store = super::unsaved::Flaky::default();
        let mut h = demo();
        let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
        h.app.session.open_library_in(stores, true).unwrap();
        h.view.ctx.enable_accesskit();
        h.settle(SETTLE);
        set_wheel(&mut h, "midtones", 30.0, 50.0);
        let wheel = tab_to_wheel(&mut h, "midtones");
        if old_mask {
            let id = h.app.session.active().unwrap();
            let mut settings = (*h.app.session.develop_of(id).unwrap()).clone();
            settings.masks.push(Mask { on_photo: false, ..Default::default() });
            let edited = h.app.session.catalog.photo(id).unwrap().edited.clone();
            let op = Op::SetDevelop { id, settings: Arc::new(settings), label: "Old mask".into(), edited };
            h.app.session.catalog.apply(op).unwrap();
        }
        store.fail.store(true, Ordering::SeqCst);

        // one pass: the next one reads the photo's settings again
        let key = egui::Key::ArrowRight;
        h.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.step();

        assert_eq!(wheel_value(&h, "midtones"), (31.0, 50.0), "old mask {old_mask}");
        assert!(h.app.session.interaction.is_none(), "old mask {old_mask}");
        let nodes = &h.view.accesskit.as_ref().unwrap().nodes;
        let value = nodes.iter().find(|(id, _)| *id == wheel.accesskit_id()).and_then(|(_, node)| node.value()).expect("a value");
        assert!(value.contains("31"), "old mask {old_mask}: {value}");
        let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(toast.contains("not written to disk"), "old mask {old_mask}: {toast}");
    }
}

#[test]
fn a_hue_rule_from_the_menu_turns_the_other_wheels_during_a_drag() {
    let mut h = demo();
    set_wheel(&mut h, "midtones", 40.0, 50.0);
    click(&mut h, "dropdown:gradingHueRule");
    click(&mut h, "gradingHueRule:complementary");
    let hues = |h: &Headless| {
        let g = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().grading;
        [g.shadows.hue, g.midtones.hue, g.highlights.hue]
    };
    assert_eq!(hues(&h), [220.0, 40.0, 40.0], "the wheel with color keeps its hue");
    let ((hue, sat), undo) = drag_hue_handle(&mut h, 60.0, &[]);
    assert_ne!(hue, 40.0);
    assert_eq!(hues(&h), [(hue + 180.0).rem_euclid(360.0), hue, hue]);
    assert_eq!((sat, undo), (50.0, 1), "one undo step for all three wheels");
    // a wheel without color turned round its centre, with its saturation held there, turns them too
    set_wheel(&mut h, "midtones", hue, 0.0);
    let linked = hues(&h);
    let rad = wheel_radius(&h, "midtones");
    let from = puck(200.0, 60.0, rad);
    let ((hue, sat), undo) = drag_wheel(&mut h, from, puck(300.0, 60.0, rad) - from, &["cmd"]);
    assert_ne!(hue, linked[1]);
    assert_eq!(hues(&h), [(hue + 180.0).rem_euclid(360.0), hue, hue]);
    assert_eq!((sat, undo), (0.0, 1));
    click(&mut h, "icon:grading-global");
    assert!(widget(&h, "dropdown:gradingHueRule").is_none(), "Global is not linked");
}
