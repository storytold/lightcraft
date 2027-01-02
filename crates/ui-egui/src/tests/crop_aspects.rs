//! Headless tests of the Crop panel's aspect menu with the user's own ratios (issue #1854): saved
//! ratios listed by name, hidden built-ins left out, the Custom row saving a named ratio, and the
//! Edit List mode reordering, deleting and hiding.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn crop_panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.crop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

/// Ids of the widgets on screen whose id contains `filter`.
fn widgets(h: &mut Headless, filter: &str) -> Vec<String> {
    let r = h.request("ui.widgets", json!({"filter": filter}), T);
    r["result"].as_array().map(|a| a.iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn open_menu(h: &mut Headless) {
    click(h, "dropdown:cropAspect");
    assert!(!widgets(h, "button:cropAspect-").is_empty(), "the aspect menu is open");
}

/// Replace the text of a field with `text`.
fn type_into(h: &mut Headless, field: &str, text: &str) {
    click(h, field);
    for key in ["a", "Backspace"] {
        let r = h.request("ui.key", json!({"key": key, "cmd": key == "a"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let r = h.request("ui.text", json!({"text": text}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default()
}

fn custom_names(h: &Headless) -> Vec<String> {
    h.app.session.crop_aspects.custom.iter().map(|a| a.name.clone()).collect()
}

#[test]
fn the_aspect_button_names_a_saved_ratio() {
    let custom = [lightcraft_engine::cmd::crop_aspects::CustomAspect { name: "Instagram Portrait".into(), aspect: [1080.0, 1350.0] }];
    let label = |a| crate::panels::right::aspect_label(a, Some(1.5), &custom);
    assert_eq!(label(Some((400, 500))), "Instagram Portrait", "the user's name, in either orientation");
    assert_eq!(label(Some((500, 400))), "Instagram Portrait");
    assert_eq!(label(Some((100, 100))), "1 × 1");
    assert_eq!(label(Some((300, 200))), "Original");
    assert_eq!(label(None), "Free");
}

#[test]
fn a_saved_ratio_is_in_the_menu_and_locks_the_crop() {
    let mut h = crop_panel();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Instagram Portrait", "aspect": [4, 5]}));
    open_menu(&mut h);
    assert_eq!(widgets(&mut h, "button:cropAspectSaved-"), ["button:cropAspectSaved-0"]);
    click(&mut h, "button:cropAspectSaved-0");
    assert_eq!(h.app.crop_tool_aspect(), Some((400, 500)));
    // (the closed menu's rows are painted out for a few frames)
    h.settle(SETTLE);
    assert!(widgets(&mut h, "button:cropAspectSaved-").is_empty(), "picking a ratio closes the menu");
}

#[test]
fn a_hidden_built_in_ratio_leaves_the_menu() {
    let mut h = crop_panel();
    exec(&mut h, "crop.builtinAspect.hide", json!({"aspect": "16x9"}));
    open_menu(&mut h);
    let shown = widgets(&mut h, "button:cropAspect-");
    assert!(shown.iter().any(|w| w == "button:cropAspect-1x1"), "{shown:?}");
    assert!(shown.iter().any(|w| w == "button:cropAspect-free"), "{shown:?}");
    assert!(!shown.iter().any(|w| w == "button:cropAspect-16x9"), "{shown:?}");
}

#[test]
fn the_custom_row_saves_a_named_ratio_and_uses_it() {
    let mut h = crop_panel();
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomW", "1080");
    type_into(&mut h, "field:cropCustomH", "1350");
    type_into(&mut h, "field:cropCustomName", "Instagram");
    click(&mut h, "button:cropCustomSave");
    h.settle(SETTLE);
    assert_eq!(custom_names(&h), ["Instagram"]);
    assert_eq!(h.app.session.crop_aspects.custom[0].aspect, [1080.0, 1350.0]);
    assert_eq!(h.app.crop_tool_aspect(), Some((108000, 135000)), "and the crop is locked to it");
    // without a name, Save does nothing
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomName", "");
    click(&mut h, "button:cropCustomSave");
    assert_eq!(custom_names(&h), ["Instagram"]);
}

/// A Save that can't be done says why and leaves the menu open, rather than closing as if it
/// had worked: a ratio too small to apply, a built-in name (#1856 review).
#[test]
fn a_custom_save_that_fails_says_why_and_keeps_the_menu_open() {
    let mut h = crop_panel();
    let before = h.app.crop_tool_aspect();
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomW", "0.001");
    type_into(&mut h, "field:cropCustomH", "0.001");
    type_into(&mut h, "field:cropCustomName", "Tiny");
    click(&mut h, "button:cropCustomSave");
    assert!(custom_names(&h).is_empty(), "nothing saved");
    assert_eq!(h.app.crop_tool_aspect(), before, "nor applied");
    assert!(toast(&h).contains("aspect"), "the reason is shown: {:?}", toast(&h));
    assert!(!widgets(&mut h, "button:cropAspect-").is_empty(), "the menu stays open");
    h.app.ui.toast = None;
    type_into(&mut h, "field:cropCustomW", "3");
    type_into(&mut h, "field:cropCustomH", "2");
    type_into(&mut h, "field:cropCustomName", "Free");
    click(&mut h, "button:cropCustomSave");
    assert!(custom_names(&h).is_empty());
    assert!(toast(&h).contains("built-in"), "{:?}", toast(&h));
    assert!(!widgets(&mut h, "button:cropAspect-").is_empty(), "the menu stays open");
}

#[test]
fn edit_list_reorders_deletes_and_hides_without_closing_the_menu() {
    let mut h = crop_panel();
    for (name, w, hgt) in [("A4", 210, 297), ("Print", 7, 5), ("Banner", 3, 1)] {
        exec(&mut h, "crop.customAspect.save", json!({"name": name, "aspect": [w, hgt]}));
    }
    open_menu(&mut h);
    click(&mut h, "button:cropAspectEdit");
    click(&mut h, "button:cropAspectUp-1");
    assert_eq!(custom_names(&h), ["Print", "A4", "Banner"]);
    click(&mut h, "button:cropAspectDown-0");
    assert_eq!(custom_names(&h), ["A4", "Print", "Banner"]);
    click(&mut h, "button:cropAspectDelete-2");
    assert_eq!(custom_names(&h), ["A4", "Print"]);
    click(&mut h, "check:cropAspectShow:4x5");
    assert_eq!(h.app.session.crop_aspects.hidden, ["4x5"]);
    // Free and Original can't be hidden: no checkbox for them
    assert!(widgets(&mut h, "check:cropAspectShow:free").is_empty());
    assert!(widgets(&mut h, "check:cropAspectShow:original").is_empty());
    // the menu stayed open through all of it; Done leaves the edit mode
    click(&mut h, "button:cropAspectEdit");
    let shown = widgets(&mut h, "button:cropAspect-");
    assert!(!shown.iter().any(|w| w == "button:cropAspect-4x5"), "{shown:?}");
    assert_eq!(widgets(&mut h, "button:cropAspectSaved-").len(), 2);
}

/// Review of #3762: every Edit List row has the same ↑, ↓ and Delete buttons, so a screen reader hears each named with
/// the ratio it acts on ("Delete 3:2 Print", "Move 3:2 Print up"), not "Delete" in every row or only an arrow.
#[test]
fn edit_list_buttons_are_named_with_their_ratio() {
    let mut h = crop_panel();
    for (name, w, hgt) in [("A4", 210, 297), ("3:2 Print", 3, 2), ("Banner", 3, 1)] {
        exec(&mut h, "crop.customAspect.save", json!({"name": name, "aspect": [w, hgt]}));
    }
    open_menu(&mut h);
    click(&mut h, "button:cropAspectEdit");
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let buttons: Vec<String> = tree
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| n.role() == egui::accesskit::Role::Button)
        .filter_map(|n| n.label().map(str::to_owned))
        .collect();
    for name in ["Move A4 down", "Delete A4", "Move 3:2 Print up", "Move 3:2 Print down", "Delete 3:2 Print", "Move Banner up", "Delete Banner"] {
        assert_eq!(buttons.iter().filter(|b| *b == name).count(), 1, "one button named {name:?} in {buttons:?}");
    }
    // the names are only names: each button still acts on its own row
    click(&mut h, "button:cropAspectDelete-1");
    assert_eq!(custom_names(&h), ["A4", "Banner"]);
}

/// CodeRabbit on #3762: the button names the saved ratio whose rounded value is the lock, not
/// the first one within the label's tolerance.
#[test]
fn the_aspect_button_names_the_exact_saved_ratio_first() {
    let custom = [
        lightcraft_engine::cmd::crop_aspects::CustomAspect { name: "Close".into(), aspect: [3.01, 2.0] },
        lightcraft_engine::cmd::crop_aspects::CustomAspect { name: "Exact".into(), aspect: [1.5, 1.0] },
    ];
    assert_eq!(crate::panels::right::aspect_label(Some((150, 100)), None, &custom), "Exact");
    assert_eq!(crate::panels::right::aspect_label(Some((100, 150)), None, &custom), "Exact", "either orientation");
}

/// Review of #3762: two saved ratios of the same shape are two choices. Picking the second shows its own name, also when
/// the photo itself has that shape (not the first of them, nor Original).
#[test]
fn the_second_of_two_equal_saved_ratios_shows_its_own_name() {
    let mut h = crop_panel();
    let id = h.app.session.active().expect("a photo");
    let (w, hh) = h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    // two names for the photo's own shape, so Original could claim it too
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client B", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-1");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B"), "the aspect button shows the ratio picked");
    assert!(!shows(&h, "Client A") && !shows(&h, crate::i18n::tr("Original")), "not another name for the same shape");
    // a built-in picked next drops the name
    open_menu(&mut h);
    click(&mut h, "button:cropAspect-1x1");
    h.settle(SETTLE);
    assert!(!shows(&h, "Client B"));
}

/// Review of #3762: `ui.set` rebuilds the UI state from JSON, which leaves out the ratio picked by name. Changing an
/// unrelated setting after picking the second of two saved ratios of one shape keeps that name on the button.
#[test]
fn an_unrelated_ui_set_keeps_the_ratio_picked_by_name() {
    let mut h = crop_panel();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [4, 5]}));
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client B", "aspect": [4, 5]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-1");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B"), "the aspect button shows the ratio picked");
    let picked_last = h.app.ui.crop_aspect_picked_last.clone();
    let r = h.request("ui.set", json!({"showFilenames": !h.app.ui.show_filenames}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B") && !shows(&h, "Client A"), "the name picked stays after an unrelated setting changed");
    assert_eq!(h.app.ui.crop_aspect_picked_last, picked_last, "and goes with the remembered ratio to an untouched photo");
}

/// Review of #3762: a built-in and a saved ratio of the same shape are two choices. Picking the built-in 4 × 5 after a
/// saved 4:5 shows and ticks 4 × 5, not the saved name, on this photo and on an untouched one.
#[test]
fn a_built_in_picked_over_a_saved_ratio_of_its_shape_stays_picked() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let (w, hh) = h.app.session.catalog.photo(first).map(|p| (p.width, p.height)).unwrap();
    assert_ne!(u64::from(w) * 5, u64::from(hh) * 4, "the photo is not 4:5 itself, so Original can't claim it");
    assert_ne!(u64::from(w) * 4, u64::from(hh) * 5);
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [4, 5]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    let builtin = crate::i18n::tr("4 × 5 / 8 × 10");
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the saved ratio picked first is on the button");
    open_menu(&mut h);
    click(&mut h, "button:cropAspect-4x5");
    h.settle(SETTLE);
    assert!(shows(&h, builtin), "the built-in just picked is on the button");
    assert!(!shows(&h, "Client A"), "not the saved ratio of the same shape");
    // and ticked in the menu, the saved ratio not
    h.view.ctx.enable_accesskit();
    open_menu(&mut h);
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let ticked = |label: &str| {
        tree.nodes.iter().map(|(_, n)| n).find(|n| n.label() == Some(label)).unwrap_or_else(|| panic!("a menu entry {label}")).toggled()
            == Some(egui::accesskit::Toggled::True)
    };
    assert!(ticked(builtin), "the built-in picked is ticked");
    assert!(!ticked("Client A"), "the saved ratio of the same shape is not");
    h.view.ctx.disable_accesskit();
    // an untouched photo, which shows the remembered ratio, shows the built-in picked with it too
    let untouched = h
        .app
        .session
        .catalog
        .photos()
        .map(|p| p.id)
        .find(|&id| id != first && h.app.session.develop_of(id).is_some_and(|d| d.crop == lightcraft_develop::Crop::default()))
        .expect("an untouched photo");
    exec(&mut h, "library.select", json!({"ids": [untouched.0]}));
    h.settle(SETTLE);
    assert!(shows(&h, builtin), "the untouched photo shows the built-in picked");
    assert!(!shows(&h, "Client A"));
}

/// Review of #3762: a built-in applied by automation (`crop.aspect "4x5"`) is that built-in, as in the menu: the button
/// shows 4 × 5, not a saved 4:5 ratio picked before it.
#[test]
fn a_built_in_applied_by_automation_shows_its_own_label() {
    let mut h = crop_panel();
    let id = h.app.session.active().expect("a photo");
    let (w, hh) = h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    assert_ne!(u64::from(w) * 5, u64::from(hh) * 4, "the photo is not 4:5 itself, so Original can't claim it");
    assert_ne!(u64::from(w) * 4, u64::from(hh) * 5);
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [4, 5]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the saved ratio picked first is on the button");
    exec(&mut h, "crop.aspect", json!({"aspect": "4x5"}));
    h.settle(SETTLE);
    assert!(shows(&h, crate::i18n::tr("4 × 5 / 8 × 10")), "the built-in applied is on the button");
    assert!(!shows(&h, "Client A"), "not the saved ratio of the same shape");
}

/// Review of #3762: Custom → Save makes the ratio just saved the one picked. With Client A picked, saving Client B of
/// the same shape shows Client B; a Save the engine refuses leaves Client A picked.
#[test]
fn saving_a_ratio_of_the_picked_shape_shows_the_new_name() {
    let mut h = crop_panel();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [4, 5]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the picked ratio is on the button");
    // refused: a built-in's name
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomW", "4");
    type_into(&mut h, "field:cropCustomH", "5");
    type_into(&mut h, "field:cropCustomName", "Free");
    click(&mut h, "button:cropCustomSave");
    assert_eq!(custom_names(&h), ["Client A"]);
    assert_eq!(h.app.ui.crop_aspect_picked_last, Some(crate::state::PickedAspect::Saved("Client A".into())), "a refused Save picks nothing");
    type_into(&mut h, "field:cropCustomName", "Client B");
    click(&mut h, "button:cropCustomSave");
    h.settle(SETTLE);
    assert_eq!(custom_names(&h), ["Client A", "Client B"]);
    assert!(shows(&h, "Client B"), "the button names the ratio just saved");
    assert!(!shows(&h, "Client A"), "not the one picked before it, of the same shape");
}

/// Issue #1854: the list is app-wide, kept in the app's settings (ui.json): what is saved reaches them, and an app
/// started with them hands them to its session.
#[test]
fn the_aspect_list_is_kept_with_the_app_settings() {
    let mut h = crop_panel();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Story", "aspect": [9, 16]}));
    exec(&mut h, "crop.builtinAspect.hide", json!({"aspect": "5x7"}));
    h.step();
    let kept = h.app.ui.settings.crop_aspects.clone();
    assert_eq!(kept.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Story"]);
    assert_eq!(kept.hidden, ["5x7"]);
    // a new app (a restart) with those settings, read back from ui.json's JSON
    let json = serde_json::to_value(&h.app.ui.settings).unwrap();
    let settings: crate::state::AppSettings = serde_json::from_value(json).unwrap();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings = settings;
    let mut h2 = Headless::new(app, [1200.0, 800.0], 1.0);
    h2.step();
    assert_eq!(h2.app.session.crop_aspects, kept, "the session starts with the app's list");
}

/// A saved ratio picked from the menu stays the button's name only until another `crop.aspect` runs: Original chosen
/// from the keyboard or by an agent shows Original again, though it is the same shape as the saved ratio.
#[test]
fn a_ratio_applied_outside_the_menu_drops_the_picked_name() {
    let mut h = crop_panel();
    let id = h.app.session.active().expect("a photo");
    let (w, hh) = h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the picked ratio is on the button");
    exec(&mut h, "crop.aspect", json!({"aspect": "original"}));
    h.settle(SETTLE);
    assert!(shows(&h, crate::i18n::tr("Original")), "the ratio chosen last is on the button");
    assert!(!shows(&h, "Client A"));
}

/// Review of #3762: a ratio picked per photo is of that library's photo. In another library the photo with the same id,
/// cropped to the same shape, shows Original, not the name picked in the first library.
#[test]
fn a_ratio_picked_in_one_library_does_not_name_a_photo_in_another() {
    let dir = std::env::temp_dir().join(format!("lc-crop-aspect-library-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = crop_panel();
    let id = h.app.session.active().expect("a photo");
    let (w, hh) = h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the picked ratio is on the button");
    // another library with the demo photos: the same ids
    h.app.session.open_library(&dir, true).unwrap();
    h.step();
    exec(&mut h, "library.select", json!({"ids": [id.0]}));
    assert_eq!(h.app.session.active(), Some(id), "the photo with the same id");
    assert_eq!(h.app.session.catalog.photo(id).map(|p| (p.width, p.height)), Some((w, hh)), "of the same shape");
    // locked to that shape without a pick (engine only, as an import of its settings would)
    h.app.session.execute("crop.aspect", &json!({"aspect": [w, hh]})).unwrap();
    h.settle(SETTLE);
    assert!(shows(&h, crate::i18n::tr("Original")), "its own shape");
    assert!(!shows(&h, "Client A"), "not the name picked in the other library");
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A saved ratio picked on one photo names that photo's crop only: another photo locked to Original of the same shape
/// still shows Original when it is opened, since nobody picked the saved ratio there.
#[test]
fn a_ratio_picked_on_one_photo_does_not_name_another_photos_crop() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let shape = |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (w, hh) = shape(&h, first);
    let second = h
        .app
        .session
        .catalog
        .photos()
        .map(|p| p.id)
        .find(|&id| {
            id != first && {
                let (a, b) = shape(&h, id);
                u64::from(a) * u64::from(hh) == u64::from(b) * u64::from(w)
            }
        })
        .expect("a second photo of the same shape");
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    exec(&mut h, "crop.aspect", json!({"aspect": "original"}));
    exec(&mut h, "library.select", json!({"ids": [first.0]}));
    h.settle(SETTLE);
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-0");
    h.settle(SETTLE);
    assert!(shows(&h, "Client A"), "the picked ratio is on the first photo's button");
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(second));
    assert!(shows(&h, crate::i18n::tr("Original")), "the second photo's own lock is on its button");
    assert!(!shows(&h, "Client A"));
}

/// The ratio picked by name is also the remembered one, so an untouched photo, which shows that remembered ratio,
/// still shows the name picked, not another saved ratio of the same shape or Original.
#[test]
fn an_untouched_photo_shows_the_ratio_picked_by_name() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let shape = |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (w, hh) = shape(&h, first);
    let untouched = |h: &Headless, id| h.app.session.develop_of(id).is_some_and(|d| d.crop == lightcraft_develop::Crop::default());
    let second = h
        .app
        .session
        .catalog
        .photos()
        .map(|p| p.id)
        .find(|&id| {
            id != first && untouched(&h, id) && {
                let (a, b) = shape(&h, id);
                u64::from(a) * u64::from(hh) == u64::from(b) * u64::from(w)
            }
        })
        .expect("an untouched second photo of the same shape");
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client B", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-1");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B"));
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(second));
    assert!(shows(&h, "Client B"), "the remembered ratio keeps the name it was picked by");
    assert!(!shows(&h, "Client A"));
}

/// Cropping another photo to the remembered ratio names that photo's crop too, and the photo the name was picked on
/// keeps it: picking Client B on one photo, then cropping an untouched photo of the same shape, leaves Client B on
/// both buttons.
#[test]
fn a_name_picked_on_one_photo_stays_after_another_photo_is_cropped() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let shape = |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (w, hh) = shape(&h, first);
    let untouched = |h: &Headless, id| h.app.session.develop_of(id).is_some_and(|d| d.crop == lightcraft_develop::Crop::default());
    let second = h
        .app
        .session
        .catalog
        .photos()
        .map(|p| p.id)
        .find(|&id| {
            id != first && untouched(&h, id) && {
                let (a, b) = shape(&h, id);
                u64::from(a) * u64::from(hh) == u64::from(b) * u64::from(w)
            }
        })
        .expect("an untouched second photo of the same shape");
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client B", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-1");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B"));
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(second));
    h.app.apply_crop_preview();
    h.settle(SETTLE);
    assert!(!untouched(&h, second), "the remembered ratio was applied");
    assert!(shows(&h, "Client B"), "the photo cropped to the remembered ratio is named by it");
    exec(&mut h, "library.select", json!({"ids": [first.0]}));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first));
    assert!(shows(&h, "Client B"), "the photo the name was picked on keeps it");
    assert!(!shows(&h, crate::i18n::tr("Original")));
    assert!(!shows(&h, "Client A"));
}

/// A photo cropped again to a remembered ratio chosen without a name loses the name picked on it earlier: after
/// picking Client B on one photo, applying the same shape unnamed on another photo, then resetting the first photo's
/// crop and cropping it to the remembered ratio, its button shows that ratio's own label.
#[test]
fn a_photo_cropped_to_an_unnamed_remembered_ratio_drops_its_old_name() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let shape = |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (w, hh) = shape(&h, first);
    let second = h.app.session.catalog.photos().map(|p| p.id).find(|&id| id != first).expect("a second photo");
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client A", "aspect": [w, hh]}));
    exec(&mut h, "crop.customAspect.save", json!({"name": "Client B", "aspect": [w, hh]}));
    let shows = |h: &Headless, text: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectSaved-1");
    h.settle(SETTLE);
    assert!(shows(&h, "Client B"));
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    h.settle(SETTLE);
    let r = h.app.run("crop.aspect", json!({"aspect": [w, hh]}));
    assert!(r.is_ok(), "{r:?}");
    exec(&mut h, "library.select", json!({"ids": [first.0]}));
    exec(&mut h, "crop.reset", json!({}));
    h.settle(SETTLE);
    h.app.apply_crop_preview();
    h.settle(SETTLE);
    assert!(h.app.session.develop_of(first).is_some_and(|d| d.crop != lightcraft_develop::Crop::default()), "the remembered ratio was applied");
    assert!(!shows(&h, "Client B"), "nobody picked Client B for this crop");
}

/// An Original lock turned with X, or unlocked and locked again, is still Original on the next photo of that size: the
/// ratio remembered for it must not become a fixed one, which a paste would keep on a photo of another shape.
#[test]
fn a_turned_or_relocked_original_lock_stays_original_on_the_next_photo() {
    for commands in
        [&[("crop.rotateAspect", json!({}))][..], &[("crop.aspect", json!({"aspect": "toggle"})), ("crop.aspect", json!({"aspect": "toggle"}))]]
    {
        let mut h = crop_panel();
        let first = h.app.session.active().expect("a photo");
        let size = |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
        let (w, hh) = size(&h, first);
        let second = h
            .app
            .session
            .catalog
            .photos()
            .map(|p| p.id)
            .find(|&id| {
                id != first && size(&h, id) == (w, hh) && h.app.session.develop_of(id).is_some_and(|d| d.crop == lightcraft_develop::Crop::default())
            })
            .expect("an untouched second photo of the same size");
        h.app.run("crop.aspect", json!({"aspect": "original"})).unwrap();
        for (id, params) in commands {
            h.app.run(id, params.clone()).unwrap();
        }
        exec(&mut h, "library.select", json!({"ids": [second.0]}));
        h.app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
        h.app.begin_crop().unwrap();
        let lock = h.app.session.develop_of(second).unwrap().crop.aspect;
        let (w, hh) = (f64::from(w), f64::from(hh));
        assert_eq!(lock, Some(lightcraft_develop::Crop::original_aspect(w, hh)), "{commands:?}: the photo's own Original lock");
    }
}

#[test]
fn crop_reset_keeps_the_full_frame_when_the_tool_remembers_a_tighter_ratio() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let crop = |h: &Headless| h.app.session.develop_of(first).expect("develop settings").crop;
    let photo = h.app.session.catalog.photo(first).expect("photo");
    let original = (photo.width * 100, photo.height * 100);
    let original = if photo.develop.orientation.swaps_axes() { (original.1, original.0) } else { original };
    let preset = if photo.width == photo.height { "16x9" } else { "1x1" };
    let second = h
        .app
        .session
        .catalog
        .photos()
        .find(|p| p.id != first && p.develop.crop == lightcraft_develop::Crop::default())
        .expect("an untouched second photo")
        .id;
    exec(&mut h, "crop.aspect", json!({"aspect": preset}));
    let remembered = h.app.crop_tool_aspect();
    assert_ne!(crop(&h).geometry, lightcraft_geom::CropGeometry::default(), "the preset trims the frame");

    click(&mut h, "button:cropReset");
    assert_eq!(crop(&h), lightcraft_develop::Crop::default());
    assert_eq!(h.app.crop_tool_aspect(), Some(original));
    assert!(h.app.crop_tool_preview().is_none(), "the crop box shows the reset frame");
    assert_eq!(h.app.remembered_crop_lock(), Some(json!("original")), "a crop suggestion after the reset keeps the photo's shape too");

    let r = h.request("ui.set", json!({"showFilenames": !h.app.ui.show_filenames}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "library.select", json!({"ids": [second.0]}));
    assert_eq!(h.app.crop_tool_aspect(), remembered, "the remembered ratio still applies to the next photo");
    assert!(h.app.crop_tool_preview().is_some());
    exec(&mut h, "library.select", json!({"ids": [first.0]}));
    exec(&mut h, "tool.done", json!({}));
    assert_eq!(crop(&h), lightcraft_develop::Crop::default(), "committing the reset box keeps the full frame");

    exec(&mut h, "panel.crop", json!({}));
    exec(&mut h, "develop.beginInteraction", json!({"label": "Crop"}));
    h.app.begin_crop().expect("start a crop gesture");
    assert_eq!(crop(&h).aspect, Some(original), "the first drag after reset keeps the photo's proportions");
    exec(&mut h, "crop.drag", json!({"handle": "bottomRight", "from": [1.0, 1.0], "to": [0.8, 0.8]}));
    exec(&mut h, "develop.endInteraction", json!({}));
    assert!(crop(&h).geometry.rect.width() < 1.0, "the drag still crops the photo");

    exec(&mut h, "crop.reset", json!({}));
    let ratio = json!([3, 1]);
    let r = h.request("ui.set", json!({"cropDefaultAspect": ratio}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.crop_tool_default_aspect(first), Some(&ratio));
    assert!(h.app.crop_tool_preview().is_some(), "changing the remembered ratio applies it to the reset photo");
}

#[test]
fn a_synced_crop_reset_preserves_the_full_frame_until_the_next_aspect_choice() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let ids = app.session.visible_cloned();
    let (first, peer, untouched) = (ids[0], ids[1], ids[2]);
    let crop = |app: &LightcraftApp, photo| app.session.develop_of(photo).unwrap().crop;
    app.run("develop.autoSync", json!({"on": true})).unwrap();
    app.run("library.select", json!({"ids": [first, peer]})).unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    assert_ne!(crop(&app, peer), lightcraft_develop::Crop::default(), "Auto Sync cropped the peer");
    assert_eq!(crop(&app, untouched), lightcraft_develop::Crop::default());

    app.run("library.select", json!({"ids": [first, peer, untouched]})).unwrap();
    app.run("crop.reset", json!({})).unwrap();
    app.run("library.select", json!({"ids": [peer]})).unwrap();
    assert_eq!(crop(&app, peer), lightcraft_develop::Crop::default());
    assert!(app.crop_tool_preview().is_none(), "the synced reset keeps the peer's full frame");

    app.run("library.select", json!({"ids": [untouched]})).unwrap();
    assert!(app.crop_tool_preview().is_some(), "the already uncropped photo still offers the remembered ratio");
    app.run("crop.aspect", json!({"aspect": "16x9"})).unwrap();
    let chosen = app.ui.crop_default_aspect.clone();
    app.run("library.select", json!({"ids": [peer]})).unwrap();
    assert_eq!(app.crop_tool_default_aspect(peer), chosen.as_ref(), "the new ratio applies to the previously reset peer");
    assert!(app.crop_tool_preview().is_some());
}

#[test]
fn an_interactive_crop_reset_marks_the_peers_synced_at_commit() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let ids = app.session.visible_cloned();
    let (first, peer, untouched) = (ids[0], ids[1], ids[2]);
    let crop = |app: &LightcraftApp, photo| app.session.develop_of(photo).unwrap().crop;
    app.run("library.select", json!({"ids": [first, peer]})).unwrap();
    app.run("develop.autoSync", json!({"on": true})).unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    app.run("develop.autoSync", json!({"on": false})).unwrap();
    app.run("library.select", json!({"ids": [first, peer, untouched]})).unwrap();

    app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
    app.run("crop.reset", json!({})).unwrap();
    assert_eq!(crop(&app, first), lightcraft_develop::Crop::default());
    assert!(app.crop_tool_preview().is_none(), "the active photo shows the full frame before commit");
    assert_ne!(crop(&app, peer), lightcraft_develop::Crop::default(), "the peer is still cropped before commit");

    app.run("develop.autoSync", json!({"on": true})).unwrap();
    app.run("develop.endInteraction", json!({})).unwrap();
    assert!(app.crop_tool_preview().is_none(), "the active photo keeps its full frame after commit");
    app.run("library.select", json!({"ids": [peer]})).unwrap();
    assert_eq!(crop(&app, peer), lightcraft_develop::Crop::default());
    assert!(app.crop_tool_preview().is_none(), "the synced peer keeps its full frame after commit");
    app.run("library.select", json!({"ids": [untouched]})).unwrap();
    assert!(app.crop_tool_preview().is_some(), "the already uncropped photo still offers the remembered ratio");
}

#[test]
fn cancelling_an_interactive_crop_reset_restores_the_remembered_ratio_preview() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let ids = app.session.visible_cloned();
    let (first, peer) = (ids[0], ids[1]);
    app.run("library.select", json!({"ids": [peer]})).unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    let peer_crop = app.session.develop_of(peer).unwrap().crop;
    app.run("library.select", json!({"ids": [first, peer]})).unwrap();
    app.run("develop.autoSync", json!({"on": true})).unwrap();
    let preview = app.crop_tool_preview().expect("remembered ratio on the uncropped photo");

    app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
    app.begin_crop().unwrap();
    app.run("crop.reset", json!({})).unwrap();
    assert!(app.crop_tool_preview().is_none());
    app.run("develop.cancelInteraction", json!({})).unwrap();

    assert_eq!(app.crop_tool_preview(), Some(preview), "cancelling the reset brings back the remembered ratio");
    assert_eq!(app.session.develop_of(peer).unwrap().crop, peer_crop, "the peer was never reset");
}

#[test]
fn crop_reset_marks_follow_the_library_even_before_the_next_draw() {
    use lightcraft_catalog::MemStore;
    use lightcraft_engine::library::LibraryStores;

    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let ctx = egui::Context::default();
    app.library_changed(&ctx);
    let photo = app.session.active().unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    app.run("crop.reset", json!({})).unwrap();
    assert!(app.crop_tool_preview().is_none());

    let stores = LibraryStores { dir: "second library".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    app.session.open_library_in(stores, true).unwrap();
    app.run("library.select", json!({"ids": [photo]})).unwrap();
    assert!(app.crop_tool_preview().is_some(), "the mark from the previous library cannot match a reused photo id");

    app.apply_crop_preview();
    assert_ne!(app.session.develop_of(photo).unwrap().crop, lightcraft_develop::Crop::default());
    app.run("crop.reset", json!({})).unwrap();
    assert_eq!(app.session.develop_of(photo).unwrap().crop, lightcraft_develop::Crop::default());
    app.library_changed(&ctx);
    assert!(app.crop_tool_preview().is_none(), "the delayed library change keeps the new library's reset mark");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_crop_reset_applied_in_memory_keeps_the_full_frame_when_saving_fails() {
    use lightcraft_catalog::fault;

    for interactive in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let mut session = lightcraft_engine::Session::new();
        session.open_library(&path, true).unwrap();
        let mut app = LightcraftApp::new(session, Services::default());
        let ids = app.session.visible_cloned();
        let (first, peer) = (ids[0], ids[1]);
        app.run("library.select", json!({"ids": [first, peer]})).unwrap();
        app.run("develop.autoSync", json!({"on": true})).unwrap();

        fault::write_on_caller(&path, true);
        app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
        let command = if interactive {
            app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
            app.run("crop.reset", json!({})).unwrap();
            "develop.endInteraction"
        } else {
            "crop.reset"
        };
        fault::install(&path, std::sync::Arc::new(|_| Err(std::io::Error::other("disk full"))));
        let reset = app.run_typed(command, json!({}));
        fault::remove(&path);
        fault::write_on_caller(&path, false);

        assert_eq!(reset.unwrap_err().kind, lightcraft_engine::ErrorKind::NotSaved);
        for photo in [first, peer] {
            app.run("library.select", json!({"ids": [photo]})).unwrap();
            assert_eq!(app.session.develop_of(photo).unwrap().crop, lightcraft_develop::Crop::default());
            assert!(app.crop_tool_preview().is_none(), "the reset in memory keeps the full frame");
        }
    }
}

#[test]
fn a_committed_interactive_crop_reset_survives_the_command_that_committed_it_failing() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let first = app.session.visible_cloned()[0];
    app.run("library.select", json!({"ids": [first]})).unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    assert_ne!(app.session.develop_of(first).unwrap().crop, lightcraft_develop::Crop::default());

    app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
    app.run("crop.reset", json!({})).unwrap();
    // `library.select` commits the open interaction before it refuses the mode
    assert!(app.run_typed("library.select", json!({"ids": [first], "mode": "invalid"})).is_err());
    assert!(app.session.interaction.is_none(), "the interaction was committed");
    assert_eq!(app.session.develop_of(first).unwrap().crop, lightcraft_develop::Crop::default());
    assert!(app.crop_tool_preview().is_none(), "the committed reset keeps the full frame");
}

#[test]
fn a_remembered_ratio_sent_in_another_number_form_keeps_the_reset_photos_full_frame() {
    let mut h = crop_panel();
    let first = h.app.session.active().expect("a photo");
    let photo = h.app.session.catalog.photo(first).expect("photo");
    let preset = if photo.width == photo.height { "16x9" } else { "1x1" };
    exec(&mut h, "crop.aspect", json!({"aspect": preset}));
    click(&mut h, "button:cropReset");
    assert!(h.app.crop_tool_preview().is_none());

    let stored = h.app.ui.crop_default_aspect.clone().expect("a remembered ratio");
    let ints: Vec<serde_json::Value> = stored.as_array().expect("a ratio").iter().map(|v| json!(v.as_f64().expect("a number") as u64)).collect();
    assert_ne!(stored, json!(ints), "the stored ratio is written with floats");
    let r = h.request("ui.set", json!({"cropDefaultAspect": ints}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.crop_tool_preview().is_none(), "the same ratio in integers keeps the reset photo's full frame");
}

#[test]
fn cancelling_after_a_commit_made_in_a_crop_reset_interaction_keeps_the_full_frame() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let first = app.session.visible_cloned()[0];
    app.run("library.select", json!({"ids": [first]})).unwrap();
    app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();

    app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
    app.run("crop.reset", json!({})).unwrap();
    app.run("photo.rotateRight", json!({})).unwrap();
    app.run("develop.cancelInteraction", json!({})).unwrap();
    assert_eq!(app.session.develop_of(first).unwrap().crop, lightcraft_develop::Crop::default(), "cancel comes back to the committed rotation");
    assert!(app.crop_tool_preview().is_none(), "the reset the rotation committed keeps the full frame");
}
