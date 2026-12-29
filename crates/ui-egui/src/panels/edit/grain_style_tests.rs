use egui::Key;
use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use lightcraft_catalog::{Op, Photo, Source};
use lightcraft_develop::Grain;
use lightcraft_engine::{Selection, Session};

use super::*;

#[test]
fn grain_style_is_keyboard_selectable_and_undoable() {
    let mut session = Session::new();
    let id = session.catalog.alloc_photo_id();
    session
        .catalog
        .apply(Op::AddPhoto { photo: Box::new(Photo::new(id, Source::Demo { scene: 0 }, "Grain.jpg", "JPEG", 192, 128, "2026-11-21T00:00:00")) })
        .unwrap();
    session.selection = Selection::single(id);
    let mut app = LightcraftApp::new(session, crate::Services::default());
    app.ui.open_sections = vec!["effects".into()];
    let mut ready = false;
    let mut h = egui_kittest::Harness::builder().with_size(vec2(320.0, 1400.0)).build_ui_state(
        move |ui, app: &mut LightcraftApp| {
            if !ready {
                crate::theme::install_fonts(ui.ctx());
                crate::theme::apply(ui.ctx());
                app.install_framework(ui.ctx());
                ready = true;
                return;
            }
            crate::widgets::take_registry(ui.ctx());
            show(app, ui, id);
        },
        app,
    );
    h.run_steps(3);
    let classic = crate::i18n::tr("Classic");
    let fine = crate::i18n::tr("Fine");
    assert_eq!(h.get_by_role_and_label(Role::RadioButton, classic).accesskit_node().is_selected(), Some(true));
    for _ in 0..48 {
        if h.get_by_role_and_label(Role::RadioButton, classic).is_focused() {
            break;
        }
        h.key_press(Key::Tab);
        h.run_steps(3);
    }
    assert!(h.get_by_role_and_label(Role::RadioButton, classic).is_focused());
    h.key_press(Key::ArrowRight);
    h.run_steps(3);
    assert!(h.get_by_role_and_label(Role::RadioButton, fine).is_focused());
    let initial = h.state().session.develop_of(id).unwrap().grain;
    assert_eq!(initial.style, GrainStyle::Classic);

    h.key_press(Key::Space);
    h.run_steps(3);
    assert_eq!(h.state().session.develop_of(id).unwrap().grain, Grain { style: GrainStyle::Fine, ..initial });
    assert_eq!(h.get_by_role_and_label(Role::RadioButton, fine).accesskit_node().is_selected(), Some(true));
    h.state_mut().run("edit.undo", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().session.develop_of(id).unwrap().grain, initial);
    assert_eq!(h.get_by_role_and_label(Role::RadioButton, classic).accesskit_node().is_selected(), Some(true));
}
