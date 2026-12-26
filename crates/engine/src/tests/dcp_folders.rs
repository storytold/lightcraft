//! Camera profile folders ([`crate::dcp_folders`]): the scan, the camera lookup, the default profile a
//! raw develops with when none is chosen, and the menu's grouping. Every profile is built in memory and written to a
//! temporary folder (no profile file is committed).

use std::path::{Path, PathBuf};

use lightcraft_catalog::PhotoId;
use lightcraft_raw::dcp::{DcpProfile, write_dcp};
use lightcraft_raw::{ColorData, Mat3};
use serde_json::json;

use crate::Session;
use crate::dcp_folders::{DcpFolders, Entry, Index, Snapshot, scan};

/// The name the tests give the default profile (our own; any name works).
const DEFAULT: &str = "Everyday";

/// A temporary folder, removed when the test is over (also when it fails).
struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("lc-dcp-folders-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

/// A profile for `camera` named `name`, its matrix scaled by `k` (our own numbers, so profiles differ in their bytes).
fn profile(camera: &str, name: &str, k: f64) -> Vec<u8> {
    let m = Mat3([[0.8 * k, -0.2, 0.0], [-0.3, 1.2, 0.1], [0.0, -0.2, 0.9 * k]]);
    write_dcp(&DcpProfile {
        name: name.into(),
        camera_model: camera.into(),
        color: ColorData { illuminant: [21, 0], color_matrix: [Some(m), None], ..Default::default() },
    })
    .unwrap()
}

/// A folder of profiles: some in nested folders, one damaged file.
fn fill(root: &Path) {
    let (sony, nikon) = (root.join("Camera").join("Sony ILCE-7M4"), root.join("Nikon"));
    std::fs::create_dir_all(&sony).unwrap();
    std::fs::create_dir_all(&nikon).unwrap();
    std::fs::write(sony.join("Sony ILCE-7M4 Neutral.dcp"), profile("Sony ILCE-7M4", "Neutral", 1.0)).unwrap();
    std::fs::write(root.join("Sony ILCE-7M4 Everyday.dcp"), profile("Sony ILCE-7M4", DEFAULT, 1.1)).unwrap();
    std::fs::write(nikon.join("Nikon Z 8 Everyday.dcp"), profile("Nikon Z 8", DEFAULT, 1.2)).unwrap();
    std::fs::write(nikon.join("Broken.dcp"), b"IIRC\x08\0\0\0junk").unwrap();
}

/// Folders searching `root`, with `DEFAULT` as the default profile's name.
fn folders(root: &Path) -> DcpFolders {
    let mut f = DcpFolders::new(vec![root.to_path_buf()], None);
    f.settings.default_name = DEFAULT.into();
    f.rescan_now(false);
    f
}

#[test]
fn a_scan_finds_each_cameras_profiles_reports_damaged_files_and_puts_the_default_one_first() {
    let root = temp_dir("scan");
    fill(&root);
    let index = scan(&[root.clone(), root.join("missing")], &Index::default());
    assert_eq!(index.entries.len(), 3);
    assert_eq!(index.failed_count, 1, "{:?}", index.failed);
    assert!(index.failed[0].path.ends_with("Broken.dcp"));
    assert!(index.roots.iter().any(|r| !r.found), "a folder that isn't there is reported, not skipped silently");
    let snap = Snapshot::new(index);
    assert_eq!(snap.cameras(), 2);
    // the catalog's spellings (Exif make and model joined) find the profiles' own
    let sony = snap.for_camera("SONY ILCE-7M4", DEFAULT);
    assert_eq!(sony.len(), 2);
    assert_eq!(sony[0].name, DEFAULT, "the default one comes first");
    assert_eq!(snap.for_camera("SONY ILCE-7M4", "Neutral")[0].name, "Neutral", "whatever name is the default");
    assert_eq!(snap.default_for("SONY ILCE-7M4", DEFAULT).map(|e| e.name.as_str()), Some(DEFAULT));
    assert!(snap.default_for("NIKON CORPORATION NIKON Z 8", &DEFAULT.to_uppercase()).is_some(), "the name's case is ignored");
    assert_eq!(snap.default_for("SONY ILCE-7M4", "").map(|e| e.name.as_str()), Some(DEFAULT), "of several and no name, the one the Nikon has too");
    // another body of the same make has none
    assert!(snap.for_camera("SONY ILCE-7M3", DEFAULT).is_empty());
    assert!(snap.default_for("Canon EOS R5", DEFAULT).is_none());
    // an id names its entry
    let e = sony[1];
    assert_eq!(snap.by_id(&e.id()).map(|x| x.path.as_str()), Some(e.path.as_str()));
}

#[test]
fn a_rescan_reads_only_changed_files_and_a_fresh_one_reads_them_all() {
    let root = temp_dir("rescan");
    fill(&root);
    let first = scan(std::slice::from_ref(&root), &Index::default());
    // an index that says something else about a file of the same size and time: kept, so the file wasn't read
    let mut previous = first.clone();
    previous.entries[0].name = "Remembered".into();
    let again = scan(std::slice::from_ref(&root), &previous);
    assert!(again.entries.iter().any(|e| e.name == "Remembered"));
    // a fresh rescan (the folders changed in Settings) reads every file again
    let mut f = DcpFolders::new(vec![root.clone()], None);
    f.snapshot = std::sync::Arc::new(Snapshot::new(previous.clone()));
    f.rescan_now(true);
    assert!(f.snapshot.index.entries.iter().all(|e| e.name != "Remembered"));
    // a file that changed is read again
    let changed = PathBuf::from(&first.entries[0].path);
    std::fs::write(&changed, profile("Sony ILCE-7M4", "Changed", 1.7)).unwrap();
    let later = scan(std::slice::from_ref(&root), &previous);
    assert!(later.entries.iter().all(|e| e.name != "Remembered"));
}

#[test]
fn a_raw_without_a_chosen_camera_profile_develops_with_its_cameras_default_one() {
    let root = temp_dir("auto");
    fill(&root);
    let mut s = Session::new().with_fs();
    s.media.dcp_folders = folders(&root);
    let raw = root.join("IMG_0001.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let dng = (**s.catalog.photo(id).unwrap()).clone();
    // the same photo as a Sony raw (a format with no colour model of its own to keep)
    let mut arw = dng.clone();
    arw.format = "ARW".into();
    arw.meta.camera = "SONY ILCE-7M4".into();
    let (tag, profile) = s.media.camera_profile_of(&arw).expect("the camera's default profile");
    assert!(tag.starts_with("auto:"), "{tag}");
    assert_eq!(profile.name, DEFAULT);
    let salt = s.media.camera_profile_salt(&arw, &arw.develop.profile.id);
    assert_ne!(salt, 0, "the profile is in the render keys");
    // a camera with no profile in the folders, and a DNG (it has its own), keep their colour
    let mut other = arw.clone();
    other.meta.camera = "SONY ILCE-7M3".into();
    assert!(s.media.camera_profile_of(&other).is_none());
    let mut dng_sony = dng.clone();
    dng_sony.meta.camera = "SONY ILCE-7M4".into();
    assert!(s.media.camera_profile_of(&dng_sony).is_none());
    // no name listed: the one whose name the most cameras have (the Nikon has one too)
    s.execute("profiles.setDefaultCameraProfile", &json!({"name": ""})).unwrap();
    assert_eq!(s.media.camera_profile_of(&arw).map(|(_, p)| p.name.clone()).as_deref(), Some(DEFAULT));
    // another name: that profile, and other render keys
    s.execute("profiles.setDefaultCameraProfile", &json!({"name": "neutral"})).unwrap();
    assert_eq!(s.media.camera_profile_of(&arw).map(|(_, p)| p.name.clone()).as_deref(), Some("Neutral"));
    assert_ne!(s.media.camera_profile_salt(&arw, &arw.develop.profile.id), salt);
    // chosen by its id: it develops with that one, also a DNG
    let neutral = s.media.dcp_folders.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[1].id();
    // (a DNG from that camera: a profile made for another camera is refused)
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    assert!(s.execute("develop.profile", &json!({"id": neutral})).is_err(), "a photo from another camera");
    let mut sony = dng_sony.clone();
    sony.id = s.catalog.alloc_photo_id();
    let id = sony.id;
    s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(sony) }).unwrap();
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    s.execute("develop.profile", &json!({"id": neutral})).unwrap();
    let chosen = s.catalog.photo(id).unwrap();
    let (tag, profile) = s.media.camera_profile_of(chosen).expect("the chosen profile");
    assert!(tag.starts_with(&neutral), "{tag}");
    assert_eq!(profile.name, "Neutral");
    assert_eq!(s.profile_info(&neutral).map(|(n, _)| n), Some("Neutral"));
    // an id that names no profile of the folders is refused
    assert!(s.execute("develop.profile", &json!({"id": "dcp:dir-0000000000000002"})).is_err());
}

#[test]
fn the_report_lists_a_cameras_profiles_with_its_default() {
    let root = temp_dir("report");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    s.execute("profiles.rescanCameraFolders", &json!({"wait": true})).unwrap();
    let r = s.execute("profiles.cameraFolders", &json!({"camera": "SONY ILCE-7M4"})).unwrap();
    assert_eq!(r["profiles"], 3);
    assert_eq!(r["failedCount"], 1);
    assert_eq!(r["defaultName"], DEFAULT);
    let list = r["camera"]["profiles"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list.iter().filter(|p| p["default"] == true).count(), 1);
    assert_eq!(r["camera"]["default"], list[0]["id"]);
}

#[test]
fn changing_the_folders_reads_every_profile_of_the_new_ones() {
    let (a, b) = (temp_dir("set-a"), temp_dir("set-b"));
    std::fs::write(a.join("one.dcp"), profile("Canon EOS R5", "One", 1.0)).unwrap();
    fill(&b);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&a);
    assert_eq!(s.media.dcp_folders.snapshot.index.entries.len(), 1);
    let r = s.execute("profiles.setCameraFolders", &json!({"folders": [b.to_string_lossy(), b.to_string_lossy()], "wait": true})).unwrap();
    assert_eq!(r["folders"].as_array().map(Vec::len), Some(1), "a folder named twice is kept once");
    assert_eq!(r["profiles"], 4, "the first folder's profile and the added one's: {r}");
    let r = s.execute("profiles.setCameraFolders", &json!({"folders": [], "wait": true})).unwrap();
    assert_eq!(r["profiles"], 1, "a removed folder's profiles are gone");
}

#[test]
fn imported_camera_profiles_group_by_camera_with_the_photos_first() {
    let root = temp_dir("by-camera");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders.settings.default_name = DEFAULT.into();
    s.execute("profile.import", &json!({"paths": [root.to_string_lossy()]})).unwrap();
    let groups = crate::cmd::dcp_profiles::imported_by_camera(&s, Some("NIKON CORPORATION NIKON Z 8"));
    assert_eq!(groups.len(), 2, "one group per camera");
    assert!(groups[0].1 && groups[0].0 == "Nikon Z 8", "the photo's camera first: {groups:?}");
    let sony = &groups[1];
    assert!(!sony.1);
    assert_eq!(sony.2.len(), 2);
    assert_eq!(sony.2[0].1, DEFAULT, "the default one first");
    // no photo camera: by model only
    assert!(crate::cmd::dcp_profiles::imported_by_camera(&s, None).iter().all(|g| !g.1));
    // one level up, by maker: the photo's maker first, each maker's cameras under it
    let brands = crate::cmd::dcp_profiles::all_by_brand(&s, Some("SONY ILCE-7M4"));
    assert_eq!(brands.len(), 2, "one group per maker: {brands:?}");
    assert!(brands[0].1 && brands[0].2[0].0 == "Sony ILCE-7M4", "{brands:?}");
    assert!(!brands[1].1);
    assert_eq!(brands.iter().map(|b| b.2.iter().map(|c| c.2.len()).sum::<usize>()).sum::<usize>(), 3, "every profile is in one");
}

#[test]
fn deleting_imported_profiles_removes_the_librarys_copies_and_never_the_files_they_came_from() {
    let dir = temp_dir("delete");
    let (lib, source) = (dir.join("lib"), dir.join("source"));
    fill(&source);
    let originals: Vec<PathBuf> = crate::cmd::dcp_profiles::dcp_files(&[source.to_string_lossy().to_string()]).0;
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    s.execute("profile.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let copies: Vec<PathBuf> = s.dcp_profiles.iter().map(|p| PathBuf::from(&p.file)).collect();
    assert_eq!(copies.len(), 3);
    assert!(copies.iter().all(|c| c.starts_with(&lib) && c.is_file()), "the library holds its own copies");
    // several at once, with one id that names nothing: that one is reported, the others go
    let ids: Vec<String> = s.dcp_profiles.iter().map(|p| p.id.clone()).collect();
    let r = s.execute("profile.deleteCamera", &json!({"ids": [ids[0], ids[1], "dcp:nothing"]})).unwrap();
    assert_eq!(r["deleted"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(s.dcp_profiles.len(), 1);
    // one by one, as before
    s.execute("profile.deleteCamera", &json!({"id": ids[2]})).unwrap();
    assert!(s.dcp_profiles.is_empty());
    assert!(copies.iter().all(|c| !c.exists()), "the library's copies are gone");
    assert!(originals.iter().all(|o| o.is_file()), "the files imported from are still there");
}

#[test]
fn the_menu_lists_folder_profiles_of_every_camera_once_beside_the_imported_ones() {
    let (imported, folder) = (temp_dir("menu-imported"), temp_dir("menu-folder"));
    fill(&folder);
    // one camera's default profile imported (the same file as the folder's), and a camera only imported
    std::fs::write(imported.join("a.dcp"), profile("Sony ILCE-7M4", DEFAULT, 1.1)).unwrap();
    std::fs::write(imported.join("b.dcp"), profile("Canon EOS R5", "Mine", 1.3)).unwrap();
    let mut s = Session::new();
    s.execute("profile.import", &json!({"paths": [imported.to_string_lossy()]})).unwrap();
    s.media.dcp_folders = folders(&folder);
    let all = crate::cmd::dcp_profiles::all_by_camera(&s, None);
    let count = |model: &str| all.iter().find(|g| g.0 == model).map_or(0, |g| g.2.len());
    // cameras that have only folder profiles are listed too, not only the photo's
    assert_eq!(count("Nikon Z 8"), 1, "{all:?}");
    assert_eq!(count("Canon EOS R5"), 1);
    // the imported default profile and the folder's are the same: listed once, with the folder's other one
    assert_eq!(count("Sony ILCE-7M4"), 2, "{all:?}");
    let sony = all.iter().find(|g| g.0 == "Sony ILCE-7M4").unwrap();
    assert!(sony.2[0].0.starts_with("dcp:") && !sony.2[0].0.starts_with("dcp:dir-"), "the imported copy is the one kept");
    // the imported-only list is unchanged
    assert_eq!(crate::cmd::dcp_profiles::imported_by_camera(&s, None).iter().map(|g| g.2.len()).sum::<usize>(), 2);
}

#[test]
fn deleting_a_folders_profile_hides_it_keeps_its_file_and_it_can_be_shown_again() {
    let (dir, config) = (temp_dir("hide"), temp_dir("hide-config"));
    fill(&dir);
    let mut s = Session::new();
    let mut f = DcpFolders::new(vec![dir.clone()], Some(&config));
    f.settings.default_name = DEFAULT.into();
    f.rescan_now(false);
    s.media.dcp_folders = f;
    let sony = s.media.dcp_folders.snapshot.default_for("SONY ILCE-7M4", DEFAULT).unwrap().clone();
    let menu_count = |s: &Session| crate::cmd::dcp_profiles::all_by_camera(s, None).iter().map(|g| g.2.len()).sum::<usize>();
    let before = menu_count(&s);
    let r = s.execute("profile.deleteCamera", &json!({"ids": [sony.id(), "dcp:dir-0000000000000001"]})).unwrap();
    assert_eq!(r["deleted"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "an id that names nothing is reported: {r}");
    assert!(Path::new(&sony.path).is_file(), "the file stays");
    assert!(menu_count(&s) < before, "no longer listed");
    // nor chosen for a raw automatically (the camera's one other profile is, now that it is its only one)
    let now = |f: &DcpFolders| f.snapshot.default_for("SONY ILCE-7M4", DEFAULT).map(|e| e.name.clone());
    assert_eq!(now(&s.media.dcp_folders).as_deref(), Some("Neutral"));
    // a photo developed with it keeps it
    assert!(s.media.dcp_folders.snapshot.by_id(&sony.id()).is_some());
    // kept across sessions
    let again = DcpFolders::new(vec![dir.clone()], Some(&config));
    assert_eq!(now(&again).as_deref(), Some("Neutral"));
    assert_eq!(s.execute("profiles.cameraFolders", &json!({})).unwrap()["hidden"], 1);
    s.execute("profiles.showHiddenCameraProfiles", &json!({})).unwrap();
    assert_eq!(menu_count(&s), before, "listed again");
}

#[test]
fn a_cameras_only_profile_is_its_default_and_of_several_the_first_name_listed_it_has() {
    let dir = temp_dir("names");
    fill(&dir);
    std::fs::write(dir.join("soft.dcp"), profile("Sony ILCE-7M4", "Soft Muted", 1.3)).unwrap();
    std::fs::write(dir.join("plus.dcp"), profile("Sony ILCE-7M4", "Everyday Plus", 1.4)).unwrap();
    let snap = Snapshot::new(scan(std::slice::from_ref(&*dir), &Index::default()));
    let pick = |camera: &str, names: &str| snap.default_for(camera, names).map(|e| e.name.clone());
    // one profile: that one, whatever the names
    assert_eq!(pick("NIKON CORPORATION NIKON Z 8", "").as_deref(), Some(DEFAULT));
    assert_eq!(pick("NIKON CORPORATION NIKON Z 8", "Muted").as_deref(), Some(DEFAULT));
    // several: the first name listed that the camera has, as whole words ("Muted" in "Soft Muted")
    assert_eq!(pick("SONY ILCE-7M4", "Muted, Everyday").as_deref(), Some("Soft Muted"));
    assert_eq!(pick("SONY ILCE-7M4", "Vivid; everyday").as_deref(), Some(DEFAULT), "a name it lacks is passed over; exact before words");
    assert_eq!(
        pick("SONY ILCE-7M4", "Mute, Vivid").as_deref(),
        Some(DEFAULT),
        "whole words only (not Soft Muted for Mute); none of the names: the one whose name the most cameras have"
    );
    // the default one is listed first
    assert_eq!(snap.for_camera("SONY ILCE-7M4", "Muted, Everyday")[0].name, "Soft Muted");
}

#[test]
fn of_several_profiles_with_no_name_listed_the_default_is_the_one_whose_name_the_most_cameras_have() {
    let entry = |n: u64, camera: &str, name: &str| Entry {
        path: format!("{n}.dcp"),
        size: 1,
        modified: n,
        fingerprint: n,
        name: name.into(),
        camera_model: camera.into(),
    };
    let entries = vec![
        // three cameras have an everyday profile, two of them a look too, and one a profile of its own
        entry(1, "Make A1", "Base"),
        entry(2, "Make A2", "Base"),
        entry(3, "Make A3", "Base"),
        entry(4, "Make A1", "Look"),
        entry(5, "Make A2", "Look"),
        entry(6, "Make A1", "Own"),
        // a camera whose names no other camera has
        entry(7, "Make B", "One"),
        entry(8, "Make B", "Two"),
        // two names as common as each other
        entry(9, "Make C1", "P"),
        entry(10, "Make C1", "Q"),
        entry(11, "Make C2", "P"),
        entry(12, "Make C2", "Q"),
    ];
    let snap = Snapshot::new(Index { entries, ..Index::default() });
    let pick = |snap: &Snapshot, camera: &str, names: &str| snap.default_for(camera, names).map(|e| e.name.clone());
    assert_eq!(pick(&snap, "Make A1", "").as_deref(), Some("Base"));
    assert_eq!(pick(&snap, "Make A1", "Vivid, Own").as_deref(), Some("Own"), "a name listed comes first");
    assert_eq!(pick(&snap, "Make B", ""), None, "no other camera has its names");
    assert_eq!(pick(&snap, "Make C1", ""), None, "two names as common: none is the everyday one");
    assert_eq!(pick(&snap, "Make C1", "Q").as_deref(), Some("Q"));
    // hidden profiles don't count
    let hidden: Vec<String> = snap.index.entries.iter().filter(|e| e.name == "Base" && e.camera_model != "Make A1").map(Entry::id).collect();
    let snap = Snapshot::hiding(snap.index.clone(), &hidden);
    assert_eq!(pick(&snap, "Make A1", "").as_deref(), Some("Look"));
}

#[test]
fn choosing_camera_profiles_automatically_can_be_turned_off() {
    let root = temp_dir("auto-off");
    fill(&root);
    let mut s = Session::new().with_fs();
    s.media.dcp_folders = folders(&root);
    let file = root.join("IMG_0002.dng");
    std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let mut raw = (**s.catalog.photo(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap()).clone();
    raw.format = "NEF".into();
    raw.meta.camera = "NIKON CORPORATION NIKON Z 8".into();
    assert!(s.media.auto_camera_profile(&raw).is_some(), "its camera's only profile");
    s.execute("profiles.setAutomaticCameraProfile", &json!({"on": false})).unwrap();
    assert!(s.media.auto_camera_profile(&raw).is_none());
    assert_eq!(s.execute("profiles.cameraFolders", &json!({})).unwrap()["automatic"], false);
}

#[test]
fn a_settings_file_that_cannot_be_read_is_kept_and_not_saved_over() {
    let config = temp_dir("bad-settings");
    let file = config.join(crate::dcp_folders::SETTINGS_FILE);
    std::fs::write(&file, b"{ not json").unwrap();
    let mut f = DcpFolders::new(Vec::new(), Some(&config));
    assert!(f.settings.automatic && f.settings.folders.is_empty(), "the session starts with the defaults");
    f.update(|s| s.default_name = "Mine".into()).unwrap();
    let kept = std::fs::read(config.join(format!("{}.bad", crate::dcp_folders::SETTINGS_FILE))).unwrap();
    assert_eq!(kept, b"{ not json", "what the user had is still there");
    assert_eq!(DcpFolders::new(Vec::new(), Some(&config)).settings.default_name, "Mine");
    // a second time, with something of that name there already: neither copy is written over
    std::fs::write(&file, b"{ again").unwrap();
    f.update(|s| s.automatic = false).unwrap();
    let copies =
        |bytes: &[u8]| std::fs::read_dir(&*config).unwrap().filter(|e| std::fs::read(e.as_ref().unwrap().path()).is_ok_and(|b| b == bytes)).count();
    assert_eq!((copies(b"{ not json"), copies(b"{ again")), (1, 1));
}

#[test]
fn a_choice_that_cannot_be_saved_is_not_applied() {
    let config = temp_dir("unsaved");
    // a folder where the settings file should go: it can neither be read nor replaced
    std::fs::create_dir(config.join(crate::dcp_folders::SETTINGS_FILE)).unwrap();
    let mut f = DcpFolders::new(Vec::new(), Some(&config));
    assert!(f.update(|s| s.automatic = false).is_err());
    assert!(f.settings.automatic, "the choice stayed as it was");
    assert!(f.set_hidden(&["dcp:dir-0000000000000001".into()], true).is_err());
    assert!(f.settings.hidden.is_empty());
}

#[test]
fn a_scan_that_was_replaced_does_not_overwrite_the_newer_index() {
    let (dir, config) = (temp_dir("replaced"), temp_dir("replaced-config"));
    fill(&dir);
    let mut f = DcpFolders::new(vec![dir.to_path_buf()], Some(&config));
    f.rescan(&crate::activity::Activity::default(), true);
    // the folder changes and a newer scan replaces the one under way
    std::fs::remove_file(dir.join("Sony ILCE-7M4 Everyday.dcp")).unwrap();
    f.rescan_now(true);
    let saved: Index = serde_json::from_slice(&std::fs::read(config.join(crate::dcp_folders::INDEX_FILE)).unwrap()).unwrap();
    assert_eq!(saved.entries.len(), f.snapshot.index.entries.len(), "the saved index is the newer one");
    assert_eq!(saved.entries.len(), 2);
}

#[test]
fn a_folder_profile_made_for_one_camera_does_not_fit_a_photo_from_another() {
    let root = temp_dir("fits");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let nikon = s.media.dcp_folders.snapshot.for_camera("NIKON CORPORATION NIKON Z 8", DEFAULT)[0].id();
    assert!(s.profile_fits_camera(&nikon, lightcraft_pipeline::imported::PhotoCamera::new("NIKON CORPORATION", "NIKON Z 8")));
    assert!(!s.profile_fits_camera(&nikon, lightcraft_pipeline::imported::PhotoCamera::new("Canon", "Canon EOS R5")));
    assert!(s.profile_fits_camera(&nikon, lightcraft_pipeline::imported::PhotoCamera::default()), "a photo whose camera isn't recorded fits any");
}

#[test]
fn a_profile_file_replaced_after_the_scan_leaves_the_render_keys_at_once() {
    let root = temp_dir("replaced-file");
    fill(&root);
    let f = folders(&root);
    let e = f.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].clone();
    assert_eq!(f.usable_fingerprint(&e), e.fingerprint);
    // other bytes under the same name, before the profile was ever loaded: the render has no profile, and its key says so
    std::fs::write(&e.path, profile("Sony ILCE-7M4", DEFAULT, 1.9)).unwrap();
    // (a coarse file clock could leave the same time, and the same size is likely: say it was changed later)
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&e.path).unwrap().set_modified(later).unwrap();
    assert_eq!(f.usable_fingerprint(&e), 0);
    assert!(f.load(&e).is_none());
    assert_eq!(f.usable_fingerprint(&e), 0, "and stays so until a scan reads the file again");
}

#[test]
fn a_hidden_folder_profile_leaves_the_favourites_and_recent_lists() {
    let root = temp_dir("hidden-menu");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let id = s.media.dcp_folders.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    s.profile_favorites.push(id.clone());
    s.profile_recent.push(id.clone());
    let listed = |s: &Session, list: &str| s.profile_menu()[list].as_array().is_some_and(|l| l.iter().any(|p| p["id"] == id.as_str()));
    assert!(listed(&s, "favorites") && listed(&s, "recent"));
    s.execute("profile.deleteCamera", &json!({"id": id})).unwrap();
    assert!(!listed(&s, "favorites") && !listed(&s, "recent"));
    assert!(s.media.dcp_folders.snapshot.by_id(&id).is_some(), "a photo developed with it keeps it");
}

/// The menu's camera group puts the default profile first also when the folder's copy of it was left out for an
/// imported profile of the same name: the imported one stands in its place. Before, neither row was the default's id,
/// so the group was sorted by name alone.
#[test]
fn an_imported_profile_standing_in_for_the_default_one_comes_first() {
    let (imported, folder) = (temp_dir("first-imported"), temp_dir("first-folder"));
    std::fs::write(folder.join("zeta.dcp"), profile("Sony ILCE-7M4", "Zeta", 1.1)).unwrap();
    std::fs::write(folder.join("alpha.dcp"), profile("Sony ILCE-7M4", "Alpha", 1.2)).unwrap();
    std::fs::write(imported.join("zeta.dcp"), profile("Sony ILCE-7M4", "Zeta", 1.1)).unwrap();
    let mut s = Session::new();
    s.execute("profile.import", &json!({"paths": [imported.to_string_lossy()]})).unwrap();
    let mut f = DcpFolders::new(vec![folder.to_path_buf()], None);
    f.settings.default_name = "Zeta".into();
    f.rescan_now(false);
    s.media.dcp_folders = f;
    let all = crate::cmd::dcp_profiles::all_by_camera(&s, None);
    let sony = all.iter().find(|g| g.0 == "Sony ILCE-7M4").unwrap();
    assert_eq!(sony.2.len(), 2, "{sony:?}");
    assert_eq!(sony.2[0].1, "Zeta", "the default one first, though another name comes before it: {sony:?}");
    assert!(!sony.2[0].0.starts_with(crate::dcp_folders::ID_PREFIX), "the imported copy: {sony:?}");
}

/// A profile file that went and came back as it was indexed is usable again once it loads: its renders key with it.
/// Before, the failed load kept it out of the render keys until the next scan, though it rendered with it.
#[test]
fn a_profile_file_that_comes_back_is_usable_again_once_it_loads() {
    let root = temp_dir("back");
    fill(&root);
    let f = folders(&root);
    let e = f.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].clone();
    let bytes = std::fs::read(&e.path).unwrap();
    std::fs::remove_file(&e.path).unwrap();
    assert!(f.load(&e).is_none());
    assert_eq!(f.usable_fingerprint(&e), 0);
    std::fs::write(&e.path, bytes).unwrap();
    assert!(f.load(&e).is_some(), "the same bytes again");
    assert_ne!(f.usable_fingerprint(&e), 0, "back in the render keys");
}

/// A profile an import's worker could not read stays usable in the session, which may have scanned again meanwhile.
/// Before, the two shared what was found unreadable.
#[test]
fn a_profile_a_worker_could_not_read_stays_usable_in_the_session() {
    let root = temp_dir("worker");
    fill(&root);
    let f = folders(&root);
    let e = f.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].clone();
    let worker = f.reader();
    let away = root.join("away");
    std::fs::rename(&e.path, &away).unwrap();
    assert!(worker.load(&e).is_none());
    std::fs::rename(&away, &e.path).unwrap();
    assert_eq!(f.usable_fingerprint(&e), e.fingerprint);
}

/// A remembered preset preview of a raw is worked out again when the default camera profile names change: the photo's
/// automatic camera profile can change with them, the catalog staying as it was. Before, only the imported camera
/// profiles were in what the memo is checked against.
#[test]
fn a_remembered_preset_preview_is_dropped_when_the_default_profile_names_change() {
    let root = temp_dir("memo");
    let lib = temp_dir("memo-lib");
    fill(&root);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    s.media.dcp_folders = folders(&root);
    let raw = root.join("IMG_0004.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let mut preset = s.presets[0].clone();
    preset.settings = json!({"negative": {"enabled": true}});
    s.preset_applied(id, &preset, 1.0).unwrap();
    assert_eq!(s.auto_wb_memo.len(), 1, "worked out and remembered");
    s.auto_wb_memo[0].2.light.exposure = 3.0;
    assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().light.exposure, 3.0, "remembered while nothing changes");
    s.execute("profiles.setDefaultCameraProfile", &json!({"name": "Neutral"})).unwrap();
    assert_eq!(s.auto_wb_memo_at, s.catalog.revision, "the catalog did not change, so only the profiles can drop the memo");
    assert_ne!(s.preset_applied(id, &preset, 1.0).unwrap().light.exposure, 3.0, "worked out again");
}

/// An imported camera profile made for a camera named "Dir" gets no id that starts like a folder's (`dcp:dir-…`), and
/// one that a library from before has is still deleted as an imported one. Before, its id sent it to the folders, which
/// refused it.
#[test]
fn an_imported_profile_whose_id_looks_like_a_folders_is_deleted() {
    let dir = temp_dir("dir-id");
    std::fs::write(dir.join("x.dcp"), profile("Dir", "Mine", 1.0)).unwrap();
    let mut s = Session::new();
    s.execute("profile.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let minted = s.dcp_profiles[0].id.clone();
    assert!(minted.starts_with("dcp:") && !minted.starts_with(crate::dcp_folders::ID_PREFIX), "{minted}");
    let id = format!("{}mine", crate::dcp_folders::ID_PREFIX);
    s.dcp_profiles[0].id.clone_from(&id);
    s.execute("profile.deleteCamera", &json!({"id": id})).unwrap();
    assert!(s.dcp_profiles.is_empty());
}

/// Importing a folder whose search stopped at its limits says so beside the files it could not read, and still imports
/// the profiles it found. Before, the folder's other files were dropped without a word.
#[test]
fn an_import_says_when_a_folders_search_stopped_short() {
    let root = temp_dir("deep");
    std::fs::write(root.join("top.dcp"), profile("Sony ILCE-7M4", "Top", 1.0)).unwrap();
    let mut deep = root.to_path_buf();
    for _ in 0..=crate::walk::MAX_DEPTH {
        deep.push("d");
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("deep.dcp"), profile("Sony ILCE-7M4", "Deep", 1.1)).unwrap();
    let (files, failed) = crate::cmd::dcp_profiles::dcp_files(&[root.to_string_lossy().to_string()]);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(failed.len(), 1, "{failed:?}");
    let mut s = Session::new();
    let r = s.execute("profile.import", &json!({"paths": [root.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(r["failed"].as_array().is_some_and(|f| f.iter().any(|x| x[0] == root.to_string_lossy().as_ref())), "{r}");
}

/// A default preset naming a folder profile made for another camera, on an import: the photo keeps its own profile,
/// takes the rest of the preset, and the import says so. Before, the camera rule saw only imported LUT profiles, so
/// the photo got a profile it renders without.
#[test]
fn a_default_preset_with_another_cameras_folder_profile_leaves_the_photo_its_own() {
    let (root, src, lib) = (temp_dir("import-folder"), temp_dir("import-folder-src"), temp_dir("import-folder-lib"));
    fill(&root);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.media.dcp_folders = folders(&root);
    let sony = s.media.dcp_folders.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    let preset = lightcraft_develop::Preset {
        id: "user.folder-default".into(),
        name: "Folder default".into(),
        group: "User Presets".into(),
        settings: json!({"profile": {"id": sony, "amount": 70}, "light": {"exposure": 0.5}}),
        favorite: false,
        builtin: false,
    };
    let pid = s.add_presets(vec![preset]).into_iter().next().unwrap();
    s.import_defaults.other_preset = Some(pid);
    // (a photo from another camera: the Testmaker Synthetic X2)
    let file = super::look_profiles::png_at(&src.join("photo.png"));
    let r = s.execute("library.import", &json!({"paths": [file]})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let d = s.develop_of(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
    assert_ne!(d.profile.id, sony, "keeps its own profile");
    assert!(d.light.exposure > 0.0, "takes the rest of the preset");
}

/// A folder profile kept as a favourite is offered (menu, browser, `profiles.menu {id}`) for the photo asked about
/// while it fits that photo's camera, and stays a favourite while it doesn't. Before, the menu listed it for any photo,
/// the browser's lists never, and `profiles.menu {id}` judged by the active photo, not the one asked about.
#[test]
fn a_folder_favourite_is_offered_for_the_photo_asked_about_when_it_fits_its_camera() {
    let root = temp_dir("offered");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let photo = |s: &mut Session, make: &str, camera: &str| {
        let id = s.catalog.alloc_photo_id();
        let mut p = lightcraft_catalog::Photo::new(
            id,
            lightcraft_catalog::Source::File { path: format!("{camera}.raw") },
            "a.raw",
            "ARW",
            8,
            8,
            "2026-01-01T00:00:00",
        );
        p.meta.make = make.into();
        p.meta.camera = camera.into();
        s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let (sony, nikon) = (photo(&mut s, "SONY", "ILCE-7M4"), photo(&mut s, "NIKON CORPORATION", "NIKON Z 8"));
    let id = s.media.dcp_folders.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    s.profile_favorites.push(id.clone());
    let ids = |list: Vec<(String, String, String)>| list.into_iter().map(|p| p.0).collect::<Vec<_>>();
    assert!(ids(s.offered_shortcuts(&s.profile_favorites, Some(sony))).contains(&id), "its camera's photo");
    assert!(!ids(s.offered_shortcuts(&s.profile_favorites, Some(nikon))).contains(&id), "another camera's photo");
    // the menu for a photo asked about, whatever photo is active
    s.execute("library.select", &json!({"ids": [sony.0], "active": sony.0})).unwrap();
    let favourite = |menu: &serde_json::Value| menu["favorites"].as_array().is_some_and(|l| l.iter().any(|p| p["id"] == id.as_str()));
    assert!(favourite(&s.execute("profiles.menu", &json!({"id": sony.0})).unwrap()));
    assert!(!favourite(&s.execute("profiles.menu", &json!({"id": nikon.0})).unwrap()), "judged by the photo asked about");
    assert!(s.profile_favorites.contains(&id), "still a favourite");
}

/// Every new snapshot of the folders (a rescan, even of the same files) changes the profiles' stamp, so the remembered
/// Auto white balance is worked out again.
#[test]
fn each_new_snapshot_of_the_folders_changes_the_camera_profiles_stamp() {
    let root = temp_dir("stamp");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let first = s.media.camera_profiles_stamp();
    s.media.dcp_folders.rescan_now(false);
    let second = s.media.camera_profiles_stamp();
    s.media.dcp_folders.rescan_now(false);
    let third = s.media.camera_profiles_stamp();
    assert!(first != second && second != third && first != third, "{first:x} {second:x} {third:x}");
}

/// A folder profile that can't be read, then can again, changes the stamp with no new scan: an Auto white balance
/// remembered from the decode without it is worked out again. Before, only a scan or a choice did.
#[test]
fn a_folder_profile_that_comes_back_changes_the_camera_profiles_stamp() {
    let root = temp_dir("stamp-back");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let e = s.media.dcp_folders.snapshot.index.entries[0].clone();
    let away = root.join("away");
    std::fs::rename(&e.path, &away).unwrap();
    assert!(s.media.dcp_folders.load(&e).is_none());
    let without = s.media.camera_profiles_stamp();
    assert_eq!(s.media.camera_profiles_stamp(), without, "steady while nothing changes");
    std::fs::rename(&away, &e.path).unwrap();
    assert!(s.media.dcp_folders.load(&e).is_some());
    assert_ne!(s.media.camera_profiles_stamp(), without);
}

/// A folder inside a camera profile folder that can't be listed is reported as unreadable; the profiles around it are
/// found. Before, the scan said nothing of it.
#[test]
fn a_scan_reports_a_folder_it_could_not_list() {
    let root = temp_dir("unlistable");
    let locked = root.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(root.join("in.dcp"), profile("Nikon Z 8", "Inside", 1.0)).unwrap();
    let Some(guard) = crate::tests::import::Unlistable::new(&locked) else {
        lightcraft_testkit::skip!(System, "this process can still list a folder it was denied");
        return;
    };
    let index = scan(std::slice::from_ref(&*root), &Index::default());
    drop(guard);
    assert_eq!((index.entries.len(), index.failed_count, index.roots[0].failed), (1, 1, 1));
    assert_eq!(index.failed[0].path, index.roots[0].path);
}

/// Folder profiles stay in the Favorites and Recent lists when the library is opened again, before its folders are
/// read. Before, opening dropped them from both, and the next save lost them.
#[test]
fn folder_profiles_stay_favourite_and_recent_when_the_library_is_opened_again() {
    let (root, lib) = (temp_dir("favourite-kept"), temp_dir("favourite-kept-lib"));
    fill(&root);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    s.media.dcp_folders = folders(&root);
    let id = s.media.dcp_folders.snapshot.index.entries[0].id();
    s.execute("profile.favorite", &json!({"id": id, "favorite": true})).unwrap();
    s.profile_recent.push(id.clone());
    s.persist().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    assert_eq!((&s.profile_favorites, &s.profile_recent), (&vec![id.clone()], &vec![id]));
}

/// `profiles.menu` with no photo named lists the active raw's camera profile folder group, as it does for the photo
/// when it is named. Before, only the favourites and the imported profiles followed the active photo.
#[test]
fn the_menu_without_a_photo_named_lists_the_active_raws_folder_profiles() {
    let root = temp_dir("menu-active");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let id = s.catalog.alloc_photo_id();
    let mut p =
        lightcraft_catalog::Photo::new(id, lightcraft_catalog::Source::File { path: "a.arw".into() }, "a.arw", "ARW", 8, 8, "2026-01-01T00:00:00");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M4".into();
    s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let has_group = |menu: &serde_json::Value| {
        menu["groups"]
            .as_array()
            .is_some_and(|g| g.iter().any(|g| g["name"] == crate::dcp_folders::GROUP && g["profiles"].as_array().is_some_and(|l| !l.is_empty())))
    };
    assert!(!has_group(&s.profile_menu()), "no photo active");
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    assert!(has_group(&s.execute("profiles.menu", &json!({"id": id.0})).unwrap()), "the photo named");
    assert!(has_group(&s.execute("profiles.menu", &json!({})).unwrap()), "the active photo");
    assert!(has_group(&s.profile_menu()));
}

/// The profiles of a folder no longer chosen can't be used from the moment it is removed, before any scan has finished,
/// and a saved index never brings back a folder this session does not search (one removed before the app closed, or one
/// only a CLI run was given). Before, the old index served until a new scan was published.
#[test]
fn profiles_of_a_folder_not_searched_now_are_not_used_whatever_was_indexed() {
    let (root, config) = (temp_dir("revoked"), temp_dir("revoked-config"));
    fill(&root);
    let mut f = DcpFolders::new(Vec::new(), Some(&config));
    f.set_folders(&[root.to_string_lossy().to_string()]).unwrap();
    f.rescan_now(false);
    let count = |f: &DcpFolders| f.snapshot.index.entries.len();
    assert_eq!(count(&f), 3);
    assert_eq!(count(&DcpFolders::new(Vec::new(), Some(&config))), 3, "the next start has them before its scan");
    f.set_folders(&[]).unwrap();
    assert_eq!((count(&f), f.snapshot.cameras()), (0, 0), "no scan has run since the removal");
    assert_eq!(count(&DcpFolders::new(Vec::new(), Some(&config))), 0, "nor does the next start use the saved index");
}

/// Two sessions share the settings file: a save of one keeps what the other saved since, the folders it added and
/// removed included. Before, each wrote its own copy of the whole file.
#[test]
fn a_save_keeps_what_another_session_saved_meanwhile() {
    let config = temp_dir("two-sessions");
    let open = || DcpFolders::new(Vec::new(), Some(&config));
    let list = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    open().set_folders(&list(&["old", "both"])).unwrap();
    let (mut one, mut two) = (open(), open());
    one.update(|s| s.automatic = false).unwrap();
    one.set_folders(&list(&["both", "ones"])).unwrap();
    two.set_folders(&list(&["old", "both", "twos"])).unwrap();
    two.update(|s| s.default_name = "Mine".into()).unwrap();
    let saved = open().settings;
    assert!(!saved.automatic, "the first session's choice");
    assert_eq!(saved.default_name, "Mine");
    let mut folders = saved.folders.clone();
    folders.sort();
    assert_eq!(folders, list(&["both", "ones", "twos"]), "both additions, and the removal");
    assert_eq!(two.settings, saved, "the second session goes by them too");
}

/// A folder another session added comes in with a save of this one's, and is then searched.
#[test]
fn a_folder_another_session_added_is_searched_once_it_comes_in() {
    let (root, config) = (temp_dir("theirs"), temp_dir("theirs-config"));
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = DcpFolders::new(Vec::new(), Some(&config));
    DcpFolders::new(Vec::new(), Some(&config)).set_folders(&[root.to_string_lossy().to_string()]).unwrap();
    s.execute("profiles.setAutomaticCameraProfile", &json!({"on": true})).unwrap();
    s.poll_camera_profile_folders();
    s.media.dcp_folders.wait();
    assert_eq!(s.media.dcp_folders.snapshot.index.entries.len(), 3);
}

/// A session that continues without saving uses the choices and the profiles, and leaves the config folder as it was,
/// through a scan and a change of every choice. Before, the scan saved its index and the choices were saved.
#[test]
fn a_session_that_saves_nothing_leaves_the_config_folder_as_it_was() {
    let (root, config) = (temp_dir("unsaved-root"), temp_dir("unsaved-config"));
    fill(&root);
    DcpFolders::new(Vec::new(), Some(&config)).update(|s| s.default_name = DEFAULT.into()).unwrap();
    let files = || {
        let mut out: Vec<_> =
            std::fs::read_dir(&*config).unwrap().map(|e| e.unwrap().path()).map(|p| (p.clone(), std::fs::read(p).unwrap())).collect();
        out.sort();
        out
    };
    let before = files();
    let mut f = DcpFolders::new(Vec::new(), Some(&config)).unsaved();
    assert_eq!(f.settings.default_name, DEFAULT, "the choices are read");
    f.set_folders(&[root.to_string_lossy().to_string()]).unwrap();
    f.rescan_now(false);
    assert_eq!(f.snapshot.index.entries.len(), 3, "and the profiles used");
    f.set_hidden(&[f.snapshot.index.entries[0].id()], true).unwrap();
    f.update(|s| s.automatic = false).unwrap();
    assert!(files() == before, "nothing was written");
}

/// A link in a chosen folder that leads out of it is not followed, to a folder or to a file; one that stays inside is.
/// Before, the scan read whatever the links led to.
#[test]
fn links_out_of_a_chosen_folder_are_not_followed() {
    let dir = temp_dir("links");
    let (root, outside) = (dir.join("chosen"), dir.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("in.dcp"), profile("Nikon Z 8", "Inside", 1.0)).unwrap();
    std::fs::write(outside.join("out.dcp"), profile("Nikon Z 8", "Outside", 1.1)).unwrap();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, root.join("way-out")).is_ok()
        && std::os::unix::fs::symlink(outside.join("out.dcp"), root.join("out.dcp")).is_ok();
    #[cfg(windows)]
    let linked = {
        use std::os::windows::process::CommandExt;
        // (a junction needs no privilege; a link to a file does, so it is made where it can be)
        let _ = std::os::windows::fs::symlink_file(outside.join("out.dcp"), root.join("out.dcp"));
        let link = format!("mklink /J \"{}\" \"{}\"", root.join("way-out").display(), outside.display());
        std::process::Command::new("cmd").arg("/C").raw_arg(link).output().is_ok_and(|o| o.status.success())
    };
    if !linked {
        lightcraft_testkit::skip!(System, "the temporary folder's volume does not accept links");
        return;
    }
    let names = |root: &Path| scan(&[root.to_path_buf()], &Index::default()).entries.into_iter().map(|e| e.name).collect::<Vec<_>>();
    assert!(root.join("way-out").join("out.dcp").is_file(), "the link works");
    assert_eq!(names(&root), ["Inside"]);
    // seen from the folder above, the same links stay inside
    assert_eq!(names(&dir).len(), 2);
    // a folder chosen through a link is searched
    assert_eq!(names(&root.join("way-out")), ["Outside"]);
}

/// A profile id a photo took over while no scan knew it (a sidecar, a preset) does not develop the photo once the scan
/// finds that it is made for another camera. Before, the id alone was enough.
#[test]
fn a_profile_id_never_checked_does_not_render_on_a_camera_it_does_not_fit() {
    let root = temp_dir("unchecked");
    fill(&root);
    let mut s = Session::new();
    let sony = folders(&root).snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    let mut p = raw_photo("NIKON CORPORATION", "NIKON Z 8");
    assert!(s.profile_fits_camera(&sony, crate::presets::photo_camera(&p.meta)), "nothing is known of it yet");
    std::sync::Arc::make_mut(&mut p.develop).profile.id.clone_from(&sony);
    s.media.dcp_folders = folders(&root);
    assert!(s.media.camera_profile_of(&p).is_none());
    assert_eq!(s.media.camera_profile_salt(&p, &sony), 0, "and its render keys say so");
    // the same id on a photo of its camera
    p.meta = raw_photo("SONY", "ILCE-7M4").meta;
    assert!(s.media.camera_profile_of(&p).is_some());
    assert_ne!(s.media.camera_profile_salt(&p, &sony), 0);
}

fn raw_photo(make: &str, camera: &str) -> lightcraft_catalog::Photo {
    let source = lightcraft_catalog::Source::File { path: "a.raw".into() };
    let mut p = lightcraft_catalog::Photo::new(PhotoId(1), source, "a.raw", "ARW", 8, 8, "2026-01-01T00:00:00");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.meta.make = make.into();
    p.meta.camera = camera.into();
    p
}

/// Read Metadata from File goes by the same camera rule as an import: our own settings naming a folder profile of
/// another camera leave the photo its own profile and give it the rest. Before, only imported profiles were checked.
#[test]
fn settings_read_from_a_file_leave_out_another_cameras_folder_profile() {
    let root = temp_dir("read-metadata");
    fill(&root);
    let mut s = Session::new();
    s.media.dcp_folders = folders(&root);
    let p = raw_photo("NIKON CORPORATION", "NIKON Z 8");
    let id = p.id;
    s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut read = lightcraft_develop::DevelopSettings::default();
    read.profile.id = s.media.dcp_folders.snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    read.light.exposure = 0.5;
    let sc = crate::sidecar::SidecarData { develop: Some(crate::sidecar::DevelopPatch::Full(Box::new(read.clone()))), ..Default::default() };
    let op = s.sidecar_op(id, sc).unwrap();
    s.commit("Read", op).unwrap();
    let d = s.develop_of(id).unwrap();
    assert_ne!(d.profile.id, read.profile.id);
    assert_eq!(d.light.exposure, read.light.exposure, "the rest is read");
}

/// Synchronize Folder reads a sidecar by the same rule: one that says nothing new but another camera's folder profile is
/// no metadata update, since reading it changes nothing. Before, it was listed again at every synchronize.
#[test]
fn a_sidecar_with_another_cameras_folder_profile_is_no_update_to_synchronize() {
    let (root, src) = (temp_dir("sync-profile"), temp_dir("sync-photos"));
    fill(&root);
    let image = lightcraft_raster::Rgba8 { width: 24, height: 16, data: (0..24 * 16).map(|i| [(i % 24 * 9) as u8, 40, 90, 255]).collect() };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("a.png"), png).unwrap();
    let folder = src.to_string_lossy().to_string();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [folder]})).unwrap();
    let p = s.catalog.photos().next().unwrap().clone();
    let meta = raw_photo("NIKON CORPORATION", "NIKON Z 8").meta;
    s.catalog.apply(lightcraft_catalog::Op::SetMeta { id: p.id, meta: Box::new(meta) }).unwrap();
    let mut read = (*p.develop).clone();
    read.profile.id = folders(&root).snapshot.for_camera("SONY ILCE-7M4", DEFAULT)[0].id();
    let xmp = lightcraft_meta::write_xmp(&Default::default(), Some(&serde_json::to_string(&read).unwrap()));
    std::fs::write(src.join("a.xmp"), xmp).unwrap();
    // (a minute ahead, so it is newer than the import whatever the clock's resolution)
    let ahead = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(src.join("a.xmp")).unwrap().set_modified(ahead).unwrap();
    let updates = |s: &mut Session| s.execute("folder.scanChanges", &json!({"path": folder})).unwrap()["metadata"].as_array().unwrap().len();
    assert_eq!(updates(&mut s), 1, "a profile no folder has says nothing of its camera");
    s.media.dcp_folders = folders(&root);
    assert_eq!(updates(&mut s), 0);
}

/// An import measures the negatives it converts, and works out the Auto white balance of its photos, on the source the
/// photo renders from: decoded with the folder profile its preset names, or with its camera's automatic one. Before, the
/// worker knew the imported profiles only, so a measurement of another decode was stored and the Auto was dropped.
#[test]
fn an_import_reads_its_photos_with_the_folder_profile_they_render_with() {
    let camera = lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-7M4".into()), ..Default::default() };
    let data: Vec<u16> = (0..96 * 64).map(|i| 300 + ((i % 96) * 90 + (i / 96) * 70) as u16).collect();
    let bytes = crate::tests_xmp::synthetic_dng_of(96, 64, "RGGB", data, None, camera);
    for chosen in [true, false] {
        for negative in [true, false] {
            let what = format!("chosen: {chosen}, negative: {negative}");
            let (root, src) = (temp_dir("import-decode"), temp_dir("import-decode-src"));
            fill(&root);
            let raw = src.join("one.arw");
            std::fs::write(&raw, &bytes).unwrap();
            let mut s = Session::new().with_fs();
            s.media.dcp_folders = folders(&root);
            let mut settings = json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}});
            if negative {
                settings["negative"] = json!({"enabled": true});
            }
            if chosen {
                let neutral = s.media.dcp_folders.snapshot.index.entries.iter().find(|e| e.name == "Neutral").unwrap().id();
                settings["profile"] = json!({"id": neutral});
            }
            let preset = lightcraft_develop::Preset {
                id: "user.1.decode".into(),
                name: "Decode".into(),
                group: "User Presets".into(),
                settings,
                favorite: false,
                builtin: false,
            };
            let opts = crate::import::ImportOptions { preset: Some(preset), ..Default::default() };
            let report = crate::import::import_with(&mut s, &[raw.to_string_lossy().into_owned()], &opts).unwrap();
            assert!(report.failed.is_empty() && report.not_measured.is_empty(), "{what}: {report:?}");
            let p = s.catalog.photos().next().unwrap().clone();
            let (tag, _) = s.media.camera_profile_of(&p).unwrap_or_else(|| panic!("{what}: {} {} {}", p.format, p.meta.make, p.meta.camera));
            assert_eq!(tag.starts_with("auto:"), !chosen, "{what}: {tag}");
            // the Auto the photo gets when it is worked out on what it renders from
            let own = crate::tests::dcp::own_auto_with(&mut s, p.id, &p.develop);
            assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (own.temp, own.tint), "{what}");
            if negative {
                let imported = p.develop.negative.measured.expect("measured by the import");
                s.execute("library.select", &json!({"ids": [p.id.0], "active": p.id.0})).unwrap();
                s.execute("develop.negative", &json!({"measure": true})).unwrap();
                assert_eq!(s.develop_of(p.id).unwrap().negative.measured, Some(imported), "{what}: measured again by the command");
            }
        }
    }
}

#[test]
fn an_infrared_request_is_not_replaced_by_the_automatic_profile() {
    let root = temp_dir("auto-infrared");
    fill(&root);
    let mut s = Session::new().with_fs();
    s.media.dcp_folders = folders(&root);
    let file = root.join("IMG_0003.dng");
    std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let mut raw = (**s.catalog.photo(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap()).clone();
    raw.format = "NEF".into();
    raw.meta.camera = "NIKON CORPORATION NIKON Z 8".into();
    assert!(raw.fitted_look() && s.media.camera_profile_of(&raw).is_some(), "its camera's only profile");
    std::sync::Arc::make_mut(&mut raw.develop).infrared = true;
    assert!(s.media.camera_profile_of(&raw).is_none(), "any camera profile would turn the infrared look off");
    assert!(s.media.auto_camera_profile(&raw).is_none());
}
