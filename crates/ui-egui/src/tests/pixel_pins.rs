//! Pinned points (`view.pixelPins`): the rows under the pixel readout and the rings on the photo.

use std::time::Duration;

use egui::{Rect, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with the Edit panel on a selected photo.
fn edit_panel() -> Headless {
    edit_panel_of(lightcraft_engine::Session::with_demo())
}

/// The same with the photos of `session`.
fn edit_panel_of(session: lightcraft_engine::Session) -> Headless {
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.view.ctx.enable_accesskit();
    let id = h.app.session.visible_cloned()[0].0;
    done(&mut h, "library.select", json!({"ids": [id]}));
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn done(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn refused(h: &mut Headless, params: Value) {
    let before = h.app.ui.pixel_pins.clone();
    let r = h.request("engine.execute", json!({"command": "view.pixelPins", "params": params}), T);
    assert_eq!(r["ok"], false, "{params}: {r}");
    assert_eq!(h.app.ui.pixel_pins, before, "{params} changes nothing");
}

/// The pinned points once nothing is on its way any more.
fn points(h: &mut Headless) -> Vec<Value> {
    h.settle(SETTLE);
    let r = done(h, "view.pixelPins", json!({}));
    assert_eq!(r["updating"], false, "{r}");
    r["points"].as_array().expect("a list").clone()
}

fn at(point: &Value) -> [f64; 2] {
    serde_json::from_value(point["at"].clone()).unwrap_or_else(|_| panic!("a point that shows: {point}"))
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01
}

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn key(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// What a screen reader reads, one line a node.
fn spoken(h: &mut Headless) -> String {
    h.settle(SETTLE);
    format!("{:?}", h.view.accesskit)
}

/// Points keep their values in view as the edit changes, with the pointer nowhere near them.
#[test]
fn pinned_values_follow_the_edit() {
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.3, 0.4]}));
    done(&mut h, "view.pixelPins", json!({"add": [0.7, 0.6]}));
    let before = points(&mut h);
    assert_eq!(before.len(), 2);
    assert!(near(at(&before[0]), [0.3, 0.4]) && near(at(&before[1]), [0.7, 0.6]), "{before:?}");
    assert_ne!(before[0]["point"], before[1]["point"]);
    done(&mut h, "develop.set", json!({"control": "light.exposure", "value": -2.0}));
    let after = points(&mut h);
    let sum = |p: &Value| p["rgb"].as_array().unwrap().iter().filter_map(Value::as_u64).sum::<u64>();
    for (b, a) in before.iter().zip(&after) {
        assert!(sum(a) < sum(b), "darker at each point: {b} then {a}");
    }
    let row = widget(&h, "pixelPin:1").expect("a row for the first point");
    assert!(widget(&h, "canvas:pixelPin:1").is_some_and(|ring| h.app.image_rect.unwrap().contains(ring.center())));
    assert!(row.top() >= widget(&h, "pixelValues").unwrap().top(), "under the readout");
    let values = after[0]["values"].as_str().unwrap();
    assert!(spoken(&mut h).contains(values), "a screen reader can read {values}");
}

/// A point stays on what it was pinned on when the photo is cropped, turned or flipped, and one that is cropped away is
/// listed without a place.
#[test]
fn a_point_stays_on_its_place_in_the_photo() {
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.25, 0.5]}));
    done(&mut h, "view.pixelPins", json!({"add": [0.9, 0.5]}));
    let rgb = |p: &Value| p["rgb"].as_array().map(|c| c.iter().filter_map(Value::as_f64).collect::<Vec<_>>());
    let before = points(&mut h);
    done(&mut h, "crop.set", json!({"rect": [0.0, 0.0, 0.5, 1.0]}));
    let cropped = points(&mut h);
    assert!(near(at(&cropped[0]), [0.5, 0.5]), "in the middle of the half that is left: {cropped:?}");
    assert!(cropped[1]["at"].is_null() && cropped[1]["rgb"].is_null(), "cropped away: {cropped:?}");
    assert!(widget(&h, "pixelPin:2").is_some() && widget(&h, "canvas:pixelPin:2").is_none(), "its row stays, its ring goes");
    done(&mut h, "crop.reset", json!({}));
    done(&mut h, "photo.rotateRight", json!({}));
    let turned = points(&mut h);
    assert!(near(at(&turned[0]), [0.5, 0.25]), "a quarter turn clockwise: {turned:?}");
    for (b, a) in before.iter().zip(&turned) {
        let (b, a) = (rgb(b).unwrap(), rgb(a).unwrap());
        assert!(b.iter().zip(&a).all(|(b, a)| (b - a).abs() < 24.0), "the same part of the photo: {b:?} then {a:?}");
    }
}

/// While the photo is rendered again after a crop, a point keeps the colour of its own place: the render at hand still
/// has that place where it was.
#[test]
fn a_point_keeps_its_colour_until_the_next_render() {
    use std::{cell::Cell, rc::Rc};

    use crate::headless::RenderGate;
    use crate::render::Slot;
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.25, 0.5]}));
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    let before = points(&mut h);
    assert_ne!(before[0]["rgb"], before[1]["rgb"]);
    h.app.renderer.set_offload(Box::new(RenderGate::holding(Rc::new(Cell::new(false)), |s| s == Slot::Scopes)));
    h.app.run("crop.set", json!({"rect": [0.0, 0.0, 0.5, 1.0]})).unwrap();
    let list = h.app.run("view.pixelPins", json!({})).unwrap();
    let point = &list["points"][0];
    assert!(list["updating"] == true && near(at(point), [0.5, 0.5]), "{list}");
    assert_eq!(point["rgb"], before[0]["rgb"], "{list}");
}

/// When the photo can't be rendered after a change, the points give no colour: the last one is of the edit before.
#[test]
fn a_failed_render_leaves_no_old_values() {
    use std::{cell::Cell, rc::Rc};

    use crate::headless::RenderGate;
    use crate::render::Slot;
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    assert!(points(&mut h)[0]["rgb"].is_array());
    h.app.renderer.set_offload(Box::new(RenderGate::failing(Rc::new(Cell::new(true)), |s| s == Slot::Scopes)));
    done(&mut h, "develop.set", json!({"control": "light.exposure", "value": -2.0}));
    let failed = points(&mut h);
    assert!(failed[0]["at"].is_array() && failed[0]["rgb"].is_null() && failed[0]["values"].is_null(), "{failed:?}");
    let painted = h.painted_text();
    assert!(painted.iter().any(|t| t == "No values for this photo"), "the failure is said: {painted:?}");
    // back at the edit whose colours are kept, they are current again
    done(&mut h, "edit.undo", json!({}));
    assert!(points(&mut h)[0]["rgb"].is_array());
}

/// Points put down from the menu each get a ring of their own on the edited photo: when only a small part of it shows, on
/// a thin panorama, and beside the Before of a wipe.
#[test]
fn points_from_the_menu_land_in_view() {
    let mut h = edit_panel();
    let id = h.app.session.active().unwrap();
    let (fit, close) = (json!({"zoom": "fit"}), json!({"zoom": {"percent": 800.0}}));
    let (whole, thin) = (json!({"rect": [0.0, 0.0, 1.0, 1.0]}), json!({"rect": [0.0, 0.4, 1.0, 0.45]}));
    for (zoom, crop, compared) in [(&close, &whole, "off"), (&fit, &thin, "off"), (&fit, &whole, "split"), (&fit, &whole, "splitTopBottom")] {
        done(&mut h, "crop.set", crop.clone());
        done(&mut h, "view.navigate", zoom.clone());
        let r = h.request("ui.set", json!({"beforeAfter": compared}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        for _ in 0..crate::pixel_pins::MAX {
            let place = crate::pixel_pins::free_place(&h.app, id);
            done(&mut h, "view.pixelPins", json!({"add": place}));
        }
        h.settle(SETTLE);
        let ring = |n| widget(&h, &format!("canvas:pixelPin:{n}")).unwrap_or_else(|| panic!("a ring for point {n}: {crop} {compared}"));
        let rings: Vec<_> = (1..=crate::pixel_pins::MAX).map(ring).collect();
        for (i, a) in rings.iter().enumerate() {
            assert!(h.app.canvas_rect.unwrap().contains(a.center()), "in view: {rings:?}");
            assert!(rings[..i].iter().all(|b| !a.intersects(*b)), "clear of the rings before it: {crop} {compared} {rings:?}");
        }
        done(&mut h, "view.pixelPins", json!({"clear": true}));
    }
}

/// The strip names the space the points' values are in, also when the pointer is nowhere near the photo.
#[test]
fn the_space_of_the_values_is_named() {
    let mut h = edit_panel();
    done(&mut h, "view.vectorscope", json!({"show": false, "space": "displayP3"}));
    h.settle(SETTLE);
    let named = |h: &mut Headless| h.painted_text().iter().filter(|t| *t == "Display P3").count();
    let before = named(&mut h);
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    assert!(points(&mut h)[0]["rgb"].is_array());
    assert_eq!(named(&mut h), before + 1);
}

/// Each photo has its own points for as long as the app is open, also over a `ui.set`.
#[test]
fn points_belong_to_their_photo() {
    let mut h = edit_panel();
    let photos = h.app.session.visible_cloned();
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    done(&mut h, "library.select", json!({"ids": [photos[1].0]}));
    assert!(points(&mut h).is_empty() && widget(&h, "pixelPin:1").is_none());
    let r = h.request("ui.set", json!({"filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    done(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    assert_eq!(points(&mut h).len(), 1);
}

/// Imported settings can name an automatic perspective correction without its result: the render works it out, and a point
/// stays on its place in the photo there too. Until it is known, a point has no place.
#[test]
fn a_point_stays_on_its_place_under_a_correction_only_the_render_knows() {
    // a tilted scene, with a red mark up on the left
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tilted.png");
    let scene = lightcraft_raster::Rgba8::from_fn(900, 600, |x, y| {
        let below = y as f32 - 300.0 - (x as f32 - 450.0) * 6f32.to_radians().tan();
        match (x.abs_diff(110) < 16 && y.abs_diff(120) < 16, below) {
            (true, _) => [230, 20, 20, 255],
            (_, below) if below < 0.0 => [150, 170, 220, 255],
            (_, below) if (below / 40.0) as i32 % 2 == 1 => [60, 80, 110, 255],
            _ => [20, 30, 50, 255],
        }
    });
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&scene), &Default::default()).unwrap();
    std::fs::write(&file, png).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let mut h = edit_panel_of(session);
    let id = h.app.session.active().unwrap();
    let mark = [110.0 / 900.0, 120.0 / 600.0];
    done(&mut h, "view.pixelPins", json!({"add": mark}));
    let red = |points: &[Value]| {
        let rgb: Vec<i64> = serde_json::from_value(points[0]["rgb"].clone()).unwrap_or_else(|_| panic!("a colour: {points:?}"));
        rgb[0] > 150 && rgb[2] < 100
    };
    let before = points(&mut h);
    assert!(red(&before) && near(at(&before[0]), mark), "{before:?}");

    let correct = |h: &mut Headless, solved| {
        let mut settings = (*h.app.session.develop_of(id).unwrap()).clone();
        settings.geometry.upright = lightcraft_develop::Upright::Level;
        settings.geometry.upright_transform = solved;
        let op = lightcraft_catalog::Op::SetDevelop { id, settings: settings.into(), label: "Imported settings".into(), edited: None };
        h.app.session.catalog.apply(op).unwrap();
    };
    correct(&mut h, None);
    let early = h.app.run("view.pixelPins", json!({"add": [0.5, 0.5]})).unwrap_err();
    assert!(early.contains("try again"), "{early}");
    let corrected = points(&mut h);
    assert!(red(&corrected) && !near(at(&corrected[0]), mark), "{corrected:?}");
    // the same place as with that correction kept in the edit
    let solved = h.app.renderer.scope_frame.as_ref().unwrap().upright.expect("worked out by the render").transform;
    // turned, the photo has another correction, which the next render tells
    done(&mut h, "photo.rotateRight", json!({}));
    let turned = points(&mut h);
    assert!(red(&turned), "{turned:?}");
    h.app.run("photo.rotateLeft", json!({})).unwrap();
    let early = h.app.run("view.pixelPins", json!({"add": [0.5, 0.5]})).unwrap_err();
    assert!(early.contains("try again"), "{early}");
    correct(&mut h, Some(solved));
    let kept = points(&mut h);
    assert!(red(&kept) && near(at(&kept[0]), at(&corrected[0])), "{kept:?}");
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
}

/// While only the original shows there is no edited photo to put a point on.
#[test]
fn no_point_is_offered_on_the_original() {
    let mut h = edit_panel();
    done(&mut h, "view.pixelValues", json!({"show": true}));
    for (view, offered) in [("off", true), ("original", false)] {
        let r = h.request("ui.set", json!({"beforeAfter": view}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let r = h.request("ui.clickWidget", json!({"id": "dropdown:pixelFormat"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let item = crate::control::widget_hit(&h.app, "pixelValues:pinPoint").expect("the menu is open");
        assert_eq!(item.enabled, offered, "{view}");
        key(&mut h, "escape");
    }
}

/// What the command is given wrong changes nothing, and a removed point's number is given to the next one.
#[test]
fn the_command_refuses_what_it_cannot_do() {
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    let bad = [
        json!({"add": [1.2, 0.5]}),
        json!({"add": 3}),
        json!({"remove": 5}),
        json!({"move": {"point": 5, "at": [0.1, 0.1]}}),
        json!({"move": {"point": 1}}),
        json!({"add": [0.1, 0.1], "remove": 1}),
        json!({"clear": "yes"}),
    ];
    for params in bad {
        refused(&mut h, params);
    }
    while crate::pixel_pins::of(&h.app, h.app.session.active().unwrap()).len() < crate::pixel_pins::MAX {
        done(&mut h, "view.pixelPins", json!({"add": [0.2, 0.2]}));
    }
    refused(&mut h, json!({"add": [0.8, 0.8]}));
    done(&mut h, "view.pixelPins", json!({"remove": 2}));
    let r = done(&mut h, "view.pixelPins", json!({"add": [0.8, 0.8]}));
    assert_eq!(r["added"], 2);
    done(&mut h, "view.pixelPins", json!({"clear": true}));
    assert!(points(&mut h).is_empty());
}

/// The mouse: a point is dragged, which neither pans nor zooms the photo, and its row's button removes it. An armed
/// picker keeps its click on a point.
#[test]
fn the_mouse_moves_and_removes_a_point() {
    let mut h = edit_panel();
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    let start = at(&points(&mut h)[0]);
    let ring = widget(&h, "canvas:pixelPin:1").expect("a ring on the photo").center();
    let (zoom, to) = (h.app.ui.zoom, ring + vec2(120.0, -60.0));
    let r = h.request("ui.drag", json!({"x": ring.x, "y": ring.y, "toX": to.x, "toY": to.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    let moved = at(&points(&mut h)[0]);
    assert!(moved[0] > start[0] && moved[1] < start[1], "{start:?} then {moved:?}");
    let ring = widget(&h, "canvas:pixelPin:1").unwrap().center();
    assert!((ring - to).length() < 3.0, "under the pointer: {ring:?}, {to:?}");
    h.request("ui.click", json!({"x": ring.x, "y": ring.y}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.zoom, zoom, "a click on a point is not the photo's");

    let r = h.request("ui.set", json!({"tool": "wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.request("ui.click", json!({"x": ring.x, "y": ring.y}), T);
    h.settle(SETTLE);
    let settings = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
    assert_eq!(settings.wb.mode, lightcraft_develop::WbMode::Custom, "the picker picked");

    // the photo's menu pins where it was opened, not where its row is
    let r = h.request("ui.set", json!({"tool": ""}), T);
    assert_eq!(r["ok"], true, "{r}");
    let img = h.app.image_rect.unwrap();
    let spot = img.min + img.size() * vec2(0.2, 0.3);
    h.request("ui.click", json!({"x": spot.x, "y": spot.y, "button": "right"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "loupeMenu:pinPixelValues"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let all = points(&mut h);
    assert!(all.len() == 2 && near(at(&all[1]), [0.2, 0.3]), "{all:?}");
    done(&mut h, "view.pixelPins", json!({"remove": 2}));

    let r = h.request("ui.clickWidget", json!({"id": "pixelPin:1:remove"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(points(&mut h).is_empty());
    h.settle(SETTLE);
    let tree = h.view.accesskit.as_ref().unwrap();
    let said = tree.nodes.iter().map(|(_, node)| node).find(|node| [node.label(), node.value()].contains(&Some("Point 1 removed")));
    assert_eq!(said.and_then(|node| node.live()), Some(egui::accesskit::Live::Polite), "said, as it happens away from the focus");
}

/// A drag belongs to the photo it started on: with the button still held when another photo comes up, that photo's point
/// of the same number stays where it is.
#[test]
fn a_drag_does_not_go_on_with_another_photos_point() {
    let mut h = edit_panel();
    let photos = h.app.session.visible_cloned();
    done(&mut h, "library.select", json!({"ids": [photos[1].0]}));
    h.settle(SETTLE);
    done(&mut h, "view.pixelPins", json!({"add": [0.3, 0.3]}));
    let other = at(&points(&mut h)[0]);
    done(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    h.settle(SETTLE);
    done(&mut h, "view.pixelPins", json!({"add": [0.5, 0.5]}));
    let start = at(&points(&mut h)[0]);
    let pointer = |h: &mut Headless, events: Value| {
        let r = h.request("ui.pointer", json!({"events": events}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    };
    pointer(
        &mut h,
        json!([{"kind": "down", "x": start[0], "y": start[1]}, {"kind": "drag", "x": 0.6, "y": 0.55}, {"kind": "drag", "x": 0.65, "y": 0.6}]),
    );
    let dragged = at(&done(&mut h, "view.pixelPins", json!({}))["points"][0]);
    assert!(dragged[0] > start[0] && dragged[1] > start[1], "{start:?} then {dragged:?}");
    done(&mut h, "library.select", json!({"ids": [photos[1].0]}));
    h.step();
    assert!(widget(&h, "canvas:pixelPin:1").is_some(), "the other photo's ring shows while the button is held");
    pointer(&mut h, json!([{"kind": "drag", "x": 0.7, "y": 0.7}, {"kind": "drag", "x": 0.75, "y": 0.75}]));
    pointer(&mut h, json!([{"kind": "up", "x": 0.75, "y": 0.75}]));
    assert!(near(at(&points(&mut h)[0]), other), "the other photo's point stays");
    done(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    assert!(near(at(&points(&mut h)[0]), dragged), "and the dragged one where the drag left it");
}

/// The keyboard: chosen from the strip's menu a point gets the focus, the arrows move it, Delete removes it, and a
/// Delete that is still held then does not reach the photo.
#[test]
fn the_keyboard_adds_moves_and_removes_a_point() {
    let mut h = edit_panel();
    let photos = h.app.session.visible_cloned().len();
    let active = h.app.session.active();
    let face = crate::control::widget_hit(&h.app, "dropdown:pixelFormat").expect("the strip's menu").id;
    craft::ui::runtime::focus::request(&h.view.ctx, craft::ui::runtime::focus::FocusTarget::Id(face));
    h.settle(SETTLE);
    key(&mut h, "enter");
    // the last row that can be chosen: with no point there is none to remove
    key(&mut h, "End");
    key(&mut h, "enter");
    let start = at(&points(&mut h)[0]);
    let id = crate::canvas_keys::id("pixelPin:1");
    assert!(h.view.ctx.memory(|m| m.has_focus(id)), "the new point has the focus");
    // (once it has it, it doesn't ask again: Tab moves on)
    h.app.ui.pixel_pins.focus = Some((1, u8::MAX));
    key(&mut h, "tab");
    assert!(!h.view.ctx.memory(|m| m.has_focus(id)), "Tab leaves the point");
    crate::canvas_keys::focus_box(&h.view.ctx, id);
    h.settle(SETTLE);
    key(&mut h, "right");
    key(&mut h, "down");
    let moved = at(&points(&mut h)[0]);
    assert!(moved[0] > start[0] && moved[1] > start[1], "{start:?} then {moved:?}");
    assert_eq!(h.app.session.active(), active, "the arrows were the point's");
    // held: it repeats without being let go
    for action in ["down", "down", "down", "up"] {
        let r = h.request("ui.key", json!({"key": "delete", "action": action}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert!(points(&mut h).is_empty());
    assert_eq!(h.app.session.visible_cloned().len(), photos, "no photo was deleted");
    assert!(h.app.ui.dialog.is_none(), "nor asked about");
    assert!(h.view.ctx.memory(|m| m.focused()).is_some(), "the focus waits on the photo until Tab moves it on");
}
