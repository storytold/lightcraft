use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn ask(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    h.step();
    h.step();
    h.settle(T);
}

fn click(h: &mut Headless, id: &str) {
    ask(h, "ui.clickWidget", json!({"id": id}));
}

/// Photo 1 has Ann Lee, 2 Ann Lee and Bob, 3 Bob (five stars), 4 Cid and 5 nobody.
fn app(width: f32) -> Headless {
    let mut s = lightcraft_engine::Session::new();
    for (id, names) in [(1, vec!["Ann Lee"]), (2, vec!["Ann Lee", "Bob"]), (3, vec!["Bob"]), (4, vec!["Cid"]), (5, vec![])] {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 64, 64, "2026-11-19T00:00:00");
        p.rating = if id == 3 { 5 } else { 0 };
        for (i, name) in names.into_iter().enumerate() {
            let x0 = 0.1 + 0.4 * i as f64;
            p.meta.regions.push(lightcraft_meta::Region {
                rect: lightcraft_meta::Rect { x0, y0: 0.2, x1: x0 + 0.2, y1: 0.5 },
                kind: lightcraft_meta::RegionKind::Face,
                name: Some(name.into()),
                description: None,
            });
        }
        s.commit("setup", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    app.ui.filter_bar = true;
    let mut h = Headless::new(app, [width, 900.0], 1.0);
    h.settle(T);
    h
}

fn shown(h: &mut Headless) -> Vec<u64> {
    let mut ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|id| id.0).collect();
    ids.sort_unstable();
    ids
}

fn offered(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("filter:person:")).map(str::to_string).collect()
}

#[test]
fn the_picker_stays_open_to_tick_several_people_and_asks_for_any_or_all_of_them() {
    let mut h = app(1900.0);
    click(&mut h, "dropdown:filter-people");
    assert_eq!(offered(&h), ["Ann Lee", "Bob", "Cid"]);
    click(&mut h, "filter:person:Ann Lee");
    click(&mut h, "filter:person:Bob");
    assert_eq!(shown(&mut h), [1, 2, 3]);
    assert_eq!(offered(&h).len(), 3, "choosing someone does not take the others off the list");
    click(&mut h, "filter:people-all");
    assert_eq!(shown(&mut h), [2]);
    click(&mut h, "filter:people-any");
    click(&mut h, "filter:person:Ann Lee");
    assert_eq!(shown(&mut h), [2, 3]);
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(offered(&h), Vec::<String>::new());
    assert_eq!(shown(&mut h), [2, 3], "Escape closes the list and keeps the filter");
    click(&mut h, "button:filterClear");
    assert_eq!(shown(&mut h).len(), 5);
}

#[test]
fn the_list_is_searched_by_typing_and_follows_the_other_filters() {
    let mut h = app(1900.0);
    click(&mut h, "dropdown:filter-people");
    ask(&mut h, "ui.text", json!({"text": "lee"}));
    assert_eq!(offered(&h), ["Ann Lee"], "the search has the keyboard when the list opens");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    ask(&mut h, "engine.execute", json!({"command": "library.filter", "params": {"rating": 5}}));
    click(&mut h, "dropdown:filter-people");
    assert_eq!(offered(&h), ["Bob"]);
    let text = h.view.painted_text().join(" ");
    assert!(text.contains("Bob (1)"), "one of Bob's two photos has five stars: {text}");
}

#[test]
fn the_list_has_only_the_people_of_the_album_shown() {
    let mut h = app(1900.0);
    let album = h.app.session.execute("album.create", &json!({"name": "Two", "addSelected": false})).unwrap()["id"].clone();
    h.app.session.execute("album.addPhotos", &json!({"id": album, "ids": [1, 4]})).unwrap();
    ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "album", "id": album}}));
    click(&mut h, "dropdown:filter-people");
    assert_eq!(offered(&h), ["Ann Lee", "Cid"], "Bob is in no photo of the album");
    let text = h.view.painted_text().join(" ");
    assert!(text.contains("Ann Lee (1)"), "one of Ann Lee's two photos is in the album: {text}");
    ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "all"}}));
    assert_eq!(offered(&h), ["Ann Lee", "Bob", "Cid"]);
}

fn photo_of(id: u64, name: &str, path: &str) -> Photo {
    let mut p = Photo::new(PhotoId(id), Source::File { path: path.into() }, path, "JPEG", 64, 64, "2026-11-19T00:00:00");
    p.meta.regions.push(lightcraft_meta::Region {
        rect: lightcraft_meta::Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.5 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some(name.into()),
        description: None,
    });
    p
}

fn counted(caches: &mut crate::Caches, s: &lightcraft_engine::Session) -> Vec<(String, usize)> {
    caches.people_in_view(s).iter().map(|p| (p.name.clone(), p.count)).collect()
}

#[test]
fn missing_photos_offers_the_people_of_the_missing_photos_and_follows_their_files() {
    let mut s = lightcraft_engine::Session::new();
    s.media.availability.set_probe(Arc::new(|path: &str| !path.starts_with("gone")));
    for (id, name, path) in [(1, "Ann", "gone1.jpg"), (2, "Ann", "here2.jpg"), (3, "Bob", "here3.jpg")] {
        s.commit("setup", Op::AddPhoto { photo: Box::new(photo_of(id, name, path)) }).unwrap();
    }
    s.execute("library.source", &json!({"kind": "missing"})).unwrap();
    let mut caches = crate::Caches::default();
    assert_eq!(counted(&mut caches, &s), [("Ann".to_string(), 1)]);
    s.media.availability.set_probe(Arc::new(|_: &str| true));
    assert!(counted(&mut caches, &s).is_empty(), "the file is back");
}

#[test]
fn the_people_of_a_smart_album_of_the_last_days_follow_the_clock() {
    let mut s = lightcraft_engine::Session::new();
    let now = Arc::new(Mutex::new("2026-11-20T12:00:00".to_string()));
    let clock = now.clone();
    s.clock = Box::new(move || clock.lock().unwrap().clone());
    let mut p = photo_of(1, "Ann", "a.jpg");
    p.captured = Some("2026-11-19T12:00:00".into());
    s.commit("setup", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 7}]}});
    let id = s.execute("album.createSmart", &json!({"name": "Recent", "rules": rules})).unwrap()["id"].clone();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    let mut caches = crate::Caches::default();
    assert_eq!(counted(&mut caches, &s), [("Ann".to_string(), 1)]);
    *now.lock().unwrap() = "2026-12-20T12:00:00".into();
    assert!(counted(&mut caches, &s).is_empty());
}

#[test]
fn saving_a_smart_album_in_the_rule_editor_keeps_its_people() {
    let mut h = app(1900.0);
    for (rules, count) in [
        (json!({"people": ["Ann Lee", "Cid"]}), 3),
        (json!({"people": ["Ann Lee", "Bob"], "peopleAll": true}), 1),
        (json!({"person": "Bob", "ruleSet": {"match": "none", "rules": [{"field": "rating", "op": "is", "value": 5}]}}), 1),
    ] {
        let id = h.app.run("album.createSmart", json!({"name": "People", "rules": rules})).unwrap()["id"].clone();
        h.app.run("dialog.smartAlbum", json!({"id": id})).unwrap();
        let dialog = h.app.ui.dialog.take().unwrap();
        crate::dialogs::confirm_dialog(&mut h.app, &dialog).unwrap();
        let album = lightcraft_catalog::AlbumId(id.as_u64().unwrap());
        assert_eq!(h.app.session.catalog.album_count(album), count, "{rules}");
    }
}

/// However wide the window and however long the names, the last control of the filter bar is on the bar.
#[test]
fn the_filter_bar_never_runs_off_its_end() {
    for people in [json!([]), json!(["Bartholomew Longfellow", "Wilhelmina Featherstone"])] {
        let mut h = app(1300.0);
        ask(&mut h, "engine.execute", json!({"command": "library.filter", "params": {"people": people}}));
        for width in (1300..2300).step_by(100) {
            ask(&mut h, "ui.resize", json!({"width": width, "height": 900}));
            let rect = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} at {width}"));
            let (bar, last) = (rect("filterbar"), rect("button:filterPresets"));
            assert!(last.right() <= bar.right(), "{width}: {last:?} in {bar:?}");
        }
    }
}
