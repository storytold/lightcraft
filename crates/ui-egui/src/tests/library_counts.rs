//! The sidebar's counts of the whole library (folders, dates, keywords, All Photos) while an import or a
//! Synchronize Folder lands batch after batch in a large library.
//!
//! Scenarios, in the words of someone importing 20,000 photos into a library of 180,000:
//!
//! * Each batch shows up in the sidebar's counts on the frame it lands, without the window
//!   counting every photo of the library again.
//! * A change too large to follow photo by photo (a library opened, thousands of photos at once)
//!   is counted off the UI thread; the counts shown stay until the new ones are made.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lightcraft_catalog::library_tally::{LibraryTally, MAX_FOLLOWED};
use lightcraft_catalog::{Catalog, FolderNode, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(30);

fn photo(id: PhotoId, folder: &str, name: &str) -> Photo {
    Photo::new(id, Source::File { path: format!("/lightcraft-counts/{folder}/{name}") }, name, "JPEG", 60, 40, "2026-10-16T08:00:00")
}

/// The app on a library of `n` photos in two folders, its sidebar open and every count made. Whole counts are made off
/// the UI thread whatever the library's size (the app does so past a few thousand photos).
fn app(n: usize) -> Headless {
    let mut s = lightcraft_engine::Session::new();
    let ops: Vec<Op> = (0..n)
        .map(|i| {
            let name = format!("IMG_{i:05}.jpg");
            Op::AddPhoto { photo: Box::new(photo(s.catalog.alloc_photo_id(), if i % 2 == 0 { "Entities/Z" } else { "LG/007" }, &name)) }
        })
        .collect();
    s.catalog.apply(Op::Batch { ops }).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.caches.library.count_in_background_past(0);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(T));
    h
}

fn find(nodes: &[FolderNode], name: &str) -> Option<usize> {
    nodes.iter().find_map(|n| if n.name == name { Some(n.count) } else { find(&n.children, name) })
}

/// The photos the sidebar shows in folder `name`.
fn folder_count(h: &mut Headless, name: &str) -> Option<usize> {
    let library = h.app.session.library_generation();
    find(&h.app.caches.folder_tree(&h.app.session.catalog, library), name)
}

/// `k` photos added to `folder` as one step, the way an import's batch lands.
fn batch(h: &mut Headless, k: usize, folder: &str) {
    let ops: Vec<Op> = (0..k)
        .map(|_| {
            let id = h.app.session.catalog.alloc_photo_id();
            Op::AddPhoto { photo: Box::new(photo(id, folder, &format!("NEW_{}.jpg", id.0))) }
        })
        .collect();
    h.app.session.execute_fn("folder.synchronize", |s| s.commit("Import", Op::Batch { ops }).map(|()| Value::Null)).unwrap();
}

#[test]
fn a_batch_imported_into_a_large_library_is_counted_photo_by_photo_on_the_frame_it_lands() {
    let mut h = app(400);
    let made = h.app.caches.library.whole_counts();
    assert_eq!(folder_count(&mut h, "Z"), Some(200));
    batch(&mut h, 16, "Entities/Z");
    h.step();
    assert_eq!(folder_count(&mut h, "Z"), Some(216), "the batch is in the sidebar at once");
    let library = h.app.session.library_generation();
    assert_eq!(h.app.caches.counts(&h.app.session.catalog, library).map(|c| c.total), Some(416));
    assert_eq!(h.app.caches.library.whole_counts(), made, "no count of every photo, here or in the background");
    assert!(!h.app.caches.library.busy());
}

#[test]
fn a_change_too_large_to_follow_is_counted_off_the_ui_thread_and_the_counts_shown_stay_meanwhile() {
    let mut h = app(400);
    // the count of every photo waits until the test lets it go
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let counted_on = Arc::new(Mutex::new(Vec::new()));
    let (g, on) = (gate.clone(), counted_on.clone());
    h.app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        on.lock().unwrap_or_else(PoisonError::into_inner).push(std::thread::current().id());
        LibraryTally::of(cat)
    }));
    batch(&mut h, MAX_FOLLOWED + 1, "Entities/Z");
    for _ in 0..5 {
        h.step();
        assert_eq!(folder_count(&mut h, "Z"), Some(200), "the counts shown before stay while the new ones are made");
        assert!(h.app.caches.library.busy(), "counted in the background");
    }
    drop(held);
    assert!(h.settle(T));
    assert_eq!(folder_count(&mut h, "Z"), Some(200 + MAX_FOLLOWED + 1));
    let on = counted_on.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(on.len(), 1, "counted once");
    assert!(on.iter().all(|t| *t != std::thread::current().id()), "never on the UI thread");
}

#[test]
fn a_rating_given_to_thousands_of_photos_is_not_a_count_of_the_library() {
    let mut h = app(MAX_FOLLOWED + 100);
    let made = h.app.caches.library.whole_counts();
    let ids: Vec<u64> = h.app.session.catalog.photos().map(|p| p.id.0).collect();
    h.app.session.execute("library.select", &json!({"ids": ids})).unwrap();
    h.app.session.execute("photo.rate", &json!({"rating": 3})).unwrap();
    h.step();
    assert_eq!(h.app.caches.library.whole_counts(), made, "a rating changes no count the sidebar shows");
    assert!(!h.app.caches.library.busy());
}

#[test]
fn another_library_opened_while_one_is_counted_never_shows_its_counts() {
    let library = |n: usize| {
        let mut c = Catalog::new();
        let ops: Vec<Op> = (0..n).map(|i| Op::AddPhoto { photo: Box::new(photo(c.alloc_photo_id(), "A", &format!("IMG_{i}.jpg"))) }).collect();
        c.apply(Op::Batch { ops }).unwrap();
        c
    };
    let (first, second) = (library(30), library(7));
    let mut work = crate::library_work::LibraryWork::default();
    work.count_in_background_past(0);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    work.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    assert!(work.current(&first, 1).is_none(), "nothing before the first count");
    assert!(work.busy());
    // the second library opens while the first one's count runs
    assert!(work.current(&second, 2).is_none());
    drop(held);
    let t0 = std::time::Instant::now();
    let total = loop {
        if let Some(t) = work.current(&second, 2) {
            break t.counts().total;
        }
        assert!(t0.elapsed() < T, "the second library is counted");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(total, 7, "the second library's count, never the first's");
}

#[test]
fn a_folder_tree_made_while_the_counts_lag_is_not_a_fresh_one() {
    let mut h = app(400);
    let library = h.app.session.library_generation();
    assert_eq!(folder_count(&mut h, "Z"), Some(200));
    assert!(h.app.caches.folder_tree_if_fresh(&h.app.session.catalog, library).is_some(), "counted and built: fresh");
    // the count of every photo waits until the test lets it go
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    h.app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    batch(&mut h, MAX_FOLLOWED + 1, "Entities/New");
    for _ in 0..5 {
        h.step();
        assert!(h.app.caches.library.busy(), "counted in the background");
        assert!(
            h.app.caches.folder_tree_if_fresh(&h.app.session.catalog, library).is_none(),
            "the tree shown is the one from before the batch: it is not the library's folders now"
        );
    }
    drop(held);
    assert!(h.settle(T));
    assert_eq!(folder_count(&mut h, "New"), Some(MAX_FOLLOWED + 1));
    assert!(h.app.caches.folder_tree_if_fresh(&h.app.session.catalog, library).is_some(), "counted again: fresh");
}

/// While the library is counted again after a batch too large to follow, the tree shown is the one from before it: a
/// photo of a folder the batch made has no row there yet, so Show in Folders is not offered until the count is done.
#[test]
fn show_in_folders_is_not_offered_for_a_folder_the_lagging_tally_does_not_have_yet() {
    let mut h = app(400);
    assert_eq!(folder_count(&mut h, "Z"), Some(200));
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    h.app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    batch(&mut h, MAX_FOLLOWED + 1, "Entities/New");
    let new = h.app.session.catalog.photos().find(|p| matches!(&p.source, Source::File { path } if path.contains("/New/"))).unwrap().id;
    h.app.run("library.select", json!({"ids": [new.0]})).unwrap();
    for _ in 0..5 {
        h.step();
        assert!(h.app.caches.library.busy(), "counted in the background");
        assert!(!crate::menus::show_in_folders_enabled(&h.app, Some(new)), "its folder is not in the tree shown yet");
    }
    drop(held);
    assert!(h.settle(T));
    assert_eq!(folder_count(&mut h, "New"), Some(MAX_FOLLOWED + 1));
    assert!(crate::menus::show_in_folders_enabled(&h.app, Some(new)), "counted: the folder has its row");
}

/// Nothing follows the catalog while the sidebar is not drawn, so the tally trails every edit: that is no reason to
/// refuse Show in Folders, which turns the sidebar on and counts for itself.
#[test]
fn show_in_folders_is_offered_while_the_sidebar_is_hidden_and_the_tally_trails() {
    let mut h = app(40);
    let r = h.request("ui.set", json!({"leftPanel": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let id = h.app.session.catalog.photos().next().unwrap().id;
    h.app.run("library.select", json!({"ids": [id.0]})).unwrap();
    h.step();
    h.app.run("photo.rate", json!({"rating": 3})).unwrap();
    h.step();
    assert!(!h.app.caches.library.is_current(&h.app.session.catalog, h.app.session.library_generation()), "the tally trails");
    assert!(crate::menus::show_in_folders_enabled(&h.app, Some(id)));
    h.app.run("app.showInFolders", json!({"id": id.0})).unwrap();
}

/// The tree kept while the counts lag (the sidebar drew it from the old tally) is not the tree of the counts that
/// come after: when another reader of the counts (the Keywords section, By Date) takes the finished count while the
/// Folders section is hidden, the old tree is not offered as the new counts' tree, so Show in Folders is not refused.
#[test]
fn the_tree_kept_while_the_counts_lagged_is_not_taken_for_the_one_of_the_new_counts() {
    let mut h = app(400);
    assert_eq!(folder_count(&mut h, "Z"), Some(200));
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    h.app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    batch(&mut h, MAX_FOLLOWED + 1, "Entities/New");
    let new = h.app.session.catalog.photos().find(|p| matches!(&p.source, Source::File { path } if path.contains("/New/"))).unwrap().id;
    // the sidebar draws the folders from the old tally: that tree is kept, its revision moved on to the batch's
    h.step();
    assert!(h.app.caches.library.busy(), "counted in the background");
    let r = h.request("ui.set", json!({"leftPanel": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    drop(held);
    let start = std::time::Instant::now();
    while h.app.caches.library.busy() {
        assert!(start.elapsed() < T, "the count did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    // something else takes the finished count; nothing asks for the folders
    let library = h.app.session.library_generation();
    h.app.caches.keyword_tree(&h.app.session.catalog, library);
    assert!(h.app.caches.library.is_current(&h.app.session.catalog, library), "the counts are the library's now");
    assert!(crate::menus::show_in_folders_enabled(&h.app, Some(new)), "the old tree is not taken for the new counts' tree");
}

/// A count that finished while the sidebar was hidden is taken by the command's own look at the folders: the entry
/// must not stay off waiting for a sidebar nobody opens.
#[test]
fn show_in_folders_is_offered_once_a_count_is_done_though_the_sidebar_was_hidden_meanwhile() {
    let mut h = app(400);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    h.app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    batch(&mut h, MAX_FOLLOWED + 1, "Entities/New");
    let new = h.app.session.catalog.photos().find(|p| matches!(&p.source, Source::File { path } if path.contains("/New/"))).unwrap().id;
    h.app.run("library.select", json!({"ids": [new.0]})).unwrap();
    h.step();
    assert!(h.app.caches.library.busy(), "counted in the background");
    assert!(!crate::menus::show_in_folders_enabled(&h.app, Some(new)));
    let r = h.request("ui.set", json!({"leftPanel": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    drop(held);
    let start = std::time::Instant::now();
    while h.app.caches.library.busy() {
        assert!(start.elapsed() < T, "the count did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(crate::menus::show_in_folders_enabled(&h.app, Some(new)), "the count is done: nothing lags");
    h.app.run("app.showInFolders", json!({"id": new.0})).unwrap();
}

/// The app on a library of `n` photos whose first count of every photo waits until the returned flag is set, stepped
/// until that count is under way.
fn app_counting_first_time(n: usize) -> (Headless, Arc<std::sync::atomic::AtomicBool>) {
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = open.clone();
    let mut s = lightcraft_engine::Session::new();
    let ops: Vec<Op> =
        (0..n).map(|i| Op::AddPhoto { photo: Box::new(photo(s.catalog.alloc_photo_id(), "Entities/Z", &format!("IMG_{i:05}.jpg"))) }).collect();
    s.catalog.apply(Op::Batch { ops }).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.caches.library.count_in_background_past(0);
    app.caches.library.count_with(Arc::new(move |cat: &Catalog| {
        while !wait.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        LibraryTally::of(cat)
    }));
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), Duration::from_millis(300));
    h.step();
    assert!(h.app.caches.library.busy(), "the first count is under way");
    (h, open)
}

/// A library just opened has no tally until its first count is made: Show in Folders has no tree to look in meanwhile,
/// so it is not offered (the command would find the folders empty and refuse).
#[test]
fn show_in_folders_is_not_offered_while_the_first_count_of_a_large_library_runs() {
    let (mut h, open) = app_counting_first_time(400);
    let id = h.app.session.catalog.photos().next().unwrap().id;
    h.app.run("library.select", json!({"ids": [id.0]})).unwrap();
    h.step();
    assert!(!crate::menus::show_in_folders_enabled(&h.app, Some(id)), "no folders are known yet");
    open.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.settle(T));
    assert!(crate::menus::show_in_folders_enabled(&h.app, Some(id)), "counted: the folder has its row");
}

/// While a large library's first count runs, All Photos, Picks and Recently Deleted show that their numbers are
/// still coming, not 0 as if the library were empty; the numbers come once the count is done.
#[test]
fn the_library_rows_say_their_counts_are_coming_while_the_first_count_runs() {
    let (mut h, open) = app_counting_first_time(400);
    h.step();
    let shown = h.painted_text();
    assert!(shown.iter().any(|s| s == "…"), "the count's column says a number is coming: {shown:?}");
    assert!(!shown.iter().any(|s| s == "0"), "no row shows 0 as if it were final: {shown:?}");
    open.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.settle(T));
    let shown = h.painted_text();
    assert!(shown.iter().any(|s| s == "400"), "All Photos shows its count once it is made: {shown:?}");
    assert!(!shown.iter().any(|s| s == "…"), "{shown:?}");
}

/// The count of every photo of a large library is a task like any other: the activity stack lists it while it runs.
#[test]
fn the_count_of_a_large_library_shows_in_the_activity_stack_while_it_runs() {
    let (mut h, open) = app_counting_first_time(400);
    let rows = h.app.session.activity.list();
    assert!(rows.iter().any(|r| r.kind == "cache" && r.label == "Counting library" && !r.cancellable), "{rows:?}");
    open.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.settle(T));
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the row goes with the count");
}

/// A library opened while the previous one is still counted has no tally, and its own count waits for the first to end:
/// it lags all that time, so Show in Folders is not offered for it.
#[test]
fn a_library_opened_while_another_is_counted_lags_until_it_has_its_own_tally() {
    let library = |n: usize| {
        let mut c = Catalog::new();
        let ops: Vec<Op> = (0..n).map(|i| Op::AddPhoto { photo: Box::new(photo(c.alloc_photo_id(), "A", &format!("IMG_{i}.jpg"))) }).collect();
        c.apply(Op::Batch { ops }).unwrap();
        c
    };
    let (first, second) = (library(30), library(7));
    let mut work = crate::library_work::LibraryWork::default();
    work.count_in_background_past(0);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let g = gate.clone();
    work.count_with(Arc::new(move |cat: &Catalog| {
        drop(g.lock().unwrap_or_else(PoisonError::into_inner));
        LibraryTally::of(cat)
    }));
    assert!(work.current(&first, 1).is_none());
    assert!(work.lags(1), "the first count runs");
    assert!(work.current(&second, 2).is_none());
    assert!(work.lags(2), "the second library has no tally while the first one is counted");
    drop(held);
    let t0 = std::time::Instant::now();
    while work.current(&second, 2).is_none() {
        assert!(t0.elapsed() < T, "the second library is counted");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!work.lags(2), "counted");
}

/// The command itself says why when it is run anyway (a shortcut, the control channel, a hidden sidebar that has
/// not started the first count): the folders are being counted, not that the folder is missing.
#[test]
fn show_in_folders_says_the_folders_are_being_counted_while_the_first_count_runs() {
    let (mut h, open) = app_counting_first_time(400);
    let id = h.app.session.catalog.photos().next().unwrap().id;
    let err = h.app.run("app.showInFolders", json!({"id": id.0})).unwrap_err();
    assert!(err.contains("still being counted"), "{err}");
    open.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.settle(T));
    h.app.run("app.showInFolders", json!({"id": id.0})).unwrap();
}
