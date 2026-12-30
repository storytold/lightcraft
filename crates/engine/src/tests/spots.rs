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

/// A spot command that names its photo with `id` edits that photo, whatever is active, so a script's spots no longer
/// land on a photo the user clicked between two calls (#5834). The active photo's spots and selected spot stay as
/// they were.
#[test]
fn spot_commands_act_on_the_photo_id_names_whatever_is_active() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let (a, b) = (vis[0], vis[1]);
    s.selection = crate::Selection::single(b);
    s.execute("spot.add", &json!({"points": [[0.2, 0.2]], "source": [0.05, 0.0]})).unwrap();
    let on = |s: &Session, id| s.develop_of(id).unwrap().spots.clone();
    let (b_spots, b_selected) = (on(&s, b), s.active_spot);
    assert_eq!((b_spots.len(), b_selected), (1, Some(0)));

    let r = s.execute("spot.add", &json!({"id": a.0, "mode": "heal", "points": [[0.4, 0.5]], "size": 0.02})).unwrap();
    assert_eq!((&r["index"], &r["sourceResolved"]), (&json!(0), &json!(true)));
    assert_eq!(on(&s, a).len(), 1, "the spot is on the named photo");
    assert!(on(&s, a)[0].source_offset.is_some(), "with its automatic source");
    assert!(s.execute("spot.update", &json!({"id": a.0, "size": 0.03})).is_err(), "the selected spot is the active photo's");
    s.execute("spot.update", &json!({"id": a.0, "index": 0, "size": 0.03})).unwrap();
    assert_eq!(on(&s, a)[0].size, 0.03);
    let source = on(&s, a)[0].source_offset;
    s.execute("spot.refreshSource", &json!({"id": a.0, "index": 0})).unwrap();
    assert_ne!(on(&s, a)[0].source_offset, source);
    assert!(s.execute("spot.select", &json!({"id": a.0, "index": 0})).is_err(), "only the active photo's spots are selected");
    assert_eq!((on(&s, b), s.active_spot, s.active()), (b_spots.clone(), b_selected, Some(b)), "the active photo is untouched");
    s.execute("spot.delete", &json!({"id": a.0, "index": 0})).unwrap();
    assert!(on(&s, a).is_empty());
    // a spot without a source is saved and said on a named photo too, and a fill needs none
    let r = s.execute("spot.add", &json!({"id": a.0, "points": [[-1.0, 0.5]]})).unwrap();
    assert_eq!((&r["index"], &r["sourceResolved"], on(&s, a)[0].source_offset), (&json!(0), &json!(false), None));
    let r = s.execute("spot.add", &json!({"id": a.0, "mode": "fill", "points": [[0.4, 0.5]]})).unwrap();
    assert_eq!((&r["index"], r.get("sourceResolved")), (&json!(1), None));
    assert_eq!((on(&s, b), s.active_spot), (b_spots, b_selected));
    for _ in 0..2 {
        s.execute("spot.delete", &json!({"id": a.0, "index": 0})).unwrap();
    }

    // with no active photo, a named one is still edited; an unknown one is refused
    s.selection = Default::default();
    s.execute("spot.add", &json!({"id": a.0, "points": [[0.4, 0.5]], "source": [0.05, 0.0]})).unwrap();
    assert_eq!(on(&s, a).len(), 1);
    assert!(s.execute("spot.add", &json!({"id": u64::MAX, "points": [[0.4, 0.5]]})).is_err());

    // `ids` names photos for other commands; here it is refused rather than falling back to the active photo
    s.selection = crate::Selection::single(b);
    let before = (on(&s, a), on(&s, b), s.active_spot);
    for (command, params) in [
        ("spot.add", json!({"ids": [a.0], "points": [[0.4, 0.5]], "source": [0.05, 0.0]})),
        ("spot.update", json!({"ids": [a.0], "index": 0, "size": 0.03})),
        ("spot.refreshSource", json!({"ids": [a.0], "index": 0})),
        ("spot.delete", json!({"ids": [a.0], "index": 0})),
        ("spot.select", json!({"ids": [a.0], "index": 0})),
    ] {
        assert!(s.execute(command, &params).is_err(), "{command} with `ids` is refused");
    }
    assert_eq!((on(&s, a), on(&s, b), s.active_spot), before);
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

/// Another session's or an older edit's spot, on the corrected frame.
fn old_spot() -> lightcraft_develop::Spot {
    let points = vec![lightcraft_geom::Point::new(0.3, 0.35)];
    lightcraft_develop::Spot { points, source_offset: Some(lightcraft_geom::Point::new(0.1, 0.05)), on_photo: false, ..Default::default() }
}

/// #7431: a perspective change moves a spot in the picture and not on the photo, in a drag as in one edit, and spot.list
/// gives its place in the picture, which spot.add takes.
#[test]
fn a_spot_keeps_its_place_on_the_photo_and_is_listed_where_the_picture_shows_it() {
    let mut s = Session::with_demo();
    let listed = |s: &mut Session| s.execute("spot.list", &json!({})).unwrap()["spots"][0].clone();
    s.begin_interaction("Edit").unwrap();
    s.execute("spot.add", &json!({"points": [[0.3, 0.35]], "source": [0.1, 0.05]})).unwrap();
    let on_photo = spots(&s);
    assert_eq!(listed(&mut s)["points"], json!([[0.3, 0.35]]));
    s.execute("develop.set", &json!({"control": "geometry.vertical", "value": 40.0})).unwrap();
    assert_eq!(spots(&s), on_photo, "while it is previewed");
    s.end_interaction().unwrap();
    assert_eq!(spots(&s), on_photo);
    let shown = listed(&mut s);
    assert_ne!(shown["points"], json!([[0.3, 0.35]]));
    s.execute("spot.add", &json!({"points": shown["points"], "source": shown["source"]})).unwrap();
    let both = spots(&s);
    assert!(both[0].points[0].dist(both[1].points[0]) < 1e-6, "{both:?}");
}

/// A spot whose source the lens correction shows nowhere is kept as it was made, whatever is done to it or another spot
/// meanwhile, and is where it was once the correction is gone.
#[test]
fn a_spot_without_its_source_in_the_picture_is_kept_through_other_edits() {
    let mut s = Session::with_demo();
    let listed = |s: &mut Session| s.execute("spot.list", &json!({})).unwrap()["spots"][0].clone();
    let distort = |s: &mut Session, by: f64| s.execute("develop.set", &json!({"control": "optics.distortion", "value": by})).unwrap();
    s.execute("spot.add", &json!({"mode": "clone", "points": [[0.5, 0.5]], "source": [-0.46, -0.46]})).unwrap();
    s.execute("spot.add", &json!({"mode": "clone", "points": [[0.6, 0.5]], "source": [0.1, 0.0]})).unwrap();
    let (made, shown) = (spots(&s), listed(&mut s));
    distort(&mut s, 100.0);
    assert_eq!(listed(&mut s)["points"], json!([]));
    s.execute("spot.update", &json!({"index": 1, "move": [0.05, 0.02]})).unwrap();
    assert_ne!(spots(&s)[1], made[1]);
    assert_eq!(spots(&s)[0], made[0]);
    for key in ["move", "moveSource"] {
        assert!(s.execute("spot.update", &json!({"index": 0, key: [0.02, 0.0]})).is_err(), "{key}");
    }
    assert!(s.execute("spot.refreshSource", &json!({"index": 0})).is_err());
    s.execute("spot.update", &json!({"index": 0, "opacity": 60.0})).unwrap();
    let now = spots(&s).swap_remove(0);
    assert_eq!((&now.points, now.source_offset, now.on_photo), (&made[0].points, made[0].source_offset, true));
    distort(&mut s, 0.0);
    let back = listed(&mut s);
    assert_eq!((&back["points"], &back["source"]), (&shown["points"], &shown["source"]));
}

/// A drag that is given up or changes nothing leaves a photo with old spots as it was.
#[test]
fn a_drag_that_changes_nothing_leaves_old_spots_alone() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut old = (*s.develop_of(id).unwrap()).clone();
    old.geometry.vertical = 40.0;
    old.spots = vec![old_spot()];
    s.catalog
        .apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(old.clone()), label: "Old".into(), edited: None })
        .unwrap();
    for cancel in [true, false] {
        s.begin_interaction("Exposure").unwrap();
        assert!(spots(&s)[0].on_photo);
        if cancel {
            s.cancel_interaction().unwrap()
        } else {
            s.end_interaction().unwrap()
        }
        assert_eq!(*s.develop_of(id).unwrap(), old, "cancel: {cancel}");
    }
}

/// An automatic Upright that comes without its correction, as from Sync or a preset, is worked out for a photo with spots:
/// what lists and edits them has to know where the picture shows them.
#[test]
fn an_upright_mode_alone_is_worked_out_for_a_photo_with_spots() {
    use lightcraft_develop::Upright;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let set = |s: &mut Session| {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        (d.geometry.upright, d.geometry.upright_transform) = (Upright::Auto, None);
        s.set_develop(id, d, "Sync").unwrap();
        s.develop_of(id).unwrap().geometry.upright_transform.is_some()
    };
    assert!(!set(&mut s), "the render does it for others");
    s.execute("develop.reset", &json!({})).unwrap();
    s.execute("spot.add", &json!({"points": [[0.3, 0.35]], "source": [0.1, 0.05]})).unwrap();
    assert!(set(&mut s));
}

/// A library with one photo: straight lines, photographed with a camera held askew.
fn askew(dir: &super::TestDir) -> Session {
    let (sin, cos) = 3.5_f64.to_radians().sin_cos();
    let img = lightcraft_raster::Rgba8::from_fn(720, 480, |x, y| {
        let (x, y) = (x as f64 - 360.0, y as f64 - 240.0);
        let from_line = |at: f64| (at.rem_euclid(48.0) - 24.0).abs();
        let near = from_line(x * cos - y * sin).min(from_line(x * sin + y * cos));
        let v = (40.0 + near.min(3.0) * 60.0) as u8;
        [v, v, v, 255]
    });
    let file = dir.join("lines.png");
    std::fs::write(&file, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    s
}

/// A paste can bring a spot equal to one the photo has. It then goes where the pasted settings show it, like any other
/// pasted spot, and the photo's own stays on its content.
#[test]
fn a_pasted_spot_equal_to_the_photos_own_is_placed_by_the_pasted_settings() {
    let dir = super::TestDir::new("spot-upright-equal");
    let mut s = askew(&dir);
    let id = s.active().unwrap();
    let mut old = (*s.develop_of(id).unwrap()).clone();
    old.spots = vec![old_spot()];
    let mut edited = old.clone();
    (edited.geometry.upright, edited.geometry.upright_transform, edited.geometry.scale) = (lightcraft_develop::Upright::Level, None, 120.0);
    for pasted in [true, false] {
        let op = lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(old.clone()), label: "Old".into(), edited: None };
        s.catalog.apply(op).unwrap();
        let supplied = crate::Supplied { spots: pasted, ..Default::default() };
        let op = s.develop_op_supplied(id, edited.clone(), "Paste", supplied).unwrap();
        s.commit("Paste", op).unwrap();
        assert!(spots(&s)[0].on_photo);
        let shown = s.spots_on_frame(id, &s.develop_of(id).unwrap())[0].points[0];
        let place = if pasted { shown } else { spots(&s)[0].points[0] };
        assert!(place.dist(old_spot().points[0]) < 1e-3, "pasted: {pasted}, {place:?}");
    }
}

/// A spot of a photo whose automatic Upright has no correction yet, just added or from before, goes on the photo where the
/// corrected picture shows it, whatever the edit that puts it there changes besides.
#[test]
fn a_spot_under_an_upright_mode_alone_keeps_its_place_on_the_photo() {
    use lightcraft_develop::{DevelopSettings, Upright};
    let dir = super::TestDir::new("spot-upright-alone");
    let mut s = askew(&dir);
    let id = s.active().unwrap();
    let mut start = (*s.develop_of(id).unwrap()).clone();
    (start.geometry.upright, start.geometry.upright_transform) = (Upright::Level, None);
    let exposure = |d: &mut DevelopSettings| d.light.exposure = 0.5;
    let vertical = |d: &mut DevelopSettings| d.geometry.vertical = 40.0;
    let off = |d: &mut DevelopSettings| d.geometry.upright = Upright::Off;
    let mut places = Vec::new();
    for drag in [false, true] {
        for (added, edit) in
            [(true, &exposure as &dyn Fn(&mut DevelopSettings)), (true, &vertical), (false, &exposure), (false, &vertical), (false, &off)]
        {
            let mut d = start.clone();
            d.spots = if added { Vec::new() } else { vec![old_spot()] };
            let op = lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Old".into(), edited: None };
            s.catalog.apply(op).unwrap();
            if drag {
                s.begin_interaction("Edit").unwrap();
            }
            if added {
                s.execute("spot.add", &json!({"points": [[0.3, 0.35]], "source": [0.1, 0.05]})).unwrap();
            }
            let mut d = (*s.develop_of(id).unwrap()).clone();
            edit(&mut d);
            s.set_develop(id, d, "Edit").unwrap();
            if drag {
                s.end_interaction().unwrap();
            }
            assert!(spots(&s)[0].on_photo, "drag: {drag}, added: {added}");
            places.push(spots(&s)[0].points[0]);
        }
    }
    assert!(places[0].dist(old_spot().points[0]) > 1e-3, "the photo gets a correction: {places:?}");
    assert!(places.iter().all(|p| p.dist(places[0]) < 1e-6), "{places:?}");
}

/// The same in a drag, where a spot is moved before the drag is stored: it ends up where the drag showed it.
#[test]
fn a_spot_moved_in_a_drag_that_brings_an_upright_mode_stays_where_it_was_put() {
    let dir = super::TestDir::new("spot-upright-drag");
    let mut s = askew(&dir);
    let id = s.active().unwrap();
    s.execute("spot.add", &json!({"points": [[0.1, 0.15]], "source": [0.1, 0.05]})).unwrap();
    let shown = |s: &Session| s.spots_on_frame(id, &s.develop_of(id).unwrap())[0].points[0];
    let plain = shown(&s);
    s.begin_interaction("Sync").unwrap();
    s.execute("develop.merge", &json!({"settings": {"geometry": {"upright": "level"}}})).unwrap();
    let corrected = shown(&s);
    assert!(plain.dist(corrected) > 1e-3, "the photo gets a correction: {plain:?} {corrected:?}");
    s.execute("spot.update", &json!({"index": 0, "move": [0.05, 0.02]})).unwrap();
    let moved = shown(&s);
    s.end_interaction().unwrap();
    assert!(moved.dist(lightcraft_geom::Point::new(corrected.x + 0.05, corrected.y + 0.02)) < 1e-6, "{corrected:?} {moved:?}");
    assert!(moved.dist(shown(&s)) < 1e-6);
}
