//! Filtering by people on screen: the sidebar's People section and the filter bar's People menu, which set the same filter.

use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_engine::Session;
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

/// Photo 1 has Ann, 2 Ann and Bob, 3 Bob, 4 Cid and 5 nobody.
fn app() -> Headless {
    let mut s = Session::new();
    for (id, names) in [(1, vec!["Ann"]), (2, vec!["Ann", "Bob"]), (3, vec!["Bob"]), (4, vec!["Cid"]), (5, vec![])] {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 64, 64, "2026-11-19T00:00:00");
        for (i, name) in names.into_iter().enumerate() {
            let x0 = 0.1 + 0.4 * i as f64;
            p.meta.regions.push(lightcraft_meta::Region {
                rect: lightcraft_meta::Rect { x0, y0: 0.2, x1: x0 + 0.2, y1: 0.5 },
                kind: lightcraft_meta::RegionKind::Face,
                name: Some(name.into()),
                description: None,
            });
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.ui.filter_bar = true;
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "leftPanel": true, "sidebar": ["people"]}));
    h
}

fn shown(h: &mut Headless) -> Vec<u64> {
    let mut ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|id| id.0).collect();
    ids.sort_unstable();
    ids
}

fn highlighted(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("highlight:person:")).map(str::to_string).collect()
}

#[test]
fn a_person_in_the_sidebar_filters_and_ctrl_click_takes_more_people() {
    let mut h = app();
    assert_eq!(h.app.widgets.iter().filter(|(w, _)| w.starts_with("label:person:")).count(), 3, "everyone named, and nobody else");
    click(&mut h, "source:person:Ann");
    assert_eq!((shown(&mut h), highlighted(&h)), (vec![1, 2], vec!["Ann".to_string()]));
    ask(&mut h, "ui.clickWidget", json!({"id": "source:person:Cid", "ctrl": true, "cmd": true}));
    assert_eq!((shown(&mut h), highlighted(&h)), (vec![1, 2, 4], vec!["Ann".to_string(), "Cid".to_string()]));
    ask(&mut h, "ui.clickWidget", json!({"id": "source:person:Ann", "ctrl": true, "cmd": true}));
    assert_eq!((shown(&mut h), highlighted(&h)), (vec![4], vec!["Cid".to_string()]));
    // a plain click goes to that person alone, and once more to everyone
    click(&mut h, "source:person:Bob");
    assert_eq!(shown(&mut h), [2, 3]);
    click(&mut h, "source:person:Bob");
    assert_eq!((shown(&mut h).len(), highlighted(&h)), (5, vec![]));
}

#[test]
fn people_ticked_in_the_filter_bars_menu_are_highlighted_in_the_sidebar() {
    let mut h = app();
    click(&mut h, "dropdown:filter-people");
    click(&mut h, "filter:person:Ann");
    click(&mut h, "filter:person:Bob");
    assert_eq!((shown(&mut h), highlighted(&h).len()), (vec![1, 2, 3], 2), "any of them, and the sidebar shows both");
}

fn make_folder(h: &mut Headless, name: &str, parent: Option<u64>, names: &[&str]) -> u64 {
    let id = h.app.session.execute("people.createFolder", &json!({"name": name, "parent": parent, "names": names})).unwrap()["id"].as_u64().unwrap();
    h.step();
    h.settle(T);
    id
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Family holds Ann and, in Cousins, Bob.
#[test]
fn a_folder_of_people_filters_by_anyone_in_it_and_folds() {
    let mut h = app();
    let family = make_folder(&mut h, "Family", None, &["Ann"]);
    let cousins = make_folder(&mut h, "Cousins", Some(family), &["Bob"]);
    let counts = h.app.caches.person_folder_counts(&h.app.session.catalog);
    assert_eq!((counts[&family], counts[&cousins]), (3, 2), "a photo with both counts once");
    click(&mut h, &format!("source:personFolder:{family}"));
    assert_eq!(shown(&mut h), [1, 2, 3]);
    assert!(has(&h, &format!("highlight:personFolder:{family}")) && !has(&h, &format!("highlight:personFolder:{cousins}")));
    ask(&mut h, "ui.clickWidget", json!({"id": "source:person:Cid", "ctrl": true, "cmd": true}));
    assert_eq!(shown(&mut h), [1, 2, 3, 4]);
    ask(&mut h, "ui.clickWidget", json!({"id": format!("source:personFolder:{family}"), "ctrl": true, "cmd": true}));
    assert_eq!(shown(&mut h), [4], "the folder's people leave the filter together");
    click(&mut h, &format!("source:personFolder:{cousins}"));
    assert_eq!(shown(&mut h), [2, 3]);
    click(&mut h, &format!("source:personFolder:{cousins}"));
    assert_eq!(shown(&mut h).len(), 5, "a second click shows everyone again");
    click(&mut h, &format!("personFolderToggle:{family}"));
    assert!(!has(&h, "source:person:Ann") && !has(&h, "source:person:Bob") && has(&h, "source:person:Cid"));
}

#[test]
fn a_folder_is_made_renamed_and_deleted_from_the_sidebar() {
    let mut h = app();
    click(&mut h, "icon:personFolderNew");
    let Some(crate::state::Dialog::PersonFolder { name, .. }) = &mut h.app.ui.dialog else { panic!("{:?}", h.app.ui.dialog) };
    *name = "Family".into();
    click(&mut h, "button:dialogOk");
    let id = *h.app.session.catalog.person_folders().keys().next().expect("made");
    let row = format!("source:personFolder:{id}");
    assert!(has(&h, &row), "an empty folder is listed");
    ask(&mut h, "ui.clickWidget", json!({"id": "source:person:Ann", "button": "right"}));
    click(&mut h, "personRow:move");
    click(&mut h, &format!("personRow:move:{id}"));
    assert_eq!(h.app.session.catalog.person_folders()[&id].people, ["Ann"]);
    ask(&mut h, "ui.clickWidget", json!({"id": row, "button": "right"}));
    click(&mut h, "personFolder:delete");
    assert!(h.app.session.catalog.person_folders().is_empty() && has(&h, "source:person:Ann"));
}

fn drag(h: &mut Headless, from: &str, to: &str) {
    let at = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("no {id}"));
    let (from, to) = (at(h, from), at(h, to));
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.app.synthetic.push(button(from, true));
    for i in 1..=12 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0).min(1.0)));
    }
    h.app.synthetic.push(button(to, false));
    h.settle(T);
    h.step();
    h.step();
}

#[test]
fn a_person_or_folder_dragged_onto_a_folder_goes_in_and_onto_the_header_comes_out() {
    let mut h = app();
    let family = make_folder(&mut h, "Family", None, &[]);
    let work = make_folder(&mut h, "Work", None, &[]);
    let row = |id: u64| format!("source:personFolder:{id}");
    drag(&mut h, "source:person:Ann", &row(family));
    assert_eq!(h.app.session.catalog.person_folders()[&family].people, ["Ann"]);
    assert!(h.app.ui.dragging_person.is_none() && shown(&mut h).len() == 5, "a drag is no click");
    drag(&mut h, &row(work), &row(family));
    assert_eq!(h.app.session.catalog.person_folders()[&work].parent, Some(family));
    drag(&mut h, &row(family), &row(work));
    assert_eq!(h.app.session.catalog.person_folders()[&family].parent, None, "not into something inside it");
    drag(&mut h, "source:person:Ann", "sidebarSection:people");
    drag(&mut h, &row(work), "sidebarSection:people");
    let folders = h.app.session.catalog.person_folders();
    assert!(folders.values().all(|f| f.parent.is_none() && f.people.is_empty()), "{folders:?}");
}
