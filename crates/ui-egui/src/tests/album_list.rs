//! `albums.list` answers at once from the counts the sidebar keeps: it never counts a smart album's photos on the UI
//! thread (in a large library that is seconds in which the window doesn't answer). A count that isn't of the catalog
//! as it is now is listed as pending (`countPending`), or as failed (`countFailed`) once counting it again failed, and
//! the ones the sidebar follows through small edits are current at once.

use std::time::{Duration, Instant};

use lightcraft_catalog::{AlbumId, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::control::{ControlRequest, Outcome};
use crate::{LightcraftApp, Services};

/// A library of `photos` photos rated 0 to 5 in turn, and no frame drawn: nothing has counted its albums yet.
fn app(photos: u64) -> LightcraftApp {
    let mut session = lightcraft_engine::Session::new();
    for i in 1..=photos {
        let mut p = Photo::new(PhotoId(i), Source::Demo { scene: 0 }, &format!("p{i}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.rating = (i % 6) as u8;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    LightcraftApp::new(session, Services { png: None, ..Default::default() })
}

/// `albums.list` as the control channel runs it.
fn list(app: &mut LightcraftApp, ctx: &egui::Context) -> Vec<Value> {
    let (req, _) = ControlRequest::new("engine.execute", json!({"command": "albums.list"}));
    let Outcome::Done(reply) = crate::control::handle(app, ctx, &req) else { panic!("expected a reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    reply["result"].as_array().unwrap().clone()
}

fn run(app: &mut LightcraftApp, command: &str, params: Value) -> Value {
    app.run(command, params).unwrap_or_else(|e| panic!("{command}: {e}"))
}

fn album(listed: &[Value], id: u64) -> &Value {
    listed.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("no album {id} in {listed:?}"))
}

/// Ask again until the smart album `id` is no longer pending (its count of every photo is done and taken).
fn settled(app: &mut LightcraftApp, ctx: &egui::Context, id: u64) -> Vec<Value> {
    let t0 = Instant::now();
    loop {
        let listed = list(app, ctx);
        if album(&listed, id)["countPending"] == false {
            return listed;
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "the count of every photo ends");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn smart(app: &mut LightcraftApp, name: &str, rules: Value) -> u64 {
    run(app, "album.createSmart", json!({"name": name, "rules": rules}))["id"].as_u64().unwrap()
}

fn count_of(app: &LightcraftApp, id: u64) -> u64 {
    app.session.catalog.album_count(AlbumId(id)) as u64
}

/// Feature: albums.list answers at once from the counts the sidebar keeps
///
/// Scenario: The first answer lists the smart albums pending until they are counted
///   Given a library of 3000 photos with two smart albums and an album of three chosen photos
///   And nothing has counted the albums yet
///   When a client asks `albums.list` through the control channel
///   Then each smart album has `countPending: true` and `count` 0
///   And the album of chosen photos has `count` 3 and no `countPending`
///   And every photo is being counted once, on the worker
///   When the client asks again until the first smart album is no longer pending
///   Then both smart albums have their right counts and `countPending: false`
///   And no photo was counted again for those answers
#[test]
fn the_albums_are_listed_at_once_with_the_smart_albums_counts_pending_until_counted() {
    let mut app = app(3000);
    let ctx = egui::Context::default();
    let four = smart(&mut app, "Four stars or more", json!({"rating": 4}));
    let five = smart(&mut app, "Five stars", json!({"rating": 5}));
    let picked = run(&mut app, "album.create", json!({"name": "Picked", "addSelected": false}))["id"].as_u64().unwrap();
    run(&mut app, "library.select", json!({"ids": [1, 2, 3]}));
    run(&mut app, "album.addPhotos", json!({"id": picked, "ids": [1, 2, 3]}));
    assert_eq!(app.caches.album_count_scans, 0, "nothing counted yet");

    let first = list(&mut app, &ctx);
    for id in [four, five] {
        assert_eq!(album(&first, id)["countPending"], true, "a smart album's count isn't known at the first answer: {first:?}");
        assert_eq!(album(&first, id)["count"], 0, "no count of an earlier catalog to show");
    }
    assert_eq!(album(&first, picked)["count"], 3, "an album of chosen photos is counted from its list");
    assert!(album(&first, picked).get("countPending").is_none(), "it has nothing to wait for");
    assert_eq!(app.caches.album_count_scans, 1, "every photo is being counted, once, elsewhere");

    let settled = settled(&mut app, &ctx, four);
    assert_eq!(album(&settled, four)["count"], count_of(&app, four));
    assert_eq!(album(&settled, five)["count"], count_of(&app, five));
    assert_eq!(album(&settled, five)["countPending"], false);
    assert_eq!(app.caches.album_count_scans, 1, "the answers since counted nothing");
}

/// Feature: albums.list answers at once from the counts the sidebar keeps
///
/// Scenario: An edit to a photo is followed at once and new rules leave the old count pending
///   Given a smart album "Four stars or more" whose count is settled
///   When a photo is rated five stars
///   And a client asks `albums.list`
///   Then the album is not pending and its count is one more
///   And every photo was not counted again
///   When the album's rules change to five stars
///   And a client asks `albums.list`
///   Then the album is pending with the count of the rules before
///   And once it settles its count is the right one, after one more count of every photo
#[test]
fn an_edit_to_a_photo_is_followed_and_new_rules_leave_the_old_count_pending() {
    let mut app = app(3000);
    let ctx = egui::Context::default();
    let four = smart(&mut app, "Four stars or more", json!({"rating": 4}));
    list(&mut app, &ctx);
    let before = album(&settled(&mut app, &ctx, four), four)["count"].as_u64().unwrap();
    assert_eq!(before, count_of(&app, four));

    // a photo rated 5: one more
    run(&mut app, "library.select", json!({"ids": [2]}));
    run(&mut app, "photo.rate", json!({"ids": [2], "rating": 5}));
    let after = list(&mut app, &ctx);
    assert_eq!(album(&after, four)["countPending"], false, "a small edit is followed at once");
    assert_eq!(album(&after, four)["count"].as_u64().unwrap(), before + 1);
    assert_eq!(app.caches.album_count_scans, 1, "without counting every photo again");

    // new rules: the count shown stays the one before until the new one is made
    run(&mut app, "album.setRules", json!({"id": four, "rules": {"rating": 5}}));
    let changed = list(&mut app, &ctx);
    assert_eq!(album(&changed, four)["countPending"], true, "{changed:?}");
    assert_eq!(album(&changed, four)["count"].as_u64().unwrap(), before + 1, "the count of the rules before");
    let done = settled(&mut app, &ctx, four);
    assert_eq!(album(&done, four)["count"], count_of(&app, four));
    assert_eq!(app.caches.album_count_scans, 2, "every photo was counted again, for the new rules only");
}

/// Feature: albums.list answers at once from the counts the sidebar keeps
///
/// Scenario: A new minute leaves only the albums asking about the last hour pending
///   Given a smart album on rating and a smart album on "captured in the last hour", both settled at 12:00
///   When the clock moves to 12:01
///   And a client asks `albums.list`
///   Then the album on rating is not pending
///   And the album on the last hour is pending
///   And once it settles its count is the right one, after one more count of every photo
#[test]
fn a_new_minute_leaves_only_the_albums_asking_about_the_last_hour_pending() {
    let mut app = app(300);
    let ctx = egui::Context::default();
    let clock_at = |app: &mut LightcraftApp, now: &'static str| app.session.clock = Box::new(move || now.to_string());
    clock_at(&mut app, "2026-09-30T12:00:00");
    let four = smart(&mut app, "Four stars or more", json!({"rating": 4}));
    let rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}});
    let recent = smart(&mut app, "Recent", rules);
    list(&mut app, &ctx);
    let first = settled(&mut app, &ctx, recent);
    assert_eq!((album(&first, four)["countPending"].as_bool(), album(&first, recent)["countPending"].as_bool()), (Some(false), Some(false)));
    assert_eq!(app.caches.album_count_scans, 1);

    clock_at(&mut app, "2026-09-30T12:01:10");
    let later = list(&mut app, &ctx);
    assert_eq!(album(&later, four)["countPending"], false, "no rule of it asks about the clock: {later:?}");
    assert_eq!(album(&later, recent)["countPending"], true, "its count is of the minute before: {later:?}");
    let done = settled(&mut app, &ctx, recent);
    assert_eq!(album(&done, recent)["count"], count_of(&app, recent));
    assert_eq!(app.caches.album_count_scans, 2, "every photo was counted again for the new minute");
    lightcraft_catalog::rules::set_now(None);
}

/// Feature: albums.list says when a count failed
///
/// Scenario: Failed recount in the app window
///   Given the app has listed a smart album and its count is settled
///   And the album's rules change, so the window counts every photo again on its worker
///   When that count fails
///   And a client asks `albums.list` again (three times in the test)
///   Then the album has `countPending: false` and `countFailed: true`, with the count it had before
///   And no new count of every photo starts for the same library, catalog revision and minute
///   And when the library changes again, the album is pending again (`countFailed: false`), then settles to the right count.
#[test]
fn a_failed_count_is_listed_as_failed_and_not_pending_for_good() {
    let mut app = app(3000);
    let ctx = egui::Context::default();
    let four = smart(&mut app, "Four stars or more", json!({"rating": 4}));
    list(&mut app, &ctx);
    let before = album(&settled(&mut app, &ctx, four), four)["count"].clone();

    run(&mut app, "album.setRules", json!({"id": four, "rules": {"rating": 5}}));
    let counting = list(&mut app, &ctx);
    assert_eq!(album(&counting, four)["countPending"], true, "new rules: every photo is counted again: {counting:?}");
    assert!(app.caches.album_recount.is_some(), "on the worker");
    app.caches.fail_album_recount();

    for _ in 0..3 {
        let failed = list(&mut app, &ctx);
        assert_eq!(album(&failed, four)["countPending"], false, "a count that failed is not pending: {failed:?}");
        assert_eq!(album(&failed, four)["countFailed"], true, "it says the count failed: {failed:?}");
        assert_eq!(album(&failed, four)["count"], before, "the count it had stays: {failed:?}");
    }
    assert_eq!(app.caches.album_count_scans, 2, "the failed count is not tried again for the same library");

    run(&mut app, "library.select", json!({"ids": [2]}));
    run(&mut app, "photo.rate", json!({"ids": [2], "rating": 5}));
    let retried = list(&mut app, &ctx);
    assert_eq!(album(&retried, four)["countFailed"], false, "a change to the library counts again: {retried:?}");
    assert_eq!(album(&retried, four)["countPending"], true, "and it is pending again: {retried:?}");
    let done = settled(&mut app, &ctx, four);
    assert_eq!(album(&done, four)["count"], count_of(&app, four));
    assert_eq!(app.caches.album_count_scans, 3);
}

/// Feature: albums.list answers at once from the counts the sidebar keeps
///
/// Scenario: Listing the albums of a large library takes a fraction of counting them
///   Given a library of 60,000 photos with 12 smart albums
///   When a client asks `albums.list` before anything has counted them
///   Then every smart album is pending
///   And the answer takes less than half the time one count of every album takes
#[test]
fn listing_the_albums_of_a_large_library_takes_a_fraction_of_counting_them() {
    let mut app = app(60_000);
    let ctx = egui::Context::default();
    for i in 0..12 {
        smart(&mut app, &format!("Rated {i}"), json!({"rating": i % 5 + 1}));
    }
    let counted = Instant::now();
    let tally = lightcraft_catalog::tally::AlbumTally::of(&app.session.catalog);
    let counting = counted.elapsed();
    assert_eq!(tally.counts().len(), 12);

    let listed = Instant::now();
    let first = list(&mut app, &ctx);
    let listing = listed.elapsed();
    assert!(first.iter().all(|a| a["countPending"] == true), "{first:?}");
    assert!(listing < counting / 2, "listing took {listing:?}, counting every album once takes {counting:?}");
}
