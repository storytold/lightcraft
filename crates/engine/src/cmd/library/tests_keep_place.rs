//! A filter or source change that hides the active photo goes on from its place: its nearest shown neighbour is
//! active, and the photo comes back when the view shows it again, unless the user selected something else (#4837).
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::{Selection, Session};

/// Photos 1 to 6 in file-name order, photo 3 rejected.
fn six() -> Session {
    let mut s = Session::new();
    for id in 1..=6 {
        let path = format!("/lightcraft-keep-place/{id}.jpg");
        let photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.jpg"), "JPEG", 40, 30, "2026-10-19");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    run(&mut s, "library.sort", json!({"key": "fileName", "ascending": true}));
    run(&mut s, "photo.reject", json!({"ids": [3]}));
    s
}

fn run(s: &mut Session, command: &str, params: Value) -> Value {
    s.execute(command, &params).unwrap()
}

fn select(s: &mut Session, id: u64) {
    run(s, "library.select", json!({"ids": [id]}));
}

fn hide_rejects(s: &mut Session) {
    run(s, "library.filter", json!({"flags": ["pick", "none"]}));
}

fn album(s: &mut Session, ids: &[u64]) -> Value {
    let id = run(s, "album.create", json!({"name": "Some"}))["id"].clone();
    run(s, "album.addPhotos", json!({"id": id, "ids": ids}));
    id
}

fn active(s: &Session) -> Option<u64> {
    s.selection.active.map(|p| p.0)
}

#[test]
fn a_filter_that_hides_the_active_photo_goes_to_its_neighbour_and_clearing_it_brings_it_back() {
    let mut s = six();
    select(&mut s, 3);
    hide_rejects(&mut s);
    assert_eq!(s.selection, Selection::single(PhotoId(4)), "the photo after it");
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(s.selection, Selection::single(PhotoId(3)));
    // at the end of the view, the photo before it
    select(&mut s, 6);
    run(&mut s, "photo.reject", json!({"ids": [6]}));
    hide_rejects(&mut s);
    assert_eq!(active(&s), Some(5));
}

#[test]
fn a_photo_selected_in_the_meantime_stays_selected() {
    let mut s = six();
    select(&mut s, 3);
    hide_rejects(&mut s);
    run(&mut s, "library.next", json!({}));
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(active(&s), Some(5));
    // also when the user ends up back on the photo that stood in
    select(&mut s, 3);
    hide_rejects(&mut s);
    run(&mut s, "library.next", json!({}));
    run(&mut s, "library.previous", json!({}));
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(active(&s), Some(4));
}

#[test]
fn another_source_shows_the_neighbour_and_coming_back_restores_the_photo() {
    let mut s = six();
    let a = album(&mut s, &[1, 5, 6]);
    select(&mut s, 3);
    run(&mut s, "library.source", json!({"kind": "album", "id": a}));
    assert_eq!(active(&s), Some(5), "the next photo the album has, not its first");
    // through a source that shows nothing
    run(&mut s, "library.source", json!({"kind": "picks"}));
    assert_eq!(s.selection, Selection::default());
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.selection, Selection::single(PhotoId(3)));
}

#[test]
fn a_search_that_empties_the_view_gives_the_selection_back() {
    let mut s = six();
    run(&mut s, "library.select", json!({"ids": [2, 3], "active": 3}));
    run(&mut s, "library.filter", json!({"text": "no such photo"}));
    assert_eq!(s.selection, Selection::default());
    run(&mut s, "library.filter", json!({"text": ""}));
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(2), PhotoId(3)], active: Some(PhotoId(3)) });
    // a filter chooses no photo for someone who had none
    s.selection = Selection::default();
    hide_rejects(&mut s);
    assert_eq!(s.selection, Selection::default());
}

#[test]
fn a_photo_inside_a_collapsed_stack_is_stood_in_for_by_the_stack() {
    let mut s = six();
    let a = album(&mut s, &[5]);
    run(&mut s, "library.select", json!({"ids": [2, 5]}));
    run(&mut s, "stack.group", json!({"ids": [2, 5], "top": 2, "collapsed": true}));
    run(&mut s, "library.source", json!({"kind": "album", "id": a}));
    select(&mut s, 5);
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(active(&s), Some(2));
}

#[test]
fn arrows_go_on_from_a_photo_an_edit_hid() {
    let mut s = six();
    run(&mut s, "photo.unflag", json!({"ids": [3]}));
    hide_rejects(&mut s);
    for (command, expected) in [("library.next", 4), ("library.previous", 2)] {
        select(&mut s, 3);
        run(&mut s, "photo.reject", json!({"ids": [3]}));
        run(&mut s, command, json!({}));
        assert_eq!(active(&s), Some(expected), "{command}");
        run(&mut s, "photo.unflag", json!({"ids": [3]}));
    }
}

#[test]
fn deleting_a_hidden_active_photo_selects_its_neighbour() {
    let mut s = six();
    run(&mut s, "photo.unflag", json!({"ids": [3]}));
    hide_rejects(&mut s);
    select(&mut s, 3);
    run(&mut s, "photo.reject", json!({"ids": [3]}));
    run(&mut s, "photo.delete", json!({}));
    assert_eq!(s.selection, Selection::single(PhotoId(4)));
}

#[test]
fn choosing_the_photo_that_stood_in_keeps_it() {
    for (command, params) in
        [("library.select", json!({"ids": [4]})), ("library.selectNone", json!({})), ("library.selectBy", json!({"flag": "none"}))]
    {
        let mut s = six();
        select(&mut s, 3);
        hide_rejects(&mut s);
        run(&mut s, command, params);
        run(&mut s, "photo.rate", json!({"rating": 2}));
        run(&mut s, "library.clearFilter", json!({}));
        assert_ne!(active(&s), Some(3), "{command}");
    }
    // an arrow at the end of the view, which stays on the photo that stood in
    let mut s = six();
    run(&mut s, "photo.reject", json!({"ids": [6]}));
    select(&mut s, 6);
    hide_rejects(&mut s);
    run(&mut s, "library.next", json!({}));
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(active(&s), Some(5));
    // rating it without choosing it is no choice
    let mut s = six();
    select(&mut s, 3);
    hide_rejects(&mut s);
    run(&mut s, "photo.rate", json!({"rating": 2}));
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(active(&s), Some(3));
}

#[test]
fn a_photo_only_outside_the_views_narrowing_is_left_active() {
    let mut s = six();
    let a = album(&mut s, &[1, 2, 5]);
    run(&mut s, "photo.rate", json!({"ids": [1, 2, 4], "rating": 3}));
    run(&mut s, "photo.pick", json!({"ids": [1]}));
    s.narrow = Some(serde_json::from_value(json!({"rules": [{"field": "rating", "op": "is", "value": 3}]})).unwrap());
    select(&mut s, 5);
    hide_rejects(&mut s);
    assert_eq!(active(&s), Some(5), "the filter doesn't hide it");
    run(&mut s, "library.source", json!({"kind": "album", "id": a}));
    assert_eq!(active(&s), Some(5), "nor does the album");
    // a filter that does hide it goes to a photo the narrowing shows, and gives it back once the narrowing shows it too
    run(&mut s, "library.filter", json!({"flags": ["pick"]}));
    assert_eq!(active(&s), Some(1));
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(active(&s), Some(1), "still hidden");
    s.narrow = None;
    run(&mut s, "library.filter", json!({"text": "jpg"}));
    assert_eq!(active(&s), Some(5));
}

#[test]
fn a_photo_that_came_back_by_an_edit_is_not_returned_to_later() {
    let mut s = six();
    select(&mut s, 3);
    hide_rejects(&mut s);
    run(&mut s, "photo.unflag", json!({"ids": [3]}));
    run(&mut s, "library.filter", json!({"rating": 0}));
    assert_eq!(active(&s), Some(4), "photo 3 was back on screen before this filter change");
}

#[test]
fn a_selection_that_comes_back_in_parts_comes_back_whole() {
    let mut s = six();
    for (id, rating) in [(2, 5), (3, 3), (4, 1)] {
        run(&mut s, "photo.rate", json!({"ids": [id], "rating": rating}));
    }
    run(&mut s, "library.select", json!({"ids": [2, 3, 4], "active": 3}));
    run(&mut s, "library.filter", json!({"rating": 4}));
    assert_eq!(s.selection, Selection::single(PhotoId(2)));
    run(&mut s, "library.filter", json!({"rating": 2}));
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(2), PhotoId(3)], active: Some(PhotoId(3)) });
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(s.selection, Selection { ids: vec![PhotoId(2), PhotoId(3), PhotoId(4)], active: Some(PhotoId(3)) });
}

#[test]
fn leaving_missing_photos_checks_no_file_again() {
    let mut s = six();
    let checks = Arc::new(AtomicUsize::new(0));
    let count = checks.clone();
    s.media.availability.set_probe(Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        false
    }));
    let edit_and_count = |s: &mut Session, rating: u8, command: &str, params: Value| {
        // an edit makes the listed view stale
        run(s, "photo.rate", json!({"ids": [2], "rating": rating}));
        checks.store(0, Ordering::Relaxed);
        run(s, command, params);
        checks.load(Ordering::Relaxed)
    };
    run(&mut s, "library.source", json!({"kind": "missing"}));
    select(&mut s, 3);
    // five of the six are not rejected
    assert!(edit_and_count(&mut s, 1, "library.filter", json!({"flags": ["pick", "none"]})) <= 5, "only the new view's files are checked");
    assert_eq!(edit_and_count(&mut s, 2, "library.source", json!({"kind": "all"})), 0);
}

#[test]
fn a_hidden_active_photo_of_several_selected_passes_to_its_neighbour() {
    let mut s = six();
    run(&mut s, "library.select", json!({"ids": [1, 2, 3, 4, 5, 6], "active": 3}));
    hide_rejects(&mut s);
    let ids = |ids: &[u64]| ids.iter().map(|id| PhotoId(*id)).collect::<Vec<_>>();
    assert_eq!(s.selection, Selection { ids: ids(&[1, 2, 4, 5, 6]), active: Some(PhotoId(4)) });
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(s.selection, Selection { ids: ids(&[1, 2, 3, 4, 5, 6]), active: Some(PhotoId(3)) });
    // a collapsed stack still stands in for its own photo, beside the others that stay selected
    let a = album(&mut s, &[5, 6]);
    run(&mut s, "library.select", json!({"ids": [2, 5]}));
    run(&mut s, "stack.group", json!({"ids": [2, 5], "top": 2, "collapsed": true}));
    run(&mut s, "library.source", json!({"kind": "album", "id": a}));
    run(&mut s, "library.select", json!({"ids": [6, 5], "active": 5}));
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.selection, Selection { ids: ids(&[6, 2]), active: Some(PhotoId(2)) });
}

#[test]
fn after_a_view_that_showed_nothing_the_next_one_goes_on_from_the_same_place() {
    let mut s = six();
    let a = album(&mut s, &[1, 5, 6]);
    select(&mut s, 3);
    run(&mut s, "library.source", json!({"kind": "picks"}));
    run(&mut s, "library.source", json!({"kind": "album", "id": a}));
    assert_eq!(active(&s), Some(5), "the photo after 3, not the album's first");
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(active(&s), Some(3));
}

/// [`six`] with photos 1, 4 and 5 in an expanded stack: the view lists 1 4 5 2 3 6.
fn expanded_stack() -> Session {
    let mut s = six();
    run(&mut s, "library.select", json!({"ids": [1, 4, 5]}));
    run(&mut s, "stack.group", json!({"ids": [1, 4, 5], "top": 1, "collapsed": false}));
    s
}

#[test]
fn a_photo_of_an_expanded_stack_is_stood_in_for_by_its_neighbour() {
    let mut s = expanded_stack();
    select(&mut s, 4);
    run(&mut s, "photo.reject", json!({"ids": [4]}));
    hide_rejects(&mut s);
    assert_eq!(active(&s), Some(5), "the photo after it, not the stack's first");
}

#[test]
fn arrows_from_a_hidden_photo_follow_the_order_the_stacks_give_the_view() {
    let mut s = expanded_stack();
    hide_rejects(&mut s);
    for (hidden, previous) in [(4, 1), (2, 5)] {
        select(&mut s, hidden);
        run(&mut s, "photo.reject", json!({"ids": [hidden]}));
        run(&mut s, "library.previous", json!({}));
        assert_eq!(active(&s), Some(previous), "before {hidden}");
        run(&mut s, "photo.unflag", json!({"ids": [hidden]}));
    }
}

#[test]
fn an_open_edit_ends_before_the_view_picks_the_photo_that_stands_in() {
    let mut s = six();
    select(&mut s, 3);
    run(&mut s, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
    run(&mut s, "develop.autoSync", json!({"on": true}));
    run(&mut s, "library.select", json!({"ids": [3, 4], "active": 3}));
    run(&mut s, "develop.beginInteraction", json!({"label": "Exposure"}));
    run(&mut s, "develop.set", json!({"control": "light.exposure", "value": 1.5}));
    // the drag, once it ends, edits photo 4 too, which then is not one of the unedited photos either
    run(&mut s, "library.filter", json!({"edited": false}));
    let shown = s.visible().to_vec();
    assert!(s.selection.active.is_some_and(|a| shown.contains(&a)), "active {:?} is not shown: {shown:?}", s.selection.active);
}

#[test]
fn a_photo_list_growing_during_a_drag_ends_it_only_to_give_something_back() {
    let mut s = six();
    for (id, rating) in [(2, 5), (3, 3), (4, 1)] {
        run(&mut s, "photo.rate", json!({"ids": [id], "rating": rating}));
    }
    run(&mut s, "develop.autoSync", json!({"on": true}));
    run(&mut s, "library.select", json!({"ids": [2, 3, 4], "active": 3}));
    run(&mut s, "library.filter", json!({"rating": 4}));
    run(&mut s, "library.filter", json!({"rating": 2}));
    run(&mut s, "develop.beginInteraction", json!({"label": "Exposure"}));
    run(&mut s, "develop.set", json!({"control": "light.exposure", "value": 1.5}));
    // an import batch arrives while photo 4 still waits to come back: nothing to give back yet
    let before = s.view_listing();
    let path = "/lightcraft-keep-place/7.jpg".to_string();
    let mut photo = Photo::new(PhotoId(7), Source::File { path }, "7.jpg", "JPEG", 40, 30, "2026-10-19");
    photo.rating = 5;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    assert_eq!(s.view_listing().len(), before.len() + 1);
    s.keep_active_in_view(&before);
    assert!(s.interaction.is_some(), "the drag goes on");
    // photo 4 comes back into the selection: the drag ends first, so it doesn't take the edit
    run(&mut s, "library.clearFilter", json!({}));
    assert_eq!(s.selection.ids.len(), 3);
    assert!(s.interaction.is_none());
    let exposure = |id| s.develop_of(PhotoId(id)).map(|d| d.light.exposure);
    assert_eq!((exposure(2), exposure(4)), (Some(1.5), Some(0.0)));
}

#[test]
fn passing_through_a_view_that_showed_nothing_keeps_to_the_selected_photos() {
    let mut s = six();
    for (id, rating) in [(1, 5), (4, 5)] {
        run(&mut s, "photo.rate", json!({"ids": [id], "rating": rating}));
    }
    run(&mut s, "library.select", json!({"ids": [1, 3], "active": 3}));
    run(&mut s, "library.filter", json!({"text": "no such photo"}));
    run(&mut s, "library.filter", json!({"text": "", "rating": 4}));
    // as going there directly: the selected photo still shown, not the neighbour
    assert_eq!(s.selection, Selection::single(PhotoId(1)));
}

/// Delete takes the selection: a photo that waited to come back with the active one, in a view that hides it, is not in it.
#[test]
fn delete_spares_a_photo_the_view_hides_when_the_active_one_comes_back() {
    let mut s = six();
    let (first, second) = (album(&mut s, &[1]), album(&mut s, &[2]));
    run(&mut s, "library.select", json!({"ids": [1, 2], "active": 1}));
    run(&mut s, "library.source", json!({"kind": "album", "id": second}));
    assert_eq!(s.selection, Selection::single(PhotoId(2)));
    run(&mut s, "library.source", json!({"kind": "album", "id": first}));
    assert_eq!(s.selection, Selection::single(PhotoId(1)));
    // both come back where both are shown
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.selection.ids.len(), 2);
    run(&mut s, "library.source", json!({"kind": "album", "id": second}));
    run(&mut s, "library.source", json!({"kind": "album", "id": first}));
    run(&mut s, "photo.delete", json!({}));
    let deleted: Vec<u64> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id.0).collect();
    assert_eq!(deleted, [1]);
}

/// Photos 5 and 1 in a collapsed stack with 5 on top, shown where 1 is listed: the view lists 5 2 3 4 6.
#[test]
fn arrows_from_a_hidden_photo_go_to_the_ones_shown_beside_it() {
    for (command, expected) in [("library.next", 6), ("library.previous", 3)] {
        let mut s = six();
        run(&mut s, "photo.unflag", json!({"ids": [3]}));
        run(&mut s, "library.select", json!({"ids": [5, 1]}));
        run(&mut s, "stack.group", json!({"ids": [5, 1], "top": 5, "collapsed": true}));
        hide_rejects(&mut s);
        select(&mut s, 4);
        assert_eq!(s.visible(), [5, 2, 3, 4, 6].map(PhotoId));
        run(&mut s, "photo.reject", json!({"ids": [4]}));
        run(&mut s, command, json!({}));
        assert_eq!(active(&s), Some(expected), "{command}");
    }
}

/// However the hidden photo of an expanded stack goes, or the view changes after, its neighbour there is next.
#[test]
fn a_hidden_photo_of_an_expanded_stack_leaves_its_place_to_its_neighbour() {
    for (command, params) in
        [("photo.delete", json!({})), ("photo.deletePermanently", json!({})), ("library.filter", json!({"flags": ["pick", "none"], "text": "jpg"}))]
    {
        let mut s = expanded_stack();
        hide_rejects(&mut s);
        select(&mut s, 4);
        run(&mut s, "photo.reject", json!({"ids": [4]}));
        run(&mut s, command, params);
        assert_eq!(active(&s), Some(5), "{command}");
    }
}

/// Closing the stack of the photo standing in is no choice of another photo: the hidden one still comes back.
#[test]
fn a_stack_closed_over_the_photo_that_stood_in_still_gives_the_hidden_one_back() {
    for command in ["stack.collapseAll", "stack.auto"] {
        let mut s = six();
        if command == "stack.collapseAll" {
            run(&mut s, "library.select", json!({"ids": [2, 4]}));
            run(&mut s, "stack.group", json!({"ids": [2, 4], "top": 2, "collapsed": false}));
        }
        // (taken in one burst, which is what automatic stacking goes by)
        for id in [2, 4] {
            let mut photo = Photo::clone(s.catalog.photo(PhotoId(id)).unwrap());
            photo.captured = Some("2026-10-19T08:00:00".into());
            s.catalog.apply(Op::RemovePhoto { id: photo.id }).unwrap();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        run(&mut s, "library.select", json!({"ids": [3, 4], "active": 3}));
        hide_rejects(&mut s);
        assert_eq!(s.selection, Selection::single(PhotoId(4)));
        run(&mut s, command, if command == "stack.auto" { json!({"ids": [2, 4]}) } else { json!({}) });
        assert_eq!(s.selection, Selection::single(PhotoId(2)), "{command}: the stack's top");
        run(&mut s, "library.clearFilter", json!({}));
        assert_eq!(active(&s), Some(3), "{command}");
    }
}

/// Delete takes the selection: a photo the map's own filter hides doesn't come back into it with the active one.
#[test]
fn delete_spares_a_photo_the_views_narrowing_hides_when_the_active_one_comes_back() {
    let mut s = six();
    let other = album(&mut s, &[4]);
    run(&mut s, "photo.rate", json!({"ids": [1], "rating": 5}));
    run(&mut s, "library.select", json!({"ids": [1, 2], "active": 1}));
    run(&mut s, "library.source", json!({"kind": "album", "id": other}));
    s.narrow = Some(serde_json::from_value(json!({"rules": [{"field": "rating", "op": "is", "value": 5}]})).unwrap());
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.selection, Selection::single(PhotoId(1)));
    run(&mut s, "photo.delete", json!({}));
    let deleted: Vec<u64> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id.0).collect();
    assert_eq!(deleted, [1]);
}

/// Nor does the active photo itself come back while the map's own filter hides it, or the one that stood in stay when it
/// is hidden too: Delete takes only what is shown. It comes back with the next change of view that shows it.
#[test]
fn a_photo_the_views_narrowing_hides_is_not_made_active_by_a_change_of_view() {
    let mut s = six();
    let other = album(&mut s, &[4]);
    run(&mut s, "photo.rate", json!({"ids": [5], "rating": 5}));
    let narrow = serde_json::from_value(json!({"rules": [{"field": "rating", "op": "is", "value": 5}]})).ok();
    assert!(narrow.is_some());
    select(&mut s, 1);
    run(&mut s, "library.source", json!({"kind": "album", "id": other}));
    assert_eq!(active(&s), Some(4));
    s.narrow.clone_from(&narrow);
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.selection, Selection::single(PhotoId(5)), "the one photo shown");
    s.narrow = None;
    run(&mut s, "library.filter", json!({"text": "jpg"}));
    assert_eq!(s.selection, Selection::single(PhotoId(1)), "shown again");

    run(&mut s, "library.source", json!({"kind": "album", "id": other}));
    s.narrow = narrow;
    run(&mut s, "library.source", json!({"kind": "all"}));
    run(&mut s, "photo.delete", json!({}));
    let deleted: Vec<u64> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id.0).collect();
    assert_eq!(deleted, [5]);
}

/// The photo that stood in gives way too when the map hides it and the photo it stood in for isn't listed at all.
#[test]
fn delete_spares_a_stand_in_the_views_narrowing_hides_while_the_original_is_not_listed() {
    let mut s = six();
    let other = album(&mut s, &[4]);
    run(&mut s, "photo.rate", json!({"ids": [5], "rating": 5}));
    run(&mut s, "photo.pick", json!({"ids": [4, 5]}));
    select(&mut s, 1);
    run(&mut s, "library.source", json!({"kind": "album", "id": other}));
    assert_eq!(active(&s), Some(4), "the album's photo stands in");
    s.narrow = serde_json::from_value(json!({"rules": [{"field": "rating", "op": "is", "value": 5}]})).ok();
    run(&mut s, "library.source", json!({"kind": "picks"}));
    assert_eq!(s.visible(), [PhotoId(5)]);
    run(&mut s, "photo.delete", json!({}));
    let deleted: Vec<u64> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id.0).collect();
    assert_eq!(deleted, [5], "the one photo shown");
}

/// Opening the stack that stood in for the photo, or taking it apart, shows the photo again.
#[test]
fn opening_the_stack_that_stood_in_gives_its_photo_back() {
    for (command, params) in [
        ("stack.toggle", json!({})),
        ("stack.expandAll", json!({})),
        ("stack.ungroup", json!({})),
        ("stack.remove", json!({"ids": [5]})),
        ("stack.split", json!({"id": 5})),
    ] {
        let mut s = six();
        let a = album(&mut s, &[5]);
        run(&mut s, "library.select", json!({"ids": [2, 5]}));
        run(&mut s, "stack.group", json!({"ids": [2, 5], "top": 2, "collapsed": true}));
        run(&mut s, "library.source", json!({"kind": "album", "id": a}));
        select(&mut s, 5);
        run(&mut s, "library.source", json!({"kind": "all"}));
        assert_eq!(active(&s), Some(2), "{command}: the stack");
        run(&mut s, command, params);
        assert_eq!(s.selection, Selection::single(PhotoId(5)), "{command}");
    }
}

/// Recently Deleted has a sort of its own: another one moves the place a hidden photo leaves there too.
#[test]
fn arrows_from_a_hidden_deleted_photo_follow_a_new_sort_of_recently_deleted() {
    let mut s = six();
    for (id, rating) in [(1, 1), (2, 2), (5, 3), (6, 4)] {
        run(&mut s, "photo.rate", json!({"ids": [id], "rating": rating}));
    }
    run(&mut s, "photo.delete", json!({"ids": [1, 2, 3, 4, 5, 6]}));
    run(&mut s, "library.source", json!({"kind": "recentlyDeleted"}));
    run(&mut s, "library.sort", json!({"key": "fileName", "ascending": true}));
    hide_rejects(&mut s);
    select(&mut s, 4);
    s.catalog.apply(Op::SetFlag { id: PhotoId(4), flag: lightcraft_catalog::Flag::Reject }).unwrap();
    assert_eq!(s.visible(), [1, 2, 5, 6].map(PhotoId));
    run(&mut s, "library.sort", json!({"key": "rating", "ascending": true}));
    run(&mut s, "library.next", json!({}));
    assert_eq!(active(&s), Some(1), "photo 4 has no stars: the lowest rating is after it");
}
