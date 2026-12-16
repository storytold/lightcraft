//! Headless tests of the Lightroom-style crop interaction (opted in with
//! `cropInteractionStyle: "lightroom"`; the default is Photoshop): inside the box a drag pans the
//! photo under the fixed frame, in the dimmed area over the image it draws a new box, in the margin
//! it rotates. The Photoshop style keeps the old behaviour (the frame moves under a still pointer).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn crop_tool() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    for (method, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.crop"}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    h
}

/// The crop panel with the Lightroom canvas opted in (the default is Photoshop).
fn crop_tool_lr() -> Headless {
    let mut h = crop_tool();
    let r = h.request("ui.clickWidget", json!({"id": "button:cropStyle-lightroom"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.settings.crop_lightroom());
    h
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn rect(h: &Headless) -> lightcraft_geom::Rect {
    let id = h.app.session.active().expect("a photo");
    h.app.session.catalog.photo(id).expect("the photo").develop.crop.geometry.rect
}

fn angle(h: &Headless) -> f64 {
    let id = h.app.session.active().expect("a photo");
    h.app.session.catalog.photo(id).expect("the photo").develop.crop.geometry.angle
}

fn pixel(im: &egui::ColorImage, p: egui::Pos2) -> egui::Color32 {
    im.pixels[p.y.round() as usize * im.size[0] + p.x.round() as usize]
}

/// The style combo in the Crop panel switches the stored setting, and with it the behaviour:
/// Lightroom is a click away, and clicking it back keeps the old canvas.
#[test]
fn the_style_combo_switches_the_crop_interaction() {
    let mut h = crop_tool();
    let r = h.request("ui.clickWidget", json!({"id": "button:cropStyle-lightroom"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.crop_interaction_style, "lightroom");
    assert!(h.app.ui.settings.crop_lightroom());
    let r = h.request("ui.clickWidget", json!({"id": "button:cropStyle-photoshop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.crop_interaction_style, "photoshop");
    assert!(!h.app.ui.settings.crop_lightroom());
}

/// In the Lightroom style the frame is fixed: a drag inside the box slides the photo under it (the
/// applied rect moves opposite the pointer), and the painted photo slides with the pointer.
#[test]
fn dragging_inside_the_box_pans_the_photo_under_the_frame() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let before = h.paint();
    let img = h.app.image_rect.expect("the photo on screen");
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!((b.x0 - 0.15).abs() < 1e-3 && (b.x1 - 0.65).abs() < 1e-3, "the applied rect moved opposite the pointer: {b:?}");
    assert!((b.y0 - 0.25).abs() < 1e-3 && (b.y1 - 0.75).abs() < 1e-3, "and not vertically");
    // release: until then the drag is an open preview, drawn as a draft, not the finished render
    // `before` was taken from
    let r = h.request("ui.pointer", json!({"events": [{"kind": "up", "x": 0.6, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.interaction.is_none(), "the pan ended at the release");
    assert!(h.app.gesture.is_none(), "and so did its gesture");
    // the photo slid under the fixed frame: the same spot shows a different part of it
    let at = egui::pos2(img.left() + 0.45 * img.width(), img.center().y);
    assert_ne!(pixel(&h.paint(), at), pixel(&before, at), "the photo slid with the pointer");
    // the display offset survives the release: the photo keeps sitting where the pan left it
    assert_ne!(h.app.ui.crop_pan, egui::Vec2::ZERO, "the pan persists after the release");
    // closing the tool clears it: the photo is back under the frame
    let r = h.request("engine.execute", json!({"command": "tool.done"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.crop_pan, egui::Vec2::ZERO, "closing the tool clears the pan");
}

/// The pan describes the rect it was made for: undoing the drag puts the frame and the photo back
/// together (no stale offset left over), and zooming scales the offset with the photo.
#[test]
fn a_pan_does_not_outlive_its_crop_rect() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_ne!(h.app.ui.crop_pan, egui::Vec2::ZERO, "the pan persists after the release");
    let corner = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == "cropHandle:0").expect("crop corner").1.center();
    let (before_zoom, pan_before) = (corner(&h), h.app.ui.crop_pan);
    let r = h.request("engine.execute", json!({"command": "view.zoomIn"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let map_rect = h.app.image_rect.expect("the photo on screen");
    assert!(h.app.ui.crop_pan.length() > pan_before.length(), "the pan grew with the zoom: {pan_before:?} -> {:?}", h.app.ui.crop_pan);
    assert!(corner(&h) != before_zoom, "the frame follows the zoom");
    assert!(map_rect.width() > 0.0);
    let r = h.request("engine.execute", json!({"command": "view.zoomFit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.crop_pan, egui::Vec2::ZERO, "undo clears the stale pan");
    let img = h.app.image_rect.expect("the photo on screen");
    let b = rect(&h);
    let want = egui::pos2(img.left() + b.x0 as f32 * img.width(), img.top() + b.y0 as f32 * img.height());
    assert!(corner(&h).distance(want) < 1.0, "the frame sits on the rect again: {:?} vs {want:?}", corner(&h));
}

/// In the dimmed area over the photo (outside the box) a drag draws a new box from the press
/// point, as in Lightroom's crop tool.
#[test]
fn dragging_in_the_dimmed_area_draws_a_new_box() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.75, "y": 0.7}, {"kind": "drag", "x": 0.85, "y": 0.8}, {"kind": "drag", "x": 0.9, "y": 0.9}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!((b.x0 - 0.75).abs() < 1e-3 && (b.x1 - 0.9).abs() < 1e-3, "drawn from the press point: {b:?}");
    assert!((b.y0 - 0.7).abs() < 1e-3 && (b.y1 - 0.9).abs() < 1e-3, "and to the release point");
    assert!(has(&h, "cropSizeReadout"), "the size shows by the pointer while the new box is drawn");
}

/// A new box drawn while the photo is turned still lands under the pointer: the Lightroom pointer
/// coordinates slide by the pan only — rotating them again (the Photoshop path) would skew the
/// box away from where it was drawn.
#[test]
fn drawing_a_new_box_at_an_angle_follows_the_pointer() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "crop.angle", "value": 12.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.15, 0.15, 0.45, 0.45]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(angle(&h) != 0.0, "the photo is turned");
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.55, "y": 0.7}, {"kind": "drag", "x": 0.6, "y": 0.75}, {"kind": "drag", "x": 0.65, "y": 0.8}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!((b.x0 - 0.55).abs() < 1e-3 && (b.x1 - 0.65).abs() < 1e-3, "drawn from the press point despite the angle: {b:?}");
    assert!((b.y0 - 0.7).abs() < 1e-3 && (b.y1 - 0.8).abs() < 1e-3, "and to the release point: {b:?}");
}

/// In the margin beside the photo a drag rotates, as in both styles; the angle readout follows.
#[test]
fn dragging_in_the_margin_rotates() {
    let mut h = crop_tool_lr();
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": -0.05, "y": 0.2}, {"kind": "drag", "x": -0.05, "y": 0.25}, {"kind": "drag", "x": -0.05, "y": 0.3}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(angle(&h) != 0.0, "the drag rotated the crop");
    assert!(has(&h, "cropAngleReadout"), "the angle is shown while rotating");
}

/// While a rotate drag is in progress the rotate glyph stays under the pointer, also over the
/// dimmed photo (where, at rest, a press would draw a new box).
#[test]
fn the_rotate_glyph_stays_over_the_dimmed_photo_during_a_rotate_drag() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": -0.05, "y": 0.2}, {"kind": "drag", "x": -0.05, "y": 0.25}, {"kind": "drag", "x": 0.8, "y": 0.75}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(has(&h, "cropAngleReadout"), "still rotating");
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "the system cursor gives way to the glyph");
    assert!(has(&h, "cropRotateCursor"), "the rotation glyph follows the pointer over the photo");
}

/// The straighten zone sits next to the selection: a drag in the strip right around the crop box
/// rotates (with the angle readout and the straighten grid), instead of drawing a new box over the
/// dimmed photo, and the box itself is not redrawn from the press point.
#[test]
fn dragging_in_the_strip_around_the_box_rotates() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("the photo on screen");
    // 30 px right of the box's right edge at mid-height: inside the photo, within the strip
    let x = (0.6 + 30.0 / img.width()) as f64;
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": x, "y": 0.35}, {"kind": "drag", "x": x, "y": 0.45}, {"kind": "drag", "x": x, "y": 0.55}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(angle(&h) != 0.0, "the drag in the strip rotated the crop");
    assert!(has(&h, "cropAngleReadout"), "the angle is shown while rotating");
    assert!(has(&h, "cropStraightenGrid"), "the straighten grid is shown inside the selection");
    let r = h.request("ui.pointer", json!({"events": [{"kind": "up", "x": x, "y": 0.55}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!((b.x0 - x).abs() > 0.01 && (b.y0 - 0.35).abs() > 0.01, "no new box was drawn from the press point: {b:?}");
    assert!(!has(&h, "cropStraightenGrid"), "the grid goes away with the drag");
    assert!(!has(&h, "cropAngleReadout"), "and so does the readout");
}

/// The rotation glyph shows in the strip around the box (the straighten zone); deeper in the
/// dimmed photo — where a press draws a new box — it does not.
#[test]
fn the_pointer_offers_rotation_in_the_strip_around_the_box() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("the photo on screen");
    let hover = |h: &mut Headless, x: f32, y: f32| {
        let p = egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
        let r = h.request("ui.move", json!({"x": p.x, "y": p.y}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };
    hover(&mut h, 0.6 + 30.0 / img.width(), 0.35);
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "the system cursor gives way to the glyph");
    assert!(has(&h, "cropRotateCursor"), "the rotation glyph is drawn next to the box");
    hover(&mut h, 0.8, 0.75);
    assert_eq!(h.last_cursor, egui::CursorIcon::Crosshair, "deep in the dimmed photo a press draws a new box");
    assert!(!has(&h, "cropRotateCursor"));
}

/// The corner handles resize in both styles: the Lightroom style only changes what a drag inside
/// the box does.
#[test]
fn dragging_a_handle_still_resizes_the_box() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.2, 0.2, 0.8, 0.8]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let before = rect(&h);
    let r = h.request("ui.dragWidget", json!({"id": "cropHandle:0", "dx": 40.0, "dy": 40.0, "steps": 6}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!(b.x0 > before.x0 && b.y0 > before.y0, "the top-left handle moved in: {b:?}");
    assert!((b.x1 - before.x1).abs() < 1e-6 && (b.y1 - before.y1).abs() < 1e-6, "the far edges held: {b:?} vs {before:?}");
}

/// In the Photoshop style the old behaviour holds: a drag inside the box moves it with the pointer
/// (the photo stays put), and the Lightroom style is one setting away.
#[test]
fn photoshop_style_moves_the_box_with_the_pointer() {
    let mut h = crop_tool();
    let r = h.request("ui.set", json!({"settings": {"cropInteractionStyle": "photoshop"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let before = h.paint();
    let img = h.app.image_rect.expect("the photo on screen");
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let b = rect(&h);
    assert!((b.x0 - 0.35).abs() < 1e-3 && (b.x1 - 0.85).abs() < 1e-3, "the box followed the pointer: {b:?}");
    // release: without it the interaction never ends and the paint below would compare the
    // draft the drag leaves on screen with the finished render `before` was taken from
    let r = h.request("ui.pointer", json!({"events": [{"kind": "up", "x": 0.6, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.interaction.is_none(), "the drag ended at rest");
    // the photo stayed put: the same spot shows the same pixel
    let at = egui::pos2(img.left() + 0.5 * img.width(), img.center().y);
    assert_eq!(pixel(&h.paint(), at), pixel(&before, at), "the photo did not move");
}

/// In the Lightroom style the photo turns under the frame: at an angle the painted pixels are the
/// turned photo's, where the Photoshop style shows the photo unrotated under a turned box (same
/// box, same angle, same spot on screen).
#[test]
fn the_lightroom_style_turns_the_photo_under_the_frame() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "crop.angle", "value": -30.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let turned = h.paint();
    let r = h.request("ui.set", json!({"settings": {"cropInteractionStyle": "photoshop"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let straight = h.paint();
    let b = rect(&h);
    let img = h.app.image_rect.expect("the photo on screen");
    // a spot inside the box, off its centre: the turned photo shows a different part of itself
    // (the crop rect is normalized; the spot goes to screen through the photo's own rect)
    let at = egui::pos2(img.left() + (b.center().x + 0.1) as f32 * img.width(), img.top() + b.center().y as f32 * img.height());
    assert!(img.shrink(4.0).contains(at), "the spot is on the photo");
    assert_ne!(pixel(&turned, at), pixel(&straight, at), "the Lightroom style turned the photo");
}

/// The keyboard moves a handle the way the pointer does: under the Lightroom style the arrows
/// follow the screen — the box is axis-aligned, so at an angle the drag must not unturn the
/// coordinates (the Photoshop path) and skew the box away from the arrow's own direction.
#[test]
fn keyboard_arrows_at_an_angle_move_the_box_without_skew() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "crop.angle", "value": 12.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.2, 0.2, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(angle(&h) != 0.0, "the photo is turned");
    // the bottom-right corner, moved left: only x changes, the bottom edge holds
    h.step();
    h.view.ctx.memory_mut(|m| m.request_focus(crate::canvas_keys::id("crop:2")));
    h.step();
    h.step();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(crate::canvas_keys::id("crop:2")), "the handle takes the focus");
    let before = rect(&h);
    let r = h.request("ui.key", json!({"key": "left"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let after = rect(&h);
    assert!(after.x1 < before.x1 - 1e-4, "the right edge moved with the arrow: {before:?} -> {after:?}");
    assert!((after.y1 - before.y1).abs() < 1e-6, "and not vertically (no skew): {after:?}");
}

#[test]
fn flipped_crop_handles_stay_on_the_visible_frame_during_a_pan() {
    let mut h = crop_tool_lr();
    for (command, params) in [("photo.flipHorizontal", json!({})), ("crop.set", json!({"rect": [0.1,0.2,0.4,0.6]}))] {
        assert_eq!(h.request("engine.execute", json!({"command":command, "params":params}), T)["ok"], true);
    }
    h.settle(SETTLE);
    let corner = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == "cropHandle:0").expect("crop corner").1.center();
    let before = corner(&h);
    let img = h.app.image_rect.expect("photo bounds");
    assert!((before.x - (img.left() + 0.9 * img.width())).abs() < 1.0, "the stored left corner appears on the right");
    assert_eq!(
        h.request(
            "ui.pointer",
            json!({"events":[{"kind":"down","x":0.75,"y":0.4},{"kind":"drag","x":0.79,"y":0.4},{"kind":"up","x":0.79,"y":0.4}]}),
            T
        )["ok"],
        true
    );
    h.settle(SETTLE);
    assert!(rect(&h).x0 > 0.12, "dragging the flipped photo moved its crop in source coordinates");
    assert!(before.distance(corner(&h)) < 1.0, "the displayed frame stayed put");
}

#[test]
fn before_wipes_turn_with_the_photo_and_guided_upright_uses_an_unturned_image() {
    use crate::render::Slot;
    use crate::state::BeforeAfter;
    let mut h = crop_tool_lr();
    assert_eq!(h.request("engine.execute", json!({"command":"crop.straighten","params":{"angle":20.0}}), T)["ok"], true);
    let mesh_top_edge = |h: &Headless, slot: Slot, clip: egui::Rect| {
        let id = h.app.renderer.textures[&slot].id();
        h.view
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id == id && s.clip_rect == clip => Some(m.vertices[1].pos - m.vertices[0].pos),
                _ => None,
            })
            .expect("image in its pane")
    };
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        h.app.ui.before_after = mode;
        h.settle(SETTLE);
        let canvas = h.app.canvas_rect.expect("canvas");
        let image = h.app.image_rect.expect("photo");
        let before_clip = crate::region::window_clip(mode, true, canvas, canvas, image);
        let before = mesh_top_edge(&h, Slot::Before, before_clip);
        // (the After view stays on its side of the line, #2248)
        let after = mesh_top_edge(&h, Slot::Main, crate::region::window_clip(mode, false, canvas, canvas, image));
        assert!(after.y.abs() > 1.0);
        assert!((before.normalized() - after.normalized()).length() < 0.001, "both sides have the same tilt");
    }
    h.app.ui.before_after = BeforeAfter::Off;
    assert_eq!(h.request("engine.execute", json!({"command":"tool.guidedUpright"}), T)["ok"], true);
    h.settle(SETTLE);
    let edge = mesh_top_edge(&h, Slot::Main, h.app.canvas_rect.expect("canvas"));
    assert!(edge.y.abs() < 1.0, "the guide and photo share the upright coordinate system");
}

/// Review of #3993: with an edited photo turned in the crop tool and its Before render on its way, a wipe still keeps
/// the turned After view on its side of the line. The Before side has nothing of its own to draw, so it says it is
/// rendering, instead of the wipe waiting for the two sides to agree and showing the edited photo alone.
#[test]
fn a_turned_wipe_keeps_the_edits_off_its_empty_before_side() {
    use std::{cell::Cell, rc::Rc};

    use crate::render::Slot;
    use crate::state::BeforeAfter;
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        let mut h = crop_tool_lr();
        h.app.ui.settings.loupe_messages = true;
        // (the Before state keeps the crop: the exposure is the edit it leaves out)
        for (command, params) in [("crop.straighten", json!({"angle": 20.0})), ("develop.set", json!({"control": "light.exposure", "value": 1.5}))] {
            assert_eq!(h.request("engine.execute", json!({"command": command, "params": params}), T)["ok"], true, "{command}");
        }
        h.settle(SETTLE);
        let id = h.app.session.active().expect("a photo");
        // the Before render is held back
        h.app.renderer.set_offload(Box::new(crate::headless::RenderGate::new(Rc::new(Cell::new(false)))));
        h.app.ui.before_after = mode;
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "{mode:?}: no Before render yet");
        let (canvas, image) = (h.app.canvas_rect.expect("canvas"), h.app.image_rect.expect("photo"));
        let side = crate::region::window_clip(mode, true, canvas, canvas, image);
        assert!(side.is_positive() && side.width() * side.height() < canvas.width() * canvas.height(), "{mode:?}: the Before side {side:?}");
        let main = h.app.renderer.textures.get(&Slot::Main).filter(|t| t.photo == id).expect("the After render").id();
        let on_side: Vec<egui::Rect> = h
            .view
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id == main => Some(m.calc_bounds().intersect(c.clip_rect).intersect(side)),
                _ => None,
            })
            .filter(|r| r.width() > 0.5 && r.height() > 0.5)
            .collect();
        assert_eq!(on_side, Vec::<egui::Rect>::new(), "{mode:?}: the turned After view stays off the Before side");
        let says = h.view.shapes.iter().any(|c| {
            matches!(&c.shape, egui::epaint::Shape::Text(t)
                if t.galley.text() == crate::i18n::tr("Rendering…") && side.contains(t.visual_bounding_rect().center()))
        });
        assert!(says, "{mode:?}: the Before side says it is rendering");
    }
}

/// Review of #3993: entering the crop tool with an edited, straightened photo in a wipe, the After view comes back
/// uncropped and drawn turned before the Before render does. The Before side's old render still holds the crop and
/// is drawn straight, so it would not meet the After view at the line. The After view still stays on its side, and
/// the Before side says it is rendering, instead of the wipe showing the edited photo across the whole canvas.
#[test]
fn a_wipe_keeps_the_edits_off_a_before_side_drawn_unlike_the_after_view() {
    use std::{cell::Cell, rc::Rc};

    use crate::render::Slot;
    use crate::state::BeforeAfter;
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        let mut h = crop_tool_lr();
        h.app.ui.settings.loupe_messages = true;
        // (the Before state keeps the crop: the exposure is the edit it leaves out)
        for (command, params) in [
            ("crop.straighten", json!({"angle": 20.0})),
            ("develop.set", json!({"control": "light.exposure", "value": 1.5})),
            ("panel.crop", json!({})),
        ] {
            assert_eq!(h.request("engine.execute", json!({"command": command, "params": params}), T)["ok"], true, "{command}");
        }
        h.app.ui.before_after = mode;
        h.settle(SETTLE);
        let id = h.app.session.active().expect("a photo");
        let with_crop = |h: &Headless, slot: Slot| h.app.renderer.textures.get(&slot).filter(|t| t.photo == id).and_then(|t| t.look).map(|(_, c)| c);
        assert_eq!(with_crop(&h, Slot::Before), Some(true), "{mode:?}: the wipe's Before render holds the crop");
        // only the Before render is held back: the After view's comes at once
        h.app.renderer.set_offload(Box::new(crate::headless::RenderGate::holding(Rc::new(Cell::new(false)), |s| s == Slot::Before)));
        assert_eq!(h.request("engine.execute", json!({"command": "panel.crop"}), T)["ok"], true);
        for _ in 0..60 {
            if with_crop(&h, Slot::Main) == Some(false) {
                break;
            }
            h.step();
        }
        h.step();
        assert_eq!(with_crop(&h, Slot::Main), Some(false), "{mode:?}: the After view is the uncropped photo, drawn turned");
        assert_eq!(with_crop(&h, Slot::Before), Some(true), "{mode:?}: the Before side still has only its cropped render");
        let (canvas, image) = (h.app.canvas_rect.expect("canvas"), h.app.image_rect.expect("photo"));
        // (a few pixels clear of the line, which sits where the turned photo is seen)
        let side = crate::region::window_clip(mode, true, canvas, canvas, image).shrink(4.0);
        assert!(side.is_positive() && side.width() * side.height() < canvas.width() * canvas.height(), "{mode:?}: the Before side {side:?}");
        let main = h.app.renderer.textures.get(&Slot::Main).expect("the After render").id();
        let on_side: Vec<egui::Rect> = h
            .view
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id == main => Some(m.calc_bounds().intersect(c.clip_rect).intersect(side)),
                _ => None,
            })
            .filter(|r| r.width() > 0.5 && r.height() > 0.5)
            .collect();
        assert_eq!(on_side, Vec::<egui::Rect>::new(), "{mode:?}: the edited After view stays off the Before side");
        let says = h.view.shapes.iter().any(|c| {
            matches!(&c.shape, egui::epaint::Shape::Text(t)
                if t.galley.text() == crate::i18n::tr("Rendering…") && side.contains(t.visual_bounding_rect().center()))
        });
        assert!(says, "{mode:?}: the Before side says it is rendering");
    }
}

/// A pan begun on one photo does not follow the user to the next: switching photos mid-drag drops
/// the gesture and the offset, and the release changes nothing on the new photo.
#[test]
fn a_pan_left_open_by_switching_photos_does_not_touch_the_next_photo() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let first = h.app.session.active().expect("a photo");
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_ne!(rect(&h), lightcraft_geom::Rect::new(0.25, 0.25, 0.75, 0.75), "the pan moved the first photo's crop");
    let r = h.request("engine.execute", json!({"command": "library.next"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let second = h.app.session.active().expect("a photo");
    assert_ne!(first, second, "stepped to the next photo");
    let second_rect = rect(&h);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.7, "y": 0.5}, {"kind": "up", "x": 0.7, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), second_rect, "the old drag did not move the next photo's crop");
    assert_eq!(h.app.ui.crop_pan_norm, [0.0; 2], "and left no pan on it");
}

/// A crop drag cut short by switching to Guided Upright (which draws no crop view) still ends as an
/// undo step of its own once the button is up: the drag is not left as an open preview.
#[test]
fn a_crop_drag_cut_short_by_guided_upright_is_one_undo_step() {
    let mut h = crop_tool_lr();
    let start = lightcraft_geom::Rect::new(0.25, 0.25, 0.75, 0.75);
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let panned = rect(&h);
    assert_ne!(panned, start, "the pan moved the crop");
    let r = h.request("engine.execute", json!({"command": "tool.guidedUpright"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.pointer", json!({"events": [{"kind": "up", "x": 0.6, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // the release has settled in Guided Upright itself: the cleanup there, not a later panel
    // switch (which ends any interaction), ended the drag
    assert!(h.app.gesture.is_none(), "no stale crop gesture");
    assert!(h.app.session.interaction.is_none(), "the drag is not left open");
    assert_eq!(rect(&h), panned, "the pan stays applied");
    let r = h.request("engine.execute", json!({"command": "panel.crop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), panned, "and stays so");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), start, "one undo takes the whole pan back");
}

/// Another client beginning its own interaction over a held pan replaces the pan's: the gesture
/// lets go, and neither its further drag nor its release writes its start rect into the new one.
#[test]
fn a_pan_whose_interaction_was_replaced_does_not_write_into_the_new_one() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_some(), "the pan is held");
    let held = h.app.session.interaction_serial().expect("the pan's interaction");
    let r = h.request("engine.execute", json!({"command": "develop.beginInteraction", "params": {"label": "Other"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let other = h.app.session.interaction_serial();
    assert!(other.is_some() && other != Some(held), "the interaction was replaced");
    let replaced = rect(&h);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.7, "y": 0.5}, {"kind": "up", "x": 0.7, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_none(), "the pan let go");
    assert_eq!(rect(&h), replaced, "the pan's start rect did not reach the replacement");
    assert_eq!(h.app.session.interaction_serial(), other, "the release did not end the other client's interaction");
}

/// A pan held over a photo switch is dropped even when the pan's own record of its photo is gone
/// (a rebuilt UI state): the next photo's crop is not written with the first photo's start rect.
#[test]
fn a_pan_over_a_photo_switch_is_dropped_without_the_pans_photo_record() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_some(), "the pan is held");
    h.app.ui.crop_pan_photo = None;
    let first = h.app.session.active().expect("a photo");
    let r = h.request("engine.execute", json!({"command": "library.next"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_ne!(first, h.app.session.active().expect("a photo"), "stepped to the next photo");
    let second_rect = rect(&h);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.7, "y": 0.5}, {"kind": "up", "x": 0.7, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), second_rect, "the old drag did not move the next photo's crop");
}

/// The offscreen frame of a headless screenshot has no pointer: it must not take a held drag for a
/// released one and commit the crop. The real window's frames still end a drag whose button is up.
#[test]
fn the_offscreen_frame_does_not_end_a_held_crop_gesture() {
    use crate::panels::detail::Gesture;
    let mut h = crop_tool_lr();
    let id = h.app.session.active().expect("a photo");
    let r = h.request("engine.execute", json!({"command": "develop.beginInteraction", "params": {"label": "Crop"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.gesture = Some(Gesture::CropRotate {
        start_angle: 0.0,
        last: 0.0,
        turn: 0.0,
        pivot: egui::Pos2::ZERO,
        start_rect: lightcraft_geom::Rect::new(0.0, 0.0, 1.0, 1.0),
    });
    h.app.crop_owner = Some(((h.app.session.library_generation(), id.0), h.app.session.interaction_serial().expect("running")));
    h.app.drawing_offscreen = true;
    h.step();
    h.step();
    assert!(h.app.gesture.is_some() && h.app.session.interaction.is_some(), "the offscreen frame left the drag alone");
    h.app.drawing_offscreen = false;
    h.step();
    h.step();
    assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the window's own frame ends a drag whose button is up");
}

/// A new box that cannot start where it was pressed leaves the crop as it was, and the size
/// readout does not show that old crop's size as if it were the box's.
#[test]
fn a_rejected_new_box_shows_no_size_readout() {
    use crate::panels::detail::Gesture;
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.1, 0.1, 0.6, 0.6]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.75, "y": 0.7}, {"kind": "drag", "x": 0.8, "y": 0.75}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(has(&h, "cropSizeReadout"), "a box that fits shows its size");
    // the same drag, now from an anchor off the photo, where no box fits
    h.app.gesture = Some(Gesture::CropNewBox { a0: lightcraft_geom::Point::new(1.5, 0.5), applied: false });
    let drawn = rect(&h);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.85, "y": 0.8}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), drawn, "the crop is unchanged");
    assert!(!has(&h, "cropSizeReadout"), "no size is shown for a box that was not drawn");
}

/// A new box no `crop.box` ever lands (here an anchor off the photo) must not leave the remembered
/// ratio `begin_crop` applied on an untouched photo: the release rolls the whole gesture back.
#[test]
fn a_new_box_that_never_lands_does_not_commit_the_remembered_ratio() {
    use crate::panels::detail::Gesture;
    let mut h = crop_tool_lr();
    h.app.ui.crop_default_aspect = Some(json!([1, 1]));
    h.settle(SETTLE);
    let id = h.app.session.active().expect("a photo");
    let before = h.app.session.develop_of(id).expect("develop").crop;
    let undo = h.app.session.undo.len();
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.52, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_some(), "a gesture is held");
    assert_ne!(h.app.session.develop_of(id).expect("develop").crop, before, "the press applied the remembered ratio inside the interaction");
    // the gesture is a new box from an anchor off the photo, where no box fits
    h.app.gesture = Some(Gesture::CropNewBox { a0: lightcraft_geom::Point::new(1.5, 0.5), applied: false });
    let r = h.request("ui.pointer", json!({"events": [{"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the gesture is over");
    assert_eq!(h.app.session.develop_of(id).expect("develop").crop, before, "the ratio was not committed");
    assert_eq!(h.app.session.undo.len(), undo, "and no undo step was left");
}

/// The pan's offset is recorded with the rect it was applied with: another client replacing the
/// interaction before the next draw does not make the committed rect look like an outside change.
#[test]
fn a_pan_keeps_its_offset_when_the_interaction_is_replaced_right_after_a_drag() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "develop.beginInteraction", "params": {"label": "Other"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_ne!(rect(&h), lightcraft_geom::Rect::new(0.25, 0.25, 0.75, 0.75), "the pan moved the crop");
    assert_ne!(h.app.ui.crop_pan_norm, [0.0; 2], "the committed rect keeps the offset that goes with it");
}

/// A pan or drag still held when the view switches to the grid (where the crop view is not drawn)
/// ends there as one undo step, instead of leaving the engine's interaction open.
#[test]
fn a_pan_held_over_the_switch_to_the_grid_ends_there() {
    let mut h = crop_tool_lr();
    let start = lightcraft_geom::Rect::new(0.25, 0.25, 0.75, 0.75);
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let panned = rect(&h);
    assert_ne!(panned, start, "the pan moved the crop");
    assert!(h.app.session.interaction.is_some(), "the pan's interaction is open");
    let r = h.request("engine.execute", json!({"command": "view.gridToggle"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.pointer", json!({"events": [{"kind": "up", "x": 0.6, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_none(), "no stale crop gesture");
    assert!(h.app.session.interaction.is_none(), "the pan is not left open");
    assert_eq!(rect(&h), panned, "the pan stays applied");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(rect(&h), start, "one undo takes the whole pan back");
}

/// `ui.set` rebuilds the UI state; the crop pan (runtime only) must come through it, or the photo
/// and frame jump back at an unrelated setting.
#[test]
fn ui_set_keeps_the_crop_pan() {
    let mut h = crop_tool_lr();
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let (norm, pan, photo) = (h.app.ui.crop_pan_norm, h.app.ui.crop_pan, h.app.ui.crop_pan_photo);
    assert_ne!(norm, [0.0; 2], "the pan persists after the release");
    let r = h.request("ui.set", json!({"filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.crop_pan_norm, norm, "the pan survived the rebuild");
    assert_eq!(h.app.ui.crop_pan_photo, photo);
    // (hiding the filmstrip resizes the canvas, so the pan in points may scale; `crop_pan_norm`
    // is the layout-independent one, checked above)
    assert!(h.app.ui.crop_pan != egui::Vec2::ZERO || pan == egui::Vec2::ZERO, "the pan was dropped");
}
