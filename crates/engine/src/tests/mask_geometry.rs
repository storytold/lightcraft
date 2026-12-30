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
    // the perspective turns with the photo, so the corrected point lands at the plain quarter turn (1 − y, x)
    // (within the finite-difference step of `transform::recentre`)
    assert!(moved.dist(Point::new(1.0 - p.y, p.x)) < 1e-4, "{moved:?}");
}

#[test]
fn rotate_turns_perspective_transform_guides_and_sliders() {
    use lightcraft_develop::Upright;
    use lightcraft_geom::Homography;
    use lightcraft_pipeline::geometry::perspective;

    let oriented_size = |s: &Session, id, d: &DevelopSettings| {
        let ph = s.catalog.photo(id).unwrap();
        let (w, h) = (ph.width as f64, ph.height as f64);
        if d.orientation.swaps_axes() { (h, w) } else { (w, h) }
    };
    let turn_centred = |p: Point, cw: bool| if cw { Point::new(-p.y, p.x) } else { Point::new(p.y, -p.x) };
    let probes = [Point::new(-0.7, -0.5), Point::new(0.6, -0.4), Point::new(0.5, 0.45), Point::new(-0.4, 0.6), Point::new(0.1, -0.2)];
    let check = |before: &DevelopSettings, after: &DevelopSettings, (ow, oh): (f64, f64), (nw, nh): (f64, f64), cw: bool, what: &str| {
        let h0 = perspective(before, ow, oh);
        let h1 = perspective(after, nw, nh);
        for p in probes {
            let want = turn_centred(h0.apply(p), cw);
            let got = h1.apply(turn_centred(p, cw));
            assert!(want.dist(got) < 1e-3, "{what} cw={cw} at {p:?}: got {got:?}, want {want:?}");
        }
    };

    // 1. Stored Upright transform + all manual Transform sliders (including non-commuting Vertical and Horizontal)
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.upright = Upright::Vertical;
    d.geometry.upright_transform = Some(Homography([1.02, -0.05, 0.03, 0.04, 0.96, -0.02, 0.08, -0.14, 1.0]));
    d.geometry.vertical = 45.0;
    d.geometry.horizontal = -35.0;
    d.geometry.rotate = 2.5;
    d.geometry.aspect = 22.0;
    d.geometry.scale = 112.0;
    d.geometry.offset_x = 18.0;
    d.geometry.offset_y = -27.0;
    s.set_develop(id, d, "Perspective").unwrap();
    let before = active_dev(&s);
    let sz0 = oriented_size(&s, id, &before);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let after_cw = active_dev(&s);
    let sz1 = oriented_size(&s, id, &after_cw);
    check(&before, &after_cw, sz0, sz1, true, "stored+sliders");
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let back = active_dev(&s);
    assert!((back.geometry.vertical - before.geometry.vertical).abs() < 1e-9);
    assert!((back.geometry.horizontal - before.geometry.horizontal).abs() < 1e-9);
    assert!((back.geometry.rotate - before.geometry.rotate).abs() < 1e-9);
    assert!((back.geometry.aspect - before.geometry.aspect).abs() < 1e-9);
    assert!((back.geometry.offset_x - before.geometry.offset_x).abs() < 1e-9);
    assert!((back.geometry.offset_y - before.geometry.offset_y).abs() < 1e-9);
    assert_eq!(back.geometry.upright_transform, before.geometry.upright_transform);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let after_ccw = active_dev(&s);
    check(&before, &after_ccw, sz0, oriented_size(&s, id, &after_ccw), false, "stored+sliders");

    // 2. Guided Upright guides turn with the photo and keep the solved perspective equivalent
    let mut g = active_dev(&s);
    g.orientation = lightcraft_geom::Orientation::Normal;
    g.geometry = lightcraft_develop::Geometry {
        upright: Upright::Guided,
        guides: vec![(Point::new(0.2, 0.1), Point::new(0.28, 0.9)), (Point::new(0.8, 0.1), Point::new(0.72, 0.9))],
        ..Default::default()
    };
    s.set_develop(id, g, "Guided").unwrap();
    let before = active_dev(&s);
    let sz0 = oriented_size(&s, id, &before);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let after_cw = active_dev(&s);
    let (a, b) = after_cw.geometry.guides[0];
    assert!((a.x - 0.9).abs() < 1e-9 && (a.y - 0.2).abs() < 1e-9, "{a:?}");
    assert!((b.x - 0.1).abs() < 1e-9 && (b.y - 0.28).abs() < 1e-9, "{b:?}");
    check(&before, &after_cw, sz0, oriented_size(&s, id, &after_cw), true, "guided");
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let back = active_dev(&s);
    assert!(back.geometry.guides[0].0.dist(before.geometry.guides[0].0) < 1e-9);
    check(&after_cw, &back, oriented_size(&s, id, &after_cw), oriented_size(&s, id, &back), false, "guided back");

    // 3. Mixed tilted-vertical + level-horizontal guide: rotating preserves the original
    // levelling solution instead of switching to the tilted guide once it turns horizontal.
    let mut g2 = active_dev(&s);
    g2.orientation = lightcraft_geom::Orientation::Normal;
    g2.geometry = lightcraft_develop::Geometry {
        upright: Upright::Guided,
        guides: vec![(Point::new(0.2, 0.1), Point::new(0.3, 0.9)), (Point::new(0.1, 0.2), Point::new(0.9, 0.2))],
        ..Default::default()
    };
    s.set_develop(id, g2, "Guided mixed").unwrap();
    let before = active_dev(&s);
    let sz0 = oriented_size(&s, id, &before);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let after_cw = active_dev(&s);
    assert!(after_cw.geometry.upright_transform.is_some());
    check(&before, &after_cw, sz0, oriented_size(&s, id, &after_cw), true, "guided mixed");

    // 4. Extreme keystone sliders past slider limits survive an unrelated develop.merge.
    let mut extreme = active_dev(&s);
    extreme.orientation = lightcraft_geom::Orientation::Normal;
    extreme.geometry = lightcraft_develop::Geometry { vertical: 100.0, horizontal: 100.0, rotate: 10.0, ..Default::default() };
    s.set_develop(id, extreme, "Extreme keystone").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let turned = active_dev(&s);
    assert!(turned.geometry.vertical > 100.0 && turned.geometry.rotate > 10.0);
    s.execute("develop.merge", &json!({"settings": {"light": {"exposure": 0.5}}})).unwrap();
    let after_merge = active_dev(&s);
    assert_eq!(after_merge.light.exposure, 0.5);
    assert_eq!(
        (after_merge.geometry.vertical, after_merge.geometry.horizontal, after_merge.geometry.rotate),
        (turned.geometry.vertical, turned.geometry.horizontal, turned.geometry.rotate)
    );
}

#[test]
fn rotated_extreme_keystone_round_trips_through_native_xmp() {
    use crate::sidecar::{DevelopPatch, parse_sidecar, sidecar_packet};
    use lightcraft_pipeline::geometry::perspective;

    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut extreme = active_dev(&s);
    extreme.orientation = lightcraft_geom::Orientation::Normal;
    extreme.geometry = lightcraft_develop::Geometry { vertical: 100.0, horizontal: 100.0, rotate: 10.0, ..Default::default() };
    s.set_develop(id, extreme, "Extreme keystone").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let turned = active_dev(&s);
    assert!(turned.geometry.vertical > 100.0 && turned.geometry.rotate > 10.0);

    let ph = s.catalog.photo(id).unwrap().clone();
    let packet = sidecar_packet(&ph, &s.catalog);
    let Some(DevelopPatch::Full(read_back)) = parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap().develop else {
        panic!("expected native lc:settings");
    };
    let (ow, oh) = if turned.orientation.swaps_axes() { (ph.height as f64, ph.width as f64) } else { (ph.width as f64, ph.height as f64) };
    let h0 = perspective(&turned, ow, oh);
    let h1 = perspective(&read_back, ow, oh);
    for p in [Point::new(-0.7, -0.5), Point::new(0.6, -0.4), Point::new(0.5, 0.45), Point::new(-0.4, 0.6), Point::new(0.1, -0.2)] {
        assert!(h0.apply(p).dist(h1.apply(p)) < 1e-6, "at {p:?}: {:?} vs {:?}", h0.apply(p), h1.apply(p));
    }

    // Untrusted out-of-envelope values remain bounded.
    let wild = DevelopSettings::from_untrusted_json(&json!({"geometry": {"vertical": 1e9, "rotate": -1e9}})).unwrap();
    assert_eq!((wild.geometry.vertical, wild.geometry.rotate), (112.0, -25.0));
}

#[test]
fn pasting_and_syncing_rotated_guided_re_solves_for_recipient_aspect_ratio() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use lightcraft_develop::Upright;
    use lightcraft_pipeline::upright::homography;

    let mut s = Session::with_demo();
    let donor = s.active().unwrap();
    let mut g = active_dev(&s);
    g.orientation = lightcraft_geom::Orientation::Normal;
    g.geometry = lightcraft_develop::Geometry {
        upright: Upright::Guided,
        guides: vec![(Point::new(0.2, 0.1), Point::new(0.3, 0.9)), (Point::new(0.1, 0.2), Point::new(0.9, 0.2))],
        ..Default::default()
    };
    s.set_develop(donor, g, "Guided donor").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let donor_dev = active_dev(&s);
    let donor_h = donor_dev.geometry.upright_transform.expect("rotate snapshots guided transform");

    // Add a recipient with a clearly different aspect ratio (16:9 landscape).
    let recipient = PhotoId(9999);
    let ph = Photo::new(
        recipient,
        Source::File { path: "/lightcraft-no-such-dir/recipient.jpg".into() },
        "recipient.jpg",
        "JPEG",
        1600,
        900,
        "2026-01-01T00:00:00",
    );
    s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();

    // Copy/Paste Geometry onto the different-aspect-ratio recipient.
    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
    s.execute("library.select", &json!({"ids": [recipient.0], "active": recipient.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = active_dev(&s);
    assert_eq!(pasted.geometry.upright, Upright::Guided);
    assert_eq!(pasted.geometry.upright_transform, None);
    let want_h = homography(&pasted.geometry, 1600.0, 900.0);
    let p = Point::new(0.4, -0.3);
    assert!(want_h.apply(p).dist(donor_h.apply(p)) > 1e-3, "different aspect ratio should differ from donor solve");

    // Sync Geometry onto the same recipient also clears the donor's pixel-space matrix.
    s.set_develop(recipient, DevelopSettings::default(), "Reset").unwrap();
    s.execute("library.select", &json!({"ids": [donor.0, recipient.0], "active": donor.0})).unwrap();
    s.execute("develop.sync", &json!({"groups": ["geometry"]})).unwrap();
    let synced = (*s.develop_of(recipient).unwrap()).clone();
    assert_eq!(synced.geometry.upright, Upright::Guided);
    assert_eq!(synced.geometry.upright_transform, None);
}

#[test]
fn develop_merge_whole_json_invalidates_rotated_guided_solve_when_guide_slope_changes() {
    use lightcraft_develop::Upright;

    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut g = active_dev(&s);
    g.orientation = lightcraft_geom::Orientation::Normal;
    g.geometry = lightcraft_develop::Geometry {
        upright: Upright::Guided,
        guides: vec![(Point::new(0.2, 0.1), Point::new(0.3, 0.9)), (Point::new(0.1, 0.2), Point::new(0.9, 0.2))],
        ..Default::default()
    };
    s.set_develop(id, g, "Guided").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let before = active_dev(&s);
    assert!(before.geometry.upright_transform.is_some());

    let mut whole = s.execute("develop.get", &json!({})).unwrap();
    whole["geometry"]["guides"][0][1]["x"] = json!(0.6);
    s.execute("develop.merge", &json!({"settings": whole})).unwrap();
    let after = active_dev(&s);
    assert_eq!(after.geometry.upright, Upright::Guided);
    assert_eq!(after.geometry.upright_transform, None, "changed guide slope must invalidate stored rotated solve");
}

#[test]
fn rotated_geometry_survives_preset_apply_xmp_reload_and_multiple_turns() {
    use lightcraft_develop::{Preset, SettingsGroup};

    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.orientation = lightcraft_geom::Orientation::Normal;
    d.geometry.vertical = 100.0;
    d.geometry.horizontal = 100.0;
    d.geometry.rotate = 10.0;
    s.set_develop(id, d, "Keystone").unwrap();

    s.execute("photo.rotateRight", &json!({})).unwrap();
    let turned = active_dev(&s);
    assert!(turned.geometry.vertical > 100.0, "expected rotated vertical > 100, got {}", turned.geometry.vertical);
    assert!(turned.geometry.rotate > 10.0, "expected rotated rotate > 10, got {}", turned.geometry.rotate);

    // 100% Geometry preset preserves the rotated values.
    let preset = Preset::from_settings("test-rotated-geo", "Rotated Geometry", "Test", &turned, &[SettingsGroup::Geometry]);
    let (applied, fallbacks) = preset.apply_on_reporting(&DevelopSettings::default(), &DevelopSettings::default(), 1.0);
    assert!(!fallbacks.merge_failed);
    assert_eq!(
        (applied.geometry.vertical, applied.geometry.horizontal, applied.geometry.rotate),
        (turned.geometry.vertical, turned.geometry.horizontal, turned.geometry.rotate)
    );

    // Native lc:settings XMP reload preserves all three generated values.
    let reloaded = DevelopSettings::from_untrusted_json(&turned.to_json()).unwrap();
    assert_eq!(
        (reloaded.geometry.vertical, reloaded.geometry.horizontal, reloaded.geometry.rotate),
        (turned.geometry.vertical, turned.geometry.horizontal, turned.geometry.rotate)
    );

    // Intervening unrelated edit + successive turns preserve generated values.
    s.execute("develop.merge", &json!({"settings": {"light": {"exposure": 0.5}}})).unwrap();
    assert_eq!(active_dev(&s).geometry.vertical, turned.geometry.vertical);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"light": {"contrast": 10.0}}})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let turned3 = active_dev(&s);
    assert!(turned3.geometry.vertical.abs() > 100.0, "expected third turn to keep >100 vertical, got {}", turned3.geometry.vertical);
    assert!(turned3.geometry.rotate > 10.0, "expected third turn to keep >10 rotate, got {}", turned3.geometry.rotate);
}

#[test]
fn pasting_rotated_guided_onto_same_file_copy_keeps_and_turns_solve() {
    use lightcraft_develop::Upright;

    let mut s = Session::with_demo();
    let donor = s.active().unwrap();
    let mut g = active_dev(&s);
    g.orientation = lightcraft_geom::Orientation::Normal;
    g.geometry = lightcraft_develop::Geometry {
        upright: Upright::Guided,
        guides: vec![(Point::new(0.2, 0.1), Point::new(0.3, 0.9)), (Point::new(0.1, 0.2), Point::new(0.9, 0.2))],
        ..Default::default()
    };
    s.set_develop(donor, g, "Guided donor").unwrap();
    let vc = s.execute("photo.virtualCopy", &json!({})).unwrap();
    let copy_id = lightcraft_catalog::PhotoId(vc["ids"][0].as_u64().unwrap());

    s.execute("library.select", &json!({"ids": [donor.0], "active": donor.0})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let donor_dev = active_dev(&s);
    let donor_h = donor_dev.geometry.upright_transform.expect("rotate snapshots guided transform");

    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
    s.execute("library.select", &json!({"ids": [copy_id.0], "active": copy_id.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = active_dev(&s);
    let expected = lightcraft_pipeline::upright::turned(&donor_h, donor_dev.orientation.inverse().then(pasted.orientation));
    assert_eq!(pasted.geometry.upright, Upright::Guided);
    assert_eq!(pasted.geometry.upright_transform, Some(expected));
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
