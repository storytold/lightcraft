//! Issue #2672: before File ▸ Import Lightroom Catalog… starts, a window asks whether the catalog
//! merges into the open library or goes into a new library (named after the catalog, next to the
//! open one), unless Settings (or the window's "Don't ask again") says to always merge.
//!
//! The catalogs here are fake (`.lrcat` files that aren't SQLite): what is checked is where the
//! import is started, which library is open when it starts, and that the read then fails cleanly.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{Dialog, LightroomImport};
use crate::{LightcraftApp, Services, UiState};

const T: Duration = Duration::from_secs(20);

/// A folder of its own per test: `Library` (a LightCraft library, demo photos in it unless
/// `empty`) and `Lightroom/Travel.lrcat` (a fake catalog) side by side.
struct Fixture {
    /// The test's own folder.
    root: PathBuf,
    /// `root/Library`.
    lib: PathBuf,
    /// `root/Lightroom/Travel.lrcat`.
    lrcat: PathBuf,
}

impl Fixture {
    /// Make the folders and the fake catalog (an earlier run's leftovers removed).
    fn new(tag: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("lc-ui-lrdest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lr = root.join("Lightroom");
        std::fs::create_dir_all(&lr).unwrap();
        let lrcat = lr.join("Travel.lrcat");
        std::fs::write(&lrcat, b"not really SQLite").unwrap();
        Fixture { lib: root.join("Library"), root, lrcat }
    }

    /// The desktop app on `Library`, with a folder dialog (for Choose…) and screenshots.
    fn app(&self, empty: bool) -> Headless {
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(&self.lib, !empty).unwrap();
        let png = |img: &lightcraft_raster::Rgba8| {
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap_or_default()
        };
        // (a folder dialog for the window's Choose…, and what a screenshot needs)
        let services = Services {
            pick_folder: Some(Box::new(|| None)),
            png: Some(Box::new(png)),
            write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
            ..Default::default()
        };
        let mut h = Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0);
        h.step();
        h
    }

    /// The catalog's path as text.
    fn lrcat(&self) -> String {
        self.lrcat.to_string_lossy().into_owned()
    }
}

impl Drop for Fixture {
    /// Remove the folders.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The widget `id` was drawn last frame.
fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Click the widget `id` through the control channel, then draw a frame.
fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

/// The open library's folder.
fn open_dir(h: &Headless) -> Option<PathBuf> {
    h.app.session.library.as_ref().map(|l| l.dir.clone())
}

/// The window's state: (new library chosen, name, location, don't ask).
fn destination(h: &Headless) -> Option<(bool, String, String, bool)> {
    match &h.app.ui.dialog {
        Some(Dialog::LightroomDestination { new_library, name, location, dont_ask, .. }) => {
            Some((*new_library, name.clone(), location.clone(), *dont_ask))
        }
        _ => None,
    }
}

/// Let the import of the fake catalog end (it fails to read) and return what it reported.
fn import_ends(h: &mut Headless, lrcat: &Path) -> Value {
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()), "the import never ended");
    let last = h.app.lightroom_last.clone().unwrap_or_default();
    assert_eq!(last["path"], json!(lrcat), "the import was of this catalog: {last}");
    last
}

/// A headless screenshot into `$LIGHTCRAFT_TEST_SHOTS`, when it is set.
fn shot(h: &mut Headless, name: &str) {
    if let Some(p) = std::env::var_os("LIGHTCRAFT_TEST_SHOTS") {
        let r = h.request("ui.screenshot", json!({"path": Path::new(&p).join(name).to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
}

/// The window appears before anything starts, with its choices; Merge imports into the open library.
#[test]
fn the_window_asks_and_merge_imports_into_the_open_library() {
    let f = Fixture::new("merge");
    let mut h = f.app(false);
    let photos = h.app.session.catalog.len();
    assert!(photos > 0);

    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r, json!({"asking": true, "path": f.lrcat(), "into": "new"}));
    h.step();
    h.step();
    // a library with photos: the window opens on a new library, named after the catalog, next to the open one
    assert_eq!(destination(&h), Some((true, "Travel".into(), f.root.to_string_lossy().into_owned(), false)));
    for id in [
        "radio:lightroomDestination-open",
        "radio:lightroomDestination-new",
        "field:lightroomLibraryName",
        "field:lightroomLibraryLocation",
        "button:lightroomLibraryChoose",
        "check:lightroomDontAsk",
        "button:dialogOk",
        "button:dialogCancel",
    ] {
        assert!(has(&h, id), "{id} is missing");
    }
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none(), "nothing starts before the answer");
    shot(&mut h, "lightroom-destination-2672.png");

    // Merge into the open library
    click(&mut h, "radio:lightroomDestination-open");
    assert_eq!(destination(&h).map(|d| d.0), Some(false));
    click(&mut h, "button:dialogOk");
    assert!(destination(&h).is_none());
    assert!(h.app.lightroom.is_some() || h.app.lightroom_last.is_some(), "the import started");
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(f.lib.clone()), "into the library open before");
    assert_eq!(h.app.session.catalog.len(), photos);
    assert!(!f.root.join("Travel").exists(), "no library was made");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::Ask, "it asks again next time");
}

/// Create a new library: it is made next to the open one, named after the catalog, and opened
/// before the import starts there.
#[test]
fn create_a_new_library_opens_it_before_the_import_starts() {
    let f = Fixture::new("new");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    assert_eq!(destination(&h).map(|d| d.0), Some(true));
    // ui.dialog.confirm answers what the window's button does
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let new = f.root.join("Travel");
    let result = &r["result"];
    assert_eq!(result["library"]["path"], json!(new.to_string_lossy()), "{r}");
    assert_eq!(result["library"]["name"], "Travel", "{r}");
    assert_eq!(result["path"], json!(f.lrcat()), "{r}");
    // the new library is the open one, and it was when the import started (the import's
    // snapshot is taken in the same call, after the switch)
    assert_eq!(open_dir(&h), Some(new.clone()));
    assert!(lightcraft_engine::library::is_library(&new));
    assert_eq!(h.app.ui.settings.library_path, new.to_string_lossy(), "opened at the next launch");
    assert!(h.app.ui.settings.recent_libraries.contains(&f.lib.to_string_lossy().into_owned()), "the old one is a recent library");
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(new));
}

/// Cancel: no import, no library made, the open library stays.
#[test]
fn cancel_does_nothing() {
    let f = Fixture::new("cancel");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    assert!(destination(&h).is_some());
    click(&mut h, "button:dialogCancel");
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(!f.root.join("Travel").exists());
}

/// A failed type lookup must not silently retry an unfiltered import and create an empty library.
#[test]
fn failed_file_type_inspection_leaves_the_library_and_destination_untouched() {
    let f = Fixture::new("types-failed");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    click(&mut h, "button:lightroomFileTypes");
    let report = import_ends(&mut h, &f.lrcat);
    assert!(report["error"].is_string());
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(destination(&h).is_some());
    assert!(h.app.lightroom.is_none());
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(!f.root.join("Travel").exists());
}

#[test]
fn a_deferred_type_check_error_returns_the_destination_and_filter_for_correction() {
    let f = Fixture::new("types-retry");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat(), "fileTypes": ["arw"]})).unwrap();
    h.step();
    h.step();
    let Some(Dialog::LightroomDestination { name, .. }) = &mut h.app.ui.dialog else { panic!("expected destination") };
    *name = "Edited name".into();
    let chosen = destination(&h).unwrap();
    assert!(chosen.0);
    click(&mut h, "button:dialogOk");
    let report = import_ends(&mut h, &f.lrcat);
    assert!(report["error"].is_string(), "{report}");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert_eq!(destination(&h), Some(chosen));
    let Some(Dialog::LightroomDestination { file_types, .. }) = &h.app.ui.dialog else { panic!("expected destination") };
    assert_eq!(json!(file_types)["selected"], json!(["arw"]));
    assert!(!f.root.join("Edited name").exists());
}

/// What `app.newLibrary` refuses doesn't wait for the type check: the window stays open with the
/// error, and a control client gets the error instead of a running count.
#[test]
fn a_filtered_import_refuses_a_bad_name_or_folder_before_the_type_check() {
    let f = Fixture::new("types-bad-destination");
    std::fs::create_dir_all(f.root.join("Taken")).unwrap();
    std::fs::write(f.root.join("Taken").join("notes.txt"), b"mine").unwrap();
    let mut h = f.app(false);
    for bad in ["Taken", "../x"] {
        h.app.run("file.importLightroom", json!({"path": f.lrcat(), "fileTypes": ["arw"]})).unwrap();
        h.step();
        h.step();
        let Some(Dialog::LightroomDestination { name, .. }) = &mut h.app.ui.dialog else { panic!("expected destination") };
        *name = bad.into();
        let chosen = destination(&h);
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], false, "{bad}: {r}");
        assert!(h.app.lightroom.is_none(), "{bad}: no count was started");
        assert_eq!(destination(&h), chosen, "{bad}: the window stays to be corrected");
        h.app.ui.dialog = None;
    }
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
}

/// A new library for a filtered import waits for the catalog's type counts, read on a worker: the
/// command returns at once, and a catalog that cannot be counted makes no library.
#[test]
fn a_filtered_import_into_a_new_library_checks_the_catalog_in_the_background_first() {
    let f = Fixture::new("types-new-check");
    let mut h = f.app(false);
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat(), "into": "new", "name": "Travel", "fileTypes": ["arw"]})).unwrap();
    assert_eq!(r["checking"], "fileTypes", "{r}");
    assert!(r.get("library").is_none(), "no library is made before the check ends: {r}");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    let report = import_ends(&mut h, &f.lrcat);
    assert!(report["error"].is_string(), "{report}");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(!f.root.join("Travel").exists());
    assert!(destination(&h).is_none(), "a direct import had no dialog to restore");
}

#[test]
fn a_connected_catalog_command_keeps_its_filter_when_the_destination_window_opens() {
    let f = Fixture::new("types-connected");
    let mut h = f.app(true);
    let method = "engine.executeWithFileTypes";
    let request = json!({"command":"file.importLightroom","params":{"path":f.lrcat(),"fileTypes":[".ARW"]}});
    let reply = h.request(method, request, T);
    assert_eq!(reply["result"]["asking"], true, "{reply}");
    let Some(Dialog::LightroomDestination { file_types, .. }) = &h.app.ui.dialog else { panic!("expected destination") };
    assert_eq!(json!(file_types)["selected"], json!(["arw"]));
    assert!(h.app.lightroom.is_none(), "nothing is imported before confirmation");
}

#[test]
fn an_optional_type_count_preserves_the_previous_import_result_and_can_be_dismissed() {
    let f = Fixture::new("types-after-import");
    let mut h = f.app(true);
    h.view.ctx.enable_accesskit();
    let previous = json!({"path":"Earlier.lrcat", "imported": 4});
    h.app.lightroom_last = Some(previous.clone());
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    click(&mut h, "button:lightroomFileTypes");
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()));
    h.step();
    assert_eq!(h.app.run("library.importLightroom", json!({"status":true})).unwrap(), previous);
    let keep = crate::control::widget_hit(&h.app, "button:lightroomKeepTypes").expect("the failed count can be dismissed").id;
    h.view.ctx.memory_mut(|m| m.request_focus(keep));
    h.step();
    assert_eq!(h.view.accesskit.as_ref().unwrap().focus, keep.accesskit_id());
    assert_eq!(h.request("ui.key", json!({"key": "Space"}), T)["ok"], true);
    assert!(!has(&h, "button:lightroomKeepTypes"));
    assert!(destination(&h).is_some());
    click(&mut h, "button:dialogOk");
    let report = import_ends(&mut h, &f.lrcat);
    assert!(report["error"].is_string(), "the destination starts the import of our fake catalog");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
}

#[test]
fn keyboard_check_keeps_the_destination_and_announces_blocking_details() {
    use egui::accesskit::{Live, Role};

    let f = Fixture::new("migration-check");
    let mut h = f.app(false);
    h.view.ctx.enable_accesskit();
    let revision = h.app.session.catalog.revision;
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    let check = crate::control::widget_hit(&h.app, "button:lightroomCheck").unwrap().id;
    h.view.ctx.memory_mut(|mem| mem.request_focus(check));
    h.step();
    assert_eq!(h.view.accesskit.as_ref().unwrap().focus, check.accesskit_id());
    assert_eq!(h.request("ui.key", json!({"key": "Space"}), T)["ok"], true);
    let report = import_ends(&mut h, &f.lrcat);
    assert!(report["migrationPreview"]["blockingErrors"][0].as_str().unwrap().contains(&f.lrcat()));
    h.step();
    let tree = h.view.accesskit.as_ref().unwrap();
    assert_eq!(tree.focus, check.accesskit_id());
    assert!(
        tree.nodes.iter().any(|(_, node)| node.live() == Some(Live::Polite) && node.value().is_some_and(|value| value.contains("Blocking errors:")))
    );
    assert!(
        tree.nodes.iter().any(|(_, node)| node.role() == Role::MultilineTextInput && node.label() == Some("Check details") && node.is_read_only())
    );
    let response = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(response["ok"], false, "{response}");
    assert_eq!(destination(&h).map(|draft| draft.0), Some(true));
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert_eq!(h.app.session.catalog.revision, revision);
    assert!(!f.root.join("Travel").exists());
    click(&mut h, "radio:lightroomDestination-open");
    assert!(!has(&h, "field:lightroomCheckDetails"), "the report describes the previous destination");
}

#[test]
fn connected_migration_inspection_reaches_the_engine() {
    let f = Fixture::new("migration-control");
    let mut h = f.app(true);
    let request = json!({"command":"library.inspectLightroom", "params":{"path":f.lrcat(),"fileTypes":["arw"],"migrationPreview":true,"wait":true}});
    let reply = h.request("engine.executeWithMigrationPreview", request, T);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["migrationPreview"]["additions"], 0);
    assert!(reply["result"]["migrationPreview"]["blockingErrors"][0].is_string());
    let first = reply["result"]["checkId"].as_u64().unwrap();
    let mut another = f.root.join("other");
    another.set_extension("lrcat");
    std::fs::write(&another, b"not a catalog").unwrap();
    let request = json!({"command":"library.inspectLightroom", "params":{"path":another,"migrationPreview":true,"wait":true}});
    let second = h.request("engine.executeWithMigrationPreview", request, T);
    assert_ne!(second["result"]["checkId"], first);
    let status = json!({"command":"library.inspectLightroom", "params":{"status":true,"checkId":first,"cancel":true,"wait":true}});
    let polled = h.request("engine.executeWithMigrationPreview", status, T);
    assert_eq!(polled["result"], reply["result"], "{polled}");
    assert!(h.app.ui.dialog.is_none());
}

/// An empty library has nothing to merge with: the window opens on Merge.
#[test]
fn an_empty_library_opens_the_window_on_merge() {
    let f = Fixture::new("empty");
    let mut h = f.app(true);
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["into"], "open", "{r}");
    h.step();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::LightroomDestination { new_library: false, photos: 0, .. })), "{:?}", h.app.ui.dialog);
    // (the window in French, which translates it: the language is this test thread's own)
    if std::env::var_os("LIGHTCRAFT_TEST_SHOTS").is_some() {
        h.app.run("app.language.french", json!({})).unwrap();
        h.step();
        h.step();
        shot(&mut h, "lightroom-destination-empty-fr-2672.png");
        h.app.run("app.language.english", json!({})).unwrap();
    }
}

/// "Always merge into the open library" imports without the window.
#[test]
fn always_merge_skips_the_window() {
    let f = Fixture::new("always");
    let mut h = f.app(false);
    h.app.ui.settings.lightroom_import = LightroomImport::AlwaysMerge;
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    h.step();
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
}

/// "Don't ask again" (with Merge only) sets "Always merge", which is saved in `ui.json`.
#[test]
fn dont_ask_again_merges_from_then_on_and_is_saved() {
    let f = Fixture::new("dontask");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    // greyed out while a new library is chosen: it only speaks of merging
    click(&mut h, "check:lightroomDontAsk");
    assert_eq!(destination(&h).map(|d| d.3), Some(false));
    click(&mut h, "radio:lightroomDestination-open");
    click(&mut h, "check:lightroomDontAsk");
    assert_eq!(destination(&h).map(|d| d.3), Some(true));
    click(&mut h, "button:dialogOk");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::AlwaysMerge);
    import_ends(&mut h, &f.lrcat);
    // saved with the UI state (ui.json) and read back
    let saved = serde_json::to_string(&h.app.ui).unwrap();
    assert!(saved.contains(r#""lightroomImport":"alwaysMerge""#), "{saved}");
    let back: UiState = serde_json::from_str(&saved).unwrap();
    assert_eq!(back.settings.lightroom_import, LightroomImport::AlwaysMerge);
    // the next import doesn't ask
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
}

/// Settings written before the setting existed, or hand-edited, ask (the default).
#[test]
fn old_and_odd_settings_files_ask() {
    let old: UiState = serde_json::from_str(r#"{"settings": {"startupView": "detail"}}"#).unwrap();
    assert_eq!(old.settings.lightroom_import, LightroomImport::Ask);
    let odd: UiState = serde_json::from_str(r#"{"settings": {"lightroomImport": "sometimes", "startupView": "detail"}}"#).unwrap();
    assert_eq!(odd.settings.lightroom_import, LightroomImport::Ask);
    assert_eq!(odd.settings.startup_view, crate::state::StartupView::Detail, "the rest of the file still loads");
}

/// Settings ▸ General ▸ When importing a Lightroom catalog is a dropdown that switches between the two.
#[test]
fn settings_general_switches_the_question_off_and_on() {
    let f = Fixture::new("settings");
    let mut h = f.app(false);
    h.app.run("app.settings", json!({})).unwrap();
    h.step();
    h.step();
    click(&mut h, "dropdown:settingsLightroomImport");
    click(&mut h, "settingsLightroomImport:alwaysMerge");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::AlwaysMerge);
    shot(&mut h, "settings-lightroom-import-2672.png");
    click(&mut h, "dropdown:settingsLightroomImport");
    click(&mut h, "settingsLightroomImport:ask");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::Ask);
}

/// A new library's folder must be new or empty (File ▸ New Library…'s rule): the window says so
/// and stays open to pick another name; nothing is imported and the library stays.
#[test]
fn a_folder_that_isnt_empty_is_refused_and_the_window_stays() {
    let f = Fixture::new("notempty");
    std::fs::create_dir_all(f.root.join("Travel")).unwrap();
    std::fs::write(f.root.join("Travel").join("notes.txt"), b"mine").unwrap();
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    // the free name is offered…
    assert_eq!(destination(&h).map(|d| d.1), Some("Travel 2".to_string()));
    // …but the user types the taken one
    if let Some(Dialog::LightroomDestination { name, .. }) = h.app.ui.dialog.as_mut() {
        *name = "Travel".into();
    }
    click(&mut h, "button:dialogOk");
    assert!(destination(&h).is_some(), "the window stays to be corrected");
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("isn't empty"), "{toast}");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    // the same through the control channel
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(destination(&h).is_some());
}

/// `into` acts without asking (agents, scripts); bad params are refused before anything happens.
#[test]
fn into_acts_without_the_window() {
    let f = Fixture::new("into");
    let mut h = f.app(false);
    for bad in [json!({"path": f.lrcat(), "into": "elsewhere"}), json!({"path": f.lrcat(), "into": "new", "location": "relative/dir"})] {
        let err = h.app.run("file.importLightroom", bad.clone()).unwrap_err();
        assert!(err.contains("file.importLightroom"), "{bad}: {err}");
    }
    // a catalog that isn't there doesn't leave an empty library behind
    let missing = f.root.join("Gone.lrcat");
    let err = h.app.run("file.importLightroom", json!({"path": missing.to_string_lossy(), "into": "new"})).unwrap_err();
    assert!(err.contains("no Lightroom catalog"), "{err}");
    assert!(!f.root.join("Gone").exists());
    assert!(destination(&h).is_none() && h.app.lightroom_last.is_none());

    let elsewhere = f.root.join("Libraries");
    let r = h
        .app
        .run("file.importLightroom", json!({"path": f.lrcat(), "into": "new", "name": "Trips", "location": elsewhere.to_string_lossy()}))
        .unwrap();
    assert_eq!(r["library"]["name"], "Trips", "{r}");
    assert_eq!(open_dir(&h), Some(elsewhere.join("Trips")));
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);

    // a new library while another import runs: refused before anything is made
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat(), "into": "open"})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    let err = h.app.run("file.importLightroom", json!({"path": f.lrcat(), "into": "new", "name": "Again"})).unwrap_err();
    assert!(err.contains("already running"), "{err}");
    assert!(!elsewhere.join("Again").exists());
    // and the window isn't shown for an answer that couldn't be carried out
    assert!(h.app.run("file.importLightroom", json!({"path": f.lrcat()})).is_err());
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(elsewhere.join("Trips")));
}

/// A session in memory (no library on disk) has nothing to put a new library next to: it merges
/// without asking, as before.
#[test]
fn a_library_in_memory_merges_without_asking() {
    let f = Fixture::new("memory");
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default()), [1200.0, 800.0], 1.0);
    h.step();
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
}

/// Another library opened while the window was up (an agent, the control channel): the window
/// doesn't merge into it.
#[test]
fn merge_is_refused_when_another_library_was_opened_meanwhile() {
    let f = Fixture::new("stale");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    click(&mut h, "radio:lightroomDestination-open");
    let other = f.root.join("Other");
    let dialog = h.app.ui.dialog.take();
    h.app.run("app.openLibrary", json!({"path": other.to_string_lossy()})).unwrap();
    let stale = dialog.clone();
    h.app.ui.dialog = dialog;
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the window closes: the library it named is gone");
    // confirm's own error, not the last toast: another notice (the library switch's, on macOS)
    // can replace the toast before it is read
    let stale = stale.unwrap();
    let err = crate::lightroom_destination::confirm(&mut h.app, &stale).unwrap_err();
    assert!(err.contains("nothing was imported"), "{err}");
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(other));
}

/// The same for *Create a new library* (CodeRabbit on #2685): a window left over from before a
/// library switch makes no library and imports nothing.
#[test]
fn a_new_library_is_refused_when_another_library_was_opened_meanwhile() {
    let f = Fixture::new("stale-new");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    click(&mut h, "radio:lightroomDestination-new");
    let other = f.root.join("Other");
    let dialog = h.app.ui.dialog.take();
    let target = match &dialog {
        Some(crate::state::Dialog::LightroomDestination { name, location, .. }) => std::path::Path::new(location).join(name),
        _ => panic!("the destination window is up"),
    };
    h.app.run("app.openLibrary", json!({"path": other.to_string_lossy()})).unwrap();
    let stale = dialog.clone();
    h.app.ui.dialog = dialog;
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the window closes: the library it named is gone");
    // confirm's own error, not the last toast: another notice (the library switch's, on macOS)
    // can replace the toast before it is read
    let stale = stale.unwrap();
    let err = crate::lightroom_destination::confirm(&mut h.app, &stale).unwrap_err();
    assert!(err.contains("nothing was imported"), "{err}");
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(other));
    assert!(!target.exists(), "no library was made at {}", target.display());
}

/// Issue #3655: where the host has no file or folder dialog (the browser build), the commands that
/// ask for one without a path say so instead of doing nothing; one that was cancelled stays quiet.
#[test]
fn no_catalog_dialog_is_an_error_not_silence() {
    let services = Services { png: None, ..Default::default() };
    assert!(services.picker.is_none() && services.pick_lightroom_catalog.is_none());
    assert!(services.pick_folder.is_none() && services.pick_tracklog.is_none());
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let first = app.session.visible_cloned()[0];
    app.session.selection = lightcraft_engine::Selection::single(first);
    for (command, says) in [
        ("file.importLightroom", "no file dialog"),
        ("file.addFolder", "no folder dialog"),
        ("file.findMissing", "no folder dialog"),
        ("photo.tagFromTracklog", "no file dialog"),
    ] {
        let err = app.run(command, json!({})).unwrap_err();
        assert!(err.contains(says), "{command}: {err}");
    }
    assert!(app.lightroom.is_none() && destination_of(&app).is_none());
    // the menu item is off there, as Import from Folder is without a folder dialog
    assert!(!crate::menus::ui_enabled(&app, "file.importLightroom"));
    // a dialog that was there but came back empty (cancelled)
    app.services.pick_lightroom_catalog = Some(Box::new(|| None));
    assert!(crate::menus::ui_enabled(&app, "file.importLightroom"));
    // a host with only the background picker asks through it, so the item is on there too
    app.services.pick_lightroom_catalog = None;
    let (answer, rx) = std::sync::mpsc::channel();
    let rx = std::sync::Mutex::new(Some(rx));
    app.services.picker = Some(Box::new(move |_| rx.lock().unwrap().take().ok_or_else(|| "asked twice".to_string())));
    assert!(crate::menus::ui_enabled(&app, "file.importLightroom"));
    // and running it there asks through that picker: no error, the answer comes later
    assert_eq!(app.run("file.importLightroom", json!({})).unwrap(), Value::Null);
    assert!(app.pending_picks.iter().any(|p| p.command == "file.importLightroom"), "the pick waits for the dialog");
    drop(answer);
    app.pending_picks.clear();
    // a host with only the background picker, which fails to start: its reason, not "no dialog" (review of #3656)
    app.services.picker = Some(Box::new(|_| Err("the portal is not running".to_string())));
    for command in ["file.importLightroom", "file.addFolder", "photo.tagFromTracklog"] {
        let err = app.run(command, json!({})).unwrap_err();
        assert!(err.contains("the portal is not running") && !err.contains("on this platform"), "{command}: {err}");
    }
    // the background picker fails to start, the host's own dialog opens and is cancelled: quiet, as any
    // cancel (second review of #3656)
    app.services.pick_lightroom_catalog = Some(Box::new(|| None));
    app.services.pick_folder = Some(Box::new(|| None));
    app.services.pick_tracklog = Some(Box::new(Vec::new));
    for command in ["file.importLightroom", "file.addFolder", "file.findMissing", "photo.tagFromTracklog"] {
        assert_eq!(app.run(command, json!({})), Ok(Value::Null), "{command}");
    }
    assert!(app.pending_picks.is_empty() && app.lightroom.is_none() && destination_of(&app).is_none());
    app.services.pick_lightroom_catalog = None;
    app.services.pick_folder = None;
    app.services.pick_tracklog = None;
    app.services.picker = None;
    app.services.pick_lightroom_catalog = Some(Box::new(|| None));
    assert_eq!(app.run("file.importLightroom", json!({})).unwrap(), Value::Null);
    app.services.pick_folder = Some(Box::new(|| None));
    assert_eq!(app.run("file.addFolder", json!({})).unwrap(), Value::Null);
}

fn destination_of(app: &LightcraftApp) -> Option<()> {
    matches!(app.ui.dialog, Some(Dialog::LightroomDestination { .. })).then_some(())
}

/// Several catalogs chosen: they are imported one after another into the library the first went into; one that
/// fails stops the batch, so the rest isn't imported after a result nobody saw.
#[test]
fn several_catalogs_import_one_after_another_and_a_failure_stops_the_rest() {
    let f = Fixture::new("several");
    let second = f.root.join("Lightroom/Second.lrcat");
    std::fs::write(&second, b"not really SQLite").unwrap();
    let second = second.to_string_lossy().into_owned();
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"paths": [f.lrcat(), second], "into": "open"})).unwrap();
    assert_eq!(queued(&h), Some((f.lrcat(), vec![second.clone()])), "the second waits for the first");
    let last = import_ends(&mut h, &f.lrcat);
    assert!(last.get("error").is_some(), "the fake catalog fails to read: {last}");
    assert_eq!(queued(&h), None, "the failed import stopped the batch");
    assert!(h.app.lightroom.is_none(), "the second catalog was not started");
}

/// The batch waiting for an import: the catalog it follows and the ones still to import.
fn queued(h: &Headless) -> Option<(String, Vec<String>)> {
    h.app.lightroom_queue.as_ref().map(|b| (b.after.clone(), b.rest.clone()))
}

/// A second fake catalog next to the fixture's, as text.
fn second_catalog(f: &Fixture, name: &str) -> String {
    let path = f.root.join("Lightroom").join(name);
    std::fs::write(&path, b"not really SQLite").unwrap();
    path.to_string_lossy().into_owned()
}

/// The desktop's file dialog answers in the background with several catalogs: the command takes them all, without
/// asking again.
#[test]
fn several_catalogs_chosen_in_the_background_dialog_are_imported_without_asking_again() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new("picked");
    let second = second_catalog(&f, "Second.lrcat");
    let mut h = f.app(false);
    let asked = Arc::new(AtomicUsize::new(0));
    let (a, answer) = (asked.clone(), vec![f.lrcat(), second]);
    h.app.services.picker = Some(Box::new(move |_| {
        a.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(Ok(answer.clone()));
        Ok(rx)
    }));
    assert_eq!(h.app.run("file.importLightroom", json!({"into": "open"})).unwrap(), Value::Null, "the dialog is up");
    assert!(h.step_until(T, |h| h.app.lightroom.is_some() || h.app.lightroom_last.is_some()), "the answer started no import");
    let last = import_ends(&mut h, &f.lrcat);
    assert_eq!(asked.load(Ordering::Relaxed), 1, "the dialog was not opened again");
    assert!(last.get("error").is_some(), "the first fake catalog fails to read: {last}");
    assert!(queued(&h).is_none() && h.app.lightroom.is_none(), "and that stopped the batch");
}

/// A batch asked for while another one imports is refused, and the running batch keeps the catalogs it queued.
#[test]
fn a_refused_batch_leaves_the_running_batchs_queue_alone() {
    let f = Fixture::new("refused");
    let (second, third) = (second_catalog(&f, "Second.lrcat"), second_catalog(&f, "Third.lrcat"));
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"paths": [f.lrcat(), second.clone()], "into": "open"})).unwrap();
    assert!(h.app.lightroom.is_some(), "the first catalog is importing");
    assert!(h.app.run("file.importLightroom", json!({"paths": [third, f.lrcat()], "into": "open"})).is_err(), "busy");
    assert_eq!(queued(&h), Some((f.lrcat(), vec![second])), "the running batch's queue is unchanged");
    import_ends(&mut h, &f.lrcat);
}

/// A `paths` that isn't a list of text is refused whole, before anything starts: no catalog is skipped silently, no
/// destination window opens and no import (or queue) is started for the entries that were fine.
#[test]
fn a_paths_value_with_a_bad_entry_is_refused_and_starts_nothing() {
    let f = Fixture::new("bad-paths");
    let second = second_catalog(&f, "Second.lrcat");
    let mut h = f.app(false);
    for bad in [
        json!([f.lrcat(), 7, second.clone()]),
        json!([f.lrcat(), null]),
        json!([[f.lrcat()]]),
        json!(f.lrcat()),
        json!({"0": f.lrcat()}),
        json!(true),
    ] {
        for into in [json!("open"), Value::Null] {
            let e = h.app.run("file.importLightroom", json!({"paths": bad.clone(), "into": into})).unwrap_err();
            assert!(e.contains("`paths`") || e.contains("`paths["), "the error names the argument: {e}");
            h.step();
            assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none(), "no import started for {bad}");
            assert!(queued(&h).is_none() && destination(&h).is_none(), "nothing was queued or asked for {bad}");
        }
    }
    // the same request over the control channel answers with the error too
    let r = h.request("command", json!({"command": "file.importLightroom", "params": {"paths": [f.lrcat(), 7], "into": "open"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("`paths[1]`")), "{r}");
    assert!(h.app.lightroom.is_none() && queued(&h).is_none(), "the control request started nothing");
    // a list of text is still taken whole
    h.app.run("file.importLightroom", json!({"paths": [f.lrcat(), second.clone()], "into": "open"})).unwrap();
    assert_eq!(queued(&h), Some((f.lrcat(), vec![second])));
    import_ends(&mut h, &f.lrcat);
}

/// The destination window: confirmed, the other catalogs follow the first; closed without importing, they are
/// dropped and nothing imports them later.
#[test]
fn the_destination_window_keeps_the_other_catalogs_only_when_it_starts_an_import() {
    let f = Fixture::new("window-batch");
    let second = second_catalog(&f, "Second.lrcat");
    let mut h = f.app(false);
    let batch = json!({"paths": [f.lrcat(), second.clone()]});
    assert_eq!(h.app.run("file.importLightroom", batch.clone()).unwrap()["asking"], true);
    h.step();
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::LightroomDestination { then, .. }) if *then == vec![second.clone()]),
        "the window keeps the rest"
    );
    assert_eq!(queued(&h), None, "nothing waits for an import before the window is confirmed");
    click(&mut h, "button:dialogCancel");
    assert!(destination(&h).is_none() && h.app.lightroom.is_none());
    assert_eq!(queued(&h), None, "closing the window dropped the batch");

    h.app.run("file.importLightroom", batch).unwrap();
    h.step();
    let Some(Dialog::LightroomDestination { catalog, library, photos, name, location, generation, then, .. }) = h.app.ui.dialog.clone() else {
        panic!("no destination window")
    };
    let merge = Dialog::LightroomDestination {
        catalog,
        library,
        photos,
        new_library: false,
        name,
        location,
        dont_ask: false,
        generation,
        then,
        file_types: Default::default(),
        migration_check: Default::default(),
    };
    crate::lightroom_destination::confirm(&mut h.app, &merge).unwrap();
    assert!(h.app.lightroom.is_some(), "the first catalog is importing");
    assert_eq!(queued(&h), Some((f.lrcat(), vec![second])), "the second follows it, bound to its import");
    import_ends(&mut h, &f.lrcat);
}
