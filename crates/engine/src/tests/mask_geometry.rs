//! Masks stay on the photo's content when its geometry changes: Rotate
//! Left / Right turns them with the photo, an old mask (on the corrected frame) goes onto the
//! photo at its next edit without moving, and the AI models see the photo the masks live on
//! (no lens corrections, Upright, Transform, crop or flips), so changing those leaves the AI
//! selections as they are.

use lightcraft_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, RedEye, Spot};
use lightcraft_geom::Point;
use serde_json::json;

use crate::Session;

fn active_dev(s: &Session) -> DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

fn radial_at(p: Point) -> Mask {
    Mask {
        id: 1,
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: p, rx: 0.1, ry: 0.05, angle: 20.0, feather: 50.0, invert: false },
        }],
        ..Default::default()
    }
}

fn centre(d: &DevelopSettings) -> (Point, f64) {
    match &d.masks[0].components[0].shape {
        MaskShape::Radial { center, angle, .. } => (*center, *angle),
        other => panic!("{other:?}"),
    }
}

#[test]
fn rotating_the_photo_turns_its_masks_with_it() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let p = Point::new(0.2, 0.3);
    d.masks = vec![radial_at(p)];
    s.set_develop(id, d, "Mask").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let (c, a) = centre(&active_dev(&s));
    // a quarter turn clockwise: (x, y) → (1 − y, x), and the ellipse turns along
    assert!((c.x - 0.7).abs() < 1e-9 && (c.y - 0.2).abs() < 1e-9, "{c:?}");
    assert_eq!(a, 110.0);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let (c, a) = centre(&active_dev(&s));
    assert!((c.x - p.x).abs() < 1e-9 && (c.y - p.y).abs() < 1e-9 && a == 20.0, "{c:?} {a}");
}

#[test]
fn rotating_the_photo_turns_its_spots_and_red_eyes_with_it() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.spots = vec![Spot { points: vec![Point::new(0.2, 0.3)], source_offset: Some(Point::new(0.1, 0.0)), ..Default::default() }];
    d.red_eye = vec![RedEye { center: Point::new(0.2, 0.3), rx: 0.03, ry: 0.01, catchlight: Some(Point::new(0.5, 0.0)), ..Default::default() }];
    s.set_develop(id, d, "Spots").unwrap();
    let near = |p: Point, x: f64, y: f64| (p.x - x).abs() < 1e-9 && (p.y - y).abs() < 1e-9;
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let d = active_dev(&s);
    // a quarter turn clockwise: (x, y) → (1 − y, x); offsets turn as vectors
    let (spot, eye) = (&d.spots[0], &d.red_eye[0]);
    assert!(near(spot.points[0], 0.7, 0.2), "{:?}", spot.points);
    assert!(near(spot.source_offset.unwrap(), 0.0, 0.1), "{:?}", spot.source_offset);
    assert!(near(eye.center, 0.7, 0.2), "{:?}", eye.center);
    assert!(eye.rx < eye.ry, "radii swap with the axes: {} {}", eye.rx, eye.ry);
    assert!(near(eye.catchlight.unwrap(), 0.0, 0.5), "{:?}", eye.catchlight);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let d = active_dev(&s);
    let (spot, eye) = (&d.spots[0], &d.red_eye[0]);
    assert!(near(spot.points[0], 0.2, 0.3) && near(spot.source_offset.unwrap(), 0.1, 0.0));
    assert!(near(eye.center, 0.2, 0.3) && near(eye.catchlight.unwrap(), 0.5, 0.0));
    assert!((eye.rx - 0.03).abs() < 1e-9 && (eye.ry - 0.01).abs() < 1e-9);
}

#[test]
fn a_spot_stays_on_its_content_when_a_transformed_photo_turns() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    let p = Point::new(0.3, 0.4);
    let offset = Point::new(0.05, 0.0);
    let q = Point::new(p.x + offset.x, p.y + offset.y);
    d.spots = vec![Spot { points: vec![p], source_offset: Some(offset), ..Default::default() }];
    d.red_eye = vec![RedEye { center: p, rx: 0.03, ry: 0.01, ..Default::default() }];
    // masks at the spot and at its source place, which set_develop puts on the photo
    let (mut at_spot, mut at_source) = (radial_at(p), radial_at(q));
    at_source.id = 2;
    at_spot.on_photo = false;
    at_source.on_photo = false;
    d.masks = vec![at_spot, at_source];
    s.set_develop(id, d, "Spots").unwrap();
    let d = active_dev(&s);
    let norm_of = |s: &Session, d: &DevelopSettings, i: usize| match &d.masks[i].components[0].shape {
        MaskShape::Radial { center, .. } => s.mask_frame(id, d).unwrap().for_mask(true).mask_to_norm(*center),
        other => panic!("{other:?}"),
    };
    let near = |a: Point, b: Point| (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6;
    assert!(near(norm_of(&s, &d, 0), p) && near(norm_of(&s, &d, 1), q), "masks start at the spot and its source");
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let d = active_dev(&s);
    let (spot, eye) = (&d.spots[0], &d.red_eye[0]);
    let moved = spot.points[0];
    assert!(near(moved, norm_of(&s, &d, 0)), "{moved:?} vs {:?}", norm_of(&s, &d, 0));
    assert!(near(eye.center, norm_of(&s, &d, 0)), "{:?} vs {:?}", eye.center, norm_of(&s, &d, 0));
    let source = Point::new(moved.x + spot.source_offset.unwrap().x, moved.y + spot.source_offset.unwrap().y);
    assert!(near(source, norm_of(&s, &d, 1)), "{source:?} vs {:?}", norm_of(&s, &d, 1));
    // not the plain quarter turn (1 − y, x), so the warp is in play
    assert!((moved.x - (1.0 - p.y)).hypot(moved.y - p.x) > 1e-3, "{moved:?}");
}

#[test]
fn turning_twice_inside_an_interaction_brings_spots_back() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.spots = vec![Spot { points: vec![Point::new(0.2, 0.3)], ..Default::default() }];
    d.red_eye = vec![RedEye { center: Point::new(0.2, 0.3), rx: 0.03, ry: 0.01, ..Default::default() }];
    s.set_develop(id, d, "Spots").unwrap();
    s.begin_interaction("Drag").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    s.end_interaction().unwrap();
    let d = active_dev(&s);
    let (spot, eye) = (&d.spots[0], &d.red_eye[0]);
    let near = |p: Point| (p.x - 0.2).abs() < 1e-9 && (p.y - 0.3).abs() < 1e-9;
    assert!(near(spot.points[0]) && near(eye.center), "{:?} {:?}", spot.points, eye.center);
    assert!((eye.rx - 0.03).abs() < 1e-9 && (eye.ry - 0.01).abs() < 1e-9);
}

#[test]
fn a_pet_eye_catchlight_turns_on_screen_through_a_flip() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.crop.flip_h = true;
    let c = Point::new(-0.35, -0.35);
    d.red_eye = vec![RedEye { center: Point::new(0.2, 0.3), pet: true, catchlight: Some(c), ..Default::default() }];
    s.set_develop(id, d, "Pet eye").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    // clockwise on screen, mirrored or not: up-left becomes up-right
    let got = active_dev(&s).red_eye[0].catchlight.unwrap();
    assert!((got.x + c.x).abs() < 1e-9 && (got.y - c.y).abs() < 1e-9, "{got:?}");
}

#[test]
fn an_old_mask_goes_onto_the_photo_at_its_next_edit_without_moving() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    let p = Point::new(0.3, 0.4);
    let mut m = radial_at(p);
    m.on_photo = false;
    d.masks = vec![m];
    // as a catalog from before keeps it
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    assert!(!active_dev(&s).masks[0].on_photo);
    d.light.exposure = 0.5;
    s.set_develop(id, d.clone(), "Exposure").unwrap();
    let now = active_dev(&s);
    assert!(now.masks[0].on_photo, "attached at the edit");
    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &d, false, None);
    let (c, _) = centre(&now);
    let back = frame.for_mask(true).mask_to_norm(c);
    assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "renders where it did: {back:?}");
    assert!((c.x - p.x).hypot(c.y - p.y) > 0.005, "its place on the photo differs from the corrected frame's: {c:?}");
    // a later Transform change leaves it on the photo where it is
    let mut d = now.clone();
    d.geometry.vertical = -10.0;
    s.set_develop(id, d, "Transform").unwrap();
    assert_eq!(centre(&active_dev(&s)).0, c);
}

#[test]
fn the_ai_models_see_the_photo_the_masks_live_on() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let key = s.segment_key(id).unwrap().0;
    let mut d = active_dev(&s);
    d.geometry.vertical = 20.0;
    d.optics.distortion = 30.0;
    d.crop.geometry.angle = 5.0;
    d.crop.flip_h = true;
    s.set_develop(id, d.clone(), "Geometry").unwrap();
    assert_eq!(s.segment_key(id).unwrap().0, key, "geometry doesn't change what the models see: the AI masks stay valid");
    d.light.exposure = 1.0;
    s.set_develop(id, d, "Exposure").unwrap();
    assert_ne!(s.segment_key(id).unwrap().0, key, "the look still does");
}

/// A mask saved before `Mask::on_photo` reads as an old mask (on the corrected frame), a new mask
/// is on the photo, and an old one is written as it was read.
#[test]
fn a_mask_saved_before_reads_as_an_old_mask() {
    let old: Mask = serde_json::from_value(json!({"id": 3, "name": "Mask 3", "components": []})).unwrap();
    assert!(!old.on_photo);
    assert!(Mask::default().on_photo);
    let written = serde_json::to_value(&old).unwrap();
    assert!(written.get("on_photo").is_none(), "{written}");
    assert_eq!(serde_json::to_value(Mask::default()).unwrap()["on_photo"], json!(true));
}

/// Old masks an edit brings in (paste, sync, a preset, a history step, a sidecar) go onto the
/// photo from the settings they came with, where they render now, not from the photo's settings
/// before the edit (review of #3550).
#[test]
fn old_masks_an_edit_brings_in_go_onto_the_photo_from_the_settings_they_came_with() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // the photo now: no Transform
    let before = active_dev(&s);
    // what comes in: a Transform and an old mask drawn under it
    let p = Point::new(0.3, 0.4);
    let mut incoming = before.clone();
    incoming.geometry.vertical = 30.0;
    incoming.geometry.rotate = 5.0;
    let mut m = radial_at(p);
    m.on_photo = false;
    incoming.masks = vec![m];
    s.set_develop(id, incoming.clone(), "Paste Settings").unwrap();
    let now = active_dev(&s);
    assert!(now.masks[0].on_photo);
    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &incoming, false, None);
    let back = frame.for_mask(true).mask_to_norm(centre(&now).0);
    assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "renders where it did under its own settings: {back:?}");
}

/// A click on an old Object mask goes onto the photo with the mask before the model reads it: the
/// stored clicks and the new one are then in the same coordinates (review of #3550).
#[test]
fn a_click_on_an_old_object_mask_goes_onto_the_photo_with_it() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    let p = Point::new(0.3, 0.4);
    d.masks = vec![Mask {
        id: 1,
        on_photo: false,
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Object { hint: vec![p], exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 },
        }],
        ..Default::default()
    }];
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    s.active_mask = Some(1);
    // (no model: the command fails at the model, after the mask went onto the photo)
    s.segmenter.dir = Some(std::env::temp_dir().join("lightcraft-no-model-mask-geometry"));
    let _ = s.execute("mask.objectPoint", &json!({"x": 0.6, "y": 0.5}));
    let now = active_dev(&s);
    assert!(now.masks[0].on_photo);
    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &d, false, None);
    let MaskShape::Object { hint, .. } = &now.masks[0].components[0].shape else { panic!() };
    let want = frame.for_mask(true).norm_to_mask(p);
    assert!((hint[0].x - want.x).abs() < 1e-9 && (hint[0].y - want.y).abs() < 1e-9, "{hint:?} vs {want:?}");
}

/// An old mask the photo keeps, when an edit both brings in a mask and changes the geometry (a
/// preset), goes onto the photo from the photo's settings before the edit, where it rendered; the
/// mask brought in, from the settings it came with (review of #3550).
#[test]
fn a_kept_old_mask_attaches_under_the_settings_before_an_edit_that_adds_one() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    let p = Point::new(0.3, 0.4);
    let mut kept = radial_at(p);
    kept.on_photo = false;
    d.masks = vec![kept];
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    // the preset: another Transform and a new old mask
    let mut incoming = d.clone();
    incoming.geometry.vertical = -20.0;
    incoming.geometry.rotate = 0.0;
    let q = Point::new(0.6, 0.6);
    let mut added = radial_at(q);
    added.id = 2;
    added.on_photo = false;
    incoming.masks.push(added);
    s.set_develop(id, incoming.clone(), "Preset").unwrap();
    let now = active_dev(&s);
    assert!(now.masks.iter().all(|m| m.on_photo));
    let photo = s.catalog.photo(id).unwrap();
    let frame = |d: &DevelopSettings| lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, d, false, None);
    let at = |m: &Mask| match &m.components[0].shape {
        MaskShape::Radial { center, .. } => *center,
        other => panic!("{other:?}"),
    };
    let back = frame(&d).for_mask(true).mask_to_norm(at(&now.masks[0]));
    assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "the kept mask, from the frame it was drawn on: {back:?}");
    let back = frame(&incoming).for_mask(true).mask_to_norm(at(&now.masks[1]));
    assert!((back.x - q.x).abs() < 1e-6 && (back.y - q.y).abs() < 1e-6, "the added mask, from its own: {back:?}");
}

/// A sync or paste of the Crop group without the Masks group turns the photo: its masks turn with
/// it, as Rotate does (review of #3550).
#[test]
fn masks_turn_with_an_orientation_a_sync_brings() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let p = Point::new(0.2, 0.3);
    d.masks = vec![radial_at(p)];
    s.set_develop(id, d.clone(), "Mask").unwrap();
    let mut synced = d.clone();
    synced.orientation = d.orientation.rotated(true);
    s.set_develop(id, synced, "Sync Settings").unwrap();
    let (c, a) = centre(&active_dev(&s));
    assert!((c.x - 0.7).abs() < 1e-9 && (c.y - 0.2).abs() < 1e-9 && a == 110.0, "{c:?} {a}");
    // Rotate itself still turns them once
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let (c, a) = centre(&active_dev(&s));
    assert!((c.x - p.x).abs() < 1e-9 && (c.y - p.y).abs() < 1e-9 && a == 20.0, "{c:?} {a}");
}

/// The change between two orientations is the turn Rotate makes, and none between equal ones.
#[test]
fn the_change_between_orientations_is_the_turn_made() {
    use lightcraft_geom::Orientation;
    for k in 0..8u8 {
        let o = Orientation::from_parts(k >= 4, k % 4);
        assert_eq!(crate::orientation_change(o, o), None);
        for cw in [true, false] {
            assert_eq!(crate::orientation_change(o, o.rotated(cw)), Some(Orientation::Normal.rotated(cw)), "{o:?} {cw}");
        }
    }
}

/// An old Object mask with a Transform active, and a click.
fn old_object_mask() -> (Session, lightcraft_catalog::PhotoId, DevelopSettings, Point) {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    let p = Point::new(0.3, 0.4);
    d.masks = vec![Mask {
        id: 1,
        on_photo: false,
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Object { hint: vec![p], exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 },
        }],
        ..Default::default()
    }];
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    s.active_mask = Some(1);
    (s, id, d, p)
}

/// A click on an old Object mask that lands off the photo (the corrected frame's blank space) is
/// refused, not moved onto the photo's edge, and leaves the mask as it was (review of #3550).
#[test]
fn a_click_off_the_photo_on_an_old_object_mask_is_refused() {
    let (mut s, id, d, _) = old_object_mask();
    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &d, false, None);
    let f = frame.for_mask(true);
    let off = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.0), (0.5, 1.0)]
        .map(|(x, y)| Point::new(x, y))
        .into_iter()
        .find(|p| {
            let n = f.norm_to_mask(*p);
            !(n.x.is_finite() && n.y.is_finite()) || n.x < -0.01 || n.x > 1.01 || n.y < -0.01 || n.y > 1.01
        })
        .expect("a corner of the transformed frame is off the photo");
    let e = s.execute("mask.objectPoint", &json!({"x": off.x, "y": off.y})).unwrap_err().to_string();
    assert!(e.contains("outside the photo"), "{e}");
    assert_eq!(active_dev(&s).masks, d.masks, "nothing changed");
}

/// The click on its way to the model is in the mask's coordinates with the stored ones (with a
/// model folder that looks installed; skipped where the build has no model support).
#[test]
fn a_pending_click_on_an_old_object_mask_is_in_the_masks_coordinates() {
    if !crate::segment::Segmenter::AVAILABLE {
        lightcraft_testkit::skip!(Model, "built without the segmentation model");
        return;
    }
    let (mut s, id, d, p) = old_object_mask();
    s.segmenter.background = true;
    s.segmenter.dir = Some(super::segment::damaged_model("mask-geometry-pending"));
    let r = s.execute("mask.objectPoint", &json!({"x": 0.6, "y": 0.5})).unwrap();
    assert_eq!(r["pending"], true);
    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &d, false, None);
    let f = frame.for_mask(true);
    let pending = s.segmenter.pending_clicks().expect("the click is pending").clone();
    assert_eq!(pending.hint.len(), 2);
    for (got, want) in pending.hint.iter().zip([f.norm_to_mask(p), f.norm_to_mask(Point::new(0.6, 0.5))]) {
        assert!((got.x - want.x).abs() < 1e-9 && (got.y - want.y).abs() < 1e-9, "{got:?} vs {want:?}");
    }
}

#[test]
fn components_modify_the_visible_side_of_a_duplicated_inverted_mask() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let mut s = Session::with_demo();
    let frame = Frame::new(20, 20, &Default::default(), true);
    let alpha = |s: &Session| {
        let settings = s.develop_of(s.active().unwrap()).unwrap();
        let mask = settings.masks.last().unwrap();
        evaluate_one(mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data
    };
    s.execute("mask.add", &json!({"kind":"linear","start":[0,0],"end":[1,0]})).unwrap();
    let original = alpha(&s);
    s.execute("mask.duplicate", &json!({"invert":true})).unwrap();
    let inverse = alpha(&s);
    for op in ["add", "subtract", "intersect"] {
        s.execute("mask.addComponent", &json!({"kind":"linear","start":[0,0],"end":[1,0],"op":op})).unwrap();
        for ((a, c), actual) in inverse.iter().zip(&original).zip(alpha(&s)) {
            let expected = match op {
                "add" => a.max(*c),
                "subtract" => a * (1.0 - c),
                _ => a * c,
            };
            assert!((actual - expected).abs() < 1e-6, "{op}: {a} with {c} gave {actual}, expected {expected}");
        }
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(alpha(&s), inverse);
    }
}

#[test]
fn inverted_groups_survive_component_edits_and_reload() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind":"linear"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind":"radial","op":"subtract"})).unwrap();
    s.execute("mask.invert", &json!({})).unwrap();
    let before = active_dev(&s).masks.remove(0);
    s.execute("mask.addComponent", &json!({"kind":"brush","op":"add"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points":[[0.5,0.5]]})).unwrap();
    s.execute("mask.component", &json!({"component":0,"action":"duplicate"})).unwrap();
    let settings = active_dev(&s);
    let saved = serde_json::to_vec(&settings.masks[0]).unwrap();
    let mut mask: Mask = serde_json::from_slice(&saved).unwrap();
    assert_eq!(mask, settings.masks[0]);
    mask.remove_component(1);
    mask.remove_component(2);
    assert_eq!(mask, before);
    // Removing a shape between two complements cancels both: nothing is complemented there, but the two Inverts stay
    // recorded before the shape after them (they matter once the shapes before them are deleted too).
    s.execute("mask.invert", &json!({})).unwrap();
    s.execute("mask.addComponent", &json!({"kind":"linear"})).unwrap();
    s.execute("mask.component", &json!({"component":3,"action":"delete"})).unwrap();
    let mask = active_dev(&s).masks.remove(0);
    assert!(mask.selection_inversions().is_empty() && !mask.invert, "{mask:?}");
    assert_eq!(mask.inverted_prefixes, [3, 3].into());
}

#[test]
fn inverted_radial_component_matches_an_explicit_component_inversion() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    for op in ["add", "subtract", "intersect"] {
        let render = |direct: bool| {
            let mut s = Session::with_demo();
            s.execute("mask.add", &json!({"kind":"linear"})).unwrap();
            s.execute("mask.invert", &json!({})).unwrap();
            s.execute("mask.addComponent", &json!({"kind":"radial","op":op,"invert":direct})).unwrap();
            if !direct {
                s.execute("mask.component", &json!({"component":1,"action":"invert"})).unwrap();
            }
            let mask = &active_dev(&s).masks[0];
            evaluate_one(mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data
        };
        assert!(render(true) == render(false), "{op} inverted the radial twice");
    }
}

#[test]
fn lens_blur_follows_photo_rotation_and_keeps_pasted_geometry() {
    use lightcraft_develop::{BrushStroke, FocusArea};
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let p = Point::new(0.2, 0.3);
    d.lens_blur.area = Some(FocusArea { center: p, rx: 0.3, ry: 0.1 });
    d.lens_blur.focus_strokes = vec![BrushStroke { points: vec![p], ..Default::default() }];
    d.lens_blur.blur_strokes = d.lens_blur.focus_strokes.clone();
    s.set_develop(id, d, "Lens Blur").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let d = active_dev(&s);
    let area = d.lens_blur.area.unwrap();
    let near = |a: Point, b: Point| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9;
    assert!(near(area.center, Point::new(0.7, 0.2)) && area.rx == 0.1 && area.ry == 0.3);
    assert!(near(d.lens_blur.focus_strokes[0].points[0], area.center));
    assert!(near(d.lens_blur.blur_strokes[0].points[0], area.center));
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let d = active_dev(&s);
    let area = d.lens_blur.area.unwrap();
    assert!(near(area.center, p) && area.rx == 0.3 && area.ry == 0.1);
    assert!(near(d.lens_blur.focus_strokes[0].points[0], p));
    assert!(near(d.lens_blur.blur_strokes[0].points[0], p));

    let mut orientation_edit = d.clone();
    orientation_edit.orientation = orientation_edit.orientation.rotated(true);
    s.set_develop(id, orientation_edit, "Sync orientation").unwrap();
    let turned = active_dev(&s);
    assert!(near(turned.lens_blur.area.unwrap().center, Point::new(0.7, 0.2)));
    assert!(near(turned.lens_blur.focus_strokes[0].points[0], Point::new(0.7, 0.2)));
    assert!(near(turned.lens_blur.blur_strokes[0].points[0], Point::new(0.7, 0.2)));

    let mut pasted = turned;
    pasted.orientation = pasted.orientation.rotated(true);
    let q = Point::new(0.4, 0.6);
    pasted.lens_blur.area.as_mut().unwrap().center = q;
    pasted.lens_blur.focus_strokes[0].points[0] = q;
    pasted.lens_blur.blur_strokes[0].points[0] = q;
    s.set_develop(id, pasted, "Paste").unwrap();
    let d = active_dev(&s);
    assert!(near(d.lens_blur.area.unwrap().center, q));
    assert!(near(d.lens_blur.focus_strokes[0].points[0], q));
    assert!(near(d.lens_blur.blur_strokes[0].points[0], q));
}

/// Lens Blur geometry on the photo with `area` and one stroke of each kind at `p`.
fn with_lens_blur_at(d: &mut DevelopSettings, p: Point) {
    use lightcraft_develop::{BrushStroke, FocusArea};
    d.lens_blur.area = Some(FocusArea { center: p, rx: 0.3, ry: 0.1 });
    d.lens_blur.focus_strokes = vec![BrushStroke { points: vec![p], ..Default::default() }];
    d.lens_blur.blur_strokes = d.lens_blur.focus_strokes.clone();
}

fn lens_blur_is_at(d: &DevelopSettings, p: Point, swapped_radii: bool) -> bool {
    let near = |a: Point| (a.x - p.x).abs() < 1e-9 && (a.y - p.y).abs() < 1e-9;
    let area = d.lens_blur.area.unwrap();
    let radii = if swapped_radii { (0.1, 0.3) } else { (0.3, 0.1) };
    near(area.center) && (area.rx, area.ry) == radii && near(d.lens_blur.focus_strokes[0].points[0]) && near(d.lens_blur.blur_strokes[0].points[0])
}

/// Two photos with the same Lens Blur area and strokes at (0.2, 0.3); the first is active.
fn two_photos_with_lens_blur() -> (Session, lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId) {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    for id in [a, b] {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        with_lens_blur_at(&mut d, Point::new(0.2, 0.3));
        s.set_develop(id, d, "Lens Blur").unwrap();
    }
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    (s, a, b)
}

/// An Auto Sync edit that turns the photo and names only another Lens Blur field (the delta holds
/// just the changed leaves) still turns the other photos' own area and strokes with them.
#[test]
fn auto_sync_turns_lens_blur_geometry_when_the_edit_names_another_lens_blur_field() {
    let (mut s, a, b) = two_photos_with_lens_blur();
    s.auto_sync = true;
    let rotated = serde_json::to_value(lightcraft_geom::Orientation::Normal.rotated(true)).unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": rotated, "lens_blur": {"amount": 77.0}}})).unwrap();
    for id in [a, b] {
        let d = (*s.develop_of(id).unwrap()).clone();
        assert_eq!(d.lens_blur.amount, 77.0);
        assert_ne!(d.orientation, lightcraft_geom::Orientation::Normal);
        assert!(lens_blur_is_at(&d, Point::new(0.7, 0.2), true), "{:?}", d.lens_blur);
    }
}

/// A preset that names the orientation and only some Lens Blur fields turns the photo's own area
/// and strokes with it.
#[test]
fn a_preset_naming_other_lens_blur_fields_turns_the_photos_lens_blur_geometry() {
    let (mut s, a, _) = two_photos_with_lens_blur();
    let rotated = serde_json::to_value(lightcraft_geom::Orientation::Normal.rotated(true)).unwrap();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.rotate-blur".into(),
        name: "Rotate blur".into(),
        group: "User".into(),
        settings: json!({"orientation": rotated, "lens_blur": {"enabled": true, "amount": 40.0}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.rotate-blur", "ids": [a.0]})).unwrap();
    let d = (*s.develop_of(a).unwrap()).clone();
    assert!(d.lens_blur.enabled && d.lens_blur.amount == 40.0);
    assert!(lens_blur_is_at(&d, Point::new(0.7, 0.2), true), "{:?}", d.lens_blur);
}

/// Pasted Lens Blur geometry stays as copied, also when it equals the target's own while the
/// orientation changes.
#[test]
fn pasting_lens_blur_geometry_equal_to_the_targets_keeps_it_as_supplied() {
    let (mut s, a, b) = two_photos_with_lens_blur();
    let p = Point::new(0.2, 0.3);
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.orientation = d.orientation.rotated(true);
    s.set_develop(a, d, "Rotate").unwrap();
    // the source's geometry turned with it; put it back at the copied place
    let mut d = (*s.develop_of(a).unwrap()).clone();
    with_lens_blur_at(&mut d, p);
    s.set_develop(a, d, "Lens Blur").unwrap();
    s.execute("develop.copy", &json!({"groups": ["crop", "lensBlur"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    let d = (*s.develop_of(b).unwrap()).clone();
    assert_eq!(d.orientation, s.develop_of(a).unwrap().orientation);
    assert!(lens_blur_is_at(&d, p, false), "{:?}", d.lens_blur);
}

/// A Wide or Tall focus shape that was never moved (no area) turns with the photo by becoming the
/// other one; a Round or Auto shape is the same either way, and a shape that came with a paste
/// stays as supplied.
#[test]
fn an_unmoved_lens_blur_shape_follows_a_quarter_turn_and_a_pasted_shape_stays() {
    use lightcraft_develop::FocusShape;
    let (mut s, a, b) = two_photos_with_lens_blur();
    let shape_of = |s: &Session, id| s.develop_of(id).unwrap().lens_blur.shape;
    for (before, after) in [(FocusShape::Wide, FocusShape::Tall), (FocusShape::Tall, FocusShape::Wide), (FocusShape::Round, FocusShape::Round)] {
        let mut d = (*s.develop_of(a).unwrap()).clone();
        d.lens_blur.area = None;
        d.lens_blur.shape = before;
        s.set_develop(a, d, "Lens Blur").unwrap();
        s.execute("photo.rotateRight", &json!({"ids": [a.0]})).unwrap();
        assert_eq!(shape_of(&s, a), after);
        s.execute("photo.rotateLeft", &json!({"ids": [a.0]})).unwrap();
        assert_eq!(shape_of(&s, a), before);
    }
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.lens_blur.shape = FocusShape::Auto;
    s.set_develop(a, d, "Lens Blur").unwrap();
    s.execute("photo.rotateRight", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(shape_of(&s, a), FocusShape::Auto);

    // a Wide shape pasted with the Crop group onto a photo that is Wide too stays Wide
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.lens_blur.area = None;
    d.lens_blur.shape = FocusShape::Wide;
    s.set_develop(a, d, "Lens Blur").unwrap();
    let mut d = (*s.develop_of(b).unwrap()).clone();
    d.lens_blur.area = None;
    d.lens_blur.shape = FocusShape::Wide;
    s.set_develop(b, d, "Lens Blur").unwrap();
    s.execute("develop.copy", &json!({"groups": ["crop", "lensBlur"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    let (da, db) = (s.develop_of(a).unwrap(), s.develop_of(b).unwrap());
    assert_eq!(db.orientation, da.orientation);
    assert_eq!(db.lens_blur.shape, FocusShape::Wide);
}

/// A mask, a spot and a red eye at `p` on the photo, in place of its own.
fn with_corrections_at(d: &mut DevelopSettings, p: Point) {
    d.masks = vec![radial_at(p)];
    d.spots = vec![Spot { points: vec![p], ..Default::default() }];
    d.red_eye = vec![RedEye { center: p, rx: 0.03, ry: 0.01, ..Default::default() }];
}

fn corrections_are_at(d: &DevelopSettings, p: Point) -> bool {
    let near = |a: Point| (a.x - p.x).abs() < 1e-9 && (a.y - p.y).abs() < 1e-9;
    near(centre(d).0) && near(d.spots[0].points[0]) && near(d.red_eye[0].center)
}

/// Where the corrections of the tests below are, and where a quarter turn to the right takes them.
const PLACE: Point = Point { x: 0.2, y: 0.3 };
const TURNED: Point = Point { x: 0.7, y: 0.2 };

/// Two photos with the same corrections at [`PLACE`], the first (active) one turned to the right.
fn a_turned_photo_and_one_with_the_same_corrections() -> (Session, lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId) {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    for id in [a, b] {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        with_corrections_at(&mut d, PLACE);
        s.set_develop(id, d, "Corrections").unwrap();
    }
    (s, a, b)
}

#[test]
fn pasted_corrections_equal_to_the_photos_own_stay_as_copied_and_uncopied_ones_turn() {
    for (groups, place) in [(json!(["crop", "masks", "spots", "redEye"]), PLACE), (json!(["crop"]), TURNED)] {
        let (mut s, a, b) = a_turned_photo_and_one_with_the_same_corrections();
        s.execute("develop.copy", &json!({"groups": groups})).unwrap();
        s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
        let d = s.develop_of(b).unwrap();
        assert_eq!(d.orientation, s.develop_of(a).unwrap().orientation);
        assert!(corrections_are_at(&d, place), "{groups}: {:?} {:?} {:?}", d.masks, d.spots, d.red_eye);
    }
}

#[test]
fn a_restored_version_and_a_read_sidecar_keep_corrections_equal_to_the_photos_own() {
    let (mut s, a, b) = a_turned_photo_and_one_with_the_same_corrections();
    let saved = s.develop_of(a).unwrap();
    s.execute("version.create", &json!({})).unwrap();
    let upright = s.develop_of(b).unwrap();
    s.set_develop(a, DevelopSettings { orientation: upright.orientation, ..Default::default() }, "Start again").unwrap();
    let mut d = active_dev(&s);
    with_corrections_at(&mut d, PLACE);
    s.set_develop(a, d, "Corrections").unwrap();
    s.execute("version.restore", &json!({"index": 0})).unwrap();
    assert_eq!(active_dev(&s).orientation, saved.orientation);
    assert!(corrections_are_at(&active_dev(&s), PLACE), "{:?}", active_dev(&s).masks);

    let sidecar = crate::sidecar::SidecarData { develop: Some(crate::sidecar::DevelopPatch::Full(Box::new((*saved).clone()))), ..Default::default() };
    let op = s.sidecar_op(b, sidecar).unwrap();
    s.commit("Read", op).unwrap();
    let d = s.develop_of(b).unwrap();
    assert_eq!(d.orientation, saved.orientation);
    assert!(corrections_are_at(&d, PLACE), "{:?}", d.masks);
}

/// A preset's masks join the photo's own, and below half strength it leaves the photo's spots alone:
/// those the photo keeps turn with it.
#[test]
fn a_preset_that_turns_the_photo_turns_the_corrections_the_photo_keeps() {
    let (mut s, a, b) = a_turned_photo_and_one_with_the_same_corrections();
    let mut supplied = (*s.develop_of(a).unwrap()).clone();
    supplied.masks[0].name = "Preset's".into();
    let settings = json!({"orientation": supplied.orientation, "masks": supplied.masks, "spots": supplied.spots});
    s.presets.push(lightcraft_develop::Preset {
        id: "user.turn".into(),
        name: "Turn".into(),
        group: "User".into(),
        settings,
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.turn", "ids": [b.0]})).unwrap();
    let mut d = (*s.develop_of(b).unwrap()).clone();
    assert_eq!((d.orientation, d.spots.clone()), (supplied.orientation, supplied.spots));
    assert_eq!(d.masks.pop().map(|m| m.components), Some(supplied.masks[0].components.clone()), "the preset's mask is as supplied");
    d.spots = vec![Spot { points: vec![d.red_eye[0].center], ..Default::default() }];
    assert!(corrections_are_at(&d, TURNED), "{:?} {:?}", d.masks, d.red_eye);

    // at 30 % the photo goes back to the orientation it was imported with and keeps its own spots
    let mut photo = (**s.catalog.photo(a).unwrap()).clone();
    photo.import_look = Some(std::sync::Arc::new(DevelopSettings { orientation: supplied.orientation.rotated(false), ..Default::default() }));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: a }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("preset.apply", &json!({"id": "user.turn", "ids": [a.0], "amount": 30})).unwrap();
    let d = s.develop_of(a).unwrap();
    assert_eq!(d.orientation, supplied.orientation.rotated(false));
    let spot = d.spots[0].points[0];
    assert!((spot.x - 0.3).abs() < 1e-9 && (spot.y - 0.8).abs() < 1e-9, "{spot:?}");
}

/// A preset's spots and red eyes replace the photo's from half amount up, its masks never do; its Lens Blur shape and
/// strokes come with its orientation at every amount (below half, from the import state). So does its Lens Blur area,
/// except below half amount when it brings an area and the import state has none: the photo's own stays then.
#[test]
fn a_preset_supplies_what_replaces_the_photos_own_from_half_amount_up() {
    let preset = |area: serde_json::Value| lightcraft_develop::Preset {
        id: "user.all".into(),
        name: "All".into(),
        group: "User".into(),
        settings: json!({"masks": [], "spots": [], "red_eye": [], "lens_blur": {"area": area, "shape": "wide", "focus_strokes": [], "blur_strokes": []}}),
        favorite: false,
        builtin: false,
    };
    let (clears, brings) = (preset(json!(null)), preset(json!({"center": {"x": 0.5, "y": 0.5}, "rx": 0.3, "ry": 0.1})));
    let flags = |p: &lightcraft_develop::Preset, amount: f64, import_has_area: bool| {
        let s = crate::Supplied::of_preset(p, amount, || import_has_area);
        [s.masks, s.spots, s.red_eye, s.area, s.shape, s.focus_strokes, s.blur_strokes]
    };
    for amount in [0.0, 0.3, 0.49, f64::NAN] {
        assert_eq!(flags(&clears, amount, false), [false, false, false, true, true, true, true], "{amount}");
        assert_eq!(flags(&brings, amount, true), [false, false, false, true, true, true, true], "{amount}");
        assert_eq!(flags(&brings, amount, false), [false, false, false, false, true, true, true], "{amount}");
    }
    for amount in [0.5, 1.0, 1.5] {
        for import_has_area in [false, true] {
            for p in [&clears, &brings] {
                assert_eq!(flags(p, amount, import_has_area), [false, true, true, true, true, true, true], "{amount}");
            }
        }
    }
}

/// Below half amount a preset that names the orientation and clears the Lens Blur area takes both from the photo's
/// import state: an area the photo has again after a turn is not turned a second time.
#[test]
fn a_preset_below_half_amount_takes_the_import_states_lens_blur_area_as_it_is() {
    let (mut s, a, _) = two_photos_with_lens_blur();
    let turned = serde_json::to_value(lightcraft_geom::Orientation::Normal.rotated(true)).unwrap();
    let mut photo = (**s.catalog.photo(a).unwrap()).clone();
    let mut import = (*photo.develop).clone();
    import.orientation = lightcraft_geom::Orientation::Normal;
    photo.develop = std::sync::Arc::new(DevelopSettings { orientation: lightcraft_geom::Orientation::Normal.rotated(true), ..import.clone() });
    photo.import_look = Some(std::sync::Arc::new(import.clone()));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: a }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.clear-area".into(),
        name: "Clear area".into(),
        group: "User".into(),
        settings: json!({"orientation": turned, "lens_blur": {"area": null}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.clear-area", "ids": [a.0], "amount": 30})).unwrap();
    let d = s.develop_of(a).unwrap();
    assert_eq!(d.orientation, import.orientation);
    assert_eq!(d.lens_blur.area, import.lens_blur.area);
}

/// Below half amount a preset that names the orientation and the Lens Blur shape takes both from the photo's import
/// state: a Wide shape the photo has again after a turn is not turned a second time.
#[test]
fn a_preset_below_half_amount_takes_the_import_states_lens_blur_shape_as_it_is() {
    use lightcraft_develop::FocusShape;
    let (mut s, a, _) = a_turned_photo_and_one_with_the_same_corrections();
    let turned = (*s.develop_of(a).unwrap()).clone();
    let mut import = DevelopSettings { orientation: turned.orientation.rotated(false), ..Default::default() };
    import.lens_blur.shape = FocusShape::Wide;
    let mut photo = (**s.catalog.photo(a).unwrap()).clone();
    photo.develop = std::sync::Arc::new(DevelopSettings { orientation: turned.orientation, ..import.clone() });
    photo.import_look = Some(std::sync::Arc::new(import.clone()));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: a }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.shape".into(),
        name: "Shape".into(),
        group: "User".into(),
        settings: json!({"orientation": turned.orientation, "lens_blur": {"shape": "tall"}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.shape", "ids": [a.0], "amount": 30})).unwrap();
    let d = s.develop_of(a).unwrap();
    assert_eq!((d.orientation, d.lens_blur.shape), (import.orientation, FocusShape::Wide));
}

/// Auto Sync sends the active photo's masks as they were before they turned with it: one edit that
/// turns the photo and adds a mask leaves the synced photos with the same masks.
#[test]
fn auto_sync_turns_a_mask_both_photos_have_when_the_edit_also_adds_one() {
    let (mut s, a, b) = a_turned_photo_and_one_with_the_same_corrections();
    let turned = s.develop_of(a).unwrap().orientation.rotated(true);
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.auto_sync = true;
    let mut added = radial_at(Point::new(0.6, 0.6));
    added.id = 2;
    s.execute("develop.merge", &json!({"settings": {"orientation": turned, "masks": [radial_at(PLACE), added]}})).unwrap();
    let (first, second) = (s.develop_of(a).unwrap(), s.develop_of(b).unwrap());
    assert_eq!(second.masks.len(), 2);
    assert_eq!((first.orientation, second.orientation), (turned, turned));
    assert_ne!(centre(&second).0, PLACE, "the mask the photo had turned with it");
}

/// Copy Before to After keeps the photo's own orientation (the before side always uses the current crop and
/// orientation): with Auto Sync on, both photos keep theirs and the masks it carries to the other photos stay where
/// they were made.
#[test]
fn copy_before_to_after_leaves_the_masks_it_syncs_where_they_were_made() {
    let (mut s, a, b) = a_turned_photo_and_one_with_the_same_corrections();
    s.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();
    let mut d = (*s.develop_of(b).unwrap()).clone();
    let mut added = radial_at(Point::new(0.6, 0.6));
    added.id = 2;
    d.masks.push(added);
    s.set_develop(a, DevelopSettings { orientation: d.orientation, ..Default::default() }, "Start again").unwrap();
    s.set_develop(a, d, "Corrections").unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.auto_sync = true;
    let own = [a, b].map(|id| s.develop_of(id).unwrap().orientation);
    s.execute("beforeAfter.copyBeforeToAfter", &json!({})).unwrap();
    for (id, orientation) in [a, b].into_iter().zip(own) {
        let d = s.develop_of(id).unwrap();
        assert_eq!((d.orientation, d.masks.len()), (orientation, 1));
        assert_eq!(centre(&d).0, PLACE, "photo {}", id.0);
    }
}

/// Reset puts back the settings the photo was imported with, corrections and Lens Blur geometry as they were then, also
/// when the photo has the same ones in another orientation.
#[test]
fn reset_brings_back_the_imported_corrections_as_they_were() {
    let (mut s, a, _) = a_turned_photo_and_one_with_the_same_corrections();
    let turned = (*s.develop_of(a).unwrap()).clone();
    let mut import = DevelopSettings { orientation: turned.orientation.rotated(false), ..turned.clone() };
    import.lens_blur.shape = lightcraft_develop::FocusShape::Wide;
    let mut photo = (**s.catalog.photo(a).unwrap()).clone();
    photo.develop = std::sync::Arc::new(DevelopSettings { orientation: turned.orientation, ..import.clone() });
    photo.import_look = Some(std::sync::Arc::new(import.clone()));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: a }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("develop.reset", &json!({"ids": [a.0]})).unwrap();
    let d = s.develop_of(a).unwrap();
    assert_eq!((d.orientation, d.lens_blur.shape), (import.orientation, import.lens_blur.shape));
    assert!(corrections_are_at(&d, PLACE), "{:?} {:?} {:?}", d.masks, d.spots, d.red_eye);
}

/// Painting after an inversion boundary adds to the visible selection: a brush that sits before the boundary
/// is complemented, so strokes added to it would shrink what is selected while Invert shows off (#5582).
#[test]
fn painting_after_an_inversion_boundary_never_shrinks_the_selection() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    let alpha = |s: &Session| {
        let mask = active_dev(s).masks.remove(0);
        evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data
    };
    let stroke = |at: [f64; 2]| json!({"points": [at], "size": 0.15, "feather": 0});
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &stroke([0.2, 0.2])).unwrap();
    s.execute("mask.invert", &json!({})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "linear", "start": [0.0, 0.0], "end": [0.0, 0.1]})).unwrap();
    let mask = active_dev(&s).masks.remove(0);
    assert!(!mask.invert && mask.inverted_prefixes.complements(1), "the inversion is now a boundary: {mask:?}");
    // the first stroke's spot, unselected after Invert, and a spot already selected
    for (at, px) in [([0.2, 0.2], 4 * 20 + 4), ([0.8, 0.8], 16 * 20 + 16)] {
        let before = alpha(&s);
        let r = s.execute("mask.brushStroke", &json!({"points": [at], "size": 0.15, "feather": 0, "connect": true})).unwrap();
        assert_eq!(r["connected"], json!(true), "⇧-click still starts where the last stroke ended");
        let after = alpha(&s);
        for (i, (b, a)) in before.iter().zip(&after).enumerate() {
            assert!(*a >= *b - 1e-6, "painting at {at:?} shrank pixel {i}: {b} → {a}");
        }
        assert!(after[px] > 0.99, "the painted spot {at:?} is selected: {}", after[px]);
        let mask = active_dev(&s).masks.remove(0);
        assert!(!mask.invert, "Invert still shows off");
        let brushes: Vec<usize> =
            mask.components.iter().enumerate().filter(|(_, c)| matches!(c.shape, MaskShape::Brush { .. })).map(|(i, _)| i).collect();
        assert_eq!(brushes, [0, 2], "one Add brush after the boundary takes the new strokes");
        assert_eq!(mask.components[2].op, MaskOp::Add);
    }
    // a stroke sent again while it is painted replaces itself in that brush, not in the one before the boundary
    let first = json!({"points": [[0.5, 0.8]], "size": 0.15});
    s.execute("mask.brushStroke", &first).unwrap();
    let grown = json!({"points": [[0.5, 0.8], [0.6, 0.8]], "size": 0.15, "continue": true});
    s.execute("mask.brushStroke", &grown).unwrap();
    let mask = active_dev(&s).masks.remove(0);
    let strokes = |k: usize| match &mask.components[k].shape {
        MaskShape::Brush { strokes } => strokes.clone(),
        other => panic!("component {k} is {other:?}"),
    };
    assert_eq!(strokes(0).len(), 1, "the brush before the boundary is untouched");
    assert_eq!(strokes(2).last().map(|l| l.points.len()), Some(2));
}

/// A whole-mask Invert over a brush is an inversion boundary for painting too: the next stroke
/// starts a new Add brush past it and grows the visible selection, and the same stroke sent again,
/// a ⇧-click and later strokes keep going into that brush (#5582).
#[test]
fn painting_after_a_whole_mask_invert_grows_the_selection() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    let alpha = |s: &Session| {
        let mask = active_dev(s).masks.remove(0);
        evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data
    };
    let never_shrinks = |before: &[f32], after: &[f32], what: &str| {
        for (i, (b, a)) in before.iter().zip(after).enumerate() {
            assert!(*a >= *b - 1e-6, "{what} shrank pixel {i}: {b} → {a}");
        }
    };
    let brushes = |s: &Session| -> Vec<usize> {
        let mask = active_dev(s).masks.remove(0);
        mask.components.iter().enumerate().filter(|(_, c)| matches!(c.shape, MaskShape::Brush { .. })).map(|(i, _)| i).collect()
    };
    let (painted, unpainted, later) = (4 * 20 + 4, 4 * 20 + 16, 16 * 20 + 16);
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
    s.execute("mask.invert", &json!({})).unwrap();
    let before = alpha(&s);
    assert!(before[painted] < 0.01 && before[unpainted] > 0.99, "{} {}", before[painted], before[unpainted]);

    // a stroke on the first brush's spot, sent while painted and again as it grows
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
    let mask = active_dev(&s).masks.remove(0);
    assert!(!mask.invert && mask.inverted_prefixes.complements(1), "the inversion is now a boundary: {mask:?}");
    assert_eq!(brushes(&s), [0, 1], "a new brush past the inversion takes the stroke");
    assert_eq!(mask.components[1].op, MaskOp::Add);
    let after = alpha(&s);
    never_shrinks(&before, &after, "the first stroke");
    assert!(after[painted] > 0.99, "the painted spot is selected: {}", after[painted]);
    assert!(after[unpainted] > 0.99, "an unpainted spot stays selected: {}", after[unpainted]);
    let grown = json!({"points": [[0.2, 0.2], [0.2, 0.3]], "size": 0.15, "feather": 0, "continue": true});
    s.execute("mask.brushStroke", &grown).unwrap();
    assert_eq!(brushes(&s), [0, 1]);
    let mask = active_dev(&s).masks.remove(0);
    let strokes = |k: usize| match &mask.components[k].shape {
        MaskShape::Brush { strokes } => strokes.clone(),
        other => panic!("component {k} is {other:?}"),
    };
    assert_eq!(strokes(0).len(), 1, "the brush under the inversion is untouched");
    assert_eq!(strokes(1).len(), 1, "the stroke sent again replaced itself");
    assert_eq!(strokes(1)[0].points.len(), 2);

    // a later ⇧-click stroke continues the new brush and still only adds
    let before = alpha(&s);
    let r = s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.15, "feather": 0, "connect": true})).unwrap();
    assert_eq!(r["connected"], json!(true));
    assert_eq!(brushes(&s), [0, 1], "later strokes go into the same new brush");
    let after = alpha(&s);
    never_shrinks(&before, &after, "the later stroke");
    assert!(after[later] > 0.99 && after[painted] > 0.99);
    assert!(!active_dev(&s).masks[0].invert, "Invert shows off");
}

/// An erase stroke takes from the visible selection. Right after a whole-mask Invert (or Duplicate and Invert)
/// every brush is under the inversion, so there is no brush to erase from: the stroke starts a new Subtract brush
/// past it, painted with the stroke, and the spot becomes unselected while nothing else changes. A later erase goes
/// into that brush and takes more; a paint stroke does not (it would take too): see
/// `painting_after_an_erase_past_an_inversion_*`. Before, the erase went into a new, empty Add brush: it took
/// nothing, yet turned the inversion into a boundary and added a component (#5582).
#[test]
fn erasing_after_a_whole_mask_invert_takes_from_the_selection() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    let alpha = |s: &Session, k: usize| {
        let mask = active_dev(s).masks.remove(k);
        evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data
    };
    let near = |x: usize, y: usize, at: (usize, usize)| x.abs_diff(at.0) <= 3 && y.abs_diff(at.1) <= 3;
    let (painted, erased) = ((4usize, 4usize), (16usize, 16usize));
    let at = |(x, y): (usize, usize)| y * 20 + x;
    for duplicate in [false, true] {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
        // Invert, or Duplicate and Invert: the copy (mask 1) is the inverted one, selected
        let k = if duplicate {
            s.execute("mask.duplicate", &json!({"invert": true})).unwrap();
            1
        } else {
            s.execute("mask.invert", &json!({})).unwrap();
            0
        };
        let before = alpha(&s, k);
        assert!(before[at(painted)] < 0.01 && before[at(erased)] > 0.99);

        s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
        let after = alpha(&s, k);
        assert!(after[at(erased)] < 0.01, "duplicate {duplicate}: the erased spot is unselected: {}", after[at(erased)]);
        for (i, (b, a)) in before.iter().zip(&after).enumerate() {
            let (x, y) = (i % 20, i / 20);
            if !near(x, y, erased) {
                assert!((a - b).abs() < 1e-6, "duplicate {duplicate}: pixel ({x}, {y}) changed: {b} → {a}");
            }
            assert!(*a <= *b + 1e-6, "duplicate {duplicate}: an erase never grows the selection: ({x}, {y}) {b} → {a}");
        }
        let mask = active_dev(&s).masks.remove(k);
        assert!(!mask.invert && mask.inverted_prefixes.complements(1), "duplicate {duplicate}: the inversion is now a boundary: {mask:?}");
        assert_eq!(mask.components.len(), 2, "duplicate {duplicate}");
        assert_eq!(mask.components[1].op, MaskOp::Subtract, "duplicate {duplicate}: the erase starts a Subtract brush");
        match &mask.components[1].shape {
            MaskShape::Brush { strokes } => assert!(strokes.len() == 1 && !strokes[0].erase, "duplicate {duplicate}: painted with the stroke"),
            other => panic!("{other:?}"),
        }

        // a later erase goes into that brush (stored as paint there, adding up) and takes more, never giving anything back
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.8]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
        let erased_more = alpha(&s, k);
        let mask = active_dev(&s).masks.remove(k);
        assert_eq!(mask.components.len(), 2, "duplicate {duplicate}: the erase joins the Subtract brush: {mask:?}");
        match &mask.components[1].shape {
            MaskShape::Brush { strokes } => {
                assert!(strokes.len() == 2 && !strokes[1].erase && strokes[1].accumulate, "duplicate {duplicate}: painted with the stroke, adding up")
            }
            other => panic!("{other:?}"),
        }
        assert!(erased_more[at((10, 16))] < 0.01 && erased_more[at(erased)] < 0.01, "duplicate {duplicate}: both spots are unselected");
        for (i, (b, a)) in after.iter().zip(&erased_more).enumerate() {
            assert!(*a <= *b + 1e-6, "duplicate {duplicate}: an erase never grows the selection: ({}, {}) {b} → {a}", i % 20, i / 20);
        }
    }
}

/// The mask of `erasing_after_a_whole_mask_invert_takes_from_the_selection`: a spot painted at (0.2, 0.2), the mask
/// inverted (or duplicated and inverted: `k` is the copy), and a spot erased at (0.8, 0.8).
fn inverted_then_erased(duplicate: bool) -> (Session, usize) {
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
    let k = if duplicate {
        s.execute("mask.duplicate", &json!({"invert": true})).unwrap();
        1
    } else {
        s.execute("mask.invert", &json!({})).unwrap();
        0
    };
    s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
    (s, k)
}

/// Mask `k` of the active photo as the normal render applies it, at 20 × 20 (pixel (x, y) at `y * 20 + x`): a flat
/// grey rendered through the pipeline with only that mask, carrying +2 EV, read per pixel as the share of that
/// adjustment it got (0: as without the mask, 1: all of it). A mask the renderer skips reads 0 everywhere (#5582).
fn rendered(s: &Session, k: usize) -> Vec<f32> {
    use lightcraft_develop::LocalAdjustments;
    use lightcraft_pipeline::{RenderRequest, SourceInfo, render};
    use lightcraft_raster::Rgb32f;
    let adjust = LocalAdjustments { exposure: 2.0, ..Default::default() };
    let mask = Mask { adjust, ..active_dev(s).masks.remove(k) };
    let everywhere = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 10.0, ry: 10.0, angle: 0.0, feather: 0.0, invert: false };
    let all = Mask {
        id: mask.id,
        adjust,
        components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: everywhere }],
        ..Default::default()
    };
    let src = Rgb32f::from_fn(20, 20, |_, _| [0.18; 3]);
    let green = |masks: Vec<Mask>| -> Vec<f32> {
        let d = DevelopSettings { masks, ..Default::default() };
        render(&src, &SourceInfo::default(), &d, &RenderRequest::fit(20, 20)).image.data.iter().map(|p| f32::from(p[1])).collect()
    };
    let (none, full, got) = (green(Vec::new()), green(vec![all]), green(vec![mask]));
    assert!(none.iter().zip(&full).all(|(n, f)| *f > *n + 50.0), "+2 EV shows");
    got.iter().zip(none.iter().zip(&full)).map(|(g, (n, f))| (g - n) / (f - n)).collect()
}

/// Paint `points` (no erase) into the selected mask; assert no pixel of mask `k` loses selection.
fn paint_never_shrinks(s: &mut Session, k: usize, points: serde_json::Value, what: &str) -> Vec<f32> {
    let before = rendered(s, k);
    s.execute("mask.brushStroke", &json!({"points": points, "size": 0.15, "feather": 0})).unwrap();
    let after = rendered(s, k);
    let lost = before.iter().zip(&after).filter(|(b, a)| **a < **b - 1e-6).count();
    assert_eq!(lost, 0, "{what}: painting took {lost} pixels from the selection: {:?}", active_dev(s).masks[k]);
    after
}

/// Review of #5582: after Invert and an erase (which starts a Subtract brush past the inversion), a paint stroke at a
/// spot that is already selected must not take it away. Before, the stroke went into that Subtract brush, taking
/// what it painted.
#[test]
fn painting_after_an_erase_past_an_inversion_never_shrinks_the_selection() {
    for duplicate in [false, true] {
        let (mut s, k) = inverted_then_erased(duplicate);
        let before = rendered(&s, k);
        assert!(before[16 * 20 + 10] > 0.99, "(0.5, 0.8) is selected");
        let after = paint_never_shrinks(&mut s, k, json!([[0.5, 0.8]]), &format!("duplicate {duplicate}"));
        assert!(after[16 * 20 + 10] > 0.99, "duplicate {duplicate}: (0.5, 0.8) stays selected");
        let mask = active_dev(&s).masks.remove(k);
        assert_eq!(mask.components.len(), 3, "duplicate {duplicate}: the paint starts its own brush: {mask:?}");
        assert_eq!(mask.components[2].op, MaskOp::Add, "duplicate {duplicate}");
    }
}

/// Review of #5582: after Invert and an erase, painting the spot under the inversion (the one painted first, now
/// unselected) selects it. Before, the stroke went into the Subtract brush and left it unselected.
#[test]
fn painting_after_an_erase_past_an_inversion_selects_an_unselected_spot() {
    for duplicate in [false, true] {
        let (mut s, k) = inverted_then_erased(duplicate);
        assert!(rendered(&s, k)[4 * 20 + 4] < 0.01, "(0.2, 0.2) is unselected");
        let after = paint_never_shrinks(&mut s, k, json!([[0.2, 0.2]]), &format!("duplicate {duplicate}"));
        assert!(after[4 * 20 + 4] > 0.99, "duplicate {duplicate}: painting selects (0.2, 0.2): {}", after[4 * 20 + 4]);
    }
}

/// Review of #5582: after Invert and an erase, painting back over the erased spot restores it. Before, the stroke
/// went into the very Subtract brush that took the spot, so it stayed unselected.
#[test]
fn painting_after_an_erase_past_an_inversion_restores_the_erased_spot() {
    for duplicate in [false, true] {
        let (mut s, k) = inverted_then_erased(duplicate);
        assert!(rendered(&s, k)[16 * 20 + 16] < 0.01, "(0.8, 0.8) is erased");
        let after = paint_never_shrinks(&mut s, k, json!([[0.8, 0.8]]), &format!("duplicate {duplicate}"));
        assert!(after[16 * 20 + 16] > 0.99, "duplicate {duplicate}: painting gives the erased spot back: {}", after[16 * 20 + 16]);
        // and erasing again after that paint takes it once more
        s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
        assert!(rendered(&s, k)[16 * 20 + 16] < 0.01, "duplicate {duplicate}: erased again");
    }
}

/// Review of #5582: after Invert, a paint stroke starts an Add brush past the inversion; an erase after it still takes
/// from the visible selection, both where it was painted and where the inversion selects, and never grows it.
/// Before, the erase went into that Add brush as an erase stroke, which takes only that brush's own paint.
#[test]
fn erasing_after_painting_past_an_inversion_still_shrinks_the_selection() {
    for (erase_at, spot) in [([0.5, 0.5], 10 * 20 + 10), ([0.8, 0.8], 16 * 20 + 16)] {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
        s.execute("mask.invert", &json!({})).unwrap();
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
        let before = rendered(&s, 0);
        assert!(before[spot] > 0.99, "{erase_at:?} is selected");
        s.execute("mask.brushStroke", &json!({"points": [erase_at], "size": 0.15, "feather": 0, "erase": true})).unwrap();
        let after = rendered(&s, 0);
        assert!(after[spot] < 0.01, "erasing at {erase_at:?} unselects it: {}", after[spot]);
        for (i, (b, a)) in before.iter().zip(&after).enumerate() {
            assert!(*a <= *b + 1e-6, "{erase_at:?}: an erase never grows the selection: ({}, {}) {b} → {a}", i % 20, i / 20);
        }
    }
}

/// A Subtract brush the user made (Subtract → Brush, `mask.addComponent {kind: brush, op: subtract}`) is painted into
/// as it always was: every stroke subtracts, with or without an inversion before it, and no brush is added. So is a
/// brush a stroke started whose operation the user then picked (`mask.component {action: op}`): it is the user's.
/// Only a brush a stroke started on its own follows the stroke's meaning (#5582).
#[test]
fn painting_into_a_subtract_brush_the_user_made_subtracts() {
    for (inverted, chosen) in [(false, false), (true, false), (true, true)] {
        let what = format!("inverted {inverted}, chosen {chosen}");
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
        // the spots to subtract: selected by the first stroke, or by the inversion
        let spots = if inverted { [[0.5, 0.8], [0.8, 0.8]] } else { [[0.15, 0.2], [0.25, 0.2]] };
        if inverted {
            s.execute("mask.invert", &json!({})).unwrap();
        }
        if chosen {
            // an erase starts a Subtract brush of the stroke's own; picking its operation makes it the user's
            s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.2]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
            s.execute("mask.component", &json!({"component": 1, "action": "op", "op": "subtract"})).unwrap();
        } else {
            s.execute("mask.addComponent", &json!({"kind": "brush", "op": "subtract"})).unwrap();
        }
        let comps = active_dev(&s).masks[0].components.len();
        for [x, y] in spots {
            let (px, py) = ((x * 20.0) as usize, (y * 20.0) as usize);
            assert!(rendered(&s, 0)[py * 20 + px] > 0.99, "{what}: ({x}, {y}) is selected");
            s.execute("mask.brushStroke", &json!({"points": [[x, y]], "size": 0.1, "feather": 0})).unwrap();
            assert!(rendered(&s, 0)[py * 20 + px] < 0.01, "{what}: painting into the Subtract brush takes ({x}, {y})");
        }
        assert_eq!(active_dev(&s).masks[0].components.len(), comps, "{what}: every stroke went into the Subtract brush");
    }
}

/// A stroke painted with its effect showing is sent again as it grows (`continue`): it replaces itself in the brush
/// it went into, also a Subtract brush an erase started past an inversion, and the brush an erase started on an
/// inverted mask with no shapes (which stays under that inversion), instead of adding a brush each time (#5582).
#[test]
fn an_erase_sent_again_as_it_grows_stays_one_stroke() {
    for empty in [false, true] {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
        if empty {
            let mut d = active_dev(&s);
            d.masks[0].components.clear();
            let id = s.active().unwrap();
            s.set_develop(id, d, "Empty").unwrap();
        }
        s.execute("mask.invert", &json!({})).unwrap();
        let comps = active_dev(&s).masks[0].components.len() + 1;
        s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.1, "feather": 0, "erase": true})).unwrap();
        for n in 2..5 {
            let points: Vec<[f64; 2]> = (0..n).map(|i| [0.8 - 0.05 * i as f64, 0.8]).collect();
            s.execute("mask.brushStroke", &json!({"points": points, "size": 0.1, "feather": 0, "erase": true, "continue": true})).unwrap();
        }
        let mask = active_dev(&s).masks.remove(0);
        assert_eq!(mask.components.len(), comps, "empty {empty}: one brush for the stroke: {mask:?}");
        match &mask.components.last().unwrap().shape {
            MaskShape::Brush { strokes } => {
                assert!(strokes.len() == 1 && strokes[0].points.len() == 4 && !strokes[0].erase, "empty {empty}: {strokes:?}")
            }
            other => panic!("{other:?}"),
        }
        let a = rendered(&s, 0);
        assert!(a[16 * 20 + 16] < 0.01 && a[16 * 20 + 13] < 0.01, "empty {empty}: the whole stroke is erased");
    }
}

/// An erase stroke on a mask with no shapes: an inverted one (all selected) loses the erased spot, an uninverted one
/// (nothing selected) stays empty (#5582).
#[test]
fn erasing_a_mask_with_no_shapes_takes_from_what_it_selects() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    for invert in [false, true] {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "size": 0.15, "feather": 0})).unwrap();
        let mut d = active_dev(&s);
        d.masks[0].components.clear();
        if invert {
            // (a selection of the whole frame, as Invert Mask makes it: `Mask::toggle_invert`)
            d.masks[0].toggle_invert();
        }
        let id = s.active().unwrap();
        s.set_develop(id, d, "Empty").unwrap();
        s.execute("mask.brushStroke", &json!({"points": [[0.8, 0.8]], "size": 0.15, "feather": 0, "erase": true})).unwrap();
        let mask = active_dev(&s).masks.remove(0);
        let a = evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data;
        assert!(a[16 * 20 + 16] < 0.01, "invert {invert}: the erased spot is unselected");
        assert_eq!(a[4 * 20 + 4] > 0.99, invert, "invert {invert}: elsewhere is as it was");
    }
}

/// A mask of one radial at the centre (radius 0.45 of the 20 × 20 render, no feather), selected, optionally inverted.
fn big_radial(invert: bool) -> Session {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.45, ry: 0.45, angle: 0.0, feather: 0.0, invert: false };
    d.masks = vec![Mask {
        id: 1,
        invert,
        components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    }];
    s.set_develop(id, d, "Radial").unwrap();
    s.active_mask = Some(1);
    s
}

/// Sends a stroke at `at` (paint, or erase) to the selected mask and asserts the invariant of #5582 on mask 0: paint
/// never shrinks the visible selection and erase never grows it, and the stroke has its effect where it lands (the
/// pixel under `at` is selected after paint, unselected after erase). `extra` adds request fields (`continue`).
fn stroke_keeps_the_invariant(s: &mut Session, points: serde_json::Value, erase: bool, extra: serde_json::Value, what: &str) {
    let at = points.as_array().and_then(|p| p.last()).cloned().unwrap();
    let (x, y) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
    let px = (y * 20.0) as usize * 20 + (x * 20.0) as usize;
    let before = rendered(s, 0);
    let mut req = json!({"points": points, "size": 0.15, "feather": 0, "erase": erase});
    if let (Some(r), Some(e)) = (req.as_object_mut(), extra.as_object()) {
        r.extend(e.clone());
    }
    s.execute("mask.brushStroke", &req).unwrap();
    let after = rendered(s, 0);
    let mask = &active_dev(s).masks[0];
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        let (bx, by) = (i % 20, i / 20);
        if erase {
            assert!(*a <= *b + 1e-6, "{what}: an erase grew ({bx}, {by}) {b} → {a}: {mask:?}");
        } else {
            assert!(*a >= *b - 1e-6, "{what}: paint shrank ({bx}, {by}) {b} → {a}: {mask:?}");
        }
    }
    if erase {
        assert!(after[px] < 0.01, "{what}: the erased spot ({x}, {y}) stays selected: {}: {mask:?}", after[px]);
    } else {
        assert!(after[px] > 0.99, "{what}: the painted spot ({x}, {y}) is not selected: {}: {mask:?}", after[px]);
    }
}

/// Review of #5582: on a radial, an erase at its centre starts a Subtract brush and a paint stroke there a new Add
/// brush. That Add brush is the stroke's, not the user's: a later erase elsewhere inside the radial is refused by it
/// and starts a Subtract brush, so it unselects the spot. Before, the Add brush counted as one the user made and took
/// the erase as an erase stroke, which takes only that brush's own paint: the spot stayed selected.
#[test]
fn erasing_after_paint_on_a_radial_takes_where_it_lands() {
    let mut s = big_radial(false);
    let none = json!({});
    stroke_keeps_the_invariant(&mut s, json!([[0.5, 0.5]]), true, none.clone(), "erase at the centre");
    stroke_keeps_the_invariant(&mut s, json!([[0.5, 0.5]]), false, none.clone(), "paint at the centre");
    stroke_keeps_the_invariant(&mut s, json!([[0.3, 0.3]]), true, none, "erase inside the radial");
    let mask = active_dev(&s).masks.remove(0);
    assert!(mask.components.iter().skip(1).all(|c| c.from_stroke), "every brush the strokes started is theirs: {mask:?}");
}

/// Review of #5582: a long run of mixed strokes (paint, erase, a stroke sent again as it grows, strokes on spots
/// painted, erased, selected and unselected before) on a radial, an inverted radial, and an inverted mask with no
/// shapes: every paint stroke selects its spot and shrinks nothing, every erase unselects its spot and grows nothing.
#[test]
fn mixed_strokes_keep_paint_growing_and_erase_shrinking() {
    let seq: [(serde_json::Value, bool, serde_json::Value); 14] = [
        (json!([[0.5, 0.5]]), true, json!({})),
        (json!([[0.5, 0.5]]), false, json!({})),
        (json!([[0.3, 0.3]]), true, json!({})),
        (json!([[0.3, 0.3], [0.35, 0.3]]), true, json!({"continue": true})),
        (json!([[0.05, 0.05]]), false, json!({})),
        (json!([[0.05, 0.05], [0.1, 0.05]]), false, json!({"continue": true})),
        (json!([[0.7, 0.7]]), false, json!({})),
        (json!([[0.05, 0.05]]), true, json!({})),
        (json!([[0.3, 0.3]]), false, json!({})),
        (json!([[0.9, 0.1]]), true, json!({})),
        (json!([[0.9, 0.1]]), false, json!({})),
        (json!([[0.9, 0.1]]), true, json!({})),
        (json!([[0.5, 0.5]]), true, json!({})),
        (json!([[0.7, 0.7]]), true, json!({})),
    ];
    for start in ["radial", "inverted radial", "inverted, no shapes"] {
        let mut s = big_radial(start != "radial");
        if start == "inverted, no shapes" {
            let mut d = active_dev(&s);
            d.masks[0].remove_component(0);
            let id = s.active().unwrap();
            s.set_develop(id, d, "Empty").unwrap();
        }
        for (n, (points, erase, extra)) in seq.iter().enumerate() {
            stroke_keeps_the_invariant(&mut s, points.clone(), *erase, extra.clone(), &format!("{start}, stroke {n}"));
        }
    }
}

/// Review of #5582: an inverted mask with no shapes selects everything; a paint stroke on it (and the same stroke sent
/// again as it grows) unselects nothing, and an erase after it then takes its spot. Before, the paint went into an Add
/// brush under the whole-mask inversion and unselected what it painted.
#[test]
fn painting_an_inverted_mask_with_no_shapes_unselects_nothing() {
    let mut s = big_radial(true);
    let mut d = active_dev(&s);
    d.masks[0].remove_component(0);
    let id = s.active().unwrap();
    s.set_develop(id, d, "Empty").unwrap();
    assert!(rendered(&s, 0).iter().all(|a| *a > 0.99), "everything is selected");
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
    let lost = rendered(&s, 0).iter().filter(|a| **a < 0.99).count();
    assert_eq!(lost, 0, "painting unselected {lost} pixels: {:?}", active_dev(&s).masks[0]);
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5], [0.6, 0.5]], "size": 0.15, "feather": 0, "continue": true})).unwrap();
    let lost = rendered(&s, 0).iter().filter(|a| **a < 0.99).count();
    assert_eq!(lost, 0, "the stroke sent again unselected {lost} pixels: {:?}", active_dev(&s).masks[0]);
    let mask = active_dev(&s).masks.remove(0);
    assert_eq!(mask.components.len(), 1, "one brush for the stroke: {mask:?}");
    assert!(!mask.invert && (mask.inverted_prefixes == [0].into()), "the inversion is before the brush: {mask:?}");
    stroke_keeps_the_invariant(&mut s, json!([[0.5, 0.5]]), true, json!({}), "erase after it");
}

/// Review of #5582 (round 9): an inverted mask with no components selects everything as the normal render applies it,
/// before and after a paint stroke, and an erase then unselects only its spot. Before, the render skipped the mask
/// (its adjustment applied nowhere), and the paint stroke's brush, which covers nothing, made it count: the whole
/// inverted mask then applied everywhere.
#[test]
fn an_inverted_mask_with_no_shapes_renders_everything_before_and_after_paint() {
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.masks[0].components.clear();
    s.set_develop(id, d, "Empty").unwrap();
    s.execute("mask.invert", &json!({})).unwrap();
    assert!(rendered(&s, 0).iter().all(|a| *a > 0.99), "an inverted mask with nothing in it applies everywhere");
    stroke_keeps_the_invariant(&mut s, json!([[0.5, 0.5]]), false, json!({}), "paint on it");
    assert!(rendered(&s, 0).iter().all(|a| *a > 0.99), "paint leaves everything selected");
    stroke_keeps_the_invariant(&mut s, json!([[0.2, 0.2]]), true, json!({}), "erase after it");
    let after = rendered(&s, 0);
    assert!(after[10 * 20 + 10] > 0.99 && after[18 * 20 + 18] > 0.99, "the erase takes only its spot");
}

/// Review of #5582 (round 9): with the whole-mask inversion turned off again (a second Invert, or Duplicate and Invert
/// of an inverted mask), nothing is pending: a paint stroke goes into the Subtract brush the user made and subtracts.
#[test]
fn with_the_inversion_off_again_a_stroke_follows_the_users_subtract_brush() {
    for duplicate in [false, true] {
        let mut s = big_radial(duplicate);
        let id = s.active().unwrap();
        let mut d = active_dev(&s);
        let brush = MaskShape::Brush { strokes: Vec::new() };
        d.masks[0].components.push(MaskComponent { from_stroke: false, name: None, op: MaskOp::Subtract, invert: false, shape: brush });
        s.set_develop(id, d, "Subtract brush").unwrap();
        let k = if duplicate {
            s.execute("mask.duplicate", &json!({"invert": true})).unwrap();
            1
        } else {
            s.execute("mask.invert", &json!({})).unwrap();
            s.execute("mask.invert", &json!({})).unwrap();
            0
        };
        assert!(rendered(&s, k)[10 * 20 + 10] > 0.99, "duplicate {duplicate}: the centre is selected");
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
        let mask = active_dev(&s).masks.remove(k);
        assert_eq!(mask.components.len(), 2, "duplicate {duplicate}: the stroke went into the user's brush: {mask:?}");
        assert!(rendered(&s, k)[10 * 20 + 10] < 0.01, "duplicate {duplicate}: painting into the Subtract brush subtracts");
    }
}

/// Review of #5582 (round 10): Clarity on an inverted mask with no components renders the same, through the session's
/// normal render, before and after a paint stroke on it (which adds a brush that selects nothing more), and it applies:
/// the photo differs from the same render without the mask. Before, the render evaluated the mask but sized the planes
/// without it, so Clarity changed nothing until the stroke's brush made the mask count, then applied everywhere at once.
#[test]
fn clarity_on_an_inverted_empty_mask_renders_the_same_before_and_after_paint() {
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"clarity": 100.0}})).unwrap();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.masks[0].components.clear();
    s.set_develop(id, d.clone(), "Empty").unwrap();
    s.execute("mask.invert", &json!({})).unwrap();
    let before = s.render_now(id, 160, 160).unwrap().image;
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
    assert!(!active_dev(&s).masks[0].components.is_empty(), "the stroke is stored");
    let after = s.render_now(id, 160, 160).unwrap().image;
    let mean = |a: &lightcraft_raster::Rgba8, b: &lightcraft_raster::Rgba8| {
        a.data.iter().zip(&b.data).map(|(p, q)| (f32::from(p[1]) - f32::from(q[1])).abs()).sum::<f32>() / a.data.len() as f32
    };
    assert!(mean(&before, &after) < 0.05, "paint changed the render: mean {:.2} LSB", mean(&before, &after));
    d.masks.clear();
    s.set_develop(id, d, "No mask").unwrap();
    let none = s.render_now(id, 160, 160).unwrap().image;
    assert!(mean(&before, &none) > 0.5, "Clarity applies on the inverted empty mask: mean {:.2} LSB", mean(&before, &none));
}

/// Review of #5582 (round 12): `mask.addComponent` on an inverted mask with no components (which selects the whole
/// frame) combines the new shape with that full selection by its operation, at fractional coverage: a linear gradient
/// added keeps everything selected, intersected gives the gradient, subtracted its complement. The saved settings read
/// back the same. Before, the shape was used as is under the whole-mask inversion: every operation gave 1 - c.
#[test]
fn a_first_shape_added_to_an_inverted_empty_mask_combines_with_the_whole_frame() {
    let gradient = json!({"kind": "linear", "start": [0.0, 0.5], "end": [1.0, 0.5]});
    let inverted_empty = || {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0})).unwrap();
        let id = s.active().unwrap();
        let mut d = active_dev(&s);
        d.masks[0].components.clear();
        s.set_develop(id, d, "Empty").unwrap();
        s.execute("mask.invert", &json!({})).unwrap();
        s
    };
    // the gradient alone (as a mask's only shape) and its complement
    let mut s = inverted_empty();
    s.execute("mask.invert", &json!({})).unwrap();
    s.execute("mask.addComponent", &gradient).unwrap();
    let alone = rendered(&s, 0);
    s.execute("mask.invert", &json!({})).unwrap();
    let complement = rendered(&s, 0);
    for c in [0.25, 0.75] {
        assert!(alone.iter().any(|v| (v - c).abs() < 0.1), "the gradient has a sample near {c}: {alone:?}");
    }
    let all = vec![1.0; alone.len()];
    for (op, expected) in [("add", &all), ("intersect", &alone), ("subtract", &complement)] {
        let mut s = inverted_empty();
        let mut p = gradient.clone();
        p["op"] = json!(op);
        s.execute("mask.addComponent", &p).unwrap();
        let close = |s: &Session, what: &str| {
            let got = rendered(s, 0);
            let off = got.iter().zip(expected).filter(|(g, e)| (**g - **e).abs() > 0.02).count();
            assert_eq!(off, 0, "{op} ({what}): {off} pixels off: {got:?} vs {expected:?}: {:?}", active_dev(s).masks[0]);
        };
        close(&s, "added");
        // through a save: the settings as written and read back
        let id = s.active().unwrap();
        let saved = DevelopSettings::from_untrusted_json(&active_dev(&s).to_json()).unwrap();
        assert_eq!(saved.masks, active_dev(&s).masks, "{op}: the mask reads back as saved");
        s.set_develop(id, saved, "Reload").unwrap();
        close(&s, "read back");
    }
}

/// Review of #5582: separate soft erases over one spot of a shape mask keep taking from it, as erase strokes in a
/// brush do (each takes its share of what is left), and they share the one Subtract brush the first erase started, so
/// touching up an edge adds no component per dab. Before, the later erases went into that brush as plain paint, whose
/// coverage combines by `max`: an equal second erase took nothing more. One erase sent again as it grows
/// ("continue") still takes once.
#[test]
fn separate_soft_erases_on_a_shape_mask_accumulate() {
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    let at_centre = |s: &Session| {
        let mask = active_dev(s).masks.remove(0);
        evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data[10 * 20 + 10]
    };
    let erase = json!({"points": [[0.5, 0.5]], "size": 0.15, "feather": 0, "flow": 40, "erase": true});
    let mut s = big_radial(false);
    assert!(at_centre(&s) > 0.99, "the radial selects the centre");
    s.execute("mask.brushStroke", &erase).unwrap();
    let once = at_centre(&s);
    assert!(once < 0.99 && once > 0.01, "a soft erase takes part of the spot: {once}");
    let comps = active_dev(&s).masks[0].components.len();
    let mut again = erase.clone();
    again["continue"] = json!(true);
    s.execute("mask.brushStroke", &again).unwrap();
    assert!((at_centre(&s) - once).abs() < 1e-4, "the same stroke sent again takes once: {} vs {once}", at_centre(&s));
    assert_eq!(active_dev(&s).masks[0].components.len(), comps, "and stays in its brush");
    s.execute("mask.brushStroke", &erase).unwrap();
    let twice = at_centre(&s);
    assert!(twice < once - 0.05, "a second erase takes more: {twice} after {once}");
    for _ in 0..18 {
        s.execute("mask.brushStroke", &json!({"points": [[0.45, 0.5], [0.55, 0.5]], "size": 0.05, "flow": 40, "erase": true})).unwrap();
    }
    assert!(at_centre(&s) < twice, "every erase keeps taking: {} after {twice}", at_centre(&s));
    assert_eq!(active_dev(&s).masks[0].components.len(), comps, "and all of them share the one Subtract brush");
}

/// Review of #5582: a soft ⇧-click erase whose size, feather and flow changed since the last stroke is cut into
/// overlapping pieces so it tapers; the pieces are one erase, so where they overlap it takes what one piece takes
/// (their maximum), not each piece's share in turn, in whatever brush the line goes: on a shape mask (an erase
/// stored as adding paint in a Subtract brush) and in a brush the user made (erase strokes). Before, two pieces of
/// 0.4 there erased 0.64.
#[test]
fn a_tapered_soft_erase_counts_once_where_its_pieces_overlap() {
    let mut shape = big_radial(false);
    let shape_line = tapered_line_counts_once(&mut shape, true, "a shape mask");
    assert!(shape_line.iter().all(|p| p.accumulate && !p.erase), "stored as adding paint: {shape_line:?}");
    let mut brush = Session::with_demo();
    // a brush mask, painted over the whole photo
    brush.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 1.5, "feather": 0})).unwrap();
    let brush_line = tapered_line_counts_once(&mut brush, true, "a user's brush");
    assert!(brush_line.iter().all(|p| p.erase), "stored as erase strokes: {brush_line:?}");
}

/// A tapered ⇧-click paint line renders as its pieces did one by one: its pieces join by `max` either way, so the mark
/// that they are one line changes nothing, and a library of an older format takes it (`continues_line`).
#[test]
fn a_tapered_paint_line_renders_as_its_pieces_did() {
    let mut s = Session::with_demo();
    let pieces = tapered_line_counts_once(&mut s, false, "paint");
    assert!(pieces.iter().all(|p| !p.erase && !p.accumulate && !p.continues_line()), "{pieces:?}");
}

/// Draw a soft stroke, then a tapered ⇧-click line (an erase when `erase`) on the active mask, and check that the line
/// combines with what its brush had once, by its rule, where its pieces overlap; returns the line's pieces.
fn tapered_line_counts_once(s: &mut Session, erase: bool, what: &str) -> Vec<lightcraft_develop::BrushStroke> {
    use lightcraft_develop::{BrushStroke, StrokeRule};
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    const N: usize = 40;
    let frame = Frame::new(N, N, &Default::default(), true);
    let alpha = |mask: &Mask| evaluate_one(mask, &frame, N, N, &Rgb32f::new(N, N), &Plane::new(N, N), 0.0, None).data;
    let last_brush = |m: &Mask| {
        m.components.iter().rev().find_map(|c| match &c.shape {
            MaskShape::Brush { strokes } => Some(strokes.clone()),
            _ => None,
        })
    };
    s.execute("mask.brushStroke", &json!({"points": [[0.3, 0.5]], "size": 0.04, "feather": 20, "flow": 30, "erase": erase})).unwrap();
    let before = active_dev(s).masks.remove(0);
    let had = last_brush(&before).map_or(0, |b| b.len());
    let line = json!({"points": [[0.7, 0.5]], "size": 0.12, "feather": 60, "flow": 50, "erase": erase, "connect": true});
    let r = s.execute("mask.brushStroke", &line).unwrap();
    assert_eq!(r["connected"], json!(true), "{what}");
    let after = active_dev(s).masks.remove(0);
    let pieces = last_brush(&after).unwrap()[had..].to_vec();
    assert!(pieces.len() > 4, "{what}: the line is cut into pieces: {}", pieces.len());
    assert!(!pieces[0].joins_previous && pieces[1..].iter().all(|p| p.joins_previous), "{what}: {pieces:?}");
    // each piece's coverage alone, as plain paint, and their maximum per pixel
    let alone = |p: &BrushStroke| {
        let shape = MaskShape::Brush { strokes: vec![BrushStroke { erase: false, accumulate: false, joins_previous: false, ..p.clone() }] };
        alpha(&Mask { components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape }], ..Mask::default() })
    };
    let covers: Vec<Vec<f32>> = pieces.iter().map(alone).collect();
    let most: Vec<f32> = (0..N * N).map(|i| covers.iter().map(|c| c[i]).fold(0.0, f32::max)).collect();
    let overlapped = (0..N * N).filter(|&i| covers.iter().filter(|c| c[i] > 0.05 && c[i] < 0.95).count() > 1).count();
    assert!(overlapped > 0, "{what}: some pixels lie under two soft pieces");
    let (before, after) = (alpha(&before), alpha(&after));
    let rule = pieces[0].rule();
    for i in 0..N * N {
        let once = if erase { before[i] * (1.0 - most[i]) } else { before[i].max(most[i]) };
        let (x, y) = (i % N, i / N);
        assert!((after[i] - once).abs() < 1e-4, "{what} ({rule:?}), pixel ({x}, {y}): the line made {} → {}, once is {once}", before[i], after[i]);
    }
    assert!(erase != (rule == StrokeRule::Max), "{what}: {rule:?}");
    // a later erase is a stroke of its own and still takes more
    if erase {
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.12, "feather": 60, "flow": 50, "erase": true})).unwrap();
        let later = alpha(&active_dev(s).masks.remove(0));
        let centre = (N / 2) * N + N / 2;
        assert!(later[centre] < after[centre] - 0.05, "{what}: {} after {}", later[centre], after[centre]);
    }
    pieces
}

/// The coverage of an erase stored as paint in a stroke-started Subtract brush adds up (`BrushStroke::accumulate`),
/// on the CPU as erase strokes in a brush multiply down; plain paint still combines by `max`, so a saved brush renders
/// as before.
#[test]
fn accumulating_paint_adds_its_coverage_and_plain_paint_keeps_max() {
    use lightcraft_develop::BrushStroke;
    use lightcraft_pipeline::{geometry::Frame, masks::evaluate_one};
    use lightcraft_raster::{Plane, Rgb32f};
    let frame = Frame::new(20, 20, &Default::default(), true);
    let stroke =
        |accumulate| BrushStroke { points: vec![Point::new(0.5, 0.5)], size: 0.15, feather: 0.0, flow: 40.0, accumulate, ..BrushStroke::default() };
    let centre = |strokes: Vec<BrushStroke>| {
        let mask = Mask {
            components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
            ..Mask::default()
        };
        evaluate_one(&mask, &frame, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None).data[10 * 20 + 10]
    };
    let one = centre(vec![stroke(false)]);
    assert!(one > 0.01 && one < 0.99, "{one}");
    assert!((centre(vec![stroke(false), stroke(false)]) - one).abs() < 1e-6, "plain paint keeps max");
    let two = centre(vec![stroke(true), stroke(true)]);
    assert!((two - (1.0 - (1.0 - one) * (1.0 - one))).abs() < 1e-4, "accumulating paint adds up: {two} from {one}");
    let back: BrushStroke = serde_json::from_value(serde_json::to_value(stroke(false)).unwrap()).unwrap();
    assert!(!back.accumulate && !serde_json::to_string(&stroke(false)).unwrap().contains("accumulate"), "absent unless set");
}

/// Review of #5582 (maintainer): ⌥ (Alt) pressed or let go while a stroke is painted live changes what it does after
/// its first preview. Each preview takes the last one back whole and places the stroke where it now goes, so the
/// gesture ends as the last stroke sent alone would (no brush or mask an earlier preview made stays), and one undo
/// takes the whole gesture back. Before, the stroke stayed in the brush its first preview chose: an erase begun as
/// paint went into the new Add brush and erased nothing of the shape.
#[test]
fn a_live_stroke_goes_where_its_mode_now_sends_it() {
    let start = |shape: bool| {
        if shape {
            big_radial(false)
        } else {
            let mut s = Session::with_demo();
            // a brush mask with paint on part of the photo
            s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.3, "feather": 0})).unwrap();
            s
        }
    };
    let points = |n: usize| json!((0..n).map(|i| [0.4 + 0.05 * i as f64, 0.5]).collect::<Vec<_>>());
    let stroke = |n: usize, erase: bool, again: serde_json::Value| json!({"points": points(n), "size": 0.1, "feather": 0, "flow": 60, "erase": erase, "continue": again});
    // (paint → erase, erase → paint, and the mode changed twice and three times)
    let gestures: [&[bool]; 5] = [&[false, true], &[true, false], &[false, true, false], &[true, false, true], &[false, false, true, true, false]];
    for (shape, numbered) in [(true, true), (false, true), (true, false), (false, false)] {
        for modes in gestures {
            let what = format!("{} {modes:?} numbered {numbered}", if shape { "shape mask" } else { "brush mask" });
            let mut s = start(shape);
            let before = active_dev(&s).masks;
            s.execute("develop.beginInteraction", &json!({"label": "Brush"})).unwrap();
            let mut n = json!(false);
            for (k, &erase) in modes.iter().enumerate() {
                let sent = s.execute("mask.brushStroke", &stroke(k + 2, erase, n.clone())).unwrap();
                n = if numbered { sent["stroke"].clone() } else { json!(true) };
            }
            s.execute("develop.endInteraction", &json!({})).unwrap();
            let last = *modes.last().unwrap();
            let mut alone = start(shape);
            alone.execute("mask.brushStroke", &stroke(modes.len() + 1, last, json!(false))).unwrap();
            assert_eq!(active_dev(&s).masks, active_dev(&alone).masks, "{what}: the gesture ends as its last stroke alone");
            assert_eq!(rendered(&s, 0), rendered(&alone, 0), "{what}");
            s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(active_dev(&s).masks, before, "{what}: one undo takes the gesture back");
        }
    }
}

/// A stroke sent again after its preview was undone has nothing left to take back: with its number it is added as a
/// stroke of its own, not lost and not put in place of another stroke. A bare `true` takes the last stroke this session
/// sent that is still in the mask, as main replaced the brush's last stroke: here the earlier one.
#[test]
fn a_live_stroke_after_an_undo_is_added_as_new() {
    for numbered in [true, false] {
        let mut s = Session::with_demo();
        s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.3})).unwrap();
        let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        s.execute("edit.undo", &json!({})).unwrap();
        let had = strokes_of(&active_dev(&s).masks[0]);
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": again(numbered, n)})).unwrap();
        let strokes = strokes_of(&active_dev(&s).masks[0]);
        if numbered {
            assert_eq!(strokes.len(), had.len() + 1, "{strokes:?}");
            assert_eq!(strokes[..had.len()], had[..], "the earlier stroke stays");
        } else {
            assert_eq!(strokes.len(), had.len(), "{strokes:?}");
        }
        assert_eq!(strokes.last().unwrap().points[1].x, 0.3);
    }
}

/// Review of #5582 (w1): a brush a stroke started and the user then renamed is the user's. Sending the same stroke
/// again (paint, or turned into an erase) takes back only its earlier preview: the named brush stays, holding the
/// stroke once, and no unnamed brush appears. An erase then goes into it as into any brush the user chose.
#[test]
fn a_brush_renamed_in_mid_stroke_keeps_its_name() {
    for erase_after in [false, true] {
        let mut s = big_radial(false);
        let n = send_stroke(&mut s, json!({"points": [[0.4, 0.5], [0.45, 0.5]], "size": 0.1, "feather": 0}));
        assert!(active_dev(&s).masks[0].components[1].from_stroke, "the stroke started a brush of its own");
        s.execute("mask.component", &json!({"component": 1, "action": "rename", "name": "Edge"})).unwrap();
        let grown = json!({"points": [[0.4, 0.5], [0.45, 0.5], [0.5, 0.5]], "size": 0.1, "feather": 0, "erase": erase_after, "continue": n});
        s.execute("mask.brushStroke", &grown).unwrap();
        let mask = mask_of(&s, 1);
        let what = format!("erase after rename {erase_after}: {mask:?}");
        assert_eq!(mask.components.len(), 2, "{what}");
        assert_eq!(mask.components[1].name.as_deref(), Some("Edge"), "{what}");
        // the same brush, not one made again with the name: it keeps the operation the user saw when naming it
        assert_eq!(mask.components[1].op, MaskOp::Add, "{what}");
        let strokes = strokes_of(&mask);
        assert_eq!(strokes.len(), 1, "{what}");
        assert_eq!(strokes[0].points.len(), 3, "{what}");
    }
}

/// Every brush stroke of mask `m`, in order.
fn strokes_of(m: &Mask) -> Vec<lightcraft_develop::BrushStroke> {
    m.components
        .iter()
        .filter_map(|c| match &c.shape {
            MaskShape::Brush { strokes } => Some(strokes.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn mask_of(s: &Session, id: u32) -> Mask {
    active_dev(s).masks.into_iter().find(|m| m.id == id).unwrap()
}

/// Sends a brush stroke; the number it was given.
fn send_stroke(s: &mut Session, v: serde_json::Value) -> u64 {
    s.execute("mask.brushStroke", &v).unwrap()["stroke"].as_u64().unwrap()
}

/// `continue` as a client sends it: the stroke's number, or `true` as before numbers were given.
fn again(numbered: bool, n: u64) -> serde_json::Value {
    if numbered { json!(n) } else { json!(true) }
}

/// Two masks with a stroke each: (session, mask 1, mask 2); mask 1 is selected.
fn two_brush_masks() -> (Session, u32, u32) {
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.3})).unwrap();
    let a = s.active_mask.unwrap();
    s.execute("mask.brushStroke", &json!({"id": 999, "points": [[0.8, 0.8]], "size": 0.1})).unwrap();
    let b = s.active_mask.unwrap();
    s.execute("mask.select", &json!({"id": a})).unwrap();
    (s, a, b)
}

/// Review probe 1 of #5582 d6: another sender's stroke on another mask between two previews of a live stroke is
/// its own: the live stroke's continue takes back only its own preview, and the other mask keeps that stroke.
#[test]
fn a_live_stroke_keeps_a_stroke_another_sender_put_on_another_mask() {
    for numbered in [true, false] {
        let (mut s, a, b) = two_brush_masks();
        let (mut alone, ..) = two_brush_masks();
        let n = send_stroke(&mut s, json!({"id": a, "points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        s.execute("mask.brushStroke", &json!({"id": b, "points": [[0.8, 0.8], [0.85, 0.8]], "size": 0.1})).unwrap();
        let theirs = mask_of(&s, b);
        let last = json!({"id": a, "points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1});
        let mut grown = last.clone();
        grown["continue"] = again(numbered, n);
        assert_eq!(send_stroke(&mut s, grown), n, "numbered {numbered}: the gesture keeps its number");
        assert_eq!(mask_of(&s, b), theirs, "numbered {numbered}: the other sender's stroke stays");
        alone.execute("mask.brushStroke", &last).unwrap();
        assert_eq!(mask_of(&s, a), mask_of(&alone, a), "numbered {numbered}: the live stroke ends as its last send alone");
    }
}

/// Review probe 2 of #5582 d6: a change to another mask between two previews (an AI result landing) leaves the
/// live stroke's own preview to take back: the erase is stored once, not twice.
#[test]
fn a_live_stroke_after_a_change_to_another_mask_leaves_no_preview() {
    for numbered in [true, false] {
        let mut s = big_radial(false);
        let first = s.active_mask.unwrap();
        let n = send_stroke(&mut s, json!({"points": [[0.4, 0.5], [0.45, 0.5]], "size": 0.1, "feather": 0, "erase": true}));
        let id = s.active().unwrap();
        let mut d = active_dev(&s);
        d.masks.push(Mask { id: 4242, name: "Find Subject".into(), ..Default::default() });
        s.set_develop(id, d, "Find Subject").unwrap();
        let grown =
            json!({"points": [[0.4, 0.5], [0.45, 0.5], [0.5, 0.5]], "size": 0.1, "feather": 0, "erase": true, "continue": again(numbered, n)});
        s.execute("mask.brushStroke", &grown).unwrap();
        assert_eq!(strokes_of(&mask_of(&s, first)).len(), 1, "numbered {numbered}");
        assert!(active_dev(&s).masks.iter().any(|m| m.id == 4242), "numbered {numbered}: the other mask stays");
    }
}

/// Another sender's stroke on the same mask between two previews: nothing of theirs goes, and the live stroke is still
/// stored once (review of #5582 d7, finding 1). Its earlier preview is found by its number on the stroke, wherever it
/// stands. (A bare `continue: true` names no stroke: as on main, it takes the last stroke sent to the mask, here
/// theirs; see `a_live_stroke_survives_twenty_strokes_of_another_sender` for bare `true` beside another mask.)
#[test]
fn a_live_stroke_keeps_a_stroke_another_sender_put_on_its_mask() {
    let (mut s, a, _) = two_brush_masks();
    let before = strokes_of(&mask_of(&s, a));
    let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
    let theirs = json!({"id": a, "points": [[0.7, 0.2], [0.75, 0.2]], "size": 0.05});
    s.execute("mask.brushStroke", &theirs).unwrap();
    for k in 3..6 {
        let pts: Vec<[f64; 2]> = (0..k).map(|i| [0.2 + 0.05 * i as f64, 0.2]).collect();
        s.execute("mask.brushStroke", &json!({"points": pts, "size": 0.1, "continue": n})).unwrap();
        let now = strokes_of(&mask_of(&s, a));
        assert_eq!(now.len(), before.len() + 2, "send {k}: the earlier strokes, theirs and the live one: {now:?}");
        assert_eq!(now[..before.len()], before[..], "send {k}");
        assert_eq!(now[before.len()].points.len(), 2, "send {k}: theirs stays");
        assert_eq!(now.last().unwrap().points.len(), k, "send {k}: the live stroke once, as last sent");
    }
}

/// Review of #5582 d7, finding 1: an AI result (or any other change) landing on the live stroke's own mask between two
/// previews. The earlier preview is still taken back, so an erase is stored and taken once, and the change stays.
#[test]
fn a_live_stroke_after_a_change_to_its_own_mask_is_stored_once() {
    for numbered in [true, false] {
        let mut s = big_radial(false);
        let n = send_stroke(&mut s, json!({"points": [[0.4, 0.5], [0.45, 0.5]], "size": 0.1, "feather": 0, "erase": true}));
        let id = s.active().unwrap();
        let mut d = active_dev(&s);
        let MaskShape::Radial { feather, .. } = &mut d.masks[0].components[0].shape else { panic!() };
        *feather = 10.0;
        s.set_develop(id, d, "Find Subject").unwrap();
        let grown =
            json!({"points": [[0.4, 0.5], [0.45, 0.5], [0.5, 0.5]], "size": 0.1, "feather": 0, "erase": true, "continue": again(numbered, n)});
        s.execute("mask.brushStroke", &grown).unwrap();
        let mask = mask_of(&s, 1);
        let strokes = strokes_of(&mask);
        assert_eq!(strokes.len(), 1, "numbered {numbered}: {strokes:?}");
        assert_eq!(strokes[0].points.len(), 3, "numbered {numbered}");
        assert!(matches!(mask.components[0].shape, MaskShape::Radial { feather, .. } if feather == 10.0), "numbered {numbered}: the change stays");
    }
}

/// An AI result filling a waiting component of the live stroke's mask in mid-drag (Select Subject, then an erase at
/// once): the result stays and the erase is stored once, with the number and with a bare `true`.
#[test]
fn an_ai_result_in_mid_drag_keeps_the_live_stroke_once() {
    for numbered in [true, false] {
        let mut s = big_radial(false);
        let id = s.active().unwrap();
        let mut d = active_dev(&s);
        let waiting = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.0, ry: 0.0, angle: 0.0, feather: 0.0, invert: false };
        d.masks[0].append_component(MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: waiting });
        s.set_develop(id, d, "Select Subject").unwrap();
        let send = |k: usize, again: serde_json::Value| json!({"points": (0..k).map(|i| [0.3 + 0.05 * i as f64, 0.5]).collect::<Vec<_>>(), "size": 0.08, "feather": 0, "erase": true, "continue": again});
        let n = send_stroke(&mut s, send(2, json!(false)));
        // the result lands: the waiting component gets its shape (as `segment_poll` sets it, on the settings as they are now)
        let mut d = active_dev(&s);
        let result = MaskShape::Radial { center: Point::new(0.8, 0.2), rx: 0.1, ry: 0.1, angle: 0.0, feather: 0.0, invert: false };
        d.masks[0].components[1].shape = result.clone();
        s.set_develop(id, d, "Select Subject").unwrap();
        for k in 3..6 {
            s.execute("mask.brushStroke", &send(k, again(numbered, n))).unwrap();
        }
        let mask = mask_of(&s, 1);
        assert_eq!(mask.components[1].shape, result, "numbered {numbered}: the result stays");
        let strokes = strokes_of(&mask);
        assert_eq!(strokes.len(), 1, "numbered {numbered}: {strokes:?}");
        assert_eq!(strokes[0].points.len(), 5, "numbered {numbered}");
    }
}

/// Twenty strokes of another sender between two previews of a live stroke (an agent painting a pattern): all stay, and
/// the live stroke is still stored once. Nothing is kept per stroke but the number on it, so none is pushed out. With
/// the number they go to the live stroke's own mask; with a bare `true` (which takes the last stroke sent to its mask)
/// to another one.
#[test]
fn a_live_stroke_survives_twenty_strokes_of_another_sender() {
    for numbered in [true, false] {
        let (mut s, a, b) = two_brush_masks();
        let to = if numbered { a } else { b };
        let (was_a, was_to) = (strokes_of(&mask_of(&s, a)).len(), strokes_of(&mask_of(&s, to)).len());
        let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        for k in 0..20 {
            let x = 0.05 + 0.04 * k as f64;
            s.execute("mask.brushStroke", &json!({"id": to, "points": [[x, 0.9], [x + 0.01, 0.9]], "size": 0.01})).unwrap();
        }
        s.execute("mask.brushStroke", &json!({"id": a, "points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": again(numbered, n)})).unwrap();
        let own = usize::from(to == a);
        assert_eq!(strokes_of(&mask_of(&s, to)).len(), was_to + 20 + own, "numbered {numbered}: theirs stay");
        let mine: Vec<_> = strokes_of(&mask_of(&s, a)).into_iter().filter(|st| st.size == 0.1).collect();
        assert_eq!(mine.len(), 1, "numbered {numbered}: the live stroke once");
        assert_eq!(mine[0].points[1].x, 0.3, "numbered {numbered}");
        assert_eq!(strokes_of(&mask_of(&s, a)).len(), was_a + 1 + 20 * own, "numbered {numbered}");
    }
}

/// The same stroke sent again after an undo of it (an agent retrying): the photo's settings then equal those the undo
/// left on the redo side, whose stroke carries the first send's number. The new send keeps its own number on its
/// stroke (the library never hands it an equal value with another one), so its continue still takes it back: one
/// stroke, as last sent.
#[test]
fn a_stroke_sent_again_after_its_undo_keeps_its_own_number() {
    for numbered in [true, false] {
        let mut s = big_radial(false);
        let first = json!({"points": [[0.4, 0.5], [0.45, 0.5]], "size": 0.1, "feather": 0, "erase": true});
        send_stroke(&mut s, first.clone());
        s.execute("edit.undo", &json!({})).unwrap();
        let n = send_stroke(&mut s, first);
        let grown =
            json!({"points": [[0.4, 0.5], [0.45, 0.5], [0.5, 0.5]], "size": 0.1, "feather": 0, "erase": true, "continue": again(numbered, n)});
        s.execute("mask.brushStroke", &grown).unwrap();
        let strokes = strokes_of(&mask_of(&s, 1));
        assert_eq!(strokes.len(), 1, "numbered {numbered}: {strokes:?}");
        assert_eq!(strokes[0].points.len(), 3, "numbered {numbered}");
    }
}

/// A copy of the mask made in mid-drag (Duplicate Mask) is a mask of its own: the live stroke's next send takes back only
/// the original's preview, and the copy keeps what it was copied with.
#[test]
fn a_copy_made_in_mid_drag_keeps_its_strokes() {
    let (mut s, a, _) = two_brush_masks();
    let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
    s.execute("mask.duplicate", &json!({"id": a})).unwrap();
    let copy = s.active_mask.unwrap();
    let copied = mask_of(&s, copy);
    s.execute("mask.select", &json!({"id": a})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": n})).unwrap();
    assert_eq!(mask_of(&s, copy), copied);
    assert_eq!(strokes_of(&mask_of(&s, copy)).len(), strokes_of(&mask_of(&s, a)).len());
}

/// A mask the first preview made is removed again by the next one when nothing else went into it, and made anew with
/// its number and place: one mask for the gesture, also when another mask came in between.
#[test]
fn a_live_stroke_that_made_its_mask_makes_it_once() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
    let made = s.active_mask.unwrap();
    let mut d = active_dev(&s);
    d.masks.push(Mask { id: 4242, name: "Find Subject".into(), ..Default::default() });
    s.set_develop(id, d, "Find Subject").unwrap();
    for k in 3..5 {
        let pts: Vec<[f64; 2]> = (0..k).map(|i| [0.2 + 0.05 * i as f64, 0.2]).collect();
        s.execute("mask.brushStroke", &json!({"points": pts, "size": 0.1, "continue": n})).unwrap();
    }
    let masks = active_dev(&s).masks;
    assert_eq!(masks.iter().map(|m| m.id).collect::<Vec<_>>(), [made, 4242], "the made mask keeps its number and place");
    assert_eq!(s.active_mask, Some(made));
    assert_eq!(strokes_of(&masks[0]).len(), 1);
    assert_eq!(strokes_of(&masks[0])[0].points.len(), 4);
    // the stroke goes elsewhere now (another mask selected): the mask its preview made is gone
    s.execute("mask.select", &json!({"id": 4242})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.5, 0.2]], "size": 0.1, "continue": n})).unwrap();
    let masks = active_dev(&s).masks;
    assert_eq!(masks.iter().map(|m| m.id).collect::<Vec<_>>(), [4242]);
    assert_eq!(strokes_of(&masks[0]).len(), 1);
}

/// Review of #5582 d8, finding 2: a mask a live stroke made is the stroke's only until anything else changes it. After
/// another change of that mask (by a command, an AI result or an Undo) the stroke moving to another mask takes back
/// only its own strokes: the mask stays, with what the change gave it. Before, the mask was deleted with the change.
#[test]
fn a_made_mask_someone_else_changed_stays_when_the_stroke_moves() {
    type Change = fn(&mut Session, u32);
    let changes: [(&str, Change); 9] = [
        ("adjust", |s, m| {
            s.execute("mask.adjust", &json!({"id": m, "values": {"exposure": 1.5}})).unwrap();
        }),
        ("rename", |s, m| {
            s.execute("mask.rename", &json!({"id": m, "name": "Sky"})).unwrap();
        }),
        ("refine", |s, m| {
            s.execute("mask.refine", &json!({"id": m, "value": 40})).unwrap();
        }),
        ("section", |s, m| {
            s.execute("mask.sectionEnabled", &json!({"id": m, "section": "tone", "enabled": false})).unwrap();
        }),
        ("invert", |s, m| {
            s.execute("mask.invert", &json!({"id": m})).unwrap();
        }),
        ("component", |s, m| {
            s.execute("mask.addComponent", &json!({"id": m, "kind": "radial", "op": "add"})).unwrap();
        }),
        ("ai result", |s, m| {
            let id = s.active().unwrap();
            let mut d = active_dev(s);
            d.masks.iter_mut().filter(|x| x.id == m).for_each(|x| x.adjust.clarity = 30.0);
            s.set_develop(id, d, "Find Subject").unwrap();
        }),
        ("undo", |s, m| {
            // the mask as the stroke's first send left it, by Undo of its second send
            s.execute("mask.brushStroke", &json!({"id": m, "points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": true})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
        }),
        ("redo", |s, m| {
            s.execute("mask.adjust", &json!({"id": m, "values": {"exposure": 1.5}})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            s.execute("edit.redo", &json!({})).unwrap();
        }),
    ];
    for (what, change) in changes {
        let mut s = Session::with_demo();
        let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        let made = s.active_mask.unwrap();
        change(&mut s, made);
        let changed = mask_of(&s, made);
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        let other = s.active_mask.unwrap();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.35, 0.2]], "size": 0.1, "continue": n})).unwrap();
        let kept = active_dev(&s).masks.into_iter().find(|m| m.id == made);
        let kept = kept.unwrap_or_else(|| panic!("{what}: the made mask was deleted with the change"));
        assert!(strokes_of(&kept).iter().all(|st| st.live.0 != Some(n)), "{what}: the stroke left it");
        assert_eq!((kept.name.as_str(), kept.adjust), (changed.name.as_str(), changed.adjust), "{what}");
        assert_eq!(strokes_of(&mask_of(&s, other)).len(), 1, "{what}: the stroke went to the mask now selected");
    }
    // nothing else changed it: the mask goes with the stroke's preview, as before
    let mut s = Session::with_demo();
    let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
    let made = s.active_mask.unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.35, 0.2]], "size": 0.1, "continue": n})).unwrap();
    assert!(active_dev(&s).masks.iter().all(|m| m.id != made));
}

/// Another mask selected between two sends: the preview is taken back from the first mask, which is left exactly as it
/// was, and the stroke goes to the mask now selected.
/// A bare `true` names the mask the stroke now goes to: the preview on the first mask stays there, and the last stroke
/// this session sent to the mask now selected is taken back, as main replaced that mask's last stroke.
#[test]
fn a_live_stroke_moves_when_another_mask_is_selected() {
    for numbered in [true, false] {
        let (mut s, a, b) = two_brush_masks();
        let (was_a, was_b) = (mask_of(&s, a), strokes_of(&mask_of(&s, b)));
        let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        s.execute("mask.select", &json!({"id": b})).unwrap();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": again(numbered, n)})).unwrap();
        let left = strokes_of(&mask_of(&s, a)).len() - strokes_of(&was_a).len();
        assert_eq!(left, usize::from(!numbered), "numbered {numbered}");
        if numbered {
            assert_eq!(mask_of(&s, a), was_a);
        }
        assert_eq!(strokes_of(&mask_of(&s, b)).len(), was_b.len() + usize::from(numbered), "numbered {numbered}");
        assert_eq!(strokes_of(&mask_of(&s, b)).last().unwrap().points[1].x, 0.3, "numbered {numbered}");
    }
}

/// A continue after a switch of photo touches nothing on the first photo: its preview stays as placed, and the
/// stroke is placed on the photo now active as a new one.
#[test]
fn a_live_stroke_after_a_photo_switch_is_placed_anew() {
    for numbered in [true, false] {
        let mut s = Session::with_demo();
        let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
        s.execute("library.select", &json!({"ids": [ids[0].0], "active": ids[0].0})).unwrap();
        let n = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.1}));
        let first = s.develop_of(ids[0]).unwrap().masks.clone();
        s.execute("library.select", &json!({"ids": [ids[1].0], "active": ids[1].0})).unwrap();
        s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": again(numbered, n)})).unwrap();
        assert_eq!(s.develop_of(ids[0]).unwrap().masks, first, "numbered {numbered}");
        assert_eq!(strokes_of(&s.develop_of(ids[0]).unwrap().masks[0]).len(), 1, "numbered {numbered}: its preview stays");
        assert_eq!(active_dev(&s).masks.iter().map(|m| strokes_of(m).len()).sum::<usize>(), 1, "numbered {numbered}");
    }
}

/// Two senders painting live strokes at once, on two masks, their sends interleaved: each mask ends as its own
/// last send alone.
#[test]
fn two_live_strokes_at_once_each_take_back_their_own() {
    for numbered in [true, false] {
        let (mut s, a, b) = two_brush_masks();
        let (mut alone, ..) = two_brush_masks();
        let send = |id: u32, k: usize, x: f64| json!({"id": id, "points": (0..k).map(|i| [x + 0.05 * i as f64, 0.3]).collect::<Vec<_>>(), "size": 0.1, "erase": id == b});
        let na = send_stroke(&mut s, send(a, 2, 0.1));
        let nb = send_stroke(&mut s, send(b, 2, 0.6));
        assert_ne!(na, nb);
        for k in 3..6 {
            for (id, n, x) in [(a, na, 0.1), (b, nb, 0.6)] {
                let mut v = send(id, k, x);
                v["continue"] = again(numbered, n);
                s.execute("mask.brushStroke", &v).unwrap();
            }
        }
        alone.execute("mask.brushStroke", &send(a, 5, 0.1)).unwrap();
        alone.execute("mask.brushStroke", &send(b, 5, 0.6)).unwrap();
        assert_eq!(mask_of(&s, a), mask_of(&alone, a), "numbered {numbered}");
        assert_eq!(mask_of(&s, b), mask_of(&alone, b), "numbered {numbered}");
    }
}

/// A continue with nothing to continue: `true` with no stroke sent to that mask in this session adds the stroke as a
/// new one (it never takes a stroke nobody sent as this one's preview), and a number never given is refused and
/// changes nothing.
#[test]
fn a_continue_with_no_preview_never_takes_another_stroke() {
    let mut s = Session::with_demo();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]], "size": 0.3})).unwrap();
    let a = s.active_mask.unwrap();
    // (a fresh session: nothing sent yet; its masks come from the library, which never holds which stroke placed what)
    let mut fresh = Session::with_demo();
    let id = fresh.active().unwrap();
    let stored: DevelopSettings = serde_json::from_value(serde_json::to_value(active_dev(&s)).unwrap()).unwrap();
    fresh.set_develop(id, stored, "Masks").unwrap();
    fresh.active_mask = Some(a);
    let held = strokes_of(&mask_of(&fresh, a));
    fresh.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.1, "continue": true})).unwrap();
    let now = strokes_of(&mask_of(&fresh, a));
    assert_eq!(now.len(), held.len() + 1);
    assert_eq!(now[..held.len()], held[..]);
    let masks = active_dev(&s).masks;
    assert!(s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "continue": 77})).is_err());
    assert!(s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2]], "continue": "yes"})).is_err());
    assert_eq!(active_dev(&s).masks, masks, "a refused continue changes nothing");
}

/// `continue: true` takes back the stroke most recently sent to the mask, however it was sent: a stroke continued by its
/// number is then the latest, whatever its number. Undo of that send makes the send before it the latest again.
#[test]
fn continue_true_follows_the_latest_send_after_a_continue_by_number() {
    // (where each stroke's points are now, by its number)
    let ends = |s: &Session, m: u32, n: u64| -> Vec<Point> {
        strokes_of(&mask_of(s, m)).into_iter().filter(|st| st.live.0 == Some(n)).flat_map(|st| st.points).collect()
    };
    for (renew_first, label) in [(true, "A continued by number"), (false, "B continued by number")] {
        let mut s = Session::with_demo();
        let a = send_stroke(&mut s, json!({"points": [[0.2, 0.2], [0.3, 0.2]], "size": 0.05}));
        let m = s.active_mask.unwrap();
        let b = send_stroke(&mut s, json!({"id": m, "points": [[0.6, 0.6], [0.7, 0.6]], "size": 0.05}));
        let (renewed, other) = if renew_first { (a, b) } else { (b, a) };
        let grown = vec![Point::new(0.4, 0.8), Point::new(0.45, 0.8)];
        assert_eq!(send_stroke(&mut s, json!({"id": m, "points": [[0.4, 0.8], [0.45, 0.8]], "size": 0.05, "continue": renewed})), renewed);
        let other_before = ends(&s, m, other);
        let latest = vec![Point::new(0.1, 0.9), Point::new(0.15, 0.9)];
        assert_eq!(send_stroke(&mut s, json!({"id": m, "points": [[0.1, 0.9], [0.15, 0.9]], "size": 0.05, "continue": true})), renewed, "{label}");
        assert_eq!(ends(&s, m, renewed), latest, "{label}: the latest send is the one taken back");
        assert_eq!(ends(&s, m, other), other_before, "{label}: the other stroke stays");
        // Undo of the last two sends: the latest send left is B's own (A's continue is undone)
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(ends(&s, m, renewed), grown, "{label}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(
            send_stroke(&mut s, json!({"id": m, "points": [[0.1, 0.9], [0.15, 0.9]], "size": 0.05, "continue": true})),
            b,
            "{label}: after Undo"
        );
        assert_eq!(ends(&s, m, b), latest, "{label}: after Undo");
        assert_eq!(ends(&s, m, a), vec![Point::new(0.2, 0.2), Point::new(0.3, 0.2)], "{label}: after Undo");
    }
}
