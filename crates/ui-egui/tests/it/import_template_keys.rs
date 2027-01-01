//! The import review's template row by keyboard: Tab goes through it in the order shown, and deleting a
//! template, which takes its button away, leaves the focus on the picker.
use egui::accesskit::Role;
use egui::vec2;
use egui_kittest::{Harness, kittest::NodeT};
use lightcraft_engine::import::ImportCandidate;
use lightcraft_ui_egui::{LightcraftApp, Services, import::ImportDialog, state::Dialog};

fn node<'a>(h: &'a Harness<'_, LightcraftApp>, role: Role, name: &str) -> Option<egui_kittest::Node<'a>> {
    h.root().children_recursive().find(|n| n.accesskit_node().role() == role && n.accesskit_node().label().as_deref() == Some(name))
}

fn focused(h: &Harness<'_, LightcraftApp>, role: Role, name: &str) -> bool {
    node(h, role, name).unwrap_or_else(|| panic!("no {role:?} {name}")).is_focused()
}

#[test]
fn an_import_template_is_saved_and_deleted_by_keyboard() {
    let dir = std::env::temp_dir().join(format!("lc-import-template-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    app.headless_host = true;
    app.session.open_library(&dir, false).unwrap();
    let photo =
        ImportCandidate { path: "photo.png".into(), name: "photo.png".into(), format: "PNG".into(), width: 24, height: 16, ..Default::default() };
    let mut builder = Harness::builder()
        .with_size(vec2(1500.0, 1100.0))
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
    h.run_steps(4);
    h.state_mut().ui.dialog = Some(Dialog::Import { opts: Box::new(ImportDialog::new(vec![photo])) });
    h.run_steps(6);

    node(&h, Role::Button, "Import template").expect("the template picker").focus();
    h.run_steps(2);
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert!(focused(&h, Role::TextInput, "Template name"), "Tab goes from the picker to the name");
    h.event(egui::Event::Text("Events".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert!(focused(&h, Role::Button, "Save Template"), "then to Save Template");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    let current = |h: &Harness<'_, LightcraftApp>| match &h.state().ui.dialog {
        Some(Dialog::Import { opts }) => opts.templates.current.clone(),
        _ => panic!("the review is open"),
    };
    assert_eq!(current(&h), "Events");

    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert!(focused(&h, Role::Button, "Delete Template"), "then to Delete Template");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    assert!(node(&h, Role::Button, "Delete Template").is_none(), "there is no template to delete now");
    assert!(focused(&h, Role::Button, "Import template"), "the focus stays in the row");
    assert_eq!(current(&h), "");

    h.state_mut().session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
