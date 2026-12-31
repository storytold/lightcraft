//! A vignette centred on a chosen point (#7294).

use super::*;
use lightcraft_catalog::PhotoId;
use lightcraft_geom::{Orientation, Point};

fn center(s: &Session, id: PhotoId) -> Option<Point> {
    s.develop_of(id).unwrap().vignette.center
}

/// Hovering a preset that turns the photo shows the point where applying it leaves it: turned along when it is the
/// photo's own, in place when the preset names it.
#[test]
fn a_preset_preview_has_the_vignette_center_that_applying_gives() {
    let mut s = Session::with_demo();
    let id = s.visible()[0];
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.9})).unwrap();
    let at = center(&s, id).unwrap();
    let presets = [
        ("own", json!({"orientation": "Rotate90", "vignette": {"amount": -40.0}}), false),
        ("named", json!({"orientation": "Rotate90", "vignette": {"center": at}}), true),
    ];
    for (name, settings, stays) in presets {
        let preset = lightcraft_develop::Preset {
            id: name.into(),
            name: name.into(),
            group: "User Presets".into(),
            settings,
            favorite: false,
            builtin: false,
        };
        s.presets.push(preset.clone());
        let preview = s.preset_applied(id, &preset, 1.0).unwrap().vignette.center;
        s.execute("preset.apply", &json!({"id": name})).unwrap();
        assert_eq!(preview, center(&s, id), "{name}: hover and apply");
        assert_eq!(preview == Some(at), stays, "{name}: {preview:?}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(center(&s, id), Some(at));
    }
}

/// Below half amount a preset that names a center leaves the photo's own, not the import look's, and it turns with the
/// photo when the amount brings the import look's orientation back. From half amount up the preset's center applies.
#[test]
fn a_preset_below_half_amount_keeps_the_photos_vignette_center() {
    let (own, named) = (Point::new(0.2, 0.9), Point::new(0.7, 0.3));
    let (x, y) = Orientation::Normal.rotated(false).map(own.x, own.y, 1.0, 1.0);
    for import_center in [None, Some(Point::new(0.6, 0.6))] {
        let mut s = Session::with_demo();
        let id = s.visible()[0];
        let mut photo = (**s.catalog.photo(id).unwrap()).clone();
        let mut import = (*photo.develop).clone();
        import.orientation = Orientation::Normal;
        import.vignette.center = import_center;
        let mut now = import.clone();
        now.orientation = Orientation::Normal.rotated(true);
        now.vignette.center = Some(own);
        photo.develop = std::sync::Arc::new(now);
        photo.import_look = Some(std::sync::Arc::new(import));
        s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let preset = lightcraft_develop::Preset {
            id: "user.center".into(),
            name: "Center".into(),
            group: "User Presets".into(),
            settings: json!({"orientation": "Rotate180", "vignette": {"center": named}}),
            favorite: false,
            builtin: false,
        };
        s.presets.push(preset.clone());
        for (amount, orientation, expected) in [(25.0, Orientation::Normal, Point::new(x, y)), (75.0, Orientation::Rotate180, named)] {
            let preview = s.preset_applied(id, &preset, amount / 100.0).unwrap().vignette.center;
            s.execute("preset.apply", &json!({"id": "user.center", "ids": [id.0], "amount": amount})).unwrap();
            assert_eq!(s.develop_of(id).unwrap().orientation, orientation, "{amount} %");
            let applied = center(&s, id);
            assert_eq!(preview, applied, "{amount} %, import look {import_center:?}: hover and apply");
            assert!(applied.is_some_and(|c| c.dist(expected) < 1e-9), "{amount} %, import look {import_center:?}: {applied:?}");
            s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(center(&s, id), Some(own));
        }
    }
}

/// A drag shows the point's old numbers until it ends when it turns the photo. Choosing the place with those very numbers
/// on the turned photo means that place, as it does without a drag.
#[test]
fn a_vignette_center_chosen_after_a_turn_in_the_same_drag_stays() {
    let mut s = Session::with_demo();
    let id = s.visible()[0];
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let at = Point::new(0.2, 0.9);
    for drag in [false, true] {
        s.execute("develop.merge", &json!({"settings": {"orientation": "Normal", "vignette": {"center": at}}})).unwrap();
        if drag {
            s.begin_interaction("Point").unwrap();
        }
        s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90"}})).unwrap();
        s.execute("develop.vignetteCenter", &json!({"x": at.x, "y": at.y})).unwrap();
        s.end_interaction().unwrap();
        assert_eq!(s.develop_of(id).unwrap().orientation, Orientation::Rotate90);
        assert_eq!(center(&s, id), Some(at), "in a drag: {drag}");
    }
}

/// The point stays on its content when the photo turns, and goes along with a copy; a copy without one brings the
/// crop's centre back.
#[test]
fn a_chosen_vignette_center_turns_with_the_photo_and_is_copied() {
    let mut s = Session::with_demo();
    let ids = s.visible();
    let (a, b) = (ids[0], ids[1]);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.9})).unwrap();
    assert!(s.execute("develop.vignetteCenter", &json!({"x": 1.2, "y": 0.9})).is_err(), "off the photo");
    assert!(s.execute("develop.vignetteCenter", &json!({"x": 0.2})).is_err(), "half a point");
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let turned = center(&s, a).unwrap();
    let (x, y) = Orientation::Normal.rotated(true).map(0.2, 0.9, 1.0, 1.0);
    assert!((turned.x - x).abs() < 1e-9 && (turned.y - y).abs() < 1e-9, "{turned:?}");
    s.execute("photo.rotateLeft", &json!({})).unwrap();

    // settings that turn the photo and name a point mean that point, also the one it has already
    let at = center(&s, a).unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90", "vignette": {"center": at}}})).unwrap();
    assert_eq!(center(&s, a), Some(at));
    s.execute("develop.merge", &json!({"settings": {"orientation": "Normal"}})).unwrap();
    assert_ne!(center(&s, a), Some(at), "it turns when they don't name it");
    let at = center(&s, a).unwrap();
    s.begin_interaction("Merge").unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90", "vignette": {"center": at}}})).unwrap();
    s.end_interaction().unwrap();
    assert_eq!(center(&s, a), Some(at), "also as one step of a drag");
    // one named in a drag turns with the steps after it, as it does without a drag
    let ends = [false, true].map(|drag| {
        if drag {
            s.begin_interaction("Merge").unwrap();
        }
        for settings in [json!({"orientation": "Normal", "vignette": {"center": at}}), json!({"orientation": "Rotate90"})] {
            s.execute("develop.merge", &json!({"settings": settings})).unwrap();
        }
        s.end_interaction().unwrap();
        center(&s, a).unwrap()
    });
    assert!(ends[0] != at && (ends[0].x - ends[1].x).abs() < 1e-9 && (ends[0].y - ends[1].y).abs() < 1e-9, "{ends:?}");
    // also one set by the point's own command
    s.execute("develop.merge", &json!({"settings": {"orientation": "Normal"}})).unwrap();
    s.begin_interaction("Point").unwrap();
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.7})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90"}})).unwrap();
    s.end_interaction().unwrap();
    let (x, y) = Orientation::Normal.rotated(true).map(0.2, 0.7, 1.0, 1.0);
    assert!(center(&s, a).unwrap().dist(Point::new(x, y)) < 1e-9, "{:?}", center(&s, a));
    s.execute("develop.merge", &json!({"settings": {"orientation": "Normal"}})).unwrap();
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.9})).unwrap();
    // one the photo had before the drag makes every turn of it, that of a rotation committed meanwhile too
    s.begin_interaction("Merge").unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90"}})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let half = Point::new(0.8, 0.1);
    assert!(center(&s, a).unwrap().dist(half) < 1e-9, "{:?}", center(&s, a));
    s.end_interaction().unwrap();
    assert!(center(&s, a).unwrap().dist(half) < 1e-9, "{:?}", center(&s, a));
    s.execute("develop.merge", &json!({"settings": {"orientation": "Normal", "vignette": {"center": {"x": 0.2, "y": 0.9}}}})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["vignette"]})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let (there, here) = (center(&s, b).unwrap(), center(&s, a).unwrap());
    assert!((there.x - 0.2).abs() < 1e-9 && (there.y - 0.9).abs() < 1e-9 && there == here, "{there:?}, {here:?}");

    s.execute("develop.vignetteCenter", &json!({})).unwrap();
    assert_eq!(center(&s, b), None);
    s.execute("develop.copy", &json!({"groups": ["vignette"]})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(center(&s, a), None, "the copy says: the crop's centre");

    // Auto Sync carries the whole point, also when only half of it changes
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.9})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.vignetteCenter", &json!({"x": 0.3, "y": 0.9})).unwrap();
    assert_eq!((center(&s, a), center(&s, b)), (Some(Point::new(0.3, 0.9)), Some(Point::new(0.3, 0.9))));
    s.execute("develop.vignetteCenter", &json!({})).unwrap();
    assert_eq!((center(&s, a), center(&s, b)), (None, None));
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();

    // the point goes with the section's reset
    s.execute("develop.vignetteCenter", &json!({"x": 0.2, "y": 0.9})).unwrap();
    s.execute("develop.resetSection", &json!({"section": "vignette"})).unwrap();
    assert_eq!(center(&s, a), None);
}
