use super::geometry::CanvasMap;
use super::retouch::{SPOT_BODIES, SpotBodies, brush_circles, feather_band, grab_radius, spot_band, spot_under};
use super::{LightcraftApp, Pos2, Rect, RightPanel, Tokens, json, vec2};
use crate::state::ViewMode;
use craft::theme::TypeRole;

// ------------------------------------------------------------------------ brush by mouse

/// The brush the pointer paints with on the photo: the Remove tool's, or the Masking brush.
fn brush_in_use(app: &LightcraftApp, right: RightPanel) -> bool {
    right == RightPanel::Remove || (right == RightPanel::Masking && app.ui.tool == "brush")
}

/// The mouse wheel over the photo resizes the brush in use for the next stroke (up: larger, ×1.1 a
/// notch) and Shift+wheel feathers it (+5 a notch). Over a Remove spot it resizes and feathers that
/// spot instead (selecting it), so a stroke just painted can still be adjusted; elsewhere it lets go
/// of the selected spot, whose settings the brush otherwise follows.
/// A smooth-scrolling mouse does the same (a line's worth of points a notch). A two-finger swipe (a trackpad's, or a
/// Magic Mouse's) and the glide after it are not the wheel's: they pan the photo as with no brush open (issue #7215).
/// Only macOS says which of them a scroll came from; elsewhere a swipe is taken for the wheel.
/// Pinch and ⌘-wheel still zoom.
pub(super) fn brush_wheel(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, right: RightPanel) {
    // (the off-screen frame of a screenshot has no pointer: that is no release, and no pointer gone off the spot)
    if app.drawing_offscreen {
        return;
    }
    super::retouch::end_unseen_spot_drag(app, ui, resp, right);
    let id = egui::Id::unique("brush-wheel");
    let now = ui.input(|i| i.time);
    // the spot under the pointer now (last frame's outlines, this frame's pointer: it may have moved with the wheel)
    // with each spot's radius as it is now: the wheel may have just resized it
    let hovered = ui
        .data(|d| d.get_temp::<SpotBodies>(egui::Id::unique(SPOT_BODIES)))
        .filter(|_| right == RightPanel::Remove)
        .and_then(|mut b| {
            let spots = app.session.active().and_then(|p| app.session.develop_of(p)).map(|d| d.spots.clone()).unwrap_or_default();
            for (spot, _, _, r) in &mut b.bodies {
                if let Some(s) = spots.get(*spot) {
                    *r = grab_radius(s, b.long);
                }
            }
            spot_under(&b.bodies, b.active, crate::panels::wheel_hover_pos(ui.ctx(), resp)?)
        })
        .map(|(index, ..)| index);
    let in_use = brush_in_use(app, right) && crate::panels::wheel_hovered(ui.ctx(), resp);
    // one wheel gesture on a spot is one undo step: it ends after a pause, off that spot, or when the tool goes
    if let Some(edit) = wheel_edit(ui.ctx()) {
        let pressed = ui.input(|i| i.pointer.any_down());
        if !in_use || pressed || hovered != Some(edit.spot) || now - edit.last > WHEEL_EDIT_PAUSE {
            end_wheel_edit(app, ui.ctx());
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(WHEEL_EDIT_PAUSE));
        }
    }
    if !in_use {
        ui.data_mut(|d| d.remove_temp::<bool>(id));
        return;
    }
    let line = ui.ctx().options(|o| o.input_options.line_scroll_speed).max(1.0);
    let ours = |e: &egui::Event| match e {
        egui::Event::MouseWheel { source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum, .. } => None,
        egui::Event::MouseWheel { unit, delta, modifiers, .. } if delta.is_finite() => {
            // macOS reports a smooth-scrolling wheel in points, a notched one in lines
            let notches = if *unit == egui::MouseWheelUnit::Point { *delta / line } else { *delta };
            if *modifiers == egui::Modifiers::NONE {
                Some((notches.y, 0.0))
            } else if *modifiers == egui::Modifiers::SHIFT {
                // some platforms turn Shift+wheel into a sideways scroll
                Some((0.0, notches.y + notches.x))
            } else {
                None
            }
        }
        _ => None,
    };
    let (size, feather) = ui.input(|i| i.events.iter().filter_map(ours).fold((0.0f32, 0.0f32), |a, b| (a.0 + b.0, a.1 + b.1)));
    if size != 0.0 || feather != 0.0 {
        ui.input_mut(|i| i.events.retain(|e| ours(e).is_none()));
        ui.data_mut(|d| d.insert_temp(id, true));
        let (k, df) = (1.1f32.powf(size.clamp(-10.0, 10.0)), 5.0 * feather.clamp(-10.0, 10.0));
        // the Remove tool's spot drag under way, if any: its spot, or `None` once it lost that or its undo step
        let drag = match &app.gesture {
            Some(super::Gesture::SpotMove { spot, held, .. }) if right == RightPanel::Remove => {
                Some(held.as_ref().filter(|h| h.holds(app, *spot)).map(|_| *spot))
            }
            _ => None,
        };
        // while a spot is dragged the wheel is that spot's, also over another one
        match drag.flatten().or(hovered) {
            // a drag something else has ended lasts until its release: each turn before that would be its own undo step
            _ if drag == Some(None) => {}
            Some(index) => {
                // the spot as it is now: the overlay saw it before this frame's edits
                let current =
                    app.session.active().and_then(|p| app.session.develop_of(p)).and_then(|d| d.spots.get(index).map(|s| (s.size, s.feather)));
                let Some((size, feather)) = current else { return };
                if app.session.active_spot != Some(index) {
                    let _ = app.run("spot.select", json!({"index": index}));
                }
                // while a spot is dragged, the turn is part of the drag's undo step
                if drag.is_none() {
                    if wheel_edit(ui.ctx()).is_none_or(|e| app.session.interaction_serial() != Some(e.interaction)) {
                        let _ = app.run("develop.beginInteraction", json!({"label": "Edit Spot"}));
                    }
                    if let Some(interaction) = app.session.interaction_serial() {
                        ui.data_mut(|d| d.insert_temp(egui::Id::unique(WHEEL_EDIT), WheelEdit { spot: index, last: now, interaction }));
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(WHEEL_EDIT_PAUSE));
                }
                let mut p = json!({"index": index});
                if k != 1.0 {
                    p["size"] = json!((size * k as f64).clamp(0.001, 0.25));
                }
                if df != 0.0 {
                    p["feather"] = json!((feather + df as f64).clamp(0.0, 100.0));
                }
                let _ = app.run("spot.update", p);
            }
            None => {
                deselect_spot(app, right);
                let _ = crate::menus::resize_brush(app, k, df);
            }
        }
    }
    // egui glides a wheel's scroll over the next frames: none of it may pan or zoom the photo
    if ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
        if ui.input(|i| i.smooth_scroll_delta == egui::Vec2::ZERO) {
            ui.data_mut(|d| d.remove_temp::<bool>(id));
        }
        // egui adds a swipe's points to what is left of that glide, so a swipe under way pans by its own events
        let swipe = ui.input(|i| i.events.iter().filter_map(swiped).fold(egui::Vec2::ZERO, |a, b| a + b));
        ui.input_mut(|i| i.smooth_scroll_delta = swipe);
    }
}

/// The points a two-finger swipe, or its glide, moved by in this event (⌘-swipe zooms instead).
fn swiped(e: &egui::Event) -> Option<egui::Vec2> {
    match e {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            modifiers,
            source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum,
            ..
        } if delta.is_finite() && !modifiers.command => Some(*delta),
        _ => None,
    }
}

/// The spot a wheel gesture is editing, when it last turned, and the undo step its edits are.
#[derive(Clone, Copy)]
struct WheelEdit {
    spot: usize,
    last: f64,
    interaction: u64,
}

/// Where the [`WheelEdit`] is kept.
const WHEEL_EDIT: &str = "brush-wheel-edit";
/// Seconds without a turn that end a wheel gesture.
const WHEEL_EDIT_PAUSE: f64 = 0.5;

fn wheel_edit(ctx: &egui::Context) -> Option<WheelEdit> {
    ctx.data(|d| d.get_temp(egui::Id::unique(WHEEL_EDIT)))
}

/// Commits a wheel gesture's spot edits as one undo step (a drag that began since has a step of its own, which goes on).
fn end_wheel_edit(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(edit) = wheel_edit(ctx) else { return };
    ctx.data_mut(|d| d.remove::<WheelEdit>(egui::Id::unique(WHEEL_EDIT)));
    if app.session.interaction_serial() == Some(edit.interaction) {
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// Every frame, whatever is drawn: ends a wheel gesture whose loupe is gone (another view, another
/// tool), which `brush_wheel` no longer runs to end, or that has paused, so no later edit joins it.
pub(crate) fn settle_wheel_edit(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(WheelEdit { last, .. }) = wheel_edit(ctx) else { return };
    let drawn = app.ui.view == ViewMode::Detail && app.ui.right == RightPanel::Remove && !app.ui.fullscreen;
    if !drawn || ctx.input(|i| i.time) - last > WHEEL_EDIT_PAUSE {
        end_wheel_edit(app, ctx);
    }
}

/// Lets go of the selected Remove spot, so the brush (which shows a selected spot's settings) is the next stroke's alone.
fn deselect_spot(app: &mut LightcraftApp, right: RightPanel) {
    if right == RightPanel::Remove && app.session.active_spot.is_some() {
        let _ = app.run("spot.select", json!({"index": null}));
    }
}

/// ⌃⌥-drag (or ⌥-right-drag) on the photo sets the brush in use for the next stroke the way
/// Photoshop does: across for the size, up and down for the feather (down: softer), shown on the
/// circle where the drag started. True while it owns the pointer (nothing is painted).
pub(super) fn brush_drag(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, right: RightPanel, map: &CanvasMap) -> bool {
    let id = egui::Id::unique("brush-resize");
    if !brush_in_use(app, right) {
        ui.data_mut(|d| d.remove_temp::<(Pos2, f32, f32)>(id));
        return false;
    }
    let remove = right == RightPanel::Remove;
    let current = |app: &LightcraftApp| {
        if remove { (app.ui.remove_size, app.ui.remove_feather) } else { (app.ui.brush_size, app.ui.brush_feather) }
    };
    let (mods, secondary) = ui.input(|i| (i.modifiers, i.pointer.secondary_down()));
    if resp.drag_started()
        && mods.alt
        && (mods.ctrl || secondary)
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
    {
        deselect_spot(app, right);
        let (s0, f0) = current(app);
        ui.data_mut(|d| d.insert_temp(id, (o, s0, f0)));
    }
    let Some((o, s0, f0)) = ui.data(|d| d.get_temp::<(Pos2, f32, f32)>(id)) else { return false };
    if let Some(q) = ui.input(|i| i.pointer.latest_pos()) {
        let dv = q - o;
        let (s, f) = current(app);
        let size = s0 * (dv.x / 200.0).exp();
        let feather = (f0 + dv.y * 0.3).clamp(0.0, 100.0);
        if size != s || feather != f {
            let _ = crate::menus::resize_brush(app, size / s.max(1e-6), feather - f);
        }
    }
    let (s, f) = current(app);
    // sized as the render sizes strokes and spots: on the uncropped photo's long edge
    let r = s * map.per_long();
    let p = ui.painter_at(app.canvas_rect.unwrap_or(map.rect));
    ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    let band = if remove { spot_band(feather_band(app.ui.tool == "fill", r, f)) } else { (r * (1.0 - f / 100.0), r) };
    brush_circles(&p, o, band);
    let t = Tokens::get(ui.ctx());
    let label = format!("{} {:.0} · {} {:.0}", crate::i18n::tr("Size"), s * 1000.0, crate::i18n::tr("Feather"), f);
    let at = o + vec2(0.0, r + 14.0);
    let galley = p.layout_no_wrap(label, Tokens::role(ui, TypeRole::Label), t.photo_mark);
    let rect = Rect::from_center_size(at, galley.size() + vec2(10.0, 4.0));
    p.rect_filled(rect, 4.0, t.shade(160));
    p.galley(rect.center() - galley.size() / 2.0, galley, t.photo_mark);
    if !ui.input(|i| i.pointer.any_down()) {
        ui.data_mut(|d| d.remove_temp::<(Pos2, f32, f32)>(id));
    }
    true
}
