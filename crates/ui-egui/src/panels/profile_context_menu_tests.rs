//! Right-click menu of the profile browser's tiles: favourites for every profile, rename and
//! delete for imported ones only.
use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

const CUBE: &str = "TITLE \"Ctx Look\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";

fn harness() -> (Harness<'static, LightcraftApp>, String) {
    let dir = {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        std::env::temp_dir().join(format!("lc-profile-ctx-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
    };
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("ctx.cube");
    std::fs::write(&file, CUBE).unwrap();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    app.install_framework(&ctx);
    let photo = app.session.visible_cloned()[0];
    app.run("library.select", json!({"ids": [photo.0], "active": photo.0})).unwrap();
    let r = app.run("profile.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let h = Harness::builder().with_context(ctx).with_size(vec2(360.0, 4000.0)).build_ui_state(
        move |ui, app: &mut LightcraftApp| {
            crate::widgets::take_registries(ui.ctx());
            app.hover_preview = None;
            let id = app.session.active().unwrap();
            egui::ScrollArea::vertical().show(ui, |ui| show_with_thumbnail(app, ui, id, |_, _, _, _, _, _| {}));
            (app.widgets, app.widget_hits) = crate::widgets::take_registries(ui.ctx());
        },
        app,
    );
    (h, id)
}

fn right_click(h: &mut Harness<'_, LightcraftApp>, widget: &str) {
    let rect = h.state().widgets.iter().find(|(id, _)| id == widget).unwrap_or_else(|| panic!("no widget {widget}")).1;
    let pos = rect.center();
    h.event(egui::Event::PointerMoved(pos));
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(if pressed { 1 } else { 3 });
    }
}

#[test]
fn imported_profile_tile_offers_rename_move_and_delete_but_a_built_in_one_only_the_favorite() {
    use egui::accesskit::Role;
    let (mut h, id) = harness();
    h.run_steps(3);
    right_click(&mut h, "profileCell:lc.cine.teal-amber");
    assert!(h.query_by_label("Add to Favorites").is_some());
    for entry in ["Rename…", "Move to Group", "Delete Profile"] {
        assert!(h.query_by_label(entry).is_none(), "built-in: {entry}");
    }
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    right_click(&mut h, &format!("profileCell:{id}"));
    for entry in ["Add to Favorites", "Rename…", "Move to Group", "Delete Profile"] {
        assert!(h.query_by_role_and_label(Role::MenuItem, entry).is_some(), "imported: {entry} is a named menu item");
    }
    h.get_by_label("Delete Profile").click();
    h.run_steps(3);
    assert!(h.state().session.profile_info(&id).is_none(), "deleted");
}

/// A measured camera look ships with the app: its menu offers the favourite and neither Rename… nor Delete Profile,
/// which the engine refuses for a profile that isn't imported.
#[test]
fn a_measured_look_offers_the_favorite_only() {
    let look = "look:x-t4/velvia";
    assert!(lightcraft_engine::camera_looks::find(look).is_some());
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    app.install_framework(&ctx);
    let tile = std::rc::Rc::new(std::cell::Cell::new(egui::Rect::NOTHING));
    let seen = tile.clone();
    let mut h = Harness::builder().with_context(ctx).with_size(vec2(360.0, 400.0)).build_ui_state(
        move |ui, app: &mut LightcraftApp| {
            let r = ui.allocate_response(vec2(120.0, 40.0), egui::Sense::click());
            seen.set(r.rect);
            profile_context_menu(app, ui, &r, look, "Vivid");
        },
        app,
    );
    h.run_steps(3);
    let pos = tile.get().center();
    h.event(egui::Event::PointerMoved(pos));
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(if pressed { 1 } else { 3 });
    }
    assert!(h.query_by_label("Add to Favorites").is_some(), "the menu is open");
    for entry in ["Rename…", "Move to Group", "Delete Profile"] {
        assert!(h.query_by_label(entry).is_none(), "{entry}");
    }
}

#[test]
fn rename_opens_the_prompt_for_the_profile() {
    let (mut h, id) = harness();
    h.run_steps(3);
    right_click(&mut h, &format!("profileCell:{id}"));
    h.get_by_label("Rename…").click();
    h.run_steps(3);
    assert!(matches!(&h.state().ui.dialog, Some(crate::state::Dialog::TextPrompt { command, params, .. })
        if command == "profile.renameImported" && params["id"] == id.as_str()));
}

#[test]
fn the_browser_header_has_an_import_button() {
    let (mut h, _) = harness();
    h.run_steps(3);
    let import = h.state().widgets.iter().find(|(id, _)| id == "icon:profilesImport").expect("import button").1;
    let back = h.state().widgets.iter().find(|(id, _)| id == "icon:profilesBack").expect("back button").1;
    assert!(import.left() > back.right(), "right of the back button");
    assert!(import.right() <= 360.0, "inside the panel");
}

#[test]
fn imported_group_header_offers_rename_and_delete_but_built_in_ones_do_not() {
    let (mut h, _) = harness();
    h.run_steps(3);
    right_click(&mut h, "profileGroup:Basic");
    assert!(h.query_by_label("Rename Group…").is_none());
    assert!(h.query_by_label("Delete Group…").is_none());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    right_click(&mut h, "profileGroup:lut:Imported");
    assert!(h.query_by_label("Rename Group…").is_some());
    h.get_by_label("Delete Group…").click();
    h.run_steps(3);
    assert!(
        matches!(&h.state().ui.dialog, Some(crate::state::Dialog::DeleteProfileGroup { group, ids, .. }) if group == "Imported" && ids.len() == 1)
    );
}

#[test]
fn group_delete_confirmation_refuses_a_group_that_changed_since_it_was_asked() {
    let (mut h, id) = harness();
    h.run_steps(3);
    right_click(&mut h, "profileGroup:lut:Imported");
    h.get_by_label("Delete Group…").click();
    h.run_steps(3);
    let dlg = h.state().ui.dialog.clone().expect("the question");
    // another profile joins the group while the question is open
    let other = lightcraft_engine::cmd::lut_profiles::LutProfile {
        digest: None,
        id: "lut:late".into(),
        name: "Late".into(),
        group: "Imported".into(),
        file: String::new(),
        look: None,
        imported_as: None,
    };
    h.state_mut().session.lut_profiles.push(other);
    assert!(crate::dialogs::confirm_dialog(h.state_mut(), &dlg).is_err());
    assert!(h.state().session.lut_profiles.iter().any(|p| p.id == id), "nothing was deleted");
}

#[test]
fn rename_group_prompts_with_the_group_and_new_group_moves_the_profile() {
    let (mut h, id) = harness();
    h.run_steps(3);
    right_click(&mut h, "profileGroup:lut:Imported");
    h.get_by_label("Rename Group…").click();
    h.run_steps(3);
    assert!(matches!(&h.state().ui.dialog, Some(crate::state::Dialog::TextPrompt { command, params, .. })
        if command == "profile.renameGroup" && params["group"] == "Imported"));
    h.state_mut().ui.dialog = None;
    h.run_steps(3);
    right_click(&mut h, &format!("profileCell:{id}"));
    h.get_by_label("Move to Group").click();
    h.run_steps(3);
    h.get_by_label("New Group…").click();
    h.run_steps(3);
    assert!(matches!(&h.state().ui.dialog, Some(crate::state::Dialog::TextPrompt { command, params, key, .. })
        if command == "profile.moveImported" && params["id"] == id.as_str() && key == "group"));
}

// ---- accessibility: names, roles and the keyboard path of the new controls

#[test]
fn the_import_button_is_a_named_button() {
    use egui::accesskit::Role;
    let (mut h, _) = harness();
    h.run_steps(3);
    assert!(h.query_by_role_and_label(Role::Button, "Import Profiles…").is_some());
}

#[test]
fn the_menu_opens_from_the_keyboard_and_escape_gives_the_focus_back() {
    let (mut h, id) = harness();
    h.run_steps(3);
    let tile = h.state().widgets.iter().find(|(w, _)| *w == format!("profileCell:{id}")).unwrap().1;
    // the tile takes the focus like any control; Shift+F10 opens its menu, Escape closes it
    h.get_by_label("Ctx Look").focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F10);
    h.run_steps(3);
    assert!(h.query_by_label("Rename…").is_some(), "Shift+F10 opens the menu on the focused tile {tile:?}");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("Rename…").is_none(), "Escape closes it");
    assert!(h.get_by_label("Ctx Look").is_focused(), "focus is back on the tile");
}

#[test]
fn the_group_menu_opens_from_the_keyboard_on_an_imported_group_only() {
    let (mut h, _) = harness();
    h.run_steps(3);
    h.get_by_label("Imported").focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F10);
    h.run_steps(3);
    assert!(h.query_by_label("Rename Group…").is_some() && h.query_by_label("Delete Group…").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("Rename Group…").is_none(), "Escape closes it");
    h.get_by_label("Basic").focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F10);
    h.run_steps(3);
    assert!(h.query_by_label("Rename Group…").is_none(), "a built-in group offers none");
}

#[test]
fn a_lut_can_move_to_a_group_that_contains_only_camera_profiles() {
    use egui::accesskit::Role;
    use lightcraft_engine::cmd::dcp_profiles::{DCP_GROUP, DcpEntry};

    let (mut h, id) = harness();
    h.state_mut().session.dcp_profiles.extend([("first", "Film Looks"), ("second", "Film Looks"), ("solo", "")].map(|(name, group)| DcpEntry {
        id: format!("dcp:{name}"),
        name: name.into(),
        camera_model: String::new(),
        file: String::new(),
        group: group.into(),
    }));
    h.run_steps(3);
    right_click(&mut h, &format!("profileCell:{id}"));
    h.get_by_label("Move to Group").click();
    h.run_steps(3);
    assert!(h.query_by_role_and_label(Role::MenuItem, DCP_GROUP).is_none());
    assert!(h.query_by_role_and_label(Role::MenuItem, "Imported").is_none());
    assert_eq!(h.query_all_by_label("Film Looks").count(), 1);
    h.get_by_role_and_label(Role::MenuItem, "Film Looks").click();
    h.run_steps(3);
    assert_eq!(h.state().session.profile_info(&id).map(|(_, g)| g), Some("Film Looks"));
}

#[test]
fn a_move_the_group_refuses_is_shown_to_the_user() {
    let (mut h, id) = harness();
    let name = h.state().session.profile_info(&id).map(|(n, _)| n.to_string()).unwrap();
    let twin = lightcraft_engine::cmd::lut_profiles::LutProfile {
        digest: None,
        id: "lut:twin".into(),
        name,
        group: "Other".into(),
        file: String::new(),
        look: None,
        imported_as: None,
    };
    h.state_mut().session.lut_profiles.push(twin);
    h.run_steps(3);
    right_click(&mut h, &format!("profileCell:{id}"));
    h.get_by_label("Move to Group").click();
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Other").click();
    h.run_steps(3);
    assert!(h.state().ui.toast.is_some(), "the refusal is told");
    assert_ne!(h.state().session.profile_info(&id).map(|(_, g)| g.to_string()).as_deref(), Some("Other"));
}

#[test]
fn a_group_rename_asked_in_another_library_renames_nothing() {
    let (mut h, id) = harness();
    h.run_steps(3);
    right_click(&mut h, "profileGroup:lut:Imported");
    h.get_by_label("Rename Group…").click();
    h.run_steps(3);
    let Some(crate::state::Dialog::TextPrompt { title, hint, command, params, key, .. }) = h.state().ui.dialog.clone() else { panic!("the prompt") };
    let asked = |library: u64, params: &serde_json::Value| {
        let mut params = params.clone();
        params["library"] = json!(library);
        crate::state::Dialog::TextPrompt {
            title: title.clone(),
            hint: hint.clone(),
            value: "Renamed".into(),
            command: command.clone(),
            params,
            key: key.clone(),
        }
    };
    let library = params["library"].as_u64().expect("the prompt records its library");
    let group_of = |h: &Harness<'_, LightcraftApp>| h.state().session.profile_info(&id).map(|(_, g)| g.to_string());
    assert!(crate::dialogs::confirm_dialog(h.state_mut(), &asked(library + 1, &params)).is_err());
    assert_eq!(group_of(&h).as_deref(), Some("Imported"), "another library: nothing renamed");
    crate::dialogs::confirm_dialog(h.state_mut(), &asked(library, &params)).unwrap();
    assert_eq!(group_of(&h).as_deref(), Some("Renamed"), "the same library: renamed");
}

#[test]
fn imported_group_order_puts_camera_profiles_last() {
    let fallback = lightcraft_engine::cmd::dcp_profiles::DCP_GROUP.to_string();
    let imported = vec![
        ("dcp:solo".into(), "Solo".into(), fallback.clone()),
        ("dcp:film".into(), "Film".into(), "Film Looks".into()),
        ("lut:warm".into(), "Warm".into(), "Warm".into()),
        ("dcp:film2".into(), "Film 2".into(), "Film Looks".into()),
    ];
    assert_eq!(super::imported_group_order(&imported), vec!["Film Looks", "Warm", fallback.as_str()]);
}
