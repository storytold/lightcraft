//! File ▸ Import Profiles & Presets…: `.cube` LUTs become profiles, everything else presets, and
//! one toast says what happened to both (issue #942).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn app() -> Headless {
    // Profile import needs no photos. Avoid unrelated demo renders while testing its notice.
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.settle(SETTLE), "the empty library settles before importing profiles");
    h
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-ui-preset-import-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn import(h: &mut Headless, paths: &[&std::path::Path]) -> serde_json::Value {
    let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
    // Import and its toast complete synchronously before the control reply. Settling
    // unrelated rendering afterwards advances simulated time and can expire the notice.
    h.request("engine.execute", json!({"command": "file.importPresets", "params": {"paths": paths}}), T)
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default()
}

/// A 2×2×2 identity LUT.
fn identity_cube() -> String {
    let mut s = String::from("TITLE \"Identity\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                s += &format!("{r} {g} {b}\n");
            }
        }
    }
    s
}

/// Importing only `.cube` files reports the profiles, not "No new presets".
#[test]
fn a_cube_only_import_reports_the_profiles() {
    let dir = temp_dir("ok");
    let cube = dir.join("Warm.cube");
    std::fs::write(&cube, identity_cube()).unwrap();
    let mut h = app();
    let r = import(&mut h, &[&cube]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("1 profile"), "{t}");
    assert!(!t.contains("preset"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `.cube` that can't be imported says which file and why.
#[test]
fn a_broken_cube_says_why() {
    let dir = temp_dir("bad");
    let bad = dir.join("Broken.cube");
    std::fs::write(&bad, "LUT_3D_SIZE 2\n0 0 0\n").unwrap();
    let mut h = app();
    let r = import(&mut h, &[&bad]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("Broken"), "{t}");
    assert!(!t.contains("No new presets"), "{t}");
    let reason = r["result"]["profiles"]["failed"][0][1].as_str().unwrap_or_default().to_string();
    assert!(!reason.is_empty() && t.contains(&reason), "{t} / {r}");
    // with a good one alongside, both outcomes are in the one toast
    let good = dir.join("Good.cube");
    std::fs::write(&good, identity_cube()).unwrap();
    import(&mut h, &[&good, &bad]);
    let t = toast(&h);
    assert!(t.contains("1 profile") && t.contains("Broken"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #6016: a damaged zip goes to both halves of the import; the toast names it once, not also as "not readable".
#[test]
fn a_damaged_zip_is_reported_once() {
    let dir = temp_dir("zip");
    let zip = dir.join("pack.zip");
    std::fs::write(&zip, b"this is not a zip").unwrap();
    let mut h = app();
    let r = import(&mut h, &[&zip]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("pack"), "{t}");
    assert!(!t.contains("not readable"), "counted a second time as an unreadable preset: {t}");
    assert_eq!(t.matches("pack").count(), 1, "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A damaged `pack.cube` and a damaged `pack.xmp` are two files: the zip rule does not hide the second one.
#[test]
fn a_failure_of_a_same_named_non_zip_preset_is_still_counted() {
    let dir = temp_dir("samename");
    // (neither file exists: both halves give the same open error for them)
    let (cube, xmp) = (dir.join("a").join("pack.cube"), dir.join("b").join("pack.xmp"));
    let mut h = app();
    import(&mut h, &[&cube, &xmp]);
    let t = toast(&h);
    assert!(t.contains("not readable"), "the preset file's failure is gone: {t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #5410: presets past the library's limit are reported as such, not as an unreadable file.
#[test]
fn curve_presets_over_the_limit_are_not_called_unreadable() {
    let dir = temp_dir("curve-limit");
    let file = dir.join("many.lccurve");
    let presets: Vec<_> = (0..1100).map(|i| json!({"name": format!("p{i}")})).collect();
    std::fs::write(&file, serde_json::to_vec(&presets).unwrap()).unwrap();
    let mut h = app();
    let r = h.request("engine.execute", json!({"command": "file.importCurvePresets", "params": {"paths": [file.to_string_lossy()]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("limit"), "{t}");
    assert!(!t.contains("not readable"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A profile written as XMP (`crs:PresetType="Look"`, issue #1001) is a profile, not a preset: the
/// toast says it was imported and, in one line, that its colour table (here not valid) can't be
/// used (no field names).
#[test]
fn a_look_xmp_is_reported_as_a_profile() {
    let dir = temp_dir("look");
    let xmp = dir.join("mb1.xmp");
    let table = "0F1E2D3C4B5A69788796A5B4C3D2E1F0";
    std::fs::write(
        &xmp,
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:PresetType="Look"
   crs:Cluster="Test Pack" crs:UUID="A1B2C3D4E5F60718293A4B5C6D7E8F90" crs:SupportsAmount="True" crs:Highlights2012="-6"
   crs:ConvertToGrayscale="False" crs:RGBTable="{table}" crs:Table_{table}="QmFzZTY0IGlzIG5vdCB0aGUgcmVhbCBlbmNvZGluZw" crs:HasSettings="True">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">mb1 profile</rdf:li></rdf:Alt></crs:Name>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
        ),
    )
    .unwrap();
    let mut h = app();
    let r = import(&mut h, &[&xmp]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("Imported 1 profile") && t.contains("its colour table can't be used"), "{t}");
    assert!(!t.contains("preset") && !t.contains("Table"), "{t}");
    assert!(h.app.session.presets.iter().all(|p| p.builtin), "no preset was made");
    // the same file again: the profile is there already (updated from it), not "no new presets",
    // and its colour table is still reported
    let r = import(&mut h, &[&xmp]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("1 profile already imported") && t.contains("its colour table can't be used"), "{t}");
    assert!(!t.contains("No new presets"), "{t}");
    // in a zip (handed to both halves of the import): reported once, as imported
    let zip = dir.join("pack.zip");
    let text = std::fs::read(&xmp).unwrap();
    std::fs::write(&zip, zip_of("Pack/other.xmp", &String::from_utf8(text).unwrap().replace("A1B2C3D4", "FFFFFFFF").replace("mb1 profile", "other")))
        .unwrap();
    let r = import(&mut h, &[&zip]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert_eq!(t.matches("profile").count(), 1, "one sentence for the profile: {t}");
    assert!(t.contains("Imported 1 profile"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A zip with one stored entry (the reader doesn't check the CRC: left 0).
fn zip_of(name: &str, text: &str) -> Vec<u8> {
    zip_with(&[(name, text, false)])
}

/// A zip of stored entries `(name, text, cut)`; a `cut` one's packed size runs far past the end of the file (an
/// interrupted download), so it can't be unpacked.
fn zip_with(entries: &[(&str, &str, bool)]) -> Vec<u8> {
    let head = |sig: &[u8], out: &mut Vec<u8>, central: bool, name: &str, len: usize, packed: u32| {
        out.extend_from_slice(sig);
        if central {
            out.extend_from_slice(&20u16.to_le_bytes());
        }
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]); // flags, method (stored)
        out.extend_from_slice(&[0; 8]); // time, date, crc
        out.extend_from_slice(&packed.to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
    };
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, text, cut) in entries {
        let data = text.as_bytes();
        let at = out.len() as u32;
        let packed = if cut { 1 << 30 } else { data.len() as u32 };
        head(b"PK\x03\x04", &mut out, false, name, data.len(), data.len() as u32);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        head(b"PK\x01\x02", &mut central, true, name, data.len(), packed);
        central.extend_from_slice(&[0; 10]);
        central.extend_from_slice(&at.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// #6073: a zip entry that can't be unpacked goes to both halves of the import, which name it alike (the zip's path
/// and its own); the toast names it once, not also as an unreadable preset, and the command's reply gives it once across
/// both halves' `failed` lists, whether the zip's other entries are read (profiles or presets) or it has none.
#[test]
fn a_zip_entry_that_cant_be_unpacked_is_reported_once() {
    let dir = temp_dir("zipentry");
    let mut h = app();
    let good = look_file("Entry Good", "EEEE0001");
    let mixed = [("Pack/good.xmp", good.as_str(), false), ("Pack/cut.xmp", good.as_str(), true)];
    let preset = good.replace(r#"crs:PresetType="Look""#, r#"crs:PresetType="Normal""#).replace("Entry Good", "Entry Preset");
    let presets = [("Pack/preset.xmp", preset.as_str(), false), ("Pack/cut.xmp", good.as_str(), true)];
    let only = [("Pack/cut.xmp", good.as_str(), true)];
    for (file, entries) in [("mixed.zip", &mixed[..]), ("presets.zip", &presets[..]), ("only.zip", &only[..])] {
        let zip = dir.join(file);
        std::fs::write(&zip, zip_with(entries)).unwrap();
        let r = import(&mut h, &[&zip]);
        assert_eq!(r["ok"], true, "{r}");
        let t = toast(&h);
        assert!(t.contains(file), "the zip is named: {t}");
        assert_eq!(t.matches("cut.xmp").count(), 1, "the entry is named once: {t}");
        assert!(!t.contains("not readable"), "counted a second time as an unreadable preset: {t}");
        let reply = &r["result"];
        assert_eq!(reply["imported"].as_array().map(Vec::len), Some(usize::from(file == "presets.zip")), "{reply}");
        let failed = [&reply["failed"], &reply["profiles"]["failed"]].map(|f| f.as_array().cloned().unwrap_or_default()).concat();
        assert_eq!(failed.len(), 1, "one failure in the whole reply: {reply}");
        assert!(failed[0][0].as_str().is_some_and(|name| name.contains(file) && name.ends_with("cut.xmp")), "{reply}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #6073: a zip that gives nothing, with an entry both halves of the import fail on and one only the preset half reads:
/// each failure is given once across both `failed` lists. Before, the preset half joined them into one reason for the
/// whole zip, which repeated the entry the profile half had said.
#[test]
fn a_zip_that_gives_nothing_says_each_failure_once() {
    let dir = temp_dir("zipnothing");
    let zip = dir.join("nothing.zip");
    let entries = [("Pack/cut.xmp", look_file("Entry Cut", "EEEE0002"), true), ("Pack/bad.lrtemplate", "not a template".to_string(), false)];
    std::fs::write(&zip, zip_with(&entries.each_ref().map(|(name, text, cut)| (*name, text.as_str(), *cut)))).unwrap();
    let mut h = app();
    let r = import(&mut h, &[&zip]);
    assert_eq!(r["ok"], true, "{r}");
    let reply = &r["result"];
    let failed = [&reply["failed"], &reply["profiles"]["failed"]].map(|f| f.as_array().cloned().unwrap_or_default()).concat();
    let mut names: Vec<&str> = failed.iter().filter_map(|f| f[0].as_str()?.rsplit('/').next()).collect();
    names.sort_unstable();
    assert_eq!(names, ["bad.lrtemplate", "cut.xmp"], "a row for each entry: {reply}");
    let text = serde_json::to_string(&failed).unwrap();
    assert!(text.matches("cut.xmp").count() == 1 && text.matches("bad.lrtemplate").count() == 1, "and no other mention: {text}");
    assert_eq!(toast(&h).matches("cut.xmp").count(), 1, "{}", toast(&h));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A zip with an entry that can't be unpacked and one that can but isn't readable XMP: both halves of the import fail on
/// both, and each is given once, in the reply and in the toast (wanikhawar on #6385).
#[test]
fn a_zips_cut_and_malformed_entries_are_two_failures() {
    let dir = temp_dir("zipmalformed");
    let zip = dir.join("mixed.zip");
    let cut = look_file("Entry Cut", "EEEE0003");
    std::fs::write(&zip, zip_with(&[("Pack/cut.xmp", cut.as_str(), true), ("Pack/malformed.xmp", "<x:xmpmeta><rdf:RDF", false)])).unwrap();
    let mut h = app();
    let r = import(&mut h, &[&zip]);
    assert_eq!(r["ok"], true, "{r}");
    let reply = &r["result"];
    let failed = [&reply["failed"], &reply["profiles"]["failed"]].map(|f| f.as_array().cloned().unwrap_or_default()).concat();
    let mut names: Vec<&str> = failed.iter().filter_map(|f| f[0].as_str()?.rsplit('/').next()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cut.xmp", "malformed.xmp"], "{reply}");
    let t = toast(&h);
    assert!(t.matches("cut.xmp").count() == 1 && t.matches("malformed.xmp").count() == 1, "{t}");
    assert!(!t.contains("not readable"), "counted a second time as unreadable presets: {t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two damaged zips of the same name, one chosen itself and one in a chosen folder, are two failures: only the first is
/// read by both halves of the import (wanikhawar on #6385).
#[test]
fn two_damaged_zips_of_one_name_are_two_failures() {
    let dir = temp_dir("zipsamename");
    let (a, b) = (dir.join("a"), dir.join("b"));
    for d in [&a, &b] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("pack.zip"), b"this is not a zip").unwrap();
    }
    let mut h = app();
    let r = import(&mut h, &[&a.join("pack.zip"), &b]);
    assert_eq!(r["ok"], true, "{r}");
    let reply = &r["result"];
    let failed = [&reply["failed"], &reply["profiles"]["failed"]].map(|f| f.as_array().map_or(0, Vec::len));
    assert_eq!(failed, [1, 1], "the folder's zip, then the chosen one: {reply}");
    let t = toast(&h);
    assert!(t.contains("1 file not readable") && t.matches("pack: ").count() == 1, "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A profile XMP file `name` in `group`, with `uuid` (none when empty).
fn look_file(name: &str, uuid: &str) -> String {
    let uuid = if uuid.is_empty() { String::new() } else { format!(r#"crs:UUID="{uuid}""#) };
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:PresetType="Look"
   crs:Cluster="Refused Pack" {uuid} crs:SupportsAmount="True" crs:Contrast2012="+10" crs:HasSettings="True">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">{name}</rdf:li></rdf:Alt></crs:Name>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

/// A profile file the import leaves out (`not imported`: without a UUID, it has the name and group of two profiles
/// with different UUIDs) is said as a file that wasn't imported, once, also when the folder goes to both halves of
/// the import. Before, the toast said only that the other two were imported, a full success.
#[test]
fn a_profile_file_left_out_is_said() {
    let dir = temp_dir("refused");
    let pack = dir.join("Refused Pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("a.xmp"), look_file("Twin", "AAAA0001")).unwrap();
    std::fs::write(pack.join("b.xmp"), look_file("Twin", "BBBB0002")).unwrap();
    std::fs::write(pack.join("plain.xmp"), look_file("Twin", "")).unwrap();
    let mut h = app();
    let r = import(&mut h, &[&pack]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("Imported 2 profiles"), "{t}");
    assert_eq!(t.matches("plain: not imported").count(), 1, "the file left out, once: {t}");
    assert!(t.contains("1 failed"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Import Presets with a pack's zip and a newer file of one of its profiles (the same UUID, now made for one camera):
/// the zip goes to both halves, the file to the preset half alone, whose batch keeps the newer version. The toast says
/// the profile once, with what the newer version says (its camera). Before, the preset half's row was dropped as
/// already announced by the profile half, and the camera restriction was never said.
#[test]
fn a_newer_file_of_a_zipped_profile_is_said_once_with_its_notes() {
    let dir = temp_dir("newerfile");
    let zip = dir.join("pack.zip");
    std::fs::write(&zip, zip_of("Pack/versioned.xmp", &look_file("Versioned", "CCCC0003"))).unwrap();
    let newer = dir.join("versioned.xmp");
    std::fs::write(
        &newer,
        look_file("Versioned", "CCCC0003").replace(r#"crs:HasSettings"#, r#"crs:CameraModelRestriction="Test Cam X1" crs:HasSettings"#),
    )
    .unwrap();
    let mut h = app();
    let r = import(&mut h, &[&zip, &newer]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("Imported 1 profile"), "{t}");
    assert!(t.contains("Test Cam X1"), "the newer version's camera is said: {t}");
    assert_eq!(t.matches("profile").count(), 1, "one sentence for the profile: {t}");
    let p = h.app.session.lut_profiles.iter().find(|p| p.name == "Versioned").unwrap();
    assert_eq!(p.camera_model(), Some("Test Cam X1"), "the newer version is the one kept");
    let _ = std::fs::remove_dir_all(&dir);
}
