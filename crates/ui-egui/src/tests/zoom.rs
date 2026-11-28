//! 100 % means the photo's own pixels as it is shown: after the crop and the user's rotation.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in a 1400×900 window at 1 px per point, the first photo open in Detail.
fn detail() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn edit(h: &mut Headless, f: impl FnOnce(&mut lightcraft_develop::DevelopSettings)) {
    let id = h.app.session.active().expect("a photo is open");
    let mut s = (*h.app.session.develop_of(id).expect("settings")).clone();
    f(&mut s);
    h.app.session.set_develop(id, s, "Test").expect("edit");
}

fn at_100(h: &mut Headless) -> (f32, f32) {
    h.request("engine.execute", json!({"command": "view.zoom100"}), T);
    h.settle(SETTLE);
    let r = h.app.image_rect.expect("the loupe drew the photo");
    (r.width(), r.height())
}

fn size_of(h: &Headless) -> (f32, f32) {
    let id = h.app.session.active().expect("a photo is open");
    let p = h.app.session.catalog.photo(id).expect("photo");
    (p.width as f32, p.height as f32)
}

/// Keep an old same-photo texture on screen while the replacement is deliberately held.
/// Geometry must follow the edit immediately, independently of renderer throughput.
#[test]
fn a_pending_crop_or_rotation_does_not_reuse_the_old_textures_aspect() {
    use crate::render::{RenderOffload, Slot, Tex, geometry_look};
    use crate::state::{RightPanel, Zoom};

    struct Held;
    impl RenderOffload for Held {
        fn try_start(&mut self, _: Slot, job: lightcraft_engine::RenderJob) -> Option<lightcraft_engine::RenderJob> {
            Some(job)
        }
        fn finished(&mut self) -> Vec<(Slot, lightcraft_engine::media::RenderResult, f64)> {
            Vec::new()
        }
    }

    let fixture = crate::tests_fixtures::SyntheticLibrary::new("zoom-stale-geometry");
    let mut h = Headless::new(fixture.app(), [1400.0, 900.0], 1.0);
    h.app.renderer.set_offload(Box::new(Held));
    let response = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(response["ok"], true, "{response}");
    h.step();
    h.app.ui.zoom = Zoom::Percent(100.0);
    let id = h.app.session.active().expect("fixture photo");
    let old_look = geometry_look(&h.app.session.develop_of(id).expect("settings"));
    let tex = h.view.ctx.load_texture("old loupe", egui::ColorImage::filled([4, 3], egui::Color32::BLACK), Default::default());
    h.app.renderer.textures.insert(
        Slot::Main,
        Tex {
            look: Some((old_look, true)),
            key: 0,
            photo: id,
            tex,
            native: None,
            size: [64, 48],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: None,
            slide_photo: None,
        },
    );
    edit(&mut h, |d| d.crop.geometry.rect = lightcraft_geom::Rect::new(0.25, 0.2, 0.75, 0.2 + 1.0 / 3.0));
    for (rotate, expected) in [(false, egui::vec2(32.0, 16.0)), (true, egui::vec2(16.0, 32.0))] {
        if rotate {
            edit(&mut h, |d| {
                d.orientation = lightcraft_geom::Orientation::Rotate90;
                // Crop coordinates live in the oriented frame, as in library.rotateRight.
                d.crop.geometry.rect = lightcraft_geom::Orientation::Rotate90.map_norm_rect(d.crop.geometry.rect);
            });
        }
        h.app.ui.zoom_anim = false;
        h.step();
        let shown = h.app.image_rect.expect("loupe geometry");
        assert!((shown.size() - expected).abs().max_elem() < 0.01, "pending edit: {shown:?}, expected {expected:?}");
        assert_eq!(h.app.renderer.textures[&Slot::Main].look, Some((old_look, true)), "old pixels remain visible");
        assert!(h.app.renderer.is_pending(Slot::Main), "the edited render is still pending");
    }
    // Crop mode shows the full oriented image; leaving it must immediately restore the crop.
    h.app.ui.right = RightPanel::Crop;
    h.app.ui.zoom_anim = false;
    h.step();
    assert!((h.app.image_rect.expect("crop tool geometry").size() - egui::vec2(48.0, 64.0)).abs().max_elem() < 0.01);
    h.app.ui.right = RightPanel::None;
    h.app.ui.zoom_anim = false;
    h.step();
    assert!((h.app.image_rect.expect("restored crop geometry").size() - egui::vec2(16.0, 32.0)).abs().max_elem() < 0.01);
    // An actual current-settings render can still correct metadata that differs from the
    // decoded image (unsupported RAWs may provide only a differently cropped embedded JPEG).
    let current = geometry_look(&h.app.session.develop_of(id).expect("settings"));
    let tex = h.app.renderer.textures.get_mut(&Slot::Main).expect("old texture");
    tex.look = Some((current, true));
    tex.size = [16, 48];
    h.step();
    let shown = h.app.image_rect.expect("current render geometry");
    assert!((shown.size() - egui::vec2(16.0, 48.0)).abs().max_elem() < 0.01, "current pixels correct metadata: {shown:?}");
}

// Given an uncropped photo, 100 % is its pixel size
#[test]
fn an_uncropped_photo_at_100_is_its_pixel_size() {
    let mut h = detail();
    let (nw, nh) = size_of(&h);
    let (w, hh) = at_100(&mut h);
    assert!((w - nw).abs() < 1.5 && (hh - nh).abs() < 1.5, "{w}×{hh} for {nw}×{nh}");
}

// Given a crop to half the width and a third of the height, 100 % is the cropped pixels
#[test]
fn a_cropped_photo_at_100_is_the_crops_pixel_size() {
    let mut h = detail();
    let (nw, nh) = size_of(&h);
    edit(&mut h, |s| s.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.25, y0: 0.2, x1: 0.75, y1: 0.2 + 1.0 / 3.0 });
    let (w, hh) = at_100(&mut h);
    assert!((w - nw / 2.0).abs() < 1.5 && (hh - nh / 3.0).abs() < 1.5, "{w}×{hh} for a crop of {}×{}", nw / 2.0, nh / 3.0);
}

// Given a photo rotated a quarter turn, 100 % is its pixel size with the axes swapped
#[test]
fn a_rotated_photo_at_100_is_its_pixel_size_swapped() {
    let mut h = detail();
    let (nw, nh) = size_of(&h);
    edit(&mut h, |s| s.orientation = lightcraft_geom::Orientation::Rotate90);
    let (w, hh) = at_100(&mut h);
    assert!((w - nh).abs() < 1.5 && (hh - nw).abs() < 1.5, "{w}×{hh} for {nh}×{nw}");
}

/// Zoomed in, side by side and stacked Before / After views each stay in their pane: the margins
/// around the panes and the gap between them show the background, as at Fit. The whole-frame
/// renders used to be drawn unclipped, so the After's (magnified, blurred) covered the Before
/// pane's margins.
#[test]
fn zoomed_before_after_views_stay_in_their_panes() {
    use crate::state::{BeforeAfter, Zoom};
    let mut h = detail();
    for mode in [BeforeAfter::SideBySide, BeforeAfter::TopBottom] {
        let mut shots = Vec::new();
        for zoom in [Zoom::Fit, Zoom::Percent(100.0)] {
            h.app.ui.before_after = mode;
            h.app.ui.zoom = zoom;
            h.app.ui.pan = (0.3, 0.4);
            h.settle(SETTLE);
            let img = h.app.image_rect.expect("After view on screen");
            let canvas = h.app.canvas_rect.expect("canvas");
            shots.push((h.paint(), img, canvas));
        }
        let (zoomed, img, canvas) = &shots[1];
        assert!(!canvas.contains_rect(*img), "{mode:?}: 100 % reaches past the pane ({img:?})");
        // outside both panes: the canvas' edges and the gap between the panes
        let c = canvas.center();
        let points = [
            egui::pos2(canvas.left() + 4.0, c.y),
            egui::pos2(c.x, canvas.top() + 4.0),
            egui::pos2(c.x, canvas.bottom() - 4.0),
            match mode {
                BeforeAfter::SideBySide => c,
                _ => egui::pos2(canvas.left() + 200.0, c.y),
            },
        ];
        for q in points {
            let px = |shot: &egui::ColorImage| shot[(q.x as usize, q.y as usize)];
            assert_eq!(px(zoomed), px(&shots[0].0), "{mode:?}: background at {q:?}, zoomed in as at Fit");
        }
    }
}

/// The "Before" label (\ or the Before view) at 100 %: the photo's corner is off screen, and the
/// label used to leave with it (issue #2267). It now sits at the canvas' corner, in view.
#[test]
fn zoomed_in_the_before_label_stays_in_view() {
    use crate::state::{BeforeAfter, Zoom};
    let mut h = detail();
    h.app.ui.before_after = BeforeAfter::Original;
    let label = |h: &mut Headless| -> egui::Rect {
        let w = h.request("ui.widgets", json!({"filter": "canvas:beforeLabel"}), T);
        let r = w["result"][0]["rect"].as_array().unwrap_or_else(|| panic!("the Before label is registered: {w}"));
        let v: Vec<f32> = r.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
        egui::Rect::from_min_size(egui::pos2(v[0], v[1]), egui::vec2(v[2], v[3]))
    };
    h.app.ui.zoom = Zoom::Fit;
    h.settle(SETTLE);
    let (img, canvas) = (h.app.image_rect.expect("photo on screen"), h.app.canvas_rect.expect("canvas"));
    let fitted = label(&mut h);
    assert_eq!(fitted.min, img.min + egui::vec2(8.0, 8.0), "at Fit the label sits on the photo's corner");
    h.app.ui.zoom = Zoom::Percent(100.0);
    h.app.ui.pan = (0.3, 0.4);
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("photo on screen");
    assert!(img.min.x < canvas.min.x && img.min.y < canvas.min.y, "100 % reaches past the canvas ({img:?} in {canvas:?})");
    let zoomed = label(&mut h);
    assert!(canvas.contains_rect(zoomed), "the label stays in view: {zoomed:?} in {canvas:?}");
    assert_eq!(zoomed.min, canvas.min + egui::vec2(8.0, 8.0));
}

/// With the info overlay on, zoomed in, the Before label sits below the overlay's lines instead
/// of under them (both live in the canvas' top-left corner).
#[test]
fn zoomed_in_the_before_label_keeps_clear_of_the_info_overlay() {
    use crate::state::{BeforeAfter, InfoOverlay, Zoom};
    let mut h = detail();
    h.app.ui.before_after = BeforeAfter::Original;
    h.app.ui.info_overlay = InfoOverlay::Exposure;
    h.app.ui.zoom = Zoom::Percent(100.0);
    h.app.ui.pan = (0.3, 0.4);
    h.settle(SETTLE);
    let rect = |h: &mut Headless, id: &str| -> egui::Rect {
        let w = h.request("ui.widgets", json!({"filter": id}), T);
        let r = w["result"][0]["rect"].as_array().unwrap_or_else(|| panic!("{id} is registered: {w}"));
        let v: Vec<f32> = r.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
        egui::Rect::from_min_size(egui::pos2(v[0], v[1]), egui::vec2(v[2], v[3]))
    };
    let (badge, overlay) = (rect(&mut h, "canvas:beforeLabel"), rect(&mut h, "canvas:infoOverlay"));
    let canvas = h.app.canvas_rect.expect("canvas");
    assert!(badge.top() >= overlay.bottom(), "the label {badge:?} is below the overlay {overlay:?}");
    assert!(canvas.contains_rect(badge), "and still in view: {badge:?} in {canvas:?}");
}

/// A crop of no size (or a hair wide), from a sidecar, gave the loupe a NaN aspect:
/// the photo was laid out at a NaN size, which egui's debug checks stop on (a panic in a debug
/// build) and nothing could be drawn or clicked. It now lays out at a finite size, fitted and at
/// 100 %.
#[test]
fn a_crop_of_no_size_lays_out_at_a_finite_size() {
    let mut h = detail();
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.0, 0.0, 1e-9, 1.0], [0.0, 0.3, 1.0, 0.3]] {
        // as a sidecar can set it: `crop.set` refuses a crop this small
        edit(&mut h, |d| d.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]));
        for zoom in ["view.zoomFit", "view.zoom100"] {
            let r = h.request("engine.execute", json!({"command": zoom}), T);
            assert_eq!(r["ok"], true, "{zoom}: {r}");
            h.settle(SETTLE);
            let img = h.app.image_rect.expect("the loupe laid the photo out");
            assert!(img.min.is_finite() && img.max.is_finite(), "{rect:?} at {zoom}: {img:?}");
            let r = h.request(
                "ui.pointer",
                json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.4}, {"kind": "up", "x": 0.6, "y": 0.4}]}),
                T,
            );
            assert_eq!(r["ok"], true, "{r}");
            h.step();
        }
    }
}

/// A click and a double-click in the middle of the loupe's photo.
fn click_photo(h: &mut Headless, double: bool) {
    let mut events = vec![json!({"kind": "down", "x": 0.5, "y": 0.5}), json!({"kind": "up", "x": 0.5, "y": 0.5})];
    if double {
        events.extend(events.clone());
    }
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// Given Double-Click Returns to Grid on and a photo that leaves empty canvas beside it, When the
/// double-click lands on that margin, Then the loupe stays, at Fit: only the photo is the way out.
#[test]
fn a_double_click_beside_the_photo_stays_in_the_loupe() {
    use crate::state::{ViewMode, Zoom};
    let mut h = detail();
    let r = h.request("engine.execute", json!({"command": "view.doubleClickToGrid", "params": {"on": true}}), T);
    assert_eq!(r["result"]["on"], true, "{r}");
    let (img, canvas) = (h.app.image_rect.expect("photo"), h.app.canvas_rect.expect("canvas"));
    let c = canvas.center();
    let at = if img.left() - canvas.left() > 8.0 { egui::pos2(canvas.left() + 4.0, c.y) } else { egui::pos2(c.x, canvas.top() + 4.0) };
    assert!(canvas.contains(at) && !img.contains(at), "the photo leaves a margin ({img:?} in {canvas:?})");
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.app.ui.pending_click, None);
}

/// View ▸ Loupe Overlay ▸ Double-Click Returns to Grid: a double-click on the photo goes back to the grid as Esc
/// does without zooming in first; a single click still click-zooms, once the double-click time has
/// passed.
#[test]
fn a_double_click_returns_to_the_grid_when_the_setting_is_on() {
    use crate::state::{ViewMode, Zoom};
    let mut h = detail();
    h.app.ui.settings.zoom_to_focus = false;
    let r = h.request("engine.execute", json!({"command": "view.doubleClickToGrid"}), T);
    assert_eq!(r["result"]["on"], true, "{r}");
    assert_eq!(h.app.ui.zoom, Zoom::Fit);

    click_photo(&mut h, false);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "a single click waits out the double-click time");
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(h.app.ui.view, ViewMode::Detail, "a single click stays in the loupe");
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "then it zooms: {:?}", h.app.ui.zoom);
    h.request("engine.execute", json!({"command": "view.zoomFit"}), T);
    h.settle(SETTLE);

    click_photo(&mut h, true);
    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid, "the double-click went back to the grid");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "and never zoomed in on the way");
    assert_eq!(h.app.ui.pending_click, None);
}

/// A mouse's double-click: the two clicks arrive a few frames apart, inside the double-click time.
/// The first click has not zoomed by then, and the second goes back to the grid.
#[test]
fn a_double_click_over_several_frames_returns_to_the_grid_without_zooming() {
    use crate::state::{ViewMode, Zoom};
    let mut h = detail();
    h.app.ui.settings.zoom_to_focus = false;
    h.app.ui.settings.loupe_double_click_grid = true;

    click_photo(&mut h, false);
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the first click is still waiting");
    assert!(h.app.ui.pending_click.is_some());
    click_photo(&mut h, false);
    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid, "the second click made it a double-click");
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.app.ui.pending_click, None);
}

/// A click still waiting when Crop takes the photo over is dropped: it does not zoom once Crop
/// has closed again.
#[test]
fn a_waiting_click_is_dropped_when_a_tool_takes_the_photo_over() {
    use crate::state::Zoom;
    let mut h = detail();
    h.app.ui.settings.zoom_to_focus = false;
    h.app.ui.settings.loupe_double_click_grid = true;

    click_photo(&mut h, false);
    assert!(h.app.ui.pending_click.is_some());
    for open in [true, false] {
        let r = h.request("engine.execute", json!({"command": "panel.crop"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.ui.right == crate::state::RightPanel::Crop, open);
        for _ in 0..30 {
            h.step();
        }
    }
    assert_eq!(h.app.ui.pending_click, None);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "the click from before Crop did not zoom afterwards");
}

/// In the full-screen preview a double-click ends the preview, as Esc does, and the loupe under
/// it stays.
#[test]
fn a_double_click_in_the_full_screen_preview_ends_the_preview() {
    use crate::state::ViewMode;
    let mut h = detail();
    h.app.ui.settings.loupe_double_click_grid = true;
    let r = h.request("engine.execute", json!({"command": "view.fullScreenPreview"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.fullscreen);

    click_photo(&mut h, true);
    assert!(!h.app.ui.fullscreen, "the preview ended");
    assert_eq!(h.app.ui.view, ViewMode::Detail, "the loupe under it stayed");
}

/// Off (the default), a double-click on the photo toggles the zoom and stays in the loupe.
#[test]
fn a_double_click_stays_in_the_loupe_by_default() {
    use crate::state::ViewMode;
    let mut h = detail();
    assert!(!h.app.ui.settings.loupe_double_click_grid);
    click_photo(&mut h, true);
    assert_eq!(h.app.ui.view, ViewMode::Detail);
}
