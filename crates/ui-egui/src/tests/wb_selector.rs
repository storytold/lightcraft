//! Headless tests of the White Balance Selector's button.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The White Balance Selector button in the Edit panel does what W does: from Compare it opens
/// the active photo in Detail with the selector armed (it used to arm a tool Compare ignores).
/// Clicking it again disarms it.
#[test]
fn wb_selector_button_in_compare_opens_detail_like_w() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[0], vis[1]], "active": vis[0]}}), T);
    let r = h.request("engine.execute", json!({"command": "view.compare"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    // open the Color section, where the selector sits
    if !h.app.widgets.iter().any(|(w, _)| w == "icon:wbPicker") {
        h.request("ui.clickWidget", json!({"id": "section:color"}), T);
        h.settle(SETTLE);
    }
    assert_eq!(h.app.ui.view, ViewMode::Compare);
    let active = h.app.session.selection.active;
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, ViewMode::Detail, "the button leaves Compare like W");
    assert_eq!(h.app.ui.tool, "wbPicker");
    assert_eq!(h.app.session.selection.active, active, "on the photo that was active in Compare");
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "a second click disarms it");
}

/// The selector samples the pixel shown under the pointer on a photo that perspective correction
/// moves: the click goes back through the warp to the photo's own pixel. It used to sample the
/// photo at the corrected frame's coordinates, another pixel wherever the warp moves pixels (found
/// in review of #3579, whose Channel Mixer eyedropper shared the mapping). A neutral patch is
/// shown under the pointer, and a coloured one sits where the corrected frame's coordinates land.
#[test]
fn wb_selector_samples_the_pixel_under_the_pointer_on_a_warped_photo() {
    use crate::panels::detail::CanvasMap;
    use crate::tests::fixtures::SyntheticLibrary;
    use lightcraft_geom::Point;
    use lightcraft_pipeline::geometry::Frame;

    let warped = |d: &mut lightcraft_develop::DevelopSettings| {
        d.geometry.vertical = 100.0;
        d.geometry.horizontal = -100.0;
        d.geometry.rotate = 10.0;
    };
    let mut d = lightcraft_develop::DevelopSettings::default();
    warped(&mut d);
    // the point of the photo the warp moves furthest, still on the canvas: `photo` is the pixel
    // shown there, `framed` its coordinates on the corrected frame
    let frame = Frame::new(64, 48, &d, true);
    let warp = frame.warp.clone().expect("perspective correction warps the photo");
    let (mut best, mut moved) = (None, 0.0);
    for i in 1..20 {
        for j in 1..20 {
            let photo = Point::new(i as f64 / 20.0, j as f64 / 20.0);
            let Some(t) = warp.from_source(Point::new(photo.x * frame.ow, photo.y * frame.oh)) else { continue };
            let framed = Point::new(t.x / frame.ow, t.y / frame.oh);
            let far = ((photo.x - framed.x) * 64.0).hypot((photo.y - framed.y) * 48.0);
            if (0.15..0.85).contains(&framed.x) && (0.15..0.85).contains(&framed.y) && far > moved {
                (best, moved) = (Some((photo, framed)), far);
            }
        }
    }
    let (photo, framed) = best.expect("a point of the photo on the canvas");
    assert!(moved > 10.0, "the warp moves a pixel far enough to tell the two patches apart: {moved} px");
    // a neutral patch where the pointer will be, a coloured one at the corrected frame's coordinates
    let near = |x: usize, y: usize, p: Point| (x as f64 + 0.5 - p.x * 64.0).hypot(y as f64 + 0.5 - p.y * 48.0) < 4.5;
    let lib = SyntheticLibrary::with_image("wb-warp", |x, y| {
        if near(x, y, photo) {
            [128, 128, 128, 255]
        } else if near(x, y, framed) {
            [210, 120, 50, 255]
        } else {
            [80, 140, 200, 255]
        }
    });
    let mut h = Headless::new(lib.app(), [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for (control, value) in [("geometry.vertical", 100.0), ("geometry.horizontal", -100.0), ("geometry.rotate", 10.0)] {
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": control, "value": value}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    let id = h.app.session.active().expect("an active photo");
    let shown = Frame::new(64, 48, &h.app.session.develop_of(id).unwrap_or_default(), true);
    let rect = h.app.widgets.iter().find(|(w, _)| w == "canvas:image").map(|(_, r)| *r).expect("the photo on screen");
    let map = CanvasMap::new(&shown, rect);
    let q = map.for_mask(true).screen(photo);
    assert!(rect.contains(q), "the neutral patch is on screen: {q:?} in {rect:?}");
    let plain = map.norm(q);
    assert!((plain.x - framed.x).abs() < 0.01 && (plain.y - framed.y).abs() < 0.01, "the corrected frame's coordinates there: {plain:?}");
    // what each patch gives
    let mut pick = |p: Point| {
        let r = h.app.session.execute("develop.wbPick", &json!({"x": p.x, "y": p.y})).expect("a pick");
        h.app.session.execute("edit.undo", &json!({})).expect("undo");
        (r["temp"].as_f64().unwrap(), r["tint"].as_f64().unwrap())
    };
    let (neutral, coloured) = (pick(photo), pick(framed));
    assert!((neutral.0 - coloured.0).abs() > 1.0 || (neutral.1 - coloured.1).abs() > 1.0, "the patches differ: {neutral:?} {coloured:?}");
    // the click on the neutral patch picks the neutral patch
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "wbPicker");
    let (fx, fy) = ((q.x - rect.left()) / rect.width(), (q.y - rect.top()) / rect.height());
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": fx, "fy": fy}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    let wb = h.app.session.develop_of(id).unwrap_or_default().wb;
    assert!(
        (wb.temp - neutral.0).abs() < 1e-6 && (wb.tint - neutral.1).abs() < 1e-6,
        "the neutral patch's white balance {neutral:?}, not the coloured one's {coloured:?}: got {:?}",
        (wb.temp, wb.tint)
    );
}

/// Detail view with the Edit panel's Color section open on the fixture's photo.
fn detail(lib: &crate::tests::fixtures::SyntheticLibrary) -> Headless {
    let mut h = Headless::new(lib.app(), [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.open_sections = vec!["color".into()];
    h.view.ctx.enable_accesskit();
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn rect_of(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// Rest the pointer at the fraction `(fx, fy)` of the photo on screen; where that is.
fn point_at(h: &mut Headless, fx: f32, fy: f32) -> egui::Pos2 {
    let image = rect_of(h, "canvas:image").expect("the photo on screen");
    let at = image.min + egui::vec2(image.width() * fx, image.height() * fy);
    let r = h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    at
}

fn tab_to_cursor(h: &mut Headless) {
    for _ in 0..300 {
        key(h, "tab", false);
        if h.view.ctx.memory(|m| m.focused()) == Some(crate::canvas_keys::id("pick")) {
            return;
        }
    }
    panic!("Tab never reached the picker's cursor");
}

/// What the loupe reads out while it follows the keyboard cursor.
fn read_out(h: &Headless) -> Option<String> {
    let tree = h.view.accesskit.as_ref()?;
    tree.nodes.iter().filter_map(|(_, n)| n.label()).find(|l| l.starts_with("White Balance selector reading: R ")).map(str::to_string)
}

#[test]
fn with_close_after_a_pick_off_the_selector_stays_until_escape() {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_image("wb-stay", |_, _| [160, 140, 120, 255]);
    let mut h = detail(&lib);
    run(&mut h, "tool.wbOptions", json!({"autoDismiss": false}));
    run(&mut h, "tool.wbPicker", json!({}));
    let id = h.app.session.active().expect("an active photo");
    let before = h.app.session.develop_of(id).unwrap_or_default().wb;
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_ne!(h.app.session.develop_of(id).unwrap_or_default().wb, before, "the click picks");
    assert_eq!(h.app.ui.tool, "wbPicker", "and the selector stays");
    key(&mut h, "escape", false);
    assert_eq!(h.app.ui.tool, "");
}

#[test]
fn the_loupe_follows_the_pointer_and_the_keyboard_cursor_and_reads_what_the_sample_command_reads() {
    let lib = crate::tests::fixtures::SyntheticLibrary::new("wb-loupe");
    let mut h = detail(&lib);
    run(&mut h, "tool.wbPicker", json!({}));
    let at = point_at(&mut h, 0.2, 0.3);
    let by_pointer = rect_of(&h, "wbLoupe").expect("a loupe by the pointer");
    assert!(!by_pointer.contains(at), "beside the point, not over it: {by_pointer:?} {at:?}");

    tab_to_cursor(&mut h);
    let centre = rect_of(&h, "wbLoupe").expect("a loupe by the cursor");
    assert_ne!(centre.min, by_pointer.min, "the cursor that just took the focus has the loupe");
    key(&mut h, "right", true);
    key(&mut h, "down", true);
    let moved = rect_of(&h, "wbLoupe").expect("a loupe by the cursor");
    assert_ne!(moved.min, centre.min, "and it moves with the cursor");

    assert!(h.step_until(SETTLE, |h| read_out(h).is_some()), "the reading is read out");
    // the cursor went one big step right and down from the centre
    let step = crate::canvas_keys::BIG_STEP;
    let r = h.app.session.execute("develop.wbSample", &json!({"x": 0.5 + step, "y": 0.5 + step})).expect("a reading");
    let v: Vec<i64> = r["rgb"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap().round() as i64).collect();
    let expected = format!("R {}  G {}  B {} %", v[0], v[1], v[2]);
    let read = read_out(&h).expect("the reading");
    assert!(read.ends_with(&expected), "the loupe reads {read:?}, the command {expected:?}");
}

#[test]
fn with_the_loupe_off_there_is_none() {
    let lib = crate::tests::fixtures::SyntheticLibrary::new("wb-no-loupe");
    let mut h = detail(&lib);
    run(&mut h, "tool.wbOptions", json!({"loupe": false}));
    run(&mut h, "tool.wbPicker", json!({}));
    point_at(&mut h, 0.4, 0.4);
    assert_eq!(rect_of(&h, "wbLoupe"), None);
}

/// The tools that read a colour from the photo do nothing on the empty canvas beside it, and stay armed: such a point was
/// taken for one on the photo's edge. The same gesture just inside the edge does its work. A targeted drag counts by where it
/// began, also when it crosses the edge at once.
#[test]
fn a_pick_beside_the_photo_changes_nothing() {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_image("pick-beside", |_, _| [150, 128, 110, 255]);
    let mut h = detail(&lib);
    let photo = h.app.session.active().expect("an active photo");
    let image = rect_of(&h, "canvas:image").expect("the photo on screen");
    let mut wrong = Vec::new();
    for tool in ["wbPicker", "mixerPicker", "pointColor", "tat:lum"] {
        for (x, picks) in [(image.left() - 12.0, false), (image.left() + 12.0, true)] {
            h.app.ui.tool = tool.into();
            h.step();
            let before = h.app.session.develop_of(photo);
            let y = image.center().y;
            let to = if tool.starts_with("tat:") { (x + (image.left() - x) * 4.0, y - 60.0) } else { (x, y) };
            let r = h.request("ui.drag", json!({"x": x, "y": y, "toX": to.0, "toY": to.1, "steps": 2}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            let changed = h.app.session.develop_of(photo) != before;
            if changed != picks || (!picks && h.app.ui.tool != tool) {
                wrong.push((tool, picks));
            }
        }
    }
    assert_eq!(wrong, [], "(tool, whether the gesture was on the photo)");
}

/// A targeted drag whose tool is put away while the button is held doesn't come back: a later drag from beside the photo
/// used to go on with it, at the point it was pressed on.
#[test]
fn a_targeted_drag_left_by_its_tool_is_not_taken_up_from_beside_the_photo() {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_image("drag-left", |_, _| [150, 128, 110, 255]);
    let mut h = detail(&lib);
    let photo = h.app.session.active().expect("an active photo");
    let image = rect_of(&h, "canvas:image").expect("the photo on screen");
    let unedited = h.app.session.develop_of(photo);
    h.app.ui.tool = "tat:lum".into();
    h.step();
    for (kind, y) in [("down", 0.6), ("move", 0.5), ("move", 0.4)] {
        let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": 0.5, "y": y}]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    let dragged = h.app.session.develop_of(photo);
    assert_ne!(dragged, unedited, "the drag adjusts the photo");
    h.app.run("view.back", json!({})).unwrap();
    assert_eq!(h.app.ui.tool, "");
    h.step();
    h.request("ui.pointer", json!({"events": [{"kind": "up", "x": 0.5, "y": 0.4}]}), T);
    h.step();

    h.app.ui.tool = "tat:lum".into();
    h.step();
    let (x, y) = (image.left() - 12.0, image.center().y);
    let r = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y - 60.0, "steps": 4}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.develop_of(photo), dragged);
    // what it did up to there is one step
    assert!(h.app.session.interaction.is_none());
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(h.app.session.develop_of(photo), unedited);
}
