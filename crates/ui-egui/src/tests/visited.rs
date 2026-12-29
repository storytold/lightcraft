//! Back and Forward through the albums, folders and views visited (issue #7302), by the top bar's arrows, the keys and
//! the commands.

use std::time::Duration;

use lightcraft_engine::LibrarySource;
use serde_json::{Value, json};

use crate::headless::Headless;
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
    for id in [trip_id, gone_id] {
        let r = h.request("engine.execute", json!({"command": "library.source", "params": {"kind": "album", "id": id}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    run(&mut h, "library.source", json!({"kind": "all"}));
    run(&mut h, "album.delete", json!({"id": gone_id}));
    run(&mut h, "view.historyBack", json!({}));
    assert_eq!(h.app.session.source, trip);
}
