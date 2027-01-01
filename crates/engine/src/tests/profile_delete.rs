//! Deleting imported profiles (issue #6347): what the confirmation stands for, whose files go, and a drag in progress.

use std::path::{Path, PathBuf};

use lightcraft_catalog::{FsStore, Store};
use serde_json::json;

use super::{TestDir, cube_profiles, dcp};
use crate::library::LibraryStores;
use crate::{EngineError, Session};

/// A `files` store whose `presets.json` can't be read, the rest coming from the library's folder.
struct PresetsUnreadable {
    inner: FsStore,
}

impl Store for PresetsUnreadable {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        if name == "presets.json" {
            return Err(std::io::Error::other("locked by another process"));
        }
        self.inner.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.inner.truncate(name, len)
    }
    fn describe(&self) -> String {
        "presets unreadable".into()
    }
}

/// Open the on-disk library at `lib` in a session whose `presets.json` can't be read.
fn open_with_unreadable_presets(lib: &Path) -> Session {
    let stores = LibraryStores {
        dir: lib.to_path_buf(),
        catalog: Box::new(FsStore::open(lib).unwrap()),
        files: Box::new(PresetsUnreadable { inner: FsStore::open(lib).unwrap() }),
        on_disk: true,
    };
    let mut s = Session::new();
    s.open_library_in(stores, false).unwrap();
    s
}

/// A library with the warm look imported, on its first photo, and one user preset using it.
fn library_with_profile_and_preset(tag: &str) -> (TestDir, String, PathBuf) {
    let src = TestDir::new(&format!("{tag}-src"));
    let lib = TestDir::new(&format!("{tag}-lib"));
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    let (id, _photo) = cube_profiles::import_on_first_photo(&mut s, &src, &cube_profiles::warm_cube(5, 1.3, 0.6));
    let copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == id).unwrap().file);
    assert!(copy.is_file(), "the library keeps a copy of the profile");
    let r = s.execute("preset.create", &json!({"name": "Profile User", "groups": ["profile"]})).unwrap();
    let pid = r["id"].as_str().unwrap().to_string();
    let preset = s.presets.iter().find(|p| p.id == pid).unwrap();
    assert_eq!(preset.settings["profile"]["id"], json!(id), "the preset uses the imported profile");
    s.close_library().unwrap();
    drop(s);
    let saved = std::fs::read_to_string(lib.join("presets.json")).unwrap();
    assert!(saved.contains(&id), "presets.json saved the preset naming the profile: {saved}");
    (lib, id, copy)
}

#[test]
fn stale_expect_does_not_delete_a_new_profile_with_the_same_id() {
    let src = TestDir::new("delete-stale-src");
    let lib = TestDir::new("delete-stale-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    let pack = src.join("Warm Regression Looks");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("warm.cube"), cube_profiles::warm_cube(5, 1.3, 0.6)).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let first_copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == id).unwrap().file);
    assert!(first_copy.is_file());

    let usage = s.execute("profile.usage", &json!({"id": id})).unwrap();
    assert_eq!(usage["presets"], json!([]), "setup: no preset uses it: {usage}");
    assert_eq!(usage["photos"], json!(0), "setup: no photo uses it: {usage}");
    let state = usage["state"].as_str().unwrap().to_string();

    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(s.lut_profiles.is_empty() && !first_copy.exists(), "setup: the unused profile was deleted");

    std::fs::write(pack.join("warm.cube"), cube_profiles::warm_cube(5, 1.1, 0.2)).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let new_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(new_id, id, "a new file in the same group with the same title gets the same id");
    let new_copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == id).unwrap().file);
    assert!(new_copy.is_file(), "setup: the new profile has its own copy");

    let r = s.execute("profile.deleteImported", &json!({"id": id, "expect": state}));
    let still_listed = s.lut_profiles.iter().any(|p| p.id == id);
    assert!(
        matches!(r, Err(EngineError::Changed(_))),
        "a stale state must be refused with Changed, got {r:?}; profile listed: {still_listed}, copy exists: {}",
        new_copy.is_file()
    );
    assert!(new_copy.is_file(), "the new profile's file stays");
    assert!(still_listed, "the new profile stays");
}

#[test]
fn unreadable_presets_refuse_usage_and_deleting() {
    let mut failures = Vec::new();
    // Without expect.
    {
        let (lib, id, copy) = library_with_profile_and_preset("delete-unread1");
        let mut s = open_with_unreadable_presets(&lib);
        let warnings = s.take_library_warnings();
        assert!(warnings.iter().any(|w| w.contains("presets.json") && w.contains("couldn't be read")), "setup: {warnings:?}");
        assert!(s.lut_profiles.iter().any(|p| p.id == id), "setup: profile listed");
        assert!(copy.is_file(), "setup: copy present");
        assert!(s.presets.iter().all(|p| p.builtin), "setup: the user preset from disk is not loaded");
        let usage = s.execute("profile.usage", &json!({"id": id}));
        if usage.is_ok() {
            failures.push(format!("profile.usage without expect returned {usage:?}"));
        }
        let deleted = s.execute("profile.deleteImported", &json!({"id": id}));
        if deleted.is_ok() {
            failures.push(format!("delete without expect returned {deleted:?}"));
        }
        if !s.lut_profiles.iter().any(|p| p.id == id) || !copy.is_file() {
            failures.push("the profile or its copy did not stay after delete without expect".into());
        }
    }
    // With the state the current session's usage gave (or a stand-in when usage is refused).
    {
        let (lib, id, copy) = library_with_profile_and_preset("delete-unread2");
        let mut s = open_with_unreadable_presets(&lib);
        let usage = s.execute("profile.usage", &json!({"id": id}));
        let state = usage.as_ref().ok().and_then(|u| u["state"].as_str()).map(str::to_string).unwrap_or_else(|| "0000000000000000".into());
        let deleted = s.execute("profile.deleteImported", &json!({"id": id, "expect": state}));
        if deleted.is_ok() {
            failures.push(format!("delete with expect returned {deleted:?} (usage was {usage:?})"));
        }
        if !s.lut_profiles.iter().any(|p| p.id == id) || !copy.is_file() {
            failures.push("the profile or its copy did not stay after delete with expect".into());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn cancelling_a_slider_preview_after_deleting_the_profile_restores_the_original_settings() {
    let (_src, _lib, mut s, id, photo) = cube_profiles::library_with_warm_look("delete-interact");
    let before = s.catalog.photo(photo).unwrap().develop.clone();
    let original_exposure = before.light.exposure;
    let preview_exposure = original_exposure + 0.75;
    assert_eq!(before.profile.id, id, "setup: the photo uses the profile");
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap()["interaction"].as_u64().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": preview_exposure, "interaction": serial})).unwrap();
    let live = s.catalog.photo(photo).unwrap().develop.clone();
    assert_eq!((live.light.exposure, live.profile.id.as_str()), (preview_exposure, id.as_str()), "setup: the preview is live");

    let deleted = s.execute("profile.deleteImported", &json!({"id": id}));
    assert!(deleted.is_ok(), "deleting the profile while a preview is live must work: {deleted:?}");
    let cancelled = s.execute("develop.cancelInteraction", &json!({"interaction": serial}));
    assert!(cancelled.is_ok(), "setup: cancelling the live interaction: {cancelled:?}");

    let after = s.catalog.photo(photo).unwrap().clone();
    let mut failures = Vec::new();
    if after.develop.profile.id != "lc.color" {
        failures.push(format!("the photo's profile after cancelling is {}", after.develop.profile.id));
    }
    if after.develop.light.exposure != original_exposure {
        failures.push(format!("the photo's exposure after cancelling is {}, expected {original_exposure}", after.develop.light.exposure));
    }
    for (i, step) in after.history.iter().enumerate() {
        if (step.settings.light.exposure - preview_exposure).abs() <= 1e-9 {
            failures.push(format!("history step {i} contains the preview exposure {preview_exposure}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn deleting_one_of_two_entries_sharing_a_file_keeps_the_file() {
    let mut failures = Vec::new();

    // Two camera profiles pointing at the same file in Profiles/.
    {
        let dir = TestDir::new("delete-shared-dcp");
        let (mut s, photo, dcp_id) = dcp::library_with_profile(&dir);
        let entry = s.dcp_profiles.iter().find(|p| p.id == dcp_id).unwrap().clone();
        let file = PathBuf::from(&entry.file);
        let mut second = entry.clone();
        second.id = "dcp:second".into();
        s.dcp_profiles.push(second);
        s.save_prefs().unwrap();
        assert_eq!(s.dcp_profiles.len(), 2, "setup: two camera profile entries");
        assert_ne!(s.dcp_profiles[0].id, s.dcp_profiles[1].id, "setup: different ids");
        assert_eq!(s.dcp_profiles[0].file, s.dcp_profiles[1].file, "setup: same file");
        assert!(file.is_file(), "setup: the shared file exists");

        s.execute("profile.deleteImported", &json!({"id": dcp_id})).unwrap();
        s.close_library().unwrap();
        drop(s);
        let mut again = Session::new().with_fs();
        again.open_library(dir.join("lib"), false).unwrap();
        if !file.is_file() {
            failures.push("DCP: the shared file is gone although another entry points at it".into());
        }
        if !again.dcp_profiles.iter().any(|p| p.id == "dcp:second") {
            failures.push("DCP: the other entry is no longer listed".into());
        }
        if !again.media.camera_profiles.contains_key("dcp:second") {
            failures.push("DCP: the other entry's profile is not loaded".into());
        }
        let r =
            again.execute("library.select", &json!({"ids": [photo.0]})).and_then(|_| again.execute("develop.profile", &json!({"id": "dcp:second"})));
        if let Err(e) = r {
            failures.push(format!("DCP: the other entry does not work: {e}"));
        }
    }

    // Two LUT profiles pointing at the same file in Profiles/.
    {
        let (_src, lib, mut s, lut_id, photo) = cube_profiles::library_with_warm_look("delete-shared-lut");
        let entry = s.lut_profiles.iter().find(|p| p.id == lut_id).unwrap().clone();
        let file = PathBuf::from(&entry.file);
        let mut second = entry.clone();
        second.id = "lut:second".into();
        second.name = "Second".into();
        s.lut_profiles.push(second);
        s.save_prefs().unwrap();
        assert_eq!(s.lut_profiles.len(), 2, "setup: two LUT entries");
        assert_eq!(s.lut_profiles[0].file, s.lut_profiles[1].file, "setup: same file");
        assert!(file.is_file(), "setup: the shared file exists");

        s.execute("profile.deleteImported", &json!({"id": lut_id})).unwrap();
        s.close_library().unwrap();
        drop(s);
        let mut again = Session::new().with_fs();
        again.open_library(&*lib, false).unwrap();
        if !file.is_file() {
            failures.push("LUT: the shared file is gone although another entry points at it".into());
        }
        if !again.lut_profiles.iter().any(|p| p.id == "lut:second") {
            failures.push("LUT: the other entry is no longer listed".into());
        }
        if again.media.imported_profiles.lut("lut:second").is_none() {
            failures.push("LUT: the other entry is not loaded".into());
        }
        let r =
            again.execute("library.select", &json!({"ids": [photo.0]})).and_then(|_| again.execute("develop.profile", &json!({"id": "lut:second"})));
        if let Err(e) = r {
            failures.push(format!("LUT: the other entry does not work: {e}"));
        }
    }

    // Deleting both LUT entries at once removes the shared file and reports no error.
    {
        let (_src, _lib, mut s, lut_id, _photo) = cube_profiles::library_with_warm_look("delete-shared-both");
        let entry = s.lut_profiles.iter().find(|p| p.id == lut_id).unwrap().clone();
        let file = PathBuf::from(&entry.file);
        let group = entry.group.clone();
        let mut second = entry.clone();
        second.id = "lut:second".into();
        second.name = "Second".into();
        s.lut_profiles.push(second);
        s.save_prefs().unwrap();
        assert_eq!(s.lut_profiles.len(), 2, "setup: two LUT entries in the group");
        assert_eq!(s.lut_profiles[0].file, s.lut_profiles[1].file, "setup: same file");
        assert!(s.lut_profiles.iter().all(|p| p.group == group), "setup: both in one group");
        assert!(file.is_file(), "setup: the shared file exists");
        let r = s.execute("profile.deleteGroup", &json!({"group": group}));
        if let Err(e) = r {
            failures.push(format!("both: deleting both entries failed: {e}"));
        }
        if !s.lut_profiles.is_empty() {
            failures.push("both: entries remain after deleting the group".into());
        }
        if file.exists() {
            failures.push("both: the shared file remains after deleting both entries".into());
        }
    }

    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn opening_a_library_keeps_a_foreign_deleted_file() {
    let lib = TestDir::new("delete-foreign");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    s.save_prefs().unwrap();
    s.close_library().unwrap();
    drop(s);
    assert!(lib.join("prefs.json").is_file(), "setup: the library has prefs.json so opening tidies Profiles/");
    let profiles = lib.join("Profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    let foreign = profiles.join("0123456789abcdef.deleted");
    std::fs::write(&foreign, b"not LightCraft's").unwrap();
    assert!(foreign.is_file(), "setup: the foreign file is in Profiles/");

    let mut again = Session::new().with_fs();
    again.open_library(&*lib, false).unwrap();
    assert!(foreign.is_file(), "a .deleted file not made by LightCraft must stay");
    assert_eq!(std::fs::read(&foreign).unwrap(), b"not LightCraft's");
}

// ---- Added review cases ----

/// A files store over `FsStore` that refuses writing `prefs.json` while `refuse` is set.
struct PrefsUnwritableStore {
    inner: FsStore,
    refuse: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Store for PrefsUnwritableStore {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.inner.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name == "prefs.json" && self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("prefs.json refuses writes (test)"));
        }
        self.inner.write_atomic(name, data)
    }
    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
        if name == "prefs.json" && self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("prefs.json refuses writes (test)"));
        }
        self.inner.write_atomic_with(name, fill)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.inner.truncate(name, len)
    }
    fn describe(&self) -> String {
        "prefs.json refusing writes".into()
    }
    fn has_folder(&mut self, name: &str) -> std::io::Result<bool> {
        self.inner.has_folder(name)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
    fn unwritten(&self) -> Option<(usize, String)> {
        self.inner.unwritten()
    }
    fn appends_in_place(&self) -> bool {
        self.inner.appends_in_place()
    }
    fn keeps_replaced_formats(&self) -> bool {
        self.inner.keeps_replaced_formats()
    }
}

#[test]
fn stale_state_does_not_delete_a_new_camera_profile_with_the_same_id() {
    let dir = TestDir::new("delete-a2");
    let (mut s, photo, dcp_id) = dcp::library_with_profile(&dir);
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    let old_copy = PathBuf::from(&s.dcp_profiles.iter().find(|p| p.id == dcp_id).unwrap().file);
    assert!(s.dcp_profiles.iter().any(|p| p.id == dcp_id), "setup: camera profile listed");
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, "lc.color", "setup: the photo does not use it");
    assert!(old_copy.is_file(), "setup: the old copy exists");
    let old_bytes = std::fs::read(&old_copy).unwrap();
    let usage = s.execute("profile.usage", &json!({"id": dcp_id})).unwrap();
    assert_eq!(usage["presets"], json!([]), "setup: no preset uses it: {usage}");
    assert_eq!(usage["photos"], json!(0), "setup: no photo uses it: {usage}");
    let state = usage["state"].as_str().unwrap().to_string();

    s.execute("profile.deleteImported", &json!({"id": dcp_id})).unwrap();
    assert!(s.dcp_profiles.is_empty() && !old_copy.exists(), "setup: the unused camera profile was deleted");

    let other_dir = dir.join("files").join("b");
    std::fs::create_dir_all(&other_dir).unwrap();
    let mut other = dcp::swapping_profile("Swap");
    other.color.color_matrix = [Some(lightcraft_raw::Mat3([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]])), None];
    std::fs::write(other_dir.join("Swap.dcp"), lightcraft_raw::dcp::write_dcp(&other).unwrap()).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [other_dir.join("Swap.dcp").to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"], json!([]), "setup: re-import worked: {r}");
    let new_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(new_id, dcp_id, "setup: the new camera profile gets the same id");
    let new_copy = PathBuf::from(&s.dcp_profiles.iter().find(|p| p.id == dcp_id).unwrap().file);
    assert!(new_copy.is_file(), "setup: the new copy exists");
    assert_ne!(std::fs::read(&new_copy).unwrap(), old_bytes, "setup: the new profile has different data");

    let r = s.execute("profile.deleteImported", &json!({"id": dcp_id, "expect": state}));
    assert!(
        matches!(r, Err(EngineError::Changed(_))),
        "a stale state must be refused with Changed, got {r:?}; listed: {}, copy: {}",
        s.dcp_profiles.iter().any(|p| p.id == dcp_id),
        new_copy.is_file()
    );
    assert!(s.dcp_profiles.iter().any(|p| p.id == dcp_id), "the new camera profile stays listed");
    assert!(new_copy.is_file(), "the new camera profile's copy stays");
}

#[test]
fn stale_state_from_another_library_does_not_delete_the_profile_in_this_library() {
    let src = TestDir::new("delete-a3-src");
    let pack = src.join("Warm Regression Looks");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("warm.cube"), cube_profiles::warm_cube(5, 1.3, 0.6)).unwrap();
    let (a, b) = (TestDir::new("delete-a3-a"), TestDir::new("delete-a3-b"));
    let mut ids = Vec::new();
    for lib in [&a, &b] {
        let mut s = Session::new().with_fs();
        s.open_library(&**lib, true).unwrap();
        let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
        assert_eq!(r["failed"], json!([]), "setup: import worked: {r}");
        ids.push(r["imported"][0]["id"].as_str().unwrap().to_string());
        s.close_library().unwrap();
    }
    let (a_lut, b_lut) = (ids[0].clone(), ids[1].clone());
    assert_eq!(a_lut, b_lut, "setup: both libraries have the same profile id");

    let mut s = Session::new().with_fs();
    s.open_library(&*a, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == a_lut), "setup: A lists the profile");
    let usage = s.execute("profile.usage", &json!({"id": a_lut})).unwrap();
    assert_eq!(usage["presets"], json!([]), "setup: no preset uses it in A: {usage}");
    assert_eq!(usage["photos"], json!(0), "setup: no photo uses it in A: {usage}");
    let state_a = usage["state"].as_str().unwrap().to_string();
    s.switch_library(&*b).unwrap();
    let b_copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == b_lut).unwrap().file);
    assert!(s.lut_profiles.iter().any(|p| p.id == b_lut), "setup: B lists the profile");
    assert!(b_copy.is_file(), "setup: B's copy exists");

    let r = s.execute("profile.deleteImported", &json!({"id": b_lut, "expect": state_a}));
    assert!(
        matches!(r, Err(EngineError::Changed(_))),
        "a state from another library must be refused with Changed, got {r:?}; B still lists it: {}, copy: {}",
        s.lut_profiles.iter().any(|p| p.id == b_lut),
        b_copy.is_file()
    );
    assert!(s.lut_profiles.iter().any(|p| p.id == b_lut), "B's profile stays listed");
    assert!(b_copy.is_file(), "B's profile copy stays");
}

#[test]
fn usage_and_deleting_go_by_the_saved_profile_not_the_previewed_one() {
    let (_src, _lib, mut s, id, photo) = cube_profiles::library_with_warm_look("delete-b1");
    let saved = s.catalog.photo(photo).unwrap().develop.clone();
    assert_eq!(saved.profile.id, id, "setup: the saved photo uses the imported profile");
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Profile"})).unwrap()["interaction"].as_u64().unwrap();
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100, "interaction": serial})).unwrap();
    let live = s.catalog.photo(photo).unwrap().develop.clone();
    assert_eq!(live.profile.id, "lc.color", "setup: the live preview shows lc.color");

    let usage = s.execute("profile.usage", &json!({"id": id})).unwrap();
    let mut failures = Vec::new();
    if usage["photos"] != json!(1) {
        failures.push(format!("profile.usage reports {} photos, expected 1: {usage}", usage["photos"]));
    }
    let deleted = s.execute("profile.deleteImported", &json!({"id": id}));
    if deleted.is_err() {
        failures.push(format!("deleting the profile during the preview failed: {deleted:?}"));
    }
    let cancelled = s.execute("develop.cancelInteraction", &json!({"interaction": serial}));
    if cancelled.is_err() {
        failures.push(format!("cancelling the interaction failed: {cancelled:?}"));
    }
    let after = s.catalog.photo(photo).unwrap().clone();
    if after.develop.profile.id == id {
        failures.push(format!("after cancelling, the photo still names the deleted profile `{id}`"));
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn previewing_the_deleted_profile_over_color_does_not_leave_it_on_the_photo_after_cancel_or_end() {
    let mut failures = Vec::new();
    for end_it in [false, true] {
        let (_src, _lib, mut s, id, photo) = cube_profiles::library_with_warm_look(if end_it { "delete-b2-end" } else { "delete-b2-cancel" });
        s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, "lc.color", "setup: the saved photo uses lc.color");
        let serial = s.execute("develop.beginInteraction", &json!({"label": "Profile"})).unwrap()["interaction"].as_u64().unwrap();
        s.execute("develop.profile", &json!({"id": id, "amount": 100, "interaction": serial})).unwrap();
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id, "setup: the live preview shows the imported profile");

        let deleted = s.execute("profile.deleteImported", &json!({"id": id}));
        if deleted.is_err() {
            failures.push(format!("{}: deleting the profile during the preview failed: {deleted:?}", if end_it { "end" } else { "cancel" }));
        }
        let finished = if end_it {
            s.execute("develop.endInteraction", &json!({"interaction": serial}))
        } else {
            s.execute("develop.cancelInteraction", &json!({"interaction": serial}))
        };
        if finished.is_err() {
            failures.push(format!("{}: finishing the interaction failed: {finished:?}", if end_it { "end" } else { "cancel" }));
        }
        let after = s.catalog.photo(photo).unwrap().clone();
        if after.develop.profile.id == id {
            failures.push(format!("{}: the photo still names the deleted profile `{id}`", if end_it { "end" } else { "cancel" }));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn a_drag_goes_on_after_the_profile_is_deleted_and_undo_comes_back_to_color() {
    let (_src, _lib, mut s, id, photo) = cube_profiles::library_with_warm_look("delete-b3");
    let before = s.catalog.photo(photo).unwrap().develop.clone();
    let original_exposure = before.light.exposure;
    let preview_exposure = original_exposure + 0.75;
    assert_eq!(before.profile.id, id, "setup: the photo uses the profile");
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap()["interaction"].as_u64().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": preview_exposure, "interaction": serial})).unwrap();
    let live = s.catalog.photo(photo).unwrap().develop.clone();
    assert_eq!((live.light.exposure, live.profile.id.as_str()), (preview_exposure, id.as_str()), "setup: the preview is live");

    let deleted = s.execute("profile.deleteImported", &json!({"id": id}));
    assert!(deleted.is_ok(), "setup: deleting the profile during the preview must work: {deleted:?}");
    let live = s.catalog.photo(photo).unwrap().develop.clone();
    assert_eq!((live.light.exposure, live.profile.id.as_str()), (preview_exposure, "lc.color"), "the drag's value stays on show");
    let ended = s.execute("develop.endInteraction", &json!({"interaction": serial}));
    assert!(ended.is_ok(), "setup: ending the interaction must work: {ended:?}");

    let after = s.catalog.photo(photo).unwrap().clone();
    let mut failures = Vec::new();
    if after.develop.profile.id != "lc.color" {
        failures.push(format!("after ending, the photo's profile is {}", after.develop.profile.id));
    }
    if (after.develop.light.exposure - preview_exposure).abs() > 1e-9 {
        failures.push(format!("after ending, the photo's exposure is {}, expected {preview_exposure}", after.develop.light.exposure));
    }
    let undone = s.execute("edit.undo", &json!({}));
    if let Err(e) = undone {
        failures.push(format!("undo failed: {e}"));
    } else {
        let restored = s.catalog.photo(photo).unwrap().clone();
        if restored.develop.profile.id != "lc.color" {
            failures.push(format!("after undo, the photo's profile is {}, expected lc.color", restored.develop.profile.id));
        }
        if (restored.develop.light.exposure - original_exposure).abs() > 1e-9 {
            failures.push(format!("after undo, the photo's exposure is {}, expected {original_exposure}", restored.develop.light.exposure));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn unwritable_prefs_makes_delete_fail_and_leaves_profile_copy_photo_and_preset_unchanged() {
    let (lib, id, copy) = library_with_profile_and_preset("delete-c2");
    let refuse = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stores = LibraryStores {
        dir: lib.to_path_buf(),
        catalog: Box::new(FsStore::open(&*lib).unwrap()),
        files: Box::new(PrefsUnwritableStore { inner: FsStore::open(&*lib).unwrap(), refuse: refuse.clone() }),
        on_disk: true,
    };
    let mut s = Session::new();
    s.open_library_in(stores, false).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let preset_id = s.presets.iter().find(|p| p.name == "Profile User" && !p.builtin).unwrap().id.clone();
    assert!(s.lut_profiles.iter().any(|p| p.id == id), "setup: the profile is listed");
    assert!(copy.is_file(), "setup: the copy exists");
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id, "setup: the photo uses the profile");
    assert_eq!(s.presets.iter().find(|p| p.id == preset_id).unwrap().settings["profile"]["id"], json!(id), "setup: the preset uses the profile");
    let copy_before = std::fs::read(&copy).unwrap();
    let prefs_before = std::fs::read(lib.join("prefs.json")).unwrap();

    refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    let result = s.execute("profile.deleteImported", &json!({"id": id}));
    let mut failures = Vec::new();
    if result.is_ok() {
        failures.push(format!("delete returned Ok while prefs.json could not be written: {result:?}"));
    }
    if !s.lut_profiles.iter().any(|p| p.id == id) {
        failures.push("the profile is no longer listed in memory".into());
    }
    if !copy.is_file() || std::fs::read(&copy).ok().as_deref() != Some(copy_before.as_slice()) {
        failures.push("the profile copy changed or is gone in memory state".into());
    }
    if s.catalog.photo(photo).unwrap().develop.profile.id != id {
        failures.push("the photo changed its profile in memory".into());
    }
    if s.presets.iter().find(|p| p.id == preset_id).unwrap().settings["profile"]["id"] != json!(id) {
        failures.push("the preset changed its profile in memory".into());
    }
    if std::fs::read(lib.join("prefs.json")).ok().as_deref() != Some(prefs_before.as_slice()) {
        failures.push("prefs.json changed on disk".into());
    }
    drop(s);

    let mut again = Session::new().with_fs();
    again.open_library(&*lib, false).unwrap();
    let photo_again = again.catalog.photos().next().unwrap().id;
    if !again.lut_profiles.iter().any(|p| p.id == id) {
        failures.push("the profile is gone after reopening".into());
    }
    if !copy.is_file() || std::fs::read(&copy).ok().as_deref() != Some(copy_before.as_slice()) {
        failures.push("the copy changed or is gone after reopening".into());
    }
    if again.catalog.photo(photo_again).unwrap().develop.profile.id != id {
        failures.push(format!("after reopening the photo's profile is {}", again.catalog.photo(photo_again).unwrap().develop.profile.id));
    }
    let reopened_preset = again.presets.iter().find(|p| p.id == preset_id).map(|p| p.settings["profile"]["id"].clone());
    if reopened_preset != Some(json!(id)) {
        failures.push(format!("after reopening the preset's profile is {reopened_preset:?}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

/// A file that can't go keeps its profile, and the message says that the file is why, without naming the library's folders.
#[test]
fn a_file_that_cannot_be_deleted_is_named_as_the_reason() {
    let (_src, lib, mut s, id, photo) = cube_profiles::library_with_warm_look("delete-stuck-file");
    let copy = PathBuf::from(&s.lut_profiles[0].file);
    // a folder in the copy's place: removing it as a file fails (as a file in use does)
    std::fs::remove_file(&copy).unwrap();
    std::fs::create_dir_all(&copy).unwrap();
    let said = s.execute("profile.deleteImported", &json!({"id": id})).unwrap_err().to_string();
    assert!(said.contains("The file of the profile “Warm Regression” couldn't be deleted"), "{said}");
    assert!(!said.contains(&*lib.to_string_lossy()), "{said}");
    assert!(s.lut_profiles.iter().any(|p| p.id == id));
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id);
}

/// What a deletion notes about the copies it removes doesn't stay in prefs.json once they are gone.
#[test]
fn a_finished_deletion_leaves_no_note_of_its_files() {
    let (_src, lib, mut s, id, _) = cube_profiles::library_with_warm_look("delete-note");
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(s.profile_copies_going.is_empty());
    s.save_prefs().unwrap();
    assert!(!std::fs::read_to_string(lib.join("prefs.json")).unwrap().contains(".deleted"));
}

/// A library with one imported profile, LUT or camera; its id and the library's copy of its file.
fn library_with_one(camera: bool, tag: &str) -> (TestDir, Session, String, PathBuf) {
    let dir = TestDir::new(tag);
    if camera {
        let (s, _, id) = dcp::library_with_profile(&dir);
        let copy = PathBuf::from(&s.dcp_profiles[0].file);
        return (dir, s, id, copy);
    }
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), true).unwrap();
    let (id, _) = cube_profiles::import_on_first_photo(&mut s, &dir, &cube_profiles::warm_cube(5, 1.3, 0.6));
    let copy = PathBuf::from(&s.lut_profiles[0].file);
    (dir, s, id, copy)
}

/// What is in the place of a profile's copy is read only when a profile could be loaded from it: a named pipe, which has
/// no end to read to, holds up neither the question nor the deletion.
#[cfg(unix)]
#[test]
fn a_pipe_in_the_place_of_a_profile_does_not_hold_up_deleting_it() {
    for camera in [false, true] {
        for command in ["profile.deleteImported", if camera { "profile.deleteCamera" } else { "profile.deleteGroup" }] {
            let (_dir, mut s, id, copy) = library_with_one(camera, "delete-pipe");
            std::fs::remove_file(&copy).unwrap();
            if !std::process::Command::new("mkfifo").arg(&copy).status().is_ok_and(|s| s.success()) {
                lightcraft_testkit::skip!(System, "no mkfifo");
            }
            let mut params = json!({"id": id});
            if command == "profile.deleteGroup" {
                params = json!({"group": s.lut_profiles[0].group});
            }
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let usage = s.execute("profile.usage", &params).unwrap();
                params["expect"] = usage["state"].clone();
                let r = s.execute(command, &params).map(|_| s.profile_info(&id).is_none());
                let _ = tx.send(r.map_err(|e| e.to_string()));
            });
            let r = rx.recv_timeout(std::time::Duration::from_secs(60));
            assert_eq!(r, Ok(Ok(true)), "{command}, camera profile: {camera}");
            assert!(std::fs::symlink_metadata(&copy).is_err(), "{command}: the pipe is gone with the profile");
        }
    }
}

/// A file larger than any profile can be isn't read into memory to ask about it: it counts as one that can't be read.
#[test]
fn a_file_too_large_for_a_profile_is_not_read_to_ask_about_deleting_it() {
    for camera in [false, true] {
        let (_dir, mut s, id, copy) = library_with_one(camera, "delete-oversized");
        let mut state = || s.execute("profile.usage", &json!({"id": id})).unwrap()["state"].clone();
        let whole = state();
        std::fs::File::create(&copy).unwrap().set_len((1 << 30) + 1).unwrap();
        let oversized = state();
        std::fs::remove_file(&copy).unwrap();
        assert_eq!(oversized, state(), "camera profile: {camera}: as when there is no file");
        assert_ne!(oversized, whole, "camera profile: {camera}: another file is another state");
    }
}
