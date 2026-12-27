//! The name box in the loupe, driven through the control channel: what a person types, which keys they press, and what
//! ends up in the catalog.

use std::sync::Arc;
use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::faces::{Hint, Hints};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn region(x: f64, name: Option<&str>) -> lightcraft_meta::Region {
    lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: x, y0: 0.2, x1: x + 0.2, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: name.map(str::to_string),
        description: None,
    }
}

fn set_regions(h: &mut Headless, id: PhotoId, regions: Vec<lightcraft_meta::Region>) {
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = regions;
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

/// A demo library in the loupe on its first photo, which has three face boxes (the given names, `None` = unnamed),
/// while a second photo holds the people Ann Lee, Bob Ray and Joanna Ann.
fn loupe(names: [Option<&str>; 3]) -> (Headless, PhotoId) {
    let services = Services { png: None, write_shared: Some(Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    let id = h.app.session.active().unwrap();
    let other = h.app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
    set_regions(&mut h, other, vec![region(0.1, Some("Ann Lee")), region(0.4, Some("Bob Ray")), region(0.7, Some("Joanna Ann"))]);
    set_regions(&mut h, id, names.iter().enumerate().map(|(i, n)| region(0.1 + 0.3 * i as f64, *n)).collect());
    h.request("ui.set", json!({"view": "detail", "right": "none"}), T);
    h.settle(T);
    (h, id)
}

fn step(h: &mut Headless) {
    h.step();
    h.step();
}

fn ok(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    step(h);
}

fn key(h: &mut Headless, key: &str) {
    ok(h, "ui.key", json!({"key": key}));
}

fn shift_key(h: &mut Headless, key: &str) {
    ok(h, "ui.key", json!({"key": key, "shift": true}));
}

fn type_text(h: &mut Headless, text: &str) {
    ok(h, "ui.text", json!({"text": text}));
}

/// Point at face `i` (its label shows) and click the label: the name box opens on it.
fn open(h: &mut Headless, i: usize) {
    let x = 0.2 + 0.3 * i as f64;
    ok(h, "ui.pointer", json!({"events": [{"kind": "move", "x": x, "y": 0.4}]}));
    ok(h, "ui.clickWidget", json!({"id": format!("regionLabel:{i}")}));
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(i), "{:?}", h.app.ui.name_edit);
}

/// A click on the window's top edge: outside the photo (a click on the photo zooms it), every face box and the name box.
fn click_outside(h: &mut Headless) {
    ok(h, "ui.click", json!({"x": 700.0, "y": 2.0}));
}

fn shown(h: &Headless) -> String {
    h.app.ui.name_edit.as_ref().map(|e| e.input.text.clone()).unwrap_or_default()
}

fn names(h: &Headless, id: PhotoId) -> Vec<Option<String>> {
    h.app.session.catalog.photo(id).unwrap().meta.regions.iter().map(|r| r.name.clone()).collect()
}

fn n(s: &str) -> Option<String> {
    Some(s.to_string())
}

/// Suggestions for the unnamed faces of `id` as if recognition had scanned them: `by_index` → (suggestion, closest).
fn suggest(h: &mut Headless, id: PhotoId, by_index: &[(usize, Option<&str>, &[(&str, f32)])]) {
    let mut hints = Hints::default();
    for (i, suggestion, candidates) in by_index {
        hints.by_index.insert(
            *i,
            Hint { suggestion: suggestion.map(|s| (s.to_string(), 0.8)), candidates: candidates.iter().map(|(n, s)| (n.to_string(), *s)).collect() },
        );
    }
    h.app.caches.faces_active = true;
    h.app.caches.faces_next_pump = f64::MAX;
    h.app.caches.face_hints = Some((id.0, h.app.session.catalog.revision, h.app.caches.faces_indexed, Arc::new(hints)));
    step(h);
}

#[test]
fn the_box_opens_with_the_name_selected_and_typing_replaces_it() {
    let (mut h, id) = loupe([Some("Zed"), None, None]);
    open(&mut h, 0);
    assert_eq!(shown(&h), "Zed");
    type_text(&mut h, "Qux");
    assert_eq!(shown(&h), "Qux", "the first letters replace the name instead of joining it");
    let undo = h.app.session.undo.len();
    key(&mut h, "enter");
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [n("Qux"), None, None]);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert!(h.app.ui.dialog.is_none(), "a new name makes a new person without a question");
}

#[test]
fn typing_the_start_of_a_name_completes_it_and_backspace_removes_the_completed_part() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 0);
    type_text(&mut h, "Bo");
    assert_eq!(shown(&h), "Bob Ray", "completed in the box");
    key(&mut h, "backspace");
    assert_eq!(shown(&h), "Bo", "only the completed part went");
    type_text(&mut h, "b");
    assert_eq!(shown(&h), "Bob Ray", "typing on completes again");
    key(&mut h, "backspace");
    type_text(&mut h, "by");
    assert_eq!(shown(&h), "Bobby", "a new name that begins like an existing one can be entered");
    key(&mut h, "enter");
    assert_eq!(names(&h, id), [n("Bobby"), None, None]);
}

#[test]
fn typing_over_a_selected_name_completes_too() {
    let (mut h, id) = loupe([Some("Zed"), None, None]);
    suggest(&mut h, id, &[(1, Some("Bob Ray"), &[])]);
    open(&mut h, 0);
    type_text(&mut h, "An");
    assert_eq!(shown(&h), "Ann Lee", "the typed letters replaced the selected name, and completed");
    key(&mut h, "escape");
    open(&mut h, 1);
    type_text(&mut h, "J");
    assert_eq!(shown(&h), "Joanna Ann", "a later word is not completed, a name that begins with J is");
}

#[test]
fn the_list_is_walked_with_the_arrows_and_a_name_in_it_is_clicked() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 0);
    type_text(&mut h, "a");
    for want in ["Ann Lee", "Joanna Ann"] {
        let r = h.request("ui.widgets", json!({"filter": "faceName:pick:"}), T);
        assert!(r.to_string().contains(&format!("faceName:pick:{want}")), "{want} is listed: {r}");
    }
    assert!(!h.request("ui.widgets", json!({"filter": "faceName:pick:"}), T).to_string().contains("Bob Ray"));
    key(&mut h, "down");
    key(&mut h, "down");
    key(&mut h, "down");
    key(&mut h, "up");
    key(&mut h, "enter");
    assert_eq!(names(&h, id), [n("Ann Lee"), None, None], "Up went back to the first listed name");
    open(&mut h, 1);
    type_text(&mut h, "a");
    key(&mut h, "down");
    key(&mut h, "down");
    key(&mut h, "enter");
    assert_eq!(names(&h, id), [n("Ann Lee"), n("Joanna Ann"), None], "Enter saves the listed name, not the completed text");
    open(&mut h, 2);
    type_text(&mut h, "j");
    ok(&mut h, "ui.clickWidget", json!({"id": "faceName:pick:Joanna Ann"}));
    assert_eq!(names(&h, id)[2], n("Joanna Ann"));
    assert!(h.app.ui.name_edit.is_none());
}

/// What the polite live regions say: the name the arrows are on (needs the accessibility tree switched on).
fn said(h: &Headless) -> Vec<String> {
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    tree.nodes.iter().filter(|(_, n)| n.live() == Some(egui::accesskit::Live::Polite)).filter_map(|(_, n)| n.value().map(str::to_string)).collect()
}

#[test]
fn the_name_the_arrows_are_on_is_announced_and_the_focus_stays_in_the_field() {
    let (mut h, _) = loupe([None, None, None]);
    h.view.ctx.enable_accesskit();
    open(&mut h, 0);
    type_text(&mut h, "a");
    let focus = h.view.accesskit.as_ref().expect("accessibility tree").focus;
    assert!(!said(&h).iter().any(|s| s.contains("Ann")), "nothing is chosen yet: {:?}", said(&h));
    key(&mut h, "down");
    let first = said(&h);
    assert!(first.iter().any(|s| s.starts_with("Ann Lee")), "{first:?}");
    key(&mut h, "down");
    let second = said(&h);
    assert!(second.iter().any(|s| s.starts_with("Joanna Ann")) && !second.iter().any(|s| s.starts_with("Ann Lee")), "{second:?}");
    assert_eq!(h.view.accesskit.as_ref().expect("accessibility tree").focus, focus, "the keyboard stays in the text field");
}

#[test]
fn keys_used_in_the_fields_edit_menu_leave_the_draft_open() {
    let menu_open = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "field:faceName:copy");
    for keys in [&["down", "enter"][..], &["up", "enter"], &["down", "escape"], &["tab"]] {
        let (mut h, id) = loupe([None, None, None]);
        h.view.ctx.enable_accesskit();
        open(&mut h, 0);
        type_text(&mut h, "a");
        ok(&mut h, "ui.clickWidget", json!({"id": "field:faceName", "button": "right"}));
        step(&mut h);
        assert!(menu_open(&h), "the field's Cut / Copy / Paste menu");
        for k in keys {
            key(&mut h, k);
            assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(0), "{keys:?}: {k} leaves the box open on its face");
            assert_eq!(names(&h, id), [None, None, None], "{keys:?}: {k} saves nothing");
            assert!(!said(&h).iter().any(|s| s.contains("Ann")), "{keys:?}: {k} chooses no listed name: {:?}", said(&h));
        }
        if keys.contains(&"escape") {
            step(&mut h);
            assert!(!menu_open(&h), "Esc closed the menu, and only that");
            // the keys are the box's again
            key(&mut h, "down");
            key(&mut h, "enter");
            assert_eq!(names(&h, id), [n("Ann Lee"), None, None]);
        }
    }
}

#[test]
fn escape_is_the_only_cancel_and_leaves_what_was_there() {
    let (mut h, id) = loupe([Some("Zed"), None, None]);
    let undo = h.app.session.undo.len();
    open(&mut h, 0);
    type_text(&mut h, "Qux");
    key(&mut h, "escape");
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [n("Zed"), None, None]);
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn enter_on_an_untouched_suggestion_confirms_it() {
    let (mut h, id) = loupe([None, None, None]);
    suggest(&mut h, id, &[(1, Some("Bob Ray"), &[("Bob Ray", 0.8), ("Ann Lee", 0.5)])]);
    open(&mut h, 1);
    assert_eq!(shown(&h), "Bob Ray", "the suggestion is in the box, selected");
    key(&mut h, "enter");
    assert_eq!(names(&h, id), [None, n("Bob Ray"), None]);
}

#[test]
fn a_press_outside_saves_changed_text_and_closes_an_untouched_box_without_naming() {
    let (mut h, id) = loupe([None, None, None]);
    suggest(&mut h, id, &[(0, Some("Bob Ray"), &[])]);
    open(&mut h, 0);
    click_outside(&mut h);
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [None, None, None], "the untouched suggestion was not confirmed");
    open(&mut h, 0);
    type_text(&mut h, "Cy");
    click_outside(&mut h);
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [n("Cy"), None, None]);
}

#[test]
fn tab_and_shift_tab_move_between_faces_saving_typed_text_but_never_a_suggestion() {
    let (mut h, id) = loupe([None, None, None]);
    suggest(&mut h, id, &[(0, Some("Bob Ray"), &[]), (1, Some("Ann Lee"), &[])]);
    open(&mut h, 0);
    key(&mut h, "tab");
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(1), "Tab goes to the next face");
    assert_eq!(names(&h, id), [None, None, None], "the untouched suggestion was not confirmed");
    assert_eq!(shown(&h), "Ann Lee", "and the next box opens selected on its own suggestion");
    type_text(&mut h, "Cy");
    let undo = h.app.session.undo.len();
    key(&mut h, "tab");
    assert_eq!(names(&h, id), [None, n("Cy"), None], "typed text is saved");
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(2));
    shift_key(&mut h, "tab");
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(1), "Shift-Tab goes back");
    assert_eq!(shown(&h), "Cy");
    shift_key(&mut h, "tab");
    shift_key(&mut h, "tab");
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(2), "going round");
    assert_eq!(names(&h, id), [None, n("Cy"), None]);
}

#[test]
fn a_capitalization_only_difference_takes_the_existing_persons_spelling() {
    let (mut h, id) = loupe([None, Some("zed"), None]);
    open(&mut h, 0);
    type_text(&mut h, "ANN LEE");
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[0], n("Ann Lee"));
    // a face that already has the name keeps a change of capitalization
    open(&mut h, 1);
    type_text(&mut h, "ZED");
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[1], n("ZED"));
}

#[test]
fn emptying_a_named_faces_box_and_pressing_enter_removes_the_name() {
    let (mut h, id) = loupe([Some("Zed"), None, None]);
    open(&mut h, 0);
    key(&mut h, "backspace");
    assert_eq!(shown(&h), "", "the selected name went");
    key(&mut h, "enter");
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [None, None, None]);
}

#[test]
fn the_box_closes_without_effect_when_its_face_is_no_longer_shown() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 0);
    type_text(&mut h, "Cy");
    ok(&mut h, "ui.set", json!({"view": "photoGrid"}));
    step(&mut h);
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [None, None, None]);
}

/// Names listed by the open box, top to bottom.
fn listed(h: &mut Headless) -> Vec<String> {
    let r = h.request("ui.widgets", json!({"filter": "faceName:pick:"}), T);
    let mut items: Vec<(f64, String)> = r["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w["rect"][1].as_f64()?, w["id"].as_str()?.strip_prefix("faceName:pick:")?.to_string())))
        .collect();
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items.into_iter().map(|(_, n)| n).collect()
}

fn more_people(h: &mut Headless, id: PhotoId) {
    let other = h.app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
    let mut regions = h.app.session.catalog.photo(other).unwrap().meta.regions.clone();
    regions.push(region(0.0, Some("Anders Bo")));
    regions.push(region(0.05, Some("Anna Fox")));
    set_regions(h, other, regions);
}

#[test]
fn the_name_that_looks_most_like_the_face_is_completed_and_listed_first() {
    let (mut h, id) = loupe([None, None, None]);
    more_people(&mut h, id);
    // the whole ranking (five people), not the closest three: the best match among those that begin with "an" is
    // Anna Fox, though two other people look more like the face and Anders comes first alphabetically
    suggest(&mut h, id, &[(0, None, &[("Bob Ray", 0.9), ("Anna Fox", 0.8), ("Joanna Ann", 0.7), ("Ann Lee", 0.5), ("Anders Bo", 0.31)])]);
    open(&mut h, 0);
    type_text(&mut h, "An");
    assert_eq!(shown(&h), "Anna Fox");
    assert_eq!(listed(&mut h), ["Anna Fox", "Ann Lee", "Anders Bo", "Joanna Ann"]);
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[0], n("Anna Fox"));
}

#[test]
fn a_face_with_no_ranking_gets_matching_names_alphabetically() {
    let (mut h, id) = loupe([None, None, None]);
    more_people(&mut h, id);
    suggest(&mut h, id, &[]);
    open(&mut h, 0);
    type_text(&mut h, "An");
    assert_eq!(shown(&h), "Anders Bo");
    assert_eq!(listed(&mut h), ["Anders Bo", "Ann Lee", "Anna Fox", "Joanna Ann"]);
}

/// Switches recognition on with a small test model (`dim` numbers a face) and embeds the six faces of [`loupe`].
fn recognise(h: &mut Headless, dir: &std::path::Path, dim: u64) {
    let models = dir.join("models");
    if !models.exists() {
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(models.join("settings.json"), br#"{"cpuOnly":true}"#).unwrap();
    }
    h.app.session.face_models_dir = Some(models);
    assert_eq!(h.app.session.execute("faces.gpu", &json!({})).unwrap()["cpuOnly"], true);
    let file = dir.join(format!("tiny{dim}.onnx"));
    std::fs::write(&file, lightcraft_faces::synthetic::tiny_embedder_model(dim)).unwrap();
    h.app.session.execute("faces.models.install", &json!({"path": file.to_string_lossy(), "acknowledged": true})).unwrap();
    let r = h.app.session.execute("faces.index", &json!({"budgetMs": 600_000})).unwrap();
    assert_eq!((r["indexedFaces"].as_u64(), r["pendingPhotos"].as_u64()), (Some(6), Some(0)), "{r}");
    h.app.caches.faces_next_pump = 0.0;
    step(h);
    step(h);
}

#[test]
fn a_face_is_ranked_when_its_box_opens_and_not_before() {
    let (mut h, _) = loupe([Some("Zed"), None, None]);
    let dir = tempfile::tempdir().unwrap();
    recognise(&mut h, dir.path(), 64);
    let known = |h: &Headless, i: usize| -> usize {
        let (.., hints) = h.app.caches.face_hints.as_ref().expect("recognition is on");
        hints.by_index.get(&i).map_or(0, |hint| hint.candidates.len())
    };
    assert_eq!([known(&h, 0), known(&h, 1), known(&h, 2)], [0, 3, 3], "no box is open: only the closest few of the unnamed faces");
    open(&mut h, 0);
    step(&mut h);
    assert_eq!(listed(&mut h).len(), 3, "everyone but the face itself, for a face that has a name");
    assert_eq!([known(&h, 1), known(&h, 2)], [3, 3], "the other faces are not ranked");
    key(&mut h, "tab");
    step(&mut h);
    assert_eq!(listed(&mut h).len(), 4, "the next face is ranked as its box opens");
    assert_eq!(known(&h, 2), 3);
}

#[test]
fn another_model_replaces_the_names_the_previous_one_gave() {
    let (mut h, id) = loupe([None, None, None]);
    let dir = tempfile::tempdir().unwrap();
    recognise(&mut h, dir.path(), 64);
    suggest(&mut h, id, &[(0, Some("Old Guess"), &[])]);
    // (as many faces indexed as before, in the same photos)
    recognise(&mut h, dir.path(), 32);
    open(&mut h, 0);
    assert_ne!(shown(&h), "Old Guess", "the box opens on what the model in use suggests");
}

#[test]
fn opening_the_box_starts_no_embedding() {
    let (mut h, id) = loupe([None, None, None]);
    h.app.caches.faces_active = true;
    h.app.caches.faces_next_pump = f64::MAX;
    open(&mut h, 0);
    type_text(&mut h, "a");
    assert!(h.app.ui.name_edit.is_some());
    assert!(h.app.session.activity.list().is_empty(), "no task for the box: {:?}", h.app.session.activity.list());
    let _ = id;
}

#[test]
fn typed_letters_keep_their_capitalization_and_saving_gives_the_persons_spelling() {
    let (mut h, id) = loupe([None, Some("Ann Lee"), None]);
    open(&mut h, 0);
    type_text(&mut h, "bo");
    assert_eq!(shown(&h), "bob Ray", "the typed part stays as typed, the rest of the name is added");
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[0], n("Bob Ray"));
    // a face that has the name already: its capitalization can be changed by typing it, letter by letter
    open(&mut h, 1);
    for letter in "ann lee".chars() {
        type_text(&mut h, &letter.to_string());
    }
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[1], n("ann lee"));
}

#[test]
fn a_name_chosen_with_the_arrows_stays_chosen_when_the_list_changes_order() {
    let (mut h, id) = loupe([None, None, None]);
    more_people(&mut h, id);
    suggest(&mut h, id, &[(0, None, &[("Anna Fox", 0.8), ("Ann Lee", 0.5)])]);
    open(&mut h, 0);
    type_text(&mut h, "An");
    key(&mut h, "down");
    assert_eq!(listed(&mut h)[0], "Anna Fox");
    // the scan learns more faces and ranks the two the other way round
    suggest(&mut h, id, &[(0, None, &[("Ann Lee", 0.9), ("Anna Fox", 0.6)])]);
    assert_eq!(listed(&mut h)[0], "Ann Lee");
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[0], n("Anna Fox"), "the name the arrows were on, not the one now in its place");
}

#[test]
fn a_chosen_name_stays_listed_when_a_new_ranking_puts_it_past_the_end_of_the_list() {
    let people = ["An One", "An Two", "An Three", "An Four", "An Five", "An Six", "An Seven", "An Eight"];
    let ranking = |order: [usize; 8]| -> Vec<(&str, f32)> { order.iter().enumerate().map(|(at, p)| (people[*p], 0.9 - 0.05 * at as f32)).collect() };
    for typed in ["", "An"] {
        let (mut h, id) = loupe([None, None, None]);
        h.view.ctx.enable_accesskit();
        let other = h.app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
        set_regions(&mut h, other, people.iter().enumerate().map(|(i, p)| region(0.1 * i as f64, Some(p))).collect());
        suggest(&mut h, id, &[(0, None, &ranking([0, 1, 2, 3, 4, 5, 6, 7]))]);
        open(&mut h, 0);
        if !typed.is_empty() {
            type_text(&mut h, typed);
        }
        for _ in 0..7 {
            key(&mut h, "down");
        }
        let chosen = |h: &Headless| said(h).iter().any(|s| s.starts_with("An Seven"));
        assert!(chosen(&h), "{typed:?}: {:?}", said(&h));
        // the scan learns more faces: the chosen name is now the eighth
        suggest(&mut h, id, &[(0, None, &ranking([0, 1, 2, 3, 4, 5, 7, 6]))]);
        let names_listed = listed(&mut h);
        assert!(names_listed.len() == 7 && names_listed.contains(&"An Seven".to_string()), "{typed:?}: {names_listed:?}");
        assert!(chosen(&h), "{typed:?}: still the name the arrows are on: {:?}", said(&h));
        key(&mut h, "enter");
        assert_eq!(names(&h, id)[0], n("An Seven"), "{typed:?}");
    }
}

#[test]
fn a_chosen_name_that_no_longer_exists_is_not_saved() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 0);
    type_text(&mut h, "a");
    key(&mut h, "down");
    key(&mut h, "down");
    // something else renames the person the arrows are on (Joanna Ann)
    let other = h.app.session.catalog.photos().map(|p| p.id).find(|p| *p != id).unwrap();
    set_regions(&mut h, other, vec![region(0.1, Some("Ann Lee")), region(0.7, Some("Zoe"))]);
    step(&mut h);
    assert_eq!(listed(&mut h), ["Ann Lee"]);
    key(&mut h, "enter");
    assert_eq!(names(&h, id)[0], n("Ann Lee"), "the text in the box, as no listed name is highlighted");
}

#[test]
fn tab_on_a_photos_only_face_saves_and_closes_the_box() {
    let (mut h, id) = loupe([Some("Zed"), None, None]);
    for (shift, name) in [(false, "Bea"), (true, "Cy")] {
        set_regions(&mut h, id, vec![region(0.1, Some("Zed"))]);
        step(&mut h);
        open(&mut h, 0);
        type_text(&mut h, name);
        ok(&mut h, "ui.key", json!({"key": "tab", "shift": shift}));
        assert_eq!(names(&h, id), [n(name)]);
        assert!(h.app.ui.name_edit.is_none(), "there is no other face to move to");
        key(&mut h, "enter");
        assert_eq!(names(&h, id), [n(name)], "an Enter after it does not bring the old name back");
    }
}

#[test]
fn a_name_that_cannot_be_saved_stays_in_the_box() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 0);
    let long = "x".repeat(201);
    type_text(&mut h, &long);
    for leave in ["tab", "enter"] {
        key(&mut h, leave);
        assert_eq!(names(&h, id), [None, None, None]);
        assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(0), "{leave} does not leave the face");
        assert_eq!(shown(&h), long);
    }
    type_text(&mut h, "Cy");
    key(&mut h, "tab");
    assert_eq!(names(&h, id), [n("Cy"), None, None]);
    assert_eq!(h.app.ui.name_edit.as_ref().map(|e| e.index), Some(1));
}

#[test]
fn the_box_stays_with_its_face_when_the_photos_faces_change() {
    let (mut h, id) = loupe([None, None, None]);
    open(&mut h, 1);
    type_text(&mut h, "Cy");
    // something else removes the first face: the one being named is now first in the list
    set_regions(&mut h, id, vec![region(0.1 + 0.3, None), region(0.1 + 0.3 * 2.0, None)]);
    step(&mut h);
    key(&mut h, "enter");
    assert_eq!(names(&h, id), [n("Cy"), None]);
    // and when the face itself is removed, the box closes
    set_regions(&mut h, id, (0..3).map(|i| region(0.1 + 0.3 * i as f64, None)).collect());
    step(&mut h);
    open(&mut h, 1);
    set_regions(&mut h, id, vec![region(0.1, None), region(0.1 + 0.3 * 2.0, None)]);
    step(&mut h);
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(names(&h, id), [None, None]);
}

#[test]
fn a_screenshot_drawn_off_screen_leaves_the_open_box_alone() {
    let (mut h, _) = loupe([None, None, None]);
    open(&mut h, 0);
    type_text(&mut h, "Cy");
    let main = h.view.ctx.clone();
    h.app.headless_screenshot(&main, false);
    step(&mut h);
    assert_eq!(shown(&h), "Cy", "the box is still open on what was typed");
}
