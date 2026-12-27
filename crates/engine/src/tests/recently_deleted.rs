//! Recently Deleted keeps when each photo went there and lists the latest first (issue #2690).

use std::sync::{Arc, Mutex};

use lightcraft_catalog::{Op, Photo, PhotoId, SortKey, Source};
use serde_json::{Value, json};

use crate::Session;

/// Three photos, the first imported and captured last, and a clock the test moves.
fn three() -> (Session, Arc<Mutex<String>>, [PhotoId; 3]) {
    let mut s = Session::new();
    let now = Arc::new(Mutex::new("2026-03-01T10:00:00".to_string()));
    let clock = now.clone();
    s.clock = Box::new(move || clock.lock().unwrap().clone());
    let ids = [PhotoId(1), PhotoId(2), PhotoId(3)];
    for (id, day) in ids.iter().zip(["03", "02", "01"]) {
        let at = format!("2026-01-{day}T00:00:00");
        let mut photo = Photo::new(*id, Source::Demo { scene: 0 }, &format!("synthetic-{day}.jpg"), "JPEG", 2, 2, &at);
        photo.captured = Some(at);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    (s, now, ids)
}

fn run(s: &mut Session, id: &str, params: Value) -> Value {
    s.execute(id, &params).unwrap()
}

/// What the view shows, as `(id, deletedAt)`.
fn rows(s: &mut Session) -> Vec<(u64, Option<String>)> {
    let page = run(s, "catalog.query", json!({}));
    page["photos"].as_array().unwrap().iter().map(|p| (p["id"].as_u64().unwrap(), p["deletedAt"].as_str().map(str::to_string))).collect()
}

fn shown(s: &mut Session) -> Vec<PhotoId> {
    s.visible_cloned()
}

#[test]
fn recently_deleted_lists_the_latest_deletion_first_and_leaves_the_library_order_alone() {
    let (mut s, now, [a, b, c]) = three();
    run(&mut s, "library.sort", json!({"key": "fileName", "ascending": true}));
    let library = shown(&mut s);
    // the library lists c, b, a and they are deleted a, c, b, so neither order nor its reverse passes
    for (id, at) in [(a, "2026-03-01T10:00:00"), (c, "2026-03-02T10:00:00"), (b, "2026-03-03T10:00:00")] {
        *now.lock().unwrap() = at.to_string();
        run(&mut s, "photo.delete", json!({"ids": [id.0]}));
    }
    run(&mut s, "library.source", json!({"kind": "recentlyDeleted"}));
    assert_eq!(shown(&mut s), vec![b, c, a]);
    assert!(rows(&mut s).iter().all(|(_, at)| at.is_some()));

    // another order chosen here stays here
    run(&mut s, "library.sort", json!({"key": "fileName", "ascending": false}));
    assert_eq!(shown(&mut s), vec![a, b, c]);
    run(&mut s, "library.sort", json!({"key": "deleteDate", "ascending": true}));
    assert_eq!(shown(&mut s), vec![a, c, b]);
    run(&mut s, "library.source", json!({"kind": "all"}));
    for id in [a, b, c] {
        run(&mut s, "photo.restore", json!({"ids": [id.0]}));
    }
    assert_eq!(shown(&mut s), library);
    assert!(s.execute("library.sort", &json!({"key": "deleteDate"})).is_err(), "nothing to sort by outside Recently Deleted");
    assert_eq!(s.chosen_sort().key, SortKey::FileName);
}

#[test]
fn undo_and_redo_keep_a_deletion_date_and_a_later_deletion_gets_its_own() {
    let (mut s, now, [a, ..]) = three();
    run(&mut s, "photo.delete", json!({"ids": [a.0]}));
    let date = |s: &Session| s.catalog.photo(a).unwrap().deleted_at.clone();
    let first = date(&s);
    assert!(first.is_some());
    // later: undo and redo are no new deletion
    *now.lock().unwrap() = "2026-03-05T10:00:00".to_string();
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(date(&s), None);
    run(&mut s, "edit.redo", json!({}));
    assert_eq!(date(&s), first);
    run(&mut s, "photo.restore", json!({"ids": [a.0]}));
    assert_eq!(date(&s), None);
    run(&mut s, "photo.delete", json!({"ids": [a.0]}));
    assert!(date(&s) > first);
}

/// A copy made of a photo in Recently Deleted was not moved there when its original was. A virtual copy is a new photo
/// in the library; a duplicate lands where its original is, dated when it is made.
#[test]
fn a_copy_of_a_photo_in_recently_deleted_does_not_take_its_deletion_date() {
    let dir = std::env::temp_dir().join(format!("lc-recently-deleted-copies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("synthetic.jpg");
    std::fs::write(&path, b"synthetic").unwrap();
    let (mut s, now, _) = three();
    let id = s.catalog.alloc_photo_id();
    let source = Source::File { path: path.to_string_lossy().into_owned() };
    let photo = Photo::new(id, source, "synthetic.jpg", "JPEG", 2, 2, "2026-01-01T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    run(&mut s, "photo.delete", json!({"ids": [id.0]}));
    let original = s.catalog.photo(id).unwrap().deleted_at.clone();
    assert!(original.is_some());
    let later = "2026-03-04T10:00:00";
    *now.lock().unwrap() = later.to_string();

    for (command, deleted, date) in [("photo.virtualCopy", false, None), ("photo.duplicate", true, Some(later))] {
        run(&mut s, "library.source", json!({"kind": "recentlyDeleted"}));
        run(&mut s, "library.select", json!({"ids": [id.0]}));
        let made = run(&mut s, command, json!({"ids": [id.0]}));
        let copy = PhotoId(made["ids"][0].as_u64().unwrap());
        let copy = s.catalog.photo(copy).unwrap();
        assert_eq!((copy.deleted, copy.deleted_at.as_deref()), (deleted, date), "{command}");
        assert_eq!(s.catalog.photo(id).unwrap().deleted_at, original, "{command} leaves the original's date");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Recently Deleted's sort is kept per library: one that has none saved, or a view file that can't be read, opens
/// newest deletion first, whatever the library open before it was sorted by there.
#[test]
fn a_library_with_no_saved_view_does_not_take_over_another_librarys_deletion_sort() {
    let root = std::env::temp_dir().join(format!("lc-recently-deleted-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (chosen, fresh, damaged) = (root.join("chosen"), root.join("fresh"), root.join("damaged"));
    for dir in [&chosen, &fresh, &damaged] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(damaged.join("view.json"), "{").unwrap();
    let mut s = Session::new();
    for next in [&fresh, &damaged] {
        s.open_library(&chosen, false).unwrap();
        run(&mut s, "library.source", json!({"kind": "recentlyDeleted"}));
        run(&mut s, "library.sort", json!({"key": "fileName", "ascending": true}));
        s.close_library().unwrap();
        s.open_library(next, false).unwrap();
        assert_eq!((s.deleted_sort.key, s.deleted_sort.ascending), (SortKey::DeleteDate, false), "{next:?}");
    }
    // and the library that chose it still has it
    s.close_library().unwrap();
    s.open_library(&chosen, false).unwrap();
    assert_eq!((s.deleted_sort.key, s.deleted_sort.ascending), (SortKey::FileName, true));
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// The library's saved view from before Recently Deleted had its own sort names only the library's: Recently
/// Deleted still starts newest deletion first, and what is chosen there is kept.
#[test]
fn a_view_saved_before_recently_deleted_had_a_sort_opens_newest_deletion_first() {
    let dir = std::env::temp_dir().join(format!("lc-recently-deleted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("view.json"), r#"{"source":{"kind":"recentlyDeleted"},"sort":{"key":"importDate","ascending":true}}"#).unwrap();
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    assert_eq!((s.chosen_sort().key, s.chosen_sort().ascending), (SortKey::DeleteDate, false));
    run(&mut s, "library.sort", json!({"key": "fileSize"}));
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    assert_eq!(s.chosen_sort().key, SortKey::FileSize);
    run(&mut s, "library.source", json!({"kind": "all"}));
    assert_eq!(s.chosen_sort().key, SortKey::ImportDate);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
