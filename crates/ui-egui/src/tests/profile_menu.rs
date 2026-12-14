//! #2059: the profile dropdown and its submenus stay inside the window. A folder of many imported
//! profiles used to make its submenu run past the window's bottom edge, and the profiles below it
//! could not be reached.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(10);
const FOLDER: &str = "Imported";

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn go(h: &mut Headless, method: &str, id: &str) {
    let r = h.request(method, json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{method} {id}: {r}");
    h.settle(SETTLE);
}

#[test]
fn a_folder_of_many_imported_profiles_scrolls_inside_the_window() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    for i in 0..80 {
        app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: format!("lut:imported-{i}"),
            name: format!("Imported {i}"),
            group: FOLDER.into(),
            file: String::new(),
        });
    }
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    let menu = widget(&h, "menu-level:1").expect("the profile menu is open");
    assert!(menu.bottom() <= h.size.y + 0.5, "the profile menu {menu:?} runs past the window's bottom {}", h.size.y);
    go(&mut h, "ui.hoverWidget", &format!("profileMenu:lutGroupMenu:{FOLDER}"));
    let sub = widget(&h, "menu-level:2").expect("the imported folder's submenu is open");
    assert!(sub.bottom() <= h.size.y + 0.5, "the submenu {sub:?} runs past the window's bottom {}", h.size.y);
    // Its 80 rows don't all fit: some are scrolled out of view rather than drawn off screen.
    let rows: Vec<egui::Rect> = (0..80).filter_map(|i| widget(&h, &format!("profileMenu:group:lut:imported-{i}"))).collect();
    assert!(!rows.is_empty(), "no imported profile rows drawn");
    assert!(rows.iter().any(|r| !sub.contains_rect(*r)), "every row fits a 900 pt window");
}

/// Right-click on an imported profile's row in the dropdown: the browser tile's menu (rename,
/// delete); a built-in profile only gets the favourite.
/// The app in the Detail view with the Edit panel, and one imported LUT profile ("Imported 0", in `FOLDER`) when `lut`.
fn edit_view(lut: bool) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    if lut {
        app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: "lut:imported-0".into(),
            name: "Imported 0".into(),
            group: FOLDER.into(),
            file: String::new(),
        });
    }
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    h
}

fn right_click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

fn has_text(h: &Headless, s: &str) -> bool {
    h.painted_text().iter().any(|t| t == s)
}

/// Right-click on a row of the profile menu: an imported profile gets the browser tile's menu, a built-in one only the
/// favourite.
#[test]
fn right_click_on_a_dropdown_row_offers_rename_move_and_delete_for_imported_profiles_only() {
    let mut h = edit_view(true);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    go(&mut h, "ui.hoverWidget", &format!("profileMenu:lutGroupMenu:{FOLDER}"));
    right_click(&mut h, "profileMenu:group:lut:imported-0");
    for entry in ["Rename…", "Move to Group", "Delete Profile"] {
        assert!(has_text(&h, entry), "imported row: {entry}");
    }
    assert!(h.painted_text().iter().any(|s| s.ends_with("Favorites")), "favourite entry");

    let mut h = edit_view(false);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    go(&mut h, "ui.hoverWidget", "profileMenu:groupMenu:Cinematic");
    right_click(&mut h, "profileMenu:group:lc.cine.teal-amber");
    assert!(h.painted_text().iter().any(|s| s.ends_with("Favorites")), "favourite entry");
    for entry in ["Rename…", "Move to Group", "Delete Profile"] {
        assert!(!has_text(&h, entry), "built-in row: {entry}");
    }
}

/// The dropdown offers the profile import next to Browse….
#[test]
fn the_dropdown_offers_import_profiles_below_browse() {
    let mut h = edit_view(false);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    let (browse, import) = (widget(&h, "profileMenu:browse").expect("Browse…"), widget(&h, "profileMenu:import").expect("Import Profiles…"));
    assert!(import.top() > browse.top(), "below Browse…");
    assert!(has_text(&h, "Import Profiles…"));
}

/// Right-click on an imported group's row in the dropdown: rename or delete the group, as in the browser; the built-in
/// groups offer nothing.
#[test]
fn right_click_on_a_dropdown_group_offers_rename_and_delete_for_imported_groups_only() {
    let mut h = edit_view(true);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    right_click(&mut h, "profileMenu:groupMenu:Film");
    assert!(!has_text(&h, "Rename Group…") && !has_text(&h, "Delete Group…"), "built-in group");
    right_click(&mut h, &format!("profileMenu:lutGroupMenu:{FOLDER}"));
    assert!(has_text(&h, "Rename Group…") && has_text(&h, "Delete Group…"), "imported group");
}

/// Import Profiles… takes LUTs and camera profiles only: a preset file is skipped (and said so), nothing becomes a preset.
#[test]
fn import_profiles_takes_only_profiles_and_skips_presets() {
    let dir = std::env::temp_dir().join(format!("lc-import-profiles-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cube = dir.join("look.cube");
    std::fs::write(&cube, "TITLE \"Look\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let preset = dir.join("warm.xmp");
    std::fs::write(&preset, "<x:xmpmeta/>").unwrap();
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let presets_before = app.session.presets.len();
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let paths = [cube.to_string_lossy().to_string(), preset.to_string_lossy().to_string()];
    let r = h.request("engine.execute", json!({"command": "file.importProfiles", "params": {"paths": paths}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["skipped"], 1, "{r}");
    assert_eq!(h.app.session.lut_profiles.len(), 1, "the LUT became a profile");
    assert_eq!(h.app.session.presets.len(), presets_before, "the preset file was not imported");
    let said = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(said.contains("warm.xmp") && said.contains("Import Presets"), "the toast names the skipped file and the way to import it: {said}");

    // a folder holding only presets is taken as it comes, and said to hold no profiles
    let presets = dir.join("presets-only");
    std::fs::create_dir_all(&presets).unwrap();
    std::fs::write(presets.join("cool.xmp"), "<x:xmpmeta/>").unwrap();
    h.app.ui.toast = None;
    let r = h.request("engine.execute", json!({"command": "file.importProfiles", "params": {"paths": [presets.to_string_lossy()]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.lut_profiles.len(), 1, "nothing new");
    let said = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(said.contains("Import Presets"), "the toast points to Import Presets…: {said}");
    let _ = std::fs::remove_dir_all(&dir);
}
