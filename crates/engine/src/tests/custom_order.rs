//! Custom Order: `album.orderPhotos`, `album.setPhotoOrder` and `library.sort {key: custom}` —
//! one undo step each, kept across reopening the library, and followed by Rename `{seq}`.

use lightcraft_catalog::{AlbumId, PhotoId, SortKey};
use serde_json::{Value, json};

use crate::{Selection, Session};

/// A demo session showing a new album with the first five demo photos.
fn album(s: &mut Session) -> (u64, Vec<u64>) {
    let ids: Vec<u64> = s.visible_cloned().iter().take(5).map(|p| p.0).collect();
    let a = s.execute("album.create", &json!({"name": "Story"})).unwrap()["id"].as_u64().unwrap();
    s.selection = Selection::single(PhotoId(ids[0]));
    s.execute("album.addPhotos", &json!({"id": a, "ids": ids})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    (a, ids)
}

fn shown(s: &mut Session) -> Vec<u64> {
    s.visible_cloned().iter().map(|p| p.0).collect()
}

fn order(r: &Value) -> Vec<u64> {
    r["order"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

#[test]
fn switching_to_custom_starts_from_the_shown_order() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let before = shown(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!((s.sort.key, s.sort.ascending), (SortKey::Custom, true));
    assert_eq!(shown(&mut s), before);
    let saved: Vec<u64> = s.catalog.album(AlbumId(a)).unwrap().photo_order.iter().map(|p| p.0).collect();
    assert_eq!(saved, before);
}

/// A photo the filter hides goes into the Custom Order where the grid grouped by folder would show it, not
/// where the plain sort has it.
#[test]
fn a_photo_hidden_while_grouped_by_folder_keeps_its_place_in_its_folder() {
    let mut s = Session::with_demo();
    let (_, ids) = album(&mut s);
    // by capture time: A1 B1 B2 A2 (and one more photo in A)
    for (i, folder) in ["A", "B", "B", "A", "A"].into_iter().enumerate() {
        let id = PhotoId(ids[i]);
        let source = lightcraft_catalog::Source::File { path: format!("/photos/{folder}/{i}.jpg") };
        s.catalog.apply(lightcraft_catalog::Op::Relink { id, file_name: format!("{i}.jpg"), source, format: None, kind: None }).unwrap();
        s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-03-01T10:00:0{i}")) }).unwrap();
    }
    s.execute("library.sort", &json!({"key": "captureDate", "ascending": true, "group": "folder"})).unwrap();
    let grouped = shown(&mut s);
    assert_eq!(grouped, [ids[0], ids[3], ids[4], ids[1], ids[2]]);
    s.execute("photo.rate", &json!({"ids": [ids[0], ids[1], ids[3], ids[4]], "rating": 5})).unwrap();
    s.execute("library.filter", &json!({"rating": 5})).unwrap();
    assert_eq!(shown(&mut s), [ids[0], ids[3], ids[4], ids[1]]);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert_eq!(shown(&mut s), grouped);
}

#[test]
fn custom_needs_a_regular_album() {
    let mut s = Session::with_demo();
    assert!(s.execute("library.sort", &json!({"key": "custom"})).is_err(), "All Photos has no custom order");
    assert_eq!(s.sort.key, SortKey::CaptureDate);
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    // elsewhere the same sort falls back to capture date
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let all = shown(&mut s);
    s.execute("library.sort", &json!({"key": "captureDate", "ascending": true})).unwrap();
    assert_eq!(shown(&mut s), all);
    let smart = s.execute("album.createSmart", &json!({"name": "Any"})).unwrap()["id"].as_u64().unwrap();
    assert!(s.execute("album.setPhotoOrder", &json!({"album": smart, "ids": []})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"album": a + 1000, "ids": [1]})).is_err());
}

#[test]
fn order_photos_moves_before_a_photo_or_to_the_end_and_undoes() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    // two photos (listed out of order, one twice) before the first: they keep their order
    let r = s.execute("album.orderPhotos", &json!({"ids": [o[4], o[2], o[4]], "before": o[0]})).unwrap();
    assert_eq!(order(&r), vec![o[2], o[4], o[0], o[1], o[3]]);
    assert_eq!(shown(&mut s), order(&r));
    let r = s.execute("album.orderPhotos", &json!({"album": a, "ids": [o[2]]})).unwrap();
    assert_eq!(order(&r), vec![o[4], o[0], o[1], o[3], o[2]], "no `before`: to the end");
    // before one of the moved photos: before the next one that stays
    let r = s.execute("album.orderPhotos", &json!({"ids": [o[0], o[1]], "before": o[1]})).unwrap();
    assert_eq!(order(&r), vec![o[4], o[0], o[1], o[3], o[2]]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(shown(&mut s), vec![o[2], o[4], o[0], o[1], o[3]], "one undo step per move");
    // unknown ids are errors and change nothing
    let other = s.catalog.photos().map(|p| p.id.0).find(|id| !o.contains(id)).unwrap();
    assert!(s.execute("album.orderPhotos", &json!({"ids": [other]})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": [o[0]], "before": other})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": ["x"]})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": []})).is_err());
    assert_eq!(shown(&mut s), vec![o[2], o[4], o[0], o[1], o[3]]);
}

#[test]
fn moving_in_another_sort_switches_to_custom() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let o = shown(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    assert_eq!(shown(&mut s), vec![o[1], o[2], o[3], o[4], o[0]]);
}

/// Undoing the move that switched the view to Custom Order shows the album as it was before it, in the
/// sort it had; redoing it switches again (#6373).
#[test]
fn undoing_the_move_that_switched_to_custom_brings_the_sort_back() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let sort = s.sort;
    let before = shown(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [before[0]]})).unwrap();
    let moved = shown(&mut s);
    assert_ne!(moved, before);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.sort, sort);
    assert_eq!(shown(&mut s), before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    assert_eq!(shown(&mut s), moved);
}

/// A command that folds its steps into one (a Lightroom catalog import, which folds every step since it began)
/// keeps the move that switched to Custom Order apart, so undoing them still brings the sort back.
#[test]
fn a_folded_group_keeps_the_sort_switch_apart() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let sort = s.sort;
    let steps = s.undo.len();
    let o = shown(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
    s.execute("photo.rate", &json!({"ids": [o[1]], "rating": 3})).unwrap();
    s.merge_undo(s.undo.len() - steps, "Import");
    while s.undo.len() > steps {
        s.execute("edit.undo", &json!({})).unwrap();
    }
    assert_eq!(s.sort, sort);
    assert_eq!(shown(&mut s), o);
}

/// A copy of a demo photo as a new one, added in a step of its own (a batch of an import).
fn add_photo(s: &mut Session) -> PhotoId {
    let mut photo = (**s.catalog.photos().next().unwrap()).clone();
    photo.id = s.catalog.alloc_photo_id();
    let id = photo.id;
    s.commit("Add 1 Photo", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    id
}

/// An import whose batches come before and after a move that switched to Custom Order is still one step, and the move
/// one of its own (#6459). Before, nothing was folded, and the import took one undo per batch.
#[test]
fn a_sort_switch_between_the_batches_of_an_import_leaves_it_one_step() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let (sort, before, photos, steps) = (s.sort, shown(&mut s), s.catalog.photos().count(), s.undo.len());
    add_photo(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [before[0]]})).unwrap();
    let moved = shown(&mut s);
    assert_ne!(moved, before);
    add_photo(&mut s);
    add_photo(&mut s);
    s.merge_undo(s.undo.len() - steps, "Add 3 Photos");
    assert_eq!(s.undo.len(), steps + 2);
    let imported = s.catalog.to_snapshot();

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().count(), photos, "one undo takes the whole import back");
    assert_eq!((s.sort.key, shown(&mut s)), (SortKey::Custom, moved.clone()), "and leaves the move");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((s.sort, shown(&mut s)), (sort, before), "the next one takes the move back, sort included");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((s.sort.key, shown(&mut s)), (SortKey::Custom, moved));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), imported);
}

/// The move goes past the import's steps only where they don't change its album: an import into that album on one side
/// of the move is folded on that side, and one on both sides stays apart, each step undone in its order (#6459).
#[test]
fn a_sort_switch_keeps_its_place_among_steps_that_change_its_album() {
    // (batches before the move, after it, and the steps left, newest first)
    let cases: [(usize, usize, &[&str]); 3] =
        [(2, 0, &["Custom Order", "Import"]), (0, 2, &["Import", "Custom Order"]), (1, 1, &["Add to Album", "Custom Order", "Add to Album"])];
    for (first, then, expected) in cases {
        let mut s = Session::with_demo();
        let (a, _) = album(&mut s);
        s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
        let (sort, steps, start) = (s.sort, s.undo.len(), s.catalog.to_snapshot());
        let mut others: Vec<u64> =
            s.catalog.photos().map(|p| p.id.0).filter(|id| !s.catalog.album(AlbumId(a)).unwrap().photos.contains(&PhotoId(*id))).collect();
        let mut add = |s: &mut Session| {
            s.execute("album.addPhotos", &json!({"id": a, "ids": [others.pop().unwrap()]})).unwrap();
            s.undo.last_mut().unwrap().label = "Add to Album".into();
        };
        (0..first).for_each(|_| add(&mut s));
        let o = shown(&mut s);
        s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
        s.undo.last_mut().unwrap().label = "Custom Order".into();
        (0..then).for_each(|_| add(&mut s));
        let end = s.catalog.to_snapshot();
        s.merge_undo(s.undo.len() - steps, "Import");
        let left: Vec<&str> = s.undo.iter().skip(steps).rev().map(|e| e.label.as_str()).collect();
        assert_eq!(left, expected, "{first} before, {then} after");
        for _ in expected {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        assert_eq!((s.sort, s.catalog.to_snapshot()), (sort, start), "{first} before, {then} after: undone");
        for _ in expected {
            s.execute("edit.redo", &json!({})).unwrap();
        }
        assert_eq!(s.catalog.to_snapshot(), end, "{first} before, {then} after: redone");
    }
}

/// Two moves that each switched the sort are not folded into a step without one.
#[test]
fn sort_switches_alone_stay_as_they_are() {
    let mut s = Session::with_demo();
    album(&mut s);
    let steps = s.undo.len();
    for i in 0..2 {
        s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
        let o = shown(&mut s);
        s.execute("album.orderPhotos", &json!({"ids": [o[i]]})).unwrap();
    }
    assert!(s.undo.len() == steps + 2 && s.undo.iter().skip(steps).all(|e| e.sort.is_some()));
    s.merge_undo(2, "Import");
    assert_eq!(s.undo.len(), steps + 2);
}

/// A sort chosen after the move is the person's: undoing the move leaves it.
#[test]
fn undoing_the_move_keeps_a_sort_chosen_since() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let o = shown(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
    s.execute("library.sort", &json!({"key": "rating"})).unwrap();
    let chosen = s.sort;
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.sort, chosen);
}

/// The sort is one value for the whole session: undoing or redoing a move made in album A leaves the sort
/// alone while another source is shown.
#[test]
fn undoing_the_move_leaves_the_sort_when_another_source_is_shown() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    // (made first: `album.create` is an undo step of its own, and the move must be the one undone below)
    let b = s.execute("album.create", &json!({"name": "Other"})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let o = shown(&mut s);
    let saved_before = s.catalog.album_photo_order(AlbumId(a));
    s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
    let saved_after = s.catalog.album_photo_order(AlbumId(a));
    assert_ne!(saved_after, saved_before);
    let custom = s.sort;
    assert_eq!(custom.key, SortKey::Custom);
    for source in [json!({"kind": "all"}), json!({"kind": "album", "id": b})] {
        s.execute("library.source", &source).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.album_photo_order(AlbumId(a)), saved_before, "the undo took back the move");
        assert_eq!(s.sort, custom, "undo in another source leaves the sort");
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.album_photo_order(AlbumId(a)), saved_after, "the redo brought the move back");
        assert_eq!(s.sort, custom, "redo in another source leaves the sort");
    }
}

#[test]
fn set_photo_order_lists_the_rest_after_and_persists() {
    let dir = std::env::temp_dir().join(format!("lc-custom-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new();
    s.open_library(&dir, true).unwrap();
    let (a, ids) = album(&mut s);
    let r = s.execute("album.setPhotoOrder", &json!({"album": a, "ids": [ids[3], ids[1], ids[3]]})).unwrap();
    assert_eq!(order(&r), vec![ids[3], ids[1], ids[0], ids[2], ids[4]]);
    drop(s);
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), vec![ids[3], ids[1], ids[0], ids[2], ids[4]], "kept across reopening");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_numbers_the_selection_in_custom_order() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": [ids[4], ids[0]]})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    // selected out of grid order: numbered in grid order all the same
    s.selection = Selection { ids: vec![PhotoId(ids[0]), PhotoId(ids[4])], active: Some(PhotoId(ids[0])) };
    let plans = s.execute("photo.renamePreview", &json!({"template": "Story-{seq}"})).unwrap();
    let got: Vec<(u64, String)> =
        plans.as_array().unwrap().iter().map(|p| (p["id"].as_u64().unwrap(), p["to"].as_str().unwrap().to_string())).collect();
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![ids[4], ids[0]]);
    assert!(got[0].1.starts_with("Story-1.") && got[1].1.starts_with("Story-2."), "{got:?}");
}

// Feature: several orders of the same photos — Duplicate Album keeps the Custom Order, and each
// copy is then arranged on its own (Lightroom Classic's way: one collection per order).
#[test]
fn duplicated_albums_keep_and_then_own_their_orders() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    let rev: Vec<u64> = ids.iter().rev().copied().collect();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": rev})).unwrap();
    let b = s.execute("album.duplicate", &json!({"id": a})).unwrap()["id"].as_u64().unwrap();
    let order_of = |s: &Session, id: u64| -> Vec<u64> { s.catalog.album_photo_order(AlbumId(id)).iter().map(|p| p.0).collect() };
    assert_eq!(order_of(&s, b), rev);
    assert_eq!(s.catalog.album(AlbumId(b)).unwrap().name, "Story copy");
    s.execute("album.setPhotoOrder", &json!({"album": b, "ids": ids})).unwrap();
    assert_eq!((order_of(&s, a), order_of(&s, b)), (rev.clone(), ids.clone()));
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.album(AlbumId(b)).is_none(), "one undo step each");
    // not for folders, smart albums or unknown ids
    let f = s.execute("album.create", &json!({"name": "F", "folder": true})).unwrap()["id"].as_u64().unwrap();
    for id in [f, 999_999] {
        assert!(s.execute("album.duplicate", &json!({"id": id})).is_err());
    }
    assert!(s.execute("album.duplicate", &json!({})).is_err());
}

// Feature: a new album from selected photos starts in the order they are shown.
#[test]
fn new_album_from_selection_keeps_the_shown_order() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    let rev: Vec<u64> = ids.iter().rev().copied().collect();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": rev})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let b = s.execute("album.create", &json!({"name": "Pick", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    let got: Vec<u64> = s.catalog.album_photo_order(AlbumId(b)).iter().map(|p| p.0).collect();
    assert_eq!(got, rev);
}

#[test]
fn dropping_in_a_descending_custom_order_lands_where_the_grid_shows_it() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let saved = shown(&mut s);
    s.execute("library.sort", &json!({"key": "custom", "ascending": false})).unwrap();
    let grid = shown(&mut s);
    assert_eq!(grid, saved.iter().rev().copied().collect::<Vec<_>>(), "descending shows the saved order reversed");
    // drag the last photo of the grid onto the left side of the third: it lands just before it on screen
    let r = s.execute("album.orderPhotos", &json!({"ids": [grid[4]], "before": grid[2]})).unwrap();
    let want = vec![grid[0], grid[1], grid[4], grid[2], grid[3]];
    assert_eq!(shown(&mut s), want, "the grid shows the photo before the one it was dropped on");
    assert_eq!(order(&r), want.iter().rev().copied().collect::<Vec<_>>(), "saved in forward order");
    assert!(!s.sort.ascending, "the view stays descending");
}

/// The keyboard moves (`album.moveEarlier` / `album.moveLater`, the drag's alternative): one place at a
/// time as the grid shows it, spread-out photos gathered, nothing to move at an end (and no undo step).
#[test]
fn keyboard_moves_step_through_the_grid_order() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    s.selection = Selection::single(PhotoId(o[2]));
    let r = s.execute("album.moveEarlier", &json!({})).unwrap();
    assert_eq!(r["moved"], true);
    assert_eq!(shown(&mut s), vec![o[0], o[2], o[1], o[3], o[4]]);
    s.execute("album.moveLater", &json!({})).unwrap();
    s.execute("album.moveLater", &json!({})).unwrap();
    assert_eq!(shown(&mut s), vec![o[0], o[1], o[3], o[2], o[4]]);

    // at an end, side by side: nothing moves and no undo step is added
    let r = s.execute("album.moveEarlier", &json!({"ids": [o[0]]})).unwrap();
    assert_eq!(r["moved"], false);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(shown(&mut s), vec![o[0], o[1], o[2], o[3], o[4]], "the undo took back the last real move");

    // photos that weren't side by side end up together, left of the first one's neighbour
    s.execute("album.moveEarlier", &json!({"ids": [o[2], o[4]]})).unwrap();
    assert_eq!(shown(&mut s), vec![o[0], o[2], o[4], o[1], o[3]]);

    // a descending Custom Order: "earlier" is still to the left in the grid
    s.execute("library.sort", &json!({"key": "custom", "ascending": false})).unwrap();
    let g = shown(&mut s);
    s.execute("album.moveEarlier", &json!({"ids": [g[3]]})).unwrap();
    assert_eq!(shown(&mut s), vec![g[0], g[1], g[3], g[2], g[4]], "one place left in the grid");

    // only regular albums: photos outside it are refused, and so is a view without an album
    let other = s.catalog.photos().map(|p| p.id.0).find(|id| !o.contains(id)).unwrap();
    assert!(s.execute("album.moveLater", &json!({"ids": [other]})).is_err());
    // ... and so is a photo outside it named with members: nothing moves and no undo step is added
    let before = shown(&mut s);
    assert!(s.execute("album.moveLater", &json!({"ids": [g[0], other]})).is_err());
    assert!(s.execute("album.moveEarlier", &json!({"ids": [g[2], other]})).is_err());
    assert_eq!(shown(&mut s), before);
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert!(s.execute("album.moveLater", &json!({"ids": [o[0]]})).is_err());
    assert!(s.catalog.album(AlbumId(a)).is_some());
}

/// A photo a filter hides is stepped over by the keyboard moves, so each move changes what the grid
/// shows (CodeRabbit on #4937), and `ids` works with nothing selected.
#[test]
fn keyboard_moves_step_over_photos_a_filter_hides() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    s.execute("photo.rate", &json!({"rating": 3, "ids": o})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1, "ids": [o[1]]})).unwrap();
    s.execute("library.filter", &json!({"rating": 3, "ratingOp": "atLeast"})).unwrap();
    assert_eq!(shown(&mut s), vec![o[0], o[2], o[3], o[4]]);
    s.selection = Selection::default();
    let r = s.execute("album.moveEarlier", &json!({"ids": [o[2]]})).unwrap();
    assert_eq!(r["moved"], true);
    assert_eq!(shown(&mut s), vec![o[2], o[0], o[3], o[4]], "past the hidden photo, to the left of the shown neighbour");
    // the first shown photo, named with the hidden one: already first in the grid, so nothing moves
    let before = shown(&mut s);
    let r = s.execute("album.moveEarlier", &json!({"ids": [before[0], o[1]]})).unwrap();
    assert_eq!(r["moved"], false);
    assert_eq!(shown(&mut s), before);
    s.execute("library.filter", &json!({"rating": 0})).unwrap();
    assert!(shown(&mut s).contains(&o[1]), "the hidden photo is still in the album");
}

/// With the view held (photos edited out of a filter stay until it is refreshed), an edit to another photo
/// doesn't drop the photos the view held before (CodeRabbit on #4937).
#[test]
fn a_held_custom_order_view_keeps_what_it_held() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    s.execute("photo.rate", &json!({"rating": 3, "ids": o})).unwrap();
    s.execute("library.filter", &json!({"rating": 3, "ratingOp": "atLeast"})).unwrap();
    s.hold_view = true;
    shown(&mut s);
    s.execute("photo.rate", &json!({"rating": 1, "ids": [o[1]]})).unwrap();
    assert!(shown(&mut s).contains(&o[1]), "held after it stopped matching");
    s.execute("photo.rate", &json!({"rating": 4, "ids": [o[3]]})).unwrap();
    assert!(shown(&mut s).contains(&o[1]), "still held after an edit to another photo");
}

/// New Album from photos shown in a descending Custom Order keeps the order they were shown in, also in
/// that descending view (CodeRabbit on #4937).
#[test]
fn new_album_from_a_descending_custom_order_keeps_the_shown_order() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom", "ascending": false})).unwrap();
    let g = shown(&mut s);
    s.selection = Selection { ids: g.iter().map(|x| PhotoId(*x)).collect(), active: Some(PhotoId(g[0])) };
    let n = s.execute("album.create", &json!({"name": "Copy", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": n})).unwrap();
    assert_eq!(shown(&mut s), g);
}

/// A stack is one place in a Custom Order, shown where its first photo in the order is: the keyboard
/// moves and a drag move it whole, and other photos move past it, collapsed or expanded.
#[test]
fn a_stack_moves_as_one_place() {
    let mut s = Session::with_demo();
    let ids: Vec<u64> = s.visible_cloned().iter().take(6).map(|p| p.0).collect();
    let a = s.execute("album.create", &json!({"name": "Story"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": a, "ids": ids})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    // a collapsed stack topped by o[3], with the first photo in the order in it: shown first
    s.execute("stack.group", &json!({"ids": [o[3], o[5], o[1], o[0]], "top": o[3]})).unwrap();
    assert_eq!(shown(&mut s), vec![o[3], o[2], o[4]]);
    s.selection = Selection::single(PhotoId(o[3]));
    assert_eq!(s.execute("album.moveLater", &json!({})).unwrap()["moved"], true);
    assert_eq!(shown(&mut s), vec![o[2], o[3], o[4]], "the stack one place later");
    s.selection = Selection::single(PhotoId(o[4]));
    s.execute("album.moveEarlier", &json!({})).unwrap();
    s.execute("album.moveEarlier", &json!({})).unwrap();
    assert_eq!(shown(&mut s), vec![o[4], o[2], o[3]], "a photo past the stack");
    // a drag of the stack's top photo to the front takes the stack along
    s.execute("album.orderPhotos", &json!({"ids": [o[3]], "before": o[4]})).unwrap();
    assert_eq!(shown(&mut s), vec![o[3], o[4], o[2]]);
    // expanded, its photos are side by side and still one place
    s.execute("stack.expandAll", &json!({})).unwrap();
    let open = shown(&mut s);
    assert_eq!(open.len(), 6);
    s.selection = Selection::single(PhotoId(o[2]));
    s.execute("album.moveEarlier", &json!({})).unwrap();
    s.execute("album.moveEarlier", &json!({})).unwrap();
    assert_eq!(shown(&mut s).first(), Some(&o[2]), "past the whole expanded stack in two moves");
}

#[test]
fn photos_a_filter_hides_keep_their_place_when_custom_order_starts() {
    let mut s = Session::with_demo();
    let (_, ids) = album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName"})).unwrap();
    let by_name = shown(&mut s);
    // the second and fourth by name are hidden while Custom Order is switched on
    s.execute("photo.rate", &json!({"ids": ids, "rating": 3})).unwrap();
    s.execute("photo.rate", &json!({"ids": [by_name[1], by_name[3]], "rating": 0})).unwrap();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    assert_eq!(shown(&mut s), vec![by_name[0], by_name[2], by_name[4]]);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.filter", &json!({"rating": 0})).unwrap();
    assert_eq!(shown(&mut s), by_name, "the hidden photos are where the sort had them, not at the end");
}

#[test]
fn custom_order_by_name_needs_an_album_whatever_the_sort_was() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert!(s.execute("library.sort", &json!({"key": "custom"})).is_err(), "refused outside an album, as from another sort");
    s.execute("library.sort", &json!({"ascending": false})).unwrap();
}

#[test]
fn a_drop_inside_an_expanded_stack_lands_after_it() {
    let mut s = Session::with_demo();
    let (_, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    s.execute("stack.group", &json!({"ids": [o[1], o[2], o[3]], "top": o[1], "collapsed": false})).unwrap();
    assert_eq!(shown(&mut s), o, "expanded, the stack's photos are side by side");
    // the right half of the stack's middle photo points at its last
    s.execute("album.orderPhotos", &json!({"ids": [o[0]], "before": o[3]})).unwrap();
    assert_eq!(shown(&mut s), vec![o[1], o[2], o[3], o[0], o[4]], "after the stack, where the line was drawn");
    s.execute("album.orderPhotos", &json!({"ids": [o[0]], "before": o[1]})).unwrap();
    assert_eq!(shown(&mut s), o, "on its first photo, before it");
}

#[test]
fn a_drop_named_on_an_album_not_shown_lands_before_the_photo() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    s.execute("stack.group", &json!({"ids": [o[1], o[2], o[3]], "top": o[1], "collapsed": false})).unwrap();
    // another album shown, without the stack: the grid has no line to go by, so `before` is before that photo
    let other = s.execute("album.create", &json!({"name": "Other"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": other, "ids": [o[4]]})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": other})).unwrap();
    let r = s.execute("album.orderPhotos", &json!({"album": a, "ids": [o[4]], "before": o[1]})).unwrap();
    assert_eq!(order(&r), vec![o[0], o[4], o[1], o[2], o[3]]);
}

#[test]
fn a_custom_order_left_over_groups_by_date_where_it_sorts_by_date() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom", "group": "day"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let left_over = s.execute("library.groups", &json!({})).unwrap();
    assert!(left_over.as_array().is_some_and(|g| !g.is_empty()), "the capture-date order it falls back to has its day headers");
    s.execute("library.sort", &json!({"key": "captureDate"})).unwrap();
    assert_eq!(s.execute("library.groups", &json!({})).unwrap(), left_over);
}

#[test]
fn a_custom_order_left_over_sorts_an_album_filter_by_date() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    // an order no date sort gives, either way
    let mixed = vec![ids[2], ids[0], ids[4], ids[1], ids[3]];
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": mixed})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    // the album asked for through the filter bar, not opened: the menus say capture date, and so does the grid
    s.execute("library.filter", &json!({"album": a})).unwrap();
    let left_over = shown(&mut s);
    s.execute("library.sort", &json!({"key": "captureDate"})).unwrap();
    assert_eq!(left_over, shown(&mut s));
    assert_ne!(left_over, mixed);
}

#[test]
fn a_collapsed_stack_stays_put_when_custom_order_starts_from_the_capture_date_order() {
    let mut s = Session::with_demo();
    let mut p: Vec<u64> = s.visible_cloned().iter().take(5).map(|p| p.0).collect();
    p.sort_by_key(|id| s.catalog.photo(PhotoId(*id)).and_then(|x| x.captured.clone()));
    let a = s.execute("album.create", &json!({"name": "Story"})).unwrap()["id"].as_u64().unwrap();
    // added out of date order: by capture date the album shows them by date, not in the order they were added
    let added = vec![p[3], p[1], p[4], p[0], p[2]];
    for id in &added {
        s.execute("album.addPhotos", &json!({"id": a, "ids": [id]})).unwrap();
    }
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    s.execute("library.sort", &json!({"key": "captureDate", "ascending": true})).unwrap();
    assert_eq!(shown(&mut s), p);
    // a collapsed stack shown where its first member by date, the hidden p[0], is: before p[1]
    s.execute("stack.group", &json!({"ids": [p[0], p[2]], "top": p[2]})).unwrap();
    let before = shown(&mut s);
    assert_eq!(before, vec![p[2], p[1], p[3], p[4]]);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), before, "the hidden photo is placed by the grid's order, so the stack stays where it was");
}

#[test]
fn saving_the_order_an_album_already_has_is_no_undo_step() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    // no Custom Order saved yet: its order is the order the photos were added in
    let o: Vec<u64> = s.catalog.album_photo_order(AlbumId(a)).iter().map(|p| p.0).collect();
    let steps = s.undo.len();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": o})).unwrap();
    assert_eq!(s.undo.len(), steps, "the order it has");
    let empty = s.execute("album.create", &json!({"name": "Empty"})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": empty})).unwrap();
    s.execute("library.sort", &json!({"key": "captureDate"})).unwrap();
    let steps = s.undo.len();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(s.undo.len(), steps, "an empty album has no order to save");
}

#[test]
fn a_duplicate_goes_right_after_its_album_in_a_folder_ordered_by_hand() {
    let mut s = Session::with_demo();
    let f = s.execute("album.create", &json!({"name": "F", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let mk = |s: &mut Session, name: &str| s.execute("album.create", &json!({"name": name, "parent": f})).unwrap()["id"].as_u64().unwrap();
    let (x, y, z) = (mk(&mut s, "X"), mk(&mut s, "Y"), mk(&mut s, "Z"));
    // ordered by hand: Z, X, Y
    s.execute("album.reorder", &json!({"id": z, "before": x})).unwrap();
    let kids = |s: &Session| -> Vec<u64> { s.catalog.album_children(Some(AlbumId(f))).iter().map(|a| a.id.0).collect() };
    assert_eq!(kids(&s), vec![z, x, y]);
    let copy = s.execute("album.duplicate", &json!({"id": z})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(kids(&s), vec![z, copy, x, y]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(kids(&s), vec![z, x, y], "one undo step");
}
