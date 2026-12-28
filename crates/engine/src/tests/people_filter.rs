//! Filtering by several people: the command, its chips, and what is saved from it.

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::Session;

/// Photo 1 has Ann, 2 Ann and Bob, 3 Bob, 4 Cid and 5 nobody.
fn add_photos(s: &mut Session) {
    for (id, names) in [(1, vec!["Ann"]), (2, vec!["Ann", "Bob"]), (3, vec!["Bob"]), (4, vec!["Cid"]), (5, vec![])] {
        add_photo(s, id, &names);
    }
}

fn add_photo(s: &mut Session, id: u64, names: &[&str]) {
    let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 64, 64, "2026-11-19T00:00:00");
    for (i, name) in names.iter().enumerate() {
        let x0 = 0.1 + 0.4 * i as f64;
        p.meta.regions.push(lightcraft_meta::Region {
            rect: lightcraft_meta::Rect { x0, y0: 0.2, x1: x0 + 0.2, y1: 0.5 },
            kind: lightcraft_meta::RegionKind::Face,
            name: Some((*name).into()),
            description: None,
        });
    }
    s.commit("setup", Op::AddPhoto { photo: Box::new(p) }).unwrap();
}

fn shown(s: &mut Session) -> Vec<u64> {
    let mut ids: Vec<u64> = s.visible_cloned().iter().map(|id| id.0).collect();
    ids.sort_unstable();
    ids
}

fn filter(s: &mut Session, patch: Value) -> Vec<u64> {
    s.execute("library.filter", &patch).unwrap_or_else(|e| panic!("{patch}: {e}"));
    shown(s)
}

fn chips(s: &Session) -> Vec<String> {
    crate::filter_chips(&s.filter, &s.catalog).into_iter().map(|c| c.label).collect()
}

#[test]
fn several_people_are_chips_to_remove_one_by_one_and_follow_a_rename() {
    let mut s = Session::new();
    add_photos(&mut s);
    assert_eq!(filter(&mut s, json!({"people": ["Ann", "Bob", "Cid"], "text": "jpg"})), [1, 2, 3, 4]);
    assert_eq!(filter(&mut s, json!({"people": ["Ann", "Bob"], "peopleAll": true})), [2]);
    s.execute("faces.renamePerson", &json!({"from": "bob", "to": "Robert"})).unwrap();
    assert_eq!((shown(&mut s), chips(&s).len()), (vec![2], 3), "{:?}", chips(&s));
    let of_ann = crate::filter_chips(&s.filter, &s.catalog).into_iter().find(|c| c.label.ends_with("Ann")).unwrap();
    assert_eq!(filter(&mut s, of_ann.clear), [2, 3], "Robert is left, and the search too: {:?}", chips(&s));
    assert_eq!(chips(&s).len(), 2);
    // the old form of the command does what it did
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert_eq!(filter(&mut s, json!({"person": "Ann"})), [1, 2]);
    assert_eq!(filter(&mut s, json!({"person": null})).len(), 5);
}

#[test]
fn a_preset_and_a_smart_album_keep_the_people_and_whether_all_are_needed() {
    let d = std::env::temp_dir().join(format!("lc-people-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut s = Session::new().with_fs();
    s.open_library(&d, false).unwrap();
    add_photos(&mut s);
    filter(&mut s, json!({"people": ["Ann", "Bob"], "peopleAll": true}));
    s.execute("filter.savePreset", &json!({"name": "Both"})).unwrap();
    let album = s.execute("album.createSmart", &json!({"name": "Both"})).unwrap()["id"].as_u64().unwrap();
    s.flush_log().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&d, false).unwrap();
    assert_eq!(shown(&mut s).len(), 5);
    s.execute("filter.applyPreset", &json!({"name": "Both"})).unwrap();
    assert_eq!(shown(&mut s), [2]);
    s.execute("library.clearFilter", &json!({})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    assert_eq!(shown(&mut s), [2]);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn choosing_people_again_replaces_a_person_chosen_alone() {
    let mut s = Session::new();
    add_photos(&mut s);
    assert_eq!(filter(&mut s, json!({"people": ["Ann"]})), [1, 2]);
    assert_eq!(filter(&mut s, json!({"people": ["Bob"]})), [2, 3]);
    assert_eq!(filter(&mut s, json!({"people": []})).len(), 5);
    // a person asked for beside several others is a rule of its own, and stays
    assert_eq!(filter(&mut s, json!({"person": "Ann", "people": ["Bob", "Cid"]})), [2]);
    assert_eq!(filter(&mut s, json!({"people": []})), [1, 2]);
    // the same for the rules of a smart album
    let id = s.execute("album.createSmart", &json!({"name": "One", "rules": {"people": ["Ann"]}})).unwrap()["id"].clone();
    let changed = s.execute("album.setRules", &json!({"id": id, "rules": {"people": ["Cid"]}})).unwrap();
    assert_eq!(changed["count"], 1);
}

#[test]
fn a_smart_album_made_from_rules_keeps_its_people_as_the_filter_does() {
    let mut s = Session::new();
    add_photos(&mut s);
    let made = s.execute("album.createSmart", &json!({"name": "Ann", "rules": {"people": ["Ann ", " "]}})).unwrap();
    let id = lightcraft_catalog::AlbumId(made["id"].as_u64().unwrap());
    let rules = |s: &Session| s.catalog.album(id).unwrap().smart.as_deref().cloned().unwrap();
    assert_eq!(rules(&s), lightcraft_catalog::Filter { person: Some("Ann".into()), ..Default::default() });
    let all = s.execute("album.setRules", &json!({"id": id.0, "replace": true, "rules": {"people": [" "]}})).unwrap();
    assert_eq!((all["count"].as_u64(), rules(&s)), (Some(5), Default::default()), "a blank name asks for nobody");
}

/// The people chosen in the filter bar, or the filter's rules, narrow a smart album that has its own; saving that view
/// keeps both.
#[test]
fn saving_a_smart_albums_view_keeps_its_own_people_beside_the_filter_bars() {
    let mut s = Session::new();
    add_photos(&mut s);
    // whose name only holds "Ann" as one part of it
    add_photo(&mut s, 6, &["Family|Ann", "Bob"]);
    let rules = |mode: &str, names: [&str; 2]| {
        let rules = names.map(|name| json!({"field": "person", "op": "isExactly", "value": name}));
        json!({"ruleSet": {"match": mode, "rules": rules}})
    };
    for (album, bar, both) in [
        (rules("any", ["Ann", "Cid"]), rules("any", ["Bob", "Cid"]), vec![2, 4]),
        (rules("all", ["Ann", "Bob"]), rules("any", ["Bob", "Cid"]), vec![2]),
        (rules("any", ["Ann", "Cid"]), rules("any", ["Ann", "Cid"]), vec![1, 2, 4]),
        (json!({"people": ["Ann", "Cid"]}), json!({"people": ["Bob", "Cid"]}), vec![2, 4]),
        (json!({"people": ["Ann", "Bob"], "peopleAll": true}), json!({"people": ["Bob", "Cid"]}), vec![2]),
        (json!({"person": "Ann"}), json!({"people": ["Bob"]}), vec![2]),
        (json!({"people": ["Ann", "Cid"]}), json!({"rating": 0}), vec![1, 2, 4]),
    ] {
        s.execute("library.clearFilter", &json!({})).unwrap();
        let own = s.execute("album.createSmart", &json!({"name": "Own", "rules": album})).unwrap()["id"].clone();
        s.execute("library.source", &json!({"kind": "album", "id": own})).unwrap();
        assert_eq!(filter(&mut s, bar.clone()), both, "{album} and {bar} in the view");
        let saved = s.execute("album.createSmart", &json!({"name": "Saved"})).unwrap()["id"].clone();
        s.execute("library.clearFilter", &json!({})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": saved})).unwrap();
        assert_eq!(shown(&mut s), both, "{album} and {bar} saved");
    }
}

/// "Any" of no rules matches nothing. Beside people it still does, in rules the editor and the commands accept.
#[test]
fn a_smart_album_with_an_empty_any_beside_people_matches_nothing_and_can_be_saved() {
    let mut s = Session::new();
    add_photos(&mut s);
    for (mode, count) in [("any", 0), ("none", 2)] {
        let own = json!({"person": "Ann", "ruleSet": {"match": mode, "rules": []}});
        let id = s.execute("album.createSmart", &json!({"name": "Own", "rules": own})).unwrap()["id"].clone();
        let album = s.catalog.album(lightcraft_catalog::AlbumId(id.as_u64().unwrap())).unwrap().clone();
        let edited = json!({"id": id, "replace": true, "rules": {"ruleSet": album.smart.unwrap().rules_with_people()}});
        let saved = s.execute("album.setRules", &edited).unwrap_or_else(|e| panic!("{mode}: {e}"));
        assert_eq!(saved["count"], count, "{mode}");
    }
}

/// The same for a view of such an album, whether the filter has people or rules.
#[test]
fn saving_the_view_of_a_smart_album_with_an_empty_any_matches_nothing_and_can_be_edited() {
    let mut s = Session::new();
    add_photos(&mut s);
    let own = json!({"person": "Ann", "ruleSet": {"match": "any", "rules": []}});
    let own = s.execute("album.createSmart", &json!({"name": "Own", "rules": own})).unwrap()["id"].clone();
    s.execute("library.source", &json!({"kind": "album", "id": own})).unwrap();
    let rules = json!({"match": "all", "rules": [{"field": "person", "op": "isExactly", "value": "Bob"}]});
    for bar in [json!({"people": ["Bob"]}), json!({"ruleSet": rules})] {
        s.execute("library.clearFilter", &json!({})).unwrap();
        assert!(filter(&mut s, bar.clone()).is_empty());
        let view = s.view_rules();
        assert!(view.rule_set.as_ref().unwrap().check(&s.catalog).is_empty(), "{bar}: {view:?}");
        let saved = s.execute("album.createSmart", &json!({"name": "Saved", "rules": view})).unwrap_or_else(|e| panic!("{bar}: {e}"));
        let id = lightcraft_catalog::AlbumId(saved["id"].as_u64().unwrap());
        assert_eq!(s.catalog.album_count(id), 0, "{bar}");
    }
}
