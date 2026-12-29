//! Every way of setting the crop angle keeps the crop inside the photo (issue #742): the generic
//! control path (`develop.set` on `crop.angle`, as MCP, the control channel and `lightcraft-cli
//! render --set` use it, plus `develop.adjust`, `develop.quickAdjust`, `develop.resetControl`) gives
//! the same crop as `crop.straighten` (the rotate handle, the Straighten slider, the Angle field)
//! and `crop.set {angle}`.

use lightcraft_geom::{CropGeometry, Rect, crop_fit_angle};
use serde_json::{Value, json};

use crate::Session;

fn geometry(s: &Session) -> CropGeometry {
    s.develop_of(s.active().unwrap()).unwrap().crop.geometry
}

fn dims(s: &Session) -> (f64, f64) {
    let p = s.catalog.photo(s.active().unwrap()).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    if p.develop.orientation.swaps_axes() { (h, w) } else { (w, h) }
}

/// Run `cmd` from the current state, return the crop it leaves, and undo it.
fn try_cmd(s: &mut Session, cmd: &str, p: Value) -> CropGeometry {
    s.execute(cmd, &p).unwrap();
    let g = geometry(s);
    s.execute("edit.undo", &json!({})).unwrap();
    g
}

fn close(a: CropGeometry, b: CropGeometry) -> bool {
    let r = |g: CropGeometry| [g.rect.x0, g.rect.y0, g.rect.x1, g.rect.y1, g.angle];
    r(a).iter().zip(r(b)).all(|(x, y)| (x - y).abs() < 1e-9)
}

#[test]
fn every_way_of_setting_the_angle_gives_the_straighten_crop() {
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    for aspect in [json!("original"), json!("free"), json!("1x1"), json!("16x9"), json!("4x5")] {
        s.execute("crop.aspect", &json!({"aspect": aspect})).unwrap();
        let start = geometry(&s);
        for angle in [-45.0, -30.0, -7.5, 0.5, 2.0, 15.0, 33.3] {
            let want = try_cmd(&mut s, "crop.straighten", json!({"angle": angle}));
            assert!(want.is_within_image(w, h), "{aspect} {angle}°: straighten fits");
            assert_eq!(want.angle, angle);
            for (cmd, p) in [
                ("develop.set", json!({"control": "crop.angle", "value": angle})),
                ("develop.set", json!({"values": {"crop.angle": angle, "light.exposure": 0.3}})),
                ("crop.set", json!({"angle": angle})),
                ("develop.adjust", json!({"control": "crop.angle", "delta": angle - start.angle})),
            ] {
                let got = try_cmd(&mut s, cmd, p.clone());
                assert!(close(got, want), "{aspect} {angle}°: {cmd} {p} gave {got:?}, crop.straighten {want:?}");
            }
            assert!(close(geometry(&s), start), "undo restored the crop");
        }
    }
}

#[test]
fn a_crop_that_still_fits_is_kept() {
    let mut s = Session::with_demo();
    s.execute("crop.set", &json!({"rect": [0.3, 0.3, 0.7, 0.7]})).unwrap();
    for angle in [-4.0, 1.0, 3.0, 6.0] {
        s.execute("develop.set", &json!({"control": "crop.angle", "value": angle})).unwrap();
        let g = geometry(&s);
        assert_eq!(g.rect, Rect::new(0.3, 0.3, 0.7, 0.7), "no needless shrink at {angle}°");
        assert_eq!(g.angle, angle);
    }
}

#[test]
fn a_rotate_drag_keeps_the_crop_it_started_from() {
    // issue #1794: `from` is the crop the drag began with, so every step measures against the
    // drawn crop. Without it a centred crop comes back as the whole photo.
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    let drawn = Rect::new(0.1, 0.1, 0.9, 0.9);
    s.execute("crop.set", &json!({"rect": [drawn.x0, drawn.y0, drawn.x1, drawn.y1]})).unwrap();
    let from = json!({"rect": [drawn.x0, drawn.y0, drawn.x1, drawn.y1], "angle": 0.0});
    for angle in [10.0, 20.0, 30.0, 20.0, 10.0, 0.0] {
        s.execute("crop.straighten", &json!({"angle": angle, "from": from})).unwrap();
        assert!(geometry(&s).is_within_image(w, h), "{angle}°");
    }
    let got = geometry(&s).rect_px(w, h);
    let want = drawn.scale(w, h);
    assert!((got.width() - want.width()).abs() < 1e-6, "the drawn crop must come home whole: {} -> {}", want.width(), got.width());

    // a malformed `from` is refused, not half-trusted and not dropped: a bare rect (the shape before
    // the press angle came with it), an inverted rect, a rect of the wrong length, a rect without its
    // angle, a non-numeric angle. The caller is told, and the crop stays as it was
    let before = geometry(&s);
    for bad in [
        json!([0.1, 0.1, 0.9, 0.9]),
        json!({"rect": [0.9, 0.9, 0.1, 0.1], "angle": 0.0}),
        json!({"rect": [0.1, 0.1], "angle": 0.0}),
        json!({"rect": [0.1, 0.1, 0.9], "angle": 0.0}),
        json!({"rect": [0.1, 0.1, 0.9, 0.9]}),
        json!({"rect": [0.1, 0.1, 0.9, 0.9], "angle": "x"}),
    ] {
        let err = s.execute("crop.straighten", &json!({"angle": 12.0, "from": bad})).unwrap_err();
        assert!(err.to_string().contains("from"), "{bad}: {err}");
        assert!(close(geometry(&s), before), "{bad}: a refused call changes nothing, got {:?}", geometry(&s));
    }
}

#[test]
fn a_locked_aspect_survives_rotating() {
    // The aspect lock is set once, then every angle step measures the drawn crop: the ratio has to
    // come out of `with_angle_from` unchanged, or a locked 4:5 crop drifts as the user rotates.
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    for lock in ["4x5", "1x1", "current"] {
        s.execute("crop.reset", &json!({})).unwrap();
        s.execute("crop.set", &json!({"rect": [0.2, 0.2, 0.8, 0.8]})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": lock})).unwrap();
        let drawn = geometry(&s).rect;
        let drawn_angle = geometry(&s).angle;
        let want = drawn.scale(w, h).width() / drawn.scale(w, h).height();
        for angle in [10.0, 25.0, -25.0, 0.0] {
            s.execute("crop.straighten", &json!({"angle": angle, "from": {"rect": [drawn.x0, drawn.y0, drawn.x1, drawn.y1], "angle": drawn_angle}}))
                .unwrap();
            let g = geometry(&s);
            let px = g.rect.scale(w, h);
            assert!((px.width() / px.height() - want).abs() < 1e-9, "{lock} at {angle}°: aspect {:.9}, want {want:.9}", px.width() / px.height());
            assert!(g.is_within_image(w, h), "{lock} at {angle}°");
        }
        // and the crop is whole again at 0°, not left shrunk
        let back = geometry(&s).rect.scale(w, h);
        assert!((back.width() - drawn.scale(w, h).width()).abs() < 1e-6, "{lock} came home at {} not {}", back.width(), drawn.scale(w, h).width());
    }
}

#[test]
fn a_rotate_drag_started_turned_measures_against_that_angle() {
    // The engine has to pass the angle the crop was drawn at, not the angle it has reached. Reach the
    // largest crop at 30°, then drive the angle home: the answer is the largest crop of its aspect at
    // each step. With the running angle instead, the crop is called "not the largest" from the second
    // step and stays at the 30° size, which is exactly the bug (PR #1876 review).
    //
    // Every other test in this file presses at 0°, where the two angles agree, so dropping the press
    // angle at the `crop.straighten` call site leaves them all green. This one is the test with teeth.
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    s.execute("crop.reset", &json!({})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 30.0})).unwrap();
    let drawn = geometry(&s);
    assert_eq!(drawn.angle, 30.0);
    assert!(close(drawn, crop_fit_angle(w, h, 30.0, None)), "30° left the largest crop of its aspect: {drawn:?}");
    let from = json!({"rect": [drawn.rect.x0, drawn.rect.y0, drawn.rect.x1, drawn.rect.y1], "angle": drawn.angle});
    for angle in [20.0, 10.0, 0.0] {
        s.execute("crop.straighten", &json!({"angle": angle, "from": from})).unwrap();
        let got = geometry(&s);
        let want = crop_fit_angle(w, h, angle, None);
        assert!(close(got, want), "at {angle}°: {got:?} vs {want:?}");
        assert!(got.is_within_image(w, h), "at {angle}°: {got:?}");
    }
}

#[test]
fn quick_develop_reset_and_batch_paths_fit_too() {
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    let id = s.active().unwrap();
    let want = try_cmd(&mut s, "crop.straighten", json!({"angle": 12.0}));

    let got = try_cmd(&mut s, "develop.quickAdjust", json!({"control": "crop.angle", "delta": 12.0, "ids": [id.0]}));
    assert!(close(got, want), "quickAdjust {got:?} vs {want:?}");
    let got = try_cmd(&mut s, "develop.set", json!({"control": "crop.angle", "value": 12.0, "ids": [id.0]}));
    assert!(close(got, want), "develop.set ids {got:?} vs {want:?}");

    // back to 0°: the crop shrunk to fit at 12° grows back to the full photo (issue #1388)
    s.execute("develop.set", &json!({"control": "crop.angle", "value": 12.0})).unwrap();
    s.execute("develop.resetControl", &json!({"control": "crop.angle"})).unwrap();
    let g = geometry(&s);
    assert_eq!((g.rect, g.angle), (Rect::UNIT, 0.0));
    assert!(g.is_within_image(w, h));
}

#[test]
fn a_straighten_slider_drag_fits_live_and_is_one_undo_step() {
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    let start = geometry(&s);
    let undo = s.undo.len();
    s.execute("develop.beginInteraction", &json!({"label": "Straighten"})).unwrap();
    for angle in [1.0, 4.0, 9.0, 15.0] {
        s.execute("develop.set", &json!({"control": "crop.angle", "value": angle})).unwrap();
        assert!(geometry(&s).is_within_image(w, h), "fitted at every step ({angle}°)");
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.undo.len(), undo + 1, "the drag is one undo step");
    assert_eq!(geometry(&s).angle, 15.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(close(geometry(&s), start));
}

#[test]
fn turning_a_crop_dragged_in_from_a_corner_keeps_that_crop() {
    // issue #1794: lock the aspect, drag a corner in, then rotate: the crop went back to the photo's
    // size, because the dragged crop still touches two edges and stops fitting at once
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    s.execute("crop.aspect", &json!({"aspect": "original"})).unwrap();
    s.execute("crop.drag", &json!({"handle": "bottomRight", "from": [1.0, 1.0], "to": [0.6, 0.6]})).unwrap();
    let made = geometry(&s).rect_px(w, h);
    assert!(made.width() < 0.7 * w, "the drag cropped: {made:?}");
    s.execute("develop.beginInteraction", &json!({"label": "Crop"})).unwrap();
    for angle in [0.25, 1.0, 2.5, 5.0, -3.0] {
        s.execute("crop.straighten", &json!({"angle": angle})).unwrap();
        let g = geometry(&s);
        let r = g.rect_px(w, h);
        assert!(g.is_within_image(w, h), "{angle}°: inside the photo");
        assert!(r.width() <= made.width() + 1e-6, "{angle}°: no larger than the crop made, got {r:?} from {made:?}");
        assert!((r.aspect() - made.aspect()).abs() < 1e-6, "{angle}°: the locked aspect holds");
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    // the first small turn only trims it
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 0.25})).unwrap();
    let r = geometry(&s).rect_px(w, h);
    assert!(r.width() > 0.97 * made.width(), "0.25° keeps nearly all of it: {r:?} from {made:?}");
}

/// An undersized `from` (an XMP import or `develop.merge` can store such a crop) is not a crop to
/// grow back to, and is no way around the smallest crop `crop.set` enforces (PR #1876 review). It is
/// not used: the call turns the crop as it stands, exactly as without `from`, and refuses nothing.
#[test]
fn an_undersized_from_is_not_used() {
    let (w, h) = dims(&Session::with_demo());
    let min = lightcraft_geom::MIN_CROP_FRACTION * w.min(h);
    // the photo's crop is a sliver, as `develop.merge` stores it; `from` is one too
    let straighten = |from: Option<serde_json::Value>| {
        let mut s = Session::with_demo();
        s.execute(
            "develop.merge",
            &json!({"settings": {"crop": {"geometry": {"rect": {"x0": 0.5, "y0": 0.5, "x1": 0.505, "y1": 0.505}, "angle": 0.0}}}}),
        )
        .unwrap();
        assert!(geometry(&s).rect.width() * w < min, "the document holds a sliver");
        let mut p = json!({"angle": 5.0});
        if let Some(f) = from {
            p["from"] = f;
        }
        s.execute("crop.straighten", &p).unwrap();
        geometry(&s)
    };
    let without = straighten(None);
    assert_eq!(without.angle, 5.0, "the crop was turned");
    for from in [
        json!({"rect": [0.5, 0.5, 0.505, 0.505], "angle": 0.0}),
        json!({"rect": [0.0, 0.0, 0.001, 0.001], "angle": 0.0}),
        // thin in one axis only: growing it would change its aspect
        json!({"rect": [0.0, 0.499, 1.0, 0.501], "angle": 0.0}),
    ] {
        assert!(close(straighten(Some(from.clone())), without), "{from}: an undersized `from` changes nothing about the result");
    }

    // a crop that is not undersized is used
    let mut s = Session::with_demo();
    let r = geometry(&s).rect;
    s.execute("crop.straighten", &json!({"angle": 5.0, "from": {"rect": [r.x0, r.y0, r.x1, r.y1], "angle": 5.0}})).unwrap();
}

/// A crop at or just above the smallest the tool can draw is not fitted below it by a turn: a
/// full-height strip down the photo's left edge cannot stay inside the photo turned by 45° without
/// shrinking to a sliver, so the turn is refused, with or without `from`, and the crop is left as it
/// was. A small turn of the same strip still fits, and is made (PR #1876 review).
#[test]
fn a_turn_does_not_fit_a_crop_below_the_smallest_crop() {
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    let min = lightcraft_geom::MIN_CROP_FRACTION * w.min(h);
    let thin = 1.01 * min / w;
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, thin, 1.0]})).unwrap();
    let before = geometry(&s);
    assert!(before.rect.width() * w >= min, "the strip is a crop the tool can draw: {before:?}");
    let r = before.rect;
    for from in [None, Some(json!({"rect": [r.x0, r.y0, r.x1, r.y1], "angle": 0.0}))] {
        let mut p = json!({"angle": 45.0});
        if let Some(f) = from.clone() {
            p["from"] = f;
        }
        let err = s.execute("crop.straighten", &p).unwrap_err();
        assert!(err.to_string().contains("smallest crop"), "{from:?}: {err}");
        assert!(close(geometry(&s), before), "{from:?}: a refused turn changes nothing, got {:?}", geometry(&s));
    }
    // a small turn of the same strip fits above the smallest crop, and is not refused
    s.execute("crop.straighten", &json!({"angle": 10.0})).unwrap();
    let turned = geometry(&s);
    assert!(turned.rect.width() * w >= min && turned.rect.height() * h >= min, "{turned:?}");
}

#[test]
fn a_crop_shrunk_by_straightening_grows_back_towards_0() {
    // issue #1388: slide the Straighten slider out and back, in one drag or in several
    let mut s = Session::with_demo();
    let (w, h) = dims(&s);
    s.execute("develop.beginInteraction", &json!({"label": "Straighten"})).unwrap();
    for angle in [5.0, 12.0, 20.0, 8.0, -20.0, -3.0, 0.0] {
        s.execute("crop.straighten", &json!({"angle": angle})).unwrap();
        let g = geometry(&s);
        assert!(close(g, lightcraft_geom::crop_fit_angle(w, h, angle, None)), "the largest crop at {angle}°, got {g:?}");
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 20.0})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 0.0})).unwrap();
    let g = geometry(&s);
    assert!(close(g, CropGeometry::default()), "two separate drags: back to the full photo at 0°, got {g:?}");
}

/// Issue #7398: an aspect that leaves the active photo whole is no change of its crop, so with Auto Sync the other
/// photos keep theirs, also at a size whose reciprocal rounds.
#[test]
fn an_aspect_that_crops_nothing_leaves_the_synced_photos_crops() {
    for (w, h, aspect) in [(6048, 4024, "original"), (4024, 6048, "original"), (7728, 5152, "3x2"), (6000, 4000, "original")] {
        let mut s = Session::new();
        let ids = [1, 2].map(lightcraft_catalog::PhotoId);
        for id in ids {
            let source = lightcraft_catalog::Source::File { path: format!("/sizes/{}.jpg", id.0) };
            let photo = lightcraft_catalog::Photo::new(id, source, "a.jpg", "JPEG", w, h, "2026-01-01T00:00:00");
            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.selection = crate::Selection::single(ids[1]);
        s.execute("crop.set", &json!({"rect": [0.05, 0.1, 0.45, 0.5]})).unwrap();
        let drawn = geometry(&s);
        s.selection = crate::Selection { ids: ids.to_vec(), active: Some(ids[0]) };
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": aspect})).unwrap();
        assert!(!s.catalog.photo(ids[0]).unwrap().is_cropped(), "{w}x{h}: nothing was cut off");
        assert_eq!(s.develop_of(ids[1]).unwrap().crop.geometry, drawn, "{w}x{h}");
    }
}

/// Issue #5909: the crop rectangle is defined in the rotated frame, so Auto Sync carries it with the
/// angle. An edit of only A's rectangle leaves B with A's rectangle and A's angle, not A's
/// rectangle in B's own rotated frame.
#[test]
fn auto_sync_carries_the_crop_rectangle_with_its_angle() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    s.selection = crate::Selection { ids: vec![b], active: Some(b) };
    s.execute("crop.straighten", &json!({"angle": 7.0})).unwrap();
    let b_angle = s.develop_of(b).unwrap().crop.geometry.angle;
    s.selection = crate::Selection { ids: vec![a, b], active: Some(a) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    assert_ne!(s.develop_of(a).unwrap().crop.geometry.angle, b_angle, "the angles differ");
    s.execute("crop.set", &json!({"rect": [0.2, 0.2, 0.7, 0.8]})).unwrap();
    let (ga, gb) = (s.develop_of(a).unwrap().crop.geometry, s.develop_of(b).unwrap().crop.geometry);
    assert_eq!(gb.rect, ga.rect, "the rectangle reached B");
    assert_eq!(gb.angle, ga.angle, "and its angle came with it");
}
