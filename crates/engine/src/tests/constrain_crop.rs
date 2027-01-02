//! Constrain Crop changes the stored crop, as in Lightroom (issue #1927): with it on, the crop the
//! Crop tool shows (the stored one) never takes in the blank corners a Geometry warp leaves, so
//! ticking it, or moving a Geometry slider while it is ticked, visibly tightens the crop.

use lightcraft_geom::{CropGeometry, Rect};
use lightcraft_pipeline::geometry::Frame;
use serde_json::json;

use crate::Session;

fn crop(s: &Session) -> CropGeometry {
    s.develop_of(s.active().unwrap()).unwrap().crop.geometry
}

/// Does the stored crop already fit the warped photo (the render's constraint would leave it alone)?
fn fits(s: &Session) -> bool {
    let p = s.catalog.photo(s.active().unwrap()).unwrap();
    let mut d = (*p.develop).clone();
    d.geometry.constrain_crop = true;
    let f = Frame::with_lens(p.width as usize, p.height as usize, &d, true, p.embedded_lens.as_deref());
    let (a, b) = (f.crop.rect, p.develop.crop.geometry.rect);
    [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 1e-9)
}

fn smaller(a: Rect, b: Rect) -> bool {
    a.width() < b.width() - 1e-3 && a.height() < b.height() - 1e-3
}

fn constrain(s: &mut Session, on: bool) {
    s.execute("develop.merge", &json!({"settings": {"geometry": {"constrain_crop": on}}, "label": "Constrain Crop"})).unwrap();
}

fn vertical(s: &mut Session, v: f64) {
    s.execute("develop.set", &json!({"control": "geometry.vertical", "value": v})).unwrap();
}

#[test]
fn a_geometry_slider_tightens_the_crop_while_constrained() {
    let mut s = Session::with_demo();
    let full = crop(&s).rect;
    constrain(&mut s, true);
    assert_eq!(crop(&s).rect, full, "no warp yet: nothing to cut off");
    vertical(&mut s, -60.0);
    assert!(smaller(crop(&s).rect, full), "the stored crop shrank: {:?}", crop(&s).rect);
    assert!(fits(&s), "and holds no blank corner");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(crop(&s).rect, full, "undo puts the crop back with the slider");
}

#[test]
fn ticking_constrain_after_the_warp_tightens_the_crop() {
    let mut s = Session::with_demo();
    let full = crop(&s).rect;
    vertical(&mut s, -60.0);
    assert_eq!(crop(&s).rect, full, "unconstrained: the crop keeps the blank corners");
    assert!(!fits(&s));
    constrain(&mut s, true);
    assert!(smaller(crop(&s).rect, full) && fits(&s), "{:?}", crop(&s).rect);
    // unticking keeps the tighter crop, as in Lightroom
    let tight = crop(&s).rect;
    constrain(&mut s, false);
    assert_eq!(crop(&s).rect, tight);
}

#[test]
fn a_crop_drawn_by_hand_is_kept_as_drawn() {
    let mut s = Session::with_demo();
    constrain(&mut s, true);
    vertical(&mut s, -60.0);
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    assert_eq!(crop(&s).rect, Rect::new(0.0, 0.0, 1.0, 1.0), "the crop edit itself is not refitted");
}

/// Review of #1990: with Auto Sync, a Geometry edit on the active photo fits each selected photo's
/// own crop; the active photo's fitted crop is never copied over another photo's (smaller) crop.
#[test]
fn auto_sync_fits_each_photos_own_crop() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    // B: a small crop off-centre; both constrained
    s.selection = crate::Selection { ids: vec![b], active: Some(b) };
    s.execute("crop.set", &json!({"rect": [0.05, 0.1, 0.45, 0.5]})).unwrap();
    constrain(&mut s, true);
    s.selection = crate::Selection { ids: vec![a], active: Some(a) };
    constrain(&mut s, true);
    let b_before = s.develop_of(b).unwrap().crop.geometry.rect;
    // A active, both selected, Auto Sync on: a Geometry edit on A
    s.selection = crate::Selection { ids: vec![a, b], active: Some(a) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    vertical(&mut s, -60.0);
    let (da, db) = (s.develop_of(a).unwrap(), s.develop_of(b).unwrap());
    assert_eq!(db.geometry.vertical, -60.0, "the edit reached B");
    let b_after = db.crop.geometry.rect;
    assert_ne!(b_after, da.crop.geometry.rect, "B keeps a crop of its own");
    let inside = |r: Rect, o: Rect| r.x0 >= o.x0 - 1e-9 && r.y0 >= o.y0 - 1e-9 && r.x1 <= o.x1 + 1e-9 && r.y1 <= o.y1 + 1e-9;
    assert!(inside(b_after, b_before), "B's crop only shrinks within itself: {b_before:?} -> {b_after:?}");
    s.selection = crate::Selection { ids: vec![b], active: Some(b) };
    assert!(fits(&s), "and fits B's warp");
}

/// Review of #1990 (CodeRabbit): the same with a slider drag (an interaction), the path the
/// window uses: the drag fits A's crop live, and its end must not carry that crop over to B.
#[test]
fn auto_sync_after_a_slider_drag_fits_each_photos_own_crop() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    s.selection = crate::Selection { ids: vec![b], active: Some(b) };
    s.execute("crop.set", &json!({"rect": [0.05, 0.1, 0.45, 0.5]})).unwrap();
    constrain(&mut s, true);
    s.selection = crate::Selection { ids: vec![a], active: Some(a) };
    constrain(&mut s, true);
    let b_before = s.develop_of(b).unwrap().crop.geometry.rect;
    s.selection = crate::Selection { ids: vec![a, b], active: Some(a) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Vertical"})).unwrap();
    for v in [-20.0, -40.0, -60.0] {
        vertical(&mut s, v);
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    let (da, db) = (s.develop_of(a).unwrap(), s.develop_of(b).unwrap());
    assert_eq!((da.geometry.vertical, db.geometry.vertical), (-60.0, -60.0));
    let b_after = db.crop.geometry.rect;
    assert_ne!(b_after, da.crop.geometry.rect, "B keeps a crop of its own");
    let inside = |r: Rect, o: Rect| r.x0 >= o.x0 - 1e-9 && r.y0 >= o.y0 - 1e-9 && r.x1 <= o.x1 + 1e-9 && r.y1 <= o.y1 + 1e-9;
    assert!(inside(b_after, b_before), "{b_before:?} -> {b_after:?}");
    for photo in [a, b] {
        s.selection = crate::Selection { ids: vec![photo], active: Some(photo) };
        assert!(fits(&s), "each crop fits its photo's warp");
    }
}

/// Review of #1990 (CodeRabbit): only the Geometry and Optics eyes change the warp; turning
/// another section's eye off leaves a crop drawn by hand as it is.
#[test]
fn an_unrelated_section_eye_leaves_a_hand_drawn_crop() {
    let mut s = Session::with_demo();
    constrain(&mut s, true);
    vertical(&mut s, -60.0);
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    s.execute("develop.sectionEnabled", &json!({"section": "light", "enabled": false})).unwrap();
    assert_eq!(crop(&s).rect, Rect::new(0.0, 0.0, 1.0, 1.0), "the Light eye is no warp change");
    s.execute("develop.sectionEnabled", &json!({"section": "geometry", "enabled": false})).unwrap();
    s.execute("develop.sectionEnabled", &json!({"section": "geometry", "enabled": true})).unwrap();
    assert!(fits(&s), "the Geometry eye is one: the crop fits again");
}

fn constrained(s: &Session) -> bool {
    s.develop_of(s.active().unwrap()).unwrap().geometry.constrain_crop
}

/// Issue #4874: Constrain Crop is a command of its own, so a key or a script can turn it on and off
/// without a panel. With no `enabled` it toggles; each run is one undo step.
#[test]
fn the_constrain_crop_command_toggles_and_tightens_the_crop() {
    let mut s = Session::with_demo();
    let full = crop(&s).rect;
    vertical(&mut s, -60.0);
    let on = s.execute("geometry.constrainCrop", &json!({})).unwrap();
    assert_eq!(on["enabled"], true);
    assert!(constrained(&s) && smaller(crop(&s).rect, full) && fits(&s), "{:?}", crop(&s).rect);
    let off = s.execute("geometry.constrainCrop", &json!({})).unwrap();
    assert_eq!(off["enabled"], false);
    assert!(!constrained(&s));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(constrained(&s), "undo turns it back on");
    // a value sets it rather than toggling
    s.execute("geometry.constrainCrop", &json!({"enabled": true})).unwrap();
    assert!(constrained(&s));
    assert!(s.execute("geometry.constrainCrop", &json!({"enabled": "no"})).is_err(), "only true or false");
    assert!(s.execute("geometry.constrainCrop", &json!({"enabled": null})).is_err(), "only omission toggles");
    assert!(constrained(&s), "a refused value changes nothing");
}

/// Issue #7399: Geometry settings that arrive from another photo fit each photo's own crop as an edit of it would, also
/// where Constrain Crop was on already and only the warp is new. A crop that is pasted too, or settings that warp
/// nothing new, leave the crop as it was drawn.
#[test]
fn pasted_and_synced_geometry_fits_each_photos_crop() {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    for command in ["develop.paste", "develop.sync", "develop.pastePrevious"] {
        for already_on in [false, true] {
            let mut s = Session::with_demo();
            let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
            let (a, b) = (ids[0], ids[1]);
            let select = |s: &mut Session, id: lightcraft_catalog::PhotoId| s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            select(&mut s, b);
            constrain(&mut s, already_on);
            select(&mut s, a);
            constrain(&mut s, true);
            vertical(&mut s, -60.0);
            let carry = |s: &mut Session, groups: serde_json::Value| {
                s.selection = crate::Selection::single(a);
                s.execute("develop.copy", &groups).unwrap();
                match command {
                    "develop.sync" => s.selection = crate::Selection { ids: vec![a, b], active: Some(a) },
                    _ => drop(select(s, b)),
                }
                s.execute(command, &groups).unwrap();
                s.selection = crate::Selection::single(b);
            };
            carry(&mut s, json!({"groups": ["geometry"]}));
            assert!(smaller(crop(&s).rect, whole) && fits(&s), "{command}, on before: {already_on}: {:?}", crop(&s).rect);
            // drawn by hand since: the same settings again warp nothing new
            s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
            carry(&mut s, json!({"groups": ["geometry"]}));
            assert_eq!(crop(&s).rect, whole, "{command}: a crop drawn by hand stays");
            // a crop copied with a new warp is the one asked for, also where the photo has the same one already
            vertical(&mut s, 0.0);
            s.selection = crate::Selection::single(a);
            s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
            carry(&mut s, json!({"groups": ["crop", "geometry"]}));
            assert_eq!(s.develop_of(b).unwrap().geometry.vertical, -60.0, "{command}");
            assert_eq!(crop(&s).rect, whole, "{command}: a copied crop stays as copied");
        }
    }
}

/// A lens setting that moves no pixels leaves a crop drawn by hand over the blank corners; one that does fits it again.
#[test]
fn only_lens_settings_that_warp_fit_the_crop() {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    let mut s = Session::with_demo();
    let id = s.active().unwrap().0;
    constrain(&mut s, true);
    vertical(&mut s, -60.0);
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    for control in ["optics.vignetting", "optics.defringePurple"] {
        for params in [json!({"control": control, "value": 10.0}), json!({"ids": [id], "control": control, "value": 12.0})] {
            s.execute("develop.set", &params).unwrap();
            assert_eq!(crop(&s).rect, whole, "{params}");
        }
    }
    // controls that have no effect now: the profile's amount while the profile is off, distortion while Optics is
    let set = |s: &mut Session, control: &str, value: f64| {
        s.execute("develop.set", &json!({"ids": [id], "control": control, "value": value})).unwrap();
    };
    s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": false}}})).unwrap();
    set(&mut s, "optics.profileDistortion", 50.0);
    assert_eq!(crop(&s).rect, whole, "the profile is off");
    s.execute("develop.sectionEnabled", &json!({"section": "optics", "enabled": false})).unwrap();
    set(&mut s, "optics.distortion", 10.0);
    assert_eq!(crop(&s).rect, whole, "the section is off");
    s.execute("develop.sectionEnabled", &json!({"section": "optics", "enabled": true})).unwrap();
    assert!(smaller(crop(&s).rect, whole) && fits(&s), "its eye brings the distortion in: {:?}", crop(&s).rect);
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "optics.distortion", "value": 20.0})).unwrap();
    assert!(smaller(crop(&s).rect, whole) && fits(&s), "{:?}", crop(&s).rect);
}

/// A fraction of a slider's step moves the pixels very little, but is an edit of the warp all the same: a crop drawn by
/// hand over the blank is fitted again.
#[test]
fn a_fractional_warp_change_fits_a_hand_drawn_crop() {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    for (control, value) in [("geometry.offsetY", 25.0), ("optics.distortion", -25.0)] {
        let mut s = Session::with_demo();
        constrain(&mut s, true);
        s.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
        s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
        s.execute("develop.set", &json!({"control": control, "value": value + 0.0003})).unwrap();
        assert!(smaller(crop(&s).rect, whole) && fits(&s), "{control}: {:?}", crop(&s).rect);
    }
}

/// An offset that takes the crop's centre off the photo leaves no centred crop: the stored one moves onto the photo,
/// where the render keeps it, and where no part of it is on the photo it stays as it was asked for.
#[test]
fn an_offset_past_the_crops_centre_moves_the_crop_onto_the_photo() {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().filter(|p| p.width > p.height).take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    s.selection = crate::Selection::single(b);
    constrain(&mut s, true);
    s.selection = crate::Selection::single(a);
    constrain(&mut s, true);
    // half the size and a quarter of the long edge up or down: the photo ends short of the frame's middle
    for (control, value) in [("geometry.scale", 50.0), ("geometry.offsetY", 100.0)] {
        s.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
    }
    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    for id in [a, b] {
        s.selection = crate::Selection::single(id);
        let r = crop(&s).rect;
        // (far more than the render's smallest shrink, 2% of a crop)
        assert!(r.width() > 0.1 && r.height() > 0.1 && fits(&s), "{}: {r:?}", id.0);
    }
    // a crop in a corner the warped photo doesn't reach is not shrunk to a sliver there
    let corner = Rect::new(0.0, 0.0, 0.1, 0.1);
    let at_the_other = Rect::new(0.0, 0.9, 0.1, 1.0);
    for rect in [corner, at_the_other] {
        constrain(&mut s, false);
        s.execute("crop.set", &json!({"rect": [rect.x0, rect.y0, rect.x1, rect.y1]})).unwrap();
        constrain(&mut s, true);
        assert_eq!(crop(&s).rect, rect, "no part of it is on the photo");
    }
    assert!(smaller(corner, whole));
}

/// A DNG's lens warp can keep every point where it is, on its own or by one stage undoing another: its strength is no
/// change of the warp, and a crop drawn by hand stays.
#[test]
fn an_identity_lens_warp_leaves_a_hand_drawn_crop() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, EmbeddedWarpStage, WARP_STAGES};
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    let centre = lightcraft_geom::Point::new(0.5, 0.5);
    let warp = EmbeddedWarp { planes: [[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]; 3], center: centre, radius: 0.6 };
    let plain = EmbeddedLens { warp: Some(warp), ..EmbeddedLens::default() };
    let mut k = [0.0; 19];
    (k[0], k[18]) = (1.0, 1e6);
    let mut stages = [None; WARP_STAGES];
    stages[0] = Some(EmbeddedWarpStage { planes: [k; 3], center: centre, radius: 0.6, reciprocal: true });
    let chain = EmbeddedLens { stages, ..EmbeddedLens::default() };
    // one stage doubles every point's distance from the centre, the other halves it
    k[0] = 2.0;
    for (stage, reciprocal) in stages.iter_mut().zip([false, true]) {
        *stage = Some(EmbeddedWarpStage { planes: [k; 3], center: centre, radius: 0.6, reciprocal });
    }
    let cancelling = EmbeddedLens { stages, ..EmbeddedLens::default() };
    for lens in [plain, chain, cancelling] {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }).unwrap();
        s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": true}}})).unwrap();
        constrain(&mut s, true);
        vertical(&mut s, -60.0);
        s.execute("crop.set", &json!({"rect": [0.0, 0.0, 1.0, 1.0]})).unwrap();
        s.execute("develop.set", &json!({"ids": [id.0], "control": "optics.profileDistortion", "value": 50.0})).unwrap();
        assert_eq!(crop(&s).rect, whole, "{lens:?}");
        s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": false}}})).unwrap();
        assert_eq!(crop(&s).rect, whole, "{lens:?}: nor is turning the profile off");
    }
}

/// The same for commands that edit several photos by id or each from its own value.
#[test]
fn geometry_edits_of_several_photos_fit_each_crop() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    for id in &ids {
        s.selection = crate::Selection::single(*id);
        constrain(&mut s, true);
    }
    let both: Vec<_> = ids.iter().map(|id| id.0).collect();
    for (command, params) in [
        ("develop.set", json!({"ids": both, "control": "geometry.vertical", "value": -40.0})),
        ("develop.quickAdjust", json!({"ids": both, "control": "geometry.vertical", "delta": -20.0})),
    ] {
        let before: Vec<_> = ids.iter().map(|id| s.develop_of(*id).unwrap().crop.geometry.rect).collect();
        s.execute(command, &params).unwrap();
        for (id, before) in ids.iter().zip(before) {
            s.selection = crate::Selection::single(*id);
            assert!(smaller(crop(&s).rect, before) && fits(&s), "{command} on {}: {:?}", id.0, crop(&s).rect);
        }
    }
}
