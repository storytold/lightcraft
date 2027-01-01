//! Keyboard and screen-reader access to the handles drawn on the photo (crop corners and edges,
//! spot removals, gradient handles, mask pins). Each handle gets an invisible, focusable stand-in
//! at its place on the canvas: Tab reaches it, a screen reader announces its name and position,
//! and the arrow keys move it (Shift: ten times further). The pointer still grabs the handle as
//! before; the stand-in senses no clicks or drags.

use egui::{Id, Key, Pos2, Rect, Ui, vec2};

/// One arrow press moves a handle this far, as a fraction of the photo's width or height.
pub const STEP: f64 = 0.005;
/// With Shift held.
pub const BIG_STEP: f64 = 0.05;

fn focused_key() -> Id {
    Id::unique("lc-canvas-handle-focused")
}

/// The egui id of the stand-in registered as `key` (to focus it, or find it in tests).
pub fn id(key: &str) -> Id {
    Id::unique("lc-canvas-handle").with(key)
}

/// Mark `id`, which has the focus this frame, as a stand-in on a canvas: [`has_focus`] then holds,
/// so the app's shortcuts leave it the arrows, Return and Space.
pub fn mark_focused(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| d.insert_temp(focused_key(), id));
}

/// Whether a canvas handle holds the keyboard focus: it keeps the arrow keys and Return from the
/// app's shortcuts (next photo, and so on).
pub fn has_focus(ctx: &egui::Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    focused.is_some() && focused == ctx.data(|d| d.get_temp::<Id>(focused_key()))
}

/// Shortcuts run before the next canvas pass. Transfer ownership together with
/// focus so that even a key repeat in that first frame stays on the overlay.
pub fn focus_box(ctx: &egui::Context, id: Id) {
    ctx.memory_mut(|m| m.request_focus(id));
    mark_focused(ctx, id);
    ctx.data_mut(|d| d.insert_temp(Id::unique("lc-box-delete"), id));
}

/// After removal, repeated Delete belongs to the overlay. It has no handle
/// to move or activate, so leave navigation and activation to the app.
pub fn focus_box_overlay(ctx: &egui::Context, id: Id) {
    ctx.memory_mut(|m| m.request_focus(id));
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique("lc-box-overlay"), id);
        d.insert_temp(Id::unique("lc-box-delete"), id);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BoxFocus {
    Overlay,
    Handle,
}

pub fn box_focus(ctx: &egui::Context) -> Option<BoxFocus> {
    let id = ctx.memory(|m| m.focused())?;
    ctx.data(|d| {
        if d.get_temp::<Id>(Id::unique("lc-box-overlay")) == Some(id) {
            Some(BoxFocus::Overlay)
        } else if d.get_temp::<Id>(Id::unique("lc-box-delete")) == Some(id) {
            Some(BoxFocus::Handle)
        } else {
            None
        }
    })
}

// The modifiers can change again before this frame is drawn.
fn plain_box_delete(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key { key: Key::Delete | Key::Backspace, pressed: true, modifiers, .. } if modifiers.is_none())
}

/// A focused box owns Delete and Backspace. Other handles leave the photo shortcuts alone.
pub fn box_delete(ui: &Ui, id: Id) -> bool {
    ui.data_mut(|d| d.insert_temp(Id::unique("lc-box-delete"), id));
    ui.input_mut(|i| {
        let before = i.events.len();
        i.events.retain(|e| !plain_box_delete(e));
        i.events.len() != before
    })
}

/// What the keys did to a focused handle this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct HandleKeys {
    /// The move asked for, in normalized photo units (x right, y down).
    pub delta: Option<(f64, f64)>,
    /// Return or Space was pressed.
    pub activated: bool,
}

/// `(x, y)` normalized, as a screen reader reads it: "x 30%, y 60%".
pub fn position_text(x: f64, y: f64) -> String {
    let pct = |v: f64| if v.is_finite() { (v * 100.0).round() as i64 } else { 0 };
    format!("x {}%, y {}%", pct(x), pct(y))
}

/// The focusable stand-in for a handle drawn at `at`, named `name` with `value` (its position or
/// size), registered for the control channel as `canvasHandle:<key>`. Shows it, then reads the keys.
/// A caller that moves the handle by the keys shows it at the moved place: [`read_keys`], then [`show`].
pub fn handle(ui: &mut Ui, key: &str, name: &str, value: String, at: Pos2) -> HandleKeys {
    show(ui, key, name, value, at);
    read_keys(ui, key)
}

/// Show the stand-in for a handle drawn at `at` (see [`handle`]), with a focus ring when it has the focus.
pub fn show(ui: &mut Ui, key: &str, name: &str, value: String, at: Pos2) {
    let id = id(key);
    let rect = Rect::from_center_size(at, vec2(14.0, 14.0));
    let resp = ui.interact(rect, id, egui::Sense::focusable_noninteractive());
    let label = name.to_string();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_value(value);
    });
    crate::widgets::register(ui, format!("canvasHandle:{key}"), rect);
    if !resp.has_focus() {
        return;
    }
    mark_focused(ui.ctx(), id);
    // the arrows move the handle: egui keeps them from moving the focus to the nearest widget
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(id, egui::EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: false });
    });
    // a ring shows where the focus is
    ui.painter().circle_stroke(at, 9.0, egui::Stroke::new(2.0, ui.visuals().selection.stroke.color));
    ui.painter().circle_stroke(at, 11.0, egui::Stroke::new(1.0, crate::theme::Tokens::get(ui.ctx()).photo_shade));
}

/// What the keys did to the stand-in registered as `key`: nothing unless it has the focus. The arrows,
/// Return and Space are consumed.
pub fn read_keys(ui: &Ui, key: &str) -> HandleKeys {
    let mut out = HandleKeys::default();
    if !ui.memory(|m| m.has_focus(id(key))) {
        return out;
    }
    ui.input_mut(|i| {
        let shift = i.modifiers.shift;
        let m = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        let step = if shift { BIG_STEP } else { STEP };
        let (mut dx, mut dy) = (0.0, 0.0);
        if i.consume_key(m, Key::ArrowLeft) {
            dx -= step;
        }
        if i.consume_key(m, Key::ArrowRight) {
            dx += step;
        }
        if i.consume_key(m, Key::ArrowUp) {
            dy -= step;
        }
        if i.consume_key(m, Key::ArrowDown) {
            dy += step;
        }
        if dx != 0.0 || dy != 0.0 {
            out.delta = Some((dx, dy));
        }
        out.activated = activate(i);
    });
    out
}

pub fn activate(i: &mut egui::InputState) -> bool {
    i.consume_key(egui::Modifiers::NONE, Key::Enter) || i.consume_key(egui::Modifiers::NONE, Key::Space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_read_as_percentages_and_survive_nan() {
        assert_eq!(position_text(0.304, 0.6), "x 30%, y 60%");
        assert_eq!(position_text(f64::NAN, f64::INFINITY), "x 0%, y 0%");
    }
}
