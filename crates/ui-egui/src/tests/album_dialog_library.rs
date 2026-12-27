//! Album dialogs left open while another library opens: albums are numbered per library, so what they
//! name is another album there.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The app with a new library on disk in `dir`.
fn library_in(dir: &std::path::Path) -> Headless {
    let _ = std::fs::remove_dir_all(dir);
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(dir.join("first"), false).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.app.run(command, params);
    assert!(r.is_ok(), "{command}: {r:?}");
    r.unwrap()
}

/// Opens the library `name` next to the first one, as File ▸ Open Recent Library or an agent would.
fn open_another(h: &mut Headless, dir: &std::path::Path, name: &str) {
    run(h, "app.openLibrary", json!({"path": dir.join(name).to_string_lossy()}));
    h.settle(SETTLE);
}

fn album(h: &Headless, id: u64) -> lightcraft_catalog::Album {
    h.app.session.catalog.album(lightcraft_catalog::AlbumId(id)).cloned().expect("the album")
}

/// Answers the open dialog and expects a refusal that closes it.
fn refused(h: &mut Headless) {
    assert!(matches!(h.app.ui.dialog, Some(Dialog::RenameAlbum { .. } | Dialog::SmartRules { .. })), "still open to be answered");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.dialog, None, "nothing typed there makes it go through: it closes");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.as_str()).unwrap_or_default();
    assert!(toast.starts_with("Another library was opened"), "the refusal is said: {toast:?}");
}

/// Rename… answered after another library opened leaves that library's album of the same number alone.
#[test]
fn a_rename_answered_after_another_library_opened_renames_nothing() {
    let dir = std::env::temp_dir().join(format!("lc-ui-album-rename-switch-{}", std::process::id()));
    let mut h = library_in(&dir);
    let id = run(&mut h, "album.create", json!({"name": "Trips", "addSelected": false}))["id"].as_u64().unwrap();
    // as the sidebar's Rename… opens it
    h.app.ui.dialog = Some(Dialog::RenameAlbum { id, name: "Renamed".into(), library: Some(h.app.session.library_generation()) });
    open_another(&mut h, &dir, "second");
    let other = run(&mut h, "album.create", json!({"name": "Family", "addSelected": false}))["id"].as_u64().unwrap();
    assert_eq!(other, id, "the same number names another album now");
    let before = album(&h, id);
    refused(&mut h);
    assert_eq!(album(&h, id), before, "the other library's album");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for Edit Smart Album: neither the name nor the rules of the other library's album change. The editor stays
/// open and says so.
#[test]
fn a_smart_album_saved_after_another_library_opened_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("lc-ui-album-rules-switch-{}", std::process::id()));
    let mut h = library_in(&dir);
    let id = run(&mut h, "album.createSmart", json!({"name": "Rated", "rules": {"rating": 4}}))["id"].as_u64().unwrap();
    run(&mut h, "dialog.smartAlbum", json!({"id": id}));
    let Some(Dialog::SmartRules { name, rules, .. }) = &mut h.app.ui.dialog else { panic!("the rules dialog") };
    *name = "Changed".into();
    rules.rules.push(crate::panels::rules_editor::new_rule());
    open_another(&mut h, &dir, "second");
    let other = run(&mut h, "album.createSmart", json!({"name": "Other", "rules": {"rating": 1}}))["id"].as_u64().unwrap();
    assert_eq!(other, id, "the same number names another album now");
    let before = album(&h, id);
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.starts_with("The library changed")), "the conflict is said: {r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SmartRules { .. })), "the edited album's editor stays open");
    assert_eq!(album(&h, id), before, "the other library's album");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// And for a new smart album, whose rules can name albums by number.
#[test]
fn a_new_smart_album_saved_after_another_library_opened_is_not_made() {
    let dir = std::env::temp_dir().join(format!("lc-ui-album-new-rules-switch-{}", std::process::id()));
    let mut h = library_in(&dir);
    run(&mut h, "dialog.smartAlbum", json!({"name": "Rated"}));
    open_another(&mut h, &dir, "second");
    let before = h.app.session.catalog.albums().count();
    refused(&mut h);
    assert_eq!(h.app.session.catalog.albums().count(), before);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new album, folder or smart album asked for inside a folder names that folder by number: the
/// dialog closes with the library.
#[test]
fn a_new_album_in_a_folder_closes_when_another_library_opens() {
    let dir = std::env::temp_dir().join(format!("lc-ui-album-parent-switch-{}", std::process::id()));
    let mut h = library_in(&dir);
    for command in ["dialog.newAlbum", "dialog.newFolder", "dialog.newSmartAlbum", "dialog.smartAlbum"] {
        let folder = run(&mut h, "album.create", json!({"name": "Travel", "folder": true}))["id"].as_u64().unwrap();
        run(&mut h, command, json!({"name": "Inside", "parent": folder}));
        assert!(h.app.ui.dialog.is_some(), "{command}");
        open_another(&mut h, &dir, command);
        assert_eq!(h.app.ui.dialog, None, "{command}");
    }
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
