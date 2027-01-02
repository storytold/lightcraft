//! Organizing commands: smart albums, stacks, virtual copies — through `Session::execute`, with
//! undo and a persistent library (journal replay must reproduce the live state).

use lightcraft_catalog::Flag;
use serde_json::json;

use crate::{EngineError, LibrarySource, Session};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-organize-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn open(dir: &std::path::Path) -> Session {
    let mut s = Session::new();
    s.open_library(dir, true).unwrap();
    s
}

fn leave_redo_entry(s: &mut Session, id: lightcraft_catalog::PhotoId) {
    let rating = if s.catalog.photo(id).unwrap().rating == 5 { 4 } else { 5 };
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": rating})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.redo.is_empty());
}

#[test]
fn smart_album_from_an_exclusion_search_shrinks_as_children_are_tagged() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    s.execute("photo.setMeta", &json!({"ids": [id.0], "keywords": []})).unwrap();
    s.execute("library.filter", &json!({"text": "-keyword:Occasion"})).unwrap();
    let album = s.execute("album.createSmart", &json!({"name": "Needs an occasion"})).unwrap();
    s.execute("library.clearFilter", &json!({})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album["id"]})).unwrap();
    assert!(s.visible_cloned().contains(&id));
    s.execute("photo.setMeta", &json!({"ids": [id.0], "addKeywords": ["Occasion|Family"]})).unwrap();
    assert!(!s.visible_cloned().contains(&id));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.visible_cloned().contains(&id));
}

#[test]
fn smart_album_from_view_updates_live_and_persists() {
    let dir = temp_dir("smart");
    let mut s = open(&dir);
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let want = s.visible_cloned();
    assert!(!want.is_empty());
    let r = s.execute("album.createSmart", &json!({"name": "Four plus"})).unwrap();
    let id = r["id"].as_u64().unwrap();
    assert_eq!(r["count"].as_u64().unwrap() as usize, want.len());
    s.execute("library.clearFilter", &json!({})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    let mut got = s.visible_cloned();
    got.sort();
    let mut w = want.clone();
    w.sort();
    assert_eq!(got, w);
    // live: rating another photo 5 adds it; rating a member 1 removes it
    let other = s.catalog.photos().find(|p| p.rating < 4 && !p.deleted).unwrap().id;
    s.execute("photo.rate", &json!({"ids": [other.0], "rating": 5})).unwrap();
    assert!(s.visible_cloned().contains(&other));
    s.execute("photo.rate", &json!({"ids": [want[0].0], "rating": 1})).unwrap();
    assert!(!s.visible_cloned().contains(&want[0]));
    // manual membership changes are refused
    assert!(s.execute("album.addPhotos", &json!({"id": id, "ids": [want[0].0]})).is_err());
    // edit rules (merge), rename; undo the rename
    s.execute("album.setRules", &json!({"id": id, "rules": {"flag": "pick"}})).unwrap();
    let rules = s.catalog.album(lightcraft_catalog::AlbumId(id)).unwrap().smart.clone().unwrap();
    assert_eq!((rules.rating, rules.flag), (4, Some(Flag::Pick)));
    s.execute("album.rename", &json!({"id": id, "name": "Best picks"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(id)).unwrap().name, "Four plus");
    // rules via params: camera + lens + date range
    let r2 = s
        .execute("album.createSmart", &json!({"name": "Range", "rules": {"dateFrom": "2000-01-01", "dateTo": "2100", "lens": "", "edited": true}}))
        .unwrap();
    let edited = s.catalog.photos().filter(|p| !p.deleted && p.is_edited()).count();
    assert_eq!(r2["count"].as_u64().unwrap() as usize, edited);
    let listed = s.execute("albums.list", &json!({})).unwrap();
    assert!(listed.to_string().contains("\"rulesText\""), "{listed}");
    let expect = s.catalog.to_snapshot();
    drop(s); // crash: replay the log
    let mut s2 = open(&dir);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    // deleting the smart album
    s2.execute("album.delete", &json!({"id": id})).unwrap();
    assert!(s2.catalog.album(lightcraft_catalog::AlbumId(id)).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_metadata_filter_validates_fields_and_saves_a_live_album() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    s.execute("photo.setMeta", &json!({"ids":[id.0],"caption":" "})).unwrap();
    s.execute("library.filter", &json!({"missing":"caption"})).unwrap();
    for (command, params) in [
        ("catalog.query", json!({"filter":{"missing":"captin"}})),
        ("catalog.query", json!({"filter":{"ruleSet":{"rules":[{"field":"missing","op":"is","value":"captin"}]}}})),
        ("library.filter", json!({"missing":"captin"})),
        ("library.filter", json!({"ruleSet":{"rules":[{"field":"missing","op":"is","value":"captin"}]}})),
    ] {
        let err = s.execute(command, &params).unwrap_err();
        assert!(err.to_string().contains("captin"), "{err}");
    }
    assert_eq!(s.filter.missing.as_deref(), Some("caption"));
    let album = s.execute("album.createSmart", &json!({"name":"Needs a caption"})).unwrap();
    let chip = crate::filter_chips(&s.filter, &s.catalog).pop().unwrap();
    s.execute("library.filter", &chip.clear).unwrap();
    assert_eq!(s.filter, Default::default());
    s.execute("library.source", &json!({"kind":"album","id":album["id"]})).unwrap();
    assert!(s.visible_cloned().contains(&id));
    s.execute("photo.setMeta", &json!({"ids":[id.0],"caption":"A summer day"})).unwrap();
    assert!(!s.visible_cloned().contains(&id));
}

/// Blank titles and captions in four combinations on the first four photos, so each missing
/// condition selects some photos and not others.
fn blank_titles_and_captions(s: &mut Session) -> Vec<lightcraft_catalog::PhotoId> {
    let ids: Vec<_> = s.visible_cloned().into_iter().take(4).collect();
    let fields = [("t", "c"), ("t", ""), ("", "c"), ("", "")];
    for (id, (title, caption)) in ids.iter().zip(fields) {
        s.execute("photo.setMeta", &json!({"ids": [id.0], "title": title, "caption": caption})).unwrap();
    }
    ids
}

#[test]
fn missing_filter_accepts_any_case_and_stores_the_key() {
    let mut s = Session::with_demo();
    s.execute("library.filter", &json!({"missing": " Caption "})).unwrap();
    assert_eq!(s.filter.missing.as_deref(), Some("caption"));
    let n = s.execute("catalog.query", &json!({"filter": {"missing": "Caption"}})).unwrap()["total"].as_u64();
    assert_eq!(n, Some(s.visible().len() as u64));
}

#[test]
fn editing_a_jpeg_album_keeps_its_file_type_unless_explicitly_cleared() {
    let mut s = Session::new();
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    let id = s.execute("album.createSmart", &json!({"name":"JPEG picks"})).unwrap()["id"].as_u64().unwrap();
    let album = lightcraft_catalog::AlbumId(id);
    s.execute("album.setRules", &json!({"id":id,"replace":true,"rules":{"rating":4}})).unwrap();
    let filter = s.catalog.album(album).unwrap().smart.as_ref().unwrap();
    assert!(filter.jpeg_only, "editing a different rule must not widen the album");
    assert_eq!(filter.rating, 4);
    s.execute("album.setRules", &json!({"id":id,"replace":true,"rules":{"jpegOnly":false}})).unwrap();
    assert!(!s.catalog.album(album).unwrap().smart.as_ref().unwrap().jpeg_only);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.album(album).unwrap().smart.as_ref().unwrap().jpeg_only);
}

#[test]
fn saving_a_jpeg_album_view_keeps_an_incompatible_source_kind() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    let photo = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "one.jpg", "JPEG", 64, 64, "2026-01-01T00:00:00");
    s.commit("Add JPEG", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let raw = s.execute("album.createSmart", &json!({"name":"Raw", "rules":{"kind":"raw"}})).unwrap();
    s.execute("library.source", &json!({"kind":"album","id":raw["id"]})).unwrap();
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    let album = s.execute("album.createSmart", &json!({"name":"JPEG in Raw"})).unwrap()["id"].clone();
    s.execute("library.source", &json!({"kind":"album","id":album})).unwrap();
    s.execute("library.filter", &json!({"kind":"image"})).unwrap();
    assert!(s.visible().is_empty());
    let saved = s.execute("album.createSmart", &json!({"name":"Current view"})).unwrap();
    assert_eq!(saved["count"], 0, "the JPEG does not satisfy the source album");
    let edited = s.execute("album.setRules", &json!({"id":album,"fromView":true})).unwrap();
    assert_eq!(edited["count"], 0, "saving over the source keeps the same intersection");
}

#[test]
fn intersecting_an_empty_rule_set_with_a_kind_keeps_the_album_editable() {
    use lightcraft_catalog::{AlbumId, Op, Photo, PhotoId, Source};
    for mode in ["all", "none", "any"] {
        let mut s = Session::new();
        let photo = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "one.jpg", "JPEG", 64, 64, "2026-01-01T00:00:00");
        s.commit("Add JPEG", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let rules = json!({"kind":"image","jpegOnly":true,"ruleSet":{"match":mode,"rules":[]}});
        let created = s.execute("album.createSmart", &json!({"name":"Album","rules":rules})).unwrap();
        let id = AlbumId(created["id"].as_u64().unwrap());
        s.execute("library.source", &json!({"kind":"album","id":id.0})).unwrap();
        s.execute("library.filter", &json!({"kind":"raw"})).unwrap();
        let saved = s.execute("album.setRules", &json!({"id":id.0,"fromView":true})).unwrap();
        assert_eq!(saved["count"], 0);
        let filter = s.catalog.album(id).unwrap().smart.as_ref().unwrap();
        let problems = filter.rule_set.as_ref().unwrap().check_for(&s.catalog, Some(id));
        assert!(problems.is_empty(), "{mode}: {problems:?}");
        let cleared = s.execute("album.setRules", &json!({"id":id.0,"rules":{"kind":null}})).unwrap();
        assert_eq!(cleared["count"], created["count"], "clearing Raw restores the original {mode} predicate");
    }
}

#[test]
fn replacing_a_plain_media_filter_still_accepts_photos_of_other_kinds() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    for (id, format, kind) in [(1, "JPEG", MediaKind::Image), (2, "RAW", MediaKind::Raw)] {
        let mut photo = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, format, format, 64, 64, "2026-01-01T00:00:00");
        photo.kind = kind;
        photo.rating = 5;
        s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let raw = s.execute("album.createSmart", &json!({"name":"Raw", "rules":{"kind":"raw"}})).unwrap();
    let rules = json!({"ruleSet":{"rules":[{"field":"rating","op":"is","value":5}]}});
    let patch = s.execute("album.setRules", &json!({"id":raw["id"],"rules":rules})).unwrap();
    assert_eq!(patch["count"], raw["count"]);
    let replaced = s.execute("album.setRules", &json!({"id":raw["id"],"replace":true,"rules":rules})).unwrap();
    assert_eq!(replaced["count"], 2);
}

#[test]
fn replacing_rules_keeps_both_types_of_a_jpeg_view_until_one_is_cleared() {
    use lightcraft_catalog::{AlbumId, MediaKind};
    let mut s = Session::new();
    let raw = s.execute("album.createSmart", &json!({"name":"Raw", "rules":{"kind":"raw"}})).unwrap();
    s.execute("library.source", &json!({"kind":"album","id":raw["id"]})).unwrap();
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    let id = s.execute("album.createSmart", &json!({"name":"JPEG in Raw"})).unwrap()["id"].as_u64().unwrap();
    let types = |s: &Session| {
        let f = s.catalog.album(AlbumId(id)).unwrap().smart.as_ref().unwrap();
        (f.kind, f.jpeg_only)
    };
    assert_eq!(types(&s), (Some(MediaKind::Raw), true));
    for (rules, expected) in [
        (json!({"rating":4}), (Some(MediaKind::Raw), true)),
        (json!({"jpegOnly":false}), (Some(MediaKind::Raw), false)),
        (json!({"kind":null}), (None, true)),
    ] {
        s.execute("album.setRules", &json!({"id":id,"replace":true,"rules":rules})).unwrap();
        assert_eq!(types(&s), expected);
        s.execute("edit.undo", &json!({})).unwrap();
    }
}

#[test]
fn jpeg_and_merged_choices_replace_each_other_in_either_order() {
    let mut s = Session::new();
    s.execute("library.filter", &json!({"jpegOnly":true,"rating":2})).unwrap();
    s.execute("library.filter", &json!({"merged":"hdr"})).unwrap();
    assert!(!s.filter.jpeg_only, "picking a merged result replaces JPEG");
    assert_eq!(s.filter.merged.as_deref(), Some("hdr"));
    assert_eq!(s.filter.rating, 2);
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    assert!(s.filter.jpeg_only);
    assert_eq!(s.filter.merged, None, "picking JPEG replaces a merged result");
    s.execute("library.filter", &json!({"rating":3})).unwrap();
    assert!(s.filter.jpeg_only, "unrelated edits keep JPEG");
    s.execute("library.filter", &json!({"merged":null})).unwrap();
    assert!(s.filter.jpeg_only, "clearing the absent merged choice keeps JPEG");
    s.execute("library.filter", &json!({"merged":"panorama"})).unwrap();
    s.execute("library.filter", &json!({"merged":null,"jpegOnly":true})).unwrap();
    assert!(s.filter.jpeg_only && s.filter.merged.is_none());
    let before = s.filter.clone();
    assert!(s.execute("library.filter", &json!({"jpegOnly":true,"merged":"hdr"})).is_err());
    assert_eq!(s.filter, before, "a refused call changes nothing");
    s.execute("library.filter", &json!({"jpegOnly":false,"merged":"hdr"})).unwrap();
    assert!(!s.filter.jpeg_only);
    assert_eq!(s.filter.merged.as_deref(), Some("hdr"));
}

#[test]
fn a_jpeg_filter_on_photos_has_one_removable_type_chip() {
    let mut s = Session::new();
    s.execute("library.filter", &json!({"kind":"image","jpegOnly":true,"rating":3})).unwrap();
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert!(!chips.iter().any(|c| c.clear.get("kind").is_some() && c.clear.get("jpegOnly").is_none()));
    let jpeg = chips.iter().find(|c| c.clear.get("jpegOnly").is_some()).unwrap();
    s.execute("library.filter", &jpeg.clear).unwrap();
    assert!(!s.filter.jpeg_only);
    assert_eq!(s.filter.rating, 3);
}

#[test]
fn editing_a_missing_metadata_album_keeps_its_condition() {
    let mut s = Session::with_demo();
    blank_titles_and_captions(&mut s);
    let created = s.execute("album.createSmart", &json!({"name": "Needs a caption", "rules": {"missing": "caption"}})).unwrap();
    let (id, count) = (created["id"].clone(), created["count"].clone());
    assert!(count.as_u64().unwrap() > 0 && (count.as_u64().unwrap() as usize) < s.catalog.photos().filter(|p| p.in_library()).count());
    // the edit dialog replaces the rules and renames: the condition it does not show stays
    let edited = s.execute("album.setRules", &json!({"id": id, "replace": true, "rules": {"rating": 0}, "name": "Renamed"})).unwrap();
    assert_eq!(edited["count"], count);
    let rules = s.catalog.album(lightcraft_catalog::AlbumId(id.as_u64().unwrap())).unwrap().smart.clone().unwrap();
    assert_eq!(rules.missing.as_deref(), Some("caption"));
    // unless the call drops it
    s.execute("album.setRules", &json!({"id": id, "replace": true, "rules": {"missing": null}})).unwrap();
    let rules = s.catalog.album(lightcraft_catalog::AlbumId(id.as_u64().unwrap())).unwrap().smart.clone().unwrap();
    assert_eq!(rules.missing, None);
}

#[test]
fn saving_a_view_keeps_edits_beside_an_unrecognised_stored_missing_field() {
    use lightcraft_catalog::{Album, AlbumId, Filter, Op};
    let mut s = Session::with_demo();
    // A smart album saved by a version that knows another metadata field.
    let future = Filter { missing: Some("altText".into()), ..Filter::default() };
    let id = s.catalog.alloc_album_id();
    let mut album = Album::new(id, "Future field");
    album.smart = Some(Box::new(future));
    s.commit("Load album", Op::AddAlbum { album }).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id.0})).unwrap();
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let copy = s.execute("album.createSmart", &json!({"name": "Rated"})).unwrap();
    s.execute("album.setRules", &json!({"id": id.0, "fromView": true})).unwrap();
    for saved in [id, AlbumId(copy["id"].as_u64().unwrap())] {
        let rules = s.catalog.album(saved).unwrap().smart.as_ref().unwrap();
        assert_eq!(rules.missing.as_deref(), Some("altText"));
        assert_eq!(rules.rating, 4);
    }
    // Editing another field is fine, but an explicit unknown key stays an error.
    s.execute("album.setRules", &json!({"id": id.0, "rules": {"rating": 2}})).unwrap();
    assert!(s.execute("album.setRules", &json!({"id": id.0, "rules": {"missing": "altText"}})).is_err());
    let rules = s.catalog.album(id).unwrap().smart.as_ref().unwrap();
    assert_eq!(rules.rating, 2);
    assert_eq!(rules.missing.as_deref(), Some("altText"));
}

#[test]
fn applying_a_stored_preset_allows_edits_but_not_explicit_unknown_fields() {
    let mut s = Session::with_demo();
    s.filter.missing = Some("altText".into());
    s.execute("filter.savePreset", &json!({"name": "Future field"})).unwrap();
    s.execute("library.filter", &json!({"missing": null})).unwrap();
    s.execute("filter.applyPreset", &json!({"name": "Future field"})).unwrap();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    assert!(s.execute("library.filter", &json!({"missing": "altText", "rating": 1})).is_err());
    assert_eq!(s.filter.rating, 3);
    assert_eq!(s.filter.missing.as_deref(), Some("altText"));
    s.execute("library.filter", &json!({"missing": null})).unwrap();
    assert_eq!(s.filter.missing, None);
    assert_eq!(s.filter.rating, 3);
}

#[test]
fn saving_a_filtered_missing_metadata_album_view_keeps_both_conditions() {
    let mut s = Session::with_demo();
    let ids = blank_titles_and_captions(&mut s);
    let album = s.execute("album.createSmart", &json!({"name": "No title", "rules": {"missing": "title"}})).unwrap()["id"].clone();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.filter", &json!({"missing": "caption"})).unwrap();
    let mut view = s.visible_cloned();
    view.sort();
    assert!(view.contains(&ids[3]) && !ids[..3].iter().any(|id| view.contains(id)), "no title and no caption: {view:?}");
    for command in ["album.createSmart", "album.setRules"] {
        let params = if command == "album.createSmart" { json!({"name": "Both"}) } else { json!({"id": album, "fromView": true}) };
        let saved = s.execute(command, &params).unwrap();
        let id = if command == "album.createSmart" { saved["id"].clone() } else { album.clone() };
        s.execute("library.clearFilter", &json!({})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
        let mut got = s.visible_cloned();
        got.sort();
        assert_eq!(got, view, "{command}: the saved album holds the photos of the view");
        if command == "album.createSmart" {
            s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
            s.execute("library.filter", &json!({"missing": "caption"})).unwrap();
        }
    }
}

/// A smart album's own search and keyword narrow its view together with the filter bar's, so an album saved from
/// that view asks for both, and saving the same view again changes nothing.
#[test]
fn saving_a_searched_smart_album_view_keeps_the_albums_own_search() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    for (rules, bar) in [
        (json!({"text": "beach"}), json!({"text": "sunset"})),
        // (an unclosed quote runs to the end of the text)
        (json!({"text": "\"on the beach"}), json!({"text": "sunset"})),
        (json!({"text": "\"on the beach"}), json!({"text": "\"at sunset"})),
        (json!({"keyword": "Places|North Sea"}), json!({"keyword": "Evening"})),
        (json!({"text": "beach", "keyword": "Places|North Sea"}), json!({"text": "sunset", "keyword": "Evening"})),
    ] {
        let mut s = Session::new();
        let (beach, sunset) = (("on the beach", "Places|North Sea"), ("at sunset", "Evening"));
        for (id, of) in [(1, vec![beach]), (2, vec![sunset]), (3, vec![beach, sunset])] {
            let mut photo = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "one.jpg", "JPEG", 64, 64, "2026-01-01T00:00:00");
            photo.meta.caption = of.iter().map(|o| o.0).collect::<Vec<_>>().join(" ");
            photo.meta.keywords = of.iter().map(|o| o.1.to_owned()).collect();
            s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let album = s.execute("album.createSmart", &json!({"name": "Beach", "rules": rules})).unwrap()["id"].clone();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        s.execute("library.filter", &bar).unwrap();
        assert_eq!(s.visible_cloned(), [PhotoId(3)], "{rules}: the view has the one photo that matches both");
        let saved = s.view_rules().unwrap();
        assert_eq!(s.catalog.query(&saved, &Default::default()), [PhotoId(3)], "{rules}: and so does the album saved from it");
        s.execute("album.setRules", &json!({"id": album, "fromView": true})).unwrap();
        assert_eq!(s.view_rules().unwrap(), saved, "{rules}");
    }
}

/// Two searches that each have an unclosed quote have no common form, so neither command saves only one of them.
#[test]
fn saving_a_view_with_two_unclosed_quotes_is_refused() {
    let mut s = Session::new();
    let album = s.execute("album.createSmart", &json!({"name": "Prints", "rules": {"text": "24\""}})).unwrap()["id"].clone();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.filter", &json!({"text": "70\""})).unwrap();
    let before = s.catalog.albums().count();
    for (command, params) in [("album.createSmart", json!({"name": "Both"})), ("album.setRules", json!({"id": album, "fromView": true}))] {
        let why = s.execute(command, &params).unwrap_err().to_string();
        assert!(why.contains("24\"") && why.contains("70\""), "{command}: {why}");
    }
    assert_eq!(s.catalog.albums().count(), before);
    s.execute("library.filter", &json!({"text": ""})).unwrap();
    assert_eq!(s.view_rules().unwrap().text, "24\"", "the album keeps its own search");
}

/// The view tests the album's keyword by its path alone: the saved album takes in neither a photo that only has it as a
/// synonym or as a lower level of another path, nor loses it over a quote in the name.
#[test]
fn saving_a_view_keeps_the_albums_keyword_as_a_path() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    for own in ["Beach", "24\" Prints", " Beach "] {
        let mut s = Session::new();
        let (below, level) = (format!("{own}|Dunes"), format!("Trips|{own}"));
        for (id, keyword) in [(1, own), (2, below.as_str()), (3, "Shore"), (4, level.as_str()), (5, "Other")] {
            let mut photo = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "one.jpg", "JPEG", 64, 64, "2026-01-01T00:00:00");
            photo.meta.keywords = vec!["Evening".into(), keyword.into()];
            s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.execute("keyword.edit", &json!({"keyword": "Shore", "synonyms": [own]})).unwrap();
        let album = s.execute("album.createSmart", &json!({"name": "Own", "rules": {"keyword": own}})).unwrap()["id"].clone();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        s.execute("library.filter", &json!({"keyword": "Evening"})).unwrap();
        let shown = s.visible_cloned();
        assert_eq!(shown.len(), 2, "{own}: the keyword and the one below it");
        let saved = s.view_rules().unwrap();
        assert_eq!(s.catalog.query(&saved, &Default::default()), shown, "{own}");
        assert!(saved.rule_set.as_ref().unwrap().check_for(&s.catalog, None).is_empty(), "{own}: a rule the editor accepts");
    }
}

#[test]
fn saving_a_view_again_keeps_the_albums_rules_beside_the_bars() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let caption = |word: &str| json!({"rules": [{"field": "caption", "op": "contains", "value": word}]});
    for own in [json!({"keyword": "Beach"}), json!({"keyword": "Beach", "ruleSet": caption("calm")})] {
        let mut s = Session::new();
        for (id, keyword, text) in [(1, "Beach", "calm sunset"), (2, "Beach", "sunset"), (3, "Beach", "calm"), (4, "Other", "calm sunset")] {
            let mut photo = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "one.jpg", "JPEG", 64, 64, "2026-01-01T00:00:00");
            photo.meta.keywords = vec!["Evening".into(), keyword.into()];
            photo.meta.caption = text.into();
            s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let album = s.execute("album.createSmart", &json!({"name": "Own", "rules": own})).unwrap()["id"].clone();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        s.execute("library.filter", &json!({"keyword": "Evening", "ruleSet": caption("sunset")})).unwrap();
        let shown = s.visible_cloned();
        assert!(!shown.is_empty() && !shown.contains(&PhotoId(3)) && !shown.contains(&PhotoId(4)), "{own}");
        s.execute("album.setRules", &json!({"id": album, "fromView": true})).unwrap();
        let first = s.view_rules().unwrap();
        assert_eq!(s.catalog.query(&first, &Default::default()), shown, "{own}");
        s.execute("album.setRules", &json!({"id": album, "fromView": true})).unwrap();
        assert_eq!(s.view_rules().unwrap(), first, "{own}: nothing changes the second time");
        assert_eq!(s.visible_cloned(), shown, "{own}");
    }
}

#[test]
fn catalog_query_upgrades_old_album_rules_before_testing_missing_metadata() {
    let mut s = Session::with_demo();
    let plain = s.execute("album.create", &json!({"name": "Plain", "addSelected": false})).unwrap()["id"].clone();
    let rule = |op: &str| json!({"field": "album", "op": op, "value": plain});
    let ask = |s: &mut Session, filter: serde_json::Value| s.execute("catalog.query", &json!({"filter": filter}));
    let old = ask(&mut s, json!({"ruleSet": {"rules": [rule("gte")]}})).unwrap();
    let with_missing = ask(&mut s, json!({"missing": "caption", "ruleSet": {"rules": [rule("gte")]}})).unwrap();
    let upgraded = ask(&mut s, json!({"missing": "caption", "ruleSet": {"rules": [rule("isNot")]}})).unwrap();
    assert!(old["total"].as_u64().unwrap() >= with_missing["total"].as_u64().unwrap());
    assert_eq!(with_missing["total"], upgraded["total"]);
}

#[test]
fn smart_album_from_smart_album_view_keeps_its_rules() {
    let mut s = Session::with_demo();
    let id = s.execute("album.createSmart", &json!({"name": "Picks", "rules": {"flag": "pick"}})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    let r = s.view_rules().unwrap();
    assert_eq!((r.flag, r.rating, r.album), (Some(Flag::Pick), 3, None));
    assert_eq!(s.source, LibrarySource::Album(lightcraft_catalog::AlbumId(id)));
}

/// Saving the view of a smart album keeps the filter bar's settings even when the album holds a
/// rule that no longer checks (it tests an album that has since been deleted).
#[test]
fn smart_album_view_keeps_the_filter_bar_over_a_stale_rule() {
    let mut s = Session::with_demo();
    let gone = s.execute("album.create", &json!({"name": "Gone", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let rules = json!({"ruleSet": {"rules": [{"field": "album", "op": "isNot", "value": gone}]}});
    let id = s.execute("album.createSmart", &json!({"name": "Not in Gone", "rules": rules})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.delete", &json!({"id": gone})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    let r = s.view_rules().unwrap();
    assert_eq!(r.rating, 3, "the filter bar's rating survives");
    assert!(r.rule_set.is_some(), "and so do the album's own rules");
}

#[test]
fn virtual_copies_are_independent_and_persist() {
    let dir = temp_dir("vc");
    let mut s = open(&dir);
    let src = s.visible_cloned()[1];
    let album = s.execute("album.create", &json!({"name": "Keep", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": album, "ids": [src.0]})).unwrap();
    s.execute("library.select", &json!({"ids": [src.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let undo_before = s.undo.len();
    let r = s.execute("photo.virtualCopy", &json!({})).unwrap();
    assert_eq!(s.undo.len(), undo_before + 1);
    let c1 = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
    let r2 = s.execute("photo.virtualCopy", &json!({"ids": [src.0]})).unwrap();
    let c2 = lightcraft_catalog::PhotoId(r2["ids"][0].as_u64().unwrap());
    let (p, a, b) = (s.catalog.photo(src).unwrap().clone(), s.catalog.photo(c1).unwrap().clone(), s.catalog.photo(c2).unwrap().clone());
    assert_eq!((a.copy_of, a.copy_name.as_deref()), (Some(src), Some("Copy 1")));
    assert_eq!(b.copy_name.as_deref(), Some("Copy 2"));
    assert_eq!(a.source, p.source, "shares the original file");
    assert_eq!(a.develop.light.exposure, 0.5, "starts from the current settings");
    // a copy of a copy names itself after the master
    let r3 = s.execute("photo.virtualCopy", &json!({"ids": [c1.0]})).unwrap();
    let c3 = s.catalog.photo(lightcraft_catalog::PhotoId(r3["ids"][0].as_u64().unwrap())).unwrap().clone();
    assert_eq!((c3.copy_of, c3.copy_name.as_deref()), (Some(src), Some("Copy 3")));
    // independent settings
    s.execute("library.select", &json!({"ids": [c1.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -1.0})).unwrap();
    assert_eq!(s.catalog.photo(src).unwrap().develop.light.exposure, 0.5);
    assert_eq!(s.catalog.photo(c1).unwrap().develop.light.exposure, -1.0);
    // same album, stacked (expanded) with the original, visible in the grid
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.starts_with(&[src, c2, c1, c3.id]));
    assert_eq!(s.catalog.stack_of(c1).unwrap().photos, vec![src, c2, c1, c3.id]);
    assert!(s.visible_cloned().contains(&c2));
    let found = s.execute("catalog.query", &json!({"filter": {"text": "copy:yes"}})).unwrap();
    assert_eq!(found["total"], 3);
    // undo removes a copy completely
    s.execute("edit.undo", &json!({})).unwrap(); // exposure
    s.execute("edit.undo", &json!({})).unwrap(); // third copy
    assert!(s.catalog.photo(c3.id).is_none());
    let expect = s.catalog.to_snapshot();
    drop(s);
    let s2 = open(&dir);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn virtual_copy_batch_writes_shared_memberships_once_and_undoes_together() {
    use lightcraft_catalog::{AlbumId, Op, PhotoId};

    let mut s = Session::with_demo();
    let ids = s.visible_cloned();
    let (a, b) = (ids[0], ids[1]);
    let album = s.execute("album.create", &json!({"name": "Batch", "addSelected": false})).unwrap();
    let album = AlbumId(album["id"].as_u64().unwrap());
    s.execute("album.addPhotos", &json!({"id": album.0, "ids": [a.0, b.0]})).unwrap();
    s.execute("stack.group", &json!({"ids": [a.0, b.0], "top": a.0})).unwrap();
    let before = s.pending_log.len();
    let result = s.execute("photo.virtualCopy", &json!({"ids": [a.0, b.0, a.0]})).unwrap();
    let made: Vec<_> = result["ids"].as_array().unwrap().iter().map(|v| PhotoId(v.as_u64().unwrap())).collect();
    let expected = vec![a, made[2], made[0], b, made[1]];
    assert_eq!(s.catalog.album(album).unwrap().photos, expected);
    assert_eq!(s.catalog.stack_of(a).unwrap().photos, expected);
    let [Op::Batch { ops }] = &s.pending_log[before..] else { panic!("expected one journal batch") };
    assert_eq!(ops.iter().filter(|op| matches!(op, Op::SetAlbumPhotos { id, .. } if *id == album)).count(), 1);
    assert_eq!(ops.iter().filter(|op| matches!(op, Op::SetStack { .. })).count(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.album(album).unwrap().photos, vec![a, b]);
    assert!(made.iter().all(|id| s.catalog.photo(*id).is_none()));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(a).unwrap().photos, expected);
}

#[test]
fn virtual_copy_explicit_name_bypasses_exhausted_counter() {
    let mut s = Session::with_demo();
    let visible = s.visible_cloned();
    let src = visible[0];
    s.execute("photo.virtualCopy", &json!({"ids": [src.0], "name": "Copy 4294967295"})).unwrap();

    let result = s.execute("photo.virtualCopy", &json!({"ids": [src.0], "name": "Proof copy"}));
    assert!(result.is_ok(), "an explicit name does not need a numeric suffix: {result:?}");
    let id = lightcraft_catalog::PhotoId(result.unwrap()["ids"][0].as_u64().unwrap());
    let copy = s.catalog.photo(id).unwrap();
    assert_eq!(copy.copy_of, Some(src));
    assert_eq!(copy.copy_name.as_deref(), Some("Proof copy"));
}

#[test]
fn virtual_copy_exhausted_counter_returns_bad_params() {
    let mut s = Session::with_demo();
    let visible = s.visible_cloned();
    let src = visible[0];
    s.execute("photo.virtualCopy", &json!({"ids": [src.0], "name": "Copy 4294967295"})).unwrap();
    leave_redo_entry(&mut s, visible[1]);

    let before = s.catalog.to_snapshot();
    let revision = s.catalog.revision;
    let selection = (s.selection.ids.clone(), s.selection.active);
    let commits = s.commits();
    let undo = s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();
    let redo = s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();

    let result = s.execute("photo.virtualCopy", &json!({"ids": [src.0]}));
    let actionable =
        matches!(&result, Err(EngineError::BadParams { cmd, msg }) if cmd == "photo.virtualCopy" && msg.contains("provide an explicit name"));
    assert_eq!(s.catalog.to_snapshot(), before, "exhaustion must not allocate IDs or mutate the catalog");
    assert_eq!(s.catalog.revision, revision);
    assert_eq!((s.selection.ids.clone(), s.selection.active), selection);
    assert_eq!(s.commits(), commits);
    assert_eq!(s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), undo);
    assert_eq!(s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), redo);
    assert!(actionable, "expected actionable parameter error, got {result:?}");
}

#[test]
fn virtual_copy_numbering_failure_does_not_partially_change_batch() {
    let mut s = Session::with_demo();
    let visible = s.visible_cloned();
    let (first, second) = (visible[0], visible[1]);
    s.execute("photo.virtualCopy", &json!({"ids": [second.0], "name": "Copy 4294967295"})).unwrap();
    leave_redo_entry(&mut s, visible[2]);
    s.execute("library.select", &json!({"ids": [first.0, second.0], "active": first.0})).unwrap();

    let before = s.catalog.to_snapshot();
    let revision = s.catalog.revision;
    let selection = (s.selection.ids.clone(), s.selection.active);
    let commits = s.commits();
    let undo = s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();
    let redo = s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();

    let result = s.execute("photo.virtualCopy", &json!({"ids": [first.0, second.0]}));
    let bad_params = matches!(&result, Err(EngineError::BadParams { cmd, .. }) if cmd == "photo.virtualCopy");
    assert_eq!(s.catalog.to_snapshot(), before, "a later exhausted master must not leave earlier copies behind");
    assert_eq!(s.catalog.revision, revision);
    assert_eq!((s.selection.ids.clone(), s.selection.active), selection);
    assert_eq!(s.commits(), commits);
    assert_eq!(s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), undo);
    assert_eq!(s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), redo);
    assert!(bad_params, "expected batch preflight error, got {result:?}");
}

#[test]
fn virtual_copy_batch_reserves_numbers_for_the_same_master() {
    let mut s = Session::with_demo();
    let visible = s.visible_cloned();
    let src = visible[0];
    let near_limit = lightcraft_catalog::PhotoId(
        s.execute("photo.virtualCopy", &json!({"ids": [src.0], "name": "Copy 4294967294"})).unwrap()["ids"][0].as_u64().unwrap(),
    );
    leave_redo_entry(&mut s, visible[1]);
    s.execute("library.select", &json!({"ids": [src.0, near_limit.0], "active": src.0})).unwrap();

    let before = s.catalog.to_snapshot();
    let revision = s.catalog.revision;
    let selection = (s.selection.ids.clone(), s.selection.active);
    let commits = s.commits();
    let undo = s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();
    let redo = s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>();

    let result = s.execute("photo.virtualCopy", &json!({"ids": [src.0, near_limit.0]}));
    let bad_params = matches!(&result, Err(EngineError::BadParams { cmd, .. }) if cmd == "photo.virtualCopy");
    assert_eq!(s.catalog.to_snapshot(), before, "same-master reservations must be checked before either copy is added");
    assert_eq!(s.catalog.revision, revision);
    assert_eq!((s.selection.ids.clone(), s.selection.active), selection);
    assert_eq!(s.commits(), commits);
    assert_eq!(s.undo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), undo);
    assert_eq!(s.redo.iter().map(|entry| entry.label.clone()).collect::<Vec<_>>(), redo);
    assert!(bad_params, "a shared master has only one number left: {result:?}");
}

#[test]
fn virtual_copy_last_valid_number_can_be_created_and_undone() {
    let mut s = Session::with_demo();
    let src = s.visible_cloned()[0];
    s.execute("photo.virtualCopy", &json!({"ids": [src.0], "name": "Copy 4294967294"})).unwrap();

    let result = s.execute("photo.virtualCopy", &json!({"ids": [src.0]})).unwrap();
    let id = lightcraft_catalog::PhotoId(result["ids"][0].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id).unwrap().copy_name.as_deref(), Some("Copy 4294967295"));
    assert_eq!(s.catalog.photo(id).unwrap().copy_of, Some(src));

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).is_none(), "one undo removes the last valid copy");
}

/// Issue #1493: soft-delete must drop the copy from the stack so `1/2` does not linger, and
/// deleting `2/3` renumbers the rest to `1/2` `2/2`. Undo restores the stack.
#[test]
fn deleting_a_virtual_copy_drops_it_from_the_stack() {
    let mut s = Session::with_demo();
    let src = s.visible_cloned()[0];
    s.execute("library.select", &json!({"ids": [src.0]})).unwrap();
    let c1 = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    let c2 = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [src.0]})).unwrap()["ids"][0].as_u64().unwrap());
    assert_eq!(s.catalog.stack_of(src).unwrap().photos, vec![src, c2, c1]);
    s.execute("photo.delete", &json!({"ids": [c2.0]})).unwrap();
    let left = s.catalog.stack_of(src).expect("two members remain stacked");
    assert_eq!(left.photos, vec![src, c1]);
    assert_eq!((left.position(src), left.position(c1), left.photos.len()), (Some(0), Some(1), 2), "1/2 and 2/2");
    assert!(s.catalog.photo(c2).unwrap().deleted);
    s.execute("photo.delete", &json!({"ids": [c1.0]})).unwrap();
    assert!(s.catalog.stack_of(src).is_none(), "the original is unstacked once it is the only member");
    assert!(s.catalog.photo(c1).unwrap().deleted);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.catalog.photo(c1).unwrap().deleted);
    assert_eq!(s.catalog.stack_of(src).unwrap().photos, vec![src, c1]);
}

#[test]
fn stacks_group_collapse_and_replay() {
    let dir = temp_dir("stacks");
    let mut s = open(&dir);
    let vis = s.visible_cloned();
    let n = vis.len();
    let (a, b, c) = (vis[2], vis[3], vis[4]);
    s.execute("library.select", &json!({"ids": [a.0, b.0, c.0], "active": b.0})).unwrap();
    let r = s.execute("stack.group", &json!({})).unwrap();
    assert_eq!(r["count"], 3);
    // collapsed by default: the top (the active photo) stands for the stack
    let v = s.visible_cloned();
    assert_eq!(v.len(), n - 2);
    assert!(v.contains(&b) && !v.contains(&a) && !v.contains(&c));
    assert_eq!(s.selection.active, Some(b));
    let info = s.execute("photo.inspect", &json!({"id": a.0})).unwrap();
    assert_eq!(info["stack"]["photos"], json!([b.0, a.0, c.0]));
    // expand: members follow the top
    s.execute("stack.toggle", &json!({})).unwrap();
    let v = s.visible_cloned();
    let i = v.iter().position(|x| *x == b).unwrap();
    assert_eq!(&v[i..i + 3], &[b, a, c]);
    // set top, collapse with a member active → active moves to the visible top
    s.execute("library.select", &json!({"ids": [c.0]})).unwrap();
    s.execute("stack.setTop", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("stack.toggle", &json!({})).unwrap();
    assert_eq!(s.selection.active, Some(c));
    // remove from stack; undo
    s.execute("stack.remove", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(s.catalog.stack_of(c).unwrap().photos, vec![c, b]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(c).unwrap().photos.len(), 3);
    // auto-stack the rest of the view: a huge gap groups everything unstacked
    let pre = s.execute("stack.auto", &json!({"gap": 1e9, "preview": true})).unwrap();
    assert_eq!(pre["stacks"], 1);
    assert_eq!(s.catalog.stacks().count(), 1, "preview changes nothing");
    s.execute("stack.auto", &json!({"gap": 1e9})).unwrap();
    assert_eq!(s.catalog.stacks().count(), 2);
    assert_eq!(s.visible_cloned().len(), 2);
    s.execute("stack.expandAll", &json!({})).unwrap();
    assert_eq!(s.visible_cloned().len(), n);
    let expect = s.catalog.to_snapshot();
    drop(s);
    let mut s2 = open(&dir);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    s2.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s2.execute("stack.ungroup", &json!({})).unwrap();
    assert_eq!(s2.catalog.stacks().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn album_source_reports_in_library_state_and_persists_the_view() {
    // An album source made `library.state` panic (serde can't put an integer in an internally
    // tagged enum) and `view.json` empty, so the view was lost on the next launch.
    let dir = temp_dir("album-view");
    let mut s = open(&dir);
    let id = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName"})).unwrap();
    let st = s.execute("library.state", &json!({})).unwrap();
    assert_eq!(st["source"], json!({"kind": "album", "id": id}));
    // the reported source is what `library.source` takes
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.source", &st["source"]).unwrap();
    assert_eq!(s.source, LibrarySource::Album(lightcraft_catalog::AlbumId(id)));
    assert_eq!(s.execute("library.state", &json!({})).unwrap()["source"], json!({"kind": "album", "id": id}));
    s.close_library().unwrap();
    drop(s);
    let s2 = open(&dir);
    assert_eq!(s2.source, LibrarySource::Album(lightcraft_catalog::AlbumId(id)));
    assert_eq!(serde_json::to_value(s2.sort).unwrap()["key"], "fileName", "the rest of the view is restored too");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library opens unfiltered: the source and sort come back, a filter from the last session does not
/// (it would hide photos behind a small badge).
#[test]
fn filters_are_not_restored_when_a_library_reopens() {
    let dir = temp_dir("filter-not-restored");
    let mut s = open(&dir);
    let all = s.visible_cloned().len();
    s.execute("library.sort", &json!({"key": "fileName"})).unwrap();
    s.execute("library.filter", &json!({"rating": 5, "date": "2026-01-16", "person": "Jane Doe"})).unwrap();
    assert!(s.visible_cloned().len() < all);
    s.close_library().unwrap();
    drop(s);
    let mut s2 = open(&dir);
    assert_eq!(s2.filter, lightcraft_catalog::Filter::default());
    assert_eq!(s2.visible_cloned().len(), all);
    assert_eq!(serde_json::to_value(s2.sort).unwrap()["key"], "fileName", "the rest of the view is restored");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unknown_filter_fields_cannot_broaden_a_query_or_overwrite_a_view() {
    let dir = temp_dir("filter-fields");
    let mut s = open(&dir);
    assert!(!s.visible().is_empty());
    let absent = json!({"camera":"nonexistent-model"});
    assert_eq!(s.execute("library.filter", &absent).unwrap()["count"], 0);
    let before = s.filter.clone();
    for (command, params) in [
        ("catalog.query", json!({"filter":{"cameraModel":"nonexistent-model"}})),
        ("library.filter", json!({"camera":null, "cameraModel":"nonexistent-model"})),
        ("album.createSmart", json!({"name":"Unintended", "rules":{"cameraModel":"nonexistent-model"}})),
    ] {
        let error = s.execute(command, &params).unwrap_err().to_string();
        assert!(error.contains("`cameraModel`") && error.contains("`camera`"), "{error}");
    }
    assert_eq!(s.filter, before);
    assert!(s.visible().is_empty());
    assert_eq!(s.execute("catalog.query", &json!({"filter":absent})).unwrap()["total"], 0);
    // A field skipped when serializing defaults must still be recognized.
    s.execute("library.filter", &json!({"camera":null, "flags":["pick"]})).unwrap();
    assert_eq!(s.filter.flags, vec![Flag::Pick]);
    // The command check must not make an older reader discard a preset written by a newer one.
    let preset: crate::cmd::filters::FilterPreset =
        serde_json::from_value(json!({"name":"Future", "filter":{"camera":"A", "futureField":true}})).unwrap();
    assert_eq!(preset.filter.camera.as_deref(), Some("A"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filter_chips_clear_one_filter_and_total_ignores_the_filter() {
    let dir = temp_dir("chips");
    let mut s = open(&dir);
    let all = s.visible_cloned().len();
    assert!(all > 1);
    assert_eq!(s.source_total(), Some(all));
    s.execute("library.filter", &json!({"rating": 4, "date": "2026-01-16", "text": "x"})).unwrap();
    // the total is the source's, whatever the filter hides
    assert_eq!(s.source_total(), Some(all));
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    let labels: Vec<&str> = chips.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["Search: “x”", "Rating ≥ 4★", "Date: January 16, 2026"]);
    // clearing the date chip leaves the other two filters alone
    s.execute("library.filter", &chips[2].clear).unwrap();
    assert_eq!(s.filter.date, None);
    assert_eq!((s.filter.rating, s.filter.text.as_str()), (4, "x"));
    for c in crate::filter_chips(&s.filter, &s.catalog) {
        s.execute("library.filter", &c.clear).unwrap();
    }
    assert_eq!(s.filter, Default::default());
}

/// A shuffle is part of the saved view: the same seed (and so the same grid) is back on the next launch.
#[test]
fn random_sort_persists_with_the_view() {
    let dir = temp_dir("random-view");
    let mut s = open(&dir);
    s.execute("library.sort", &json!({"key": "random", "seed": 123_456_789})).unwrap();
    s.close_library().unwrap();
    drop(s);
    let s2 = open(&dir);
    assert_eq!(s2.sort.key, lightcraft_catalog::SortKey::Random);
    assert_eq!(s2.sort.seed, 123_456_789);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #501: deleting a populated folder is one reversible, durable catalog edit.
#[test]
fn deleting_an_album_folder_preserves_photos_and_restores_its_subtree() {
    use lightcraft_catalog::AlbumId;
    let dir = temp_dir("delete-folder");
    let mut s = open(&dir);
    let make = |s: &mut Session, p| s.execute("album.create", &p).unwrap()["id"].as_u64().unwrap();
    let outer = make(&mut s, json!({"name": "Trips", "folder": true}));
    let nested = make(&mut s, json!({"name": "Europe", "folder": true, "parent": outer}));
    let album = make(&mut s, json!({"name": "Best", "parent": nested, "addSelected": true}));
    let sibling = make(&mut s, json!({"name": "Kept", "addSelected": true}));
    let smart = s.execute("album.createSmart", &json!({"name": "Rated", "parent": outer, "rules": {"rating": 4}})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.reorder", &json!({"id": album, "parent": nested})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    let before = s.catalog.to_snapshot();
    let photos = serde_json::to_value(s.catalog.photos().collect::<Vec<_>>()).unwrap();
    let undo_before = s.undo.len();
    s.execute("album.delete", &json!({"id": outer})).unwrap();
    for id in [outer, nested, album, smart] {
        assert!(s.catalog.album(AlbumId(id)).is_none());
    }
    assert!(s.catalog.album(AlbumId(sibling)).is_some());
    assert_eq!(serde_json::to_value(s.catalog.photos().collect::<Vec<_>>()).unwrap(), photos);
    assert_eq!(s.source, LibrarySource::All, "a deleted descendant cannot remain the source");
    assert_eq!(s.undo.len(), undo_before + 1);
    let deleted = s.catalog.to_snapshot();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), before, "all album fields and memberships restored");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), deleted);
    let undo_after = s.undo.len();
    assert!(s.execute("album.delete", &json!({"id": outer})).is_err());
    assert_eq!(s.catalog.to_snapshot(), deleted, "missing id leaves the catalog unchanged");
    assert_eq!(s.undo.len(), undo_after);
    drop(s);
    let reopened = open(&dir);
    assert_eq!(reopened.catalog.to_snapshot(), deleted, "journal replay preserves the deletion");
    drop(reopened);
    let _ = std::fs::remove_dir_all(dir);
}

/// A huge `start` is a validation error, not an arithmetic overflow in the numbering.
#[test]
fn rename_huge_start_is_a_bad_param() {
    let mut s = Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    let names_before: Vec<String> = s.catalog.photos().map(|p| p.file_name.clone()).collect();
    for cmd in ["photo.renamePreview", "photo.rename"] {
        let e = s.execute(cmd, &json!({"template": "{seq}", "start": u64::MAX, "ids": ids})).unwrap_err();
        assert!(e.to_string().contains("start out of range"), "{cmd}: {e}");
    }
    let names_after: Vec<String> = s.catalog.photos().map(|p| p.file_name.clone()).collect();
    assert_eq!(names_before, names_after, "a rejected rename changes nothing");
    // the last start whose whole sequence fits is accepted, one more is not
    let fits = usize::MAX as u64 - 2;
    let r = s.execute("photo.renamePreview", &json!({"template": "{seq}", "start": fits, "ids": ids}));
    assert!(r.is_ok(), "{r:?}");
    let r = s.execute("photo.renamePreview", &json!({"template": "{seq}", "start": fits + 1, "ids": ids}));
    assert!(r.is_err(), "{r:?}");
}

#[test]
fn stack_toggle_by_ids_leaves_the_selection_alone() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let (loose, top, member) = (vis[0], vis[1], vis[2]);
    s.execute("library.select", &json!({"ids": [top.0, member.0], "active": top.0})).unwrap();
    s.execute("stack.group", &json!({})).unwrap();
    // a loose photo is selected: the stack is named by `ids` (a badge click), not selected
    s.execute("library.select", &json!({"ids": [loose.0]})).unwrap();
    let r = s.execute("stack.toggle", &json!({"ids": [member.0]})).unwrap();
    assert_eq!(r["changed"], 1, "{r}");
    assert!(!s.catalog.stack_of(top).unwrap().collapsed);
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![loose], Some(loose)), "the selection is untouched");
    s.execute("stack.toggle", &json!({"ids": [top.0]})).unwrap();
    assert!(s.catalog.stack_of(top).unwrap().collapsed);
    // naming only loose photos is refused without a commit, as is an unknown id
    let commits = s.commits();
    assert!(s.execute("stack.toggle", &json!({"ids": [loose.0]})).is_err());
    assert!(s.execute("stack.toggle", &json!({"ids": [999_999]})).is_err());
    assert_eq!(s.commits(), commits);
    // without `ids` the selection still decides (a loose photo selected: not available)
    assert!(matches!(s.execute("stack.toggle", &json!({})), Err(crate::EngineError::Disabled(..))));
}

/// Add to Album with a collapsed stack selected (its top photo) adds every photo of the stack, so the
/// album still holds them all once the stack is ungrouped; an expanded stack adds only what is selected,
/// and `ids` adds exactly the photos named (issue #4977).
#[test]
fn add_to_album_takes_a_collapsed_stack_whole() {
    let mut s = Session::with_demo();
    let v: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
    s.execute("stack.group", &json!({"ids": [v[0], v[1]], "top": v[0]})).unwrap();
    let album =
        |s: &mut Session, name: &str| s.execute("album.create", &json!({"name": name, "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let held = |s: &Session, a: u64| {
        let mut p: Vec<u64> = s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().photos.iter().map(|p| p.0).collect();
        p.sort_unstable();
        p
    };
    let mut both = vec![v[0], v[1]];
    both.sort_unstable();

    s.execute("library.select", &json!({"ids": [v[0]]})).unwrap();
    let a = album(&mut s, "Collapsed");
    s.execute("album.addPhotos", &json!({"id": a})).unwrap();
    s.execute("stack.ungroup", &json!({"ids": [v[0]]})).unwrap();
    assert_eq!(held(&s, a), both, "the photo under the top came along");

    s.execute("stack.group", &json!({"ids": [v[0], v[1]], "top": v[0], "collapsed": false})).unwrap();
    s.execute("library.select", &json!({"ids": [v[0]]})).unwrap();
    let b = album(&mut s, "Expanded");
    s.execute("album.addPhotos", &json!({"id": b})).unwrap();
    assert_eq!(held(&s, b), vec![v[0]], "an expanded stack shows each photo: only the selected one");

    s.execute("stack.toggle", &json!({"ids": [v[0]], "collapsed": true})).unwrap();
    let c = album(&mut s, "Named");
    s.execute("album.addPhotos", &json!({"id": c, "ids": [v[0]]})).unwrap();
    assert_eq!(held(&s, c), vec![v[0]], "ids are taken as named");
}

#[test]
fn every_album_gesture_takes_a_collapsed_stack_whole_even_with_its_top_filtered_out() {
    let mut s = Session::with_demo();
    let v: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
    s.execute("stack.group", &json!({"ids": [v[0], v[1], v[2]], "top": v[0]})).unwrap();
    // the top fails the filter, so the grid shows the stack as its second photo
    s.execute("photo.rate", &json!({"ids": [v[0]], "rating": 0})).unwrap();
    s.execute("photo.rate", &json!({"ids": [v[1], v[2]], "rating": 5})).unwrap();
    s.execute("library.filter", &json!({"rating": 5})).unwrap();
    let shown: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).collect();
    assert!(shown.contains(&v[1]) && !shown.contains(&v[0]), "the stack shows as a photo other than its top");
    s.execute("library.select", &json!({"ids": [v[1]]})).unwrap();
    let held = |s: &Session, a: u64| {
        let mut p: Vec<u64> = s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().photos.iter().map(|p| p.0).collect();
        p.sort_unstable();
        p
    };
    let mut all = v.clone();
    all.sort_unstable();

    let added = s.execute("album.create", &json!({"name": "Added", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": added})).unwrap();
    assert_eq!(held(&s, added), all, "Add to Album brings the hidden top and the rest");

    let created = s.execute("album.create", &json!({"name": "Created", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(held(&s, created), all, "New Album with the selection brings the whole stack");

    let r = s.execute("album.toggleTarget", &json!({})).unwrap();
    let target = r["album"].as_u64().unwrap();
    assert_eq!(held(&s, target), all, "B adds the whole stack to the target album");
    s.execute("album.toggleTarget", &json!({})).unwrap();
    assert!(held(&s, target).is_empty(), "B again takes the whole stack out, not just the photo shown");
}
