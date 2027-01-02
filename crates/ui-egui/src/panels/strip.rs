//! The vertical tool strip at the far right (Presets, Edit, Crop, Remove, Masking, Red Eye …).

use egui::vec2;
use serde_json::json;

use crate::LightcraftApp;
use crate::docking::Panel;
use crate::icons::Icon;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::icon_button;

/// Height of one tool button.
const BUTTON_H: f32 = 40.0;
/// Space between tool buttons.
const GAP: f32 = 6.0;

/// Keep one definition of the actual Panel frame for drawing and its intrinsic reservation.
fn panel_frame(t: &Tokens) -> egui::Frame {
    egui::Frame::NONE
        .fill(t.chrome)
        .inner_margin(egui::Margin::symmetric(0, craft::theme::Space::S8.px() as i8))
        .stroke(egui::Stroke::new(1.0, t.divider))
}

/// Panel's documented separator is outside the frame, in its inner-facing outer margin.
/// Resolve that public style metric without drawing controls or creating an egui hit owner.
fn frame_with_separator(mut frame: egui::Frame, style: &egui::Style) -> egui::Frame {
    let separator = style.visuals.widgets.noninteractive.bg_stroke.width.round() as i8;
    frame.outer_margin.left = frame.outer_margin.left.saturating_add(separator);
    frame
}

fn centered_reservation(outer_width: f32, child_width: f32, frame: egui::Frame) -> f32 {
    let content_width = (outer_width - frame.total_margin().sum().x).max(0.0);
    let centered_overflow = (child_width - content_width).max(0.0) / 2.0;
    (outer_width - centered_overflow).max(0.0)
}

/// The room the existing fixed-width, centered-content Panel actually leaves unavailable to
/// its neighbor. Its frame response can extend past the host; shell reservation must not
/// confuse this consumed extent with the Panel's requested presentation width.
pub(crate) fn shell_extent(ctx: &egui::Context) -> f32 {
    let t = Tokens::get(ctx);
    let frame = frame_with_separator(panel_frame(&t), &ctx.global_style());
    centered_reservation(t.strip_w, t.strip_w, frame)
}

fn presentation_rect(mut slot: egui::Rect, width: f32, rtl: bool) -> egui::Rect {
    if rtl {
        slot.max.x = slot.min.x + width;
    } else {
        slot.min.x = slot.max.x - width;
    }
    slot
}

/// Draw exactly once in the original presentation footprint, independently of the consumed
/// extent. Merely narrowing the parent would narrow the content again and move every button.
/// The outside edge stays fixed in both directions; only the inside clip grows to the same
/// footprint the old declared-width slot supplied. The viewport still bounds every hit/paint.
pub(crate) fn show_in_shell(app: &mut LightcraftApp, ui: &mut egui::Ui, rtl: bool) {
    let width = Tokens::get(ui.ctx()).strip_w;
    let rect = presentation_rect(ui.max_rect(), width, rtl);
    let mut clip = ui.clip_rect();
    if rtl {
        clip.max.x = clip.max.x.max(rect.max.x);
    } else {
        clip.min.x = clip.min.x.min(rect.min.x);
    }
    let clip = clip.intersect(rect).intersect(ui.ctx().content_rect());
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("legacy-tool-strip-frame").max_rect(rect));
    child.set_clip_rect(clip);
    show(app, &mut child);
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let panel =
        if crate::i18n::ui_direction(crate::i18n::language()).is_rtl() { egui::Panel::left("tool_strip") } else { egui::Panel::right("tool_strip") };
    panel.exact_size(t.strip_w).resizable(false).frame(panel_frame(&t)).show(ui, |ui| {
        crate::widgets::announce_region(ui, egui::accesskit::Role::Toolbar, crate::i18n::tr("Tool strip"));
        let has_photo = app.session.active().is_some();
        // Keywords and Info sit at the bottom, ending at the bottom margin as Presets starts at the top one.
        // When the strip is too short for both groups (a short window, a large interface zoom: issue #4711),
        // they follow More instead, and the strip scrolls, so no button covers another or is out of reach.
        // A strip that comes back to scrolling (the window was made short again) starts at the top.
        let scrolled_id = ui.scope_id().with("tool-strip-scrolls");
        let was_scrolling = ui.data(|d| d.get_temp::<bool>(scrolled_id)).unwrap_or(false);
        let scrolls = TOP_H + GAP + BOTTOM_H > ui.available_height();
        ui.data_mut(|d| d.insert_temp(scrolled_id, scrolls));
        if !scrolls {
            top_group(app, ui, &t, has_photo);
            let bottom = ui.max_rect().bottom();
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(egui::pos2(ui.max_rect().left(), bottom - BOTTOM_H), ui.max_rect().right_bottom())),
            );
            bottom_group(app, &mut child, &t, has_photo);
        } else {
            let mut area = egui::ScrollArea::vertical()
                .id_salt("tool-strip")
                .auto_shrink([false, false])
                // (a bar would cover the buttons' right edge; the wheel and the keyboard focus scroll the strip)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
            if !was_scrolling {
                area = area.vertical_scroll_offset(0.0);
            }
            area.show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                top_group(app, ui, &t, has_photo);
                bottom_group(app, ui, &t, has_photo);
                reveal_focused_button(ui);
            });
        }
    });
}

/// Scrolls the strip to a button the keyboard focus has just moved to, when it is out of view: whether the focus
/// came from another strip button or from outside the strip (Shift+Tab into Info from the region after it, Tab into
/// Presets after the strip was scrolled down). Call it last in the strip's scroll body.
fn reveal_focused_button(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(&ctx) {
        return;
    }
    let key = egui::Id::unique("tool-strip-focus");
    let now = craft::ui::runtime::focus::focused_rec(&ctx).map(|rec| rec.stop.id);
    let before = ui.data(|d| d.get_temp::<Option<egui::Id>>(key)).flatten();
    ui.data_mut(|d| d.insert_temp(key, now));
    // only a focus that has just moved, without a press (a click focuses what is under the pointer, on screen
    // already); a button that keeps the focus while the wheel scrolls it away stays scrolled away
    let Some(id) = now else { return };
    if before == Some(id) || ui.input(|i| i.pointer.any_down()) {
        return;
    }
    let Some(response) = ctx.read_response(id) else { return };
    let rect = response.rect;
    // only a button of this strip: drawn on its layer, inside what its body laid out
    if response.layer_id != ui.layer_id() || !rect.is_finite() || !ui.min_rect().expand(1.0).contains_rect(rect) || ui.clip_rect().contains_rect(rect)
    {
        return;
    }
    ui.scroll_to_rect(rect, None);
    ctx.request_discard("the keyboard focus moved to a tool-strip button out of view");
}

/// Height of the top group (Presets to More): nine buttons, two separators and the gaps between those eleven.
const TOP_H: f32 = 9.0 * BUTTON_H + 2.0 * SEPARATOR_H + 10.0 * GAP;
/// Height of a separator line.
const SEPARATOR_H: f32 = 1.0;

/// Height of the bottom group (Keywords and Info): two buttons and one gap.
const BOTTOM_H: f32 = 2.0 * BUTTON_H + GAP;

/// Presets to More, from the top ([`TOP_H`] high).
fn top_group(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, has_photo: bool) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        let sz = vec2(t.strip_w, BUTTON_H);
        let presets = icon_button(ui, "presets", Icon::Presets, sz, app.ui.presets, has_photo || app.ui.presets, "Presets (Shift+P)");
        panel_menu(app, ui, &presets, Panel::Presets);
        if presets.clicked() {
            run_panel(app, ui, "panel.presets");
        }
        for (id, icon, panel, tip) in [
            ("edit", Icon::Sliders, RightPanel::Edit, "Edit (E)"),
            ("crop", Icon::Crop, RightPanel::Crop, "Crop & Geometry (C)"),
            ("remove", Icon::Eraser, RightPanel::Remove, "Remove (H)"),
            ("masking", Icon::Mask, RightPanel::Masking, "Masking (M)"),
            ("redeye", Icon::RedEye, RightPanel::RedEye, "Red Eye"),
        ] {
            let on = app.ui.right == panel || (panel == RightPanel::Edit && app.ui.right == RightPanel::Profiles);
            let response = icon_button(ui, id, icon, sz, on, has_photo || on, tip);
            panel_menu(app, ui, &response, Panel::Tools);
            if response.clicked() {
                run_panel(app, ui, &format!("panel.{id}"));
            }
            if id == "edit" {
                separator(ui, t);
            }
        }
        separator(ui, t);
        let response = icon_button(
            ui,
            "versions",
            Icon::Versions,
            sz,
            app.ui.right == RightPanel::Versions,
            has_photo || app.ui.right == RightPanel::Versions,
            "Versions (Shift+V)",
        );
        panel_menu(app, ui, &response, Panel::Tools);
        if response.clicked() {
            run_panel(app, ui, "panel.versions");
        }
        let response = icon_button(ui, "activity", Icon::Activity, sz, app.ui.right == RightPanel::Activity, true, "History & Activity (Y)");
        panel_menu(app, ui, &response, Panel::Tools);
        if response.clicked() {
            run_panel(app, ui, "panel.activity");
        }
        if icon_button(ui, "more", Icon::More, sz, false, true, "More").clicked() {
            app.ui.dialog = Some(crate::state::Dialog::About);
        }
    });
}

/// Keywords and Info.
fn bottom_group(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, has_photo: bool) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        let sz = vec2(t.strip_w, BUTTON_H);
        let response = icon_button(
            ui,
            "keywords",
            Icon::Tag,
            sz,
            app.ui.right == RightPanel::Keywords,
            has_photo || app.ui.right == RightPanel::Keywords,
            "Keywords (K)",
        );
        panel_menu(app, ui, &response, Panel::Tools);
        if response.clicked() {
            run_panel(app, ui, "panel.keywords");
        }
        let response =
            icon_button(ui, "info", Icon::Info, sz, app.ui.right == RightPanel::Info, has_photo || app.ui.right == RightPanel::Info, "Info (I)");
        panel_menu(app, ui, &response, Panel::Tools);
        if response.clicked() {
            run_panel(app, ui, "panel.info");
        }
    });
}

/// A click on a strip icon: its panel command, whose refusal (a locked workspace keeps its panels) is said in a toast.
fn run_panel(app: &mut LightcraftApp, ui: &egui::Ui, command: &str) {
    if let Err(error) = app.run(command, json!({})) {
        app.toast_error(ui.ctx(), error);
    }
}

/// The fixed tool rail remains reachable when a panel is an icon, a background tab or floating.
/// Reuse the docking commands so closing keeps the other panel and grouping remembers its place.
fn panel_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, response: &egui::Response, panel: Panel) {
    let (label, open, target, target_open, target_label) = match panel {
        Panel::Presets => ("Presets", app.ui.presets, Panel::Tools, app.ui.right != RightPanel::None, "Tools"),
        _ => ("Tools", app.ui.right != RightPanel::None, Panel::Presets, app.ui.presets, "Presets"),
    };
    let can_close = open && app.ui.docking.as_ref().is_none_or(|workspace| !workspace.locked);
    let mut action = None;
    crate::panels::detail::host::context_menu(ui, response, crate::i18n::tr(label), |ui| {
        let close_name = format!("menu:panel-close-{}", panel.id());
        if crate::widgets::menu_row(ui, &close_name, Some(&close_name), crate::i18n::tr("Close panel"), None, false, can_close) {
            action = Some(json!({"operation": "close", "panel": panel}));
        }
        let group = craft::ui::menu::Menu::submenu_row_enabled(ui, crate::i18n::tr("Move to group"), can_close && target_open, |ui, _| {
            let target_name = format!("menu:panel-target-{}", target.id());
            if crate::widgets::menu_row(ui, &target_name, Some(&target_name), crate::i18n::tr(target_label), None, false, can_close && target_open) {
                action = Some(json!({"operation": "move", "panel": panel, "target": target, "zone": "center"}));
            }
        });
        if crate::panels::detail::host::live(ui) {
            crate::widgets::register_response(format!("menu:panel-group-{}", panel.id()), group.response.rect, &group.response);
        }
    });
    if let Some(params) = action
        && let Err(error) = app.run("ui.dock", params)
    {
        app.toast_error(ui.ctx(), error);
    }
}

fn separator(ui: &mut egui::Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(t.strip_w - 16.0, SEPARATOR_H), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, t.button_border.gamma_multiply(0.7));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use crate::headless::HeadlessView;

    #[test]
    fn info_ends_as_far_above_the_bottom_as_presets_starts_below_the_top() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        let mut view = HeadlessView::new();
        let mut widgets = vec![];
        for frame in 0..3 {
            let raw = HeadlessView::raw_input(vec2(300.0, 700.0), 1.0, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| show(&mut app, ui));
            widgets = crate::widgets::take_registry(&view.ctx);
        }
        let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not registered")).1;
        let (presets, keywords, info) = (rect("icon:presets"), rect("icon:keywords"), rect("icon:info"));
        let (top, bottom) = (presets.top(), 700.0 - info.bottom());
        assert!((top - bottom).abs() < 0.5, "Presets starts {top} below the top, Info ends {bottom} above the bottom");
        assert_eq!(info.top() - keywords.bottom(), GAP, "the bottom buttons are spaced like the top ones");
    }

    const BUTTONS: [&str; 11] = [
        "icon:presets",
        "icon:edit",
        "icon:crop",
        "icon:remove",
        "icon:masking",
        "icon:redeye",
        "icon:versions",
        "icon:activity",
        "icon:more",
        "icon:keywords",
        "icon:info",
    ];

    /// Each strip button's rect and whether all of it shows (and takes clicks) in the window.
    fn buttons(h: &crate::headless::Headless) -> Vec<(&'static str, egui::Rect, bool)> {
        BUTTONS
            .iter()
            .map(|id| {
                let rect = crate::control::widget_rect(&h.app, id).unwrap_or_else(|| panic!("{id} not registered"));
                let hit = crate::control::widget_hit(&h.app, id).unwrap_or_else(|| panic!("{id} has no widget"));
                let shown = hit.interact_rect.intersect(h.view.ctx.content_rect());
                (*id, rect, shown.is_positive() && shown.height() >= rect.height() - 0.5)
            })
            .collect()
    }

    fn assert_no_overlap(buttons: &[(&str, egui::Rect, bool)], case: &str) {
        for pair in buttons.windows(2) {
            let ((a, ra, _), (b, rb, _)) = (pair[0], pair[1]);
            assert!(rb.top() >= ra.bottom(), "{case}: {b} {rb:?} overlaps {a} {ra:?}");
        }
    }

    /// Steps the app until the strip's buttons stop moving (its scroll is animated).
    fn settle(h: &mut crate::headless::Headless) {
        let (mut last, mut still) = (Vec::new(), 0);
        for _ in 0..60 {
            h.step();
            let now: Vec<_> = BUTTONS.iter().map(|id| crate::control::widget_rect(&h.app, id)).collect();
            still = if now == last { still + 1 } else { 0 };
            if still == 3 {
                return;
            }
            last = now;
        }
    }

    /// Turns the wheel over the strip, all the way up (`dy` > 0) or down.
    fn wheel(h: &mut crate::headless::Headless, dy: f32) {
        let over = egui::pos2(buttons(h)[0].1.center().x, h.view.ctx.content_rect().center().y);
        h.app.synthetic.push(egui::Event::PointerMoved(over));
        h.app.synthetic.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, dy),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        });
        settle(h);
        // (the pointer stays over the strip; a key press comes after the wheel's gesture has wound down)
        for _ in 0..120 {
            h.step();
        }
        settle(h);
    }

    /// The strip button with the keyboard focus, and whether all of it shows.
    fn focused_button(h: &crate::headless::Headless) -> Option<(&'static str, bool)> {
        let focused = craft::ui::runtime::focus::focused_rec(&h.view.ctx)?.stop.id;
        buttons(h)
            .into_iter()
            .find(|(id, ..)| crate::control::widget_hit(&h.app, id).is_some_and(|hit| hit.id == focused))
            .map(|(id, _, shown)| (id, shown))
    }

    /// Presses Tab (or Shift+Tab) until the focus is on `until` (`None`: until it leaves the strip), checking
    /// that each strip button the focus lands on shows in full.
    fn walk(h: &mut crate::headless::Headless, shift: bool, until: Option<&str>, case: &str) {
        let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        // (more presses than the app has focus stops before the strip)
        for _ in 0..40 {
            for pressed in [true, false] {
                h.app.synthetic.push(egui::Event::Key { key: egui::Key::Tab, physical_key: None, pressed, repeat: false, modifiers });
                h.step();
            }
            settle(h);
            let focused = focused_button(h);
            if let Some((id, shown)) = focused {
                assert!(shown, "{case}: {id} has the keyboard focus but is out of view");
            }
            if focused.map(|f| f.0) == until {
                return;
            }
        }
        panic!("{case}: the focus never reached {until:?}");
    }

    /// Issue #4711: in a window too short for both groups (the app's minimum size, or a large interface
    /// zoom), the buttons overlapped and More was drawn under Keywords. Now no button covers another, from the
    /// first frame, and each one shows, at the top or once the strip is scrolled down.
    #[test]
    fn in_a_short_strip_no_button_covers_another_and_each_can_be_reached() {
        for (size, zoom) in [([900.0, 560.0], 1.0), ([1280.0, 800.0], 1.5), ([1600.0, 1000.0], 2.0), ([1600.0, 1000.0], 1.0)] {
            let case = format!("{}x{} at zoom {zoom}", size[0], size[1]);
            let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
            app.ui.settings.gpu = false;
            let mut h = crate::headless::Headless::new(app, size, 1.0);
            h.view.ctx.set_zoom_factor(zoom);
            for frame in 0..4 {
                h.step();
                if crate::control::widget_rect(&h.app, "icon:info").is_some() {
                    assert_no_overlap(&buttons(&h), &format!("{case}, frame {frame}"));
                }
            }
            let before = buttons(&h);
            assert!(before[0].2, "{case}: Presets shows");
            let (presets, more) = (before[0].1, before[8].1);
            assert!((more.bottom() - presets.top() - TOP_H).abs() < 0.5, "{case}: Presets to More is {TOP_H} high");
            wheel(&mut h, -2000.0);
            let after = buttons(&h);
            for ((id, _, shown_before), (_, _, shown_after)) in before.iter().zip(&after) {
                assert!(*shown_before || *shown_after, "{case}: {id} never shows");
            }
            if size == [1600.0, 1000.0] && zoom == 1.0 {
                // with room for both groups the layout is as before: nothing scrolls, and Info ends as far above
                // the strip's bottom as Presets starts below its top
                assert!(before.iter().all(|b| b.2), "{case}: every button shows");
                assert_eq!(before.iter().map(|b| b.1).collect::<Vec<_>>(), after.iter().map(|b| b.1).collect::<Vec<_>>(), "{case}: nothing scrolls");
                let strip = h.view.ctx.content_rect(); // (the strip runs from under the top bar to the window's bottom)
                let (top, bottom) = (presets.top() - Tokens::get(&h.view.ctx).top_bar_h, strip.bottom() - before[10].1.bottom());
                assert!((top - bottom).abs() < 0.5, "{case}: Presets starts {top} below the strip's top, Info ends {bottom} above its bottom");
            }
        }
    }

    /// In a strip that scrolls, a press near a button's right edge goes to the button: no scroll bar is drawn over it.
    #[test]
    fn in_a_short_strip_the_right_edge_of_a_button_takes_its_click() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        app.ui.settings.gpu = false;
        let mut h = crate::headless::Headless::new(app, [900.0, 560.0], 1.0);
        settle(&mut h);
        let crop = buttons(&h)[2].1;
        let at = egui::pos2(crop.right() - 4.0, crop.center().y);
        h.app.synthetic.push(egui::Event::PointerMoved(at));
        settle(&mut h);
        for pressed in [true, false] {
            h.app.synthetic.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
        }
        settle(&mut h);
        assert_eq!(h.app.ui.right, RightPanel::Crop, "the press at {at:?} opens Crop");
    }

    /// A strip scrolled down, then made tall enough for both groups, then short again, starts again at the top,
    /// with Presets in view.
    #[test]
    fn a_strip_that_scrolls_again_starts_at_the_top() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        app.ui.settings.gpu = false;
        let mut h = crate::headless::Headless::new(app, [900.0, 560.0], 1.0);
        settle(&mut h);
        wheel(&mut h, -2000.0);
        assert!(!buttons(&h)[0].2, "scrolled down, Presets is out of view");
        h.size = vec2(900.0, 1000.0);
        settle(&mut h);
        assert!(buttons(&h).iter().all(|b| b.2), "tall enough, every button shows");
        h.size = vec2(900.0, 560.0);
        settle(&mut h);
        assert!(buttons(&h)[0].2, "short again, the strip starts at the top");
    }

    /// In a strip too short for both groups, the keyboard focus is never on a button out of sight: not on a walk
    /// down the strip, not on Shift+Tab into Info from the region after the strip while it shows its top, and not on
    /// Tab into Presets while the strip is scrolled down.
    #[test]
    fn in_a_short_strip_the_focused_button_is_brought_into_view() {
        // (with a photo open, so every button takes the focus)
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        assert!(app.session.active().is_some(), "the demo opens a photo");
        app.ui.settings.gpu = false;
        let mut h = crate::headless::Headless::new(app, [900.0, 560.0], 1.0);
        settle(&mut h);
        assert!(!buttons(&h)[10].2, "Info starts out of view");
        walk(&mut h, false, Some("icon:info"), "Tab down the strip");
        walk(&mut h, false, None, "Tab out of the strip");
        wheel(&mut h, 2000.0);
        assert!(!buttons(&h)[10].2, "Info is out of view again");
        walk(&mut h, true, Some("icon:info"), "Shift+Tab into Info from after the strip");
        walk(&mut h, true, None, "Shift+Tab up and out of the strip");
        wheel(&mut h, -2000.0);
        assert!(!buttons(&h)[0].2, "Presets is out of view");
        walk(&mut h, false, Some("icon:presets"), "Tab into Presets from before the strip");
    }
}

#[cfg(test)]
mod intrinsic_reservation_tests {
    use super::*;
    use crate::headless::HeadlessView;

    #[test]
    fn intrinsic_extent_matches_actual_panel_with_and_without_overflow() {
        for width in [1025.0, 1400.0] {
            for scale in [1.0, 1.25, 2.0] {
                for child_width in [32.0, 48.0] {
                    for stroke in [0.0, 1.0, 2.0] {
                        let mut view = HeadlessView::new();
                        for frame_index in 0..3 {
                            let raw = HeadlessView::raw_input(vec2(width, 768.0), scale, frame_index as f64 / 60.0, vec![]);
                            view.run(raw, |ui| {
                                let frame = egui::Frame::NONE.stroke(egui::Stroke::new(stroke, egui::Color32::GRAY));
                                let expected = centered_reservation(48.0, child_width, frame_with_separator(frame, ui.style()));
                                let root = ui.available_rect_before_wrap();
                                egui::Panel::right("intrinsic-regression").exact_size(48.0).resizable(false).frame(frame).show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.allocate_exact_size(vec2(child_width, 40.0), egui::Sense::hover());
                                    });
                                });
                                let actual = root.right() - ui.available_rect_before_wrap().right();
                                assert_eq!(actual, expected, "width={width} scale={scale} child={child_width} stroke={stroke}");
                                if child_width == 32.0 {
                                    assert_eq!(actual, 48.0, "a non-overflowing child must not receive a parity offset");
                                }
                            });
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn presentation_footprint_is_unchanged_on_both_end_sides() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let width = Tokens::get(&ctx).strip_w;
        let extent = shell_extent(&ctx);
        for outer in [1025.0, 1400.0] {
            for rtl in [false, true] {
                let slot = if rtl {
                    egui::Rect::from_min_max(egui::pos2(0.0, 42.0), egui::pos2(extent, 768.0))
                } else {
                    egui::Rect::from_min_max(egui::pos2(outer - extent, 42.0), egui::pos2(outer, 768.0))
                };
                let rect = presentation_rect(slot, width, rtl);
                assert_eq!(rect.width(), width);
                assert_eq!((rect.top(), rect.bottom()), (slot.top(), slot.bottom()));
                if rtl {
                    assert_eq!((rect.left(), rect.right()), (0.0, width));
                } else {
                    assert_eq!((rect.left(), rect.right()), (outer - width, outer));
                }
            }
        }
    }
}
