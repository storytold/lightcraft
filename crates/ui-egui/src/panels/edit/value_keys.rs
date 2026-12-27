//! Bound Left/Right navigate photos even with a slider focused. Up/Down stay with the slider unless the pointer
//! rests on an enabled Edit value readout (`sliderValue:*`), where they nudge that value (Shift: five).
//!
//! This reads host input before the framework's key stage. The nudge itself is applied by the hovered row's own
//! slider, found by the control's name (`widgets::queue_value_nudge`), as one `Set` on its display scale, so every
//! adapter treats it as the typed value it already handles.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::controls;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::i18n::tr;

/// The Left/Right presses taken from the input this batch, for the shortcut pass to read back.
#[derive(Clone, Default)]
struct HeldKeys {
    horizontal: Vec<egui::Event>,
    after_edit: bool,
    /// The focus stop the keys were judged by (#7023). A Tab the framework holds for this pass moves the focus after
    /// the key pass looked, and presses that follow it belong to the control it moved to.
    focus: Option<egui::Id>,
}

fn focus_stop(ctx: &egui::Context) -> Option<egui::Id> {
    craft::ui::runtime::focus::focused_rec(ctx).map(|rec| rec.stop.id)
}

/// The photo the waiting nudge was made for.
#[derive(Clone)]
struct NudgePhoto {
    id: PhotoId,
    from_command: bool,
}

fn held_key() -> egui::Id {
    egui::Id::unique("lc-hover-value-held")
}

fn photo_key() -> egui::Id {
    egui::Id::unique("lc-hover-value-photo")
}

/// Whether the hover keys may act: the Edit panel is on screen and nothing else owns the keyboard or the pointer.
fn available(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    app.ui.right == crate::state::RightPanel::Edit && tools_available(app, ctx)
}

fn tools_available(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    !app.ui.fullscreen
        && app.ui.dialog.is_none()
        && app.ui.name_edit.is_none()
        && app.recording_shortcut.is_none()
        && !crate::panels::notices::blocks_input(app)
        && !crate::panels::library_problem::blocks_dialog_input(app)
        && !crate::updates_ui::blocks_input(app)
        && crate::docking::exposed(app, crate::docking::Panel::Tools)
        && app.ui.slideshow.is_none()
        && !egui::Popup::is_any_open(ctx)
        && !craft::ui::menu::bar::is_open(ctx)
        && !craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
        && !app.ui.drag_active()
        && !(app.ui.dragging_control.is_some() && ctx.input(|input| input.pointer.any_down()))
}

/// A Develop control's readout: a control spec, or one of the white balance rows that have none.
fn develop_control(name: &str) -> bool {
    controls::find(name).is_some() || matches!(name, "wb.tempRel" | "wb.tintRel")
}

/// Walk the tracks in panel order, skipping closed sections and disabled controls. The hit
/// registry names the real focus stops, including controls below the current scroll position.
pub(crate) fn slider_command(app: &LightcraftApp, ctx: &egui::Context, command: &str, params: &Value) -> Result<Value, String> {
    use craft::ui::runtime::focus::{self, FocusTarget};
    let active = app.session.active().filter(|_| app.ui.view == crate::state::ViewMode::Detail && available(app, ctx));
    let photo = active.ok_or_else(|| tr("Open a photo in Edit to use the sliders.").to_owned())?;
    if crate::text_field::typing(ctx) {
        return Err(tr("Finish typing before moving to a slider.").to_owned());
    }
    let rows: Vec<_> = app
        .widget_hits
        .iter()
        .filter_map(|(id, hit)| {
            let control = id.strip_prefix("slider:")?;
            (hit.enabled && develop_control(control)).then_some((control, hit.id))
        })
        .collect();
    let focused = focus::focused_rec(ctx).and_then(|rec| rows.iter().position(|(_, id)| *id == rec.stop.id));
    if matches!(command, "develop.focusNextControl" | "develop.focusPreviousControl") {
        if rows.is_empty() {
            return Err(tr("Expand an Edit section to reach its sliders.").to_owned());
        }
        let index = if command == "develop.focusNextControl" {
            focused.map_or(0, |i| (i + 1) % rows.len())
        } else {
            focused.unwrap_or(0).checked_sub(1).unwrap_or(rows.len() - 1)
        };
        let (control, id) = rows[index];
        if !focus::request(ctx, FocusTarget::Id(id)) {
            return Err(tr("This slider cannot take focus.").to_owned());
        }
        super::super::scroll_focus::reveal_requested(ctx, id);
        return Ok(json!({"control": control}));
    }
    let (control, _) = rows[focused.ok_or_else(|| tr("Focus an Edit slider first.").to_owned())?];
    let steps = match command {
        "develop.decreaseFocused" => -1,
        "develop.increaseFocusedLarge" => 5,
        "develop.decreaseFocusedLarge" => -5,
        _ => match params.get("delta") {
            None => 1,
            Some(n) => n
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .filter(|i| *i != 0)
                .ok_or_else(|| tr("The slider step count must be a non-zero integer.").to_owned())?,
        },
    };
    // Let the actual row apply the nudge on its display scale and issue its usual undoable edit.
    crate::widgets::queue_value_nudge(ctx, control, steps);
    ctx.data_mut(|data| data.insert_temp(photo_key(), NudgePhoto { id: photo, from_command: true }));
    ctx.request_repaint();
    Ok(json!({"control": control, "queued": steps}))
}

fn hovered_value<'a>(app: &'a LightcraftApp, ctx: &egui::Context, raw: &egui::RawInput) -> Option<&'a str> {
    if app.ui.right != crate::state::RightPanel::Edit {
        return None;
    }
    let mut pointer = ctx.pointer_hover_pos();
    for event in &raw.events {
        match event {
            egui::Event::PointerMoved(pos) => pointer = Some(*pos),
            egui::Event::PointerGone => pointer = None,
            _ => {}
        }
    }
    let pos = pointer?;
    app.widget_hits.iter().rev().find_map(|(id, hit)| {
        let name = id.strip_prefix("sliderValue:")?;
        (develop_control(name) && hit.enabled && crate::control::widget_target_visible(ctx, Some(*hit), pos)).then_some(name)
    })
}

/// Runs first among the Edit panel's key hooks (see `edit::prepare_keys`). A nudge belongs to this one host pass.
pub(crate) fn prepare_keys(app: &LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    // An automation command can arrive between frames, before the next host input pass.
    if crate::widgets::value_nudge_pending(ctx) && ctx.data(|data| data.get_temp::<NudgePhoto>(photo_key())).is_some_and(|p| p.from_command) {
        guard(app, ctx);
        return;
    }
    crate::widgets::drop_value_nudge(ctx);
    ctx.data_mut(|data| {
        data.remove::<HeldKeys>(held_key());
        data.remove::<NudgePhoto>(photo_key());
    });
    if !app.ui.right.is_edit_tool() || !tools_available(app, ctx) {
        return;
    }
    let Some(photo) = app.session.active() else { return };
    // Typing, an input method or a handle on the photo keep their keys; a selected slider or nothing at all do not.
    let nothing_focused = craft::ui::runtime::focus::focused_rec(ctx).is_none() && !ctx.egui_wants_keyboard_input();
    let slider_focused = crate::widgets::slider_has_focus(ctx);
    if !nothing_focused && !slider_focused {
        return;
    }
    let hovered = hovered_value(app, ctx, raw);
    if hovered.is_none() && !slider_focused {
        return;
    }
    let mut steps = 0i32;
    let mut held = HeldKeys { focus: focus_stop(ctx), ..HeldKeys::default() };
    raw.events.retain(|event| {
        let egui::Event::Key { key, pressed, modifiers, .. } = event else { return true };
        match key {
            egui::Key::ArrowUp | egui::Key::ArrowDown => {
                if modifiers.command || modifiers.ctrl || modifiers.alt {
                    return true;
                }
                // A focused track applies its own nudge when drawn. Keep this photo active until then.
                held.after_edit |= *pressed;
                if hovered.is_none() {
                    return true;
                }
                if *pressed {
                    let amount = if modifiers.shift { 5 } else { 1 };
                    steps = steps.saturating_add(if *key == egui::Key::ArrowUp { amount } else { -amount });
                }
                false
            }
            egui::Key::ArrowLeft | egui::Key::ArrowRight => {
                if (hovered.is_none() && !modifiers.is_none()) || !crate::shortcuts::bound(app, *modifiers, *key) {
                    // A horizontal key left to the focused track can edit it when drawn, just like Up/Down.
                    held.after_edit |= slider_focused && *pressed;
                    return true;
                }
                if *pressed {
                    held.horizontal.push(event.clone());
                }
                false
            }
            _ => true,
        }
    });
    if !held.horizontal.is_empty() {
        ctx.data_mut(|data| data.insert_temp(held_key(), held));
        ctx.request_repaint();
    }
    if let Some(control) = hovered.filter(|_| steps != 0) {
        crate::widgets::queue_value_nudge(ctx, control, steps);
        ctx.data_mut(|data| data.insert_temp(photo_key(), NudgePhoto { id: photo, from_command: false }));
        ctx.request_repaint();
    }
}

/// Drops a waiting nudge that has nothing to land on: the photo changed, or the hover keys are no longer available.
/// The row that would apply it drops it too when it is disabled.
pub(crate) fn guard(app: &LightcraftApp, ctx: &egui::Context) {
    if !crate::widgets::value_nudge_pending(ctx) {
        return;
    }
    let photo = ctx.data(|data| data.get_temp::<NudgePhoto>(photo_key()));
    if !available(app, ctx) || photo.is_none_or(|photo| app.session.active() != Some(photo.id)) {
        crate::widgets::drop_value_nudge(ctx);
    }
}

/// The Left/Right presses [`prepare_keys`] took from the input, and whether a slider edit came in the same batch (a
/// nudge, a plain Up/Down press or a horizontal key left to a focused slider). The keys then run after the panels
/// drew, so the edit lands on the photo that is on screen. Left/Right presses were taken because of the focus when the
/// key pass looked: when the focus has moved since (a Tab the framework held for this pass), they are dropped, as they
/// follow that Tab and a button, say, does not pass them on.
pub(crate) fn take_horizontal(ctx: &egui::Context) -> (Vec<egui::Event>, bool) {
    let held = ctx.data_mut(|data| data.remove_temp::<HeldKeys>(held_key())).unwrap_or_default();
    if held.focus != focus_stop(ctx) {
        return (Vec::new(), held.after_edit);
    }
    (held.horizontal, held.after_edit)
}
