//! The Map view's search field (LR-MAP-MODULE): typed coordinates are listed at once; Return or a
//! click in the list centres the map there and drops the search pin; Esc clears it; `map.find`
//! does the same for automation. Place names come from the offline GeoNames list, which the
//! engine tests cover (`map.search`). A place pinned from the list gets the Apply box under the field.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::map::search::{self, FoundPlace, Hit, Kind};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let mut h = Headless::new(
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() }),
        [1300.0, 1000.0],
        1.0,
    );
    h.app.run("view.map", json!({})).unwrap();
    h.app.run("map.setView", json!({"lat": 48.8584, "lon": 2.2945, "zoom": 6})).unwrap();
    frames(&mut h, 3);
    h
}

fn frames(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn state(h: &mut Headless) -> Value {
    h.app.run("map.state", json!({})).unwrap()
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn click(h: &mut Headless, id: &str) {
    let at = widget(h, id).unwrap_or_else(|| panic!("no widget {id}")).center();
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    frames(h, 2);
}

fn key(h: &mut Headless, k: &str) {
    let r = h.request("ui.key", json!({"key": k}), T);
    assert_eq!(r["ok"], true, "{k}: {r}");
    frames(h, 2);
}

fn type_in(h: &mut Headless, text: &str) {
    click(h, "map:search");
    h.request("ui.text", json!({"text": text}), T);
    frames(h, 2);
}

fn near(v: &Value, x: f64) -> bool {
    v.as_f64().is_some_and(|v| (v - x).abs() < 1e-3)
}

#[test]
fn typed_coordinates_centre_the_map_on_return_and_esc_clears_the_pin() {
    let mut h = demo();
    let before = state(&mut h)["zoom"].as_f64().unwrap();
    // typed coordinates are listed as you type, before Return
    type_in(&mut h, "35.6586, 139.7454");
    let s = state(&mut h);
    assert_eq!(s["search"]["hits"].as_array().map(Vec::len), Some(1), "{}", s["search"]);
    assert!(s["search"]["pin"].is_null() && near(&s["lat"], 48.8584), "nothing moves before a pick");
    key(&mut h, "Enter");
    let s = state(&mut h);
    assert!(near(&s["lat"], 35.6586) && near(&s["lon"], 139.7454), "{s}");
    assert!(s["zoom"].as_f64().unwrap() > before, "a typed position is shown closer");
    let pin = &s["search"]["pin"];
    let canvas = &s["canvas"];
    let inside = |k: &str, o: &str, len: &str| {
        pin[k].as_f64().is_some_and(|v| v > canvas[o].as_f64().unwrap() && v < canvas[o].as_f64().unwrap() + canvas[len].as_f64().unwrap())
    };
    assert!(inside("x", "x", "width") && inside("y", "y", "height"), "the search pin is drawn on the map: {pin}");
    // panned away, Return on the kept text goes back there
    h.app.run("map.setView", json!({"lat": 0.0, "lon": 0.0})).unwrap();
    click(&mut h, "map:search");
    key(&mut h, "Enter");
    assert!(near(&state(&mut h)["lat"], 35.6586), "Return on the text kept goes there again");
    // Esc in the field clears the pin and the text
    click(&mut h, "map:search");
    key(&mut h, "Escape");
    let s = state(&mut h);
    assert!(s["search"]["pin"].is_null() && s["search"]["query"] == "", "{}", s["search"]);
}

/// Given results listed while the field no longer edits (as after Tab took the focus to them),
/// When the map is clicked, Then the list closes.
#[test]
fn a_click_on_the_map_closes_results_the_field_no_longer_edits() {
    let mut h = demo();
    type_in(&mut h, "35.6586, 139.7454");
    let listed = h.app.ui.map.search_hits.clone();
    key(&mut h, "Tab");
    // the field's edit is over; the results are listed again without it
    h.app.ui.map.search_hits = listed;
    frames(&mut h, 2);
    let hits = |h: &mut Headless| state(h)["search"]["hits"].as_array().map_or(0, Vec::len);
    assert_eq!(hits(&mut h), 1, "listed");
    let c = state(&mut h)["canvas"].clone();
    let at = egui::pos2((c["x"].as_f64().unwrap() + 60.0) as f32, (c["y"].as_f64().unwrap() + c["height"].as_f64().unwrap() - 60.0) as f32);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    frames(&mut h, 2);
    assert_eq!(hits(&mut h), 0, "a click on the map closes the results");
}

#[test]
fn a_hit_clicked_in_the_list_is_gone_to_and_map_find_does_the_same() {
    let mut h = demo();
    type_in(&mut h, "40.7484 N 73.9857 W");
    click(&mut h, "map:search:hit:0");
    let s = state(&mut h);
    assert!(near(&s["lat"], 40.7484) && near(&s["lon"], -73.9857), "{s}");
    assert!(s["search"]["hits"].as_array().is_some_and(Vec::is_empty), "the list closes once a place is picked");
    // for automation
    let s = h.app.run("map.find", json!({"query": "-33.8568, 151.2153"})).unwrap();
    assert!(near(&s["lat"], -33.8568) && near(&s["search"]["pin"]["lon"], 151.2153), "{s}");
    let s = h.app.run("map.find", json!({"query": ""})).unwrap();
    assert!(s["search"]["pin"].is_null());
    assert!(h.app.run("map.find", json!({"query": "a\u{7}"})).is_err(), "a control character is refused");
    assert!(h.app.run("map.find", json!({"query": 42})).is_err(), "a query that isn't text is refused");
}

/// Given a search that lists a place, When Tab leaves the field, Then the list stays open: its results are
/// the next stop for the keyboard.
#[test]
fn tab_out_of_the_field_keeps_the_list() {
    let mut h = demo();
    type_in(&mut h, "35.6586, 139.7454");
    assert_eq!(state(&mut h)["search"]["hits"].as_array().map(Vec::len), Some(1));
    key(&mut h, "Tab");
    assert_eq!(state(&mut h)["search"]["hits"].as_array().map(Vec::len), Some(1), "Tab keeps the list");
    assert!(widget(&h, "map:search:hit:0").is_some(), "the result is there to reach");
}

/// Given a search that waits for the places file, Then the text there is now is looked up again, unless the list was
/// closed; and results of the other place names are replaced when the source changes.
#[test]
fn a_search_is_repeated_when_the_places_are_ready_and_when_their_source_changes() {
    let mut h = demo();
    let labels = |h: &Headless| h.app.ui.map.search_hits.iter().map(|x| x.label.clone()).collect::<Vec<_>>();
    // (typed coordinates answer without a places file)
    h.app.ui.map.search = "1, 1".into();
    h.app.ui.map.search_loading = true;
    frames(&mut h, 2);
    assert!(!h.app.ui.map.search_loading && labels(&h).len() == 1, "asked again");
    let fresh = labels(&h);
    h.app.ui.map.search_hits[0].label = "from the old names".into();
    frames(&mut h, 2);
    assert_ne!(labels(&h), fresh, "kept while the source is the same");
    h.app.run("map.placeSource", json!({"all": true})).unwrap();
    frames(&mut h, 2);
    assert_eq!(labels(&h), fresh, "looked up in the new source");
    // Return pressed while the places load goes to the first one, once
    (h.app.ui.map.search_loading, h.app.ui.map.search_go) = (true, true);
    frames(&mut h, 2);
    assert_eq!(h.app.ui.map.search_pin.as_ref().map(|p| p.label.clone()), fresh.first().cloned());
    assert!(!h.app.ui.map.search_go);
    // Esc gives the search up
    click(&mut h, "map:search");
    (h.app.ui.map.search_loading, h.app.ui.map.search_go) = (true, true);
    h.app.synthetic.push(egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    frames(&mut h, 3);
    assert!(!h.app.ui.map.search_loading && labels(&h).is_empty() && h.app.ui.map.search_pin.is_none());
}

/// Pin a place the way picking it from the list does, so the box under the field is there.
fn pin(h: &mut Headless, place: FoundPlace) {
    let hit = Hit { label: place.name.clone(), lat: place.lat, lon: place.lon, kind: Kind::Place, zoom: 15.0, place: Some(place) };
    // a pick fills the field with its label, as the list does
    h.app.ui.map.search = hit.label.clone();
    search::go_to(&mut h.app.ui.map, hit, 19.0);
    frames(h, 2);
}

fn louvre() -> FoundPlace {
    FoundPlace {
        name: "Musée du Louvre".into(),
        lat: 48.8611,
        lon: 2.3380,
        location: "Musée du Louvre".into(),
        city: "Paris".into(),
        state: "Île-de-France".into(),
        country: "France".into(),
        country_code: "FR".into(),
        area: false,
        clear_place: false,
    }
}

/// Given a museum pinned, When Apply to Selected Photos is clicked, Then an empty photo gets its place; a
/// photo with other place text is only changed after the Replace question; with no photo selected the
/// button does nothing.
#[test]
fn a_pinned_place_is_applied_to_the_selected_photos_after_asking_before_replacing() {
    let mut h = demo();
    let ids = h.app.session.visible_cloned();
    let (empty, typed) = (ids[0].0, ids[1].0);
    h.app.run("photo.setMeta", json!({"ids": [empty, typed], "location": "", "city": "", "state": "", "country": "", "gps": null})).unwrap();
    h.app.run("photo.setMeta", json!({"ids": [typed], "city": "Lyon"})).unwrap();
    let meta = |h: &Headless, id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.clone();
    pin(&mut h, louvre());
    assert_eq!(state(&mut h)["search"]["pin"]["place"]["city"], "Paris", "the pin keeps the place's address");
    // nothing selected: the button is there and changes nothing
    h.app.session.selection = Default::default();
    frames(&mut h, 2);
    click(&mut h, "map:search:apply");
    assert!(meta(&h, empty).city.is_empty(), "no selection: nothing written");
    // an empty photo is filled at once
    h.app.run("library.select", json!({"ids": [empty]})).unwrap();
    frames(&mut h, 2);
    click(&mut h, "map:search:apply");
    let m = meta(&h, empty);
    assert_eq!([&m.location, &m.city, &m.country].map(String::as_str), ["Musée du Louvre", "Paris", "France"]);
    assert!(m.gps.is_some_and(|(la, _)| (la - 48.8611).abs() < 1e-3), "and a sight's position, without a question");
    assert_eq!(m.country_code, "FR", "and the country code");
    // a photo with other text: asked first, changed only on Replace
    h.app.run("library.select", json!({"ids": [typed]})).unwrap();
    frames(&mut h, 2);
    click(&mut h, "map:search:apply");
    assert_eq!(meta(&h, typed).city, "Lyon", "asked before replacing");
    assert!(widget(&h, "map:search:replace").is_some(), "the question is shown");
    // the question is for the photos it checked: another selection drops it
    h.app.run("library.select", json!({"ids": [empty]})).unwrap();
    frames(&mut h, 2);
    assert!(widget(&h, "map:search:replace").is_none(), "a changed selection drops the question");
    h.app.run("library.select", json!({"ids": [typed]})).unwrap();
    frames(&mut h, 2);
    click(&mut h, "map:search:apply");
    // …and so does an edit meanwhile (a yes could replace what was just typed)
    h.app.run("photo.setMeta", json!({"ids": [typed], "state": "Rhone"})).unwrap();
    frames(&mut h, 2);
    assert!(widget(&h, "map:search:replace").is_none(), "an edit drops the question");
    // a question left open when the pin goes is not shown for the same place pinned again
    click(&mut h, "map:search:apply");
    assert!(widget(&h, "map:search:replace").is_some(), "asked again");
    h.app.ui.map.search_pin = None;
    frames(&mut h, 2);
    pin(&mut h, louvre());
    assert!(widget(&h, "map:search:replace").is_none(), "a new pin of the same place starts with no question");
    // …nor after another pin without a box (typed coordinates) came between
    click(&mut h, "map:search:apply");
    assert!(widget(&h, "map:search:replace").is_some(), "asked again");
    search::go_to(&mut h.app.ui.map, Hit { label: "1, 1".into(), lat: 1.0, lon: 1.0, kind: Kind::Coordinates, zoom: 15.0, place: None }, 19.0);
    frames(&mut h, 2);
    pin(&mut h, louvre());
    assert!(widget(&h, "map:search:replace").is_none(), "a question asked before another pin is gone");
    click(&mut h, "map:search:apply");
    click(&mut h, "map:search:replace");
    assert_eq!(meta(&h, typed).city, "Paris");
}

/// Given a whole town pinned, When it is applied to a photo without GPS, Then the photo gets the town's
/// centre as its position only after the user says yes to the question.
#[test]
fn a_towns_centre_is_given_as_gps_only_after_asking() {
    let mut h = demo();
    let id = h.app.session.visible_cloned()[0].0;
    h.app.run("photo.setMeta", json!({"ids": [id], "location": "", "city": "", "state": "", "country": "", "gps": null})).unwrap();
    h.app.run("library.select", json!({"ids": [id]})).unwrap();
    pin(&mut h, FoundPlace { name: "Paris".into(), location: String::new(), area: true, ..louvre() });
    click(&mut h, "map:search:apply");
    let gps = |h: &Headless| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.gps;
    assert!(gps(&h).is_none() && widget(&h, "map:search:replace").is_some(), "asked before giving an area's centre");
    click(&mut h, "map:search:replace");
    assert!(gps(&h).is_some(), "set after the yes");
}

/// Given typed coordinates pinned (no place text), When Set GPS is clicked on a photo that has a city, Then the
/// replace question comes first and the yes clears the old place text as well as setting the position.
#[test]
fn typed_coordinates_ask_then_replace_the_position_and_wipe_the_old_place_text() {
    let mut h = demo();
    let id = h.app.session.visible_cloned()[0].0;
    h.app.run("photo.setMeta", json!({"ids": [id], "city": "Lyon", "country": "France", "gps": null})).unwrap();
    h.app.run("library.select", json!({"ids": [id]})).unwrap();
    pin(
        &mut h,
        FoundPlace {
            name: "48.0, 2.0".into(),
            lat: 48.0,
            lon: 2.0,
            location: String::new(),
            city: String::new(),
            state: String::new(),
            country: String::new(),
            country_code: String::new(),
            clear_place: true,
            ..louvre()
        },
    );
    click(&mut h, "map:search:apply");
    let meta = |h: &Headless| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.clone();
    assert_eq!(meta(&h).city, "Lyon", "asked before the old text is wiped");
    assert!(widget(&h, "map:search:replace").is_some(), "the question is shown");
    click(&mut h, "map:search:replace");
    let m = meta(&h);
    assert!(m.gps.is_some() && m.city.is_empty() && m.country.is_empty(), "the position is set and the old text is gone");
}

/// Given a place pinned, When the pin is cleared with Esc, Then the box is gone and the question with it.
#[test]
fn clearing_the_pin_drops_the_box() {
    let mut h = demo();
    pin(&mut h, louvre());
    assert!(widget(&h, "map:search:apply").is_some());
    h.app.ui.map.search_pin = None;
    frames(&mut h, 2);
    assert!(widget(&h, "map:search:apply").is_none());
}

/// Given the saved setting says All places, When the app starts, Then the session uses the places file; and a
/// change made through `map.placeSource` is saved with the settings.
#[test]
fn the_place_names_choice_is_kept_with_the_settings() {
    let mut h = demo();
    assert!(!h.app.session.place_names.all, "Towns of 15,000+ is the default");
    h.app.ui.settings.map_places_all = true;
    h.app.places_synced = false;
    frames(&mut h, 2);
    assert!(h.app.session.place_names.all, "taken from the settings at launch");
    h.app.run("map.placeSource", json!({"all": false})).unwrap();
    frames(&mut h, 2);
    assert!(!h.app.ui.settings.map_places_all, "a change by command is saved with the settings");
    // the copy in the settings can't be changed on its own: the engine's choice would win at the next frame
    let r = h.request("ui.set", json!({"settings": {"mapPlacesAll": true}}), T);
    assert!(r["ok"] == false && r["error"].as_str().is_some_and(|e| e.contains("map.placeSource")), "{r}");
}

/// Settings ▸ Map shows the place names' state on every frame: looking records no command, choosing does.
#[test]
fn looking_at_the_place_names_setting_records_no_command() {
    let mut h = demo();
    h.app.run("app.settings", json!({"tab": "map"})).unwrap();
    let recorded = |h: &Headless| h.app.session.journal.iter().filter(|(id, _)| id == "map.placeSource").count();
    frames(&mut h, 10);
    assert!(widget(&h, "settings:placeNames:all").is_some(), "the choice is drawn");
    assert_eq!(recorded(&h), 0);
    h.app.run("map.placeSource", json!({"all": true})).unwrap();
    assert_eq!(recorded(&h), 1);
}

/// Given a place pinned, When another text is typed and the list closed without a choice, Then the box still names the
/// place it would apply.
#[test]
fn the_box_names_the_pinned_place_after_another_text_is_typed() {
    let mut h = demo();
    h.view.ctx.enable_accesskit();
    pin(&mut h, louvre());
    h.app.ui.map.search = "1, 1".into();
    frames(&mut h, 3);
    assert!(widget(&h, "map:search:apply").is_some());
    let label = h.app.ui.map.search_pin.as_ref().unwrap().label.clone();
    let tree = h.view.accesskit.as_ref().expect("an accessibility tree");
    let named = tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::Label && n.label().or(n.value()) == Some(label.as_str()));
    assert!(named, "{label}");
}

/// The longest question (text replaced for one photo, an area's centre given to another) fits in its box: the map's
/// own clicks and drops stay out of all of it, down to the credit.
#[test]
fn the_box_grows_to_hold_the_longest_question() {
    let mut h = demo();
    let ids = h.app.session.visible_cloned();
    let (empty, typed) = (ids[0].0, ids[1].0);
    h.app.run("photo.setMeta", json!({"ids": [empty, typed], "location": "", "city": "", "state": "", "country": "", "gps": null})).unwrap();
    h.app.run("photo.setMeta", json!({"ids": [typed], "city": "Lyon", "gps": [45.76, 4.84]})).unwrap();
    h.app.run("library.select", json!({"ids": [empty, typed]})).unwrap();
    pin(&mut h, FoundPlace { name: "Paris".into(), location: String::new(), area: true, ..louvre() });
    click(&mut h, "map:search:apply");
    frames(&mut h, 3);
    let (field, no, credit) = (widget(&h, "map:search").unwrap(), widget(&h, "map:search:keep").unwrap(), widget(&h, "map:search:credit").unwrap());
    let canvas = widget(&h, "map:canvas").unwrap();
    let area = search::area(canvas, &h.app.ui.map, field.top() - canvas.top() - 6.0).unwrap();
    assert!(area.contains_rect(no) && area.contains_rect(credit), "{area:?} {no:?} {credit:?}");
}
