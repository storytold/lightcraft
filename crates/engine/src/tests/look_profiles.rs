//! Profiles written as XMP files (`crs:PresetType="Look"`, issue #1001): both import commands make
//! them profiles (never presets), presets that name them resolve to them, their own settings apply
//! at the profile's amount, their colour table applies (in its own space, at the Amount), and the
//! library keeps them. A colour table that can't be used leaves the profile with its settings,
//! marked with the reason, and the import says so.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-look-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const TABLE_ID: &str = "0F1E2D3C4B5A69788796A5B4C3D2E1F0";

/// A colour table of our own (17 points per axis, sRGB, Amount 0–200 %) that turns colour into
/// grey: equal weights of red, green and blue.
pub(crate) fn bw_table() -> String {
    lightcraft_pipeline::color_table::decode::encode::table(17, |c| [(c[0] + c[1] + c[2]) / 3.0; 3], (0, 1, 0, 0.0, 2.0))
}

/// Printable text that isn't a colour table (characters outside its alphabet).
fn garbage_table() -> String {
    (0..6000u32).map(|i| char::from(b'#' + (i.wrapping_mul(7919) % 89) as u8)).filter(|c| !matches!(c, '<' | '>' | '&')).collect()
}

/// A profile file shaped like the third-party ones (synthetic: settings and, with `table`, a
/// colour table's text).
pub(crate) fn look_xmp(name: &str, group: Option<&str>, uuid: &str, settings: &str, table: Option<&str>) -> String {
    let table = table.map(|t| format!(r#"crs:RGBTable="{TABLE_ID}" crs:Table_{TABLE_ID}="{t}""#)).unwrap_or_default();
    let group = group.map(|g| format!(r#"<crs:Group><rdf:Alt><rdf:li xml:lang="x-default">{g}</rdf:li></rdf:Alt></crs:Group>"#)).unwrap_or_default();
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Look" crs:Cluster="Test Pack Cluster" crs:UUID="{uuid}" crs:SupportsAmount="True"
   crs:SupportsColor="True" crs:SupportsMonochrome="True" crs:SupportsHighDynamicRange="True"
   crs:SupportsNormalDynamicRange="True" crs:SupportsSceneReferred="True" crs:SupportsOutputReferred="True"
   crs:CameraModelRestriction="" crs:Copyright="Synthetic test profile" crs:ContactInfo="" crs:Version="14.0"
   crs:ProcessVersion="11.0" {settings} crs:ConvertToGrayscale="False" {table} crs:HasSettings="True">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">{name}</rdf:li></rdf:Alt></crs:Name>
  <crs:ShortName><rdf:Alt><rdf:li xml:lang="x-default">{name}</rdf:li></rdf:Alt></crs:ShortName>
  <crs:SortName><rdf:Alt><rdf:li xml:lang="x-default">{name}</rdf:li></rdf:Alt></crs:SortName>
  {group}
  <crs:Description><rdf:Alt><rdf:li xml:lang="x-default">A test profile</rdf:li></rdf:Alt></crs:Description>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

const UUID: &str = "A1B2C3D4E5F60718293A4B5C6D7E8F90";
const SETTINGS: &str = r#"crs:Highlights2012="-6" crs:Contrast2012="+30" crs:Saturation="-40""#;

/// The profile of the issue: a pack's profile with settings and a colour table, in a group named
/// after `tag`. Profile ids come from group and name, and the pipeline's registries are shared by
/// the tests running at once: each test gives its own tag, so the id it registers, replaces or
/// deletes is its own.
fn mb1(tag: &str) -> String {
    look_xmp("mb1 profile", Some(&format!("Test B&amp;W Profiles {tag}")), UUID, SETTINGS, Some(&bw_table()))
}

/// The same profile with a colour table that can't be read (in a group of its own: the pipeline's
/// registries are shared by tests running at once, and ids come from group and name).
fn mb1_damaged() -> String {
    mb1_with(&garbage_table())
}

/// A preset naming that profile (`crs:Look`), at 80 %.
fn preset_naming_mb1(uuid: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Normal" crs:UUID="77AA77AA77AA77AA77AA77AA77AA77AA" crs:Exposure2012="+0.10" crs:GrainAmount="15">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">mb1 preset</rdf:li></rdf:Alt></crs:Name>
  <crs:Look><rdf:Description crs:Name="mb1 profile" crs:Amount="0.8" crs:UUID="{uuid}">
   <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Test B&amp;W Profiles</rdf:li></rdf:Alt></crs:Group>
  </rdf:Description></crs:Look>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

fn write(dir: &Path, name: &str, text: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p.to_string_lossy().to_string()
}

fn the_profile(s: &Session) -> crate::cmd::lut_profiles::LutProfile {
    let looks: Vec<_> = s.lut_profiles.iter().filter(|p| p.look.is_some()).cloned().collect();
    assert_eq!(looks.len(), 1, "one profile: {:?}", s.lut_profiles);
    looks.into_iter().next().unwrap()
}

/// What a render job of `s` built now resolves imported profiles with.
fn info(s: &Session) -> lightcraft_pipeline::SourceInfo {
    s.media.with_profiles(Default::default())
}

fn user_presets(s: &Session) -> Vec<String> {
    s.presets.iter().filter(|p| !p.builtin).map(|p| p.name.clone()).collect()
}

/// The start of the note an import gives a profile whose colour table can't be used.
const NOTE: &str = "its colour table can't be used: ";

fn note(v: &Value) -> &str {
    v["note"].as_str().unwrap_or_default()
}

#[test]
fn profile_import_reads_a_look_xmp_as_a_profile() {
    let src = temp_dir("pimport");
    let f = write(&src, "mb1.xmp", &mb1("pimport"));
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let row = &r["imported"][0];
    assert_eq!((row["name"].as_str(), row["group"].as_str()), (Some("mb1 profile"), Some("Test B&W Profiles pimport")), "{r}");
    assert_eq!(row["colorTable"], "supported", "{r}");
    assert!(row.get("note").is_none(), "nothing to say: {r}");
    assert!(!r.to_string().contains("Table_"), "no field names in the report: {r}");
    let p = the_profile(&s);
    let look = p.look.as_ref().unwrap();
    assert_eq!(look.uuid, UUID.to_ascii_lowercase());
    assert!(look.supports_amount);
    assert_eq!(look.color_table, crate::cmd::lut_profiles::ColorTable::Supported);
    assert!(s.media.imported_profiles.table(&p.id).is_some(), "its table is registered");
    assert_eq!(look.settings["light"]["contrast"], json!(30.0), "{}", look.settings);
    assert_eq!(look.settings["light"]["highlights"], json!(-6.0));
    assert!(user_presets(&s).is_empty(), "not a preset: {:?}", user_presets(&s));
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 100})).unwrap();
    // listed with its colour table
    let list = s.execute("profiles.list", &json!({})).unwrap();
    let listed = list.as_array().unwrap().iter().find(|x| x["id"] == p.id.as_str()).cloned().unwrap();
    assert_eq!(listed["colorTable"], "supported", "{listed}");
    // the same file again: nothing added
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["existing"], true, "{r}");
    assert_eq!(s.lut_profiles.len(), 1);
    // a plain preset XMP isn't a profile
    let g = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    let r = s.execute("profile.import", &json!({"paths": [g]})).unwrap();
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn preset_import_routes_a_look_xmp_to_the_profiles() {
    let src = temp_dir("presimport");
    let f = write(&src, "mb1.xmp", &mb1("presimport"));
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"], json!([]), "no preset: {r}");
    assert_eq!(r["failed"], json!([]), "{r}");
    assert_eq!(r["lookProfiles"][0]["name"], "mb1 profile", "{r}");
    assert_eq!(r["lookProfiles"][0]["colorTable"], "supported", "{r}");
    assert!(!r.to_string().contains("RGBTable"), "{r}");
    assert!(user_presets(&s).is_empty());
    the_profile(&s);
    // a dry run keeps nothing
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [f], "dryRun": true})).unwrap();
    assert_eq!(r["lookProfiles"][0]["name"], "mb1 profile", "{r}");
    assert!(s.lut_profiles.is_empty());
    let _ = std::fs::remove_dir_all(&src);
}

/// A pack mixes presets and profiles: from a zip, in either order, and through either command
/// (the app's Import Presets hands a zip to both), the profile is imported once and the preset
/// names it.
#[test]
fn a_zip_of_a_preset_and_its_profile_works_in_either_order() {
    let src = temp_dir("zip");
    let profile = mb1("zip");
    let preset = preset_naming_mb1(UUID);
    let orders: [Vec<(&str, &[u8])>; 2] = [
        vec![("Pack/Profiles/mb1.xmp", profile.as_bytes()), ("Pack/Presets/mb1 preset.xmp", preset.as_bytes())],
        vec![("Pack/Presets/mb1 preset.xmp", preset.as_bytes()), ("Pack/Profiles/mb1.xmp", profile.as_bytes())],
    ];
    for (i, entries) in orders.iter().enumerate() {
        let zip = src.join(format!("pack{i}.zip"));
        std::fs::write(&zip, crate::preset_import::tests::zip(entries, true)).unwrap();
        let zip = zip.to_string_lossy().to_string();
        for both in [false, true] {
            let mut s = Session::with_demo();
            if both {
                let r = s.execute("profile.import", &json!({"paths": [zip]})).unwrap();
                assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "order {i}: {r}");
            }
            let r = s.execute("preset.import", &json!({"paths": [zip]})).unwrap();
            let p = the_profile(&s);
            assert_eq!(user_presets(&s), ["mb1 preset"], "order {i}, both {both}: {r}");
            let row = &r["imported"][0];
            assert_eq!(row["profile"]["id"], p.id.as_str(), "order {i}, both {both}: {r}");
            assert_eq!(row["unmapped"], json!([]), "its colour table is used: nothing to report: {r}");
            assert_eq!(r["lookProfiles"][0]["existing"].as_bool().unwrap_or(false), both, "{r}");
            // applying the preset puts the profile on the photo at the preset's amount
            let photo = s.catalog.photos().next().unwrap().id;
            s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
            let id = s.presets.iter().find(|x| x.name == "mb1 preset").unwrap().id.clone();
            s.execute("preset.apply", &json!({"id": id})).unwrap();
            let d = s.develop_of(photo).unwrap();
            assert_eq!((d.profile.id.as_str(), d.profile.amount, d.grain.amount), (p.id.as_str(), 80.0, 15.0));
        }
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A preset imported before its profile (separate files) picks it up when the profile arrives,
/// and lets go of it when the profile is deleted.
#[test]
fn presets_resolve_again_when_a_look_profile_comes_and_goes() {
    let src = temp_dir("later");
    let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    // (found by its UUID; in a group of its own since it is deleted below)
    let profile = write(&src, "mb1.xmp", &mb1_in("Deleted Pack", &bw_table()));
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    assert_eq!(r["imported"][0]["unmapped"], json!(["Profile “mb1 profile” (not imported yet)"]), "{r}");
    s.execute("preset.import", &json!({"paths": [profile]})).unwrap();
    let p = the_profile(&s);
    let named = |s: &Session| s.presets.iter().find(|x| x.name == "mb1 preset").unwrap().settings["profile"].get("id").cloned();
    assert_eq!(named(&s), Some(json!(p.id)));
    s.execute("profile.deleteImported", &json!({"id": p.id})).unwrap();
    assert_eq!(named(&s), None);
    let _ = std::fs::remove_dir_all(&src);
}

/// A store whose `prefs.json` can be made to fail (a full disk), the rest in memory.
struct PrefsFail {
    files: lightcraft_catalog::MemStore,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl lightcraft_catalog::Store for PrefsFail {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name == "prefs.json" && self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "prefs-fail".into()
    }
}

/// A profile imported while the library's preferences can't be written is still this session's (the command says
/// the save failed): a preset that names it uses it at once, as after an import that saved. Before, the failed save
/// returned before the presets were resolved again, and the preset stayed without its profile while the profile
/// was there. Deleting it while the save fails likewise leaves no preset naming it.
#[test]
fn a_failed_prefs_save_still_resolves_the_presets_naming_a_profile() {
    let src = temp_dir("prefsfail");
    let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    let profile = write(&src, "mb1.xmp", &mb1("prefsfail"));
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let files = PrefsFail { files: lightcraft_catalog::MemStore::new(), fail: fail.clone() };
    let stores = crate::library::LibraryStores {
        dir: "prefs-fail".into(),
        catalog: Box::new(lightcraft_catalog::MemStore::new()),
        files: Box::new(files),
        on_disk: false,
    };
    let mut s = Session::new();
    s.open_library_in(stores, false).unwrap();
    s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    let named = |s: &Session| s.presets.iter().find(|x| x.name == "mb1 preset").unwrap().settings["profile"].get("id").cloned();
    assert_eq!(named(&s), None, "not imported yet");
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    for cmd in ["profile.import", "preset.import"] {
        let r = s.execute(cmd, &json!({"paths": [&profile]})).unwrap();
        assert!(r["notSaved"].is_string(), "{cmd}: the save failed and the command says so: {r}");
        let p = the_profile(&s);
        assert_eq!(named(&s), Some(json!(p.id)), "{cmd}: the preset uses the profile the session has");
        let r = s.execute("profile.deleteImported", &json!({"id": p.id}));
        assert!(r.is_err(), "{r:?}");
        // a failed save changes nothing: the profile is still there, and the preset still names it
        assert_eq!(the_profile(&s).id, p.id, "{cmd}: the profile stayed");
        assert_eq!(named(&s), Some(json!(p.id)), "{cmd}: the preset still names the profile that stayed");
        // delete it with the save working, so the next round starts without it
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        s.execute("profile.deleteImported", &json!({"id": p.id})).unwrap();
        assert_eq!(named(&s), None, "{cmd}: the preset no longer names the deleted profile");
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #5769: a batch that reimports a changed profile while the library's preferences can't be written is still
/// imported whole (the presets beside the profile too), and the saved profile and its library copy stay together:
/// the library opened again has the profile as last saved, with the colour table of that save. Before, the import
/// stopped at the profile's own save, and the copy had already been overwritten with the new file's table. With the
/// save working again, the next import's replaced copy goes, and only it.
#[test]
fn a_failed_prefs_save_keeps_the_batch_going_and_the_saved_copy_with_its_settings() {
    let src = temp_dir("savepoint");
    let lib = temp_dir("savepointlib");
    let group = "Failed Save Batch";
    let v1 = look_xmp("mb1 profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
    let v2 = look_xmp("mb1 profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &v1)]})).unwrap();
    let saved = the_profile(&s);
    let contrast = |p: &crate::cmd::lut_profiles::LutProfile| p.look.as_ref().unwrap().settings["light"]["contrast"].clone();
    // the preferences can't be written (a folder in the way)
    let prefs = lib.join("prefs.json");
    std::fs::rename(&prefs, lib.join("prefs.bak")).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let bad = write(&src, "damaged.lcpreset", "{not a preset");
    let batch = json!({"paths": [write(&src, "v2.xmp", &v2), write(&src, "preset.xmp", &preset_naming_mb1(UUID)), bad.clone()]});
    let r = s.execute("preset.import", &batch).unwrap();
    // the save's error comes with what became of each file: the profile and the preset in, the damaged file not
    assert!(r["notSaved"].as_str().is_some_and(|e| e.contains("prefs")), "the failed save is said: {r}");
    assert!(r["lookProfiles"].as_array().unwrap().iter().any(|p| p["name"] == "mb1 profile"), "{r}");
    assert!(r["imported"].as_array().unwrap().iter().any(|p| p["name"] == "mb1 preset"), "{r}");
    assert!(r["failed"].as_array().unwrap().iter().any(|f| f[0] == bad.as_str()), "the rejected file is listed: {r}");
    assert!(user_presets(&s).contains(&"mb1 preset".to_string()), "the rest of the batch was imported");
    let now = the_profile(&s);
    assert_ne!(contrast(&now), contrast(&saved), "the session has the new version");
    assert_eq!(std::fs::read_to_string(&saved.file).unwrap(), v1, "the copy the saved prefs name is unchanged");
    assert_eq!(std::fs::read_to_string(&now.file).unwrap(), v2, "the new version's copy is a file of its own");
    // the app ends before any save succeeds: the library opens with the profile as saved, settings and table together
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(lib.join("prefs.bak"), &prefs).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let reopened = the_profile(&s);
    assert_eq!(contrast(&reopened), contrast(&saved), "the saved settings");
    assert_eq!(std::fs::read_to_string(&reopened.file).unwrap(), v1, "and the copy saved with them");
    // saved this time: the new copy is the profile's, and the one it replaced is gone
    s.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &v2)]})).unwrap();
    let now = the_profile(&s);
    assert_eq!(std::fs::read_to_string(&now.file).unwrap(), v2);
    assert!(!Path::new(&reopened.file).exists() || reopened.file == now.file, "the replaced copy is removed once saved");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, on a volume that reports no file ids: a copy no save named, replaced by a newer one of the same length
/// while the preferences can't be written, can't be told apart from it and stays; the save that lands later tries it
/// again, with the copy the saved preferences named. Before, the uncertain copy was forgotten at once and stayed for good.
#[test]
fn an_uncertain_copy_no_save_named_is_tried_again_by_the_next_save() {
    let src = temp_dir("noidunsaved");
    let lib = temp_dir("noidunsavedlib");
    let version = |contrast: u32| look_xmp("noid look", Some("No Ids Unsaved"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let import = |s: &mut Session, contrast: u32| {
        s.execute("profile.import", &json!({"paths": [write(&src, "noid.xmp", &version(contrast))]})).unwrap();
        PathBuf::from(the_profile(s).file)
    };
    let saved = import(&mut s, 10);
    // the preferences can't be written (a folder in the way)
    let prefs = lib.join("prefs.json");
    std::fs::rename(&prefs, lib.join("prefs.bak")).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let no_ids = crate::cmd::lut_profiles::without_file_ids(no_id);
    let unsaved = import(&mut s, 100);
    let newest = import(&mut s, 200);
    assert!(no_id(&unsaved) && unsaved != newest && unsaved != saved);
    assert_eq!(std::fs::metadata(&unsaved).unwrap().len(), std::fs::metadata(&newest).unwrap().len());
    assert!(unsaved.exists(), "can't be told apart from the newest copy, so it stays");
    assert!(saved.exists(), "the saved preferences name it");
    drop(no_ids);
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(lib.join("prefs.bak"), &prefs).unwrap();
    s.save_prefs().unwrap();
    assert!(!unsaved.exists(), "the uncertain copy is tried again with the save that lands");
    assert!(!saved.exists() && newest.exists());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a batch whose profile couldn't be saved with the preferences still imports the preset beside it, and the
/// preset list is saved. The library opened again (the app ended before the preferences could be saved) has the preset
/// but not the profile: the preset applies no profile the library doesn't have, and takes the profile again once it is
/// imported. Before, the saved preset kept the id of the profile that was never saved, and applied it.
#[test]
fn a_preset_saved_without_its_profile_applies_no_profile_the_library_lacks() {
    let src = temp_dir("lookunsaved");
    let lib = temp_dir("lookunsavedlib");
    let profile = write(&src, "mb1.xmp", &mb1("lookunsaved"));
    let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    let named = |s: &Session| s.presets.iter().find(|x| x.name == "mb1 preset").unwrap().settings["profile"].get("id").cloned();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    // the preferences can't be written (a folder in the way); the preset list can
    let prefs = lib.join("prefs.json");
    let _ = std::fs::remove_file(&prefs);
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let r = s.execute("preset.import", &json!({"paths": [&profile, &preset]})).unwrap();
    assert!(r["notSaved"].is_string(), "{r}");
    let id = the_profile(&s).id;
    assert_eq!(named(&s), Some(json!(id)), "the session's preset uses the profile the session has");
    assert!(std::fs::read_to_string(lib.join("presets.json")).unwrap().contains("mb1 preset"), "the preset list was saved");
    drop(s);
    std::fs::remove_dir_all(&prefs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.iter().all(|p| p.id != id), "the profile was never saved");
    assert_eq!(named(&s), None, "the preset applies no profile the library doesn't have");
    s.execute("profile.import", &json!({"paths": [&profile]})).unwrap();
    let id = the_profile(&s).id;
    assert_eq!(named(&s), Some(json!(id)), "and takes it once it is imported");
    // saved together this time: the library opened again keeps the preset's profile
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(named(&s), Some(json!(id)), "a preset whose profile the library holds keeps it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a copy's name says what it holds, so preferences that name a copy never read another version's colour
/// table with their settings, whatever this session could read. A saved Look profile's copy goes missing; the library
/// opens with its preferences readable (and their saves failing) or unreadable, and a changed version is imported: its
/// copy takes a name of its own. Opened again with the saved preferences, the profile has its old settings and its
/// table is reported missing, not the other version's. Its own text imported again, while saves fail, brings back the
/// very name the saved entry gives, and the library opened again is whole. Before, the changed version's copy took
/// the missing copy's name, when the preferences couldn't be read at open.
#[test]
fn a_copys_name_always_holds_the_bytes_its_preferences_were_saved_with() {
    for unreadable in [false, true] {
        let src = temp_dir(&format!("contentname{unreadable}"));
        let lib = temp_dir(&format!("contentnamelib{unreadable}"));
        let group = "Content Name Batch";
        let v1 = look_xmp("cn profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
        let v2 = look_xmp("cn profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
        let (prefs, aside) = (lib.join("prefs.json"), lib.join("prefs.json.away"));
        // a folder at prefs.json's name: it can be neither read nor written
        let block = || {
            std::fs::rename(&prefs, &aside).unwrap();
            std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
        };
        let unblock = || {
            std::fs::remove_dir_all(&prefs).unwrap();
            std::fs::rename(&aside, &prefs).unwrap();
        };
        let open = || {
            let mut s = Session::new().with_fs();
            s.open_library(&lib, false).unwrap();
            s
        };
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &v1)]})).unwrap();
        let saved = the_profile(&s);
        s.close_library().unwrap();
        drop(s);
        std::fs::remove_file(&saved.file).unwrap();
        if unreadable {
            block();
        }
        let mut s = open();
        if !unreadable {
            block();
        }
        let r = s.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &v2)]})).unwrap();
        assert!(r["notSaved"].is_string(), "{r}");
        assert_eq!(the_profile(&s).id, saved.id, "unreadable {unreadable}");
        assert_ne!(the_profile(&s).file, saved.file, "unreadable {unreadable}: the other version's copy has a name of its own");
        assert!(!Path::new(&saved.file).exists());
        drop(s);
        unblock();
        let s = open();
        let reopened = the_profile(&s);
        assert_eq!(reopened.file, saved.file, "unreadable {unreadable}: the saved preferences name the old copy");
        let (was, is) = (saved.look.clone().unwrap(), reopened.look.unwrap());
        assert_eq!(is.settings, was.settings, "unreadable {unreadable}: with the old settings");
        assert!(
            !is.table_error.is_empty() && s.media.imported_profiles.table(&saved.id).is_none(),
            "unreadable {unreadable}: its table is reported missing, not the other version's: {is:?}"
        );
        drop(s);
        // its own text again (from another file), while saves fail: the name the saved entry gives comes back
        let mut s = open();
        block();
        let r = s.execute("profile.import", &json!({"paths": [write(&src, "v1 again.xmp", &v1)]})).unwrap();
        assert!(r["notSaved"].is_string(), "{r}");
        assert_eq!(the_profile(&s).file, saved.file, "unreadable {unreadable}");
        assert_eq!(std::fs::read_to_string(&saved.file).unwrap(), v1);
        drop(s);
        unblock();
        let s = open();
        assert_eq!(the_profile(&s).file, saved.file);
        assert!(s.media.imported_profiles.table(&saved.id).is_some(), "unreadable {unreadable}: the saved entry is whole again");
        drop(s);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

/// Issue #5769: a missing copy the saved preferences name, brought back by importing its version again while saves fail,
/// is theirs again: a newer version replacing it then keeps it, for the library opened with those preferences. Before
/// (with content names alone), it counted as a copy no save had named, and went at once.
#[test]
fn a_restored_copy_the_saved_preferences_name_stays_while_saves_fail() {
    let src = temp_dir("restoredcopy");
    let lib = temp_dir("restoredcopylib");
    let version =
        |contrast: u32| look_xmp("rc profile", Some("Restored Copy"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &version(10))]})).unwrap();
    let saved = the_profile(&s);
    s.close_library().unwrap();
    drop(s);
    std::fs::remove_file(&saved.file).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let (prefs, aside) = (lib.join("prefs.json"), lib.join("prefs.json.away"));
    std::fs::rename(&prefs, &aside).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    for (name, contrast) in [("v2.xmp", 40), ("v1 again.xmp", 10), ("v3.xmp", 70)] {
        let r = s.execute("profile.import", &json!({"paths": [write(&src, name, &version(contrast))]})).unwrap();
        assert!(r["notSaved"].is_string(), "{r}");
    }
    assert!(Path::new(&saved.file).exists(), "the copy the saved preferences name stays");
    drop(s);
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(&aside, &prefs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s).file, saved.file);
    assert!(s.media.imported_profiles.table(&saved.id).is_some(), "the saved entry is whole");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, a library open in two processes (each opened it without its lock, as on a file system that can't
/// lock): the other process's saved preferences name a copy that is missing now, which this session knows nothing of.
/// A changed version imported here, under the same id, still never takes that name, so the library opened with the
/// other process's preferences reads no other version's table with their settings.
#[test]
fn a_copy_never_takes_the_name_another_process_saved() {
    let src = temp_dir("twoprocesses");
    let lib = temp_dir("twoprocesseslib");
    std::fs::create_dir_all(lib.join(lightcraft_catalog::lock::LOCK)).unwrap();
    let group = "Two Processes Batch";
    let v1 = look_xmp("tp profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
    let v2 = look_xmp("tp profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
    let mut ours = Session::new().with_fs();
    ours.open_library(&lib, true).unwrap();
    let mut theirs = Session::new().with_fs();
    theirs.open_library(&lib, false).unwrap();
    assert!(theirs.library.as_ref().and_then(|l| l.lock.as_ref()).is_some_and(|k| !k.held()), "opened without its lock");
    theirs.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &v1)]})).unwrap();
    let saved = the_profile(&theirs);
    let their_prefs = std::fs::read(lib.join("prefs.json")).unwrap();
    std::fs::remove_file(&saved.file).unwrap();
    let r = ours.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &v2)]})).unwrap();
    assert!(r["notSaved"].is_null(), "{r}");
    assert_eq!(the_profile(&ours).id, saved.id, "the id their profile has");
    assert_ne!(the_profile(&ours).file, saved.file, "not the name their preferences give");
    drop((ours, theirs));
    // their save was the last
    std::fs::write(lib.join("prefs.json"), their_prefs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let reopened = the_profile(&s);
    assert_eq!(reopened.file, saved.file);
    assert_eq!(reopened.look.unwrap().settings, saved.look.unwrap().settings);
    assert!(s.media.imported_profiles.table(&saved.id).is_none(), "no other version's table is read under their name");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, the ordinary cases of copies named after their content: the same text imported again, also from a
/// file of another name, writes nothing new; a changed version gets a copy of its own, and the old one goes with the
/// save; two `.cube` files with the same bytes under two names are two profiles with a copy each, and deleting one
/// leaves the other its copy and its table.
#[test]
fn ordinary_reimports_with_copies_named_after_their_content() {
    let src = temp_dir("contentordinary");
    let lib = temp_dir("contentordinarylib");
    let group = "Ordinary Batch";
    let v1 = look_xmp("or profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
    let v2 = look_xmp("or profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
    let profiles = lib.join("Profiles");
    let listing = || std::fs::read_dir(&profiles).unwrap().map(|e| e.unwrap().file_name()).collect::<std::collections::BTreeSet<_>>();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "a.xmp", &v1)]})).unwrap();
    let first = the_profile(&s).file;
    let before = listing();
    for name in ["a.xmp", "b.xmp"] {
        let r = s.execute("profile.import", &json!({"paths": [write(&src, name, &v1)]})).unwrap();
        assert!(r["notSaved"].is_null(), "{r}");
        assert_eq!(the_profile(&s).file, first, "{name}: the same text is the copy there");
        assert_eq!(listing(), before, "{name}: nothing new written");
    }
    s.execute("profile.import", &json!({"paths": [write(&src, "c.xmp", &v2)]})).unwrap();
    let second = the_profile(&s).file;
    assert_ne!(second, first);
    assert!(!Path::new(&first).exists(), "the replaced copy goes with the save");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), v2);
    // two files with the same bytes under two names
    let twins = src.join("Twins");
    std::fs::create_dir_all(&twins).unwrap();
    let paths = [write(&twins, "one.cube", &cube(0.4)), write(&twins, "two.cube", &cube(0.4))];
    s.execute("profile.import", &json!({"paths": paths})).unwrap();
    let cubes: Vec<_> = s.lut_profiles.iter().filter(|p| p.look.is_none()).cloned().collect();
    assert_eq!(cubes.len(), 2, "{:?}", s.lut_profiles);
    assert_ne!(cubes[0].file, cubes[1].file, "a copy each");
    s.execute("profile.deleteImported", &json!({"id": cubes[0].id})).unwrap();
    assert!(!Path::new(&cubes[0].file).exists());
    assert_eq!(std::fs::read_to_string(&cubes[1].file).unwrap(), cube(0.4), "the other keeps its copy");
    assert!(s.media.imported_profiles.lut(&cubes[1].id).is_some(), "and its table");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: the copy a reimport replaced while the preferences couldn't be written goes with the next save that
/// lands, whichever command makes it; until then it stays, as the saved preferences name it. Before, the failed
/// import forgot it, and it stayed in the library's Profiles folder for good.
#[test]
fn a_replaced_copy_goes_with_the_next_save_after_a_failed_one() {
    let src = temp_dir("savelater");
    let lib = temp_dir("savelaterlib");
    let group = "Save Later Batch";
    let v1 = look_xmp("sl1 profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
    let v2 = look_xmp("sl1 profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &v1)]})).unwrap();
    let saved = the_profile(&s);
    let prefs = lib.join("prefs.json");
    std::fs::rename(&prefs, lib.join("prefs.bak")).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &v2), write(&src, "damaged.cube", "LUT_3D_SIZE 0")]})).unwrap();
    // the save's error comes with what became of each file
    assert!(r["notSaved"].is_string(), "{r}");
    assert!(r["imported"].as_array().unwrap().iter().any(|p| p["name"] == "sl1 profile"), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "the damaged file is listed: {r}");
    let now = the_profile(&s);
    assert_ne!(now.file, saved.file);
    assert!(Path::new(&saved.file).exists(), "kept while the saved preferences name it");
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(lib.join("prefs.bak"), &prefs).unwrap();
    // another command's save lands: the preferences name the new copy now, and the old one goes
    s.execute("profile.renameImported", &json!({"id": now.id, "name": "sl1 renamed"})).unwrap();
    assert!(!Path::new(&saved.file).exists(), "the replaced copy is removed by the next save that lands");
    assert!(Path::new(&now.file).exists(), "the profile's own copy stays");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: while the preferences can't be written, each new version of a profile gets a copy of its own and
/// nothing is removed: the saved preferences may name any of them. The save that lands (here the automatic retry)
/// removes every copy no profile names, the one the saved preferences named and the ones no save named alike; so does
/// the next open, when the app ends before any save lands. Through both import commands.
#[test]
fn copies_imported_while_saves_fail_go_with_the_save_that_lands_or_the_next_open() {
    for (n, cmd) in ["profile.import", "preset.import"].into_iter().enumerate() {
        for saved_later in [true, false] {
            let src = temp_dir(&format!("failrun{n}{saved_later}"));
            let lib = temp_dir(&format!("failrunlib{n}{saved_later}"));
            let version =
                |contrast: u32| look_xmp("fr profile", Some("Fail Run"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
            let mut s = Session::new().with_fs();
            s.open_library(&lib, true).unwrap();
            s.execute(cmd, &json!({"paths": [write(&src, "a.xmp", &version(10))]})).unwrap();
            let a = the_profile(&s).file;
            let prefs = lib.join("prefs.json");
            std::fs::rename(&prefs, lib.join("prefs.bak")).unwrap();
            std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
            let mut copies = Vec::new();
            for (i, contrast) in [(1, 40), (2, 70)] {
                let r = s.execute(cmd, &json!({"paths": [write(&src, &format!("v{i}.xmp"), &version(contrast))]})).unwrap();
                assert!(r["notSaved"].is_string(), "{cmd}: {r}");
                copies.push(the_profile(&s).file);
            }
            let (b, c) = (&copies[0], &copies[1]);
            assert!(a != *b && b != c && a != *c, "{cmd}: each version has a copy of its own");
            assert_eq!(std::fs::read_to_string(&a).unwrap(), version(10), "{cmd}: the copy the saved prefs name stays as it is");
            assert!(Path::new(b).exists(), "{cmd}: nothing goes while saves fail");
            std::fs::remove_dir_all(&prefs).unwrap();
            std::fs::rename(lib.join("prefs.bak"), &prefs).unwrap();
            if saved_later {
                // the preferences can be written again: the automatic retry (each command, the frame loop) saves them
                s.persist().unwrap();
                assert!(std::fs::read_to_string(&prefs).unwrap().contains(Path::new(c).file_name().unwrap().to_str().unwrap()), "{cmd}");
            } else {
                // the app ends before any save lands: the library opened again holds the profile as saved
                drop(s);
                s = Session::new().with_fs();
                s.open_library(&lib, false).unwrap();
            }
            let left: Vec<String> = s.lut_profiles.iter().map(|p| p.file.clone()).collect();
            assert_eq!(left, [if saved_later { c.clone() } else { a.clone() }], "{cmd}, saved later {saved_later}");
            let profiles = Path::new(c).parent().unwrap();
            let listing: Vec<_> = std::fs::read_dir(profiles).unwrap().map(|e| e.unwrap().path().to_string_lossy().to_string()).collect();
            assert_eq!(listing, left, "{cmd}, saved later {saved_later}: only the copy the saved prefs name is left");
            let _ = std::fs::remove_dir_all(&src);
            let _ = std::fs::remove_dir_all(&lib);
        }
    }
}

/// Issue #5769: a library opened without its lock (here `catalog.lock` is a folder; a file system that can't lock
/// does the same) may be open in another process too, whose next save of its preferences names the replaced copy
/// again. So a save there keeps the copy, as a library closed before a save does; the library opened later with its
/// lock removes it. Before, the save removed it, and once the save kept it, nothing ever came back to it.
#[test]
fn an_unlocked_library_keeps_a_replaced_copy() {
    let src = temp_dir("unlockedcopy");
    let lib = temp_dir("unlockedcopylib");
    std::fs::create_dir_all(lib.join(lightcraft_catalog::lock::LOCK)).unwrap();
    let group = "Unlocked Copy Batch";
    let v1 = look_xmp("uc profile", Some(group), UUID, SETTINGS, Some(&bw_table()));
    let v2 = look_xmp("uc profile", Some(group), UUID, r#"crs:Contrast2012="+70""#, Some(&swap_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    assert!(s.library.as_ref().and_then(|l| l.lock.as_ref()).is_some_and(|k| !k.held()), "opened without its lock");
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &v1)]})).unwrap();
    let saved = the_profile(&s);
    s.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &v2)]})).unwrap();
    let now = the_profile(&s);
    assert_ne!(now.file, saved.file);
    assert!(Path::new(&saved.file).exists(), "the replaced copy stays: another process's preferences may name it");
    s.execute("profile.renameImported", &json!({"id": now.id, "name": "uc renamed"})).unwrap();
    assert!(Path::new(&saved.file).exists(), "and a later save keeps it too");
    assert!(Path::new(&now.file).exists());
    // opened later with its lock: no other process can name it, and no profile does, so it goes then
    drop(s);
    std::fs::remove_dir_all(lib.join(lightcraft_catalog::lock::LOCK)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.library.as_ref().and_then(|l| l.lock.as_ref()).is_some_and(|k| k.held()));
    assert!(!Path::new(&saved.file).exists(), "the copy no profile names goes at the open that holds the lock");
    assert!(Path::new(&now.file).exists());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: in a library opened without its lock, a copy this session's saves never named may still be named by
/// another process's saved preferences (both wrote the same bytes to the same free name), so a newer version replacing
/// it while saves fail keeps it too. Before, it was removed at once, with the lock or without.
#[test]
fn an_unlocked_library_keeps_a_copy_its_saves_never_named() {
    let src = temp_dir("unlockedunsaved");
    let lib = temp_dir("unlockedunsavedlib");
    std::fs::create_dir_all(lib.join(lightcraft_catalog::lock::LOCK)).unwrap();
    let version =
        |contrast: u32| look_xmp("uu profile", Some("Unlocked Unsaved"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    assert!(s.library.as_ref().and_then(|l| l.lock.as_ref()).is_some_and(|k| !k.held()), "opened without its lock");
    s.execute("profile.import", &json!({"paths": [write(&src, "a.xmp", &version(10))]})).unwrap();
    let prefs = lib.join("prefs.json");
    std::fs::rename(&prefs, lib.join("prefs.bak")).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "b.xmp", &version(40))]})).unwrap();
    assert!(r["notSaved"].is_string(), "{r}");
    let b = the_profile(&s).file;
    s.execute("profile.import", &json!({"paths": [write(&src, "c.xmp", &version(70))]})).unwrap();
    assert_ne!(the_profile(&s).file, b);
    assert!(Path::new(&b).exists(), "kept: another process's saved preferences may name it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: the preferences may name one copy for two profiles (the file is anyone's to edit, and opening
/// allows it). A copy another profile still names is never removed: not when a reimport replaces the copy of one of
/// them, nor when one of them is deleted. Once none names it, deleting the last removes it.
#[test]
fn a_copy_two_profiles_name_stays_while_one_still_names_it() {
    let src = temp_dir("sharedcopy");
    let lib = temp_dir("sharedcopylib");
    let group = "Shared Copy Batch";
    let a = |settings: &str| look_xmp("sc a", Some(group), UUID, settings, Some(&bw_table()));
    let other = |name: &str, uuid: &str| look_xmp(name, Some(group), uuid, SETTINGS, None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let paths = [
        write(&src, "a.xmp", &a(SETTINGS)),
        write(&src, "b.xmp", &other("sc b", "B1B2C3D4E5F60718293A4B5C6D7E8F90")),
        write(&src, "c.xmp", &other("sc c", "C1B2C3D4E5F60718293A4B5C6D7E8F90")),
    ];
    s.execute("profile.import", &json!({"paths": paths})).unwrap();
    let id = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone();
    let file = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().file.clone();
    // b and c name a's copy, in the saved preferences, and the library opens with them so
    let shared = file(&s, "sc a");
    for p in s.lut_profiles.iter_mut().filter(|p| p.name != "sc a") {
        p.file = shared.clone();
    }
    s.save_prefs().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!((file(&s, "sc b"), file(&s, "sc c")), (shared.clone(), shared.clone()));
    // a reimported with new settings gets a copy of its own; the one it replaced is still b's and c's
    s.execute("profile.import", &json!({"paths": [write(&src, "a2.xmp", &a(r#"crs:Contrast2012="+70""#))]})).unwrap();
    assert_ne!(file(&s, "sc a"), shared);
    assert!(Path::new(&shared).exists(), "a copy other profiles name isn't removed with the one replaced");
    s.execute("profile.deleteImported", &json!({"id": id(&s, "sc b")})).unwrap();
    assert!(Path::new(&shared).exists(), "nor when one of them is deleted");
    s.execute("profile.deleteImported", &json!({"id": id(&s, "sc c")})).unwrap();
    assert!(!Path::new(&shared).exists(), "the last one deleted takes it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a profile may name its copy under another spelling (`Profiles/../Profiles/x.xmp`, another letter case
/// on a folder that ignores it, a link): the copy is still that profile's. A reimport that replaces the copy of another
/// profile naming the same file, and the deletion of a profile naming it as it is spelled, keep it for the other. Before, only the
/// same path counted, and the copy was removed from under the profile that names it otherwise.
#[test]
fn a_copy_another_profile_names_under_another_spelling_stays() {
    let src = temp_dir("spelledcopy");
    let lib = temp_dir("spelledcopylib");
    let group = "Spelled Copy Batch";
    let a = |settings: &str| look_xmp("sp a", Some(group), UUID, settings, Some(&bw_table()));
    let other = |name: &str, uuid: &str| look_xmp(name, Some(group), uuid, SETTINGS, None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let paths = [
        write(&src, "a.xmp", &a(SETTINGS)),
        write(&src, "b.xmp", &other("sp b", "B1B2C3D4E5F60718293A4B5C6D7E8F90")),
        write(&src, "c.xmp", &other("sp c", "C1B2C3D4E5F60718293A4B5C6D7E8F90")),
    ];
    s.execute("profile.import", &json!({"paths": paths})).unwrap();
    let id = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone();
    let file = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().file.clone();
    let shared = PathBuf::from(file(&s, "sp a"));
    let folder = shared.parent().unwrap();
    // b names a's copy through the folder's parent: one file, another path
    let spelled = folder.join("..").join(folder.file_name().unwrap()).join(shared.file_name().unwrap());
    assert_ne!(spelled, shared);
    let set_file = |s: &mut Session, name: &str, f: &Path| {
        s.lut_profiles.iter_mut().find(|p| p.name == name).unwrap().file = f.to_string_lossy().to_string();
        s.save_prefs().unwrap();
    };
    set_file(&mut s, "sp b", &spelled);
    // a reimported with new settings gets a copy of its own, and the save that names it lands
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "a2.xmp", &a(r#"crs:Contrast2012="+70""#))]})).unwrap();
    assert!(r["notSaved"].is_null(), "{r}");
    assert_ne!(PathBuf::from(file(&s, "sp a")), shared);
    assert!(shared.exists(), "a copy another profile names under another spelling isn't removed with the one replaced");
    // c names the copy as it is spelled, b otherwise: deleting c leaves it to b
    set_file(&mut s, "sp c", &shared);
    s.execute("profile.deleteImported", &json!({"id": id(&s, "sp c")})).unwrap();
    assert!(shared.exists(), "nor when a profile naming it is deleted");
    assert_eq!(PathBuf::from(file(&s, "sp b")), spelled);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a library whose `prefs.json` couldn't be read when it opened (here a folder stands at its name) never
/// writes it, and that file may name any copy in the Profiles folder. So a copy this session wrote is not one "no save
/// ever named": a newer version replacing it keeps it. Before, it was removed at once, as if no prefs could name it.
#[test]
fn a_copy_is_kept_when_the_prefs_could_not_be_read_at_open() {
    let src = temp_dir("unreadprefs");
    let lib = temp_dir("unreadprefslib");
    let version =
        |contrast: u32| look_xmp("ur profile", Some("Unread Prefs"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    drop(s);
    let prefs = lib.join("prefs.json");
    let _ = std::fs::remove_file(&prefs);
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.library.as_ref().unwrap().lock.as_ref().is_some_and(|k| k.held()), "the lock is held: only the prefs keep the copy");
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "a.xmp", &version(10))]})).unwrap();
    assert!(r["notSaved"].is_string(), "{r}");
    let a = the_profile(&s).file;
    s.execute("profile.import", &json!({"paths": [write(&src, "b.xmp", &version(40))]})).unwrap();
    assert_ne!(the_profile(&s).file, a);
    assert!(Path::new(&a).exists(), "kept: the prefs.json that couldn't be read may name it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: two profiles that share one copy through a link (one names the link, one the file) each keep it while
/// the other is deleted, and the one left still renders with its colour table after the library is opened again.
/// Before, only the same path counted: deleting the one naming the file removed it, and the link led nowhere.
#[cfg(unix)]
#[test]
fn a_copy_two_profiles_share_through_a_link_stays_while_one_is_deleted() {
    let src = temp_dir("linkedcopy");
    let lib = temp_dir("linkedcopylib");
    let group = "Linked Copy Batch";
    let look = |name: &str, uuid: &str| look_xmp(name, Some(group), uuid, SETTINGS, Some(&bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let paths = [write(&src, "a.xmp", &look("lk a", UUID)), write(&src, "b.xmp", &look("lk b", "B1B2C3D4E5F60718293A4B5C6D7E8F90"))];
    s.execute("profile.import", &json!({"paths": paths})).unwrap();
    let profile = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).cloned().unwrap();
    let shared = PathBuf::from(profile(&s, "lk a").file);
    let link = shared.with_file_name("linked.xmp");
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    // b reads a's copy through the link, in the saved preferences, and the library opens with them so
    s.lut_profiles.iter_mut().find(|p| p.name == "lk b").unwrap().file = link.to_string_lossy().to_string();
    s.save_prefs().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(PathBuf::from(profile(&s, "lk b").file), link);
    s.execute("profile.deleteImported", &json!({"id": profile(&s, "lk a").id})).unwrap();
    assert!(shared.exists(), "the file a profile reads through a link stays when the one naming it is deleted");
    let b = profile(&s, "lk b").id;
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.media.imported_profiles.table(&b).is_some(), "b still renders with its colour table");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, the whole case: the saved `prefs.json` names a profile's copy, and the library opens while that file
/// can't be read (a folder at its name), so the profile is missing. It is imported again, then a changed version; the
/// library is opened once more with `prefs.json` readable, and the profile it names still has its copy and colour
/// table. Before, the second import removed that copy as one "no save ever named".
#[test]
fn a_saved_copy_survives_a_session_whose_prefs_could_not_be_read() {
    let src = temp_dir("unreadreopen");
    let lib = temp_dir("unreadreopenlib");
    let version =
        |contrast: u32| look_xmp("urr profile", Some("Unread Reopen"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &version(10))]})).unwrap();
    assert!(r["notSaved"].is_null(), "{r}");
    let saved = the_profile(&s);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // prefs.json can't be read at the next open
    let prefs = lib.join("prefs.json");
    let aside = lib.join("prefs.json.away");
    std::fs::rename(&prefs, &aside).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.is_empty(), "the profile is missing from this session: {:?}", s.lut_profiles);
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "v1again.xmp", &version(10))]})).unwrap();
    assert!(r["notSaved"].is_string(), "{r}");
    let r = s.execute("profile.import", &json!({"paths": [write(&src, "v2.xmp", &version(40))]})).unwrap();
    assert!(r["notSaved"].is_string(), "{r}");
    assert!(Path::new(&saved.file).exists(), "the copy the unread prefs.json names is kept");
    drop(s);
    // readable again
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(&aside, &prefs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s).file, saved.file);
    assert!(s.media.imported_profiles.table(&saved.id).is_some(), "the profile it names renders with its colour table");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: the library opens while the saved `prefs.json` can't be read, so the session knows none of its profiles
/// and mints the ids they had. Importing a changed version of a saved XMP profile or `.cube` LUT then writes its copy
/// under another name: the copy the unread prefs name keeps its bytes, and renders as before once they are readable
/// again. Before, the copy was written over in place (only a profile with a copy of its own looked for a free name).
#[test]
fn a_changed_import_never_overwrites_a_copy_unread_prefs_name() {
    let src = temp_dir("unreadchanged");
    let lib = temp_dir("unreadchangedlib");
    let version =
        |contrast: u32| look_xmp("urc profile", Some("Unread Changed"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
    let cube = |hi: &str| format!("TITLE \"Unread Cube\"\nLUT_3D_SIZE 2\n0 0 0\n{hi} 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n");
    let paths = |xmp: &str, lut: &str| json!({"paths": [write(&src, "look.xmp", xmp), write(&src, "unread.cube", lut)]});
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let r = s.execute("profile.import", &paths(&version(10), &cube("1"))).unwrap();
    assert!(r["notSaved"].is_null(), "{r}");
    let saved: Vec<(String, String, Vec<u8>)> =
        s.lut_profiles.iter().map(|p| (p.id.clone(), p.file.clone(), std::fs::read(&p.file).unwrap())).collect();
    assert_eq!(saved.len(), 2, "{:?}", s.lut_profiles);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let prefs = lib.join("prefs.json");
    let aside = lib.join("prefs.json.away");
    std::fs::rename(&prefs, &aside).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.is_empty(), "{:?}", s.lut_profiles);
    let r = s.execute("profile.import", &paths(&version(40), &cube("0.5"))).unwrap();
    assert_eq!(s.lut_profiles.len(), 2, "{r}");
    for (id, file, bytes) in &saved {
        let now = s.lut_profiles.iter().find(|p| &p.id == id).unwrap();
        assert_ne!(&now.file, file, "{id}: the changed version has a copy of its own");
        assert_ne!(&std::fs::read(&now.file).unwrap(), bytes, "{id}");
        assert_eq!(&std::fs::read(file).unwrap(), bytes, "{id}: the copy the unread prefs.json names keeps its bytes");
    }
    drop(s);
    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(&aside, &prefs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    for (id, file, bytes) in &saved {
        let p = s.lut_profiles.iter().find(|p| &p.id == id).unwrap();
        assert_eq!((&p.file, &std::fs::read(&p.file).unwrap()), (file, bytes), "{id}");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a cleanup of replaced copies reads each file once, not once for each pair of a copy and a profile:
/// a batch that replaces many profiles' copies stays quick. Before, every copy was compared with every profile's file
/// on disk, two reads a pair. A copy still named (here through another spelling) stays.
#[test]
fn a_cleanup_reads_each_file_once() {
    let src = temp_dir("cleanupreads");
    let lib = temp_dir("cleanupreadslib");
    let n = 24;
    let version = |i: usize, contrast: u32| {
        look_xmp(&format!("cr {i}"), Some("Cleanup Reads"), &format!("{i:032X}"), &format!(r#"crs:Contrast2012="+{contrast}""#), None)
    };
    let batch = |contrast: u32| json!({"paths": (0..n).map(|i| write(&src, &format!("{i}.xmp"), &version(i, contrast))).collect::<Vec<_>>()});
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    assert!(s.execute("profile.import", &batch(10)).unwrap()["notSaved"].is_null());
    let old: Vec<PathBuf> = s.lut_profiles.iter().map(|p| PathBuf::from(&p.file)).collect();
    assert_eq!(old.len(), n);
    // one more profile names the first copy through the folder's parent
    let folder = old[0].parent().unwrap();
    let spelled = folder.join("..").join(folder.file_name().unwrap()).join(old[0].file_name().unwrap());
    let mut keeper = s.lut_profiles[0].clone();
    keeper.id = "lut:cleanup-reads-keeper".into();
    keeper.name = "cr keeper".into();
    keeper.file = spelled.to_string_lossy().to_string();
    keeper.look = None;
    s.lut_profiles.push(keeper);
    s.save_prefs().unwrap();
    let before = lightcraft_catalog::safe_file::identity_reads_on_this_thread();
    let r = s.execute("profile.import", &batch(40)).unwrap();
    assert!(r["notSaved"].is_null(), "{r}");
    let reads = lightcraft_catalog::safe_file::identity_reads_on_this_thread() - before;
    // each profile's file and each replaced copy once (two passes at most), never a read per pair
    assert!(reads <= 4 * (n as u64 + 1), "{reads} reads for {n} copies");
    assert!(old[0].exists(), "a copy another profile names under another spelling stays");
    assert!(old[1..].iter().all(|f| !f.exists()), "the others go");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Whether a file name marks a copy the next tests give no readable identity (as on a volume without file ids).
fn no_id(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("noid"))
}

/// Issue #5769, on a volume that reports no file ids: deleting a profile still removes its copy when the copy has
/// another length than every file a remaining profile names, whichever side's identity can't be read, as the strict
/// comparison of one pair tells two files of different lengths apart. A copy that can't be told apart (same length)
/// stays and is reported in `failed`, not silently. Before, one named file without an identity kept every copy, a copy
/// without one was always kept, and neither was reported.
#[test]
fn a_deleted_profiles_copy_without_a_file_id_goes_unless_a_kept_file_has_its_length() {
    let src = temp_dir("noidremove");
    let lib = temp_dir("noidremovelib");
    let lut = |title: &str, hi: &str| format!("TITLE \"{title}\"\nLUT_3D_SIZE 2\n0 0 0\n{hi} 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n");
    // four lengths: the value's digits make the difference (every title has 9 letters)
    let files =
        [("noid keep", "0.5"), ("base keep", "0.55"), ("base twin", "0.4"), ("base gone", "0.555"), ("noid twin", "0.45"), ("noid gone", "0.4555")];
    let paths: Vec<String> = files.iter().map(|(t, hi)| write(&src, &format!("{}.cube", t.replace(' ', "_")), &lut(t, hi))).collect();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    assert!(s.execute("profile.import", &json!({"paths": paths})).unwrap()["notSaved"].is_null());
    let copy = |s: &Session, name: &str| PathBuf::from(&s.lut_profiles.iter().find(|p| p.name == name).unwrap().file);
    let len = |p: &Path| std::fs::metadata(p).unwrap().len();
    for (name, _) in files {
        assert_eq!(no_id(&copy(&s, name)), name.starts_with("noid"), "{}", copy(&s, name).display());
    }
    // the copies have the lengths the tests rely on
    let (short, long) = (len(&copy(&s, "noid keep")), len(&copy(&s, "base keep")));
    assert_eq!((len(&copy(&s, "base twin")), len(&copy(&s, "noid twin"))), (short, long));
    assert!(len(&copy(&s, "base gone")) != short && len(&copy(&s, "base gone")) != long);
    let others = [short, long, len(&copy(&s, "base gone"))];
    assert!(!others.contains(&len(&copy(&s, "noid gone"))));
    let _no_ids = crate::cmd::lut_profiles::without_file_ids(no_id);
    let delete = |s: &mut Session, name: &str| {
        let (id, file) = (s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone(), copy(s, name));
        let r = s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
        (r["failed"].as_array().unwrap().iter().map(|f| f[0].as_str().unwrap().to_string()).collect::<Vec<_>>(), file)
    };
    for name in ["base gone", "noid gone"] {
        let (failed, file) = delete(&mut s, name);
        assert!(failed.is_empty(), "{name}: {failed:?}");
        assert!(!file.exists(), "{name}: a copy of another length than every kept file goes");
    }
    // a copy with an identity, of the length of a kept file without one; a copy without one, of a kept file's length
    for name in ["base twin", "noid twin"] {
        let (failed, file) = delete(&mut s, name);
        assert!(file.exists(), "{name}: can't be told apart, so it stays");
        assert_eq!(failed, [file.display().to_string()], "{name}: and the answer says so");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, on a volume that reports no file ids: a re-import of a changed Look removes the replaced copy when its
/// length differs from the new copy's (the only file the profile names); one of the same length can't be told apart and
/// stays, and the next save tries it again: once its identity can be read, it goes. Before, no replaced copy was ever
/// removed there, and a Look re-imported often enough ran out of copy names; then one kept as uncertain was forgotten
/// after that one save, and stayed for good.
#[test]
fn a_replaced_copy_without_a_file_id_goes_when_its_length_differs() {
    let src = temp_dir("noidreplace");
    let lib = temp_dir("noidreplacelib");
    let version = |contrast: u32| look_xmp("noid look", Some("No Ids"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let _no_ids = crate::cmd::lut_profiles::without_file_ids(no_id);
    let import = |s: &mut Session, contrast: u32| {
        let r = s.execute("profile.import", &json!({"paths": [write(&src, "noid.xmp", &version(contrast))]})).unwrap();
        assert!(r["notSaved"].is_null(), "{r}");
        PathBuf::from(the_profile(s).file)
    };
    let first = import(&mut s, 10);
    assert!(no_id(&first), "{}", first.display());
    let second = import(&mut s, 100);
    assert_ne!(first, second);
    assert!(!first.exists(), "a replaced copy of another length goes");
    let third = import(&mut s, 200);
    assert_eq!(std::fs::metadata(&second).unwrap().len(), std::fs::metadata(&third).unwrap().len());
    assert!(second.exists(), "a replaced copy of the same length can't be told apart from the new one and stays");
    // its identity can be read again (the volume answers): the next save of the preferences, whatever makes it, removes it
    drop(_no_ids);
    s.save_prefs().unwrap();
    assert!(!second.exists(), "an uncertain copy is tried again with the next save");
    assert!(third.exists(), "the profile's copy stays");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Every string in `v` equal to `from` becomes `to` (a saved path in the preferences, rewritten).
fn replace_strings(v: &mut Value, from: &str, to: &str) {
    match v {
        Value::String(t) if t == from => *t = to.to_string(),
        Value::Array(a) => a.iter_mut().for_each(|x| replace_strings(x, from, to)),
        Value::Object(o) => o.values_mut().for_each(|x| replace_strings(x, from, to)),
        _ => {}
    }
}

/// The files in the library's Profiles folder, by name.
fn profile_files(lib: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(lib.join("Profiles")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    names.sort();
    names
}

/// Issue #5769, review of the content names: the saved preferences give a Look's copy in another form than this
/// machine's (the library was moved, or made on Windows), and the copy is missing. While saves fail, a newer version
/// is imported, then the saved one again (which brings back the very name the saved entry resolves to), then a newer
/// one again. The copy the saved preferences name stays: the library opened again has the saved settings with their
/// colour table, and the copies no profile names went at that open. Put back by hand while the library is open, the
/// copy also stays through a save. Before, the restored copy counted as one no save had named, because only the exact
/// spelling of the saved path counted, and the third import removed it.
#[test]
fn a_restored_copy_named_in_another_form_stays_while_saves_fail() {
    for form in ["moved", "windows"] {
        let src = temp_dir(&format!("otherform{form}"));
        let lib = temp_dir(&format!("otherformlib{form}"));
        let version =
            |contrast: u32| look_xmp("of profile", Some("Other Form"), UUID, &format!(r#"crs:Contrast2012="+{contrast}""#), Some(&bw_table()));
        let open = || {
            let mut s = Session::new().with_fs();
            s.open_library(&lib, false).unwrap();
            s
        };
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &version(10))]})).unwrap();
        let saved = the_profile(&s);
        s.close_library().unwrap();
        drop(s);
        let name = Path::new(&saved.file).file_name().unwrap().to_str().unwrap().to_string();
        let elsewhere = match form {
            "moved" => format!("/Volumes/Old/Lib/Profiles/{name}"),
            _ => format!(r"C:\Users\x\Lib\Profiles\{name}"),
        };
        let prefs = lib.join("prefs.json");
        let mut v: Value = serde_json::from_slice(&std::fs::read(&prefs).unwrap()).unwrap();
        replace_strings(&mut v, &saved.file, &elsewhere);
        std::fs::write(&prefs, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        std::fs::remove_file(&saved.file).unwrap();
        let mut s = open();
        assert_eq!(the_profile(&s).file, elsewhere, "{form}: the missing copy keeps its saved form");
        let aside = lib.join("prefs.json.away");
        std::fs::rename(&prefs, &aside).unwrap();
        std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
        for (file, contrast) in [("v2.xmp", 40), ("v1 again.xmp", 10), ("v3.xmp", 70)] {
            let r = s.execute("profile.import", &json!({"paths": [write(&src, file, &version(contrast))]})).unwrap();
            assert!(r["notSaved"].is_string(), "{form}, {file}: {r}");
        }
        assert!(Path::new(&saved.file).exists(), "{form}: the copy the saved preferences name stays while saves fail");
        assert_eq!(profile_files(&lib).len(), 3, "{form}: nothing goes while saves fail");
        drop(s);
        std::fs::remove_dir_all(&prefs).unwrap();
        std::fs::rename(&aside, &prefs).unwrap();
        let s = open();
        let p = the_profile(&s);
        assert_eq!(p.file, saved.file, "{form}: the saved entry reads its copy here");
        assert_eq!(p.look.unwrap().settings, saved.look.clone().unwrap().settings, "{form}: with the saved settings");
        assert!(s.media.imported_profiles.table(&saved.id).is_some(), "{form}: and the colour table saved with them");
        assert_eq!(profile_files(&lib), [name.clone()], "{form}: the copies no profile names went at the open");
        drop(s);
        // the copy missing at an open again (the saved path keeps its form), then put back by hand while the library is
        // open, and a save lands: it is the file the saved entry names, so it stays
        let bytes = std::fs::read(&saved.file).unwrap();
        std::fs::remove_file(&saved.file).unwrap();
        let mut s = open();
        assert_eq!(the_profile(&s).file, elsewhere, "{form}");
        std::fs::write(&saved.file, &bytes).unwrap();
        s.save_prefs().unwrap();
        assert_eq!(profile_files(&lib), [name], "{form}: a save keeps the copy the saved entry names in its own form");
        drop(s);
        assert!(open().media.imported_profiles.table(&saved.id).is_some(), "{form}: and the library opens whole");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

/// Issue #5769: the save that lands removes only a file this app named after its content whose bytes still have that
/// hash and that no profile names. A foreign file, a copy changed by hand, a name an earlier version gave, a name in
/// another letter case or of another kind all stay; so does a copy a profile names in other letters (prefs edited by
/// hand, on a volume that ignores case). Each kind of copy (XMP, `.cube`, `.dcp`) left unnamed goes.
#[test]
fn only_an_unnamed_copy_whose_bytes_have_its_names_hash_is_removed() {
    let src = temp_dir("provablyours");
    let lib = temp_dir("provablyourslib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &look_xmp("po profile", Some("Ours"), UUID, SETTINGS, None))]})).unwrap();
    let profiles = lib.join("Profiles");
    let name_of = |f: &Path| f.file_name().unwrap().to_str().unwrap().to_string();
    let put = |f: &Path, bytes: &[u8]| {
        std::fs::write(f, bytes).unwrap();
        name_of(f)
    };
    let copy = |stem: &str, ext: &str, bytes: &[u8]| crate::cmd::lut_profiles::copy_name(&profiles, stem, ext, bytes);
    let gone = [
        put(&copy("orphan", "xmp", b"orphan xmp"), b"orphan xmp"),
        put(&copy("orphan", "cube", b"orphan cube"), b"orphan cube"),
        put(&copy("orphan", "dcp", b"orphan dcp"), b"orphan dcp"),
    ];
    let upper = copy("upper", "xmp", b"upper");
    let kept = [
        put(&copy("changed", "xmp", b"as imported"), b"changed by hand"),
        put(&profiles.join("foreign.xmp"), b"theirs"),
        put(&profiles.join("legacy-stem.xmp"), b"an earlier version's name"),
        put(&profiles.join(name_of(&upper).to_uppercase()), b"upper"),
        put(&copy("other", "txt", b"other kind"), b"other kind"),
    ];
    // a profile naming its copy in other letters
    let named = PathBuf::from(the_profile(&s).file);
    let spelled = named.with_file_name(name_of(&named).to_uppercase());
    s.lut_profiles.iter_mut().for_each(|p| p.file = spelled.to_string_lossy().to_string());
    s.save_prefs().unwrap();
    let left = profile_files(&lib);
    for f in &gone {
        assert!(!left.contains(f), "{f}: provably ours and unnamed, so it goes: {left:?}");
    }
    for f in kept.iter().chain([&name_of(&named)]) {
        assert!(left.contains(f), "{f} stays: {left:?}");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769: a library whose `prefs.json` was missing or damaged at open removes no copy then (it doesn't know which
/// the saved preferences name); with a damaged one set aside as `prefs.json.corrupt-<time>`, no save removes one
/// either while that file is there, as it is the person's to put back and may name any copy. Once it is gone, the
/// next save that lands removes the copies no profile names.
#[test]
fn no_copy_goes_while_the_saved_preferences_are_unknown() {
    let src = temp_dir("unknownprefs");
    let lib = temp_dir("unknownprefslib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "v1.xmp", &look_xmp("up profile", Some("Unknown"), UUID, SETTINGS, None))]})).unwrap();
    let copy = PathBuf::from(the_profile(&s).file);
    s.close_library().unwrap();
    drop(s);
    let prefs = lib.join("prefs.json");
    let open = || {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s
    };
    // missing: nothing goes at the open
    std::fs::remove_file(&prefs).unwrap();
    let s = open();
    assert!(s.lut_profiles.is_empty() && copy.exists(), "missing prefs.json: the copy stays at the open");
    drop(s);
    // damaged: set aside at the open, and no save removes a copy while it is there
    std::fs::write(&prefs, b"{damaged").unwrap();
    let mut s = open();
    let aside: Vec<PathBuf> = std::fs::read_dir(&lib)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("prefs.json.corrupt-"))
        .collect();
    assert_eq!(aside.len(), 1, "set aside");
    assert_eq!(std::fs::read(&aside[0]).unwrap(), b"{damaged");
    s.save_prefs().unwrap();
    assert!(copy.exists(), "kept while the set-aside prefs file is there");
    std::fs::remove_file(&aside[0]).unwrap();
    s.save_prefs().unwrap();
    assert!(!copy.exists(), "the person removed it: the next save removes the copy no profile names");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #5769, the cost: a cleanup reads the Profiles folder's names and no file while every copy is named, and reads
/// whole only a file about to go, for a library of 2,000 imported profiles.
#[test]
fn a_cleanup_reads_only_the_files_it_removes() {
    let lib = temp_dir("cleanupcost");
    let n = 2000;
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let profiles = lib.join("Profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    for i in 0..n {
        let bytes = format!("LUT_3D_SIZE 2 # {i}");
        let f = crate::cmd::lut_profiles::copy_name(&profiles, &format!("cost-{i}"), "cube", bytes.as_bytes());
        std::fs::write(&f, &bytes).unwrap();
        s.lut_profiles.push(crate::cmd::lut_profiles::LutProfile {
            id: format!("lut:cost-{i}"),
            name: format!("cost {i}"),
            group: "Cost".into(),
            file: f.to_string_lossy().to_string(),
            look: None,
            imported_as: None,
        });
    }
    let reads = |s: &mut Session| {
        let (files, ids) = (crate::cmd::lut_profiles::copies_read_on_this_thread(), lightcraft_catalog::safe_file::identity_reads_on_this_thread());
        let t = std::time::Instant::now();
        s.save_prefs().unwrap();
        let took = t.elapsed();
        let t = std::time::Instant::now();
        crate::cmd::lut_profiles::remove_unnamed_copies(s, &profiles);
        eprintln!("{n} profiles: save with cleanup {took:?}, cleanup alone {:?}", t.elapsed());
        (crate::cmd::lut_profiles::copies_read_on_this_thread() - files, lightcraft_catalog::safe_file::identity_reads_on_this_thread() - ids)
    };
    assert_eq!(reads(&mut s), (0, 0), "every copy named: names only");
    let orphan = PathBuf::from(s.lut_profiles.remove(0).file);
    let (files, ids) = reads(&mut s);
    assert!(!orphan.exists());
    assert_eq!(files, 1, "only the file that goes is read");
    assert!(ids <= n as u64 + 1, "{ids} identity reads: each named file once at most");
    let _ = std::fs::remove_dir_all(&lib);
}

/// A profile imported again by its UUID from a file that changes it (a new version) is reported as `updated`, not
/// only as `existing` (which the toast says as \"already imported\"); the same file again is `existing` alone. Before,
/// both were `existing`, and a new version was announced as already imported. A dry run says the same.
#[test]
fn a_new_version_of_a_profile_is_reported_as_updated() {
    let src = temp_dir("updatedrow");
    let mut s = Session::with_demo();
    let v1 = write(&src, "v1.xmp", &look_xmp("Versioned", Some("Version Pack"), "0DD5", SETTINGS, None));
    let v2 = write(&src, "v2.xmp", &look_xmp("Versioned", Some("Version Pack"), "0DD5", r#"crs:Contrast2012="+60""#, None));
    let renamed = write(&src, "v3.xmp", &look_xmp("Versioned Too", Some("Version Pack"), "0DD5", r#"crs:Contrast2012="+60""#, None));
    let row = |r: &Value| r["imported"][0].clone();
    let r = s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    assert!(row(&r).get("existing").is_none(), "{r}");
    let r = s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    assert_eq!((row(&r)["existing"].clone(), row(&r).get("updated").cloned()), (json!(true), None), "the same file again: {r}");
    let r = s.execute("preset.import", &json!({"paths": [v2], "dryRun": true})).unwrap();
    assert_eq!(r["lookProfiles"][0]["updated"], true, "a dry run of the new version: {r}");
    let r = s.execute("profile.import", &json!({"paths": [v2]})).unwrap();
    assert_eq!((row(&r)["existing"].clone(), row(&r)["updated"].clone()), (json!(true), json!(true)), "new settings: {r}");
    let r = s.execute("profile.import", &json!({"paths": [renamed]})).unwrap();
    assert_eq!(row(&r)["updated"], true, "a new name: {r}");
    let r = s.execute("profile.import", &json!({"paths": [renamed]})).unwrap();
    assert!(row(&r).get("updated").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A new version that changes only its colour table (the same name, group, settings and flags) is `updated` in a dry
/// run as in the import itself: both compare what the profile renders with, and the dry run publishes nothing. Before,
/// the dry run compared only the profile's description and said `existing` alone.
#[test]
fn a_new_colour_table_alone_is_reported_as_updated_in_a_dry_run_too() {
    let src = temp_dir("updatedtable");
    let mut s = Session::with_demo();
    let swap = lightcraft_pipeline::color_table::decode::encode::table(17, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
    let v1 = write(&src, "v1.xmp", &look_xmp("Tabled", Some("Table Version Pack"), "0DD6", SETTINGS, Some(&bw_table())));
    let v2 = write(&src, "v2.xmp", &look_xmp("Tabled", Some("Table Version Pack"), "0DD6", SETTINGS, Some(&swap)));
    s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    let id = s.lut_profiles.iter().find(|p| p.name == "Tabled").map(|p| p.id.clone()).unwrap();
    let rendered = s.media.imported_profiles.fingerprint(&id);
    let r = s.execute("preset.import", &json!({"paths": [v1], "dryRun": true})).unwrap();
    assert!(r["lookProfiles"][0].get("updated").is_none(), "the same file again: {r}");
    let r = s.execute("preset.import", &json!({"paths": [v2], "dryRun": true})).unwrap();
    assert_eq!((r["lookProfiles"][0]["existing"].clone(), r["lookProfiles"][0]["updated"].clone()), (json!(true), json!(true)), "dry run: {r}");
    assert_eq!(s.media.imported_profiles.fingerprint(&id), rendered, "a dry run publishes nothing");
    let r = s.execute("preset.import", &json!({"paths": [v2]})).unwrap();
    assert_eq!(r["lookProfiles"][0]["updated"], true, "the import: {r}");
    assert_ne!(s.media.imported_profiles.fingerprint(&id), rendered);
    let _ = std::fs::remove_dir_all(&src);
}

/// The AI models look at the photo with its profile: a new version of the profile under the same id is another picture
/// to them (#6851), the same file imported again is not.
#[test]
fn the_ai_models_look_again_after_a_new_version_of_the_photos_profile() {
    let src = temp_dir("modelinput");
    let mut s = Session::with_demo();
    let photo = s.active().unwrap();
    let swap = lightcraft_pipeline::color_table::decode::encode::table(17, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
    let v1 = write(&src, "v1.xmp", &look_xmp("Tabled", Some("Model Input Pack"), "0DD7", SETTINGS, Some(&bw_table())));
    let v2 = write(&src, "v2.xmp", &look_xmp("Tabled", Some("Model Input Pack"), "0DD7", SETTINGS, Some(&swap)));
    s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.profile.id = s.lut_profiles.iter().find(|p| p.name == "Tabled").map(|p| p.id.clone()).unwrap();
    s.set_develop(photo, d, "Profile").unwrap();
    let (key, settings) = s.segment_key(photo).unwrap();
    s.execute("profile.import", &json!({"paths": [v1]})).unwrap();
    assert_eq!(s.segment_key(photo).unwrap().0, key, "the same profile again: the encoding stays usable");
    s.execute("profile.import", &json!({"paths": [v2]})).unwrap();
    let (now, same) = s.segment_key(photo).unwrap();
    assert_eq!(same, settings, "the photo's settings don't change with the profile");
    assert_ne!(now, key, "another colour table: the photo is encoded again");
    let _ = std::fs::remove_dir_all(&src);
}

/// The profile's own settings are part of its look: they apply on top of the photo's sliders, in
/// proportion to the Amount (0 % = none of them), and the sliders themselves don't move.
#[test]
fn a_look_profiles_settings_apply_at_its_amount() {
    let src = temp_dir("amount");
    let f = write(&src, "mb1.xmp", &mb1("amount"));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 10})).unwrap();
    let rendered = |s: &mut Session, amount: f64| {
        s.execute("develop.profile", &json!({"id": p.id, "amount": amount})).unwrap();
        let d = s.develop_of(photo).unwrap();
        assert_eq!(d.light.contrast, 10.0, "the slider stays where the user put it");
        let e = lightcraft_pipeline::profiles::effective(&d, &info(s)).into_owned();
        (e.light.contrast, e.light.highlights, e.color.saturation, s.render_now(photo, 48, 32).unwrap().image.data)
    };
    let (c0, h0, s0, img0) = rendered(&mut s, 0.0);
    assert_eq!((c0, h0, s0), (10.0, 0.0, 0.0));
    let (c50, h50, s50, img50) = rendered(&mut s, 50.0);
    assert_eq!((c50, h50, s50), (25.0, -3.0, -20.0));
    let (c100, _, s100, _) = rendered(&mut s, 100.0);
    assert_eq!((c100, s100), (40.0, -40.0));
    let (c200, _, s200, _) = rendered(&mut s, 200.0);
    assert_eq!((c200, s200), (70.0, -80.0));
    assert_ne!(img0, img50, "the look changes the photo");
    let _ = std::fs::remove_dir_all(&src);
}

/// The library keeps a profile read from XMP, with its settings and its colour table, across a
/// restart; a list saved before colour tables were read (every table "not supported") reads the
/// table again from the library's copy.
#[test]
fn look_profiles_survive_a_restart() {
    let src = temp_dir("restartsrc");
    let lib = temp_dir("restartlib");
    let f = write(&src, "mb1.xmp", &mb1_in("Restart Pack", &bw_table()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let before = the_profile(&s);
    assert!(Path::new(&before.file).starts_with(&lib), "a copy in the library: {}", before.file);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // a new process: nothing to resolve until the library opens
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = before.id.clone();
    let mut s = Session::new().with_fs();
    assert_eq!(lightcraft_pipeline::profiles::effective(&d, &info(&s)).light.contrast, 0.0);
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before);
    assert_eq!(lightcraft_pipeline::profiles::effective(&d, &info(&s)).light.contrast, 30.0, "its settings apply again");
    assert!(s.media.imported_profiles.table(&before.id).is_some(), "its colour table applies again");

    // the list as the first version with profile XMP files saved it
    let look = s.lut_profiles.iter_mut().find_map(|p| p.look.as_mut()).unwrap();
    look.color_table = crate::cmd::lut_profiles::ColorTable::NotSupported;
    // (saved: the reopen reads that list, not the one the import saved)
    s.save_prefs().unwrap();
    let prefs = std::fs::read_to_string(lib.join("prefs.json")).unwrap();
    assert!(prefs.contains("\"notSupported\"") && !prefs.contains("\"supported\""), "the old list is the one saved");
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before, "read again: supported");
    assert!(s.media.imported_profiles.table(&before.id).is_some());
    // the copy unreadable now (an offline volume; here: moved away): the profile stays, its table
    // is "can't be read now" (not "not supported"), and the lists, the menu and a one-time notice
    // on opening say so
    let aside = PathBuf::from(format!("{}.away", before.file));
    std::fs::rename(&before.file, &aside).unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let p = the_profile(&s);
    assert_eq!(p.look.as_ref().map(|l| l.color_table), Some(crate::cmd::lut_profiles::ColorTable::Unreadable));
    assert!(p.table_note().unwrap_or_default().starts_with("its colour table can't be read now"), "{:?}", p.table_note());
    assert!(s.media.imported_profiles.table(&before.id).is_none());
    let warnings = s.take_library_warnings();
    assert!(warnings.iter().any(|w| w.contains("mb1 profile") && w.contains("can't be read now")), "{warnings:?}");
    assert!(s.take_library_warnings().is_empty(), "once");
    let list = s.execute("profiles.list", &json!({})).unwrap();
    let listed = list.as_array().unwrap().iter().find(|x| x["id"] == before.id.as_str()).cloned().unwrap();
    assert_eq!(listed["colorTable"], "unreadable", "{listed}");
    assert!(listed["note"].as_str().is_some_and(|n| n.contains("can't be read now")), "{listed}");
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let menu = s.execute("profiles.menu", &json!({})).unwrap().to_string();
    assert!(menu.contains("\"colorTable\":\"unreadable\"") && menu.contains("can't be read now"), "{menu}");
    // readable again on a later open: decoded again, supported
    s.close_library().unwrap();
    drop(s);
    std::fs::rename(&aside, &before.file).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before, "supported again");
    assert!(s.media.imported_profiles.table(&before.id).is_some());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Saved profile lists from before Look profiles (no `look` field) still load, and a `.cube`
/// profile is saved as it was.
#[test]
fn old_saved_profiles_still_load() {
    let old: Value = json!({"id": "lut:films-warm", "name": "Warm", "group": "Films", "file": "/x/Profiles/films-warm.cube"});
    let p: crate::cmd::lut_profiles::LutProfile = serde_json::from_value(old.clone()).unwrap();
    assert!(p.look.is_none());
    assert_eq!(serde_json::to_value(&p).unwrap(), old, "a .cube profile is saved as before");
}

/// A colour table that can't be read (text outside its alphabet), or of a kind not known (a
/// colour space code past the known ones): the profile is kept with its settings, and the import,
/// the list and a preset naming it say why.
#[test]
fn a_colour_table_that_cant_be_used_is_reported_with_its_reason() {
    let src = temp_dir("damaged");
    let unknown_space = lightcraft_pipeline::color_table::decode::encode::table(2, |c| c, (9, 1, 0, 0.0, 2.0));
    for (text, reason) in [(mb1_damaged(), "is not part of its encoding"), (mb1_with(&unknown_space), "colour space (9)")] {
        let f = write(&src, "mb1.xmp", &text);
        let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
        let mut s = Session::with_demo();
        let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
        let row = &r["imported"][0];
        assert_eq!(row["colorTable"], "notSupported", "{r}");
        assert!(note(row).starts_with(NOTE) && note(row).contains(reason), "{r}");
        let p = the_profile(&s);
        assert!(s.media.imported_profiles.table(&p.id).is_none());
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = p.id.clone();
        assert_eq!(lightcraft_pipeline::profiles::effective(&d, &info(&s)).light.contrast, 30.0, "its settings still apply");
        let list = s.execute("profiles.list", &json!({})).unwrap();
        let listed = list.as_array().unwrap().iter().find(|x| x["id"] == p.id.as_str()).cloned().unwrap();
        assert_eq!(listed["colorTable"], "notSupported", "{listed}");
        let r = s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
        let line = r["imported"][0]["unmapped"][0].as_str().unwrap_or_default().to_string();
        assert!(line.starts_with("Profile “mb1 profile” (its colour table can't be used: ") && line.contains(reason), "{r}");
        // imported again with a good table: the same profile, now with its table
        let f = write(&src, "mb1.xmp", &mb1_with(&bw_table()));
        let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
        assert_eq!((r["imported"][0]["existing"].as_bool(), r["imported"][0]["colorTable"].as_str()), (Some(true), Some("supported")), "{r}");
        assert!(s.media.imported_profiles.table(&p.id).is_some());
        s.execute("profile.deleteImported", &json!({"id": p.id})).unwrap();
        assert!(s.media.imported_profiles.table(&p.id).is_none(), "deleting the profile forgets its table");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// The profile with colour table `table`, in a group of its own (see [`mb1_damaged`]).
fn mb1_with(table: &str) -> String {
    mb1_in("Damaged Tables", table)
}

/// The profile in group `group` with colour table `table`: tests that unregister or delete it
/// use a group of their own, so the profile id they touch is theirs.
fn mb1_in(group: &str, table: &str) -> String {
    look_xmp("mb1 profile", Some(group), UUID, SETTINGS, Some(table))
}

/// The colour table is part of the render: a table that makes colour grey renders the photo grey
/// at 100 %, not at 0 %; a profile without an Amount applies its table fully at any Amount.
#[test]
fn a_profiles_colour_table_renders() {
    let src = temp_dir("render");
    // no settings of its own: the table is the whole look
    let f = write(&src, "bw.xmp", &look_xmp("Grey", Some("Tables"), "B0B0", "", Some(&bw_table())));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let spread = |s: &mut Session, amount: f64| {
        s.execute("develop.profile", &json!({"id": p.id, "amount": amount})).unwrap();
        let img = s.render_now(photo, 48, 32).unwrap().image;
        img.data.iter().map(|px| px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2])).max().unwrap_or(0)
    };
    let none = spread(&mut s, 0.0);
    assert!(none > 20, "a colourful photo");
    assert!(spread(&mut s, 100.0) <= 2, "grey through the table");
    // half of it: well away from both ends (a render that skipped the table at a part Amount would be the colourful
    // photo, one that applied it whole would be grey)
    let half = spread(&mut s, 50.0);
    assert!(half >= none / 4 && half <= none * 3 / 4, "half of it: {half} of {none}");
    // SupportsAmount="False": the table applies fully whatever the Amount
    let fixed =
        look_xmp("Grey", Some("Tables"), "B0B0", "", Some(&bw_table())).replace(r#"crs:SupportsAmount="True""#, r#"crs:SupportsAmount="False""#);
    let f = write(&src, "bw.xmp", &fixed);
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(s.media.imported_profiles.table(&p.id).map(|t| t.amount), Some([1.0, 1.0]));
    assert!(spread(&mut s, 30.0) <= 2);
    let _ = std::fs::remove_dir_all(&src);
}

/// A `.cube` LUT's text: every colour to `v` (grey), 2 points per axis.
fn cube(v: f64) -> String {
    let mut t = String::from("LUT_3D_SIZE 2\n");
    for _ in 0..8 {
        t += &format!("{v} {v} {v}\n");
    }
    t
}

/// What session `s` resolves profile `id` to: a `.cube` LUT, a look, or nothing.
fn kind(s: &Session, id: &str) -> (bool, bool) {
    (s.media.imported_profiles.lut(id).is_some(), s.media.imported_profiles.look(id).is_some())
}

/// Profile ids are only unique within a library: two libraries giving the same id to a `.cube`
/// profile and to a profile read from XMP never leave the other library's registration behind
/// when the session switches between them (cube → look → cube), and a library without the id
/// leaves nothing under it.
#[test]
fn switching_libraries_registers_each_profile_whole() {
    let src = temp_dir("switchsrc");
    let (a, b, c) = (temp_dir("switch-a"), temp_dir("switch-b"), temp_dir("switch-c"));
    let pack = src.join("Kind Pack");
    std::fs::create_dir_all(&pack).unwrap();
    let cube_file = write(&pack, "kind.cube", &cube(0.5));
    let look_file = write(&src, "kind.xmp", &look_xmp("kind", Some("Kind Pack"), "C0C0", SETTINGS, None));
    let id = "lut:kind-pack-kind";
    let mut s = Session::new().with_fs();
    s.open_library(&a, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id, "{r}");
    s.close_library().unwrap();
    s.open_library(&b, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [look_file]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id, "the same id in this library: {r}");
    assert_eq!(kind(&s, id), (false, true), "a look now, not the other library's cube");
    s.close_library().unwrap();
    s.open_library(&a, false).unwrap();
    assert_eq!(kind(&s, id), (true, false), "library A: the cube, without B's look");
    s.close_library().unwrap();
    s.open_library(&b, false).unwrap();
    assert_eq!(kind(&s, id), (false, true), "library B: the look, without A's cube");
    s.close_library().unwrap();
    s.open_library(&c, true).unwrap();
    assert_eq!(kind(&s, id), (false, false), "a library without it: nothing under its id");
    assert_eq!(s.media.imported_profiles.fingerprint(id), 0);
    let _ = cube_file;
    for d in [&src, &a, &b, &c] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A profile imported again by its UUID with other settings renders afresh (its photos' cached
/// views and thumbnails are keyed by its content); imported again unchanged, the keys stay.
#[test]
fn reimporting_a_look_profile_keys_cached_renders_by_its_content() {
    let src = temp_dir("rekey");
    let tag = "rekey";
    let f = write(&src, "mb1.xmp", &mb1(tag));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 100})).unwrap();
    let key = |s: &Session| {
        let ph = s.catalog.photo(photo).unwrap().clone();
        (s.view_key(&ph, true), s.media.camera_profile_salt(&ph, &p.id))
    };
    let first = key(&s);
    assert_ne!(first.1, 0, "the profile's content is part of the key");
    // the same file again: the same keys
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(key(&s), first, "unchanged: the cached renders stay valid");
    // the same UUID with other settings: new keys
    let other = look_xmp("mb1 profile", Some(&format!("Test B&amp;W Profiles {tag}")), UUID, r#"crs:Contrast2012="+60""#, Some(&bw_table()));
    let g = write(&src, "mb1-v2.xmp", &other);
    s.execute("profile.import", &json!({"paths": [g]})).unwrap();
    assert_eq!(the_profile(&s).id, p.id);
    let second = key(&s);
    assert_ne!(second.0, first.0, "replaced: the view renders afresh");
    assert_ne!(second.1, first.1);
    // and back: the first keys again (the content decides, not when it was imported)
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(key(&s), first);
    let _ = std::fs::remove_dir_all(&src);
}

/// Imported again under its UUID with another name and group, the profile keeps its id and takes
/// the new name, group and file (the library's copy is replaced); a dry run shows that without
/// changing anything, and presets of the dry run resolve to the updated profile.
#[test]
fn reimporting_by_uuid_updates_name_group_and_copy() {
    let src = temp_dir("rename");
    let lib = temp_dir("renamelib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let f = write(&src, "mb1.xmp", &mb1("rename"));
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let before = the_profile(&s);
    let renamed = look_xmp("mb1 renamed", Some("Renamed Pack"), UUID, r#"crs:Contrast2012="+55""#, None);
    let g = write(&src, "renamed.xmp", &renamed);
    // dry run: reported as the new file has it, nothing changes
    let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    let r = s.execute("preset.import", &json!({"paths": [g, preset], "dryRun": true})).unwrap();
    let row = &r["lookProfiles"][0];
    assert_eq!(
        (row["id"].as_str(), row["name"].as_str(), row["group"].as_str()),
        (Some(before.id.as_str()), Some("mb1 renamed"), Some("Renamed Pack")),
        "{r}"
    );
    assert_eq!(row["existing"], true, "{r}");
    assert!(row.get("note").is_none(), "the new file has no table: {r}");
    assert_eq!(r["imported"][0]["profile"]["id"], before.id.as_str(), "{r}");
    assert_eq!(r["imported"][0]["unmapped"], json!([]), "resolved against the updated profile (no table): {r}");
    assert_eq!(the_profile(&s), before, "a dry run changes nothing");
    assert!(std::fs::read_to_string(&before.file).unwrap().contains("mb1 profile"));
    // for real
    let r = s.execute("profile.import", &json!({"paths": [g]})).unwrap();
    assert_eq!(r["imported"][0]["existing"], true, "{r}");
    let after = the_profile(&s);
    assert_eq!((after.id.as_str(), after.name.as_str(), after.group.as_str()), (before.id.as_str(), "mb1 renamed", "Renamed Pack"));
    assert_eq!(after.look.as_ref().unwrap().settings["light"]["contrast"], json!(55.0));
    assert_eq!(std::fs::read_to_string(&after.file).unwrap(), renamed, "the library's copy is the new file");
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = after.id.clone();
    assert_eq!(lightcraft_pipeline::profiles::effective(&d, &info(&s)).light.contrast, 55.0);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// What a profile's file sets that its look can't apply (an active Point Color here) is reported
/// on its import row, not dropped without a word; its vignette's style is part of its look.
#[test]
fn a_look_reports_what_it_leaves_out_and_keeps_its_vignette_style() {
    let src = temp_dir("leftout");
    let settings = r#"crs:Contrast2012="+20" crs:PostCropVignetteAmount="-30" crs:PostCropVignetteStyle="3""#;
    let points = r#"<crs:PointColors><rdf:Seq><rdf:li>0.5, 0.6, 0.7, 0.2, 0.3, 0.1, 0.0, 0.5, 0.1, 0.2, 0.3, 0.4, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0</rdf:li></rdf:Seq></crs:PointColors>"#;
    let text = look_xmp("Points", Some("Leftout Pack"), "D0D0", settings, None).replace("<crs:Description>", &format!("{points}<crs:Description>"));
    let f = write(&src, "points.xmp", &text);
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let row = &r["imported"][0];
    let unmapped: Vec<&str> = row["unmapped"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    assert!(unmapped.iter().any(|u| u.contains("Point")), "Point Color reported: {r}");
    assert!(!unmapped.iter().any(|u| u.contains("Support") || u.contains("Table") || u.contains("Copyright")), "no profile fields: {r}");
    let p = the_profile(&s);
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = p.id.clone();
    let e = lightcraft_pipeline::profiles::effective(&d, &info(&s)).into_owned();
    assert_eq!(e.vignette.amount, -30.0);
    assert_eq!(e.vignette.style, lightcraft_develop::VignetteStyle::PaintOverlay, "the look's vignette style");
    // its white balance (or framing) isn't part of the look: left out, and said so (before, it was dropped without a
    // word); an As Shot white balance changes nothing and says nothing
    let wb = r#"crs:WhiteBalance="Custom" crs:Temperature="3200" crs:Tint="+12" crs:Contrast2012="+20""#;
    let r =
        s.execute("profile.import", &json!({"paths": [write(&src, "wb.xmp", &look_xmp("Warm", Some("Leftout Pack"), "D2D2", wb, None))]})).unwrap();
    assert_eq!(r["imported"][0]["unmapped"], json!(["White balance"]), "{r}");
    let as_shot = r#"crs:WhiteBalance="As Shot" crs:Contrast2012="+20""#;
    let r = s
        .execute("profile.import", &json!({"paths": [write(&src, "shot.xmp", &look_xmp("Shot", Some("Leftout Pack"), "D3D3", as_shot, None))]}))
        .unwrap();
    assert!(r["imported"][0].get("unmapped").is_none(), "{r}");
    // a look without anything left out reports nothing
    let g = write(&src, "plain.xmp", &look_xmp("Plain", Some("Leftout Pack"), "D1D1", SETTINGS, None));
    let r = s.execute("profile.import", &json!({"paths": [g]})).unwrap();
    assert!(r["imported"][0].get("unmapped").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// XMP files that can't be read in a folder or a zip are reported (a preset XMP among them is
/// passed over); a zip holding a profile and a damaged preset gives the profile and reports the
/// preset.
#[test]
fn unreadable_xmp_files_in_folders_and_zips_are_reported() {
    let src = temp_dir("unreadable");
    let pack = src.join("Bad Pack");
    std::fs::create_dir_all(&pack).unwrap();
    write(&pack, "good.xmp", &look_xmp("Good", Some("Bad Pack"), "E0E0", SETTINGS, None));
    write(&pack, "broken.xmp", "<x:xmpmeta><rdf:RDF");
    write(&pack, "preset.xmp", &preset_naming_mb1(UUID));
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{r}");
    assert_eq!(failed[0][0], "broken", "{r}");
    // a zip: the same, and through Import Presets with a damaged .lcpreset
    let look = look_xmp("Zipped", Some("Bad Zip"), "E1E1", SETTINGS, None);
    let zip = src.join("bad.zip");
    let entries: [(&str, &[u8]); 3] =
        [("Bad/zipped.xmp", look.as_bytes()), ("Bad/broken.xmp", b"<x:xmpmeta><rdf:RDF"), ("Bad/damaged.lcpreset", b"{ not json")];
    std::fs::write(&zip, crate::preset_import::tests::zip(&entries, true)).unwrap();
    let zip = zip.to_string_lossy().to_string();
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [zip]})).unwrap();
    assert!(r["failed"].as_array().unwrap().iter().any(|f| f[0] == "broken"), "{r}");
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [zip]})).unwrap();
    assert_eq!(r["lookProfiles"][0]["name"], "Zipped", "the profile is imported: {r}");
    let failed = r["failed"].to_string();
    assert!(failed.contains("damaged.lcpreset"), "the damaged preset is reported: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A colour table that swaps red and green (sRGB, Amount 0–200 %).
fn swap_table() -> String {
    lightcraft_pipeline::color_table::decode::encode::table(17, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0))
}

/// The same id with a colour table in one library and without one in another: switching libraries
/// leaves no table registered where the profile has none (a saved look without a table clears any
/// table under its id), and brings it back where it has one.
#[test]
fn switching_libraries_clears_a_table_the_profile_does_not_have() {
    let src = temp_dir("tswitchsrc");
    let (a, b) = (temp_dir("tswitch-a"), temp_dir("tswitch-b"));
    let with = write(&src, "with.xmp", &look_xmp("Switch", Some("Table Switch"), "F0F0", SETTINGS, Some(&bw_table())));
    let without = write(&src, "without.xmp", &look_xmp("Switch", Some("Table Switch"), "F1F1", SETTINGS, None));
    let id = "lut:table-switch-switch";
    let mut s = Session::new().with_fs();
    s.open_library(&a, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [with]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id, "{r}");
    assert!(s.media.imported_profiles.table(id).is_some());
    s.close_library().unwrap();
    s.open_library(&b, true).unwrap();
    assert!(s.media.imported_profiles.table(id).is_none(), "library B doesn't have it");
    let r = s.execute("profile.import", &json!({"paths": [without]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id, "{r}");
    assert!(s.media.imported_profiles.table(id).is_none(), "its profile there has no table");
    s.close_library().unwrap();
    s.open_library(&a, false).unwrap();
    assert!(s.media.imported_profiles.table(id).is_some(), "library A: its table again");
    let in_a = s.media.imported_profiles.fingerprint(id);
    s.close_library().unwrap();
    s.open_library(&b, false).unwrap();
    assert!(s.media.imported_profiles.table(id).is_none(), "library B: the saved look without a table clears A's");
    assert!(s.media.imported_profiles.look(id).is_some());
    assert_ne!(s.media.imported_profiles.fingerprint(id), in_a, "the same id, other content: other cache keys");
    for d in [&src, &a, &b] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A profile imported again by its UUID with another colour table renders afresh (the table is
/// part of the cache keys); with the same table, the keys stay; without one, the table is gone.
#[test]
fn reimporting_with_another_table_keys_cached_renders_by_it() {
    let src = temp_dir("tablekey");
    let group = "Table Keys";
    let f = write(&src, "a.xmp", &mb1_in(group, &bw_table()));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 100})).unwrap();
    let key = |s: &Session| {
        let ph = s.catalog.photo(photo).unwrap().clone();
        s.view_key(&ph, true)
    };
    let first = key(&s);
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(key(&s), first, "the same table: the cached renders stay valid");
    let g = write(&src, "b.xmp", &mb1_in(group, &swap_table()));
    s.execute("profile.import", &json!({"paths": [g]})).unwrap();
    assert_eq!(the_profile(&s).id, p.id);
    assert_ne!(key(&s), first, "another table: the view renders afresh");
    let h = write(&src, "c.xmp", &look_xmp("mb1 profile", Some(group), UUID, SETTINGS, None));
    s.execute("profile.import", &json!({"paths": [h]})).unwrap();
    assert!(s.media.imported_profiles.table(&p.id).is_none(), "imported again without a table: none left");
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile file (`crs:PresetType="Look"`) that also carries top-level `crs:Local*` fields is a
/// profile, never a mask effect: its declared type wins, as a single file, in a folder and in a zip.
#[test]
fn a_look_with_local_fields_stays_a_profile() {
    let src = temp_dir("lookwithlocal");
    let pack = src.join("Local Look Pack");
    std::fs::create_dir_all(&pack).unwrap();
    let text =
        look_xmp("Local Look", Some("Local Look Pack"), "F0F0", &format!(r#"{SETTINGS} crs:LocalExposure2012="+0.25" crs:LocalClarity="0""#), None);
    let single = write(&src, "local-look.xmp", &text);
    write(&pack, "local-look.xmp", &text);
    let zip = src.join("local-look.zip");
    std::fs::write(&zip, crate::preset_import::tests::zip(&[("Local Look Pack/local-look.xmp", text.as_bytes())], true)).unwrap();
    for path in [single, pack.to_string_lossy().to_string(), zip.to_string_lossy().to_string()] {
        let mut s = Session::with_demo();
        let r = s.execute("preset.import", &json!({"paths": [path]})).unwrap();
        assert_eq!(r["effects"], json!([]), "not a mask effect ({path}): {r}");
        assert_eq!(r["lookProfiles"][0]["name"], "Local Look", "a profile ({path}): {r}");
        assert_eq!(the_profile(&s).name, "Local Look");
        assert!(s.mask_effects.iter().all(|e| e.name != "Local Look"), "{path}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A zip holding good presets and profiles and a damaged entry gives the good ones and reports
/// the damaged one in `failed` (it isn't dropped because the rest could be read); a local
/// adjustment preset inside is a mask effect, not a failure.
#[test]
fn a_zips_damaged_entry_is_reported_next_to_its_good_ones() {
    let src = temp_dir("zipentries");
    let look = look_xmp("Zip Good", Some("Zip Pack"), "E2E2", SETTINGS, None);
    let preset = preset_naming_mb1(UUID);
    let local = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:PresetType="Local" crs:LocalExposure2012="+0.25">
 <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Zip Brush</rdf:li></rdf:Alt></crs:Name>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let entries: [(&str, &[u8]); 4] = [
        ("Zip Pack/good.xmp", look.as_bytes()),
        ("Zip Pack/preset.xmp", preset.as_bytes()),
        ("Zip Pack/brush.xmp", local.as_bytes()),
        ("Zip Pack/damaged.lcpreset", b"{ not json"),
    ];
    let zip = src.join("mixed.zip");
    std::fs::write(&zip, crate::preset_import::tests::zip(&entries, true)).unwrap();
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [zip.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "the good preset: {r}");
    assert_eq!(r["lookProfiles"][0]["name"], "Zip Good", "the good profile: {r}");
    assert_eq!(r["effects"][0]["name"], "Zip Brush", "the brush: {r}");
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "only the damaged entry: {r}");
    assert!(failed[0][0].as_str().unwrap().ends_with("mixed.zip/Zip Pack/damaged.lcpreset"), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A strong `.cube` LUT's text: red and green swapped, blue pulled down.
fn swap_cube(blue: f64) -> String {
    let mut t = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                t += &format!("{g} {r} {}\n", f64::from(b) * blue);
            }
        }
    }
    t
}

/// `cube` as profile "Swap" of group `group` imported into `s`, on its first photo at 100 %: the
/// profile's id and the photo.
fn swap_on_first_photo(s: &mut Session, src: &Path, group: &str, cube: &str) -> (String, lightcraft_catalog::PhotoId) {
    let pack = src.join(group);
    std::fs::create_dir_all(&pack).unwrap();
    write(&pack, "swap.cube", cube);
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    (id, photo)
}

/// An export already prepared keeps its profile when another library opens before its frames
/// render: the job resolved the profile when it was built, not when it runs.
#[test]
fn an_export_in_progress_keeps_its_profile_across_a_library_switch() {
    let src = temp_dir("jobswitchsrc");
    let (a, b) = (temp_dir("jobswitch-a"), temp_dir("jobswitch-b"));
    let mut s = Session::new().with_fs();
    s.open_library(&a, true).unwrap();
    let (_, photo) = swap_on_first_photo(&mut s, &src, "Job Switch Looks", &swap_cube(0.2));
    let (space, depth) = (lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8);
    let with_profile = s.render_export(photo, 48, 32, space, depth).unwrap().image.data;
    let job = s.export_job(photo, 48, 32, space, depth).unwrap();
    s.persist().unwrap();
    s.close_library().unwrap();
    s.open_library(&b, true).unwrap();
    let r = job.run();
    assert_eq!(r.rendered.unwrap().image.data, with_profile, "the frame renders with the profile it was prepared with");
    for d in [&src, &a, &b] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A profile imported again with other content between a render job's creation and its render
/// can't put the new pixels under the job's (old) key: the job renders the content its key names.
#[test]
fn a_reimport_between_job_and_render_keeps_pixels_and_key_together() {
    let src = temp_dir("jobreimport");
    let mut s = Session::with_demo();
    let (id, photo) = swap_on_first_photo(&mut s, &src, "Job Reimport Looks", &swap_cube(0.2));
    let old = s.render_now(photo, 48, 32).unwrap().image.data;
    let job = s.render_job(photo, 48, 32, false, true).unwrap();
    let key = job.key;
    // the same profile (name, group), new content: the library's copy and the id stay
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    let (again, _) = swap_on_first_photo(&mut s, &src, "Job Reimport Looks", &swap_cube(1.0));
    assert_eq!(again, id, "the same id");
    let new = s.render_now(photo, 48, 32).unwrap().image.data;
    assert_ne!(new, old, "the new content renders differently");
    assert_ne!(s.render_job(photo, 48, 32, false, true).unwrap().key, key, "and under a new key");
    let r = job.run();
    assert_eq!(r.key, key);
    assert_eq!(r.rendered.unwrap().image.data, old, "the old key keeps the old pixels");
    let _ = std::fs::remove_dir_all(&src);
}

/// Two sessions in one process giving the same id to different profiles don't interfere: each
/// renders its own, and one deleting it leaves the other's.
#[test]
fn two_sessions_with_the_same_profile_id_dont_interfere() {
    let src = temp_dir("twosessions");
    let (one, two) = (src.join("one"), src.join("two"));
    let mut s1 = Session::with_demo();
    let (id1, photo1) = swap_on_first_photo(&mut s1, &one, "Two Session Looks", &swap_cube(0.2));
    let first = s1.render_now(photo1, 48, 32).unwrap().image.data;
    let mut s2 = Session::with_demo();
    let (id2, photo2) = swap_on_first_photo(&mut s2, &two, "Two Session Looks", &swap_cube(1.0));
    assert_eq!(id1, id2, "the same id in both sessions");
    let second = s2.render_now(photo2, 48, 32).unwrap().image.data;
    assert_ne!(first, second, "different content");
    assert_eq!(s1.render_now(photo1, 48, 32).unwrap().image.data, first, "session 1 keeps its profile");
    s2.execute("profile.deleteImported", &json!({"id": id2})).unwrap();
    assert_eq!(s1.render_now(photo1, 48, 32).unwrap().image.data, first, "session 2's delete leaves session 1's");
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile made for one camera (`crs:CameraModelRestriction`) says so on import and in the
/// lists, is offered and accepted only for that camera's photos, and a photo from another camera
/// that names it anyway (set directly, or by a preset) renders without it. Its SDR-only flag
/// (`crs:SupportsHighDynamicRange="False"`) is kept.
#[test]
fn a_camera_restricted_profile_is_offered_and_applied_only_to_its_camera() {
    let src = temp_dir("camerarestricted");
    let restricted = |name: &str, camera: &str| {
        look_xmp(name, Some("Camera Pack"), &format!("{name}-uuid"), SETTINGS, None)
            .replace(r#"crs:CameraModelRestriction="""#, &format!(r#"crs:CameraModelRestriction="{camera}""#))
            .replace(r#"crs:SupportsHighDynamicRange="True""#, r#"crs:SupportsHighDynamicRange="False""#)
    };
    let f = write(&src, "other.xmp", &restricted("Other Cam", "Test Cam X1"));
    let mut s = Session::with_demo();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let row = &r["imported"][0];
    assert_eq!(row["cameraModel"], "Test Cam X1", "{r}");
    assert!(row["note"].as_str().is_some_and(|n| n.contains("Test Cam X1")), "{r}");
    let p = the_profile(&s);
    assert!(p.look.as_ref().unwrap().sdr_only, "the SDR-only flag is read");
    let list = s.execute("profiles.list", &json!({})).unwrap();
    assert!(list.as_array().unwrap().iter().any(|x| x["id"] == p.id.as_str() && x["cameraModel"] == "Test Cam X1"), "{list}");
    // not offered for this photo, and refused
    let menu = s.execute("profiles.menu", &json!({})).unwrap();
    assert!(!menu.to_string().contains(&p.id), "not in the menu for another camera: {menu}");
    let e = s.execute("develop.profile", &json!({"id": p.id, "amount": 100})).unwrap_err().to_string();
    assert!(e.contains("Test Cam X1"), "{e}");
    // a photo that names it anyway renders as no profile, under the key of no profile: here a profile the photo uses,
    // imported again (its UUID) made for another camera. The photo still names it, so the render is what leaves it
    // out. (Setting the id directly can't show this: a develop change refits another camera's profile away.)
    // (the baseline: the photo naming an imported profile this library doesn't have, which renders as none)
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.profile.id = "lut:no-such-profile-here".into();
    d.profile.amount = 100.0;
    s.set_develop(photo, d, "Profile").unwrap();
    let plain = s.render_now(photo, 48, 32).unwrap().image.data;
    let was_free = |camera: &str| {
        look_xmp("Was Free", Some("Camera Pack"), "F4EE", SETTINGS, None)
            .replace(r#"crs:CameraModelRestriction="""#, &format!(r#"crs:CameraModelRestriction="{camera}""#))
    };
    s.execute("profile.import", &json!({"paths": [write(&src, "free.xmp", &was_free(""))]})).unwrap();
    let free = s.lut_profiles.iter().find(|x| x.name == "Was Free").unwrap().id.clone();
    s.execute("develop.profile", &json!({"id": free, "amount": 100})).unwrap();
    assert_ne!(s.render_now(photo, 48, 32).unwrap().image.data, plain, "it renders while it fits the photo's camera");
    s.execute("profile.import", &json!({"paths": [write(&src, "free-x1.xmp", &was_free("Test Cam X1"))]})).unwrap();
    assert_eq!(s.lut_profiles.iter().find(|x| x.name == "Was Free").unwrap().id, free, "the same profile, imported again");
    assert_eq!(s.develop_of(photo).unwrap().profile.id, free, "the photo still names it");
    assert_eq!(s.render_now(photo, 48, 32).unwrap().image.data, plain, "another camera's photo renders without it");
    let ph = s.catalog.photo(photo).unwrap().clone();
    assert_eq!(s.media.camera_profile_salt(&ph, &free), 0);
    assert_eq!(s.media.camera_profile_salt(&ph, &p.id), 0);
    // made for this photo's camera: offered, accepted and applied
    let camera = ph.meta.camera.clone();
    if !camera.trim().is_empty() {
        let g = write(&src, "mine.xmp", &restricted("My Cam", &camera));
        s.execute("profile.import", &json!({"paths": [g]})).unwrap();
        let mine = s.lut_profiles.iter().find(|x| x.name == "My Cam").unwrap().id.clone();
        assert!(s.execute("profiles.menu", &json!({})).unwrap().to_string().contains(&mine));
        s.execute("develop.profile", &json!({"id": mine, "amount": 100})).unwrap();
        assert_ne!(s.render_now(photo, 48, 32).unwrap().image.data, plain, "its own camera's photo renders with it");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo using an imported profile read from XMP writes the profile's reference (`crs:Look`:
/// name, group, UUID, amount) into its sidecar, the fields presets are read with: read back, it
/// resolves to the same profile, also merged into a sidecar another app wrote (whose own reference
/// it replaces), and the photo's settings keep the profile.
#[test]
fn a_photos_sidecar_names_its_look_profile_and_reads_back() {
    let src = temp_dir("sidecarlook");
    let f = write(&src, "mb1.xmp", &mb1("sidecar"));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 80})).unwrap();
    let ph = s.catalog.photo(photo).unwrap().clone();
    let packet = s.sidecar_packet_of(&ph);
    let read = |packet: &str| {
        let d = lightcraft_meta::parse_xmp(packet).unwrap();
        crate::profile_refs::look_ref(&d.properties)
    };
    let look = read(&packet).expect("a crs:Look");
    assert_eq!(
        look,
        json!({"name": "mb1 profile", "group": "Test B&W Profiles sidecar", "uuid": UUID.to_ascii_lowercase(), "amount": 80.0}),
        "{packet}"
    );
    assert_eq!(crate::profile_refs::resolve(&look, &s.lut_profiles), crate::profile_refs::Resolved::Imported(p.id.clone()));
    let back = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap();
    match back.develop {
        Some(crate::sidecar::DevelopPatch::Full(d)) => assert_eq!((d.profile.id.as_str(), d.profile.amount), (p.id.as_str(), 80.0)),
        other => panic!("settings: {other:?}"),
    }
    // merged into another app's sidecar naming another profile: ours replaces it
    let theirs = preset_naming_mb1("FFFF").replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="Their Profile""#);
    let owned = crate::sidecar::owned_properties(&packet, false, false);
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: crate::sidecar::OWNED_IF_STATED };
    let merged = lightcraft_meta::merge_xmp(&theirs, &packet, rules).unwrap();
    assert_eq!(read(&merged).as_ref().and_then(|l| l["name"].as_str()), Some("mb1 profile"), "{merged}");
    assert!(!merged.contains("Their Profile"), "{merged}");
    // a photo with a profile of our own writes none, and, its develop settings being ours, removes another app's
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    let plain = s.sidecar_packet_of(s.catalog.photo(photo).unwrap());
    assert!(read(&plain).is_none(), "{plain}");
    let owned = crate::sidecar::owned_properties(&plain, false, false);
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: crate::sidecar::OWNED_IF_STATED };
    assert!(!lightcraft_meta::merge_xmp(&theirs, &plain, rules).unwrap().contains("Their Profile"));
    // a packet without develop settings of ours (metadata only) leaves another app's reference where it is
    let meta_only = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, None);
    let owned = crate::sidecar::owned_properties(&meta_only, false, false);
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: crate::sidecar::OWNED_IF_STATED };
    let kept = lightcraft_meta::merge_xmp(&theirs, &meta_only, rules).unwrap();
    assert_eq!(read(&kept).as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "{kept}");
    let _ = std::fs::remove_dir_all(&src);
}

/// The look's reference (`crs:Look`) in the sidecar a file photo has on disk.
fn sidecar_look_on_disk(s: &Session, photo: lightcraft_catalog::PhotoId) -> Option<Value> {
    let saved = s.sidecar_lookup(photo);
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    let file = saved.find(path).expect("a sidecar");
    let text = std::fs::read_to_string(file).unwrap();
    crate::profile_refs::look_ref(&lightcraft_meta::parse_xmp(&text).unwrap().properties)
}

/// LightCraft owns a photo's develop settings in the sidecars it writes (`lc:settings`, replaced on every save), so the
/// profile reference beside them is its own too: a photo switched from an imported look to a built-in profile has the
/// look's reference removed at the next save, never left behind for the other app to keep showing. Another app's
/// reference in a sidecar LightCraft takes over goes the same way once the photo's profile is changed; a save that
/// doesn't change it (a rating) keeps the reference ([`a_rating_save_keeps_a_foreign_look_reference`]).
#[test]
fn a_sidecar_drops_our_old_look_reference_when_the_profile_changes() {
    let src = temp_dir("stalelook");
    let lib = temp_dir("stalelook-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let f = write(&src, "mb1.xmp", &mb1("stalelook"));
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 80})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo).and_then(|l| l["name"].as_str().map(str::to_string)).as_deref(), Some("mb1 profile"));
    // switched to a built-in profile and saved again: the merge doesn't keep our old reference
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo), None, "the stale reference is removed");
    // another app's reference in a sidecar LightCraft writes its develop settings into is replaced as well
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    let file = s.sidecar_lookup(photo).find(path).unwrap();
    std::fs::write(&file, preset_naming_mb1("FFFF").replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="Their Profile""#)).unwrap();
    s.save_sidecar(photo).unwrap();
    assert!(sidecar_look_on_disk(&s, photo).is_some(), "a save that doesn't change the profile keeps theirs");
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 100})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo), None, "ours own the develop settings, theirs is not left beside them");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar's settings name a profile without an Amount (`SupportsAmount` off) at 40 %, by the id it has here: read
/// back, the photo stores it at 100 %, as it does when the reference resolves to another id. Before, the same id
/// returned the settings as they were (40 %) while another id was reset to 100 %.
#[test]
fn a_sidecar_naming_a_fixed_amount_profile_by_its_own_id_stores_full_amount() {
    let src = temp_dir("fixedamount");
    let lib = temp_dir("fixedamount-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let fixed =
        look_xmp("Fixed", Some("Fixed Pack"), "F1F1F1F1", SETTINGS, None).replace(r#"crs:SupportsAmount="True""#, r#"crs:SupportsAmount="False""#);
    let f = write(&src, "fixed.xmp", &fixed);
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    assert!(!p.look.as_ref().unwrap().supports_amount);
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.profile.id = p.id.clone();
    d.profile.amount = 40.0;
    s.set_develop(photo, d, "Profile").unwrap();
    let packet = s.sidecar_packet_of(s.catalog.photo(photo).unwrap());
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    std::fs::write(crate::sidecar::sidecar_path(path, crate::sidecar::SidecarNaming::Stem), packet).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    let got = s.develop_of(photo).unwrap().profile.clone();
    assert_eq!((got.id.as_str(), got.amount), (p.id.as_str(), 100.0));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar with our settings naming a `.cube` profile of this library and another app's `crs:Look` naming one of
/// its own basic profiles (earlier builds kept that reference byte for byte): Read Metadata from File keeps the
/// `.cube` profile. Before, the reference replaced the id with one no profile has.
#[test]
fn a_cube_profile_survives_a_foreign_look_reference_beside_our_settings() {
    let src = temp_dir("cubeforeign");
    let lib = temp_dir("cubeforeign-lib");
    let pack = src.join("Cube Pack");
    std::fs::create_dir_all(&pack).unwrap();
    write(&pack, "grey.cube", &cube(0.5));
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let cube_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": cube_id, "amount": 70})).unwrap();
    let theirs = json!({"name": "Adobe Color", "group": "Profiles", "amount": 100.0});
    let packet = crate::sidecar::with_look(s.sidecar_packet_of(s.catalog.photo(photo).unwrap()), Some(&theirs));
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    std::fs::write(crate::sidecar::sidecar_path(path, crate::sidecar::SidecarNaming::Stem), packet).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    let got = s.develop_of(photo).unwrap().profile.clone();
    assert_eq!((got.id.as_str(), got.amount), (cube_id.as_str(), 70.0));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The other app's sidecar names a profile (`crs:Look`) this library hasn't imported: reading it leaves the photo's
/// profile as it was, and a save that doesn't change the profile (a rating, with the sidecar written back) keeps the
/// reference's name and UUID; an explicit switch to a built-in profile removes it. Before, the first save beside our
/// develop settings removed the reference with nothing in its place.
#[test]
fn a_rating_save_keeps_a_foreign_look_reference() {
    let src = temp_dir("foreignlook");
    let lib = temp_dir("foreignlook-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let theirs = preset_naming_mb1("FEEDFACE").replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="Their Profile""#);
    std::fs::write(src.join("photo.xmp"), &theirs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let before = s.develop_of(photo).unwrap().profile.clone();
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().profile, before, "the reference finds no profile: the photo keeps its own");
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    let kept = sidecar_look_on_disk(&s, photo);
    assert_eq!(kept.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "kept: {kept:?}");
    assert_eq!(kept.as_ref().and_then(|l| l["uuid"].as_str()), Some("feedface"), "kept: {kept:?}");
    // saved again (now beside our settings) without a profile change: still kept
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert!(sidecar_look_on_disk(&s, photo).is_some());
    let other = if before.id == "lc.vivid" { "lc.color" } else { "lc.vivid" };
    s.execute("develop.profile", &json!({"id": other, "amount": 100})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo), None, "an explicit switch removes it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The other app's sidecar (no develop settings of ours) names a profile (`crs:Look`) this library hasn't imported. The
/// photo is imported and switched to another profile before its sidecar is first saved: the save removes the
/// reference, which names a profile the photo no longer uses (the other app would keep showing it). Before, a
/// reference beside the other app's settings was kept whatever the photo's profile, as long as the old packet had no
/// settings of ours.
#[test]
fn a_profile_change_before_the_first_save_removes_a_foreign_look_reference() {
    let src = temp_dir("foreignlook-first");
    let lib = temp_dir("foreignlook-first-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let theirs = preset_naming_mb1("FEEDFACE").replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="Their Profile""#);
    std::fs::write(src.join("photo.xmp"), &theirs).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let before = s.develop_of(photo).unwrap().profile.clone();
    let other = if before.id == "lc.vivid" { "lc.color" } else { "lc.vivid" };
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": other, "amount": 100})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo), None, "the photo no longer uses the profile the reference names");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A photo imported without a sidecar is given another profile here; the other app then writes its sidecar (its own
/// settings and profile reference, no develop settings of ours), and the photo reads it (Read Metadata from File keeps
/// the photo's profile). A rating save then keeps the reference: the profile did not change between the read and the
/// save. Before, the profile import gave the photo stood in for the one it had at the read, so the save took the
/// earlier profile change for a change and removed the reference.
#[test]
fn a_rating_save_after_reading_another_apps_sidecar_keeps_its_look_reference() {
    let (src, lib) = (temp_dir("foreignlook-read"), temp_dir("foreignlook-read-lib"));
    let (mut s, photo, _) = read_their_sidecar_after_a_profile_change(&src, &lib);
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    let kept = sidecar_look_on_disk(&s, photo);
    assert_eq!(kept.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "kept: {kept:?}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The profile a photo had when the other app's sidecar was read is kept in the library: after a restart between the
/// read and the save, a rating save still keeps the reference, and a change back to the profile import gave the photo
/// still removes it (the photo no longer has the profile it had beside the reference).
#[test]
fn the_profile_at_a_sidecar_read_survives_a_restart() {
    for change in [false, true] {
        let (src, lib) = (temp_dir(&format!("foreignlook-reopen-{change}")), temp_dir(&format!("foreignlook-reopen-lib-{change}")));
        let (mut s, photo, imported_with) = read_their_sidecar_after_a_profile_change(&src, &lib);
        s.persist().unwrap();
        s.close_library().unwrap();
        drop(s);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let ours = s.develop_of(photo).unwrap().profile.id.clone();
        assert_eq!(s.catalog.photo(photo).unwrap().sidecar_read_profile.as_deref(), Some(ours.as_str()), "kept in the library");
        s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
        if change {
            s.execute("develop.profile", &json!({"id": imported_with, "amount": 100})).unwrap();
        } else {
            s.execute("photo.increaseRating", &json!({})).unwrap();
        }
        s.save_sidecar(photo).unwrap();
        let look = sidecar_look_on_disk(&s, photo);
        if change {
            assert_eq!(look, None, "the profile changed after the read");
        } else {
            assert_eq!(look.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "kept: {look:?}");
        }
        assert_eq!(s.catalog.photo(photo).unwrap().sidecar_read_profile, None, "the save wrote our settings beside it");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

/// A library at `lib` with a photo imported from `src` with no sidecar, then given another profile than import gave
/// it (returned), then the other app's sidecar naming "Their Profile" read into it.
fn read_their_sidecar_after_a_profile_change(src: &Path, lib: &Path) -> (Session, lightcraft_catalog::PhotoId, String) {
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    let imported_with = s.develop_of(photo).unwrap().profile.id.clone();
    let ours = if imported_with == "lc.vivid" { "lc.color" } else { "lc.vivid" };
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": ours, "amount": 100})).unwrap();
    let theirs = preset_naming_mb1("FEEDFACE").replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="Their Profile""#);
    std::fs::write(src.join("photo.xmp"), &theirs).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().profile.id, ours, "the read keeps the photo's profile");
    (s, photo, imported_with)
}

/// A sidecar's develop settings name an imported profile by this library's id, which another library may give
/// another profile (ids come from group and name). Read in library B, the sidecar's `crs:Look` finds the profile
/// again by its UUID, like a preset's reference, and wins over the id: the photo gets B's copy of the same profile,
/// not B's different profile that happens to share the id.
#[test]
fn a_sidecar_from_another_library_finds_its_profile_by_uuid() {
    let src = temp_dir("lookread");
    // library A: the photo uses mb1
    let mut a = Session::with_demo();
    a.execute("profile.import", &json!({"paths": [write(&src, "mb1.xmp", &mb1("lookread"))]})).unwrap();
    let in_a = the_profile(&a);
    let photo = a.catalog.photos().next().unwrap().id;
    a.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    a.execute("develop.profile", &json!({"id": in_a.id, "amount": 80})).unwrap();
    let packet = a.sidecar_packet_of(a.catalog.photo(photo).unwrap());
    // library B: another profile has A's id (same group and name, another UUID), and mb1 is there under another name
    let mut b = Session::with_demo();
    let impostor = look_xmp("mb1 profile", Some("Test B&amp;W Profiles lookread"), "FEEDFACEFEEDFACEFEEDFACEFEEDFACE", "", None);
    let renamed = look_xmp("mb1 renamed", Some("Moved lookread"), UUID, SETTINGS, Some(&bw_table()));
    b.execute("profile.import", &json!({"paths": [write(&src, "impostor.xmp", &impostor), write(&src, "renamed.xmp", &renamed)]})).unwrap();
    let id_of = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone();
    assert_eq!(id_of(&b, "mb1 profile"), in_a.id, "the test needs B's other profile to have A's id");
    let mine = id_of(&b, "mb1 renamed");
    assert_ne!(mine, in_a.id);
    let target = b.catalog.photos().next().unwrap().id;
    let sc = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap();
    let op = b.sidecar_op(target, sc).unwrap();
    b.catalog.apply(op).unwrap();
    let got = &b.catalog.photo(target).unwrap().develop.profile;
    assert_eq!((got.id.as_str(), got.amount), (mine.as_str(), 80.0), "the profile with the sidecar's UUID");
    let _ = std::fs::remove_dir_all(&src);
}

/// A table whose tone curve is one LightCraft assumes (Rec. 2020's) applies, and is reported as
/// supported with a note that its curve is assumed: on import, in the list and in presets naming it.
#[test]
fn a_table_with_an_assumed_curve_is_supported_with_a_note() {
    let src = temp_dir("assumedcurve");
    let rec2020 = lightcraft_pipeline::color_table::decode::encode::table(9, |c| [c[1], c[0], c[2]], (4, 4, 0, 0.0, 2.0));
    let f = write(&src, "mb1.xmp", &mb1_in("Assumed Curve", &rec2020));
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let row = &r["imported"][0];
    assert_eq!(row["colorTable"], "supported", "{r}");
    assert!(note(row).contains("assumed"), "{r}");
    let p = the_profile(&s);
    assert!(s.media.imported_profiles.table(&p.id).is_some(), "it applies");
    let list = s.execute("profiles.list", &json!({})).unwrap();
    let listed = list.as_array().unwrap().iter().find(|x| x["id"] == p.id.as_str()).cloned().unwrap();
    assert!(listed["note"].as_str().is_some_and(|n| n.contains("assumed")), "{listed}");
    let preset = write(&src, "preset.xmp", &preset_naming_mb1(UUID));
    let r = s.execute("preset.import", &json!({"paths": [preset]})).unwrap();
    assert!(r["imported"][0]["unmapped"].to_string().contains("assumed"), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Opening a library checks each profile's colour table (its layout and facts) without decoding its values: a library
/// with many table profiles decodes none of them until a render needs one, and then only that one.
#[test]
fn opening_a_library_decodes_no_table_until_one_renders() {
    let src = temp_dir("lazyopen");
    let lib = temp_dir("lazyopen-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    // tables of their own (texts no other test uses), so what the shared cache holds of them is theirs alone
    let paths: Vec<String> = (0..6)
        .map(|i| {
            let k = 0.31 + f64::from(i) * 0.07;
            let t = lightcraft_pipeline::color_table::decode::encode::table(13, move |c| [c[0] * k, c[1], c[2]], (0, 1, 0, 0.0, 2.0));
            write(&src, &format!("lazy{i}.xmp"), &look_xmp(&format!("Lazy {i}"), Some("Lazy open"), &format!("C0FFEE0{i}"), "", Some(&t)))
        })
        .collect();
    s.execute("profile.import", &json!({"paths": paths})).unwrap();
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let ids: Vec<String> = s.lut_profiles.iter().map(|p| p.id.clone()).collect();
    assert_eq!(ids.len(), 6);
    let tables: Vec<_> = ids.iter().map(|id| s.media.imported_profiles.table(id).expect("its table is registered")).collect();
    assert!(tables.iter().all(|t| !t.is_decoded()), "the open decoded a table");
    // a render with one of them decodes that one only
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = ids[2].clone();
    let img = lightcraft_raster::Rgb32f::new(4, 4);
    let _ = lightcraft_pipeline::render(&img, &info(&s), &d, &lightcraft_pipeline::RenderRequest::fit(4, 4));
    assert!(tables[2].is_decoded(), "the render decoded its table");
    assert!(tables.iter().enumerate().all(|(i, t)| i == 2 || !t.is_decoded()), "and no other");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A demo photo from camera `model`, and one from any other camera.
fn photos_of(s: &Session, model: &str) -> (lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId) {
    let of = |want: bool| s.catalog.photos().find(|p| (p.meta.camera.contains(model)) == want).map(|p| p.id).unwrap();
    (of(true), of(false))
}

/// A profile file made for camera `camera` only.
fn made_for(name: &str, group: &str, camera: &str) -> String {
    look_xmp(name, Some(group), &format!("{name}-uuid"), SETTINGS, None)
        .replace(r#"crs:CameraModelRestriction="""#, &format!(r#"crs:CameraModelRestriction="{camera}""#))
}

/// A zip entry that can't be unpacked (a damaged compressed stream) fails the zip: both readers of a profile import
/// (`.cube` files and profile XMP files) report it, once, instead of passing the zip over as if it were empty.
#[test]
fn a_zip_entry_that_cant_be_unpacked_is_reported() {
    let src = temp_dir("zipinflate");
    let look = look_xmp("Inflate Good", Some("Inflate Pack"), "E3E3", SETTINGS, None);
    let name = "Inflate Pack/damaged.xmp";
    let mut zip = crate::preset_import::tests::zip(&[(name, look.as_bytes()), ("Inflate Pack/good.xmp", look.as_bytes())], true);
    // the first entry's compressed data starts after its 30-byte local header and name: a reserved block type
    zip[30 + name.len()] = 0xFF;
    let path = src.join("inflate.zip");
    std::fs::write(&path, zip).unwrap();
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "reported once: {r}");
    assert_eq!(failed[0][0], "inflate", "{r}");
    assert!(failed[0][1].as_str().is_some_and(|e| e.contains("damaged.xmp")), "the entry is named: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A library's prefs are anyone's to edit: a saved profile whose id isn't one file name (`lut:../escaped`) with no
/// copy path is left out when the library opens, with a note, so a later import of the same profile (its UUID) adds
/// it under an id of its own and never writes the copy outside the Profiles folder. Ordinary ids load as before.
#[test]
fn a_saved_profile_id_that_cant_name_a_file_is_refused_when_the_library_opens() {
    let src = temp_dir("badid");
    let lib = temp_dir("badid-lib");
    let f = write(&src, "mb1.xmp", &mb1("badid"));
    let cube_file = write(&src, "warm.cube", &cube(0.5));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [f.clone(), cube_file]})).unwrap();
    let good = s.lut_profiles.iter().find(|p| p.look.is_none()).unwrap().clone();
    let id = the_profile(&s).id;
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // the prefs edited: the look's id escapes the folder and its copy path is gone
    let prefs = lib.join("prefs.json");
    let text = std::fs::read_to_string(&prefs).unwrap();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    fn edit(v: &mut Value, id: &str) -> bool {
        match v {
            Value::Object(o) if o.get("id").and_then(Value::as_str) == Some(id) => {
                o.insert("id".into(), json!("lut:../escaped"));
                o.insert("file".into(), json!(""));
                true
            }
            Value::Object(o) => o.values_mut().any(|x| edit(x, id)),
            Value::Array(a) => a.iter_mut().any(|x| edit(x, id)),
            _ => false,
        }
    }
    assert!(edit(&mut v, &id), "the profile is in {text}");
    std::fs::write(&prefs, serde_json::to_string(&v).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.iter().all(|p| p.id != "lut:../escaped"), "{:?}", s.lut_profiles);
    assert!(s.lut_profiles.contains(&good), "an ordinary id loads as before");
    assert!(s.take_library_warnings().iter().any(|w| w.contains("lut:../escaped")), "the person is told");
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert!(!lib.join("escaped.xmp").exists(), "written outside the Profiles folder");
    let p = the_profile(&s);
    assert!(Path::new(&p.file).parent() == Some(lib.join("Profiles").as_path()), "{}", p.file);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A pack holding two versions of one profile (the same UUID, `Old` then `New`) imports the last one, and a dry run
/// says the same: one row, describing `New` (no colour table, where `Old` has a supported one), and a preset naming `New` (no UUID)
/// resolves in both.
#[test]
fn two_versions_of_a_profile_in_one_pack_keep_the_last_dry_or_not() {
    let src = temp_dir("twoversions");
    let group = "Test B&amp;W Profiles";
    let old = look_xmp("Old", Some(group), "ABAB", SETTINGS, Some(&bw_table()));
    let new = look_xmp("New", Some(group), "ABAB", SETTINGS, None);
    let preset = preset_naming_mb1(UUID).replace(r#"crs:Name="mb1 profile""#, r#"crs:Name="New""#).replace(&format!(r#" crs:UUID="{UUID}""#), "");
    let zip = src.join("versions.zip");
    let entries: [(&str, &[u8]); 3] =
        [("Pack/1-old.xmp", old.as_bytes()), ("Pack/2-new.xmp", new.as_bytes()), ("Pack/preset.xmp", preset.as_bytes())];
    std::fs::write(&zip, crate::preset_import::tests::zip(&entries, true)).unwrap();
    let zip = zip.to_string_lossy().to_string();
    let mut answers = Vec::new();
    for dry in [true, false] {
        let mut s = Session::with_demo();
        let r = s.execute("preset.import", &json!({"paths": [zip], "dryRun": dry})).unwrap();
        let rows = r["lookProfiles"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 1, "one row (dry: {dry}): {r}");
        assert_eq!(rows[0]["name"], "New", "the version kept (dry: {dry}): {r}");
        assert!(rows[0].get("colorTable").is_none(), "New's table, not Old's (dry: {dry}): {r}");
        let preset_row = r["imported"].as_array().unwrap().iter().find(|x| x["name"] == "mb1 preset").cloned().unwrap();
        assert_eq!(preset_row["profile"]["id"], rows[0]["id"], "the preset finds New (dry: {dry}): {r}");
        if !dry {
            let p = the_profile(&s);
            assert_eq!(p.name, "New");
            assert!(s.media.imported_profiles.table(&p.id).is_none(), "the kept version renders without Old's table");
        }
        answers.push((rows, preset_row["profile"].clone()));
    }
    assert_eq!(answers[0], answers[1], "a dry run says what the import does");
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile made for one camera stays out of every list for a photo from another (groups, Favorites, Recent:
/// [`Session::offered_shortcuts`]) while it stays a favourite, and comes back for a photo from its camera.
#[test]
fn favourites_and_recent_offer_a_camera_profile_only_for_its_camera() {
    let src = temp_dir("camerafav");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Only", "Fav Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    s.execute("profile.favorite", &json!({"id": id, "favorite": true})).unwrap();
    s.execute("profile.favorite", &json!({"id": "lc.color", "favorite": true})).unwrap();
    let ids = |l: Vec<(String, String, String)>| l.into_iter().map(|p| p.0).collect::<Vec<_>>();
    assert!(ids(s.offered_shortcuts(&s.profile_favorites)).contains(&id));
    assert!(ids(s.offered_shortcuts(&s.profile_recent)).contains(&id));
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    assert_eq!(ids(s.offered_shortcuts(&s.profile_favorites)), vec!["lc.color".to_string()], "only what this photo can take");
    assert!(!ids(s.offered_shortcuts(&s.profile_recent)).contains(&id));
    assert!(!ids(s.offered_profiles()).contains(&id));
    assert!(s.profile_favorites.contains(&id), "still a favourite");
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    assert!(ids(s.offered_shortcuts(&s.profile_favorites)).contains(&id), "back for its camera");
    let _ = std::fs::remove_dir_all(&src);
}

/// With Auto Sync on, switching only the raw's own local tone mapping (`profile.camera_local_tone`) on the active photo,
/// whose profile is made for its camera, carries that switch to a selected photo from another camera; the profile and
/// its Amount stay that photo's own. Before, the whole profile group was left out for the active photo's profile, and
/// the switch was dropped.
#[test]
fn auto_sync_carries_local_tone_mapping_past_another_cameras_profile() {
    let src = temp_dir("synctone");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Tone", "Tone Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 60})).unwrap();
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    let own = s.develop_of(x2).unwrap().profile.clone();
    assert!(!own.camera_local_tone);
    s.auto_sync = true;
    s.execute("library.select", &json!({"ids": [s1.0, x2.0], "active": s1.0})).unwrap();
    let r = s.execute("develop.merge", &json!({"settings": {"profile": {"camera_local_tone": true}}})).unwrap();
    assert!(s.develop_of(s1).unwrap().profile.camera_local_tone, "{r}");
    let got = s.develop_of(x2).unwrap().profile.clone();
    assert!(got.camera_local_tone, "the switch is carried: {r}");
    assert_eq!((got.id.as_str(), got.amount), (own.id.as_str(), own.amount), "the profile and Amount stay its own: {r}");
    assert!(r.get("keptOwnProfile").is_none(), "no profile was carried: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// With Auto Sync on, applying a profile made for camera S1 to the active S1 photo carries it to the other selected
/// S1 photos only: a selected photo from another camera keeps its own profile (the render couldn't use the new one,
/// and couldn't give its old one back), and the whole change is one undo step.
#[test]
fn auto_sync_leaves_other_cameras_photos_their_profile() {
    let src = temp_dir("camerasync");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    let s1b = s.catalog.photos().find(|p| p.meta.camera.contains("Synthetic S1") && p.id != s1).map(|p| p.id).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Sync", "Sync Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 60})).unwrap();
    let x2_before = s.develop_of(x2).unwrap().profile.clone();
    s.auto_sync = true;
    s.execute("library.select", &json!({"ids": [s1.0, s1b.0, x2.0], "active": s1.0})).unwrap();
    assert_eq!(s.active(), Some(s1));
    let undo = s.undo.len();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    assert_eq!(s.develop_of(s1).unwrap().profile.id, id);
    assert_eq!(s.develop_of(s1b).unwrap().profile.id, id, "a matching photo takes it");
    assert_eq!(s.develop_of(x2).unwrap().profile, x2_before, "another camera's photo keeps its profile");
    assert_eq!(s.undo.len(), undo + 1, "one undo step");
    // Sync Settings the same
    s.execute("develop.sync", &json!({})).unwrap();
    assert_eq!(s.develop_of(x2).unwrap().profile, x2_before);
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar's profile reference (`crs:Look`) that finds no profile in this library is all that names the photo's
/// profile: a later save (a rating) keeps it rather than removing it with nothing in its place, and a switch to a
/// built-in profile still removes it.
#[test]
fn a_sidecar_keeps_an_unresolved_look_reference_until_the_profile_changes() {
    let src = temp_dir("unresolvedlook");
    let lib = temp_dir("unresolvedlook-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    // the photo names an imported profile this library doesn't have, and its sidecar names that profile
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.profile.id = "lut:missing".into();
    d.profile.amount = 80.0;
    s.set_develop(photo, d, "Profile").unwrap();
    let theirs = json!({"name": "Their Profile", "group": "Their Pack", "uuid": "feedfacefeedfacefeedfacefeedface", "amount": 80.0});
    let packet = crate::sidecar::with_look(s.sidecar_packet_of(s.catalog.photo(photo).unwrap()), Some(&theirs));
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    let file = crate::sidecar::sidecar_path(path, crate::sidecar::SidecarNaming::Stem);
    std::fs::write(&file, packet).unwrap();
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    let kept = sidecar_look_on_disk(&s, photo);
    assert_eq!(kept.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "kept: {kept:?}");
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    s.save_sidecar(photo).unwrap();
    assert_eq!(sidecar_look_on_disk(&s, photo), None, "an explicit switch removes it");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar written in another library names its profile by that library's id, which this library gives to a profile
/// of its own, and by a reference (`crs:Look`) that finds no profile here. The photo is not given the profile that
/// happens to have the id (the reference would have found it): it names a profile this library doesn't have, and an
/// unrelated save (a rating) keeps the reference's name and UUID. Before, the occupied id was taken as the profile
/// resolved: the photo rendered with the unrelated profile, and the next save wrote that profile's name and UUID over
/// the reference.
#[test]
fn an_unresolved_sidecar_profile_never_takes_an_unrelated_profile_with_its_id() {
    let src = temp_dir("occupiedid");
    let lib = temp_dir("occupiedid-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "occupant.xmp", &look_xmp("Occupant", Some("Here"), "0CC0", SETTINGS, None))]}))
        .unwrap();
    let occupant = the_profile(&s).id;
    let photo = s.catalog.photos().next().unwrap().id;
    // the sidecar of another library: its settings name `occupant`'s id, its reference a profile this library hasn't
    let mut theirs_photo = (**s.catalog.photo(photo).unwrap()).clone();
    let mut d = (*theirs_photo.develop).clone();
    d.profile.id = occupant.clone();
    d.profile.amount = 80.0;
    theirs_photo.develop = std::sync::Arc::new(d);
    let theirs = json!({"name": "Their Profile", "group": "Their Pack", "uuid": "feedfacefeedfacefeedfacefeedface", "amount": 80.0});
    let packet = crate::sidecar::with_look(crate::sidecar::sidecar_packet(&theirs_photo, &s.catalog), Some(&theirs));
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    let file = crate::sidecar::sidecar_path(path, crate::sidecar::SidecarNaming::Stem);
    std::fs::write(&file, packet).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [photo.0]})).unwrap();
    let named = s.develop_of(photo).unwrap().profile.id.clone();
    assert_ne!(named, occupant, "not the unrelated profile that has the id");
    assert!(!s.lut_profiles.iter().any(|p| p.id == named), "a profile this library doesn't have: {named}");
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    let kept = sidecar_look_on_disk(&s, photo);
    assert_eq!(kept.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "the reference is kept: {kept:?}");
    assert_eq!(kept.as_ref().and_then(|l| l["uuid"].as_str()).map(str::to_ascii_lowercase).as_deref(), Some("feedfacefeedfacefeedfacefeedface"));
    // once the profile is imported, reading the sidecar again finds it
    s.execute("profile.import", &json!({"paths": [write(&src, "theirs.xmp", &look_xmp("Their Profile", Some("Their Pack"), "FEEDFACEFEEDFACEFEEDFACEFEEDFACE", SETTINGS, None))]}))
        .unwrap();
    let theirs_here = s.lut_profiles.iter().find(|p| p.name == "Their Profile").unwrap().id.clone();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [photo.0]})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().profile.id, theirs_here);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar's reference that finds no profile here gives the photo an id no import can mint, even when no profile of
/// this library has the id its settings use: a profile imported later that is given that id (ids come from names) is
/// not taken for the one named. Before, the unused id was kept, and the later import's unrelated profile rendered on
/// the photo.
#[test]
fn an_unresolved_sidecar_profile_never_takes_a_profile_imported_later_with_its_id() {
    let src = temp_dir("unusedid");
    let lib = temp_dir("unusedid-lib");
    super::xmp::write_jpeg(&src.join("photo.jpg"), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    // the sidecar of another library: its settings name an id no profile has here, its reference a profile this
    // library hasn't
    let mut theirs_photo = (**s.catalog.photo(photo).unwrap()).clone();
    let mut d = (*theirs_photo.develop).clone();
    d.profile.id = "lut:here-other".into();
    theirs_photo.develop = std::sync::Arc::new(d);
    let theirs = json!({"name": "Their Profile", "group": "Their Pack", "uuid": "feedfacefeedfacefeedfacefeedface", "amount": 100.0});
    let packet = crate::sidecar::with_look(crate::sidecar::sidecar_packet(&theirs_photo, &s.catalog), Some(&theirs));
    let lightcraft_catalog::Source::File { path } = &s.catalog.photo(photo).unwrap().source else { panic!("not a file") };
    std::fs::write(crate::sidecar::sidecar_path(path, crate::sidecar::SidecarNaming::Stem), packet).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [photo.0]})).unwrap();
    let named = s.develop_of(photo).unwrap().profile.id.clone();
    assert_ne!(named, "lut:here-other", "not an id an import can give");
    // an unrelated profile imported later is given the id the sidecar's settings used
    s.execute("profile.import", &json!({"paths": [write(&src, "other.xmp", &look_xmp("Other", Some("Here"), "0E0E", SETTINGS, None))]})).unwrap();
    assert_eq!(the_profile(&s).id, "lut:here-other", "the test needs the import to mint that id");
    assert_eq!(s.develop_of(photo).unwrap().profile.id, named, "the photo doesn't take it");
    // a save keeps the reference
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("photo.increaseRating", &json!({})).unwrap();
    s.save_sidecar(photo).unwrap();
    let kept = sidecar_look_on_disk(&s, photo);
    assert_eq!(kept.as_ref().and_then(|l| l["name"].as_str()), Some("Their Profile"), "the reference is kept: {kept:?}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A profile whose file states its vignette style keeps it, the default one too: a look with Highlight Priority
/// (`PostCropVignetteStyle="1"`) on a photo with Paint Overlay renders its vignette in Highlight Priority.
#[test]
fn a_look_keeps_a_stated_default_vignette_style() {
    let src = temp_dir("defaultstyle");
    let settings = r#"crs:PostCropVignetteAmount="-30" crs:PostCropVignetteStyle="1""#;
    let f = write(&src, "hp.xmp", &look_xmp("Highlight Priority", Some("Style Pack"), "D2D2", settings, None));
    let mut s = Session::with_demo();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = the_profile(&s).id;
    d.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
    let e = lightcraft_pipeline::profiles::effective(&d, &info(&s)).into_owned();
    assert_eq!(e.vignette.amount, -30.0);
    assert_eq!(e.vignette.style, lightcraft_develop::VignetteStyle::HighlightPriority, "the look's stated style");
    let _ = std::fs::remove_dir_all(&src);
}

/// The saved profile entries of library `lib`'s prefs file.
fn saved_profiles(lib: &Path) -> Vec<Value> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(lib.join("prefs.json")).unwrap()).unwrap();
    fn find(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Object(o) if o.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("lut:")) => out.push(v.clone()),
            Value::Object(o) => o.values().for_each(|x| find(x, out)),
            Value::Array(a) => a.iter().for_each(|x| find(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    find(&v, &mut out);
    out
}

/// A `.cube` titled with 205 characters and a profile file named with 200 import under ids that name their copies, in
/// a dry run as in the import, and are still there when the library opens again (the id minted on import is one the
/// library trusts when it opens). Before, the `.cube` imported and was dropped on reopening, and the profile file
/// failed the whole command.
#[test]
fn profiles_with_long_names_import_and_survive_a_reopen() {
    let src = temp_dir("longname");
    let lib = temp_dir("longname-lib");
    let long = "Long".repeat(50);
    let cube_file = write(&src, "long.cube", &format!("TITLE \"{}x\"\n{}", "C".repeat(204), cube(0.4)));
    let look_file = write(&src, "long.xmp", &look_xmp(&long, Some("Long Pack"), "D0D0", SETTINGS, None));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let dry = s.execute("preset.import", &json!({"paths": [look_file], "dryRun": true})).unwrap();
    assert_eq!(dry["lookProfiles"].as_array().map(Vec::len), Some(1), "{dry}");
    let r = s.execute("profile.import", &json!({"paths": [cube_file, look_file]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    let before = s.lut_profiles.clone();
    for p in &before {
        assert!(Path::new(&p.file).is_file(), "its copy: {}", p.file);
        assert!(Path::new(&p.file).file_name().unwrap().len() < 200, "{}", p.file);
    }
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.lut_profiles, before, "both still there");
    assert!(s.take_library_warnings().is_empty());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A file whose copy can't be written (here a folder stands where its copy goes) is a `failed` row of its own: the
/// files before and after it are imported, and saved, so the library has them when it opens again. Before, the whole
/// command failed after registering the profiles before it, without saving them.
#[test]
fn a_copy_that_cant_be_written_fails_that_file_only() {
    let src = temp_dir("copyfail");
    let lib = temp_dir("copyfail-lib");
    let pack = src.join("Copy Fail");
    std::fs::create_dir_all(&pack).unwrap();
    for (name, v) in [("a-first.cube", 0.2), ("b-blocked.cube", 0.3), ("c-last.cube", 0.6)] {
        write(&pack, name, &cube(v));
    }
    let look_blocked = write(&src, "blocked.xmp", &look_xmp("Blocked", Some("Copy Fail"), "E0E0", SETTINGS, None));
    let look_ok = write(&src, "fine.xmp", &look_xmp("Fine", Some("Copy Fail"), "E1E1", SETTINGS, None));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let profiles = lib.join("Profiles");
    // (an entry under a copy's name is never replaced)
    let read = |f: &Path| std::fs::read(f).unwrap();
    for f in [
        crate::cmd::lut_profiles::copy_name(&profiles, "copy-fail-b-blocked", "cube", &read(&pack.join("b-blocked.cube"))),
        crate::cmd::lut_profiles::copy_name(&profiles, "copy-fail-blocked", "xmp", &read(Path::new(&look_blocked))),
    ] {
        std::fs::create_dir_all(f).unwrap();
    }
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy(), look_blocked, look_ok]})).unwrap();
    // each blocked file is one failed row, named by its file like every other failed row
    let mut failed: Vec<&str> = r["failed"].as_array().unwrap().iter().filter_map(|f| f[0].as_str()).collect();
    failed.sort_unstable();
    let blocked = |name: &str| Path::new(name).file_stem().unwrap().to_string_lossy().to_string();
    let mut want = vec![blocked("b-blocked.cube"), blocked(&look_blocked)];
    want.sort_unstable();
    assert_eq!(failed, want, "{r}");
    // the others are imported, registered and saved with the batch
    let names: std::collections::BTreeSet<&str> = r["imported"].as_array().unwrap().iter().filter_map(|i| i["name"].as_str()).collect();
    assert_eq!(names, ["a-first", "c-last", "Fine"].into_iter().collect(), "{r}");
    let mut ids: Vec<String> = r["imported"].as_array().unwrap().iter().filter_map(|i| i["id"].as_str().map(str::to_string)).collect();
    ids.sort_unstable();
    let mut registered: Vec<String> = s.lut_profiles.iter().map(|p| p.id.clone()).collect();
    registered.sort_unstable();
    assert_eq!(registered, ids);
    let mut saved: Vec<String> = saved_profiles(&lib).iter().filter_map(|p| p["id"].as_str().map(str::to_string)).collect();
    saved.sort_unstable();
    assert_eq!(saved, ids, "saved with the batch");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A long id an earlier version saved (its slugs had no length cap) loads as it is, and a new copy for it gets a name a
/// file system takes; an id the app never minted (a path, upper case, a space) is left out with a note.
#[test]
fn a_long_saved_id_loads_and_gets_a_copy_name_that_fits() {
    let src = temp_dir("longid");
    let lib = temp_dir("longid-lib");
    let f = write(&src, "mb1.xmp", &mb1("longid"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [f.clone()]})).unwrap();
    let id = the_profile(&s).id;
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let long = format!("lut:{}", "a-long-pack-name".repeat(16));
    assert!(long.len() > 250);
    let prefs = lib.join("prefs.json");
    let text = std::fs::read_to_string(&prefs).unwrap();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    fn edit(v: &mut Value, id: &str, to: &str) -> bool {
        match v {
            Value::Object(o) if o.get("id").and_then(Value::as_str) == Some(id) => {
                o.insert("id".into(), json!(to));
                o.insert("file".into(), json!(""));
                true
            }
            Value::Object(o) => o.values_mut().any(|x| edit(x, id, to)),
            Value::Array(a) => a.iter_mut().any(|x| edit(x, id, to)),
            _ => false,
        }
    }
    assert!(edit(&mut v, &id, &long), "{text}");
    // and two entries the app never minted
    let mut odd = saved_profiles(&lib).into_iter().next().unwrap();
    let list = v.pointer_mut("/lutProfiles").and_then(Value::as_array_mut).expect("the prefs' profile list");
    for bad in ["lut:My LUT", "lut:a/b"] {
        odd["id"] = json!(bad);
        list.push(odd.clone());
    }
    std::fs::write(&prefs, serde_json::to_string(&v).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let ids: Vec<&str> = s.lut_profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec![long.as_str()], "the long id is kept, the others left out");
    let notes = s.take_library_warnings();
    assert!(notes.iter().any(|w| w.contains("lut:My LUT")) && notes.iter().any(|w| w.contains("lut:a/b")), "{notes:?}");
    // imported again (its UUID): replaced under its id, with a copy in Profiles/ whose name fits
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    assert_eq!(r["imported"][0]["id"], long.as_str(), "{r}");
    let p = the_profile(&s);
    let copy = Path::new(&p.file);
    assert_eq!(copy.parent(), Some(lib.join("Profiles").as_path()), "{}", p.file);
    // a name every common file system takes (255 bytes), and not the whole id
    let name = copy.file_name().unwrap().len();
    assert!(copy.is_file() && name <= 255 && name < long.len(), "{}", p.file);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The library holds a profile without a UUID; a batch brings two files with its name and group and different UUIDs.
/// The old profile could be either, so neither replaces it: each file is a profile of its own, in either order, in a
/// dry run as in the import, and every file has one row. Before, the last one read replaced it and the earlier file
/// was left out: which UUID was lost depended on the order of the files.
#[test]
fn two_files_replacing_one_profile_give_one_row() {
    let src = temp_dir("onetarget");
    let plain = write(&src, "plain.xmp", &look_xmp("Target", Some("One Target"), "", SETTINGS, None));
    let a = write(&src, "a.xmp", &look_xmp("Target", Some("One Target"), "AAA1", SETTINGS, None));
    let b = write(&src, "b.xmp", &look_xmp("Target", Some("One Target"), "BBB2", SETTINGS, None));
    for paths in [[&a, &b], [&b, &a]] {
        let mut s = Session::with_demo();
        s.execute("profile.import", &json!({"paths": [plain]})).unwrap();
        let id = the_profile(&s).id;
        for dry in [true, false] {
            let r = s.execute("preset.import", &json!({"paths": paths, "dryRun": dry})).unwrap();
            let rows = r["lookProfiles"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "a row per file (dry: {dry}): {r}");
            assert!(rows.iter().all(|x| x["id"] != id.as_str() && x.get("existing").is_none()), "neither replaces it: {r}");
            assert_eq!(r["lookProfilesSkipped"].as_array().unwrap().len(), 0, "{r}");
        }
        assert_eq!(profile_uuids(&s), ["", "aaa1", "bbb2"], "{paths:?}");
        // the same from Import Profiles, in a library that holds only the ambiguous profile (in the session above, the
        // presets' import has already added both UUIDs, so each file would just find its own): a row per file, and
        // neither replaces it
        let mut fresh = Session::with_demo();
        fresh.execute("profile.import", &json!({"paths": [plain]})).unwrap();
        let id = the_profile(&fresh).id;
        let r = fresh.execute("profile.import", &json!({"paths": paths})).unwrap();
        let rows = r["imported"].as_array().unwrap();
        assert_eq!((rows.len(), r["failed"].as_array().unwrap().len(), r["skipped"].as_array().unwrap().len()), (2, 0, 0), "{r}");
        assert!(rows.iter().all(|x| x["id"] != id.as_str() && x.get("existing").is_none()), "neither replaces it: {r}");
        assert_eq!(profile_uuids(&fresh), ["", "aaa1", "bbb2"], "{paths:?}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile imported again with only its camera changed renders for other photos: the session's catalogue is not
/// the one before (what tells the grid and filmstrip their thumbnails are stale); imported again unchanged, it is.
#[test]
fn reimporting_with_only_another_camera_changes_the_catalogue() {
    let src = temp_dir("recamera");
    let mut s = Session::with_demo();
    let s1 = write(&src, "s1.xmp", &made_for("Recamera", "Recamera Pack", "Synthetic S1"));
    let x2 = write(&src, "x2.xmp", &made_for("Recamera", "Recamera Pack", "Synthetic X2"));
    s.execute("profile.import", &json!({"paths": [s1.clone()]})).unwrap();
    let before = s.media.imported_profiles.clone();
    s.execute("profile.import", &json!({"paths": [s1]})).unwrap();
    assert!(s.media.imported_profiles == before, "unchanged: the same content");
    let r = s.execute("profile.import", &json!({"paths": [x2]})).unwrap();
    assert_eq!(r["imported"][0]["existing"], true, "{r}");
    assert!(s.media.imported_profiles != before, "only the camera changed: other content");
    let _ = std::fs::remove_dir_all(&src);
}

/// Sync, Paste, Auto Sync and a preset carried to a mixed-camera selection leave the other camera's photo its own
/// profile, and say how many photos did so (`keptOwnProfile`); a carry every photo takes whole says nothing.
#[test]
fn carrying_a_camera_profile_reports_the_photos_that_kept_theirs() {
    let src = temp_dir("keptcount");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Kept", "Kept Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 60})).unwrap();
    let own = s.develop_of(x2).unwrap().profile.clone();
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    s.execute("preset.create", &json!({"name": "Kept preset"})).unwrap();
    let preset = s.presets.iter().find(|p| p.name == "Kept preset").unwrap().id.clone();
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [s1.0, x2.0], "active": s1.0})).unwrap();
    for (cmd, p) in [("develop.sync", json!({})), ("develop.paste", json!({})), ("preset.apply", json!({"id": preset}))] {
        let r = s.execute(cmd, &p).unwrap();
        assert_eq!(r["keptOwnProfile"], 1, "{cmd}: {r}");
        assert_eq!(s.develop_of(x2).unwrap().profile, own, "{cmd}: the other camera's photo keeps its profile");
    }
    // Auto Sync: a built-in profile goes on every photo (nothing to say), the camera's one only on its photos (said)
    s.auto_sync = true;
    let r = s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    let own = s.develop_of(x2).unwrap().profile.clone();
    assert_eq!(own.id, "lc.color");
    let r = s.execute("develop.profile", &json!({"id": id, "amount": 40})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    assert_eq!(s.develop_of(x2).unwrap().profile, own);
    let _ = std::fs::remove_dir_all(&src);
}

/// Carrying only a profile made for another camera to a photo (Paste, Paste from Previous, Sync, a preset) changes
/// nothing on it: no change is counted, no History entry is made, and with no photo changed there is no undo step, so
/// the redo history stays; the photo is still said to have kept its own profile. Before, each made an operation that
/// set the photo's settings to what they were (`changed: 1`, a History entry, the redo history cleared).
#[test]
fn carrying_only_another_cameras_profile_changes_nothing() {
    let src = temp_dir("keptnoop");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Noop", "Noop Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    let preset = add_preset(&mut s, "user.kept-noop", json!({"profile": {"id": id, "amount": 70}}));
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["profile"]})).unwrap();
    // something to redo
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let (redo, history, settings) = (s.redo.len(), s.catalog.photo(x2).unwrap().history.len(), s.develop_of(x2).unwrap());
    assert!(redo > 0);
    // (Paste from Previous: the S1 photo was the active one before)
    s.execute("library.select", &json!({"ids": [s1.0], "active": s1.0})).unwrap();
    s.execute("library.select", &json!({"ids": [x2.0], "active": x2.0})).unwrap();
    let runs = [
        ("develop.paste", json!({"ids": [x2.0]})),
        ("develop.pastePrevious", json!({"ids": [x2.0], "groups": ["profile"]})),
        ("preset.apply", json!({"id": preset, "ids": [x2.0]})),
    ];
    for (cmd, p) in runs {
        let r = s.execute(cmd, &p).unwrap();
        assert_eq!(r["keptOwnProfile"], 1, "{cmd}: {r}");
        // (Paste and Paste from Previous promise `changed`; a preset's result has none)
        if cmd == "preset.apply" {
            assert!(r.get("changed").is_none_or(|c| c == 0), "{cmd}: {r}");
        } else {
            assert_eq!(r["changed"], 0, "{cmd}: {r}");
        }
        assert_eq!(s.catalog.photo(x2).unwrap().history.len(), history, "{cmd}: no History entry");
        assert_eq!(s.redo.len(), redo, "{cmd}: the redo history stays");
        assert_eq!(s.develop_of(x2).unwrap(), settings, "{cmd}");
    }
    s.execute("library.select", &json!({"ids": [s1.0, x2.0], "active": s1.0})).unwrap();
    let r = s.execute("develop.sync", &json!({"groups": ["profile"]})).unwrap();
    assert_eq!((r["changed"].clone(), r["keptOwnProfile"].clone()), (json!(0), json!(1)), "sync: {r}");
    assert_eq!(s.catalog.photo(x2).unwrap().history.len(), history, "sync: no History entry");
    assert_eq!(s.redo.len(), redo, "sync: the redo history stays");
    let _ = std::fs::remove_dir_all(&src);
}

/// Only the camera rule makes a carry a no-op. A carry no profile restriction touches whose settings are the photo's own
/// already (a repeat Paste, Paste from Previous, Sync, a preset applied again) is recorded as asked: a History entry on
/// the photo, an undo step, `changed` counting it, as before the rule. Before, every carry that ended on the photo's
/// own settings was dropped, so a repeat paste made no History entry and no undo step.
#[test]
fn a_repeat_carry_of_the_photos_own_settings_is_still_an_undo_step() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    let preset = add_preset(&mut s, "user.repeat", json!({"light": {"exposure": 0.3}}));
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.3})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.sync", &json!({})).unwrap();
    // (Paste from Previous: `a` was the active one before `b`)
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    let runs = [
        ("develop.paste", json!({"ids": [a.0]}), a),
        ("develop.paste", json!({"ids": [b.0]}), b),
        ("develop.pastePrevious", json!({"ids": [b.0]}), b),
        ("preset.apply", json!({"id": preset, "ids": [b.0]}), b),
    ];
    for (cmd, p, photo) in runs {
        let (undo, history, settings) = (s.undo.len(), s.catalog.photo(photo).unwrap().history.len(), s.develop_of(photo).unwrap());
        let r = s.execute(cmd, &p).unwrap();
        assert!(r.get("keptOwnProfile").is_none(), "{cmd}: {r}");
        // (Paste and Paste from Previous promise `changed`; a preset's result has none)
        if cmd == "preset.apply" {
            assert!(r.get("changed").is_none_or(|c| c == 1), "{cmd}: {r}");
        } else {
            assert_eq!(r["changed"], 1, "{cmd}: {r}");
        }
        assert_eq!(s.undo.len(), undo + 1, "{cmd}: an undo step");
        assert_eq!(s.catalog.photo(photo).unwrap().history.len(), history + 1, "{cmd}: a History entry");
        assert_eq!(s.develop_of(photo).unwrap(), settings, "{cmd}: the photo's own settings");
    }
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    let (undo, history) = (s.undo.len(), s.catalog.photo(b).unwrap().history.len());
    let r = s.execute("develop.sync", &json!({})).unwrap();
    assert_eq!(r["changed"], 1, "sync: {r}");
    assert_eq!(s.undo.len(), undo + 1, "sync: an undo step");
    assert_eq!(s.catalog.photo(b).unwrap().history.len(), history + 1, "sync: a History entry");
}

/// `keptOwnProfile` counts photos, not the times a step kept a profile: a preset applied to ids that name the other
/// camera's photo twice reports one photo. Before, each mention counted, and the result said 2 of a 1-photo change.
#[test]
fn a_photo_named_twice_counts_once_as_kept() {
    let src = temp_dir("kepttwice");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Twice", "Twice Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    let preset = add_preset(&mut s, "user.kept-twice", json!({"profile": {"id": id, "amount": 70}, "light": {"exposure": 0.2}}));
    let r = s.execute("preset.apply", &json!({"id": preset, "ids": [x2.0, x2.0, s1.0]})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "one photo kept its profile: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A command run inside another that fails changed none of its photos: the photos its steps found keeping their own
/// profile are not the outer command's to report. Before, they were added to the outer command's `keptOwnProfile`.
#[test]
fn a_failed_inner_command_adds_no_kept_profile_to_the_outer_one() {
    let src = temp_dir("keptinner");
    let mut s = Session::with_demo();
    let (_, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Inner", "Inner Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    let r = s
        .execute_fn("test.outer", |s| {
            let inner = s.execute_fn("test.inner", |s| {
                let mut d = (*s.develop_of(x2).unwrap()).clone();
                d.profile.id = id.clone();
                // the step keeps the photo's own profile (and is counted), then the command fails: nothing is committed
                assert!(s.develop_op(x2, d, "Inner").is_some());
                Err(crate::EngineError::Other("the inner command failed".into()))
            });
            assert!(inner.is_err());
            Ok(json!({}))
        })
        .unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "the failed inner command's photo isn't reported: {r}");
    // an inner command that succeeds is the outer one's too
    let r = s
        .execute_fn("test.outer", |s| {
            s.execute_fn("test.inner", |s| {
                let mut d = (*s.develop_of(x2).unwrap()).clone();
                d.profile.id = id.clone();
                let op = s.develop_op(x2, d, "Inner").unwrap();
                s.commit("Inner", op)?;
                Ok(json!({}))
            })?;
            Ok(json!({}))
        })
        .unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Auto Sync on, the other camera's photo has a profile and Amount of its own and kept them when the active photo took
/// a profile made for its camera only. An edit of the active photo's Amount alone (a delta naming no profile id) is
/// that profile's Amount: the other photo keeps its own Amount too, and the result says so. Before, the decision
/// compared the other photo's profile id before and after the edit, which an Amount alone doesn't change, so its own
/// profile silently took the Amount.
#[test]
fn an_amount_auto_synced_from_another_cameras_profile_leaves_a_kept_profile_alone() {
    let src = temp_dir("keptamount");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Amount", "Amount Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 60})).unwrap();
    let own = s.develop_of(x2).unwrap().profile.clone();
    s.execute("library.select", &json!({"ids": [s1.0, x2.0], "active": s1.0})).unwrap();
    s.auto_sync = true;
    let r = s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    assert_eq!(s.develop_of(x2).unwrap().profile, own);
    let r = s.execute("develop.set", &json!({"control": "profile.amount", "value": 40})).unwrap();
    let active = s.develop_of(s1).unwrap().profile.clone();
    assert_eq!(active.id, id);
    assert_ne!(active.amount, 70.0, "the active photo took the edit");
    assert_eq!(s.develop_of(x2).unwrap().profile, own, "the other photo keeps its own profile and Amount");
    assert_eq!(r["keptOwnProfile"], 1, "and is reported: {r}");
    // an edit that carries no profile says nothing
    let r = s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.3})).unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Apply Settings JSON naming a profile made for another camera than the active photo's is refused, naming the camera,
/// as Set Profile refuses it: the photo would name a profile it renders without. Before, it returned success.
#[test]
fn applying_settings_json_with_another_cameras_profile_is_refused() {
    let src = temp_dir("mergecamera");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Merge", "Merge Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    let before = s.develop_of(x2).unwrap();
    let partial = json!({"settings": {"profile": {"id": id, "amount": 100}, "light": {"exposure": 0.5}}});
    let e = s.execute("develop.merge", &partial).unwrap_err().to_string();
    assert!(e.contains("Synthetic S1"), "names the camera it is made for: {e}");
    let set = s.execute("develop.profile", &json!({"id": id})).unwrap_err().to_string();
    assert_eq!(e.split_once(':').map(|x| x.1), set.split_once(':').map(|x| x.1), "the reason Set Profile gives");
    assert_eq!(s.develop_of(x2).unwrap(), before, "nothing changed");
    // on its own camera's photo it applies
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.merge", &partial).unwrap();
    assert_eq!(s.develop_of(s1).unwrap().profile.id, id);
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar read onto a photo (on import or Read Metadata from File) whose settings name a profile made for another
/// camera: the photo keeps its own profile and takes the rest, and the read says so. Before, the photo named a profile
/// it renders without.
#[test]
fn a_sidecar_naming_another_cameras_profile_leaves_the_photo_its_own() {
    let src = temp_dir("sidecarcamera");
    let mut s = Session::with_demo();
    let (_, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Sidecar", "Sidecar Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    let photo = (**s.catalog.photo(x2).unwrap()).clone();
    let mut named = (*photo.develop).clone();
    named.profile.id = id;
    named.light.exposure = photo.develop.light.exposure + 0.5;
    let sc = crate::sidecar::SidecarData { develop: Some(crate::sidecar::DevelopPatch::Full(Box::new(named.clone()))), ..Default::default() };
    let mut read = photo.clone();
    let merged = crate::sidecar::merge_into(&mut read, &sc, &s.lut_profiles, "2026-01-01T00:00:00");
    assert_eq!(merged, crate::sidecar::Merged { develop: true, kept_own_profile: true });
    assert_eq!(read.develop.profile, photo.develop.profile, "keeps its own profile");
    assert_eq!(read.develop.light.exposure, named.light.exposure, "takes the rest");
    // counted for the command that reads it
    s.sidecar_op(x2, sc).unwrap();
    assert_eq!(s.take_kept_own_profile().len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// Importing photos with a preset whose profile is made for another camera: the photos keep their own profile, take
/// the rest of the preset, and the import's report says how many did (`keptOwnProfile`). Before, it said nothing.
#[test]
fn importing_with_another_cameras_preset_profile_reports_the_photos_that_kept_theirs() {
    let src = temp_dir("importkept");
    let lib = temp_dir("importkept-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Import", "Import Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    let preset = lightcraft_develop::Preset {
        id: "user.import-kept".into(),
        name: "Import kept".into(),
        group: "User Presets".into(),
        settings: json!({"profile": {"id": id, "amount": 70}, "light": {"exposure": 0.5}}),
        favorite: false,
        builtin: false,
    };
    let pid = s.add_presets(vec![preset]).into_iter().next().unwrap();
    let file = png_at(&src.join("photo.png"));
    let r = s.execute("library.import", &json!({"paths": [file], "preset": pid})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let photo = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let d = s.develop_of(photo).unwrap();
    assert_ne!(d.profile.id, id, "keeps its own profile");
    assert!(d.light.exposure > 0.0, "takes the rest of the preset");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A small procedural PNG at `path`, its pixels its name's, from another camera than the profiles made for the
/// Synthetic S1 (its EXIF names the Testmaker Synthetic X2). A camera that isn't recorded is not another camera, so
/// these photos record one.
fn png_at(path: &Path) -> String {
    let (w, h) = (24usize, 16usize);
    let seed = path.file_name().unwrap().as_encoded_bytes().iter().fold(0u8, |a, b| a.wrapping_mul(31).wrapping_add(*b));
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9) as u8, (i / w * 13) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
        make: Some("Testmaker".into()),
        model: Some("Synthetic X2".into()),
        ..Default::default()
    });
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &meta).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, png).unwrap();
    path.to_string_lossy().to_string()
}

/// A library on disk with a profile made for the Synthetic S1 only (its id), and `tag`'s scratch folder.
fn library_with_s1_profile(tag: &str) -> (Session, String, PathBuf, PathBuf) {
    let src = temp_dir(tag);
    let lib = temp_dir(&format!("{tag}-lib"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let name = format!("S1 {tag}");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for(&name, &format!("{tag} Pack"), "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    (s, id, src, lib)
}

/// A user preset of `settings`, added to `s`: its id.
fn add_preset(s: &mut Session, id: &str, settings: Value) -> String {
    let preset =
        lightcraft_develop::Preset { id: id.into(), name: id.into(), group: "User Presets".into(), settings, favorite: false, builtin: false };
    s.add_presets(vec![preset]).into_iter().next().unwrap()
}

/// Photos whose settings name a profile they can't render with (made for another camera than theirs).
fn misfits(s: &Session) -> Vec<String> {
    s.catalog.photos().filter(|p| !s.profile_fits_photo(&p.develop.profile.id, p.id)).map(|p| p.file_name.clone()).collect()
}

/// Synchronize Folder reads a sidecar as Read Metadata from File does. A sidecar naming a profile made for another
/// camera than its photo's says nothing more about it once read (the read keeps the photo's own profile, and says so):
/// the scan no longer lists it. Before, the scan merged it without the profiles and the camera rule, so it saw the
/// profile as news at every synchronize, and a read changed nothing.
#[test]
fn a_sidecar_naming_another_cameras_profile_is_no_news_once_read() {
    let (mut s, id, src, lib) = library_with_s1_profile("syncnews");
    let folder = src.join("trip");
    let file = png_at(&folder.join("a.png"));
    s.execute("library.import", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    let photo = (**s.catalog.photos().next().unwrap()).clone();
    let own = photo.develop.profile.clone();
    let mut saved = photo.clone();
    let mut named = (*photo.develop).clone();
    named.profile.id = id.clone();
    saved.develop = std::sync::Arc::new(named);
    saved.rating = 3;
    let xmp = Path::new(&file).with_extension("xmp");
    std::fs::write(&xmp, s.sidecar_packet_of(&saved)).unwrap();
    // saved after the photo came in
    let f = std::fs::File::options().write(true).open(&xmp).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
    let scan =
        |s: &mut Session| s.execute("folder.scanChanges", &json!({"path": folder.to_string_lossy()})).unwrap()["metadata"].as_array().unwrap().len();
    assert_eq!(scan(&mut s), 1, "the rating is news");
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [photo.id.0]})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let read = s.catalog.photo(photo.id).unwrap();
    assert_eq!((read.rating, &read.develop.profile), (3, &own), "the rating is read, the profile kept");
    assert_eq!(scan(&mut s), 0, "nothing more to read");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar naming a `.cube` profile of this library (our own settings) beside a `crs:Look` of another app's own
/// profile (one of its basic profiles, or one that has no equivalent here) keeps the `.cube` profile: LightCraft writes
/// a reference only for a profile read from XMP, so that one was not written by it and says nothing about the id.
/// Read Metadata from File keeps the profile, and the sync scan reports no news. Before, the profile was swapped for an
/// id no profile has, and the scan listed the photo at every synchronize.
#[test]
fn a_sidecar_keeps_a_cube_profile_beside_another_apps_own_profile_reference() {
    let src = temp_dir("cubebeside");
    let lib = temp_dir("cubebeside-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let cube = write(&src, "warm.cube", "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n");
    let r = s.execute("profile.import", &json!({"paths": [cube]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let folder = src.join("trip");
    let file = png_at(&folder.join("a.png"));
    s.execute("library.import", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    let own = s.catalog.photo(photo).unwrap().develop.profile.clone();
    assert_eq!(own.id, id, "the photo has the profile");
    let scan =
        |s: &mut Session| s.execute("folder.scanChanges", &json!({"path": folder.to_string_lossy()})).unwrap()["metadata"].as_array().unwrap().len();
    for theirs in ["Adobe Landscape", "Adobe Standard"] {
        let look = json!({"name": theirs, "group": "Profiles", "amount": 100.0});
        let packet = crate::sidecar::with_look(s.sidecar_packet_of(s.catalog.photo(photo).unwrap()), Some(&look));
        let xmp = Path::new(&file).with_extension("xmp");
        std::fs::write(&xmp, packet).unwrap();
        // saved after the photo's last edit
        let f = std::fs::File::options().write(true).open(&xmp).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        assert_eq!(scan(&mut s), 0, "{theirs}: nothing the library doesn't have");
        s.execute("photo.readMetadataFromFile", &json!({"ids": [photo.0]})).unwrap();
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile, own, "{theirs}: the profile is kept");
        assert_eq!(scan(&mut s), 0, "{theirs}: no news once read");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Every edit that writes a photo's settings keeps the camera rule: Sync, Paste, Paste from Previous, Auto Sync,
/// presets (at full and part Amount), Read Metadata from File, imports (the default preset, the sidecar, an import
/// preset), a single-photo request (refused) and any edit committed through the session's commit of settings. After
/// each, no photo names a profile made for another camera than its own.
#[test]
fn no_edit_leaves_a_photo_naming_another_cameras_profile() {
    let src = temp_dir("invariant");
    let mut s = Session::with_demo();
    let (s1, x2) = photos_of(&s, "Synthetic S1");
    s.execute("profile.import", &json!({"paths": [write(&src, "s1.xmp", &made_for("S1 Invariant", "Invariant Pack", "Synthetic S1"))]})).unwrap();
    let id = the_profile(&s).id;
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 70})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    let preset = add_preset(&mut s, "user.invariant", json!({"profile": {"id": id, "amount": 60}, "light": {"exposure": 0.4}}));
    // each step with what it must do: carry the rest of the edit and say the other camera's photo kept its own
    // profile (`Some(1)`), or refuse a request naming the profile for that one photo (`None`)
    let steps: Vec<(&str, Value, Value, Option<u64>)> = vec![
        ("develop.sync", json!({"ids": [s1.0, x2.0], "active": s1.0}), json!({}), Some(1)),
        ("develop.paste", json!({"ids": [x2.0]}), json!({}), Some(1)),
        ("preset.apply", json!({"ids": [s1.0, x2.0], "active": s1.0}), json!({"id": preset}), Some(1)),
        ("preset.apply", json!({"ids": [s1.0, x2.0], "active": s1.0}), json!({"id": preset, "amount": 50}), Some(1)),
        ("develop.merge", json!({"ids": [x2.0]}), json!({"settings": {"profile": {"id": id}}}), None),
        ("develop.profile", json!({"ids": [x2.0]}), json!({"id": id}), None),
    ];
    for (cmd, selection, params, kept) in steps {
        s.execute("library.select", &selection).unwrap();
        let r = s.execute(cmd, &params);
        match kept {
            Some(n) => assert_eq!(r.as_ref().map(|v| v["keptOwnProfile"].clone()).ok(), Some(json!(n)), "{cmd} carries the rest: {r:?}"),
            None => {
                let e = r.as_ref().expect_err(cmd).to_string();
                assert!(e.contains("Synthetic S1"), "{cmd} is refused, naming the camera: {e}");
            }
        }
        assert!(misfits(&s).is_empty(), "{cmd}: {:?}", misfits(&s));
    }
    // Paste from Previous: the S1 photo, then the other
    s.execute("library.select", &json!({"ids": [s1.0]})).unwrap();
    s.execute("library.select", &json!({"ids": [x2.0]})).unwrap();
    s.execute("develop.pastePrevious", &json!({})).unwrap();
    assert!(misfits(&s).is_empty(), "develop.pastePrevious: {:?}", misfits(&s));
    // Auto Sync: the profile, then its Amount alone
    s.execute("library.select", &json!({"ids": [s1.0, x2.0], "active": s1.0})).unwrap();
    s.auto_sync = true;
    s.execute("develop.profile", &json!({"id": id, "amount": 50})).unwrap();
    s.execute("develop.set", &json!({"control": "profile.amount", "value": 30})).unwrap();
    s.auto_sync = false;
    assert!(misfits(&s).is_empty(), "auto sync: {:?}", misfits(&s));
    // a sidecar read
    let photo = (**s.catalog.photo(x2).unwrap()).clone();
    let mut named = (*photo.develop).clone();
    named.profile.id = id.clone();
    let sc = crate::sidecar::SidecarData { develop: Some(crate::sidecar::DevelopPatch::Full(Box::new(named.clone()))), ..Default::default() };
    let op = s.sidecar_op(x2, sc).unwrap();
    s.commit("Read Metadata from File", op).unwrap();
    assert!(misfits(&s).is_empty(), "sidecar read: {:?}", misfits(&s));
    // any other edit, committed as every edit is
    let op = s.develop_op(x2, named, "Any edit").unwrap();
    s.commit("Any edit", op).unwrap();
    assert!(misfits(&s).is_empty(), "an edit naming the profile: {:?}", misfits(&s));
    // imports: the default preset, the sidecar, an import preset
    let (mut s, id, src2, lib) = library_with_s1_profile("invariant-import");
    let preset = add_preset(&mut s, "user.invariant-import", json!({"profile": {"id": id, "amount": 60}, "light": {"exposure": 0.4}}));
    s.import_defaults.other_preset = Some(preset.clone());
    let with_sidecar = png_at(&src2.join("photos/b.png"));
    let mut p = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(0),
        lightcraft_catalog::Source::File { path: with_sidecar.clone() },
        "b.png",
        "PNG",
        24,
        16,
        "2026-01-01T00:00:00",
    );
    let mut named = lightcraft_develop::DevelopSettings::default();
    named.profile.id = id.clone();
    p.develop = std::sync::Arc::new(named);
    std::fs::write(Path::new(&with_sidecar).with_extension("xmp"), s.sidecar_packet_of(&p)).unwrap();
    png_at(&src2.join("photos/c.png"));
    let r = s.execute("library.import", &json!({"paths": [src2.join("photos").to_string_lossy()], "preset": preset})).unwrap();
    assert_eq!(s.catalog.len(), 2, "{r}");
    assert!(misfits(&s).is_empty(), "imports: {:?}", misfits(&s));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&src2);
    let _ = std::fs::remove_dir_all(&lib);
}

/// An import's default preset names a profile made for another camera (the photo keeps its own), then the photo's
/// sidecar gives it a profile that fits: the photo ends with the sidecar's profile, not its own, and isn't counted as
/// having kept it. Before, the two steps' flags were or-ed and it was counted.
#[test]
fn a_profile_the_sidecar_gives_after_a_kept_one_isnt_counted_as_kept() {
    let (mut s, id, src, lib) = library_with_s1_profile("keptthensidecar");
    let preset = add_preset(&mut s, "user.kept-then-sidecar", json!({"profile": {"id": id, "amount": 60}}));
    s.import_defaults.other_preset = Some(preset);
    let file = png_at(&src.join("photos/a.png"));
    let mut p = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(0),
        lightcraft_catalog::Source::File { path: file.clone() },
        "a.png",
        "PNG",
        24,
        16,
        "2026-01-01T00:00:00",
    );
    let mut vivid = lightcraft_develop::DevelopSettings::default();
    vivid.profile.id = "lc.vivid".into();
    p.develop = std::sync::Arc::new(vivid);
    std::fs::write(Path::new(&file).with_extension("xmp"), s.sidecar_packet_of(&p)).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file]})).unwrap();
    let photo = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.develop_of(photo).unwrap().profile.id, "lc.vivid", "the sidecar's profile");
    assert!(r.get("keptOwnProfile").is_none_or(|n| n == 0), "{r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A preset whose profile is made for another camera, applied at 0 %, changes nothing and isn't counted, also on a
/// photo with an import state (where 0 % means the import state's values). Before, it was counted.
#[test]
fn a_preset_at_nothing_counts_no_kept_profile() {
    let (mut s, id, src, lib) = library_with_s1_profile("keptatzero");
    let look = add_preset(&mut s, "user.import-look", json!({"light": {"exposure": 0.3}}));
    s.import_defaults.other_preset = Some(look);
    let r = s.execute("library.import", &json!({"paths": [png_at(&src.join("a.png"))]})).unwrap();
    let photo = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert!(s.catalog.photo(photo).unwrap().import_look.is_some(), "an import state");
    let preset = add_preset(&mut s, "user.zero", json!({"profile": {"id": id, "amount": 60}, "light": {"contrast": 20}}));
    let before = s.develop_of(photo).unwrap();
    let r = s.execute("preset.apply", &json!({"id": preset, "amount": 0, "ids": [photo.0]})).unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    assert_eq!(s.develop_of(photo).unwrap().profile, before.profile);
    // at full Amount it is counted
    let r = s.execute("preset.apply", &json!({"id": preset, "ids": [photo.0]})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The profiles (UUIDs, sorted; empty for one without) a session holds.
fn profile_uuids(s: &Session) -> Vec<String> {
    let mut v: Vec<String> = s.lut_profiles.iter().filter_map(|p| p.look.as_ref()).map(|l| l.uuid.clone()).collect();
    v.sort();
    v
}

/// Three files of one name and group: A (a UUID), B (none) and C (another UUID). B could be either profile, so it
/// joins neither, and what an import keeps is a property of the files, never of their order: in every order, in a
/// dry run as in the import, both profiles with a UUID are kept, each file has one row, and every file left out for
/// another names a file that was kept. Imported one at a time, in any order, the files give the same profiles (B,
/// imported after one of them, is that profile's new version and keeps its UUID; imported after both, it is left
/// out). Before, the batch kept B for A or for C depending on the order, and one file at a time kept only the last
/// UUID: a profile with a UUID was lost, and a preset naming it by its UUID found a namesake.
#[test]
fn which_namesakes_an_import_keeps_never_depends_on_the_order() {
    let src = temp_dir("chain");
    let file = |name: &str, uuid: &str| write(&src, &format!("{name}.xmp"), &look_xmp("Chain", Some("Chain Pack"), uuid, SETTINGS, None));
    let files = [file("a", "C0FFEE01"), file("b", ""), file("c", "C0FFEE02")];
    let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let want = vec!["c0ffee01".to_string(), "c0ffee02".to_string()];
    for order in orders {
        let paths: Vec<&String> = order.iter().map(|&i| &files[i]).collect();
        // the batch
        let mut s = Session::with_demo();
        for dry in [true, false] {
            let r = s.execute("preset.import", &json!({"paths": paths, "dryRun": dry})).unwrap();
            let rows = r["lookProfiles"].as_array().unwrap();
            let skipped = r["lookProfilesSkipped"].as_array().unwrap();
            assert_eq!(rows.len() + skipped.len(), 3, "one row per file ({order:?}, dry: {dry}): {r}");
            assert_eq!(rows.len(), 2, "both profiles with a UUID ({order:?}, dry: {dry}): {r}");
            let left_out: Vec<&str> = skipped.iter().map(|x| x[0].as_str().unwrap()).collect();
            for x in skipped {
                if let Some(by) = x[1].as_str().unwrap().strip_prefix("replaced by ") {
                    assert!(!left_out.contains(&by), "names a file that was kept ({order:?}, dry: {dry}): {r}");
                }
            }
        }
        assert_eq!(profile_uuids(&s), want, "the batch, {order:?}");
        for uuid in ["C0FFEE01", "C0FFEE02"] {
            let found = crate::profile_refs::resolve(&json!({"name": "Chain", "group": "Chain Pack", "uuid": uuid}), &s.lut_profiles);
            let crate::profile_refs::Resolved::Imported(id) = found else { panic!("{uuid} not found ({order:?})") };
            let p = s.lut_profiles.iter().find(|p| p.id == id).unwrap();
            assert!(p.look.as_ref().unwrap().uuid.eq_ignore_ascii_case(uuid), "a preset naming {uuid} finds a namesake ({order:?})");
        }
        // one file at a time
        let mut s = Session::with_demo();
        for p in &paths {
            s.execute("preset.import", &json!({"paths": [p]})).unwrap();
        }
        assert_eq!(profile_uuids(&s), want, "one at a time, {order:?}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// The profiles of `group` a library holds: id, name and UUID.
fn library_of(s: &Session, group: &str) -> Vec<(String, String, String)> {
    let mut v: Vec<(String, String, String)> = s
        .lut_profiles
        .iter()
        .filter(|p| p.group == group)
        .map(|p| (p.id.clone(), p.name.clone(), p.look.as_ref().map(|l| l.uuid.clone()).unwrap_or_default()))
        .collect();
    v.sort();
    v
}

/// A batch's profiles form groups (one profile each), and what a group is, its UUID and the profile of the library
/// its kept version replaces, is the group's, never that of whichever file of it is kept last. Over every order of a
/// batch, on a library that already holds profiles, the import leaves the same library (the same ids, names and
/// UUIDs; a profile it adds is compared without its id, which follows the order), a dry run reports and resolves the same rows and profiles as the import, and no two profiles of the library
/// share a UUID. Before, a library profile "Old Name" (UUID U) with a batch of its renamed version "New Name" (U) and
/// a "New Name" without a UUID kept the file without one, which found no profile by its name: read in that order, the
/// import added a second profile with U next to "Old Name", and in the other order it replaced "Old Name".
#[test]
fn what_a_batch_leaves_in_the_library_never_depends_on_the_order() {
    let src = temp_dir("order-lib");
    let group = "Order Lib Pack";
    let file = |stem: &str, name: &str, uuid: &str| write(&src, &format!("{stem}.xmp"), &look_xmp(name, Some(group), uuid, SETTINGS, None));
    // (the library's files, the batch's files, the UUIDs the library holds after it, in any order)
    let scenarios: Vec<(Vec<String>, Vec<String>, Vec<&str>)> = vec![
        // the review's case: the renamed version and its namesake without a UUID replace "Old Name"
        (vec![file("old", "Old Name", "AAAA0001")], vec![file("v2", "New Name", "AAAA0001"), file("nou", "New Name", "")], vec!["aaaa0001"]),
        // the versions replace two profiles of the library, one by its UUID: that one is replaced, the other kept
        (
            vec![file("n0", "N", ""), file("old2", "Old", "BBBB0001")],
            vec![file("n-v2", "N", "BBBB0001"), file("n-nou", "N", "")],
            vec!["", "bbbb0001"],
        ),
        // the versions replace two profiles of the library and neither has their UUID: none is imported
        (
            vec![file("a0", "A", ""), file("b0", "B", "")],
            vec![file("x-a", "A", "CCCC0001"), file("x-b", "B", "CCCC0001"), file("x-nou", "A", "")],
            vec!["", ""],
        ),
        // namesakes on an empty library: the one without a UUID joins neither
        (vec![], vec![file("ch-a", "Chain", "C0FFEE11"), file("ch-b", "Chain", ""), file("ch-c", "Chain", "C0FFEE12")], vec!["c0ffee11", "c0ffee12"]),
    ];
    for (k, (library, batch, uuids)) in scenarios.iter().enumerate() {
        let mut outcome: Option<Vec<(String, String, String)>> = None;
        let mut orders: Vec<Vec<usize>> = vec![vec![]];
        for n in 0..batch.len() {
            orders = orders
                .into_iter()
                .flat_map(|o| {
                    (0..=o.len()).map(move |at| {
                        let mut o = o.clone();
                        o.insert(at, n);
                        o
                    })
                })
                .collect();
        }
        for order in orders {
            let paths: Vec<&String> = order.iter().map(|&i| &batch[i]).collect();
            let mut s = Session::with_demo();
            if !library.is_empty() {
                s.execute("preset.import", &json!({"paths": library})).unwrap();
            }
            let before = library_of(&s, group);
            let dry = s.execute("preset.import", &json!({"paths": paths, "dryRun": true})).unwrap();
            assert_eq!(library_of(&s, group), before, "a dry run changes nothing (scenario {k}, {order:?})");
            let r = s.execute("preset.import", &json!({"paths": paths})).unwrap();
            assert_eq!(r["lookProfiles"], dry["lookProfiles"], "a dry run reports the import (scenario {k}, {order:?}): {r}");
            assert_eq!(r["lookProfilesSkipped"], dry["lookProfilesSkipped"], "scenario {k}, {order:?}");
            let rows = r["lookProfiles"].as_array().unwrap().len() + r["lookProfilesSkipped"].as_array().unwrap().len();
            assert_eq!(rows, batch.len(), "one row per file (scenario {k}, {order:?}): {r}");
            // (a profile the batch adds gets the next free id in the order it is read: only the library's ids are compared)
            let mut after: Vec<(String, String, String)> = library_of(&s, group)
                .into_iter()
                .map(|(id, name, uuid)| (if before.iter().any(|b| b.0 == id) { id } else { "new".into() }, name, uuid))
                .collect();
            after.sort();
            let mut held: Vec<&str> = after.iter().map(|p| p.2.as_str()).collect();
            held.sort_unstable();
            assert_eq!(held, *uuids, "the library's UUIDs (scenario {k}, {order:?}): {after:?}");
            let mut with_uuid: Vec<&str> = held.iter().copied().filter(|u| !u.is_empty()).collect();
            let all = with_uuid.len();
            with_uuid.dedup();
            assert_eq!(with_uuid.len(), all, "two profiles share a UUID (scenario {k}, {order:?}): {after:?}");
            match &outcome {
                None => outcome = Some(after),
                Some(first) => assert_eq!(&after, first, "the library depends on the order (scenario {k}, {order:?})"),
            }
        }
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile file of a large batch, built directly (reading thousands of files would time the reading).
fn batch_file(i: usize, name: &str, uuid: &str) -> crate::look_profiles::LookFile {
    let info = crate::cmd::lut_profiles::LookInfo { uuid: uuid.into(), supports_amount: true, settings: json!({}), ..Default::default() };
    crate::look_profiles::LookFile {
        file: format!("file {i}"),
        name: name.into(),
        group: "Big Pack".into(),
        info,
        text: String::new(),
        table: None,
        unmapped: Vec::new(),
    }
}

/// A batch of thousands of profiles (a zip may hold far more) is grouped by indexing its files, never by comparing
/// every pair: all different, all namesakes without a UUID, or namesakes around one UUID, it takes about as long per
/// file. Before, every pair was compared twice, and each file without a UUID scanned the batch for its namesakes'
/// UUIDs: 30 000 files were billions of comparisons (20 000 took over 12 s in a debug build, where this takes well under
/// a second). What is checked is how each batch groups; the time is printed, not asserted (a loaded runner's clock is
/// no measure of the work done).
#[test]
fn a_large_batch_of_profiles_groups_in_linear_time() {
    const N: usize = 30_000;
    let distinct: Vec<_> = (0..N).map(|i| batch_file(i, &format!("Profile {i}"), &format!("{i:032x}"))).collect();
    let namesakes: Vec<_> = (0..N).map(|i| batch_file(i, "Same Name", "")).collect();
    let around_one: Vec<_> = (0..N).map(|i| batch_file(i, "One Name", if i % 2 == 0 { "ab12" } else { "" })).collect();
    let mut s = Session::with_demo();
    let started = std::time::Instant::now();
    let all = crate::look_profiles::add(&mut s, distinct, true);
    assert_eq!((all.rows.len(), all.skipped.len()), (N, 0));
    let one = crate::look_profiles::add(&mut s, namesakes, true);
    assert_eq!((one.rows.len(), one.skipped.len()), (1, N - 1), "one profile, the last file kept");
    assert_eq!(one.rows[0]["name"], "Same Name");
    let one = crate::look_profiles::add(&mut s, around_one, true);
    assert_eq!((one.rows.len(), one.skipped.len()), (1, N - 1));
    let took = started.elapsed();
    eprintln!("{N} files, three batches: {took:?}");
}

/// The batches a large pack can make that leave files out with a reason: thousands of versions of one UUID whose names
/// are those of as many different profiles of the library without a UUID (none of them the one), and thousands of files
/// without a UUID that share a name and group with thousands of UUIDs. Each file has exactly one row, and each reason
/// names a short sample and the count, worked out once for its group. Before, each row listed every candidate (and the
/// group's targets were sorted and copied for every member): rows times candidates, gigabytes at 10 000 each.
#[test]
fn a_batch_left_out_for_many_candidates_says_so_in_bounded_rows() {
    const N: usize = 3_000;
    let bound = |rows: &[Value]| {
        let longest = rows.iter().filter_map(|r| r[1].as_str()).map(str::len).max().unwrap_or(0);
        assert!(longest < 600, "a reason stays short: {longest} bytes");
    };
    let mut s = Session::with_demo();
    s.lut_profiles.extend((0..N).map(|i| crate::cmd::lut_profiles::LutProfile {
        id: format!("lut:lib-{i}"),
        name: format!("Lib {i}"),
        group: "Big Pack".into(),
        file: String::new(),
        look: Some(batch_file(i, "", "").info),
        imported_as: None,
    }));
    let started = std::time::Instant::now();
    let versions: Vec<_> = (0..N).map(|i| batch_file(i, &format!("Lib {i}"), "5768")).collect();
    let r = crate::look_profiles::add(&mut s, versions, true);
    assert_eq!((r.rows.len(), r.skipped.len()), (0, N), "one row per file");
    bound(&r.skipped);
    let why = r.skipped[0][1].as_str().unwrap();
    assert!(why.contains(&format!("replace {N} different profiles")) && why.contains("Big Pack / Lib 0") && why.contains("more"), "{why}");
    let mut s = Session::with_demo();
    let namesakes: Vec<_> =
        (0..2 * N).map(|i| if i < N { batch_file(i, "Shared", &format!("{i:032x}")) } else { batch_file(i, "Shared", "") }).collect();
    let r = crate::look_profiles::add(&mut s, namesakes, true);
    assert_eq!((r.rows.len(), r.skipped.len()), (N, N), "one row per file");
    bound(&r.skipped);
    let why = r.skipped[0][1].as_str().unwrap();
    assert!(why.starts_with(&format!("not imported: {N} profiles with different UUIDs")) && why.contains("more"), "{why}");
    eprintln!("{N} files, two batches: {:?}", started.elapsed());
}

/// A profile browser tile (a variant job: settings that can't change, naming one profile) holds just that profile in
/// its snapshot, looked up, even with a profile made for another camera in the library. Before, each tile built the
/// photo's whole catalogue without the other camera's profiles: a pass over every profile per tile.
#[test]
fn a_variant_tile_snapshots_only_its_profile() {
    let src = temp_dir("varianttile");
    let mut s = Session::with_demo();
    let (_, x2) = photos_of(&s, "Synthetic S1");
    let files = [
        write(&src, "s1.xmp", &made_for("S1 Tile", "Tile Pack", "Synthetic S1")),
        write(&src, "a.xmp", &look_xmp("Tile A", Some("Tile Pack"), "7A7A", SETTINGS, None)),
        write(&src, "b.xmp", &look_xmp("Tile B", Some("Tile Pack"), "7B7B", SETTINGS, None)),
    ];
    s.execute("profile.import", &json!({"paths": files})).unwrap();
    let id_of = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone();
    let (s1_only, a) = (id_of(&s, "S1 Tile"), id_of(&s, "Tile A"));
    let mut settings = (*s.develop_of(x2).unwrap()).clone();
    settings.profile.id = a.clone();
    let job = s.variant_job(x2, &settings, 64).unwrap();
    assert_eq!(job.info.profiles.len(), 1, "just the tile's profile");
    assert!(job.info.profiles.get(&a).is_some());
    // the other camera's profile is not the photo's to render with
    settings.profile.id = s1_only;
    assert_eq!(s.variant_job(x2, &settings, 64).unwrap().info.profiles.len(), 0);
    let _ = std::fs::remove_dir_all(&src);
}

/// A folder scan reads its photos' sidecars in the library's imported profiles, so it is current only while they are
/// the same: after a profile is imported (or deleted), the scan kept for Synchronize Folder is not used, and the folder
/// is looked at again. Before, a scan made before the import was taken as current.
#[test]
fn a_folder_scan_is_stale_once_the_profiles_change() {
    let (mut s, _, src, lib) = library_with_s1_profile("scanfresh");
    let folder = src.join("trip");
    png_at(&folder.join("a.png"));
    let path = folder.to_string_lossy().to_string();
    s.execute("library.import", &json!({"paths": [&path]})).unwrap();
    s.execute("folder.scanChanges", &json!({"path": &path})).unwrap();
    assert!(s.take_folder_changes(&path).is_some(), "nothing changed: the scan is current");
    s.execute("folder.scanChanges", &json!({"path": &path})).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "later.xmp", &look_xmp("Later", Some("Later Pack"), "1A7E", SETTINGS, None))]}))
        .unwrap();
    assert!(s.take_folder_changes(&path).is_none(), "a profile came since the scan");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A library that isn't stored on disk (browser storage, memory) keeps no copy of a profile's file, so a reopened
/// library has the profile's settings but not its colour table: the profile says its table can't be read (and why),
/// never that it is supported while it renders without it. Before, the saved state "supported" stood after the reopen.
#[test]
fn a_library_without_disk_storage_never_claims_a_table_it_lost() {
    let src = temp_dir("memtable");
    let f = write(&src, "mb1.xmp", &mb1("memtable"));
    let (catalog, files) = (lightcraft_catalog::MemStore::new(), lightcraft_catalog::MemStore::new());
    let stores = || crate::library::LibraryStores {
        dir: "memory-tables".into(),
        catalog: Box::new(catalog.clone()),
        files: Box::new(files.clone()),
        on_disk: false,
    };
    let mut s = Session::new();
    s.open_library_in(stores(), false).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["colorTable"], "supported", "{r}");
    let id = the_profile(&s).id;
    assert!(s.media.imported_profiles.table(&id).is_some(), "this session renders with it");
    s.close_library().unwrap();
    let mut s = Session::new();
    s.open_library_in(stores(), false).unwrap();
    let p = the_profile(&s);
    assert!(s.media.imported_profiles.table(&p.id).is_none(), "the reopened library has no copy to read it from");
    assert_ne!(p.table_state(), Some(crate::cmd::lut_profiles::ColorTable::Supported), "not said to be supported");
    assert!(p.table_note().is_some_and(|n| n.contains("keeps no copy")), "{:?}", p.table_note());
    let _ = std::fs::remove_dir_all(&src);
}

/// Two different files that share a name and fail the same way (a pack's `Color/Warm.xmp` and `B&W/Warm.xmp`, both
/// damaged) are two `failed` rows: every file read has a row. Before, a row equal to one already listed was dropped
/// (meant for a zip both halves of the import read), so one damaged file went unreported.
#[test]
fn two_damaged_files_with_one_name_are_two_failed_rows() {
    let src = temp_dir("samestem");
    let pack = src.join("Same Stem");
    for sub in ["Color", "BW"] {
        std::fs::create_dir_all(pack.join(sub)).unwrap();
        write(&pack.join(sub), "Warm.xmp", "<x:xmpmeta><rdf:RDF");
    }
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "one row per damaged file: {r}");
    assert!(failed.iter().all(|f| f[0] == "Warm"), "{r}");
    // a zip that can't be read is still one row, whichever half reads it first
    let zip = src.join("broken.zip");
    std::fs::write(&zip, b"not a zip").unwrap();
    let r = s.execute("profile.import", &json!({"paths": [zip.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Two versions of one profile in a batch keep the last; when the last can't be imported (its copy can't be written,
/// here because the Profiles folder can't be made), nothing replaced the first: its row says it wasn't imported, not
/// that the other file stands in for it. Before, the first was reported "replaced by" a file that had failed.
#[test]
fn a_version_replaced_by_one_that_fails_is_not_reported_as_replaced() {
    let src = temp_dir("replacedfail");
    let lib = temp_dir("replacedfail-lib");
    let group = "Replaced Fail";
    let first = write(&src, "1-old.xmp", &look_xmp("Old", Some(group), "ACAC", SETTINGS, None));
    let last = write(&src, "2-new.xmp", &look_xmp("New", Some(group), "ACAC", SETTINGS, None));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    // a file stands where the Profiles folder goes
    let _ = std::fs::remove_dir_all(lib.join("Profiles"));
    std::fs::write(lib.join("Profiles"), b"in the way").unwrap();
    let r = s.execute("profile.import", &json!({"paths": [first, last]})).unwrap();
    assert!(r["imported"].as_array().unwrap().is_empty(), "{r}");
    let failed: Vec<&str> = r["failed"].as_array().unwrap().iter().filter_map(|f| f[0].as_str()).collect();
    assert_eq!(failed, ["2-new"], "{r}");
    let skipped = r["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{r}");
    assert_eq!(skipped[0][0], "1-old", "{r}");
    let reason = skipped[0][1].as_str().unwrap();
    assert!(reason.starts_with("not imported:") && reason.contains("2-new"), "{r}");
    // with the folder there, the first is replaced by the last, as before
    std::fs::remove_file(lib.join("Profiles")).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [first, last]})).unwrap();
    assert_eq!(r["skipped"], json!([["1-old", "replaced by 2-new"]]), "{r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A profile file that names no UUID, group or cluster (its group comes from where it is read).
fn bare_look(name: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Look" crs:SupportsAmount="True" {SETTINGS} crs:HasSettings="True">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">{name}</rdf:li></rdf:Alt></crs:Name>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

/// The app's Import Presets hands a folder to both commands: a profile file in it that names no UUID, group or
/// cluster gets the same group from both (the folder's, as `preset.import` names it), so the two halves make one
/// profile of it. Before, `profile.import` named the group after the file's own folder only (`XMP`: generic, so
/// "Imported") and `preset.import` after the path from the imported folder (`Bare Pack`): two profiles of one file.
#[test]
fn a_folders_profile_without_a_group_is_one_profile_through_both_commands() {
    let src = temp_dir("baregroup");
    let pack = src.join("Bare Pack");
    std::fs::create_dir_all(pack.join("XMP")).unwrap();
    write(&pack.join("XMP"), "bare-look.xmp", &bare_look("Bare Look"));
    let mut s = Session::with_demo();
    let dir = pack.to_string_lossy().to_string();
    let a = s.execute("profile.import", &json!({"paths": [dir]})).unwrap();
    let b = s.execute("preset.import", &json!({"paths": [dir]})).unwrap();
    assert_eq!(a["imported"][0]["group"], "Bare Pack", "{a}");
    assert_eq!(b["lookProfiles"][0]["id"], a["imported"][0]["id"], "{a} {b}");
    assert_eq!(b["lookProfiles"][0]["existing"], true, "{b}");
    assert_eq!(s.lut_profiles.iter().filter(|p| p.name == "Bare Look").count(), 1, "one profile: {:?}", s.lut_profiles);
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile inside a zip larger than the library can read back (its copy is read within `MAX_XMP_BYTES` when the
/// library opens) is that entry's failure in both import commands, and the zip's other profile is still imported.
/// Before, the zip's entry (unpacked within a larger limit) was imported and its copy written, and the library couldn't
/// reopen it.
#[test]
fn a_zips_profile_too_large_to_reopen_is_refused_on_its_own() {
    let src = temp_dir("hugezipped");
    let small = look_xmp("Small Zipped", Some("Huge Zip Pack"), "5A11", SETTINGS, None);
    let mut huge = look_xmp("Huge Zipped", Some("Huge Zip Pack"), "B166", SETTINGS, None);
    huge.push_str(&" ".repeat((64 << 20) + 16));
    let zip = src.join("huge-pack.zip");
    std::fs::write(&zip, crate::preset_import::tests::zip(&[("small.xmp", small.as_bytes()), ("huge.xmp", huge.as_bytes())], true)).unwrap();
    drop(huge);
    let zip = zip.to_string_lossy().to_string();
    for cmd in ["profile.import", "preset.import"] {
        let mut s = Session::with_demo();
        let r = s.execute(cmd, &json!({"paths": [zip]})).unwrap();
        let failed = r["failed"].to_string();
        assert!(failed.contains("huge") && failed.contains("too large"), "{cmd}: {r}");
        let names: Vec<&str> = s.lut_profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Small Zipped"], "{cmd}: {r}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A zip's profile whose file is within the limit but holds invalid UTF-8, so its text (each bad byte replaced by
/// U+FFFD, three bytes) and the copy written from it are over it, is that entry's failure in both import commands, and
/// the zip's other profile is still imported. Before, the file's own length was checked, its longer copy was written,
/// and the library couldn't reopen it.
#[test]
fn a_zips_profile_whose_text_outgrows_the_limit_is_refused_on_its_own() {
    const MAX: usize = 64 << 20;
    let src = temp_dir("lossyzipped");
    let small = look_xmp("Small Lossy", Some("Lossy Zip Pack"), "5A12", SETTINGS, None);
    // (the bad bytes sit in a comment; spaces bring the file to just under the limit)
    let mut huge = look_xmp("Lossy Zipped", Some("Lossy Zip Pack"), "B167", SETTINGS, None).into_bytes();
    huge.extend_from_slice(b"\n<!-- ");
    huge.resize(huge.len() + MAX / 3 + 64, 0xff);
    huge.extend_from_slice(b" -->\n");
    huge.resize(MAX - 16, b' ');
    assert!(huge.len() <= MAX && String::from_utf8_lossy(&huge).len() > MAX);
    let zip = src.join("lossy-pack.zip");
    std::fs::write(&zip, crate::preset_import::tests::zip(&[("small.xmp", small.as_bytes()), ("lossy.xmp", &huge)], true)).unwrap();
    drop(huge);
    let zip = zip.to_string_lossy().to_string();
    for cmd in ["profile.import", "preset.import"] {
        let mut s = Session::with_demo();
        let r = s.execute(cmd, &json!({"paths": [zip]})).unwrap();
        let failed = r["failed"].to_string();
        assert!(failed.contains("lossy") && failed.contains("too large"), "{cmd}: {r}");
        let names: Vec<&str> = s.lut_profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Small Lossy"], "{cmd}: {r}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile named after its file (no `crs:Name`) whose file name has a character XML can't hold (U+0001) is imported
/// without it, so the sidecar of a photo using it, which names it, stays XML. Before, the name kept the character and
/// the sidecar's `crs:Look` carried it: a packet no XML reader accepts. The character is in the name of the profile's
/// entry inside a zip (whose own name is an ordinary one): Windows refuses it in a file name on disk, and a zip entry
/// names the profile the same way a file does.
#[test]
fn a_profile_name_from_a_file_name_holds_only_xml_characters() {
    let src = temp_dir("xmlname");
    let unnamed = look_xmp("x", Some("Ctl\u{1}Pack"), "C0C0\u{1}", SETTINGS, None)
        .replace(r#"<crs:Name><rdf:Alt><rdf:li xml:lang="x-default">x</rdf:li></rdf:Alt></crs:Name>"#, "");
    let zip = crate::preset_import::tests::zip(&[("bad\u{1}name.xmp", unnamed.as_bytes())], true);
    let f = src.join("ctl-pack.zip");
    std::fs::write(&f, zip).unwrap();
    let f = f.to_string_lossy().to_string();
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let p = the_profile(&s);
    assert_eq!((p.name.as_str(), p.group.as_str()), ("badname", "CtlPack"), "{r}");
    assert_eq!(p.look.as_ref().unwrap().uuid, "c0c0");
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 80})).unwrap();
    let packet = s.sidecar_packet_of(s.catalog.photo(photo).unwrap());
    assert!(!packet.contains('\u{1}'), "the sidecar holds only XML characters");
    let d = lightcraft_meta::parse_xmp(&packet).unwrap();
    assert_eq!(crate::profile_refs::look_ref(&d.properties).unwrap()["name"], "badname");
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo added before the catalog kept the camera's maker (`make` is "") from a camera whose maker has several words
/// ("NIKON CORPORATION NIKON Z 8") is offered and takes a profile made for its model ("Nikon Z 8"), and a render job
/// for it keeps the profile: the maker is never guessed from the camera name. Taking its first word for the maker
/// left "corporation nikon z 8" for the model, and the profile was refused.
#[test]
fn a_photo_without_its_maker_recorded_takes_its_cameras_profile() {
    let src = temp_dir("unrecordedmaker");
    let mut s = Session::with_demo();
    let mut p = (**s.catalog.photos().next().unwrap()).clone();
    p.id = s.catalog.alloc_photo_id();
    p.meta.camera = "NIKON CORPORATION NIKON Z 8".into();
    p.meta.make = String::new();
    let photo = p.id;
    s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("profile.import", &json!({"paths": [write(&src, "z8.xmp", &made_for("Z8 Only", "Z8 Pack", "Nikon Z 8"))]})).unwrap();
    let id = the_profile(&s).id;
    assert!(s.profile_fits_photo(&id, photo));
    let ph = s.catalog.photo(photo).unwrap().clone();
    assert!(crate::presets::profile_fits(&s.lut_profiles, &id, crate::presets::photo_camera(&ph.meta)));
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    assert!(s.execute("profiles.menu", &json!({})).unwrap().to_string().contains(&id), "offered");
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().profile.id, id);
    let ph = s.catalog.photo(photo).unwrap().clone();
    assert_ne!(s.media.camera_profile_salt(&ph, &id), 0, "a render job keeps it");
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo that kept its own profile in one import step still has it kept after a later step (a sidecar) that changes
/// only the raw's own local tone mapping: the retention compares the profile and its Amount, as [`kept_own_profile`]
/// does. A later step that changes the profile or its Amount ends it. Before, any change to the profile group (the
/// local tone included) ended it, and the import reported no profile kept.
///
/// [`kept_own_profile`]: crate::presets::kept_own_profile
#[test]
fn a_local_tone_change_keeps_the_profile_kept() {
    use crate::presets::still_kept;
    let own = lightcraft_develop::Profile { id: "lc.neutral".into(), amount: 80.0, camera_local_tone: false };
    let tone = lightcraft_develop::Profile { camera_local_tone: true, ..own.clone() };
    assert!(still_kept(true, &own, &tone, false), "a local tone change alone keeps it");
    assert!(!still_kept(true, &own, &lightcraft_develop::Profile { id: "lc.vivid".into(), ..own.clone() }, false));
    assert!(!still_kept(true, &own, &lightcraft_develop::Profile { amount: 50.0, ..own.clone() }, false));
    assert!(!still_kept(false, &own, &tone, false), "nothing kept before: nothing kept after");
}

/// The photos that kept their own profile in a command are counted for it, given to the command that ran it (when it
/// succeeded), and dropped when the outermost command ends: the session holds none of them afterwards. Before, the
/// outermost command put them back, and every carry onto a photo of another camera stayed in the set for the session.
#[test]
fn kept_profile_photos_are_dropped_after_the_outermost_command() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    let r = s
        .execute_fn("outer", |s| {
            s.note_kept_own_profile(a);
            let inner = s.execute_fn("inner", |s| {
                s.note_kept_own_profile(b);
                Ok(json!({}))
            })?;
            assert_eq!(inner["keptOwnProfile"], 1, "{inner}");
            Ok(json!({}))
        })
        .unwrap();
    assert_eq!(r["keptOwnProfile"], 2, "the outer command counts the inner one's: {r}");
    assert!(s.take_kept_own_profile().is_empty(), "nothing is held after the outermost command");
    // a later command counts only its own
    let r = s
        .execute_fn("later", |s| {
            s.note_kept_own_profile(b);
            Ok(json!({}))
        })
        .unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    assert!(s.take_kept_own_profile().is_empty());
}

/// A carry is a no-op only when this carry kept the photo's own profile, not when an earlier step of the same command
/// did (issue #6075): the command-wide set of kept photos is for the report. Before, a repeat carry of a photo's own
/// settings, recorded as asked, became a no-op once any earlier step had kept that photo's profile.
#[test]
fn a_carry_is_a_noop_only_when_it_kept_the_profile_itself() {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute_fn("outer", |s| {
        // an earlier step of the command kept this photo's profile
        s.note_kept_own_profile(id);
        let own = (*s.develop_of(id).unwrap()).clone();
        let supplied = crate::Supplied::default();
        assert!(s.develop_op_carried(id, own.clone(), "Paste Settings", supplied, false).is_some(), "a carry that kept nothing is recorded");
        assert!(s.develop_op_carried(id, own, "Paste Settings", supplied, true).is_none(), "a carry that kept the profile is a no-op");
        Ok(json!({}))
    })
    .unwrap();
}

/// A profile without a UUID, group or cluster at the root of a zip with a generic name (`Film Pack/presets.zip`) goes to
/// the same group whichever way the zip is found: chosen itself (either import command) or in its folder (Import
/// Presets). A profile without a UUID is found again by its name and group, so it is one profile, not two. Before, the
/// folder gave it `Film Pack` and the zip chosen itself `Imported`.
#[test]
fn a_zip_profile_gets_one_group_however_the_zip_is_found() {
    let src = temp_dir("zipgroup");
    let pack = src.join("Film Pack");
    std::fs::create_dir_all(&pack).unwrap();
    let bare = look_xmp("Bare Look", None, "", SETTINGS, None).replace(r#"crs:Cluster="Test Pack Cluster" "#, "").replace(r#"crs:UUID="" "#, "");
    assert!(!bare.contains("Cluster") && !bare.contains("crs:UUID"), "{bare}");
    let zip = pack.join("presets.zip");
    std::fs::write(&zip, crate::preset_import::tests::zip(&[("bare.xmp", bare.as_bytes())], true)).unwrap();
    let (dir, zip) = (pack.to_string_lossy().to_string(), zip.to_string_lossy().to_string());
    let looks = |s: &Session| s.lut_profiles.iter().filter(|p| p.look.is_some()).map(|p| (p.name.clone(), p.group.clone())).collect::<Vec<_>>();
    // the folder and the zip in it, in one Import Presets
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [dir, zip]})).unwrap();
    assert_eq!(looks(&s).len(), 1, "one profile: {r}");
    // the zip with Import Profile, then its folder with Import Presets
    let mut t = Session::with_demo();
    t.execute("profile.import", &json!({"paths": [zip]})).unwrap();
    let r = t.execute("preset.import", &json!({"paths": [dir]})).unwrap();
    assert_eq!(looks(&t).len(), 1, "one profile: {r}");
    assert_eq!(looks(&s), looks(&t));
    let _ = std::fs::remove_dir_all(&src);
}

/// A preset's camera check goes by the profile the preset composes at its Amount: below half Amount that is the photo's
/// import profile, not the preset's. At 30 % a preset naming a profile made for another camera gives the photo its
/// import profile (which fits) and says nothing kept; a preset naming a profile that fits, whose import profile no
/// longer does, leaves the photo its own profile, in the preview as in the commit. At 100 % the preset's profile that
/// can't go on the photo is left out and the rest applies, as before. Before, the preset's own profile decided at
/// every Amount.
#[test]
fn a_presets_camera_check_uses_the_profile_its_amount_composes() {
    use crate::presets::apply_preset_to_photo;
    let mut current = lightcraft_develop::DevelopSettings::default();
    current.profile.id = "lc.neutral".into();
    let mut original = lightcraft_develop::DevelopSettings::default();
    original.profile.id = "lc.vivid".into();
    let preset = |id: &str| lightcraft_develop::Preset {
        id: "user.amount-check".into(),
        name: "Amount check".into(),
        group: "Test".into(),
        settings: json!({"profile": {"id": id, "amount": 80}, "light": {"exposure": 0.5}}),
        favorite: false,
        builtin: false,
    };
    let info = lightcraft_pipeline::SourceInfo::default();
    // the preset's profile is made for another camera; the import profile fits
    let fits = |id: &str| id != "lut:s1-only";
    let (d, kept) = apply_preset_to_photo(&preset("lut:s1-only"), &current, Some(&original), 0.3, &info, &fits);
    assert_eq!((d.profile.id.as_str(), kept), ("lc.vivid", false), "30 %: the import profile, which fits");
    let (d, kept) = apply_preset_to_photo(&preset("lut:s1-only"), &current, Some(&original), 1.0, &info, &fits);
    assert_eq!((d.profile.id.as_str(), kept), ("lc.neutral", true), "100 %: the photo keeps its own");
    assert_eq!(d.light.exposure, 0.5, "and takes the rest");
    // the import profile no longer fits; the preset's does
    let fits = |id: &str| id != "lc.vivid";
    let (d, kept) = apply_preset_to_photo(&preset("lc.color"), &current, Some(&original), 0.3, &info, &fits);
    assert_eq!((d.profile.id.as_str(), kept), ("lc.neutral", true), "30 %: the import profile can't go on it");
    let (d, kept) = apply_preset_to_photo(&preset("lc.color"), &current, Some(&original), 1.0, &info, &fits);
    assert_eq!((d.profile.id.as_str(), kept), ("lc.color", false));
}

/// A background folder read says `keptOwnProfile` with the command that commits it, and counts only the photos it
/// committed: not the pump that read the file (its reply says nothing committed yet), not a photo that changed before the
/// end and was dropped from the read.
#[test]
fn a_paced_folder_read_counts_kept_profiles_when_it_commits() {
    let (mut s, id, src, lib) = library_with_s1_profile("pacedkept");
    let folder = src.join("trip");
    let (a, b) = (png_at(&folder.join("a.png")), png_at(&folder.join("b.png")));
    s.execute("library.import", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    for file in [&a, &b] {
        let photo = s.catalog.photos().find(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path == file)).unwrap();
        let mut saved = (**photo).clone();
        let mut named = (*saved.develop).clone();
        named.profile.id = id.clone();
        saved.develop = std::sync::Arc::new(named);
        saved.rating = 3;
        std::fs::write(Path::new(file).with_extension("xmp"), s.sidecar_packet_of(&saved)).unwrap();
    }
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 1})).unwrap();
    let path = folder.to_string_lossy().into_owned();
    s.execute("folder.readMetadata", &json!({"path": path, "background": true})).unwrap();
    // the first photo is read by this pump's worker; nothing is committed, so it says nothing of kept profiles
    let r = s.execute("folder.metadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({"budgetMs": 0})).unwrap();
        if r["running"] == false {
            break r;
        }
    };
    assert_eq!(r["result"]["read"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["keptOwnProfile"], 2, "both committed photos kept their profile: {r}");
    // the same, with the photo read first edited before the end: only the other, committed one is counted
    let first = r["result"]["read"][0]["id"].as_u64().unwrap();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 1})).unwrap();
    s.execute("folder.readMetadata", &json!({"path": path, "background": true})).unwrap();
    // (a photo's files are read by a worker, so it takes a few pumps until the first is read)
    while s.execute("folder.metadataPump", &json!({"budgetMs": 0})).unwrap()["done"] == 0 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    s.execute("photo.rate", &json!({"ids": [first], "rating": 5})).unwrap();
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({"budgetMs": 0})).unwrap();
        if r["running"] == false {
            break r;
        }
    };
    assert_eq!(r["result"]["failed"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Synchronize Folder counts a kept profile from its sidecar step only when that step's commit goes through: a failed
/// commit that is put in `failed` while synchronize succeeds changed none of the photos, so it adds nothing to
/// `keptOwnProfile` (and leaves any earlier kept-profile notes intact).
#[test]
fn a_failed_sync_sidecar_commit_does_not_count_kept_profiles() {
    let (mut s, id, src, lib) = library_with_s1_profile("syncfailkept");
    let folder = src.join("trip");
    let file = png_at(&folder.join("a.png"));
    s.execute("library.import", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    let photo = (**s.catalog.photos().next().unwrap()).clone();
    let own = photo.develop.profile.clone();
    let mut named = (*photo.develop).clone();
    named.profile.id = id.clone();
    let mut saved = photo.clone();
    saved.develop = std::sync::Arc::new(named.clone());
    saved.rating = 3;
    let xmp = Path::new(&file).with_extension("xmp");
    std::fs::write(&xmp, s.sidecar_packet_of(&saved)).unwrap();
    let f = std::fs::File::options().write(true).open(&xmp).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();

    // First verify that when the sidecar commit succeeds, synchronize reports `keptOwnProfile: 1`.
    let r = s.execute("folder.synchronize", &json!({"path": folder.to_string_lossy(), "readMetadata": true})).unwrap();
    assert_eq!(r["read"], 1, "{r}");
    assert!(r["failed"].as_array().is_some_and(Vec::is_empty), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "a committed sync sidecar step reports keptOwnProfile: {r}");
    assert_eq!(s.catalog.photo(photo.id).unwrap().develop.profile, own);

    // Now force the sidecar step's commit to fail (an out-of-range rating fails `Op::SetRating` in `Catalog::apply`),
    // and verify synchronize succeeds with the failure recorded and does NOT count `keptOwnProfile`.
    let bad_sc = crate::sidecar::SidecarData {
        rating: Some(9),
        develop: Some(crate::sidecar::DevelopPatch::Full(Box::new(named.clone()))),
        ..Default::default()
    };
    let file = photo.library_file().unwrap().to_string();
    let r = s
        .execute_fn("folder.synchronize", |s| {
            let mut commit = crate::sync::SyncJob::start(s, crate::sync::FolderChanges::default(), crate::sync::SyncChoice::default())?.1;
            commit.apply(s, crate::sync::SyncStep::Sidecars(vec![(photo.id, file.clone(), None, Ok(bad_sc.clone()))]));
            let report = commit.finish(s);
            Ok(json!({
                "read": report.read,
                "failed": report.failed,
            }))
        })
        .unwrap();
    assert_eq!(r["read"], 0, "the failed commit read nothing: {r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "the commit error is listed in failed: {r}");
    assert!(r.get("keptOwnProfile").is_none(), "a failed sidecar commit must not count keptOwnProfile: {r}");
    assert_eq!(s.catalog.photo(photo.id).unwrap().rating, 3, "the photo was not changed");

    // An earlier kept-profile note from the same command stays intact when a later sidecar commit fails.
    let other = lightcraft_catalog::PhotoId(photo.id.0 + 1);
    let r = s
        .execute_fn("folder.synchronize", |s| {
            s.note_kept_own_profile(other);
            let mut commit = crate::sync::SyncJob::start(s, crate::sync::FolderChanges::default(), crate::sync::SyncChoice::default())?.1;
            commit.apply(s, crate::sync::SyncStep::Sidecars(vec![(photo.id, file.clone(), None, Ok(bad_sc))]));
            let report = commit.finish(s);
            Ok(json!({
                "read": report.read,
                "failed": report.failed,
            }))
        })
        .unwrap();
    assert_eq!(r["read"], 0, "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "only the earlier photo stays counted: {r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}
