//! A damaged or hand-edited snapshot that still parses is made to hold together on load
//! ([`Catalog::repair`]): found by fuzzing snapshots of a real library.

use crate::journal::SNAPSHOT;
use crate::*;

fn album(id: u64, parent: Option<u64>, folder: bool, photos: Vec<PhotoId>) -> Album {
    Album {
        id: AlbumId(id),
        name: format!("A{id}"),
        parent: parent.map(AlbumId),
        folder,
        photos,
        cover: None,
        smart: None,
        quick: false,
        order: None,
        photo_order: Vec::new(),
    }
}

/// A catalog of four photos, a stack of two, a folder with an album in it.
fn sound() -> (Catalog, Vec<PhotoId>) {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for i in 0..4 {
        let id = c.alloc_photo_id();
        c.apply(Op::AddPhoto {
            photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-01-01")),
        })
        .unwrap();
        ids.push(id);
    }
    let sid = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: sid, photos: vec![ids[0], ids[1]], collapsed: true } }).unwrap();
    let (f, a) = (c.alloc_album_id(), c.alloc_album_id());
    c.apply(Op::AddAlbum { album: album(f.0, None, true, vec![]) }).unwrap();
    c.apply(Op::AddAlbum { album: album(a.0, Some(f.0), false, vec![ids[2]]) }).unwrap();
    (c, ids)
}

/// The snapshot file of `c` with `edit` applied to its JSON, loaded through the journal.
fn load_edited(c: &Catalog, edit: impl FnOnce(&mut serde_json::Value)) -> (Catalog, LoadReport) {
    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    j.snapshot(c).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    edit(&mut v["catalog"]);
    m.set(SNAPSHOT, serde_json::to_vec(&v).unwrap());
    drop(j);
    let (_, c, report) = Journal::open(Box::new(m)).unwrap();
    (c, report)
}

/// A stack whose `id` differs from the key it is filed under made `arrange_stacks` index the map
/// with an id it doesn't hold, which panics: the grid of any library with such a stack.
#[test]
fn a_stack_filed_under_another_id_is_arranged() {
    let (c, ids) = sound();
    let (c, report) = load_edited(&c, |v| {
        let key = v["stacks"].as_object().unwrap().keys().next().unwrap().clone();
        v["stacks"][&key]["id"] = 77.into();
    });
    assert!(report.repaired.iter().any(|r| r.contains("stack 77 was filed as")), "{:?}", report.repaired);
    assert_eq!(c.arrange_stacks(&ids), vec![ids[0], ids[2], ids[3]], "the collapsed stack shows its top");
    assert!(c.stacks().all(|s| c.stack_of(s.photos[0]).is_some_and(|t| t.id == s.id)));
}

/// Stacks of missing, repeated or too few photos (or one photo in two stacks) are put right: a
/// stack of none had no top (`photos[0]`).
#[test]
fn stacks_keep_only_photos_in_the_catalog() {
    let (c, ids) = sound();
    let (c, report) = load_edited(&c, |v| {
        let key = v["stacks"].as_object().unwrap().keys().next().unwrap().clone();
        v["stacks"][&key]["photos"] = serde_json::json!([ids[0].0, 999, ids[0].0, ids[1].0]);
        v["stacks"]["8"] = serde_json::json!({"id": 8, "photos": []});
        v["stacks"]["9"] = serde_json::json!({"id": 9, "photos": [ids[1].0, ids[3].0, ids[2].0]});
    });
    let stacks: Vec<(StackId, Vec<PhotoId>)> = c.stacks().map(|s| (s.id, s.photos.clone())).collect();
    assert_eq!(stacks.len(), 2, "{stacks:?} {:?}", report.repaired);
    assert_eq!(stacks[0].1, vec![ids[0], ids[1]], "missing and repeated photos left out");
    assert_eq!(stacks[1].1, vec![ids[3], ids[2]], "a photo already in a stack stays in the first");
    assert!(!c.arrange_stacks(&ids).is_empty());
}

/// Folders inside each other (a loop), or under an album or a missing folder, move to the top
/// level: walking up from them never ends otherwise, and moving any folder there hung.
#[test]
fn folder_loops_and_missing_parents_move_to_the_top() {
    let (c, _) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["albums"]["10"] = serde_json::to_value(album(10, Some(11), true, vec![])).unwrap();
        v["albums"]["11"] = serde_json::to_value(album(11, Some(10), true, vec![])).unwrap();
        v["albums"]["12"] = serde_json::to_value(album(12, Some(12), true, vec![])).unwrap();
        v["albums"]["13"] = serde_json::to_value(album(13, Some(404), false, vec![])).unwrap();
    });
    assert!(!report.repaired.is_empty());
    for id in [10, 11, 12, 13] {
        let a = c.album(AlbumId(id)).unwrap();
        assert!(
            a.parent.is_none() || a.parent.is_some_and(|p| c.album(p).is_some_and(|f| f.folder && f.parent.is_none())),
            "album {id}: {:?}",
            a.parent
        );
    }
    // moving a folder around terminates either way
    let _ = c.apply(Op::MoveAlbum { id: AlbumId(10), parent: Some(AlbumId(11)) });
    let _ = c.apply(Op::MoveAlbum { id: AlbumId(11), parent: Some(AlbumId(10)) });
}

/// Check the postcondition needed by every consumer that follows parent folders. This inspects
/// the repaired catalog, not its cache or a second implementation of the repair algorithm.
fn assert_all_album_chains_reach_roots(c: &Catalog) {
    for album in c.albums.values() {
        let mut seen = std::collections::HashSet::new();
        let mut current = album;
        while let Some(parent) = current.parent {
            assert!(seen.insert(current.id), "album {} still reaches a cycle", album.id.0);
            current = c.albums.get(&parent).expect("every retained parent exists");
            assert!(current.folder, "every retained parent is a folder");
        }
    }
}

#[test]
fn a_child_visited_before_a_folder_cycle_keeps_its_content_and_gets_a_rooted_chain() {
    let (c, ids) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        // BTreeMap order visits10 first: cached Bad11/12 used to be skipped without repair.
        v["albums"]["10"] = serde_json::to_value(album(10, Some(11), false, vec![ids[2]])).unwrap();
        v["albums"]["11"] = serde_json::to_value(album(11, Some(12), true, vec![])).unwrap();
        v["albums"]["12"] = serde_json::to_value(album(12, Some(11), true, vec![])).unwrap();
    });
    assert_all_album_chains_reach_roots(&c);
    assert_eq!(c.album(AlbumId(10)).unwrap().parent, Some(AlbumId(11)), "the child remains in its actual folder");
    assert_eq!(c.album(AlbumId(10)).unwrap().photos, vec![ids[2]], "repair preserves the child's photos");
    assert_eq!(c.album(AlbumId(11)).unwrap().parent, None, "one cycle edge is repaired");
    assert_eq!(c.album(AlbumId(12)).unwrap().parent, Some(AlbumId(11)), "the other folder edge is retained");
    assert!(report.repaired.iter().any(|message| message.starts_with("album 11:")), "{:?}", report.repaired);
    assert!(c.repair().is_empty(), "a second repair is idempotent");
}

#[test]
fn a_child_visited_before_a_folder_with_a_missing_parent_does_not_hide_the_bad_ancestor() {
    let (c, ids) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["albums"]["10"] = serde_json::to_value(album(10, Some(11), false, vec![ids[2]])).unwrap();
        v["albums"]["11"] = serde_json::to_value(album(11, Some(999), true, vec![])).unwrap();
    });
    assert_all_album_chains_reach_roots(&c);
    assert_eq!(c.album(AlbumId(10)).unwrap().parent, Some(AlbumId(11)));
    assert_eq!(c.album(AlbumId(10)).unwrap().photos, vec![ids[2]]);
    assert_eq!(c.album(AlbumId(11)).unwrap().parent, None, "repair the missing-parent edge itself");
    assert!(report.repaired.iter().any(|message| message.starts_with("album 11:")), "{:?}", report.repaired);
    assert!(c.repair().is_empty());
}

#[test]
fn a_long_valid_folder_chain_is_retained_when_its_child_is_visited_first() {
    let (c, ids) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["albums"]["10"] = serde_json::to_value(album(10, Some(100), false, vec![ids[2]])).unwrap();
        for id in 100..612 {
            v["albums"][id.to_string()] = serde_json::to_value(album(id, Some(id + 1), true, vec![])).unwrap();
        }
        v["albums"]["612"] = serde_json::to_value(album(612, None, true, vec![])).unwrap();
    });
    assert_all_album_chains_reach_roots(&c);
    assert_eq!(c.album(AlbumId(10)).unwrap().parent, Some(AlbumId(100)));
    assert_eq!(c.album(AlbumId(10)).unwrap().photos, vec![ids[2]]);
    for id in 100..612 {
        assert_eq!(c.album(AlbumId(id)).unwrap().parent, Some(AlbumId(id + 1)), "valid edge{id} remains");
    }
    assert_eq!(c.album(AlbumId(612)).unwrap().parent, None);
    assert!(!report.repaired.iter().any(|message| message.starts_with("album ")), "valid parents must not be repaired: {:?}", report.repaired);
    assert!(c.repair().is_empty());
}

/// Id counters left at the top (or behind the ids in use) by a damaged file: allocating no longer
/// overflows (a panic in debug builds) and never hands out an id already in use.
#[test]
fn id_counters_are_moved_past_the_ids_in_use() {
    let (c, ids) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["next_photo"] = 1.into();
        v["next_album"] = 1.into();
        v["next_stack"] = 1.into();
    });
    assert!(report.repaired.iter().any(|r| r.contains("id counters")), "{:?}", report.repaired);
    assert!(c.alloc_photo_id().0 > ids[3].0);
    let (mut c, _) = load_edited(&c, |v| v["next_photo"] = u64::MAX.into());
    assert_eq!((c.alloc_photo_id().0, c.alloc_photo_id().0), (u64::MAX, u64::MAX), "saturates");
    let p = Photo::new(PhotoId(u64::MAX), Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
    c.apply(Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
    assert!(c.apply(Op::AddPhoto { photo: Box::new(p) }).is_err(), "the id is taken: refused, not overwritten");
}

/// History was bounded only where an edit adds a step, so a snapshot holding more steps kept
/// every one in memory on each load (#2579). The newest are kept and the cursor stays on its step.
#[test]
fn history_beyond_the_limit_is_trimmed_on_load() {
    let (mut c, ids) = sound();
    let extra = HISTORY_LIMIT * 5;
    let step = HistoryStep {
        label: "s0".into(),
        settings: std::sync::Arc::new(lightcraft_develop::DevelopSettings::default()),
        start: false,
        control: None,
    };
    c.apply(Op::PushHistory { id: ids[0], step }).unwrap();
    c.apply(Op::SetHistoryCursor { id: ids[0], cursor: Some(extra - 3) }).unwrap();
    let (loaded, report) = load_edited(&c, |v| {
        let history = &mut v["photos"][ids[0].0.to_string()]["history"];
        let one = history[0].clone();
        *history = (0..extra)
            .map(|i| {
                let mut s = one.clone();
                s["label"] = format!("s{i}").into();
                s
            })
            .collect();
    });
    let p = loaded.photo(ids[0]).unwrap();
    assert_eq!(p.history.len(), HISTORY_LIMIT);
    assert_eq!(p.history[0].label, format!("s{}", extra - HISTORY_LIMIT));
    assert_eq!(p.history_index().map(|i| p.history[i].label.clone()), Some(format!("s{}", extra - 3)));
    assert_eq!(report.repaired.len(), 1, "{:?}", report.repaired);
}

/// A sound catalog loads unchanged.
#[test]
fn a_sound_snapshot_needs_no_repair() {
    let (c, _) = sound();
    let (loaded, report) = load_edited(&c, |_| {});
    assert!(report.repaired.is_empty(), "{:?}", report.repaired);
    assert_eq!(loaded.to_snapshot(), c.to_snapshot());
}

/// Found by fuzzing: an album filed under one id but naming another (here: the folder's) put
/// itself inside itself, and listing the folder tree overflowed the stack (an abort, which no
/// panic guard catches, every time the library opened).
#[test]
fn an_album_filed_under_another_id_gets_its_own() {
    let (c, _) = sound();
    let folder = c.albums().find(|a| a.folder).unwrap().id;
    let inner = c.albums().find(|a| !a.folder).unwrap().id;
    let (c, report) = load_edited(&c, |v| v["albums"][inner.0.to_string()]["id"] = folder.0.into());
    assert!(report.repaired.iter().any(|r| r.contains(&format!("album {} was filed as {}", folder.0, inner.0))), "{:?}", report.repaired);
    let a = c.album(inner).unwrap();
    assert_eq!((a.id, a.parent), (inner, Some(folder)));
    assert_eq!(c.album_children(Some(folder)).iter().map(|a| a.id).collect::<Vec<_>>(), vec![inner]);
}

/// What was worked out from the albums (whether rules may be tested cheapest first) is worked out
/// again when a repair changes the albums.
#[test]
fn a_repair_forgets_what_was_worked_out_from_the_albums() {
    let (mut c, _) = sound();
    let smart = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::default()), ..album(smart.0, None, false, vec![]) } }).unwrap();
    assert!(!c.keeps_written_order(), "worked out, and remembered");
    // damaged outside `apply`: the smart album tests itself, and an album is filed under another id
    let rules: Filter =
        serde_json::from_value(serde_json::json!({"ruleSet": {"match": "all", "rules": [{"field": "album", "op": "is", "value": smart.0}]}}))
            .unwrap();
    if let Some(a) = c.albums.get_mut(&smart) {
        a.smart = Some(Box::new(rules));
    }
    let inner = c.albums().find(|a| !a.folder && a.smart.is_none()).unwrap().id;
    if let Some(mut a) = c.albums.remove(&inner) {
        a.id = AlbumId(900);
        c.albums.insert(inner, a);
    }
    assert!(!c.repair().is_empty());
    assert!(c.keeps_written_order(), "the loop the repair left is seen");
}

/// Issue #6868: virtual copies whose original is missing are repaired on open by promoting the
/// oldest surviving copy and repointing the rest.
#[test]
fn repair_promotes_virtual_copies_of_missing_originals() {
    let (mut c, ids) = sound();
    let missing = PhotoId(999);
    let mut set_copy = |id: PhotoId, orig: PhotoId, name: &str, deleted: bool| {
        let p = Arc::make_mut(c.photos.get_mut(&id).unwrap());
        p.copy_of = Some(orig);
        p.copy_name = Some(name.into());
        p.deleted = deleted;
    };
    // the older copy is promoted even though it is in Recently Deleted
    set_copy(ids[1], missing, "Copy 1", true);
    set_copy(ids[2], missing, "Copy 2", false);
    // another copy pointing at a surviving photo stays untouched
    set_copy(ids[3], ids[0], "Copy of zero", false);

    assert!(!c.repair().is_empty());
    let promoted = c.photo(ids[1]).unwrap();
    assert_eq!((promoted.copy_of, promoted.copy_name.as_deref(), promoted.deleted), (None, None, true));
    let live = c.photo(ids[2]).unwrap();
    assert_eq!((live.copy_of, live.copy_name.as_deref()), (Some(ids[1]), Some("Copy 2")));
    let valid = c.photo(ids[3]).unwrap();
    assert_eq!((valid.copy_of, valid.copy_name.as_deref()), (Some(ids[0]), Some("Copy of zero")));
    assert!(c.repair().is_empty(), "a second repair is idempotent");
}

/// Issue #6868: `Journal::open` runs virtual-copy promotion after journal replay so neither a
/// replayed legacy `RemovePhoto` leaves copies orphaned nor a replayed `AddPhoto` loses its copy.
#[test]
fn journal_open_repairs_orphaned_copies_after_replay() {
    use crate::journal::{LOG, encode_record};

    let make_copy = |orig: &Photo, id: PhotoId, name: &str| {
        let mut v = orig.clone();
        v.id = id;
        v.copy_of = Some(orig.id);
        v.copy_name = Some(name.into());
        v
    };

    // History 1: snapshot has original + two copies; replayed legacy RemovePhoto deletes original.
    {
        let mut c = Catalog::new();
        let orig = c.alloc_photo_id();
        let orig_photo = Photo::new(orig, Source::File { path: "/p/orig.jpg".into() }, "orig.jpg", "JPEG", 60, 40, "2026-01-01");
        let c1 = c.alloc_photo_id();
        let c2 = c.alloc_photo_id();
        c.apply(Op::AddPhoto { photo: Box::new(orig_photo.clone()) }).unwrap();
        c.apply(Op::AddPhoto { photo: Box::new(make_copy(&orig_photo, c1, "Copy 1")) }).unwrap();
        c.apply(Op::AddPhoto { photo: Box::new(make_copy(&orig_photo, c2, "Copy 2")) }).unwrap();

        let m = MemStore::new();
        let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
        j.snapshot(&c).unwrap();
        drop(j);
        let remove = Op::RemovePhoto { id: orig };
        let (plain, replayed) = Catalog::from_snapshot_and_log(&c.to_snapshot(), &Catalog::op_to_log_line(&remove)).unwrap();
        assert_eq!(replayed, 1);
        assert_eq!(plain.photo(c2).unwrap().copy_of, Some(c1));
        assert_eq!(plain.photo(c1).unwrap().copy_name, None);
        m.set(LOG, format!("{}\n", encode_record(1, &remove)).into_bytes());

        let (j, loaded, report) = Journal::open(Box::new(m.clone())).unwrap();
        assert!(loaded.photo(orig).is_none());
        let p1 = loaded.photo(c1).unwrap();
        assert_eq!((p1.copy_of, p1.copy_name.as_deref()), (None, None));
        let p2 = loaded.photo(c2).unwrap();
        assert_eq!((p2.copy_of, p2.copy_name.as_deref()), (Some(c1), Some("Copy 2")));
        assert_eq!(report.repaired.len(), 1, "{:?}", report.repaired);
        assert!(report.repaired[0].contains("virtual copies pointed to missing photo"), "{:?}", report.repaired);
        assert!(!j.wants_snapshot());
        drop(j);
        let (_, reopened, reopen_report) = Journal::open(Box::new(m)).unwrap();
        assert!(reopen_report.repaired.is_empty(), "{:?}", reopen_report.repaired);
        assert_eq!((reopened.photo(c1).unwrap().copy_of, reopened.photo(c1).unwrap().copy_name.as_deref()), (None, None));
        assert_eq!(reopened.photo(c2).unwrap().copy_of, Some(c1));
    }

    // History 2: snapshot has an orphaned copy; replayed AddPhoto restores its original.
    {
        let mut c = Catalog::new();
        let orig = c.alloc_photo_id();
        let orig_photo = Photo::new(orig, Source::File { path: "/p/orig.jpg".into() }, "orig.jpg", "JPEG", 60, 40, "2026-01-01");
        let c1 = c.alloc_photo_id();
        c.apply(Op::AddPhoto { photo: Box::new(make_copy(&orig_photo, c1, "Copy 1")) }).unwrap();

        let m = MemStore::new();
        let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
        j.snapshot(&c).unwrap();
        drop(j);
        let restore = Op::AddPhoto { photo: Box::new(orig_photo) };
        let snapshot = c.to_snapshot();
        assert_eq!(Catalog::from_snapshot(&snapshot).unwrap().photo(c1).unwrap().copy_of, None);
        let (plain, replayed) = Catalog::from_snapshot_and_log(&snapshot, &Catalog::op_to_log_line(&restore)).unwrap();
        assert_eq!(replayed, 1);
        let copy = plain.photo(c1).unwrap();
        assert_eq!((copy.copy_of, copy.copy_name.as_deref()), (Some(orig), Some("Copy 1")));
        m.set(LOG, format!("{}\n", encode_record(1, &restore)).into_bytes());

        let (_, loaded, report) = Journal::open(Box::new(m)).unwrap();
        let po = loaded.photo(orig).unwrap();
        assert_eq!((po.copy_of, po.copy_name.as_deref()), (None, None));
        let p1 = loaded.photo(c1).unwrap();
        assert_eq!((p1.copy_of, p1.copy_name.as_deref()), (Some(orig), Some("Copy 1")));
        assert!(report.repaired.is_empty(), "{:?}", report.repaired);
    }
}

/// Issue #6868: undoing permanent deletion changes only `copy_of` and `copy_name`, so an export
/// marker and published edit recorded after promotion survive undo and journal replay.
#[test]
fn undoing_original_delete_keeps_promoted_copys_export_marker() {
    let mut c = Catalog::new();
    let orig = c.alloc_photo_id();
    let orig_photo = Photo::new(orig, Source::File { path: "/p/orig.jpg".into() }, "orig.jpg", "JPEG", 60, 40, "2026-01-01");
    let c1 = c.alloc_photo_id();
    let mut copy = orig_photo.clone();
    copy.id = c1;
    copy.copy_of = Some(orig);
    copy.copy_name = Some("Copy 1".into());
    let mut published = lightcraft_develop::DevelopSettings::default();
    published.wb.temp += 500.0;
    copy.develop = std::sync::Arc::new(published.clone());
    copy.history.push(HistoryStep {
        label: "Temp".into(),
        settings: std::sync::Arc::new(published.clone()),
        start: false,
        control: Some(HistoryControl { id: "wb.temp".into(), serial: 7 }),
    });
    c.apply(Op::AddPhoto { photo: Box::new(orig_photo) }).unwrap();
    c.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    j.snapshot(&c).unwrap();

    let delete = c.delete_permanently_ops(orig);
    let inv = c.apply(delete.clone()).unwrap();
    j.append(std::slice::from_ref(&delete)).unwrap();
    assert_eq!((c.photo(c1).unwrap().copy_of, c.photo(c1).unwrap().copy_name.as_deref()), (None, None));

    // Export records the marker without adding an undo step.
    let export_op = Op::SetHistoryExports { id: c1, serials: vec![7] };
    c.apply(export_op.clone()).unwrap();
    j.append(std::slice::from_ref(&export_op)).unwrap();

    // Undo the permanent deletion: original returns and c1 reverts to Copy 1, keeping its export marker.
    c.apply(inv.clone()).unwrap();
    j.append(std::slice::from_ref(&inv)).unwrap();
    let after_undo = c.photo(c1).unwrap();
    assert_eq!((after_undo.copy_of, after_undo.copy_name.as_deref()), (Some(orig), Some("Copy 1")));
    assert_eq!(after_undo.history_exports, vec![7]);
    assert_eq!(*after_undo.develop, published);
    assert_eq!(after_undo.history.len(), 1);
    drop(j);

    let (_, replayed, _) = Journal::open(Box::new(m)).unwrap();
    let replayed_copy = replayed.photo(c1).unwrap();
    assert_eq!((replayed_copy.copy_of, replayed_copy.copy_name.as_deref()), (Some(orig), Some("Copy 1")));
    assert_eq!(replayed_copy.history_exports, vec![7]);
    assert_eq!(*replayed_copy.develop, published);
    assert_eq!(replayed_copy.history.len(), 1);
}

/// Issue #6868: when an optional upgrade at open fails while an orphaned copy awaits repair,
/// a later successful snapshot retries repairing the copy before persisting the upgraded file.
#[test]
fn deferred_optional_upgrade_retries_copy_repair_on_save() {
    use crate::journal::{LOG, SNAPSHOT, VERSION};
    use std::sync::atomic::{AtomicBool, Ordering};

    static REFUSE_SNAPSHOT: AtomicBool = AtomicBool::new(true);
    static REFUSE_LOG_RESET: AtomicBool = AtomicBool::new(false);

    let mut c = Catalog::new();
    let missing = c.alloc_photo_id();
    let c1 = c.alloc_photo_id();
    let mut copy = Photo::new(c1, Source::File { path: "/p/orig.jpg".into() }, "orig.jpg", "JPEG", 60, 40, "2026-01-01");
    copy.copy_of = Some(missing);
    copy.copy_name = Some("Copy 1".into());
    c.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

    let m = MemStore::new();
    let (mut old_j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    old_j.snapshot(&c).unwrap();
    drop(old_j);
    let snap = String::from_utf8(m.get(SNAPSHOT).unwrap()).unwrap();
    for (version, fail_log_reset) in [(VERSION - 1, false), (VERSION, false), (VERSION - 1, true)] {
        let files = MemStore::new();
        let versioned = snap.replacen(&format!("\"version\":{VERSION},"), &format!("\"version\":{version},"), 1);
        if version != VERSION {
            assert_ne!(versioned, snap, "the older-format fixture must differ from the current snapshot");
        }
        let header: serde_json::Value = serde_json::from_str(&versioned).unwrap();
        assert_eq!(header["version"].as_u64(), Some(u64::from(version)));
        files.set(SNAPSHOT, versioned.into_bytes());
        REFUSE_SNAPSHOT.store(true, Ordering::SeqCst);
        REFUSE_LOG_RESET.store(false, Ordering::SeqCst);
        let store = crate::tests_format_version::Refusing {
            files: files.clone(),
            refuse: |name| (name == SNAPSHOT && REFUSE_SNAPSHOT.load(Ordering::SeqCst)) || (name == LOG && REFUSE_LOG_RESET.load(Ordering::SeqCst)),
        };
        let (mut j, mut loaded, report) = Journal::open(Box::new(store)).unwrap();
        assert_eq!(report.upgraded_from, None);
        assert!(report.repaired.is_empty());
        assert_eq!(loaded.photo(c1).unwrap().copy_of, Some(missing));
        let rate = Op::SetRating { id: c1, rating: 4 };
        loaded.apply(rate.clone()).unwrap();
        j.append(&[rate]).unwrap();
        assert!(j.snapshot_mut(&mut loaded).is_err());
        assert_eq!(loaded.photo(c1).unwrap().copy_of, Some(missing));

        REFUSE_SNAPSHOT.store(false, Ordering::SeqCst);
        REFUSE_LOG_RESET.store(fail_log_reset, Ordering::SeqCst);
        let before = files.files.lock().unwrap().clone();
        let seq = j.seq();
        assert!(j.snapshot(&loaded).is_err());
        assert!(j.snapshot_with_unlogged(&loaded, 0).is_err());
        assert!(j.snapshot_in_background(&loaded).is_err());
        assert_eq!(*files.files.lock().unwrap(), before);
        assert_eq!(j.seq(), seq);
        assert!(!j.snapshot_running());
        assert!(j.repaired_copy_owners().is_empty());
        assert_eq!(j.snapshot_mut(&mut loaded).is_err(), fail_log_reset);
        assert_eq!(j.repaired_copy_owners().get(&missing), Some(&c1));
        assert_eq!(j.snapshot_seq(), j.seq());
        let promoted = loaded.photo(c1).unwrap();
        assert_eq!((promoted.copy_of, promoted.copy_name.as_deref(), promoted.rating), (None, None, 4));
        let mut named = (**promoted).clone();
        named.id = loaded.alloc_photo_id();
        named.copy_of = Some(named.copy_of.unwrap_or(c1));
        named.copy_name = Some("After retry".into());
        let named_id = named.id;
        let add = Op::AddPhoto { photo: Box::new(named) };
        loaded.apply(add.clone()).unwrap();
        j.append(&[add]).unwrap();
        drop(j);

        let (_, reopened, reopen_report) = Journal::open(Box::new(files)).unwrap();
        assert!(reopen_report.repaired.is_empty(), "{:?}", reopen_report.repaired);
        for catalog in [&loaded, &reopened] {
            let promoted = catalog.photo(c1).unwrap();
            assert_eq!((promoted.copy_of, promoted.copy_name.as_deref()), (None, None));
            let named = catalog.photo(named_id).unwrap();
            assert_eq!((named.copy_of, named.copy_name.as_deref()), (Some(c1), Some("After retry")));
        }
    }
}
