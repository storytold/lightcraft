//! Constrain Crop (`geometry.constrainCrop`) is a command of its own, so the keyboard shortcuts editor can give it a key (#4874).
use egui::{Key, Modifiers};
use serde_json::json;

use crate::LightcraftApp;
use crate::state::ViewMode;

const KEY: &str = "Alt+Shift+K";

fn constrained(app: &LightcraftApp) -> bool {
    app.session.develop_of(app.session.active().unwrap()).unwrap().geometry.constrain_crop
}

fn press(app: &mut LightcraftApp, ctx: &egui::Context) {
    let key =
        egui::Event::Key { key: Key::K, physical_key: Some(Key::K), pressed: true, repeat: false, modifiers: Modifiers::ALT | Modifiers::SHIFT };
    let screen = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0)));
    let mut out = ctx.run_ui(egui::RawInput { events: vec![key], screen_rect: screen, ..Default::default() }, |ui| super::handle(app, ui.ctx()));
    out.textures_delta.clear();
}

#[test]
fn a_key_given_to_constrain_crop_toggles_it_and_says_so() {
    assert!(super::find_bindable("geometry.constrainCrop").is_some(), "the shortcuts editor lists it");
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
    super::assign(&mut app.ui.settings.keymap, "geometry.constrainCrop", Some(KEY)).unwrap();
    app.ui.view = ViewMode::Detail;
    let ctx = egui::Context::default();
    assert!(!constrained(&app));
    press(&mut app, &ctx);
    assert!(constrained(&app));
    assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Constrain Crop On"));
    press(&mut app, &ctx);
    assert!(!constrained(&app));
    assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Constrain Crop Off"));
    app.session.execute("edit.undo", &json!({})).unwrap();
    assert!(constrained(&app), "each press is one undo step");
}
