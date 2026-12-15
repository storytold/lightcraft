//! The HUD toast is drawn below an open dialog, not over it (#5596).
use super::*;
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

// Scenario: a toast shown while the export dialog is open sits under the dialog, above its backdrop
#[test]
fn a_toast_is_drawn_below_an_open_dialog_and_above_its_backdrop() {
    let services = crate::Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    h.settled(Duration::from_secs(120), "the new session");
    h.app.run("dialog.export", json!({})).unwrap();
    h.step();
    h.step();
    h.settled(T, "after dialog.export");
    let ctx = h.view.ctx.clone();
    h.app.toast_for(&ctx, "Saved", 600.0);
    h.step();
    h.step();
    let toast_area = egui::LayerId::new(egui::Order::Middle, toast_id());
    let backdrop = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("dialog-dim"));
    let visible = |ctx: &egui::Context, layer: egui::LayerId| ctx.memory(|m| m.areas().visible_last_frame(&layer));
    assert!(visible(&ctx, backdrop), "the export dialog dims the window");
    assert!(visible(&ctx, toast_area), "the toast is drawn in the middle order, below the dialog's foreground layer");
    let top_middle = ctx.memory(|m| m.areas().top_layer_id(egui::Order::Middle));
    assert_eq!(top_middle, Some(toast_area), "and above the dialog's backdrop");
    // with the dialog closed the toast is back on the foreground, above Lights Out
    h.request("ui.key", json!({"key": "Escape"}), T);
    assert!(
        h.step_until(T, |h| h.app.ui.dialog.is_none() && !visible(&h.view.ctx, toast_area)),
        "the toast leaves the middle order once the dialog closes"
    );
}
