//! File ▸ Import Profiles & Presets…: `.cube` LUTs become profiles, everything else presets, and
//! one toast says what happened to both (issue #942).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use lightcraft_catalog::{MemStore, Store};
use lightcraft_engine::library::LibraryStores;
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

/// #6072: a failed save of an import's mask effects is said with its reason, never counted as an unreadable file, and
/// the presets that were added are still counted.
#[test]
fn a_failed_mask_effect_save_is_said_with_its_reason() {
    let dir = temp_dir("effect-save");
    let lib = dir.join("lib");
    // a folder in place of prefs.json: the library opens with the defaults and never writes its preferences
    std::fs::create_dir_all(lib.join("prefs.json")).unwrap();
    let preset = dir.join("a.lcpreset");
    std::fs::write(&preset, r#"{"id": "user.a", "name": "Mine", "group": "User Presets", "settings": {"light": {"exposure": 1.0}}}"#).unwrap();
    let effect = dir.join("b.lrtemplate");
    let text = r#"s = { id = "00000000-0000-0000-0000-000000000001", internalName = "Soft Glow", title = "Soft Glow",
        type = "LocalizedAdjustmentPreset", value = { exposure2012 = 0.125, } }"#;
    std::fs::write(&effect, text).unwrap();
    let mut session = lightcraft_engine::Session::new();
    session.open_library(&lib, false).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    assert!(h.settle(SETTLE), "the empty library settles before importing presets");
    // the first failed save: after the frame, the toast still has the import's result next to the save warning
    let r = import(&mut h, &[&preset, &effect]);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let t = toast(&h);
    assert!(t.contains("Imported 1 preset") && t.contains("mask effects: ") && t.contains("prefs.json"), "{t}");
    assert!(t.contains("will retry") && !t.contains("not readable"), "{t}");
    assert!(h.app.ui.unsaved_seen, "the unsaved preferences are announced once");
    // the effects alone: the applied effect and the failure, nothing about presets
    h.app.ui.toast = None;
    let r = import(&mut h, &[&effect]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("mask effects: ") && !t.contains("Imported 1 preset") && !t.contains("No new presets"), "{t}");
    // a divider preset alone: it is said next to the failure
    let divider = dir.join("c.lrtemplate");
    let text = r#"s = { id = "0", internalName = "10 ----- DETAIL ----- 10", title = "10 ----- DETAIL ----- 10",
        type = "LocalizedAdjustmentPreset", value = { exposure2012 = 0, } }"#;
    std::fs::write(&divider, text).unwrap();
    h.app.ui.toast = None;
    let r = import(&mut h, &[&divider]);
    assert_eq!(r["ok"], true, "{r}");
    let t = toast(&h);
    assert!(t.contains("1 mask effect divider") && t.contains("mask effects: "), "{t}");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writes of prefs.json fail while `fail` counts down, writes of presets.json while `fail_presets` is set.
#[derive(Clone, Default)]
struct FailingPrefs {
    files: MemStore,
    fail: Arc<AtomicUsize>,
    fail_presets: Arc<AtomicBool>,
}

impl Store for FailingPrefs {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        let left = self.fail.load(Ordering::SeqCst);
        if name == "prefs.json" && left > 0 {
            self.fail.store(left - 1, Ordering::SeqCst);
            return Err(std::io::Error::other("disk full"));
        }
        if name == "presets.json" && self.fail_presets.load(Ordering::SeqCst) {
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
        "failing prefs".into()
    }
}

/// #6072: a save that recovers before the next frame takes the save's error off the import's summary, and doesn't
/// replace what was imported with "Library saved".
#[test]
fn a_recovered_save_keeps_the_import_summary_on_screen() {
    let dir = temp_dir("effect-recovered");
    let preset = dir.join("a.lcpreset");
    std::fs::write(&preset, r#"{"id": "user.a", "name": "Mine", "group": "User Presets", "settings": {"light": {"exposure": 1.0}}}"#).unwrap();
    let effect = dir.join("b.lrtemplate");
    let text = r#"s = { id = "00000000-0000-0000-0000-000000000001", internalName = "Soft Glow", title = "Soft Glow",
        type = "LocalizedAdjustmentPreset", value = { exposure2012 = 0.125, } }"#;
    std::fs::write(&effect, text).unwrap();
    let store = FailingPrefs::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "failing".into(), catalog: Box::new(MemStore::new()), files: Box::new(store.clone()), on_disk: false };
    session.open_library_in(stores, false).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    assert!(h.settle(SETTLE), "the empty library settles before importing presets");
    // the effects' save and the retry that ends the command both fail; the next command writes them
    store.fail.store(2, Ordering::SeqCst);
    let paths = [preset.to_string_lossy().to_string(), effect.to_string_lossy().to_string()];
    h.app.run("file.importPresets", json!({"paths": paths})).unwrap();
    assert!(h.app.ui.unsaved_seen, "the import's toast said the save failed");
    let (text, until, _) = h.app.ui.toast.clone().expect("a toast");
    assert!(text.contains("Imported 1 preset") && text.contains("mask effects: ") && text.contains("will retry"), "{text}");
    h.app.session.execute("library.info", &json!({})).unwrap();
    assert!(h.app.session.unsaved().is_none(), "the retry landed before a frame was drawn");
    h.step();
    let (after, still, _) = h.app.ui.toast.clone().expect("a toast");
    assert!(after.contains("Imported 1 preset") && !after.contains("mask effects: ") && !after.contains("will retry"), "{after}");
    assert_eq!(still, until, "{after}");
    assert!(!h.app.ui.unsaved_seen, "a later failure is announced again");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preset and an effect in `dir`, imported into a library over `store` whose next `fail` writes of prefs.json fail.
fn import_into_failing(dir: &std::path::Path, store: &FailingPrefs, fail: usize) -> Headless {
    let preset = dir.join("a.lcpreset");
    std::fs::write(&preset, r#"{"id": "user.a", "name": "Mine", "group": "User Presets", "settings": {"light": {"exposure": 1.0}}}"#).unwrap();
    let effect = dir.join("b.lrtemplate");
    let text = r#"s = { id = "00000000-0000-0000-0000-000000000001", internalName = "Soft Glow", title = "Soft Glow",
        type = "LocalizedAdjustmentPreset", value = { exposure2012 = 0.125, } }"#;
    std::fs::write(&effect, text).unwrap();
    let mut session = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "failing".into(), catalog: Box::new(MemStore::new()), files: Box::new(store.clone()), on_disk: false };
    session.open_library_in(stores, false).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    assert!(h.settle(SETTLE), "the empty library settles before importing presets");
    store.fail.store(fail, Ordering::SeqCst);
    let paths = [preset.to_string_lossy().to_string(), effect.to_string_lossy().to_string()];
    h.app.run("file.importPresets", json!({"paths": paths})).unwrap();
    assert_eq!(store.fail.load(Ordering::SeqCst), 0, "the import met every failed write");
    h
}

/// #6072: a save that the retry ending the command has already written is not reported as failed.
#[test]
fn a_save_that_recovers_before_the_summary_is_not_reported() {
    let dir = temp_dir("effect-recovered-early");
    let store = FailingPrefs::default();
    let mut h = import_into_failing(&dir, &store, 1);
    assert!(h.app.session.unsaved().is_none(), "the one failed write was retried");
    h.step();
    let t = toast(&h);
    assert!(t.contains("Imported 1 preset") && !t.contains("mask effects: ") && !t.contains("will retry"), "{t}");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #6072: once prefs.json is written its failure leaves the summary, also while another library file still fails.
#[test]
fn a_written_prefs_file_leaves_the_summary_while_another_save_fails() {
    let dir = temp_dir("effect-other-failing");
    let store = FailingPrefs::default();
    store.fail_presets.store(true, Ordering::SeqCst);
    let mut h = import_into_failing(&dir, &store, 2);
    let t = toast(&h);
    assert!(t.contains("mask effects: ") && t.contains("will retry"), "{t}");
    h.app.session.execute("library.info", &json!({})).unwrap();
    h.step();
    let t = toast(&h);
    assert!(t.contains("Imported 1 preset") && !t.contains("mask effects: ") && t.contains("will retry"), "{t}");
    store.fail_presets.store(false, Ordering::SeqCst);
    h.app.session.execute("library.info", &json!({})).unwrap();
    h.step();
    let t = toast(&h);
    assert!(t.contains("Imported 1 preset") && !t.contains("will retry"), "{t}");
    drop(h);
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
    let data = text.as_bytes();
    let head = |sig: &[u8], out: &mut Vec<u8>, central: bool| {
        out.extend_from_slice(sig);
        if central {
            out.extend_from_slice(&20u16.to_le_bytes());
        }
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]); // flags, method (stored)
        out.extend_from_slice(&[0; 8]); // time, date, crc
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
    };
    let mut out = Vec::new();
    head(b"PK\x03\x04", &mut out, false);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
    let mut central = Vec::new();
    head(b"PK\x01\x02", &mut central, true);
    central.extend_from_slice(&[0; 10]);
    central.extend_from_slice(&0u32.to_le_bytes());
    central.extend_from_slice(name.as_bytes());
    let cd = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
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
