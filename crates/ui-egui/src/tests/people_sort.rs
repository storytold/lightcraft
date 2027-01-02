//! The People view's Sort menu (`people.sort`): the Named People cards by the most photos, as before, or by name (issue
//! #2496).

use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::PeopleSort;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo(size: [f32; 2]) -> Headless {
    let services = Services { png: None, write_shared: Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, size, 1.0);
    h.settle(T);
    h
}

fn face(x: f64, name: &str) -> lightcraft_meta::Region {
    lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: x, y0: 0.2, x1: x + 0.25, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some(name.to_string()),
        description: None,
    }
}

fn set_faces(h: &mut Headless, id: PhotoId, regions: Vec<lightcraft_meta::Region>) {
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = regions;
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command} {params}: {r}");
    h.settle(SETTLE);
    h.step();
    r["result"].clone()
}

/// Every widget whose id starts with `prefix`, with its rectangle (left, top, width, height).
fn widgets(h: &mut Headless, prefix: &str) -> Vec<(String, [f64; 4])> {
    let r = h.request("ui.widgets", json!({"filter": prefix}), T);
    r["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let id = w["id"].as_str()?.strip_prefix(prefix)?.to_string();
            let n = |i: usize| w["rect"][i].as_f64();
            Some((id, [n(0)?, n(1)?, n(2)?, n(3)?]))
        })
        .collect()
}

/// The cards in the order they are drawn: row by row, left to right.
fn cards(h: &mut Headless) -> Vec<String> {
    let mut v = widgets(h, "person:");
    // (whole pixels, so the cards of one row compare as one row)
    v.sort_by(|(_, a), (_, b)| a[1].round().total_cmp(&b[1].round()).then(a[0].total_cmp(&b[0])));
    v.into_iter().map(|(name, _)| name).collect()
}

/// zoe is in the most photos, so she leads until the cards go by name; her small z also checks that capitals are ignored.
fn three_people(h: &mut Headless) -> Vec<PhotoId> {
    let ids: Vec<PhotoId> = h.app.session.catalog.photos().map(|p| p.id).take(3).collect();
    set_faces(h, ids[0], vec![face(0.1, "zoe"), face(0.5, "Ann")]);
    set_faces(h, ids[1], vec![face(0.1, "zoe")]);
    set_faces(h, ids[2], vec![face(0.1, "Bob")]);
    ids
}

#[test]
fn the_sort_menu_puts_the_cards_by_name_and_back_and_is_saved() {
    let mut h = demo([1400.0, 900.0]);
    three_people(&mut h);
    exec(&mut h, "view.people", json!({}));
    assert_eq!(h.app.ui.people_sort, PeopleSort::Photos, "the most photos first until asked");
    assert_eq!(cards(&mut h).first().map(String::as_str), Some("zoe"));
    assert_eq!(widgets(&mut h, "people:sort").len(), 1, "the menu is in the header");
    // to assistive technology it is a menu named by its visible label, "Sort"
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.take().expect("an accessibility tree");
    let menu =
        tree.nodes.iter().map(|(_, n)| n).find(|n| n.role() == egui::accesskit::Role::ComboBox && n.label().is_some_and(|l| l.starts_with("Sort")));
    let roles: Vec<_> = tree.nodes.iter().filter_map(|(_, n)| Some((n.role(), n.label()?.to_string()))).collect();
    assert!(menu.is_some(), "a menu named Sort: {roles:?}");

    assert_eq!(exec(&mut h, "people.sort", json!({"by": "name"}))["by"], "name");
    assert_eq!(cards(&mut h), ["Ann", "Bob", "zoe"]);
    let saved: crate::UiState = serde_json::from_str(&serde_json::to_string(&h.app.ui).unwrap()).unwrap();
    assert_eq!(saved.people_sort, PeopleSort::Name, "the choice is saved with the window's settings");

    // without `by` it switches back
    assert_eq!(exec(&mut h, "people.sort", json!({}))["by"], "photos");
    assert_eq!(cards(&mut h).first().map(String::as_str), Some("zoe"));
    let r = h.request("engine.execute", json!({"command": "people.sort", "params": {"by": "age"}}), T);
    assert_ne!(r["ok"], true, "an unknown sort is refused: {r}");
    assert_eq!(h.app.ui.people_sort, PeopleSort::Photos, "and changes nothing");
}

#[test]
fn a_saved_order_this_build_does_not_know_costs_no_other_setting() {
    let mut saved = serde_json::to_value(crate::UiState { thumb_size: 210.0, people_sort: PeopleSort::Name, ..Default::default() }).unwrap();
    saved["peopleSort"] = json!("age");
    let read: crate::UiState = serde_json::from_value(saved).unwrap();
    assert_eq!((read.people_sort, read.thumb_size), (PeopleSort::Photos, 210.0));
}

/// The People view of an album with a long name, with the way back to zoe's page next to the title.
fn an_album_and_the_way_back(h: &mut Headless) {
    let ids = three_people(h);
    let album = exec(h, "album.create", json!({"name": "A summer by the sea with everyone who came along"}))["id"].as_u64().unwrap();
    exec(h, "album.addPhotos", json!({"id": album, "ids": ids.iter().map(|id| id.0).collect::<Vec<_>>()}));
    exec(h, "library.source", json!({"kind": "album", "id": album}));
    exec(h, "view.person", json!({"name": "zoe"}));
    // (leaving the page keeps it one click away, next to the title)
    exec(h, "view.people", json!({}));
}

/// The smallest window with both side panels open leaves the header its least room: the menu, the source's name and the
/// way back all shrink, and none runs into another.
#[test]
fn between_two_side_panels_the_way_back_still_ends_before_the_sort_menu() {
    for width in [crate::window_place::MIN_SIZE[0], 960.0, 1040.0, 1120.0] {
        let mut h = demo([width, 700.0]);
        h.app.ui.left_panel = true;
        h.app.ui.right = crate::state::RightPanel::Edit;
        an_album_and_the_way_back(&mut h);
        assert!(h.app.ui.left_panel && h.app.ui.right != crate::state::RightPanel::None, "both panels are open");
        let one = |h: &mut Headless, id: &str| widgets(h, id).first().map(|(_, r)| *r);
        let menu = one(&mut h, "people:sort").expect("the Sort menu is shown");
        let chip = one(&mut h, "people:last").expect("the way back is shown");
        assert!(chip[0] + chip[2] <= menu[0], "{width}: the way back {chip:?} ends before the menu {menu:?}");
        if let Some(source) = one(&mut h, "people:source") {
            assert!(source[0] + source[2] <= chip[0], "{width}: the source {source:?} ends before the way back {chip:?}");
        }
        // the arrow alone still says whose page it leads to
        h.view.ctx.enable_accesskit();
        h.step();
        h.step();
        let tree = h.view.accesskit.take().expect("an accessibility tree");
        let named = tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::Button && n.label().is_some_and(|l| l == "zoe"));
        assert!(named, "{width}: the way back is named by the person");
    }
}

/// A long translated title (Polish) is cut short before the menu in the smallest window; assistive technology still gets
/// all of it.
#[test]
fn a_long_translated_title_ends_before_the_sort_menu() {
    struct RestoreLanguage(crate::i18n::Locale);
    impl Drop for RestoreLanguage {
        fn drop(&mut self) {
            crate::i18n::set_language(self.0);
        }
    }
    let _restore = RestoreLanguage(crate::i18n::language());
    let mut h = demo([crate::window_place::MIN_SIZE[0], 700.0]);
    h.app.ui.language = crate::i18n::Locale::Pl;
    h.app.ui.left_panel = true;
    h.app.ui.right = crate::state::RightPanel::Edit;
    three_people(&mut h);
    exec(&mut h, "view.people", json!({}));
    let one = |h: &mut Headless, id: &str| widgets(h, id).first().map(|(_, r)| *r);
    let title = one(&mut h, "people:title").expect("the title is shown");
    let menu = one(&mut h, "people:sort").expect("the Sort menu is shown");
    assert!(title[0] + title[2] <= menu[0], "the title {title:?} ends before the menu {menu:?}");
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.take().expect("an accessibility tree");
    let full = crate::i18n::Locale::Pl.tr("Named People");
    let label = |n: &egui::accesskit::Node| n.label().or_else(|| n.value()).is_some_and(|l| l == full);
    assert!(tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::Label && label(n)), "the whole title is named");
}

/// In a narrow window the source's name and the way back to a person give way to the menu, never run under it.
#[test]
fn the_source_and_the_way_back_end_before_the_sort_menu() {
    let mut h = demo([760.0, 700.0]);
    an_album_and_the_way_back(&mut h);
    let sort = widgets(&mut h, "people:sort");
    let [(_, menu)] = sort.as_slice() else { panic!("one Sort menu: {sort:?}") };
    for id in ["people:source", "people:last"] {
        let shown = widgets(&mut h, id);
        let [(_, r)] = shown.as_slice() else { panic!("{id} is shown: {shown:?}") };
        assert!(r[0] + r[2] <= menu[0], "{id} {r:?} ends before the menu {menu:?}");
    }
}
