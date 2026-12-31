//! Exploring the library by folder: `library.folders` lists where the imported photos live and
//! `library.filter {libraryFolder}` shows one folder's photos (see `lightcraft_catalog::folders`);
//! `library.removeFolder` takes a folder's photos out of the library.
//!
//! * Given photos imported from two folders, an agent can list them with counts, then choose one
//!   and see exactly its photos; the filter shows as a chip that clears just that choice.
//! * A path that is not a library folder shows nothing rather than everything.
//! * Removing a folder from the library moves its photos to Recently Deleted (one undo step) and
//!   leaves every file where it is.
//! * Renaming or moving a folder on disk keeps the chosen folder chosen.
//! * Given a folder of the library, an agent gives it a colour label with `folder.label`; the
//!   folder list shows it, undo takes it back, and only folders the library holds photos in can
//!   be labelled.
//! * A labelled folder keeps its label when it is renamed or moved on disk, and so do the folders
//!   inside it; undo puts the labels back where they were.

use lightcraft_catalog::{Op, Photo, Source};
use serde_json::json;
use std::path::Path;

use crate::{LibrarySource, Selection, Session, filter_chips};

fn source_folder(s: &mut Session, path: &str) -> serde_json::Value {
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": path})).unwrap()
}

fn add(s: &mut Session, path: &str) {
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
}

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-folders-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        // the host's separator throughout, as the code under test spells joined paths
        self.0.join(rel).components().collect::<std::path::PathBuf>().to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session() -> Session {
    let mut s = Session::new();
    for path in ["/pics/trip/a.jpg", "/pics/trip/b.jpg", "/pics/home/c.jpg"] {
        add(&mut s, path);
    }
    s
}

#[test]
fn the_folders_command_lists_where_the_photos_were_imported_from() {
    let mut s = session();
    let r = s.execute("library.folders", &json!({})).unwrap();
    assert_eq!((r[0]["name"].as_str(), r[0]["volume"].as_bool(), r[0]["count"].as_u64()), (Some("/"), Some(true), Some(3)));
    let pics = &r[0]["children"][0];
    assert_eq!(pics["name"], "pics");
    let kids: Vec<(&str, u64)> =
        pics["children"].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap(), c["count"].as_u64().unwrap())).collect();
    assert_eq!(kids, [("home", 1), ("trip", 2)]);
}

#[test]
fn choosing_a_folder_shows_its_photos_and_a_chip_that_clears_it() {
    let mut s = session();
    assert_eq!(s.visible().len(), 3);
    let r = s.execute("library.filter", &json!({"libraryFolder": "/pics/trip"})).unwrap();
    assert_eq!(r["count"], 2);
    let chips = filter_chips(&s.filter, &s.catalog);
    assert_eq!(chips.len(), 1);
    assert_eq!(chips[0].label, "Folder: pics/trip", "two names, so two folders called trip are told apart");
    s.execute("library.filter", &chips[0].clear).unwrap();
    assert_eq!(s.visible().len(), 3, "clearing the chip shows everything again");
}

#[test]
fn a_path_that_is_not_a_library_folder_shows_nothing() {
    let mut s = session();
    let r = s.execute("library.filter", &json!({"libraryFolder": "/elsewhere"})).unwrap();
    assert_eq!(r["count"], 0);
}

#[test]
fn removing_a_folder_moves_its_photos_to_recently_deleted_and_undo_brings_them_back() {
    let mut s = session();
    let r = s.execute("library.removeFolder", &json!({"path": "/pics//trip/"})).unwrap();
    assert_eq!(r["removed"], 2);
    assert_eq!(s.visible().len(), 1, "only /pics/home is left");
    let tree = s.execute("library.folders", &json!({})).unwrap();
    assert_eq!(tree[0]["count"], 1);
    s.source = LibrarySource::RecentlyDeleted;
    assert_eq!(s.visible().len(), 2, "they wait in Recently Deleted");
    s.source = LibrarySource::All;
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 3, "one undo step");
}

#[test]
fn removing_a_folder_drops_its_photos_from_stacks() {
    let mut s = session();
    let trip: Vec<_> =
        s.catalog.photos().filter(|p| matches!(&p.source, Source::File { path } if path.contains("/pics/trip/"))).map(|p| p.id).collect();
    assert_eq!(trip.len(), 2);
    s.execute("library.select", &json!({"ids": [trip[0].0, trip[1].0], "active": trip[0].0})).unwrap();
    s.execute("stack.group", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(trip[0]).unwrap().photos.len(), 2);
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert!(s.catalog.stack_of(trip[0]).is_none() && s.catalog.stack_of(trip[1]).is_none());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(trip[0]).unwrap().photos.len(), 2);
}

#[test]
fn removing_a_folder_that_holds_nothing_or_a_whole_disk_is_refused() {
    let mut s = session();
    assert!(s.execute("library.removeFolder", &json!({"path": "/elsewhere"})).is_err());
    assert!(s.execute("library.removeFolder", &json!({"path": "/"})).is_err(), "choose a folder, not everything");
    assert!(s.execute("library.removeFolder", &json!({"path": " "})).is_err());
    assert!(s.execute("library.removeFolder", &json!({})).is_err());
    assert_eq!(s.visible().len(), 3, "nothing changed");
}

#[test]
fn removing_a_folder_leaves_browsed_and_already_deleted_photos_alone() {
    let mut s = session();
    for (path, local, deleted) in [("/pics/trip/browsed.jpg", true, false), ("/pics/trip/gone.jpg", false, true)] {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        (p.local, p.deleted) = (local, deleted);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let r = s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert_eq!(r["removed"], 2, "only the two library photos of the folder");
    let state: Vec<(bool, bool)> = s.catalog.photos().filter(|p| p.local || p.deleted).map(|p| (p.local, p.deleted)).collect();
    assert!(state.contains(&(true, false)) && state.contains(&(false, true)), "browsed stays browsed, the old deletion stays: {state:?}");
}

#[test]
fn removing_the_folder_that_is_chosen_clears_the_choice_but_a_parent_stays() {
    let mut s = session();
    s.execute("library.filter", &json!({"libraryFolder": "/pics/trip"})).unwrap();
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert_eq!(s.filter.library_folder, None, "no empty grid under a chip for a folder that is gone");
    let mut s = session();
    s.execute("library.filter", &json!({"libraryFolder": "/pics"})).unwrap();
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert_eq!(s.filter.library_folder.as_deref(), Some("/pics"));
}

#[test]
fn a_path_that_names_no_folder_removes_nothing() {
    let mut s = session();
    for path in [".", "./", "a/..", "../..", "x/../.."] {
        assert!(s.execute("library.removeFolder", &json!({"path": path})).is_err(), "{path:?}");
    }
    assert_eq!(s.visible().len(), 3);
}

#[test]
fn a_whole_disk_goes_only_when_asked_for_by_name_and_never_the_startup_disk() {
    let mut s = Session::new();
    for p in ["/Volumes/nas/a/1.jpg", "/Volumes/nas/2.jpg", "/Users/me/3.jpg", r"C:\x\4.jpg", r"\\srv\share\5.jpg"] {
        add(&mut s, p);
    }
    for path in ["/Volumes/nas", "C:", "C:\\", r"\\?\C:\", "C:\\..", r"\\srv\share"] {
        assert!(s.execute("library.removeFolder", &json!({"path": path})).is_err(), "{path:?} is a whole disk");
    }
    for path in ["/", "//"] {
        assert!(s.execute("library.removeFolder", &json!({"path": path, "disk": true})).is_err(), "{path:?}: never the startup disk");
    }
    assert_eq!(s.visible().len(), 5, "nothing changed");
    let r = s.execute("library.removeFolder", &json!({"path": "/Volumes/nas", "disk": true})).unwrap();
    assert_eq!(r["removed"], 2, "everything on the nas, nothing elsewhere");
    assert_eq!(s.visible().len(), 3);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 5);
}

#[test]
fn a_folder_that_spans_several_disks_is_removed_only_when_asked_for_by_name() {
    let mut s = Session::new();
    for p in ["/Volumes/nas/a/1.jpg", "/Volumes/tokyo/2.jpg", "/Volumes/3.jpg"] {
        add(&mut s, p);
    }
    assert!(s.execute("library.removeFolder", &json!({"path": "/Volumes"})).is_err(), "it would take two disks' photos at once");
    assert_eq!(s.visible().len(), 3);
    let r = s.execute("library.removeFolder", &json!({"path": "/Volumes", "disk": true})).unwrap();
    assert_eq!(r["removed"], 3);
}

#[test]
fn the_folder_filter_takes_only_a_text_path() {
    let mut s = session();
    assert!(s.execute("library.filter", &json!({"libraryFolder": 5})).is_err());
    assert_eq!(s.filter.library_folder, None, "refused, nothing changed");
    s.execute("library.filter", &json!({"libraryFolder": "   "})).unwrap();
    assert_eq!(s.visible().len(), 3, "a blank path is no choice");
    s.execute("library.filter", &json!({"libraryFolder": "."})).unwrap();
    assert_eq!(s.visible().len(), 0, "a path that names no folder shows nothing, not everything");
}

/// Folders are compared by identity: a path read back may be spelled with the platform's separator.
fn same_folder(actual: Option<&str>, expected: &str, why: &str) {
    let key = lightcraft_catalog::query::folder_key;
    assert_eq!(actual.map(key), Some(key(expected)), "{why}: {actual:?} vs {expected}");
}

#[test]
fn a_renamed_folder_stays_the_chosen_one_and_undo_follows_it_back() {
    let dir = Scratch::new("rename");
    std::fs::create_dir_all(dir.0.join("trip/day1")).unwrap();
    let (trip, renamed) = (dir.path("trip"), dir.path("holiday"));
    let mut s = Session::new();
    add(&mut s, &format!("{trip}/a.jpg"));
    add(&mut s, &format!("{trip}/day1/b.jpg"));
    s.execute("library.filter", &json!({"libraryFolder": trip})).unwrap();
    assert_eq!(s.visible().len(), 2);
    s.execute("folder.rename", &json!({"path": trip, "name": "holiday"})).unwrap();
    same_folder(s.filter.library_folder.as_deref(), &renamed, "the choice follows the folder");
    assert_eq!(s.visible().len(), 2, "and still shows its photos");
    s.execute("edit.undo", &json!({})).unwrap();
    same_folder(s.filter.library_folder.as_deref(), &trip, "the choice is the same folder");
    assert_eq!(s.visible().len(), 2);
}

#[test]
fn a_moved_folder_keeps_a_chosen_subfolder_chosen() {
    let dir = Scratch::new("move");
    std::fs::create_dir_all(dir.0.join("trip/day1")).unwrap();
    std::fs::create_dir_all(dir.0.join("archive")).unwrap();
    let (day1, moved) = (dir.path("trip/day1"), dir.path("archive/trip/day1"));
    let mut s = Session::new();
    add(&mut s, &format!("{day1}/b.jpg"));
    s.execute("library.filter", &json!({"libraryFolder": day1})).unwrap();
    s.execute("folder.move", &json!({"path": dir.path("trip"), "into": dir.path("archive")})).unwrap();
    same_folder(s.filter.library_folder.as_deref(), &moved, "the subfolder follows its parent");
    assert_eq!(s.visible().len(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    same_folder(s.filter.library_folder.as_deref(), &day1, "the choice is the same folder");
}

#[test]
fn following_a_folder_reads_both_spellings_the_same_way() {
    // the choice was typed with a `..` in it; the folder that moved was not
    let mut s = Session::new();
    s.filter.library_folder = Some("/a/x/../b/sub".into());
    crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
    same_folder(s.filter.library_folder.as_deref(), "/a/c/sub", "a subfolder stays a subfolder, never widens to its parent");
    s.filter.library_folder = Some("/elsewhere/b".into());
    crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
    assert_eq!(s.filter.library_folder.as_deref(), Some("/elsewhere/b"), "other folders are left alone");
}

#[test]
fn a_folder_criterion_of_the_filter_follows_the_folder_when_it_moves() {
    // the standalone `folder` criterion, not the library folder: the photos moved with it must keep matching
    let mut s = Session::new();
    s.filter.folder = Some("/a/b/sub".into());
    crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
    same_folder(s.filter.folder.as_deref(), "/a/c/sub", "the folder criterion follows its folder");
    s.filter.folder = Some("/a/b".into());
    crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
    same_folder(s.filter.folder.as_deref(), "/a/c", "the moved folder itself is followed too");
    // other folders are left alone, a sibling sharing only a name prefix among them
    for other in ["/elsewhere/b", "/a/bc/sub"] {
        let mut s = Session::new();
        s.filter.folder = Some(other.into());
        s.filter.library_folder = Some("/elsewhere/lib".into());
        crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
        assert_eq!(s.filter.folder.as_deref(), Some(other), "{other} is left alone");
        assert_eq!(s.filter.library_folder.as_deref(), Some("/elsewhere/lib"), "a library folder outside the move is left alone");
    }
}

#[test]
fn following_a_folder_keeps_the_case_of_the_subfolder_names() {
    // Windows compares folders in lower case; the name the user sees must not change with it
    let mut s = Session::new();
    s.filter.library_folder = Some("/A/Trip/Day1".into());
    crate::cmd::browse::follow_folder(&mut s, "/A/Trip", "/B");
    assert_eq!(s.filter.library_folder.as_deref(), Some(std::path::Path::new("/B").join("Day1").to_str().unwrap()));
}

#[test]
fn choosing_a_folder_replaces_the_source_the_way_an_album_does() {
    let mut s = session();
    s.execute("library.source", &json!({"kind": "picks"})).unwrap();
    assert_eq!(s.visible().len(), 0, "no picks");
    let r = source_folder(&mut s, "/pics/trip");
    assert_eq!(r["count"], 2, "the folder's photos, whatever was shown before");
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::LibraryFolder, Some("/pics/trip")));
    assert!(filter_chips(&s.filter, &s.catalog).is_empty(), "a source is not a filter chip");
    let state = s.execute("library.state", &json!({})).unwrap();
    assert_eq!((state["sourceLabel"].as_str(), state["libraryFolder"].as_str()), (Some("pics/trip"), Some("/pics/trip")), "agents see which folder");
    // the filter bar narrows it further, as it does an album
    s.execute("library.filter", &json!({"rating": 1})).unwrap();
    assert_eq!(s.visible().len(), 0);
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 2);
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(s.visible().len(), 3, "back to everything");
}

#[test]
fn the_folder_source_takes_a_library_folder_path_only() {
    let mut s = session();
    for params in [
        json!({"kind": "libraryFolder"}),
        json!({"kind": "libraryFolder", "path": 5}),
        json!({"kind": "libraryFolder", "path": "  "}),
        json!({"kind": "libraryFolder", "path": "."}),
    ] {
        assert!(s.execute("library.source", &params).is_err(), "{params}");
    }
    assert_eq!(s.source, LibrarySource::All, "refused, nothing changed");
    assert!(s.execute("library.source", &json!({"kind": "libraryFolder", "path": "/elsewhere"})).is_err(), "no photo was imported from it");
    assert_eq!(s.source, LibrarySource::All);
}

#[test]
fn removing_the_folder_being_shown_returns_to_all_photos() {
    let mut s = session();
    source_folder(&mut s, "/pics/trip");
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::All, None));
    assert_eq!(s.visible().len(), 1);
    // removing another folder leaves the source alone
    let mut s = session();
    source_folder(&mut s, "/pics/home");
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    assert_eq!(s.source, LibrarySource::LibraryFolder);
    assert_eq!(s.visible().len(), 1);
}

#[test]
fn a_renamed_folder_stays_the_one_shown_and_undo_follows_it_back() {
    let dir = Scratch::new("source-rename");
    std::fs::create_dir_all(dir.0.join("trip/day1")).unwrap();
    let (trip, day1, renamed) = (dir.path("trip"), dir.path("trip/day1"), dir.path("holiday"));
    let mut s = Session::new();
    add(&mut s, &format!("{trip}/a.jpg"));
    add(&mut s, &format!("{day1}/b.jpg"));
    source_folder(&mut s, &day1);
    s.execute("folder.rename", &json!({"path": trip, "name": "holiday"})).unwrap();
    same_folder(s.library_folder.as_deref(), &format!("{renamed}/day1"), "the subfolder follows its parent");
    assert_eq!(s.visible().len(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    same_folder(s.library_folder.as_deref(), &day1, "the choice is the same folder");
    assert_eq!(s.visible().len(), 1);
}

#[test]
fn the_shown_folder_follows_reading_both_spellings_the_same_way() {
    let mut s = Session::new();
    s.library_folder = Some("/a/x/../b/sub".into());
    crate::cmd::browse::follow_folder(&mut s, "/a/b", "/a/c");
    same_folder(s.library_folder.as_deref(), "/a/c/sub", "the shown folder reads both spellings alike");
}

#[test]
fn switching_from_one_folder_to_another_changes_what_is_shown() {
    let mut s = session();
    assert_eq!(source_folder(&mut s, "/pics/trip")["count"], 2);
    assert_eq!(s.source_total(), Some(2));
    assert_eq!(source_folder(&mut s, "/pics/home")["count"], 1, "same source, another folder");
    assert_eq!(s.visible().len(), 1);
    assert_eq!(s.source_total(), Some(1));
}

#[test]
fn a_smart_album_made_from_a_folder_view_keeps_the_folder() {
    let mut s = session();
    source_folder(&mut s, "/pics/trip");
    assert_eq!(s.visible().len(), 2);
    let r = s.execute("album.createSmart", &json!({"name": "Trip"})).unwrap();
    assert_eq!(r["count"], 2, "the album matches the folder's photos, not the whole library: {r}");
}

#[test]
fn a_folder_source_and_a_folder_filter_never_disagree() {
    let mut s = session();
    s.execute("library.filter", &json!({"libraryFolder": "/pics/home"})).unwrap();
    source_folder(&mut s, "/pics/trip");
    assert_eq!(s.filter.library_folder, None, "choosing a folder drops a folder filter left over");
    assert!(s.execute("library.filter", &json!({"libraryFolder": "/pics/home"})).is_err(), "one folder at a time");
    assert_eq!(s.visible().len(), 2);
    s.execute("library.filter", &json!({"libraryFolder": null, "rating": 0})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert!(s.execute("library.filter", &json!({"libraryFolder": "/pics/home"})).is_ok(), "fine while no folder is the source");
}

#[test]
fn a_folder_source_with_no_folder_falls_back_to_all_photos() {
    let mut s = session();
    s.source = LibrarySource::LibraryFolder;
    s.library_folder = None;
    assert_eq!(s.visible().len(), 3, "everything, not an empty grid under no name");
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::All, None));
    assert_eq!(s.source_total(), Some(3));
}

#[test]
fn only_a_folder_that_shows_exactly_its_own_photos_can_be_the_source() {
    let mut s = Session::new();
    for p in ["/Volumes/nas/a/1.jpg", "/Users/me/2.jpg", "/Volumes/3.jpg"] {
        add(&mut s, p);
    }
    for path in ["/", "//", "/elsewhere", "/Volumes"] {
        assert!(s.execute("library.source", &json!({"kind": "libraryFolder", "path": path})).is_err(), "{path:?}");
    }
    assert_eq!(s.source, LibrarySource::All, "refused, nothing changed");
    assert_eq!(source_folder(&mut s, "/Volumes/nas")["count"], 1, "a disk is a fine source");
    assert_eq!(source_folder(&mut s, "/Users/me")["count"], 1);
}

#[test]
fn removing_a_folder_above_a_disk_needs_asking_by_name_even_with_one_disk() {
    let mut s = Session::new();
    for p in ["/Volumes/nas/a/1.jpg", "/Users/me/2.jpg"] {
        add(&mut s, p);
    }
    assert!(s.execute("library.removeFolder", &json!({"path": "/Volumes"})).is_err(), "it would take the whole nas");
    assert_eq!(s.visible().len(), 2);
    assert_eq!(s.execute("library.removeFolder", &json!({"path": "/Volumes/nas/a"})).unwrap()["removed"], 1, "a folder on the disk is just a folder");
    assert_eq!(s.visible().len(), 1);
}

#[test]
fn a_folder_name_with_spaces_at_its_edge_is_never_mistaken_for_its_neighbour() {
    let mut s = Session::new();
    for p in ["/p/shoot /a.jpg", "/p/shoot/b.jpg", "/p/other/c.jpg"] {
        add(&mut s, p);
    }
    assert_eq!(source_folder(&mut s, "/p/shoot ")["count"], 1);
    let shown: Vec<String> = s.visible().to_vec().iter().filter_map(|id| s.catalog.photo(*id)).map(|p| p.file_name.clone()).collect();
    assert_eq!(s.library_folder.as_deref(), Some("/p/shoot "), "kept as the tree gave it");
    assert_eq!(shown.len(), 1);
    let before: Vec<_> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id).collect();
    assert!(before.is_empty());
    let r = s.execute("library.removeFolder", &json!({"path": "/p/shoot "})).unwrap();
    assert_eq!(r["removed"], 1);
    let gone: Vec<String> = s
        .catalog
        .photos()
        .filter(|p| p.deleted)
        .map(|p| match &p.source {
            Source::File { path } => path.clone(),
            Source::Demo { .. } => String::new(),
        })
        .collect();
    assert_eq!(gone, ["/p/shoot /a.jpg"], "the folder named, not its neighbour");
}

#[test]
fn editing_a_smart_album_made_from_a_folder_view_keeps_the_folder() {
    let mut s = session();
    source_folder(&mut s, "/pics/trip");
    let r = s.execute("album.createSmart", &json!({"name": "Trip"})).unwrap();
    let id = r["id"].as_u64().unwrap();
    // the rules dialog saves what it shows (no folder field) with `replace`
    let r = s.execute("album.setRules", &json!({"id": id, "replace": true, "rules": {"ruleSet": {"rules": []}}})).unwrap();
    assert_eq!(r["count"], 2, "the folder is not something the dialog can show, so it is kept: {r}");
    let r = s.execute("album.setRules", &json!({"id": id, "replace": true, "rules": {"libraryFolder": null}})).unwrap();
    assert_eq!(r["count"], 3, "and can be dropped on purpose");
}

#[test]
fn a_shown_folder_that_loses_its_last_photo_gives_way_to_all_photos() {
    let mut s = session();
    source_folder(&mut s, "/pics/home");
    s.execute("photo.delete", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 2, "back to everything that is left");
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::All, None));
    // a folder whose photos are only hidden by the filter bar stays
    let mut s = session();
    source_folder(&mut s, "/pics/trip");
    s.execute("library.filter", &json!({"rating": 5})).unwrap();
    assert_eq!(s.visible().len(), 0);
    assert_eq!(s.source, LibrarySource::LibraryFolder, "the filters hide them, the folder is still there");
}

#[test]
fn the_state_names_a_folder_only_while_it_is_shown() {
    let mut s = session();
    source_folder(&mut s, "/pics/trip");
    assert_eq!(s.execute("library.state", &json!({})).unwrap()["libraryFolder"], "/pics/trip");
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert!(s.execute("library.state", &json!({})).unwrap()["libraryFolder"].is_null(), "not a stale leftover");
}

#[test]
fn a_blank_folder_filter_is_no_filter() {
    let mut s = session();
    s.execute("library.filter", &json!({"libraryFolder": "  "})).unwrap();
    assert_eq!(s.filter, lightcraft_catalog::Filter::default(), "no hidden 'filters active' state");
}

/// The label `library.folders` reports for the row at `path`.
fn listed_label(s: &mut Session, path: &str) -> Option<String> {
    fn find(rows: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
        rows.as_array()?.iter().find_map(|r| {
            if r["path"].as_str().map(lightcraft_catalog::query::folder_key).as_deref() == Some(key) {
                Some(r.clone())
            } else {
                find(&r["children"], key)
            }
        })
    }
    let rows = s.execute("library.folders", &json!({})).unwrap();
    let row = find(&rows, &lightcraft_catalog::query::folder_key(path)).unwrap_or_else(|| panic!("no row for {path}: {rows}"));
    row["label"].as_str().map(str::to_string)
}

#[test]
fn a_labelled_folder_shows_its_label_in_the_folder_list_until_undone() {
    let mut s = session();
    s.execute("folder.label", &json!({"path": "/pics/trip", "label": "green"})).unwrap();
    assert_eq!(listed_label(&mut s, "/pics/trip").as_deref(), Some("green"));
    assert_eq!(listed_label(&mut s, "/pics/home"), None, "its neighbour has none");
    s.execute("folder.label", &json!({"path": "/pics/trip", "label": "none"})).unwrap();
    assert_eq!(listed_label(&mut s, "/pics/trip"), None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, "/pics/trip").as_deref(), Some("green"), "undo puts the label back");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, "/pics/trip"), None);
}

#[test]
fn only_a_folder_of_the_library_takes_a_known_label() {
    let mut s = session();
    let before = s.catalog.to_snapshot();
    for (p, why) in [
        (json!({"path": "/pics/trip", "label": "mauve"}), "unknown label"),
        (json!({"path": "/pics/trip"}), "missing label"),
        (json!({"label": "red"}), "missing path"),
        (json!({"path": "  ", "label": "red"}), "blank path"),
        (json!({"path": "/elsewhere", "label": "red"}), "no photo was imported from it"),
        (json!({"path": "pics/trip", "label": "red"}), "a relative path"),
    ] {
        assert!(s.execute("folder.label", &p).is_err(), "{why}");
    }
    assert_eq!(s.catalog.to_snapshot(), before, "nothing changed");
}

#[test]
fn labels_follow_a_renamed_folder_and_undo_puts_them_back() {
    let dir = Scratch::new("label-rename");
    std::fs::create_dir_all(dir.0.join("trip/day1")).unwrap();
    let (trip, day1) = (dir.path("trip"), dir.path("trip/day1"));
    let mut s = Session::new();
    add(&mut s, &format!("{trip}/a.jpg"));
    add(&mut s, &format!("{day1}/b.jpg"));
    s.execute("folder.label", &json!({"path": trip, "label": "red"})).unwrap();
    s.execute("folder.label", &json!({"path": day1, "label": "blue"})).unwrap();
    s.execute("folder.rename", &json!({"path": trip, "name": "holiday"})).unwrap();
    assert_eq!(listed_label(&mut s, &dir.path("holiday")).as_deref(), Some("red"));
    assert_eq!(listed_label(&mut s, &dir.path("holiday/day1")).as_deref(), Some("blue"), "the folder inside goes along");
    assert_eq!(s.catalog.folder_record(&trip), None, "nothing stays behind");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, &trip).as_deref(), Some("red"));
    assert_eq!(listed_label(&mut s, &day1).as_deref(), Some("blue"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, &dir.path("holiday")).as_deref(), Some("red"), "redo carries them again");
}

#[test]
fn labels_follow_a_moved_folder() {
    let dir = Scratch::new("label-move");
    std::fs::create_dir_all(dir.0.join("trip")).unwrap();
    std::fs::create_dir_all(dir.0.join("archive")).unwrap();
    let trip = dir.path("trip");
    let mut s = Session::new();
    add(&mut s, &format!("{trip}/a.jpg"));
    s.execute("folder.label", &json!({"path": trip, "label": "yellow"})).unwrap();
    s.execute("folder.move", &json!({"path": trip, "into": dir.path("archive")})).unwrap();
    assert_eq!(listed_label(&mut s, &dir.path("archive/trip")).as_deref(), Some("yellow"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, &trip).as_deref(), Some("yellow"), "undo moves it back with the folder");
    assert_eq!(s.catalog.folder_record(&dir.path("archive/trip")), None);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(listed_label(&mut s, &dir.path("archive/trip")).as_deref(), Some("yellow"));
}

#[test]
fn a_label_comes_off_a_folder_whose_photos_are_gone() {
    let mut s = session();
    s.execute("folder.label", &json!({"path": "/pics/trip", "label": "red"})).unwrap();
    s.execute("library.removeFolder", &json!({"path": "/pics/trip"})).unwrap();
    s.execute("folder.label", &json!({"path": "/pics/trip", "label": "none"})).unwrap();
    assert_eq!(s.catalog.folder_record("/pics/trip"), None);
    assert!(s.execute("folder.label", &json!({"path": "/pics/trip", "label": "red"})).is_err(), "but a new one needs photos");
}

// ---- folder.create and photo.moveToFolder (issue #765)

/// A library photo of the real file `path` (written with `body`); returns its id.
fn add_file(s: &mut Session, path: &str, body: &str) -> lightcraft_catalog::PhotoId {
    std::fs::write(path, body).unwrap();
    let id = s.catalog.alloc_photo_id();
    let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn file_of(s: &Session, id: lightcraft_catalog::PhotoId) -> String {
    match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => path.clone(),
        _ => panic!("not a file"),
    }
}

#[test]
fn a_folder_is_created_on_disk_and_undo_removes_it() {
    let dir = Scratch::new("create");
    let mut s = Session::new();
    let r = s.execute("folder.create", &json!({"parent": dir.path(""), "name": "picks"})).unwrap();
    assert_eq!(r["path"], dir.path("picks"));
    assert!(dir.0.join("picks").is_dir());
    assert!(s.execute("folder.create", &json!({"parent": dir.path(""), "name": "picks"})).unwrap_err().to_string().contains("already exists"));
    assert!(s.execute("folder.create", &json!({"parent": dir.path(""), "name": "../x"})).is_err(), "one name, no slashes");
    assert!(s.execute("folder.create", &json!({"parent": dir.path("nope"), "name": "x"})).unwrap_err().to_string().contains("not a folder"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!dir.0.join("picks").exists(), "undo removes it");
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(dir.0.join("picks").is_dir(), "redo makes it again");
    std::fs::write(dir.0.join("picks/note.txt"), "x").unwrap();
    assert!(s.execute("edit.undo", &json!({})).is_err(), "a folder with something in it is never removed");
    assert!(dir.0.join("picks/note.txt").is_file());
}

#[test]
fn a_row_above_a_made_folder_stays_choosable_when_the_photos_beside_it_leave() {
    let dir = Scratch::new("made-above");
    std::fs::create_dir_all(dir.0.join("p/a")).unwrap();
    let mut s = Session::new();
    add_file(&mut s, &dir.path("p/a/x.jpg"), "X");
    s.execute("folder.create", &json!({"parent": dir.path("p"), "name": "new"})).unwrap();
    s.execute("library.removeFolder", &json!({"path": dir.path("p/a")})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("p")).iter().map(|r| r.0).collect::<Vec<_>>(), vec![0], "the row above the made folder is still listed");
    let r = s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("p")}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(s.visible().len(), 0);
    assert_eq!(s.source, LibrarySource::LibraryFolder, "the folder shown is still in the list, so the view stays");
}

/// A folder made inside a relative `parent` (as an agent or the CLI may give it) is made and
/// listed under its absolute path, like the folders of an absolute one.
#[test]
fn a_folder_made_inside_a_relative_parent_is_listed_under_its_absolute_path() {
    /// Removes the folder the test makes in the working folder, however the test ends.
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let name = format!("lc-folders-relative-{}", std::process::id());
    let made = std::path::absolute(".").unwrap().join(&name);
    let _cleanup = Cleanup(made.clone());
    let mut s = Session::new();
    let r = s.execute("folder.create", &json!({"parent": ".", "name": name})).unwrap();
    assert_eq!(std::path::Path::new(r["path"].as_str().unwrap()), made);
    assert!(made.is_dir());
    let rows = rows_for(&mut s, &made.to_string_lossy());
    assert_eq!(rows.len(), 1, "the made folder is listed: {rows:?}");
}

/// `..` after a symlink is the folder above where the link points: the folder is made there, and
/// that is the one the library lists.
#[cfg(unix)]
#[test]
fn a_folder_made_past_a_symlink_and_dot_dot_is_listed_where_it_is_on_disk() {
    let dir = Scratch::new("made-link");
    let base = std::fs::canonicalize(&dir.0).unwrap();
    std::fs::create_dir_all(base.join("real/child")).unwrap();
    std::fs::create_dir_all(base.join("lex")).unwrap();
    std::os::unix::fs::symlink(base.join("real/child"), base.join("lex/link")).unwrap();
    let mut s = Session::new();
    let parent = base.join("lex/link/..");
    let r = s.execute("folder.create", &json!({"parent": parent.to_string_lossy(), "name": "new"})).unwrap();
    let made = base.join("real/new");
    assert_eq!(Path::new(r["path"].as_str().unwrap()), made);
    assert!(made.is_dir());
    assert_eq!(rows_for(&mut s, &made.to_string_lossy()).len(), 1);
    assert!(rows_for(&mut s, &base.join("lex/new").to_string_lossy()).is_empty());
}

#[test]
fn a_made_folder_can_be_given_a_color_label_before_it_holds_a_photo() {
    let dir = Scratch::new("made-label");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("folder.label", &json!({"path": dir.path("b"), "label": "green"})).unwrap();
    assert_eq!(listed_label(&mut s, &dir.path("b")).as_deref(), Some("green"));
    s.execute("folder.label", &json!({"path": dir.path("nope"), "label": "green"})).unwrap_err();
}

#[test]
fn removing_a_made_folder_from_the_library_takes_its_row_away_and_undo_brings_it_back() {
    let dir = Scratch::new("made-remove");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "c"})).unwrap();
    add_file(&mut s, &dir.path("c/x.jpg"), "X");
    let r = s.execute("library.removeFolder", &json!({"path": dir.path("b")})).unwrap();
    assert_eq!(r["removed"], 0);
    assert!(rows_for(&mut s, &dir.path("b")).is_empty(), "no photos, so no row once it is removed");
    assert!(dir.0.join("b").is_dir(), "no file is touched");
    s.execute("library.removeFolder", &json!({"path": dir.path("c")})).unwrap();
    assert!(rows_for(&mut s, &dir.path("c")).is_empty(), "a made folder with photos goes with them");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("c")).iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 1)], "one step brings back photos and row");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("b")).len(), 1);
    assert!(s.execute("library.removeFolder", &json!({"path": dir.path("nope")})).is_err(), "a folder the library never listed is still refused");
}

#[test]
fn removing_an_empty_made_folder_leaves_the_selection_alone() {
    let dir = Scratch::new("made-remove-selection");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "c"})).unwrap();
    let first = add_file(&mut s, &dir.path("c/x.jpg"), "X");
    let second = add_file(&mut s, &dir.path("c/y.jpg"), "Y");
    let (a, b) = (s.visible_cloned()[0], s.visible_cloned()[1]);
    assert!([a, b].contains(&first) && [a, b].contains(&second));
    s.selection = Selection::single(b);
    s.execute("library.removeFolder", &json!({"path": dir.path("b")})).unwrap();
    assert_eq!(s.selection, Selection::single(b), "no photo went and the view is the same: the selection stays");
    // a folder that was shown and has been left again (the grid shows everything) is not the view either
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "e"})).unwrap();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("e")})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.selection = Selection::single(b);
    s.execute("library.removeFolder", &json!({"path": dir.path("e")})).unwrap();
    assert_eq!(s.selection, Selection::single(b), "the grid did not change, so the selection stays");
    // a folder shown only because a made folder is inside it: removing that one empties the grid's name, so it shows everything
    std::fs::create_dir_all(dir.0.join("p")).unwrap();
    s.execute("folder.create", &json!({"parent": dir.path("p"), "name": "q"})).unwrap();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("p")})).unwrap();
    s.execute("library.removeFolder", &json!({"path": dir.path("p/q")})).unwrap();
    assert_eq!(s.source, LibrarySource::All, "the folder shown is no longer listed");
    let first_visible = s.visible_cloned()[0];
    assert_eq!(s.selection, Selection::single(first_visible), "everything is shown now: its first photo is selected");
    // a view that showed the removed folder is replaced, so the selection follows it
    s.selection = Selection::single(b);
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("c")})).unwrap();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "d"})).unwrap();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("d")})).unwrap();
    s.execute("library.removeFolder", &json!({"path": dir.path("d")})).unwrap();
    let first_visible = s.visible_cloned()[0];
    assert_eq!(s.selection, Selection::single(first_visible), "the shown folder is gone: back to everything, first photo selected");
}

#[test]
fn a_made_folder_can_be_chosen_empty_and_undoing_its_creation_leaves_the_choice() {
    let dir = Scratch::new("made-source");
    let mut s = Session::new();
    add(&mut s, &dir.path("elsewhere.jpg"));
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    let r = s.execute("library.source", &json!({"kind": "libraryFolder", "path": dir.path("b")}));
    assert_eq!(r.as_ref().map(|r| r["count"].clone()).ok(), Some(json!(0)), "{r:?}");
    assert_eq!(s.visible().len(), 0);
    assert_eq!(s.source, LibrarySource::LibraryFolder, "an empty grid under the folder's own name, not everything");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 1);
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::All, None), "the folder is gone");
}

#[test]
fn undoing_the_creation_of_a_browsed_folder_leaves_it_and_redo_shows_nothing_new() {
    let dir = Scratch::new("made-browsed");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("library.browse", &json!({"path": dir.path("b")})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((s.source, s.browse.as_ref(), s.filter.folder.as_deref()), (LibrarySource::All, None, None));
    // another folder browsed since: making the first one again moves nothing
    s.execute("library.browse", &json!({"path": dir.path("")})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let filter = s.filter.clone();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.filter, filter);
}

/// A folder made under another letter case of the library's own path is recorded under the library's spelling, so
/// its row follows a rename. On a case-sensitive volume the flipped path is not a folder, so nothing is made there.
#[test]
fn a_folder_made_with_different_letter_case_in_the_library_path_follows_a_rename() {
    let dir = Scratch::new("made-case");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    std::fs::create_dir_all(lib.join("Originals")).unwrap();
    let flipped = dir.0.join("LIB").join("Originals");
    if !flipped.is_dir() {
        return;
    }
    let r = s.execute("folder.create", &json!({"parent": flipped.to_string_lossy(), "name": "new"})).unwrap();
    let made = lib.join("Originals").join("new");
    assert_eq!(Path::new(r["path"].as_str().unwrap()), made);
    s.execute("folder.rename", &json!({"path": made.to_string_lossy(), "name": "Beach"})).unwrap();
    assert_eq!(rows_for(&mut s, &lib.join("Originals").join("Beach").to_string_lossy()).len(), 1);
    assert!(rows_for(&mut s, &made.to_string_lossy()).is_empty());
}

/// Every row of `library.folders` for `path` (a folder spelled any way), at any depth, as
/// `(count, own, parent path)`.
fn rows_for(s: &mut Session, path: &str) -> Vec<(u64, u64, Option<String>)> {
    fn walk(rows: &serde_json::Value, parent: Option<&str>, key: &str, out: &mut Vec<(u64, u64, Option<String>)>) {
        for r in rows.as_array().into_iter().flatten() {
            let p = r["path"].as_str().unwrap_or_default();
            if lightcraft_catalog::query::folder_key(p) == key {
                out.push((r["count"].as_u64().unwrap(), r["own"].as_u64().unwrap(), parent.map(str::to_string)));
            }
            walk(&r["children"], Some(p), key, out);
        }
    }
    let rows = s.execute("library.folders", &json!({})).unwrap();
    let mut out = Vec::new();
    walk(&rows, None, &lightcraft_catalog::query::folder_key(path), &mut out);
    out
}

fn parent_key(row: &(u64, u64, Option<String>)) -> Option<String> {
    row.2.as_deref().map(lightcraft_catalog::query::folder_key)
}

#[test]
fn a_folder_made_here_has_a_row_with_no_photos_at_once_and_undo_and_redo_take_it_and_bring_it_back() {
    let dir = Scratch::new("made-row");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("b")).iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(0, 0)], "one row, no photos");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(rows_for(&mut s, &dir.path("b")).is_empty(), "undo takes the row with the folder");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("b")).len(), 1, "redo brings it back");
    assert!(s.catalog.folder_record(&dir.path("b")).is_some(), "the library records the folder it made");
}

#[test]
fn a_made_folder_stays_one_row_when_it_gains_photos() {
    let dir = Scratch::new("made-gains");
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    add_file(&mut s, &dir.path("b/x.jpg"), "X");
    let rows = rows_for(&mut s, &dir.path("b"));
    assert_eq!(rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 1)]);
}

#[test]
fn a_folder_made_inside_a_folder_with_no_photos_of_its_own_nests_there() {
    let dir = Scratch::new("made-nested");
    std::fs::create_dir_all(dir.0.join("a/sub")).unwrap();
    let mut s = Session::new();
    add_file(&mut s, &dir.path("a/sub/p.jpg"), "P");
    s.execute("folder.create", &json!({"parent": dir.path("a"), "name": "new"})).unwrap();
    let made = rows_for(&mut s, &dir.path("a/new"));
    assert_eq!(made.len(), 1);
    assert_eq!((made[0].0, parent_key(&made[0])), (0, Some(lightcraft_catalog::query::folder_key(&dir.path("a")))));
    let a = rows_for(&mut s, &dir.path("a"));
    assert_eq!(a.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 0)], "the parent counts what is inside it, once");
}

#[test]
fn photos_moved_into_a_made_folder_leave_one_row_each_with_the_right_counts() {
    let dir = Scratch::new("made-move");
    std::fs::create_dir_all(dir.0.join("a")).unwrap();
    let mut s = Session::new();
    let ids: Vec<_> = ["1", "2", "3"].iter().map(|n| add_file(&mut s, &dir.path(&format!("a/{n}.jpg")), n)).collect();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("photo.moveToFolder", &json!({"ids": [ids[0].0, ids[1].0], "folder": dir.path("b")})).unwrap();
    let counts = |s: &mut Session, p: &str| rows_for(s, &dir.path(p)).iter().map(|r| (r.0, r.1)).collect::<Vec<_>>();
    assert_eq!(counts(&mut s, "b"), vec![(2, 2)]);
    assert_eq!(counts(&mut s, "a"), vec![(1, 1)]);
    s.execute("photo.moveToFolder", &json!({"ids": [ids[2].0], "folder": dir.path("b")})).unwrap();
    assert_eq!(counts(&mut s, "b"), vec![(3, 3)]);
    assert!(rows_for(&mut s, &dir.path("a")).is_empty(), "an emptied folder the library never made is a row only while it holds photos, as before");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(counts(&mut s, "b"), vec![(2, 2)]);
    assert_eq!(counts(&mut s, "a"), vec![(1, 1)]);
}

#[test]
fn a_made_folder_stays_a_row_when_its_photos_move_away() {
    let dir = Scratch::new("made-empties");
    std::fs::create_dir_all(dir.0.join("a")).unwrap();
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    let id = add_file(&mut s, &dir.path("b/x.jpg"), "X");
    s.execute("photo.moveToFolder", &json!({"ids": [id.0], "folder": dir.path("a")})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("b")).iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(0, 0)]);
}

#[test]
fn a_folder_moved_into_a_made_folder_lands_under_it_and_the_made_folder_stays_one_row() {
    let dir = Scratch::new("made-folder-in");
    std::fs::create_dir_all(dir.0.join("c")).unwrap();
    let mut s = Session::new();
    add_file(&mut s, &dir.path("c/x.jpg"), "X");
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("folder.move", &json!({"path": dir.path("c"), "into": dir.path("b")})).unwrap();
    let b = rows_for(&mut s, &dir.path("b"));
    assert_eq!(b.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 0)]);
    let c = rows_for(&mut s, &dir.path("b/c"));
    assert_eq!(c.len(), 1);
    assert_eq!(parent_key(&c[0]), Some(lightcraft_catalog::query::folder_key(&dir.path("b"))));
    assert!(rows_for(&mut s, &dir.path("c")).is_empty());
}

#[test]
fn a_made_folder_that_is_renamed_or_moved_keeps_its_row_under_the_new_name() {
    let dir = Scratch::new("made-rename");
    std::fs::create_dir_all(dir.0.join("into")).unwrap();
    let mut s = Session::new();
    s.execute("folder.create", &json!({"parent": dir.path(""), "name": "b"})).unwrap();
    s.execute("folder.move", &json!({"path": dir.path("b"), "into": dir.path("into")})).unwrap();
    assert!(rows_for(&mut s, &dir.path("b")).is_empty());
    assert_eq!(rows_for(&mut s, &dir.path("into/b")).len(), 1, "the record went with the folder");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rows_for(&mut s, &dir.path("b")).len(), 1);
    assert!(rows_for(&mut s, &dir.path("into/b")).is_empty());
}

#[test]
fn photos_move_to_another_folder_with_their_sidecars_and_back_on_undo() {
    let dir = Scratch::new("move-photos");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    std::fs::write(dir.path("in/a.xmp"), "<x/>").unwrap();
    let b = add_file(&mut s, &dir.path("in/b.jpg"), "B");
    // a virtual copy shares its master's file and goes along
    let vc = s.catalog.alloc_photo_id();
    let p = Photo::new(vc, Source::File { path: dir.path("in/a.jpg") }, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 2);
    assert_eq!(std::fs::read_to_string(dir.path("out/a.jpg")).unwrap(), "A");
    assert!(dir.0.join("out/a.xmp").is_file(), "the sidecar goes along");
    assert!(!dir.0.join("in/a.jpg").exists() && !dir.0.join("in/a.xmp").exists());
    assert_eq!(file_of(&s, a), dir.path("out/a.jpg"));
    assert_eq!(file_of(&s, b), dir.path("out/b.jpg"));
    assert_eq!(file_of(&s, vc), dir.path("out/a.jpg"), "the virtual copy follows");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
    assert_eq!(file_of(&s, vc), dir.path("in/a.jpg"));
    assert!(dir.0.join("in/a.jpg").is_file() && dir.0.join("in/a.xmp").is_file() && dir.0.join("in/b.jpg").is_file());
    assert!(!dir.0.join("out/a.jpg").exists());
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(dir.0.join("out/b.jpg").is_file());
    assert_eq!(file_of(&s, b), dir.path("out/b.jpg"));
}

#[test]
fn a_name_taken_in_the_destination_refuses_the_move_and_overwrites_nothing() {
    let dir = Scratch::new("move-clash");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let b = add_file(&mut s, &dir.path("in/b.jpg"), "B");
    std::fs::write(dir.path("out/b.jpg"), "OTHER").unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("b.jpg already in") && e.contains("nothing was moved"), "{e}");
    assert_eq!(std::fs::read_to_string(dir.path("out/b.jpg")).unwrap(), "OTHER");
    assert!(dir.0.join("in/a.jpg").is_file() && !dir.0.join("out/a.jpg").exists(), "all or nothing");
    assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
}

/// #4415: a library-wide move that clashes on thousands of names says so in a few words. Each
/// name is listed once, the first five of them with a count of the rest, and a name two of the
/// photos would both take is told apart from one already in the folder.
#[test]
fn a_move_that_clashes_on_many_names_lists_a_few_once() {
    let dir = Scratch::new("move-many-clashes");
    let mut s = Session::new();
    let mut ids = Vec::new();
    // Eight names already in the destination, and one name in three source folders.
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    for i in 0..8 {
        ids.push(add_file(&mut s, &dir.path(&format!("in/taken{i}.jpg")), "A").0);
        std::fs::write(dir.path(&format!("out/taken{i}.jpg")), "OTHER").unwrap();
    }
    for f in ["x", "y", "z"] {
        std::fs::create_dir_all(dir.0.join(f)).unwrap();
        ids.push(add_file(&mut s, &dir.path(&format!("{f}/same.jpg")), "S").0);
    }
    let free = add_file(&mut s, &dir.path("in/free.jpg"), "F");
    ids.push(free.0);
    let e = s.execute("photo.moveToFolder", &json!({"ids": ids, "folder": dir.path("out")})).unwrap_err().to_string();
    // Five names in the whole message (after CodeRabbit's review), the four others counted.
    assert!(e.contains("taken0.jpg, taken1.jpg, taken2.jpg, taken3.jpg, taken4.jpg already in"), "{e}");
    assert!(e.contains("; 4 more names clash: nothing was moved"), "{e}");
    assert!(!e.contains("taken5.jpg") && !e.contains("same.jpg"), "{e}");
    assert_eq!(file_of(&s, free), dir.path("in/free.jpg"), "all or nothing");
    // Only photos that share a name: no "already in".
    let e = s.execute("photo.moveToFolder", &json!({"ids": &ids[8..11], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("same.jpg would be moved there by more than one photo: nothing was moved"), "{e}");
    assert!(!e.contains("already in"), "{e}");
    // One name in two cases, once already in the folder and twice among the photos: listed once.
    for (f, name) in [("p", "A.jpg"), ("q", "a.jpg"), ("r", "a.jpg")] {
        std::fs::create_dir_all(dir.0.join(f)).unwrap();
        let id = add_file(&mut s, &dir.path(&format!("{f}/{name}")), f);
        ids.push(id.0);
    }
    std::fs::write(dir.path("out/A.jpg"), "OTHER").unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": &ids[ids.len() - 3..], "folder": dir.path("out")})).unwrap_err().to_string();
    assert_eq!(e.to_lowercase().matches("a.jpg").count(), 1, "{e}");
    assert!(e.contains("A.jpg already in") && !e.contains("more than one photo"), "{e}");
}

#[test]
fn moving_to_a_missing_folder_or_a_missing_original_is_refused() {
    let dir = Scratch::new("move-missing");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": dir.path("nope")})).unwrap_err().to_string();
    assert!(e.contains("not a folder"), "{e}");
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    std::fs::remove_file(dir.path("in/a.jpg")).unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("missing or offline"), "{e}");
    assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
}

#[cfg(unix)]
#[test]
fn a_destination_without_write_permission_reports_an_error_and_keeps_everything() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("move-perm");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("ro")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    std::fs::set_permissions(dir.0.join("ro"), std::fs::Permissions::from_mode(0o555)).unwrap();
    // running as root ignores permissions: nothing to check there
    let root = std::fs::write(dir.0.join("ro/probe"), "x").is_ok();
    if !root {
        assert!(s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": dir.path("ro")})).is_err());
        assert!(dir.0.join("in/a.jpg").is_file());
        assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
        assert!(s.execute("folder.create", &json!({"parent": dir.path("ro"), "name": "x"})).is_err());
    }
    std::fs::set_permissions(dir.0.join("ro"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_date_folder_inside_the_library_can_be_renamed_but_the_librarys_own_folders_cannot() {
    let dir = Scratch::new("in-library");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo.to_string_lossy());
    let paths = |s: &Session| -> Vec<String> {
        s.catalog
            .photos()
            .filter_map(|p| match &p.source {
                Source::File { path } => Some(path.clone()),
                _ => None,
            })
            .collect()
    };
    let day = day.to_string_lossy().to_string();
    let r = s.execute("folder.rename", &json!({"path": day, "name": "Beach"})).unwrap();
    assert_eq!(r["relinked"], 1, "the photo inside is relinked");
    assert!(lib.join("Originals/Beach").is_dir(), "the imported date folder is renamed");
    assert!(!Path::new(&day).exists());
    let moved = lib.join("Originals").join("Beach").join("a.jpg");
    assert_eq!(paths(&s), [moved.to_string_lossy().to_string()], "the catalog follows the photo");
    assert!(moved.is_file());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(Path::new(&day).is_dir(), "undo names it back");
    assert_eq!(paths(&s), [photo.to_string_lossy().to_string()], "and points the photo back, in one step");
    assert!(photo.is_file());
    for own in ["Originals", "thumbs"] {
        std::fs::create_dir_all(lib.join(own)).unwrap();
        let path = lib.join(own).to_string_lossy().to_string();
        assert!(s.execute("folder.rename", &json!({"path": path, "name": "x"})).is_err(), "{own} stays put");
    }
    assert!(s.execute("folder.rename", &json!({"path": lib.to_string_lossy(), "name": "x"})).is_err(), "and so does the library");
    let alias = lib.join("Originals").join("..").join("Originals").to_string_lossy().to_string();
    assert!(s.execute("folder.rename", &json!({"path": alias, "name": "x"})).is_err(), "even named through '..'");
    assert!(lib.join("Originals").is_dir());
}

/// A date folder inside the library named through a link to the library would move on disk while its photos,
/// stored under the library's own path, kept pointing at the old folder: it is refused and nothing moves.
#[cfg(unix)]
#[test]
fn a_folder_inside_the_library_named_through_a_link_is_refused_and_its_photos_keep_their_paths() {
    let dir = Scratch::new("in-library-link");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg").to_string_lossy().to_string();
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo);
    std::os::unix::fs::symlink(&lib, dir.0.join("lib-link")).unwrap();
    let linked = dir.0.join("lib-link").join("Originals").join("2026-10-16").to_string_lossy().to_string();
    assert!(s.execute("folder.rename", &json!({"path": linked, "name": "Beach"})).is_err(), "a linked spelling is refused");
    assert!(day.is_dir() && !lib.join("Originals/Beach").exists(), "nothing moved on disk");
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert!(paths.iter().all(|p| Path::new(p).exists()), "every photo still points at a file: {paths:?}");
}

/// A date folder inside the library named with only letter case changed is the library's own spelling:
/// it can be renamed and its photos are relinked under the library's path. On a case-sensitive volume
/// the flipped path is not a folder, so the command is not reached; the spelling check itself is
/// covered by `a_path_that_differs_only_in_letter_case_is_the_librarys_spelling`.
#[test]
fn a_date_folder_named_with_different_letter_case_can_be_renamed() {
    let dir = Scratch::new("in-library-case");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo.to_string_lossy());
    let flipped = dir.0.join("LIB").join("Originals").join("2026-10-16");
    if !flipped.is_dir() {
        // case-sensitive volume: this path is not the library folder, so the #3016 refusal does not arise
        assert!(!Path::new(&flipped).starts_with(&lib) || flipped == day);
        return;
    }
    let r = s.execute("folder.rename", &json!({"path": flipped.to_string_lossy(), "name": "Beach"})).unwrap();
    assert_eq!(r["relinked"], 1, "the photo inside is relinked");
    let moved = lib.join("Originals").join("Beach").join("a.jpg");
    assert!(moved.is_file(), "renamed on disk under the library's own spelling");
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(paths, [moved.to_string_lossy().to_string()], "the catalog uses the library's spelling, not the flipped case");
    assert_eq!(r["path"], moved.parent().unwrap().to_string_lossy().as_ref(), "the returned path also uses the library's spelling");
}

/// A link whose name is only a case change of the library folder is still a link: refused, nothing moves.
#[cfg(unix)]
#[test]
fn a_folder_named_through_a_link_that_differs_only_in_letter_case_is_still_refused() {
    let dir = Scratch::new("in-library-case-link");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg").to_string_lossy().to_string();
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo);
    // on a case-insensitive volume this name is the library folder itself, so there is no separate link to refuse
    if dir.0.join("LIB").exists() {
        return;
    }
    std::os::unix::fs::symlink(&lib, dir.0.join("LIB")).unwrap();
    let linked = dir.0.join("LIB").join("Originals").join("2026-10-16").to_string_lossy().to_string();
    assert!(s.execute("folder.rename", &json!({"path": linked, "name": "Beach"})).is_err(), "a case-variant link is still refused");
    assert!(day.is_dir() && !lib.join("Originals/Beach").exists(), "nothing moved on disk");
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert!(paths.iter().all(|p| Path::new(p).exists()), "every photo still points at a file: {paths:?}");
}

/// On a case-sensitive volume, a destination named like the library with only letter case changed
/// can be a different folder: a move into it must not be rewritten into the open library.
#[test]
fn a_destination_whose_name_differs_only_in_letter_case_is_left_alone_when_it_is_another_folder() {
    let dir = Scratch::new("dest-other-case");
    let lib = dir.0.join("lib");
    let other = dir.0.join("LIB");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    if other.exists() {
        // the volume treats lib and LIB as one folder: the distinct-directory case does not arise
        return;
    }
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(dir.0.join("work/Trip")).unwrap();
    let photo = dir.0.join("work/Trip/a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo.to_string_lossy());
    s.execute("folder.move", &json!({"path": dir.path("work/Trip"), "into": other.to_string_lossy()})).unwrap();
    assert!(other.join("Trip").is_dir(), "the folder moved into the destination as given");
    assert!(!lib.join("Trip").exists(), "it was not rewritten into the open library");
}

/// Imports keep the path as given, so a photo may be stored under a flipped library prefix. Renaming
/// the date folder still relinks it, and a browsed path that used that prefix follows too.
#[test]
fn a_photo_stored_under_a_differently_cased_library_path_is_relinked() {
    let dir = Scratch::new("catalog-case");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    let flipped_photo = dir.0.join("LIB").join("Originals").join("2026-10-16").join("a.jpg");
    add(&mut s, &flipped_photo.to_string_lossy());
    s.browse = Some(crate::Browse { path: dir.0.join("LIB").join("Originals").join("2026-10-16").to_string_lossy().to_string(), subfolders: false });
    let r = s.execute("folder.rename", &json!({"path": day.to_string_lossy(), "name": "Beach"})).unwrap();
    assert_eq!(r["relinked"], 1, "the photo stored under the flipped spelling is relinked");
    let moved = lib.join("Originals").join("Beach").join("a.jpg");
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(paths, [moved.to_string_lossy().to_string()], "the catalog path uses the library's spelling");
    assert!(moved.is_file());
    assert_eq!(
        s.browse.as_ref().expect("browse follows").path,
        moved.parent().unwrap().to_string_lossy().as_ref(),
        "the browsed folder follows the resolved path"
    );
}

/// A distinct folder whose name only differs in letter case, with a link below it into the library,
/// must not be rewritten as the library's own path. Otherwise renaming it would move the real folder.
#[cfg(unix)]
#[test]
fn a_folder_reached_through_a_link_below_a_case_distinct_prefix_is_still_refused() {
    let dir = Scratch::new("link-below-case-prefix");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let day = lib.join("Originals").join("2026-10-16");
    std::fs::create_dir_all(&day).unwrap();
    let photo = day.join("a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo.to_string_lossy());
    let other = dir.0.join("LIB");
    if other.exists() {
        // the volume treats lib and LIB as one folder: the distinct-directory case does not arise
        return;
    }
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink(lib.join("Originals"), other.join("Originals")).unwrap();
    let linked = other.join("Originals").join("2026-10-16").to_string_lossy().to_string();
    let err = s.execute("folder.rename", &json!({"path": linked, "name": "Beach"})).unwrap_err().to_string();
    assert!(err.contains("give the folder's path inside the library"), "{err}");
    assert!(day.is_dir() && !lib.join("Originals").join("Beach").exists(), "the library folder was not renamed");
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(paths, [photo.to_string_lossy().to_string()], "the catalog path is unchanged");
}

/// On a case-sensitive volume, `trip` and `Trip` are different folders. Renaming one outside the
/// library must not relink a photo in the other, or follow a browse of it.
#[test]
fn a_folder_that_differs_only_in_letter_case_is_left_alone_when_it_is_outside_the_library() {
    let dir = Scratch::new("outside-case");
    let lib = dir.0.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let trip = dir.0.join("work/trip");
    let trip_cap = dir.0.join("work/Trip");
    std::fs::create_dir_all(&trip).unwrap();
    if trip_cap.exists() {
        // the volume treats trip and Trip as one folder: the distinct-directory case does not arise
        return;
    }
    std::fs::create_dir_all(&trip_cap).unwrap();
    let photo = trip.join("a.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    add(&mut s, &photo.to_string_lossy());
    let other = trip_cap.join("b.jpg");
    std::fs::write(&other, b"jpeg").unwrap();
    add(&mut s, &other.to_string_lossy());
    s.browse = Some(crate::Browse { path: trip.to_string_lossy().to_string(), subfolders: false });
    s.execute("folder.rename", &json!({"path": trip_cap.to_string_lossy(), "name": "Beach"})).unwrap();
    let mut paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    paths.sort();
    let moved = dir.0.join("work").join("Beach").join("b.jpg");
    let mut expected = vec![photo.to_string_lossy().to_string(), moved.to_string_lossy().to_string()];
    expected.sort();
    assert_eq!(paths, expected, "the photo in trip stays; only the renamed folder is relinked");
    assert!(photo.is_file());
    assert!(moved.is_file());
    assert_eq!(
        s.browse.as_ref().expect("browse stays on trip").path,
        trip.to_string_lossy().as_ref(),
        "browsing trip is unchanged when a distinct Trip folder is renamed"
    );
}

#[cfg(unix)]
#[test]
fn the_library_folder_is_protected_however_its_path_is_spelled() {
    let dir = Scratch::new("library-link");
    let lib = dir.0.join("library");
    let mut s = Session::new();
    s.open_library(&lib, true).unwrap();
    // a link to the library's folder names the same folder on disk
    std::os::unix::fs::symlink(&lib, dir.0.join("alias")).unwrap();
    std::fs::create_dir_all(dir.0.join("elsewhere")).unwrap();
    let err = s.execute("folder.move", &json!({"path": dir.path("alias"), "into": dir.path("elsewhere")})).unwrap_err().to_string();
    assert!(err.contains("library's own folders"), "{err}");
    assert!(lib.is_dir() && !dir.0.join("elsewhere/alias").exists());
}

// ---- photo.moveRejects and photo.returnRejects (issue #7304)

fn reject(s: &mut Session, id: lightcraft_catalog::PhotoId) {
    s.catalog.apply(Op::SetFlag { id, flag: lightcraft_catalog::Flag::Reject }).unwrap();
}

#[test]
fn rejects_move_beside_their_shoot_with_their_sidecars_and_back() {
    let dir = Scratch::new("rejects");
    for shoot in ["a", "b"] {
        std::fs::create_dir_all(dir.0.join(shoot)).unwrap();
    }
    let mut s = Session::new();
    let (x, y) = (add_file(&mut s, &dir.path("a/x.jpg"), "X"), add_file(&mut s, &dir.path("b/y.jpg"), "Y"));
    let kept = add_file(&mut s, &dir.path("a/kept.jpg"), "K");
    std::fs::write(dir.0.join("a/x.xmp"), "<x/>").unwrap();
    for id in [x, y] {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"]), (&json!(2), &json!([])));
    assert_eq!((file_of(&s, x), file_of(&s, y)), (dir.path("a/Rejects/x.jpg"), dir.path("b/Rejects/y.jpg")));
    assert_eq!(file_of(&s, kept), dir.path("a/kept.jpg"));
    assert!(dir.0.join("a/Rejects/x.jpg").is_file() && dir.0.join("a/Rejects/x.xmp").is_file() && !dir.0.join("a/x.jpg").exists());
    // they are aside already: no folder inside the folder
    assert_eq!(s.execute("photo.moveRejects", &json!({})).unwrap()["moved"], 0);

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.0.join("a/x.jpg").is_file() && dir.0.join("b/y.jpg").is_file() && dir.0.join("a/x.xmp").is_file());
    s.execute("edit.redo", &json!({})).unwrap();

    // back, whatever the flag is by then
    s.catalog.apply(Op::SetFlag { id: x, flag: lightcraft_catalog::Flag::Pick }).unwrap();
    let r = s.execute("photo.returnRejects", &json!({"ids": [x.0, y.0, kept.0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"]), (&json!(2), &json!([])));
    assert_eq!((file_of(&s, x), file_of(&s, y)), (dir.path("a/x.jpg"), dir.path("b/y.jpg")));
    assert!(dir.0.join("a/x.xmp").is_file());
}

#[test]
fn a_reject_whose_sidecar_cannot_move_stays_without_keeping_the_others() {
    let dir = Scratch::new("rejects-sidecar");
    std::fs::create_dir_all(dir.0.join("a/Rejects")).unwrap();
    let mut s = Session::new();
    let ids = ["x", "y"].map(|n| add_file(&mut s, &dir.path(&format!("a/{n}.jpg")), n));
    std::fs::write(dir.0.join("a/x.xmp"), "<x/>").unwrap();
    std::fs::write(dir.0.join("a/Rejects/x.xmp"), "<another/>").unwrap();
    for id in ids {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"], r["stayed"].as_array().unwrap().len()), (&json!(1), &json!(ids[0].0), 1), "{r}");
    assert_eq!((file_of(&s, ids[0]), file_of(&s, ids[1])), (dir.path("a/x.jpg"), dir.path("a/Rejects/y.jpg")));
    assert_eq!(std::fs::read_to_string(dir.0.join("a/x.xmp")).unwrap(), "<x/>");
    assert_eq!(std::fs::read_to_string(dir.0.join("a/Rejects/x.xmp")).unwrap(), "<another/>");

    // and on the way back
    std::fs::write(dir.0.join("a/Rejects/y.xmp"), "<y/>").unwrap();
    std::fs::write(dir.0.join("a/y.xmp"), "<another/>").unwrap();
    let r = s.execute("photo.returnRejects", &json!({"ids": [ids[1].0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(0), &json!(ids[1].0)), "{r}");
    assert!(dir.0.join("a/Rejects/y.jpg").is_file());
}

/// `Rejects/Rejects/a.dng` goes to where `Rejects/a.heic` leaves in the same step, with the `a.xmp` that is in its way until
/// then, also when that one is the HEIC's and a JPEG beside it stays. When the HEIC can't leave, both stay; when its sidecar
/// is in the folder above already, the one in the way stays, so only the DNG does too.
#[test]
fn a_sidecar_that_leaves_in_the_same_step_is_in_nobodys_way() {
    for (above, jpeg_stays, moved) in [(None, false, 2), (None, true, 2), (Some("<another/>"), false, 0), (Some("<heic/>"), false, 1)] {
        let dir = Scratch::new("rejects-nested");
        std::fs::create_dir_all(dir.0.join("Rejects/Rejects")).unwrap();
        let mut s = Session::new();
        let ids = ["Rejects/a.heic", "Rejects/Rejects/a.dng"].map(|path| add_file(&mut s, &dir.path(path), path));
        if jpeg_stays {
            add_file(&mut s, &dir.path("Rejects/a.jpg"), "Rejects/a.jpg");
        }
        std::fs::write(dir.0.join("Rejects/a.xmp"), "<heic/>").unwrap();
        std::fs::write(dir.0.join("Rejects/Rejects/a.xmp"), "<dng/>").unwrap();
        if let Some(above) = above {
            std::fs::write(dir.0.join("a.xmp"), above).unwrap();
        }
        let r = s.execute("photo.returnRejects", &json!({"ids": [ids[0].0, ids[1].0]})).unwrap();
        assert_eq!((&r["moved"], r["stayed"].as_array().unwrap().len()), (&json!(moved), 2 - moved), "{above:?} {jpeg_stays}: {r}");
        let read = |path: &str| std::fs::read_to_string(dir.0.join(path)).unwrap();
        if moved == 2 {
            assert_eq!((read("a.xmp"), read("Rejects/a.xmp")), ("<heic/>".into(), "<dng/>".into()));
        } else {
            assert_eq!((read("Rejects/a.xmp"), read("Rejects/Rejects/a.xmp")), ("<heic/>".into(), "<dng/>".into()));
            assert_eq!(dir.0.join("a.heic").is_file(), moved == 1);
        }
    }
}

/// A photo and its virtual copy, both rejected, share a file that is gone: both are named.
#[test]
fn every_photo_of_a_file_that_stays_is_named() {
    let dir = Scratch::new("rejects-copies");
    std::fs::create_dir_all(dir.0.join("a")).unwrap();
    let mut s = Session::new();
    let id = add_file(&mut s, &dir.path("a/x.jpg"), "X");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.virtualCopy", &json!({})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        reject(&mut s, *id);
    }
    std::fs::remove_file(dir.0.join("a/x.jpg")).unwrap();
    let r = s.execute("photo.moveRejects", &json!({"ids": ids.iter().chain(&ids).map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    let stayed: Vec<_> = r["stayed"].as_array().unwrap().iter().map(|v| v["id"].as_u64().unwrap()).collect();
    assert_eq!(stayed, ids.iter().map(|id| id.0).collect::<Vec<_>>(), "{r}");
}

#[test]
fn a_reject_that_cannot_move_stays_and_is_named() {
    let dir = Scratch::new("rejects-stay");
    std::fs::create_dir_all(dir.0.join("a/Rejects")).unwrap();
    let mut s = Session::new();
    let ids: Vec<_> = ["free", "taken", "gone", "copied"].iter().map(|n| add_file(&mut s, &dir.path(&format!("a/{n}.jpg")), n)).collect();
    std::fs::write(dir.0.join("a/Rejects/taken.jpg"), "another picture").unwrap();
    std::fs::remove_file(dir.0.join("a/gone.jpg")).unwrap();
    s.execute("library.select", &json!({"ids": [ids[3].0]})).unwrap();
    s.execute("photo.virtualCopy", &json!({})).unwrap();
    for id in &ids {
        reject(&mut s, *id);
    }
    let r = s.execute("photo.moveRejects", &json!({"ids": ids.iter().map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    assert_eq!(r["moved"], 1);
    let stayed: Vec<_> = r["stayed"].as_array().unwrap().iter().map(|v| v["id"].as_u64().unwrap()).collect();
    assert_eq!(stayed, [ids[1].0, ids[2].0, ids[3].0]);
    assert_eq!(std::fs::read(dir.0.join("a/Rejects/taken.jpg")).unwrap(), b"another picture");
    assert!(dir.0.join("a/taken.jpg").is_file() && dir.0.join("a/copied.jpg").is_file());

    // and on the way back
    std::fs::write(dir.0.join("a/free.jpg"), "a new one").unwrap();
    let r = s.execute("photo.returnRejects", &json!({"ids": [ids[0].0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(0), &json!(ids[0].0)));
    assert_eq!(std::fs::read(dir.0.join("a/free.jpg")).unwrap(), b"a new one");
}

/// One photo named by `id` never stands for all the rejects shown, also when the id is none (issue #1506).
#[test]
fn a_single_named_reject_moves_alone() {
    let dir = Scratch::new("rejects-id");
    let mut s = Session::new();
    let ids = ["x", "y"].map(|n| add_file(&mut s, &dir.path(&format!("{n}.jpg")), n));
    for id in ids {
        reject(&mut s, id);
    }
    assert!(s.execute("photo.moveRejects", &json!({"id": "bad"})).is_err());
    assert!(ids.iter().zip(["x.jpg", "y.jpg"]).all(|(id, name)| file_of(&s, *id) == dir.path(name)));
    assert_eq!(s.execute("photo.moveRejects", &json!({"id": ids[0].0})).unwrap()["moved"], 1);
    assert_eq!((file_of(&s, ids[0]), file_of(&s, ids[1])), (dir.path("Rejects/x.jpg"), dir.path("y.jpg")));
    assert!(dir.0.join("y.jpg").is_file());
}

/// A sidecar in `Rejects` that no photo has: the reject it would pass for stays, and undoing the move of another leaves it.
#[test]
fn a_reject_does_not_take_on_a_sidecar_that_is_there() {
    let dir = Scratch::new("rejects-stray");
    std::fs::create_dir_all(dir.0.join("Rejects")).unwrap();
    let mut s = Session::new();
    let ids = ["x", "y"].map(|n| add_file(&mut s, &dir.path(&format!("{n}.jpg")), n));
    std::fs::write(dir.0.join("Rejects/x.jpg.xmp"), "<stray/>").unwrap();
    for id in ids {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(1), &json!(ids[0].0)), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.0.join("x.jpg").is_file() && dir.0.join("y.jpg").is_file());
    assert_eq!(std::fs::read_to_string(dir.0.join("Rejects/x.jpg.xmp")).unwrap(), "<stray/>");
}

/// The place of a photo whose file is missing is not free, in either direction: the file that came there would be both.
#[test]
fn the_place_of_an_offline_photo_is_not_taken() {
    let dir = Scratch::new("rejects-offline");
    std::fs::create_dir_all(dir.0.join("Rejects")).unwrap();
    let mut s = Session::new();
    for (command, from, offline) in [("photo.moveRejects", "a.jpg", "Rejects/a.jpg"), ("photo.returnRejects", "Rejects/b.jpg", "b.jpg")] {
        let gone = add_file(&mut s, &dir.path(offline), offline);
        std::fs::remove_file(dir.0.join(offline)).unwrap();
        let id = add_file(&mut s, &dir.path(from), from);
        reject(&mut s, id);
        let r = s.execute(command, &json!({"id": id.0})).unwrap();
        assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(0), &json!(id.0)), "{command}: {r}");
        assert!(dir.0.join(from).is_file() && !dir.0.join(offline).exists(), "{command}");
        assert_eq!((file_of(&s, id), file_of(&s, gone)), (dir.path(from), dir.path(offline)));
    }
}

/// `x.Xmp` is read as the sidecar of `x.jpg`, so the photo has it wherever the file is after a move and back.
#[test]
fn a_sidecar_in_mixed_case_stays_with_its_photo() {
    let dir = Scratch::new("rejects-mixed-case");
    let mut s = Session::new();
    let id = add_file(&mut s, &dir.path("x.jpg"), "X");
    std::fs::write(dir.0.join("x.Xmp"), "<x/>").unwrap();
    reject(&mut s, id);
    for command in ["photo.moveRejects", "photo.returnRejects"] {
        let r = s.execute(command, &json!({"id": id.0})).unwrap();
        let sidecar = s.sidecar_lookup(id).find(&file_of(&s, id)).unwrap_or_else(|| panic!("{command} left the sidecar: {r}"));
        assert_eq!(std::fs::read_to_string(sidecar).unwrap(), "<x/>", "{command}: {r}");
    }
}

/// A raw's `a.xmp` is a link that must stay where it is: its JPEG, with a sidecar of its own, goes without it.
#[cfg(unix)]
#[test]
fn a_linked_sidecar_keeps_only_the_photo_it_belongs_to() {
    let dir = Scratch::new("rejects-linked-sidecar");
    std::fs::create_dir_all(dir.0.join("meta")).unwrap();
    std::fs::write(dir.0.join("meta/a.xmp"), "<raw/>").unwrap();
    std::os::unix::fs::symlink("meta/a.xmp", dir.0.join("a.xmp")).unwrap();
    std::fs::write(dir.0.join("a.jpg.xmp"), "<jpeg/>").unwrap();
    let mut s = Session::new();
    let raw = add_file(&mut s, &dir.path("a.dng"), "RAW");
    let jpeg = add_file(&mut s, &dir.path("a.jpg"), "JPEG");
    for id in [raw, jpeg] {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({"ids": [raw.0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(0), &json!(raw.0)), "{r}");
    for (command, there) in [("photo.moveRejects", "Rejects/a.jpg"), ("photo.returnRejects", "a.jpg")] {
        let r = s.execute(command, &json!({"ids": [jpeg.0]})).unwrap();
        assert_eq!(file_of(&s, jpeg), dir.path(there), "{command}: {r}");
        assert_eq!(std::fs::read_to_string(dir.0.join(format!("{there}.xmp"))).unwrap(), "<jpeg/>");
        assert_eq!(std::fs::read_to_string(dir.0.join("a.xmp")).unwrap(), "<raw/>", "{command} took the link");
    }
}

/// `Rejects` folders that are links can lead to one folder, where photos of several shoots would get mixed up: their photos
/// stay. A link further up only gives the same folder a second name, and a file known by both names moves once.
#[cfg(unix)]
#[test]
fn a_rejects_folder_that_is_a_link_takes_nothing() {
    let dir = Scratch::new("rejects-is-a-link");
    for folder in ["one", "two", "all"] {
        std::fs::create_dir_all(dir.0.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink(dir.0.join("all"), dir.0.join("one").join("Rejects")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("two"), dir.0.join("alias")).unwrap();
    let mut s = Session::new();
    let ids = ["one/a.jpg", "two/a.jpg", "alias/a.jpg"].map(|path| add_file(&mut s, &dir.path(path), "JPEG"));
    for id in ids {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({"ids": ids.map(|id| id.0)})).unwrap();
    assert_eq!(r["moved"], 1, "{r}");
    // (`alias/a.jpg` is the file of `two/a.jpg`, which moves once)
    assert_eq!((file_of(&s, ids[0]), file_of(&s, ids[1])), (dir.path("one/a.jpg"), dir.path("two/Rejects/a.jpg")), "{r}");
    assert!(dir.0.join("two/Rejects/a.jpg").is_file());
    assert!(std::fs::read_dir(dir.0.join("all")).unwrap().next().is_none(), "nothing went through the link");

    // nor back out of it
    let archived = add_file(&mut s, &dir.path("one/Rejects/b.jpg"), "JPEG");
    std::fs::write(dir.0.join("all/b.xmp"), "<x/>").unwrap();
    let r = s.execute("photo.returnRejects", &json!({"ids": [archived.0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(0), &json!(archived.0)), "{r}");
    assert!(["all/b.jpg", "all/b.xmp"].iter().all(|file| dir.0.join(file).is_file()));
}

/// Else the missing photo would be found again, as the file of the one that moved.
#[cfg(unix)]
#[test]
fn a_reject_does_not_take_the_place_a_missing_photo_has_through_a_link() {
    let dir = Scratch::new("rejects-missing-through-a-link");
    for folder in ["one/Rejects", "two", "three"] {
        std::fs::create_dir_all(dir.0.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink(dir.0.join("one").join("Rejects"), dir.0.join("two").join("Rejects")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("three"), dir.0.join("alias")).unwrap();
    let mut s = Session::new();
    let ids = ["one/a.jpg", "three/b.jpg", "one/c.jpg"].map(|path| add_file(&mut s, &dir.path(path), "JPEG"));
    for path in ["two/Rejects/a.jpg", "alias/Rejects/b.jpg"] {
        let missing = s.catalog.alloc_photo_id();
        let photo = Photo::new(missing, Source::File { path: dir.path(path) }, &path[path.len() - 5..], "JPG", 1, 1, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    for id in ids {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({"ids": ids.map(|id| id.0)})).unwrap();
    assert_eq!(ids.map(|id| file_of(&s, id)), ["one/a.jpg", "three/b.jpg", "one/Rejects/c.jpg"].map(|path| dir.path(path)), "{r}");
}

/// A link to `originals/x.jpg` would lead to `Rejects/originals/x.jpg` from there.
#[cfg(unix)]
#[test]
fn a_relative_link_stays_and_its_neighbor_moves() {
    let dir = Scratch::new("rejects-link");
    std::fs::create_dir_all(dir.0.join("originals")).unwrap();
    let mut s = Session::new();
    add_file(&mut s, &dir.path("originals/x.jpg"), "X");
    std::os::unix::fs::symlink("originals/x.jpg", dir.0.join("x.jpg")).unwrap();
    let link = s.catalog.alloc_photo_id();
    let photo = Photo::new(link, Source::File { path: dir.path("x.jpg") }, "x.jpg", "JPG", 1, 1, "2026-01-01T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let neighbor = add_file(&mut s, &dir.path("y.jpg"), "Y");
    for id in [link, neighbor] {
        reject(&mut s, id);
    }
    let r = s.execute("photo.moveRejects", &json!({"ids": [link.0, neighbor.0]})).unwrap();
    assert_eq!((&r["moved"], &r["stayed"][0]["id"]), (&json!(1), &json!(link.0)), "{r}");
    assert_eq!((file_of(&s, link), file_of(&s, neighbor)), (dir.path("x.jpg"), dir.path("Rejects/y.jpg")));
    assert!(dir.0.join("x.jpg").is_file());
}
