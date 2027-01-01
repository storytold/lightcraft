//! A preset imported from an XMP file names its profile by name and group (issue #6264). Once it resolves to an
//! imported profile it keeps that profile's content fingerprint, so it keeps the profile when the profile is
//! renamed, moved to another group or has its group renamed, also in a library that resolved it before
//! fingerprints were kept, and it finds the same file imported under another name in another library.

use std::path::Path;

use serde_json::{Value, json};

use crate::Session;
use crate::tests::TestDir;

/// A 2-point `.cube` table that scales red by `red`.
fn cube(red: f32) -> String {
    let mut c = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                c.push_str(&format!("{} {g} {b}\n", r as f32 * red));
            }
        }
    }
    c
}

/// `text` as `dir/folder/name`, the folder made.
fn write(dir: &Path, folder: &str, name: &str, text: &str) -> String {
    let d = dir.join(folder);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(name), text).unwrap();
    d.join(name).to_string_lossy().to_string()
}

/// The folder of the file `f` (importing a folder gives its profiles its name as group).
fn folder(f: &str) -> String {
    Path::new(f).parent().unwrap().to_string_lossy().to_string()
}

/// A preset naming the profile `Portra` of group `Pack B` (no UUID, as for a `.cube` profile).
const PRESET: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:PresetType="Normal" crs:Exposure2012="+0.10">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Portra preset</rdf:li></rdf:Alt></crs:Name>
  <crs:Look><rdf:Description crs:Name="Portra" crs:Amount="0.8">
   <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Pack B</rdf:li></rdf:Alt></crs:Group>
  </rdf:Description></crs:Look>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#;

/// The profile id the preset applies (`None`: none).
fn applied(s: &Session) -> Option<Value> {
    applied_by(s, "Portra preset")
}

/// The profile id the preset `name` applies (`None`: none).
fn applied_by(s: &Session, name: &str) -> Option<Value> {
    s.presets.iter().find(|p| p.name == name).and_then(|p| p.settings["profile"].get("id").cloned())
}

/// `s` saved and closed, and its library opened again in a new session.
fn reopen(mut s: Session, lib: &Path) -> Session {
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(lib, false).unwrap();
    s
}

/// The id of the imported profile `name` of `group`.
fn id_of(s: &Session, name: &str, group: &str) -> String {
    s.lut_profiles.iter().find(|p| p.name == name && p.group == group).map(|p| p.id.clone()).unwrap()
}

#[test]
fn an_xmp_preset_keeps_its_profile_when_the_profile_is_renamed_or_moved() {
    let src = TestDir::new("refs-src");
    let lib = TestDir::new("refs-lib");
    // a namesake in another pack, so a lost reference shows as the wrong profile, not only as none
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&a), folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(ours)), "resolved by name and group");

    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "renamed");
    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra"})).unwrap();
    s.execute("profile.moveImported", &json!({"id": ours, "group": "Pack C"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "moved to another group");
    s.execute("profile.renameGroup", &json!({"group": "Pack C", "name": "Pack D"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "its group renamed");

    // a library whose preset was resolved before references kept a fingerprint: it gets one when the library opens
    s.execute("profile.moveImported", &json!({"id": ours, "group": "Pack B"})).unwrap();
    for p in s.presets.iter_mut().filter(|p| p.name == "Portra preset") {
        if let Some(look) = p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut) {
            look.remove("fingerprint");
        }
    }
    let mut s = reopen(s, &lib);
    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "renamed after the library opened");
    // (the fingerprint it got on opening was saved)
    let mut s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(ours)), "and still after a restart");

    // another library, where the same file has another name: the exported preset finds it there
    let exported = src.join("portra.lcpreset");
    s.execute("preset.export", &json!({"path": exported.to_string_lossy()})).unwrap();
    let other = write(&src, "Film", "My Film.cube", &std::fs::read_to_string(&b).unwrap());
    let mut t = Session::with_demo();
    t.execute("profile.import", &json!({"paths": [folder(&other)]})).unwrap();
    t.execute("preset.import", &json!({"paths": [exported.to_string_lossy()]})).unwrap();
    assert_eq!(applied(&t), Some(json!(id_of(&t, "My Film", "Film"))), "the same file under another name");

    // a profile list that can't be read leaves the presets' profiles as they are
    s.close_library().unwrap();
    drop(s);
    std::fs::write(lib.join("prefs.json"), "not a profile list").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "a damaged prefs.json");
}

/// A `.cube` profile whose library copy is gone is not loaded: a preset that resolved to it finds a loaded profile of the
/// same file instead, though that one has another name.
#[test]
fn a_profile_that_is_not_loaded_does_not_keep_a_presets_fingerprint() {
    let src = TestDir::new("refs-gonesrc");
    let lib = TestDir::new("refs-gonelib");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    let pack = folder(&b);
    s.execute("profile.import", &json!({"paths": [&pack]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    let gone = id_of(&s, "Portra", "Pack B");
    s.execute("profile.renameImported", &json!({"id": gone, "name": "Portra Warm"})).unwrap();
    let copy = s.lut_profiles.iter().find(|p| p.id == gone).map(|p| p.file.clone()).unwrap();
    std::fs::remove_file(&copy).unwrap();
    let mut s = reopen(s, &lib);
    s.execute("profile.import", &json!({"paths": [&pack]})).unwrap();
    let again = id_of(&s, "Portra", "Pack B");
    assert_ne!(again, gone, "imported again under a new id");
    assert_eq!(applied(&s), Some(json!(again)), "the loaded profile of the same file");
    // the profile deleted, the same preset imported again is the one already there (which keeps its fingerprint)
    s.execute("profile.deleteImported", &json!({"id": again})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    assert_eq!(s.presets.iter().filter(|p| p.name == "Portra preset").count(), 1, "not added twice");
    s.execute("profile.import", &json!({"paths": [&pack]})).unwrap();
    let again = id_of(&s, "Portra", "Pack B");
    // nor does a copy that is read but holds no LUT
    let copy = s.lut_profiles.iter().find(|p| p.id == again).map(|p| p.file.clone()).unwrap();
    std::fs::write(&copy, "not a LUT").unwrap();
    let s = reopen(s, &lib);
    assert_eq!(digest_of(&s, &again), None, "no LUT, no fingerprint");
}

/// A rename that can't be saved leaves the presets as they were: a preset that found the profile under its new name
/// (and kept its fingerprint) no longer applies it once the old name is back.
#[test]
fn a_rename_that_cannot_be_saved_does_not_bind_a_preset() {
    let src = TestDir::new("refs-unsaved-src");
    let lib = TestDir::new("refs-unsaved-lib");
    let other = write(&src, "Pack B", "Other.cube", &cube(0.7));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&other)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    assert_eq!(applied(&s), None, "no profile has its name");
    // (prefs.json as a folder with something in it: it can't be replaced)
    let prefs = lib.join("prefs.json");
    std::fs::remove_file(&prefs).unwrap();
    std::fs::create_dir_all(prefs.join("in the way")).unwrap();
    let id = id_of(&s, "Other", "Pack B");
    let r = s.execute("profile.renameImported", &json!({"id": id, "name": "Portra"}));
    assert!(r.is_err(), "the save failed: {r:?}");
    assert_eq!(applied(&s), None, "the preset as it was");
}

/// A profile read from XMP without a UUID, imported again in a new version (the same name and group), keeps its id;
/// a preset that applied it follows the new file, so it still finds it after a rename and a restart. Before, it kept
/// the old file's fingerprint, which no profile has, and once renamed neither that nor the name found it. It also
/// takes the new version's Amount rule.
#[test]
fn a_preset_follows_a_new_version_of_its_profile_past_a_rename() {
    let src = TestDir::new("refs-version-src");
    let lib = TestDir::new("refs-version-lib");
    let version =
        |contrast: &str| crate::tests::look_profiles::look_xmp("Portra", Some("Pack B"), "", &format!(r#"crs:Contrast2012="{contrast}""#), None);
    // the first version without an Amount (it applies fully), the new one with
    let fixed = version("+10").replace(r#"crs:SupportsAmount="True""#, r#"crs:SupportsAmount="False""#);
    let v1 = write(&src, "v1", "Portra.xmp", &fixed);
    let v2 = write(&src, "v2", "Portra.xmp", &version("+40"));
    let amount = |s: &Session| s.presets.iter().find(|p| p.name == "Portra preset").and_then(|p| p.settings["profile"].get("amount").cloned());
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let id = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(id)), "resolved by name and group");
    let full = amount(&s);
    s.execute("profile.import", &json!({"paths": [v2]})).unwrap();
    assert_eq!(id_of(&s, "Portra", "Pack B"), id, "the new version keeps the id");
    assert_ne!(amount(&s), full, "the preset's own Amount, now that the profile has one");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Warm"})).unwrap();
    assert_eq!(applied(&s), Some(json!(id)), "renamed after the new version");
    let s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(id)), "and after a restart");
}

/// The same XMP preset imported again after its profile was deleted and imported anew in a changed version (the same
/// name and group) is still one preset: both copies apply the same profile, though the stored one keeps the old
/// file's fingerprint and the new one the new file's.
#[test]
fn a_preset_imported_again_after_its_profile_changed_is_not_added_twice() {
    let src = TestDir::new("refs-again-src");
    let lib = TestDir::new("refs-again-lib");
    let v1 = write(&src, "Pack B", "Portra.cube", &cube(0.5));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&v1)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", "Pack B")})).unwrap();
    std::fs::write(&v1, cube(0.9)).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&v1)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack B"))), "the stored preset finds the new version by name");
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    assert_eq!(s.presets.iter().filter(|p| p.name == "Portra preset").count(), 1, "imported once");
}

/// The same XMP preset imported again after its profile was renamed is still one preset, though its new copy doesn't
/// find the profile by name, or finds a namesake in another pack; one that differs is added.
#[test]
fn a_preset_imported_again_after_its_profile_was_renamed_is_not_added_twice() {
    let src = TestDir::new("refs-again-renamed");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let namesake = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let differs = write(&src, "Presets", "other.xmp", &PRESET.replace("+0.10", "+0.20"));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    let id = id_of(&s, "Portra", "Pack B");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Warm"})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    let count = |s: &Session| s.presets.iter().filter(|p| p.name == "Portra preset").count();
    assert_eq!((count(&s), applied(&s)), (1, Some(json!(id))), "imported once, and it keeps its profile");
    s.execute("profile.import", &json!({"paths": [folder(&namesake)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
    assert_eq!((count(&s), applied(&s)), (1, Some(json!(id))), "also with a namesake to take");
    s.execute("preset.import", &json!({"paths": [&differs]})).unwrap();
    assert_eq!(count(&s), 2, "another exposure is another preset");
}

/// While the pack a preset names isn't imported, a profile of the same name in another pack only stands in for it: the
/// preset keeps it through a rename, switches to its own pack's profile once that is imported, and follows that one.
#[test]
fn a_namesake_in_another_pack_only_stands_in_for_a_presets_profile() {
    let src = TestDir::new("refs-standin-src");
    let lib = TestDir::new("refs-standin-lib");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&a)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let other = id_of(&s, "Portra", "Pack A");
    assert_eq!(applied(&s), Some(json!(other)), "the namesake stands in");
    s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
    assert_eq!(applied(&s), Some(json!(other)), "the stand-in renamed");
    // (also after the library opened again, which resolves the references anew)
    let mut s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(other)), "and after a restart");
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(ours)), "the pack it names is imported");
    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "renamed");
}

/// When a stand-in is deleted and another one fills in, the preset keeps that one through a rename, but goes back to the
/// first when its file is imported again under another name, and still takes its own pack's profile over both.
#[test]
fn a_deleted_stand_in_is_found_again_after_another_filled_in() {
    let src = TestDir::new("refs-standins-src");
    let lib = TestDir::new("refs-standins-lib");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let again = write(&src, "Pack D", "Found.cube", &cube(0.5));
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&a)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let first = id_of(&s, "Portra", "Pack A");
    s.execute("profile.deleteImported", &json!({"id": first})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&c)]})).unwrap();
    let second = id_of(&s, "Portra", "Pack C");
    assert_eq!(applied(&s), Some(json!(second)), "another namesake fills in");
    s.execute("profile.renameImported", &json!({"id": second, "name": "Portra Cold"})).unwrap();
    assert_eq!(applied(&s), Some(json!(second)), "renamed");
    let mut s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(second)), "and after a restart");
    s.execute("profile.import", &json!({"paths": [folder(&again)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Found", "Pack D"))), "the first one's file is back");
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack B"))), "the pack it names is imported");
}

/// A preset exported while a second stand-in fills in goes by that one's file in another library: a profile that only
/// has its id there isn't taken, not even while that one's file can't be read (a preset of that library keeps it).
/// In its own library it still is the preset it was exported from.
#[test]
fn an_exported_stand_in_is_not_another_librarys_profile_with_its_id() {
    let src = TestDir::new("refs-same-id-src");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let same_id = write(&src.join("other"), "Pack C", "Portra.cube", &cube(0.3));
    let local = write(&src, "Presets", "local.xmp", &PRESET.replace("Portra preset", "Local preset"));
    let again = write(&src, "Pack D", "Found.cube", &cube(0.7));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&a)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", "Pack A")})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&c)]})).unwrap();
    let second = id_of(&s, "Portra", "Pack C");
    s.execute("profile.renameImported", &json!({"id": second, "name": "Portra Cold"})).unwrap();
    let exported = src.join("portra.lcpreset");
    s.execute("preset.export", &json!({"path": exported.to_string_lossy()})).unwrap();
    let r = s.execute("preset.import", &json!({"paths": [exported.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"], json!([]), "not added twice");

    let lib = TestDir::new("refs-same-id-lib");
    let mut t = Session::new().with_fs();
    t.open_library(&*lib, true).unwrap();
    t.execute("profile.import", &json!({"paths": [folder(&same_id)]})).unwrap();
    assert_eq!(id_of(&t, "Portra", "Pack C"), second, "another profile has the id here");
    t.execute("preset.import", &json!({"paths": [local]})).unwrap();
    t.execute("profile.renameImported", &json!({"id": second, "name": "Mine"})).unwrap();
    let copy = t.lut_profiles.iter().find(|p| p.id == second).map(|p| p.file.clone()).unwrap();
    let away = src.join("away.cube");
    std::fs::rename(&copy, &away).unwrap();
    let mut t = reopen(t, &lib);
    assert_eq!(digest_of(&t, &second), None, "its file isn't read");
    t.execute("preset.import", &json!({"paths": [exported.to_string_lossy()]})).unwrap();
    assert_eq!(applied(&t), None, "it isn't the preset's");
    assert_eq!(applied_by(&t, "Local preset"), Some(json!(second)), "this library's own preset keeps it");
    let t = reopen(t, &lib);
    assert_eq!(applied(&t), None, "nor after a restart");
    std::fs::rename(&away, &copy).unwrap();
    let mut t = reopen(t, &lib);
    assert_eq!(applied(&t), None, "nor once the file is back");
    t.execute("profile.import", &json!({"paths": [folder(&again)]})).unwrap();
    assert_eq!(applied(&t), Some(json!(id_of(&t, "Found", "Pack D"))), "the stand-in's file, under another name");
}

/// A namesake that fills in for a deleted profile is kept like that one was: through a rename, and found again by its
/// file. The profile the preset names still takes its place, also when its file is another one now.
#[test]
fn a_namesake_filling_in_for_a_deleted_profile_is_kept_through_a_rename() {
    let src = TestDir::new("refs-fills-in-src");
    let lib = TestDir::new("refs-fills-in-lib");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let again = write(&src, "Pack D", "Found.cube", &cube(0.7));
    let newer = write(&src.join("newer"), "Pack B", "Portra.cube", &cube(0.8));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", "Pack B")})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&c)]})).unwrap();
    let other = id_of(&s, "Portra", "Pack C");
    assert_eq!(applied(&s), Some(json!(other)), "a namesake fills in");
    s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
    let mut s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(other)), "renamed, and after a restart");
    s.execute("profile.deleteImported", &json!({"id": other})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&again)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Found", "Pack D"))), "deleted, and its file imported under another name");
    s.execute("profile.import", &json!({"paths": [folder(&newer)]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(ours)), "a new file of the profile it names");
    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
    assert_eq!(applied(&s), Some(json!(ours)), "renamed too");
}

/// A preset follows a new version of a profile that fills in for its own, too, also when that one has another name.
#[test]
fn a_preset_follows_a_new_version_of_a_namesake_filling_in() {
    let src = TestDir::new("refs-fills-in-version");
    let version = |name: &str, contrast: &str| {
        crate::tests::look_profiles::look_xmp(name, Some("Pack C"), "0c0c", &format!(r#"crs:Contrast2012="{contrast}""#), None)
    };
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let v1 = write(&src, "v1", "Portra.xmp", &version("Portra", "+10"));
    let v2 = write(&src, "v2", "Portra.xmp", &version("Portra 2", "+40"));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", "Pack B")})).unwrap();
    s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    let id = id_of(&s, "Portra", "Pack C");
    assert_eq!(applied(&s), Some(json!(id)), "a namesake fills in");
    s.execute("profile.import", &json!({"paths": [v2]})).unwrap();
    assert_eq!(id_of(&s, "Portra 2", "Pack C"), id, "the new version keeps the id");
    assert_eq!(applied(&s), Some(json!(id)));
}

/// A stand-in whose file can't be read when the library opens stays: another profile of the name the preset asks for
/// doesn't take its place (nor its fingerprint, which would keep the preset there once the file is back).
#[test]
fn a_stand_in_that_cannot_be_read_on_opening_is_kept() {
    let src = TestDir::new("refs-unread-src");
    let lib = TestDir::new("refs-unread-lib");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&a)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let id = id_of(&s, "Portra", "Pack A");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Cold"})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&c)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id)), "the stand-in it has");
    let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
    let away = src.join("away.cube");
    std::fs::rename(&copy, &away).unwrap();
    let mut s = reopen(s, &lib);
    assert_eq!(digest_of(&s, &id), None, "its file isn't read");
    assert_eq!(applied(&s), Some(json!(id)), "kept meanwhile");
    let other = write(&src, "Pack D", "Other.cube", &cube(0.2));
    s.execute("profile.import", &json!({"paths": [folder(&other)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id)), "also when another profile is imported");
    std::fs::rename(&away, &copy).unwrap();
    assert_eq!(applied(&reopen(s, &lib)), Some(json!(id)), "and once the file is back");
}

/// The digest of profile `id`'s file (`None`: not known).
fn digest_of(s: &Session, id: &str) -> Option<u128> {
    s.lut_profiles.iter().find(|p| p.id == id).and_then(|p| p.digest)
}

/// Set (`None`: remove) the saved digest of profile `id` in the saved preferences `prefs`.
fn set_digest(prefs: &mut Value, id: &str, digest: Option<Value>) {
    let list = prefs["lutProfiles"].as_array_mut().expect("a profile list");
    let p = list.iter_mut().find(|p| p["id"] == id).and_then(Value::as_object_mut).expect("the profile");
    match digest {
        Some(d) => p.insert("digest".into(), d),
        None => p.remove("digest"),
    };
}

/// A profile read from XMP has the same fingerprint after the library opens again (read from the library's copy) and
/// in another library (the same file imported there), so a preset's reference to it keeps working in both.
#[test]
fn a_profile_files_fingerprint_is_the_same_after_a_restart_and_in_another_library() {
    let src = TestDir::new("refs-xmpsrc");
    let lib = TestDir::new("refs-xmplib");
    let xmp = crate::tests::look_profiles::look_xmp("Fingerprinted", Some("Print Pack"), "F1F2", r#"crs:Contrast2012="+20""#, None);
    let f = write(&src, "Looks", "fingerprinted.xmp", &xmp);
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [&f]})).unwrap();
    let id = id_of(&s, "Fingerprinted", "Print Pack");
    let imported = digest_of(&s, &id);
    assert!(imported.is_some(), "made at import");
    let mut s = reopen(s, &lib);
    assert_eq!(digest_of(&s, &id), imported, "kept in the list");
    let hex = imported.map(|d| lightcraft_preview::Hash128(d).to_string()).unwrap_or_default();
    assert!(std::fs::read_to_string(lib.join("prefs.json")).unwrap().contains(&hex), "saved");
    // a list saved before profiles kept their file's digest, or with one that isn't a digest: made from the library's
    // copy
    // (and a saved path outside the library, or a link in its profiles folder to a file elsewhere, is not read for a
    // digest)
    #[cfg(unix)]
    let linked = {
        let link = lib.join("Profiles").join("linked.xmp");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        Some((None, Some(link.to_string_lossy().to_string()), None))
    };
    #[cfg(not(unix))]
    let linked = None;
    let cases = [(None, None, imported), (Some(json!("not a digest")), None, imported), (None, Some(f.clone()), None)];
    for (kept, file, expected) in cases.into_iter().chain(linked) {
        s.close_library().unwrap();
        drop(s);
        let prefs = lib.join("prefs.json");
        let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
        set_digest(&mut saved, &id, kept.clone());
        if let Some(file) = &file {
            let list = saved["lutProfiles"].as_array_mut().unwrap();
            list.iter_mut().find(|p| p["id"] == id.as_str()).unwrap()["file"] = json!(file);
        }
        std::fs::write(&prefs, saved.to_string()).unwrap();
        s = Session::new().with_fs();
        s.open_library(&*lib, false).unwrap();
        assert_eq!(digest_of(&s, &id), expected, "{kept:?} kept, file {file:?}");
    }
    drop(s);
    let mut t = Session::with_demo();
    t.execute("profile.import", &json!({"paths": [&f]})).unwrap();
    assert_eq!(digest_of(&t, &id_of(&t, "Fingerprinted", "Print Pack")), imported, "another library");
}

/// A profile whose colour table is read from the library's copy when the library opens has that copy's fingerprint,
/// also when the copy was changed outside LightCraft, and a preset that applies it follows, also after a rename. The
/// profile then is what that file says, as if it was imported. A damaged copy leaves the fingerprint it had.
#[test]
fn a_changed_library_copy_gives_the_profile_its_new_fingerprint() {
    let src = TestDir::new("refs-copy-src");
    let lib = TestDir::new("refs-copy-lib");
    let table = crate::tests::look_profiles::bw_table();
    let xmp = |contrast: &str| {
        // (the changed file has another Amount rule too)
        let settings = format!(r#"crs:Contrast2012="{contrast}""#);
        let text = crate::tests::look_profiles::look_xmp("Portra", Some("Pack B"), "", &settings, Some(&table));
        if contrast == "+40" { text.replace(r#"crs:SupportsAmount="True""#, r#"crs:SupportsAmount="False""#) } else { text }
    };
    // what the profile is when the file is imported afresh, in another library
    let imported = |contrast: &str| {
        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [write(&src, contrast, "portra.xmp", &xmp(contrast))]})).unwrap();
        s.lut_profiles[0].look.clone()
    };
    let look = |s: &Session| s.lut_profiles[0].look.clone();
    assert_ne!(imported("+20"), imported("+40"));
    let amount = |s: &Session| s.presets.iter().find(|p| p.name == "Portra preset").map(|p| p.settings["profile"]["amount"].clone());
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "Looks", "portra.xmp", &xmp("+20"))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let id = id_of(&s, "Portra", "Pack B");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Warm"})).unwrap();
    let before = digest_of(&s, &id);
    let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
    std::fs::write(&copy, "damaged").unwrap();
    let s = reopen(s, &lib);
    assert_eq!((digest_of(&s, &id), applied(&s)), (before, Some(json!(id))), "a damaged copy");
    std::fs::write(&copy, xmp("+40")).unwrap();
    let s = reopen(s, &lib);
    let changed = Some(crate::cmd::lut_profiles::file_digest(xmp("+40").as_bytes()));
    assert_eq!((digest_of(&s, &id), applied(&s)), (changed, Some(json!(id))), "a changed copy");
    assert_eq!((look(&s), amount(&s)), (imported("+40"), Some(json!(100.0))), "its settings and Amount rule too");
    assert_eq!(s.lut_profiles[0].name, "Portra Warm", "the user's name stays");
    let s = reopen(s, &lib);
    assert_eq!((digest_of(&s, &id), look(&s)), (changed, imported("+40")), "saved together");
    std::fs::write(&copy, xmp("+20")).unwrap();
    let s = reopen(s, &lib);
    assert_eq!((digest_of(&s, &id), applied(&s)), (before, Some(json!(id))), "the first one put back");
    assert_eq!((look(&s), amount(&s)), (imported("+20"), Some(json!(80.0))));
}

/// Two libraries import the same file, which has no UUID, as a new version of a profile of theirs: each keeps its own
/// UUID. A preset that names the one of the first library doesn't take the second's by the file they share, but does
/// take a profile of that file without a UUID.
#[test]
fn a_shared_file_does_not_bind_a_preset_to_a_profile_with_another_uuid() {
    let src = TestDir::new("refs-uuid-src");
    let look = |uuid: &str, contrast: &str| {
        let settings = format!(r#"crs:Contrast2012="{contrast}""#);
        crate::tests::look_profiles::look_xmp("Portra", Some("Pack B"), uuid, &settings, None)
    };
    let shared = write(&src, "Looks", "shared.xmp", &look("", "+40"));
    let library = |first: Option<&str>| {
        let mut s = Session::with_demo();
        if let Some(uuid) = first {
            let own = write(&src, "Looks", &format!("{uuid}.xmp"), &look(uuid, "+20"));
            s.execute("profile.import", &json!({"paths": [own]})).unwrap();
        }
        s.execute("profile.import", &json!({"paths": [&shared]})).unwrap();
        s
    };
    let named = PRESET.replace(r#"crs:Amount="0.8""#, r#"crs:Amount="0.8" crs:UUID="AAAA""#);
    let mut s = library(Some("AAAA"));
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", &named)]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(ours)));
    let exported = src.join("portra.lcpreset").to_string_lossy().to_string();
    s.execute("preset.export", &json!({"path": exported})).unwrap();

    for (uuid, takes) in [(Some("BBBB"), false), (None, true)] {
        let mut t = library(uuid);
        let id = id_of(&t, "Portra", "Pack B");
        assert_eq!(digest_of(&t, &id), digest_of(&s, &ours), "the same file");
        t.execute("profile.renameImported", &json!({"id": id, "name": "Mine"})).unwrap();
        t.execute("preset.import", &json!({"paths": [&exported]})).unwrap();
        assert_eq!(applied(&t), takes.then(|| json!(id)), "{uuid:?}");
    }
}

/// Presets that differ only in the file their profile was found by are all kept when they are imported before their
/// profiles, also after one that doesn't know its file, and also while another profile of that name fills in for all
/// of them: each finds its own profile once that is imported.
#[test]
fn presets_that_know_different_files_are_kept_beside_one_that_knows_none() {
    let src = TestDir::new("refs-unknown-src");
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    // the same preset exported from two libraries whose `Portra` of `Pack B` is a different file
    let exported = |file: &str, red: f32| {
        let profile = write(&src.join(file), "Pack B", "Portra.cube", &cube(red));
        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [folder(&profile)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
        let out = src.join(format!("{file}.lcpreset")).to_string_lossy().to_string();
        s.execute("preset.export", &json!({"path": out})).unwrap();
        out
    };
    let (one, two) = (exported("one", 0.5), exported("two", 0.9));
    let namesake = folder(&write(&src, "Pack C", "Portra.cube", &cube(0.7)));
    write(&src, "Film", "One.cube", &cube(0.5));
    let film = folder(&write(&src, "Film", "Two.cube", &cube(0.9)));
    for filled_in in [false, true] {
        let mut s = Session::with_demo();
        let stand_in = filled_in.then(|| {
            s.execute("profile.import", &json!({"paths": [&namesake]})).unwrap();
            json!(id_of(&s, "Portra", "Pack C"))
        });
        for path in [&preset, &one, &two, &preset, &one] {
            s.execute("preset.import", &json!({"paths": [path]})).unwrap();
        }
        let profiles = |s: &Session| -> Vec<Option<Value>> {
            s.presets.iter().filter(|p| p.name == "Portra preset").map(|p| p.settings["profile"].get("id").cloned()).collect()
        };
        assert_eq!(profiles(&s), vec![stand_in.clone(); 3], "each once, its own profile not imported yet");
        s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
        let ids = [stand_in, Some(json!(id_of(&s, "One", "Film"))), Some(json!(id_of(&s, "Two", "Film")))];
        assert_eq!(profiles(&s), ids, "each its own file");
    }
    // the file one of them knows fills in for the other
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&write(&src, "Pack E", "Portra.cube", &cube(0.5)))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&two]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&one]})).unwrap();
    s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
    let applied: Vec<_> = s.presets.iter().filter(|p| p.name == "Portra preset").map(|p| p.settings["profile"]["id"].clone()).collect();
    assert_eq!(applied, [json!(id_of(&s, "Two", "Film")), json!(id_of(&s, "Portra", "Pack E"))], "both are kept");
}

/// A library opened after another one lists its own presets: those of the library left don't stay with it, nor take
/// the place of one with the same id (resolving the references on opening would save them with it at once).
#[test]
fn a_library_opened_after_another_keeps_its_own_presets() {
    let src = TestDir::new("refs-switch-src");
    let (one, two, new) = (TestDir::new("refs-switch-one"), TestDir::new("refs-switch-two"), TestDir::new("refs-switch-new"));
    let profile = write(&src, "Pack B", "Portra.cube", &cube(0.5));
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let mut s = Session::new().with_fs();
    s.open_library(&*one, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&profile)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let ours = applied(&s);
    assert!(ours.is_some());
    let user = |s: &Session| -> Vec<(String, String)> { s.presets.iter().filter(|p| !p.builtin).map(|p| (p.id.clone(), p.name.clone())).collect() };
    // stars on a built-in preset and on a profile, which is also in the recent ones
    let builtin = s.presets.iter().find(|p| p.builtin).map(|p| p.id.clone()).unwrap();
    s.execute("preset.favorite", &json!({"id": builtin})).unwrap();
    s.execute("profile.favorite", &json!({"id": ours})).unwrap();
    s.execute("develop.profile", &json!({"id": ours})).unwrap();
    let stars = |s: &Session| (s.presets.iter().filter(|p| p.favorite).count(), s.profile_favorites.len(), s.profile_recent.len());
    assert_eq!(stars(&s), (1, 1, 1));
    s.open_library(&*new, true).unwrap();
    assert_eq!(user(&s), [], "a new library has no presets of the user's");
    assert_eq!(stars(&s), (0, 0, 0), "nor the other one's stars and recent profiles");
    s.switch_library(&*one).unwrap();
    let id = user(&s)[0].0.clone();
    // the second library: another preset with that id, and no profile
    let mut t = Session::new().with_fs();
    t.open_library(&*two, true).unwrap();
    let own = lightcraft_develop::Preset {
        id: id.clone(),
        name: "Own".into(),
        group: "Film".into(),
        settings: json!({"light": {"exposure": 1.0}}),
        favorite: false,
        builtin: false,
    };
    t.presets.push(own);
    // (with prefs.json there, opening it resolves the references and saves what that changed)
    t.save_prefs().unwrap();
    t.close_library().unwrap();
    drop(t);

    let saved = std::fs::read_to_string(two.join("presets.json")).unwrap();
    s.switch_library(&*two).unwrap();
    assert_eq!(user(&s), [(id, "Own".to_string())]);
    assert_eq!(std::fs::read_to_string(two.join("presets.json")).unwrap(), saved, "opening it changes nothing");
    s.switch_library(&*one).unwrap();
    assert_eq!(applied(&s), ours, "the first library still has its preset");
    assert_eq!(stars(&s), (1, 1, 1), "and its stars");
}

/// The profiles the presets named `Portra preset` apply, in the list's order.
fn all_applied(s: &Session) -> Vec<Option<Value>> {
    s.presets.iter().filter(|p| p.name == "Portra preset").map(|p| p.settings["profile"].get("id").cloned()).collect()
}

/// Exported presets that differ only in how they find their profile are different presets: with another profile that
/// fills in for the same one, or with a file that is only a stand-in's in one of them. Each is kept, in either order,
/// and importing them again adds none.
#[test]
fn exported_presets_that_find_their_profile_differently_are_all_kept() {
    let src = TestDir::new("refs-differently-src");
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    // the preset exported from a library where `first` was its profile, and `then` filled in for it
    let exported = |name: &str, first: (&str, f32), then: Option<(&str, f32)>| {
        let file = |(pack, red): (&str, f32)| folder(&write(&src.join(name), pack, "Portra.cube", &cube(red)));
        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [file(first)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
        if let Some(then) = then {
            s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", first.0)})).unwrap();
            s.execute("profile.import", &json!({"paths": [file(then)]})).unwrap();
        }
        let out = src.join(format!("{name}.lcpreset")).to_string_lossy().to_string();
        s.execute("preset.export", &json!({"path": out})).unwrap();
        out
    };
    let cold = exported("cold", ("Pack B", 0.9), Some(("Pack C", 0.7)));
    let dusk = exported("dusk", ("Pack B", 0.9), Some(("Pack D", 0.3)));
    let own = exported("own", ("Pack B", 0.5), None);
    let stand_in = exported("stand-in", ("Pack E", 0.5), None);
    write(&src, "Film", "Cold.cube", &cube(0.7));
    write(&src, "Film", "Dusk.cube", &cube(0.3));
    let film = folder(&write(&src, "Film", "Half.cube", &cube(0.5)));
    let newer = folder(&write(&src, "Pack B", "Portra.cube", &cube(0.8)));
    let import = |s: &mut Session, paths: [&String; 2]| {
        // one by one, then both again together
        for paths in [vec![paths[0]], vec![paths[1]], paths.to_vec()] {
            s.execute("preset.import", &json!({"paths": paths})).unwrap();
        }
    };
    for swap in [false, true] {
        let order = |mut pair: [Option<Value>; 2]| {
            if swap {
                pair.reverse();
            }
            pair
        };
        let id = |s: &Session, name: &str| Some(json!(id_of(s, name, "Film")));
        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
        import(&mut s, if swap { [&dusk, &cold] } else { [&cold, &dusk] });
        assert_eq!(all_applied(&s), order([id(&s, "Cold"), id(&s, "Dusk")]), "another profile fills in (swapped: {swap})");

        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
        import(&mut s, if swap { [&stand_in, &own] } else { [&own, &stand_in] });
        assert_eq!(all_applied(&s), vec![id(&s, "Half"); 2], "both find the file (swapped: {swap})");
        s.execute("profile.import", &json!({"paths": [&newer]})).unwrap();
        let named = Some(json!(id_of(&s, "Portra", "Pack B")));
        assert_eq!(all_applied(&s), order([id(&s, "Half"), named]), "one had only a stand-in (swapped: {swap})");
    }
}

/// A preset exported before another profile filled in for its own is still the one there is, also after that profile
/// was renamed and so isn't found for the file.
#[test]
fn a_preset_exported_before_another_profile_filled_in_is_not_added_twice() {
    let src = TestDir::new("refs-before-fill-in-src");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let exported = src.join("portra.lcpreset").to_string_lossy().to_string();
    s.execute("preset.export", &json!({"path": exported})).unwrap();
    s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", "Pack B")})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&c)]})).unwrap();
    let other = id_of(&s, "Portra", "Pack C");
    s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
    s.execute("preset.import", &json!({"paths": [exported]})).unwrap();
    assert_eq!(all_applied(&s), [Some(json!(other))]);
}

/// A LUT imported again has the fingerprint of the copy it now renders with, when that copy was missing on opening or
/// changed since: an exported preset finds it by that file at once, and doesn't take it for the file it was before.
#[test]
fn a_lut_imported_again_has_the_fingerprint_of_its_copy() {
    let src = TestDir::new("refs-again-src");
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let exported = |name: &str, red: f32| {
        let mut s = Session::with_demo();
        let named = PRESET.replace("Portra preset", name);
        s.execute("profile.import", &json!({"paths": [folder(&write(&src.join(name), "Pack B", "Portra.cube", &cube(red)))]})).unwrap();
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "named.xmp", &named)]})).unwrap();
        let out = src.join(format!("{name}.lcpreset")).to_string_lossy().to_string();
        s.execute("preset.export", &json!({"path": out})).unwrap();
        out
    };
    let presets = [exported("Old", 0.8), exported("New", 0.4)];
    let file = write(&src, "Pack B", "Portra.cube", &cube(0.8));
    // (the library's copy, what is imported, the preset that finds it): the last copy has the same table in another file
    let commented = format!("# another file\n{}", cube(0.8));
    for (case, text, again, finds) in [
        ("missing on opening", cube(0.8), cube(0.8), Some("Old")),
        ("changed since", cube(0.4), cube(0.4), Some("New")),
        ("another file of the same table", commented.clone(), cube(0.8), None),
    ] {
        let lib = TestDir::new("refs-again-lib");
        std::fs::write(&file, cube(0.8)).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [folder(&file)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
        let id = id_of(&s, "Portra", "Pack B");
        s.execute("profile.renameImported", &json!({"id": id, "name": "Mine"})).unwrap();
        let copy = s.lut_profiles[0].file.clone();
        if finds == Some("Old") {
            std::fs::remove_file(&copy).unwrap();
            s = reopen(s, &lib);
            assert_eq!(digest_of(&s, &id), None, "{case}");
        }
        std::fs::write(&copy, &text).unwrap();
        std::fs::write(&file, &again).unwrap();
        let r = s.execute("profile.import", &json!({"paths": [folder(&file)]})).unwrap();
        assert_eq!((&r["imported"][0]["id"], s.lut_profiles.len()), (&json!(id), 1), "{case}: the profile there is");
        let digest = Some(crate::cmd::lut_profiles::file_digest(text.as_bytes()));
        assert_eq!(digest_of(&s, &id), digest, "{case}");
        s.execute("preset.import", &json!({"paths": presets})).unwrap();
        let check = |s: &Session, when: &str| {
            assert_eq!(applied(s), Some(json!(id)), "{case}, {when}: the library's own preset follows");
            for name in ["Old", "New"] {
                assert_eq!(applied_by(s, name), (finds == Some(name)).then(|| json!(id)), "{case}, {when}: {name}");
            }
        };
        check(&s, "at once");
        let s = reopen(s, &lib);
        assert_eq!(digest_of(&s, &id), digest, "{case}, reopened");
        check(&s, "reopened");
    }
}

/// A profile whose copy was missing when the library was opened, and is back with other contents, keeps the presets
/// that applied it, also a renamed one with a namesake beside it: found on opening or by importing the LUT again.
#[test]
fn a_copy_that_is_back_changed_keeps_the_presets_of_its_profile() {
    let src = TestDir::new("refs-back-src");
    let preset = write(&src, "Presets", "portra.xmp", PRESET);
    let old = write(&src.join("old"), "Pack B", "Portra.cube", &cube(0.8));
    let new = write(&src.join("new"), "Pack B", "Portra.cube", &cube(0.4));
    let namesake = write(&src.join("namesake"), "Pack B", "Portra.cube", &cube(0.6));
    for (reimport, beside) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("imported again: {reimport}, a namesake: {beside}");
        let lib = TestDir::new("refs-back-lib");
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [folder(&old)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&preset]})).unwrap();
        let id = id_of(&s, "Portra", "Pack B");
        s.execute("profile.renameImported", &json!({"id": id, "name": "Mine"})).unwrap();
        if beside {
            s.execute("profile.import", &json!({"paths": [folder(&namesake)]})).unwrap();
        }
        let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
        std::fs::remove_file(&copy).unwrap();
        let mut s = reopen(s, &lib);
        assert_eq!((digest_of(&s, &id), applied(&s)), (None, Some(json!(id))), "{case}: missing");
        // (the list is saved without the digest the profile had)
        s.save_prefs().unwrap();
        std::fs::write(&copy, cube(0.4)).unwrap();
        if reimport {
            s.execute("profile.import", &json!({"paths": [folder(&new)]})).unwrap();
        } else {
            s = reopen(s, &lib);
        }
        let digest = Some(crate::cmd::lut_profiles::file_digest(cube(0.4).as_bytes()));
        assert_eq!((digest_of(&s, &id), applied(&s)), (digest, Some(json!(id))), "{case}: back");
        let s = reopen(s, &lib);
        assert_eq!(applied(&s), Some(json!(id)), "{case}: and after a restart");
    }
}

/// A profile that started to fill in while its file couldn't be read is kept through a rename once the file is back,
/// and the preset still goes back to the profile it filled in for.
#[test]
fn a_profile_that_filled_in_unread_does_not_replace_the_presets_own() {
    let src = TestDir::new("refs-unread-fill-in-src");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
    let again = write(&src, "Pack D", "Found.cube", &cube(0.9));
    let lib = TestDir::new("refs-unread-fill-in-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&b), folder(&c)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let (own, other) = (id_of(&s, "Portra", "Pack B"), id_of(&s, "Portra", "Pack C"));
    assert_eq!(applied(&s), Some(json!(own)));
    let copy = s.lut_profiles.iter().find(|p| p.id == other).map(|p| p.file.clone()).unwrap();
    std::fs::remove_file(&copy).unwrap();
    let mut s = reopen(s, &lib);
    s.execute("profile.deleteImported", &json!({"id": own})).unwrap();
    assert_eq!((digest_of(&s, &other), applied(&s)), (None, Some(json!(other))), "it fills in, its file not read");
    s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
    std::fs::write(&copy, cube(0.7)).unwrap();
    let mut s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(other)), "its file is back");
    s.execute("profile.import", &json!({"paths": [folder(&again)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Found", "Pack D"))), "the preset's own file is back");
}

/// An exported preset imported while its own profile's file is missing is that profile's once the file is back, not
/// one it only fills in for: also when the file goes and comes back changed, beside a namesake.
#[test]
fn a_preset_imported_while_its_profiles_file_is_missing_is_that_profiles() {
    let src = TestDir::new("refs-import-unread-src");
    let own = write(&src, "Pack B", "Portra.cube", &cube(0.8));
    let namesake = write(&src.join("namesake"), "Pack B", "Portra.cube", &cube(0.6));
    let exported = src.join("portra.lcpreset").to_string_lossy().to_string();
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&own)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    s.execute("preset.export", &json!({"path": exported})).unwrap();

    let lib = TestDir::new("refs-import-unread-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&own)]})).unwrap();
    let id = id_of(&s, "Portra", "Pack B");
    let copy = s.lut_profiles[0].file.clone();
    std::fs::remove_file(&copy).unwrap();
    let mut s = reopen(s, &lib);
    s.execute("preset.import", &json!({"paths": [exported]})).unwrap();
    assert_eq!((digest_of(&s, &id), applied(&s)), (None, Some(json!(id))), "missing");
    std::fs::write(&copy, cube(0.8)).unwrap();
    let mut s = reopen(s, &lib);
    s.execute("profile.renameImported", &json!({"id": id, "name": "Mine"})).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&namesake)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id)), "back");
    std::fs::remove_file(&copy).unwrap();
    let mut s = reopen(s, &lib);
    // (the list is saved without the digest the profile had)
    s.save_prefs().unwrap();
    std::fs::write(&copy, cube(0.4)).unwrap();
    let s = reopen(s, &lib);
    assert_eq!(applied(&s), Some(json!(id)), "back changed");
}

/// A library with the profiles of the folders of `files`, none of them with a fingerprint once it is opened again: their
/// copies are missing (put back by the second value), or, with `linked`, the library's profiles folder is a link.
fn without_fingerprints(lib: &Path, files: &[&String], linked: bool) -> (Session, Vec<(String, Vec<u8>)>) {
    let mut s = Session::new().with_fs();
    s.open_library(lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": files.iter().map(|f| folder(f)).collect::<Vec<_>>()})).unwrap();
    let copies: Vec<(String, Vec<u8>)> = s.lut_profiles.iter().map(|p| (p.file.clone(), std::fs::read(&p.file).unwrap())).collect();
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    if linked {
        #[cfg(unix)]
        {
            let profiles = Path::new(&copies[0].0).parent().unwrap();
            let elsewhere = lib.join("elsewhere");
            std::fs::rename(profiles, &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, profiles).unwrap();
        }
    } else {
        for (file, _) in &copies {
            std::fs::remove_file(file).unwrap();
        }
    }
    let mut s = Session::new().with_fs();
    s.open_library(lib, false).unwrap();
    assert!(s.lut_profiles.iter().all(|p| p.digest.is_none()), "no fingerprint");
    (s, copies)
}

/// Whether the library's profiles folder is a link, for each way its profiles have no fingerprint here.
fn ways_without_fingerprints() -> &'static [bool] {
    if cfg!(unix) { &[false, true] } else { &[false] }
}

/// A stand-in without a fingerprint only stands in, too: the preset keeps it through a rename and a restart, and takes
/// the profile it names once that is imported, which it then keeps.
#[test]
fn a_stand_in_without_a_fingerprint_gives_way_to_the_profile_a_preset_names() {
    for &linked in ways_without_fingerprints() {
        for renamed in [false, true] {
            let what = format!("linked: {linked}, renamed: {renamed}");
            let src = TestDir::new("refs-standin-none-src");
            let lib = TestDir::new("refs-standin-none-lib");
            let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
            let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
            let (mut s, _) = without_fingerprints(&lib, &[&a], linked);
            s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
            let other = id_of(&s, "Portra", "Pack A");
            assert_eq!(applied(&s), Some(json!(other)), "it stands in ({what})");
            if renamed {
                s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
            }
            let mut s = reopen(s, &lib);
            assert_eq!(applied(&s), Some(json!(other)), "and is kept ({what})");
            s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
            let ours = id_of(&s, "Portra", "Pack B");
            assert_eq!(applied(&s), Some(json!(ours)), "the profile it names ({what})");
            s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
            assert_eq!(applied(&reopen(s, &lib)), Some(json!(ours)), "and kept ({what})");
        }
    }
}

/// A stand-in whose file is back gets its fingerprint kept, still as a stand-in, also when it was renamed meanwhile.
#[test]
fn a_stand_in_renamed_while_its_file_is_missing_is_kept_as_a_stand_in() {
    let src = TestDir::new("refs-standin-back-src");
    let lib = TestDir::new("refs-standin-back-lib");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let (mut s, copies) = without_fingerprints(&lib, &[&a], false);
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let other = id_of(&s, "Portra", "Pack A");
    s.execute("profile.renameImported", &json!({"id": other, "name": "Portra Cold"})).unwrap();
    std::fs::write(&copies[0].0, &copies[0].1).unwrap();
    let mut s = reopen(s, &lib);
    assert_eq!((digest_of(&s, &other).is_some(), applied(&s)), (true, Some(json!(other))), "back");
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack B"))), "the profile it names");
}

/// The profile a preset names is its own also while it has no fingerprint: renamed or moved then, it is kept beside a
/// profile that takes its old name and group, and once its file is back.
#[test]
fn a_profile_without_a_fingerprint_keeps_its_presets_when_renamed_or_moved() {
    for &linked in ways_without_fingerprints() {
        for (command, change) in [("profile.renameImported", json!({"name": "Mine"})), ("profile.moveImported", json!({"group": "Pack Z"}))] {
            let what = format!("linked: {linked}, {command}");
            let src = TestDir::new("refs-own-none-src");
            let lib = TestDir::new("refs-own-none-lib");
            let own = write(&src, "Pack B", "Portra.cube", &cube(0.8));
            let namesake = write(&src.join("namesake"), "Pack B", "Portra.cube", &cube(0.6));
            let (mut s, copies) = without_fingerprints(&lib, &[&own], linked);
            s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
            let id = id_of(&s, "Portra", "Pack B");
            assert_eq!(applied(&s), Some(json!(id)), "{what}");
            let mut args = change;
            args["id"] = json!(id);
            s.execute(command, &args).unwrap();
            assert_eq!(applied(&s), Some(json!(id)), "changed ({what})");
            s.execute("profile.import", &json!({"paths": [folder(&namesake)]})).unwrap();
            assert_eq!(applied(&s), Some(json!(id)), "beside a namesake ({what})");
            if !linked {
                std::fs::write(&copies[0].0, &copies[0].1).unwrap();
            }
            let s = reopen(s, &lib);
            assert_eq!(applied(&s), Some(json!(id)), "opened again ({what})");
            assert_eq!(applied(&reopen(s, &lib)), Some(json!(id)), "and again ({what})");
        }
    }
}

/// The profile a preset names takes a stand-in's place for good also when it is the one without a fingerprint: the
/// preset doesn't go back to the stand-in, whose fingerprint it kept, when that profile is renamed.
#[test]
fn a_named_profile_without_a_fingerprint_replaces_a_stand_in_for_good() {
    let src = TestDir::new("refs-named-none-src");
    let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&a)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack A"))), "it stands in");
    let exported = src.join("portra.lcpreset").to_string_lossy().to_string();
    s.execute("preset.export", &json!({"path": exported})).unwrap();
    // (both in a library where neither has a fingerprint, then only the stand-in's file is back)
    let lib = TestDir::new("refs-named-none-lib");
    let (mut s, copies) = without_fingerprints(&lib, &[&a, &b], false);
    s.execute("preset.import", &json!({"paths": [exported]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(applied(&s), Some(json!(ours)), "the profile it names");
    s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
    let stand_in = id_of(&s, "Portra", "Pack A");
    let file = s.lut_profiles.iter().find(|p| p.id == stand_in).map(|p| p.file.clone()).unwrap();
    std::fs::write(&file, &copies.iter().find(|(f, _)| *f == file).unwrap().1).unwrap();
    let s = reopen(s, &lib);
    assert!(digest_of(&s, &stand_in).is_some(), "the stand-in's file is back");
    assert_eq!(applied(&s), Some(json!(ours)), "kept");
}

/// A profile that fills in without a fingerprint gives way to one with the name and group the preset names, as one with
/// a fingerprint does.
#[test]
fn a_fill_in_without_a_fingerprint_gives_way_to_the_profile_a_preset_names() {
    for missing in [false, true] {
        let src = TestDir::new("refs-fill-in-none-src");
        let lib = TestDir::new("refs-fill-in-none-lib");
        let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
        let c = write(&src, "Pack C", "Portra.cube", &cube(0.7));
        let newer = write(&src.join("newer"), "Pack B", "Portra.cube", &cube(0.8));
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [folder(&b), folder(&c)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
        let (own, other) = (id_of(&s, "Portra", "Pack B"), id_of(&s, "Portra", "Pack C"));
        if missing {
            std::fs::remove_file(s.lut_profiles.iter().find(|p| p.id == other).map(|p| p.file.clone()).unwrap()).unwrap();
        }
        let mut s = reopen(s, &lib);
        s.execute("profile.deleteImported", &json!({"id": own})).unwrap();
        assert_eq!((digest_of(&s, &other).is_none(), applied(&s)), (missing, Some(json!(other))), "it fills in");
        s.execute("profile.import", &json!({"paths": [folder(&newer)]})).unwrap();
        assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack B"))), "missing: {missing}");
    }
}

/// A changed copy is followed again on the next open when the presets that followed it couldn't be saved, although the
/// preferences were: the preset keeps its renamed profile. Before, only the new digest was saved.
#[test]
fn a_changed_copy_is_followed_again_when_the_presets_could_not_be_saved() {
    for missing_first in [false, true] {
        let src = TestDir::new("refs-unsaved-src");
        let lib = TestDir::new("refs-unsaved-lib");
        let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
        let id = id_of(&s, "Portra", "Pack B");
        s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Warm"})).unwrap();
        let copy = s.lut_profiles[0].file.clone();
        if missing_first {
            std::fs::remove_file(&copy).unwrap();
            s = reopen(s, &lib);
            s.save_prefs().unwrap();
        }
        std::fs::write(&copy, cube(0.4)).unwrap();
        // (a folder where the new presets.json is staged)
        let staged = lib.join("presets.json.tmp");
        std::fs::create_dir(&staged).unwrap();
        let mut s = reopen(s, &lib);
        assert_eq!(applied(&s), Some(json!(id)), "followed (missing first: {missing_first})");
        s.save_prefs().unwrap();
        let s = reopen(s, &lib);
        assert_eq!(applied(&s), Some(json!(id)), "again (missing first: {missing_first})");
        std::fs::remove_dir(&staged).unwrap();
        let s = reopen(reopen(s, &lib), &lib);
        assert_eq!(applied(&s), Some(json!(id)), "and saved (missing first: {missing_first})");
        assert_eq!(digest_of(&s, &id), Some(crate::cmd::lut_profiles::file_digest(cube(0.4).as_bytes())));
    }
}

/// The digest of a changed copy is saved with the presets that follow it, also when writing one of the two files fails on
/// opening: the next change is followed too. The failure doesn't count as unsaved.
#[test]
fn a_changed_copy_is_followed_twice_when_a_file_could_not_be_written_in_between() {
    for unwritable in ["prefs.json.tmp", "presets.json.tmp"] {
        for new_name in [None, Some("Portra Warm")] {
            for command in [None, Some("preset.favorite")] {
                let src = TestDir::new("refs-twice-src");
                let lib = TestDir::new("refs-twice-lib");
                let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
                let mut s = Session::new().with_fs();
                s.open_library(&*lib, true).unwrap();
                s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
                s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
                let id = id_of(&s, "Portra", "Pack B");
                if let Some(name) = new_name {
                    s.execute("profile.renameImported", &json!({"id": id, "name": name})).unwrap();
                }
                let copy = s.lut_profiles[0].file.clone();
                // (a folder where the file is staged)
                std::fs::create_dir(lib.join(unwritable)).unwrap();
                s.close_library().unwrap();
                std::fs::write(&copy, cube(0.4)).unwrap();
                let mut s = reopen(s, &lib);
                assert_eq!(s.unsaved(), None, "{unwritable}");
                std::fs::remove_dir(lib.join(unwritable)).unwrap();
                if let Some(command) = command {
                    let preset = s.presets.iter().find(|p| p.name == "Portra preset").map(|p| p.id.clone());
                    s.execute(command, &json!({"id": preset})).unwrap();
                }
                s.close_library().unwrap();
                std::fs::write(&copy, cube(0.2)).unwrap();
                let s = reopen(s, &lib);
                assert_eq!(applied(&s), Some(json!(id)), "{unwritable}, {new_name:?}, {command:?}");
            }
        }
    }
}

/// A new version of a profile isn't saved under its new name or digest until the presets that follow it are: a presets.json
/// that can't be written, or a stop before it is, loses no preset's profile. It counts as unsaved until both files are.
#[test]
fn a_new_version_of_a_profile_is_not_saved_before_the_presets_that_follow_it() {
    let table = crate::tests::look_profiles::bw_table();
    for (command, table) in [("profile.import", Some(table.as_str())), ("preset.import", Some(&table)), ("profile.import", None)] {
        let version = |name: &str, group: &str, saturation: &str| {
            crate::tests::look_profiles::look_xmp(name, Some(group), "0b0b", &format!(r#"crs:Saturation="{saturation}""#), table)
        };
        for (name, group) in [("Portra", "Pack B"), ("Portra 2", "Pack B"), ("Portra 2", "Pack C")] {
            for own_name in [None, Some("Warm")] {
                for unwritable in ["presets.json.tmp", "prefs.json.tmp"] {
                    let what = format!("{command}, table: {}, {name}, {group}, {own_name:?}, {unwritable}", table.is_some());
                    let src = TestDir::new("refs-version-src");
                    let lib = TestDir::new("refs-version-lib");
                    let mut s = Session::new().with_fs();
                    s.open_library(&*lib, true).unwrap();
                    s.execute("profile.import", &json!({"paths": [write(&src, "v1", "p.xmp", &version("Portra", "Pack B", "-40"))]})).unwrap();
                    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
                    let id = id_of(&s, "Portra", "Pack B");
                    if let Some(name) = own_name {
                        s.execute("profile.renameImported", &json!({"id": id, "name": name})).unwrap();
                    }
                    let staged = lib.join(unwritable);
                    std::fs::create_dir(&staged).unwrap();
                    let _ = s.execute(command, &json!({"paths": [write(&src, "v2", "p.xmp", &version(name, group, "+10"))]}));
                    assert_eq!(applied(&s), Some(json!(id)), "{what}");
                    assert!(s.unsaved().is_some(), "{what}");
                    // (what is on disk if it stops here)
                    let stopped = TestDir::new("refs-version-stopped");
                    for file in ["prefs.json", "presets.json"] {
                        std::fs::copy(lib.join(file), stopped.join(file)).unwrap();
                    }
                    std::fs::remove_dir(&staged).unwrap();
                    s.persist().unwrap();
                    assert_eq!(s.unsaved(), None, "{what}");
                    let s = reopen(s, &lib);
                    assert_eq!(applied(&s), Some(json!(id)), "saved ({what})");
                    assert_eq!(id_of(&s, name, group), id, "its new name ({what})");
                    drop(s);
                    for file in ["prefs.json", "presets.json"] {
                        std::fs::copy(stopped.join(file), lib.join(file)).unwrap();
                    }
                    let mut s = Session::new().with_fs();
                    s.open_library(&*lib, false).unwrap();
                    assert_eq!(applied(&s), Some(json!(id)), "stopped ({what})");
                }
            }
        }
    }
}

/// The library's copy of a profile that is only settings is its file, too: one changed outside LightCraft gives the profile
/// its settings, and a preset follows it. A damaged or missing one changes nothing.
#[test]
fn a_changed_copy_of_a_settings_only_profile_is_read_on_opening() {
    let look =
        |saturation: &str| crate::tests::look_profiles::look_xmp("Portra", Some("Pack B"), "", &format!(r#"crs:Saturation="{saturation}""#), None);
    let src = TestDir::new("refs-settings-copy-src");
    let lib = TestDir::new("refs-settings-copy-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "Pack B", "p.xmp", &look("-40"))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let id = id_of(&s, "Portra", "Pack B");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Portra Warm"})).unwrap();
    let copy = s.lut_profiles[0].file.clone();
    std::fs::write(&copy, look("+10")).unwrap();
    let mut s = reopen(s, &lib);
    let changed = s.lut_profiles[0].clone();
    assert_eq!(applied(&s), Some(json!(id)), "followed");
    assert_eq!(changed.digest, Some(crate::cmd::lut_profiles::file_digest(look("+10").as_bytes())));
    assert_eq!(changed.name, "Portra Warm", "it keeps its name here");
    let saturation = |p: &crate::cmd::lut_profiles::LutProfile| p.look_settings().map(|l| format!("{l:?}"));
    for damaged in [true, false] {
        if damaged {
            std::fs::write(&copy, "no profile").unwrap()
        } else {
            std::fs::remove_file(&copy).unwrap()
        }
        s = reopen(s, &lib);
        assert_eq!(s.lut_profiles[0], changed, "damaged: {damaged}");
        assert_eq!(saturation(&s.lut_profiles[0]), saturation(&changed));
        assert_eq!(applied(&s), Some(json!(id)), "damaged: {damaged}");
    }
}

/// A profile's new name that waited for the presets isn't lost by a switch to another library: the library stays open while
/// prefs.json can't be written.
#[test]
fn a_library_is_not_left_before_an_imported_profiles_new_name_is_saved() {
    let version = |name: &str, saturation: &str| {
        crate::tests::look_profiles::look_xmp(name, Some("Pack B"), "0b0b", &format!(r#"crs:Saturation="{saturation}""#), None)
    };
    let src = TestDir::new("refs-leave-src");
    let lib = TestDir::new("refs-leave-lib");
    let other = TestDir::new("refs-leave-other");
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1", "p.xmp", &version("Portra", "-40"))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    let (presets, prefs) = (lib.join("presets.json.tmp"), lib.join("prefs.json.tmp"));
    std::fs::create_dir(&presets).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v2", "p.xmp", &version("Portra 2", "+10"))]})).unwrap();
    std::fs::remove_dir(&presets).unwrap();
    std::fs::create_dir(&prefs).unwrap();
    assert!(s.open_library(&*other, false).is_err(), "its new name isn't saved yet");
    let id = id_of(&s, "Portra 2", "Pack B");
    std::fs::remove_dir(&prefs).unwrap();
    s.open_library(&*other, false).unwrap();
    let s = reopen(s, &lib);
    assert_eq!((id_of(&s, "Portra 2", "Pack B"), applied(&s)), (id.clone(), Some(json!(id))));
}

/// A library saved before references kept fingerprints: presets.json finds a profile only by its name. Its new name isn't
/// saved until presets.json finds the profile without the old one, so a stop in between (or a presets.json that can't be
/// written) loses no preset's profile.
#[test]
fn a_profile_gets_no_new_name_on_disk_before_its_presets_find_it_without_the_old_one() {
    let ways: [(&str, fn(&str) -> Value); 3] = [
        ("profile.renameImported", |id| json!({"id": id, "name": "Portra Warm"})),
        ("profile.moveImported", |id| json!({"id": id, "group": "Pack C"})),
        ("profile.renameGroup", |_| json!({"group": "Pack B", "name": "Pack C"})),
    ];
    for (command, params) in ways {
        let src = TestDir::new("refs-order-src");
        let lib = TestDir::new("refs-order-lib");
        let a = write(&src, "Pack A", "Portra.cube", &cube(0.5));
        let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [folder(&a), folder(&b)]})).unwrap();
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
        let ours = id_of(&s, "Portra", "Pack B");
        for p in s.presets.iter_mut().filter(|p| p.name == "Portra preset") {
            p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut).unwrap().remove("fingerprint");
        }
        s.persist().unwrap();
        s.close_library().unwrap();
        drop(s);
        let on_disk = |file: &str| std::fs::read_to_string(lib.join(file)).unwrap();
        assert!(!on_disk("presets.json").contains("fingerprint"), "as an earlier version saved it");

        // presets.json can't be written (a folder where its new version goes first)
        let in_the_way = lib.join("presets.json.tmp");
        std::fs::create_dir(&in_the_way).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, false).unwrap();
        s.persist().unwrap();
        let before = s.lut_profiles.clone();
        let e = s.execute(command, &params(&ours)).unwrap_err().to_string();
        assert!(e.contains("presets"), "it says why: {e}");
        assert_eq!(s.lut_profiles, before, "{command} changed nothing");
        assert_eq!(s.unsaved(), None, "so nothing is unsaved");
        let stopped = TestDir::new("refs-order-stopped");
        for file in ["prefs.json", "presets.json"] {
            std::fs::copy(lib.join(file), stopped.join(file)).unwrap();
        }
        let mut t = Session::new().with_fs();
        t.open_library(&*stopped, false).unwrap();
        assert!(t.lut_profiles.iter().any(|p| p.name == "Portra" && p.group == "Pack B"), "the old name after a stop");

        // it can again: the same command does it, with no restart
        std::fs::remove_dir(&in_the_way).unwrap();
        s.execute(command, &params(&ours)).unwrap();
        assert_eq!(applied(&reopen(s, &lib)), Some(json!(ours)), "{command}");
    }
}

/// A profile read from XMP that is only settings still renders from the preferences when its copy is missing, so it can
/// stand in with no fingerprint. It gives way to the profile a preset names, also for a preset saved without a note that
/// it is a stand-in.
#[test]
fn a_settings_only_stand_in_without_its_copy_gives_way_to_the_profile_a_preset_names() {
    for noted in [true, false] {
        let src = TestDir::new("refs-settings-src");
        let lib = TestDir::new("refs-settings-lib");
        let look = crate::tests::look_profiles::look_xmp("Portra", Some("Pack A"), "", r#"crs:Saturation="-40""#, None);
        let a = write(&src, "Pack A", "portra.xmp", &look);
        let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [&a]})).unwrap();
        std::fs::remove_file(&s.lut_profiles[0].file).unwrap();
        // (as an earlier version saved it)
        s.lut_profiles[0].digest = None;
        s.save_prefs().unwrap();
        let mut s = reopen(s, &lib);
        assert_eq!(s.lut_profiles[0].digest, None);
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
        assert_eq!(applied(&s), Some(json!(id_of(&s, "Portra", "Pack A"))), "it stands in");
        if !noted {
            for p in s.presets.iter_mut().filter(|p| p.name == "Portra preset") {
                p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut).unwrap().remove("provisional");
            }
        }
        let mut s = reopen(s, &lib);
        s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
        let ours = id_of(&s, "Portra", "Pack B");
        assert_eq!(applied(&s), Some(json!(ours)), "the profile it names (noted: {noted})");
        s.execute("profile.renameImported", &json!({"id": ours, "name": "Portra Warm"})).unwrap();
        assert_eq!(applied(&reopen(s, &lib)), Some(json!(ours)), "and kept (noted: {noted})");
    }
}

/// The preset `portra.xmp` exported from a library where the profile it names was deleted and each of `fill_ins` (its
/// pack, and its red) filled in for it in turn.
fn exported_after(src: &Path, name: &str, fill_ins: &[(&str, f32)]) -> String {
    let file = |(pack, red): (&str, f32)| folder(&write(&src.join(name), pack, "Portra.cube", &cube(red)));
    let mut s = Session::with_demo();
    let mut last = "Pack B";
    s.execute("profile.import", &json!({"paths": [file((last, 0.9))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    for &(pack, red) in fill_ins {
        s.execute("profile.deleteImported", &json!({"id": id_of(&s, "Portra", last)})).unwrap();
        s.execute("profile.import", &json!({"paths": [file((pack, red))]})).unwrap();
        last = pack;
    }
    let out = src.join(format!("{name}.lcpreset")).to_string_lossy().to_string();
    s.execute("preset.export", &json!({"path": out})).unwrap();
    out
}

/// A namesake that fills in for now doesn't make a preset forget the profile that filled in before: two presets that
/// remember different ones are both kept, whichever comes first, and each finds its own again under any name.
#[test]
fn a_namesake_filling_in_for_now_does_not_replace_the_one_a_preset_remembers() {
    let src = TestDir::new("refs-third-src");
    let cold = exported_after(&src, "cold", &[("Pack C", 0.7)]);
    let dusk = exported_after(&src, "dusk", &[("Pack D", 0.3)]);
    let e = folder(&write(&src, "Pack E", "Portra.cube", &cube(0.2)));
    write(&src, "Film", "Cold.cube", &cube(0.7));
    let film = folder(&write(&src, "Film", "Dusk.cube", &cube(0.3)));
    let named = folder(&write(&src, "Named", "Own.cube", &cube(0.9)));
    for swap in [false, true] {
        for e_first in [true, false] {
            let what = format!("swapped: {swap}, the namesake first: {e_first}");
            let mut s = Session::with_demo();
            let import = |s: &mut Session, what: &str, paths: &[&String]| s.execute(what, &json!({"paths": paths})).unwrap();
            if e_first {
                import(&mut s, "profile.import", &[&e]);
            }
            for p in if swap { [&dusk, &cold] } else { [&cold, &dusk] } {
                import(&mut s, "preset.import", &[p]);
            }
            if !e_first {
                import(&mut s, "profile.import", &[&e]);
            }
            let third = id_of(&s, "Portra", "Pack E");
            assert_eq!(all_applied(&s), vec![Some(json!(third)); 2], "both kept, the namesake fills in ({what})");
            // (it is remembered too, and nothing is added twice)
            s.execute("profile.renameImported", &json!({"id": third, "name": "Other"})).unwrap();
            import(&mut s, "preset.import", &[&cold, &dusk]);
            assert_eq!(all_applied(&s), vec![Some(json!(third)); 2], "renamed ({what})");
            import(&mut s, "profile.import", &[&film]);
            let mut both = ["Cold", "Dusk"].map(|n| Some(json!(id_of(&s, n, "Film"))));
            if swap {
                both.reverse();
            }
            assert_eq!(all_applied(&s), both, "each its own again ({what})");
            import(&mut s, "profile.import", &[&named]);
            assert_eq!(all_applied(&s), vec![Some(json!(id_of(&s, "Own", "Named"))); 2], "the profile itself comes before all ({what})");
        }
    }
}

/// A preset exported at any time while several profiles filled in one after the other is still the one there is, whether
/// or not the one filling in now is found for the file.
#[test]
fn a_preset_exported_between_two_fill_ins_is_not_added_twice() {
    let src = TestDir::new("refs-between-src");
    let fill_ins = [("Pack C", 0.7), ("Pack D", 0.3), ("Pack E", 0.2)];
    let earlier: Vec<String> = (0..=3).map(|n| exported_after(&src, &format!("after-{n}"), &fill_ins[..n])).collect();
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [folder(&write(&src, "Pack E", "Portra.cube", &cube(0.2)))]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&earlier[3]]})).unwrap();
    s.execute("preset.import", &json!({"paths": &earlier})).unwrap();
    let last = id_of(&s, "Portra", "Pack E");
    assert_eq!(all_applied(&s), [Some(json!(last))]);
    s.execute("profile.renameImported", &json!({"id": last, "name": "Other"})).unwrap();
    s.execute("preset.import", &json!({"paths": &earlier})).unwrap();
    assert_eq!(all_applied(&s), [Some(json!(last))], "renamed");
}

/// A preset that remembers one profile isn't one that remembers another before it, also while the same one fills in.
#[test]
fn a_preset_is_not_another_that_remembers_a_profile_before_its_own() {
    let src = TestDir::new("refs-prefix-src");
    let both = exported_after(&src, "both", &[("Pack C", 0.7), ("Pack D", 0.3)]);
    let dusk = exported_after(&src, "dusk", &[("Pack D", 0.3)]);
    write(&src, "Film", "Cold.cube", &cube(0.7));
    let film = folder(&write(&src, "Film", "Dusk.cube", &cube(0.3)));
    for namesake in [None, Some(("Pack D", 0.3)), Some(("Pack E", 0.2))] {
        let mut s = Session::with_demo();
        if let Some((pack, red)) = namesake {
            s.execute("profile.import", &json!({"paths": [folder(&write(&src.join("now"), pack, "Portra.cube", &cube(red)))]})).unwrap();
        }
        s.execute("preset.import", &json!({"paths": [&both]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&dusk]})).unwrap();
        s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
        let red = |id: &Option<Value>| s.lut_profiles.iter().find(|p| Some(json!(p.id)) == *id).and_then(|p| p.digest);
        let file = |name: &str| s.lut_profiles.iter().find(|p| p.name == name).and_then(|p| p.digest);
        assert_eq!(all_applied(&s).iter().map(red).collect::<Vec<_>>(), [file("Cold"), file("Dusk")], "{namesake:?}");
    }
}

/// Another file of the profile a preset names comes before the ones that filled in, which it still remembers: two
/// presets that differ only in those are both kept, and each finds its own once the named one is gone.
#[test]
fn the_named_profile_comes_before_the_ones_that_filled_in() {
    let src = TestDir::new("refs-named-first-src");
    let cold = exported_after(&src, "cold", &[("Pack C", 0.7)]);
    let dusk = exported_after(&src, "dusk", &[("Pack D", 0.3)]);
    let newer = folder(&write(&src.join("newer"), "Pack B", "Portra.cube", &cube(0.8)));
    write(&src, "Film", "Cold.cube", &cube(0.7));
    let film = folder(&write(&src, "Film", "Dusk.cube", &cube(0.3)));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [&newer]})).unwrap();
    s.execute("preset.import", &json!({"paths": [&cold, &dusk]})).unwrap();
    s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
    let ours = id_of(&s, "Portra", "Pack B");
    assert_eq!(all_applied(&s), vec![Some(json!(ours)); 2], "the one they name");
    s.execute("profile.deleteImported", &json!({"id": ours})).unwrap();
    assert_eq!(all_applied(&s), ["Cold", "Dusk"].map(|n| Some(json!(id_of(&s, n, "Film")))), "each its own");
}

/// The profile that fills in is followed to a new version while the ones remembered before it stay, also when its copy
/// was missing when the library was last saved.
#[test]
fn a_changed_fill_in_keeps_the_ones_remembered_before_it() {
    for missing in [false, true] {
        let src = TestDir::new("refs-changed-fill-src");
        let lib = TestDir::new("refs-changed-fill-lib");
        let cold = exported_after(&src, "cold", &[("Pack C", 0.7)]);
        let e = folder(&write(&src, "Pack E", "Portra.cube", &cube(0.2)));
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [&e]})).unwrap();
        s.execute("preset.import", &json!({"paths": [&cold]})).unwrap();
        let third = id_of(&s, "Portra", "Pack E");
        s.execute("profile.renameImported", &json!({"id": third, "name": "Other"})).unwrap();
        let copy = s.lut_profiles.iter().find(|p| p.id == third).map(|p| p.file.clone()).unwrap();
        if missing {
            std::fs::remove_file(&copy).unwrap();
            s = reopen(s, &lib);
            s.save_prefs().unwrap();
            assert_eq!(applied(&s), Some(json!(third)), "its copy is missing");
        }
        std::fs::write(&copy, cube(0.4)).unwrap();
        let mut s = reopen(s, &lib);
        assert_eq!(applied(&s), Some(json!(third)), "changed (missing before: {missing})");
        s.execute("profile.import", &json!({"paths": [folder(&write(&src, "Film", "Cold.cube", &cube(0.7)))]})).unwrap();
        assert_eq!(applied(&s), Some(json!(id_of(&s, "Cold", "Film"))), "the one before it (missing before: {missing})");
    }
}

/// An import of which every file fails changes no profile, so what only opening resolved still doesn't hold the library
/// open when presets.json can't be written.
#[test]
fn a_library_can_be_left_after_an_import_that_failed_for_every_file() {
    let src = TestDir::new("refs-failed-src");
    let lib = TestDir::new("refs-failed-lib");
    let other = TestDir::new("refs-failed-other");
    let b = write(&src, "Pack B", "Portra.cube", &cube(0.9));
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [folder(&b)]})).unwrap();
    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
    for p in s.presets.iter_mut().filter(|p| p.name == "Portra preset") {
        p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut).unwrap().remove("fingerprint");
    }
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    std::fs::create_dir(lib.join("presets.json.tmp")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "Bad", "Bad.cube", "no table")]})).unwrap();
    assert_eq!((r["imported"].as_array().map(Vec::len), r["failed"].as_array().map(Vec::len)), (Some(0), Some(1)), "{r}");
    assert_eq!(s.unsaved(), None);
    s.open_library(&*other, false).unwrap();
}

/// What filled in for a preset's profile is remembered while another file of that profile applies, whatever that one is
/// called by then: once it is deleted, each preset finds its own again.
#[test]
fn a_renamed_profile_does_not_make_a_preset_forget_what_filled_in() {
    let edits: [(&str, fn(&str) -> Value); 3] = [
        ("profile.renameImported", |id| json!({"id": id, "name": "Warm"})),
        ("profile.moveImported", |id| json!({"id": id, "group": "Mine"})),
        ("profile.renameGroup", |_| json!({"group": "Pack B", "name": "Mine"})),
    ];
    for (command, params) in edits {
        for earlier in [&[][..], &[("Pack X", 0.15)]] {
            let what = format!("{command}, {} before", earlier.len());
            let src = TestDir::new("refs-remembered-src");
            let lib = TestDir::new("refs-remembered-lib");
            let fill_ins = |last| [earlier, &[last]].concat();
            let cold = exported_after(&src, "cold", &fill_ins(("Pack C", 0.7)));
            let dusk = exported_after(&src, "dusk", &fill_ins(("Pack D", 0.3)));
            let newer = folder(&write(&src.join("newer"), "Pack B", "Portra.cube", &cube(0.8)));
            write(&src, "Film", "Cold.cube", &cube(0.7));
            let film = folder(&write(&src, "Film", "Dusk.cube", &cube(0.3)));
            let mut s = Session::new().with_fs();
            s.open_library(&*lib, true).unwrap();
            s.execute("profile.import", &json!({"paths": [&newer]})).unwrap();
            s.execute("preset.import", &json!({"paths": [&cold, &dusk]})).unwrap();
            s.execute("profile.import", &json!({"paths": [&film]})).unwrap();
            let ours = id_of(&s, "Portra", "Pack B");
            s.execute(command, &params(&ours)).unwrap();
            let copy = s.lut_profiles.iter().find(|p| p.id == ours).map(|p| p.file.clone()).unwrap();
            // its copy missing, then changed: it still is the one that applies
            std::fs::remove_file(&copy).unwrap();
            let s = reopen(s, &lib);
            assert_eq!(all_applied(&s), vec![Some(json!(ours)); 2], "missing ({what})");
            std::fs::write(&copy, cube(0.75)).unwrap();
            let mut s = reopen(s, &lib);
            assert_eq!(all_applied(&s), vec![Some(json!(ours)); 2], "changed ({what})");
            s.execute("profile.deleteImported", &json!({"id": ours})).unwrap();
            assert_eq!(all_applied(&s), ["Cold", "Dusk"].map(|n| Some(json!(id_of(&s, n, "Film")))), "each its own ({what})");
        }
    }
}

/// A profile's copy changed twice outside LightCraft is followed both times, also when only one of the two settings files
/// could be written in between: what a preset knows of its profile's file doesn't depend on what prefs.json says.
#[test]
fn a_second_change_is_followed_while_only_one_file_has_the_first() {
    for unwritable in ["prefs.json.tmp", "presets.json.tmp"] {
        for fills_in in [false, true] {
            for namesake in [false, true] {
                for (last, star) in [(0.2, false), (0.2, true), (0.9, false), (0.9, true)] {
                    let what = format!("{unwritable}, fills in: {fills_in}, namesake: {namesake}, then {last}, star: {star}");
                    let src = TestDir::new("refs-second-src");
                    let lib = TestDir::new("refs-second-lib");
                    let mut s = Session::new().with_fs();
                    s.open_library(&*lib, true).unwrap();
                    let import = |s: &mut Session, pack: &str, red: f32| {
                        let pack_dir = folder(&write(&src, pack, "Portra.cube", &cube(red)));
                        s.execute("profile.import", &json!({"paths": [pack_dir]})).unwrap();
                        id_of(s, "Portra", pack)
                    };
                    let mut id = import(&mut s, "Pack B", if fills_in { 0.6 } else { 0.9 });
                    s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
                    if fills_in {
                        let other = import(&mut s, "Pack C", 0.9);
                        s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
                        id = other;
                    }
                    s.execute("profile.renameImported", &json!({"id": id, "name": "Warm"})).unwrap();
                    if namesake {
                        import(&mut s, "Pack Z", 0.1);
                    }
                    assert_eq!(applied(&s), Some(json!(id)), "{what}");
                    let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
                    s.persist().unwrap();
                    s.close_library().unwrap();
                    // (a folder where the file is staged)
                    std::fs::create_dir(lib.join(unwritable)).unwrap();
                    std::fs::write(&copy, cube(0.4)).unwrap();
                    s.open_library(&*lib, false).unwrap();
                    assert_eq!(applied(&s), Some(json!(id)), "the first change ({what})");
                    if star {
                        // (writes presets.json, if it can be)
                        let preset = s.presets.iter().find(|p| p.name == "Portra preset").map(|p| p.id.clone());
                        let _ = s.execute("preset.favorite", &json!({"id": preset}));
                    }
                    // (as if it stopped here)
                    drop(s);
                    std::fs::remove_dir(lib.join(unwritable)).unwrap();
                    std::fs::write(&copy, cube(last)).unwrap();
                    let mut s = Session::new().with_fs();
                    s.open_library(&*lib, false).unwrap();
                    assert_eq!(applied(&s), Some(json!(id)), "the second ({what})");
                }
            }
        }
    }
}

/// The saturation an imported profile sets.
fn saturation(p: &crate::cmd::lut_profiles::LutProfile) -> Option<Value> {
    p.look.as_ref().and_then(|l| l.settings.pointer("/color/saturation").cloned())
}

/// A profile saved before profiles had digests gets its copy's when the library opens, and that is saved at once: a copy
/// changed after that is a new version, not the one it was saved with.
#[test]
fn a_copy_changed_after_an_older_library_was_opened_is_read() {
    let table = crate::tests::look_profiles::bw_table();
    for with_table in [false, true] {
        for saved_digest in [None, Some(json!("not a digest"))] {
            let what = format!("with a table: {with_table}, saved digest: {saved_digest:?}");
            let src = TestDir::new("refs-older-src");
            let lib = TestDir::new("refs-older-lib");
            let look = |saturation: &str| {
                let settings = format!(r#"crs:Saturation="{saturation}""#);
                crate::tests::look_profiles::look_xmp("Portra", Some("Pack B"), "", &settings, with_table.then_some(table.as_str()))
            };
            let mut s = Session::new().with_fs();
            s.open_library(&*lib, true).unwrap();
            s.execute("profile.import", &json!({"paths": [write(&src, "Pack B", "portra.xmp", &look("-40"))]})).unwrap();
            let id = id_of(&s, "Portra", "Pack B");
            let copy = s.lut_profiles[0].file.clone();
            s.persist().unwrap();
            s.close_library().unwrap();
            let prefs_file = lib.join("prefs.json");
            let mut prefs: Value = serde_json::from_slice(&std::fs::read(&prefs_file).unwrap()).unwrap();
            set_digest(&mut prefs, &id, saved_digest);
            std::fs::write(&prefs_file, prefs.to_string()).unwrap();
            // opened and closed, nothing else
            s.open_library(&*lib, false).unwrap();
            s.close_library().unwrap();
            std::fs::write(&copy, look("+10")).unwrap();
            s.open_library(&*lib, false).unwrap();
            s.save_prefs().unwrap();
            let s = reopen(s, &lib);
            assert_eq!(saturation(&s.lut_profiles[0]), Some(json!(10.0)), "{what}");
        }
    }
}

/// While presets.json can't be read, nobody knows which of its presets find a profile only by its name: no command gives a
/// profile another one, and the presets have their profile when the file is back. What keeps the names still works.
#[test]
fn profiles_keep_their_names_while_presets_json_cannot_be_read() {
    let src = TestDir::new("refs-unread-src");
    let look = |name: &str, group: &str, saturation: &str| {
        crate::tests::look_profiles::look_xmp(name, Some(group), "0b0b", &format!(r#"crs:Saturation="{saturation}""#), None)
    };
    let import = |folder: &str, text: &str| ("profile.import", json!({"paths": [write(&src, folder, "portra.xmp", text)]}));
    let first = import("v1", &look("Portra", "Pack B", "-40"));
    let id = json!("lut:pack-b-portra");
    for ((command, params), keeps_name) in [
        (("profile.renameImported", json!({"id": id, "name": "Warm"})), false),
        (("profile.moveImported", json!({"id": id, "group": "Mine"})), false),
        (("profile.renameGroup", json!({"group": "Pack B", "name": "Mine"})), false),
        (import("renamed", &look("Portra 2", "Pack B", "+10")), false),
        (import("moved", &look("Portra", "Pack C", "+10")), false),
        (import("changed", &look("Portra", "Pack B", "+10")), true),
    ] {
        let what = format!("{command} {params}");
        let lib = TestDir::new("refs-unread-lib");
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, true).unwrap();
        s.execute(first.0, &first.1).unwrap();
        s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
        assert_eq!(applied(&s), Some(id.clone()), "{what}");
        // as an earlier version saved it: the preset finds the profile only by its name
        for p in s.presets.iter_mut().filter(|p| p.name == "Portra preset") {
            p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut).unwrap().remove("fingerprint");
        }
        s.persist().unwrap();
        s.close_library().unwrap();
        // (a folder in its place can't be read)
        let (file, aside) = (lib.join("presets.json"), lib.join("aside.json"));
        std::fs::rename(&file, &aside).unwrap();
        std::fs::create_dir(&file).unwrap();
        s.open_library(&*lib, false).unwrap();
        let before = s.lut_profiles.clone();
        let refused = match s.execute(command, &params) {
            Ok(r) => r["failed"].as_array().is_some_and(|f| f.iter().any(|row| row.to_string().contains("presets.json"))),
            Err(e) => e.to_string().contains("presets.json"),
        };
        assert_eq!(refused, !keeps_name, "{what}");
        assert_eq!(s.lut_profiles == before, refused, "what is refused changes nothing ({what})");
        // another profile can still be imported
        let other = folder(&write(&src, "Pack N", "New.cube", &cube(0.3)));
        s.execute("profile.import", &json!({"paths": [other]})).unwrap();
        s.close_library().unwrap();
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&aside, &file).unwrap();
        s.open_library(&*lib, false).unwrap();
        assert_eq!(applied(&s), Some(id.clone()), "{what}");
        let p = s.lut_profiles.iter().find(|p| json!(p.id) == id).unwrap();
        assert_eq!((p.name.as_str(), p.group.as_str()), ("Portra", "Pack B"), "{what}");
        assert_eq!(saturation(p), Some(json!(if keeps_name { 10.0 } else { -40.0 })), "{what}");
        assert!(s.lut_profiles.iter().any(|p| p.group == "Pack N"), "{what}");
        s.close_library().unwrap();
    }
}

/// A profile imported under the name of a deleted one gets its id. A presets.json from before that knows the deleted one's
/// file: the new profile only fills in, whatever becomes of it, and the preset has its own again once that file is back.
#[test]
fn a_profile_with_a_deleted_ones_id_does_not_replace_the_file_a_preset_knows() {
    for unreadable in [false, true] {
        for elsewhere in [false, true] {
            let what = format!("presets.json unreadable: {unreadable}, its file imported before: {elsewhere}");
            let src = TestDir::new("refs-reused-src");
            let lib = TestDir::new("refs-reused-lib");
            let mut s = Session::new().with_fs();
            s.open_library(&*lib, true).unwrap();
            let import = |s: &mut Session, from: &str, pack: &str, name: &str, red: f32| {
                let pack_dir = folder(&write(&src.join(from), pack, &format!("{name}.cube"), &cube(red)));
                s.execute("profile.import", &json!({"paths": [pack_dir]})).unwrap();
                id_of(s, name, pack)
            };
            let id = import(&mut s, "first", "Pack B", "Portra", 0.9);
            s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
            s.persist().unwrap();
            s.close_library().unwrap();
            let (file, aside) = (lib.join("presets.json"), lib.join("aside.json"));
            std::fs::copy(&file, &aside).unwrap();
            if unreadable {
                // (a folder in its place can't be read)
                std::fs::remove_file(&file).unwrap();
                std::fs::create_dir(&file).unwrap();
            }
            s.open_library(&*lib, false).unwrap();
            s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
            assert_eq!(import(&mut s, "second", "Pack B", "Portra", 0.2), id, "the id is used again ({what})");
            let own = |s: &mut Session| import(s, "first", "Film", "Original", 0.9);
            let before = elsewhere.then(|| own(&mut s));
            s.close_library().unwrap();
            if unreadable {
                std::fs::remove_dir(&file).unwrap();
            }
            std::fs::rename(&aside, &file).unwrap();
            s.open_library(&*lib, false).unwrap();
            assert_eq!(applied(&s), Some(json!(before.as_ref().unwrap_or(&id))), "{what}");
            if before.is_none() {
                // the one that fills in is followed past a rename and a change of its copy
                s.execute("profile.renameImported", &json!({"id": id, "name": "Warm"})).unwrap();
                let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
                s.close_library().unwrap();
                std::fs::write(&copy, cube(0.3)).unwrap();
                s.open_library(&*lib, false).unwrap();
                assert_eq!(applied(&s), Some(json!(id)), "fills in ({what})");
                let back = own(&mut s);
                assert_eq!(applied(&s), Some(json!(back)), "its own is back ({what})");
            }
            s.close_library().unwrap();
        }
    }
}

/// Of two profiles with the same name and group a preset keeps the one it applies, though its name finds the first: also
/// when its copy changed outside LightCraft while only one of the two settings files could be written.
#[test]
fn a_preset_keeps_its_own_of_two_profiles_with_the_same_name() {
    for second in [false, true] {
        for blocked in ["presets.json.tmp", "prefs.json.tmp"] {
            for changed_again in [false, true] {
                let what = format!("its profile is the second: {second}, {blocked} blocked, changed again: {changed_again}");
                let src = TestDir::new("refs-twins-src");
                let lib = TestDir::new("refs-twins-lib");
                let mut s = Session::new().with_fs();
                s.open_library(&*lib, true).unwrap();
                let import = |s: &mut Session, from: &str, red: f32| {
                    let pack = folder(&write(&src.join(from), "Pack B", "Portra.cube", &cube(red)));
                    let r = s.execute("profile.import", &json!({"paths": [pack]})).unwrap();
                    r["imported"][0]["id"].as_str().unwrap().to_owned()
                };
                let first = import(&mut s, "own", 0.9);
                s.execute("preset.import", &json!({"paths": [write(&src, "Presets", "portra.xmp", PRESET)]})).unwrap();
                let id = if second {
                    // deleted and imported again after another of its name
                    s.execute("profile.deleteImported", &json!({"id": first})).unwrap();
                    import(&mut s, "other", 0.6);
                    import(&mut s, "own", 0.9)
                } else {
                    import(&mut s, "other", 0.6);
                    first
                };
                assert_eq!(s.lut_profiles.iter().position(|p| p.id == id), Some(usize::from(second)), "{what}");
                let mut s = reopen(s, &lib);
                assert_eq!(applied(&s), Some(json!(id)), "{what}");
                let copy = s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap();
                s.close_library().unwrap();
                std::fs::write(&copy, cube(0.4)).unwrap();
                // (a folder in its place can't be written)
                std::fs::create_dir(lib.join(blocked)).unwrap();
                s.open_library(&*lib, false).unwrap();
                assert_eq!(applied(&s), Some(json!(id)), "followed ({what})");
                drop(s);
                std::fs::remove_dir(lib.join(blocked)).unwrap();
                if changed_again {
                    std::fs::write(&copy, cube(0.2)).unwrap();
                }
                let mut s = Session::new().with_fs();
                s.open_library(&*lib, false).unwrap();
                assert_eq!(applied(&s), Some(json!(id)), "{what}");
                s.close_library().unwrap();
            }
        }
    }
}
