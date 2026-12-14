//! The pickers that choose one point on the photo (the White Balance selector, the Channel Mixer's
//! Neutral pick, Point Color's sampler). A click on the photo and the keyboard cursor
//! ([`cursor`]) both end in [`pick_at`], so the lens and perspective mapping and each picker's
//! follow-up are the same for both.

use super::{CanvasMap, LightcraftApp, Point, Pos2, json, vec2};

/// The point pickers: the tool's name (`LightcraftApp::ui.tool`) and the egui widget name of the
/// button that arms it (`icon:<name>`). A new picker is added here and in [`pick_at`].
const POINT_PICKERS: &[(&str, &str)] = &[("wbPicker", "wbPicker"), ("mixerPicker", "mixerPicker"), ("pointColor", "pointColorPicker")];

/// Whether `tool` is a point picker that [`pick_at`] and [`cursor`] serve.
pub(super) fn is_picker(tool: &str) -> bool {
    POINT_PICKERS.iter().any(|(t, _)| *t == tool)
}

/// Pick at the screen point `q` of the photo, as a click there does, and end the tool unless the
/// picker is to stay armed for another try.
pub(super) fn pick_at(app: &mut LightcraftApp, ui: &egui::Ui, map: &CanvasMap, q: Pos2) {
    match app.ui.tool.as_str() {
        "wbPicker" => {
            // the selector samples the photo's own pixels, so the point clicked goes back through
            // lens and perspective correction to the pixel shown under the pointer
            let n = map.photo_point(q);
            let _ = app.run("develop.wbPick", json!({"x": n.x, "y": n.y}));
            app.ui.tool.clear();
        }
        "mixerPicker" => mixer_pick(app, ui, map.photo_point(q)),
        "pointColor" => {
            let n = map.norm(q);
            if let Ok(r) = app.run("pointColor.pick", json!({"x": n.x, "y": n.y})) {
                app.ui.point_color = r["index"].as_u64().unwrap_or(0) as usize;
            }
            app.ui.tool.clear();
        }
        _ => {}
    }
}

/// The Channel Mixer's Neutral pick at the photo's own point `n` (before lens and perspective
/// correction, where the pick samples pixels).
fn mixer_pick(app: &mut LightcraftApp, ui: &egui::Ui, n: Point) {
    // a spot the maths refuses (too dark, too saturated) says why; a mixer scaled down to
    // fit the sliders left the photo darker, and says by how much (Exposure is the
    // photographer's: the picker never changes it)
    let mut pick_again = false;
    match app.run_typed("develop.mixerNeutralPick", json!({"x": n.x, "y": n.y})) {
        Ok(r) => {
            let darker = r["darker"].as_f64().unwrap_or(0.0);
            if darker >= 0.05 {
                app.toast(ui.ctx(), crate::i18n::tr_format!("Darker by {ev:.1} EV to fit the mix in range: raise Exposure if needed", ev = darker));
            }
        }
        Err(e) => {
            // the maths' refusals (bad parameters) show the picker's advice — a mixer no
            // spot can fix its own, spot-dependent one the plain advice; anything else (a
            // source that could not be loaded) says its own message
            if e.kind == lightcraft_engine::ErrorKind::BadParams {
                if e.message.contains(lightcraft_engine::pipeline::colorops::MIXER_IMPOSSIBLE_ERROR) {
                    app.toast_error(
                        ui.ctx(),
                        crate::i18n::tr(
                            "The Channel Mixer's current mix can't be made neutral at any spot: change or reset the mixer, then pick again",
                        ),
                    );
                } else {
                    app.toast_error(ui.ctx(), crate::i18n::tr("This spot can't be made neutral: pick a brighter, less saturated area"));
                    // the advice is to pick another spot: the eyedropper stays armed for it
                    pick_again = true;
                }
            } else {
                app.toast_error(ui.ctx(), e.message);
            }
        }
    }
    if !pick_again {
        app.ui.tool.clear();
    }
}
