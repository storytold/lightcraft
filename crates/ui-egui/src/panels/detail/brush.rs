use super::geometry::{CanvasMap, Contact, WheelMode, hand_contact};
use super::retouch::{SPOT_BODIES, SpotBodies, brush_circles, feather_band, grab_radius, spot_band, spot_under};
use super::{Frame, LightcraftApp, PhotoId, Pos2, Rect, RightPanel, Tokens, json, vec2};
use crate::state::ViewMode;
use craft::theme::TypeRole;

// ------------------------------------------------------------------------ brush by mouse

/// The brush the pointer paints with on the photo: the Remove tool's, or the Masking brush.
pub(super) fn brush_in_use(app: &LightcraftApp, right: RightPanel) -> bool {
    right == RightPanel::Remove || (right == RightPanel::Masking && app.ui.tool == "brush")
}

fn brush_wheel_id() -> egui::Id {
    egui::Id::unique("brush-wheel")
}

pub(super) fn brush_delta(e: &egui::Event, line: f32) -> Option<(f32, f32)> {
    match e {
        egui::Event::MouseWheel { source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum, .. } => None,
        egui::Event::MouseWheel { unit, delta, modifiers, .. } if delta.is_finite() => {
            // macOS reports a smooth-scrolling wheel in points, a notched one in lines
            let notches = if *unit == egui::MouseWheelUnit::Point { *delta / line } else { *delta };
            if *modifiers == egui::Modifiers::NONE {
                (notches.y != 0.0).then_some((notches.y, 0.0))
            } else if *modifiers == egui::Modifiers::SHIFT {
                // some platforms turn Shift+wheel into a sideways scroll
                let feather = notches.y + notches.x;
                (feather != 0.0).then_some((0.0, feather))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn released_notches() -> egui::Id {
    egui::Id::unique("released-brush-notches")
}

#[derive(Clone, Copy, Default)]
struct ReleasedNotches {
    pass: u64,
    photo: Option<PhotoId>,
    panel: RightPanel,
    at: Pos2,
    size: f32,
    feather: f32,
}

pub(super) fn pointer_motion(e: &egui::Event) -> Option<Option<Pos2>> {
    match e {
        egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } => Some(Some(*pos)),
        egui::Event::PointerGone => Some(None),
        _ => None,
    }
}

// egui smooths all notches together before drawing the photo. Keep brush notches
// before Space-down and after Space-up out of the hand's delta, even when they cancel it.
fn split_notches(app: &LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    // A native logic-only tick replays the remaining raw events without a UI pass.
    // Keep what we already split out until that pass, never into another one.
    let pass = ctx.cumulative_pass_nr();
    let pending = ctx
        .data_mut(|d| d.remove_temp::<ReleasedNotches>(released_notches()))
        .filter(|r| r.pass == pass && r.photo == app.session.active() && r.panel == app.ui.right);
    if !crate::space_hand::tool_owns_pointer(app) || (pending.is_none() && !raw.events.iter().any(crate::space_hand::fresh_scroll)) {
        return;
    }
    let brush = brush_in_use(app, app.ui.right) && !app.ui.fullscreen && !app.mask_effects_hidden();
    let transition = raw.events.iter().any(|e| crate::shortcuts::hand_press(app, e) || (app.space_hand.is_some() && crate::space_hand::space_up(e)));
    // Keep an independent notch out of both a hand glide and a new swipe.
    // The swipe can pan while the wheel still sizes the brush.
    let trackpad = brush
        && (super::geometry::hand_glide(ctx)
            || raw.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::MouseWheel {
                        source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum,
                        phase: egui::TouchPhase::Start | egui::TouchPhase::Move,
                        ..
                    }
                )
            }));
    if !transition && app.space_hand.is_none() && !trackpad {
        return;
    }
    let (previous, dragging) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.any_down()));
    let navigator = ctx.read_response(egui::Id::unique("navigator"));
    // A move from the Navigator enters the photo just like a move from a side panel.
    let over_photo = |r: &egui::Response, p: Pos2| r.rect.contains(p) && !navigator.as_ref().is_some_and(|nav| nav.rect.contains(p));
    let Some(target) = [crate::space_hand::hand_id(), egui::Id::unique("loupe")]
        .into_iter()
        .filter_map(|id| ctx.read_response(id))
        .find(|r| crate::panels::wheel_hovered(ctx, r) || (!dragging && r.enabled() && previous.is_none_or(|p| !over_photo(r, p))))
    else {
        return;
    };
    let mut pointer = crate::panels::wheel_hover_pos(ctx, &target);
    // A move into the canvas can precede the notch in this batch. Check the layer
    // at the new position when the canvas did not already own hover.
    let was_hovered = pointer.is_some();
    let on_photo = |p: &Pos2| over_photo(&target, *p) && (was_hovered || ctx.layer_id_at(*p) == Some(target.layer_id));
    // Hand turns and turns after Space-up use their own event position.
    let initial_pointer = pointer;
    let mut presses = 0;
    let mut hand_turn = None;
    let hover = raw.events.iter().rev().find_map(pointer_motion).unwrap_or(pointer).filter(on_photo);
    let mut released = false;
    let mut change = pending.unwrap_or(ReleasedNotches { pass, photo: app.session.active(), panel: app.ui.right, ..Default::default() });
    let (initially_held, now) =
        ctx.input(|i| (app.space_hand.is_some() && i.key_down(egui::Key::Space), raw.time.unwrap_or(i.time + f64::from(raw.predicted_dt))));
    let mut space_held = initially_held;
    // A turn we remove below belongs to the tool, even if egui still
    // carries a smoothed tail from an earlier hand zoom.
    if raw.events.iter().any(crate::space_hand::fresh_scroll) {
        crate::space_hand::clear_wheel(ctx);
    }
    let mut contact = hand_contact(ctx);
    let line = ctx.options(|o| o.input_options.line_scroll_speed).max(1.0);
    raw.events.retain(|e| {
        // The previous response predates pointer movement in this batch.
        if let Some(pos) = pointer_motion(e) {
            pointer = pos;
        }
        if crate::space_hand::space_up(e) {
            released |= space_held;
            space_held = false;
        } else if crate::shortcuts::hand_press(app, e) {
            presses += 1;
            space_held = true;
        }
        // egui routes by final hover. A turn outside the photo cannot become
        // hand navigation (or spend a tap) just because the pointer came back.
        if space_held && hover.is_some() && crate::space_hand::fresh_scroll(e) && pointer.filter(on_photo).is_none() {
            return false;
        }
        let continuing = Contact::advance(&mut contact, e, now);
        if space_held
            && !continuing
            && let Some(at) = pointer.filter(on_photo)
            && matches!(e, egui::Event::MouseWheel { phase: egui::TouchPhase::Move, .. })
            && brush_delta(e, line).is_some_and(|(size, _)| size != 0.0)
        {
            hand_turn = Some(presses);
            crate::space_hand::capture_wheel(app, ctx, at);
        }
        if brush
            && !space_held
            && !continuing
            && (transition || trackpad)
            && matches!(
                e,
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page, .. }
                    | egui::Event::MouseWheel { source: egui::MouseWheelSource::Unknown | egui::MouseWheelSource::Wheel, .. }
            )
            && crate::space_hand::fresh_scroll(e)
            && let Some((size, feather)) = brush_delta(e, line)
        {
            // Leave a panel turn alone unless it would now reach the photo.
            let Some(at) = pointer.filter(on_photo) else { return hover.is_none() };
            contact = None;
            // Never forward a photo notch to a sidebar control or the hand.
            if let Some(at) = released.then_some(at).or(hover) {
                change.at = at;
                change.size += size;
                change.feather += feather;
            }
            return false;
        }
        true
    });
    // egui sums a batch into a single delta. A competing sidebar turn or a
    // swipe before the press must not cancel or amplify a reserved hand turn.
    if let Some(mut presses_left) = hand_turn {
        let mut point = initial_pointer;
        // The hand can outlive key-up. Replay the same key state up to the
        // press owning the last notch, leaving later swipes alone.
        let mut held = initially_held;
        raw.events.retain(|e| {
            if let Some(pos) = pointer_motion(e) {
                point = pos;
            }
            if presses_left > 0 {
                if crate::space_hand::space_up(e) {
                    held = false;
                } else if crate::shortcuts::hand_press(app, e) {
                    held = true;
                    presses_left -= 1;
                }
            }
            !crate::space_hand::fresh_scroll(e) || (held && point.filter(on_photo).is_some())
        });
    }
    if change.size != 0.0 || change.feather != 0.0 {
        ctx.data_mut(|d| d.insert_temp(released_notches(), change));
    }
}

/// The brush has spent the notch already. Clear egui's pending wheel smoothing before
/// it adds the first hand notch, even if Space and that notch arrive together.
pub(crate) fn prepare_brush_wheel(app: &LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    split_notches(app, ctx, raw);
    super::geometry::prepare_swipe(app, ctx, raw);
    let cancel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::Vec2::ZERO,
        phase: egui::TouchPhase::Cancel,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };
    if let Some(start) = super::geometry::swipe_boundary(ctx, &raw.events) {
        raw.events.insert(start, cancel.clone());
    }
    if raw.events.iter().any(|e| crate::shortcuts::hand_press(app, e)) && ctx.data(|d| d.get_temp::<bool>(brush_wheel_id()).unwrap_or(false)) {
        raw.events.insert(0, cancel);
    }
}

/// The mouse wheel over the photo resizes the brush in use for the next stroke (up: larger, ×1.1 a
/// notch) and Shift+wheel feathers it (+5 a notch). Over a Remove spot it resizes and feathers that
/// spot instead (selecting it), so a stroke just painted can still be adjusted; elsewhere it lets go
/// of the selected spot, whose settings the brush otherwise follows.
/// A smooth-scrolling mouse does the same (a line's worth of points a notch). A two-finger swipe (a trackpad's, or a
/// Magic Mouse's) and the glide after it are not the wheel's: they pan the photo as with no brush open (issue #7215).
/// Only macOS says which of them a scroll came from; elsewhere a swipe is taken for the wheel.
/// Pinch and ⌘-wheel still zoom.
pub(super) fn brush_wheel(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    right: RightPanel,
    mode: Option<WheelMode>,
    frame: &Frame,
) {
    // (the off-screen frame of a screenshot has no pointer: that is no release, and no pointer gone off the spot)
    if app.drawing_offscreen {
        return;
    }
    super::retouch::end_unseen_spot_drag(app, ui, resp, right);
    let id = brush_wheel_id();
    let now = ui.input(|i| i.time);
    // A later pointer move must not redirect or discard an already captured notch.
    let photo = app.session.active();
    let bodies_id = egui::Id::unique(SPOT_BODIES);
    // image_rect still describes the last pass. Crop shows the whole photo
    // even when the edit is unchanged, so its rectangle cannot map Remove pins.
    let was_crop = ui.data_mut(|d| {
        let crop = d.get_temp_mut_or_default::<bool>(egui::Id::unique("brush-image-uncropped"));
        std::mem::replace(crop, right == RightPanel::Crop)
    });
    let mut bodies = if right == RightPanel::Remove { ui.data(|d| d.get_temp::<SpotBodies>(bodies_id)) } else { None };
    let settings = bodies.as_ref().and(photo).and_then(|id| app.session.catalog.photo(id)).map(|p| &p.develop);
    // Shortcuts can change the photo, crop or spot indices before this pass.
    // Discard the whole Remove notch if the last outlines describe another edit.
    let valid = matches!((&bodies, settings, app.image_rect), (Some(b), Some(d), Some(image))
        if !was_crop && b.photo == photo
            && b.revision.ptr_eq(&std::sync::Arc::downgrade(d))
            && [b.image, image].iter().all(|rect| rect.is_positive() && rect.is_finite()));
    let released = ui
        .data_mut(|d| d.remove_temp::<ReleasedNotches>(released_notches()))
        .filter(|r| r.photo == photo && r.panel == right && (right != RightPanel::Remove || valid));
    let captured = released.is_some() || (!was_crop && bodies.as_ref().is_some_and(|b| b.captured));
    let at = released.map(|r| r.at).or_else(|| crate::panels::wheel_hover_pos(ui.ctx(), resp));
    // with each spot's radius as it is now: the wheel may have just resized it
    let hovered = bodies
        .as_mut()
        .and_then(|b| {
            // Navigation skips the overlay. Match a released notch against the
            // image shown at capture, before this pass applies any further zoom.
            let settings = settings?;
            // The very next notch can be a direct one, before the overlay has caught up.
            if captured {
                if !valid {
                    return None;
                }
                let image = app.image_rect?;
                if image != b.image {
                    let transform = egui::emath::RectTransform::from_to(b.image, image);
                    b.image = image;
                    b.long *= f64::from(transform.scale().x);
                    for (_, _, points, _) in &mut b.bodies {
                        for p in points {
                            *p = transform * *p;
                        }
                    }
                }
                b.reselect(app, settings, frame);
            }
            let spots = &settings.spots;
            for (spot, _, _, r) in &mut b.bodies {
                if let Some(s) = spots.get(*spot) {
                    *r = grab_radius(s, b.long);
                }
            }
            spot_under(&b.bodies, b.active, at?).filter(|(i, ..)| !captured || app.ui.tool_overlay.shows(Some(*i) == b.active, true))
        })
        .map(|(index, ..)| index);
    let from_tool = matches!(mode, Some(WheelMode::Brush(_)));
    let direct = from_tool && app.space_hand.is_none();
    let in_use = (released.is_some() || direct) && brush_in_use(app, right);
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
        // A simultaneous zoom can skip drawing the new Remove overlay.
        // Recheck even a direct notch against the next, cropped image.
        if was_crop && let Some(mut b) = bodies {
            b.captured = true;
            ui.data_mut(|d| d.insert_temp(bodies_id, b));
        }
        ui.data_mut(|d| d.remove_temp::<bool>(id));
        if app.space_hand.is_some() && from_tool {
            ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
        }
        return;
    }
    let line = ui.ctx().options(|o| o.input_options.line_scroll_speed).max(1.0);
    let ours = |e: &egui::Event| brush_delta(e, line);
    // If a different shortcut took Space, the brush owns the unsplit input too.
    let split = released.map(|r| (r.size, r.feather)).unwrap_or_default();
    let (size, feather) = if let Some(WheelMode::Brush(start)) = mode
        && direct
    {
        ui.input(|i| i.events[start..].iter().filter_map(ours).fold(split, |a, b| (a.0 + b.0, a.1 + b.1)))
    } else {
        split
    };
    if size != 0.0 || feather != 0.0 {
        if direct {
            ui.input_mut(|i| i.events.retain(|e| ours(e).is_none()));
            ui.data_mut(|d| d.insert_temp(id, true));
        }
        let (k, df) = (1.1f32.powf(size.clamp(-10.0, 10.0)), 5.0 * feather.clamp(-10.0, 10.0));
        // the Remove tool's spot drag under way, if any: its spot, or `None` once it lost that or its undo step
        let drag = match &app.gesture {
            Some(super::Gesture::SpotMove { spot, held, .. }) if right == RightPanel::Remove => {
                Some(held.as_ref().filter(|h| h.holds(app, *spot)).map(|_| *spot))
            }
            _ => None,
        };
        // while a spot is dragged the wheel is that spot's, also over another one
        let updated = match drag.flatten().or(hovered) {
            // a drag something else has ended lasts until its release: each turn before that would be its own undo step
            _ if drag == Some(None) => false,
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
                app.run("spot.update", p).is_ok()
            }
            None => {
                deselect_spot(app, right);
                let _ = crate::menus::resize_brush(app, k, df);
                true
            }
        };
        // Navigation can skip the overlay again. Recheck the selection and
        // geometry on the next hit, including after deselection over empty space.
        if updated
            && captured
            && valid
            && let Some(mut b) = bodies
            && let Some(current) = photo.and_then(|id| app.session.catalog.photo(id))
        {
            b.captured = true;
            b.revision = std::sync::Arc::downgrade(&current.develop);
            ui.data_mut(|d| d.insert_temp(bodies_id, b));
        }
    }
    // egui glides a wheel's scroll over the next frames: none of it may pan or zoom the photo
    if direct && ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
        if ui.input(|i| i.smooth_scroll_delta == egui::Vec2::ZERO) {
            ui.data_mut(|d| d.remove_temp::<bool>(id));
        }
        ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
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
    if !matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare | ViewMode::Reference)
        && ctx.input(|i| i.raw.events.iter().any(crate::space_hand::fresh_scroll))
    {
        super::geometry::forget_scroll(ctx);
    }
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
