//! The view follows a small edit from the list it had ([`Session::visible`]): whatever the edit, the result has to
//! be the list worked out from every photo.

use lightcraft_catalog::{Album, Filter, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::Session;

/// A small generator of numbers that is the same on every run.
struct Dice {
    state: u64,
    /// How many photos the edits moved to Local.
    to_local: usize,
}

impl Dice {
    fn new(seed: u64) -> Self {
        Dice { state: seed, to_local: 0 }
    }

    fn roll(&mut self, sides: usize) -> usize {
        self.state = lightcraft_catalog::mix64(self.state);
        (self.state % sides.max(1) as u64) as usize
    }
}

/// A library of `n` photos in three folders, with ratings, flags, keywords and dates spread over them, an album
/// holding every third photo, a smart album of the photos without keywords, and a stack. About one photo in four
/// has the content of another (some as a Duplicate's `:dup` key), and a few have no content hash.
fn library(n: usize) -> (Session, Vec<PhotoId>, u64, u64) {
    let mut s = Session::new();
    let mut ids = Vec::new();
    for i in 0..n {
        let id = s.catalog.alloc_photo_id();
        let name = format!("IMG_{:04}.jpg", (i * 37) % n);
        let mut p = Photo::new(
            id,
            Source::File { path: format!("/pics/{}/{name}", i % 3) },
            &name,
            "JPEG",
            60,
            40,
            &format!("2026-01-{:02}T10:00:00", 1 + i % 9),
        );
        p.captured = Some(format!("2025-{:02}-{:02}T10:00:{:02}", 1 + i % 12, 1 + i % 28, i % 60));
        p.content_hash = match i % 13 {
            0 => None,
            5 => Some(format!("{:032x}:dup{}", (i * 7) % (n * 4 / 5).max(1), id.0)),
            _ => Some(format!("{:032x}", (i * 7) % (n * 4 / 5).max(1))),
        };
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    let pick = |s: &mut Session, ids: Vec<u64>, command: &str, params: Value| {
        s.execute("library.select", &json!({"ids": ids})).unwrap();
        s.execute(command, &params).unwrap();
    };
    let every = |k: usize, of: usize| ids.iter().enumerate().filter(|(i, _)| i % of == k).map(|(_, id)| id.0).collect::<Vec<u64>>();
    pick(&mut s, every(0, 4), "photo.rate", json!({"rating": 3}));
    pick(&mut s, every(1, 4), "photo.rate", json!({"rating": 5}));
    pick(&mut s, every(0, 5), "photo.flag", json!({"flag": "pick"}));
    pick(&mut s, every(0, 2), "photo.setMeta", json!({"addKeywords": ["travel"]}));
    pick(&mut s, every(0, 7), "photo.setMeta", json!({"addKeywords": ["weddings"]}));
    let album = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": album, "ids": every(0, 3)})).unwrap();
    let rules = json!({"ruleSet": {"match": "all", "rules": [{"field": "keywordCount", "op": "is", "value": 0}]}});
    let smart = s.execute("album.createSmart", &json!({"name": "Unkeyworded", "rules": rules})).unwrap()["id"].as_u64().unwrap();
    pick(&mut s, vec![ids[10].0, ids[11].0, ids[12].0], "stack.group", json!({}));
    (s, ids, album, smart)
}

/// One edit at random: most touch a photo or a few (what it is rated, flagged, keyworded, developed; when it was
/// taken; where its file is and what is in it; whether it is in the library at all), some change an album, a stack
/// or the library's past, and now and then a photo is added (at times with the content of one the library has) or
/// removed for good.
fn edit(s: &mut Session, dice: &mut Dice, ids: &mut Vec<PhotoId>, album: u64) {
    let chosen: Vec<u64> = (0..1 + dice.roll(3)).map(|_| ids[dice.roll(ids.len())].0).collect();
    let one = PhotoId(chosen[0]);
    let n = dice.roll(1000);
    // (ops a command would refuse here, or on a photo that is gone, are edits that were not made: also a case)
    match dice.roll(9) {
        0 => {
            let _ =
                s.commit("Capture time", Op::SetCaptured { id: one, captured: Some(format!("2025-{:02}-{:02}T08:00:00", 1 + n % 12, 1 + n % 28)) });
            return;
        }
        1 => {
            let name = format!("REN_{n:04}.jpg");
            let source = Source::File { path: format!("/pics/{}/{name}", n % 3) };
            let _ = s.commit("Locate", Op::Relink { id: one, file_name: name, source, format: None });
            return;
        }
        2 if n.is_multiple_of(4) => {
            let id = s.catalog.alloc_photo_id();
            let name = format!("NEW_{n:04}.jpg");
            let mut p = Photo::new(id, Source::File { path: format!("/pics/{}/{name}", n % 3) }, &name, "JPEG", 60, 40, "2026-02-01T10:00:00");
            p.captured = Some(format!("2025-{:02}-11T09:00:00", 1 + n % 12));
            p.content_hash = s.catalog.photo(ids[dice.roll(ids.len())]).and_then(|q| q.content_hash.clone()).filter(|_| n.is_multiple_of(8));
            if s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).is_ok() {
                ids.push(id);
            }
            return;
        }
        2 if n % 4 == 1 => {
            let _ = s.commit("Remove", Op::RemovePhoto { id: one });
            return;
        }
        2 if n % 4 == 2 => {
            // the file's content changed (Reload): it is now the same as another photo's, or has no hash
            let content_hash = s.catalog.photo(ids[dice.roll(ids.len())]).and_then(|q| q.content_hash.clone()).filter(|_| n % 8 == 2);
            if let Some(p) = s.catalog.photo(one) {
                let op = Op::SetContent {
                    id: one,
                    width: p.width,
                    height: p.height,
                    file_size: p.file_size,
                    content_hash,
                    preview_only: p.preview_only.clone(),
                    preview_checked: p.preview_checked.clone(),
                };
                let _ = s.commit("Reload", op);
            }
            return;
        }
        2 => {
            // (n % 4 is 3 here: its quotient decides, or no photo would ever move to Local)
            let local = (n / 4).is_multiple_of(2);
            if s.commit("Local", Op::SetLocal { id: one, local }).is_ok() && local {
                dice.to_local += 1;
            }
            return;
        }
        _ => {}
    }
    // (a photo in Recently Deleted can't be chosen: the edit is then not made, which is an edit too)
    let _ = s.execute("library.select", &json!({"ids": chosen}));
    let flag = ["pick", "reject", "none"][dice.roll(3)];
    let keyword = ["travel", "weddings", "pets"][dice.roll(3)];
    let _ = match dice.roll(12) {
        0 | 1 => s.execute("photo.rate", &json!({"rating": dice.roll(6)})),
        2 => s.execute("photo.flag", &json!({"flag": flag})),
        3 | 4 => s.execute("photo.setMeta", &json!({"addKeywords": [keyword]})),
        5 | 6 => s.execute("photo.setMeta", &json!({"keywords": []})),
        7 if n.is_multiple_of(2) => s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.1 * (n % 9) as f64})),
        7 => s.execute("stack.group", &json!({})),
        8 => s.execute("photo.delete", &json!({})),
        9 => s.execute("album.addPhotos", &json!({"id": album, "ids": chosen})),
        10 => s.execute("album.removePhotos", &json!({"id": album, "ids": chosen})),
        _ => s.undo_step().map(|_| Value::Null),
    };
}

fn relative_clock_session(captures: &[&str]) -> (Session, std::sync::Arc<std::sync::Mutex<String>>, Vec<PhotoId>) {
    let mut s = Session::new();
    let now = std::sync::Arc::new(std::sync::Mutex::new("2026-10-24T12:00:00".to_string()));
    let clock = now.clone();
    s.clock = Box::new(move || clock.lock().unwrap().clone());
    let mut ids = Vec::new();
    for (index, captured) in captures.iter().enumerate() {
        let id = PhotoId(index as u64 + 1);
        let name = format!("synthetic-{index}.jpg");
        let mut photo = Photo::new(id, Source::Demo { scene: 0 }, &name, "JPEG", 2, 2, "2026-10-01T00:00:00");
        photo.captured = Some((*captured).to_string());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    (s, now, ids)
}

#[test]
fn following_an_edit_gives_the_list_worked_out_from_every_photo() {
    let (mut s, mut ids, album, smart) = library(240);
    let mut dice = Dice::new(7);
    let sources = [
        json!({"kind": "all"}),
        json!({"kind": "picks"}),
        json!({"kind": "album", "id": smart}),
        json!({"kind": "album", "id": album}),
        json!({"kind": "libraryFolder", "path": "/pics/1"}),
        json!({"kind": "recentlyDeleted"}),
    ];
    let sorts = [
        json!({"key": "random", "seed": 11}),
        json!({"key": "captureDate", "ascending": false}),
        json!({"key": "rating", "ascending": true}),
        json!({"key": "fileName", "ascending": true}),
        json!({"key": "editDate", "ascending": false}),
        json!({"key": "importDate", "ascending": true}),
    ];
    let same_content = json!({"match": "all", "rules": [{"field": "sameContent", "op": "is", "value": true}]});
    let filters = [
        json!({"rating": 0, "text": ""}),
        json!({"rating": 3, "text": ""}),
        json!({"rating": 0, "text": "travel"}),
        json!({"rating": 0, "text": "", "ruleSet": same_content}),
    ];
    let mut checked = 0;
    for (i, source) in sources.iter().enumerate() {
        for (j, sort) in sorts.iter().enumerate() {
            let filter = &filters[(i + j) % filters.len()];
            s.execute("library.source", source).unwrap();
            s.execute("library.sort", sort).unwrap();
            s.execute("library.filter", filter).unwrap();
            let _ = s.visible_cloned();
            // (every other view holds its photos until refreshed: what stays then has to be what asking every photo
            // would keep)
            s.execute("library.holdView", &json!({"on": (i + j) % 2 == 1})).unwrap();
            let _ = s.visible_cloned();
            for step in 0..40 {
                edit(&mut s, &mut dice, &mut ids, album);
                let followed = s.visible_cloned();
                let whole = s.visible_in_full();
                assert_eq!(followed, whole, "source {source}, sort {sort}, filter {filter}, hold {}, edit {step}", s.hold_view);
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 1440);
    // and it was following that was checked: most edits touch a photo or two, and the view kept up with those
    // without asking every photo again
    assert!(s.view_followed > 400, "followed {} times, worked out {} times", s.view_followed, s.view_worked_out);
    // (and the edits did move photos to Local, a case of its own for what the view keeps)
    assert!(dice.to_local > 0, "no photo moved to Local");
}

#[test]
fn relative_clock_filter_expires_without_catalog_or_history_mutation() {
    let (mut s, now, ids) = relative_clock_session(&["2026-10-23T12:00:30"]);
    s.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}})).unwrap();
    let (before_generation, before) = s.visible_shared();
    assert_eq!(before.as_ref(), ids.as_slice());
    let revision = s.catalog.revision;
    let commits = s.commits;
    let undo = s.undo.len();
    let redo = s.redo.len();

    *now.lock().unwrap() = "2026-10-24T12:01:00".to_string();
    let (after_generation, after) = s.visible_shared();

    assert!(after.is_empty(), "a relative filter must expire when its minute changes");
    assert_ne!(after_generation, before_generation, "the changed list gets a new visible generation");
    assert_eq!(s.catalog.revision, revision, "clock expiry is not a catalog edit");
    assert_eq!(s.commits, commits, "clock expiry adds no undo step");
    assert_eq!(s.undo.len(), undo);
    assert_eq!(s.redo.len(), redo);
}

#[test]
fn relative_clock_direct_and_nested_smart_album_sources_expire() {
    for nested in [false, true] {
        let (mut s, now, ids) = relative_clock_session(&["2026-10-23T12:00:30"]);
        let recent = s
            .execute(
                "album.createSmart",
                &json!({"name": "Recent", "rules": {"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}}}),
            )
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        let source = if nested {
            s.execute(
                "album.createSmart",
                &json!({"name": "In Recent", "rules": {"ruleSet": {"rules": [{"field": "album", "op": "is", "value": recent}]}}}),
            )
            .unwrap()["id"]
                .as_u64()
                .unwrap()
        } else {
            recent
        };
        s.execute("library.source", &json!({"kind": "album", "id": source})).unwrap();
        assert_eq!(s.visible_cloned(), ids);
        let revision = s.catalog.revision;

        *now.lock().unwrap() = "2026-10-24T12:01:00".to_string();
        assert!(s.visible_cloned().is_empty(), "nested={nested}");
        assert_eq!(s.catalog.revision, revision, "nested={nested}");
    }
}

#[test]
fn relative_clock_source_total_expires_before_or_after_visible_refresh() {
    for refresh_visible in [false, true] {
        let (mut s, now, _) = relative_clock_session(&["2026-10-23T12:00:30"]);
        let album = s
            .execute(
                "album.createSmart",
                &json!({"name": "Recent", "rules": {"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}}}),
            )
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        s.execute("library.filter", &json!({"text": "synthetic"})).unwrap();
        assert_eq!(s.source_total(), Some(1), "the initial total is computed without asking for visible photos");
        let revision = s.catalog.revision;
        let (counted, followed) = (s.total_counted, s.total_followed);

        *now.lock().unwrap() = "2026-10-24T12:01:00".to_string();
        if refresh_visible {
            s.execute("library.refresh", &json!({})).unwrap();
            assert!(s.visible_cloned().is_empty());
        }
        assert_eq!(s.source_total(), Some(0), "refresh_visible={refresh_visible}");
        // a rule that reads the clock is counted again once the minute moved, never followed
        assert_eq!((s.total_counted, s.total_followed), (counted + 1, followed), "refresh_visible={refresh_visible}");
        assert_eq!(s.catalog.revision, revision, "refresh_visible={refresh_visible}");
    }
}

#[test]
fn relative_clock_absolute_and_same_minute_views_keep_their_generations() {
    let (mut absolute, absolute_now, _) = relative_clock_session(&["2026-10-23T12:00:30"]);
    absolute.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "is", "value": "2026-10-23"}]}})).unwrap();
    let (absolute_generation, absolute_ids) = absolute.visible_shared();
    *absolute_now.lock().unwrap() = "2026-10-25T12:10:00".to_string();
    let (after_absolute_generation, after_absolute_ids) = absolute.visible_shared();
    assert_eq!(after_absolute_generation, absolute_generation);
    assert_eq!(after_absolute_ids, absolute_ids);

    let (mut relative, relative_now, _) = relative_clock_session(&["2026-10-23T12:00:30"]);
    relative.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}})).unwrap();
    let (relative_generation, relative_ids) = relative.visible_shared();
    *relative_now.lock().unwrap() = "2026-10-24T12:00:45".to_string();
    let (same_minute_generation, same_minute_ids) = relative.visible_shared();
    assert_eq!(same_minute_generation, relative_generation);
    assert_eq!(same_minute_ids, relative_ids);
}

#[test]
fn relative_clock_unrelated_smart_album_does_not_expire_album_filter_view() {
    let (mut s, now, ids) = relative_clock_session(&["2026-10-23T12:00:30"]);
    let manual = s.catalog.alloc_album_id();
    s.catalog.apply(Op::AddAlbum { album: Album::new(manual, "Manual") }).unwrap();
    s.catalog.apply(Op::SetAlbumPhotos { id: manual, photos: vec![ids[0]] }).unwrap();
    s.execute(
        "album.createSmart",
        &json!({"name": "Unrelated recent", "rules": {"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}}}),
    )
    .unwrap();
    s.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": manual.0}]}})).unwrap();
    let (generation, visible) = s.visible_shared();
    assert_eq!(visible.as_ref(), ids.as_slice());

    *now.lock().unwrap() = "2026-10-24T12:01:00".to_string();
    let (after_generation, after_visible) = s.visible_shared();

    assert_eq!(after_generation, generation, "an unrelated relative smart album must not expire this view");
    assert_eq!(after_visible, visible);
}

#[test]
fn a_view_that_asks_about_the_last_days_follows_the_clock_too() {
    let (mut s, ids, _, _) = library(60);
    // Given a smart album of the photos taken in the last 30 days, a day after the latest of them
    let now = std::sync::Arc::new(std::sync::Mutex::new("2026-01-01T12:00:00".to_string()));
    let clock = now.clone();
    s.clock = Box::new(move || clock.lock().unwrap().clone());
    let rules = json!({"ruleSet": {"match": "all", "rules": [{"field": "captureDate", "op": "inLast", "value": 30}]}});
    let recent = s.execute("album.createSmart", &json!({"name": "Recent", "rules": rules})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": recent})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let shown = s.visible_cloned();
    assert!(!shown.is_empty() && shown.len() < ids.len(), "{} of {}", shown.len(), ids.len());
    // When a photo is rated two months later
    *now.lock().unwrap() = "2026-03-05T12:00:00".to_string();
    let followed = s.view_followed;
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    // Then the photos nobody touched have left with the days: the view was asked whole, not followed
    assert!(s.visible_cloned().is_empty(), "{:?}", s.visible_cloned());
    assert_eq!(s.visible_cloned(), s.visible_in_full());
    assert_eq!(s.view_followed, followed);
    // And the same through a view that only looks into that album
    let rules = json!({"ruleSet": {"match": "all", "rules": [{"field": "album", "op": "is", "value": recent}]}});
    if let Ok(r) = s.execute("album.createSmart", &json!({"name": "In Recent", "rules": rules})) {
        s.execute("library.source", &json!({"kind": "album", "id": r["id"]})).unwrap();
        let _ = s.visible_cloned();
        s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
        s.execute("photo.rate", &json!({"rating": 3})).unwrap();
        assert_eq!(s.visible_cloned(), s.visible_in_full());
        assert_eq!(s.view_followed, followed, "a view that looks into a clocked album is asked whole too");
    }
}

#[test]
fn an_edit_to_many_photos_or_to_more_than_photos_is_worked_out_whole() {
    let (mut s, ids, album, _) = library(600);
    s.execute("library.sort", &json!({"key": "random", "seed": 3})).unwrap();
    let _ = s.visible_cloned();
    let (followed, whole) = (s.view_followed, s.view_worked_out);
    // one photo rated: followed
    s.execute("library.select", &json!({"ids": [ids[5].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 1, whole));
    // five hundred photos rated at once: worked out from every photo
    s.execute("library.select", &json!({"ids": ids.iter().take(500).map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 1, whole + 1));
    // an album's photos changed: what that does to which view is not asked photo by photo
    s.execute("album.addPhotos", &json!({"id": album, "ids": [ids[1].0]})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 1, whole + 2));
    // nothing changed: neither
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 1, whole + 2));
}

/// A keyword created in the keyword list, inside another and given to the selected photo at once, changes no photo
/// but that one: the view and the albums' counts follow it from that photo instead of asking every photo again.
#[test]
fn a_keyword_created_inside_another_and_given_to_a_photo_is_followed_from_that_photo() {
    use lightcraft_catalog::{AlbumId, tally::AlbumTally};
    let (mut s, ids, _, smart) = library(600);
    let _ = s.visible_cloned();
    let mut tally = AlbumTally::of(&s.catalog);
    let (followed, whole) = (s.view_followed, s.view_worked_out);
    // (the second photo has no keywords: it is in the smart album of those)
    let bare = ids[1];
    assert!(s.catalog.photo(bare).is_some_and(|p| p.meta.keywords.is_empty()));
    let unkeyworded = tally.counts()[&AlbumId(smart)];
    s.execute("library.select", &json!({"ids": [bare.0]})).unwrap();
    s.execute("keyword.create", &json!({"name": "Rome", "parent": "travel", "addToSelected": true})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 1, whole), "followed, not worked out whole");
    assert!(tally.update(&s.catalog), "the counts followed");
    assert_eq!(tally.counts()[&AlbumId(smart)], unkeyworded - 1, "the photo has a keyword now");
    // a keyword created on its own, for no photo: nothing else to follow
    s.execute("keyword.create", &json!({"name": "Paris", "parent": "travel"})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.view_followed, s.view_worked_out), (followed + 2, whole));
    assert!(tally.update(&s.catalog));
    // and what was followed is what every photo says
    assert_eq!(s.visible_cloned(), s.visible_in_full());
    assert_eq!(tally.counts()[&AlbumId(smart)], s.catalog.album_count(AlbumId(smart)));
}

#[test]
fn the_albums_counts_followed_through_edits_are_the_counts_made_from_every_photo() {
    use lightcraft_catalog::tally::AlbumTally;
    let (mut s, mut ids, album, smart) = library(240);
    // more smart albums: picks, well rated or keyworded ones, one that looks into an album of chosen photos
    for rules in [
        json!({"ruleSet": {"match": "all", "rules": [{"field": "flag", "op": "is", "value": "pick"}]}}),
        json!({"ruleSet": {"match": "any", "rules": [{"field": "rating", "op": "gte", "value": 4}, {"field": "keywords", "op": "contains", "value": "pets"}]}}),
        json!({"album": album, "rating": 3}),
        // what the edits below change besides: a label, a slider, when a photo was taken, what its file is called
        json!({"label": "red"}),
        json!({"edited": true}),
        json!({"dateFrom": "2025-06-01"}),
        json!({"text": "REN"}),
        // whether another photo has the same content: an edit to one photo changes it for others
        json!({"ruleSet": {"match": "all", "rules": [{"field": "sameContent", "op": "is", "value": true}]}}),
        json!({"ruleSet": {"match": "all", "rules": [{"field": "sameContent", "op": "is", "value": false}]}}),
    ] {
        let made = s.execute("album.createSmart", &json!({"name": "More", "rules": rules}));
        assert!(made.is_ok(), "{rules}: {made:?}");
    }
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(smart)).is_some_and(|a| a.is_smart()));
    let fresh = |s: &Session| -> Vec<(u64, usize)> {
        let mut v: Vec<(u64, usize)> = s.catalog.albums().map(|a| (a.id.0, s.catalog.album_count(a.id))).collect();
        v.sort_unstable();
        v
    };
    let shown = |tally: &AlbumTally| -> Vec<(u64, usize)> {
        let mut v: Vec<(u64, usize)> = tally.counts().iter().map(|(id, n)| (id.0, *n)).collect();
        v.sort_unstable();
        v
    };
    let mut tally = AlbumTally::of(&s.catalog);
    assert_eq!(shown(&tally), fresh(&s));
    let mut dice = Dice::new(23);
    let (mut followed, mut whole) = (0, 0);
    for step in 0..900 {
        edit(&mut s, &mut dice, &mut ids, album);
        // (not every frame draws the albums: sometimes several edits pass between two looks)
        if dice.roll(4) == 0 {
            continue;
        }
        let moved = tally.revision() != s.catalog.revision;
        match (moved, tally.update(&s.catalog)) {
            (true, true) => followed += 1,
            (true, false) => {
                tally = AlbumTally::of(&s.catalog);
                whole += 1;
            }
            // (an edit that was refused changed nothing: nothing to follow)
            (false, _) => {}
        }
        assert_eq!(shown(&tally), fresh(&s), "after edit {step}");
    }
    assert!(followed > 300 && whole > 20, "followed {followed} times, counted whole {whole} times");
    assert!(dice.to_local > 0, "no photo moved to Local");
    // a photo deleted: the album of chosen photos it is in counts one less, without every photo being asked
    let in_album = s
        .catalog
        .album(lightcraft_catalog::AlbumId(album))
        .and_then(|a| a.photos.iter().copied().find(|id| s.catalog.photo(*id).is_some_and(|p| !p.deleted)));
    if let Some(id) = in_album {
        let before = tally.counts()[&lightcraft_catalog::AlbumId(album)];
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("photo.delete", &json!({})).unwrap();
        assert!(tally.update(&s.catalog), "followed");
        assert_eq!(tally.counts()[&lightcraft_catalog::AlbumId(album)], before - 1);
    }
    // three hundred photos rated at once: counted from every photo, and right
    let many: Vec<u64> = s.visible_cloned().iter().take(300).map(|id| id.0).collect();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.filter", &json!({"rating": 0, "text": ""})).unwrap();
    let many: Vec<u64> = if many.len() >= 300 { many } else { s.visible_cloned().iter().take(300).map(|id| id.0).collect() };
    if many.len() > 256 {
        s.execute("library.select", &json!({"ids": many})).unwrap();
        let before = shown(&tally);
        s.execute("photo.rate", &json!({"rating": 5})).unwrap();
        assert!(!tally.update(&s.catalog), "more photos than are followed one by one");
        assert_eq!(shown(&tally), before, "not followed: left as they were, to be counted again");
        assert_eq!(shown(&AlbumTally::of(&s.catalog)), fresh(&s));
    }
}

/// [`edit`], and also the ops it never makes: a color label, a redo, a photo brought back from Recently Deleted.
fn more_edits(s: &mut Session, dice: &mut Dice, ids: &mut Vec<PhotoId>, album: u64) {
    match dice.roll(8) {
        0 | 1 => {
            let chosen: Vec<u64> = (0..1 + dice.roll(3)).map(|_| ids[dice.roll(ids.len())].0).collect();
            let label = ["red", "green", "none"][dice.roll(3)];
            let _ = s.execute("library.select", &json!({"ids": chosen}));
            let _ = s.execute("photo.label", &json!({"label": label}));
        }
        2 => {
            let _ = s.redo_step();
        }
        3 => {
            let gone: Vec<u64> = ids.iter().filter(|id| s.catalog.photo(**id).is_some_and(|p| p.deleted)).take(2).map(|id| id.0).collect();
            let _ = s.execute("photo.restore", &json!({"ids": gone}));
        }
        _ => edit(s, dice, ids, album),
    }
}

#[test]
fn the_total_followed_through_edits_is_the_count_of_every_photo() {
    let (mut s, mut ids, album, smart) = library(240);
    let mut dice = Dice::new(41);
    let sources = [
        json!({"kind": "all"}),
        json!({"kind": "picks"}),
        json!({"kind": "album", "id": smart}),
        json!({"kind": "album", "id": album}),
        json!({"kind": "libraryFolder", "path": "/pics/1"}),
        json!({"kind": "recentlyDeleted"}),
        json!({"kind": "recentlyAdded"}),
    ];
    let filters = [json!({"rating": 0, "text": ""}), json!({"rating": 3, "text": ""}), json!({"rating": 0, "text": "travel"})];
    let mut checked = 0;
    // per source and filter: (source, filter, edits checked, followed, counted)
    let mut table: Vec<(String, String, usize, u64, u64)> = Vec::new();
    for (i, source) in sources.iter().enumerate() {
        for (j, filter) in filters.iter().enumerate() {
            let (followed_before, counted_before, checked_before) = (s.total_followed, s.total_counted, checked);
            s.execute("library.source", source).unwrap();
            s.execute("library.filter", filter).unwrap();
            s.execute("library.holdView", &json!({"on": (i + j) % 2 == 1})).unwrap();
            for step in 0..40 {
                more_edits(&mut s, &mut dice, &mut ids, album);
                // (not every frame asks for the view, or for the total: edits pass between two looks)
                if dice.roll(3) != 0 {
                    let _ = s.visible_cloned();
                }
                if dice.roll(4) == 0 {
                    continue;
                }
                let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
                assert_eq!(s.source_total(), Some(whole), "source {source}, filter {filter}, hold {}, edit {step}", s.hold_view);
                checked += 1;
            }
            table.push((
                source.to_string(),
                filter.to_string(),
                checked - checked_before,
                s.total_followed - followed_before,
                s.total_counted - counted_before,
            ));
        }
    }
    assert!(checked > 600, "checked {checked}");
    // and it was following that was checked, source by source: most edits touch a photo or two, so a source whose
    // filter narrows it (the view's own pass is no answer) follows, and counts only when an edit is large or not
    // photos'. Recently Added reaches over the library (its cut-off moves with the newest photo): always counted
    for (source, filter, edits, followed, counted) in &table {
        let row = format!("{source} with {filter}: {edits} checked, followed {followed}, counted {counted}\n{table:#?}");
        let narrowed = !filter.contains("\"rating\":0") || !filter.contains("\"text\":\"\"");
        if !narrowed {
            // (nothing narrows the source: the view's own pass or length answers, and nothing is followed or counted)
        } else if source.contains("recentlyAdded") {
            assert!(*followed == 0 && *counted > 0, "{row}");
        } else {
            assert!(*followed > 0, "never followed: {row}");
            assert!(*counted * 2 <= *edits as u64 + 1, "counted from every photo too often: {row}");
        }
    }
}

#[test]
fn a_one_photo_edit_does_not_count_the_whole_library_again_for_the_source_total() {
    let (mut s, ids, _, smart) = library(600);
    // a filter that narrows the source: the view's own pass is no answer
    s.execute("library.filter", &json!({"rating": 3, "text": ""})).unwrap();
    let _ = s.visible_cloned();
    let first = s.source_total();
    assert_eq!((s.total_counted, s.total_followed), (1, 0));
    // one photo rated: the total is asked of that photo, no other
    s.execute("library.select", &json!({"ids": [ids[5].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!(s.source_total(), first);
    assert_eq!((s.total_counted, s.total_followed), (1, 1), "followed, not counted again");
    // a photo that leaves the library goes off the total
    s.execute("library.select", &json!({"ids": [ids[6].0]})).unwrap();
    s.execute("photo.delete", &json!({})).unwrap();
    assert_eq!(s.source_total(), first.map(|n| n - 1));
    assert_eq!((s.total_counted, s.total_followed), (1, 2));
    // five hundred photos at once, and an album's photos: counted from every photo
    s.execute("library.select", &json!({"ids": ids.iter().skip(20).take(500).map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
    assert_eq!(s.source_total(), Some(whole));
    assert_eq!((s.total_counted, s.total_followed), (2, 2));
    // another source is counted for itself, and its total is the count of its photos
    s.execute("library.source", &json!({"kind": "album", "id": smart})).unwrap();
    let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
    assert_eq!(s.source_total(), Some(whole));
    assert_eq!((s.total_counted, s.total_followed), (3, 2));
    // and an edit after that is followed again: a keyword given to a photo takes it out of the smart album
    s.execute("library.select", &json!({"ids": [ids[7].0]})).unwrap();
    s.execute("photo.setMeta", &json!({"addKeywords": ["fresh"]})).unwrap();
    let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
    assert_eq!(s.source_total(), Some(whole));
    assert_eq!((s.total_counted, s.total_followed), (3, 3), "following resumed after the recount");
}

#[test]
fn a_view_just_built_for_the_source_gives_its_pass_as_the_total() {
    let (mut s, ids, album, smart) = library(600);
    // (source, hold the view, what a small edit after it does to the total: the total is followed from the view's pass
    // for a smart album whose held view may show photos that stopped matching; for the others the view's own
    // length answers, and nothing is followed or counted)
    let sources =
        [(json!({"kind": "all"}), false, 0), (json!({"kind": "album", "id": smart}), true, 1), (json!({"kind": "album", "id": album}), true, 0)];
    for (source, hold, follows) in sources {
        // (taken before the commands: they may build the view themselves, which is when its pass is kept)
        let (counted, from_view) = (s.total_counted, s.total_from_view);
        s.execute("library.holdView", &json!({"on": hold})).unwrap();
        s.execute("library.source", &source).unwrap();
        // (the view folds a stack into one photo: its length is not the source's, the pass before that is)
        let _ = s.visible_cloned();
        let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
        assert!(s.total_from_view > from_view, "{source}: the view's pass was kept as the total");
        let kept = s.total.as_ref().unwrap_or_else(|| panic!("{source}: no total kept"));
        assert_eq!((kept.tally.len(), kept.tally.revision()), (whole, s.catalog.revision), "{source}: the tally is the view's pass");
        assert_eq!(s.source_total(), Some(whole), "{source}");
        assert_eq!(s.total_counted, counted, "{source}: no second pass over the library");
        // and a small edit after it is followed from that pass
        s.execute("library.select", &json!({"ids": [ids[9].0]})).unwrap();
        s.execute("photo.rate", &json!({"rating": 4})).unwrap();
        let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
        let followed = s.total_followed;
        assert_eq!(s.source_total(), Some(whole), "{source}");
        assert_eq!(s.total_counted, counted, "{source}: followed, not counted");
        assert_eq!(s.total_followed, followed + follows, "{source}");
    }
}

#[test]
fn a_new_sort_of_the_same_source_keeps_the_tally_it_has() {
    let (mut s, _, _, _) = library(600);
    let _ = s.visible_cloned();
    let whole = s.source_total();
    let (counted, from_view) = (s.total_counted, s.total_from_view);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let _ = s.visible_cloned();
    assert_eq!(s.source_total(), whole);
    assert_eq!((s.total_counted, s.total_from_view), (counted, from_view), "the same photos, not tallied again");
}

/// Recently Added reaches over the library (its cut-off moves with the newest photo), so its total is never followed
/// from the photos an edit touched: counted again after each edit, and right.
#[test]
fn the_total_of_recently_added_is_counted_again_after_an_edit_never_followed() {
    let (mut s, ids, _, _) = library(100);
    s.execute("library.source", &json!({"kind": "recentlyAdded"})).unwrap();
    s.execute("library.filter", &json!({"rating": 3, "text": ""})).unwrap();
    let first = s.source_total();
    assert_eq!(first, Some(s.catalog.count(&s.view_filter(s.source, &Filter::default()))));
    let (counted, followed) = (s.total_counted, s.total_followed);
    s.execute("library.select", &json!({"ids": [ids[4].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let whole = s.catalog.count(&s.view_filter(s.source, &Filter::default()));
    assert_eq!(s.source_total(), Some(whole));
    assert_eq!((s.total_counted, s.total_followed), (counted + 1, followed));
}
