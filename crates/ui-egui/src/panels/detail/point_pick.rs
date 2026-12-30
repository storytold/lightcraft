//! The pickers that choose one point on the photo (White Balance, Channel Mixer, the vignette's center, Point Color,
//! Color Grading, and Convert Negative). A click on the photo and the keyboard cursor
//! ([`cursor`]) both end in [`pick_at`], so the lens and perspective mapping and each picker's
//! follow-up are the same for both.
//!
//! The cursor is a stand-in on the canvas (`canvas_keys`) while a picker is armed: Tab reaches it,
//! the arrows move it from the photo's center (Shift: further), Return picks at it, and Escape
//! puts the picker away as before. Focus is not moved when the picker is armed, as no other
//! stand-in takes it when its tool opens; the user Tabs to the cursor. Once the picker ends, by a
//! pick or by Escape, focus goes back to the button that armed it ([`restore_focus`]). The White
//! Balance Selector with Close after a pick off stays armed after a pick, its cursor where it was.

use super::{CanvasMap, LightcraftApp, Point, Pos2, Rect, json, pos2, vec2};

/// A point picker: the tool's name (`LightcraftApp::ui.tool`), the automation name of the button
/// that focus returns to (`icon:<button>`), and what a screen reader calls its cursor (English key).
struct Picker {
    tool: &'static str,
    button: &'static str,
    cursor: &'static str,
}

/// The point pickers. A new picker is a row here and an arm in [`pick_at`].
const POINT_PICKERS: &[Picker] = &[
    Picker { tool: "wbPicker", button: "wbPicker", cursor: "White Balance selector point" },
    Picker { tool: "mixerPicker", button: "mixerPicker", cursor: "Channel Mixer neutral pick point" },
    Picker { tool: "vignetteCenter", button: "vignetteCenter", cursor: "Vignette center point" },
    Picker { tool: "gradingPicker", button: "gradingColor", cursor: "Color Grading sample point" },
    Picker { tool: "pointColor", button: "pointColorPicker", cursor: "Point Color sample point" },
    Picker { tool: "maskPointColor", button: "maskPointColorPicker", cursor: "Point Color sample point" },
    Picker { tool: "negBase", button: "negBase", cursor: "Film Base selector point" },
    Picker { tool: "negGray", button: "negGray", cursor: "Gray Point selector point" },
];

fn picker(tool: &str) -> Option<&'static Picker> {
    POINT_PICKERS.iter().find(|p| p.tool == tool)
}

/// Whether `tool` is a point picker that [`pick_at`] and [`cursor`] serve.
pub(super) fn is_picker(tool: &str) -> bool {
    picker(tool).is_some()
}

/// The stand-in's key on the canvas (`canvas_keys::id`).
const CURSOR_KEY: &str = "pick";

/// The cursor's place (normalized on the displayed frame) with the tool it belongs to, so a
/// picker armed after another starts at the center again.
fn place_key() -> egui::Id {
    egui::Id::unique("lc-point-pick-place")
}

/// The tool whose cursor held the keyboard focus in the last pass.
fn focused_key() -> egui::Id {
    egui::Id::unique("lc-point-pick-focused")
}

/// The keyboard cursor of the armed picker: one stand-in on the photo, announced as the picker's
/// "... point" with its position. Return picks at it through [`pick_at`]. `visible` is the part
/// of the displayed photo that shows on the canvas: the cursor stays inside it.
pub(super) fn cursor(app: &mut LightcraftApp, ui: &mut egui::Ui, map: &CanvasMap, visible: Rect) {
    let Some(p) = picker(&app.ui.tool) else { return };
    let (tool, key) = (p.tool, place_key());
    // the displayed photo's rectangle; the place is a fraction of it, so crop and flips are
    // already in it and `pick_at` maps the screen point back through them
    let shown = map.rect;
    if !(shown.is_positive() && visible.is_positive()) {
        return;
    }
    let frac = |q: Pos2| ((q.x - shown.left()) / shown.width(), (q.y - shown.top()) / shown.height());
    let (lo, hi) = (frac(visible.min), frac(visible.max));
    let (lo, hi) = ((lo.0 as f64, lo.1 as f64), (hi.0 as f64, hi.1 as f64));
    let (x, y) = match ui.data(|d| d.get_temp::<(String, f64, f64)>(key)) {
        Some((t, x, y)) if t == tool => (x, y),
        // the photo's center, or the visible part's when the zoom has moved the center out of view
        _ => {
            let c = frac(visible.center());
            if visible.contains(shown.center()) { (0.5, 0.5) } else { (c.0 as f64, c.1 as f64) }
        }
    };
    let (x, y) = (x.clamp(lo.0, hi.0), y.clamp(lo.1, hi.1));
    let screen = |x: f64, y: f64| pos2(shown.left() + x as f32 * shown.width(), shown.top() + y as f32 * shown.height());
    // read the keys first: the stand-in (accessible value, ring) and the crosshair show the moved place
    let keys = crate::canvas_keys::read_keys(ui, CURSOR_KEY);
    let (x, y) = match keys.delta {
        Some((dx, dy)) => ((x + dx).clamp(lo.0, hi.0), (y + dy).clamp(lo.1, hi.1)),
        None => (x, y),
    };
    // after the move, so a move and Return in one frame pick where the cursor ends up
    let at = screen(x, y);
    crate::canvas_keys::show(ui, CURSOR_KEY, crate::i18n::tr(p.cursor), crate::canvas_keys::position_text(x, y), at);
    ui.data_mut(|d| d.insert_temp(key, (tool.to_string(), x, y)));
    if ui.memory(|m| m.has_focus(crate::canvas_keys::id(CURSOR_KEY))) {
        // the arrows move the cursor: egui must not also take an unshifted arrow to move the
        // focus to the nearest widget in that direction
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                crate::canvas_keys::id(CURSOR_KEY),
                egui::EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: false },
            );
        });
        // a crosshair through the ring `canvas_keys::handle` paints, so the point shows exactly
        let stroke = egui::Stroke::new(1.5, crate::theme::Tokens::get(ui.ctx()).accent);
        for d in [vec2(16.0, 0.0), vec2(0.0, 16.0)] {
            ui.painter().line_segment([at - d, at + d], stroke);
        }
        ui.data_mut(|d| d.insert_temp(focused_key(), tool.to_string()));
    } else {
        ui.data_mut(|d| d.remove_temp::<String>(focused_key()));
    }
    if keys.activated {
        pick_at(app, ui, map, pos2(at.x.clamp(shown.left(), shown.right()), at.y.clamp(shown.top(), shown.bottom())));
    }
}

/// Where the armed picker's keyboard cursor is while it has the focus: on screen, and as the
/// fraction of the displayed photo.
pub(super) fn focused_point(ui: &egui::Ui, map: &CanvasMap) -> Option<(Pos2, (f64, f64))> {
    if !ui.memory(|m| m.has_focus(crate::canvas_keys::id(CURSOR_KEY))) {
        return None;
    }
    let (_, x, y) = ui.data(|d| d.get_temp::<(String, f64, f64)>(place_key()))?;
    let shown = map.rect;
    Some((pos2(shown.left() + x as f32 * shown.width(), shown.top() + y as f32 * shown.height()), (x, y)))
}

/// The photo's interaction ran for something other than a picker: forget the cursor's focus, so a
/// picker that ended under another tool's overlay (Crop opened by R) does not move the focus when
/// the Edit panel comes back.
pub(super) fn forget_focus(ui: &egui::Ui) {
    ui.data_mut(|d| d.remove_temp::<(String, f64, f64)>(place_key()));
    ui.data_mut(|d| d.remove_temp::<String>(focused_key()));
}

/// After the picker whose cursor had the focus has ended (a pick, or Escape), focus goes back to
/// the button that armed it, where a keyboard user can go on. Called each pass while no picker
/// is armed.
pub(super) fn restore_focus(app: &LightcraftApp, ui: &egui::Ui) {
    // an unarmed picker's next session starts at the center again
    ui.data_mut(|d| d.remove_temp::<(String, f64, f64)>(place_key()));
    // the button may be laid out again by the pick itself (a Clear button appears beside the
    // Film Base row), which gives it another id: the request is made again for a few passes, with
    // the id the button has by then, until the focus is on it
    const TRIES: u8 = 3;
    let (tool, left) = match ui.data_mut(|d| d.remove_temp::<String>(focused_key())) {
        Some(tool) => (tool, TRIES),
        None => match ui.data_mut(|d| d.get_temp::<(String, u8)>(retry_key())) {
            Some((tool, left)) if left > 0 => (tool, left),
            _ => return,
        },
    };
    ui.data_mut(|d| d.remove_temp::<(String, u8)>(retry_key()));
    let focused = ui.memory(|m| m.focused());
    if focused.is_some_and(|f| f != crate::canvas_keys::id(CURSOR_KEY)) {
        return;
    }
    let button = picker(&tool).and_then(|p| crate::control::widget_hit(app, &format!("icon:{}", p.button)));
    let Some(hit) = button else { return };
    if focused == Some(hit.id) {
        return;
    }
    // Return or Space still held from the pick: its key repeats would press the button and arm the
    // picker again, so the focus waits for the release
    if ui.input(|i| i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space)) {
        ui.data_mut(|d| d.insert_temp(retry_key(), (tool, left)));
        return;
    }
    crate::text_field::focus_id(ui.ctx(), hit.id);
    ui.data_mut(|d| d.insert_temp(retry_key(), (tool, left - 1)));
}

/// The picker whose button the focus is still being returned to, with the passes left to try.
fn retry_key() -> egui::Id {
    egui::Id::unique("lc-point-pick-retry")
}

/// Pick at the screen point `q` of the photo, as a click there does, and end the tool unless the
/// picker is to stay armed: for another try, or the White Balance Selector with Close after a pick off.
pub(super) fn pick_at(app: &mut LightcraftApp, ui: &egui::Ui, map: &CanvasMap, q: Pos2) {
    match app.ui.tool.as_str() {
        "wbPicker" => {
            // the selector samples the photo's own pixels, so the point clicked goes back through
            // lens and perspective correction to the pixel shown under the pointer
            let n = map.photo_point(q);
            let size = app.ui.settings.wb_sample_size();
            if let Err(e) = app.run("develop.wbPick", json!({"x": n.x, "y": n.y, "size": size})) {
                app.toast_error(ui.ctx(), e);
            }
            if app.ui.settings.wb_close_after_pick {
                app.ui.tool.clear();
            }
        }
        "mixerPicker" => mixer_pick(app, ui, map.photo_point(q)),
        "vignetteCenter" => {
            if !map.rect.contains(q) {
                return;
            }
            let n = map.photo_point(q);
            // (a point of a lens-corrected picture's edge can lie a little outside the photo)
            if let Err(e) = app.run("develop.vignetteCenter", json!({"x": n.x.clamp(0.0, 1.0), "y": n.y.clamp(0.0, 1.0)})) {
                app.toast_error(ui.ctx(), e);
            }
            app.ui.tool.clear();
        }
        "gradingPicker" => {
            if !map.rect.contains(q) {
                return;
            }
            if let Some(wheel) = app.ui.grading_pick_wheel(&app.session) {
                let n = map.norm(q);
                match app.run("grading.pickWheelColor", json!({"wheel": wheel, "x": n.x, "y": n.y})) {
                    Ok(color) => {
                        let hue = color["hue"].as_f64().unwrap_or_default();
                        let sat = color["sat"].as_f64().unwrap_or_default();
                        app.toast(ui.ctx(), crate::i18n::tr_format!("Picked hue {hue:.0}°, saturation {sat:.0}%", hue = hue, sat = sat));
                    }
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
            app.ui.grading_pick_target = None;
            app.ui.tool.clear();
        }
        "pointColor" => {
            let n = map.norm(q);
            match app.run("pointColor.pick", json!({"x": n.x, "y": n.y})) {
                Ok(r) => app.ui.point_color = r["index"].as_u64().unwrap_or(0) as usize,
                Err(e) => app.toast_error(ui.ctx(), e),
            }
            app.ui.tool.clear();
        }
        "maskPointColor" => {
            // into the selected mask's samples; a refusal (8 samples, no mask) is said
            let n = map.norm(q);
            match app.run("mask.pointColor.pick", json!({"x": n.x, "y": n.y})) {
                Ok(r) => app.ui.mask_point_color = r["index"].as_u64().unwrap_or(0) as usize,
                Err(e) => app.toast_error(ui.ctx(), e),
            }
            app.ui.tool.clear();
        }
        tool @ ("negBase" | "negGray") => {
            // (a point of the scan itself, before a lens or perspective warp moved it)
            let n = map.for_mask(true).norm(q);
            let target = if tool == "negBase" { "base" } else { "gray" };
            if let Err(e) = app.run("develop.negativePick", json!({"x": n.x, "y": n.y, "target": target})) {
                app.toast_error(ui.ctx(), e);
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
