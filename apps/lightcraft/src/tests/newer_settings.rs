//! Issue #7709: an older version uses what it understands of a newer one's `ui.json`, and the newer version finds its
//! own settings again afterwards.

use super::super::{PrefsWriter, UiState, load_prefs_at};
use super::dir;
use serde_json::{Value, json};
use std::path::Path;

/// A settings file as this version saves it, edited the way a newer one would have saved it.
fn saved_by_newer(path: &Path, edit: impl FnOnce(&mut Value)) -> Value {
    let mut ui =
        UiState { thumb_size: 210.0, filmstrip: false, docking: Some(lightcraft_ui_egui::docking::default_workspace()), ..Default::default() };
    ui.settings.library_path = "my-library".into();
    PrefsWriter { path: Some(path.to_path_buf()), ..Default::default() }.save_ui(&ui, false).unwrap();
    let mut file = read(path);
    edit(&mut file);
    std::fs::write(path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    file
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Starts from the file, changes the thumbnail size, makes `change` and quits. Returns the state at the start, the
/// warning shown, and the file afterwards.
fn session(path: &Path, change: impl FnOnce(&mut UiState)) -> (UiState, Option<String>, Value) {
    let (ui, warning, keep_file, migration) = load_prefs_at(path, true);
    let started = ui.unwrap();
    let mut ui = started.clone();
    let mut writer = PrefsWriter {
        path: Some(path.to_path_buf()),
        written: lightcraft_ui_egui::docking::encode_prefs(&ui).unwrap(),
        keep_file,
        migration,
        ..Default::default()
    };
    ui.thumb_size = 180.0;
    change(&mut ui);
    writer.save_ui(&ui, false).unwrap();
    let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(files, 1, "no copy of the file was set aside");
    (started, warning, read(path))
}

/// `file` with the thumbnail size of [`session`].
fn with_new_thumb_size(mut file: Value) -> Value {
    file["thumbSize"] = json!(180.0);
    file
}

#[test]
fn a_setting_of_a_newer_version_survives_a_session() {
    let d = dir("newer-key");
    let path = d.join("ui.json");
    let file = saved_by_newer(&path, |file| {
        file["settingFromTheFuture"] = json!(true);
        file["settings"]["nestedFromTheFuture"] = json!({"a": [1, 2]});
        file["settings"]["loupeInfo"]["lineFromTheFuture"] = json!("x");
    });
    let (ui, warning, saved) = session(&path, |_| {});
    assert_eq!((ui.thumb_size, ui.settings.library_path.as_str()), (210.0, "my-library"));
    assert_eq!(warning, None, "nothing the user set is missing here");
    assert_eq!(saved, with_new_thumb_size(file));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_panel_of_a_newer_version_costs_neither_the_layout_nor_the_session_s_settings() {
    use lightcraft_ui_egui::docking::Panel;
    let d = dir("newer-panel");
    let path = d.join("ui.json");
    let file = saved_by_newer(&path, |file| {
        file["docking"] = serde_json::from_str(&file["docking"].to_string().replace("\"library\"", "\"panelFromTheFuture\"")).unwrap();
    });
    let (ui, warning, saved) = session(&path, |_| {});
    let layout = ui.docking.as_ref().unwrap().layout();
    assert!(layout.contains(&Panel::Canvas) && layout.contains(&Panel::Tools) && layout.contains(&Panel::Presets));
    assert!(!layout.contains(&Panel::Library));
    assert!(warning.unwrap().contains("newer version"));
    assert_eq!(saved, with_new_thumb_size(file));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_value_of_a_newer_version_costs_only_its_own_setting() {
    let d = dir("newer-value");
    let path = d.join("ui.json");
    let edit = |file: &mut Value| {
        file["view"] = json!("viewFromTheFuture");
        file["settings"]["gridBadges"] = json!("badgesFromTheFuture");
        file["settings"]["favoriteThemes"] = json!(["themeFromTheFuture"]);
        file["language"] = json!("languageFromTheFuture");
        file.as_object_mut().unwrap().remove("followSystemLanguage");
        // these read as their defaults without a word already, and were lost at the next save
        file["peopleSort"] = json!("orderFromTheFuture");
        file["settings"]["atLaunch"] = json!("launchFromTheFuture");
        file["settings"]["loupeInfo"]["briefly"] = json!("infoFromTheFuture");
        file["settings"]["previewLimit"] = json!(123_456);
        file["settings"]["cropAspects"]["hidden"] = json!(["shapeFromTheFuture"]);
        file["maskOpenGroups"] = json!(["maskLight", "groupFromTheFuture"]);
        file["sidebar"].as_array_mut().unwrap().insert(1, json!({"id": "sectionFromTheFuture", "hidden": true, "collapsed": false}));
    };
    let file = saved_by_newer(&path, edit);
    let (ui, warning, saved) = session(&path, |_| {});
    let usual = UiState::default();
    assert_eq!((ui.thumb_size, ui.filmstrip, ui.settings.library_path.as_str()), (210.0, false, "my-library"), "the other settings");
    assert_eq!((ui.view, ui.settings.grid_badges), (usual.view, usual.settings.grid_badges));
    assert!(ui.settings.favorite_themes.is_empty() && ui.settings.preview_limit == usual.settings.preview_limit);
    let warning = warning.unwrap();
    assert!(warning.contains("newer version") && !warning.contains("damaged"), "{warning}");
    assert_eq!(saved, with_new_thumb_size(file.clone()));

    // a setting changed here is the user's choice; the others stay the newer version's
    let (_, _, saved) = session(&path, |ui| ui.settings.grid_badges = lightcraft_ui_egui::state::GridBadges::Never);
    let mut expected = with_new_thumb_size(file);
    expected["settings"]["gridBadges"] = json!("never");
    assert_eq!(saved, expected);
    std::fs::remove_dir_all(d).unwrap();
}

/// A layout from a newer generation that this version can't read at all: the message says whose it is, and the file waits.
#[test]
fn an_unreadable_newer_layout_is_named_as_one() {
    let d = dir("newer-layout");
    let path = d.join("ui.json");
    let file = saved_by_newer(&path, |file| {
        file["dockingVersion"] = json!(lightcraft_ui_egui::docking::DOCKING_VERSION + 1);
        file["docking"] = json!({"areas": []});
    });
    let (ui, warning, saved) = session(&path, |_| {});
    assert!(ui.docking.is_none() && ui.thumb_size == 210.0);
    assert!(warning.unwrap().contains("newer version"));
    assert_eq!(saved, file);
    std::fs::remove_dir_all(d).unwrap();
}
