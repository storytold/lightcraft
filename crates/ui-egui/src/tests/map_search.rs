//! The Map view's search field (LR-MAP-MODULE): typed coordinates are listed at once; Return or a
//! click in the list centres the map there and drops the search pin; Esc clears it; `map.find`
//! does the same for automation. Place names come from the offline GeoNames list, which the
//! engine tests cover (`map.search`). The map is never online in tests.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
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
