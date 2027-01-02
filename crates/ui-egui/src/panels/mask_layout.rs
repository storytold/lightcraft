//! Layout pieces of the Masking panel: the overlay row and foldable groups of mask adjustments.

use craft::theme::TypeRole;
use egui::{Rect, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, Mask};
use lightcraft_pipeline::MaskView;
use serde_json::json;

use super::controls::{Fill, Hit, measuring};
use super::{LOCAL, local_get, mask_local_scalar};
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::one_line;

/// A foldable group of a mask's sliders: its section id (`section:{id}`), title, the engine section its eye switches
/// ([`Mask::SECTIONS`]) and the ids of its `LOCAL` sliders.
pub(super) struct Group {
    pub id: &'static str,
    pub title: &'static str,
    pub section: &'static str,
    pub sliders: &'static [&'static str],
}

/// The groups of sliders, in the order the panel shows them ([`groups`] puts the Curve after Light). Lens Blur has its
/// own block.
pub(super) const GROUPS: &[Group] = &[
    Group { id: "maskLight", title: "Light", section: "tone", sliders: &["exposure", "contrast", "highlights", "shadows", "whites", "blacks"] },
    Group { id: "maskColor", title: "Color", section: "color", sliders: &["temp", "tint", "hue", "saturation"] },
    Group { id: "maskEffectsGroup", title: "Effects", section: "effects", sliders: &["texture", "clarity", "dehaze", "grain"] },
    Group { id: "maskDetail", title: "Detail", section: "detail", sliders: &["sharpness", "noise", "moire", "defringe"] },
];

/// The sliders of `group`, as `LOCAL` specifies them.
pub(super) fn group_specs(group: &Group) -> impl Iterator<Item = &'static ControlSpec> + '_ {
    group.sliders.iter().filter_map(|id| LOCAL.iter().find(|s| s.id == *id))
}

/// The group of the mask's Curve, after Light; closed at first.
pub(super) const CURVE_GROUP: &str = "maskCurve";

/// The group of the mask's Point Color, after the sliders' groups; closed at first.
pub(super) const POINT_COLOR_GROUP: &str = "maskPointColor";
pub(super) const GRADING_GROUP: &str = "maskGrading";

/// The groups of sliders, each open one with its sliders, with the Curve after Light, then Color Mixer, Point Color and Color Grading.
pub(super) fn groups(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, m: &Mask) {
    for group in GROUPS {
        let changed = group_specs(group).any(|s| local_get(&m.adjust, s.id).abs() > f64::EPSILON);
        if group_header(app, ui, m, (group.id, group.title, group.section), changed, Some(false)) {
            for s in group_specs(group) {
                mask_local_scalar(app, ui, (photo, m.id), s, local_get(&m.adjust, s.id));
            }
        }
        if group.id == "maskLight" {
            curve_group(app, ui, photo, m);
        }
    }
    if app.session.active() == Some(photo) && app.session.active_mask == Some(m.id) {
        let bw = app.session.develop_of(photo).is_some_and(|d| crate::is_bw(&d));
        ui.push_id((super::mixer::GROUP, app.session.library_generation(), photo, m.id), |ui| {
            if group_header(app, ui, m, (super::mixer::GROUP, "Color Mixer", "mixer"), !bw && !m.mixer.is_neutral(), (!bw).then_some(true)) {
                if bw {
                    ui.label(crate::i18n::tr("Color Mixer has no effect in black and white."));
                }
                ui.add_enabled_ui(!bw, |ui| super::mixer::show(app, ui, photo, m.id));
            }
        });
    }
    let open = group_header(app, ui, m, (POINT_COLOR_GROUP, "Point Color", "pointColor"), !m.point_colors.is_empty(), Some(false));
    if open {
        super::super::edit::mask_point_color(app, ui, m.id, &m.point_colors);
    } else if app.ui.tool == "maskPointColor" {
        // the eyedropper only lives while its block is shown
        app.ui.tool.clear();
    }
    if group_header(app, ui, m, (GRADING_GROUP, "Color Grading", "grading"), !m.grading.is_default(), Some(false)) {
        super::super::edit::mask_grading(app, ui, photo, m);
    }
}

/// The mask's own point curves: the Tone Curve's editor, for the mask.
fn curve_group(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, m: &Mask) {
    use super::super::edit::{CurveTarget, curve_editor};
    if group_header(app, ui, m, (CURVE_GROUP, "Curve", "curve"), !m.curve.is_identity(), Some(false))
        && let Some(d) = app.session.develop_of(photo)
    {
        curve_editor(app, ui, photo, &d, CurveTarget::Mask(m.id));
    }
}

/// A group's header: it folds the group (kept in `mask_open_groups`) and has the mask's eye for its engine `section`
/// (`mask.sectionEnabled`, one undo step; a section that is off keeps its values). The mixer and grading eyes are reachable
/// by Tab even with the pointer away. A folded group that is `changed` says so. Returns whether the group is open.
fn group_header(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    m: &Mask,
    (id, title, section): (&str, &str, &str),
    changed: bool,
    always_show_eye: Option<bool>,
) -> bool {
    let open = app.ui.mask_group_open(id);
    let on = m.section_enabled(section);
    let (head, toggled) = if always_show_eye == Some(true) {
        crate::widgets::section_header_with_eye(ui, id, title, open, on)
    } else {
        let eye_label = (id == GRADING_GROUP).then(|| format!("{} ({})", crate::i18n::tr(title), crate::i18n::tr("Show / hide")));
        crate::widgets::section_header_with_eye_label(ui, id, title, open, always_show_eye.map(|_| on), false, eye_label)
    };
    if !open && changed {
        changed_mark(ui, head.rect, id);
    }
    // (a pass that only measures the panel sees the click too: it would toggle twice)
    if !measuring(ui) {
        if let Some(on) = toggled {
            if let Err(error) = app.run("mask.sectionEnabled", json!({"id": m.id, "section": section, "enabled": on})) {
                app.toast_error(ui.ctx(), error);
            }
        } else if head.clicked() {
            app.ui.toggle_mask_group(id);
        }
    }
    open
}

/// A small accent dot on a folded group's header (left of the eye's place), named "Changed" for a screen reader.
fn changed_mark(ui: &egui::Ui, header: Rect, group: &str) {
    let t = Tokens::get(ui.ctx());
    let dot = Rect::from_center_size(pos2(header.right() - 58.0, header.center().y), vec2(14.0, 14.0));
    ui.painter().circle_filled(dot.center(), 3.5, t.accent);
    if !measuring(ui) {
        let response = ui.interact(dot, ui.scope_id().with(("mask-group-changed", group)), egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, crate::i18n::tr("Changed")));
        crate::widgets::register(ui, format!("maskGroupChanged:{group}"), dot);
    }
}

/// The overlay row: Show Overlay, and the button that opens the overlay's options.
pub(super) fn overlay_row(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(6.0, 6.0)).show(ui, |ui| {
        // wraps: the two are wider than a narrow panel
        ui.horizontal_wrapped(|ui| {
            show_overlay_check(app, ui);
            options_button(app, ui);
        });
    });
}

/// Show Overlay: does what O does.
fn show_overlay_check(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::ui::contract::{Bind, Props as _, Show as _};
    let real = !measuring(ui);
    // what view.maskOverlay toggles: whether any mask overlay is on screen, not only the saved setting
    let shown = app.ui.mask_overlay_all
        || app
            .session
            .active()
            .and_then(|id| app.session.develop_of(id))
            .and_then(|d| {
                app.session.active_mask.and_then(|mid| d.masks.iter().find(|m| m.id == mid).map(|m| crate::panels::detail::overlay_shown(app, m)))
            })
            .unwrap_or(app.ui.mask_overlay);
    let out = craft::ui::choice::Checkbox::new(Bind::given(shown))
        .id_salt("mask-overlay-show")
        .label(crate::i18n::tr("Show Overlay").to_owned())
        .enabled(real)
        .show(ui);
    if real {
        crate::widgets::register_response("button:maskOverlay", out.response.rect, &out.response);
    }
    out.response.clone().on_hover_text(crate::i18n::tr("Show overlay (O)"));
    if real && ui.is_enabled() && out.events.committed().is_some() {
        // a click does what O does
        if let Err(e) = app.run("view.maskOverlay", json!({})) {
            app.toast(ui.ctx(), e);
        }
    }
}

/// The button with the overlay's colour and mode that opens its options in a popover.
fn options_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let view = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    let colored = matches!(view, MaskView::Color | MaskView::ColorOnBw);
    let key = egui::Id::unique("mask-overlay-options-popover");
    let open = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    let swatch = if colored { 18.0 } else { 0.0 };
    let (pad, chevron) = (10.0, 24.0);
    // a long mode name is cut short beside Show Overlay, so picking a mode does not move the rows below; only a panel
    // too narrow for a readable name puts the button on a line of its own
    let beside = ui.max_rect().right() - ui.cursor().left();
    let room = if beside >= 100.0 { beside } else { ui.max_rect().width().max(60.0) };
    let label = crate::i18n::tr(view.label());
    let g = one_line(ui.painter(), label, Tokens::role(ui, TypeRole::Label), t.text, (room - 2.0 * pad - swatch - chevron).max(0.0));
    let (_, r) = ui.allocate_space(vec2(2.0 * pad + swatch + g.size().x + chevron, 24.0));
    let resp = Hit::new("button:maskOverlayOptions", label)
        .fill(Fill::new(if open { t.pressed } else { t.button }, t.hover, 4.0))
        .show_at(ui, r)
        .on_hover_text(format!("{}: {label}", crate::i18n::tr("Overlay options")));
    if colored {
        let c = app.ui.mask_overlay_color;
        let dot = Rect::from_center_size(pos2(r.left() + pad + 6.0, r.center().y), vec2(12.0, 12.0));
        ui.painter().rect_filled(dot, 3.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
        ui.painter().rect_stroke(dot, 3.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
    }
    ui.painter().galley(pos2(r.left() + pad + swatch, r.center().y - g.size().y / 2.0), g, t.text);
    paint(ui.painter(), Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(14.0, 14.0)), Icon::ChevronDown, t.text_label);
    if !measuring(ui) {
        ui.ctx().accesskit_node_builder(resp.response.id, |node| node.set_expanded(open));
    }
    let clicked = resp.clicked() && !measuring(ui);
    // the popover is as wide as the panel's rows, so the opacity row has its room
    let width = ui.max_rect().width().clamp(220.0, 320.0);
    // (the popover is a layer of its own: a disabled panel has to disable it too)
    let enabled = ui.is_enabled();
    super::super::mask_effects::popover(ui, key, "Overlay options", &resp.response, clicked, |ui| {
        ui.set_width(width);
        ui.add_enabled_ui(enabled, |ui| super::overlay_options(app, ui));
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slider that no group lists would vanish from the panel.
    #[test]
    fn every_local_adjustment_but_lens_blur_is_in_exactly_one_group() {
        for spec in LOCAL.iter().filter(|spec| spec.id != "lens_blur") {
            let groups = GROUPS.iter().filter(|group| group.sliders.contains(&spec.id)).count();
            assert_eq!(groups, 1, "{} is in {groups} groups", spec.id);
        }
        for group in GROUPS {
            assert_eq!(group_specs(group).count(), group.sliders.len(), "{} names a slider that does not exist", group.id);
            assert!(group.sliders.iter().all(|id| *id != "lens_blur"), "Lens Blur has its own block");
        }
    }
}
