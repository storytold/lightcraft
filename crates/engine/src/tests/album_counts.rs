//! `albums.list` and the smart albums' counts: a window offers the counts it keeps and the command counts nothing
//! (listing them pending when they aren't of the catalog as it is now); a session with no window counts every photo
//! once and follows edits to a few.

use std::sync::{Arc, Mutex};

use lightcraft_catalog::{AlbumId, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::{CountsAge, Session};

fn photo(id: u64, captured: &str, rating: u8) -> Op {
    let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
    p.captured = Some(captured.into());
    p.rating = rating;
    Op::AddPhoto { photo: Box::new(p) }
}

fn library(ratings: &[u8]) -> Session {
    let mut s = Session::new();
    for (i, r) in ratings.iter().enumerate() {
        s.catalog.apply(photo(i as u64 + 1, "2026-09-30T11:59:30", *r)).unwrap();
    }
    s
}

fn listed(s: &mut Session, id: u64) -> Value {
    let list = s.execute("albums.list", &json!({})).unwrap();
    list.as_array().unwrap().iter().find(|a| a["id"] == id).cloned().unwrap()
}

fn smart(s: &mut Session, name: &str, rules: Value) -> u64 {
    s.execute("album.createSmart", &json!({"name": name, "rules": rules})).unwrap()["id"].as_u64().unwrap()
}

/// Feature: albums.list without a window counts once and keeps the counts
///
/// Scenario: Without a window the albums are counted once and edits to a photo are followed
///   Given a session with no window, four photos, a smart album "Good" and an album of two chosen photos
///   When `albums.list` runs
///   Then "Good" has its count and `countPending: false`, and the chosen album has 2
///   And every photo was counted once
///   When `albums.list` runs again
///   Then nothing is counted again
///   When a photo is rated five stars and `albums.list` runs
///   Then the edit is in the count, followed from the photo it touched
///   When the album's rules change and `albums.list` runs
///   Then the count is right for the new rules and is not pending, after a second count of every photo
#[test]
fn without_a_window_the_albums_are_counted_once_and_edits_to_a_photo_are_followed() {
    let mut s = library(&[5, 1, 1, 4]);
    let good = smart(&mut s, "Good", json!({"rating": 4}));
    let picked = s.execute("album.create", &json!({"name": "Picked", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.select", &json!({"ids": [1, 2]})).unwrap();
    s.execute("album.addPhotos", &json!({"id": picked, "ids": [1, 2]})).unwrap();
    assert_eq!(s.album_counts.scans, 0);

    let a = listed(&mut s, good);
    assert_eq!((a["count"].as_u64(), a["countPending"].as_bool()), (Some(2), Some(false)), "{a}");
    assert_eq!(listed(&mut s, picked)["count"], 2);
    assert_eq!(s.album_counts.scans, 1);
    listed(&mut s, good);
    assert_eq!(s.album_counts.scans, 1, "listed again: nothing changed, nothing counted");

    s.execute("library.select", &json!({"ids": [2]})).unwrap();
    s.execute("photo.rate", &json!({"ids": [2], "rating": 5})).unwrap();
    assert_eq!(listed(&mut s, good)["count"], 3, "the edit is in the count");
    assert_eq!(s.album_counts.scans, 1, "followed from the photo it touched");

    s.execute("album.setRules", &json!({"id": good, "rules": {"rating": 5}})).unwrap();
    let a = listed(&mut s, good);
    assert_eq!((a["count"].as_u64(), a["countPending"].as_bool()), (Some(2), Some(false)), "{a}");
    assert_eq!(s.album_counts.scans, 2, "new rules ask every photo again");
    assert_eq!(a["count"].as_u64().unwrap(), s.catalog.album_count(AlbumId(good)) as u64);
}

/// Feature: albums.list answers from the counts a window offers
///
/// Scenario: Counts a window offers are listed with nothing counted here
///   Given a session with a smart album on rating and a smart album on "captured in the last hour"
///   When a window offers counts behind the catalog and `albums.list` runs
///   Then both albums show the offered counts with `countPending: true`
///   When the window offers current counts
///   Then both are not pending
///   When the window offers counts behind only the clock
///   Then only the album on the last hour is pending
///   And nothing was counted in the session for any offer
///   When `albums.list` runs again with no offer
///   Then the session counts its own, current counts
///   And an offer taken back before the command runs is not used
#[test]
fn counts_a_window_offers_are_listed_with_nothing_counted_here() {
    let mut s = library(&[5, 1, 1, 4]);
    s.clock = Box::new(|| "2026-09-30T12:00:00".to_string());
    let good = smart(&mut s, "Good", json!({"rating": 4}));
    let recent_rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}});
    let recent = smart(&mut s, "Recent", recent_rules);
    let offered = Arc::new(std::collections::HashMap::from([(AlbumId(good), 7), (AlbumId(recent), 8)]));
    let counts_and_flags = |s: &mut Session| -> Vec<(u64, bool)> {
        let list = s.execute("albums.list", &json!({})).unwrap();
        list.as_array().unwrap().iter().map(|a| (a["count"].as_u64().unwrap(), a["countPending"].as_bool().unwrap())).collect()
    };

    s.offer_album_counts(offered.clone(), CountsAge::Behind);
    assert_eq!(counts_and_flags(&mut s), [(7, true), (8, true)]);
    assert_eq!(s.album_counts.scans, 0, "nothing is counted for an offer");

    s.offer_album_counts(offered.clone(), CountsAge::Current);
    assert_eq!(counts_and_flags(&mut s), [(7, false), (8, false)]);
    assert_eq!(s.album_counts.scans, 0);

    // a count of an earlier minute is behind only for the album whose rules ask about the clock
    s.offer_album_counts(offered, CountsAge::ClockBehind);
    assert_eq!(counts_and_flags(&mut s), [(7, false), (8, true)]);
    assert_eq!(s.album_counts.scans, 0);

    // used once: the next answer is the session's own
    assert_eq!(counts_and_flags(&mut s), [(2, false), (4, false)]);
    assert_eq!(s.album_counts.scans, 1);

    // and an offer not used is taken back
    s.offer_album_counts(Arc::new(Default::default()), CountsAge::Behind);
    s.withdraw_album_counts();
    assert_eq!(counts_and_flags(&mut s), [(2, false), (4, false)]);
}

/// Feature: albums.list says when a count failed
///
/// Scenario: Failed recount, engine side
///   Given a window offers counts whose recount failed (`Session::offer_failed_album_counts`)
///   When the counts are behind the catalog, then every smart album has `countFailed: true` and `countPending: false`
///   When they are behind only the clock, then only the album whose rules ask about "the last N days" is failed
///   When they are current, then nothing is failed or pending.
#[test]
fn counts_whose_recount_failed_are_listed_as_failed_not_pending() {
    let mut s = library(&[5, 1, 1, 4]);
    s.clock = Box::new(|| "2026-09-30T12:00:00".to_string());
    let good = smart(&mut s, "Good", json!({"rating": 4}));
    let recent_rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}});
    let recent = smart(&mut s, "Recent", recent_rules);
    let offered = Arc::new(std::collections::HashMap::from([(AlbumId(good), 7), (AlbumId(recent), 8)]));
    let states = |s: &mut Session| -> Vec<(u64, bool, bool)> {
        let list = s.execute("albums.list", &json!({})).unwrap();
        let flag = |a: &Value, k: &str| a[k].as_bool().unwrap_or_else(|| panic!("no `{k}` in {a}"));
        list.as_array().unwrap().iter().map(|a| (a["count"].as_u64().unwrap(), flag(a, "countPending"), flag(a, "countFailed"))).collect()
    };

    s.offer_failed_album_counts(offered.clone(), CountsAge::Behind);
    assert_eq!(states(&mut s), [(7, false, true), (8, false, true)]);

    // failed for this minute: only the album whose rules ask about the clock is behind
    s.offer_failed_album_counts(offered.clone(), CountsAge::ClockBehind);
    assert_eq!(states(&mut s), [(7, false, false), (8, false, true)]);

    // counts that are current have nothing to fail
    s.offer_failed_album_counts(offered, CountsAge::Current);
    assert_eq!(states(&mut s), [(7, false, false), (8, false, false)]);
    assert_eq!(s.album_counts.scans, 0, "nothing is counted for an offer");
}

/// Feature: albums.list without a window counts once and keeps the counts
///
/// Scenario: Counts of albums asking about the last hour follow the session clock
///   Given a session with no window whose clock is 12:00 and a smart album on "captured in the last hour"
///   When `albums.list` runs twice in the same minute
///   Then the photo is in the album and every photo was counted once
///   When the session clock moves to 13:00 and `albums.list` runs
///   Then the photo is out of the album, after a second count of every photo
#[test]
fn counts_of_albums_asking_about_the_last_hour_follow_the_session_clock() {
    let mut s = library(&[1]);
    let now = Arc::new(Mutex::new("2026-09-30T12:00:00".to_string()));
    let clock = now.clone();
    s.clock = Box::new(move || clock.lock().unwrap().clone());
    let rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}});
    let recent = smart(&mut s, "Recent", rules);
    assert_eq!(listed(&mut s, recent)["count"], 1);
    assert_eq!(listed(&mut s, recent)["count"], 1);
    assert_eq!(s.album_counts.scans, 1, "the same minute");
    *now.lock().unwrap() = "2026-09-30T13:00:10".into();
    assert_eq!(listed(&mut s, recent)["count"], 0, "an hour later the photo is out of it");
    assert_eq!(s.album_counts.scans, 2);
    lightcraft_catalog::rules::set_now(None);
}

/// Feature: albums.list without a window counts once and keeps the counts
///
/// Scenario: Rules clock in the headless path
///   Given the thread's rules clock is set to one time and the session clock to another
///   When `albums.list` runs without a window and counts an "in the last hour" album
///   Then the album is counted back from the session clock
///   And the thread's rules clock is what it was before the call.
#[test]
fn listing_the_albums_leaves_the_rules_clock_as_it_was() {
    let mut s = library(&[1]);
    s.clock = Box::new(|| "2026-09-30T12:00:00".to_string());
    let rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}});
    let recent = smart(&mut s, "Recent", rules);
    lightcraft_catalog::rules::set_now(Some("2030-01-01T00:00:00".into()));
    assert_eq!(listed(&mut s, recent)["count"], 1, "counted back from the session clock");
    assert_eq!(lightcraft_catalog::rules::now(), "2030-01-01T00:00:00", "the rules clock is as it was");
    lightcraft_catalog::rules::set_now(None);
}
