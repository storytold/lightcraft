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

use crate::{LibrarySource, Session, filter_chips};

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
fn a_move_counts_photos_as_the_person_sees_them_not_files() {
    let dir = Scratch::new("move-count");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let b = add_file(&mut s, &dir.path("in/b.jpg"), "B");
    // a virtual copy shares its master's file: two photos, one file
    let vc = s.catalog.alloc_photo_id();
    let p = Photo::new(vc, Source::File { path: dir.path("in/a.jpg") }, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, vc.0, b.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 3, "{r}");
    assert_eq!(file_of(&s, vc), dir.path("out/a.jpg"));
}

#[test]
fn a_master_with_its_virtual_copies_moves_its_file_once_and_a_repeated_id_counts_once() {
    let dir = Scratch::new("move-dedupe");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let copies: Vec<lightcraft_catalog::PhotoId> = (0..2)
        .map(|_| {
            let vc = s.catalog.alloc_photo_id();
            let p = Photo::new(vc, Source::File { path: dir.path("in/a.jpg") }, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            vc
        })
        .collect();
    let ids = json!([copies[0].0, a.0, copies[1].0, a.0]);
    let sorted = crate::move_check::sort(&s, &dir.0.join("out"), &s.targets(&json!({"ids": ids})).unwrap(), &Default::default(), false).unwrap();
    assert_eq!(sorted.plans.len(), 1, "one file, one plan: {sorted:?}");
    assert!(sorted.problems.is_empty(), "the copies don't clash with their master: {sorted:?}");
    let check = s.execute("photo.checkMove", &json!({"ids": ids, "folder": dir.path("out")})).unwrap();
    assert_eq!((check["photos"].clone(), check["movable"].clone()), (json!(3), json!(3)), "the repeated id once: {check}");
    let r = s.execute("photo.moveToFolder", &json!({"ids": ids, "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 3, "three photos, the repeated id once: {r}");
    assert_eq!(r["files"], 1, "one file, as the interface counts: {r}");
    for id in [a, copies[0], copies[1]] {
        assert_eq!(file_of(&s, id), dir.path("out/a.jpg"));
    }
    assert_eq!(std::fs::read_to_string(dir.path("out/a.jpg")).unwrap(), "A");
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
    assert!(e.contains("b.jpg is already in") && e.contains("Nothing was moved"), "{e}");
    assert!(!e.contains("invalid parameters") && !e.contains('`'), "plain words for the person: {e}");
    assert!(e.contains("leave these photos out of the move"), "it says what can be done: {e}");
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
    // Five names in the whole message, those already in the folder first, the others counted.
    assert!(e.contains("taken0.jpg, taken1.jpg, taken2.jpg, taken3.jpg, taken4.jpg and 3 more are already in"), "{e}");
    assert!(e.contains("1 more name would be taken by more than one photo being moved"), "{e}");
    assert!(!e.contains("taken5.jpg") && !e.contains("same.jpg"), "{e}");
    assert_eq!(file_of(&s, free), dir.path("in/free.jpg"), "all or nothing");
    // Only photos that share a name: no "already in".
    let e = s.execute("photo.moveToFolder", &json!({"ids": &ids[8..11], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("More than one photo being moved is named same.jpg"), "{e}");
    assert!(!e.contains("already in"), "{e}");
    // One name in two cases, once already in the folder and twice among the photos: listed once,
    // as already there (a case-sensitive volume sees a.jpg as a name two photos share)
    for (f, name) in [("p", "A.jpg"), ("q", "a.jpg"), ("r", "a.jpg")] {
        std::fs::create_dir_all(dir.0.join(f)).unwrap();
        let id = add_file(&mut s, &dir.path(&format!("{f}/{name}")), f);
        ids.push(id.0);
    }
    std::fs::write(dir.path("out/A.jpg"), "OTHER").unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": &ids[ids.len() - 3..], "folder": dir.path("out")})).unwrap_err().to_string();
    assert_eq!(e.to_lowercase().matches("a.jpg").count(), 1, "{e}");
    assert!(e.contains("A.jpg is already in") && !e.contains("More than one photo"), "{e}");
}

#[test]
fn moving_to_a_missing_folder_or_a_missing_original_is_refused() {
    let dir = Scratch::new("move-missing");
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": dir.path("nope")})).unwrap_err().to_string();
    assert!(e.contains("not a folder") && !e.contains("invalid parameters") && !e.contains('`'), "{e}");
    assert!(e.contains("“nope”") && !e.contains(&dir.path("nope")), "the folder is named, not shown as a path: {e}");
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    std::fs::remove_file(dir.path("in/a.jpg")).unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("a.jpg is missing or offline"), "{e}");
    assert!(e.contains("use File → Find Missing Photos…") && !e.contains('▸'), "the menu path uses → (no UI font has ▸, which draws as a box): {e}");
    assert!(!e.contains("invalid parameters") && !e.contains('`'), "plain words for the person: {e}");
    assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
}

/// in/{a,b,c}.jpg, out/b.jpg already taken; ids a, b, c.
fn clash_setup(name: &str) -> (Scratch, Session, [lightcraft_catalog::PhotoId; 3]) {
    let dir = Scratch::new(name);
    std::fs::create_dir_all(dir.0.join("in")).unwrap();
    std::fs::create_dir_all(dir.0.join("out")).unwrap();
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("in/a.jpg"), "A");
    let b = add_file(&mut s, &dir.path("in/b.jpg"), "B");
    let c = add_file(&mut s, &dir.path("in/c.jpg"), "C");
    std::fs::write(dir.path("out/b.jpg"), "OTHER").unwrap();
    (dir, s, [a, b, c])
}

#[test]
fn the_photos_told_to_skip_stay_and_the_rest_move_in_one_undo_step() {
    let (dir, mut s, [a, b, c]) = clash_setup("move-skip");
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0, c.0], "skip": [b.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 2);
    assert_eq!(r["skipped"], json!([{"id": b.0, "name": "b.jpg", "kind": "clash"}]));
    assert_eq!(file_of(&s, a), dir.path("out/a.jpg"));
    assert_eq!(file_of(&s, c), dir.path("out/c.jpg"));
    assert_eq!(file_of(&s, b), dir.path("in/b.jpg"), "the skipped photo stays");
    assert_eq!(std::fs::read_to_string(dir.path("out/b.jpg")).unwrap(), "OTHER");
    assert!(dir.0.join("in/b.jpg").is_file());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.0.join("in/a.jpg").is_file() && dir.0.join("in/c.jpg").is_file() && !dir.0.join("out/a.jpg").exists());
}

#[test]
fn a_problem_that_was_not_skipped_still_refuses_the_whole_move() {
    let (dir, mut s, [a, b, c]) = clash_setup("move-skip-other");
    std::fs::remove_file(dir.path("in/c.jpg")).unwrap();
    // b is skipped; c went missing since the check, and nobody said to skip it
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0, c.0], "skip": [b.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("c.jpg is missing or offline") && !e.contains("b.jpg"), "{e}");
    assert!(dir.0.join("in/a.jpg").is_file() && !dir.0.join("out/a.jpg").exists(), "all or nothing for the rest");
}

#[test]
fn a_missing_file_is_skipped_like_a_clash_and_skipping_everything_moves_nothing() {
    let (dir, mut s, [a, b, c]) = clash_setup("move-skip-missing");
    std::fs::remove_file(dir.path("in/c.jpg")).unwrap();
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0, c.0], "skip": [c.0, b.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1);
    let kinds: Vec<_> = r["skipped"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap(), x["kind"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("b.jpg", "clash"), ("c.jpg", "missing")]);
    // nothing left to move: no undo step, no activity row
    let (undo, journal) = (s.undo.len(), s.journal.len());
    let r = s.execute("photo.moveToFolder", &json!({"ids": [b.0, c.0], "skip": [c.0, b.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 0);
    assert_eq!(r["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(s.undo.len(), undo, "no undo step for a move of nothing");
    assert!(s.activity.list().is_empty());
    assert_eq!(file_of(&s, a), dir.path("out/a.jpg"));
    assert_eq!(s.journal.len(), journal + 1, "the move is journaled, as a command that changed something");
    assert!(s.execute("photo.moveToFolder", &json!({"ids": [a.0], "skip": "a", "folder": dir.path("out")})).is_err(), "skip is a list of ids");
}

#[test]
fn skipping_one_of_two_photos_with_the_same_name_lets_the_other_go() {
    let dir = Scratch::new("move-skip-batch-clash");
    for d in ["x", "y", "out"] {
        std::fs::create_dir_all(dir.0.join(d)).unwrap();
    }
    let mut s = Session::new();
    let first = add_file(&mut s, &dir.path("x/a.jpg"), "X");
    let second = add_file(&mut s, &dir.path("y/a.jpg"), "Y");
    let ids = json!([first.0, second.0]);
    let e = s.execute("photo.moveToFolder", &json!({"ids": ids, "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("More than one photo being moved is named a.jpg") && !e.contains("already in"), "{e}");
    let r = s.execute("photo.moveToFolder", &json!({"ids": ids, "skip": [first.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1, "a skipped photo doesn't keep its name taken");
    assert_eq!(r["skipped"], json!([{"id": first.0, "name": "a.jpg", "kind": "clash"}]), "a clash whichever of the two is skipped");
    assert_eq!(std::fs::read_to_string(dir.path("out/a.jpg")).unwrap(), "Y");
    assert_eq!(file_of(&s, first), dir.path("x/a.jpg"));
}

#[test]
fn a_local_photo_refuses_the_move_unless_it_is_skipped() {
    let (dir, mut s, [a, b, _]) = clash_setup("move-skip-local");
    std::fs::write(dir.path("in/l.jpg"), "L").unwrap();
    let local = s.catalog.alloc_photo_id();
    let mut p = Photo::new(local, Source::File { path: dir.path("in/l.jpg") }, "l.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mv = |s: &mut Session, skip: Vec<u64>| {
        s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0, local.0], "skip": skip, "folder": dir.path("out")}))
    };
    let e = mv(&mut s, vec![b.0]).unwrap_err().to_string();
    assert!(e.contains("l.jpg is not in the library"), "{e}");
    // left out like any other photo that was told to be skipped
    let r = mv(&mut s, vec![b.0, local.0]).unwrap();
    assert_eq!(r["moved"], 1);
    let kinds: Vec<_> =
        r["skipped"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap().to_string(), x["kind"].as_str().unwrap().to_string())).collect();
    assert_eq!(kinds, [("b.jpg".to_string(), "clash".to_string()), ("l.jpg".to_string(), "asked".to_string())]);
    assert!(dir.0.join("in/l.jpg").is_file() && dir.0.join("out/a.jpg").is_file());
}

#[test]
fn skipping_a_local_photo_leaves_out_a_library_photo_of_the_same_file_and_a_photo_without_a_file_can_be_skipped() {
    let (dir, mut s, [a, _, _]) = clash_setup("move-skip-shared");
    let lib = add_file(&mut s, &dir.path("in/l.jpg"), "L");
    let local = s.catalog.alloc_photo_id();
    let mut p = Photo::new(local, Source::File { path: dir.path("in/l.jpg") }, "l.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // the check says up front what skipping the Local photo will do to the library photo of the same file
    let c = s.execute("photo.checkMove", &json!({"ids": [lib.0, local.0], "folder": dir.path("out")})).unwrap();
    let listed: Vec<_> = c["problems"].as_array().unwrap().iter().map(|x| (x["id"].as_u64().unwrap(), x["kind"].as_str().unwrap())).collect();
    assert_eq!((c["movable"].as_u64(), listed), (Some(0), vec![(lib.0, "unmovable"), (local.0, "unmovable")]), "{c}");
    let r = s.execute("photo.moveToFolder", &json!({"ids": [lib.0, local.0], "skip": [local.0], "folder": dir.path("out")})).unwrap();
    // the file is one: leaving the Local photo out leaves the library photo of it out too, so it can't move unreported
    assert_eq!(r["moved"], 0);
    assert_eq!(r["skipped"].as_array().unwrap().len(), 2);
    assert!(dir.0.join("in/l.jpg").is_file() && !dir.0.join("out/l.jpg").exists());
    assert_eq!(file_of(&s, lib), dir.path("in/l.jpg"));
    // a photo with no file (a demo scene) can't move: it refuses the move unless it is skipped
    let demo = s.catalog.alloc_photo_id();
    let p = Photo::new(demo, Source::Demo { scene: 0 }, "d.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": [a.0, demo.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("d.jpg has no file on disk"), "{e}");
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, demo.0], "skip": [demo.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1);
    assert_eq!(r["skipped"], json!([{"id": demo.0, "name": "d.jpg", "kind": "asked"}]));
}

#[test]
fn a_photo_skipped_for_sharing_a_name_with_another_of_the_move_is_reported_as_a_clash() {
    let dir = Scratch::new("move-skip-twin");
    for d in ["x", "y", "out"] {
        std::fs::create_dir_all(dir.0.join(d)).unwrap();
    }
    let mut s = Session::new();
    let first = add_file(&mut s, &dir.path("x/a.jpg"), "X");
    let second = add_file(&mut s, &dir.path("y/a.jpg"), "Y");
    let r = s.execute("photo.moveToFolder", &json!({"ids": [first.0, second.0], "skip": [second.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1);
    assert_eq!(r["skipped"], json!([{"id": second.0, "name": "a.jpg", "kind": "clash"}]));
    assert_eq!(std::fs::read_to_string(dir.path("out/a.jpg")).unwrap(), "X");
}

#[test]
fn the_refusal_names_a_file_once_even_when_a_virtual_copy_shares_it() {
    let (dir, mut s, [_, _, c]) = clash_setup("move-refusal-names");
    let vc = s.catalog.alloc_photo_id();
    let p = Photo::new(vc, Source::File { path: dir.path("in/c.jpg") }, "c.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    std::fs::remove_file(dir.path("in/c.jpg")).unwrap();
    let e = s.execute("photo.moveToFolder", &json!({"ids": [c.0, vc.0], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("c.jpg is missing or offline") && !e.contains("c.jpg, c.jpg") && !e.contains("are missing"), "{e}");
}

#[test]
fn checking_a_move_lists_a_local_photo_and_one_without_a_file_so_they_can_be_skipped() {
    let (dir, mut s, [a, _, _]) = clash_setup("move-check-unmovable");
    std::fs::write(dir.path("in/l.jpg"), "L").unwrap();
    let local = s.catalog.alloc_photo_id();
    let mut p = Photo::new(local, Source::File { path: dir.path("in/l.jpg") }, "l.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let demo = s.catalog.alloc_photo_id();
    let p = Photo::new(demo, Source::Demo { scene: 0 }, "d.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ids = json!([a.0, local.0, demo.0]);
    // the check lists them, it doesn't fail: that is how the person (or an agent) learns what to skip
    let r = s.execute("photo.checkMove", &json!({"ids": ids, "folder": dir.path("out")})).unwrap();
    assert_eq!((r["photos"].as_u64(), r["movable"].as_u64()), (Some(3), Some(1)), "{r}");
    let problems: Vec<_> = r["problems"].as_array().unwrap().iter().map(|x| (x["id"].as_u64().unwrap(), x["kind"].as_str().unwrap())).collect();
    assert_eq!(problems, [(local.0, "unmovable"), (demo.0, "unmovable")]);
    // the move without a skip still refuses, and with exactly those skipped it goes
    assert!(s.execute("photo.moveToFolder", &json!({"ids": ids, "folder": dir.path("out")})).is_err());
    let r = s.execute("photo.moveToFolder", &json!({"ids": ids, "skip": [local.0, demo.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1);
}

#[test]
fn checking_a_move_lists_the_problems_and_touches_nothing() {
    let (dir, mut s, [a, b, c]) = clash_setup("move-check");
    let d = add_file(&mut s, &dir.path("out/d.jpg"), "D"); // in the folder already
    // a virtual copy of the clashing photo has the same problem
    let vc = s.catalog.alloc_photo_id();
    let p = Photo::new(vc, Source::File { path: dir.path("in/b.jpg") }, "b.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    std::fs::remove_file(dir.path("in/c.jpg")).unwrap();
    let r = s.execute("photo.checkMove", &json!({"ids": [a.0, b.0, c.0, d.0, vc.0], "folder": dir.path("out")})).unwrap();
    assert_eq!((r["photos"].as_u64(), r["movable"].as_u64(), r["here"].as_u64()), (Some(5), Some(1), Some(1)), "{r}");
    let problems: Vec<_> = r["problems"].as_array().unwrap().iter().map(|x| (x["id"].as_u64().unwrap(), x["kind"].as_str().unwrap())).collect();
    assert_eq!(problems, [(b.0, "clash"), (c.0, "missing"), (vc.0, "clash")]);
    assert!(dir.0.join("in/a.jpg").is_file() && !dir.0.join("out/a.jpg").exists(), "nothing moved");
    assert_eq!(file_of(&s, a), dir.path("in/a.jpg"));
    assert!(s.activity.list().is_empty(), "no activity row for a look");
    assert!(s.journal.is_empty(), "a look isn't a recorded command");
    // an id the library doesn't have names the command that was asked for
    let e = s.execute("photo.checkMove", &json!({"ids": [999_999], "folder": dir.path("out")})).unwrap_err().to_string();
    assert!(e.contains("photo.checkMove") && e.contains("no photo 999999"), "{e}");
    // the move with exactly those skipped goes through
    let r =
        s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0, c.0, d.0, vc.0], "skip": [b.0, c.0, vc.0], "folder": dir.path("out")})).unwrap();
    assert_eq!(r["moved"], 1);
    assert_eq!(r["skipped"].as_array().unwrap().len(), 3);
    // a folder that isn't there is said in plain words too
    let e = s.execute("photo.checkMove", &json!({"ids": [a.0], "folder": dir.path("nope")})).unwrap_err().to_string();
    assert!(e.contains("not a folder") && !e.contains('`'), "{e}");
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
