//! Modal application dialogs block background input while retaining their own controls.

use crate::headless::Headless;
use crate::{LightcraftApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn demo(size: [f32; 2], ui: serde_json::Value) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, size, 1.0);
    let r = h.request("ui.set", ui, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    h
}

/// Application dialogs block the toolbar, including the gear that would reopen Copy Settings
/// and discard its choices. Their own controls work, and closing restores background input.
#[test]
fn modal_dialogs_block_background_clicks_and_preserve_choices() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let active = h.app.session.active().unwrap();
    let rating = h.app.session.catalog.photo(active).unwrap().rating;
    h.app.run("dialog.copySettings", json!({})).unwrap();
    // Also exercise the first frame of a newly opened dialog.
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, rating, "the dialog blocks background ratings");
    let r = h.request("ui.clickWidget", json!({"id": "copyGroup:none"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let choices = h.app.ui.dialog.clone();
    assert!(matches!(&choices, Some(crate::state::Dialog::CopySettings { groups }) if groups.is_empty()));
    let r = h.request("ui.clickWidget", json!({"id": "icon:copyGear"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.dialog, choices, "a background click cannot reopen the dialog and reset its choices");
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none());
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, 5, "closing restores toolbar input");
    // A different dialog uses the same barrier.
    h.app.run("app.settings", json!({})).unwrap();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, 5);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn modal_dialogs_block_background_shortcuts_and_keep_escape() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let active = h.app.session.active().unwrap();
    let rating = h.app.session.catalog.photo(active).unwrap().rating;
    h.app.run("dialog.copySettings", json!({})).unwrap();
    h.step();
    for key in ["5", "ArrowRight", "J"] {
        let r = h.request("ui.key", json!({"key": key}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, rating);
    assert_eq!(h.app.session.active(), Some(active));
    assert!(!h.app.ui.show_clipping.any());
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none());
    let r = h.request("ui.key", json!({"key": "5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, 5, "closing restores shortcuts");
}

/// Settings → Close a dialog by clicking outside it: a click on the backdrop closes the dialog
/// like Esc, without reaching the panels below; a click inside it, or a drag that ends outside, keeps it.
#[test]
fn a_click_outside_closes_the_dialog_when_settings_allow_it() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let active = h.app.session.active().unwrap();
    let rating = h.app.session.catalog.photo(active).unwrap().rating;
    h.app.run("dialog.copySettings", json!({})).unwrap();
    h.step();
    // off by default: the background click is blocked and the dialog stays
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_some(), "a stray click keeps the dialog unless Settings say otherwise");
    h.app.ui.settings.close_dialogs_outside = true;
    let r = h.request("ui.clickWidget", json!({"id": "copyGroup:none"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_some(), "a click inside the dialog keeps it");
    let window = h.app.widgets.iter().find(|(id, _)| id == "dialog:window").map(|(_, r)| *r).unwrap();
    let r = h.request("ui.drag", json!({"x": window.center().x, "y": window.center().y, "toX": 10.0, "toY": 10.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_some(), "a drag that ends outside the dialog keeps it");
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none(), "a click on the backdrop closes the dialog");
    assert_eq!(h.app.session.catalog.photo(active).unwrap().rating, rating, "the click doesn't reach the panel below");
    // the click that opens a dialog lands outside its window; a quick one on a slow frame arrives
    // pressed and released in that one frame
    let gear = h.app.widgets.iter().find(|(id, _)| id == "icon:copyGear").map(|(_, r)| r.center()).unwrap();
    let press = |pressed| egui::Event::PointerButton { pos: gear, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(gear), press(true), press(false)]);
    h.step();
    h.step();
    assert!(h.app.ui.dialog.is_some(), "the click that opens a dialog doesn't close it");
    let r = h.request("ui.clickWidget", json!({"id": "star:bottom:5"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none(), "the next click on the backdrop does");
}

/// A drag that starts on the confirm button, travels past egui's click distance and comes back is not a click, even
/// when the press and the release both land on the button in one pass: the footer must not confirm it. A host's
/// one-pass click (press and release on the button, no travel between) still confirms.
#[test]
fn a_drag_that_ends_back_on_the_confirm_button_does_not_confirm() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let active = h.app.session.active().unwrap();
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [active.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let asking = Some(crate::state::Dialog::ConfirmDelete { count: 1 });
    assert_eq!(h.app.ui.dialog, asking, "Delete asks before moving photos to Recently Deleted");
    let ok = h.app.widgets.iter().find(|(id, _)| id == "button:dialogOk").map(|(_, rect)| *rect).expect("the Delete button");
    let at = ok.center();
    let away = egui::pos2(at.x, at.y - 60.0);
    let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    // one pass: press on Delete, drag well past egui's click distance and back, release on Delete
    h.events.extend([
        egui::Event::PointerMoved(at),
        press(at, true),
        egui::Event::PointerMoved(away),
        egui::Event::PointerMoved(at),
        press(at, false),
    ]);
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, asking, "a drag that ends back on Delete is not a click");
    assert!(!h.app.session.catalog.photo(active).unwrap().deleted, "the photo stays in the library");
    // the host's one-pass click still confirms
    h.events.extend([press(at, true), press(at, false)]);
    h.step();
    h.step();
    assert!(h.app.session.catalog.photo(active).unwrap().deleted, "a click moves it to Recently Deleted");
}

/// With a dropdown open in the dialog, a click on the backdrop only closes the dropdown, even when
/// it arrives pressed and released in one frame (the dropdown closes while the dialog is drawn).
#[test]
fn a_click_outside_an_open_dropdown_keeps_the_dialog() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    h.app.ui.settings.close_dialogs_outside = true;
    h.app.run("dialog.export", json!({})).unwrap();
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "combo:exportPreset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    // (the dropdown is a framework menu above the framework dialog)
    assert!(crate::dialogs::popup_open(&h.view.ctx), "the preset dropdown is open");
    let at = egui::pos2(10.0, 990.0);
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(at), press(true), press(false)]);
    h.step();
    h.step();
    assert!(!crate::dialogs::popup_open(&h.view.ctx), "the click closes the dropdown");
    assert!(h.app.ui.dialog.is_some(), "but not the dialog");
}

#[test]
fn export_subfolder_variable_dropdown() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    h.app.run("dialog.export", json!({})).unwrap();
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "combo:exportSubfolderTags"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(crate::dialogs::popup_open(&h.view.ctx), "the subfolder tags dropdown is open");

    // Read the production Export dialog's tree, not an unrelated legacy combo fixture.
    h.view.ctx.enable_accesskit();
    let ctx = h.view.ctx.clone();
    // This inspection pass does not advance the harness clock; the next step uses this same time.
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0))),
        time: Some(h.time()),
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| h.app.ui(ui));
    out.textures_delta.clear();
    let update = out.platform_output.accesskit_update.expect("AccessKit update produced");
    let has_combo = update.nodes.iter().any(|(_, n)| format!("{:?}", n.role()) == "ComboBox" && n.label().unwrap_or_default() == "Insert variable");
    assert!(has_combo, "production ComboBox has localized accessible name 'Insert variable'");

    // Escape dismisses only the picker; Enter then chooses its first variable.
    assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
    h.step();
    h.step();
    assert!(!crate::dialogs::popup_open(&h.view.ctx));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Export { .. })));
    let r = h.request("ui.clickWidget", json!({"id": "combo:exportSubfolderTags"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(crate::dialogs::popup_open(&h.view.ctx));
    assert_eq!(h.request("ui.key", json!({"key": "Enter"}), T)["ok"], true);
    h.step();
    h.step();
    let Some(crate::state::Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("export dialog remains open") };
    assert!(opts.subfolder.contains("{album}"), "Enter inserts the first variable through the production picker");

    // Test text insertion and cursor behavior for subfolder field
    let subfolder_id = crate::text_field::id("field:exportSubfolder");
    let text_part = crate::text_field::text_id(subfolder_id);
    let mut text = String::from("prefix_suffix");
    // Place cursor at index 7 (after "prefix_")
    let mut state = egui::text_edit::TextEditState::default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(7))));
    state.store(&h.view.ctx, text_part);

    // Insert {date} at non-terminal cursor
    crate::import::insert_at_cursor(&h.view.ctx, subfolder_id, &mut text, "{date}");
    assert_eq!(text, "prefix_{date}suffix");
    let loaded = egui::text_edit::TextEditState::load(&h.view.ctx, text_part).unwrap();
    assert_eq!(loaded.cursor.char_range().unwrap().primary.index.0, 7 + "{date}".chars().count());

    // Replace selected range with {album}
    let mut state = egui::text_edit::TextEditState::default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(7), egui::text::CCursor::new(7 + "{date}".chars().count()))));
    state.store(&h.view.ctx, text_part);
    crate::import::insert_at_cursor(&h.view.ctx, subfolder_id, &mut text, "{album}");
    assert_eq!(text, "prefix_{album}suffix");
    let loaded = egui::text_edit::TextEditState::load(&h.view.ctx, text_part).unwrap();
    assert_eq!(loaded.cursor.char_range().unwrap().primary.index.0, 7 + "{album}".chars().count());

    // Replace selection with {hour}
    let mut state = egui::text_edit::TextEditState::default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(7), egui::text::CCursor::new(7 + "{album}".chars().count()))));
    state.store(&h.view.ctx, text_part);
    crate::import::insert_at_cursor(&h.view.ctx, subfolder_id, &mut text, "{hour}");
    assert_eq!(text, "prefix_{hour}suffix");
}

#[test]
fn export_subfolder_capture_date_entry_and_preview() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    h.app.run("dialog.export", json!({})).unwrap();
    h.step();
    h.step();
    let has = |h: &crate::headless::Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(!has(&h, "label:exportSubfolderPreview"), "no preview when subfolder is empty");

    // Open the Insert… picker and arrow down past {album}, {date}, {hour} to {date:%Y}.
    // ArrowDown must only move the highlight without inserting intermediate variables.
    assert_eq!(h.request("ui.clickWidget", json!({"id": "combo:exportSubfolderTags"}), T)["ok"], true);
    h.step();
    for _ in 0..3 {
        assert_eq!(h.request("ui.key", json!({"key": "ArrowDown"}), T)["ok"], true);
        h.step();
    }
    assert_eq!(h.request("ui.key", json!({"key": "Enter"}), T)["ok"], true);
    h.step();
    h.step();
    let Some(crate::state::Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("export dialog remains open") };
    assert_eq!(opts.subfolder, "{date:%Y}");
    assert!(has(&h, "label:exportSubfolderPreview"), "preview appears when subfolder has a token");
}

#[test]
fn export_subfolder_preview_follows_grid_order_and_is_live() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "photoGrid"}));
    let visible = h.app.session.visible_shared().1;
    assert!(visible.len() >= 2, "demo catalog has at least two visible photos");
    let (first_in_grid, second_in_grid) = (visible[0], visible[1]);
    // Give both photos distinct ratings so the preview identifies which one it chose.
    h.app.run("photo.rate", json!({"rating": 5, "ids": [first_in_grid.0]})).unwrap();
    h.app.run("photo.rate", json!({"rating": 1, "ids": [second_in_grid.0]})).unwrap();
    // Select in reverse grid order: second photo first, then first photo.
    h.app.session.selection.ids = vec![second_in_grid, first_in_grid];
    h.app.session.selection.active = Some(second_in_grid);

    h.app.run("dialog.export", json!({})).unwrap();
    if let Some(crate::state::Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.subfolder = "rated-{rating}".into();
    }
    h.step();
    h.step();

    let painted = h.painted_text().join("\n");
    assert!(painted.contains("Example: rated-5"), "preview must use first photo in grid/export order, got:\n{painted}");
    assert!(!painted.contains("Example: rated-1"), "preview must not use selection-order photo");

    // Verify the preview label is exposed as a polite live region.
    let ctx = h.view.ctx.clone();
    ctx.enable_accesskit();
    let raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, Vec::new());
    let app = &mut h.app;
    let mut out = ctx.run_ui(raw, |ui| {
        app.logic(ui.ctx());
        app.ui(ui);
    });
    let tree = out.platform_output.accesskit_update.take().expect("an accessibility tree");
    let is_live_preview = tree
        .nodes
        .iter()
        .any(|(_, n)| n.live() == Some(egui::accesskit::Live::Polite) && n.label().or(n.value()).is_some_and(|l| l.contains("Example: rated-5")));
    assert!(is_live_preview, "subfolder preview must be announced via a polite live region");
}

#[test]
fn modal_dialogs_close_background_menus() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let r = h.request("ui.clickWidget", json!({"id": "menu:Photo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    // (the menu bar's menus are framework popups)
    assert!(crate::dialogs::popup_open(&h.view.ctx));
    h.app.run("dialog.copySettings", json!({})).unwrap();
    h.step();
    assert!(!crate::dialogs::popup_open(&h.view.ctx), "background menus cannot remain above the modal window");
}

/// The Create Preset name box is a `dialog_field` registered under `field:presetName`: Esc
/// restores the name from before the edit and cancels the dialog, and Return keeps it and
/// creates the preset. Drawn as a plain `egui::TextEdit` in `widgets::named` (the bug), the box
/// is never focused under that id, so typing never lands, Esc does not restore, and Return does
/// not confirm.
#[test]
fn create_preset_name_box_restores_on_escape_and_keeps_its_text_on_return() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    h.app.run("dialog.createPreset", json!({})).unwrap();
    h.step(); // the dialog opens and its name field takes the focus
    let r = h.request("ui.text", json!({"text": "My Preset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let preset_name = |h: &Headless| match &h.app.ui.dialog {
        Some(crate::state::Dialog::CreatePreset { name, .. }) => Some(name.clone()),
        _ => None,
    };
    assert_eq!(preset_name(&h), Some("My Preset".to_string()), "the typed text is in the name box");
    // Esc gives back the name from before the edit and cancels the dialog
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none(), "escape cancels the dialog");
    h.app.run("dialog.createPreset", json!({})).unwrap();
    h.step();
    assert_eq!(preset_name(&h), Some(String::new()), "the name is back to what it was before the edit");
    let r = h.request("ui.text", json!({"text": "My Preset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // Return keeps the text and creates the preset with it
    let r = h.request("ui.key", json!({"key": "return"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.dialog.is_none(), "return confirms the dialog and closes it");
    let preset = h.app.session.presets.iter().find(|p| p.name == "My Preset").expect("the preset was created with the typed name");
    assert_eq!(preset.group, "User Presets", "the preset stays in the dialog's group");
}
