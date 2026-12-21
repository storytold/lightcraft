//! Accessibility audit: walks the AccessKit tree egui exposes to screen readers (VoiceOver,
//! Narrator, AT-SPI) in each main view and Develop tool, headless, and fails on an interactive
//! node with no name, a slider without its value and range, or a canvas tool no key can reach.
use egui::accesskit::Role;
use egui::vec2;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use lightcraft_ui_egui::{
    LightcraftApp, Services,
    state::{RightPanel, ViewMode},
};

fn harness(view: ViewMode, right: RightPanel) -> Harness<'static, LightcraftApp> {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    // a headless host never gains the first-run tour: its modal would take the Tab focus under test
    app.headless_host = true;
    app.ui.left_panel = true;
    app.ui.view = view;
    app.ui.right = right;
    // as the app opens Remove (`panel.remove`): with a brush, so its canvas offers the New spot stop
    if right == RightPanel::Remove {
        app.ui.tool = "remove".into();
    }
    // Crop with its Manual Adjustments fold open, so Tab has every row to walk, the offsets last
    if right == RightPanel::Crop {
        app.ui.crop_manual_open = true;
    }
    // the framework runtime routes keys and AccessKit actions; it installs before the first pass, as the app's host does
    let mut builder = Harness::builder()
        .with_size(vec2(1500.0, 950.0))
        .with_context_setup(|ctx| LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()).install_framework(ctx));
    // text such as "▸" in the Reference view's hint has its glyph only in the craft-fonts faces (releases
    // always have them): without them it is drawn as a box, which this audit of names doesn't need
    if lightcraft_engine::CRAFT_FONTS.is_empty() {
        builder = builder.allow_missing_glyphs();
    }
    let mut h = builder.build_ui_state(
        |ui, app: &mut LightcraftApp| {
            app.logic(&ui.ctx().clone());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(10);
    h
}

/// Tab reaches the magnifier's real focus stop; Enter toggles it without losing focus or changing view.
#[test]
fn zoom_tool_keyboard_activation_keeps_real_focus_and_pressed_state() {
    use egui::accesskit::Toggled;

    let mut h = harness(ViewMode::Detail, RightPanel::None);
    h.state_mut().ui.left_panel = false;
    h.state_mut().ui.filmstrip = false;
    h.state_mut().ui.language = lightcraft_ui_egui::i18n::Locale::Fr;
    h.run_steps(3);
    let name = lightcraft_ui_egui::i18n::tr("Zoom Tool").to_owned();
    let focused = |h: &Harness<'_, LightcraftApp>| {
        h.root()
            .children_recursive()
            .map(|node| node.accesskit_node())
            .any(|node| node.role() == Role::Button && node.label().as_deref() == Some(name.as_str()) && node.is_focused())
    };
    for _ in 0..128 {
        if focused(&h) {
            break;
        }
        h.key_press(egui::Key::Tab);
        h.run_steps(1);
    }
    assert!(focused(&h), "Tab must reach the named Zoom Tool button, not only a painted highlight");
    for key in [egui::Key::Enter, egui::Key::Space] {
        for selected in [true, false] {
            let zoom = h.state().ui.zoom;
            h.key_press(key);
            h.run_steps(2);
            assert_eq!(h.state().ui.tool == "zoom", selected);
            assert_eq!(h.state().ui.view, ViewMode::Detail);
            assert_eq!(h.state().ui.zoom, zoom, "the focused button owns Space, not the view's zoom shortcut");
            assert!(focused(&h), "selecting and putting down the tool keeps keyboard focus on its button");
            let pressed = h
                .root()
                .children_recursive()
                .map(|node| node.accesskit_node())
                .find(|node| node.role() == Role::Button && node.label().as_deref() == Some(name.as_str()))
                .and_then(|node| node.toggled());
            assert_eq!(pressed, Some(if selected { Toggled::True } else { Toggled::False }));
        }
    }
}

fn interactive(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::Slider
            | Role::SpinButton
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::ComboBox
            | Role::EditableComboBox
            | Role::Tab
            | Role::Link
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
    )
}

/// Every problem found in the harness's current tree, one line each.
fn audit(h: &Harness<'_, LightcraftApp>, place: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut count = 0;
    for node in h.root().children_recursive() {
        let n = node.accesskit_node();
        let role = n.role();
        // egui's own scroll bars are announced by their role, as native ones are
        if role == Role::ScrollBar {
            continue;
        }
        // a widget that takes the focus or a click is interactive whatever its role
        let acts = |a| n.data().supports_action(a);
        if !interactive(role) && !acts(egui::accesskit::Action::Focus) && !acts(egui::accesskit::Action::Click) {
            continue;
        }
        count += 1;
        // a node the framework hides is not presented: its text widget's egui node folds into the field's own node,
        // which carries the name
        if n.is_hidden() {
            continue;
        }
        let name = n.label().unwrap_or_default();
        let name = if name.trim().is_empty() { n.value().unwrap_or_default() } else { name };
        if name.trim().is_empty() {
            problems.push(format!("{place}: unnamed {role:?} at {:?}", n.bounding_box()));
        }
        if role == Role::Slider && (n.numeric_value().is_none() || n.min_numeric_value().is_none() || n.max_numeric_value().is_none()) {
            problems.push(format!("{place}: slider {name:?} lacks value/range"));
        }
    }
    assert!(count > 5, "{place}: the tree has interactive nodes ({count})");
    problems
}

#[test]
fn every_interactive_node_has_a_name_in_every_view_and_tool() {
    // said once per audit, not once per harness
    if lightcraft_engine::CRAFT_FONTS.is_empty() {
        lightcraft_testkit::skip!(Fonts, "built without CRAFT_FONTS_DIR: glyphs only craft-fonts has are drawn as boxes, not checked");
    }
    let mut problems = Vec::new();
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid, ViewMode::Detail, ViewMode::Compare, ViewMode::Survey, ViewMode::Reference] {
        let h = harness(view, RightPanel::None);
        problems.extend(audit(&h, &format!("{view:?}")));
    }
    for right in [
        RightPanel::Edit,
        RightPanel::Profiles,
        RightPanel::Crop,
        RightPanel::Remove,
        RightPanel::Masking,
        RightPanel::RedEye,
        RightPanel::Versions,
        RightPanel::Activity,
        RightPanel::Keywords,
        RightPanel::Info,
    ] {
        let h = harness(ViewMode::Detail, right);
        problems.extend(audit(&h, &format!("Detail/{right:?}")));
    }
    // the dialogs: each a window with a title, every control in it named
    for dialog in [
        "dialog.export",
        "dialog.copySettings",
        "dialog.pasteSettings",
        "dialog.createPreset",
        "dialog.rename",
        "dialog.newAlbum",
        "dialog.newSmartAlbum",
        "dialog.captureTime",
        "dialog.labelNames",
        "dialog.allMetadata",
        "dialog.saveMetadataPreset",
        "dialog.autoStack",
        "dialog.contactSheet",
    ] {
        let mut h = harness(ViewMode::PhotoGrid, RightPanel::None);
        if let Err(e) = h.state_mut().run(dialog, serde_json::json!({})) {
            problems.push(format!("{dialog}: does not open ({e})"));
            continue;
        }
        h.run_steps(6);
        problems.extend(audit(&h, dialog));
        let is_window = |role| matches!(role, Role::Window | Role::Dialog | Role::AlertDialog);
        let windows = h.root().children_recursive().map(|n| n.accesskit_node()).filter(|n| is_window(n.role())).count();
        let untitled = h
            .root()
            .children_recursive()
            .map(|n| n.accesskit_node())
            .filter(|n| is_window(n.role()) && n.label().unwrap_or_default().trim().is_empty())
            .count();
        if untitled > 0 {
            problems.push(format!("{dialog}: {untitled} of {windows} windows have no title"));
        }
    }
    problems.sort();
    problems.dedup();
    assert!(problems.is_empty(), "{} accessibility problems:\n{}", problems.len(), problems.join("\n"));
}

/// Toggling a saved no-match album by keyboard keeps focus on the checkbox and updates one live result node.
#[test]
fn smart_rules_match_preview_is_live_after_keyboard_toggle() {
    use egui::accesskit::Live;
    use serde_json::json;

    const TOGGLE: &str = "Allow saved rules to match photos";
    const ZERO: &str = "Only 0 photos";
    const ONE: &str = "1 photo match · updates automatically as photos change";

    let mut h = harness(ViewMode::PhotoGrid, RightPanel::None);
    let app = h.state_mut();
    let ids: Vec<u64> = app.session.catalog.photos().map(|photo| photo.id.0).collect();
    app.session.execute("photo.rate", &json!({"ids": ids, "rating": 0})).unwrap();
    app.session.execute("photo.rate", &json!({"ids": [ids[0]], "rating": 1})).unwrap();
    let album = app.session.execute("album.createSmart", &json!({"name": "Empty view", "rules": {"onlyNone": true, "rating": 1}})).unwrap();
    app.run("dialog.smartAlbum", json!({"id": album["id"]})).unwrap();
    h.run_steps(6);

    let focused = |h: &Harness<'_, LightcraftApp>| {
        h.root()
            .children_recursive()
            .map(|n| n.accesskit_node())
            .any(|n| n.is_focused() && n.role() == Role::CheckBox && n.label().as_deref() == Some(TOGGLE))
    };
    let status_id = |h: &Harness<'_, LightcraftApp>, text: &str| {
        let nodes: Vec<_> = h
            .root()
            .children_recursive()
            .map(|n| n.accesskit_node())
            .filter(|n| n.live() == Live::Polite && (n.label().as_deref() == Some(text) || n.value().as_deref() == Some(text)))
            .map(|n| n.id())
            .collect();
        assert_eq!(nodes.len(), 1, "one live preview matching {text:?}");
        nodes[0]
    };
    let zero = status_id(&h, ZERO);
    for _ in 0..24 {
        if focused(&h) {
            break;
        }
        h.key_press(egui::Key::Tab);
        h.run_steps(1);
    }
    assert!(focused(&h), "Tab reaches the edit-album checkbox");
    h.key_press(egui::Key::Space);
    h.run_steps(3);
    assert!(focused(&h), "updating the count does not steal focus");
    assert_eq!(status_id(&h, ONE), zero, "the live node's text changes without replacing the node");
    h.run_steps(3);
    assert_eq!(status_id(&h, ONE), zero, "idle redraws keep the same live node and text");
    h.key_press(egui::Key::Space);
    h.run_steps(3);
    assert!(focused(&h));
    assert_eq!(status_id(&h, ZERO), zero, "toggling off announces the zero result on the same node");
}

fn slider_value(h: &Harness<'_, LightcraftApp>, name: &str) -> Option<f64> {
    h.root()
        .children_recursive()
        .map(|n| n.accesskit_node())
        .find(|n| n.role() == Role::Slider && n.label().as_deref() == Some(name))
        .and_then(|n| n.numeric_value())
}

/// A screen reader's Increment on a develop slider moves it one step, as an arrow key does.
#[test]
fn screen_reader_increment_moves_a_slider() {
    let mut h = harness(ViewMode::Detail, RightPanel::Edit);
    let before = slider_value(&h, "Exposure").expect("Exposure is in the tree");
    let target = h
        .root()
        .children_recursive()
        .find(|n| n.accesskit_node().role() == Role::Slider && n.accesskit_node().label().as_deref() == Some("Exposure"))
        .unwrap()
        .accesskit_node()
        .locate();
    h.event(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Increment,
        target_node: target.0,
        target_tree: target.1,
        data: None,
    }));
    h.run_steps(4);
    let after = slider_value(&h, "Exposure").unwrap();
    assert!(after > before, "{before} -> {after}");
}

/// A keyboard user can replace an unavailable saved version, including when the new version has the same model ID.
#[test]
fn keyboard_can_replace_the_unavailable_denoiser_for_one_photo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use serde_json::json;

    const ID: &str = "night-landscape";
    const NAME: &str = "NightLandscapeHighISOSmoothingForFullFrameCamerasWithFineDetailPreservation";
    let root = std::env::temp_dir().join(format!("lc-ui-denoise-method-{}", std::process::id()));
    let model_dir = root.join("models").join(ID);
    std::fs::create_dir_all(&model_dir).unwrap();
    let onnx = lightcraft_denoise::synthetic::smoothing_onnx();
    let sha256 = lightcraft_denoise::hash::sha256_hex(&onnx);
    std::fs::write(model_dir.join("model.onnx"), onnx).unwrap();
    std::fs::write(model_dir.join("installed.json"), json!({"sha256": sha256}).to_string()).unwrap();
    let install_version = |version: &str| {
        let manifest =
            json!({"id": ID, "name": NAME, "version": version, "domain": "bayerToRgb", "tile": 64, "overlap": 16, "gain": {"kind": "none"}});
        std::fs::write(model_dir.join("denoise-model.json"), manifest.to_string()).unwrap();
    };
    install_version("1");
    let mut session = lightcraft_engine::Session::new();
    session.set_denoise_models_dir(Some(root.join("models")));
    let photos = [PhotoId(1), PhotoId(2)];
    for id in photos {
        let name = format!("IMG_{}.dng", id.0);
        let mut photo =
            Photo::new(id, Source::File { path: root.join(&name).to_string_lossy().into_owned() }, &name, "DNG", 6000, 4000, "2026-10-01T00:00:00");
        photo.kind = MediaKind::Raw;
        session.commit("Test photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [photos[0].0]})).unwrap();
    session.execute("denoise.photo.model", &json!({"id": photos[0].0, "model": ID})).unwrap();
    install_version("2");
    session.set_denoise_models_dir(Some(root.join("models")));

    let mut app = LightcraftApp::new(session, Services::default());
    app.headless_host = true;
    app.ui.language = lightcraft_ui_egui::i18n::Locale::En;
    app.ui.view = ViewMode::Detail;
    app.ui.right = RightPanel::Edit;
    app.ui.right_width = lightcraft_ui_egui::state::RIGHT_WIDTH.min;
    app.ui.open_sections = vec!["detail".into()];
    let mut builder = Harness::builder()
        .with_size(vec2(1000.0, 900.0))
        .with_context_setup(|ctx| LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()).install_framework(ctx));
    if lightcraft_engine::CRAFT_FONTS.is_empty() {
        builder = builder.allow_missing_glyphs();
    }
    let mut h = builder.build_ui_state(
        |ui, app: &mut LightcraftApp| {
            app.logic(&ui.ctx().clone());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(8);
    let combo = h.get_by_role_and_label(Role::ComboBox, "Denoise Method");
    assert!(combo.value().is_some_and(|value| value.contains(NAME) && value.contains("(1)") && value.contains("unavailable")));
    combo.focus();
    h.run_steps(2);
    assert!(h.get_by_role_and_label(Role::ComboBox, "Denoise Method").is_focused());
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    assert_eq!(h.get_by_role_and_label(Role::ComboBox, "Denoise Method").accesskit_node().data().is_expanded(), Some(true));
    let replacement = format!("{NAME} (2)");
    let alias = format!("denoise:method:{ID}");
    let (_, hit) = h.state().widget_hits.iter().find(|(name, _)| name == &alias).expect("the mounted replacement has its automation alias");
    assert!(hit.interact_rect.is_positive(), "the alias targets the clickable popup row");
    assert!(h.state().widget_hits.iter().any(|(name, _)| name == "denoise:method:builtin"));
    h.key_press(egui::Key::Escape);
    h.run_steps(4);
    let combo = h.get_by_role_and_label(Role::ComboBox, "Denoise Method");
    assert!(combo.is_focused());
    assert_eq!(combo.accesskit_node().data().is_expanded(), Some(false));
    assert!(!h.state().widget_hits.iter().any(|(name, _)| name == &alias), "a closing popup is no longer an automation target");
    assert_eq!(h.state().session.develop_of(photos[0]).unwrap().enhance.denoise_model.as_ref().unwrap().version, "1");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    let option = h.get_by_role_and_label(Role::ListBoxOption, &replacement);
    assert_eq!(option.accesskit_node().data().is_selected(), Some(false));
    // SDK Select keeps focus on its named anchor and routes the arrow to its list. The lead
    // is announced as the combo's preview value, but it does not change the photo until Enter.
    h.key_down(egui::Key::ArrowDown);
    h.step();
    h.key_up(egui::Key::ArrowDown);
    h.run_steps(3);
    let combo = h.get_by_role_and_label(Role::ComboBox, "Denoise Method");
    assert!(combo.is_focused());
    assert_eq!(combo.value().as_deref(), Some(replacement.as_str()));
    assert_eq!(h.state().session.develop_of(photos[0]).unwrap().enhance.denoise_model.as_ref().unwrap().version, "1");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    let combo = h.get_by_role_and_label(Role::ComboBox, "Denoise Method");
    assert!(combo.is_focused() && combo.value().as_deref() == Some(replacement.as_str()));
    let after = h.state().session.develop_of(photos[0]).unwrap();
    assert_eq!(after.enhance.denoise_model.as_ref().unwrap().version, "2");
    assert!(!after.enhance.denoise_enabled(), "choosing a method leaves the off switch alone");
    h.state_mut().run("library.select", json!({"ids": [photos[1].0]})).unwrap();
    h.run_steps(4);
    assert_eq!(h.get_by_role_and_label(Role::ComboBox, "Denoise Method").value().as_deref(), Some("Built-in"));
    assert!(h.state().session.develop_of(photos[1]).unwrap().enhance.denoise_model.is_none());

    h.get_by_role_and_label(Role::ComboBox, "Denoise Method").focus();
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    let (_, hit) = h.state().widget_hits.iter().find(|(name, _)| name == &alias).expect("the second photo has its own mounted option");
    let at = hit.interact_rect.center();
    assert_eq!(h.ctx.layer_id_at(at), Some(hit.layer_id), "the alias sits in the live popup, not the underlying panel");
    h.hover_at(at);
    h.drag_at(at);
    h.step();
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(4);
    let pointer_pick = h.state().session.develop_of(photos[1]).unwrap();
    assert_eq!(pointer_pick.enhance.denoise_model.as_ref().unwrap().version, "2");
    assert!(!pointer_pick.enhance.denoise_enabled());
    assert!(!h.state().widget_hits.iter().any(|(name, _)| name == &alias), "the pointer pick closes the option list");
    drop(h);
    std::fs::remove_dir_all(root).unwrap();
}

/// The canvas tools' settings (crop angle and offsets, spot size, mask amount) are reachable with
/// Tab alone, and the arrow keys then adjust them.
#[test]
fn canvas_tool_sliders_are_reachable_with_tab() {
    for right in [RightPanel::Crop, RightPanel::Remove] {
        let mut h = harness(ViewMode::Detail, right);
        let mut reached = None;
        for _ in 0..300 {
            h.key_press(egui::Key::Tab);
            h.run_steps(1);
            let focused = h.root().children_recursive().map(|n| n.accesskit_node()).find(|n| n.is_focused() && n.role() == Role::Slider);
            if let Some(n) = focused {
                reached = Some((n.label().unwrap_or_default(), n.numeric_value()));
                break;
            }
        }
        let (name, before) = reached.unwrap_or_else(|| panic!("{right:?}: no slider takes the focus with Tab"));
        h.key_press(egui::Key::ArrowUp);
        h.run_steps(4);
        let after = slider_value(&h, &name);
        assert_ne!(before, after, "{right:?}: ArrowUp on the Tab-focused {name:?}");
    }
}

/// The canvas handles are in the tree by name, with their position as the value.
#[test]
fn canvas_handles_are_named_with_their_position() {
    let h = harness(ViewMode::Detail, RightPanel::Crop);
    let found: Vec<(String, String)> = h
        .root()
        .children_recursive()
        .map(|n| n.accesskit_node())
        .filter(|n| n.role() == Role::Button)
        .map(|n| (n.label().unwrap_or_default(), n.value().unwrap_or_default()))
        .collect();
    for name in ["Crop top-left corner", "Crop right edge", "Crop box"] {
        assert!(found.iter().any(|(l, v)| l == name && v.contains('%')), "{name}: {found:?}");
    }
    let h = harness(ViewMode::Detail, RightPanel::Remove);
    assert!(h.root().children_recursive().any(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("New spot"))));
}

/// Tab walks each right panel from top to bottom, and can leave Crop at its last row.
#[test]
fn tab_walks_the_right_panels_top_to_bottom() {
    for right in [RightPanel::Edit, RightPanel::Crop, RightPanel::Remove, RightPanel::Masking] {
        let mut h = harness(ViewMode::Detail, right);
        let mut visited = std::collections::HashSet::new();
        let mut seen: Vec<(String, f32)> = Vec::new();
        let mut left_crop = false;
        for _ in 0..120 {
            h.key_press(egui::Key::Tab);
            h.run_steps(1);
            let Some(focused) = h.root().children_recursive().find(|n| n.is_focused()) else { continue };
            // Filmstrip cells can extend beyond their clip and into the same x range as Tools.
            let in_tools = std::iter::successors(focused.parent(), |n| n.parent()).any(|n| {
                let n = n.accesskit_node();
                n.role() == Role::Complementary && n.label().as_deref() == Some("Tools")
            });
            if !in_tools {
                left_crop |= seen.last().is_some_and(|(name, _)| name == "Offset Y");
                continue;
            }
            let n = focused.accesskit_node();
            let Some(b) = n.bounding_box() else { continue };
            if !visited.insert(n.locate()) {
                break;
            }
            seen.push((n.label().unwrap_or_default(), b.y0 as f32));
        }
        assert!(seen.len() > 3, "{right:?}: Tab reaches the panel: {seen:?}");
        for w in seen.windows(2) {
            assert!(w[1].1 >= w[0].1 - 30.0, "{right:?}: Tab jumps up from {:?} to {:?}\n{seen:?}", w[0], w[1]);
        }
        if right == RightPanel::Crop {
            assert!(
                seen.windows(4).any(|w| w.iter().map(|(name, _)| name.as_str()).eq(["Offset X value", "Offset X", "Offset Y value", "Offset Y"])),
                "Crop: Tab walks both offset rows and their sliders in order: {seen:?}"
            );
            assert!(left_crop, "Crop: Tab leaves Tools after the last offset row: {seen:?}");
        }
    }
}

/// A slider's value field is "<slider> value" (the instruction to click, type or drag is its
/// description, not part of the name VoiceOver reads on every visit).
#[test]
fn a_slider_value_field_is_named_value_and_describes_how_to_use_it() {
    const INSTRUCTION: &str = "Click to type a value, drag to change it";
    let h = harness(ViewMode::Detail, RightPanel::Edit);
    // the framework's value field is a spin button (a typed number), the old readout was a button
    let buttons: Vec<_> = h.root().children_recursive().filter(|n| matches!(n.accesskit_node().role(), Role::Button | Role::SpinButton)).collect();
    let names: Vec<String> = buttons.iter().filter_map(|n| n.accesskit_node().label()).collect();
    let field = buttons
        .iter()
        .find(|n| n.accesskit_node().label().as_deref() == Some("Exposure value"))
        .unwrap_or_else(|| panic!("a value field named \"Exposure value\": {names:?}"));
    assert_eq!(field.accesskit_node().description().as_deref(), Some(INSTRUCTION), "the instruction is its description");
    assert!(!names.iter().any(|n| n.contains(INSTRUCTION)), "no name carries the instruction: {names:?}");
}

/// Whether a button named `name` has `help` as its accessible description (the menu bar has an
/// "Edit" menu too, so the name alone doesn't pick the tool-strip button).
fn button_described(h: &Harness<'_, LightcraftApp>, name: &str, help: &str) -> bool {
    h.root()
        .children_recursive()
        .map(|n| n.accesskit_node())
        .any(|n| n.role() == Role::Button && n.label().as_deref() == Some(name) && n.description().as_deref() == Some(help))
}

/// A screen reader reads a control's name every time it lands on it: the shortcut belongs in the
/// description (macOS AXHelp, read after a pause), not in the name.
#[test]
fn tool_strip_and_toolbar_buttons_are_named_by_label_with_the_shortcut_as_description() {
    let h = harness(ViewMode::Detail, RightPanel::Edit);
    for (name, help) in [
        ("Presets", "Shift+P"),
        ("Edit", "E"),
        ("Crop & Geometry", "C"),
        ("Masking", "M"),
        ("Versions", "Shift+V"),
        ("History & Activity", "Y"),
        ("Keywords", "K"),
        ("Info", "I"),
        ("Photo Grid", "G"),
        ("Square Grid", "G toggles"),
        ("Detail", "D"),
        ("Compare", "Shift+C"),
        ("Survey", "N"),
        ("Before/After", "Y"),
        ("Filmstrip", "/"),
    ] {
        assert!(button_described(&h, name, help), "a button named {name:?} describing {help:?}");
    }
    let leaked: Vec<String> = h
        .root()
        .children_recursive()
        .map(|n| n.accesskit_node())
        .filter(|n| n.role() == Role::Button)
        .filter_map(|n| n.label())
        .filter(|l| ["Edit (E)", "Presets (Shift+P)", "Photo Grid (G)", "Filmstrip (/)"].contains(&l.as_str()))
        .collect();
    assert!(leaked.is_empty(), "shortcuts left in names: {leaked:?}");
}

/// The top bar's Import button carries the key it is bound to now, written for this platform.
#[test]
fn import_button_describes_its_shortcut_as_this_platform_writes_it() {
    let h = harness(ViewMode::PhotoGrid, RightPanel::Edit);
    let mac = h.ctx.os() == egui::os::OperatingSystem::Mac;
    let sc = lightcraft_ui_egui::shortcuts::shortcut_of(&h.state().ui.settings.keymap, "file.addPhotos").expect("Import Photos… has a shortcut");
    let help = lightcraft_ui_egui::menubar::shortcut_text(sc, mac);
    assert!(button_described(&h, "Import Photos…", &help), "a button named \"Import Photos…\" describing {help:?}");
}

/// Settings' filter reads every tab by drawing it in a context of its own. That reading leaves the
/// window's tree as it was: one Settings window, no interactive node left unnamed by it, and what was found
/// listed as the window's own widgets.
#[test]
fn the_settings_filter_reads_the_tabs_without_touching_the_tree() {
    let mut h = harness(ViewMode::PhotoGrid, RightPanel::None);
    // (the External Editor tab's text has a "▸" the fonts lack: drawn as a box here, as in the app,
    // not a panic as the kittest harness has it by default)
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h.state_mut().run("app.settings", serde_json::json!({"tab": "general"})).unwrap();
    h.run_steps(8);
    let windows =
        |h: &Harness<'_, LightcraftApp>| h.root().children_recursive().map(|n| n.accesskit_node()).filter(|n| n.role() == Role::Window).count();
    let before = windows(&h);
    // (what Settings leaves unnamed of its own is not this test's: the filter adds none to it)
    let unnamed = |h: &Harness<'_, LightcraftApp>| audit(h, "settings").len();
    let unnamed_before = unnamed(&h);
    let filter = h.get_by_label("Filter settings");
    filter.click();
    h.run_steps(2);
    h.get_by_label("Filter settings").type_text("cache");
    h.run_steps(8);
    assert!(h.state().widgets.iter().any(|(id, _)| id.starts_with("settingsFound:")), "the filter lists what it found");
    assert_eq!(windows(&h), before, "reading the tabs adds no window to the tree");
    assert!(unnamed(&h) <= unnamed_before, "the filter and what it found are named: {} unnamed, {unnamed_before} before", unnamed(&h));
}
