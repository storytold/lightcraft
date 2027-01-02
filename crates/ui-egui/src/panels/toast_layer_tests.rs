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
    h.settle(Duration::from_secs(120));
    h.app.run("dialog.export", json!({})).unwrap();
    h.step();
    h.step();
    h.settle(T);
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

/// Issue #7604: what a button of the dialog came to is not hidden by that dialog, which can fill the window.
#[test]
fn a_toast_that_answers_a_button_of_the_open_dialog_is_drawn_over_it() {
    let (refused, pick_refused) = std::sync::mpsc::channel();
    let services = crate::Services { png: None, pick_refused: Some(pick_refused), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    h.app.run("dialog.export", json!({})).unwrap();
    h.settle(T);
    // (texts are painted in the order of their layers: the last one is on top)
    let on_top = |h: &crate::headless::Headless, text: &str| {
        let painted = h.painted_text();
        assert!(painted.iter().any(|t| t.starts_with(text)), "{text} is shown");
        painted.last().is_some_and(|t| t.starts_with(text))
    };
    refused.send(crate::pick::Unusable::NoPath).unwrap();
    h.step();
    h.step();
    assert!(on_top(&h, "What you chose"));
    let r = h.request("ui.set", json!({"filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(on_top(&h, "What you chose"), "still, after a ui.set");
    // a warning that shows meanwhile is no answer to the dialog: it is drawn for itself, below it
    h.app.ui.metadata_failed_toast = Some(("Not saved to file".into(), h.app.tick_now() + 600.0));
    h.step();
    h.step();
    assert!(on_top(&h, "What you chose") && !on_top(&h, "Not saved to file"));
    let warning = egui::LayerId::new(egui::Order::Middle, toast_id());
    assert!(h.view.ctx.memory(|m| m.areas().visible_last_frame(&warning)), "the warning is below the dialog");
    h.app.ui.metadata_failed_toast = None;
    // the next toast is not an answer to the dialog
    let ctx = h.view.ctx.clone();
    h.app.toast_for(&ctx, "Saved", 600.0);
    h.step();
    h.step();
    assert!(!on_top(&h, "Saved"));
}

/// A refusal shown with no dialog open (Browse Folder…, a command from the menu) is not lifted over a dialog opened
/// while it is still up.
#[test]
fn a_refusal_shown_with_no_dialog_open_stays_below_a_dialog_opened_after() {
    let (refused, pick_refused) = std::sync::mpsc::channel();
    let services = crate::Services { png: None, pick_refused: Some(pick_refused), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    assert!(h.app.ui.dialog.is_none());
    refused.send(crate::pick::Unusable::NoPath).unwrap();
    h.step();
    h.step();
    assert!(h.painted_text().iter().any(|t| t.starts_with("What you chose")), "the refusal is shown");
    h.app.run("dialog.export", json!({})).unwrap();
    for _ in 0..6 {
        h.step();
    }
    let painted = h.painted_text();
    assert!(painted.iter().any(|t| t.starts_with("What you chose")), "still shown: {painted:?}");
    assert!(!painted.last().is_some_and(|t| t.starts_with("What you chose")), "but below the dialog");
}

/// An answer stays over its dialog when the menu that asked closes. A different dialog or a toast with the same
/// words and duration cannot inherit that placement.
#[test]
fn an_answer_is_drawn_over_its_own_dialog_only() {
    let (refused, pick_refused) = std::sync::mpsc::channel();
    let refuse_profile = refused.clone();
    let services = crate::Services {
        png: None,
        pick_refused: Some(pick_refused),
        pick_display_profile: Some(Box::new(move || {
            refuse_profile.send(crate::pick::Unusable::NoPath).unwrap();
            Vec::new()
        })),
        ..Default::default()
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    let on_top = |h: &crate::headless::Headless| h.painted_text().last().is_some_and(|t| t.starts_with("What you chose"));
    let open_and_refuse = |h: &mut crate::headless::Headless| {
        h.app.run("dialog.export", json!({})).unwrap();
        h.settle(T);
        refused.send(crate::pick::Unusable::NoPath).unwrap();
        h.step();
    };
    // the same words, ending at the same moment (the clock of a frame is the one the refusal was set at), set by the
    // ordinary setter
    open_and_refuse(&mut h);
    let ctx = h.view.ctx.clone();
    let words = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap();
    h.app.toast_for(&ctx, words, crate::ERROR_TOAST_SECONDS);
    h.step();
    h.step();
    assert!(!on_top(&h), "a replacement is no answer");
    // the dialog is replaced by another without a frame with none open
    h.app.ui.dialog = None;
    h.app.ui.toast = None;
    h.settle(T);
    open_and_refuse(&mut h);
    h.step();
    assert!(on_top(&h), "over the dialog that asked");
    h.app.ui.dialog = Some(crate::state::Dialog::SamModel { then: None, error: None, objects: false });
    for _ in 0..6 {
        h.step();
    }
    assert!(!on_top(&h), "not over the dialog that took its place");

    h.app.ui.toast = None;
    h.app.run("dialog.print", json!({})).unwrap();
    h.settle(T);
    let r = h.request("ui.hoverWidget", json!({"id": "button:printStyle-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.scroll", json!({"dy": -2000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let r = h.request("ui.clickWidget", json!({"id": "combo:printProfile"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(crate::dialogs::popup_open(&ctx), "the Profile menu is open");
    let r = h.request("ui.clickWidget", json!({"id": "item:printProfile-other"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(!crate::dialogs::popup_open(&ctx), "Other… closed the menu");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Print)));
    assert!(on_top(&h), "the refusal stays over Print after its Profile menu closes");
}
