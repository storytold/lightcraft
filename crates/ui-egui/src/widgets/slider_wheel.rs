//! Connects Craft slider wheel ownership to egui's scroll areas. Both read the same host wheel event.

use egui::{Event, Id, InputState, Rect, TouchPhase, Ui, UiKind, Vec2};

pub(crate) struct SliderWheel;

impl egui::Plugin for SliderWheel {
    fn debug_name(&self) -> &'static str {
        "lightcraft slider wheel"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let key = owner_frame(ui);
        let Some(last) = ui.data(|data| data.get_temp::<u64>(key)) else { return };
        let frame = ui.ctx().cumulative_frame_nr();
        // A pass rerun can see the same event as the pass that claimed it. Later frames only inherit its smoothing.
        if last == frame || (last.checked_add(1) == Some(frame) && ui.input(|input| input.is_scrolling() && !has_wheel_motion(input))) {
            discard_scroll(ui, key, frame);
        } else {
            ui.data_mut(|data| data.remove::<u64>(key));
        }
    }
}

/// Use the real Craft owners of the track and any paired number field. A routed notch belongs to the slider even if
/// it is at a limit. While the pointer is over the scroll area that holds the slider, discard egui's copy before that
/// area runs, including one nested in a dialog. Elsewhere (a focused number field takes the wheel from anywhere) the
/// copy stays for what is under the pointer, such as the photo's wheel zoom.
pub(crate) fn consume_claim(ui: &Ui, owners: impl IntoIterator<Item = Id>) {
    if ui.is_enabled()
        && ui.input(has_wheel_motion)
        && !ui.is_sizing_pass()
        && !craft::ui::runtime::measure::active(ui.ctx())
        && owners.into_iter().any(|id| craft::ui::runtime::wheel::claim_token(ui.ctx(), id).is_some())
        && pointer_over_scroll_area(ui)
    {
        discard_scroll(ui, owner_frame(ui), ui.ctx().cumulative_frame_nr());
    }
}

/// Whether the pointer is over the visible part of the nearest scroll area around `ui`; false outside any.
fn pointer_over_scroll_area(ui: &Ui) -> bool {
    let Some(room) = ui.stack().iter().find(|stack| stack.kind() == Some(UiKind::ScrollArea)).and_then(|area| area.parent.as_ref()) else {
        return false;
    };
    // The width is the room the area was placed in, so its scroll bar counts; the height is what it clips to.
    let visible = Rect::from_x_y_ranges(room.max_rect.x_range(), ui.clip_rect().y_range()).intersect(room.max_rect);
    ui.ctx().rect_contains_pointer(ui.layer_id(), visible)
}

fn owner_frame(ui: &Ui) -> Id {
    Id::unique(("lightcraft-slider-wheel", ui.ctx().viewport_id()))
}

fn has_wheel_motion(input: &InputState) -> bool {
    input.raw.events.iter().any(|event| matches!(event, Event::MouseWheel { phase: TouchPhase::Move, delta, .. } if *delta != Vec2::ZERO))
}

fn discard_scroll(ui: &Ui, key: Id, frame: u64) {
    ui.input_mut(|input| input.smooth_scroll_delta = Vec2::ZERO);
    ui.data_mut(|data| data.insert_temp(key, frame));
}
