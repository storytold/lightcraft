//! Profiles written as XMP files (`crs:PresetType="Look"`, issue #1001): both import commands make
//! them profiles (never presets), presets that name them resolve to them, their own settings apply
//! at the profile's amount, and the library keeps them. Their colour table isn't read yet: the
//! profile is kept, marked as missing it, and the import says so.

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

/// A profile file shaped like the third-party ones (synthetic: settings and a stand-in for the
/// encoded colour table, which is long printable text).
pub(crate) fn look_xmp(name: &str, group: Option<&str>, uuid: &str, settings: &str, table: bool) -> String {
    let table = if table {
        let blob: String =
            (0..6000u32).map(|i| char::from(b'#' + (i.wrapping_mul(7919) % 89) as u8)).filter(|c| !matches!(c, '<' | '>' | '&')).collect();
        format!(r#"crs:RGBTable="{TABLE_ID}" crs:Table_{TABLE_ID}="{blob}""#)
    } else {
        String::new()
    };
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

/// The profile of the issue: a pack's profile with settings and a colour table.
fn mb1() -> String {
    look_xmp("mb1 profile", Some("Test B&amp;W Profiles"), UUID, SETTINGS, true)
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

fn user_presets(s: &Session) -> Vec<String> {
    s.presets.iter().filter(|p| !p.builtin).map(|p| p.name.clone()).collect()
}

/// The note an import gives a profile whose colour table can't be used yet.
const NOTE: &str = "its colour table isn't supported yet";

#[test]
fn profile_import_reads_a_look_xmp_as_a_profile() {
    let src = temp_dir("pimport");
    let f = write(&src, "mb1.xmp", &mb1());
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let row = &r["imported"][0];
    assert_eq!((row["name"].as_str(), row["group"].as_str()), (Some("mb1 profile"), Some("Test B&W Profiles")), "{r}");
    assert_eq!(row["note"], NOTE, "{r}");
    assert!(!r.to_string().contains("Table_"), "no field names in the report: {r}");
    let p = the_profile(&s);
    let look = p.look.as_ref().unwrap();
    assert_eq!(look.uuid, UUID.to_ascii_lowercase());
    assert!(look.supports_amount);
    assert_eq!(look.color_table, crate::cmd::lut_profiles::ColorTable::NotSupported);
    assert_eq!(look.settings["light"]["contrast"], json!(30.0), "{}", look.settings);
    assert_eq!(look.settings["light"]["highlights"], json!(-6.0));
    assert!(user_presets(&s).is_empty(), "not a preset: {:?}", user_presets(&s));
    // it can be chosen although it has no colour table we can use
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": p.id, "amount": 100})).unwrap();
    // listed, marked as missing its colour table
    let list = s.execute("profiles.list", &json!({})).unwrap();
    let listed = list.as_array().unwrap().iter().find(|x| x["id"] == p.id.as_str()).cloned().unwrap();
    assert_eq!(listed["colorTable"], "notSupported", "{listed}");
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
    let f = write(&src, "mb1.xmp", &mb1());
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"], json!([]), "no preset: {r}");
    assert_eq!(r["failed"], json!([]), "{r}");
    assert_eq!(r["lookProfiles"][0]["name"], "mb1 profile", "{r}");
    assert_eq!(r["lookProfiles"][0]["note"], NOTE, "{r}");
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
    let profile = mb1();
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
            assert_eq!(row["unmapped"], json!(["Profile “mb1 profile” (its colour table isn't supported yet)"]), "{r}");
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
    let profile = write(&src, "mb1.xmp", &mb1());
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

/// The profile's own settings are part of its look: they apply on top of the photo's sliders, in
/// proportion to the Amount (0 % = none of them), and the sliders themselves don't move.
#[test]
fn a_look_profiles_settings_apply_at_its_amount() {
    let src = temp_dir("amount");
    let f = write(&src, "mb1.xmp", &mb1());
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
        let e = lightcraft_pipeline::profiles::effective(&d).into_owned();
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

/// The library keeps a profile read from XMP, with its settings and its missing colour table,
/// across a restart.
#[test]
fn look_profiles_survive_a_restart() {
    let src = temp_dir("restartsrc");
    let lib = temp_dir("restartlib");
    let f = write(&src, "mb1.xmp", &mb1());
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    let before = the_profile(&s);
    assert!(Path::new(&before.file).starts_with(&lib), "a copy in the library: {}", before.file);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // a new process: nothing registered until the library opens
    lightcraft_pipeline::profiles::unregister_look(&before.id);
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = before.id.clone();
    assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 0.0);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before);
    assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 30.0, "its settings apply again");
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
