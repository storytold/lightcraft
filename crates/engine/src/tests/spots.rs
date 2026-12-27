//! Remove tool commands: add (automatic source), select, move target/source, edit, refresh, delete.

use serde_json::json;

use crate::Session;

/// `library.up` / `library.down` (#1171): move by the given number of photos, clamped at the ends.
#[test]
fn up_and_down_move_by_rows_and_stop_at_the_ends() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    assert!(vis.len() >= 6);
    s.selection = crate::Selection::single(vis[0]);
    s.execute("library.down", &json!({"rows": 4})).unwrap();
    assert_eq!(s.selection.active, Some(vis[4]));
    s.execute("library.up", &json!({})).unwrap();
    assert_eq!(s.selection.active, Some(vis[3]), "default is one photo (the filmstrip)");
    s.execute("library.up", &json!({"rows": 99})).unwrap();
    assert_eq!(s.selection.active, Some(vis[0]), "clamped at the first photo");
    s.execute("library.down", &json!({"rows": u64::MAX})).unwrap();
    assert_eq!(s.selection.active, vis.last().copied(), "hostile counts clamp, never overflow");
}

fn spots(s: &Session) -> Vec<lightcraft_develop::Spot> {
    s.develop_of(s.active().unwrap()).unwrap().spots.clone()
}

#[test]
fn spots_select_move_edit_refresh_and_delete() {
    let mut s = Session::with_demo();
    // a remove spot gets a resolved source (a pin to show) and is selected
    let r = s.execute("spot.add", &json!({"points": [[0.4, 0.5]], "size": 0.02})).unwrap();
    assert_eq!(r["index"], 0);
    assert_eq!(r["sourceResolved"], true);
    assert_eq!(s.active_spot, Some(0));
    let src0 = spots(&s)[0].source_offset.expect("automatic source resolved");
    assert!(src0.x.hypot(src0.y) > 0.02, "the source is outside the spot: {src0:?}");
    let r = s.execute("spot.add", &json!({"mode": "clone", "points": [[0.7, 0.3]], "source": [0.1, 0.0]})).unwrap();
    assert_eq!(r["sourceResolved"], true);
    assert_eq!(s.active_spot, Some(1));
    assert_eq!(s.execute("library.state", &json!({})).unwrap()["activeSpot"], 1);
    // select
    s.execute("spot.select", &json!({"index": 0})).unwrap();
    assert_eq!(s.active_spot, Some(0));
    assert!(s.execute("spot.select", &json!({"index": 9})).is_err());
    // move the target (the source follows: its offset is relative), then the source alone
    s.execute("spot.update", &json!({"move": [0.05, -0.1]})).unwrap();
    let sp = &spots(&s)[0];
    assert!((sp.points[0].x - 0.45).abs() < 1e-9 && (sp.points[0].y - 0.4).abs() < 1e-9);
    assert_eq!(sp.source_offset, Some(src0));
    s.execute("spot.update", &json!({"moveSource": [0.01, 0.02]})).unwrap();
    let o = spots(&s)[0].source_offset.unwrap();
    assert!((o.x - src0.x - 0.01).abs() < 1e-9 && (o.y - src0.y - 0.02).abs() < 1e-9);
    // size / feather / opacity of the selected spot (clamped), one undo step each
    s.execute("spot.update", &json!({"size": 0.03, "feather": 20, "opacity": 150})).unwrap();
    let sp = &spots(&s)[0];
    assert_eq!((sp.size, sp.feather, sp.opacity), (0.03, 20.0, 100.0));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(spots(&s)[0].size, 0.02);
    // refresh: a different source, at least a spot radius away
    let before = spots(&s)[0].source_offset.unwrap();
    let r = s.execute("spot.refreshSource", &json!({})).unwrap();
    let after = spots(&s)[0].source_offset.unwrap();
    assert!((after.x - before.x).hypot(after.y - before.y) > 0.01, "{r}");
    // delete the selected spot: the selection clears; deleting before a selected one shifts it
    s.execute("spot.delete", &json!({})).unwrap();
    assert_eq!((spots(&s).len(), s.active_spot), (1, None));
    assert_eq!(spots(&s)[0].mode, lightcraft_develop::SpotMode::Clone);
    assert!(s.execute("spot.delete", &json!({})).is_err(), "nothing selected");
    s.execute("spot.add", &json!({"points": [[0.2, 0.2]], "source": [0.05, 0.0]})).unwrap();
    s.execute("spot.delete", &json!({"index": 0})).unwrap();
    assert_eq!(s.active_spot, Some(0));
    // another photo: no selection
    s.execute("library.next", &json!({})).unwrap();
    assert_eq!(s.active_spot, None);
}

#[test]
fn adding_a_spot_without_a_fixed_source_reports_it_and_saves_the_spot() {
    let mut s = Session::with_demo();
    let r = s.execute("spot.add", &json!({"points": [[-1.0, 0.5]]})).unwrap();
    assert_eq!(r["index"], 0);
    assert_eq!(r["sourceResolved"], false);
    assert_eq!(s.active_spot, Some(0));
    assert!(spots(&s)[0].source_offset.is_none());
}

#[test]
fn a_content_aware_spot_has_no_source() {
    let mut s = Session::with_demo();
    let r = s.execute("spot.add", &json!({"mode": "fill", "points": [[0.4, 0.5]], "size": 0.03})).unwrap();
    assert!(r.get("sourceResolved").is_none());
    let sp = &spots(&s)[0];
    assert_eq!((sp.mode, sp.source_offset), (lightcraft_develop::SpotMode::Fill, None));
    assert_eq!(serde_json::to_value(sp).unwrap()["mode"], "fill");
    assert!(s.execute("spot.update", &json!({"mode": "nonsense"})).is_err());
}

fn target_session() -> Session {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.saveEffect", &json!({"id": 1, "name": "Existing"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
    for x in [0.3, 0.7] {
        s.execute("spot.add", &json!({"points": [[x, 0.5]], "source": [0.1, 0.0]})).unwrap();
    }
    // A rejected command must preserve a redo branch as well as existing undo steps.
    s.execute("mask.rename", &json!({"name": "Temporary"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s
}

fn target_state(s: &Session) -> serde_json::Value {
    let photo = s.catalog.photo(s.active().unwrap()).unwrap();
    json!({
        "develop": photo.develop,
        "history": photo.history,
        "selection": s.selection,
        "activeMask": s.active_mask,
        "activeSpot": s.active_spot,
        "undo": format!("{:?}", s.undo),
        "redo": format!("{:?}", s.redo),
        "commits": s.commits(),
        "effects": s.mask_effects,
        "rememberedEffects": s.mask_tool_effects,
        "journal": s.journal,
        "revision": s.catalog.revision,
    })
}

fn rejects_target(s: &mut Session, command: &str, params: &serde_json::Value) {
    let before = target_state(s);
    let result = s.execute(command, params);
    let after = target_state(s);
    assert!(result.is_err(), "{command} {params} returned {result:?}; state unchanged: {}", before == after);
    assert_eq!(after, before, "{command} {params} changed edits, selection or history on rejection");
    for field in ["id", "component", "index"] {
        if let Some(value) = params.get(field)
            && !value.is_null()
            && value.as_u64().is_none()
        {
            assert!(
                result.unwrap_err().to_string().contains(&format!("`{field}`")),
                "{command} must reject the malformed {field} before doing other work"
            );
            break;
        }
    }
}

fn malformed_targets() -> Vec<serde_json::Value> {
    vec![json!(-1), json!(0.5), json!("1"), json!(true), json!([]), json!({}), json!(u64::MAX)]
}

#[test]
fn malformed_mask_ids_are_rejected_without_changes() {
    let mut s = target_session();
    let commands = [
        ("mask.delete", json!({})),
        ("mask.rename", json!({"name": "Wrong mask"})),
        ("mask.invert", json!({})),
        ("mask.visible", json!({"visible": false})),
        ("mask.duplicate", json!({})),
        ("mask.move", json!({"to": 0})),
        ("mask.adjust", json!({"values": {"exposure": 1.0}})),
        ("mask.update", json!({"shape": {"kind": "brush", "strokes": []}})),
        ("mask.addComponent", json!({"kind": "brush"})),
        ("mask.component", json!({"component": 0, "action": "invert"})),
        ("mask.brushStroke", json!({"points": [[0.5, 0.5]]})),
        ("mask.sampleColor", json!({"x": 0.5, "y": 0.5})),
        ("mask.objectPoint", json!({"x": 0.5, "y": 0.5})),
        ("mask.refineDetail", json!({})),
    ];
    for (command, mut params) in commands {
        for target in malformed_targets().into_iter().chain([json!(4_294_967_297_u64)]) {
            params["id"] = target;
            rejects_target(&mut s, command, &params);
        }
    }
}

#[test]
fn malformed_mask_selection_is_rejected_without_changes() {
    let mut s = target_session();
    for target in malformed_targets().into_iter().filter(|v| !v.is_null()).chain([json!(4_294_967_297_u64)]) {
        rejects_target(&mut s, "mask.select", &json!({"id": target}));
    }
}

#[test]
fn overflowing_mask_id_does_not_wrap_to_an_existing_mask() {
    let mut s = target_session();
    rejects_target(&mut s, "mask.delete", &json!({"id": 4_294_967_297_u64}));
}

#[test]
fn malformed_mask_effect_targets_are_rejected_without_changes() {
    let mut s = target_session();
    for (command, mut params) in [
        ("mask.saveEffect", json!({"name": "Wrong effect"})),
        ("mask.updateEffect", json!({"name": "Existing"})),
        ("mask.applyEffect", json!({"name": "Existing"})),
    ] {
        for target in malformed_targets().into_iter().chain([json!(4_294_967_297_u64)]) {
            params["id"] = target;
            rejects_target(&mut s, command, &params);
        }
    }
    for target in malformed_targets().into_iter().chain([json!([1, -1]), json!([1, null]), json!([1, 4_294_967_297_u64])]) {
        rejects_target(&mut s, "mask.applyEffect", &json!({"name": "Existing", "ids": target}));
    }
}

#[test]
fn mask_effect_targets_preserve_explicit_defaults_and_lists() {
    let mut s = target_session();
    s.execute("mask.saveEffect", &json!({"id": 1, "name": "Explicit"})).unwrap();
    assert_eq!(s.mask_effects.last().unwrap().adjust.exposure, 0.0);
    for (name, target) in [("Omitted", json!({})), ("Null", json!({"id": null}))] {
        let mut params = target;
        params["name"] = json!(name);
        s.execute("mask.saveEffect", &params).unwrap();
        assert_eq!(s.mask_effects.last().unwrap().adjust.exposure, 1.0);
        params["name"] = json!("Existing");
        s.execute("mask.updateEffect", &params).unwrap();
        assert_eq!(s.mask_effects[0].adjust.exposure, 1.0);
    }
    s.execute("mask.updateEffect", &json!({"id": 1, "name": "Existing"})).unwrap();
    assert_eq!(s.mask_effects[0].adjust.exposure, 0.0);
    for mut params in [json!({}), json!({"id": null}), json!({"ids": null})] {
        s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
        params["name"] = json!("Existing");
        s.execute("mask.applyEffect", &params).unwrap();
        assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks[1].adjust.exposure, 0.0);
    }
    s.execute("mask.adjust", &json!({"id": 1, "values": {"exposure": 1.0}})).unwrap();
    s.execute("mask.adjust", &json!({"id": 2, "values": {"exposure": 2.0}})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Existing", "ids": [1, 2]})).unwrap();
    assert!(s.develop_of(s.active().unwrap()).unwrap().masks.iter().all(|m| m.adjust.exposure == 0.0));
    rejects_target(&mut s, "mask.applyEffect", &json!({"name": "Existing", "ids": []}));
}

#[test]
fn malformed_mask_components_are_rejected_without_changes() {
    let mut s = target_session();
    for (command, mut params) in [
        ("mask.update", json!({"shape": {"kind": "brush", "strokes": []}})),
        ("mask.component", json!({"action": "invert"})),
        ("mask.sampleColor", json!({"x": 0.5, "y": 0.5})),
        ("mask.refineDetail", json!({})),
    ] {
        for target in malformed_targets().into_iter().chain([json!(4_294_967_296_u64)]) {
            params["component"] = target;
            rejects_target(&mut s, command, &params);
        }
    }
}

#[test]
fn malformed_spot_indices_are_rejected_without_changes() {
    let mut s = target_session();
    for (command, mut params) in [("spot.delete", json!({})), ("spot.update", json!({"size": 0.1})), ("spot.refreshSource", json!({}))] {
        for target in malformed_targets().into_iter().chain([json!(4_294_967_296_u64)]) {
            params["index"] = target;
            rejects_target(&mut s, command, &params);
        }
    }
}

#[test]
fn malformed_spot_selection_is_rejected_without_changes() {
    let mut s = target_session();
    for target in malformed_targets().into_iter().filter(|v| !v.is_null()).chain([json!(4_294_967_296_u64)]) {
        rejects_target(&mut s, "spot.select", &json!({"index": target}));
    }
}

#[test]
fn mask_and_spot_targets_preserve_explicit_defaults_and_selection_clearing() {
    use lightcraft_develop::MaskShape;
    let mut s = target_session();
    for target in [json!({}), json!({"id": null})] {
        let mut params = target;
        params["name"] = json!("Selected mask");
        s.execute("mask.rename", &params).unwrap();
        assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks[1].name, "Selected mask");
    }
    s.execute("mask.rename", &json!({"id": 1, "name": "Explicit mask"})).unwrap();
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks[0].name, "Explicit mask");
    assert_eq!(s.active_mask, Some(2));
    for params in [json!({"shape": {"kind": "brush", "strokes": []}}), json!({"component": null, "shape": {"kind": "brush", "strokes": []}})] {
        s.execute("mask.update", &params).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        assert!(matches!(d.masks[1].components[0].shape, MaskShape::Brush { .. }));
        assert!(matches!(d.masks[1].components[1].shape, MaskShape::ColorRange { .. }));
    }
    s.execute("mask.update", &json!({"id": 1, "component": 0, "shape": {"kind": "sky"}})).unwrap();
    assert!(matches!(s.develop_of(s.active().unwrap()).unwrap().masks[0].components[0].shape, MaskShape::Sky));
    for params in [json!({"points": [[0.2, 0.2]]}), json!({"id": null, "points": [[0.4, 0.4]]})] {
        s.execute("mask.brushStroke", &params).unwrap();
    }
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks.len(), 2);
    for params in [json!({"x": 0.5, "y": 0.5}), json!({"component": null, "x": 0.5, "y": 0.5})] {
        s.execute("mask.sampleColor", &params).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        let MaskShape::ColorRange { samples, .. } = &d.masks[1].components[1].shape else { panic!("color range") };
        assert_eq!(samples.len(), 1);
    }
    for params in [json!({"size": 0.04}), json!({"index": null, "size": 0.04})] {
        s.execute("spot.update", &params).unwrap();
        assert_eq!(spots(&s)[1].size, 0.04);
    }
    s.execute("spot.update", &json!({"index": 0, "size": 0.03})).unwrap();
    assert_eq!(spots(&s)[0].size, 0.03);
    assert_eq!(s.active_spot, Some(1));
    rejects_target(&mut s, "mask.component", &json!({"component": null, "action": "delete"}));
    for params in [json!({"id": null}), json!({})] {
        s.execute("mask.select", &json!({"id": 1})).unwrap();
        assert_eq!(s.active_mask, Some(1));
        s.execute("mask.select", &params).unwrap();
        assert_eq!(s.active_mask, None);
    }
    for params in [json!({"index": null}), json!({})] {
        s.execute("spot.select", &json!({"index": 0})).unwrap();
        assert_eq!(s.active_spot, Some(0));
        s.execute("spot.select", &params).unwrap();
        assert_eq!(s.active_spot, None);
    }
    rejects_target(&mut s, "mask.delete", &json!({}));
    rejects_target(&mut s, "spot.delete", &json!({}));
    // An omitted mask still creates a brush mask when no mask is selected.
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]]})).unwrap();
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks.len(), 3);
}

/// Deleting a mask other than the selected one (the Masks list's right-click ▸ Delete Mask passes its id) moved the
/// selection onto the last mask; only deleting the selected mask moves it.
#[test]
fn deleting_another_mask_keeps_the_selection() {
    let mut s = Session::with_demo();
    for _ in 0..5 {
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    }
    let ids: Vec<u32> = s.develop_of(s.active().unwrap()).unwrap().masks.iter().map(|m| m.id).collect();
    let &[a, b, c, d, e] = ids.as_slice() else { panic!("five masks: {ids:?}") };
    assert_eq!(s.active_mask, Some(e));
    s.execute("mask.delete", &json!({"id": a})).unwrap();
    assert_eq!(s.active_mask, Some(e), "the selected last mask stays selected");
    s.execute("mask.select", &json!({"id": b})).unwrap();
    s.execute("mask.delete", &json!({"id": d})).unwrap();
    assert_eq!(s.active_mask, Some(b), "the selected first mask stays selected");
    s.execute("mask.select", &json!({"id": null})).unwrap();
    s.execute("mask.delete", &json!({"id": c})).unwrap();
    assert_eq!(s.active_mask, None, "no selection stays no selection");
    // deleting the selected mask still selects the last one left
    s.execute("mask.select", &json!({"id": b})).unwrap();
    s.execute("mask.delete", &json!({})).unwrap();
    assert_eq!(s.active_mask, Some(e));
}

/// A brushed stroke recorded a point per frame (issue #2359): stationary repeats and points closer than a
/// quarter of the size collapse, the ends stay, and a click is still one point.
#[test]
fn spot_add_thins_a_stroke_to_a_quarter_of_the_size() {
    let mut s = Session::with_demo();
    let size = 0.04;
    // 60 samples along x (a point every 0.001), with 5 stationary repeats at the start and end
    let mut pts: Vec<[f64; 2]> = vec![[0.3, 0.5]; 5];
    pts.extend((0..60).map(|i| [0.3 + 0.001 * f64::from(i), 0.5]));
    pts.extend(vec![[0.359, 0.5]; 5]);
    s.execute("spot.add", &json!({"mode": "heal", "points": pts, "size": size, "source": [0.1, 0.0]})).unwrap();
    let p = spots(&s)[0].points.clone();
    // the demo photo's shape decides how far a quarter of the size is along x
    let dims = {
        let ph = s.catalog.photo(s.active().unwrap()).unwrap();
        let (w, h) = (f64::from(ph.width), f64::from(ph.height));
        if ph.develop.orientation.swaps_axes() { (h, w) } else { (w, h) }
    };
    let long = dims.0.max(dims.1);
    let steps = 0.059 * dims.0 / long / (size / 4.0);
    assert!((p.len() as f64 - (steps + 1.0)).abs() <= 2.0, "a stroke of {steps:.1} spacings is about {} points, got {p:?}", steps + 1.0);
    assert!(p.len() < 20, "60 samples and 10 repeats collapse: {}", p.len());
    assert_eq!((p[0].x, p[0].y), (0.3, 0.5), "first point kept");
    assert!((p.last().unwrap().x - 0.359).abs() < 1e-9, "last point kept: {p:?}");
    // the spacing counts in long-edge units, so no two neighbours are closer than size/4 (bar the last)
    for w in p.windows(2).take(p.len().saturating_sub(2)) {
        let d = ((w[1].x - w[0].x) * dims.0 / long).hypot((w[1].y - w[0].y) * dims.1 / long);
        assert!(d >= size / 4.0 - 1e-12, "spacing {d} between {w:?}");
    }
    // a click and a held click stay one point
    s.execute("spot.add", &json!({"points": [[0.5, 0.5]], "size": size, "source": [0.1, 0.0]})).unwrap();
    assert_eq!(spots(&s)[1].points.len(), 1);
    s.execute("spot.add", &json!({"points": [[0.5, 0.5], [0.5, 0.5], [0.5001, 0.5]], "size": size, "source": [0.1, 0.0]})).unwrap();
    assert_eq!(spots(&s)[2].points.len(), 1, "a jitter below the spacing is the same spot");
}

/// A stroke across the whole photo: its box is the whole photo.
fn whole_stroke() -> lightcraft_develop::Spot {
    lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 1.0)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.02, 0.0)),
        ..Default::default()
    }
}

fn set_spots(s: &mut Session, spots: Vec<lightcraft_develop::Spot>, crop: Option<lightcraft_geom::Rect>) {
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots = spots;
    if let Some(r) = crop {
        d.crop.geometry.rect = r;
    }
    s.set_develop(id, d, "spots").unwrap();
}

/// spot.add refuses a spot that would pass the area a photo's spots render (it would not render), and adds one that
/// fits (#2556).
#[test]
fn spot_add_refuses_a_spot_past_the_area_limit() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    set_spots(&mut s, vec![whole_stroke(); 1000], None);
    let (fit, left_out) = s.spots_rendered(id, &s.develop_of(id).unwrap());
    assert!(fit > 1 && left_out > 0, "{fit} {left_out}");
    // a spot no larger than a stroke fits after one stroke fewer than fit
    set_spots(&mut s, vec![whole_stroke(); fit - 1], None);
    let small = json!({"points": [[0.4, 0.5]], "size": 0.02, "source": [0.05, 0.0]});
    s.execute("spot.add", &small).unwrap();
    assert_eq!(s.spots_rendered(id, &s.develop_of(id).unwrap()), (fit, 0), "the spot that fits renders");
    set_spots(&mut s, vec![whole_stroke(); fit + 1], None);
    let before = spots(&s);
    let refused = s.execute("spot.add", &small).expect_err("a spot past the limit is refused");
    // (of its own kind, for a frontend that says why; in the words of any refused parameters)
    assert_eq!(refused.kind(), crate::ErrorKind::SpotLimit, "{refused}");
    assert!(refused.to_string().starts_with("invalid parameters for `spot.add`: "), "{refused}");
    assert_eq!(spots(&s), before);
}

/// The limit is measured in the crop, which a render scales up to the output: spots that fit uncropped are past it
/// at a tight crop that each of them covers, and a spot added there is refused (#2556).
#[test]
fn spot_add_measures_the_limit_in_the_crop() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // spots that each cover a 10% crop about the centre
    let dot = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.5, 0.5)],
        size: 0.025,
        source_offset: Some(lightcraft_geom::Point::new(0.2, 0.0)),
        ..Default::default()
    };
    let list = vec![dot; 400];
    let add = json!({"points": [[0.5, 0.5]], "size": 0.02, "source": [0.2, 0.0]});
    set_spots(&mut s, list.clone(), None);
    s.execute("spot.add", &add).unwrap();
    set_spots(&mut s, list, Some(lightcraft_geom::Rect::new(0.45, 0.45, 0.55, 0.55)));
    assert!(s.spots_rendered(id, &s.develop_of(id).unwrap()).1 > 0, "the crop is full");
    assert!(s.execute("spot.add", &add).is_err());
}

/// spot.update refuses a change that would leave out spots that render now, as spot.add refuses a spot that would not
/// render; a change that keeps them all goes through (#2556).
#[test]
fn spot_update_refuses_a_change_that_leaves_spots_out() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let dot = |size: f64| lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.5, 0.5)],
        size,
        source_offset: Some(lightcraft_geom::Point::new(0.1, 0.0)),
        ..Default::default()
    };
    // a small spot first, then strokes and small spots until no other small one would fit
    set_spots(&mut s, vec![dot(0.02)], None);
    let view = s.spot_view(id, &s.develop_of(id).unwrap());
    let mut list = vec![dot(0.02)];
    let mut total = dot(0.02).area_in(&view);
    for spot in [whole_stroke(), dot(0.02)] {
        while total + spot.area_in(&view) <= lightcraft_develop::MAX_SPOT_AREA {
            total += spot.area_in(&view);
            list.push(spot.clone());
        }
    }
    set_spots(&mut s, list, None);
    let all = spots(&s).len();
    assert_eq!(s.spots_rendered(id, &s.develop_of(id).unwrap()), (all, 0));
    s.execute("spot.update", &json!({"index": 0, "feather": 20})).unwrap();
    let before = spots(&s);
    let refused = s.execute("spot.update", &json!({"index": 0, "size": 0.25})).expect_err("growing the first spot leaves the last out");
    assert_eq!(refused.kind(), crate::ErrorKind::SpotLimit, "{refused}");
    assert_eq!(spots(&s), before);
    // another refusal is not the limit's
    let stale = s.execute("spot.update", &json!({"index": all, "size": 0.02})).expect_err("no spot at that index");
    assert_eq!(stale.kind(), crate::ErrorKind::BadParams, "{stale}");
}

/// Spots past the limit that came in without a command (a sidecar, paste, sync or preset) are counted where automation
/// reads the photo (#2556).
#[test]
fn photo_inspect_counts_the_spots_left_out() {
    let mut s = Session::with_demo();
    for n in [3u64, 1000] {
        set_spots(&mut s, vec![whole_stroke(); n as usize], None);
        let v = s.execute("photo.inspect", &json!({})).unwrap();
        let (rendered, left_out) = (v["renderedSpots"].as_u64().unwrap(), v["spotsLeftOut"].as_u64().unwrap());
        assert_eq!(rendered + left_out, n);
        assert_eq!(left_out > 0, n == 1000, "{n}: {rendered} render");
    }
}

/// A render leaves out the spots the catalog's commands count as left out when its decode finds a lens correction the
/// catalog's record doesn't hold (the original replaced by one with its own correction): it corrects the pixels with
/// the decode's, and measures the spots on the catalog's facts, as `spot.add` and `photo.inspect` do (#2556).
#[test]
fn a_render_leaves_out_the_spots_the_catalog_counts_whatever_lens_its_decode_finds() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, LensSource};
    let s = Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.embedded_lens.is_none() && p.width > 0 && p.height > 0);
    // dots about the centre: each counts its share of a crop the correction narrows, so it counts more when narrowed
    let dot = lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.5, 0.5)],
        size: 0.02,
        source_offset: Some(lightcraft_geom::Point::new(0.1, 0.0)),
        ..Default::default()
    };
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.optics.lens_profile = true;
    d.spots = vec![dot; 12_000];
    let file_lens = EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, 0.3, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() }),
        source: LensSource::File,
        ..Default::default()
    };
    let (fit, left_out) = s.spots_rendered(id, &d);
    assert!(fit > 0 && left_out > 0, "{fit} {left_out}");
    // (measured with the decode's correction instead, fewer would render: the two must not be mixed)
    let on_decoded =
        lightcraft_develop::rendered_spots(&d.spots, &lightcraft_pipeline::spots::view(&d, p.width as usize, p.height as usize, Some(&file_lens)));
    assert!(on_decoded < fit, "{on_decoded} of {fit}");
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(300, 200));
    let decoded = crate::media::DecodedSource::new(
        img.clone(),
        Some(lightcraft_pipeline::SourceInfo { lens: Some(file_lens), raw: true, ..Default::default() }),
    );
    let info = decoded.info_or(crate::media::source_info(&p));
    assert_eq!(info.lens, Some(file_lens), "the render corrects with the decode's lens");
    for req in [lightcraft_pipeline::RenderRequest::fit(300, 200), lightcraft_pipeline::RenderRequest::fit(60, 40)] {
        let plan = lightcraft_pipeline::plan(&img, &info, &d, &req);
        assert_eq!(plan.settings.spots.len(), fit, "the spots the catalog counts render");
    }
}
