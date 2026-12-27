//! Any edit that takes the active photo out of the view goes on from its place: the photo after it, or the one before it
//! at the end. The rule is the engine's for every command; Compare and Survey opt out with `Session::keeps_active`.
use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_geom::Rect;
use lightcraft_meta::{Region, RegionKind};
use serde_json::json;

use crate::{Selection, Session};

/// 10 photos (`01.jpg`..`10.jpg`, ids 1..=10) that all have the keyword `cat`, the caption `sunset` and a face named Ann.
fn tagged() -> Session {
    let mut s = Session::new();
    for id in 1..=10 {
        let mut photo = Photo::new(
            PhotoId(id),
            Source::File { path: format!("/active-moves-on/{id:02}.jpg") },
            &format!("{id:02}.jpg"),
            "JPEG",
            40,
            30,
            "2026-11-20",
        );
        photo.meta.keywords = vec!["cat".into()];
        photo.meta.caption = "sunset".into();
        photo.meta.regions =
            vec![Region { rect: Rect { x0: 0.1, y0: 0.2, x1: 0.4, y1: 0.6 }, kind: RegionKind::Face, name: Some("Ann".into()), description: None }];
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    s
}

fn open(s: &mut Session, id: u64) {
    s.execute("library.select", &json!({"ids": [id]})).unwrap();
}

#[test]
fn un_naming_a_face_under_a_person_filter_moves_on() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"person": "Ann"})).unwrap();
    open(&mut s, 4);
    s.execute("faces.setName", &json!({"id": 4, "index": 0, "name": null})).unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn removing_a_keyword_under_a_keyword_filter_moves_on() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    open(&mut s, 4);
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn editing_a_caption_under_a_text_search_moves_on() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"text": "sunset"})).unwrap();
    open(&mut s, 4);
    s.execute("photo.setMeta", &json!({"caption": "dawn"})).unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn the_last_photo_of_the_view_hands_on_to_the_one_before_and_an_empty_view_has_none() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    open(&mut s, 10);
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(9)));
    // photos named outright: the active photo still moves on
    s.execute("photo.setMeta", &json!({"ids": [9], "removeKeywords": ["cat"]})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(8)));
    s.execute("photo.setMeta", &json!({"ids": [1, 2, 3, 4, 5, 6, 7, 8], "removeKeywords": ["cat"]})).unwrap();
    assert!(s.visible_cloned().is_empty());
    assert_eq!(s.selection, Selection::default());
}

#[test]
fn a_held_view_keeps_the_photo_and_the_active_photo() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    s.execute("library.holdView", &json!({"on": true})).unwrap();
    assert_eq!(s.visible_cloned().len(), 10);
    open(&mut s, 4);
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    assert!(s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection::single(PhotoId(4)));
}

#[test]
fn a_frontend_that_keeps_the_active_photo_keeps_it_through_edits_and_drags() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    s.execute("library.select", &json!({"ids": [4, 5], "active": 4})).unwrap();
    s.keeps_active = true;
    s.begin_interaction("Exposure").unwrap();
    s.execute("photo.setMeta", &json!({"ids": [4], "removeKeywords": ["cat"]})).unwrap();
    s.end_interaction().unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(4), PhotoId(5)], active: Some(PhotoId(4)) });
}

#[test]
fn edits_that_leave_the_active_photo_in_the_view_change_nothing() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    s.execute("library.select", &json!({"ids": [4, 5], "active": 4})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [6], "removeKeywords": ["cat"]})).unwrap();
    s.execute("photo.setMeta", &json!({"caption": "still here"})).unwrap();
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(4), PhotoId(5)], active: Some(PhotoId(4)) });
}

#[test]
fn the_photo_left_behind_is_the_previous_one_and_keeps_an_auto_version() {
    let mut s = tagged();
    open(&mut s, 4);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
    assert_eq!(s.previous_active, Some(PhotoId(4)));
    let versions = &s.catalog.photo(PhotoId(4)).unwrap().versions;
    assert!(versions.last().is_some_and(|v| v.auto && v.settings.light.exposure == 0.4), "{versions:?}");
}

#[test]
fn a_command_run_through_execute_fn_moves_on_too() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    open(&mut s, 4);
    s.execute_fn("photo.reload", |s| s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]}))).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn a_slider_drag_that_takes_the_photo_out_of_the_view_moves_on_when_it_ends() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "a drag in progress keeps its photo");
    s.end_interaction().unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
    assert_eq!(s.previous_active, Some(PhotoId(4)));
}

#[test]
fn a_drag_started_over_one_that_took_the_photo_out_of_the_view_moves_on_when_it_ends() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    open(&mut s, 4);
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Contrast"})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "a drag in progress keeps its photo");
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn a_drag_started_directly_over_one_that_took_the_photo_out_of_the_view_stays_on_its_photo() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.begin_interaction("Contrast").unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "the new drag is on the same photo");
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 0.2})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(5)).unwrap().edited, None, "the next photo is untouched");
    s.end_interaction().unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
    assert_eq!(s.previous_active, Some(PhotoId(4)));
}

#[test]
fn cancelling_a_drag_keeps_its_photo_unless_the_drag_it_replaced_took_the_photo_out_of_the_view() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.cancel_interaction().unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "the cancelled edit is gone and the photo is in the view again");
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.begin_interaction("Contrast").unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 0.2})).unwrap();
    s.cancel_interaction().unwrap();
    assert!(s.catalog.photo(PhotoId(4)).unwrap().edited.is_some(), "the first drag stays committed");
    assert_eq!(s.selection, Selection::single(PhotoId(5)), "so its photo is out of the view, and the selection moves on");
    assert_eq!(s.previous_active, Some(PhotoId(4)));
}

#[test]
fn a_filter_chosen_during_a_drag_leaves_its_photo_active_until_an_edit_takes_it_out_of_the_new_view() {
    let drag = |s: &mut Session| {
        open(s, 4);
        s.begin_interaction("Exposure").unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    };
    // the filter leaves the photo out, as it may without a drag: neither end of the drag moves on
    for cancel in [true, false] {
        let mut s = tagged();
        drag(&mut s);
        s.execute("library.filter", &json!({"rating": 5})).unwrap();
        if cancel { s.cancel_interaction() } else { s.end_interaction() }.unwrap();
        assert!(!s.visible_cloned().contains(&PhotoId(4)));
        assert_eq!(s.selection, Selection::single(PhotoId(4)), "cancelled: {cancel}");
    }
    // the photo is in the new view until an edit takes it out: the drag moves on from its place there
    let mut s = tagged();
    s.execute("photo.setMeta", &json!({"ids": [5], "removeKeywords": ["cat"]})).unwrap();
    drag(&mut s);
    s.execute("library.filter", &json!({"keyword": "cat"})).unwrap();
    s.execute("photo.setMeta", &json!({"removeKeywords": ["cat"]})).unwrap();
    s.end_interaction().unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(6)));
}

#[test]
fn a_sort_chosen_during_a_drag_decides_which_photo_is_next() {
    // turned round while the photo is still in the view, and after the drag took it out: 3 follows 4 either way
    for edit_first in [false, true] {
        let mut s = tagged();
        s.execute("library.filter", &json!({"edited": false})).unwrap();
        open(&mut s, 4);
        s.begin_interaction("Exposure").unwrap();
        let edit = |s: &mut Session| s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
        if edit_first {
            edit(&mut s);
        }
        s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
        if !edit_first {
            edit(&mut s);
        }
        assert_eq!(s.selection, Selection::single(PhotoId(4)), "a drag in progress keeps its photo");
        s.end_interaction().unwrap();
        assert_eq!(s.selection, Selection::single(PhotoId(3)), "edited first: {edit_first}");
    }
}

#[test]
fn a_direct_edit_takes_the_photo_out_of_a_filter_chosen_during_the_drag_and_moves_on() {
    let mut s = tagged();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    let mut d = (*s.develop_of(PhotoId(4)).unwrap()).clone();
    d.light.exposure = 0.4;
    s.set_develop(PhotoId(4), d, "Exposure").unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    s.end_interaction().unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
}

#[test]
fn selecting_the_photo_a_drag_took_out_of_the_view_keeps_it() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    open(&mut s, 4);
    assert!(s.interaction.is_none(), "selecting ends the drag");
    assert!(!s.visible_cloned().contains(&PhotoId(4)));
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "the photo the call named");
}

#[test]
fn a_selection_hands_on_to_the_nearest_survivor_after_the_photo_or_else_before_it() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"person": "Ann"})).unwrap();
    s.execute("library.select", &json!({"ids": [3, 4, 5], "active": 4})).unwrap();
    s.execute("faces.setName", &json!({"id": 4, "index": 0, "name": null})).unwrap();
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(3), PhotoId(5)], active: Some(PhotoId(5)) });
    s.execute("library.select", &json!({"ids": [3, 5], "active": 5})).unwrap();
    s.execute("faces.setName", &json!({"id": 5, "index": 0, "name": null})).unwrap();
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(3)], active: Some(PhotoId(3)) });
}

#[test]
fn a_drag_that_itself_takes_the_photo_out_of_the_view_moves_on_when_the_command_ends_it() {
    let mut s = tagged();
    s.execute("library.filter", &json!({"edited": false})).unwrap();
    open(&mut s, 4);
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    assert!(!s.visible_cloned().contains(&PhotoId(4)), "the drag itself edits the photo out of Unedited");
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "a drag in progress keeps its photo");
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(PhotoId(5)));
    assert_eq!(s.previous_active, Some(PhotoId(4)));
}
