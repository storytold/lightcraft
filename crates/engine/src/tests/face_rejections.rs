//! Rejections (#3249): saying "this is not that person" for a face is kept on the face in the catalog (`faces.reject`),
//! undoable, never suggested again, followed by renames and merges, a counter-example for that person's More, and
//! taken back for all of a person's faces at once (`faces.unreject`).

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::face_recognize::{region, set_regions, setup, temp, two_photos, unit64};
use crate::Session;

fn rejected(s: &Session, id: PhotoId, i: usize) -> Vec<String> {
    s.catalog.photo(id).unwrap().meta.regions[i].rejected.clone()
}

fn name_of(s: &Session, id: PhotoId, i: usize) -> Option<String> {
    s.catalog.photo(id).unwrap().meta.regions[i].name.clone()
}

/// Photo `a` holds Ann (named), Bob (named, a different look) and an unnamed face like Ann; photo `b` holds one more
/// face like Ann and one like nobody. Every face is embedded.
fn library(name: &str) -> (Session, std::path::PathBuf, PhotoId, PhotoId) {
    let d = temp(name);
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.4, Some("Bob")), region(0.65, None)]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
    let mut put = |id: PhotoId, x: f64, v: Vec<f32>| s.faces.index.insert(id.0, &region(x, None).rect, v);
    put(a, 0.1, unit64(&[(0, 1.0)])); // Ann
    put(a, 0.4, unit64(&[(0, 0.6), (2, 0.8)])); // Bob: a second, further person
    put(a, 0.65, unit64(&[(0, 0.97), (3, 0.2)])); // like Ann
    put(b, 0.1, unit64(&[(0, 0.96), (4, 0.2)])); // like Ann
    put(b, 0.5, unit64(&[(5, 1.0)])); // like nobody
    (s, d, a, b)
}

/// The name Unnamed faces suggests for face `i` of photo `id`.
fn suggestion(s: &mut Session, id: PhotoId, i: usize) -> Option<String> {
    let r = s.execute("faces.unnamed", &json!({})).unwrap();
    let f = r["faces"].as_array().unwrap().iter().find(|f| f["photo"] == id.0 && f["index"] == i as u64).cloned().unwrap_or(Value::Null);
    f["suggestion"]["name"].as_str().map(str::to_string)
}

/// A person's More: (photo, index, like a rejected face), in the order offered.
fn more(s: &mut Session, name: &str) -> Vec<(u64, u64, bool)> {
    let r = s.execute("faces.person", &json!({"name": name})).unwrap();
    r["more"].as_array().unwrap().iter().map(|f| (f["photo"].as_u64().unwrap(), f["index"].as_u64().unwrap(), f["likeRejected"] == true)).collect()
}

#[test]
fn rejecting_a_name_for_many_faces_is_one_undo_step_that_undo_takes_back() {
    let (mut s, d, a, b) = library("rej-many");
    assert_eq!((suggestion(&mut s, a, 2).as_deref(), suggestion(&mut s, b, 0).as_deref()), (Some("Ann"), Some("Ann")));
    let undo = s.undo.len();
    let r = s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}, {"photo": b.0, "index": 0}], "name": " Ann "})).unwrap();
    assert_eq!((r["rejected"].clone(), r["photos"].clone(), r["cleared"].clone()), (json!(2), json!(2), json!(0)), "{r}");
    assert_eq!(s.undo.len(), undo + 1, "one step for the whole list");
    assert_eq!((rejected(&s, a, 2), rejected(&s, b, 0)), (vec!["Ann".to_string()], vec!["Ann".to_string()]), "stored trimmed");
    // Ann is no longer suggested for them; they are still unnamed
    assert_ne!(suggestion(&mut s, a, 2).as_deref(), Some("Ann"));
    assert_ne!(suggestion(&mut s, b, 0).as_deref(), Some("Ann"));
    assert_eq!(name_of(&s, a, 2), None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((rejected(&s, a, 2), rejected(&s, b, 0)), (Vec::<String>::new(), Vec::<String>::new()));
    assert_eq!(suggestion(&mut s, a, 2).as_deref(), Some("Ann"), "undo restores the suggestion");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_rejected_name_is_kept_once_whatever_its_spelling() {
    let (mut s, d, a, _) = library("rej-once");
    let face = json!([{"photo": a.0, "index": 2}]);
    s.execute("faces.reject", &json!({"faces": face, "name": "Ann"})).unwrap();
    let undo = s.undo.len();
    let r = s.execute("faces.reject", &json!({"faces": face, "name": "  aNN"})).unwrap();
    assert_eq!(r["rejected"], 0, "{r}");
    assert_eq!(s.undo.len(), undo, "nothing changed, nothing to undo");
    assert_eq!(rejected(&s, a, 2), ["Ann"]);
    // every face can name its own (as rejecting a selection's suggestions does), and an entry's name wins
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2, "name": "Bob"}], "name": "Cy"})).unwrap();
    assert_eq!(rejected(&s, a, 2), ["Ann", "Bob"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_face_listed_more_than_once_counts_once() {
    let (mut s, d, a, _) = library("rej-repeated");
    let undo = s.undo.len();
    // two names for the unnamed face, and Bob's own face twice
    let entry = |index: u64, name: &str| json!({"photo": a.0, "index": index, "name": name});
    let r = s.execute("faces.reject", &json!({"faces": [entry(2, "Ann"), entry(2, "Cy"), entry(1, "Bob"), entry(1, "bob")]})).unwrap();
    assert_eq!((r["rejected"].clone(), r["skipped"].clone()), (json!(1), json!(1)), "{r}");
    assert_eq!(rejected(&s, a, 2), ["Ann", "Cy"], "both names are kept");
    assert_eq!(s.undo.len(), undo + 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_suggestion_query_skips_what_the_face_rejected() {
    let (mut s, d, a, _) = library("rej-suggest");
    let top = |s: &mut Session| {
        let r = s.execute("faces.suggest", &json!({"ids": [a.0], "budgetMs": 0})).unwrap();
        let f = r["photos"][0]["faces"].as_array().unwrap().iter().find(|f| f["index"] == 2).cloned().unwrap();
        let names: Vec<String> = f["candidates"].as_array().unwrap().iter().filter_map(|c| c["name"].as_str().map(str::to_string)).collect();
        (f["suggestion"]["name"].as_str().map(str::to_string), names)
    };
    assert_eq!(top(&mut s).0.as_deref(), Some("Ann"));
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}], "name": "ann"})).unwrap();
    let (best, names) = top(&mut s);
    assert_ne!(best.as_deref(), Some("Ann"));
    assert!(!names.iter().any(|n| n == "Ann"), "the rejected person is no candidate either: {names:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_persons_more_leaves_out_faces_that_rejected_them_and_moves_their_look_alikes_down() {
    let (mut s, d, a, b) = library("rej-more");
    // a third face like Ann, but closer still to the one that will be rejected
    let mut meta = s.catalog.photo(b).unwrap().meta.clone();
    meta.regions.push(region(0.75, None));
    s.commit("setup", lightcraft_catalog::Op::SetMeta { id: b, meta: Box::new(meta) }).unwrap();
    s.faces.index.insert(b.0, &region(0.75, None).rect, unit64(&[(0, 0.95), (4, 0.31)]));
    let keys = |v: &[(u64, u64, bool)]| v.iter().map(|(p, i, _)| (*p, *i)).collect::<Vec<_>>();
    let before = more(&mut s, "Ann");
    assert_eq!(keys(&before), [(a.0, 2), (b.0, 0), (b.0, 2)], "best first");
    assert!(before.iter().all(|(_, _, like)| !like));
    s.execute("faces.reject", &json!({"faces": [{"photo": b.0, "index": 0}], "name": "ANN"})).unwrap();
    let after = more(&mut s, "Ann");
    assert!(!keys(&after).contains(&(b.0, 0)), "the face said not to be Ann is not offered to her again");
    // the face more like the rejected one than like Ann comes after the others, and says so
    assert_eq!(after.last(), Some(&(b.0, 2, true)), "{after:?}");
    assert!(after.iter().filter(|(_, _, like)| !like).count() >= 1);
    // rejecting someone else changes nothing for Ann
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}], "name": "Bob"})).unwrap();
    assert_eq!(more(&mut s, "Ann"), after);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_persons_rejected_faces_are_counted_and_brought_back_in_one_undo_step() {
    let (mut s, d, a, b) = library("rej-unreject");
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}, {"photo": b.0, "index": 0}], "name": "Ann"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": b.0, "index": 0}], "name": "Bob"})).unwrap();
    assert_eq!(s.execute("faces.person", &json!({"name": "ann"})).unwrap()["rejected"], 2);
    assert!(more(&mut s, "Ann").is_empty());
    let undo = s.undo.len();
    let r = s.execute("faces.unreject", &json!({"name": " ANN "})).unwrap();
    assert_eq!((r["restored"].clone(), r["photos"].clone()), (json!(2), json!(2)), "{r}");
    assert_eq!(s.undo.len(), undo + 1, "one step");
    assert_eq!((rejected(&s, a, 2), rejected(&s, b, 0)), (Vec::<String>::new(), vec!["Bob".to_string()]), "only Ann's");
    assert_eq!(more(&mut s, "Ann").len(), 2, "offered to her again");
    // nothing left to bring back changes nothing
    assert_eq!(s.execute("faces.unreject", &json!({"name": "Ann"})).unwrap()["restored"], 0);
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((rejected(&s, a, 2), rejected(&s, b, 0)), (vec!["Ann".to_string()], vec!["Ann".to_string(), "Bob".to_string()]));
    for bad in [json!({}), json!({"name": ""}), json!({"name": 7}), json!({"name": "bad\u{7}"})] {
        assert!(s.execute("faces.unreject", &bad).is_err(), "{bad}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn naming_a_face_with_a_rejected_name_drops_that_rejection_in_the_same_edit() {
    let (mut s, d, a, b) = library("rej-name");
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}, {"photo": b.0, "index": 0}], "name": "Ann"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 2}], "name": "Bob"})).unwrap();
    let undo = s.undo.len();
    s.execute("faces.setName", &json!({"id": a.0, "index": 2, "name": "ann"})).unwrap();
    assert_eq!((name_of(&s, a, 2).as_deref(), rejected(&s, a, 2)), (Some("ann"), vec!["Bob".to_string()]));
    s.execute("faces.nameFaces", &json!({"faces": [{"photo": b.0, "index": 0}], "name": "Ann"})).unwrap();
    assert!(rejected(&s, b, 0).is_empty());
    assert_eq!(s.undo.len(), undo + 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((name_of(&s, b, 0), rejected(&s, b, 0)), (None, vec!["Ann".to_string()]), "one undo brings name and rejection back");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rejecting_the_current_name_can_clear_it_in_the_same_step() {
    let (mut s, d, a, _) = library("rej-clear");
    let undo = s.undo.len();
    // not asked for: a face called that is left alone (rejecting its own name would contradict it), and counted
    let r = s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 1}], "name": "bob"})).unwrap();
    assert_eq!((r["rejected"].clone(), r["skipped"].clone(), r["photos"].clone()), (json!(0), json!(1), json!(0)), "{r}");
    assert_eq!((name_of(&s, a, 1).as_deref(), rejected(&s, a, 1)), (Some("Bob"), Vec::<String>::new()));
    assert_eq!(s.undo.len(), undo, "nothing changed");
    // asked for: only a face whose name is the rejected one loses it
    let r = s
        .execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 1}, {"photo": a.0, "index": 0}], "name": " BOB", "clearName": true}))
        .unwrap();
    assert_eq!((r["rejected"].clone(), r["cleared"].clone()), (json!(2), json!(1)), "{r}");
    assert_eq!((name_of(&s, a, 1), name_of(&s, a, 0).as_deref()), (None, Some("Ann")));
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((name_of(&s, a, 1).as_deref(), rejected(&s, a, 1)), (Some("Bob"), Vec::<String>::new()));
    let _ = std::fs::remove_dir_all(&d);
}

/// A face is meant by its place in the photo's list, which another face takes when an earlier box is removed. With the
/// box it is known by, the rejection does not go to that other face.
#[test]
fn a_rejection_with_the_faces_box_is_refused_once_another_face_is_at_its_index() {
    let (mut s, d, a, b) = library("rej-stale");
    let listed = s.execute("faces.unnamed", &json!({})).unwrap();
    let rect =
        |id: PhotoId, i: u64| listed["faces"].as_array().unwrap().iter().find(|f| f["photo"] == id.0 && f["index"] == i).unwrap()["rect"].clone();
    let other = json!({"photo": b.0, "index": 0, "rect": rect(b, 0)});
    // Ann's box is meant; once it is removed, Bob's is at its index
    let meant = json!({"photo": a.0, "index": 0, "rect": {"x0": region(0.1, None).rect.x0, "y0": region(0.1, None).rect.y0, "x1": region(0.1, None).rect.x1, "y1": region(0.1, None).rect.y1}});
    s.execute("photo.removeRegion", &json!({"id": a.0, "index": 0})).unwrap();
    let undo = s.undo.len();
    let call = json!({"faces": [other, meant], "name": "Bob", "clearName": true});
    assert!(s.execute("faces.reject", &call).is_err());
    assert_eq!((name_of(&s, a, 0).as_deref(), rejected(&s, a, 0)), (Some("Bob"), Vec::new()), "Bob's face is left alone");
    assert!(rejected(&s, b, 0).is_empty(), "nothing of the call is done");
    assert_eq!(s.undo.len(), undo);
    // the box that is there is accepted, and so is an entry without one
    s.execute("faces.reject", &json!({"faces": [other], "name": "Bob"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 1}], "name": "Bob"})).unwrap();
    assert_eq!((rejected(&s, b, 0), rejected(&s, a, 1)), (vec!["Bob".to_string()], vec!["Bob".to_string()]));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rename_and_merge_carry_rejections_to_the_new_name_in_the_same_undo_step() {
    let (mut s, d, a, b) = library("rej-rename");
    // an unnamed face rejected Ann and Bob; a face named Bob once rejected Ann; Ann's own face once rejected Bob
    s.execute("faces.reject", &json!({"faces": [{"photo": b.0, "index": 0}], "name": "Ann"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": b.0, "index": 0}], "name": "Bob"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 1}], "name": "ann"})).unwrap();
    s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 0}], "name": "Bob"})).unwrap();
    let undo = s.undo.len();
    s.execute("faces.renamePerson", &json!({"from": "Ann", "to": "Anna"})).unwrap();
    assert_eq!(s.undo.len(), undo + 1);
    assert_eq!((rejected(&s, b, 0), rejected(&s, a, 1)), (vec!["Anna".to_string(), "Bob".to_string()], vec!["Anna".to_string()]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((rejected(&s, b, 0), rejected(&s, a, 1)), (vec!["Ann".to_string(), "Bob".to_string()], vec!["ann".to_string()]));
    // a merge: both people become Bob; the face rejecting both says it once, and no face named Bob rejects Bob
    s.execute("faces.renamePerson", &json!({"from": "Ann", "to": "Bob", "merge": true})).unwrap();
    assert_eq!(s.undo.len(), undo + 1, "the undone rename is gone, the merge is one step");
    assert_eq!((rejected(&s, b, 0), rejected(&s, a, 1), rejected(&s, a, 0)), (vec!["Bob".to_string()], Vec::new(), Vec::new()));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((rejected(&s, b, 0), rejected(&s, a, 0)), (vec!["Ann".to_string(), "Bob".to_string()], vec!["Bob".to_string()]));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rejections_survive_saving_and_reopening_the_library() {
    let d = temp("rej-reopen");
    let lib = d.join("lib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    super::face_recognize::write_photo(&d.join("p.png"), 3);
    let r = s.execute("library.import", &json!({"paths": [d.join("p.png").to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    set_regions(&mut s, id, vec![region(0.1, None), region(0.5, Some("Bob"))]);
    s.execute("faces.reject", &json!({"faces": [{"photo": id.0, "index": 0}], "name": "Ann"})).unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(rejected(&s, id, 0), ["Ann"], "kept by the catalog across a reopen");
    assert!(rejected(&s, id, 1).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rejecting_refuses_hostile_arguments_and_changes_nothing() {
    let (mut s, d, a, _) = library("rej-bad");
    let mut pet = s.catalog.photo(a).unwrap().meta.clone();
    pet.regions[2].kind = lightcraft_meta::RegionKind::Pet;
    s.commit("pet", lightcraft_catalog::Op::SetMeta { id: a, meta: Box::new(pet) }).unwrap();
    let undo = s.undo.len();
    let many: Vec<Value> = (0..5001).map(|_| json!({"photo": a.0, "index": 0})).collect();
    for bad in [
        json!({}),
        json!({"name": "Ann"}),
        json!({"faces": [], "name": "Ann"}),
        json!({"faces": "x", "name": "Ann"}),
        json!({"faces": many, "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": 0}]}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": ""}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": "   "}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": null}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": 7}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": "bad\u{7}"}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": "x".repeat(201)}),
        json!({"faces": [{"photo": a.0, "index": 0, "name": ["x"]}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": 0, "rect": "x"}], "name": "Zed"}),
        json!({"faces": [{"photo": a.0, "index": 0, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.3}}], "name": "Zed"}),
        json!({"faces": [{"index": 0}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": -1}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": u64::MAX}], "name": "Ann"}),
        json!({"faces": [{"photo": 987_654, "index": 0}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": 99}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": 2}], "name": "Ann"}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": "Zed", "clearName": "yes"}),
    ] {
        assert!(s.execute("faces.reject", &bad).is_err(), "{bad}");
    }
    assert_eq!(s.undo.len(), undo, "a refusal is no undo step");
    assert!(rejected(&s, a, 0).is_empty());
    // a list with one good face and some that do not exist still rejects the good one
    let r = s.execute("faces.reject", &json!({"faces": [{"photo": 987_654, "index": 0}, {"photo": a.0, "index": 0}], "name": "Zed"})).unwrap();
    assert_eq!(r["rejected"], 1, "{r}");
    // a name that is too many for one face is refused, not silently dropped
    for i in 0..199 {
        let _ = s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 0}], "name": format!("n{i}")}));
    }
    assert!(s.execute("faces.reject", &json!({"faces": [{"photo": a.0, "index": 0}], "name": "one too many"})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}
