//! The vertical tool strip at the far right (Presets, Edit, Crop, Remove, Masking, Red Eye …).

use egui::vec2;
use serde_json::json;

use crate::LightcraftApp;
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
    egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 8 }).stroke(egui::Stroke::new(1.0, t.divider))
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
    egui::Panel::right("tool_strip").exact_size(t.strip_w).resizable(false).frame(panel_frame(&t)).show(ui, |ui| {
        crate::widgets::announce_region(ui, egui::accesskit::Role::Toolbar, crate::i18n::tr("Tool strip"));
        let has_photo = app.session.active().is_some();
        // Keywords and Info sit at the bottom, ending at the bottom margin as Presets starts at the top one.
        // When the strip is too short for both groups (a short window, a large interface zoom: issue #4711),
        // they follow More instead, and the strip scrolls, so no button covers another or is out of reach.
        // The top group's height is the one it had last frame (it changes only with the theme and zoom).
        let top_id = ui.scope_id().with("top-group-height");
        let top_h = ui.data(|d| d.get_temp::<f32>(top_id)).unwrap_or(0.0);
        let height = ui.available_height();
        let top = if top_h + GAP + BOTTOM_H <= height {
            let top = top_group(app, ui, &t, has_photo);
            let bottom = ui.max_rect().bottom();
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(egui::pos2(ui.max_rect().left(), bottom - BOTTOM_H), ui.max_rect().right_bottom())),
            );
            bottom_group(app, &mut child, &t, has_photo);
            top
        } else {
            egui::ScrollArea::vertical()
                .id_salt("tool-strip")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    let top = top_group(app, ui, &t, has_photo);
                    bottom_group(app, ui, &t, has_photo);
                    // Tab to a button below the fold scrolls it into view
                    super::scroll_focus::reveal_focus(ui, egui::Id::unique("tool-strip-scroll-focus"));
                    top
                })
                .inner
        };
        ui.data_mut(|d| d.insert_temp(top_id, top));
    });
}

/// Height of the bottom group (Keywords and Info): two buttons and one gap.
const BOTTOM_H: f32 = 2.0 * BUTTON_H + GAP;

/// Presets to More, from the top; returns the group's height.
fn top_group(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, has_photo: bool) -> f32 {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        let sz = vec2(t.strip_w, BUTTON_H);
        if icon_button(ui, "presets", Icon::Presets, sz, app.ui.presets, has_photo, "Presets (Shift+P)").clicked() {
            let _ = app.run("panel.presets", json!({}));
        }
        for (id, icon, panel, tip) in [
            ("edit", Icon::Sliders, RightPanel::Edit, "Edit (E)"),
            ("crop", Icon::Crop, RightPanel::Crop, "Crop & Rotate (C)"),
            ("remove", Icon::Eraser, RightPanel::Remove, "Remove (H)"),
            ("masking", Icon::Mask, RightPanel::Masking, "Masking (M)"),
            ("redeye", Icon::Eye, RightPanel::RedEye, "Red Eye"),
        ] {
            let on = app.ui.right == panel || (panel == RightPanel::Edit && app.ui.right == RightPanel::Profiles);
            if icon_button(ui, id, icon, sz, on, has_photo, tip).clicked() {
                let _ = app.run(&format!("panel.{id}"), json!({}));
            }
            if id == "edit" {
                separator(ui, t);
            }
        }
        separator(ui, t);
        if icon_button(ui, "versions", Icon::Versions, sz, app.ui.right == RightPanel::Versions, has_photo, "Versions (Shift+V)").clicked() {
            let _ = app.run("panel.versions", json!({}));
        }
        if icon_button(ui, "activity", Icon::Activity, sz, app.ui.right == RightPanel::Activity, true, "History & Activity (Y)").clicked() {
            let _ = app.run("panel.activity", json!({}));
        }
        if icon_button(ui, "more", Icon::More, sz, false, true, "More").clicked() {
            app.ui.dialog = Some(crate::state::Dialog::About);
        }
    })
    .response
    .rect
    .height()
}

/// Keywords and Info.
fn bottom_group(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, has_photo: bool) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        let sz = vec2(t.strip_w, BUTTON_H);
        if icon_button(ui, "keywords", Icon::Tag, sz, app.ui.right == RightPanel::Keywords, has_photo, "Keywords (K)").clicked() {
            let _ = app.run("panel.keywords", json!({}));
        }
        if icon_button(ui, "info", Icon::Info, sz, app.ui.right == RightPanel::Info, has_photo, "Info (I)").clicked() {
            let _ = app.run("panel.info", json!({}));
        }
    });
}

fn separator(ui: &mut egui::Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(t.strip_w - 16.0, 1.0), egui::Sense::hover());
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

    /// Issue #4711: in a window too short for both groups (the app's minimum size, or a large interface
    /// zoom), the buttons overlapped and More was drawn under Keywords. Now no button covers another, and
    /// each one shows, at the top or once the strip is scrolled down.
    #[test]
    fn in_a_short_strip_no_button_covers_another_and_each_can_be_reached() {
        for (size, zoom) in [([900.0, 560.0], 1.0), ([1280.0, 800.0], 1.5), ([1600.0, 1000.0], 2.0), ([1600.0, 1000.0], 1.0)] {
            let case = format!("{}x{} at zoom {zoom}", size[0], size[1]);
            let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
            app.ui.settings.gpu = false;
            let mut h = crate::headless::Headless::new(app, size, 1.0);
            h.view.ctx.set_zoom_factor(zoom);
            for _ in 0..4 {
                h.step();
            }
            let before = buttons(&h);
            for pair in before.windows(2) {
                let ((a, ra, _), (b, rb, _)) = (pair[0], pair[1]);
                assert!(rb.top() >= ra.bottom(), "{case}: {b} {rb:?} overlaps {a} {ra:?}");
            }
            assert!(before[0].2, "{case}: Presets shows");
            // scroll the strip all the way down
            let over = before[0].1.center();
            h.app.synthetic.push(egui::Event::PointerMoved(over));
            h.app.synthetic.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -2000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            });
            for _ in 0..60 {
                h.step();
            }
            let after = buttons(&h);
            for ((id, _, shown_before), (_, _, shown_after)) in before.iter().zip(&after) {
                assert!(*shown_before || *shown_after, "{case}: {id} never shows");
            }
            if size == [1600.0, 1000.0] && zoom == 1.0 {
                // with room for both groups the layout is as before: nothing scrolls, Info ends at the bottom
                assert!(before.iter().all(|b| b.2), "{case}: every button shows");
                assert_eq!(before.iter().map(|b| b.1).collect::<Vec<_>>(), after.iter().map(|b| b.1).collect::<Vec<_>>(), "{case}: nothing scrolls");
                let gap = before[9].1.top() - before[8].1.bottom();
                assert!(gap > 100.0, "{case}: Keywords stays at the bottom, {gap} below More");
            }
        }
    }

    /// In a strip too short for both groups, Tab to Keywords and Info scrolls them into view, so the keyboard
    /// focus is never on a button out of sight.
    #[test]
    fn in_a_short_strip_tab_brings_the_focused_button_into_view() {
        // (with a photo open, so every button takes the focus)
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        assert!(app.session.active().is_some(), "the demo opens a photo");
        app.ui.settings.gpu = false;
        let mut h = crate::headless::Headless::new(app, [900.0, 560.0], 1.0);
        for _ in 0..4 {
            h.step();
        }
        assert!(!buttons(&h)[10].2, "Info starts out of view");
        let mut reached = Vec::new();
        for _ in 0..300 {
            for pressed in [true, false] {
                h.app.synthetic.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
                h.step();
            }
            // (the scroll is animated)
            for _ in 0..30 {
                h.step();
            }
            let Some(focused) = craft::ui::runtime::focus::focused_rec(&h.view.ctx) else { continue };
            for (id, _, shown) in buttons(&h) {
                let hit = crate::control::widget_hit(&h.app, id).expect("registered");
                if hit.id == focused.stop.id && !reached.contains(&id) {
                    assert!(shown, "{id} has the keyboard focus but is out of view");
                    reached.push(id);
                }
            }
            if reached.contains(&"icon:info") {
                break;
            }
        }
        assert!(reached.contains(&"icon:keywords") && reached.contains(&"icon:info"), "Tab reaches Keywords and Info: {reached:?}");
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
