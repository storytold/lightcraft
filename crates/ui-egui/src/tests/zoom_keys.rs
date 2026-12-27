//! Headless tests of the View ▸ Zoom shortcuts and modifier-wheel zoom: Cmd+= / Cmd+- / Cmd+0
//! (Ctrl on Windows and Linux) zoom the photo and never egui's interface scale, which would
//! otherwise take the same keys at the end of the frame; Ctrl+wheel over the photo in the Edit
//! view zooms it. Also the grid thumbnail-size keys `=` / `-` (Classic's Library Grid keys), which
//! share the physical keys with Cmd+= / Cmd+- but act on the grids only.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Zoom;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn edit_view() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn key(h: &mut Headless, k: &str) {
    let r = h.request("ui.key", json!({"key": k, "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

#[test]
fn zoom_shortcuts_zoom_the_photo_and_leave_the_interface_scale_alone() {
    let mut h = edit_view();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    let scale = h.view.ctx.zoom_factor();
    // Cmd+= (Ctrl+= on Windows / Linux) is View ▸ Zoom In: the photo, not the UI
    key(&mut h, "=");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(50.0), "{:?}", h.app.ui.zoom);
    assert_eq!(h.view.ctx.zoom_factor(), scale, "Cmd+= scaled the interface");
    // Cmd+Plus (a keypad or layout that reports `+`) is egui's other interface-zoom key
    key(&mut h, "Plus");
    assert_eq!(h.view.ctx.zoom_factor(), scale, "Cmd+Plus scaled the interface");
    key(&mut h, "-");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(25.0), "{:?}", h.app.ui.zoom);
    assert_eq!(h.view.ctx.zoom_factor(), scale, "Cmd+- scaled the interface");
    key(&mut h, "-");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "{:?}", h.app.ui.zoom);
    assert_eq!(h.view.ctx.zoom_factor(), scale, "Cmd+- scaled the interface");
    // Cmd+0 is Zoom to Fit; egui would reset its interface scale with the same key
    h.app.run("view.navigate", json!({"zoom": {"percent": 200.0}})).unwrap();
    h.view.ctx.set_zoom_factor(1.2);
    h.step();
    h.step();
    assert!((h.view.ctx.zoom_factor() - 1.2).abs() < 0.001);
    key(&mut h, "0");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "{:?}", h.app.ui.zoom);
    assert!((h.view.ctx.zoom_factor() - 1.2).abs() < 0.001, "Cmd+0 reset the interface scale");
}

#[test]
fn ctrl_wheel_over_the_photo_zooms_it_in_the_edit_view() {
    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    let img = h.app.image_rect.unwrap();
    let canvas = h.app.canvas_rect.unwrap();
    assert!(canvas.contains(img.center()), "{img:?} outside {canvas:?}");
    let r = h.request("ui.move", json!({"x": img.center().x, "y": img.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.scroll", json!({"dy": 120.0, "ctrl": true, "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..40 {
        h.step();
    }
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p > 0.0), "Ctrl+wheel did not zoom: {:?}", h.app.ui.zoom);
    assert!(h.app.image_rect.unwrap().width() > img.width(), "the photo did not grow");
    let manual = h.app.ui.zoom;
    // a plain wheel over the photo pans (or does nothing at Fit): never zooms further
    let zoomed = h.app.image_rect.unwrap();
    let r = h.request("ui.scroll", json!({"dy": 120.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..40 {
        h.step();
    }
    assert!((h.app.image_rect.unwrap().width() - zoomed.width()).abs() < 0.01, "a plain wheel changed the zoom");
    h.app.run("view.zoomFit", json!({})).unwrap();
    press(&mut h, "z", false, false);
    assert_eq!(h.app.ui.zoom, manual, "restore the percentage reached by the wheel");
}

fn click_photo(h: &mut Headless) {
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image"}), T);
    assert_eq!(r["ok"], true, "{r}");
}

fn choose_zoom_row(h: &mut Headless, dropdown: &str, label: &str) {
    let r = h.request("ui.clickWidget", json!({"id": dropdown}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).unwrap();
    let bounds =
        tree.update().nodes.iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("no row named {label}")).1.bounds().unwrap();
    let r = h.request("ui.click", json!({"x": (bounds.x0 + bounds.x1) / 2.0, "y": (bounds.y0 + bounds.y1) / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn last_used_click_restores_manual_percentages_even_when_the_photo_fits() {
    let mut h = edit_view();
    h.view.ctx.enable_accesskit();
    choose_zoom_row(&mut h, "dropdown:clickZoom", "Last Used");
    assert!(h.app.run("view.clickZoom", json!({"ratio": 2.001})).is_err());
    assert_eq!(h.request("ui.set", json!({"clickZoom": 0}), T)["ok"], false);
    assert_eq!(h.app.run("view.clickZoom", json!({})).unwrap()["ratio"], "lastUsed");
    assert_eq!(h.app.run("view.clickZoom", json!({"ratio": null})).unwrap()["ratio"], "lastUsed");
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);

    choose_zoom_row(&mut h, "dropdown:zoom", "50%");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(50.0));
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(50.0));
    key(&mut h, "-");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(25.0));
    key(&mut h, "-");
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(25.0));
    key(&mut h, "=");
    key(&mut h, "0");
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(50.0));

    // At this explicit magnification the entire demo photo is smaller than the canvas.
    let small = 5.375;
    h.app.run("view.navigate", json!({"zoom": {"percent": small}})).unwrap();
    h.step();
    assert!(h.app.canvas_rect.unwrap().contains_rect(h.app.image_rect.unwrap()));
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    let photo = h.app.session.active();
    press(&mut h, "right", false, false);
    assert_ne!(h.app.session.active(), photo);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(small));
}

#[test]
fn last_used_keeps_a_zoom_out_that_stops_above_fit() {
    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.zoom100", json!({})).unwrap();
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    for factor in [0.8, 0.75] {
        h.request("ui.zoom", json!({"factor": factor}), T);
    }
    let stopped = h.app.ui.zoom;
    assert!(matches!(stopped, Zoom::Percent(p) if p < 80.0));
    // Let this pinch finish before the next one goes in the same direction.
    h.time += 1.0;
    h.request("ui.zoom", json!({"factor": 0.000001}), T);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, stopped);
}

#[test]
fn last_used_zoom_survives_a_paused_trackpad_pinch_without_touch_ids() {
    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.navigate", json!({"zoom": {"percent": 67.0}})).unwrap();
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    let original = h.app.ui.zoom;
    h.events.push(egui::Event::Zoom(0.75));
    h.step();
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if (p - 50.0).abs() < 1.0));
    h.time += 0.3;
    h.step();
    h.events.push(egui::Event::Zoom(0.2));
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    press(&mut h, "z", false, false);
    assert_eq!(h.app.ui.zoom, original);
}

#[test]
fn last_used_zoom_survives_regripping_the_mouse_wheel() {
    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.navigate", json!({"zoom": {"percent": 67.0}})).unwrap();
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    let original = h.app.ui.zoom;
    let r = h.request("ui.scroll", json!({"dy": -1.0, "unit": "line"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // Let the smoothed notch run out, so the pause is measured from about its last zoom frame.
    let mut still = 0;
    for _ in 0..60 {
        let before = h.app.ui.zoom;
        h.step();
        still = if h.app.ui.zoom == before { still + 1 } else { 0 };
        if still == 3 {
            break;
        }
    }
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p < 67.0), "{:?}", h.app.ui.zoom);
    h.time += 0.4;
    let r = h.request("ui.scroll", json!({"dy": -30.0, "unit": "line"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..60 {
        h.step();
    }
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    press(&mut h, "z", false, false);
    assert_eq!(h.app.ui.zoom, original);
}

#[test]
fn last_used_zoom_survives_scroll_momentum_reaching_fit() {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    use egui::TouchPhase::{End, Move, Start};

    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.navigate", json!({"zoom": {"percent": 67.0}})).unwrap();
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    let original = h.app.ui.zoom;
    let scroll = |dy, phase, source| egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, dy),
        phase,
        source,
        modifiers: egui::Modifiers::COMMAND,
    };
    for (dy, phase) in [(0.0, Start), (-80.0, Move), (0.0, End)] {
        h.events.push(scroll(dy, phase, Trackpad));
        h.step();
    }
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if p < 67.0), "{:?}", h.app.ui.zoom);
    // The momentum's first two events can arrive in the same frame.
    h.events.extend([scroll(0.0, Start, Momentum), scroll(-1000.0, Move, Momentum)]);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    press(&mut h, "z", false, false);
    assert_eq!(h.app.ui.zoom, original);
}

#[test]
fn last_used_tracks_finger_lifts_even_when_a_touch_pinch_pauses() {
    use egui::TouchPhase::{End, Move, Start};

    let mut h = edit_view();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.zoom100", json!({})).unwrap();
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    let center = h.app.canvas_rect.unwrap().center();
    let touch = |h: &mut Headless, phase, radius: f32| {
        for (id, x) in [(1, -radius), (2, radius)] {
            h.events.push(egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(id),
                phase,
                pos: center + egui::vec2(x, 0.0),
                force: None,
            });
        }
        h.step();
    };
    touch(&mut h, Start, 100.0);
    touch(&mut h, Move, 70.0);
    touch(&mut h, End, 70.0);
    let stopped = h.app.ui.zoom;
    assert!(matches!(stopped, Zoom::Percent(p) if p < 100.0));
    touch(&mut h, Start, 100.0);
    touch(&mut h, Move, 50.0);
    assert_ne!(h.app.ui.zoom, stopped);
    h.time += 1.0;
    touch(&mut h, Move, 5.0);
    touch(&mut h, End, 5.0);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    press(&mut h, "z", false, false);
    assert_eq!(h.app.ui.zoom, stopped);
}

#[test]
fn last_used_restores_the_pinch_level_after_pinching_back_to_fit() {
    let mut h = edit_view();
    h.app.run("view.navigate", json!({"zoom": {"percent": 50.0}})).unwrap();
    let r = h.request("ui.hoverWidget", json!({"id": "canvas:image"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.request("ui.zoom", json!({"factor": 1.3375}), T);
    let pinched = h.app.ui.zoom;
    assert!(matches!(pinched, Zoom::Percent(p) if p > 66.0 && p < 67.0), "{pinched:?}");
    // One pinch back to Fit passes through roughly 50% and 35% on separate frames.
    for (factor, expected) in [(0.75, 50.0), (0.7, 35.0)] {
        h.request("ui.zoom", json!({"factor": factor}), T);
        assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if (p - expected).abs() < 1.0), "{:?}", h.app.ui.zoom);
    }
    h.request("ui.zoom", json!({"factor": 0.2}), T);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);

    // A fixed click and the frames that animate it must leave the manual percentage available.
    h.app.run("view.clickZoom", json!({"ratio": 2})).unwrap();
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0));
    h.app.run("view.navigate", json!({"pan": [0.6, 0.4]})).unwrap();
    h.request("ui.resize", json!({"width": 1200, "height": 800}), T);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, pinched, "click");
    for k in ["z", "Space"] {
        h.app.run("view.zoomFit", json!({})).unwrap();
        press(&mut h, k, false, false);
        assert_eq!(h.app.ui.zoom, pinched, "{k}");
    }
}

fn grid_view(view: crate::state::ViewMode) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.settings.gpu = false;
    app.ui.view = view;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.step();
    h.step();
    h
}

fn press(h: &mut Headless, k: &str, shift: bool, cmd: bool) {
    let r = h.request("ui.key", json!({"key": k, "shift": shift, "cmd": cmd}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

#[test]
fn equals_and_minus_step_the_grid_thumbnail_size_and_clamp() {
    use crate::state::{THUMB_SIZE_MAX, THUMB_SIZE_MIN, THUMB_SIZE_STEP, ViewMode};
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid, ViewMode::People] {
        let mut h = grid_view(view);
        h.app.ui.thumb_size = 220.0;
        press(&mut h, "=", false, false);
        assert_eq!(h.app.ui.thumb_size, 220.0 + THUMB_SIZE_STEP, "{view:?}: =");
        press(&mut h, "-", false, false);
        press(&mut h, "-", false, false);
        assert_eq!(h.app.ui.thumb_size, 220.0 - THUMB_SIZE_STEP, "{view:?}: - -");
        // `+` (Shift+= on a US layout, or the keypad) is the same key for the same job
        press(&mut h, "Plus", true, false);
        press(&mut h, "Plus", false, false);
        assert_eq!(h.app.ui.thumb_size, 220.0 + THUMB_SIZE_STEP, "{view:?}: +");
        // clamped at both ends of the bottom-bar slider's range, however many presses
        h.app.ui.thumb_size = THUMB_SIZE_MAX - 5.0;
        for _ in 0..3 {
            press(&mut h, "=", false, false);
            assert!(h.app.ui.thumb_size <= THUMB_SIZE_MAX);
        }
        assert_eq!(h.app.ui.thumb_size, THUMB_SIZE_MAX, "{view:?}");
        h.app.ui.thumb_size = THUMB_SIZE_MIN + 5.0;
        for _ in 0..3 {
            press(&mut h, "-", false, false);
            assert!(h.app.ui.thumb_size >= THUMB_SIZE_MIN);
        }
        assert_eq!(h.app.ui.thumb_size, THUMB_SIZE_MIN, "{view:?}");
        // the whole range is walked in whole steps from either end
        let mut presses = 0;
        while h.app.ui.thumb_size < THUMB_SIZE_MAX {
            press(&mut h, "=", false, false);
            presses += 1;
            assert!(presses <= 20, "never reached the maximum");
        }
        assert_eq!(presses, ((THUMB_SIZE_MAX - THUMB_SIZE_MIN) / THUMB_SIZE_STEP).ceil() as usize);
    }
}

#[test]
fn thumbnail_size_keys_do_nothing_outside_the_grids() {
    use crate::state::ViewMode;
    for view in [ViewMode::Detail, ViewMode::Compare, ViewMode::Survey, ViewMode::Reference] {
        let mut h = grid_view(view);
        h.app.ui.thumb_size = 220.0;
        let zoom = h.app.ui.zoom;
        for (k, shift) in [("=", false), ("-", false), ("Plus", true)] {
            press(&mut h, k, shift, false);
        }
        assert_eq!(h.app.ui.thumb_size, 220.0, "{view:?}");
        assert_eq!(h.app.ui.zoom, zoom, "{view:?}: a bare = / - is not a zoom key");
        // the command says why, and the menu shows it unavailable
        let r = h.request("ui.menu.invoke", json!({"id": "view.thumbSizeUp"}), T);
        assert_eq!(r["ok"], false, "{view:?}: {r}");
        assert_eq!(h.app.ui.thumb_size, 220.0);
        let list = h.request("ui.menu.list", json!({}), T);
        let entry = list["result"].as_array().and_then(|a| a.iter().find(|e| e["id"] == "view.thumbSizeUp")).cloned().unwrap_or_default();
        assert_eq!(entry["enabled"], false, "{view:?}: {entry}");
    }
}

#[test]
fn cmd_equals_and_minus_still_zoom_and_leave_the_thumbnail_size_alone() {
    // in the loupe: the photo zooms, the grid size is untouched
    let mut h = edit_view();
    h.app.ui.thumb_size = 220.0;
    key(&mut h, "=");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(50.0));
    key(&mut h, "-");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(25.0));
    assert_eq!(h.app.ui.thumb_size, 220.0);
    // in a grid Cmd+= / Cmd+- are View ▸ Zoom In / Out, not the size keys
    let mut h = grid_view(crate::state::ViewMode::PhotoGrid);
    h.app.ui.thumb_size = 220.0;
    key(&mut h, "=");
    key(&mut h, "-");
    assert_eq!(h.app.ui.thumb_size, 220.0, "Cmd+= / Cmd+- changed the grid size");
}

#[test]
fn search_field_keeps_equals_and_minus() {
    let mut h = grid_view(crate::state::ViewMode::PhotoGrid);
    h.app.ui.thumb_size = 220.0;
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    for (k, text) in [("-", "-"), ("=", "="), ("Plus", "+")] {
        press(&mut h, k, false, false);
        let r = h.request("ui.text", json!({"text": text}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    assert_eq!(h.app.ui.thumb_size, 220.0, "typing in the search field resized the grid");
    assert_eq!(h.app.ui.search, "-=+", "the search field did not receive the keys");
}

#[test]
fn thumbnail_size_commands_run_from_the_control_channel_and_persist() {
    let mut h = grid_view(crate::state::ViewMode::SquareGrid);
    h.app.ui.thumb_size = 120.0;
    let r = h.request("ui.menu.invoke", json!({"id": "view.thumbSizeUp"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["size"], 150.0);
    let r = h.request("engine.execute", json!({"command": "view.thumbSizeDown"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.thumb_size, 120.0);
    let r = h.request("ui.menu.invoke", json!({"id": "view.thumbSizeUp"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the size is saved with the rest of the UI state, like the slider's, and restored clamped
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    assert_eq!(saved["thumbSize"], 150.0);
    let loaded = serde_json::from_value::<crate::state::UiState>(saved).unwrap().sanitized();
    assert_eq!(loaded.thumb_size, 150.0);
    let mut wild = serde_json::to_value(&h.app.ui).unwrap();
    wild["thumbSize"] = json!(9000.0);
    assert_eq!(serde_json::from_value::<crate::state::UiState>(wild).unwrap().sanitized().thumb_size, crate::state::THUMB_SIZE_MAX);
}
