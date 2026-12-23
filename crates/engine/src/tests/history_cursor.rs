//! Feature: the History panel has a cursor. Going to a step loads its settings without adding a
//! step; later steps stay listed until a new edit drops them; undo/redo stay coherent.

use serde_json::json;

use crate::Session;

fn exposure(s: &Session) -> f64 {
    s.develop_of(s.active().unwrap()).unwrap().light.exposure
}

fn list(s: &mut Session) -> (usize, Option<usize>) {
    let h = s.execute("history.list", &json!({})).unwrap();
    (h["history"].as_array().unwrap().len(), h["cursor"].as_u64().map(|c| c as usize))
}

/// A demo session with three exposure edits (1, 2, 3) as its latest History steps.
fn three_edits() -> (Session, usize) {
    let mut s = Session::with_demo();
    for v in [1.0, 2.0, 3.0] {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": v})).unwrap();
    }
    let (n, cursor) = list(&mut s);
    assert_eq!(cursor, Some(n - 1), "the cursor starts at the latest step");
    (s, n)
}

#[test]
fn going_back_adds_no_step_and_forward_returns() {
    let (mut s, n) = three_edits();
    s.execute("history.restore", &json!({"index": n - 3})).unwrap();
    assert_eq!(exposure(&s), 1.0);
    assert_eq!(list(&mut s), (n, Some(n - 3)), "no new step; later steps kept");
    s.execute("history.next", &json!({})).unwrap();
    assert_eq!(exposure(&s), 2.0);
    s.execute("history.restore", &json!({"index": n - 1})).unwrap();
    assert_eq!(exposure(&s), 3.0);
    assert_eq!(list(&mut s), (n, Some(n - 1)));
    assert!(s.execute("history.next", &json!({})).is_err(), "nothing after the latest step");
    s.execute("history.previous", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (2.0, (n, Some(n - 2))));
    assert!(s.execute("history.restore", &json!({"index": n})).is_err());
    assert!(s.execute("history.restore", &json!({"index": -1})).is_err());
}

#[test]
fn a_new_edit_behind_the_end_drops_the_later_steps() {
    let (mut s, n) = three_edits();
    s.execute("history.restore", &json!({"index": n - 3})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -1.0})).unwrap();
    assert_eq!(list(&mut s), (n - 1, Some(n - 2)), "steps 2 and 3 dropped, the new one appended");
    assert_eq!(exposure(&s), -1.0);
    // undo brings the dropped steps and the cursor back
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (1.0, (n, Some(n - 3))));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (-1.0, (n - 1, Some(n - 2))));
}

#[test]
fn undo_and_redo_move_the_cursor_with_the_settings() {
    let (mut s, n) = three_edits();
    s.execute("history.restore", &json!({"index": n - 3})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (3.0, (n, Some(n - 1))), "undoing a step move");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (1.0, (n, Some(n - 3))));
}

#[test]
fn clearing_history_resets_the_cursor() {
    let (mut s, n) = three_edits();
    s.execute("history.restore", &json!({"index": n - 2})).unwrap();
    s.execute("history.clear", &json!({})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (2.0, (1, Some(0))));
    assert_eq!(s.catalog.photo(s.active().unwrap()).unwrap().history_cursor, None);
}

#[test]
fn the_cursor_survives_the_op_log_and_old_catalogs_load_at_the_end() {
    let mut s = Session::with_demo();
    let snap = s.catalog.to_snapshot();
    let _ = s.drain_log();
    for v in [1.0, 2.0] {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": v})).unwrap();
    }
    let (n, _) = list(&mut s);
    s.execute("history.restore", &json!({"index": n - 2})).unwrap();
    let log: String = s.drain_log().iter().map(lightcraft_catalog::Catalog::op_to_log_line).collect();
    let mut c = lightcraft_catalog::Catalog::from_snapshot(&snap).unwrap();
    c.replay(&log).unwrap();
    assert_eq!(c.to_snapshot(), s.catalog.to_snapshot());
    let id = s.active().unwrap();
    assert_eq!(c.photo(id).unwrap().history_cursor, Some(n - 2));
    // a photo written before the cursor existed has no `history_cursor` key: at the latest step
    let mut v = serde_json::to_value(c.photo(id).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("history_cursor");
    let old: lightcraft_catalog::Photo = serde_json::from_value(v).unwrap();
    assert_eq!((old.history_cursor, old.history_index()), (None, Some(n - 1)));
}

/// A negative `index` must be an error on every indexed command, not element 0 (`-1.0 as usize`
/// saturates to 0): `history.restore` guards it, `version.*` (and the other `index` commands)
/// must too. A caller sending `index: -1` used to delete or restore version 0 silently.
#[test]
fn negative_indices_are_refused() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let versions = |s: &Session| s.catalog.photo(id).unwrap().versions.len();
    s.execute("version.create", &json!({"name": "A"})).unwrap();
    assert_eq!(versions(&s), 1);
    assert!(s.execute("version.delete", &json!({"index": -1})).is_err(), "must not delete version 0");
    assert_eq!(versions(&s), 1, "nothing was deleted");
    assert!(s.execute("version.restore", &json!({"index": -1})).is_err());
    assert!(s.execute("version.rename", &json!({"index": -1, "name": "B"})).is_err());
    assert_eq!(s.catalog.photo(id).unwrap().versions[0].name, "A", "version 0 was not renamed");
}

#[test]
fn fractional_version_delete_preserves_the_version() {
    let mut s = Session::with_demo();
    s.execute("version.create", &json!({"name": "A"})).unwrap();
    let before = s.catalog.to_snapshot();
    let result = s.execute("version.delete", &json!({"index": 0.9}));
    assert!(result.is_err(), "index 0.9 must be refused; got {result:?}; catalog unchanged: {}", s.catalog.to_snapshot() == before);
    assert_eq!(s.catalog.to_snapshot(), before, "the version must remain unchanged");
}

/// Invalid command indices must leave objects, settings, History and undo unchanged.
#[test]
fn invalid_command_indices_leave_the_catalog_and_history_unchanged() {
    let (mut s, _) = three_edits();
    for name in ["A", "B"] {
        s.execute("version.create", &json!({"name": name})).unwrap();
    }
    s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    for x in [0.3, 0.6] {
        s.execute("redeye.add", &json!({"center": [x, 0.4], "rx": 0.03, "ry": 0.02, "pet": true})).unwrap();
    }
    let before = s.catalog.to_snapshot();
    let history = s.execute("history.list", &json!({})).unwrap();
    let undo_len = s.undo.len();
    // The integer beyond u64 is parsed as a float by serde_json; it must not saturate to usize::MAX.
    let oversized: serde_json::Value = serde_json::from_str("18446744073709551616").unwrap();
    for command in [
        "version.delete",
        "version.rename",
        "version.update",
        "version.restore",
        "pointColor.delete",
        "redeye.delete",
        "redeye.catchlight",
        "history.restore",
    ] {
        for index in [json!(0.5), json!(1.9), json!(-1), json!(-0.5), json!("0"), json!(null), json!(u64::MAX), oversized.clone()] {
            let result = s.execute(command, &json!({"index": index, "name": "Changed"}));
            assert!(result.is_err(), "{command} accepted {index}: {result:?}");
            assert_eq!(s.catalog.to_snapshot(), before, "{command} changed the catalog for {index}");
            assert_eq!(s.execute("history.list", &json!({})).unwrap(), history, "{command} moved the History cursor for {index}");
            assert_eq!(s.undo.len(), undo_len, "{command} added an undo step for {index}");
        }
        assert!(s.execute(command, &json!({"name": "Changed"})).is_err(), "{command} accepted a missing index");
        assert_eq!(s.catalog.to_snapshot(), before);
    }
}

/// Whole floating-point JSON numbers remain valid for existing control and MCP callers.
#[test]
fn whole_command_indices_accept_integer_and_float_numbers() {
    let (mut s, n) = three_edits();
    let id = s.active().unwrap();
    s.execute("history.restore", &json!({"index": (n - 3) as f64})).unwrap();
    assert_eq!((exposure(&s), list(&mut s)), (1.0, (n, Some(n - 3))));
    s.execute("history.restore", &json!({"index": n - 1})).unwrap();
    assert_eq!(exposure(&s), 3.0);
    for name in ["A", "B", "C"] {
        s.execute("version.create", &json!({"name": name})).unwrap();
    }
    s.execute("version.rename", &json!({"index": 2.0, "name": "Third"})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().versions[2].name, "Third");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -2.0})).unwrap();
    s.execute("version.update", &json!({"index": 1.0})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().versions[1].settings.light.exposure, -2.0);
    s.execute("version.restore", &json!({"index": 0.0})).unwrap();
    assert_eq!(exposure(&s), 3.0);
    s.execute("version.delete", &json!({"index": 1})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["A", "Third"]);
    s.execute("version.delete", &json!({"index": 1.0})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().versions.len(), 1);
    s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    s.execute("pointColor.delete", &json!({"index": 0.0})).unwrap();
    assert!(s.develop_of(id).unwrap().point_colors.is_empty());
    s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.02, "pet": true})).unwrap();
    s.execute("redeye.catchlight", &json!({"index": 0.0})).unwrap();
    assert!(s.develop_of(id).unwrap().red_eye[0].catchlight.is_some());
    s.execute("redeye.delete", &json!({"index": 0.0})).unwrap();
    assert!(s.develop_of(id).unwrap().red_eye.is_empty());
}

#[test]
fn fractional_history_restore_preserves_the_cursor() {
    let (mut s, _) = three_edits();
    let before = s.execute("history.list", &json!({})).unwrap();
    let result = s.execute("history.restore", &json!({"index": 1.9}));
    let after = s.execute("history.list", &json!({})).unwrap();
    assert!(result.is_err(), "index 1.9 must be refused; got {result:?}; History unchanged: {}", before == after);
    assert_eq!(after, before);
    assert_eq!(exposure(&s), 3.0);
}

/// Issue #4203: a photo's first edit also lists where it started, as an "Import" step at the bottom of History;
/// going to it brings back the photo's settings before that edit. Later edits add no second one.
#[test]
fn the_first_edit_lists_an_import_step_to_go_back_to() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let start = s.develop_of(id).unwrap();
    assert!(s.catalog.photo(id).unwrap().history.is_empty(), "a demo photo starts with no History");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
    let labels: Vec<String> = s.catalog.photo(id).unwrap().history.iter().map(|h| h.label.clone()).collect();
    assert_eq!(labels.len(), 3, "Import and the two edits: {labels:?}");
    assert_eq!(labels[0], "Import");
    s.execute("history.restore", &json!({"index": 0})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), start, "the Import step is the photo before its first edit");
}

/// Undoing a photo's first edit takes its Import step away with it.
#[test]
fn undoing_the_first_edit_removes_its_import_step() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().history.len(), 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().history.is_empty(), "back to no History");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().history.len(), 2, "redo brings both back");
}

/// Review of #4216: past the History limit the oldest edits go, not the Import step, so the photo's settings before
/// its first edit in History are still there to go back to. Clear History still clears everything.
#[test]
fn the_import_step_outlives_the_history_limit() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let start = s.develop_of(id).unwrap();
    for i in 0..lightcraft_catalog::HISTORY_LIMIT + 20 {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": (i % 40) as f64 / 10.0 - 2.0 + 0.05})).unwrap();
    }
    let history = &s.catalog.photo(id).unwrap().history;
    assert_eq!(history.len(), lightcraft_catalog::HISTORY_LIMIT, "the limit holds");
    assert_eq!(history[0].label, lightcraft_catalog::IMPORT_STEP, "the Import step is still at the bottom");
    s.execute("history.restore", &json!({"index": 0})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), start, "and still brings back the photo before its first edit");
    s.execute("history.clear", &json!({})).unwrap();
    let history = &s.catalog.photo(id).unwrap().history;
    assert!(history.iter().all(|h| h.label != lightcraft_catalog::IMPORT_STEP), "Clear History clears it, the Import step included");
}

/// Review of #4216: after Clear History, the one step it leaves holds the settings History starts again from. Past
/// the History limit the oldest edits after it go, not that step, as with the Import step.
#[test]
fn the_step_clear_history_leaves_outlives_the_history_limit() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("history.clear", &json!({})).unwrap();
    let cleared = s.develop_of(id).unwrap();
    for i in 0..lightcraft_catalog::HISTORY_LIMIT + 20 {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": (i % 40) as f64 / 10.0 - 2.0 + 0.05})).unwrap();
    }
    let history = &s.catalog.photo(id).unwrap().history;
    assert_eq!(history.len(), lightcraft_catalog::HISTORY_LIMIT, "the limit holds");
    assert_eq!(history[0].label, "Cleared History", "the step Clear History left is still at the bottom");
    assert!(history.iter().all(|h| h.label != lightcraft_catalog::IMPORT_STEP), "and no Import step was added after it");
    s.execute("history.restore", &json!({"index": 0})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), cleared, "it still brings back the settings History was cleared at");
}

/// Review of #4216: an edit can't take the Import step's label, which would read as a second Import step. A call
/// naming it is refused and changes nothing.
#[test]
fn an_edit_cannot_take_the_import_label() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let steps = s.catalog.photo(id).unwrap().history.len();
    let settings = s.develop_of(id).unwrap();
    let merge = |label: &str| json!({"settings": {"light": {"exposure": 2.0}}, "label": label});
    assert!(s.execute("develop.merge", &merge(lightcraft_catalog::IMPORT_STEP)).is_err(), "the label is refused");
    assert_eq!(s.catalog.photo(id).unwrap().history.len(), steps, "no step was added");
    assert_eq!(s.develop_of(id).unwrap(), settings, "and the settings are unchanged");
    assert!(s.execute("develop.beginInteraction", &json!({"label": lightcraft_catalog::IMPORT_STEP})).is_err());
    assert!(s.interaction.is_none(), "no interaction began");
    s.execute("develop.merge", &merge("Exposure")).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().history.len(), steps + 1, "another label adds its step");
}

/// Review of #4216: a batch that names the same untouched photo twice prepares both edits from the same empty
/// History, yet the photo still gets one Import step, at the bottom, holding the photo before the batch. Undo and redo
/// keep it that way.
#[test]
fn a_photo_named_twice_in_one_batch_gets_one_import_step() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let start = s.develop_of(id).unwrap();
    assert!(s.catalog.photo(id).unwrap().history.is_empty(), "a demo photo starts with no History");
    s.execute("develop.set", &json!({"ids": [id.0, id.0], "control": "light.exposure", "value": 1.0})).unwrap();
    let imports = |s: &Session| -> Vec<usize> {
        let history = &s.catalog.photo(id).unwrap().history;
        history.iter().enumerate().filter(|(_, h)| h.label == lightcraft_catalog::IMPORT_STEP).map(|(i, _)| i).collect()
    };
    assert_eq!(imports(&s), [0], "one Import step, at the bottom");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().history.is_empty(), "undo takes the whole batch back");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(imports(&s), [0], "redo brings back one Import step");
    s.execute("history.restore", &json!({"index": 0})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), start, "it is the photo before the batch");
    // an edit that changes nothing still gets one Import step: the second one holds the same settings as the photo
    let other = s.catalog.photos().map(|p| p.id).find(|&p| p != id).unwrap();
    assert!(s.catalog.photo(other).unwrap().history.is_empty());
    let value = s.develop_of(other).unwrap().light.exposure;
    s.execute("develop.set", &json!({"ids": [other.0, other.0], "control": "light.exposure", "value": value})).unwrap();
    let history = &s.catalog.photo(other).unwrap().history;
    let labels: Vec<_> = history.iter().filter(|h| h.label == lightcraft_catalog::IMPORT_STEP).collect();
    assert_eq!(labels.len(), 1, "one Import step for a no-op edit too");
    assert_eq!(history[0].label, lightcraft_catalog::IMPORT_STEP);
}

/// Review of #4216: a slider drag is the usual first edit. Its Import step holds the photo from before the drag, not a
/// value the drag passed through, and going back to it restores that.
#[test]
fn a_first_drag_lists_the_photo_before_it_as_the_import_step() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let start = s.develop_of(id).unwrap();
    assert!(s.catalog.photo(id).unwrap().history.is_empty(), "a demo photo starts with no History");
    s.begin_interaction("Exposure").unwrap();
    for v in [0.5, 1.0, 1.5] {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.light.exposure = v;
        s.set_develop(id, d, "Exposure").unwrap();
    }
    s.end_interaction().unwrap();
    let history = &s.catalog.photo(id).unwrap().history;
    assert_eq!(history.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(), [lightcraft_catalog::IMPORT_STEP, "Exposure"]);
    assert_eq!(*history[0].settings, *start, "the Import step is the photo before the drag");
    assert_eq!(history[1].settings.light.exposure, 1.5, "the drag's step is where it ended");
    s.execute("history.restore", &json!({"index": 0})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), start, "going back to it restores the photo before the drag");
}
