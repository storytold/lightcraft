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
            look: None,
            imported_as: None,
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

/// The app in the Detail view with the Edit panel, and one imported LUT profile ("Imported 0", in `FOLDER`) when `lut`.
fn edit_view(lut: bool) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    if lut {
        app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: "lut:imported-0".into(),
            name: "Imported 0".into(),
            group: FOLDER.into(),
            file: String::new(),
            look: None,
            imported_as: None,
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
    for entry in ["Rename…", "Move to Group", "Delete Profile…"] {
        assert!(has_text(&h, entry), "imported row: {entry}");
    }
    assert!(h.painted_text().iter().any(|s| s.ends_with("Favorites")), "favourite entry");

    let mut h = edit_view(false);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    go(&mut h, "ui.hoverWidget", "profileMenu:groupMenu:Cinematic");
    right_click(&mut h, "profileMenu:group:lc.cine.teal-amber");
    assert!(h.painted_text().iter().any(|s| s.ends_with("Favorites")), "favourite entry");
    for entry in ["Rename…", "Move to Group", "Delete Profile…"] {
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

/// Import Profiles… takes profiles only: a preset file is skipped, and an XMP preset is turned away by the profile
/// import (each said so, with the way to import it); nothing becomes a preset.
#[test]
fn import_profiles_takes_only_profiles_and_skips_presets() {
    let dir = std::env::temp_dir().join(format!("lc-import-profiles-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cube = dir.join("look.cube");
    std::fs::write(&cube, "TITLE \"Look\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let preset = dir.join("warm.xmp");
    std::fs::write(&preset, "<x:xmpmeta/>").unwrap();
    let template = dir.join("fade.lrtemplate");
    std::fs::write(&template, "s = { title = \"Fade\", settings = { Exposure2012 = 0.5 } }").unwrap();
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let presets_before = app.session.presets.len();
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let paths = [cube.to_string_lossy().to_string(), preset.to_string_lossy().to_string(), template.to_string_lossy().to_string()];
    let r = h.request("engine.execute", json!({"command": "file.importProfiles", "params": {"paths": paths}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["skipped"], 1, "{r}");
    assert_eq!(h.app.session.lut_profiles.len(), 1, "the LUT became a profile");
    assert_eq!(h.app.session.presets.len(), presets_before, "the preset files were not imported");
    let said = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(said.contains("fade.lrtemplate") && said.contains("warm"), "the toast names both preset files: {said}");
    assert_eq!(said.matches("Import Presets").count(), 2, "and the way to import each: {said}");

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

/// A look profile saved as an `.xmp` file and chosen on its own is imported by Import Profiles…, as it is from a folder
/// or zip, instead of being turned away as a preset (#6270). The toast says it was imported and that its colour table
/// can't be used, so a look that applies only in part isn't imported in silence.
#[test]
fn import_profiles_takes_a_look_profile_chosen_as_a_file() {
    let dir = std::env::temp_dir().join(format!("lc-import-profiles-xmp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let look = dir.join("chosen look.xmp");
    std::fs::write(
        &look,
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Look" crs:UUID="6270A1B2C3D4E5F60718293A4B5C6D7E" crs:SupportsAmount="True" crs:Contrast2012="+30"
   crs:RGBTable="6270AAAABBBBCCCCDDDDEEEEFFFF0000" crs:Table_6270AAAABBBBCCCCDDDDEEEEFFFF0000="QmFzZTY0IGlzIG5vdCB0aGUgcmVhbCBlbmNvZGluZw">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Chosen Look</rdf:li></rdf:Alt></crs:Name>
  <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Chosen Looks 6270</rdf:li></rdf:Alt></crs:Group>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let (profiles_before, presets_before) = (app.session.lut_profiles.len(), app.session.presets.len());
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "file.importProfiles", "params": {"paths": [look.to_string_lossy()]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["skipped"], 0, "{r}");
    assert!(h.app.session.lut_profiles.len() > profiles_before, "the look profile was imported: {r}");
    assert_eq!(h.app.session.presets.len(), presets_before, "and not as a preset");
    let said = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(said.contains("Imported 1 profile"), "{said}");
    assert!(said.contains("its colour table can't be used"), "{said}");
    assert!(!said.contains("not a profile"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A favourite or recent imported profile made for another camera than the active photo's is left out of the
/// dropdown's Favorites and Recent and its groups, and out of the profile browser's Favorites: clicking it could only
/// be refused. A profile for any camera stays, and the favourite itself is kept.
#[test]
fn other_cameras_profiles_stay_out_of_favorites_recent_and_the_browser() {
    use lightcraft_engine::cmd::lut_profiles::{LookInfo, LutProfile};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let photo = app.session.active().expect("an active photo");
    let mine = app.session.catalog.photo(photo).unwrap().meta.camera.clone();
    let look = |camera: &str| Some(LookInfo { camera_model: camera.into(), supports_amount: true, ..Default::default() });
    for (id, group, camera) in [("lut:cam-other", "Other Camera Looks", "Nobody Cam ZZ"), ("lut:cam-any", "Any Camera Looks", "")] {
        let p = LutProfile { id: id.into(), name: id.into(), group: group.into(), file: String::new(), look: look(camera), imported_as: None };
        p.publish(&mut app.session.media.imported_profiles, None, None);
        app.session.lut_profiles.push(p);
        app.session.profile_favorites.push(id.into());
        app.session.note_profile_used(id);
    }
    assert!(!lightcraft_pipeline::imported::camera_matches("Nobody Cam ZZ", &mine));
    // the browser's Favorites
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let mut widgets = Vec::new();
    for frame in 0..3 {
        let raw = crate::headless::HeadlessView::raw_input(egui::vec2(400.0, 4000.0), 1.0, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::profiles::show(&mut app, ui, photo));
        });
        out.textures_delta.clear();
        widgets = crate::widgets::take_registry(&ctx);
    }
    let has = |w: &[(String, egui::Rect)], id: &str| w.iter().any(|(x, _)| x == id);
    assert!(has(&widgets, "profileCell:fav:lut:cam-any"), "a profile for any camera stays");
    assert!(!has(&widgets, "profileCell:fav:lut:cam-other"), "the other camera's favourite is left out of the browser");
    assert!(!has(&widgets, "profileCell:lut:cam-other"), "and out of its group");
    // the dropdown
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    assert!(widget(&h, "profileMenu:fav:lut:cam-any").is_some(), "a profile for any camera stays in Favorites");
    assert!(widget(&h, "profileMenu:recent:lut:cam-any").is_some(), "and in Recent");
    assert!(widget(&h, "profileMenu:fav:lut:cam-other").is_none(), "left out of Favorites");
    assert!(widget(&h, "profileMenu:recent:lut:cam-other").is_none(), "left out of Recent");
    assert!(widget(&h, "profileMenu:lutGroupMenu:Other Camera Looks").is_none(), "left out of the groups");
    assert!(h.app.session.profile_favorites.iter().any(|f| f == "lut:cam-other"), "the favourite is kept");
}

/// The browser brings back the last hovered profile's preview while the pointer rests on an empty part of it, only for
/// a profile it still offers the photo: one imported again for another camera since is gone from the list, and its
/// preview and "Profile: …" label go with it (issue #5774). Before, the saved hover was restored whatever the camera.
#[test]
fn the_browser_does_not_restore_a_hover_for_a_profile_that_no_longer_fits() {
    use lightcraft_engine::cmd::lut_profiles::{LookInfo, LutProfile};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let photo = app.session.active().expect("an active photo");
    let id = "lut:hover-refit";
    let made_for = |camera: &str| LutProfile {
        id: id.into(),
        name: "Hover Refit".into(),
        group: "Refit Looks".into(),
        file: String::new(),
        look: Some(LookInfo { camera_model: camera.into(), supports_amount: true, ..Default::default() }),
        imported_as: None,
    };
    let p = made_for("");
    p.publish(&mut app.session.media.imported_profiles, None, None);
    app.session.lut_profiles.push(p);
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    // the pointer rests below the last row: in the browser, on no profile
    let size = egui::vec2(400.0, 4000.0);
    let rest = vec![egui::Event::PointerMoved(egui::pos2(200.0, 3990.0))];
    let saved = egui::Id::unique("last-profile-hover");
    let frame = |app: &mut LightcraftApp, n: u32| {
        app.hover_preview = None;
        let raw = crate::headless::HeadlessView::raw_input(size, 1.0, f64::from(n) / 60.0, rest.clone());
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::profiles::show(app, ui, photo));
        });
        out.textures_delta.clear();
    };
    frame(&mut app, 0);
    ctx.data_mut(|m| m.insert_temp(saved, (photo, id.to_string())));
    frame(&mut app, 1);
    let label = app.hover_preview.as_ref().map(|h| h.label.clone());
    assert_eq!(label.as_deref(), Some("Profile: Hover Refit"), "a profile that fits is previewed again");
    // imported again for another camera: no longer offered, not previewed
    let other = made_for("Nobody Cam ZZ");
    other.publish(&mut app.session.media.imported_profiles, None, None);
    app.session.lut_profiles.retain(|x| x.id != id);
    app.session.lut_profiles.push(other);
    assert!(!app.session.profile_fits_photo(id, photo));
    frame(&mut app, 2);
    assert!(app.hover_preview.is_none(), "{:?}", app.hover_preview.as_ref().map(|h| h.label.clone()));
    assert!(ctx.data(|m| m.get_temp::<(lightcraft_catalog::PhotoId, String)>(saved)).is_none(), "the saved hover is dropped");
}

/// An imported profile `lut:gone`, “Gone Look”, read from XMP: usable without a file.
fn import_gone_look(h: &mut Headless) {
    h.app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
        id: "lut:gone".into(),
        name: "Gone Look".into(),
        group: FOLDER.into(),
        file: String::new(),
        look: Some(Default::default()),
        imported_as: None,
    });
}

/// #6346: a photo whose profile was deleted names the profile as missing in the Profile dropdown, to screen readers
/// too, not as "Color" (which it doesn't render as), and offers no Amount for it. Deleting moves the photo to Color
/// (#6347); Undo takes it back to the deleted profile.
#[test]
fn a_deleted_profile_shows_as_missing_in_the_dropdown() {
    let mut h = edit_view(false);
    h.view.ctx.enable_accesskit();
    import_gone_look(&mut h);
    let combo = |h: &Headless, name: &str| {
        h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::ComboBox && n.label() == Some(name))
    };
    let run = |h: &mut Headless, command: &str| {
        let r = h.request("engine.execute", json!({"command": command, "params": {"id": "lut:gone"}}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
    };
    run(&mut h, "develop.profile");
    assert!(combo(&h, "Gone Look") && widget(&h, "slider:profile.amount").is_some(), "applied, with its Amount");
    run(&mut h, "profile.deleteImported");
    assert!(combo(&h, "Color") && !combo(&h, "Gone Look"), "deleted: the photo moved to Color");
    let r = h.request("engine.execute", json!({"command": "edit.undo", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(combo(&h, "Missing Profile") && !combo(&h, "Gone Look") && !combo(&h, "Color"), "deleted: named as missing");
    assert!(widget(&h, "slider:profile.amount").is_none(), "deleted: no Amount");
}

/// #6347: the Delete Profile… question says what uses the profile and offers the album box, ticked, as a named,
/// checked checkbox for screen readers; unticked, Delete makes no album. No box when an album can hold none of the photos.
#[test]
fn the_delete_question_names_what_uses_the_profile_and_offers_the_album() {
    let mut h = edit_view(false);
    h.view.ctx.enable_accesskit();
    import_gone_look(&mut h);
    let r = h.request("engine.execute", json!({"command": "develop.profile", "params": {"id": "lut:gone"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let usage = crate::panels::profiles::profile_usage(&mut h.app, &json!({"id": "lut:gone"})).unwrap();
    let library = h.app.session.library_generation();
    let ask = |h: &mut Headless, usage: &crate::state::ProfileUsage| {
        h.app.ui.dialog = Some(crate::state::Dialog::DeleteProfiles {
            group: false,
            name: "Gone Look".into(),
            usage: usage.clone().into(),
            album: usage.for_album > 0,
            library,
        });
        h.settle(SETTLE);
    };
    let label = "Create an album with the affected photos";
    let checkbox = |h: &Headless| {
        h.view
            .accesskit
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.role() == egui::accesskit::Role::CheckBox && n.label() == Some(label))
            .map(|(_, n)| n.toggled())
    };
    ask(&mut h, &crate::state::ProfileUsage { for_album: 0, ..usage.clone() });
    assert_eq!(checkbox(&h), None, "no album to offer");
    ask(&mut h, &usage);
    let said = crate::panels::profiles::usage_line(&usage).unwrap();
    assert!(has_text(&h, &said), "{said}: {:?}", h.painted_text());
    assert_eq!(checkbox(&h), Some(Some(egui::accesskit::Toggled::True)), "a named checkbox, ticked");
    go(&mut h, "ui.clickWidget", "check:profileDeleteAlbum");
    assert_eq!(checkbox(&h), Some(Some(egui::accesskit::Toggled::False)), "unticked");
    let albums = h.app.session.catalog.albums().count();
    go(&mut h, "ui.clickWidget", "button:dialogOk");
    assert!(h.app.ui.dialog.is_none() && h.app.session.profile_info("lut:gone").is_none(), "deleted");
    assert_eq!(h.app.session.catalog.albums().count(), albums, "no album when unticked");
}

#[test]
fn deleting_the_profile_mid_drag_ends_the_amount_drag() {
    use egui::{Event, Modifiers, PointerButton};
    let mut h = edit_view(false);
    import_gone_look(&mut h);
    let run = |h: &mut Headless, command: &str| {
        let r = h.request("engine.execute", json!({"command": command, "params": {"id": "lut:gone"}}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
    };
    run(&mut h, "develop.profile");
    let from = widget(&h, "slider:profile.amount").expect("Amount slider on screen").center();
    h.app.synthetic.push(Event::PointerMoved(from));
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    for i in 1..=4 {
        h.app.synthetic.push(Event::PointerMoved(from - egui::vec2(6.0 * i as f32, 0.0)));
    }
    h.settle(SETTLE);
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("profile.amount"));
    assert!(h.app.session.interaction.is_some(), "the drag began an interaction");
    // an automation client deletes the profile while the button is still held
    run(&mut h, "profile.deleteImported");
    assert!(widget(&h, "slider:profile.amount").is_none(), "the slider is gone");
    assert_eq!(h.app.ui.dragging_control, None, "the hidden slider's drag is over");
    assert!(h.app.session.interaction.is_none(), "and its interaction ended, not left open");
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.settle(SETTLE);
}

/// A photo that shows its starting look because the source at hand can't render its measured look says so in the Edit
/// panel, until another profile is chosen.
#[test]
fn the_edit_panel_says_when_a_look_cannot_be_rendered() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let id = app.session.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "a.raf".into() }, "a.raf", "RAF", 64, 48, "2026-12-22T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = "FUJIFILM X-T4".into();
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // (a source without its camera's colour, as a smart preview from an older version is)
    let source = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(64, 48));
    app.session.media.insert(id, lightcraft_engine::media::SourceLevel::Preview, source);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    for (command, params) in [("library.select", json!({"ids": [id.0]})), ("develop.profile", json!({"id": "look:x-t4/velvia"}))] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    assert!(h.app.session.missing_look(id).is_some());
    let notice = widget(&h, "profileNotice").expect("the notice is shown");
    assert!(notice.is_positive() && notice.right() <= h.size.x, "{notice:?}");
    let r = h.request("engine.execute", json!({"command": "develop.profile", "params": {"id": "lc.color"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(widget(&h, "profileNotice").is_none(), "another profile has nothing to say");
}

/// Where a look stands apart from its group it names its camera: a built-in profile can have the same plain name.
#[test]
fn a_look_apart_from_its_group_is_told_from_a_profile_of_the_same_name() {
    use crate::i18n::profile_label_alone;
    for look in lightcraft_engine::camera_looks::for_model("X-T4") {
        let label = profile_label_alone(&look.id, &look.name);
        assert!(label.starts_with(&look.name) && label.contains("X-T4"), "{label}");
        for p in lightcraft_engine::presets::PROFILES {
            assert_ne!(label, profile_label_alone(p.id, p.name), "{} and {}", look.id, p.id);
        }
    }
}

/// A look's texts go through the translations, and in English say what the engine says.
#[test]
fn a_looks_texts_are_translated() {
    use crate::i18n::{Locale, missing_look_text, profile_label, profile_label_alone, set_language, tr};
    use lightcraft_engine::camera_looks::{MissingLook, find};
    let look = find("look:x-t4/velvia").expect("the bundled X-T4 looks");
    for smart_preview in [true, false] {
        let missing = MissingLook { look, smart_preview };
        assert_eq!(missing_look_text(&missing), missing.to_string());
    }
    set_language(Locale::De);
    let vivid = tr("Vivid");
    let labels = (profile_label(&look.id, &look.name).to_string(), profile_label_alone(&look.id, &look.name).to_string());
    let text = missing_look_text(&MissingLook { look, smart_preview: true });
    set_language(Locale::En);
    assert_ne!(vivid, "Vivid", "the German catalog has the name");
    assert_eq!(labels, (vivid.to_string(), format!("{vivid} (X-T4)")));
    assert!(text.contains(vivid), "{text}");
}

/// Opens the profile dropdown on a raw from `camera`, hovers `hover` when given, and returns the widgets drawn.
fn profile_menu_on(camera: &str, hover: Option<&str>) -> Vec<String> {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let id = app.session.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "raw.RAF", "RAF", 6240, 4160, "2026-10-22T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = camera.into();
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    assert!(widget(&h, "menu-level:1").is_some(), "the profile menu is open");
    if let Some(w) = hover {
        go(&mut h, "ui.hoverWidget", w);
    }
    h.app.widgets.iter().map(|(w, _)| w.clone()).collect()
}

/// The dropdown lists the measured looks an X-T4 raw renders in their own submenu, and none for another camera's raw.
#[test]
fn an_x_t4_raw_lists_its_measured_looks() {
    let look = lightcraft_engine::camera_looks::find("look:x-t4/velvia").expect("the bundled X-T4 looks");
    let group = format!("profileMenu:lookGroupMenu:{}", look.group);
    let drawn = profile_menu_on("FUJIFILM X-T4", Some(&group));
    assert!(drawn.contains(&group), "an X-T4 raw's menu has the looks' submenu");
    assert!(drawn.contains(&format!("profileMenu:group:{}", look.id)), "the submenu lists the looks");
    let drawn = profile_menu_on("FUJIFILM X-T3", None);
    assert!(!drawn.iter().any(|w| w.starts_with("profileMenu:lookGroupMenu:")), "another camera's raw has none");
}
