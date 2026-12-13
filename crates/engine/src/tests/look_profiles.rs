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

/// The profile of the issue: a pack's profile with settings and a colour table.
fn mb1() -> String {
    look_xmp("mb1 profile", Some("Test B&amp;W Profiles"), UUID, SETTINGS, Some(&bw_table()))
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
    let f = write(&src, "mb1.xmp", &mb1());
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let row = &r["imported"][0];
    assert_eq!((row["name"].as_str(), row["group"].as_str()), (Some("mb1 profile"), Some("Test B&W Profiles")), "{r}");
    assert_eq!(row["colorTable"], "supported", "{r}");
    assert!(row.get("note").is_none(), "nothing to say: {r}");
    assert!(!r.to_string().contains("Table_"), "no field names in the report: {r}");
    let p = the_profile(&s);
    let look = p.look.as_ref().unwrap();
    assert_eq!(look.uuid, UUID.to_ascii_lowercase());
    assert!(look.supports_amount);
    assert_eq!(look.color_table, crate::cmd::lut_profiles::ColorTable::Supported);
    assert!(lightcraft_pipeline::color_table::get(&p.id).is_some(), "its table is registered");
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
    let f = write(&src, "mb1.xmp", &mb1());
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
    // a new process: nothing registered until the library opens
    lightcraft_pipeline::profiles::unregister_look(&before.id);
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = before.id.clone();
    assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 0.0);

    lightcraft_pipeline::color_table::unregister(&before.id);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before);
    assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 30.0, "its settings apply again");
    assert!(lightcraft_pipeline::color_table::get(&before.id).is_some(), "its colour table applies again");

    // the list as the first version with profile XMP files saved it
    let look = s.lut_profiles.iter_mut().find_map(|p| p.look.as_mut()).unwrap();
    look.color_table = crate::cmd::lut_profiles::ColorTable::NotSupported;
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    lightcraft_pipeline::color_table::unregister(&before.id);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(the_profile(&s), before, "read again: supported");
    assert!(lightcraft_pipeline::color_table::get(&before.id).is_some());
    // the copy gone: the profile stays, saying why its table can't be used
    std::fs::remove_file(&before.file).unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let p = the_profile(&s);
    assert_eq!(p.look.as_ref().map(|l| l.color_table), Some(crate::cmd::lut_profiles::ColorTable::NotSupported));
    assert!(p.table_note().unwrap_or_default().starts_with("its colour table can't be used: the library's copy"), "{:?}", p.table_note());
    assert!(lightcraft_pipeline::color_table::get(&before.id).is_none());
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
        assert!(lightcraft_pipeline::color_table::get(&p.id).is_none());
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = p.id.clone();
        assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 30.0, "its settings still apply");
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
        assert!(lightcraft_pipeline::color_table::get(&p.id).is_some());
        s.execute("profile.deleteImported", &json!({"id": p.id})).unwrap();
        assert!(lightcraft_pipeline::color_table::get(&p.id).is_none(), "deleting the profile forgets its table");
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
    assert!(spread(&mut s, 0.0) > 20, "a colourful photo");
    assert!(spread(&mut s, 100.0) <= 2, "grey through the table");
    assert!(spread(&mut s, 50.0) > 5, "half of it");
    // SupportsAmount="False": the table applies fully whatever the Amount
    let fixed =
        look_xmp("Grey", Some("Tables"), "B0B0", "", Some(&bw_table())).replace(r#"crs:SupportsAmount="True""#, r#"crs:SupportsAmount="False""#);
    let f = write(&src, "bw.xmp", &fixed);
    s.execute("profile.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(lightcraft_pipeline::color_table::get(&p.id).map(|t| t.amount), Some([1.0, 1.0]));
    assert!(spread(&mut s, 30.0) <= 2);
    let _ = std::fs::remove_dir_all(&src);
}
