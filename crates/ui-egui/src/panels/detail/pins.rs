//! The pinned points on the photo ([`crate::pixel_pins`]): a numbered ring each, dragged with the mouse, or moved with
//! the arrow keys and removed with Delete once Tab has reached it.

use super::{LightcraftApp, PhotoId, Pos2, Rect, Tokens, host, json, pos2, vec2};
use crate::canvas_keys;
use crate::pixel_pins::{self, PinMap, Reading};
use craft::theme::TypeRole;
use egui::{Align2, CursorIcon, Id, PointerButton, Sense, Stroke};

/// What has the focus after Delete took the focused point away: a Delete still held must not go on to the photo.
fn overlay_id() -> Id {
    Id::unique("lc-pixel-pins-overlay")
}

/// The keyboard stand-in's key on the canvas (`canvas_keys::id`).
pub(crate) fn key(number: u8) -> String {
    format!("pixelPin:{number}")
}

/// Draw the points of `photo` over it, shown in `img`, and let them be moved and removed unless something else has the
/// photo's clicks (`busy`: a tool, a scope's area, a pan).
pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, img: Rect, busy: bool) {
    let pane = app.canvas_rect.map_or(img, |canvas| canvas.intersect(app.after_pane.unwrap_or(canvas)));
    keep_focus(ui, pane);
    // (one try less each pass, also when the point it is for isn't drawn)
    let focus = app.ui.pixel_pins.focus.take();
    if !pixel_pins::on_photo(app) || pixel_pins::of(app, photo).is_empty() || !img.is_positive() {
        return;
    }
    if let Some((number, left)) = focus {
        app.ui.pixel_pins.focus = left.checked_sub(1).map(|left| (number, left));
        ui.ctx().request_repaint();
    }
    let Some(map) = PinMap::new(app, photo) else { return };
    for pin in pixel_pins::of(app, photo).to_vec() {
        // (cropped away, off the pane, or on the Before side of a wipe: only its row shows it)
        let Some([x, y]) = map.shown(&pin) else { continue };
        let at = img.min + vec2(x * img.width(), y * img.height());
        if edited_point(app, ui, at).is_none() {
            continue;
        }
        let at = if busy { at } else { handle(app, ui, photo, pin.number, at, (img, img.intersect(pane))) };
        mark(ui, pane, pin.number, at);
        crate::widgets::register_geometry(ui.ctx(), format!("canvas:pixelPin:{}", pin.number), Rect::from_center_size(at, vec2(18.0, 18.0)));
    }
}

/// The place of the edited photo at `at` on screen.
fn edited_point(app: &LightcraftApp, ui: &egui::Ui, at: Pos2) -> Option<[f32; 2]> {
    crate::panels::scopes::shown_point(app, ui.ctx(), at)
}

/// The mouse and keyboard handle of the point `number` at `at`, on the photo `img` of which `visible` shows. Returns where the
/// point is after them.
fn handle(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, number: u8, at: Pos2, (img, visible): (Rect, Rect)) -> Pos2 {
    let hit = Rect::from_center_size(at, vec2(18.0, 18.0));
    // (the keyboard's stand-in is a control of its own, so this one takes no focus and no Tab stop)
    // Named after its photo and library: a drag still held when another photo comes up must not go on with that one's point.
    let id = Id::unique(("lc-pixel-pin", app.session.library_generation(), photo, number));
    let resp = ui.interact(hit, id, Sense::CLICK | Sense::DRAG);
    let key = key(number);
    let to = dragged(ui, &resp, at).or_else(|| {
        let (dx, dy) = canvas_keys::read_keys(ui, &key).delta?;
        Some(at + vec2(dx as f32 * img.width(), dy as f32 * img.height()))
    });
    // (nothing moves onto the Before side of a wipe, where it would be out of reach)
    let to = to.map(|to| visible.clamp(to)).and_then(|to| Some((to, edited_point(app, ui, to)?)));
    let at = match to {
        Some((to, place)) if app.run("view.pixelPins", json!({"move": {"point": number, "at": place}})).is_ok() => to,
        _ => at,
    };
    let place = edited_point(app, ui, at).unwrap_or_default();
    let name = crate::i18n::tr_format!("Pinned point {number}. Arrows move, Delete removes.", number = number);
    let mut value = canvas_keys::position_text(place[0].into(), place[1].into());
    // (it may just have moved)
    let pin = pixel_pins::of(app, photo).iter().find(|pin| pin.number == number);
    let reading = pin.and_then(|pin| pixel_pins::read(app, photo, PinMap::new(app, photo).as_ref(), pin));
    if let Some(Reading::Color(rgb, space)) = reading {
        value = format!("{value}, {}", crate::panels::pixel_values::values_in(app.ui.pixel_format, rgb, &space.scope_space()));
    }
    canvas_keys::show(ui, &key, &name, value, at);
    let id = canvas_keys::id(&key);
    if app.ui.pixel_pins.focus.is_some_and(|(of, _)| of == number) {
        if ui.memory(|m| m.has_focus(id)) {
            // it has arrived: from here on Tab may take it away
            app.ui.pixel_pins.focus = None;
        } else {
            canvas_keys::focus_box(ui.ctx(), id);
        }
    }
    if ui.memory(|m| m.has_focus(id)) && canvas_keys::box_delete(ui, id) {
        let _ = app.run("view.pixelPins", json!({"remove": number}));
        canvas_keys::focus_box_overlay(ui.ctx(), overlay_id());
    }
    menu(app, ui, &resp, number);
    at
}

/// Where a drag of the point at `at` takes it, holding it where it was grabbed.
fn dragged(ui: &egui::Ui, resp: &egui::Response, at: Pos2) -> Option<Pos2> {
    let grabbed = resp.id.with("grabbed");
    if resp.drag_started_by(PointerButton::Primary)
        && let Some(from) = ui.input(|i| i.pointer.press_origin())
    {
        ui.data_mut(|d| d.insert_temp(grabbed, at - from));
    }
    if resp.dragged_by(PointerButton::Primary) {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        let offset = ui.data(|d| d.get_temp::<egui::Vec2>(grabbed)).unwrap_or_default();
        return resp.interact_pointer_pos().map(|pointer| pointer + offset);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    None
}

fn menu(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, number: u8) {
    use craft::ui::contract::Show as _;
    use craft::ui::menu::MenuItem;
    host::context_menu(ui, resp, crate::i18n::tr("Pinned point"), |ui| {
        if MenuItem::new(crate::i18n::tr("Remove Point")).show(ui).ran {
            let _ = app.run("view.pixelPins", json!({"remove": number}));
        }
        if MenuItem::new(crate::i18n::tr("Remove All Points")).show(ui).ran {
            let _ = app.run("view.pixelPins", json!({"clear": true}));
        }
    });
}

/// After Delete removed the focused point: the focus waits here, taking Delete, until the user moves on.
fn keep_focus(ui: &mut egui::Ui, pane: Rect) {
    let id = overlay_id();
    if !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    let resp = ui.interact(pane, id, Sense::focusable_noninteractive());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, crate::i18n::tr("Pinned points. Press Tab to move on.")));
    ui.painter().rect_stroke(pane, 0.0, Stroke::new(2.0, Tokens::get(ui.ctx()).focus), egui::StrokeKind::Inside);
    canvas_keys::box_delete(ui, id);
}

/// A ring that leaves the pixels it reads in view, with the point's number beside it.
fn mark(ui: &egui::Ui, pane: Rect, number: u8, at: Pos2) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter_at(pane);
    for stroke in [Stroke::new(4.0, t.ring_inner), Stroke::new(2.0, t.ring_active)] {
        p.circle_stroke(at, 6.0, stroke);
    }
    let text = p.layout_no_wrap(number.to_string(), Tokens::role(ui, TypeRole::Caption), t.photo_mark);
    let size = text.size() + vec2(8.0, 2.0);
    // beside the ring, on the side with room
    let x = if at.x + 10.0 + size.x <= pane.right() { at.x + 10.0 } else { at.x - 10.0 - size.x };
    let y = if at.y - 6.0 - size.y >= pane.top() { at.y - 6.0 - size.y } else { at.y + 6.0 };
    let badge = Rect::from_min_size(pos2(x, y), size);
    p.rect_filled(badge, 4.0, t.shade(160));
    p.galley(Align2::CENTER_CENTER.align_size_within_rect(text.size(), badge).min, text, t.photo_mark);
}
