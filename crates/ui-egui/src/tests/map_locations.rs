//! Saved locations on the Map view (LRC-MAP-LOCATIONS): the list with counts of the photos in
//! view, `+` at the map's centre or around the selected photos, Go To, the checkbox selecting a
//! location's photos, circles drawn on the map, the active one's centre and radius handles (and Lock
//! Markers keeping them), Delete… asking first, and the Info panel hiding the map of a photo inside a
//! private location until Show Map. The map is never online in tests.

use egui::Pos2;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

/// Paris ×3, London ×2, New York ×1 on the demo library's first six photos.
const PLACES: [(f64, f64); 6] =
    [(48.8584, 2.2945), (48.8606, 2.3376), (48.8530, 2.3499), (51.5007, -0.1246), (51.5081, -0.0759), (40.7484, -73.9857)];

fn demo(size: [f32; 2]) -> (Headless, Vec<u64>) {
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() }), size, 1.0);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(6).map(|p| p.0).collect();
    for (id, (lat, lon)) in ids.iter().zip(PLACES) {
        h.app.run("photo.setGps", json!({"ids": [id], "lat": lat, "lon": lon})).unwrap();
    }
    h.app.run("view.map", json!({})).unwrap();
    h.app.run("map.setView", json!({"lat": 48.857, "lon": 2.32, "zoom": 12})).unwrap();
    frames(&mut h, 4);
    (h, ids)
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

fn click(h: &mut Headless, at: Pos2, button: egui::PointerButton) {
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    frames(h, 2);
}

fn drag(h: &mut Headless, a: Pos2, b: Pos2) {
    press_and_move(h, a, b);
    release(h, b);
}

/// The first half of [`drag`]: pressed at `a` and carried to `b`, not released.
fn press_and_move(h: &mut Headless, a: Pos2, b: Pos2) {
    h.app.synthetic.push(egui::Event::PointerMoved(a));
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: a,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    for i in 1..=10 {
        h.app.synthetic.push(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 10.0)));
        h.step();
    }
}

fn release(h: &mut Headless, b: Pos2) {
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: b,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    frames(h, 2);
}

fn location(h: &mut Headless, id: u64) -> Value {
    h.app.session.execute("map.locations", &json!({})).unwrap()["locations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

fn drawn(s: &Value, id: u64) -> Value {
    s["locations"].as_array().unwrap().iter().find(|l| l["id"] == id).cloned().unwrap_or_else(|| panic!("location {id} drawn: {s}"))
}

#[test]
fn the_list_makes_shows_and_selects_locations() {
    let (mut h, ids) = demo([1300.0, 1000.0]);
    // + with nothing placed selected: at the map's centre, then renamed in place
    h.app.run("library.select", json!({"ids": []})).unwrap();
    let plus = widget(&h, "map:location:new").expect("+ in the list").center();
    click(&mut h, plus, egui::PointerButton::Primary);
    let first = h.app.session.map.locations.list().first().cloned().expect("a location");
    assert!((first.lat - 48.857).abs() < 0.01 && (first.lon - 2.32).abs() < 0.01, "{first:?}");
    assert!(h.app.ui.map.renaming.is_some(), "its name is offered for editing");
    h.request("ui.text", json!({"text": "Eiffel"}), std::time::Duration::from_secs(20));
    h.request("ui.key", json!({"key": "Enter"}), std::time::Duration::from_secs(20));
    frames(&mut h, 3);
    // (the text replaces the selected default name, or follows it)
    let name = location(&mut h, first.id)["name"].as_str().unwrap().to_string();
    assert!(name.ends_with("Eiffel"), "{name}");
    // a location around the selected photos (Paris's three)
    h.app.run("library.select", json!({"ids": &ids[..3]})).unwrap();
    let r = h.app.run("map.location.new", json!({"name": "Paris"})).unwrap();
    let paris = r["id"].as_u64().unwrap();
    assert_eq!(r["photos"], 3, "{r}");
    frames(&mut h, 3);
    // the list shows it with the photos in view inside it; circles are drawn
    assert!(widget(&h, &format!("map:location:{paris}")).is_some());
    let s = state(&mut h);
    assert_eq!(drawn(&s, paris)["active"], true, "the new one is the active one");
    // Go To from another view of the world
    h.app.run("map.setView", json!({"lat": 0, "lon": 100, "zoom": 6})).unwrap();
    frames(&mut h, 2);
    let at = widget(&h, &format!("map:location:{paris}")).unwrap().center();
    click(&mut h, at, egui::PointerButton::Primary);
    let s = state(&mut h);
    assert!((s["lat"].as_f64().unwrap() - 48.857).abs() < 0.05 && (s["lon"].as_f64().unwrap() - 2.33).abs() < 0.05, "{s}");
    // the checkbox selects the location's photos in view, and clears them
    h.app.run("library.select", json!({"ids": [ids[5]]})).unwrap();
    frames(&mut h, 2);
    let cb = widget(&h, &format!("map:location:check:{paris}")).unwrap().center();
    click(&mut h, cb, egui::PointerButton::Primary);
    let mut sel: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    sel.sort_unstable();
    let mut want = vec![ids[0], ids[1], ids[2], ids[5]];
    want.sort_unstable();
    assert_eq!(sel, want, "added to the selection");
    click(&mut h, cb, egui::PointerButton::Primary);
    assert_eq!(h.app.session.selection.ids.iter().map(|p| p.0).collect::<Vec<_>>(), vec![ids[5]]);
    // the commands
    h.app.run("map.location.select", json!({"id": paris})).unwrap();
    assert_eq!(h.app.session.selection.ids.len(), 3);
    assert!(h.app.run("map.location.show", json!({"id": 999})).is_err());
}

#[test]
fn the_active_locations_handles_move_it_unless_markers_are_locked() {
    let (mut h, _) = demo([1300.0, 1000.0]);
    let r = h.app.run("map.location.new", json!({"name": "Here"})).unwrap();
    let id = r["id"].as_u64().unwrap();
    h.app.run("library.select", json!({"ids": []})).unwrap();
    h.app.run("map.location.show", json!({"id": id})).unwrap();
    frames(&mut h, 3);
    let before = location(&mut h, id);
    let d = drawn(&state(&mut h), id);
    let (c, r_px) = (egui::pos2(d["x"].as_f64().unwrap() as f32, d["y"].as_f64().unwrap() as f32), d["radiusPx"].as_f64().unwrap() as f32);
    // the radius handle: twice as far
    drag(&mut h, egui::pos2(c.x + r_px, c.y), egui::pos2(c.x + 2.0 * r_px, c.y));
    let after = location(&mut h, id);
    let ratio = after["radius"].as_f64().unwrap() / before["radius"].as_f64().unwrap();
    assert!((ratio - 2.0).abs() < 0.1, "{before} → {after}");
    // the centre handle: moves it
    drag(&mut h, c, c + egui::vec2(80.0, 40.0));
    let moved = location(&mut h, id);
    assert!(
        moved["lat"].as_f64().unwrap() < before["lat"].as_f64().unwrap() && moved["lon"].as_f64().unwrap() > before["lon"].as_f64().unwrap(),
        "{moved}"
    );
    // Lock Markers keeps it: the drag pans instead
    h.app.run("map.lockMarkers", json!({"on": true})).unwrap();
    frames(&mut h, 2);
    let d = drawn(&state(&mut h), id);
    let c = egui::pos2(d["x"].as_f64().unwrap() as f32, d["y"].as_f64().unwrap() as f32);
    drag(&mut h, c, c + egui::vec2(60.0, 0.0));
    assert_eq!(location(&mut h, id)["lat"], moved["lat"]);
    assert_eq!(location(&mut h, id)["lon"], moved["lon"]);
}

#[test]
fn delete_asks_first_and_private_hides_the_info_panel_map() {
    let (mut h, ids) = demo([1400.0, 1800.0]);
    // nothing selected: at the map's centre (48.857, 2.32), a kilometre round
    h.app.run("library.select", json!({"ids": []})).unwrap();
    let r = h.app.run("map.location.new", json!({"name": "Home"})).unwrap();
    let id = r["id"].as_u64().unwrap();
    frames(&mut h, 3);
    // Private from the row's menu
    let row = widget(&h, &format!("map:location:{id}")).unwrap().center();
    click(&mut h, row, egui::PointerButton::Secondary);
    let private = widget(&h, "map:location:menu:private").expect("the row's menu").center();
    click(&mut h, private, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, id)["private"], true);
    // a photo inside it: the Info panel shows no map until Show Map
    h.app.run("photo.setGps", json!({"ids": [ids[0]], "lat": 48.857, "lon": 2.32})).unwrap();
    h.app.run("library.select", json!({"ids": [ids[0]]})).unwrap();
    h.app.run("panel.info", json!({})).unwrap();
    frames(&mut h, 4);
    assert!(widget(&h, "info:miniMap").is_none(), "hidden inside a private location");
    let show = widget(&h, "button:showPrivateMap").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    frames(&mut h, 2);
    assert!(widget(&h, "info:miniMap").is_some(), "shown when asked");
    // moved into another private location, it asks again; back in the first, it doesn't
    h.app.run("map.location.add", json!({"name": "Cabin", "lat": 45.0, "lon": 6.0, "radius": 1000.0, "private": true})).unwrap();
    h.app.run("photo.setGps", json!({"ids": [ids[0]], "lat": 45.0, "lon": 6.0})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "info:miniMap").is_none(), "another private location: hidden again");
    h.app.run("photo.setGps", json!({"ids": [ids[0]], "lat": 48.857, "lon": 2.32})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "info:miniMap").is_some(), "the location already shown");
    // Delete… asks first; Delete removes it
    let row = widget(&h, &format!("map:location:{id}")).unwrap().center();
    click(&mut h, row, egui::PointerButton::Secondary);
    let del = widget(&h, "map:location:menu:delete").expect("Delete… in the menu").center();
    click(&mut h, del, egui::PointerButton::Primary);
    assert!(!location(&mut h, id).is_null(), "nothing deleted before the confirmation");
    let yes = widget(&h, "map:location:confirmDelete").expect("the confirmation").center();
    click(&mut h, yes, egui::PointerButton::Primary);
    assert!(location(&mut h, id).is_null());
    // a new private place where the deleted one was asks again: the approval was for that location
    let cabin = h.app.run("map.locations", json!({})).unwrap()["locations"][0]["id"].as_u64().unwrap();
    h.app.run("map.location.remove", json!({"id": cabin})).unwrap();
    let flat = h.app.run("map.location.add", json!({"name": "Flat", "lat": 48.8572, "lon": 2.3203, "radius": 1000.0, "private": true})).unwrap();
    assert_ne!(flat["id"].as_u64(), Some(id), "a deleted location's id isn't given out again");
    frames(&mut h, 3);
    assert!(widget(&h, "info:miniMap").is_none(), "hidden: Show Map was for another place");
}

/// The Map view is gated like the Info panel's map: centred inside a private location (Show Map not
/// yet asked) it fetches no tiles and says so; panning out of it, or Show Map, ends that, and the approval is
/// for that location only.
#[test]
fn a_map_view_centred_in_a_private_location_asks_before_it_shows_tiles() {
    let (mut h, _) = demo([1400.0, 1000.0]);
    h.app.run("library.select", json!({"ids": []})).unwrap();
    // a kilometre round the map's centre
    let id = h.app.run("map.location.new", json!({"name": "Home"})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "map:privateNote").is_none(), "a public location asks nothing");
    h.app.run("map.location.update", json!({"id": id, "private": true})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "map:privateNote").is_some(), "a view inside a private location says so");
    assert!(widget(&h, "button:showPrivateMapView").is_some(), "and offers Show Map");
    // out of it: nothing to ask
    h.app.run("map.setView", json!({"lat": 51.5, "lon": -0.12, "zoom": 12})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "map:privateNote").is_none(), "centred elsewhere");
    // back in it: asks again; Show Map ends it
    h.app.run("map.setView", json!({"lat": 48.857, "lon": 2.32, "zoom": 12})).unwrap();
    frames(&mut h, 3);
    let show = widget(&h, "button:showPrivateMapView").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    frames(&mut h, 2);
    assert!(widget(&h, "map:privateNote").is_none(), "shown when asked");
    // another private location asks again
    h.app.run("map.location.add", json!({"name": "Cabin", "lat": 45.0, "lon": 6.0, "radius": 1000.0, "private": true})).unwrap();
    h.app.run("map.setView", json!({"lat": 45.0, "lon": 6.0, "zoom": 12})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "map:privateNote").is_some(), "the approval was for Home, not Cabin");
}

/// Location ids start at 1 in every library: opening another one forgets the Map view's
/// saved-location state, so library B's location 3 doesn't inherit A's Delete… confirmation.
#[test]
fn opening_another_library_forgets_the_saved_location_state() {
    let dir = std::env::temp_dir().join(format!("lc-ui-map-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (mut h, _) = demo([1200.0, 1000.0]);
    let id = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33})).unwrap()["id"].as_u64().unwrap();
    let m = &mut h.app.ui.map;
    m.active_location = Some(id);
    m.confirm_delete = Some(id);
    m.renaming = Some((id, "Home".into()));
    m.active_pin_photo = Some(lightcraft_catalog::PhotoId(1));
    m.private_view_shown.push((id, 1, 2));
    // photos carried from the filmstrip when the library changes (their ids are this library's)
    h.app.ui.dragging_photos = Some(vec![1]);
    let r = h.app.run("app.openLibrary", json!({"path": dir.join("second").to_string_lossy()}));
    assert!(r.is_ok(), "{r:?}");
    assert!(h.app.ui.dragging_photos.is_none(), "the carried photos are let go: no saved location of the new library takes them");
    let m = &h.app.ui.map;
    assert!(m.active_location.is_none() && m.confirm_delete.is_none() && m.renaming.is_none() && m.active_pin_photo.is_none());
    assert!(m.private_view_shown.is_empty(), "the Map view's Show Map approvals are for the library they were given in");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a location row carried in library A, When library B (with the same ids) is opened and the
/// row is let go over B's folder, Then B's location stays where it was.
#[test]
fn a_row_carried_into_another_library_moves_nothing_there() {
    let dir = std::env::temp_dir().join(format!("lc-ui-map-row-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (mut h, _) = demo([1200.0, 1000.0]);
    let add = |h: &mut Headless| {
        let folder = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
        let home = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33})).unwrap()["id"].as_u64().unwrap();
        frames(h, 3);
        (folder, home)
    };
    let (_, home) = add(&mut h);
    let at = widget(&h, &format!("map:location:{home}")).expect("Home listed").center();
    press_and_move(&mut h, at, at + egui::vec2(30.0, 0.0));
    let r = h.app.run("app.openLibrary", json!({"path": dir.join("second").to_string_lossy()}));
    assert!(r.is_ok(), "{r:?}");
    let (folder, same) = add(&mut h);
    assert_eq!(same, home, "the other library's location has the same id");
    let onto = widget(&h, &format!("map:folder:{folder}")).expect("Trips listed").center();
    h.app.synthetic.push(egui::Event::PointerMoved(onto));
    h.step();
    release(&mut h, onto);
    assert_eq!(folder_of(&h, same), None, "the row carried from the other library moved nothing");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

fn folder_of(h: &Headless, location: u64) -> Option<u64> {
    h.app.session.map.locations.get(location).and_then(|l| l.folder)
}

/// Given Europe ▸ France ▸ Paris and Europe ▸ London, When Europe is closed, Then nothing inside it
/// is listed until it is opened again (the state saved with the folder); its checkbox selects the
/// photos of every location inside it, at any depth.
#[test]
fn folders_open_and_close_and_their_checkbox_selects_every_location_inside() {
    let (mut h, ids) = demo([1200.0, 1000.0]);
    let europe = h.app.run("map.folder.add", json!({"name": "Europe"})).unwrap()["id"].as_u64().unwrap();
    let france = h.app.run("map.folder.add", json!({"name": "France", "parent": europe})).unwrap()["id"].as_u64().unwrap();
    let paris = h.app.run("map.location.add", json!({"name": "Paris", "lat": 48.857, "lon": 2.33, "radius": 3000, "folder": france})).unwrap()["id"]
        .as_u64()
        .unwrap();
    let london =
        h.app.run("map.location.add", json!({"name": "London", "lat": 51.505, "lon": -0.1, "radius": 5000, "folder": europe})).unwrap()["id"]
            .as_u64()
            .unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, &format!("map:location:{paris}")).is_some(), "an open folder lists what it holds");
    let toggle = widget(&h, &format!("icon:map:folder:toggle:{europe}")).expect("Europe's disclosure button").center();
    click(&mut h, toggle, egui::PointerButton::Primary);
    assert!(widget(&h, &format!("map:folder:{france}")).is_none() && widget(&h, &format!("map:location:{london}")).is_none(), "closed");
    assert_eq!(h.app.session.map.locations.folder(europe).map(|f| f.open), Some(false), "kept with the folder");
    click(&mut h, toggle, egui::PointerButton::Primary);
    assert!(widget(&h, &format!("map:location:{paris}")).is_some(), "open again");
    // Europe's checkbox: the photos of Paris (in France) and London
    h.app.run("library.select", json!({"ids": []})).unwrap();
    frames(&mut h, 2);
    let cb = widget(&h, &format!("map:folder:check:{europe}")).unwrap().center();
    click(&mut h, cb, egui::PointerButton::Primary);
    let mut sel: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    sel.sort_unstable();
    let mut want = ids[..5].to_vec();
    want.sort_unstable();
    assert_eq!(sel, want, "Paris's three and London's two");
    click(&mut h, cb, egui::PointerButton::Primary);
    assert!(h.app.session.selection.ids.is_empty(), "and cleared");
}

/// A location dragged onto a folder goes into it, dragged onto the list's header back to the top
/// level; the right-click menu's Move To does the same; a folder dropped on itself stays put.
#[test]
fn rows_move_into_folders_by_drag_and_drop_or_move_to() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    let home = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let row = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} listed")).center();
    let (from, onto) = (row(&h, &format!("map:location:{home}")), row(&h, &format!("map:folder:{trips}")));
    drag(&mut h, from, onto);
    assert_eq!(folder_of(&h, home), Some(trips), "dropped on the folder");
    let (from, onto) = (row(&h, &format!("map:location:{home}")), row(&h, "map:locations:header"));
    drag(&mut h, from, onto);
    assert_eq!(folder_of(&h, home), None, "dropped on the header: the top level");
    // Move To ▸ Trips from the row's menu
    let at = row(&h, &format!("map:location:{home}"));
    click(&mut h, at, egui::PointerButton::Secondary);
    let move_to = row(&h, "map:menu:moveTo");
    h.app.synthetic.push(egui::Event::PointerMoved(move_to));
    frames(&mut h, 3);
    let at = row(&h, &format!("map:move:{trips}"));
    click(&mut h, at, egui::PointerButton::Primary);
    assert_eq!(folder_of(&h, home), Some(trips), "moved from the menu");
    // a folder dropped on itself: the drag starts, and letting go does nothing (no write, no toast)
    let before = (h.app.session.map.locations.folders().to_vec(), h.app.session.map.locations.list().to_vec());
    let revision = h.app.session.map.locations.revision();
    h.app.ui.toast = None;
    let at = row(&h, &format!("map:folder:{trips}"));
    let onto = at + egui::vec2(30.0, 0.0);
    press_and_move(&mut h, at, onto);
    let carried = egui::DragAndDrop::payload::<(u64, crate::panels::map::locations::Moving)>(&h.view.ctx);
    assert_eq!(carried.map(|p| p.1), Some(crate::panels::map::locations::Moving::Folder(trips)), "the folder is being dragged");
    release(&mut h, onto);
    assert!(h.app.ui.toast.is_none(), "no error: {:?}", h.app.ui.toast);
    assert_eq!(h.app.session.map.locations.revision(), revision, "nothing was written");
    let after = (h.app.session.map.locations.folders().to_vec(), h.app.session.map.locations.list().to_vec());
    assert_eq!(after, before, "the tree is unchanged");
}

/// Given a folder picked inside a closed folder, both closed, When `+` makes a location, Then it
/// goes into the picked folder and both open, so the new row is listed with its name to edit.
#[test]
fn a_new_location_in_a_closed_folder_opens_it_to_be_named() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let outer = h.app.run("map.folder.add", json!({"name": "Outer"})).unwrap()["id"].as_u64().unwrap();
    let inner = h.app.run("map.folder.add", json!({"name": "Inner", "parent": outer})).unwrap()["id"].as_u64().unwrap();
    for id in [inner, outer] {
        h.app.run("map.folder.update", json!({"id": id, "open": false})).unwrap();
    }
    h.app.ui.map.active_folder = Some(inner);
    h.app.run("library.select", json!({"ids": []})).unwrap();
    frames(&mut h, 3);
    let plus = widget(&h, "map:location:new").unwrap().center();
    click(&mut h, plus, egui::PointerButton::Primary);
    let made = h.app.ui.map.active_location.expect("a location was made");
    assert_eq!(folder_of(&h, made), Some(inner));
    let open = |id| h.app.session.map.locations.folder(id).is_some_and(|f| f.open);
    assert!(open(inner) && open(outer), "the folders above it opened");
    assert!(h.app.ui.map.renaming.as_ref().is_some_and(|(id, _)| *id == made), "named in place");
}

/// Given a saved location's row with the keyboard focus, When the Menu key is pressed, Then its menu
/// opens (as a right-click does), and Tab and Return reach and run Rename…; Shift+F10 opens it too.
#[test]
fn a_saved_location_rows_menu_opens_by_keyboard() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.renaming = None;
    frames(&mut h, 3);
    let key = |h: &mut Headless, k: &str, shift: bool| {
        let r = h.request("ui.key", json!({"key": k, "shift": shift}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    let focused_on = |h: &Headless, w: &str| {
        let focused = h.view.ctx.memory(|m| m.focused()).and_then(|f| h.view.ctx.read_response(f)).map(|r| r.rect.center());
        widget(h, w).zip(focused).is_some_and(|(r, c)| r.contains(c))
    };
    let focus_row = |h: &mut Headless, w: &str| {
        let id = crate::control::widget_hit(&h.app, w).expect("the row is registered").id;
        h.view.ctx.memory_mut(|m| m.request_focus(id));
        frames(h, 2);
        assert!(focused_on(h, w), "{w} has the focus");
    };
    let tab_to = |h: &mut Headless, w: &str| {
        for _ in 0..80 {
            if focused_on(h, w) {
                return;
            }
            key(h, "Tab", false);
        }
        panic!("Tab never reached {w}");
    };
    let row = format!("map:location:{spot}");
    focus_row(&mut h, &row);
    assert!(widget(&h, "map:location:menu:rename").is_none(), "no menu yet");
    key(&mut h, "Menu", false);
    assert!(widget(&h, "map:location:menu:rename").is_some(), "the Menu key opens the row's menu");
    tab_to(&mut h, "map:location:menu:rename");
    key(&mut h, "Enter", false);
    assert_eq!(h.app.ui.map.renaming.as_ref().map(|(id, _)| *id), Some(spot), "Rename… ran from the keyboard");
    key(&mut h, "Escape", false);
    h.app.ui.map.renaming = None;
    frames(&mut h, 2);
    focus_row(&mut h, &row);
    key(&mut h, "F10", true);
    assert!(widget(&h, "map:location:menu:rename").is_some(), "Shift+F10 opens it too");
}

/// Given two photos selected in the filmstrip, When they are dragged onto a saved location's row,
/// Then both get its centre in one undo step; a folder row, or a row under a floating panel, takes nothing.
#[test]
fn photos_dropped_on_a_location_row_get_its_centre() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    let rome = h.app.run("map.location.add", json!({"name": "Rome", "lat": 41.9, "lon": 12.5, "radius": 2000})).unwrap()["id"].as_u64().unwrap();
    let v: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    let (a, b, c) = (v[0], v[1], v[2]);
    h.app.run("library.select", json!({"ids": [a, b]})).unwrap();
    frames(&mut h, 4);
    let gps = |h: &Headless, id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).and_then(|p| p.meta.gps);
    let row = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let steps = h.app.session.undo.len();
    let (from, onto) = (row(&h, &format!("film:{a}")), row(&h, &format!("map:location:{rome}")));
    drag(&mut h, from, onto);
    assert_eq!((gps(&h, a), gps(&h, b)), (Some((41.9, 12.5)), Some((41.9, 12.5))), "both at the location's centre");
    assert_eq!(h.app.session.undo.len(), steps + 1, "one undo step");
    assert!(h.app.ui.dragging_photos.is_none(), "the drag ended");
    // a folder isn't a place
    h.app.run("library.select", json!({"ids": [c]})).unwrap();
    frames(&mut h, 3);
    let before = gps(&h, c);
    let (from, onto) = (row(&h, &format!("film:{c}")), row(&h, &format!("map:folder:{trips}")));
    drag(&mut h, from, onto);
    assert_eq!(gps(&h, c), before, "dropped on a folder: unchanged");
    // nor is a location's row that a floating panel covers, also one that holds the whole row
    let onto = row(&h, &format!("map:location:{rome}"));
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [onto.x - 100.0, onto.y - 60.0, 300, 200]})).unwrap();
    frames(&mut h, 4);
    // floating the panel moved the layout: float it again around the row where it is now
    let moved = row(&h, &format!("map:location:{rome}"));
    h.app.run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [moved.x - 100.0, moved.y - 60.0, 300, 200]})).unwrap();
    frames(&mut h, 4);
    let rect = widget(&h, &format!("map:location:{rome}")).expect("the row is drawn");
    let onto = rect.center();
    assert!(
        [rect.left_top(), rect.right_top(), rect.left_bottom(), rect.right_bottom()]
            .iter()
            .all(|&p| crate::docking::floating_window_at(&h.view.ctx, p)),
        "the panel holds the whole row {rect:?}"
    );
    let from = row(&h, &format!("film:{c}"));
    drag(&mut h, from, onto);
    assert_eq!(gps(&h, c), before, "dropped on the panel over the row: unchanged");
}

/// Given a saved location, When its menu's Edit Radius… takes "2" in miles, Then its radius is
/// 2 miles in metres; the unit is remembered, and a radius out of range is refused with the editor
/// left open.
#[test]
fn edit_radius_takes_a_number_in_the_unit_picked() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let home = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33, "radius": 1000})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let radius = |h: &mut Headless| location(h, home)["radius"].as_f64().unwrap();
    let typed = |h: &mut Headless, text: &str| {
        let field = at(h, "field:locationRadius");
        click(h, field, egui::PointerButton::Primary);
        h.request("ui.key", json!({"key": "A", "cmd": true}), std::time::Duration::from_secs(20));
        h.request("ui.text", json!({"text": text}), std::time::Duration::from_secs(20));
        frames(h, 2);
    };
    let open = |h: &mut Headless| {
        let row = at(h, &format!("map:location:{home}"));
        click(h, row, egui::PointerButton::Secondary);
        let item = at(h, "map:location:menu:radius");
        click(h, item, egui::PointerButton::Primary);
    };
    open(&mut h);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("1"), "shown in km first");
    typed(&mut h, "2");
    let unit = at(&h, "dropdown:map:radiusUnit");
    click(&mut h, unit, egui::PointerButton::Primary);
    let mi = at(&h, "map:radiusUnit:mi");
    click(&mut h, mi, egui::PointerButton::Primary);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert!((radius(&mut h) - 3218.688).abs() < 0.01, "2 mi: {}", radius(&mut h));
    assert!(h.app.ui.map.editing_radius.is_none(), "applied: the editor closes");
    // the unit stays: shown in miles next time; past 1000 km is refused and the editor stays open
    open(&mut h);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("2"));
    typed(&mut h, "700");
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert!((radius(&mut h) - 3218.688).abs() < 0.01, "refused: unchanged");
    assert!(h.app.ui.map.editing_radius.is_some(), "the editor stays open to correct it");
}

/// Given a 1 m location shown in miles (rounded to "0.001"), When Apply is pressed unedited, Then the
/// radius stays 1 m.
#[test]
fn edit_radius_applied_unedited_keeps_the_radius() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let tiny = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.radius_unit = "mi".into();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{tiny}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:radius");
    click(&mut h, item, egui::PointerButton::Primary);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, tiny)["radius"].as_f64(), Some(1.0));
    assert!(h.app.ui.map.editing_radius.is_none());
}

/// Given an album of two placed photos, When the Map view's Albums section is opened and the album
/// clicked, Then the map shows only those two photos as pins.
#[test]
fn an_album_picked_in_the_map_view_becomes_the_pins() {
    // (tall enough to list every demo album without scrolling)
    let (mut h, ids) = demo([1200.0, 1400.0]);
    h.app.run("library.select", json!({"ids": [ids[0], ids[3]]})).unwrap();
    let album = h.app.run("album.create", json!({"name": "Trip", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    h.app.run("map.fit", json!({})).unwrap();
    frames(&mut h, 3);
    assert_eq!(state(&mut h)["withGps"], 6, "the whole library first");
    let toggle = widget(&h, "icon:map:albums:toggle").expect("the Albums header").center();
    click(&mut h, toggle, egui::PointerButton::Primary);
    assert!(h.app.ui.map.albums_open, "opened");
    let row =
        widget(&h, &format!("source:album:{album}")).or_else(|| widget(&h, &format!("label:album:{album}"))).expect("the album listed").center();
    click(&mut h, row, egui::PointerButton::Primary);
    frames(&mut h, 3);
    let s = state(&mut h);
    assert_eq!(s["withGps"], 2, "the album's photos: {}", s["withGps"]);
    assert_eq!(h.app.run("map.showAlbums", json!({"on": false})).unwrap()["on"], false);
}

/// Given the Library sidebar shown left of the Map view and photo counts on, When the Map view's
/// Albums section lists an album whose name fits, Then the name is drawn whole there.
#[test]
fn the_map_views_album_rows_keep_a_fitting_name_beside_the_sidebar() {
    let (mut h, _) = demo([1200.0, 1400.0]);
    let name = "Summer Trip";
    h.app.run("album.create", json!({"name": name})).unwrap();
    h.app.ui.show_counts = true;
    h.app.ui.left_panel = true;
    h.app.run("map.showAlbums", json!({"on": true})).unwrap();
    frames(&mut h, 4);
    let sidebar = widget(&h, "panel:left_panel").expect("the sidebar is shown");
    let canvas = widget(&h, "map:canvas").expect("the map");
    let whole = h.view.painted_shapes().into_iter().any(|shape| match shape {
        egui::epaint::Shape::Text(t) if t.pos.x > sidebar.right() && t.pos.x < canvas.left() => {
            let drawn: String = t.galley.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).collect();
            drawn == name
        }
        _ => false,
    });
    assert!(whole, "the album's name is drawn whole in the Map view's list");
}

/// Given the Library sidebar hidden, When an album is dragged onto a folder in the Map view's
/// Albums section, Then it moves into the folder (the drag is adopted without the sidebar).
#[test]
fn an_album_dragged_in_the_map_view_moves_without_the_sidebar() {
    let (mut h, _) = demo([1200.0, 1400.0]);
    let folder = h.app.run("album.create", json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let album = h.app.run("album.create", json!({"name": "Loose"})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.left_panel = false;
    h.app.run("map.showAlbums", json!({"on": true})).unwrap();
    frames(&mut h, 3);
    assert!(widget(&h, "panel:left_panel").is_none(), "the sidebar is hidden");
    let from = widget(&h, &format!("source:album:{album}")).expect("the album row").center();
    let to = widget(&h, &format!("source:folder:{folder}")).expect("the folder row").center();
    drag(&mut h, from, to);
    let parent = h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).and_then(|a| a.parent);
    assert_eq!(parent, Some(lightcraft_catalog::AlbumId(folder)), "the album went into the folder");
}

/// Given Europe holding France holding Paris, both closed, When the Europe row has the focus,
/// Then Right opens it and then goes into it, down to Paris, Enter goes to Paris, Left goes back
/// to France and closes it, Up reaches Europe, and F2 renames it: keys only.
#[test]
fn the_saved_locations_tree_works_by_keys() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let id = |v: Value| v["id"].as_u64().unwrap();
    let europe = id(h.app.run("map.folder.add", json!({"name": "Europe"})).unwrap());
    let france = id(h.app.run("map.folder.add", json!({"name": "France", "parent": europe})).unwrap());
    let paris = id(h.app.run("map.location.add", json!({"name": "Paris", "lat": 48.857, "lon": 2.35, "radius": 3000, "folder": france})).unwrap());
    for f in [europe, france] {
        h.app.run("map.folder.update", json!({"id": f, "open": false})).unwrap();
    }
    frames(&mut h, 3);
    let open = |h: &Headless, f: u64| h.app.session.map.locations.folder(f).is_some_and(|f| f.open);
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    // the focus on Europe's row, as Tab brings it there
    let rows: Vec<(String, egui::Id)> = h.view.ctx.data(|d| d.get_temp(crate::panels::map::locations::rows_focus_id())).expect("the rows' focus ids");
    let focus = rows.iter().find(|(name, _)| *name == format!("map:folder:{europe}")).expect("Europe listed").1;
    h.view.ctx.memory_mut(|m| m.request_focus(focus));
    frames(&mut h, 2);
    key(&mut h, "Right");
    assert!(open(&h, europe), "Right opens a closed folder");
    key(&mut h, "Right");
    key(&mut h, "Right");
    assert!(open(&h, france), "the second Right went to France, the third opened it");
    key(&mut h, "Right");
    key(&mut h, "Enter");
    assert_eq!(h.app.ui.map.active_location, Some(paris), "Enter on Paris goes to it");
    key(&mut h, "Left");
    key(&mut h, "Left");
    assert!(!open(&h, france), "Left from Paris went to France, the next closed it");
    key(&mut h, "Up");
    key(&mut h, "F2");
    assert_eq!(h.app.ui.map.renaming_folder.as_ref().map(|(f, _)| *f), Some(europe), "F2 renames the row with the focus");
}

/// Given a rename left open in a folder closed since (its field hidden), When F2 is pressed on
/// another folder, Then that folder's rename starts (the hidden draft does not swallow it).
#[test]
fn renaming_another_folder_starts_although_a_hidden_rename_was_open() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let id = |v: Value| v["id"].as_u64().unwrap();
    let europe = id(h.app.run("map.folder.add", json!({"name": "Europe"})).unwrap());
    let france = id(h.app.run("map.folder.add", json!({"name": "France", "parent": europe})).unwrap());
    let asia = id(h.app.run("map.folder.add", json!({"name": "Asia"})).unwrap());
    h.app.ui.map.renaming_folder = Some((france, "France".into()));
    h.app.run("map.folder.update", json!({"id": europe, "open": false})).unwrap();
    frames(&mut h, 3);
    let rows: Vec<(String, egui::Id)> = h.view.ctx.data(|d| d.get_temp(crate::panels::map::locations::rows_focus_id())).expect("the rows' focus ids");
    let focus = rows.iter().find(|(name, _)| *name == format!("map:folder:{asia}")).expect("Asia listed").1;
    h.view.ctx.memory_mut(|m| m.request_focus(focus));
    frames(&mut h, 2);
    let r = h.request("ui.key", json!({"key": "F2"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h, 3);
    assert_eq!(h.app.ui.map.renaming_folder.as_ref().map(|(f, _)| *f), Some(asia), "F2 renames the focused folder");
}

/// Given the focus on a top-level location under a closed folder, When the folder opens (rows are
/// drawn above the location), Then Return still goes to that location, not to a row drawn in its place.
#[test]
fn opening_a_folder_above_the_focused_row_keeps_the_focus_on_it() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let id = |v: Value| v["id"].as_u64().unwrap();
    let europe = id(h.app.run("map.folder.add", json!({"name": "Europe"})).unwrap());
    for i in 0..3 {
        h.app.run("map.location.add", json!({"name": format!("Inside {i}"), "lat": 48.0, "lon": 2.0, "folder": europe})).unwrap();
    }
    let home = id(h.app.run("map.location.add", json!({"name": "Home", "lat": 40.0, "lon": -3.0})).unwrap());
    h.app.run("map.folder.update", json!({"id": europe, "open": false})).unwrap();
    frames(&mut h, 3);
    let rows: Vec<(String, egui::Id)> = h.view.ctx.data(|d| d.get_temp(crate::panels::map::locations::rows_focus_id())).expect("the rows' focus ids");
    let focus = rows.iter().find(|(name, _)| *name == format!("map:location:{home}")).expect("Home listed").1;
    h.view.ctx.memory_mut(|m| m.request_focus(focus));
    frames(&mut h, 2);
    h.app.run("map.folder.update", json!({"id": europe, "open": true})).unwrap();
    frames(&mut h, 3);
    let r = h.request("ui.key", json!({"key": "Enter"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h, 3);
    assert_eq!(h.app.ui.map.active_location, Some(home), "Return acts on the row that had the focus");
}

/// Given a 1.5 km location in Edit Radius…, When the unit is switched to miles and Apply pressed
/// without typing, Then the field showed the same length in miles and the radius is unchanged.
#[test]
fn edit_radius_switching_the_unit_keeps_the_radius() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{spot}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:radius");
    click(&mut h, item, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("1.5"));
    let unit = at(&h, "dropdown:map:radiusUnit");
    click(&mut h, unit, egui::PointerButton::Primary);
    let mi = at(&h, "map:radiusUnit:mi");
    click(&mut h, mi, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("0.932"), "the field follows the unit");
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, spot)["radius"].as_f64(), Some(1500.0), "unchanged");
}

/// Given a 1.5 km location in Edit Radius…, When 0.932 is typed (what 1.5 km shows in miles) and
/// miles picked, Then Apply saves 0.932 miles: a typed number is read in the unit picked.
#[test]
fn edit_radius_reads_a_typed_number_in_the_unit_picked() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{spot}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:radius");
    click(&mut h, item, egui::PointerButton::Primary);
    // the field has the focus with its text selected: typing replaces it
    h.app.synthetic.push(egui::Event::Text("0.932".into()));
    frames(&mut h, 2);
    let unit = at(&h, "dropdown:map:radiusUnit");
    click(&mut h, unit, egui::PointerButton::Primary);
    let mi = at(&h, "map:radiusUnit:mi");
    click(&mut h, mi, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("0.932"), "the typed text stays");
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    let r = location(&mut h, spot)["radius"].as_f64().unwrap();
    assert!(r != 1500.0 && (r - 0.932 * 1609.344).abs() < 0.01, "0.932 mi saved: {r}");
}

/// Given more saved locations than the list shows, When photos are let go where a scrolled-out
/// row's rect lies (under the Albums section), Then no location takes them.
#[test]
fn photos_let_go_over_a_scrolled_out_location_row_are_not_placed() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let ids: Vec<u64> = (0..40)
        .map(|i| {
            h.app.run("map.location.add", json!({"name": format!("Place {i:02}"), "lat": 10.0 + f64::from(i), "lon": 5.0})).unwrap()["id"]
                .as_u64()
                .unwrap()
        })
        .collect();
    h.app.run("map.showAlbums", json!({"on": true})).unwrap();
    let photo = h.app.session.visible_cloned()[0].0;
    h.app.run("library.select", json!({"ids": [photo]})).unwrap();
    frames(&mut h, 4);
    let gps = |h: &Headless| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(photo)).and_then(|p| p.meta.gps);
    // (the drag works: let go on a visible row, the photo gets its centre)
    let first = widget(&h, &format!("map:location:{}", ids[0])).expect("the first row").center();
    let from = widget(&h, &format!("film:{photo}")).expect("the photo in the filmstrip").center();
    drag(&mut h, from, first);
    assert_eq!(gps(&h), Some((10.0, 5.0)), "a visible row takes the photo");
    let header = widget(&h, "icon:map:albums:toggle").expect("the Albums header").top();
    // a row the list scrolled out: its rect is registered, but below the list's visible part
    // (the first such row: it lies under the Albums section, inside the window)
    let hidden =
        ids.iter().find_map(|id| widget(&h, &format!("map:location:{id}")).filter(|r| r.top() > header + 4.0)).expect("a row below the list's end");
    let canvas = widget(&h, "map:canvas").expect("the map");
    assert!(hidden.center().y < canvas.bottom(), "the hidden row lies over the Albums section: {hidden:?}");
    drag(&mut h, from, hidden.center());
    assert_eq!(gps(&h), Some((10.0, 5.0)), "a hidden row takes nothing");
}

/// A long location or folder name is cut short inside the navigator panel (never over the map),
/// with the full name on hover; dragging the panel's edge widens it and the map gives way, and the
/// arrows do the same with the edge focused.
#[test]
fn long_names_stay_in_the_navigator_panel_and_its_edge_resizes_it() {
    let (mut h, _) = demo([1300.0, 1000.0]);
    let long = "A very long saved location name that would run far past the navigator panel onto the map";
    let id = h.app.run("map.location.new", json!({"name": long})).unwrap()["id"].as_u64().unwrap();
    let folder = h.app.session.execute("map.folder.add", &json!({"name": long})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let canvas = widget(&h, "map:canvas").expect("the map");
    for row in [format!("map:location:{id}"), format!("map:folder:{folder}")] {
        let r = widget(&h, &row).unwrap_or_else(|| panic!("{row} drawn"));
        assert!(r.right() <= canvas.left(), "{row} stays left of the map: {r:?} {canvas:?}");
    }
    // cut short in the row, in full on hover
    // (the glyphs drawn starting in the panel: an elided galley keeps the whole text in its job, and
    // the map labels the location's circle with its name)
    let whole = |h: &Headless| {
        h.view.painted_shapes().into_iter().any(|shape| match shape {
            egui::epaint::Shape::Text(t) if t.pos.x < canvas.left() => {
                let drawn: String = t.galley.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).filter(|c| !c.is_whitespace()).collect();
                drawn.contains(&long.replace(' ', ""))
            }
            _ => false,
        })
    };
    assert!(!whole(&h), "the rows show the name cut short");
    let t = std::time::Duration::from_secs(20);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": format!("map:location:{id}")}), t)["ok"], true);
    assert!(h.step_until(t, whole), "the hover shows the whole name");

    // the edge: a drag to the right widens the panel, the map narrows
    let edge = widget(&h, "map:navigator:resize").expect("the panel's edge").center();
    let before = state(&mut h)["navigatorWidth"].as_f64().unwrap();
    drag(&mut h, edge, edge + egui::vec2(80.0, 0.0));
    let wider = state(&mut h)["navigatorWidth"].as_f64().unwrap();
    assert!(wider > before, "{before} → {wider}");
    assert!(widget(&h, "map:canvas").unwrap().left() > canvas.left(), "the map gives way");
    // focused, Left narrows it again
    let handle = egui::Id::unique("map:navigator:resize");
    h.view.ctx.memory_mut(|m| m.request_focus(handle));
    frames(&mut h, 1);
    h.request("ui.key", json!({"key": "ArrowLeft"}), std::time::Duration::from_secs(20));
    frames(&mut h, 2);
    assert!(state(&mut h)["navigatorWidth"].as_f64().unwrap() < wider, "Left narrows it");
}

/// Given a location inside the deepest nesting of folders, When the navigator is at its narrowest,
/// Then the location's checkbox and name still start inside the panel, left of the map.
#[test]
fn a_deeply_nested_location_stays_in_sight_at_the_narrowest_navigator() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    h.app.run("map.navigatorWidth", json!({"width": 0})).unwrap();
    let mut parent: Option<u64> = None;
    for i in 0..lightcraft_engine::locations::MAX_DEPTH {
        parent = h.app.run("map.folder.add", json!({"name": format!("L{i}"), "parent": parent})).unwrap()["id"].as_u64();
    }
    let deep = h.app.run("map.location.add", json!({"name": "Deep", "lat": 48.86, "lon": 2.33, "folder": parent})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 4);
    let canvas = widget(&h, "map:canvas").expect("the map");
    for id in [format!("map:location:check:{deep}"), format!("map:location:{deep}")] {
        let r = widget(&h, &id).unwrap_or_else(|| panic!("{id} drawn"));
        assert!(r.left() < canvas.left(), "{id} starts in the panel: {r:?} {canvas:?}");
    }
    let check = widget(&h, &format!("map:location:check:{deep}")).unwrap();
    assert!(check.right() <= canvas.left(), "the checkbox is whole in the panel: {check:?} {canvas:?}");
}

/// Given the deepest folder renamed at the narrowest navigator, Then its name field ends in the
/// panel, left of the map.
#[test]
fn a_deeply_nested_folders_name_field_stays_in_the_narrowest_navigator() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    h.app.run("map.navigatorWidth", json!({"width": 0})).unwrap();
    let mut parent: Option<u64> = None;
    for i in 0..lightcraft_engine::locations::MAX_DEPTH {
        parent = h.app.run("map.folder.add", json!({"name": format!("L{i}"), "parent": parent})).unwrap()["id"].as_u64();
    }
    let deep = parent.expect("the deepest folder");
    h.app.ui.map.renaming_folder = Some((deep, "A long new name".into()));
    frames(&mut h, 4);
    let canvas = widget(&h, "map:canvas").expect("the map");
    // (one rename field is open at a time: its id is the kind's, not the row's)
    let field = widget(&h, "field:folderName").expect("the name field");
    assert!(field.right() <= canvas.left(), "the field ends in the panel: {field:?} {canvas:?}");
}

/// Given Edit Radius… open on a 1.5 km location, When the radius is changed elsewhere and Apply is
/// pressed without an edit, Then the newer radius stays.
#[test]
fn edit_radius_applied_unedited_keeps_a_radius_changed_meanwhile() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{spot}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:radius");
    click(&mut h, item, egui::PointerButton::Primary);
    h.app.run("map.location.update", json!({"id": spot, "radius": 2000})).unwrap();
    frames(&mut h, 2);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, spot)["radius"].as_f64(), Some(2000.0), "the newer radius is kept");
}

/// Given a 1.5 km location shown in miles ("0.932"), When that same text is typed over it, Then Apply
/// saves 0.932 miles: an edit counts even when it leaves the text as shown.
#[test]
fn edit_radius_typed_as_shown_is_an_edit() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.radius_unit = "mi".into();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{spot}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:radius");
    click(&mut h, item, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.editing_radius.as_ref().map(|(_, t)| t.as_str()), Some("0.932"));
    // the field has the focus with its text selected: typing replaces it
    h.app.synthetic.push(egui::Event::Text("0.932".into()));
    frames(&mut h, 2);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    let r = location(&mut h, spot)["radius"].as_f64().unwrap();
    assert!(r != 1500.0 && (r - 0.932 * 1609.344).abs() < 0.01, "0.932 mi saved: {r}");
}

/// Given the Untagged location filter (no placed photo is in view), When a folder's checkbox is
/// clicked, Then no photo the filter hides is selected; with no filter it selects them.
#[test]
fn a_folders_checkbox_selects_only_what_the_location_filter_leaves() {
    let (mut h, ids) = demo([1200.0, 1000.0]);
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    h.app.run("map.location.add", json!({"name": "Paris", "lat": 48.857, "lon": 2.33, "radius": 3000, "folder": trips})).unwrap();
    h.app.run("library.select", json!({"ids": []})).unwrap();
    h.app.run("map.locationFilter", json!({"mode": "untagged"})).unwrap();
    frames(&mut h, 3);
    let cb = widget(&h, &format!("map:folder:check:{trips}")).expect("the folder's checkbox").center();
    click(&mut h, cb, egui::PointerButton::Primary);
    let selected = |h: &Headless| h.app.session.selection.ids.iter().map(|p| p.0).collect::<Vec<_>>();
    assert!(ids[..3].iter().all(|id| !selected(&h).contains(id)), "hidden photos are not selected: {:?}", selected(&h));
    h.app.run("map.locationFilter", json!({"mode": "none"})).unwrap();
    frames(&mut h, 3);
    click(&mut h, cb, egui::PointerButton::Primary);
    assert!(ids[..3].iter().all(|id| selected(&h).contains(id)), "in view, they are: {:?}", selected(&h));
}

/// Given location A being renamed (text typed), When Rename… is chosen on location B, Then B's
/// rename opens and A's is left as a field left is (its name unchanged); choosing a folder's Rename…
/// then closes B's the same way: one rename field at a time, each kind with its own field.
#[test]
fn rename_on_another_row_keeps_the_open_one_and_opens_the_new_one() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let add = |h: &mut Headless, name: &str| {
        h.app.run("map.location.add", json!({"name": name, "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap()
    };
    let (a, b) = (add(&mut h, "Aaa"), add(&mut h, "Bbb"));
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.renaming = Some((a, "Typed".into()));
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let row = at(&h, &format!("map:location:{b}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:location:menu:rename");
    click(&mut h, item, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.renaming.as_ref().map(|(id, _)| *id), Some(b), "B's rename opened");
    assert_eq!(location(&mut h, a)["name"], "Aaa", "A's rename was left: its name is unchanged");
    let row = at(&h, &format!("map:folder:{trips}"));
    click(&mut h, row, egui::PointerButton::Secondary);
    let item = at(&h, "map:folder:menu:rename");
    click(&mut h, item, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.renaming_folder.as_ref().map(|(id, _)| *id), Some(trips), "the folder's rename opened");
    assert!(h.app.ui.map.renaming.is_none(), "B's closed: one field at a time");
}

/// Given F2 on a location's row, When Esc is pressed with the name untouched, Then the rename closes
/// and the row has the keyboard again.
#[test]
fn esc_on_an_untouched_rename_closes_it_and_the_row_takes_the_focus_back() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.renaming = None;
    frames(&mut h, 3);
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    let row_id = |h: &Headless| {
        let rows: Vec<(String, egui::Id)> = h.view.ctx.data(|d| d.get_temp(crate::panels::map::locations::rows_focus_id())).expect("the rows");
        rows.iter().find(|(n, _)| *n == format!("map:location:{spot}")).map(|r| r.1)
    };
    let id = row_id(&h).expect("the row listed");
    h.view.ctx.memory_mut(|m| m.request_focus(id));
    frames(&mut h, 2);
    key(&mut h, "F2");
    assert!(h.app.ui.map.renaming.is_some(), "F2 opened the rename");
    key(&mut h, "Escape");
    assert!(h.app.ui.map.renaming.is_none(), "Esc closed the untouched rename");
    assert_eq!(h.view.ctx.memory(|m| m.focused()), row_id(&h), "the row has the keyboard again");
}

/// Given Edit Radius… open on a 1.5 km location, When the radius changes by command and Apply is
/// pressed untouched, Then the new radius stays; "1,500" typed in metres is refused, not read as 1.5.
#[test]
fn edit_radius_keeps_a_radius_changed_while_open_and_refuses_a_thousands_comma() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let spot = h.app.run("map.location.add", json!({"name": "Spot", "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    let at = |h: &Headless, id: &str| widget(h, id).unwrap_or_else(|| panic!("{id} drawn")).center();
    let open = |h: &mut Headless| {
        let row = at(h, &format!("map:location:{spot}"));
        click(h, row, egui::PointerButton::Secondary);
        let item = at(h, "map:location:menu:radius");
        click(h, item, egui::PointerButton::Primary);
    };
    open(&mut h);
    h.app.run("map.location.update", json!({"id": spot, "radius": 3000})).unwrap();
    frames(&mut h, 2);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, spot)["radius"].as_f64(), Some(3000.0), "the radius set meanwhile stays");
    h.app.ui.map.radius_unit = "m".into();
    open(&mut h);
    h.app.synthetic.push(egui::Event::Text("1,500".into()));
    frames(&mut h, 2);
    let apply = at(&h, "map:location:radiusApply");
    click(&mut h, apply, egui::PointerButton::Primary);
    assert_eq!(location(&mut h, spot)["radius"].as_f64(), Some(3000.0), "1,500 isn't read as 1.5");
    assert!(h.app.ui.map.editing_radius.is_some(), "the editor stays open to correct it");
}

/// Given a location row's menu opened by Shift+F10, When Down is pressed, Then the focus does not
/// move to the next row under the open menu: the arrows are no longer the tree's.
#[test]
fn arrows_leave_the_tree_alone_while_a_rows_menu_is_open() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let add = |h: &mut Headless, name: &str| {
        h.app.run("map.location.add", json!({"name": name, "lat": 48.86, "lon": 2.33, "radius": 1500})).unwrap()["id"].as_u64().unwrap()
    };
    let (a, b) = (add(&mut h, "Aaa"), add(&mut h, "Bbb"));
    h.app.ui.map.renaming = None;
    frames(&mut h, 3);
    let key = |h: &mut Headless, k: &str, shift: bool| {
        let r = h.request("ui.key", json!({"key": k, "shift": shift}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{k}: {r}");
        frames(h, 3);
    };
    let row_id = |h: &Headless, id: u64| {
        let rows: Vec<(String, egui::Id)> = h.view.ctx.data(|d| d.get_temp(crate::panels::map::locations::rows_focus_id())).expect("the rows");
        rows.iter().find(|(n, _)| *n == format!("map:location:{id}")).map(|r| r.1)
    };
    let first = row_id(&h, a).expect("A listed");
    h.view.ctx.memory_mut(|m| m.request_focus(first));
    frames(&mut h, 2);
    key(&mut h, "F10", true);
    assert!(widget(&h, "map:location:menu:rename").is_some(), "the menu is open");
    key(&mut h, "ArrowDown", false);
    assert_ne!(h.view.ctx.memory(|m| m.focused()), row_id(&h, b), "Down didn't move along the tree under the menu");
}

/// Given no folder picked, When the folder button is clicked twice, Then both folders are made at
/// the top level (a new folder isn't picked); a folder picked by a click is unpicked by another.
#[test]
fn new_folders_stay_where_they_were_asked_and_a_picked_folder_unpicks() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let button = widget(&h, "icon:map:folder:new").expect("the folder button").center();
    for _ in 0..2 {
        click(&mut h, button, egui::PointerButton::Primary);
        h.app.ui.map.renaming_folder = None;
        frames(&mut h, 2);
    }
    let folders = h.app.session.map.locations.folders().to_vec();
    assert_eq!(folders.len(), 2);
    assert!(folders.iter().all(|f| f.parent.is_none()), "both at the top level: {folders:?}");
    let row = widget(&h, &format!("map:folder:{}", folders[0].id)).expect("the folder's row").center();
    click(&mut h, row, egui::PointerButton::Primary);
    assert_eq!(h.app.ui.map.active_folder, Some(folders[0].id), "picked");
    click(&mut h, row, egui::PointerButton::Primary);
    assert!(h.app.ui.map.active_folder.is_none(), "picked again: unpicked");
}

/// One rename at a time, each kind in its own field: a new folder named in place ends a
/// location's rename, and a new location ends a folder's.
#[test]
fn a_location_and_a_folder_are_never_renamed_at_once() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    h.app.run("library.select", json!({"ids": []})).unwrap();
    frames(&mut h, 2);
    let plus = widget(&h, "map:location:new").unwrap().center();
    click(&mut h, plus, egui::PointerButton::Primary);
    assert!(h.app.ui.map.renaming.is_some() && widget(&h, "field:locationName").is_some(), "the location is named in place");
    let button = widget(&h, "icon:map:folder:new").unwrap().center();
    click(&mut h, button, egui::PointerButton::Primary);
    assert!(h.app.ui.map.renaming_folder.is_some() && h.app.ui.map.renaming.is_none(), "the folder's rename ended the location's");
    assert!(widget(&h, "field:folderName").is_some() && widget(&h, "field:locationName").is_none(), "in the folder's own field");
    click(&mut h, plus, egui::PointerButton::Primary);
    assert!(h.app.ui.map.renaming.is_some() && h.app.ui.map.renaming_folder.is_none(), "and the other way round");
}

/// A slipped click (a short drag released on the folder it started on, or a row dropped where it
/// already is) does nothing: no error, no write.
#[test]
fn a_row_dropped_where_it_already_is_does_nothing() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    let home = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33, "folder": trips})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    h.app.ui.toast = None;
    let revision = h.app.session.map.locations.revision();
    let at = widget(&h, &format!("map:folder:{trips}")).unwrap().center();
    drag(&mut h, at, at + egui::vec2(10.0, 0.0));
    let from = widget(&h, &format!("map:location:{home}")).unwrap().center();
    let onto = widget(&h, &format!("map:folder:{trips}")).unwrap().center();
    drag(&mut h, from, onto);
    assert!(h.app.ui.toast.is_none(), "no error: {:?}", h.app.ui.toast);
    assert_eq!(h.app.session.map.locations.revision(), revision, "nothing was written");
}

/// A question to delete a folder goes with its row when the folder above it is closed (it is not
/// there again when that is opened), and only one question is asked at a time.
#[test]
fn a_delete_question_does_not_outlive_its_row() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let outer = h.app.run("map.folder.add", json!({"name": "Outer"})).unwrap()["id"].as_u64().unwrap();
    let inner = h.app.run("map.folder.add", json!({"name": "Inner", "parent": outer})).unwrap()["id"].as_u64().unwrap();
    let home = h.app.run("map.location.add", json!({"name": "Home", "lat": 48.86, "lon": 2.33})).unwrap()["id"].as_u64().unwrap();
    frames(&mut h, 3);
    h.app.ui.map.confirm_delete_folder = Some(inner);
    frames(&mut h, 2);
    assert!(widget(&h, "map:folder:confirmDelete").is_some());
    h.app.run("map.folder.update", json!({"id": outer, "open": false})).unwrap();
    frames(&mut h, 2);
    h.app.run("map.folder.update", json!({"id": outer, "open": true})).unwrap();
    frames(&mut h, 2);
    assert!(h.app.ui.map.confirm_delete_folder.is_none() && widget(&h, "map:folder:confirmDelete").is_none(), "gone with its row");
    // asking about a location ends a folder's question
    h.app.ui.map.confirm_delete_folder = Some(inner);
    frames(&mut h, 2);
    let at = widget(&h, &format!("map:location:{home}")).unwrap().center();
    click(&mut h, at, egui::PointerButton::Secondary);
    let delete = widget(&h, "map:location:menu:delete").unwrap().center();
    click(&mut h, delete, egui::PointerButton::Primary);
    assert!(h.app.ui.map.confirm_delete == Some(home) && h.app.ui.map.confirm_delete_folder.is_none());
}

/// A folder 16 levels down, and its delete question, stay inside the panel (not over the map).
#[test]
fn deeply_nested_rows_and_the_delete_question_stay_inside_the_panel() {
    let (mut h, _) = demo([1300.0, 900.0]);
    let mut parent = None;
    let mut deepest = 0;
    for level in 1..=16 {
        deepest = h.app.run("map.folder.add", json!({"name": format!("Level {level} with a long name"), "parent": parent})).unwrap()["id"]
            .as_u64()
            .unwrap();
        parent = Some(deepest);
    }
    frames(&mut h, 3);
    let right = widget(&h, "map:locations:header").unwrap().right();
    let row = widget(&h, &format!("map:folder:{deepest}")).expect("the deepest row is listed");
    assert!(row.right() <= right, "the row {row:?} ends inside the panel ({right})");
    h.app.ui.map.confirm_delete_folder = Some(deepest);
    frames(&mut h, 3);
    let ask = widget(&h, "map:folder:confirmDelete").expect("the question");
    assert!(ask.right() <= right, "Delete {ask:?} inside the panel ({right})");
}

/// New Location… (`map.location.new`) goes into the folder picked, as the list's `+` does.
#[test]
fn the_new_location_command_goes_into_the_picked_folder() {
    let (mut h, _) = demo([1200.0, 1000.0]);
    let trips = h.app.run("map.folder.add", json!({"name": "Trips"})).unwrap()["id"].as_u64().unwrap();
    h.app.ui.map.active_folder = Some(trips);
    h.app.run("library.select", json!({"ids": []})).unwrap();
    let made = h.app.run("map.location.new", json!({})).unwrap();
    assert_eq!(made["folder"], json!(trips));
}

/// A library at `dir` with a locations.json made by `make`, on the Map view.
fn library_with_locations(tag: &str, make: impl FnOnce(&std::path::Path)) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-ui-map-locations-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    make(&dir.join("locations.json"));
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(&dir, true).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 1000.0], 1.0);
    h.app.run("view.map", json!({})).unwrap();
    frames(&mut h, 4);
    (h, dir)
}

/// Keep This List is offered when entries of locations.json were left out, not when the file
/// couldn't be read at all (map.locations.confirm refuses that; reopening reads it again).
#[test]
fn keep_this_list_is_offered_only_when_it_can_work() {
    let (h, dir) = library_with_locations("dropped", |f| {
        std::fs::write(f, br#"{"version": 1, "locations": [{"id": 1, "name": "", "lat": 48.85, "lon": 2.35, "radius": 500}]}"#).unwrap();
    });
    assert!(h.app.session.map.locations.is_incomplete());
    assert!(widget(&h, "map:locations:confirm").is_some(), "entries left out: the list can be kept");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
    // a folder where the file should be: reading fails
    let (mut h, dir) = library_with_locations("unreadable", |f| std::fs::create_dir_all(f).unwrap());
    assert!(h.app.session.map.locations.is_incomplete());
    assert!(h.app.run("map.locations.confirm", json!({})).is_err(), "the list can't be kept");
    assert!(widget(&h, "map:locations:confirm").is_none(), "so no button offers it");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library whose locations.json lost an entry (the list is marked incomplete), with one photo in
/// Paris, tiles from `tiles` (a source of its own), in a window tall enough for the Info panel's map.
/// `more`: other entries of the list (JSON objects, each with a leading comma).
fn incomplete_with_tiles(tag: &str, tiles: std::sync::Arc<super::map_info::FakeTiles>, more: &str) -> (Headless, std::path::PathBuf, u64) {
    use lightcraft_engine::map::{TileService, TileSource};
    let dir = std::env::temp_dir().join(format!("lc-ui-map-incomplete-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("photos")).unwrap();
    let list = format!(r#"{{"version": 1, "locations": [{{"id": 1, "name": "", "lat": 48.85, "lon": 2.35, "radius": 500}}{more}]}}"#);
    std::fs::write(dir.join("locations.json"), list).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 64, height: 48, data: vec![[90, 120, 160, 255]; 64 * 48] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    let photo = dir.join("photos").join("flat.png");
    std::fs::write(&photo, png).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(&dir, true).unwrap();
    assert!(session.map.locations.is_incomplete());
    // the open's warning would cover the window (what is clicked here is the maps)
    assert!(!session.take_library_warnings().is_empty());
    let id = session.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    session.execute("photo.setGps", &json!({"ids": [id], "lat": 48.8584, "lon": 2.2945})).unwrap();
    let template = format!("https://{tag}.tiles.test/{{z}}/{{x}}/{{y}}.png");
    session.execute("map.tileSource", &json!({"id": tag, "urlTemplate": template, "attribution": "© Test tiles", "maxZoom": 19})).unwrap();
    let source = TileSource::custom(Some(tag), &template, Some("© Test tiles"), Some(19)).unwrap();
    session.map.set_service(TileService::with_transport(source, None, Some(tiles)).with_activity(Some(session.activity.clone())));
    let h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 1800.0], 1.0);
    (h, dir, id)
}

/// Draw frames until the fake server was asked for a tile.
fn wait_for_tiles(h: &mut Headless, tiles: &super::map_info::FakeTiles) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while tiles.urls.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < end, "no tile was ever asked for");
        frames(h, 2);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A location left out of locations.json may have been private: while the list is incomplete the Map
/// view fetches no tiles, wherever it is centred, until Show Map.
#[test]
fn an_incomplete_list_keeps_the_map_view_from_fetching_tiles_until_asked() {
    let tiles = super::map_info::fake();
    let (mut h, dir, _) = incomplete_with_tiles("view", tiles.clone(), "");
    h.app.run("view.map", json!({})).unwrap();
    h.app.run("map.setView", json!({"lat": 51.5, "lon": -0.12, "zoom": 12})).unwrap();
    frames(&mut h, 4);
    assert!(widget(&h, "map:privateNote").is_some(), "the view says why it shows no map");
    frames(&mut h, 4);
    assert!(tiles.urls.lock().unwrap().is_empty(), "no tile is asked for before Show Map");
    let show = widget(&h, "button:showPrivateMapView").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    wait_for_tiles(&mut h, &tiles);
    assert!(widget(&h, "map:privateNote").is_none(), "shown when asked");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Info panel's map asks the same while the list is incomplete.
#[test]
fn an_incomplete_list_keeps_the_info_panel_map_from_fetching_tiles_until_asked() {
    let tiles = super::map_info::fake();
    let (mut h, dir, id) = incomplete_with_tiles("info", tiles.clone(), "");
    h.app.run("library.select", json!({"ids": [id]})).unwrap();
    h.app.run("panel.info", json!({})).unwrap();
    frames(&mut h, 6);
    assert!(widget(&h, "info:miniMap").is_none(), "no map while the list is incomplete");
    assert!(tiles.urls.lock().unwrap().is_empty(), "no tile is asked for before Show Map");
    let show = widget(&h, "button:showPrivateMap").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    wait_for_tiles(&mut h, &tiles);
    assert!(widget(&h, "info:miniMap").is_some(), "shown when asked");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keep This List ends the question: the list is complete again, so the maps fetch tiles unasked.
#[test]
fn keep_this_list_lets_the_maps_fetch_tiles_again() {
    let tiles = super::map_info::fake();
    let (mut h, dir, id) = incomplete_with_tiles("kept", tiles.clone(), "");
    h.app.run("library.select", json!({"ids": [id]})).unwrap();
    h.app.run("view.map", json!({})).unwrap();
    h.app.run("map.setView", json!({"lat": 51.5, "lon": -0.12, "zoom": 12})).unwrap();
    frames(&mut h, 4);
    assert!(widget(&h, "map:privateNote").is_some(), "asks while the list is incomplete");
    let keep = widget(&h, "map:locations:confirm").expect("Keep This List").center();
    click(&mut h, keep, egui::PointerButton::Primary);
    assert!(!h.app.session.map.locations.is_incomplete());
    wait_for_tiles(&mut h, &tiles);
    assert!(widget(&h, "map:privateNote").is_none(), "the list is complete: nothing to ask");
    h.app.run("view.photoGrid", json!({})).unwrap();
    h.app.run("panel.info", json!({})).unwrap();
    frames(&mut h, 6);
    assert!(widget(&h, "info:miniMap").is_some() && widget(&h, "button:showPrivateMap").is_none(), "the Info panel doesn't ask either");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The private location the photo (and the view) is in, while the list is also incomplete.
const TOWER: &str = r#", {"id": 2, "name": "Tower", "lat": 48.8584, "lon": 2.2945, "radius": 500, "private": true}"#;

/// Given a photo inside a private location while the list is incomplete, When Show Map is clicked
/// once in the Info panel, Then its map shows: the one click answers both notes.
#[test]
fn one_show_map_in_the_info_panel_answers_a_private_location_and_an_incomplete_list() {
    let tiles = super::map_info::fake();
    let (mut h, dir, id) = incomplete_with_tiles("info-both", tiles.clone(), TOWER);
    assert!(h.app.session.map.locations.list().iter().any(|l| l.private), "the private location loaded");
    h.app.run("library.select", json!({"ids": [id]})).unwrap();
    h.app.run("panel.info", json!({})).unwrap();
    frames(&mut h, 6);
    let show = widget(&h, "button:showPrivateMap").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    frames(&mut h, 4);
    assert!(widget(&h, "button:showPrivateMap").is_none(), "nothing more to ask");
    wait_for_tiles(&mut h, &tiles);
    assert!(widget(&h, "info:miniMap").is_some(), "shown after one click");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the Map view centred inside the private location.
#[test]
fn one_show_map_in_the_map_view_answers_a_private_location_and_an_incomplete_list() {
    let tiles = super::map_info::fake();
    let (mut h, dir, _) = incomplete_with_tiles("view-both", tiles.clone(), TOWER);
    h.app.run("view.map", json!({})).unwrap();
    h.app.run("map.setView", json!({"lat": 48.8584, "lon": 2.2945, "zoom": 15})).unwrap();
    frames(&mut h, 4);
    let show = widget(&h, "button:showPrivateMapView").expect("Show Map").center();
    click(&mut h, show, egui::PointerButton::Primary);
    frames(&mut h, 4);
    assert!(widget(&h, "map:privateNote").is_none(), "nothing more to ask");
    wait_for_tiles(&mut h, &tiles);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
