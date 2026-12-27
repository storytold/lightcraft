//! Naming in place on the People view's unnamed faces: the name strip under every tile, the name box a click on it
//! opens, what the box names when faces are selected, and Tab.

use std::sync::Arc;
use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::json;

use crate::headless::Headless;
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

/// The People view over the demo library with these faces on its first three photos.
fn people_with(faces: [Vec<lightcraft_meta::Region>; 3]) -> (Headless, [PhotoId; 3]) {
    let services = Services { png: None, write_shared: Some(Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    let ids: Vec<PhotoId> = h.app.session.catalog.photos().map(|p| p.id).take(3).collect();
    for (id, regions) in ids.iter().zip(faces) {
        set_regions(&mut h, *id, regions);
    }
    ok(&mut h, "engine.execute", json!({"command": "view.people"}));
    h.settle(T);
    step(&mut h);
    (h, [ids[0], ids[1], ids[2]])
}

/// Photo 0 has Ann Lee and one unnamed face, photos 1 and 2 only unnamed faces: four unnamed faces in all, (p0, 1),
/// (p1, 0), (p1, 1) and (p2, 0).
fn people() -> (Headless, [PhotoId; 3]) {
    people_with([vec![region(0.1, Some("Ann Lee")), region(0.5, None)], vec![region(0.3, None), region(0.6, None)], vec![region(0.3, None)]])
}

fn picture(id: PhotoId, i: usize) -> String {
    format!("unnamed-face:{}:{i}", id.0)
}

fn strip(id: PhotoId, i: usize) -> String {
    format!("unnamed-name:{}:{i}", id.0)
}

fn names(h: &Headless, id: PhotoId) -> Vec<Option<String>> {
    h.app.session.catalog.photo(id).unwrap().meta.regions.iter().map(|r| r.name.clone()).collect()
}

fn n(s: &str) -> Option<String> {
    Some(s.to_string())
}

/// Give faces a suggested name as if recognition had looked at them (the list is kept for the catalog as it is now).
fn suggest(h: &mut Headless, who: &[(PhotoId, usize, &str)]) {
    let mut list = (*crate::panels::unnamed::faces(&mut h.app, 0.0)).clone();
    for f in &mut list.faces {
        f.suggestion = who.iter().find(|(p, i, _)| p.0 == f.photo && *i == f.index).map(|(_, _, s)| s.to_string());
    }
    let (rev, indexed) = (h.app.session.catalog.revision, h.app.caches.faces_indexed);
    h.app.caches.unnamed = Some((rev, indexed, f64::MAX, Arc::new(list)));
    step(h);
}

/// The face the name box is open on.
fn at(h: &Headless) -> Option<(u64, usize)> {
    h.app.ui.name_edit.as_ref().map(|e| (e.photo, e.index))
}

fn shown(h: &Headless) -> String {
    h.app.ui.name_edit.as_ref().map(|e| e.input.text.clone()).unwrap_or_default()
}

fn widgets(h: &mut Headless, filter: &str) -> Vec<String> {
    let r = h.request("ui.widgets", json!({"filter": filter}), T);
    r["result"].as_array().into_iter().flatten().filter_map(|w| w["id"].as_str().map(str::to_string)).collect()
}

#[test]
fn every_tile_has_a_name_strip_and_a_click_on_it_opens_the_box_with_the_suggestion_or_empty() {
    let (mut h, [p0, p1, p2]) = people();
    suggest(&mut h, &[(p1, 0, "Ann Lee")]);
    let strips = widgets(&mut h, "unnamed-name:");
    for (id, i) in [(p0, 1), (p1, 0), (p1, 1), (p2, 0)] {
        assert!(strips.contains(&strip(id, i)), "{strips:?}");
    }
    let undo = h.app.session.undo.len();
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 0)}));
    assert_eq!((at(&h), shown(&h)), (Some((p1.0, 0)), "Ann Lee".to_string()));
    assert_eq!((names(&h, p1), h.app.session.undo.len()), (vec![None, None], undo), "nothing is named yet");
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Ann Lee"), None]);
    assert!(h.app.ui.name_edit.is_none());
    // a face without a suggestion: an empty box, and Enter on it names nothing
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 1)}));
    assert_eq!((at(&h), shown(&h)), (Some((p1.0, 1)), String::new()));
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Ann Lee"), None]);
}

#[test]
fn the_tick_next_to_a_suggested_name_still_accepts_it_in_one_click() {
    let (mut h, [_, p1, _]) = people();
    suggest(&mut h, &[(p1, 0, "Ann Lee")]);
    assert_eq!(widgets(&mut h, "unnamed-accept:"), [format!("unnamed-accept:{}:0", p1.0)], "only a suggested name has the tick");
    ok(&mut h, "ui.clickWidget", json!({"id": format!("unnamed-accept:{}:0", p1.0)}));
    assert_eq!(names(&h, p1), [n("Ann Lee"), None]);
    assert!(h.app.ui.name_edit.is_none());
}

#[test]
fn return_on_the_focused_strip_opens_the_box_and_typing_reaches_it() {
    let (mut h, [_, p1, _]) = people();
    let id = egui::Id::unique(("unnamed-name", p1.0, 1usize));
    h.view.ctx.memory_mut(|m| m.request_focus(id));
    h.step();
    assert!(h.view.ctx.memory(|m| m.has_focus(id)), "the strip takes the keyboard focus");
    key(&mut h, "enter");
    assert_eq!(at(&h), Some((p1.0, 1)), "Return opened the box");
    ok(&mut h, "ui.text", json!({"text": "Bo Ek"}));
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [None, n("Bo Ek")]);
}

#[test]
fn typing_in_a_selected_tiles_box_names_every_selected_face_in_one_undo_step() {
    let (mut h, [p0, p1, p2]) = people();
    for (id, i) in [(p1, 0), (p2, 0), (p0, 1)] {
        ok(&mut h, "ui.clickWidget", json!({"id": picture(id, i)}));
    }
    assert_eq!(h.app.ui.unnamed_selected.len(), 3);
    let undo = h.app.session.undo.len();
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p2, 0)}));
    ok(&mut h, "ui.text", json!({"text": "Zed Q"}));
    key(&mut h, "enter");
    assert_eq!((names(&h, p0), names(&h, p1), names(&h, p2)), (vec![n("Ann Lee"), n("Zed Q")], vec![n("Zed Q"), None], vec![n("Zed Q")]));
    assert_eq!(h.app.session.undo.len(), undo + 1, "one step for all of them");
    ok(&mut h, "engine.execute", json!({"command": "edit.undo"}));
    assert_eq!((names(&h, p1), names(&h, p2)), (vec![None, None], vec![None]));
}

#[test]
fn enter_on_an_unchanged_box_gives_each_selected_face_its_own_suggestion_in_one_step() {
    let (mut h, [p0, p1, p2]) = people();
    suggest(&mut h, &[(p1, 0, "Bob Ray"), (p2, 0, "Cy Dee"), (p0, 1, "Ann Lee")]);
    // (p1, 1) has no suggestion; (p0, 1) has one but is not selected
    for (id, i) in [(p1, 0), (p2, 0), (p1, 1)] {
        ok(&mut h, "ui.clickWidget", json!({"id": picture(id, i)}));
    }
    let undo = h.app.session.undo.len();
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 0)}));
    assert_eq!(shown(&h), "Bob Ray");
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Bob Ray"), None], "a selected face without a suggestion is left alone");
    assert_eq!(names(&h, p2), [n("Cy Dee")], "each face gets its own suggestion");
    assert_eq!(names(&h, p0), [n("Ann Lee"), None], "a face outside the selection is not touched");
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

/// Recognition goes on while a box is open, so a suggestion can change under it.
#[test]
fn enter_on_an_unchanged_box_saves_the_name_it_shows_though_the_suggestion_changed() {
    let (mut h, [_, p1, p2]) = people();
    suggest(&mut h, &[(p1, 0, "Bob Ray"), (p2, 0, "Cy Dee")]);
    for (id, i) in [(p1, 0), (p2, 0)] {
        ok(&mut h, "ui.clickWidget", json!({"id": picture(id, i)}));
    }
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 0)}));
    suggest(&mut h, &[(p1, 0, "Di Fay"), (p2, 0, "Ed Gil")]);
    assert_eq!((at(&h), shown(&h)), (Some((p1.0, 0)), "Bob Ray".to_string()), "the open box keeps its text");
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Bob Ray"), None], "the name shown, not the one suggested since");
    assert_eq!(names(&h, p2), [n("Ed Gil")], "the other selected face gets the suggestion on its own tile");
    // a box that opened empty names nothing, also when a suggestion has arrived since
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 1)}));
    suggest(&mut h, &[(p1, 1, "Di Fay")]);
    assert_eq!((at(&h), shown(&h)), (Some((p1.0, 1)), String::new()));
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Bob Ray"), None]);
}

#[test]
fn a_box_on_an_unselected_tile_names_only_that_face_and_keeps_the_selection() {
    let (mut h, [p0, p1, p2]) = people();
    for (id, i) in [(p1, 0), (p2, 0)] {
        ok(&mut h, "ui.clickWidget", json!({"id": picture(id, i)}));
    }
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p0, 1)}));
    ok(&mut h, "ui.text", json!({"text": "Solo"}));
    key(&mut h, "enter");
    assert_eq!((names(&h, p0), names(&h, p1), names(&h, p2)), (vec![n("Ann Lee"), n("Solo")], vec![None, None], vec![None]));
    assert_eq!(h.app.ui.unnamed_selected.len(), 2, "the selection is as it was");
}

#[test]
fn tab_and_shift_tab_move_the_box_between_tiles_and_save_only_typed_text() {
    let (mut h, [p0, p1, p2]) = people();
    suggest(&mut h, &[(p0, 1, "Ann Lee"), (p1, 0, "Bob Ray"), (p1, 1, "Cy Dee"), (p2, 0, "Di Fay")]);
    let order: Vec<(u64, usize)> = h.app.caches.unnamed.as_ref().unwrap().3.faces.iter().map(|f| (f.photo, f.index)).collect();
    let undo = h.app.session.undo.len();
    ok(&mut h, "ui.clickWidget", json!({"id": format!("unnamed-name:{}:{}", order[1].0, order[1].1)}));
    assert_eq!(at(&h), Some(order[1]));
    key(&mut h, "tab");
    assert_eq!(at(&h), Some(order[2]), "Tab goes to the next tile");
    ok(&mut h, "ui.key", json!({"key": "tab", "shift": true}));
    assert_eq!(at(&h), Some(order[1]), "Shift-Tab goes back");
    ok(&mut h, "ui.key", json!({"key": "tab", "shift": true}));
    assert_eq!(at(&h), Some(order[0]));
    assert_eq!(h.app.session.undo.len(), undo, "a suggestion passed by is not confirmed");
    ok(&mut h, "ui.text", json!({"text": "Typed"}));
    key(&mut h, "tab");
    assert_eq!(at(&h), Some(order[1]));
    assert_eq!(h.app.session.undo.len(), undo + 1, "typed text is saved on the way");
}

#[test]
fn the_box_stays_with_its_face_when_a_face_of_the_photo_is_removed() {
    // the face being named is removed: the box closes, and the face that takes its place in the list is not named
    let (mut h, [_, p1, _]) = people();
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 0)}));
    ok(&mut h, "ui.text", json!({"text": "Bo Ek"}));
    let remove = json!({"command": "photo.removeRegion", "params": {"id": p1.0, "index": 0}});
    ok(&mut h, "engine.execute", remove.clone());
    key(&mut h, "enter");
    assert_eq!((names(&h, p1), at(&h)), (vec![None], None));
    // the face before it is removed: the box goes along with its own face
    let (mut h, [_, p1, _]) = people();
    ok(&mut h, "ui.clickWidget", json!({"id": strip(p1, 1)}));
    ok(&mut h, "ui.text", json!({"text": "Bo Ek"}));
    ok(&mut h, "engine.execute", remove);
    assert_eq!((at(&h), shown(&h)), (Some((p1.0, 0)), "Bo Ek".to_string()));
    key(&mut h, "enter");
    assert_eq!(names(&h, p1), [n("Bo Ek")]);
}

#[test]
fn tab_to_a_tile_out_of_view_scrolls_there_and_keeps_the_box() {
    let many = (0..90).map(|i| region(f64::from(i) * 0.005, None)).collect();
    let (mut h, _) = people_with([many, Vec::new(), Vec::new()]);
    let order: Vec<(u64, usize)> = h.app.caches.unnamed.as_ref().unwrap().3.faces.iter().map(|f| (f.photo, f.index)).collect();
    let drawn = widgets(&mut h, "unnamed-name:");
    let id = |k: &(u64, usize)| format!("unnamed-name:{}:{}", k.0, k.1);
    let first_hidden = order.iter().position(|k| !drawn.contains(&id(k))).expect("more faces than fit the window");
    assert!(first_hidden > 0);
    ok(&mut h, "ui.clickWidget", json!({"id": id(&order[0])}));
    for to in &order[1..=first_hidden] {
        key(&mut h, "tab");
        step(&mut h);
        assert_eq!(at(&h), Some(*to), "the box follows Tab, also to a tile that was out of view");
    }
    assert!(widgets(&mut h, "unnamed-name:").contains(&id(&order[first_hidden])), "the view scrolled to it");
}
