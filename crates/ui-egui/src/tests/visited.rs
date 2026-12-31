//! Back and Forward through the albums, folders and views visited (issue #7302), by the top bar's arrows, the keys and
//! the commands.

use std::time::Duration;

use lightcraft_engine::LibrarySource;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 800.0], 1.0);
    h.step();
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    r["result"].clone()
}

fn press(h: &mut Headless, arrow: &str) {
    let r = h.request("ui.clickWidget", json!({"id": format!("icon:{arrow}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    (0..3).for_each(|_| h.step());
}

fn key(h: &mut Headless, arrow: &str) {
    let r = h.request("ui.key", json!({"key": arrow, "alt": arrow != "escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    (0..3).for_each(|_| h.step());
}

/// An album of the demo photos at `at`.
fn album(h: &mut Headless, name: &str, at: std::ops::Range<usize>) -> (LibrarySource, u64) {
    let ids: Vec<u64> = h.app.session.catalog.photos().map(|p| p.id.0).collect();
    run(h, "library.select", json!({"ids": ids[at]}));
    let id = run(h, "album.create", json!({"name": name, "addSelected": true}))["id"].as_u64().unwrap();
    (LibrarySource::Album(lightcraft_catalog::AlbumId(id)), id)
}

fn active(h: &Headless) -> u64 {
    h.app.session.active().unwrap().0
}

#[test]
fn back_and_forward_return_to_the_album_view_and_photo_left() {
    let mut h = demo();
    let ((trip, trip_id), (home, home_id)) = (album(&mut h, "Trip", 0..5), album(&mut h, "Home", 5..9));
    let grid = h.app.ui.grid();

    run(&mut h, "library.source", json!({"kind": "album", "id": trip_id}));
    let first = h.app.session.visible()[2].0;
    run(&mut h, "library.select", json!({"ids": [first]}));
    run(&mut h, "view.detail", json!({}));
    // stepping is no place of its own, and Escape goes back to the grid with the photo stepped to
    run(&mut h, "library.next", json!({}));
    let second = active(&h);
    assert_ne!(first, second);
    run(&mut h, "view.back", json!({}));
    assert_eq!((h.app.ui.view, active(&h)), (grid, second));
    run(&mut h, "library.source", json!({"kind": "album", "id": home_id}));
    run(&mut h, "view.people", json!({}));

    press(&mut h, "back");
    assert_eq!((h.app.session.source, h.app.ui.view), (home, grid));
    press(&mut h, "back");
    assert_eq!((h.app.session.source, h.app.ui.view, active(&h)), (trip, grid, second), "the album left before, on its photo");
    // the keys go the same way
    key(&mut h, "right");
    assert_eq!((h.app.session.source, h.app.ui.view), (home, grid));
    key(&mut h, "left");
    assert_eq!((h.app.session.source, active(&h)), (trip, second));
    // in a text field they move the caret
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    key(&mut h, "right");
    assert_eq!((h.app.session.source, h.app.ui.view), (trip, grid));
    key(&mut h, "escape");

    // going somewhere else from here drops what was ahead
    assert!(h.app.visited.can_go(true));
    run(&mut h, "library.source", json!({"kind": "picks"}));
    assert!(!h.app.visited.can_go(true));
    let r = h.request("engine.execute", json!({"command": "view.historyForward", "params": {}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

/// A script that shows several places without a frame between them can go back through each, and a deleted album is
/// passed over.
#[test]
fn back_passes_over_a_deleted_album() {
    let mut h = demo();
    let ((trip, trip_id), (_, gone_id)) = (album(&mut h, "Trip", 0..5), album(&mut h, "Gone", 5..9));
    let show = |id: u64| json!({"command": "library.source", "params": {"kind": "album", "id": id}});
    let replies = [trip_id, gone_id].map(|id| h.send("engine.execute", show(id)).unwrap());
    h.step();
    for reply in replies {
        let r = reply.try_recv().expect("answered within the one frame");
        assert_eq!(r["ok"], true, "{r}");
    }
    run(&mut h, "library.source", json!({"kind": "all"}));
    run(&mut h, "album.delete", json!({"id": gone_id}));
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.session.source, trip);
}

/// A view shown by `ui.set` counts as visited too when the script goes on to the next one before a frame is drawn.
#[test]
fn back_goes_through_views_set_within_one_frame() {
    let mut h = demo();
    let replies = ["map", "people"].map(|view| h.send("ui.set", json!({"view": view})).unwrap());
    h.step();
    for reply in replies {
        let r = reply.try_recv().expect("answered within the one frame");
        assert_eq!(r["ok"], true, "{r}");
    }
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Map);
}

/// Leaving an edited photo keeps a version of it. When that can't be written to disk, the place is reached all the same,
/// not taken for one that is gone, and the error is told.
#[test]
fn back_stops_at_the_album_reached_when_the_version_of_the_photo_left_is_not_saved() {
    let store = super::unsaved::Flaky::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "flaky".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 800.0], 1.0);
    h.step();
    let ((trip, trip_id), (home, home_id)) = (album(&mut h, "Trip", 0..5), album(&mut h, "Home", 5..9));
    // (All Photos, where it started, is behind Trip)
    run(&mut h, "library.source", json!({"kind": "album", "id": trip_id}));
    let selected = h.app.session.visible()[2].0;
    run(&mut h, "library.select", json!({"ids": [selected]}));
    run(&mut h, "library.source", json!({"kind": "album", "id": home_id}));
    run(&mut h, "develop.set", json!({"control": "light.exposure", "value": 1.0}));

    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = h.request("engine.execute", json!({"command": "view.historyBack", "params": {}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap().contains("not written to disk"), "{r}");
    assert_eq!((h.app.session.source, active(&h)), (trip, selected));
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    run(&mut h, "view.historyForward", json!({}));
    assert_eq!(h.app.session.source, home);
}

/// Only leaving a photo for the place it was opened from counts as going back: from view to view, each is a new place.
#[test]
fn a_view_shown_again_by_its_command_is_visited_again() {
    let mut h = demo();
    for view in ["view.photoGrid", "view.map", "view.people", "view.map"] {
        run(&mut h, view, json!({}));
    }
    press(&mut h, "back");
    assert_eq!(h.app.ui.view, ViewMode::People);
    press(&mut h, "back");
    assert_eq!(h.app.ui.view, ViewMode::Map);
}

#[test]
fn back_leaves_nothing_selected_where_nothing_was() {
    let mut h = demo();
    let ((trip, trip_id), (_, home_id)) = (album(&mut h, "Trip", 0..5), album(&mut h, "Home", 5..9));
    run(&mut h, "library.source", json!({"kind": "album", "id": trip_id}));
    run(&mut h, "library.select", json!({"ids": []}));
    run(&mut h, "library.source", json!({"kind": "album", "id": home_id}));
    assert!(h.app.session.active().is_some());
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!((h.app.session.source, h.app.session.active()), (trip, None));
}

/// The Map's location filter leaves out photos that the view before or after it shows.
#[test]
fn the_maps_location_filter_does_not_choose_what_other_views_select() {
    let mut h = demo();
    let all: Vec<u64> = h.app.session.visible().iter().map(|id| id.0).collect();
    let (pair, tagged) = (all[..2].to_vec(), all[2]);
    run(&mut h, "photo.removeGps", json!({"ids": pair}));
    run(&mut h, "photo.setGps", json!({"ids": [tagged], "lat": 48.9, "lon": 2.3}));
    let selected = |h: &Headless| {
        let mut ids: Vec<u64> = h.app.session.selection.ids.iter().map(|id| id.0).collect();
        ids.sort_unstable();
        ids
    };
    let mut sorted = pair.clone();
    sorted.sort_unstable();
    for (command, view) in [("view.survey", ViewMode::Survey), ("view.compare", ViewMode::Compare)] {
        run(&mut h, "view.photoGrid", json!({}));
        run(&mut h, "library.select", json!({"ids": pair}));
        run(&mut h, command, json!({}));
        assert_eq!((h.app.ui.view, selected(&h)), (view, sorted.clone()));
        run(&mut h, "view.map", json!({}));
        run(&mut h, "map.locationFilter", json!({"mode": "tagged"}));
        run(&mut h, "library.select", json!({"ids": [tagged]}));

        press(&mut h, "back");
        assert_eq!((h.app.ui.view, selected(&h)), (view, sorted.clone()));
        press(&mut h, "forward");
        assert_eq!((h.app.ui.view, selected(&h)), (ViewMode::Map, vec![tagged]));
        run(&mut h, "map.locationFilter", json!({"mode": "none"}));
    }
}

/// A script can make a photo the active one that isn't among those selected: the Map must not edit one it doesn't show.
#[test]
fn forward_to_the_map_does_not_keep_a_hidden_photo_active() {
    let mut h = demo();
    let all: Vec<u64> = h.app.session.visible().iter().map(|id| id.0).collect();
    let (untagged, first, second) = (all[0], all[1], all[2]);
    run(&mut h, "photo.removeGps", json!({"ids": [untagged]}));
    run(&mut h, "photo.setGps", json!({"ids": [first, second], "lat": 48.9, "lon": 2.3}));
    run(&mut h, "view.map", json!({}));
    run(&mut h, "map.locationFilter", json!({"mode": "tagged"}));
    run(&mut h, "library.select", json!({"ids": [first]}));
    press(&mut h, "back");
    run(&mut h, "library.select", json!({"ids": [second], "active": untagged}));
    press(&mut h, "forward");
    assert_eq!((h.app.ui.view, active(&h)), (ViewMode::Map, first));

    // the photo that was selected there isn't on show any more either
    press(&mut h, "back");
    run(&mut h, "photo.removeGps", json!({"ids": [first]}));
    run(&mut h, "photo.rate", json!({"ids": all, "rating": 1}));
    run(&mut h, "library.select", json!({"ids": [untagged]}));
    press(&mut h, "forward");
    assert_eq!(h.app.ui.view, ViewMode::Map);
    let chosen = active(&h);
    assert!(h.app.session.visible().iter().any(|id| id.0 == chosen), "{chosen} is not on the Map");
    let r = h.request("ui.key", json!({"key": "3"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let rated: Vec<u64> = h.app.session.catalog.photos().filter(|p| all.contains(&p.id.0) && p.rating == 3).map(|p| p.id.0).collect();
    assert_eq!(rated, [chosen]);
}

/// A filter set since Compare was left can hide its photos: the rating keys act on a photo on show, not on one beside it.
#[test]
fn back_to_compare_compares_the_active_photo_when_a_filter_hides_the_pair() {
    // (selected after the filter, of all photos: one it shows, that one and a hidden one, only a hidden one, or still the hidden pair)
    let selections: [&[usize]; 4] = [&[2], &[0, 2], &[0], &[]];
    let cases = [(1, ViewMode::Detail), (2, ViewMode::Compare)];
    for ((kept, view), selected) in cases.into_iter().flat_map(|case| selections.map(|selected| (case, selected))) {
        let mut h = demo();
        let all: Vec<u64> = h.app.session.visible().iter().map(|id| id.0).collect();
        let (pair, others) = (&all[..2], &all[2..2 + kept]);
        run(&mut h, "photo.setMeta", json!({"ids": others, "addKeywords": ["zzkept"]}));
        run(&mut h, "photo.rate", json!({"ids": all[..4], "rating": 1}));
        run(&mut h, "library.select", json!({"ids": pair}));
        run(&mut h, "view.compare", json!({}));
        run(&mut h, "view.map", json!({}));
        run(&mut h, "library.filter", json!({"keyword": "zzkept"}));
        // (another than the first on show, where there is one: that is the fallback)
        let expected = others[if selected.is_empty() { 0 } else { kept - 1 }];
        if !selected.is_empty() {
            let ids: Vec<u64> = selected.iter().map(|&at| all[at]).collect();
            run(&mut h, "library.select", json!({"ids": ids, "active": expected}));
        }

        press(&mut h, "back");
        assert_eq!((h.app.ui.view, active(&h)), (view, expected), "{selected:?}");
        if view == ViewMode::Compare {
            let (a, b) = h.app.ui.compare.unwrap();
            assert!(a != b && others.contains(&a) && others.contains(&b), "{a} and {b} of {others:?}");
        }
        let r = h.request("ui.key", json!({"key": "3"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let rated: Vec<u64> = h.app.session.catalog.photos().filter(|p| all[..4].contains(&p.id.0) && p.rating == 3).map(|p| p.id.0).collect();
        assert_eq!(rated, [expected]);
    }
}

/// The reference photo itself can be the one compared with it: coming back doesn't step to the next one.
#[test]
fn back_to_reference_keeps_the_reference_photo_active() {
    let mut h = demo();
    let photo = active(&h);
    run(&mut h, "view.reference", json!({}));
    run(&mut h, "library.select", json!({"ids": [photo]}));
    run(&mut h, "view.map", json!({}));
    press(&mut h, "back");
    assert_eq!((h.app.ui.view, h.app.ui.reference, active(&h)), (ViewMode::Reference, Some(photo), photo));
}

/// Back or Forward with nowhere to go leaves an edit in progress open, so that Cancel still takes it back.
#[test]
fn a_refused_step_leaves_a_drag_to_cancel() {
    let mut h = demo();
    let (_, gone) = album(&mut h, "Gone", 0..5);
    run(&mut h, "library.source", json!({"kind": "album", "id": gone}));
    h.app.visited = Default::default();
    h.step();
    run(&mut h, "library.source", json!({"kind": "all"}));
    run(&mut h, "album.delete", json!({"id": gone}));
    assert!(h.app.visited.can_go(false) && !h.app.visited.can_go(true));
    let photo = h.app.session.active().unwrap();
    let exposure = |h: &Headless| h.app.session.develop_of(photo).unwrap().light.exposure;
    let before = exposure(&h);
    // (nothing is ahead, and only the deleted album is behind)
    for command in ["view.historyForward", "view.historyBack"] {
        run(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
        run(&mut h, "develop.set", json!({"control": "light.exposure", "value": before + 1.0}));
        assert_ne!(exposure(&h), before);
        let r = h.request("engine.execute", json!({"command": command, "params": {}}), T);
        assert_eq!(r["ok"], false, "{command}: {r}");
        run(&mut h, "develop.cancelInteraction", json!({}));
        assert_eq!(exposure(&h), before, "{command}");
    }
}

/// A brush still held on a photo doesn't go on painting on the place gone to.
#[test]
fn back_puts_a_held_brush_down() {
    let mut h = demo();
    run(&mut h, "view.photoGrid", json!({}));
    run(&mut h, "view.detail", json!({}));
    let point = lightcraft_geom::Point::new(0.5, 0.5);
    h.app.gesture = Some(crate::panels::detail::Gesture::Brush { points: vec![point], pressure: vec![], live: None });
    crate::visited::go(&mut h.app, false).unwrap();
    assert!(h.app.gesture.is_none());
}

/// Two folders for the Local view, in a folder of their own.
fn local() -> (tempfile::TempDir, [String; 2]) {
    let base = tempfile::tempdir().unwrap();
    let folder = |n: &str| {
        std::fs::create_dir_all(base.path().join(n).join("sub")).unwrap();
        lightcraft_engine::import::browse_spelling(&base.path().join(n)).unwrap().to_string_lossy().into_owned()
    };
    let folders = [folder("near"), folder("far")];
    (base, folders)
}

fn browse(h: &mut Headless, path: &str) {
    run(h, "library.browse", json!({"path": path}));
    settle(h);
}

fn settle(h: &mut Headless) {
    assert!(h.step_until(T, |h| h.app.scan.is_none() && h.app.import.is_none()), "the folder was read");
    h.step();
}

fn shown(h: &Headless) -> Option<String> {
    h.app.session.browse.as_ref().filter(|_| h.app.session.source == LibrarySource::Folder).map(|b| b.path.clone())
}

/// Only its reader finds out that a Local folder is deleted, after the step: it is passed over then, without an error,
/// in each view it was visited in. A brush taken up meanwhile is put down.
#[test]
fn back_passes_over_a_deleted_local_folder() {
    let mut h = demo();
    let (_base, [near, far]) = local();
    browse(&mut h, &near);
    browse(&mut h, &far);
    run(&mut h, "view.photoGrid", json!({}));
    run(&mut h, "library.source", json!({"kind": "picks"}));
    h.app.ui.toast = None;
    std::fs::remove_dir_all(&far).unwrap();

    crate::import::HELD_RESOLVES.lock().unwrap().push(far.clone());
    press(&mut h, "back");
    assert_eq!(shown(&h).as_ref(), Some(&far));
    let point = lightcraft_geom::Point::new(0.5, 0.5);
    h.app.gesture = Some(crate::panels::detail::Gesture::Brush { points: vec![point], pressure: vec![], live: None });
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != far);
    settle(&mut h);
    assert_eq!(shown(&h).as_ref(), Some(&near));
    assert!(h.app.gesture.is_none());
    press(&mut h, "forward");
    settle(&mut h);
    assert_eq!(h.app.session.source, LibrarySource::Picks, "the deleted folder isn't on the way forward either");
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
}

/// With nothing before the deleted folder, the place left is on show again.
#[test]
fn back_to_only_a_deleted_local_folder_stays_where_it_was() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    browse(&mut h, &near);
    h.app.visited = Default::default();
    run(&mut h, "library.source", json!({"kind": "picks"}));
    std::fs::remove_dir_all(&near).unwrap();
    press(&mut h, "back");
    settle(&mut h);
    assert_eq!(h.app.session.source, LibrarySource::Picks);
    assert!(!h.app.visited.can_go(false) && !h.app.visited.can_go(true));
}

/// A folder left before its reader resolved it is asked for again as it was then: its spelling may name another one.
#[test]
fn back_asks_for_a_folder_that_was_not_resolved_the_same_way_again() {
    let mut h = demo();
    let (_base, [near, far]) = local();
    let given = std::path::Path::new(&near).join("sub").join("..").to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    browse(&mut h, &far);
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(shown(&h).as_ref(), Some(&near), "as spelled meanwhile");
    assert_eq!(h.app.scan.as_ref().and_then(|scan| scan.unresolved()), Some(given.as_str()));
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
}

/// The reader can find another folder than the spelling says (`link/..` on Unix). Only the visit it reads for takes
/// that name, not an earlier one to the folder spelled so.
#[test]
fn a_folder_found_under_another_name_leaves_earlier_visits_alone() {
    let mut h = demo();
    let (_base, [near, far]) = local();
    browse(&mut h, &near);
    run(&mut h, "library.source", json!({"kind": "picks"}));
    let given = std::path::Path::new(&near).join("sub").join("..").to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    assert_eq!(shown(&h).as_ref(), Some(&near), "as spelled meanwhile");
    // (as `poll_scan` does when the folder is resolved)
    h.app.scan.as_mut().unwrap().resolved = None;
    h.app.visited.found(&far);
    h.app.session.browse.as_mut().unwrap().path = far.clone();
    h.step();

    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.session.source, LibrarySource::Picks);
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(shown(&h).as_ref(), Some(&near));
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
}

/// Another path of the same spelling replaces a folder that wasn't resolved yet: its visit is of the path asked for last.
#[test]
fn a_folder_asked_for_by_another_path_is_another_visit() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    let through = |sub: &str| std::path::Path::new(&near).join(sub).join("..").to_string_lossy().into_owned();
    let (first, second) = (through("sub"), through("other"));
    std::fs::create_dir_all(std::path::Path::new(&near).join("other")).unwrap();
    crate::import::HELD_RESOLVES.lock().unwrap().push(first.clone());
    run(&mut h, "library.browse", json!({"path": first}));
    browse(&mut h, &second);
    run(&mut h, "library.source", json!({"kind": "picks"}));
    let asked = |h: &Headless| h.app.scan.as_ref().and_then(|scan| scan.unresolved()).map(str::to_owned);
    // (held as well, or it may be found before it is looked at here)
    crate::import::HELD_RESOLVES.lock().unwrap().push(near.clone());

    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(asked(&h).as_ref(), Some(&near), "the second one was found");
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(asked(&h).as_ref(), Some(&first), "the first one wasn't");
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != first && *p != near);
    settle(&mut h);
}

/// Back to a folder doesn't take over the reader of another one that is only spelled like it until it is resolved.
#[test]
fn back_reads_the_folder_left_when_another_spelled_like_it_is_still_being_resolved() {
    let mut h = demo();
    let (_base, [near, far]) = local();
    browse(&mut h, &near);
    let given = std::path::Path::new(&near).join("sub").join("..").to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    // (its reader is about to find `far`, as when `sub` is a link into it)
    let (found, resolved) = std::sync::mpsc::channel();
    h.app.scan.as_mut().unwrap().resolved = Some((given.clone(), resolved));

    run(&mut h, "view.historyBack", json!({}));
    // (nobody listens any more when Back reads the folder itself)
    let _ = found.send(far);
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
    assert_eq!(shown(&h).as_ref(), Some(&near));
}

/// A folder that isn't there under the path it was asked for by doesn't take an earlier visit to the folder of that
/// spelling with it.
#[test]
fn a_folder_that_is_gone_leaves_the_one_spelled_like_it() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    let given = std::path::Path::new(&near).join("sub").join("..").to_string_lossy().into_owned();
    browse(&mut h, &near);
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    run(&mut h, "library.source", json!({"kind": "picks"}));
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.scan.as_ref().and_then(|scan| scan.unresolved()), Some(given.as_str()));
    // (as its reader says when `sub` is a link to a folder deleted since)
    let reader = crate::import::scan_by_hand(&mut h.app, true);
    reader.send(crate::import::ScanEnd::Gone { probes: Default::default() }).unwrap();
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
    assert_eq!(shown(&h).as_ref(), Some(&near));
    // (the visit that failed is spelled the same: it was left, not shown)
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(shown(&h), None, "the place before the earlier visit");
}

/// A folder that couldn't be read is asked for by its own path again, also from a visit to another view of it.
#[test]
fn a_folder_that_was_not_read_is_asked_for_again_from_another_view() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    let given = std::path::Path::new(&near).join("sub").join("..").to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    let reader = crate::import::scan_by_hand(&mut h.app, true);
    reader.send(crate::import::ScanEnd::Stopped { probes: Default::default(), failed: true }).unwrap();
    settle(&mut h);
    run(&mut h, "view.map", json!({}));
    run(&mut h, "library.source", json!({"kind": "picks"}));
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.scan.as_ref().and_then(|scan| scan.unresolved()), Some(given.as_str()));
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
}

/// A folder that can't be looked at may still be there: it stays on show, with the error.
#[test]
fn back_to_a_folder_that_cannot_be_reached_says_so() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    // (no disk takes a name this long, which is another error than a missing folder's)
    let refused = std::path::Path::new(&near).join("x".repeat(300)).to_string_lossy().into_owned();
    browse(&mut h, &near);
    browse(&mut h, &refused);
    run(&mut h, "library.source", json!({"kind": "picks"}));
    h.app.ui.toast = None;
    press(&mut h, "back");
    settle(&mut h);
    assert_eq!(shown(&h).as_ref(), Some(&refused));
    assert!(h.app.ui.toast.is_some());
    press(&mut h, "back");
    settle(&mut h);
    assert_eq!(shown(&h).as_ref(), Some(&near));
}

/// While its folder is still being resolved, going back from Detail to the grid stays with the photo stepped to.
#[test]
fn back_within_a_folder_being_resolved_keeps_the_photo_stepped_to() {
    let mut h = demo();
    let (_base, [near, _]) = local();
    let folder = std::path::Path::new(&near);
    for (name, blue) in [("one.jpg", 90), ("two.jpg", 200)] {
        let image = lightcraft_raster::Rgba8::from_fn(16, 16, |x, y| [x as u8 * 9, y as u8 * 9, blue, 255]);
        std::fs::write(folder.join(name), lightcraft_engine::export::encode_image(&image, &Default::default()).unwrap()).unwrap();
    }
    run(&mut h, "view.photoGrid", json!({}));
    browse(&mut h, &near);
    let given = folder.join("sub").join("..").to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    run(&mut h, "library.browse", json!({"path": given}));
    let photos: Vec<u64> = h.app.session.visible().iter().map(|id| id.0).collect();
    run(&mut h, "library.select", json!({"ids": [photos[0]]}));
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "library.select", json!({"ids": [photos[1]]}));

    run(&mut h, "view.historyBack", json!({}));
    assert!(h.app.ui.view.is_grid());
    assert_eq!(active(&h), photos[1]);
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    settle(&mut h);
}
