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
    lightcraft_pipeline::imported::remove(&before.id);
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

/// A `.cube` LUT's text: every colour to `v` (grey), 2 points per axis.
fn cube(v: f64) -> String {
    let mut t = String::from("LUT_3D_SIZE 2\n");
    for _ in 0..8 {
        t += &format!("{v} {v} {v}\n");
    }
    t
}

/// The id the profile registries say profile `id` is: a `.cube` LUT, a look, or nothing.
fn kind(id: &str) -> (bool, bool) {
    (lightcraft_pipeline::lut::get(id).is_some(), lightcraft_pipeline::profiles::look(id).is_some())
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
    assert_eq!(kind(id), (false, true), "a look now, not the other library's cube");
    s.close_library().unwrap();
    s.open_library(&a, false).unwrap();
    assert_eq!(kind(id), (true, false), "library A: the cube, without B's look");
    s.close_library().unwrap();
    s.open_library(&b, false).unwrap();
    assert_eq!(kind(id), (false, true), "library B: the look, without A's cube");
    s.close_library().unwrap();
    s.open_library(&c, true).unwrap();
    assert_eq!(kind(id), (false, false), "a library without it: nothing under its id");
    assert_eq!(lightcraft_pipeline::imported::fingerprint(id), 0);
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
        (s.view_key(&ph, true), s.media.camera_profile_salt(&p.id))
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
    assert_eq!(lightcraft_pipeline::profiles::effective(&d).light.contrast, 55.0);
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
    let e = lightcraft_pipeline::profiles::effective(&d).into_owned();
    assert_eq!(e.vignette.amount, -30.0);
    assert_eq!(e.vignette.style, lightcraft_develop::VignetteStyle::PaintOverlay, "the look's vignette style");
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
    assert!(lightcraft_pipeline::color_table::get(id).is_some());
    s.close_library().unwrap();
    s.open_library(&b, true).unwrap();
    assert!(lightcraft_pipeline::color_table::get(id).is_none(), "library B doesn't have it");
    let r = s.execute("profile.import", &json!({"paths": [without]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id, "{r}");
    assert!(lightcraft_pipeline::color_table::get(id).is_none(), "its profile there has no table");
    s.close_library().unwrap();
    s.open_library(&a, false).unwrap();
    assert!(lightcraft_pipeline::color_table::get(id).is_some(), "library A: its table again");
    let in_a = lightcraft_pipeline::imported::fingerprint(id);
    s.close_library().unwrap();
    s.open_library(&b, false).unwrap();
    assert!(lightcraft_pipeline::color_table::get(id).is_none(), "library B: the saved look without a table clears A's");
    assert!(lightcraft_pipeline::profiles::look(id).is_some());
    assert_ne!(lightcraft_pipeline::imported::fingerprint(id), in_a, "the same id, other content: other cache keys");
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
    assert!(lightcraft_pipeline::color_table::get(&p.id).is_none(), "imported again without a table: none left");
    let _ = std::fs::remove_dir_all(&src);
}
