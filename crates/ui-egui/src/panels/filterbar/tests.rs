//! Pointer/filter regressions run against both pickers; keyboard activation is an SDK-port accessibility improvement.
use std::time::Duration;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(15);

pub(super) fn ask(h: &mut Headless, method: &str, params: Value) {
    let result = h.request(method, params.clone(), T);
    assert_eq!(result["ok"], true, "{method} {params}: {result}");
    h.step();
    h.step();
}

pub(super) fn fixture(width: f32) -> Headless {
    fixture_in([width, 900.0])
}

pub(super) fn fixture_in(size: [f32; 2]) -> Headless {
    let mut session = lightcraft_engine::Session::new();
    for (id, kind, rating) in [(101, MediaKind::Image, 5), (102, MediaKind::Raw, 4), (103, MediaKind::Image, 1)] {
        let mut photo = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("fixture-{id}"), "JPEG", 64, 64, "2026-11-19T00:00:00");
        photo.kind = kind;
        photo.rating = rating;
        session.commit("fixture", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    app.ui.filter_bar = true;
    let mut h = Headless::new(app, size, 1.0);
    h.step();
    h.step();
    h
}

pub(super) fn visible(h: &mut Headless) -> Vec<u64> {
    h.app.session.visible_cloned().iter().map(|id| id.0).collect()
}

/// Use the real rendered option's text bounds, not a fixed screenshot coordinate or a direct
/// command dispatch. This also works on the previous native picker, which has no option IDs.
fn pick(h: &mut Headless, text: &str) {
    pick_from(h, "dropdown:filter-kind", text);
}

fn pick_from(h: &mut Headless, dropdown: &str, text: &str) {
    ask(h, "ui.clickWidget", json!({"id": dropdown}));
    let pos = h
        .view
        .painted_shapes()
        .iter()
        .rev()
        .find_map(|shape| match shape {
            egui::Shape::Text(shape) if shape.galley.job.text == text => Some(shape.pos + shape.galley.rect.center().to_vec2()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("visible option {text:?} not painted"));
    ask(h, "ui.click", json!({"x": pos.x, "y": pos.y}));
}

/// The camera picker shows the names of the Info panel, and filters by what the files say. Cameras that would read the
/// same (here a raw and its DNG) keep what the files say, so the rows can be told apart.
#[test]
fn the_camera_picker_shows_plain_names() {
    let mut h = fixture(1400.0);
    let set = |h: &mut Headless, id: u64, make: &str, camera: &str| {
        let mut meta = h.app.session.catalog.photo(PhotoId(id)).unwrap().meta.clone();
        (meta.make, meta.camera) = (make.into(), camera.into());
        h.app.session.commit("fixture", Op::SetMeta { id: PhotoId(id), meta: Box::new(meta) }).unwrap();
        h.step();
    };
    set(&mut h, 101, "NIKON CORPORATION", "NIKON CORPORATION NIKON D7100");
    set(&mut h, 102, "NIKON CORPORATION", "NIKON CORPORATION NIKON D750");
    pick_from(&mut h, "dropdown:filter-camera", "Nikon D750");
    assert_eq!(visible(&mut h), vec![102]);
    let on_button = |h: &Headless, text: &str| {
        let button = h.app.widgets.iter().find(|(id, _)| id == "dropdown:filter-camera").unwrap().1;
        h.view
            .painted_shapes()
            .iter()
            .any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == text && button.contains(t.pos + t.galley.rect.center().to_vec2())))
    };
    assert!(on_button(&h, "Nikon D750"));
    set(&mut h, 103, "NIKON", "NIKON D7100");
    pick_from(&mut h, "dropdown:filter-camera", "NIKON D7100");
    assert_eq!(visible(&mut h), vec![103]);
    // the maker alone corrected: it says which words of the name are the model's
    set(&mut h, 102, "", "ACME COMPUTER Computer 1000");
    set(&mut h, 102, "ACME COMPUTER", "ACME COMPUTER Computer 1000");
    pick_from(&mut h, "dropdown:filter-camera", "Acme Computer 1000");
    assert_eq!(visible(&mut h), vec![102]);
}

/// A name that is also what another camera's row says is not shown in place of the camera's own text, whether that other
/// camera's name is shared too or it has no name.
#[test]
fn no_two_cameras_of_the_picker_read_the_same() {
    let mut h = fixture(1400.0);
    let shared = [(101, "Canon", "Canon Canon EOS R5"), (102, "CANON", "CANON Canon EOS R5"), (103, "Canon", "Canon Canon Canon EOS R5")];
    let nameless = [(101, "CAMERA", "CAMERA"), (102, "IMAGING", "IMAGING CAMERA")];
    for cameras in [&shared[..], &nameless[..]] {
        for (id, make, camera) in cameras {
            let mut meta = h.app.session.catalog.photo(PhotoId(*id)).unwrap().meta.clone();
            (meta.make, meta.camera) = ((*make).into(), (*camera).into());
            h.app.session.commit("fixture", Op::SetMeta { id: PhotoId(*id), meta: Box::new(meta) }).unwrap();
        }
        let values = h.app.caches.filter_values(&h.app.session.catalog);
        assert!(cameras.iter().all(|(_, _, camera)| values.cameras.iter().any(|c| c == camera)));
        let rows: Vec<&String> = values.cameras.iter().map(|c| values.camera_names.get(c).unwrap_or(c)).collect();
        let distinct: std::collections::HashSet<_> = rows.iter().collect();
        assert_eq!(distinct.len(), rows.len(), "{rows:?}");
    }
}

#[test]
fn missing_metadata_picker_combines_with_the_rating_and_clears_just_itself() {
    let mut h = fixture(1400.0);
    h.app.ui.language = crate::i18n::Locale::En;
    h.view.ctx.enable_accesskit();
    ask(&mut h, "engine.execute", json!({"command":"library.select","params":{"ids":[101]}}));
    ask(&mut h, "engine.execute", json!({"command":"photo.setMeta","params":{"ids":[101],"caption":"A hill"}}));
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"rating":4}}));
    let before = visible(&mut h);
    assert_eq!(before.len(), 2);
    pick_from(&mut h, "dropdown:filter-missing", "Caption");
    assert_eq!(visible(&mut h), vec![102]);
    let opener = h.app.widgets.iter().find(|(id, _)| id == "dropdown:filter-missing").unwrap().1;
    assert!(h.view.painted_shapes().iter().any(|s| matches!(s,
        egui::Shape::Text(t) if t.galley.job.text == "Missing Caption" && opener.contains(t.pos + t.galley.rect.center().to_vec2())
    )));
    let names: Vec<_> = h
        .view
        .accesskit
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .filter_map(|(_, n)| n.label().filter(|label| label.starts_with("Missing")).map(|label| (n.role(), label)))
        .collect();
    assert!(names.iter().any(|(role, name)| *role == egui::accesskit::Role::Button && name.starts_with("Missing Caption")), "{names:?}");
    pick_from(&mut h, "dropdown:filter-missing", "Any photo");
    assert_eq!(visible(&mut h), before);
}

#[test]
fn filter_kind_real_input_apply_cancel_no_match_and_clear_exact_identities() {
    for width in [1100.0, 1900.0] {
        let mut h = fixture(width);
        let all = visible(&mut h);
        assert_eq!(all.len(), 3);
        assert!(all.contains(&101) && all.contains(&102) && all.contains(&103));
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [102]}}));
        // Clear must clear the complete filter and the search field, not only this picker.
        ask(&mut h, "engine.execute", json!({"command": "library.filter", "params": {"rating": 3, "text": "fixture"}}));
        h.app.ui.search = "fixture".into();
        let before = visible(&mut h);
        assert_eq!(before.len(), 2);
        assert!(before.contains(&101) && before.contains(&102));
        let filter = h.app.session.filter.clone();
        let selection = h.app.session.selection.clone();
        let active = h.app.session.active();
        ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:filter-kind"}));
        ask(&mut h, "ui.key", json!({"key": "ArrowDown"}));
        assert_eq!(h.app.session.filter, filter, "uncommitted proposal does not change the library");
        ask(&mut h, "ui.key", json!({"key": "Escape"}));
        assert_eq!(h.app.session.filter, filter);
        assert_eq!(h.app.session.selection, selection);
        assert_eq!(h.app.session.active(), active);
        assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "Escape belongs to the open menu, not Back");
        assert_eq!(visible(&mut h), before);
        pick(&mut h, "Raw");
        assert_eq!(h.app.session.filter.kind, Some(MediaKind::Raw));
        assert_eq!(h.app.session.filter.rating, 3, "choosing kind preserves unrelated constraints");
        assert_eq!(h.app.session.filter.text, "fixture");
        assert_eq!(visible(&mut h), vec![102]);
        pick(&mut h, "Videos");
        assert_eq!(h.app.session.filter.kind, Some(MediaKind::Video));
        assert_eq!(visible(&mut h), Vec::<u64>::new(), "a valid filter can match no photos");
        ask(&mut h, "ui.clickWidget", json!({"id": "button:filterClear"}));
        assert_eq!(h.app.session.filter, Default::default());
        assert_eq!(h.app.ui.search, "");
        assert_eq!(visible(&mut h), all, "clear restores the exact prior order and identities");
    }
}

#[test]
fn a_kind_command_replaces_the_jpeg_choice_in_both_directions() {
    let mut h = fixture(1400.0);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"rating":3,"jpegOnly":true}}));
    assert_eq!(visible(&mut h), vec![101]);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"kind":"raw"}}));
    assert_eq!(visible(&mut h), vec![102]);
    assert!(!h.app.session.filter.jpeg_only);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"jpegOnly":true}}));
    assert_eq!(visible(&mut h), vec![101]);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"kind":"video"}}));
    assert_eq!(h.app.session.filter.kind, Some(MediaKind::Video));
    assert!(!h.app.session.filter.jpeg_only);
    let before = h.app.session.filter.clone();
    assert!(h.app.session.execute("library.filter", &json!({"kind":"raw","jpegOnly":true})).is_err());
    assert_eq!(h.app.session.filter, before);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"jpegOnly":true}}));
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"kind":null}}));
    let mut photos = visible(&mut h);
    photos.sort_unstable();
    assert_eq!(photos, vec![101, 102], "clearing the kind kept the rating");
}

#[test]
fn jpeg_picker_replaces_raw_and_clears_without_dropping_the_rating() {
    let mut h = fixture(1400.0);
    ask(&mut h, "engine.execute", json!({"command":"library.filter","params":{"rating":3,"kind":"raw"}}));
    assert_eq!(visible(&mut h), vec![102]);
    pick(&mut h, "JPEG");
    assert_eq!(visible(&mut h), vec![101]);
    let album = h.app.session.execute("album.createSmart", &json!({"name":"JPEG selects"})).unwrap();
    pick(&mut h, "All types");
    let mut both = visible(&mut h);
    both.sort_unstable();
    assert_eq!(both, vec![101, 102]);
    ask(&mut h, "engine.execute", json!({"command":"library.clearFilter"}));
    ask(&mut h, "engine.execute", json!({"command":"library.source","params":{"kind":"album","id":album["id"]}}));
    assert_eq!(visible(&mut h), vec![101]);
}

#[test]
fn filter_kind_pointer_choice_and_clear_keep_grid_shortcuts() {
    let mut h = fixture(1900.0);
    let all = visible(&mut h);
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [all[0]]}}));
    pick(&mut h, "Photos");
    let focused = h.view.ctx.memory(|memory| memory.focused());
    assert!(
        !h.view.ctx.egui_wants_keyboard_input(),
        "a pointer menu choice releases keyboard ownership: {focused:?}, response={:?}",
        focused.and_then(|id| h.view.ctx.read_response(id)),
    );
    let photos = visible(&mut h);
    let first = photos[0];
    let next = photos[1];
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [first]}}));
    ask(&mut h, "ui.key", json!({"key": "ArrowRight"}));
    assert_eq!(h.app.session.active(), Some(PhotoId(next)), "after a mouse pick, grid arrows still navigate photos");
    ask(&mut h, "ui.key", json!({"key": "4"}));
    assert_eq!(h.app.session.catalog.photo(PhotoId(next)).unwrap().rating, 4, "photo rating key still dispatches");
    ask(&mut h, "ui.clickWidget", json!({"id": "button:filterClear"}));
    assert_eq!(visible(&mut h), all);
    ask(&mut h, "ui.key", json!({"key": "2"}));
    assert_eq!(h.app.session.catalog.photo(PhotoId(next)).unwrap().rating, 2, "mouse Clear returns keyboard ownership to the grid");
}

#[test]
fn filter_kind_closed_hover_wheel_does_not_change_filter() {
    let mut h = fixture(1900.0);
    let before = visible(&mut h);
    let filter = h.app.session.filter.clone();
    ask(&mut h, "ui.hoverWidget", json!({"id": "dropdown:filter-kind"}));
    ask(&mut h, "ui.scroll", json!({"dy": -120, "unit": "point"}));
    for _ in 0..40 {
        h.step();
    }
    assert_eq!(h.app.session.filter, filter, "scrolling across a closed, unarmed picker does not edit it");
    assert_eq!(visible(&mut h), before);
    pick(&mut h, "Photos");
    let filter = h.app.session.filter.clone();
    let before = visible(&mut h);
    // Leaving the list and returning to the closed field must not leave pointer arming behind.
    ask(&mut h, "ui.move", json!({"x": 10, "y": 10}));
    ask(&mut h, "ui.hoverWidget", json!({"id": "dropdown:filter-kind"}));
    ask(&mut h, "ui.scroll", json!({"dy": -120, "unit": "point"}));
    for _ in 0..40 {
        h.step();
    }
    assert_eq!(h.app.session.filter, filter);
    assert_eq!(visible(&mut h), before);
}

// Clean-main control reaches the native opener but cannot choose a row by keyboard.
// The port deliberately completes that accessible route rather than treating it as parity.
#[test]
fn filter_kind_tab_enter_navigation_preserves_opener_focus() {
    let mut h = fixture(1900.0);
    let opener = h.app.widgets.iter().find(|(id, _)| id == "dropdown:filter-kind").unwrap().1;
    let mut reached = None;
    let mut seen = Vec::new();
    for _ in 0..80 {
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        let focused = h.view.ctx.memory(|memory| memory.focused());
        seen.push((focused, focused.and_then(|id| h.view.ctx.read_response(id)).map(|response| response.rect)));
        if focused.and_then(|id| h.view.ctx.read_response(id)).is_some_and(|response| response.rect == opener) {
            reached = focused;
            break;
        }
    }
    let focused = reached.unwrap_or_else(|| panic!("Tab reaches the native Type opener at {opener:?}; actual focus path: {seen:?}"));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    ask(&mut h, "ui.key", json!({"key": "ArrowDown"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(h.app.session.filter.kind, Some(MediaKind::Image), "keyboard choice activates Photos");
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(focused), "keyboard activation returns focus to the opener");
    let filter = h.app.session.filter.clone();
    ask(&mut h, "ui.key", json!({"key": "Space"}));
    assert!(h.app.widgets.iter().any(|(id, _)| id == "filter:kind-image"), "Space opens the real SDK rows");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(h.app.session.filter, filter, "keyboard cancellation applies nothing");
    // (the closing menu holds the focus on its row for the few frames it fades out; then it goes back to the opener)
    for _ in 0..20 {
        h.step();
    }
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(focused), "Escape returns focus to the opener");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    // (a closed framework menu fades out for a few frames and holds Tab until it is gone)
    for _ in 0..20 {
        h.step();
    }
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    assert_ne!(h.view.ctx.memory(|memory| memory.focused()), Some(focused), "Tab can leave the opener");
}

#[test]
fn filter_kind_pointer_cancel_keeps_the_grid_keyboard_owner() {
    let mut h = fixture(1900.0);
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [101]}}));
    let filter = h.app.session.filter.clone();
    ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:filter-kind"}));
    ask(&mut h, "ui.key", json!({"key": "ArrowDown"}));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(h.app.session.filter, filter);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    for _ in 0..20 {
        h.step();
    }
    ask(&mut h, "ui.key", json!({"key": "2"}));
    assert_eq!(h.app.session.catalog.photo(PhotoId(101)).unwrap().rating, 2, "cancelling the menu gives the next rating key to the grid");
}
