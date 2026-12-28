//! Point Color's picture of the selected sample's shifts: a field of the reachable hue (across) and saturation (up)
//! shifts, a luminance strip beside it and the sampled and shifted colours below. It edits the same values as the
//! Hue, Saturation and Luminance sliders.

use craft::behavior::{Axis, EditEvent, EditEvents, Mixed};
use craft::theme::TypeRole;
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::primitives::ContentPainterCx;
use craft::ui::runtime::env::{Env, WheelScope, with_env};
use craft::ui::value_drag::{DragModifier, DragModifiers, PointMark, PointPicker, Slider};
use egui::{Color32, CornerRadius, Mesh, Rect, Sense, Shape, Stroke, pos2, vec2};
use lightcraft_develop::{ControlSpec, PointColor, controls};
use serde_json::json;

use super::mixer::{PointTarget, oklch_color};
use super::{LightcraftApp, Tokens, apply_slider_out};
use crate::widgets::SliderOut;

/// Vertices along each side of the field's colour mesh.
const MESH: u32 = 24;
/// Flat colour bands along the luminance strip.
const BANDS: u16 = 48;

/// The OkLCh colour (hue in degrees) the render turns sample `p`'s own colour into.
fn shifted(p: &PointColor) -> [f64; 3] {
    let lch = [p.lum as f32, p.chroma as f32, (p.hue as f32).to_radians()];
    let [l, c, h] = lightcraft_pipeline::colorops::mask_point_input(std::slice::from_ref(p), lch);
    [f64::from(l), f64::from(c), f64::from(h.to_degrees())]
}

fn shifted_color(p: &PointColor) -> Color32 {
    let [l, c, h] = shifted(p);
    oklch_color(l, c, h)
}

/// The field's backdrop: each vertex is the sample's colour at that hue and saturation shift.
fn field_mesh(p: &PointColor, plot: Rect) -> Mesh {
    let mut mesh = Mesh::default();
    let last = (MESH - 1) as f32;
    for row in 0..MESH {
        for col in 0..MESH {
            let (x, y) = (col as f32 / last, row as f32 / last);
            let at = PointColor { hue_shift: f64::from(x) * 200.0 - 100.0, sat_shift: 100.0 - f64::from(y) * 200.0, ..*p };
            mesh.colored_vertex(pos2(plot.left() + plot.width() * x, plot.top() + plot.height() * y), shifted_color(&at));
        }
    }
    for row in 0..MESH - 1 {
        for col in 0..MESH - 1 {
            let a = row * MESH + col;
            mesh.add_triangle(a, a + 1, a + MESH + 1);
            mesh.add_triangle(a, a + MESH + 1, a + MESH);
        }
    }
    mesh
}

/// The field's edit events as a [`SliderOut`] and the latest `[hue, saturation]`, by the rules of
/// [`crate::widgets::summarize`]. The out's `value` only says that there is something to write.
fn summarize_point(events: &EditEvents<[Mixed<f64>; 2]>, current: [f64; 2]) -> (SliderOut, [f64; 2]) {
    let mut out = SliderOut::default();
    let mut shown = current;
    let mut land = |out: &mut SliderOut, proposed: &[Mixed<f64>; 2]| {
        let next: [f64; 2] = std::array::from_fn(|i| {
            proposed.get(i).and_then(Mixed::same).copied().filter(|v| v.is_finite()).unwrap_or_else(|| shown.get(i).copied().unwrap_or_default())
        });
        if next != shown {
            shown = next;
            out.value = Some(0.0);
        }
    };
    for event in events {
        match event {
            EditEvent::Begin { .. } => out.drag_started = true,
            EditEvent::Update { value, .. } => land(&mut out, value),
            EditEvent::Commit { after, .. } => {
                land(&mut out, after);
                out.drag_stopped = true;
            }
            EditEvent::Set { after, .. } => {
                land(&mut out, after);
                out.drag_started = true;
                out.drag_stopped = true;
            }
            EditEvent::Cancel { .. } => out.cancelled = true,
            _ => {}
        }
    }
    (out, shown)
}

/// Write both of the field's shifts in one command.
fn set_hue_sat(app: &mut LightcraftApp, target: PointTarget, sel: usize, [hue, sat]: [f64; 2]) -> Result<serde_json::Value, String> {
    match target {
        PointTarget::Develop => {
            let (hue_id, sat_id) = (format!("pointColor.{sel}.hueShift"), format!("pointColor.{sel}.satShift"));
            app.run("develop.set", json!({"values": {hue_id: hue, sat_id: sat}}))
        }
        PointTarget::Mask(id) => app.run("mask.pointColor.set", json!({"id": id, "index": sel, "hueShift": hue, "satShift": sat})),
    }
}

/// The field, strip and colour patches of sample `sel`. `salt`: a gesture belongs to the photo (and mask) it began on.
pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, target: PointTarget, sel: usize, sample: &PointColor, salt: egui::Id) {
    let (Some(hue_spec), Some(lum_spec)) =
        (controls::find(&format!("pointColor.{sel}.hueShift")), controls::find(&format!("pointColor.{sel}.lumShift")))
    else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let env = Env::of(ui);
    let (gap, control) = (env.tokens.space.gap, env.tokens.size.control);
    let arm = env.tokens.size.icon.md / 2.0;
    let (mark, shade) = (t.photo_mark, t.photo_shade);
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let enabled = ui.is_enabled();
    let prefix = target.prefix();
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.row)).show(ui, |ui| {
        let width = ui.available_width().min((ui.clip_rect().right() - ui.cursor().left()).max(1.0)).max(1.0);
        let height = control.md * 4.0;
        let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let strip_width = control.md.min(width);
        let field = Rect::from_min_size(area.min, vec2((width - strip_width - gap.inline).max(1.0), height));
        let strip = Rect::from_min_max(pos2(area.right() - strip_width, area.top()), area.max);
        if real {
            let value = [sample.hue_shift, sample.sat_shift];
            let backdrop = *sample;
            let shown = PointPicker::new(Bind::given(Mixed::each(value)), -100.0..=100.0, -100.0..=100.0)
                .y_up()
                .step(1.0)
                .mark(PointMark::Ring)
                .wheel_steps(false)
                .label(crate::i18n::tr("Hue and Saturation").to_owned())
                .id(ui.scope_id().with(("point-color-field", salt, sel)))
                .enabled(enabled)
                .backdrop(move |painter: &ContentPainterCx<'_>, plot: Rect| {
                    painter.data_shapes(std::iter::once(Shape::mesh(field_mesh(&backdrop, plot))));
                    // where the sample itself is: no hue or saturation shift. A dark casing, longer than the light line,
                    // keeps the cross visible on any colour.
                    let centre = plot.center();
                    for (length, stroke) in [(arm + 1.0, Stroke::new(4.0, shade)), (arm, Stroke::new(2.0, mark))] {
                        painter.data_shapes(
                            [vec2(length, 0.0), vec2(0.0, length)].map(|half| Shape::line_segment([centre - half, centre + half], stroke)),
                        );
                    }
                })
                .show_at(ui, field);
            crate::widgets::register_response(format!("{prefix}Field"), shown.response.rect, &shown.response);
            let (out, latest) = summarize_point(&shown.events, value);
            let spec = ControlSpec { id: "pointColor.field", label: "Point Color", ..*hue_spec };
            apply_slider_out(app, &spec, out, |app, _| set_hue_sat(app, target, sel, latest));

            let bands = (0..BANDS)
                .map(|i| {
                    let lum_shift = (f64::from(i) + 0.5) / f64::from(BANDS) * 200.0 - 100.0;
                    shifted_color(&PointColor { lum_shift, ..*sample })
                })
                .collect();
            // the wheel rule of the panel's sliders, in a room that takes no space of its own
            let mut room = ui.new_child(egui::UiBuilder::new().max_rect(strip));
            let (shown, strip_id) = with_env(
                &mut room,
                |set| set.wheel = Some(WheelScope::Directional),
                |ui| {
                    let id = ui.scope_id().with(("point-color-strip", salt, sel));
                    let shown = Slider::new(Bind::given(sample.lum_shift).reset(lum_spec.default), -100.0..=100.0)
                        .axis(Axis::Y)
                        .step(1.0)
                        .id(id)
                        // the zero line is a tick, not a mark: a mark would snap every nearby drag back to 0
                        .ticks(2)
                        // Shift drags a tenth as far, as on the sliders
                        .pointer_modifiers(DragModifiers::new(Some(DragModifier::Shift), None))
                        .track_face(strip_face::face(bands))
                        .label(crate::i18n::tr("Luminance").to_owned())
                        .enabled(enabled)
                        .show_at(ui, strip);
                    (shown, id)
                },
            );
            note_focused_strip(ui.ctx(), strip_id);
            crate::widgets::register_response(format!("{prefix}LumStrip"), shown.response.rect, &shown.response);
            let out = crate::widgets::summarize(&shown.events, sample.lum_shift);
            apply_slider_out(app, lum_spec, out, |app, v| target.set(app, sel, "lumShift", v));
        }
        // the sampled colour and what the shifts make of it, side by side and named, clear of the field
        ui.add_space(gap.stack);
        let (patches, _) = ui.allocate_exact_size(vec2(width, control.md), Sense::hover());
        let (left, right) = patches.split_left_right_at_fraction(0.5);
        ui.painter().rect_filled(left, CornerRadius::ZERO, oklch_color(sample.lum, sample.chroma, sample.hue));
        ui.painter().rect_filled(right, CornerRadius::ZERO, shifted_color(sample));
        let (names, _) = ui.allocate_exact_size(vec2(width, control.sm), Sense::hover());
        let (left, right) = names.split_left_right_at_fraction(0.5);
        // each name is a literal argument, so the translation gaps report can read it
        for (rect, name) in [(left, crate::i18n::tr("Sampled")), (right, crate::i18n::tr("Shifted"))] {
            let text = egui::RichText::new(name).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim);
            ui.put(rect, egui::Label::new(text));
        }
    });
}

/// Tells the shortcut gate that the strip has the focus, as a slider row does: Left and Right then move between
/// photos, and Up and Down still step the strip. The framework may put the focus on an arena root rather than the
/// strip's own id, so adopt the root the focus is on.
fn note_focused_strip(ctx: &egui::Context, strip: egui::Id) {
    if let Some(focused) = craft::ui::runtime::focus::focused_rec(ctx)
        && focused.stop.id == strip
        && !focused.stop.text
    {
        crate::widgets::note_slider_focus(ctx, focused.stop.root, focused.stop.id);
    }
}

/// The luminance strip's track: the shifted colour at each luminance shift, lightest at the top.
mod strip_face {
    use craft::behavior::{Input, Metrics, Sense};
    use craft::ui::contract::{Common, Component, Cx, MeasureCx, PaintUi, Role};
    use craft::ui::primitives::PaintShape;
    use craft::ui::style::{ComponentStyle, DataColor, StyleCx};
    use craft::ui::value_drag::TrackFace;
    use egui::{Color32, CornerRadius, Rect, Response, Vec2, pos2};

    /// `bands`: flat colours from the bottom of the track to its top.
    pub(super) fn face(bands: Vec<Color32>) -> TrackFace<'static> {
        TrackFace::new(Face { common: Common::new(), bands })
    }
    #[derive(Clone, Debug, PartialEq, ComponentStyle)]
    pub(super) struct FaceStyle {
        #[style(metrics)]
        metrics: Metrics,
    }
    #[derive(Clone, Component)]
    #[component(unregistered)]
    struct Face {
        #[common]
        common: Common,
        bands: Vec<Color32>,
    }
    impl Component for Face {
        const ROLE: Role = Role::None;
        const INPUT: Input = Input::Display;
        const PARTS: bool = false;
        const STOPS: bool = false;
        const OVERLAYS: bool = false;
        const SHOWS_LABEL: bool = false;
        type Style = FaceStyle;
        type Output = Response;
        fn style(_: &StyleCx<'_>, _: FaceStyleKey) -> FaceStyle {
            FaceStyle { metrics: Metrics::new() }
        }
        fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
            Vec2::ZERO
        }
        fn sense(&self) -> Sense {
            Sense::empty()
        }
        fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
            let (rect, count) = (cx.rect, self.bands.len() as f32);
            let draw = ui.draw();
            for (i, color) in self.bands.iter().enumerate() {
                let y = |edge: f32| rect.bottom() - rect.height() * edge / count;
                let band = Rect::from_min_max(pos2(rect.left(), y(i as f32 + 1.0)), pos2(rect.right(), y(i as f32)));
                draw.data_fill(&PaintShape::Rect(band, CornerRadius::ZERO), DataColor::new(*color));
            }
        }
        fn finish(self, cx: Cx<'_, Self>) -> Response {
            cx.response.clone()
        }
    }
}

#[cfg(test)]
#[path = "point_color_field_tests.rs"]
mod point_color_field_tests;
