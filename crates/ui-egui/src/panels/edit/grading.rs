use craft::behavior::NavMove;
use craft::theme::TypeRole;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::{Glyph, IconSpec};
use craft::ui::style::UiTokens;

use super::sliders::control;
use super::{
    Align2, Color32, DevelopSettings, Icon, LightcraftApp, Mesh, PhotoId, Pos2, Rect, Sense, Stroke, Tokens, Vertex, json, paint, pos2, vec2,
};
use crate::widgets::EDITED_DOT_RADIUS;

// ------------------------------------------------------------------------------ colour grading

/// The colour grading tabs: key, tooltip, icon.
const GRADING_TABS: [(&str, &str, Icon); 5] = [
    ("3way", "3-Way", Icon::GradeAll),
    ("shadows", "Shadows", Icon::GradeShadows),
    ("midtones", "Midtones", Icon::GradeMidtones),
    ("highlights", "Highlights", Icon::GradeHighlights),
    ("global", "Global", Icon::GradeGlobal),
];

/// The wheels, in the order of `UiState::grading_hidden`.
const GRADING_WHEELS: [(&str, &str); 4] = [("shadows", "Shadows"), ("midtones", "Midtones"), ("highlights", "Highlights"), ("global", "Global")];

const MASK_WHEEL_CONTROL: &str = "mask.grading.wheel";

/// One wheel at a time in the Masking panel, with the same numeric ranges as the photo's grade.
pub(crate) fn mask_grading(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, mask: &lightcraft_develop::Mask) {
    use lightcraft_develop::controls;

    let mode_id = egui::Id::unique("mask-grading-mode");
    let mode = ui.data(|m| m.get_temp::<&'static str>(mode_id)).unwrap_or("midtones");
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (key, label, icon) in GRADING_TABS.into_iter().skip(1) {
                let shown = crate::widgets::icon_button(
                    ui,
                    &format!("mask-grading-{key}"),
                    icon,
                    vec2(28.0, 28.0),
                    key == mode,
                    true,
                    crate::i18n::tr(label),
                );
                if shown.clicked() && !eye_measuring(ui) {
                    ui.data_mut(|m| m.insert_temp(mode_id, key));
                }
            }
        });
    });

    let local = DevelopSettings { grading: mask.grading, ..Default::default() };
    let label = GRADING_WHEELS.iter().find(|(key, _)| *key == mode).map_or("Midtones", |(_, label)| *label);
    let hue = format!("grading.{mode}.hue");
    let sat = format!("grading.{mode}.sat");
    let lum = format!("grading.{mode}.lum");
    let (Some(hue_spec), Some(h), Some(s)) = (controls::find(&hue), controls::get(&local, &hue), controls::get(&local, &sat)) else { return };
    let width = ui.available_width();
    let radius = (width * 0.27).clamp(12.0, 76.0);
    let (area, _) = ui.allocate_exact_size(vec2(width, radius * 2.0 + 16.0), Sense::hover());
    let center = area.center();
    paint_wheel(ui.painter(), center, radius);
    let t = Tokens::get(ui.ctx());
    let a = (h as f32).to_radians();
    let puck = center + vec2(a.cos(), -a.sin()) * radius * (s as f32 / 100.0);
    ui.painter().circle_filled(center, 2.0, t.photo_mark);
    ui.painter().circle_filled(puck, 5.0, t.photo_mark);
    ui.painter().circle_stroke(puck, 5.0, Stroke::new(1.0, t.photo_shade));

    if !eye_measuring(ui) && app.session.active() == Some(photo) && app.session.active_mask == Some(mask.id) {
        use crate::panels::detail::host::{Target, target};
        let label = format!("{} {}", crate::i18n::tr("Color wheel"), crate::i18n::tr(label));
        let owner = (app.session.library_generation(), photo, mask.id, mode);
        let hit = Rect::from_center_size(center, egui::Vec2::splat(2.0 * radius));
        let shown = target(
            ui,
            ("mask-grading-wheel", owner),
            hit,
            Target::new(label).tooltip(crate::i18n::tr("Drag to set hue and saturation. Use the arrow keys to adjust.")).drag().arrows(),
        );
        crate::widgets::register_response("maskGradingWheel", hit, &shown.response);
        let dragged = shown.dragged();
        let (mut next_hue, mut next_sat) = wheel_key_steps((h, s), shown.arrows());
        if shown.double_clicked() {
            (next_hue, next_sat) = (Some(0.0), Some(0.0));
        } else if (dragged || shown.clicked())
            && let Some(pos) = shown.interact_pointer_pos()
        {
            let (a, b) = wheel_pick(pos - center, radius, None);
            (next_hue, next_sat) = (Some(f64::from(a.round()).rem_euclid(360.0)), Some(f64::from(b.round())));
        }
        let mut values = serde_json::Map::new();
        for (key, before, after) in [(&hue, h, next_hue), (&sat, s, next_sat)] {
            if let Some(value) = after.filter(|&value| value != before) {
                values.insert(key.clone(), json!(value));
            }
        }
        let step = !dragged && !values.is_empty() && !shown.drag_ended() && app.session.interaction.is_none();
        let out = crate::widgets::SliderOut {
            value: ((dragged || step) && !values.is_empty()).then_some(0.0),
            drag_started: shown.drag_started() || step,
            drag_stopped: shown.drag_ended() || shown.drag_stopped() || step,
            cancelled: shown.cancelled,
        };
        let spec = lightcraft_develop::ControlSpec { id: MASK_WHEEL_CONTROL, label: "Color Grading", ..*hue_spec };
        super::sliders::apply_slider_out(app, &spec, out, |app, _| app.run("mask.grading.set", json!({"id": mask.id, "values": values})));
        if dragged {
            let pass = ui.ctx().cumulative_pass_nr();
            ui.data_mut(|m| m.insert_temp(egui::Id::unique(MASK_WHEEL_CONTROL), pass));
        }
        let (h, s) = app
            .session
            .develop_of(photo)
            .and_then(|d| d.masks.iter().find(|m| m.id == mask.id).map(|m| m.grading))
            .and_then(|grading| {
                let d = DevelopSettings { grading, ..Default::default() };
                Some((controls::get(&d, &hue)?, controls::get(&d, &sat)?))
            })
            .unwrap_or((h, s));
        let value = crate::i18n::tr_format!("Hue {hue}°, Saturation {sat}", hue = h.round() as i64, sat = s.round() as i64);
        ui.ctx().accesskit_node_builder(shown.id, |node| node.set_value(value));
    }

    for id in [hue.as_str(), sat.as_str(), lum.as_str(), "grading.blending", "grading.balance"] {
        if mode == "global" && matches!(id, "grading.blending" | "grading.balance") {
            continue;
        }
        if let (Some(spec), Some(value)) = (controls::find(id), controls::get(&local, id)) {
            super::super::masking::mask_local_scalar(app, ui, (photo, mask.id), spec, value);
        }
    }
}

const COLOR_PRESETS: [(&str, &str, f64, f64); 6] = [
    ("neutral", "Neutral", 0.0, 0.0),
    ("red", "Red", 0.0, 60.0),
    ("amber", "Amber", 40.0, 60.0),
    ("green", "Green", 120.0, 60.0),
    ("teal", "Teal", 180.0, 60.0),
    ("blue", "Blue", 225.0, 60.0),
];

#[derive(craft::ui::contract::MemoProps)]
struct WheelSwatch {
    color: Color32,
}

impl Glyph for WheelSwatch {
    fn paint(&self, painter: &egui::Painter, _: &UiTokens, rect: Rect, _: Color32, _: bool) {
        painter.rect_filled(rect, 2.0, self.color);
        painter.rect_stroke(rect, 2.0, Stroke::new(1.0, Tokens::get(painter.ctx()).swatch_border), egui::StrokeKind::Inside);
    }
}

fn wheel_color(hue: f32, sat: f32) -> Color32 {
    let rgb = lightcraft_color::perceptual::hsv_to_rgb(hue, sat, 0.6 + 0.4 * sat);
    let [r, g, b] = rgb.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

fn wheel_settings(d: &DevelopSettings, key: &str) -> lightcraft_develop::Wheel {
    match key {
        "shadows" => d.grading.shadows,
        "midtones" => d.grading.midtones,
        "global" => d.grading.global,
        _ => d.grading.highlights,
    }
}

fn eye_measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// Only the original drawing is local. The public IconButton owns sensing, Tab,
/// focus indication, primary-release activation, cancellation and accessibility.
#[derive(craft::ui::contract::MemoProps)]
struct WheelEyeGlyph {
    id: egui::Id,
    visible: bool,
    hidden: bool,
}

impl Glyph for WheelEyeGlyph {
    fn paint(&self, painter: &egui::Painter, _: &UiTokens, rect: Rect, color: Color32, _: bool) {
        // Keep the always-mounted Tab stop quiet at rest, but reveal its eye in
        // the very pass keyboard focus arrives, without needing a prior hover.
        if self.visible || painter.ctx().memory(|memory| memory.has_focus(self.id)) {
            paint(painter, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), if self.hidden { Icon::EyeOff } else { Icon::Eye }, color);
        }
    }
}

/// Keep a press that began on a control beside the wheel (`claims` the point) out of the wheel,
/// including its release frame (egui clears press_origin on release) and cancellation frames.
/// `id` is where this control's press is remembered.
fn press_owns_pointer(ui: &egui::Ui, id: egui::Id, claims: impl Fn(Pos2) -> bool) -> bool {
    if eye_measuring(ui) {
        return false;
    }
    let began = ui.input(|input| {
        input.events.iter().any(|event| {
            matches!(event,
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } if claims(*pos)
            )
        })
    });
    let owned = began || ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false);
    let down = ui.input(|input| input.pointer.primary_down());
    ui.data_mut(|data| data.insert_temp(id, owned && down));
    owned
}

fn wheel_eye(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, i: usize, key: &str, eye: Rect, visible: bool) {
    let hidden = app.ui.grading_hidden_for(photo).get(i).copied().unwrap_or(false);
    // A press started for one photo must not activate an eye after switching photos.
    let id = egui::Id::unique(("wheelEye", photo.0, key));
    let glyph = WheelEyeGlyph { id, visible: visible || hidden, hidden };
    let tooltip = crate::i18n::tr(if hidden { "Show this wheel's effect" } else { "Hide this wheel's effect" });
    let shown = IconButton::new(IconSpec::glyph(&glyph))
        .id(id)
        .label(crate::i18n::tr("Show / hide"))
        .description(format!("{}: {}", crate::i18n::tr(GRADING_WHEELS[i].1), tooltip))
        .tooltip(tooltip)
        .selected(hidden)
        .enabled(ui.is_enabled())
        .show_at(ui, eye);
    if eye_measuring(ui) {
        return;
    }
    crate::widgets::register_response(format!("wheelEye:{key}"), eye, &shown.response);
    if ui.is_enabled() && shown.clicked() {
        app.ui.set_grading_hidden(photo, i, !hidden);
    }
}

/// How far outside the rim the centre of the hue handle's dot sits.
const HUE_DOT_GAP: f32 = 12.0;
const HUE_HIT_GAP: f32 = HUE_DOT_GAP + 2.0;
const HUE_HIT_SIZE: f32 = 16.0;
const HUE_HIT_OUTSET: f32 = HUE_HIT_GAP + HUE_HIT_SIZE / 2.0;
const WHEEL_LABEL_GAP: f32 = 24.0;

/// The point `r` from `c` at `hue` degrees, as the wheel is laid out. A non-finite hue reads as 0.
fn hue_point(c: Pos2, hue: f64, r: f32) -> Pos2 {
    let a = if hue.is_finite() { (hue as f32).to_radians() } else { 0.0 };
    c + vec2(a.cos(), -a.sin()) * r
}

/// The pointer's angle (degrees) at offset `v` from a wheel's centre; `None` within a point of
/// the centre, where it has none, or for a non-finite `v`.
fn hue_angle(v: egui::Vec2) -> Option<f32> {
    (v.x.is_finite() && v.y.is_finite() && v.length() >= 1.0).then(|| (-v.y).atan2(v.x).to_degrees())
}

/// A drag of the hue handle: the hue so far (unrounded) and the pointer's last angle. The hue
/// turns by the angle the pointer travels rather than jumping to the pointer's angle, so a press
/// off the dot's centre changes nothing and Alt can fine-adjust. Angles are read about the
/// wheel's centre as it was at the grab, so scrolling the panel under a still pointer changes
/// nothing.
#[derive(Clone, Debug)]
struct HueGrab {
    owner: crate::state::InteractionOwner,
    hue: f32,
    angle: f32,
    /// The wheel's centre at the grab.
    c: Pos2,
}

impl HueGrab {
    /// The grab after the pointer moved to `q`.
    fn turn(self, q: Pos2, fine: bool) -> Self {
        let Some(angle) = hue_angle(q - self.c) else { return self };
        // the short way round, so crossing ±180° doesn't count as a full turn
        let travel = (angle - self.angle + 180.0).rem_euclid(360.0) - 180.0;
        let hue = (self.hue + travel * if fine { WHEEL_FINE } else { 1.0 }).rem_euclid(360.0);
        Self { hue, angle, ..self }
    }
}

/// One wheel's hue handle: which wheel, its centre, where the handle takes the pointer, and the hue.
struct HueHandle {
    key: &'static str,
    label: &'static str,
    c: Pos2,
    hit: Rect,
    hue: f64,
}

/// Sense the hue handle and turn its drag into the wheel's hue, never writing the saturation.
/// Returns whether it is lit (hovered or dragged) and whether it is dragged.
fn hue_handle(app: &mut LightcraftApp, ui: &mut egui::Ui, h: &HueHandle, eye_pressed: bool) -> (bool, bool) {
    if !crate::panels::detail::host::live(ui) {
        return (false, false);
    }
    // pointer-only: no Tab stop (the range tabs have the Hue slider for the keyboard)
    let target = crate::panels::detail::host::target(
        ui,
        ("wheelHue", h.key),
        h.hit,
        crate::panels::detail::host::Target::new(format!("{} {}", crate::i18n::tr("Hue handle"), crate::i18n::tr(h.label)))
            .tooltip(crate::i18n::tr("Drag to change the hue only. Hold Alt/Option to fine-adjust."))
            .pointer_only()
            .drag(),
    );
    let resp = &target.response;
    crate::widgets::register_response(format!("wheelHue:{}", h.key), h.hit, resp);
    let hue = if h.hue.is_finite() { h.hue } else { 0.0 };
    ui.ctx().accesskit_node_builder(resp.id, |node| node.set_value(format!("{}°", hue.round() as i64)));
    // egui can give the eye the click and the handle the drag from the same press.
    if !ui.is_enabled() || eye_pressed {
        return (false, false);
    }
    let grab_id = egui::Id::unique("wheelHueGrab");
    let pointer = wheel_pointer(ui, resp);
    if resp.drag_started()
        && let Some(angle) = ui.input(|i| i.pointer.press_origin()).or(pointer).and_then(|p| hue_angle(p - h.c))
        && app.run("develop.beginInteraction", json!({"label": crate::i18n::tr_format!("{label} Grading", label = h.label)})).is_ok()
        && let Some(interaction) = &app.session.interaction
    {
        let grab = HueGrab { hue: hue as f32, angle, c: h.c, owner: crate::state::InteractionOwner::of(interaction) };
        ui.data_mut(|m| m.insert_temp(grab_id, grab));
    }
    if resp.dragged()
        && let Some(q) = pointer
        && let Some(grab) = ui.data(|m| m.get_temp::<HueGrab>(grab_id))
        && grab.owner.is_live(&app.session)
    {
        let grab = grab.turn(q, ui.input(|i| i.modifiers.alt));
        // rounded before wrapping, so 360 is written as 0
        let _ = app.run("develop.set", json!({"values": {format!("grading.{}.hue", h.key): grab.hue.round().rem_euclid(360.0)}}));
        ui.data_mut(|m| m.insert_temp(grab_id, grab));
    }
    if resp.drag_stopped() || target.drag_ended() {
        end_hue_drag(app, ui.ctx());
        end_wheel_capture(ui.ctx());
    }
    (resp.hovered() || resp.dragged(), resp.dragged())
}

// A client can begin a replacement interaction while the pointer is still down.
fn end_hue_drag(app: &mut LightcraftApp, ctx: &egui::Context) {
    let id = egui::Id::unique("wheelHueGrab");
    let Some(grab) = ctx.data(|m| m.get_temp::<HueGrab>(id)) else { return };
    ctx.data_mut(|m| m.remove::<HueGrab>(id));
    if grab.owner.is_live(&app.session) {
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// The hue handle's dot at `at`: the pure hue in a white ring (dimmed while the wheel is hidden),
/// with a focus halo while `lit`.
fn paint_hue_handle(p: &egui::Painter, t: &Tokens, at: Pos2, hue: f64, hidden: bool, lit: bool) {
    let hue = if hue.is_finite() { hue as f32 } else { 0.0 };
    let rgb = lightcraft_color::perceptual::hsv_to_rgb(hue, 1.0, 1.0);
    let u = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    // data: the handle shows the wheel's hue
    p.circle_filled(at, 4.0, Color32::from_rgb(u(rgb[0]), u(rgb[1]), u(rgb[2])));
    // 6 points to the outline's edge: clear of a puck on the rim
    p.circle_stroke(at, 4.0, Stroke::new(2.0, if hidden { t.photo_text_dim } else { t.photo_mark }));
    p.circle_stroke(at, 5.5, Stroke::new(1.0, t.photo_shade));
    if lit {
        p.circle_stroke(at, 7.0, Stroke::new(2.0, t.focus));
    }
}

pub(super) fn grading(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, photo: PhotoId) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let mode = GRADING_TABS.iter().find(|(k, ..)| *k == app.ui.grading_mode).map_or("3way", |(k, ..)| *k);
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            for (key, tip, icon) in GRADING_TABS {
                let global = key == "global";
                // Global is not a tonal range: it stands a little apart
                if global {
                    ui.add_space(gap.item);
                }
                let shown =
                    crate::widgets::icon_button(ui, &format!("grading-{key}"), icon, vec2(28.0, 28.0), key == mode, true, crate::i18n::tr(tip));
                if global {
                    let edited = d.grading.global.sat != 0.0 || d.grading.global.lum != 0.0;
                    let hidden = app.ui.grading_hidden_for(photo).get(3).copied().unwrap_or(false);
                    global_tab_marks(ui, &shown, edited, hidden);
                }
                if shown.clicked() {
                    app.ui.grading_mode = key.to_string();
                }
            }
        });
    });
    let w = ui.available_width();
    if mode == "3way" {
        // The lower wheels each get half the width, including the handle at any hue.
        let rad = (w * 0.25 - HUE_HIT_OUTSET - gap.inline).clamp(1.0, 40.0);
        let reach = rad + HUE_HIT_OUTSET;
        let caption = Tokens::role(ui, TypeRole::Caption);
        let label = Tokens::role(ui, TypeRole::Label);
        let (caption_height, label_height) = ui.ctx().fonts_mut(|f| (f.row_height(&caption), f.row_height(&label)));
        let above = reach + gap.inline + caption_height;
        let below = rad + WHEEL_LABEL_GAP + label_height / 2.0;
        // Leave a separate text line for each lower readout below the Midtones label.
        let top = above + gap.inline;
        let bottom = top + below + gap.inline + above;
        let (area, _) = ui.allocate_exact_size(vec2(w, bottom + below + gap.inline), Sense::hover());
        let at = [
            pos2(area.left() + w * 0.25, area.top() + bottom),
            pos2(area.center().x, area.top() + top),
            pos2(area.left() + w * 0.75, area.top() + bottom),
        ];
        for (i, c) in at.into_iter().enumerate() {
            grading_wheel(app, ui, d, photo, i, c, rad, true);
        }
        for c in ["grading.shadows.lum", "grading.midtones.lum", "grading.highlights.lum"] {
            control(app, ui, d, c, true);
        }
    } else {
        let i = GRADING_WHEELS.iter().position(|(k, _)| *k == mode).unwrap_or(1);
        let rad = (w * 0.3).clamp(40.0, 80.0);
        let (area, _) = ui.allocate_exact_size(vec2(w, rad * 2.0 + 56.0), Sense::hover());
        grading_wheel(app, ui, d, photo, i, pos2(area.center().x, area.top() + rad + 24.0), rad, false);
        egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
            wheel_swatch(app, ui, photo, GRADING_WHEELS[i], wheel_settings(d, mode));
        });
        for part in ["hue", "sat", "lum"] {
            control(app, ui, d, &format!("grading.{mode}.{part}"), true);
        }
    }
    // Blending and Balance shape the tonal ranges; neither changes the global wheel
    if mode != "global" {
        for c in ["grading.blending", "grading.balance"] {
            control(app, ui, d, c, true);
        }
    }
}

fn wheel_swatch(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, (key, label): (&'static str, &str), wheel: lightcraft_develop::Wheel) {
    use craft::ui::contract::overlay::Trigger;
    use craft::ui::contract::{Bind, ShowContainer as _};
    use craft::ui::menu::{Menu, MenuItem};

    let id = egui::Id::unique(("gradingColor", photo.0, key));
    let name = crate::i18n::tr_format!("{range} Color", range = crate::i18n::tr(label));
    let value = crate::i18n::tr_format!("Hue {hue:.0}°, saturation {sat:.0}%", hue = wheel.hue, sat = wheel.sat);
    let glyph = WheelSwatch { color: wheel_color(wheel.hue as f32, (wheel.sat as f32 / 100.0).clamp(0.0, 1.0)) };
    let (_, rect) = ui.allocate_space(vec2(28.0, 28.0));
    let armed = app.ui.grading_pick_wheel(&app.session) == Some(key);
    let shown =
        IconButton::new(IconSpec::glyph(&glyph)).id(id).label(name.clone()).tooltip(format!("{name}\n{value}")).selected(armed).show_at(ui, rect);
    if eye_measuring(ui) {
        return;
    }
    let face = &shown.response;
    crate::widgets::register_response("icon:gradingColor", face.rect, face);
    let pass = ui.ctx().cumulative_pass_nr();
    let slot = id.with("open");
    let mut open = ui
        .data(|data| data.get_temp::<(u64, bool)>(slot))
        .filter(|(last, _)| *last == pass || last.checked_add(1) == Some(pass))
        .is_some_and(|(_, open)| open);
    if ui.is_enabled() && shown.clicked() {
        open = !open;
    }
    let interactive = open && ui.is_enabled();
    Menu::new(name).id_salt(id).tab_exits().opened_by(face, Trigger::Manual).open(Bind::bound(&mut open)).show(ui, |ui, _| {
        if !interactive {
            return;
        }
        for (preset, label, hue, sat) in COLOR_PRESETS {
            let color = wheel_color(hue as f32, sat as f32 / 100.0);
            let item = MenuItem::new(crate::i18n::tr(label)).id_salt(preset).swatch(color.into()).show(ui);
            if !eye_measuring(ui) {
                crate::widgets::register_response(format!("gradingColor:{preset}"), item.response.rect, &item.response);
                if item.ran
                    && let Err(error) = app.run("grading.setWheelColor", json!({"wheel": key, "hue": hue, "sat": sat}))
                {
                    app.toast_error(ui.ctx(), error);
                }
            }
        }
        crate::widgets::menu_divider(ui);
        let eyedropper = crate::panels::detail::host::IconGlyph(Icon::Picker);
        let pick = MenuItem::new(crate::i18n::tr("Pick Color from Photo")).icon(IconSpec::glyph(&eyedropper)).id_salt("photo").show(ui);
        if !eye_measuring(ui) {
            crate::widgets::register_response("gradingColor:photo", pick.response.rect, &pick.response);
            if pick.ran {
                app.ui.view = crate::state::ViewMode::Detail;
                app.ui.grading_pick_target = Some((app.session.library_generation(), photo, key));
                app.ui.tool = "gradingPicker".into();
            }
        }
    });
    ui.data_mut(|data| data.insert_temp(slot, (pass, open)));
    ui.ctx().accesskit_node_builder(face.id, |node| {
        node.set_value(value);
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
        node.set_expanded(open);
        if armed {
            node.set_description(crate::i18n::tr("Color Grading eyedropper is active").to_string());
        }
    });
}

/// What the Global tab shows about its wheel, so it is noticed from the other tabs (3-Way mounts no
/// Global eye). `edited`: a dot in the tab's top corner while the wheel has saturation or luminance,
/// so a tint that came with an import is seen. `hidden`: an eye-off mark in its bottom corner while
/// the eye hides the wheel's effect for viewing, as the preview then leaves that effect out.
fn global_tab_marks(ui: &egui::Ui, tab: &egui::Response, edited: bool, hidden: bool) {
    // colour alone says nothing to a screen reader: the tab itself carries the words
    let mut words = Vec::new();
    if edited {
        words.push(crate::i18n::tr("Changed").to_string());
    }
    if hidden {
        words.push(crate::i18n::tr("Hidden").to_string());
    }
    if !words.is_empty() {
        let description = words.join(". ");
        tab.ctx.accesskit_node_builder(tab.id, |node| node.set_description(description));
    }
    if edited {
        let r = EDITED_DOT_RADIUS;
        let dot = Rect::from_center_size(tab.rect.right_top() + vec2(-r, r), vec2(2.0 * r, 2.0 * r));
        ui.painter().circle_filled(dot.center(), r, Tokens::get(ui.ctx()).focus);
        if !eye_measuring(ui) {
            crate::widgets::register(ui, "gradingEdited:global", dot);
        }
    }
    if hidden {
        let mark = Rect::from_center_size(tab.rect.right_bottom() + vec2(-6.0, -6.0), vec2(12.0, 12.0));
        paint(ui.painter(), mark, Icon::EyeOff, Tokens::get(ui.ctx()).text_dim);
        if !eye_measuring(ui) {
            crate::widgets::register(ui, "gradingHidden:global", mark);
        }
    }
}

/// One colour grading wheel (`i` into [`GRADING_WHEELS`]) centred on `c`: drag to pick hue and
/// saturation, double-click to reset, a handle just outside the rim that is dragged to change the
/// hue alone, and an eye beyond its bottom-left corner that hides its effect on the photo for
/// viewing; a right click or Shift+F10 opens [`wheel_menu`]. Focused, the arrows nudge it
/// ([`nudge_wheel`]). `readout`: show hue and saturation centred above the wheel while hovered or
/// focused (3-Way); otherwise the wheel is the large one and gets saturation guide rings.
#[allow(clippy::too_many_arguments)]
fn grading_wheel(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, photo: PhotoId, i: usize, c: Pos2, rad: f32, readout: bool) {
    let t = Tokens::get(ui.ctx());
    let Some(&(key, label)) = GRADING_WHEELS.get(i) else { return };
    let mut wh = wheel_settings(d, key);
    let hidden = app.ui.grading_hidden_for(photo).get(i).copied().unwrap_or(false);
    let r = Rect::from_center_size(c, vec2(rad * 2.0, rad * 2.0));
    // the corners (eye, readout) count as the wheel for hovering
    let zone = r.expand(10.0);
    // on a small wheel the eye moves out to clear the hue handle; whole points keep it 16 by 16
    let e = (rad - 2.0).max((rad + 28.0) / std::f32::consts::SQRT_2);
    let eye = Rect::from_center_size((c + vec2(-e, e)).round(), vec2(16.0, 16.0));
    // the hit rect sits further out than the dot, so on the diagonals its corner stays outside
    // the rim and a puck at saturation 100 can still be grabbed
    let hue_hit = Rect::from_center_size(hue_point(c, wh.hue, rad + HUE_HIT_GAP), egui::Vec2::splat(HUE_HIT_SIZE));
    let input_enabled = !eye_measuring(ui) && ui.is_enabled();
    let eye_pressed = input_enabled && press_owns_pointer(ui, egui::Id::unique(("wheelEyePress", key)), |p| eye.contains(p));
    let wheel_input = input_enabled
        && !eye_pressed
        && !press_owns_pointer(ui, egui::Id::unique(("wheelHuePress", key)), |p| hue_hit.contains(p) && !eye.contains(p));
    let hovering = ui.rect_contains_pointer(zone) || ui.rect_contains_pointer(eye) || ui.rect_contains_pointer(hue_hit);
    // The panel paints the wheel; the framework senses it (press, drag, double-click, its node and tooltip). A
    // measuring run senses nothing.
    let target = crate::panels::detail::host::live(ui).then(|| {
        crate::panels::detail::host::target(
            ui,
            ("wheel", key),
            r,
            crate::panels::detail::host::Target::new(format!("{} {}", crate::i18n::tr("Color wheel"), crate::i18n::tr(label)))
                .tooltip(crate::i18n::tr(
                    "Drag to set hue and saturation. Hold Shift to keep the hue, Cmd/Ctrl to keep the saturation, Alt/Option to fine-adjust. Double-click to reset.",
                ))
                .drag()
                .arrows(),
        )
    });
    let resp = target.as_ref().map_or_else(|| ui.response(), |target| target.response.clone());
    let double_clicked = target.as_ref().is_some_and(crate::panels::detail::host::HostOutput::double_clicked);
    // the release of a drag (the framework's response reports no drag_stopped on that pass)
    let drag_ended = resp.drag_stopped() || target.as_ref().is_some_and(crate::panels::detail::host::HostOutput::drag_ended);
    if let Some(target) = &target {
        crate::widgets::register_response(format!("wheel:{key}"), r, &target.response);
        // the menu's opener tests only the wheel's square, not which control is on top there
        let on_control =
            craft::ui::contract::overlay::Opener::context_release_at(&target.response).is_some_and(|p| hue_hit.contains(p) || eye.contains(p));
        if ui.is_enabled() && !on_control {
            let title = crate::i18n::tr_format!("{label} Grading", label = crate::i18n::tr(label));
            crate::panels::detail::host::context_menu(ui, &target.response, &title, |ui| wheel_menu(app, ui, key));
        }
    }
    // after the wheel, so it wins the hit test over the wheel's square corners; before the eye
    let (hue_lit, hue_dragged) = hue_handle(app, ui, &HueHandle { key, label, c, hit: hue_hit, hue: wh.hue }, eye_pressed);
    if let Some(target) = &target {
        if ui.is_enabled() && !resp.dragged() && !hue_dragged && app.session.interaction.is_none() && !target.arrows().is_empty() {
            (wh.hue, wh.sat) = nudge_wheel(app, ui.ctx(), key, label, (wh.hue, wh.sat), target.arrows());
        }
        // after the keys, so a screen reader hears where they left the wheel
        let value = crate::i18n::tr_format!("Hue {hue}°, Saturation {sat}", hue = wh.hue.round() as i64, sat = wh.sat.round() as i64);
        ui.ctx().accesskit_node_builder(resp.id, |node| node.set_value(value));
    }
    paint_wheel(ui.painter(), c, rad);
    if hidden {
        ui.painter().circle_filled(c, rad, t.shade(150));
    }
    // the large single wheel: dashed rings at 25 / 50 / 75 % saturation to judge strength by eye
    if !readout {
        for f in [0.25f32, 0.5, 0.75] {
            let ring_rad = rad * f;
            let n = (ring_rad * std::f32::consts::TAU / 2.0).max(8.0) as usize;
            let ring: Vec<Pos2> = (0..=n).map(|k| c + egui::Vec2::angled(k as f32 / n as f32 * std::f32::consts::TAU) * ring_rad).collect();
            ui.painter().extend(egui::Shape::dashed_line(&ring, Stroke::new(0.8, t.mark(45)), 4.0, 3.5));
        }
    }
    let a = (wh.hue as f32).to_radians();
    let dot = c + vec2(a.cos(), -a.sin()) * rad * (wh.sat as f32 / 100.0);
    // Modifiers (as in Lightroom): Shift keeps the hue, Cmd/Ctrl keeps the saturation, Alt moves
    // the puck a tenth as far as the pointer. Pressing or releasing one mid-drag re-grabs the
    // puck as it is at that moment.
    let grab_id = egui::Id::unique(("wheelGrab", key));
    let mods = ui.input(|i| WheelMods::from_modifiers(i.modifiers));
    let pointer = if wheel_input { wheel_pointer(ui, &resp) } else { None };
    let grab = match pointer {
        Some(q) if resp.dragged() || resp.clicked() => {
            let held = ui.data(|m| m.get_temp::<WheelGrab>(grab_id)).filter(|g| g.mods == mods && !resp.drag_started());
            Some(held.unwrap_or_else(|| {
                // a fine drag counts the pointer's travel from the press, not from the frame
                // egui first called it a drag
                let origin = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).unwrap_or(q) } else { q };
                let g = WheelGrab::new(mods, wh.hue as f32, wh.sat as f32, origin - c, rad);
                ui.data_mut(|m| m.insert_temp(grab_id, g));
                g
            }))
        }
        _ => {
            // (a measuring run of the wheel senses nothing: it leaves the grab of a drag under way alone)
            if target.is_some() {
                ui.data_mut(|m| m.remove::<WheelGrab>(grab_id));
            }
            None
        }
    };
    // while a constraint is held: the guide for the one move left (the whole spoke for the hue,
    // the circle for the saturation)
    let guide = Stroke::new(1.5, t.mark(170));
    // the hue handle keeps the saturation, so it shows the same guide
    let lock = grab.and_then(|g| g.lock()).or(hue_dragged.then_some(WheelLock::Sat(wh.sat as f32)));
    match lock {
        Some(WheelLock::Hue(h)) => {
            let a = h.to_radians();
            ui.painter().line_segment([c, c + vec2(a.cos(), -a.sin()) * rad], guide);
        }
        Some(WheelLock::Sat(s)) => {
            ui.painter().circle_stroke(c, rad * s / 100.0, guide);
        }
        None => {}
    }
    // the neutral centre (issue #559), under the point
    ui.painter().circle_filled(c, 2.0, t.photo_mark);
    ui.painter().circle_filled(dot, 5.0, if hidden { t.photo_text_dim } else { t.photo_mark });
    ui.painter().circle_stroke(dot, 5.0, Stroke::new(1.0, t.photo_shade));
    paint_hue_handle(ui.painter(), &t, hue_point(c, wh.hue, rad + HUE_DOT_GAP), wh.hue, hidden, hue_lit);
    ui.painter().text(
        pos2(c.x, c.y + rad + WHEEL_LABEL_GAP),
        Align2::CENTER_CENTER,
        crate::i18n::tr(label),
        Tokens::role(ui, TypeRole::Label),
        t.text_label,
    );
    if wheel_input && resp.drag_started() {
        let _ = app.run("develop.beginInteraction", json!({"label": crate::i18n::tr_format!("{label} Grading", label = label)}));
    }
    if wheel_input
        && (resp.dragged() || resp.clicked())
        && let Some(q) = pointer
    {
        let (hue, sat) = grab.map_or_else(|| wheel_pick(q - c, rad, None), |g| g.pick(q - c, rad));
        let _ = app.run("develop.set", json!({"values": {format!("grading.{key}.hue"): hue.round(), format!("grading.{key}.sat"): sat.round()}}));
    }
    if wheel_input && (drag_ended || resp.clicked()) {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    // released, or Esc (egui ends a drag on it)
    if drag_ended {
        end_wheel_capture(ui.ctx());
    }
    if wheel_input && double_clicked {
        let _ = app.run("develop.set", json!({"values": {format!("grading.{key}.hue"): 0, format!("grading.{key}.sat"): 0}}));
    }
    // hue and saturation readout: centred above the wheel, shown like the eye (no fade)
    // (the framework's own focus: egui's sits on the dock's focus root, so `has_focus` is false here)
    if readout && (hovering || craft::ui::runtime::focus::is_focused(ui.ctx(), resp.id) || resp.dragged() || hue_dragged) {
        let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
        ui.painter().text(
            pos2(c.x, c.y - rad - HUE_HIT_OUTSET - gap),
            Align2::CENTER_BOTTOM,
            format!("H {}°  S {}", wh.hue.round() as i64, wh.sat.round() as i64),
            Tokens::role(ui, TypeRole::Caption),
            t.text_label,
        );
    }
    // Always mounted for natural Tab reach; the glyph reveals on hover, hidden
    // preview state, or focus. No native eye click owner remains underneath it.
    wheel_eye(app, ui, photo, i, key, eye, hovering);
}

/// Fold the arrow keys into the changed axes, wrapping hue and clamping saturation.
fn wheel_key_steps((hue, sat): (f64, f64), keys: &[(NavMove, bool)]) -> (Option<f64>, Option<f64>) {
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    let (mut new_hue, mut new_sat) = (None, None);
    for &(mv, shift) in keys {
        let step = if shift { 5.0 } else { 1.0 };
        let turn = |by: f64| Some((new_hue.unwrap_or_else(|| finite(hue)) + by).round().rem_euclid(360.0));
        let fill = |by: f64| Some((new_sat.unwrap_or_else(|| finite(sat)) + by).round().clamp(0.0, 100.0));
        match mv {
            NavMove::Forward => new_hue = turn(step),
            NavMove::Back => new_hue = turn(-step),
            NavMove::Up => new_sat = fill(step),
            NavMove::Down => new_sat = fill(-step),
            _ => {}
        }
    }
    (new_hue.filter(|v| *v != hue), new_sat.filter(|v| *v != sat))
}

/// The arrow keys on the focused wheel `key`: Left/Right turn the hue a degree (wrapping), Up/Down move the
/// saturation one step (0 to 100), Shift five. One pass's presses add up to one undo step, labelled as a drag's;
/// only an axis that changed is written. A refused step shows its error as a toast and leaves the wheel as it was; a
/// failed save shows its toast too, and the step stays.
/// Returns the hue and saturation the wheel then has.
fn nudge_wheel(app: &mut LightcraftApp, ctx: &egui::Context, key: &str, label: &str, (hue, sat): (f64, f64), keys: &[(NavMove, bool)]) -> (f64, f64) {
    let (new_hue, new_sat) = wheel_key_steps((hue, sat), keys);
    let mut values = serde_json::Map::new();
    for (part, value) in [("hue", new_hue), ("sat", new_sat)] {
        if let Some(value) = value {
            values.insert(format!("grading.{key}.{part}"), json!(value));
        }
    }
    if values.is_empty() {
        return (hue, sat);
    }
    // `NotSaved` is a failed save of a step that was applied and is queued, so it neither stops nor takes back the
    // step. Set and end run only after a begin that opened the interaction; a failed commit has put the photo back.
    let mut failure = None;
    let mut applied = |result: Result<serde_json::Value, crate::CommandError>| match result {
        Ok(_) => true,
        Err(error) => {
            let kept = error.kind == lightcraft_engine::ErrorKind::NotSaved;
            // a refusal says more than a failed save, so it replaces one
            if !kept || failure.is_none() {
                failure = Some(error.message);
            }
            kept
        }
    };
    let took = applied(app.run_typed("develop.beginInteraction", json!({"label": crate::i18n::tr_format!("{label} Grading", label = label)}))) && {
        let set = applied(app.run_typed("develop.set", json!({"values": values})));
        let ended = applied(app.run_typed("develop.endInteraction", json!({})));
        set && ended
    };
    if let Some(error) = failure {
        app.toast_error(ctx, error);
    }
    if !took {
        return (hue, sat);
    }
    (new_hue.unwrap_or(hue), new_sat.unwrap_or(sat))
}

/// Right-click menu of the wheel `key`: copy it, paste onto it, reset it or all four.
fn wheel_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, key: &str) {
    use craft::ui::menu::MenuItem;

    let mut item = |id: &str, label: &str, command: &str, wheel: &str| {
        let enabled = ui.is_enabled() && lightcraft_engine::find_command(command).is_some_and(|spec| (spec.enabled)(&app.session).is_ok());
        let shown = MenuItem::new(label.to_string()).id_salt(("grading-wheel-menu", key, id)).enabled(enabled).show(ui);
        if eye_measuring(ui) {
            return;
        }
        crate::widgets::register_response(id, shown.response.rect, &shown.response);
        if enabled && shown.ran {
            let _ = app.run(command, json!({"wheel": wheel}));
        }
    };
    item("wheelMenu:copy", crate::i18n::tr("Copy"), "grading.copyWheel", key);
    item("wheelMenu:paste", crate::i18n::tr("Paste"), "grading.pasteWheel", key);
    item("wheelMenu:reset", crate::i18n::tr("Reset This Wheel"), "grading.resetWheel", key);
    item("wheelMenu:resetAll", crate::i18n::tr("Reset All Wheels"), "grading.resetWheel", "all");
}

/// A wheel's modifier state. Shift keeps the hue, Cmd/Ctrl the saturation (Shift wins when both
/// are down: keeping both would freeze the puck), Alt fine-adjusts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WheelMods {
    pub keep_hue: bool,
    pub keep_sat: bool,
    pub fine: bool,
}

impl WheelMods {
    pub(crate) fn from_modifiers(m: egui::Modifiers) -> Self {
        Self { keep_hue: m.shift, keep_sat: m.command && !m.shift, fine: m.alt }
    }
}

/// What a constraint holds still while the pointer moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WheelLock {
    /// Keep this hue (degrees): only the saturation changes, along the spoke at that hue.
    Hue(f32),
    /// Keep this saturation (0..100): only the hue changes, round the circle at that radius.
    Sat(f32),
}

/// Pointer travel to puck travel with Alt held, as for a slider's fine adjust.
const WHEEL_FINE: f32 = 0.1;

/// The puck as it was when the pointer grabbed it (or a modifier last changed): the hue and
/// saturation a constraint keeps, and the origin a fine adjust measures the pointer's travel from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelGrab {
    pub mods: WheelMods,
    /// The puck's hue (degrees) and saturation (0..100) at the grab.
    hue: f32,
    sat: f32,
    /// The pointer at the grab, as an offset from the wheel's centre.
    origin: egui::Vec2,
}

impl WheelGrab {
    /// Grab a puck at `hue` / `sat` with the pointer `origin` from the centre of a wheel of
    /// radius `rad`. The kept hue is the puck's own, never the angle the pointer happens to be
    /// at. A puck at the centre (saturation under 1) has no hue yet, so there it is the angle of
    /// the pointer at the grab; the same rule covers a non-finite hue.
    pub(crate) fn new(mods: WheelMods, hue: f32, sat: f32, origin: egui::Vec2, rad: f32) -> Self {
        let sat = if sat.is_finite() { sat.clamp(0.0, 100.0) } else { 0.0 };
        let hue = if hue.is_finite() && sat >= 1.0 { hue.rem_euclid(360.0) } else { wheel_pick(origin, rad, None).0 };
        Self { mods, hue, sat, origin }
    }

    /// The constraint this grab holds, if any.
    pub(crate) fn lock(&self) -> Option<WheelLock> {
        if self.mods.keep_hue {
            Some(WheelLock::Hue(self.hue))
        } else if self.mods.keep_sat {
            Some(WheelLock::Sat(self.sat))
        } else {
            None
        }
    }

    /// The new hue and saturation for the pointer at offset `v` from the centre.
    pub(crate) fn pick(&self, v: egui::Vec2, rad: f32) -> (f32, f32) {
        let v = if self.mods.fine {
            // the puck where it was, moved a tenth of the pointer's travel since the grab
            let a = self.hue.to_radians();
            let puck = vec2(a.cos(), -a.sin()) * rad.max(1.0) * (self.sat / 100.0);
            puck + (v - self.origin) * WHEEL_FINE
        } else {
            v
        };
        wheel_pick(v, rad, self.lock())
    }
}

/// A wheel drag holds the pointer, as in Lightroom (issue #1899): it is hidden for the drag, the
/// puck follows the mouse's own travel, and on release the pointer is back where the button went
/// down, so a long (Alt) drag doesn't leave it far from the wheels. On macOS the pointer is locked
/// in place for the drag; elsewhere it moves unseen and is put back. The browser can't move it
/// (eframe's web host ignores the command), so there it only shows again where the drag ended.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct WheelCapture {
    /// Where the button went down: the pointer goes back there.
    origin: Pos2,
    /// Where the pointer would be had it been free: where the drag began plus the travel since.
    pos: Pos2,
    /// Let go early (the window lost focus): the rest of this drag leaves the wheel alone.
    dropped: bool,
    /// The pass that last drew the dragged wheel.
    pass: u64,
}

/// One wheel is dragged at a time, so one capture for them all.
const WHEEL_CAPTURE: &str = "wheelCapture";

/// The mouse's travel this frame: the pointer's, or, while the pointer stands still (locked, or
/// against a screen edge), the raw motion the host reports.
fn wheel_travel(delta: egui::Vec2, motion: Option<egui::Vec2>) -> egui::Vec2 {
    if delta != egui::Vec2::ZERO {
        return delta;
    }
    motion.filter(|m| m.x.is_finite() && m.y.is_finite()).unwrap_or(egui::Vec2::ZERO)
}

/// Where the wheel `resp` reads the pointer this frame: where it clicked, or for a drag the held
/// pointer ([`WheelCapture`]), `None` once a lost focus let go of it (Esc ends the drag itself:
/// egui stops a drag on Esc).
fn wheel_pointer(ui: &egui::Ui, resp: &egui::Response) -> Option<Pos2> {
    let q = resp.interact_pointer_pos()?;
    if !resp.dragged() {
        return Some(q);
    }
    let ctx = ui.ctx();
    let id = egui::Id::unique(WHEEL_CAPTURE);
    let held = ctx.data(|m| m.get_temp::<WheelCapture>(id)).filter(|_| !resp.drag_started());
    let mut cap = held.unwrap_or_else(|| {
        if cfg!(target_os = "macos") {
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::Locked));
        }
        WheelCapture { origin: ui.input(|i| i.pointer.press_origin()).unwrap_or(q), pos: q, ..Default::default() }
    });
    cap.pass = ctx.cumulative_pass_nr();
    if !cap.dropped {
        let (travel, unfocused) = ui.input(|i| {
            // the event, not `focused`: a click that activates the window may land before its focus
            let unfocused = i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)));
            (wheel_travel(i.pointer.delta(), i.pointer.motion()), unfocused)
        });
        if !resp.drag_started() {
            cap.pos += travel;
        }
        if unfocused {
            give_pointer_back(ctx, cap.origin);
            cap.dropped = true;
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
    }
    ctx.data_mut(|m| m.insert_temp(id, cap));
    (!cap.dropped).then_some(cap.pos)
}

/// A drag ended: let go of the held pointer and give it back, unless that was already done.
fn end_wheel_capture(ctx: &egui::Context) {
    if let Some(held) = ctx.data_mut(|m| m.remove_temp::<WheelCapture>(egui::Id::unique(WHEEL_CAPTURE)))
        && !held.dropped
    {
        give_pointer_back(ctx, held.origin);
    }
}

/// Unlock and show the pointer a wheel drag held, back at `origin`.
fn give_pointer_back(ctx: &egui::Context, origin: Pos2) {
    if cfg!(target_os = "macos") {
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
    }
    if cfg!(not(target_arch = "wasm32")) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(origin));
    }
}

/// Once a frame, after the panels: a held pointer stays hidden over whatever set its own cursor,
/// and is given back if no wheel drew this pass (the flyout closed or the view changed under the
/// drag), so it is never left locked or hidden.
pub(crate) fn wheel_pointer_frame_end(app: &mut LightcraftApp, ctx: &egui::Context) {
    let mask_wheel_pass = ctx.data(|m| m.get_temp::<u64>(egui::Id::unique(MASK_WHEEL_CONTROL)));
    if mask_wheel_pass != Some(ctx.cumulative_pass_nr()) {
        super::sliders::end_hidden_drag(app, MASK_WHEEL_CONTROL);
    }
    let id = egui::Id::unique(WHEEL_CAPTURE);
    let Some(cap) = ctx.data(|m| m.get_temp::<WheelCapture>(id)) else { return };
    if cap.pass != ctx.cumulative_pass_nr() {
        end_hue_drag(app, ctx);
        end_wheel_capture(ctx);
    } else if !cap.dropped {
        ctx.set_cursor_icon(egui::CursorIcon::None);
    }
}

/// Hue (degrees) and saturation (0..100) for a pointer at offset `v` from a wheel's centre.
/// `lock`: hold the hue (the saturation is `v` projected onto that hue's spoke) or hold the
/// saturation (the hue is the angle of `v`). A non-finite `v` gives a finite answer (the locked
/// value, else 0).
pub(crate) fn wheel_pick(v: egui::Vec2, rad: f32, lock: Option<WheelLock>) -> (f32, f32) {
    let rad = rad.max(1.0);
    let v = if v.x.is_finite() && v.y.is_finite() { v } else { egui::Vec2::ZERO };
    let angle = || ((-v.y).atan2(v.x).to_degrees() + 360.0) % 360.0;
    match lock {
        Some(WheelLock::Hue(h)) => {
            let h = if h.is_finite() { h } else { 0.0 };
            let a = h.to_radians();
            let along = v.x * a.cos() - v.y * a.sin();
            (h, (along / rad * 100.0).clamp(0.0, 100.0))
        }
        Some(WheelLock::Sat(s)) => (angle(), if s.is_finite() { s.clamp(0.0, 100.0) } else { 0.0 }),
        None => (angle(), (v.length() / rad * 100.0).min(100.0)),
    }
}

fn paint_wheel(p: &egui::Painter, c: Pos2, rad: f32) {
    p.add(wheel_mesh(c, rad));
    p.circle_stroke(c, rad, Stroke::new(1.0, crate::theme::WHEEL_RIM));
}

/// The picture of a grading wheel: a hue disc whose rim is fully saturated display sRGB at full
/// brightness, fading to a neutral grey at the centre. It is built from concentric rings so the
/// saturation ramps evenly with the radius instead of one fan of triangles blending each hue
/// straight into grey (which made the whole disc look muddy, issue #77). Only the drawing:
/// what a position means for the edit is [`wheel_pick`].
pub(crate) fn wheel_mesh(c: Pos2, rad: f32) -> Mesh {
    const SEGMENTS: u32 = 72;
    const RINGS: u32 = 12;
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex { pos: c, uv: Pos2::ZERO, color: wheel_color(0.0, 0.0) });
    // ring k (1..=RINGS) holds SEGMENTS + 1 vertices starting at index 1 + (k - 1) * (SEGMENTS + 1)
    let row = SEGMENTS + 1;
    for k in 1..=RINGS {
        let t = k as f32 / RINGS as f32;
        for i in 0..=SEGMENTS {
            let a = i as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
            mesh.vertices.push(Vertex { pos: c + vec2(a.cos(), -a.sin()) * rad * t, uv: Pos2::ZERO, color: wheel_color(a.to_degrees(), t) });
        }
    }
    for i in 0..SEGMENTS {
        mesh.indices.extend([0, 1 + i, 2 + i]);
    }
    for k in 1..RINGS {
        let inner = 1 + (k - 1) * row;
        let outer = inner + row;
        for i in 0..SEGMENTS {
            mesh.indices.extend([inner + i, outer + i, outer + i + 1, inner + i, outer + i + 1, inner + i + 1]);
        }
    }
    mesh
}

#[cfg(test)]
#[path = "grading_wheel_eye_port_tests.rs"]
mod grading_wheel_eye_port_tests;
