//! Headless tests of the second window's own zoom (Window ▸ Second Window): its bar, its
//! gestures, its window render, and the zoom commands it takes while it is in front.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Zoom;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with `panel` open.
fn detail(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": panel}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

/// Run `command` with `params`, which must succeed; its result.
fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

/// The demo library in Detail with the grid in the main window and the second window open at
/// Fit, settled; and what Fit came to there (percent).
fn second_window_open() -> (Headless, f32) {
    let mut h = detail("panel.edit");
    exec(&mut h, "view.photoGrid", json!({}));
    exec(&mut h, "view.secondWindow", json!({"show": true}));
    h.settle(SETTLE);
    let id = h.app.session.active().expect("an active photo");
    let (fit, _) = crate::panels::second::scales(&h.app, id).expect("the window measured its area");
    (h, fit)
}

/// Act on a widget through the control channel and let the UI take it in.
fn second_window_widget(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    for _ in 0..3 {
        h.step();
    }
}

/// Let a second's worth of frames pass, so the next click is not a double-click.
fn second_window_pause(h: &mut Headless) {
    for _ in 0..60 {
        h.step();
    }
}

#[test]
fn second_window_zooms_on_its_own() {
    use crate::render::Slot;
    let (mut h, fit) = second_window_open();
    let widgets = h.request("ui.widgets", json!({}), T).to_string();
    for w in ["dropdown:secondZoom", "slider:secondZoom", "icon:secondZoomIn", "icon:secondZoomOut", "second:image"] {
        assert!(widgets.contains(&format!("\"{w}\"")), "{w} is on screen");
    }
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    assert!(fit > 0.0 && fit < 100.0, "a demo photo fits below 100 %: {fit}");
    assert!(!h.app.renderer.textures.contains_key(&Slot::SecondRegion), "fit: no window render");

    // 100 %: its own zoom (the loupe's stays), and the part on screen is rendered at that scale
    let r = exec(&mut h, "view.secondZoom", json!({"zoom": {"percent": 100.0}, "pan": [0.25, 0.75]}));
    assert_eq!(r["zoom"], json!({"percent": 100.0}), "{r}");
    assert_eq!((h.app.ui.second_zoom, h.app.ui.second_pan), (Zoom::Percent(100.0), (0.25, 0.75)));
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (Zoom::Fit, (0.5, 0.5)), "the loupe's zoom is untouched");
    h.settle(SETTLE);
    let window = h.app.renderer.textures.get(&Slot::SecondRegion).expect("a window render at 100 %");
    assert_eq!(Some(window.photo), h.app.session.active());
    let tile = h.app.second_region.expect("the window asked for");
    assert!(tile.window.w < tile.full.0 || tile.window.h < tile.full.1, "only part of the frame: {tile:?}");

    // bad requests change nothing
    for bad in [json!({"zoom": {"percent": 900.0}}), json!({"pan": [2.0, 0.5]}), json!({"step": "sideways"})] {
        let before = (h.app.ui.second_zoom, h.app.ui.second_pan);
        let r = h.request("engine.execute", json!({"command": "view.secondZoom", "params": bad}), T);
        assert_eq!(r["ok"], false, "{bad}: {r}");
        assert_eq!((h.app.ui.second_zoom, h.app.ui.second_pan), before, "{bad}");
    }

    // closing it lets the window render go
    exec(&mut h, "view.secondWindow", json!({"show": false}));
    h.step();
    assert!(!h.app.renderer.textures.contains_key(&Slot::SecondRegion) && h.app.second_region.is_none());
    h.settle(SETTLE);
}

#[test]
fn second_window_zoom_bar_steps_and_slides() {
    let (mut h, fit) = second_window_open();
    exec(&mut h, "view.secondZoom", json!({"zoom": {"percent": 100.0}}));
    // − / + step through the list; out of the smallest step past Fit is Fit
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "icon:secondZoomIn"}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(200.0));
    exec(&mut h, "view.secondZoom", json!({"step": "out"}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(100.0));
    for _ in 0..4 {
        exec(&mut h, "view.secondZoom", json!({"step": "out"}));
    }
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    exec(&mut h, "view.secondZoom", json!({"step": "in"}));
    assert!(matches!(h.app.ui.second_zoom, Zoom::Percent(p) if p > fit), "in from Fit: the next step past it");

    // the slider: its right end is 800 %, its left end Fit
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "slider:secondZoom", "fx": 1.0}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(800.0));
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "slider:secondZoom", "fx": 0.0}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the loupe's zoom is untouched");
    h.settle(SETTLE);
}

/// Over the photo, as in the loupe: a click goes to the click-zoom ratio at the point clicked
/// (animated, with one window render for the whole animation), a drag pans, and a click when
/// zoomed in fits (each after a pause: clicks in quick succession count as double-clicks).
#[test]
fn second_window_clicks_and_drags_as_the_loupe() {
    use crate::render::Slot;
    let (mut h, _) = second_window_open();
    second_window_pause(&mut h);
    let r = h.request("ui.clickWidget", json!({"id": "second:image", "fx": 0.3, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(100.0), "the click-zoom ratio is 1:1 by default");
    assert!(h.app.ui.second_zoom_anim, "the click-zoom animates");
    let mut keys = std::collections::HashSet::new();
    for _ in 0..60 {
        h.step();
        keys.extend(h.app.renderer.wanted(Slot::SecondRegion));
        if !h.app.ui.second_zoom_anim {
            break;
        }
    }
    assert!(!h.app.ui.second_zoom_anim, "the animation ends");
    assert!(keys.len() <= 1, "one window render for the whole animation: {keys:?}");
    let before = h.app.ui.second_pan;
    assert!(before.0 < 0.5, "centred near the point clicked: {before:?}");
    second_window_widget(&mut h, "ui.dragWidget", json!({"id": "view:secondWindow", "dx": -150.0, "dy": 0.0}));
    assert!(h.app.ui.second_pan.0 > before.0, "dragging left shows more of the right: {before:?} -> {:?}", h.app.ui.second_pan);
    second_window_pause(&mut h);
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "view:secondWindow"}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    // the bottom bar's Click n:1 ratio applies here too
    exec(&mut h, "view.clickZoom", json!({"ratio": 2}));
    second_window_pause(&mut h);
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "second:image"}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(200.0));
    second_window_pause(&mut h);
    second_window_widget(&mut h, "ui.clickWidget", json!({"id": "view:secondWindow"}));
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the loupe's zoom is untouched");
    h.settle(SETTLE);
}

/// Zoomed in over a picture whose shape is not the photo's frame (a photo whose recorded size is
/// not the shape it renders at), the second window shows that picture whole and asks for no window
/// render: a window is a part of the frame, and was drawn in the wrong place (strips of the photo
/// shown twice), as the loupe and Compare already avoid.
#[test]
fn second_window_asks_for_no_window_over_a_picture_of_another_shape() {
    use crate::render::Slot;
    let mut h = detail("panel.edit");
    exec(&mut h, "view.photoGrid", json!({}));
    exec(&mut h, "view.secondWindow", json!({"show": true}));
    h.settle(SETTLE);
    // the window's render, turned to another shape than the frame it was made for
    let tex = h.app.renderer.textures.get_mut(&Slot::Second).expect("the second window's render");
    let [w, ht] = tex.size;
    assert_ne!(w, ht, "a demo photo that is not square");
    tex.size = [ht, w];
    exec(&mut h, "view.secondZoom", json!({"zoom": {"percent": 100.0}}));
    h.settle(SETTLE);
    assert!(h.app.second_region.is_none(), "no window over a picture of another shape");
    assert!(!h.app.renderer.textures.contains_key(&Slot::SecondRegion), "no window render");
    let widgets = h.request("ui.widgets", json!({}), T).to_string();
    assert!(widgets.contains("\"second:image\""), "the picture is still shown");
}

#[test]
fn menu_zoom_items_zoom_the_second_window_while_it_has_the_keyboard() {
    let mut h = detail("panel.edit");
    exec(&mut h, "view.secondWindow", json!({"show": true}));
    h.settle(SETTLE);
    // the menu bar's zoom items (on macOS their ⌘ shortcuts too: the menu bar takes those before
    // any window) go through `run_item`; headless, the second window is embedded and never has the
    // keyboard itself, so this says it has
    h.app.second_focused = true;
    let run = |h: &mut Headless, id: &str| {
        let r = crate::menubar::run_item(&mut h.app, id, json!({}));
        assert!(r.is_ok(), "{id}: {r:?}");
    };
    run(&mut h, "view.zoomIn");
    assert!(matches!(h.app.ui.second_zoom, Zoom::Percent(_)), "the second window zoomed in: {:?}", h.app.ui.second_zoom);
    run(&mut h, "view.zoomFit");
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit);
    run(&mut h, "view.zoom100");
    assert_eq!(h.app.ui.second_zoom, Zoom::Percent(100.0));
    run(&mut h, "view.zoomOut");
    assert_ne!(h.app.ui.second_zoom, Zoom::Percent(100.0), "zoomed out");
    run(&mut h, "view.zoomToggle");
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit, "Toggle Zoom from a zoom fits");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the loupe's zoom is untouched");
    // the main window has the keyboard: the items zoom the loupe, as before
    h.app.second_focused = false;
    run(&mut h, "view.zoom100");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    assert_eq!(h.app.ui.second_zoom, Zoom::Fit, "the second window's zoom is untouched");
    // an embedded second window never has the keyboard
    h.app.second_focused = true;
    h.step();
    assert!(!h.app.second_focused);
    h.settle(SETTLE);
}

/// In from a scale at or past the most (a small photo whose Fit is over 800 %) stays where it is
/// instead of shrinking to 800 %; below the most it still steps up.
#[test]
fn second_window_zoom_in_past_the_most_keeps_the_zoom() {
    use crate::panels::second::step;
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let id = app.session.catalog.photos().next().map(|p| p.id).expect("a demo photo");
    app.session.selection.active = Some(id);
    // a photo area so large that Fit and Fill are past the most
    app.second_area = Some((egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100_000.0, 100_000.0)), 1.0));
    let (fit, _) = crate::panels::second::scales(&app, id).expect("Fit for the photo");
    let most = crate::panels::second::MAX_PERCENT;
    assert!(fit > most, "Fit is past the most here: {fit}");
    assert_eq!(step(&app, Zoom::Fit, true), Zoom::Fit, "in from a Fit past the most keeps Fit");
    assert_eq!(step(&app, Zoom::Fill, true), Zoom::Fill, "in from a Fill past the most keeps Fill");
    assert_eq!(step(&app, Zoom::Percent(most), true), Zoom::Percent(most), "in at the most stays there");
    assert!(matches!(step(&app, Zoom::Percent(100.0), true), Zoom::Percent(p) if p > 100.0), "below the most, in steps up");
}

/// Zoom In right after the photo's shape changed, before the window draws it again (a command
/// over the control channel or MCP), steps from that photo's Fit: here a crop to a fifth of each
/// side makes its Fit five times larger, and Zoom In from Fit still enlarges it.
#[test]
fn second_window_zoom_in_before_a_redraw_steps_from_the_photos_fit() {
    use crate::panels::second::{scales, step};
    let (mut h, drawn_fit) = second_window_open();
    let id = h.app.session.active().expect("an active photo");
    // no frame runs between the crop and the step
    h.app.session.execute("crop.set", &json!({"rect": [0.4, 0.4, 0.6, 0.6]})).expect("crop");
    let (fit, _) = scales(&h.app, id).expect("Fit for the cropped photo");
    assert!(fit > drawn_fit * 2.0, "the crop enlarged Fit: {drawn_fit} -> {fit}");
    match step(&h.app, Zoom::Fit, true) {
        Zoom::Percent(p) => assert!(p > fit, "in from Fit enlarges the cropped photo: {p} after a Fit of {fit}"),
        z => assert_eq!(z, Zoom::Fit, "or, past the most, stays"),
    }
}
