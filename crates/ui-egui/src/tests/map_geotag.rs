//! The Map view's pins (LRC-MAP-GEOTAG and the map's Phase 2): moving a single photo's pin, a
//! cluster's drag panning, Lock Markers (toolbar, `map.lockMarkers`, saved with the window state),
//! Remove GPS Coordinates from a pin's menu and the Photo menu, world-anchored clusters that keep
//! their groups while panning and split when zooming in, the view commands (`map.fit`,
//! `map.setView`, `map.zoomIn`, `map.zoomOut`), "N photos without GPS" and the hover thumbnail.
//! The map is never online in tests.

use egui::{Pos2, Rect};
use lightcraft_catalog::PhotoId;
use lightcraft_engine::map::Viewport;
use lightcraft_geom::{LatLon, Point};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

/// Paris ×3 (a few hundred metres apart), London ×2, New York ×1.
const PLACES: [(f64, f64); 6] =
    [(48.8584, 2.2945), (48.8606, 2.3376), (48.8530, 2.3499), (51.5007, -0.1246), (51.5081, -0.0759), (40.7484, -73.9857)];

/// The demo library in the Map view at 1300 × 1000, the first six photos at [`PLACES`].
fn demo() -> (Headless, Vec<u64>) {
    let mut h = Headless::new(
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() }),
        [1300.0, 1000.0],
        1.0,
    );
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(6).map(|p| p.0).collect();
    for (id, (lat, lon)) in ids.iter().zip(PLACES) {
        h.app.run("photo.setGps", json!({"ids": [id], "lat": lat, "lon": lon})).unwrap();
    }
    h.app.run("view.map", json!({})).unwrap();
    frames(&mut h, 4);
    (h, ids)
}

/// The photos of the list, in order.
fn ids_all(h: &mut Headless) -> Vec<u64> {
    h.app.session.visible_cloned().iter().map(|p| p.0).collect()
}

fn frames(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn view(h: &mut Headless, lat: f64, lon: f64, zoom: f64) {
    h.app.run("map.setView", json!({"lat": lat, "lon": lon, "zoom": zoom})).unwrap();
    frames(h, 3);
}

fn state(h: &mut Headless) -> Value {
    h.app.run("map.state", json!({})).unwrap()
}

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn gps(h: &Headless, id: u64) -> Option<(f64, f64)> {
    h.app.session.catalog.photo(PhotoId(id)).and_then(|p| p.meta.gps)
}

fn button(h: &mut Headless, at: Pos2, b: egui::PointerButton, pressed: bool) {
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: b, pressed, modifiers: egui::Modifiers::NONE });
    h.step();
}

fn press(h: &mut Headless, at: Pos2, pressed: bool) {
    button(h, at, egui::PointerButton::Primary, pressed);
}

fn glide(h: &mut Headless, from: Pos2, to: Pos2) {
    for i in 1..=10 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 10.0)));
        h.step();
    }
}

/// A full drag from `a` to `b`, released there.
fn drag(h: &mut Headless, a: Pos2, b: Pos2) {
    press(h, a, true);
    glide(h, a, b);
    press(h, b, false);
    frames(h, 3);
}

fn pins(s: &Value) -> Vec<Value> {
    s["pins"].as_array().cloned().unwrap_or_default()
}

fn ids_of(p: &Value) -> Vec<u64> {
    let mut v: Vec<u64> = p["ids"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    v.sort_unstable();
    v
}

fn pin_of(s: &Value, id: u64) -> Value {
    pins(s).into_iter().find(|p| ids_of(p).contains(&id)).unwrap_or_else(|| panic!("{id} has a pin: {s}"))
}

fn xy(p: &Value) -> Pos2 {
    egui::pos2(p["x"].as_f64().unwrap_or(0.0) as f32, p["y"].as_f64().unwrap_or(0.0) as f32)
}

fn canvas(s: &Value) -> Rect {
    let c = &s["canvas"];
    let f = |k: &str| c[k].as_f64().unwrap_or_else(|| panic!("canvas.{k}: {s}")) as f32;
    Rect::from_min_size(egui::pos2(f("x"), f("y")), egui::vec2(f("width"), f("height")))
}

/// The position the map shows at screen point `at`.
fn place_at(s: &Value, at: Pos2) -> LatLon {
    let c = canvas(s);
    let f = |k: &str| s[k].as_f64().unwrap();
    let vp = Viewport::new(LatLon { lat: f("lat"), lon: f("lon") }, f("zoom"), f64::from(c.width()), f64::from(c.height()));
    vp.to_lat_lon(Point::new(f64::from(at.x - c.min.x), f64::from(at.y - c.min.y)))
}

fn close(a: (f64, f64), b: LatLon) -> bool {
    (a.0 - b.lat).abs() < 1e-4 && (a.1 - b.lon).abs() < 1e-4
}

#[test]
fn a_single_pin_moves_in_one_undo_step_a_cluster_pans_and_locked_markers_stay() {
    let (mut h, ids) = demo();
    // Paris at street zoom: one pin per photo
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let pin = pin_of(&s, ids[0]);
    assert_eq!(pin["count"], 1, "{s}");
    let from = xy(&pin);
    let to = from + egui::vec2(90.0, 50.0);
    let want = place_at(&s, to);
    let (others, before_view) = ((gps(&h, ids[1]), gps(&h, ids[2])), (s["lat"].clone(), s["lon"].clone()));
    let steps = h.app.session.undo.len();
    press(&mut h, from, true);
    glide(&mut h, from, to);
    let s = state(&mut h);
    assert_eq!(s["movingPin"]["id"], ids[0], "{s}");
    assert_eq!((s["lat"].clone(), s["lon"].clone()), before_view, "moving a pin doesn't pan");
    assert_eq!(gps(&h, ids[0]), Some(PLACES[0]), "nothing changes before the release");
    press(&mut h, to, false);
    frames(&mut h, 2);
    let got = gps(&h, ids[0]).expect("still placed");
    assert!(close(got, want), "{got:?} vs {want:?}");
    assert_eq!((gps(&h, ids[1]), gps(&h, ids[2])), others, "only that photo moved");
    assert_eq!(h.app.session.undo.len(), steps + 1, "one undo step");
    assert_eq!(h.app.session.undo.last().map(|u| u.label.clone()).as_deref(), Some("Set GPS Coordinates"));
    let s = state(&mut h);
    assert!(s["movingPin"].is_null());
    assert!(xy(&pin_of(&s, ids[0])).distance(to) < 2.0, "the pin is where it was let go");
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(gps(&h, ids[0]), Some(PLACES[0]));

    // a pin let go outside the map (over the filmstrip) stays where it was
    let s = state(&mut h);
    let from = xy(&pin_of(&s, ids[1]));
    drag(&mut h, from, egui::pos2(from.x, canvas(&s).bottom() + 40.0));
    assert_eq!(gps(&h, ids[1]), Some(PLACES[1]));

    // a cluster (Paris's three photos at zoom 6) pans the map instead
    view(&mut h, 50.0, 1.0, 6.0);
    let s = state(&mut h);
    let paris = pins(&s).into_iter().find(|p| p["count"] == 3).unwrap_or_else(|| panic!("{s}"));
    let before: Vec<_> = ids[0..3].iter().map(|i| gps(&h, *i)).collect();
    drag(&mut h, xy(&paris), xy(&paris) + egui::vec2(150.0, 0.0));
    assert_eq!(ids[0..3].iter().map(|i| gps(&h, *i)).collect::<Vec<_>>(), before, "a cluster's photos stay");
    assert!(state(&mut h)["lon"].as_f64().unwrap() < 0.0, "the map panned west");

    // Lock Markers: a single pin's drag pans too
    let r = h.app.run("map.lockMarkers", json!({"on": true})).unwrap();
    assert_eq!(r["on"], true);
    assert_eq!(crate::menubar::checked(&h.app, "map.lockMarkers"), Some(true));
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    assert_eq!(s["lockMarkers"], true);
    let from = xy(&pin_of(&s, ids[0]));
    drag(&mut h, from, from + egui::vec2(90.0, 50.0));
    assert_eq!(gps(&h, ids[0]), Some(PLACES[0]), "a locked pin stays");
    assert!(state(&mut h)["lon"].as_f64().unwrap() < 2.32, "the drag panned");
    // saved with the window state (ui.json)
    assert_eq!(serde_json::to_value(&h.app.ui).unwrap()["map"]["locked"], true);
    // the toolbar's Lock Markers toggles it back
    let b = widget(&h, "map:lockMarkers").expect("the toolbar has Lock Markers").center();
    // nothing covers it (the tile credit sits above the toolbar, not in it)
    assert!(!widget(&h, "map:attribution").unwrap().intersects(widget(&h, "map:lockMarkers").unwrap()));
    press(&mut h, b, true);
    press(&mut h, b, false);
    frames(&mut h, 2);
    assert!(!h.app.ui.map.locked, "the button toggles it");
    for bad in [json!({"on": "yes"}), json!({"on": 1})] {
        assert!(h.app.run("map.lockMarkers", bad.clone()).is_err(), "{bad}");
    }
    assert!(!h.app.ui.map.locked);
}

#[test]
fn remove_gps_from_a_pins_menu_and_the_photo_menu_in_one_undo_step() {
    let (mut h, ids) = demo();
    view(&mut h, 40.7484, -73.9857, 10.0);
    let ny = xy(&pin_of(&state(&mut h), ids[5]));
    button(&mut h, ny, egui::PointerButton::Secondary, true);
    button(&mut h, ny, egui::PointerButton::Secondary, false);
    frames(&mut h, 3);
    let item = widget(&h, "map:pinMenu:removeGps").expect("the pin's menu offers Remove GPS Coordinates").center();
    press(&mut h, item, true);
    press(&mut h, item, false);
    frames(&mut h, 3);
    assert_eq!(gps(&h, ids[5]), None);
    assert_eq!(h.app.session.undo.last().map(|u| u.label.clone()).as_deref(), Some("Remove GPS Coordinates"));
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(gps(&h, ids[5]), Some(PLACES[5]));
    // Photo ▸ Metadata ▸ Remove GPS Coordinates acts on the selection
    let bar = crate::menubar::menu_bar(&h.app);
    let photo = bar.iter().find(|(title, _)| title == "Photo").map(|(_, items)| format!("{items:?}")).unwrap_or_default();
    assert!(photo.contains("photo.removeGps"), "in the Photo menu");
    h.app.run("library.select", json!({"ids": [ids[3], ids[4]]})).unwrap();
    h.app.run("photo.removeGps", json!({})).unwrap();
    assert_eq!((gps(&h, ids[3]), gps(&h, ids[4])), (None, None));
    // a right-click on the empty map opens the map's menu, which removes nothing
    frames(&mut h, 30);
    let empty = canvas(&state(&mut h)).center() + egui::vec2(-300.0, 200.0);
    button(&mut h, empty, egui::PointerButton::Secondary, true);
    button(&mut h, empty, egui::PointerButton::Secondary, false);
    frames(&mut h, 3);
    assert!(widget(&h, "map:pinMenu:addGps").is_some(), "the empty map's menu");
    assert!(widget(&h, "map:pinMenu:removeGps").is_none());
}

/// Right-click and pick `item` (a `map:pinMenu:<item>` entry) at `at`.
fn menu_pick(h: &mut Headless, at: Pos2, item: &str) {
    button(h, at, egui::PointerButton::Secondary, true);
    button(h, at, egui::PointerButton::Secondary, false);
    frames(h, 3);
    let entry = widget(h, &format!("map:pinMenu:{item}")).unwrap_or_else(|| panic!("the menu offers {item}")).center();
    press(h, entry, true);
    press(h, entry, false);
    frames(h, 3);
}

/// The map's right-click menu: on the empty map, Add GPS Coordinates to Selected Photos puts the
/// selection at the point clicked (one undo step); a pin's Copy Coordinates takes its photo's
/// position (and copies it as text), which Paste Coordinates gives the selection; a pin's Create
/// Album… opens Create Album with its photos and leaves the selection alone.
#[test]
fn the_maps_menu_adds_copies_and_pastes_coordinates_and_makes_an_album() {
    let (mut h, ids) = demo();
    view(&mut h, 48.8584, 2.2945, 16.0);
    let untagged: Vec<u64> = ids_all(&mut h).into_iter().filter(|id| gps(&h, *id).is_none()).take(2).collect();
    h.app.run("library.select", json!({"ids": untagged})).unwrap();
    frames(&mut h, 3);
    let s = state(&mut h);
    let at = canvas(&s).center() + egui::vec2(120.0, 80.0);
    let want = place_at(&s, at);
    menu_pick(&mut h, at, "addGps");
    assert!(untagged.iter().all(|id| gps(&h, *id).is_some_and(|g| close(g, want))), "both at the point clicked");
    assert_eq!(h.app.session.undo.last().map(|u| u.label.clone()).as_deref(), Some("Set GPS Coordinates"));
    // Copy Coordinates from the Eiffel Tower's pin, Paste Coordinates on the selection
    let eiffel = xy(&pin_of(&state(&mut h), ids[0]));
    menu_pick(&mut h, eiffel, "copyCoordinates");
    assert_eq!(h.app.ui.map.copied_gps, Some(PLACES[0]));
    // parsed back, so the format's digits aren't pinned
    let coords: Vec<f64> = h.view.clipboard.split(", ").filter_map(|v| v.parse().ok()).collect();
    assert!(coords.len() == 2 && close((coords[0], coords[1]), LatLon::new(PLACES[0].0, PLACES[0].1).unwrap()), "{}", h.view.clipboard);
    // (on an empty spot: the photos placed above have a pin at `at` now)
    let elsewhere = canvas(&state(&mut h)).center() + egui::vec2(-150.0, -120.0);
    menu_pick(&mut h, elsewhere, "pasteCoordinates");
    assert!(untagged.iter().all(|id| gps(&h, *id) == Some(PLACES[0])), "pasted");
    let unplaced = ids_all(&mut h).into_iter().find(|id| gps(&h, *id).is_none());
    assert!(h.app.run("map.copyCoordinates", json!({"id": unplaced})).is_err(), "a photo without GPS");
    assert!(h.app.run("map.copyCoordinates", json!({"id": "1"})).is_err(), "an id that isn't one, though the active photo has GPS");
    // Create Album…: Create Album opens with the pin's photos, and the selection stays as it was
    let eiffel = xy(&pin_of(&state(&mut h), ids[0]));
    let pin_ids = ids_of(&pin_of(&state(&mut h), ids[0]));
    let before: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    menu_pick(&mut h, eiffel, "createAlbum");
    let mut sel: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    sel.sort_unstable();
    let mut before_sorted = before.clone();
    before_sorted.sort_unstable();
    assert_eq!(sel, before_sorted, "cancelling must not lose the selection");
    let Some(crate::state::Dialog::NewAlbum { folder: false, ids: album_ids, .. }) = &h.app.ui.dialog else { panic!("Create Album open") };
    let mut album_ids = album_ids.clone().expect("a pin's photos");
    album_ids.sort_unstable();
    assert_eq!(album_ids, pin_ids);
    // cancelling: the selection is what it was
    h.app.ui.dialog = None;
    frames(&mut h, 2);
    let mut after: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    after.sort_unstable();
    assert_eq!(after, before_sorted);
}

/// Clusters are world-anchored: panning moves them without regrouping; zooming in splits them.
#[test]
fn panning_keeps_the_groups_and_zooming_in_splits_them() {
    let (mut h, _) = demo();
    view(&mut h, 50.0, 1.0, 6.3);
    let a = state(&mut h);
    let groups = |s: &Value| {
        let mut g: Vec<Vec<u64>> = pins(s).iter().map(ids_of).collect();
        g.sort();
        g
    };
    let c = canvas(&a).center();
    drag(&mut h, c, c + egui::vec2(37.0, -21.0));
    let b = state(&mut h);
    assert_eq!(groups(&a), groups(&b), "panning never regroups the pins");
    // every pin moved by the same amount, the way the drag went
    let shifts: Vec<egui::Vec2> = pins(&a).iter().map(|p| xy(&pins(&b).into_iter().find(|q| ids_of(q) == ids_of(p)).unwrap()) - xy(p)).collect();
    let first = shifts[0];
    assert!(first.x > 10.0 && first.y < -5.0, "{first:?}");
    assert!(shifts.iter().all(|d| (*d - first).length() < 1.0), "{shifts:?}");
    // zooming in only splits: no fewer groups for the Paris photos at each whole zoom
    let mut last = 0;
    for z in [3.0, 6.0, 9.0, 12.0, 14.0] {
        view(&mut h, 48.857, 2.32, z);
        let n =
            pins(&state(&mut h)).iter().filter(|p| ids_of(p).iter().any(|i| h.app.session.visible_cloned()[..3].iter().any(|v| v.0 == *i))).count();
        assert!(n >= last, "zoom {z}: {n} < {last}");
        last = n;
    }
    assert_eq!(last, 3, "street level: one pin per Paris photo");
    let s = state(&mut h);
    assert!(s["clusterMs"].as_f64().is_some_and(|ms| ms >= 0.0), "{s}");
}

#[test]
fn view_commands_fit_set_and_zoom_and_refuse_hostile_values() {
    let (mut h, _) = demo();
    view(&mut h, 0.0, 100.0, 9.0);
    assert!(pins(&state(&mut h)).is_empty(), "nothing in the Indian Ocean");
    h.app.run("map.fit", json!({})).unwrap();
    frames(&mut h, 3);
    let s = state(&mut h);
    let c = canvas(&s);
    let all: Vec<u64> = pins(&s).iter().flat_map(ids_of).collect();
    assert_eq!(all.len(), 6, "Fit to Photos shows every photo with a position: {s}");
    // inside the map, clear of the filter bar at the top and the toolbar at the bottom
    let free = Rect::from_min_max(egui::pos2(c.left(), c.top() + 50.0), egui::pos2(c.right(), c.bottom() - 36.0));
    assert!(pins(&s).iter().all(|p| free.contains(xy(p))), "{s}");
    let z = s["zoom"].as_f64().unwrap();
    h.app.run("map.zoomIn", json!({})).unwrap();
    assert_eq!(state(&mut h)["zoom"].as_f64(), Some(z.round() + 1.0));
    h.app.run("map.zoomOut", json!({})).unwrap();
    h.app.run("map.zoomOut", json!({})).unwrap();
    assert_eq!(state(&mut h)["zoom"].as_f64(), Some(z.round() - 1.0));
    for _ in 0..30 {
        h.app.run("map.zoomOut", json!({})).unwrap();
    }
    assert_eq!(state(&mut h)["zoom"].as_f64(), Some(1.0), "never below zoom 1");
    // the longitude wraps, the latitude stays on the map
    h.app.run("map.setView", json!({"lat": 89.0, "lon": 190.0, "zoom": 4})).unwrap();
    let s = state(&mut h);
    assert!((s["lon"].as_f64().unwrap() + 170.0).abs() < 1e-9 && s["lat"].as_f64().unwrap() <= 85.06, "{s}");
    for bad in [json!({"lat": 91}), json!({"lat": "north"}), json!({"zoom": 99}), json!({"zoom": -1}), json!({"lon": [1]})] {
        assert!(h.app.run("map.setView", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(state(&mut h)["zoom"].as_f64(), Some(4.0), "a refusal changes nothing");
    // photos spread north to south: Fit keeps them clear of the filter bar and the toolbar
    let all = ids_all(&mut h);
    let (north, south) = (all[0], all[1]);
    h.app.run("photo.removeGps", json!({"ids": all[2..6].to_vec()})).unwrap();
    h.app.run("photo.setGps", json!({"ids": [north], "lat": 60.0, "lon": 10.0})).unwrap();
    h.app.run("photo.setGps", json!({"ids": [south], "lat": 40.0, "lon": 10.0})).unwrap();
    h.app.run("map.fit", json!({})).unwrap();
    frames(&mut h, 3);
    let s = state(&mut h);
    let c = canvas(&s);
    let free = Rect::from_min_max(egui::pos2(c.left(), c.top() + 50.0), egui::pos2(c.right(), c.bottom() - 36.0));
    assert_eq!(pins(&s).len(), 2, "{s}");
    for p in pins(&s) {
        // the pin's head is drawn up to 20 points above its point
        assert!(free.contains(xy(&p)) && free.contains(xy(&p) - egui::vec2(0.0, 20.0)), "{p} not in {free:?}");
    }
    for (id, (lat, lon)) in all[..6].iter().zip(PLACES) {
        h.app.run("photo.setGps", json!({"ids": [id], "lat": lat, "lon": lon})).unwrap();
    }
    // the toolbar's Fit to Photos does the same as map.fit
    let fit = widget(&h, "map:fit").expect("Fit to Photos").center();
    press(&mut h, fit, true);
    press(&mut h, fit, false);
    frames(&mut h, 3);
    assert_eq!(pins(&state(&mut h)).iter().flat_map(ids_of).count(), 6);
}

#[test]
fn the_first_showing_fits_the_photos_and_counts_those_without_gps() {
    let (mut h, ids) = demo();
    let s = state(&mut h);
    let all: Vec<u64> = pins(&s).iter().flat_map(ids_of).collect();
    assert_eq!(all.len(), ids.len(), "the first showing fits every photo with a position: {s}");
    let total = h.app.session.visible_cloned().len();
    assert_eq!((s["withGps"].as_u64(), s["withoutGps"].as_u64()), (Some(6), Some(total as u64 - 6)), "{s}");
    assert!(widget(&h, "map:withoutGps").is_some(), "the note is on the map");
    // hovering a pin shows its photo's thumbnail
    let p = xy(&pins(&s)[0]);
    h.app.synthetic.push(egui::Event::PointerMoved(p));
    frames(&mut h, 3);
    assert!(widget(&h, "map:hoverThumb").is_some(), "a thumbnail over the hovered pin");
    assert!(state(&mut h)["hovered"].is_array());
    // an empty library: no pins, no note, nothing breaks
    let mut e = Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()), [900.0, 700.0], 1.0);
    e.app.run("view.map", json!({})).unwrap();
    frames(&mut e, 3);
    let s = state(&mut e);
    assert_eq!((s["withGps"].as_u64(), s["withoutGps"].as_u64(), pins(&s).len()), (Some(0), Some(0), 0));
    assert!(widget(&e, "map:withoutGps").is_none());
    e.app.run("map.fit", json!({})).unwrap();
}

/// Grouping the pins walks every point of the list, so a still map doesn't do it again, wherever the pointer
/// goes: drawing and hit testing reuse the last grouping (#6229, #6751).
#[test]
fn the_pointer_over_a_still_map_does_not_group_the_pins_again() {
    let (mut h, ids) = demo();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let (empty, pin) = (canvas(&s).center() + egui::vec2(-300.0, 200.0), xy(&pin_of(&s, ids[0])));
    let grouped = || crate::panels::map::CLUSTER_PASSES.with(std::cell::Cell::get);
    let drawn = |h: &Headless| h.view.ctx.cumulative_pass_nr();
    let (grouped_before, drawn_before) = (grouped(), drawn(&h));
    glide(&mut h, empty, pin);
    glide(&mut h, pin, empty);
    let (grouped, drawn) = (grouped() - grouped_before, drawn(&h) - drawn_before);
    assert!(drawn > 0, "the map was drawn");
    assert_eq!(grouped, 0, "{grouped} groupings in {drawn} passes");
}

/// A still map reuses its last grouping of the pins (#6751), and groups them again when what they depend on
/// changes; checked here for the view, a photo's position and Hide Pins.
#[test]
fn a_still_map_reuses_its_grouping_until_the_view_or_the_points_change() {
    let (mut h, ids) = demo();
    view(&mut h, 48.857, 2.32, 14.0);
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    let grouped = || crate::panels::map::CLUSTER_PASSES.with(std::cell::Cell::get);
    let before = grouped();
    // a new selection leaves the view and the points as they were
    h.app.run("library.select", json!({"ids": [ids[1]]})).unwrap();
    frames(&mut h, 3);
    assert_eq!(grouped(), before, "a still map isn't grouped again");
    assert!(!pins(&state(&mut h)).is_empty(), "its pins are still drawn");
    // a photo moved while the map is still: its pin is drawn where it went
    h.app.run("photo.setGps", json!({"ids": [ids[0]], "lat": 48.8600, "lon": 2.3200})).unwrap();
    frames(&mut h, 3);
    let moved = xy(&pin_of(&state(&mut h), ids[0]));
    assert!(moved.distance(pin) > 10.0, "the moved photo's pin follows it: {pin:?} → {moved:?}");
    // a pan groups the view again
    let still = grouped();
    view(&mut h, 48.857, 2.35, 14.0);
    assert!(grouped() > still, "a new view is grouped again");
    let panned = xy(&pin_of(&state(&mut h), ids[0]));
    assert!(panned.x < moved.x, "the pins moved with the view: {moved:?} → {panned:?}");
    // Hide Pins: none drawn, and back again
    h.app.run("map.showPins", json!({"on": false})).unwrap();
    frames(&mut h, 3);
    assert!(pins(&state(&mut h)).is_empty(), "no pins while hidden");
    h.app.run("map.showPins", json!({"on": true})).unwrap();
    frames(&mut h, 3);
    assert_eq!(xy(&pin_of(&state(&mut h), ids[0])), panned, "the pins come back where they were");
}

/// A double-click zooms the map in when no pin is under it; a cluster's goes further in, and a single pin's
/// opens its photo and leaves the map's zoom alone.
#[test]
fn a_double_click_on_a_pin_is_not_the_empty_maps() {
    let (mut h, ids) = demo();
    let double_click = |h: &mut Headless, at: Pos2| {
        // apart from the clicks before it
        frames(h, 60);
        for _ in 0..2 {
            press(h, at, true);
            press(h, at, false);
        }
        frames(h, 3);
        h.app.ui.map.zoom
    };
    view(&mut h, 50.0, 1.0, 6.0);
    let s = state(&mut h);
    let empty = double_click(&mut h, canvas(&s).center() + egui::vec2(-300.0, 200.0));
    assert!(empty > 6.0, "the empty map zooms in: {empty}");
    view(&mut h, 50.0, 1.0, 6.0);
    let paris = pin_of(&state(&mut h), ids[0]);
    assert_eq!(paris["count"], 3, "{paris}");
    let cluster = double_click(&mut h, xy(&paris));
    assert!(cluster > empty, "a cluster zooms further in: {cluster} vs {empty}");
    view(&mut h, 48.857, 2.32, 14.0);
    let pin = pin_of(&state(&mut h), ids[0]);
    assert_eq!(pin["count"], 1, "{pin}");
    let single = double_click(&mut h, xy(&pin));
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "a single pin opens its photo");
    assert!((single - 14.0).abs() < 1e-9, "the map under it stays: {single}");
}

/// With the Untagged filter no pin is drawn, so none can be dragged: a drag where a pin was pans
/// the map and moves no photo (hit testing used to ignore the filter).
#[test]
fn a_pin_hidden_by_the_untagged_filter_cant_be_dragged() {
    let (mut h, ids) = demo();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let from = xy(&pin_of(&s, ids[0]));
    h.app.run("map.locationFilter", json!({"mode": "untagged"})).unwrap();
    frames(&mut h, 2);
    let s = state(&mut h);
    assert!(pins(&s).is_empty(), "{s}");
    let before_view = (s["lat"].clone(), s["lon"].clone());
    drag(&mut h, from, from + egui::vec2(90.0, 50.0));
    let s = state(&mut h);
    assert_eq!(gps(&h, ids[0]), Some(PLACES[0]), "the photo didn't move");
    assert_ne!((s["lat"].clone(), s["lon"].clone()), before_view, "the drag panned");
}

/// Show in Map on a photo without GPS must not leave the previous photo's pin active.
#[test]
fn show_in_map_on_a_photo_without_gps_clears_the_active_pin() {
    let (mut h, ids) = demo();
    h.app.run("photo.showInMap", json!({"id": ids[0]})).unwrap();
    assert_eq!(h.app.ui.map.active_pin_photo, Some(PhotoId(ids[0])));
    h.app.run("photo.removeGps", json!({"ids": [ids[1]]})).unwrap();
    h.app.run("photo.showInMap", json!({"id": ids[1]})).unwrap();
    assert_eq!(h.app.ui.map.active_pin_photo, None, "no pin to show for a photo without GPS");
}

/// A click on a toolbar button over a pin is the button's: the pin beneath isn't selected.
#[test]
fn a_click_on_a_button_over_a_pin_does_not_select_the_pin() {
    let (mut h, ids) = demo();
    view(&mut h, 40.7484, -73.9857, 10.0);
    let lock = widget(&h, "map:lockMarkers").expect("the toolbar's Lock Markers button").center();
    // pan so New York's pin sits under the button: the view's centre moves by the pin's offset
    let s = state(&mut h);
    let ny = xy(&pin_of(&s, ids[5]));
    let centre = canvas(&s).center() + (ny - lock);
    let to = place_at(&s, centre);
    view(&mut h, to.lat, to.lon, 10.0);
    let s = state(&mut h);
    assert!((xy(&pin_of(&s, ids[5])) - lock).length() < 2.0, "the pin is under the button: {s}");
    h.app.run("library.select", json!({"ids": [ids[0]]})).unwrap();
    let locked = s["lockMarkers"].as_bool();
    press(&mut h, lock, true);
    press(&mut h, lock, false);
    frames(&mut h, 2);
    assert_ne!(state(&mut h)["lockMarkers"].as_bool(), locked, "the button took the click");
    assert_eq!(h.app.session.selection.ids, vec![PhotoId(ids[0])], "the pin beneath wasn't selected");
}

/// Pins work by keyboard: a focused pin shows its preview, Return selects its photos (as a click
/// does), and an arrow key moves the focus to another pin.
#[test]
fn pins_work_by_keyboard() {
    let (mut h, ids) = demo();
    view(&mut h, 45.0, -36.0, 3.0);
    let s = state(&mut h);
    // (a pin's focus id is its first photo in its own order; only pins on the canvas take focus)
    let c = &s["canvas"];
    let (x0, y0) = (c["x"].as_f64().unwrap(), c["y"].as_f64().unwrap());
    let (x1, y1) = (x0 + c["width"].as_f64().unwrap(), y0 + c["height"].as_f64().unwrap());
    let first: Vec<u64> = pins(&s)
        .iter()
        .filter(|p| (x0..x1).contains(&p["x"].as_f64().unwrap()) && (y0..y1).contains(&p["y"].as_f64().unwrap()))
        .filter_map(|p| p["ids"][0].as_u64())
        .collect();
    assert!(first.len() >= 2, "{s}");
    h.app.run("library.select", json!({"ids": []})).unwrap();
    h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::map::pin_focus_id(first[0])));
    frames(&mut h, 3);
    assert!(widget(&h, "map:hoverThumb").is_some(), "the focused pin shows its preview");
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    key(&mut h, "Enter");
    let pin = pin_of(&state(&mut h), first[0]);
    let mut selected: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    selected.sort_unstable();
    assert_eq!(selected, ids_of(&pin), "Return selects the pin's photos");
    // a map shortcut still works with a pin focused
    let zoom = state(&mut h)["zoom"].as_f64().unwrap();
    key(&mut h, "Minus");
    assert!(state(&mut h)["zoom"].as_f64().unwrap() < zoom, "- zooms out with a pin focused");
    view(&mut h, 45.0, -36.0, 3.0);
    // a screen reader's Click on a pin selects it
    h.app.run("library.select", json!({"ids": []})).unwrap();
    h.view.owed.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Click,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: crate::panels::map::pin_focus_id(first[1]).accesskit_id(),
        data: None,
    }));
    frames(&mut h, 3);
    let pin = pin_of(&state(&mut h), first[1]);
    let mut selected: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    selected.sort_unstable();
    assert_eq!(selected, ids_of(&pin), "AccessKit Click selects the pin's photos");
    h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::map::pin_focus_id(first[0])));
    frames(&mut h, 3);
    // an arrow key: the focus goes to another pin
    for k in ["ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp"] {
        key(&mut h, k);
        let now = h.view.ctx.memory(|m| m.focused());
        if now != Some(crate::panels::map::pin_focus_id(first[0])) {
            assert!(first.iter().any(|f| Some(crate::panels::map::pin_focus_id(*f)) == now), "{k}: focus on another pin, not elsewhere");
            let _ = ids;
            return;
        }
    }
    panic!("no arrow key moved the focus off the first pin");
}

/// Hovering a photo in the filmstrip highlights its pin on the map (`map.state` → `stripHover`);
/// moving off the filmstrip ends it.
#[test]
fn hovering_a_filmstrip_photo_highlights_its_pin() {
    let (mut h, ids) = demo();
    view(&mut h, 40.7484, -73.9857, 10.0);
    let cell = widget(&h, &format!("film:{}", ids[5])).expect("New York's photo in the filmstrip").center();
    h.app.synthetic.push(egui::Event::PointerMoved(cell));
    frames(&mut h, 3);
    let s = state(&mut h);
    let pin = xy(&pin_of(&s, ids[5]));
    assert_eq!(s["stripHover"]["id"], ids[5], "{s}");
    assert!((egui::pos2(s["stripHover"]["x"].as_f64().unwrap() as f32, s["stripHover"]["y"].as_f64().unwrap() as f32) - pin).length() < 1.0);
    h.app.synthetic.push(egui::Event::PointerMoved(canvas(&s).center()));
    frames(&mut h, 3);
    assert!(state(&mut h)["stripHover"].is_null());
}

/// Where the map in state `s` draws position `p` (screen points).
fn screen_at(s: &Value, p: LatLon) -> Pos2 {
    let c = canvas(s);
    let f = |k: &str| s[k].as_f64().unwrap();
    let vp = Viewport::new(LatLon { lat: f("lat"), lon: f("lon") }, f("zoom"), f64::from(c.width()), f64::from(c.height()));
    let q = vp.to_screen(p);
    egui::pos2(c.min.x + q.x as f32, c.min.y + q.y as f32)
}

/// Alt-drag draws a box: let go, the map zooms in to it, and the whole box shows between the
/// location filter bar and the toolbar; without Alt the same drag pans.
#[test]
fn an_alt_drag_box_zooms_the_map_to_it() {
    let (mut h, _) = demo();
    view(&mut h, 50.0, 1.0, 5.0);
    let s = state(&mut h);
    let c = canvas(&s);
    // a tall box, so the height limits the zoom
    let (a, b) = (c.center() + egui::vec2(-40.0, -150.0), c.center() + egui::vec2(60.0, 150.0));
    let (pa, pb) = (place_at(&s, a), place_at(&s, b));
    h.app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    drag(&mut h, a, b);
    h.app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    frames(&mut h, 2);
    let after = state(&mut h);
    let zoom = after["zoom"].as_f64().unwrap();
    assert!(zoom > 5.5, "zoomed in: {zoom}");
    let below = widget(&h, "map:filterBar").map_or(c.top(), |r| r.bottom());
    let above = widget(&h, "map:fit").expect("the toolbar's Fit button").top();
    for corner in [screen_at(&after, pa), screen_at(&after, pb)] {
        assert!(corner.y >= below - 1.0 && corner.y <= above + 1.0 && c.x_range().contains(corner.x), "{corner:?} shows ({below}..{above})");
    }
    // a plain drag pans: the zoom stays
    drag(&mut h, c.center(), c.center() + egui::vec2(50.0, 0.0));
    assert!((state(&mut h)["zoom"].as_f64().unwrap() - zoom).abs() < 1e-9);
}

/// Given a cluster of three photos, When its hover card's next button is clicked twice and previous
/// once, Then the card shows the third, then the second photo ("n of 3"); the card stays while the
/// pointer is on it, closes when it leaves, and the clicks select nothing.
#[test]
fn a_clusters_hover_card_steps_through_its_photos() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    let selected = h.app.session.selection.ids.clone();
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    h.app.synthetic.push(egui::Event::PointerMoved(pin));
    frames(&mut h, 3);
    let s = state(&mut h);
    assert_eq!(s["hoverCard"]["index"], 0, "{}", s["hoverCard"]);
    let card: Vec<u64> = s["hoverCard"]["ids"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    assert_eq!(card.len(), 3);
    let press = |h: &mut Headless, id: &str| {
        let at = widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
        h.app.synthetic.push(egui::Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.app.synthetic.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
        }
        frames(h, 2);
    };
    press(&mut h, "icon:map:hoverThumb:next");
    press(&mut h, "icon:map:hoverThumb:next");
    let s = state(&mut h);
    assert_eq!((s["hoverCard"]["index"].as_u64(), s["hoverPhoto"].as_u64()), (Some(2), Some(card[2])), "the third: {s}");
    press(&mut h, "icon:map:hoverThumb:prev");
    assert_eq!(state(&mut h)["hoverPhoto"].as_u64(), Some(card[1]));
    assert_eq!(h.app.session.selection.ids, selected, "the card's buttons select nothing");
    // its pins hidden (H): the card closes though the pointer is still on it
    h.app.run("map.showPins", json!({"on": false})).unwrap();
    frames(&mut h, 3);
    assert!(state(&mut h)["hoverCard"].is_null(), "no pin, no card");
    h.app.run("map.showPins", json!({"on": true})).unwrap();
    // the pointer leaves: the card closes
    let away = canvas(&state(&mut h)).left_bottom() + egui::vec2(40.0, -80.0);
    h.app.synthetic.push(egui::Event::PointerMoved(away));
    frames(&mut h, 3);
    assert!(state(&mut h)["hoverCard"].is_null());
    // without the pointer (automation): map.hoverCard opens it on a photo's pin, steps, closes
    let s = h.app.run("map.hoverCard", json!({"photo": card[1]})).unwrap();
    assert_eq!(s["hoverCard"]["index"], 1);
    frames(&mut h, 3);
    assert_eq!(state(&mut h)["hoverPhoto"].as_u64(), Some(card[1]), "drawn and kept open with the pointer away");
    h.app.run("map.hoverCard", json!({"step": -2})).unwrap();
    frames(&mut h, 2);
    assert_eq!(state(&mut h)["hoverPhoto"].as_u64(), Some(card[2]), "steps wrap around");
    assert!(state(&mut h)["hoverCard"]["index"] == 2);
    // any whole step wraps (no overflow): i64::MAX ≡ 1 (mod 3)
    let s = h.app.run("map.hoverCard", json!({"step": i64::MAX})).unwrap();
    assert_eq!(s["hoverCard"]["index"], 0);
    h.app.run("map.hoverCard", json!({"close": true})).unwrap();
    frames(&mut h, 2);
    assert!(state(&mut h)["hoverCard"].is_null());
    assert!(h.app.run("map.hoverCard", json!({"step": 1})).is_err(), "nothing to step");
    assert!(h.app.run("map.hoverCard", json!({"photo": 987_654_321})).is_err(), "no such pin");
    // a refused step opens no card
    assert!(h.app.run("map.hoverCard", json!({"photo": card[1], "step": "bad"})).is_err());
    assert!(h.app.ui.map.hover_card.is_none(), "the refused request left the card closed");
}

/// Given a card held (`map.hoverCard`) on a group's photo, When zooming in splits the group, Then the
/// card stays open and held on that photo, now on its own pin.
#[test]
fn a_held_card_follows_its_photo_when_zoom_splits_the_group() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": [ids[0]], "lat": 46.2, "lon": 6.15})).unwrap();
    h.app.run("photo.setGps", json!({"ids": [ids[1]], "lat": 46.21, "lon": 6.16})).unwrap();
    view(&mut h, 46.205, 6.155, 3.0);
    assert!(ids_of(&pin_of(&state(&mut h), ids[1])).contains(&ids[0]), "one group at a low zoom");
    h.app.run("map.hoverCard", json!({"photo": ids[1]})).unwrap();
    frames(&mut h, 3);
    assert_eq!(state(&mut h)["hoverPhoto"].as_u64(), Some(ids[1]));
    view(&mut h, 46.205, 6.155, 14.0);
    let s = state(&mut h);
    assert!(!ids_of(&pin_of(&s, ids[1])).contains(&ids[0]), "split: {s}");
    assert_eq!(s["hoverPhoto"].as_u64(), Some(ids[1]), "the card stays on its photo: {}", s["hoverCard"]);
    assert!(h.app.ui.map.hover_card.as_ref().is_some_and(|c| c.held), "and stays held");
}

/// A focused group shows its hover card, and Shift+← / Shift+→ step through its photos (wrapping)
/// while the focus stays on the group.
#[test]
fn a_focused_group_steps_its_card_by_keyboard() {
    let (mut h, _) = demo();
    view(&mut h, 45.0, -36.0, 3.0);
    let s = state(&mut h);
    let group = pins(&s).into_iter().find(|p| p["count"].as_u64() > Some(1)).expect("a group of photos");
    let focus = crate::panels::map::pin_focus_id(group["ids"][0].as_u64().unwrap());
    h.view.ctx.memory_mut(|m| m.request_focus(focus));
    frames(&mut h, 3);
    let index = |h: &mut Headless| state(h)["hoverCard"]["index"].as_u64();
    assert_eq!(index(&mut h), Some(0), "the focused group's card");
    let step = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k, "shift": true}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    step(&mut h, "ArrowRight");
    assert_eq!(index(&mut h), Some(1), "Shift+→ steps on");
    step(&mut h, "ArrowLeft");
    step(&mut h, "ArrowLeft");
    assert_eq!(index(&mut h), group["count"].as_u64().map(|n| n - 1), "Shift+← wraps to the last photo");
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(focus), "the focus stays on the group");
    // selected (Return), the group keeps its card and still steps
    let r = h.request("ui.key", json!({"key": "Enter"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h, 3);
    let before = index(&mut h);
    step(&mut h, "ArrowRight");
    assert!(before.is_some() && index(&mut h) != before, "Shift+→ steps after Return: {before:?}");
}

/// Given a cluster's card, When its Next button is clicked, Then the frame of the click reports the
/// photo it drew as the card's own (the one stepped to shows from the next frame).
#[test]
fn a_card_reports_the_photo_it_drew_on_the_frame_of_a_click() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    h.app.synthetic.push(egui::Event::PointerMoved(pin));
    frames(&mut h, 3);
    let next = widget(&h, "icon:map:hoverThumb:next").expect("the card's Next button").center();
    press(&mut h, next, true);
    press(&mut h, next, false);
    let shown = |s: &Value| {
        let index = s["hoverCard"]["index"].as_u64().and_then(|i| usize::try_from(i).ok());
        index.and_then(|i| s["hoverCard"]["ids"].get(i)).and_then(Value::as_u64)
    };
    let s = state(&mut h);
    assert_eq!(shown(&s), s["hoverPhoto"].as_u64(), "the card's photo is the one drawn: {s}");
    let first = s["hoverPhoto"].as_u64();
    frames(&mut h, 2);
    let s = state(&mut h);
    assert!(shown(&s) == s["hoverPhoto"].as_u64() && s["hoverPhoto"].as_u64() != first, "then the next one: {s}");
}

/// Given a focused group and the pointer on another pin, When Shift+→ is pressed twice, Then the
/// second press goes on from the photo the first one showed.
#[test]
fn a_focused_group_steps_on_from_its_photo_under_another_pins_card() {
    let (mut h, _) = demo();
    view(&mut h, 45.0, -36.0, 3.0);
    let s = state(&mut h);
    let group = pins(&s).into_iter().find(|p| p["count"].as_u64() > Some(1)).expect("a group of photos");
    let other = pins(&s).into_iter().find(|p| p["ids"] != group["ids"] && canvas(&s).contains(xy(p))).expect("another pin");
    h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::map::pin_focus_id(group["ids"][0].as_u64().unwrap())));
    h.app.synthetic.push(egui::Event::PointerMoved(xy(&other)));
    frames(&mut h, 3);
    let mut shown = Vec::new();
    for _ in 0..2 {
        for pressed in [true, false] {
            let modifiers = egui::Modifiers::SHIFT;
            h.app.synthetic.push(egui::Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed, repeat: false, modifiers });
            h.step();
            if pressed {
                shown.push(state(&mut h)["hoverPhoto"].as_u64());
            }
        }
        frames(&mut h, 3);
        assert_eq!(state(&mut h)["hoverCard"]["ids"], other["ids"], "the pointer's card again");
    }
    let in_group = |p: &Option<u64>| ids_of(&group).iter().any(|id| Some(*id) == *p);
    assert!(shown.iter().all(in_group) && shown[0] != shown[1], "each press steps the group's own card: {shown:?}");
}

/// Given a single photo's pin being moved, When Hide Pins takes effect before it is let go, Then the
/// move is dropped: the photo keeps its position and no undo step is added.
#[test]
fn hiding_pins_while_a_pin_is_moved_drops_the_move() {
    let (mut h, ids) = demo();
    view(&mut h, 48.857, 2.32, 14.0);
    let from = xy(&pin_of(&state(&mut h), ids[0]));
    let to = from + egui::vec2(90.0, 50.0);
    let steps = h.app.session.undo.len();
    press(&mut h, from, true);
    glide(&mut h, from, to);
    assert_eq!(state(&mut h)["movingPin"]["id"], ids[0], "the pin is being moved");
    h.app.run("map.showPins", json!({"on": false})).unwrap();
    frames(&mut h, 1);
    press(&mut h, to, false);
    frames(&mut h, 2);
    assert_eq!(gps(&h, ids[0]), Some(PLACES[0]), "the hidden pin's photo kept its position");
    assert_eq!(h.app.session.undo.len(), steps, "no undo step");
}

/// Lock Markers: Add GPS Coordinates to Selected Photos places only the selected photos that have
/// no position yet; a photo already on the map keeps its place, and the menu says how many it left.
#[test]
fn lock_markers_leaves_placed_photos_alone_when_adding_gps() {
    let (mut h, _) = demo();
    view(&mut h, 48.8584, 2.2945, 16.0);
    let all = ids_all(&mut h);
    let placed = *all.iter().find(|id| gps(&h, **id).is_some()).expect("a placed photo");
    let untagged = *all.iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    let before = gps(&h, placed);
    h.app.run("library.select", json!({"ids": [placed, untagged]})).unwrap();
    h.app.ui.map.locked = true;
    frames(&mut h, 3);
    let s = state(&mut h);
    let at = canvas(&s).center() + egui::vec2(120.0, 80.0);
    let want = place_at(&s, at);
    menu_pick(&mut h, at, "addGps");
    assert_eq!(gps(&h, placed), before, "the placed photo keeps its position");
    assert!(gps(&h, untagged).is_some_and(|g| close(g, want)), "the untagged photo is placed");
}

/// Lock Markers holds for Photo ▸ Metadata ▸ Paste Coordinates too (`map.pasteCoordinates` without ids), not
/// only for the map's menu.
#[test]
fn lock_markers_leaves_placed_photos_alone_when_pasting_coordinates() {
    let (mut h, _) = demo();
    let all = ids_all(&mut h);
    let placed = *all.iter().find(|id| gps(&h, **id).is_some()).expect("a placed photo");
    let untagged = *all.iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    let before = gps(&h, placed);
    h.app.ui.map.copied_gps = Some((10.0, 20.0));
    h.app.ui.map.locked = true;
    h.app.run("library.select", json!({"ids": [placed, untagged]})).unwrap();
    h.app.run("map.pasteCoordinates", json!({})).unwrap();
    assert_eq!(gps(&h, placed), before, "the placed photo keeps its position");
    assert_eq!(gps(&h, untagged), Some((10.0, 20.0)), "the untagged photo is placed");
    h.app.run("library.select", json!({"ids": [placed]})).unwrap();
    assert!(h.app.run("map.pasteCoordinates", json!({})).is_err(), "nothing to place is said");
}

/// `"ids": null` is no ids: the lock still applies.
#[test]
fn a_null_ids_pastes_coordinates_like_no_ids_under_lock_markers() {
    let (mut h, _) = demo();
    let all = ids_all(&mut h);
    let placed = *all.iter().find(|id| gps(&h, **id).is_some()).expect("a placed photo");
    let untagged = *all.iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    let before = gps(&h, placed);
    h.app.ui.map.copied_gps = Some((10.0, 20.0));
    h.app.ui.map.locked = true;
    h.app.run("library.select", json!({"ids": [placed, untagged]})).unwrap();
    h.app.run("map.pasteCoordinates", json!({"ids": null})).unwrap();
    assert_eq!(gps(&h, placed), before, "the placed photo keeps its position");
    assert_eq!(gps(&h, untagged), Some((10.0, 20.0)), "the untagged photo is placed");
}

/// Given a group pin with the keyboard focus (its card open), When Tab is pressed again and again,
/// Then the focus goes on to the map's other controls (the search field among them), as from a
/// single pin: the card's buttons, which go with the pin's focus, are not in the way.
#[test]
fn tab_from_a_focused_group_reaches_the_maps_controls() {
    let (mut h, ids) = demo();
    // a group of three, the only pin in view
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    let s = state(&mut h);
    let group = pins(&s).into_iter().find(|p| p["count"].as_u64() > Some(1)).expect("a group of photos");
    h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::map::pin_focus_id(group["ids"][0].as_u64().unwrap())));
    frames(&mut h, 3);
    assert!(state(&mut h)["hoverCard"].is_object(), "the focused group's card");
    for _ in 0..60 {
        let r = h.request("ui.key", json!({"key": "Tab"}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{r}");
        frames(&mut h, 2);
        if crate::text_field::focused(&h.view.ctx, "map:search") {
            return;
        }
    }
    panic!("Tab from the group never reached the search field");
}

/// Given a group's hover card open under the pointer, When the card is double-clicked or
/// right-clicked, Then the map under it neither zooms nor opens its menu: the card takes the pointer.
#[test]
fn the_hover_card_takes_the_pointer() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    h.app.synthetic.push(egui::Event::PointerMoved(pin));
    frames(&mut h, 3);
    let card = widget(&h, "map:hoverThumb").expect("the card").center();
    h.app.synthetic.push(egui::Event::PointerMoved(card));
    frames(&mut h, 2);
    let zoom = state(&mut h)["zoom"].as_f64().unwrap();
    for _ in 0..2 {
        press(&mut h, card, true);
        press(&mut h, card, false);
    }
    frames(&mut h, 2);
    assert!((state(&mut h)["zoom"].as_f64().unwrap() - zoom).abs() < 1e-9, "a double-click on the card doesn't zoom the map");
    button(&mut h, card, egui::PointerButton::Secondary, true);
    button(&mut h, card, egui::PointerButton::Secondary, false);
    frames(&mut h, 2);
    assert!(widget(&h, "map:pinMenu:addGps").is_none(), "no map menu from the card");
}

/// A group's hover card takes the pointer: a right-click on it opens no map menu, a pin under it isn't
/// hovered, and Tab goes past it; near the top of the map it opens below its pin, clear of the filter bar,
/// with its buttons reachable; and it doesn't outlast the Map view.
#[test]
fn the_hover_card_takes_the_pointer_sits_clear_of_the_filter_bar_and_closes_with_the_view() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    // the group 100 points under the top of the map
    let s = state(&mut h);
    let c = canvas(&s);
    let low = place_at(&s, egui::pos2(c.center().x, c.bottom() - 100.0));
    view(&mut h, low.lat, low.lon, 8.0);
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    assert!(pin.y - c.top() < 120.0, "the group is near the top: {pin:?}");
    h.app.synthetic.push(egui::Event::PointerMoved(pin));
    frames(&mut h, 3);
    let card = widget(&h, "map:hoverThumb").expect("the card is drawn");
    let bar = widget(&h, "map:filterBar").expect("the filter bar");
    assert!(card.top() >= bar.bottom() - 0.5 && card.top() > pin.y, "below its pin, under the filter bar: {card:?} {bar:?} {pin:?}");
    // its Next button is reachable
    let next = widget(&h, "icon:map:hoverThumb:next").expect("Next").center();
    h.app.synthetic.push(egui::Event::PointerMoved(next));
    frames(&mut h, 2);
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton {
            pos: next,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    frames(&mut h, 2);
    assert_eq!(state(&mut h)["hoverCard"]["index"], 1, "the card stepped and stayed");
    // a right-click on the card isn't the map's
    let on_card = card.center();
    button(&mut h, on_card, egui::PointerButton::Secondary, true);
    button(&mut h, on_card, egui::PointerButton::Secondary, false);
    frames(&mut h, 3);
    assert!(widget(&h, "map:pinMenu:addGps").is_none(), "no map menu from the card");
    // the Map view left: the card goes
    h.app.run("view.photoGrid", json!({})).unwrap();
    frames(&mut h, 3);
    assert!(state(&mut h)["hoverCard"].is_null(), "no card without the Map view");
}

/// The wheel on a group's hover card doesn't zoom the map, and a pin lying under the card doesn't take the
/// card over.
#[test]
fn a_pin_and_the_wheel_under_the_hover_card_are_the_cards() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    let group = ids_of(&pin_of(&state(&mut h), ids[0]));
    let pin = xy(&pin_of(&state(&mut h), ids[0]));
    h.app.synthetic.push(egui::Event::PointerMoved(pin));
    frames(&mut h, 3);
    let card = widget(&h, "map:hoverThumb").expect("the card is drawn");
    // a one-photo pin under the card's middle
    let under = card.center();
    let at = place_at(&state(&mut h), under);
    h.app.run("photo.setGps", json!({"ids": [ids[3]], "lat": at.lat, "lon": at.lon})).unwrap();
    frames(&mut h, 2);
    h.app.synthetic.push(egui::Event::PointerMoved(under));
    frames(&mut h, 3);
    let s = state(&mut h);
    let mut card_ids: Vec<u64> = s["hoverCard"]["ids"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    card_ids.sort_unstable();
    assert_eq!(card_ids, group, "the pin under the card didn't replace it: {s}");
    // the wheel on the card
    let zoom = s["zoom"].as_f64().unwrap();
    h.app.synthetic.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 80.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    });
    frames(&mut h, 3);
    assert_eq!(state(&mut h)["zoom"].as_f64(), Some(zoom), "the wheel on the card doesn't zoom the map");
}

/// Return on a focused single pin opens its loupe, though the pin's focus card was drawn the frame before.
#[test]
fn return_on_a_focused_single_pin_opens_its_loupe() {
    let (mut h, ids) = demo();
    view(&mut h, PLACES[5].0, PLACES[5].1, 8.0);
    h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::map::pin_focus_id(ids[5])));
    frames(&mut h, 3);
    assert!(widget(&h, "map:hoverThumb").is_some(), "the focused pin shows its preview");
    let r = h.request("ui.key", json!({"key": "Enter"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h, 6);
    assert!(h.painted_text().iter().any(|text| text == "Open in Detail"), "the loupe is drawn");
    assert!(widget(&h, "map:hoverThumb").is_none(), "its card gave way");
}

/// `map.hoverCard` checks every parameter before it changes anything.
#[test]
fn map_hover_card_validates_all_its_parameters_first() {
    let (mut h, ids) = demo();
    h.app.run("photo.setGps", json!({"ids": &ids[..3], "lat": 46.2, "lon": 6.15})).unwrap();
    view(&mut h, 46.2, 6.15, 8.0);
    assert!(h.app.run("map.hoverCard", json!({"close": "yes"})).is_err(), "a `close` that isn't true or false");
    assert!(h.app.run("map.hoverCard", json!({"photo": ids[0], "step": "one"})).is_err());
    frames(&mut h, 2);
    assert!(state(&mut h)["hoverCard"].is_null(), "the bad `step` opened no card");
    assert!(h.app.run("map.hoverCard", json!({"photo": null, "step": null, "close": null})).is_ok(), "null is absent");
    let s = h.app.run("map.hoverCard", json!({"photo": ids[0], "step": 1, "close": false})).unwrap();
    assert_eq!(s["hoverCard"]["index"], 1, "opened, then stepped");
}

/// Lock Markers and no selection, only an active photo without a position: Paste Coordinates
/// places it (as without the lock), not "every selected photo already has a position".
#[test]
fn lock_markers_pastes_coordinates_to_the_active_photo_alone() {
    let (mut h, _) = demo();
    let all = ids_all(&mut h);
    let untagged = *all.iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    h.app.ui.map.copied_gps = Some((10.0, 20.0));
    h.app.ui.map.locked = true;
    h.app.session.selection.ids.clear();
    h.app.session.selection.active = Some(PhotoId(untagged));
    h.app.run("map.pasteCoordinates", json!({})).unwrap();
    assert_eq!(gps(&h, untagged), Some((10.0, 20.0)));
}

/// Given copied coordinates and no selection, only an active photo without a position, Then Photo ▸
/// Metadata ▸ Paste Coordinates and the empty map's Paste Coordinates are offered and place it (the
/// commands fall back to the active photo); with no photo at all they are not offered.
#[test]
fn paste_coordinates_is_offered_for_the_active_photo_alone() {
    let (mut h, _) = demo();
    view(&mut h, 48.8584, 2.2945, 16.0);
    let untagged = *ids_all(&mut h).iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    h.app.ui.map.copied_gps = Some((10.0, 20.0));
    h.app.session.selection.ids.clear();
    h.app.session.selection.active = Some(PhotoId(untagged));
    frames(&mut h, 3);
    assert!(crate::menus::ui_enabled(&h.app, "map.pasteCoordinates"), "Photo ▸ Metadata ▸ Paste Coordinates");
    let at = canvas(&state(&mut h)).center() + egui::vec2(-150.0, -120.0);
    menu_pick(&mut h, at, "pasteCoordinates");
    assert_eq!(gps(&h, untagged), Some((10.0, 20.0)), "the map's menu pasted on the active photo");
    h.app.session.selection.active = None;
    assert!(!crate::menus::ui_enabled(&h.app, "map.pasteCoordinates"), "nothing to paste on");
}

/// Given copied coordinates and a Show Map approval, When `ui.set` changes something else, Then
/// both stay (they aren't saved, so rebuilding the state from its saved form must not drop them).
#[test]
fn ui_set_keeps_copied_coordinates_and_map_approvals() {
    let (mut h, ids) = demo();
    let untagged = *ids_all(&mut h).iter().find(|id| gps(&h, **id).is_none()).expect("an untagged photo");
    h.app.run("map.copyCoordinates", json!({"id": ids[0]})).unwrap();
    h.app.ui.map.incomplete_shown = true;
    let r = h.request("ui.set", json!({}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"map": {"locked": true}}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.map.locked, "the saved field changed");
    assert!(h.app.ui.map.incomplete_shown, "the approval stays");
    h.app.run("map.pasteCoordinates", json!({"ids": [untagged]})).unwrap();
    assert_eq!(gps(&h, untagged), Some(PLACES[0]), "the copied position stays");
}

#[test]
fn a_release_over_a_floating_panel_changes_no_position() {
    let (mut h, ids) = demo();
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [600, 500, 300, 200]})).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let over = egui::pos2(750.0, 600.0);
    assert!(canvas(&s).contains(over) && crate::docking::floating_frame_at(&h.view.ctx, over), "the panel is over the map: {s}");
    let before = gps(&h, ids[0]);
    let steps = h.app.session.undo.len();

    // a moved pin
    drag(&mut h, xy(&pin_of(&s, ids[0])), over);
    assert_eq!((gps(&h, ids[0]), h.app.session.undo.len()), (before, steps), "the pin");

    // a photo carried from the filmstrip
    let thumb = widget(&h, &format!("film:{}", ids[0])).expect("the thumbnail").center();
    drag(&mut h, thumb, over);
    assert_eq!((gps(&h, ids[0]), h.app.session.undo.len()), (before, steps), "the photo");

    // a saved location's centre handle
    let id = h.app.run("map.location.new", json!({"name": "Here"})).unwrap()["id"].as_u64().unwrap();
    h.app.run("map.location.show", json!({"id": id})).unwrap();
    frames(&mut h, 3);
    let drawn = |h: &mut Headless| state(h)["locations"].as_array().and_then(|l| l.iter().find(|l| l["id"] == id)).cloned().unwrap();
    let handle = xy(&drawn(&mut h));
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, handle), "the handle is beside the panel: {handle:?}");
    let saved = |h: &mut Headless| h.app.session.execute("map.locations", &json!({})).unwrap()["locations"].clone();
    let before = saved(&mut h);
    drag(&mut h, handle, over);
    assert_eq!(saved(&mut h), before, "the location");
}

/// A minimized window shows its title row and strip only, while its saved rect keeps the expanded height: the map
/// below the strip takes the release.
#[test]
fn a_minimized_floating_panel_covers_only_what_it_draws() {
    let (mut h, ids) = demo();
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [600, 500, 300, 200]})).unwrap();
    h.app.run("ui.dock", json!({"action": {"SetMinimized": {"panel": "library", "minimized": true}}})).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let title = egui::pos2(750.0, 508.0);
    let below = egui::pos2(750.0, 650.0);
    assert!(canvas(&s).contains(title) && canvas(&s).contains(below), "both points are on the map: {s}");
    assert!(crate::docking::floating_frame_at(&h.view.ctx, title), "the title row covers the map");
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, below), "nothing is drawn below the strip");
    let before = gps(&h, ids[0]);
    let steps = h.app.session.undo.len();
    let thumb = widget(&h, &format!("film:{}", ids[0])).expect("the thumbnail").center();
    drag(&mut h, thumb, title);
    assert_eq!((gps(&h, ids[0]), h.app.session.undo.len()), (before, steps), "the title row takes nothing");
    drag(&mut h, thumb, below);
    assert_ne!(gps(&h, ids[0]), before, "the map below the strip takes the photo");
}

/// A window collapsed to icons shows a narrow column at its saved rect's edge, not the expanded rect.
#[test]
fn a_collapsed_floating_panel_covers_only_what_it_draws() {
    let (mut h, ids) = demo();
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [600, 300, 300, 450]})).unwrap();
    h.app.run("ui.dock", json!({"action": {"SetIconic": {"panel": "library", "iconic": true}}})).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    // the column hangs from the saved rect's right edge (x 600 + 300), nearer the window's edge than its left one
    let (icons, beside, below, under) = (egui::pos2(880.0, 320.0), egui::pos2(750.0, 320.0), egui::pos2(750.0, 650.0), egui::pos2(880.0, 650.0));
    assert!([icons, beside, below, under].iter().all(|&p| canvas(&s).contains(p)), "the points are on the map: {s}");
    assert!(crate::docking::floating_frame_at(&h.view.ctx, icons), "the icons cover the map where they are drawn");
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, beside), "nothing is drawn at the saved rect's far edge");
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, below), "nothing is drawn below the icons");
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, under), "nothing is drawn under the icon column");
    let before = gps(&h, ids[0]);
    let steps = h.app.session.undo.len();
    let thumb = widget(&h, &format!("film:{}", ids[0])).expect("the thumbnail").center();
    drag(&mut h, thumb, icons);
    assert_eq!((gps(&h, ids[0]), h.app.session.undo.len()), (before, steps), "the icons take nothing");
    drag(&mut h, thumb, below);
    assert_ne!(gps(&h, ids[0]), before, "the map below the icons takes the photo");
}

#[test]
fn a_floating_panel_covers_the_map_where_it_is_drawn() {
    let (mut h, ids) = demo();
    // saved smaller than the Library's minimum size, so it is drawn larger than its saved rect
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [600, 500, 150, 100]})).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    let s = state(&mut h);
    let over = egui::pos2(775.0, 580.0);
    assert!(canvas(&s).contains(over) && crate::docking::floating_frame_at(&h.view.ctx, over), "the panel is over the map: {s}");
    let before = gps(&h, ids[0]);
    let steps = h.app.session.undo.len();
    let thumb = widget(&h, &format!("film:{}", ids[0])).expect("the thumbnail").center();
    drag(&mut h, thumb, over);
    assert_eq!((gps(&h, ids[0]), h.app.session.undo.len()), (before, steps), "the photo");
}

/// Carries the first photo from the filmstrip over `at`, runs the `ui.dock` command between two passes and lets go in
/// the first pass that draws its layout. Returns whether the photo's position changed.
fn release_in_the_pass_of(h: &mut Headless, id: u64, at: Pos2, command: Value) -> bool {
    let before = gps(h, id);
    let thumb = widget(h, &format!("film:{id}")).expect("the thumbnail").center();
    press(h, thumb, true);
    glide(h, thumb, at);
    h.app.run("ui.dock", command).unwrap();
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    frames(h, 3);
    gps(h, id) != before
}

/// A command between passes minimizes or restores a floating panel while a photo is carried: the release in the first
/// pass that draws the new layout is measured against that layout, not the one before it.
#[test]
fn a_release_in_the_pass_that_minimizes_or_restores_a_panel_follows_what_is_drawn() {
    let minimize = |on: bool| json!({"action": {"SetMinimized": {"panel": "library", "minimized": on}}});
    let float = json!({"operation": "float", "panel": "library", "rect": [600, 500, 300, 200]});
    let below = egui::pos2(750.0, 650.0);

    // expanded, then minimized: the strip leaves the map below it free
    let (mut h, ids) = demo();
    h.app.run("ui.dock", float.clone()).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    assert!(crate::docking::floating_frame_at(&h.view.ctx, below), "the expanded panel covers the point");
    assert!(release_in_the_pass_of(&mut h, ids[0], below, minimize(true)), "the map takes what the minimized panel uncovers");

    // minimized, then restored: the point is covered again
    let (mut h, ids) = demo();
    h.app.run("ui.dock", float).unwrap();
    h.app.run("ui.dock", minimize(true)).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, below), "the minimized panel leaves the point free");
    let steps = h.app.session.undo.len();
    assert!(!release_in_the_pass_of(&mut h, ids[0], below, minimize(false)), "the restored panel covers the point");
    assert_eq!(h.app.session.undo.len(), steps, "no undo step");
}

/// The same for a panel collapsed to icons or expanded again.
#[test]
fn a_release_in_the_pass_that_collapses_or_expands_a_panel_follows_what_is_drawn() {
    let iconic = |on: bool| json!({"action": {"SetIconic": {"panel": "library", "iconic": on}}});
    let float = json!({"operation": "float", "panel": "library", "rect": [600, 300, 300, 450]});
    let below = egui::pos2(880.0, 650.0);

    let (mut h, ids) = demo();
    h.app.run("ui.dock", float.clone()).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    assert!(crate::docking::floating_frame_at(&h.view.ctx, below), "the expanded panel covers the point");
    assert!(release_in_the_pass_of(&mut h, ids[0], below, iconic(true)), "the map takes what the collapsed panel uncovers");

    let (mut h, ids) = demo();
    h.app.run("ui.dock", float).unwrap();
    h.app.run("ui.dock", iconic(true)).unwrap();
    view(&mut h, 48.857, 2.32, 14.0);
    assert!(!crate::docking::floating_frame_at(&h.view.ctx, below), "the collapsed panel leaves the point free");
    // the expanded Library may take the photo itself (an album row); the map under it takes none
    assert!(!release_in_the_pass_of(&mut h, ids[0], below, iconic(false)), "the expanded panel covers the point");
}
