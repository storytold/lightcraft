//! Folders of people: who is in which after they are moved, renamed, merged or a folder goes.

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::face_recognize::region;
use crate::Session;

/// Photos 1 to 4 have Ann, Bob, Cid and Dan.
fn library() -> Session {
    let mut s = Session::new();
    for (id, name) in [(1, "Ann"), (2, "Bob"), (3, "Cid"), (4, "Dan")] {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 64, 64, "2026-11-19T00:00:00");
        p.meta.regions.push(region(0.1, Some(name)));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s
}

fn run(s: &mut Session, command: &str, params: Value) -> Value {
    s.execute(command, &params).unwrap_or_else(|e| panic!("{command} {params}: {e}"))
}

fn make(s: &mut Session, name: &str, parent: Option<u64>, names: &[&str]) -> u64 {
    run(s, "people.createFolder", json!({"name": name, "parent": parent, "names": names}))["id"].as_u64().unwrap()
}

/// Every folder as `parent/name: people`.
fn tree(s: &Session) -> Vec<String> {
    let all = s.catalog.person_folders();
    all.values().map(|f| format!("{}/{}: {}", f.parent.map_or("", |p| all[&p].name.as_str()), f.name, f.people.join(" "))).collect()
}

#[test]
fn a_person_is_in_one_folder_and_a_deleted_folder_leaves_its_people_where_it_was() {
    let mut s = library();
    let family = make(&mut s, "Family", None, &["bob", "Ann"]);
    let cousins = make(&mut s, "Cousins", Some(family), &["Cid"]);
    let distant = make(&mut s, "Distant", Some(cousins), &[]);
    assert_eq!(tree(&s), ["/Family: Ann Bob", "Family/Cousins: Cid", "Cousins/Distant: "]);
    run(&mut s, "people.moveToFolder", json!({"names": ["Bob", "Dan"], "folder": cousins}));
    let before = tree(&s);
    assert_eq!(before, ["/Family: Ann", "Family/Cousins: Bob Cid Dan", "Cousins/Distant: "]);
    assert!(s.execute("people.moveFolder", &json!({"id": family, "parent": distant})).is_err(), "not into something inside it");
    assert!(s.execute("people.moveToFolder", &json!({"names": ["Nobody"], "folder": family})).is_err());
    assert_eq!(tree(&s), before);

    run(&mut s, "people.deleteFolder", json!({"id": cousins}));
    assert_eq!(tree(&s), ["/Family: Ann Bob Cid Dan", "Family/Distant: "]);
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(tree(&s), before);
    run(&mut s, "people.deleteFolder", json!({"id": family}));
    assert_eq!(tree(&s), ["/Cousins: Bob Cid Dan", "Cousins/Distant: "], "Ann is at the top level");
}

#[test]
fn a_renamed_person_stays_in_their_folder_and_a_merge_keeps_the_folder_of_who_is_left() {
    let mut s = library();
    make(&mut s, "Family", None, &["Ann", "Bob"]);
    make(&mut s, "Work", None, &["Cid"]);
    run(&mut s, "faces.renamePerson", json!({"from": "ann", "to": "Ada"}));
    assert_eq!(tree(&s), ["/Family: Ada Bob", "/Work: Cid"]);
    run(&mut s, "faces.renamePerson", json!({"from": "Ada", "to": "ADA"}));
    assert_eq!(tree(&s), ["/Family: ADA Bob", "/Work: Cid"]);
    run(&mut s, "faces.renamePerson", json!({"from": "Bob", "to": "Cid", "merge": true}));
    assert_eq!(tree(&s), ["/Family: ADA", "/Work: Cid"]);
    run(&mut s, "faces.renamePerson", json!({"from": "Cid", "to": "Dan", "merge": true}));
    assert_eq!(tree(&s), ["/Family: ADA", "/Work: Dan"], "Dan was in no folder");
    run(&mut s, "edit.undo", json!({}));
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(tree(&s), ["/Family: ADA Bob", "/Work: Cid"], "undone with the names");
}
