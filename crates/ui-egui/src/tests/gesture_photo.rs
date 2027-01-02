//! Headless tests of a press that outlives its photo (issue #7085): the arrow keys, or anything else, can change
//! the active photo while the button is down, and what began on one photo must not edit the next.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn loupe(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, panel, json!({}));
    h.step();
    h
}

fn pointer(h: &mut Headless, kind: &str, x: f64, y: f64) {
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn next_photo(h: &mut Headless) {
    let before = h.app.session.active();
    exec(h, "library.next", json!({}));
    assert_ne!(h.app.session.active(), before, "stepped to another photo");
    h.step();
}

fn develop(h: &Headless, id: lightcraft_catalog::PhotoId) -> lightcraft_develop::DevelopSettings {
    h.app.session.develop_of(id).map(|d| (*d).clone()).unwrap_or_default()
}

#[test]
fn a_press_begun_on_one_photo_adds_nothing_to_either() {
    for panel in ["panel.remove", "panel.redeye"] {
        // dragging before and after the switch, dragging only after it, and not moving at all
        for (before, after) in [(true, true), (false, true), (false, false)] {
            let case = format!("{panel}, drag before {before}, after {after}");
            let mut h = loupe(panel);
            let first = h.app.session.active().expect("a photo");
            pointer(&mut h, "down", 0.4, 0.4);
            if before {
                pointer(&mut h, "drag", 0.45, 0.45);
                pointer(&mut h, "drag", 0.5, 0.5);
            }
            next_photo(&mut h);
            let second = h.app.session.active().expect("a photo");
            let end = if after { 0.6 } else { 0.4 };
            if after {
                pointer(&mut h, "drag", 0.55, 0.55);
                pointer(&mut h, "drag", end, end);
            }
            pointer(&mut h, "up", end, end);
            h.step();
            for id in [first, second] {
                let d = develop(&h, id);
                assert!(d.spots.is_empty() && d.red_eye.is_empty(), "{case}: {:?} {:?}", d.spots, d.red_eye);
            }
            assert!(h.app.gesture.is_none(), "{case}: nothing is left being drawn");

            // the next press is the new photo's own
            pointer(&mut h, "down", 0.4, 0.4);
            pointer(&mut h, "drag", 0.5, 0.5);
            pointer(&mut h, "drag", 0.6, 0.6);
            pointer(&mut h, "up", 0.6, 0.6);
            let d = develop(&h, second);
            assert_eq!(d.spots.len() + d.red_eye.len(), 1, "{case}: a fresh stroke lands");
        }
    }
}

#[test]
fn a_spot_drag_cut_off_by_a_photo_change_leaves_the_next_photo_alone() {
    let mut h = loupe("panel.remove");
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    let spot = json!({"mode": "heal", "points": [[0.4, 0.4]], "size": 0.04, "source": [0.0, 0.2]});
    let first = h.app.session.active().expect("a photo");
    exec(&mut h, "spot.add", spot.clone());
    next_photo(&mut h);
    let second = h.app.session.active().expect("a photo");
    exec(&mut h, "spot.add", spot);
    let untouched = develop(&h, second).spots;
    exec(&mut h, "library.previous", json!({}));
    assert_eq!(h.app.session.active(), Some(first));
    h.step();

    pointer(&mut h, "down", 0.4, 0.4);
    pointer(&mut h, "drag", 0.45, 0.45);
    pointer(&mut h, "drag", 0.5, 0.5);
    assert!(h.app.session.interaction.is_some(), "the spot is being dragged");
    next_photo(&mut h);
    assert_eq!(h.app.session.active(), Some(second));
    pointer(&mut h, "drag", 0.55, 0.55);
    pointer(&mut h, "drag", 0.6, 0.6);
    pointer(&mut h, "up", 0.6, 0.6);
    assert_eq!(develop(&h, second).spots, untouched, "the next photo's spot stays where it was");
    assert!(h.app.session.interaction.is_none(), "the drag's undo step is closed");
}

/// Where `ui.pointer` puts the fraction `(at, at)` of the photo.
fn on_photo(h: &Headless, at: f32) -> egui::Pos2 {
    let r = h.app.image_rect.expect("the loupe");
    egui::pos2(r.left() + at * r.width(), r.top() + at * r.height())
}

fn button(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }
}

/// One frame holding exactly `events`, as a slow frame of the window does (`ui.pointer` gives each its own).
fn frame(h: &mut Headless, events: Vec<egui::Event>) {
    h.events.extend(events);
    h.step();
}

fn spot_count(h: &Headless) -> usize {
    h.app.session.catalog.photos().map(|p| p.develop.spots.len()).sum()
}

#[test]
fn a_screenshot_taken_mid_press_keeps_the_press_on_its_photo() {
    let mut h = loupe("panel.remove");
    pointer(&mut h, "down", 0.4, 0.4);
    let ctx = h.view.ctx.clone();
    h.app.headless_screenshot(&ctx, false);
    next_photo(&mut h);
    pointer(&mut h, "drag", 0.5, 0.5);
    pointer(&mut h, "drag", 0.6, 0.6);
    pointer(&mut h, "up", 0.6, 0.6);
    assert_eq!(spot_count(&h), 0);
}

#[test]
fn a_right_button_stroke_stays_off_the_next_photo() {
    let mut h = loupe("panel.remove");
    let right = egui::PointerButton::Secondary;
    let (a, b, c) = (on_photo(&h, 0.4), on_photo(&h, 0.5), on_photo(&h, 0.6));
    frame(&mut h, vec![egui::Event::PointerMoved(a), button(a, right, true)]);
    frame(&mut h, vec![egui::Event::PointerMoved(b)]);
    next_photo(&mut h);
    frame(&mut h, vec![egui::Event::PointerMoved(c)]);
    frame(&mut h, vec![button(c, right, false)]);
    assert_eq!(spot_count(&h), 0);
}

#[test]
fn a_release_in_the_same_frame_as_the_next_press_still_belongs_to_its_photo() {
    let mut h = loupe("panel.remove");
    let left = egui::PointerButton::Primary;
    let a = on_photo(&h, 0.4);
    frame(&mut h, vec![egui::Event::PointerMoved(a), button(a, left, true)]);
    next_photo(&mut h);
    frame(&mut h, vec![button(a, left, false), button(a, left, true)]);
    assert_eq!(spot_count(&h), 0, "the old click adds nothing");
    frame(&mut h, vec![button(a, left, false)]);
    assert_eq!(spot_count(&h), 1, "the new press is the new photo's own");
}

/// The old press's release and a whole click on the next photo, all in one frame: only the click counts.
#[test]
fn a_click_in_the_same_frame_as_the_old_release_counts_on_its_own_photo() {
    for dragged in [true, false] {
        let mut h = loupe("panel.remove");
        let left = egui::PointerButton::Primary;
        let first = h.app.session.active().expect("a photo");
        let (a, b) = (on_photo(&h, 0.4), on_photo(&h, 0.6));
        frame(&mut h, vec![egui::Event::PointerMoved(a), button(a, left, true)]);
        if dragged {
            frame(&mut h, vec![egui::Event::PointerMoved(a.lerp(b, 0.5))]);
            frame(&mut h, vec![egui::Event::PointerMoved(b)]);
        }
        next_photo(&mut h);
        let second = h.app.session.active().expect("a photo");
        let at = if dragged { b } else { a };
        frame(&mut h, vec![button(at, left, false), button(at, left, true), button(at, left, false)]);
        h.step();
        assert!(develop(&h, first).spots.is_empty(), "dragged {dragged}: nothing on the photo that was left");
        let spots = develop(&h, second).spots;
        assert_eq!(spots.len(), 1, "dragged {dragged}: the click adds its spot");
        assert_eq!(spots[0].points.len(), 1, "dragged {dragged}: and nothing of the old stroke");
    }
}

#[test]
fn a_press_in_the_same_frame_as_a_keyboard_photo_step_belongs_to_the_photo_it_was_made_on() {
    let mut h = loupe("panel.remove");
    let first = h.app.session.active();
    let (a, b) = (on_photo(&h, 0.4), on_photo(&h, 0.6));
    frame(&mut h, vec![egui::Event::PointerMoved(a)]);
    let key = egui::Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    frame(&mut h, vec![key, button(a, egui::PointerButton::Primary, true)]);
    assert_ne!(h.app.session.active(), first, "the arrow stepped to another photo");
    frame(&mut h, vec![egui::Event::PointerMoved(b)]);
    frame(&mut h, vec![button(b, egui::PointerButton::Primary, false)]);
    assert_eq!(spot_count(&h), 0);
}

/// A stroke whose tool was put away before the release never sees it: it must not wait for the next press.
#[test]
fn a_stroke_released_in_another_panel_adds_nothing_to_the_next_one() {
    // the next press comes after idle frames, or in the very next one
    for idle in [2, 0] {
        let mut h = loupe("panel.remove");
        pointer(&mut h, "down", 0.3, 0.3);
        pointer(&mut h, "drag", 0.35, 0.35);
        pointer(&mut h, "drag", 0.4, 0.4);
        assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Spot { .. })), "idle {idle}: the stroke began");
        exec(&mut h, "panel.edit", json!({}));
        h.step();
        let left = egui::PointerButton::Primary;
        let (old, new) = (on_photo(&h, 0.4), on_photo(&h, 0.7));
        frame(&mut h, vec![button(old, left, false)]);
        for _ in 0..idle {
            h.step();
        }
        // (both without a frame of their own: the press is the next thing the photo sees)
        h.app.run("library.next", json!({})).unwrap();
        h.app.run("panel.remove", json!({})).unwrap();
        frame(&mut h, vec![egui::Event::PointerMoved(new), button(new, left, true)]);
        frame(&mut h, vec![button(new, left, false)]);
        h.step();
        let spots: Vec<_> = h.app.session.catalog.photos().flat_map(|p| p.develop.spots.clone()).collect();
        assert_eq!(spots.len(), 1, "idle {idle}: the click adds its own spot");
        assert_eq!(spots[0].points.len(), 1, "idle {idle}: and nothing of the old stroke: {:?}", spots[0].points);
    }
}

/// As above, for a mask's brush: what was painted before its panel closed is not painted by the next press.
#[test]
fn a_mask_brush_stroke_released_in_another_panel_is_not_carried_on() {
    let mut h = loupe("panel.masking");
    exec(&mut h, "tool.brush", json!({}));
    h.step();
    let left = egui::PointerButton::Primary;
    pointer(&mut h, "down", 0.3, 0.3);
    pointer(&mut h, "drag", 0.35, 0.35);
    pointer(&mut h, "drag", 0.4, 0.4);
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "painting");
    exec(&mut h, "panel.edit", json!({}));
    h.step();
    let old = on_photo(&h, 0.4);
    frame(&mut h, vec![button(old, left, false)]);
    h.step();
    assert!(h.app.gesture.is_none(), "the stroke is over: {:?}", h.app.gesture);
}

/// A live brush stroke being painted on a mask with settings, its button still down at (0.4, 0.6).
fn live_brush_stroke() -> Headless {
    let mut h = loupe("panel.masking");
    exec(&mut h, "tool.brush", json!({}));
    h.app.ui.brush_auto_mask = false;
    h.step();
    for (kind, at) in [("down", 0.3), ("drag", 0.35), ("drag", 0.4), ("up", 0.4)] {
        pointer(&mut h, kind, at, 0.3);
    }
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    for (kind, at) in [("down", 0.3), ("drag", 0.35), ("drag", 0.4)] {
        pointer(&mut h, kind, at, 0.6);
    }
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: Some(_), .. })), "a live stroke");
    h
}

/// A stroke let go in the grid leaves alone an edit another client has begun since: that one is still open.
#[test]
fn a_brush_stroke_released_in_the_grid_does_not_end_another_clients_edit() {
    let mut h = live_brush_stroke();
    let old = on_photo(&h, 0.4);
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    frame(&mut h, vec![button(old, egui::PointerButton::Primary, false)]);
    exec(&mut h, "develop.beginInteraction", json!({"label": "Other"}));
    let other = h.app.session.interaction_serial();
    assert!(other.is_some(), "the other edit is open");
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.gesture.is_none(), "the stroke is over: {:?}", h.app.gesture);
    assert_eq!(h.app.session.interaction_serial(), other, "the other edit is still open");
}

/// A headless screenshot in the middle of a live brush stroke does not end it.
#[test]
fn a_screenshot_taken_mid_stroke_does_not_end_a_live_brush_stroke() {
    let mut h = live_brush_stroke();
    let open = h.app.session.interaction_serial();
    let ctx = h.view.ctx.clone();
    h.app.headless_screenshot(&ctx, false);
    assert!(h.app.gesture.is_some(), "still painting");
    assert!(open.is_some() && h.app.session.interaction_serial() == open, "in the same undo step");
}

/// A brush stroke that already shows on the photo, let go in the grid: back on the photo it is closed, as one undo step.
#[test]
fn a_live_brush_stroke_released_in_the_grid_closes_its_undo_step() {
    let mut h = loupe("panel.masking");
    exec(&mut h, "tool.brush", json!({}));
    h.app.ui.brush_auto_mask = false;
    h.step();
    for (kind, at) in [("down", 0.3), ("drag", 0.35), ("drag", 0.4), ("up", 0.4)] {
        pointer(&mut h, kind, at, 0.3);
    }
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    let undo = h.app.session.undo.len();
    for (kind, at) in [("down", 0.3), ("drag", 0.35), ("drag", 0.4)] {
        pointer(&mut h, kind, at, 0.6);
    }
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: Some(_), .. })), "a live stroke");
    let old = on_photo(&h, 0.4);
    let id = h.app.session.active().unwrap();
    let painted = develop(&h, id).masks;
    let view = |h: &mut Headless, view: &str| {
        let r = h.request("ui.set", json!({"view": view}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    };
    view(&mut h, "photoGrid");
    frame(&mut h, vec![button(old, egui::PointerButton::Primary, false)]);
    view(&mut h, "detail");
    h.step();
    assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the stroke is over, and its undo step closed");
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert_eq!(develop(&h, id).masks, painted, "what was painted stays");
}

/// A press on the photo that has opened no edit of its own leaves alone the one another client opened there.
#[test]
fn a_press_left_behind_does_not_end_another_clients_edit() {
    let mut h = loupe("panel.remove");
    let first = h.app.session.active().expect("a photo");
    exec(&mut h, "library.next", json!({}));
    let second = h.app.session.active().expect("a photo");
    exec(&mut h, "library.previous", json!({}));
    h.step();
    for (kind, at) in [("down", 0.4), ("drag", 0.45), ("drag", 0.5)] {
        pointer(&mut h, kind, at, at);
    }
    assert!(h.app.gesture.is_some() && h.app.session.interaction.is_none(), "a stroke with no edit yet");
    exec(&mut h, "develop.beginInteraction", json!({"label": "Other"}));
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
    let other = h.app.session.interaction_serial();
    // (a change of the active photo that ends no interaction itself)
    h.app.session.selection = lightcraft_engine::Selection::single(second);
    h.step();
    assert!(h.app.gesture.is_none(), "the stroke stays off the next photo");
    assert!(other.is_some() && h.app.session.interaction_serial() == other, "the other edit is still open");
    exec(&mut h, "develop.cancelInteraction", json!({"interaction": other}));
    assert_eq!(develop(&h, first).light.exposure, 0.0, "and its client can still take it back");
}

/// Another client's edit that begins during a live stroke is not ended by the stroke's release over the photo.
#[test]
fn a_brush_release_does_not_end_an_edit_begun_during_the_stroke() {
    let mut h = live_brush_stroke();
    exec(&mut h, "develop.beginInteraction", json!({"label": "Other"}));
    let other = h.app.session.interaction_serial();
    pointer(&mut h, "drag", 0.45, 0.6);
    pointer(&mut h, "up", 0.45, 0.6);
    assert!(h.app.gesture.is_none());
    assert!(other.is_some() && h.app.session.interaction_serial() == other, "the other edit is still open");
}

/// A click whose press and release share a frame counts, also right after the frame the last press ended in.
#[test]
fn a_click_right_after_a_release_on_the_photo_before_it_counts() {
    for idle in [0, 1] {
        let mut h = loupe("panel.remove");
        let left = egui::PointerButton::Primary;
        let (a, b) = (on_photo(&h, 0.4), on_photo(&h, 0.7));
        frame(&mut h, vec![egui::Event::PointerMoved(a), button(a, left, true)]);
        frame(&mut h, vec![button(a, left, false)]);
        let before = spot_count(&h);
        h.app.run("library.next", json!({})).unwrap();
        let second = h.app.session.active().expect("a photo");
        for _ in 0..idle {
            h.step();
        }
        frame(&mut h, vec![egui::Event::PointerMoved(b), button(b, left, true), button(b, left, false)]);
        h.step();
        assert_eq!((spot_count(&h), develop(&h, second).spots.len()), (before + 1, 1), "idle {idle}");
    }
}

/// Another button clicked while the first is still down does not hand the first one's press to the new photo.
#[test]
fn a_second_button_clicked_mid_press_leaves_the_press_on_its_photo() {
    let mut h = loupe("panel.remove");
    let (left, right) = (egui::PointerButton::Primary, egui::PointerButton::Secondary);
    let (a, b) = (on_photo(&h, 0.4), on_photo(&h, 0.6));
    frame(&mut h, vec![egui::Event::PointerMoved(a), button(a, left, true)]);
    next_photo(&mut h);
    frame(&mut h, vec![button(a, right, true), button(a, right, false)]);
    frame(&mut h, vec![egui::Event::PointerMoved(b)]);
    frame(&mut h, vec![button(b, left, false)]);
    h.step();
    assert_eq!(spot_count(&h), 0);
}

/// Closing the panel ends the stroke: opened again with the button still down, it does not carry on.
#[test]
fn a_stroke_does_not_carry_on_when_its_panel_is_closed_and_opened_again() {
    for panel in ["panel.masking", "panel.remove"] {
        let mut h = if panel == "panel.masking" { live_brush_stroke() } else { loupe(panel) };
        if panel == "panel.remove" {
            for (kind, at) in [("down", 0.3), ("drag", 0.35), ("drag", 0.4)] {
                pointer(&mut h, kind, at, 0.6);
            }
        }
        assert!(h.app.gesture.is_some(), "{panel}: a stroke");
        let id = h.app.session.active().expect("a photo");
        exec(&mut h, panel, json!({}));
        h.step();
        exec(&mut h, panel, json!({}));
        h.step();
        let painted = develop(&h, id);
        for (kind, at) in [("drag", 0.5), ("drag", 0.6), ("up", 0.6)] {
            pointer(&mut h, kind, at, 0.6);
        }
        h.step();
        assert_eq!(develop(&h, id), painted, "{panel}: nothing more is painted");
        assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "{panel}");
    }
}
