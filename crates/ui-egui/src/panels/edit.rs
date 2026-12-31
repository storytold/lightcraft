//! The Edit panel: histogram, the camera, Auto/B&W, profile, and the Light / Color / Effects / Detail / Optics
//! sections, built from the engine's control specs.

use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};
use egui::epaint::{Mesh, Vertex};
use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, DevelopSettings, Section, Track, WbMode, controls};
use lightcraft_engine::cmd::dcp_profiles::is_dcp_id;
use lightcraft_geom::Point;
use lightcraft_pipeline::{PARAM_AMOUNTS, ParametricGraph};
use lightcraft_raster::Histogram;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::render::Slot;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{
    BAND_COLORS, PANEL_LEFT, SliderOut, divider, flyout_row, hex, panel_margin, panel_row, register, section_header, slider, text_button,
    text_button_quiet,
};
use craft::theme::TypeRole;

mod color_controls;
pub(crate) use color_controls::frame_begin as color_frame_begin;
mod curve;
mod grading;
mod hdr_flow;
mod histogram;
mod lens_blur;
mod lens_profile_picker;
mod light_controls;
mod mixer;
mod point_color_field;
mod sliders;
mod value_keys;
pub(crate) use value_keys::{slider_command, take_horizontal};

/// The Edit panel's key hooks over host input, in the order that keeps one arrow press from nudging twice: the
/// hovered value readout takes its keys first, then the Light and Color rows' hovered-or-focused ones.
pub(crate) fn prepare_keys(app: &mut LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    let before = raw.events.len();
    value_keys::prepare_keys(app, ctx, raw);
    light_controls::prepare_keys(app, ctx, raw);
    color_controls::prepare_keys(app, ctx, raw);
    // Routed keys leave the event list before the background workers' input
    // pumps see it. Count them as activity just like keys passed on to egui.
    if raw.events.len() < before {
        let now = app.tick_now();
        app.caches.last_input = now;
        app.caches.last_move = now;
    }
}

/// Drops a hovered-value nudge that has nothing to land on.
pub(crate) fn guard_value_nudge(app: &LightcraftApp, ctx: &egui::Context) {
    value_keys::guard(app, ctx);
}

pub use curve::MaskCurveDrag;
pub(crate) use curve::{CurveTarget, curve_editor, frame_begin as curve_frame_begin};
use grading::grading;
pub(crate) use grading::wheel_pointer_frame_end;
#[cfg(test)]
pub(crate) use grading::{WheelGrab, WheelLock, WheelMods, wheel_pick};
pub(crate) use histogram::histogram;
use histogram::soft_proofing;
use lens_blur::lens_blur;
use mixer::mixer;
pub(crate) use mixer::{MIXER_ADJUST, MIXER_GROUPS, MIXER_TABS, drop_hidden_mixer_tool, mask_point_color};
#[cfg(test)]
pub(crate) use sliders::reload_preview_only;
pub use sliders::{apply_slider_out, sub_title};
pub(crate) use sliders::{cancel_captured_slider, captured_slider_is_live, control, control_override, end_hidden_drag, preview_only_panel_notice};
use sliders::{hdr_row, header_buttons, profile_menu, quick_develop, reset_tip, section};

/// The White Balance Selector's options, under its row while it is armed (`tool.wbOptions`).
fn wb_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use crate::dialogs::settings::{check, choices};

    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
        let mut change = None;
        let mut loupe = app.ui.settings.wb_loupe;
        if check(ui, "wbLoupe", &mut loupe, "Show loupe") {
            change = Some(json!({"loupe": loupe}));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Sample size")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            let mut size = app.ui.settings.wb_sample_size();
            let mut sizes: Vec<(usize, String)> =
                [(5, "5 × 5"), (11, "11 × 11"), (25, "25 × 25"), (51, "51 × 51"), (101, "101 × 101")].map(|(n, l)| (n, l.to_owned())).into();
            // A size set through `tool.wbOptions` that is not one of these is added last, so the one in use shows as chosen.
            if !sizes.iter().any(|(n, _)| *n == size) {
                sizes.push((size, format!("{size} × {size}")));
            }
            let sizes: Vec<(usize, &str)> = sizes.iter().map(|(n, l)| (*n, l.as_str())).collect();
            if choices(ui, "wbSampleSize", &sizes, &mut size) {
                change = Some(json!({"size": size}));
            }
        });
        let mut close = app.ui.settings.wb_close_after_pick;
        if check(ui, "wbCloseAfterPick", &mut close, "Close after a pick") {
            change = Some(json!({"autoDismiss": close}));
        }
        if let Some(params) = change
            && let Err(e) = app.run("tool.wbOptions", params)
        {
            app.toast_error(ui.ctx(), e);
        }
    });
}

/// A profile checkbox proposes a change to the displayed photo's setting.
fn profile_checkbox(ui: &mut egui::Ui, owner: PhotoId, key: &str, label: &str, tooltip: &str, current: bool) -> Option<bool> {
    use craft::behavior::Proposal;
    use craft::ui::contract::Sizing;

    let checkbox =
        || Checkbox::new(Bind::given(current)).id_salt((key, owner)).label(label.to_owned()).tooltip(tooltip.to_owned()).sizing(Sizing::FillWidth);
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        // Measurement must not mount a live target or consume an old owner's release.
        let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
        let size = checkbox().measure_in(&child, Proposal::Ideal);
        ui.allocate_exact_size(size, egui::Sense::hover());
        return None;
    }
    let shown = checkbox().show(ui);
    // The SDK's interaction rectangle includes the whole localized label, not just its mark.
    crate::widgets::register_response(key, shown.response.interact_rect, &shown.response);
    shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != current)
}

/// One-shot SDK proposals: develop.merge remains the only owner of the photo value.
fn optics_checkbox(ui: &mut egui::Ui, key: &str, label: &str, value: bool) -> Option<bool> {
    let shown = Checkbox::new(Bind::given(value)).id_salt(key).label(crate::i18n::tr(label).to_owned()).show(ui);
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return None;
    }
    crate::widgets::register_response(key, shown.response.rect, &shown.response);
    shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != value)
}

fn optics_checkboxes(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings) -> bool {
    if let Some(ca) = optics_checkbox(ui, "check:optics.removeCA", "Remove Chromatic Aberration", d.optics.remove_ca) {
        let _ = app.run("develop.merge", json!({"settings": {"optics": {"remove_ca": ca}}, "label": "Remove CA"}));
    }
    let mut lp = d.optics.lens_profile;
    if let Some(on) = optics_checkbox(ui, "check:optics.lensProfile", "Enable Lens Corrections", lp) {
        lp = on;
        let ok = app.run("develop.merge", json!({"settings": {"optics": {"lens_profile": lp}}, "label": "Lens Corrections"})).is_ok();
        // Only a successfully enabled target may enter the existing deferred lookup path.
        if ok && lp {
            let without = crate::lens_db::to_look_up(&app.session, id);
            app.ui.lens_lookup_queue(app.session.library_generation()).extend(without);
        }
    }
    lp
}

/// The vignette's center: a picker for a point on the photo, and the way back to the crop's center once one is chosen.
fn vignette_center(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let on = d.vignette.amount != 0.0;
    // (an id of its own: one counted from the rows above changes as Tab leaves the slider before it, and loses the focus)
    let own = egui::UiBuilder::new().scope_id(ui.scope_id().with("vignetteCenter"));
    egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
        ui.scope_builder(own, |ui| {
            ui.horizontal_wrapped(|ui| {
                let active = app.ui.tool == "vignetteCenter";
                let tip = "Click the point on the photo the vignette is centered on";
                if crate::widgets::icon_button(ui, "vignetteCenter", Icon::Picker, vec2(28.0, 28.0), active, on, tip).clicked() {
                    if active {
                        app.ui.tool.clear();
                    } else if let Err(e) = app.run("tool.vignetteCenter", json!({})) {
                        app.toast(ui.ctx(), e);
                    }
                }
                if on
                    && d.vignette.center.is_some()
                    && crate::widgets::text_button(ui, "vignetteCenterReset", "Center on Crop", false).clicked()
                    && let Err(e) = app.run("develop.vignetteCenter", json!({}))
                {
                    app.toast(ui.ctx(), e);
                }
            })
        });
    });
}

/// One real radio arena owns the complete localized style labels; the engine still owns every edit.
fn vignette_style(
    app: &LightcraftApp,
    ui: &mut egui::Ui,
    owner: PhotoId,
    current: lightcraft_develop::VignetteStyle,
) -> Option<lightcraft_develop::VignetteStyle> {
    use craft::behavior::{NavShape, Proposal};
    use craft::ui::choice::{Radio, RadioGroup};
    use craft::ui::contract::ShowContainer as _;
    use lightcraft_develop::VignetteStyle as V;

    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;

    let styles = [
        (V::HighlightPriority, "Highlight", "highlightPriority"),
        (V::ColorPriority, "Color", "colorPriority"),
        (V::PaintOverlay, "Paint", "paintOverlay"),
    ];
    let active = styles.iter().position(|(style, _, _)| *style == current);
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let interactive = real && ui.is_enabled() && app.session.active() == Some(owner);
    let picked = egui::Frame::NONE
        .inner_margin(panel_row(ui))
        .show(ui, |ui| {
            if !interactive {
                ui.disable();
            }
            let width = ui.available_width().min((ui.clip_rect().right() - ui.cursor().left()).max(1.0)).max(1.0);
            let cells = choice_widths(ui, (width - 2.0 * gap.inline).max(3.0), styles.map(|(_, label, _)| crate::i18n::tr(label)));
            let mut activated = None;
            let mut body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap.inline;
                    for (index, ((_, label, key), cell_width)) in styles.iter().zip(cells).enumerate() {
                        ui.allocate_ui_with_layout(egui::vec2(cell_width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_min_width(cell_width);
                            ui.set_max_width(cell_width);
                            let response = Radio::new(index as u8)
                                .id_salt(("vignette-style-choice", owner, key))
                                .label(crate::i18n::tr(label).to_owned())
                                .show(ui);
                            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                                // rect is the mark; the actual SDK interaction rectangle includes its whole label.
                                crate::widgets::register_response(format!("button:vignetteStyle-{key}"), response.interact_rect, &response);
                                // The original action also runs when its current style is genuinely reactivated.
                                // Read that real response, never infer activation from a changed binding or focus.
                                if interactive && response.enabled() && response.clicked() {
                                    activated = Some(index);
                                }
                            }
                        });
                    }
                });
            };
            let selected = active.unwrap_or_default() as u8;
            let child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY)))
                    .sizing_pass()
                    .invisible(),
            );
            let size = RadioGroup::new(crate::i18n::tr("Vignette").to_owned(), Bind::given(selected))
                .id_salt(("vignette-style", owner))
                .nav(NavShape::Flat)
                .enabled(interactive)
                .measure_in(&child, Proposal::Ideal, &mut body);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
            if !real {
                // External SDK measurement can use a non-sizing egui Ui. Allocate, but never mount members.
                return None;
            }
            let shown = RadioGroup::new(crate::i18n::tr("Vignette").to_owned(), Bind::given(selected))
                .id_salt(("vignette-style", owner))
                .nav(NavShape::Flat)
                .enabled(interactive)
                .show_at(ui, rect, &mut body);
            shown.output.events.committed().copied().map(usize::from).or(activated)
        })
        .inner;
    if interactive && app.session.active() == Some(owner) { picked.and_then(|index| styles.get(index).map(|(style, _, _)| *style)) } else { None }
}

/// Effects > Glow: Amount, then the style and its sliders, disabled until Amount is above zero.
fn glow(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, owner: PhotoId) {
    use craft::ui::contract::Entry;
    use lightcraft_develop::GlowStyle as G;

    sub_title(ui, crate::i18n::tr("Glow"));
    control(app, ui, d, "effects.glow.amount", true);
    let on = d.effects.glow.amount > 0.0;
    let style = d.effects.glow.style;
    let styles = [
        (G::Bloom, "bloom", "Bloom"),
        (G::Diffusion, "diffusion", "Diffusion"),
        (G::Halation, "halation", "Halation"),
        (G::Motion, "motion", "Motion"),
        (G::Streak, "streak", "Streak"),
    ];
    let entries: Vec<_> = styles.iter().map(|(_, key, label)| Entry::new((*key).to_owned(), crate::i18n::tr(label).to_owned())).collect();
    let current = styles.iter().find(|(s, ..)| *s == style).map_or("bloom", |(_, key, _)| *key).to_owned();
    let picked = egui::Frame::NONE
        .inner_margin(panel_row(ui))
        .show(ui, |ui| {
            if !on || app.session.active() != Some(owner) {
                ui.disable();
            }
            ui.horizontal(|ui| {
                ui.label(crate::i18n::tr("Style"));
                let width = ui.available_width();
                crate::widgets::select(ui, "dropdown:glowStyle", crate::i18n::tr("Style"), current, &entries, None, Some(width))
            })
            .inner
        })
        .inner;
    if let Some(key) = picked
        && app.session.active() == Some(owner)
    {
        // a refused command is reported by `run`; the next frame shows the style still in effect
        let _ = app.run("develop.merge", json!({"settings": {"effects": {"glow": {"style": key}}}, "label": "Glow Style"}));
    }
    for c in ["effects.glow.range", "effects.glow.spread", "effects.glow.warmth"] {
        control(app, ui, d, c, on);
    }
    for c in ["effects.glow.direction", "effects.glow.softness"] {
        if matches!(style, G::Motion | G::Streak) {
            control(app, ui, d, c, on);
        } else {
            end_hidden_drag(app, c);
        }
    }
}

/// How wide each of three radio choices in a row of `width` is: room for its own label, with the rest shared equally,
/// so a longer word isn't broken while its neighbours have room to spare. Equal thirds when the labels don't all fit.
fn choice_widths(ui: &egui::Ui, width: f32, labels: [&str; 3]) -> [f32; 3] {
    let font = Tokens::role(ui, TypeRole::Body);
    let texts = labels.map(|label| ui.painter().layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::PLACEHOLDER).size().x.ceil());
    let rest = (width - texts.iter().sum::<f32>()) / 3.0;
    // the mark and its gap take less than a control's height
    let mark = craft::ui::runtime::env::Env::of(ui).tokens.size.control.md;
    if rest >= mark { texts.map(|text| text + rest) } else { [width / 3.0; 3] }
}

/// The camera photo `id` was taken with, maker and model ([`lightcraft_catalog::Meta::camera_name`]), on its own line
/// above the Edit header (widget `edit:camera`). A label, so screen readers read it; a long name is cut short with …
/// and shown whole on hover. The line keeps its height for a photo that names no camera, so the controls below stay
/// in place from one photo to the next.
fn camera_line(app: &LightcraftApp, ui: &mut egui::Ui, id: PhotoId, t: &Tokens) {
    let font = Tokens::role(ui, TypeRole::Body);
    // a drawn line is rounded to whole pixels, which the font's own row height is not
    let height = ui.painter().layout_no_wrap(" ".to_owned(), font.clone(), t.text_label).size().y;
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(panel_margin(gap.section, 0.0)).show(ui, |ui| {
        ui.set_min_size(vec2(ui.available_width(), height));
        if let Some(name) = app.session.catalog.photo(id).and_then(|p| p.meta.camera_name()) {
            let r = ui.add(egui::Label::new(RichText::new(name).font(font).color(t.text_label)).truncate());
            register(ui, "edit:camera", r.rect);
        }
    });
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    value_keys::guard(app, ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    light_controls::apply_pending(app, ui);
    color_controls::apply_pending(app, ui.ctx());
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    // a raw shown from its embedded JPEG (preview only) gets the rendered-file white balance scale
    let raw = app.session.catalog.photo(id).is_some_and(|p| p.develops_raw() && !p.relative_wb());
    let mut d = d;
    if d.wb.mode == WbMode::AsShot && app.session.catalog.photo(id).is_some_and(|p| p.relative_wb()) {
        let wb = &mut std::sync::Arc::make_mut(&mut d).wb;
        wb.temp = 6500.0;
        wb.tint = 0.0;
    } else if raw {
        // the Kelvin sliders show the white balance in effect: As Shot reads the file's as-shot white (the stored
        // numbers can predate a decoder update, or the camera's matrices giving the file its Kelvin scale), a
        // preset its Kelvin value, and a value written on the old relative scale the Kelvin it renders as
        let info = app.session.source_info(id);
        let (temp, tint) = lightcraft_engine::pipeline::local::effective_wb(&info, &d);
        let wb = &mut std::sync::Arc::make_mut(&mut d).wb;
        wb.temp = temp;
        wb.tint = tint;
    }
    let preview_only = app.session.catalog.photo(id).and_then(|p| p.preview_only.clone());

    if app.ui.soft_proof {
        soft_proofing(app, ui, id);
    }
    camera_line(app, ui, id, &t);
    // header: Edit + Auto / B&W / HDR
    let mut reset_clicked = false;
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(
        pos2(hr.left() + PANEL_LEFT, hr.bottom() - 10.0),
        Align2::LEFT_CENTER,
        crate::i18n::tr("Edit"),
        Tokens::role(ui, TypeRole::Heading),
        t.text,
    );
    egui::Frame::NONE.inner_margin(panel_margin(gap.item, gap.section)).show(ui, |ui| {
        let tip = reset_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac);
        let clicks = header_buttons(ui, crate::is_bw(&d), d.hdr.enabled, &tip);
        if clicks.auto {
            let _ = app.run("develop.auto", json!({}));
            app.toast(ui.ctx(), crate::i18n::tr("Auto settings applied"));
        }
        if clicks.bw {
            let _ = app.run("develop.treatment", json!({}));
        }
        if clicks.hdr {
            let _ = app.run("develop.hdr", json!({"enabled": !d.hdr.enabled}));
        }
        reset_clicked = clicks.reset;
        // Auto Fix (#4856) on a row of its own: one more header button would push Reset onto a second row.
        // The wand and a wider button make it the panel's one-click start, not one more toggle.
        ui.add_space(6.0);
        if crate::button::Button::new("Auto Fix")
            .icon(Icon::Wand)
            .small()
            .widget("button:fix")
            .tooltip("Correct light and colour cast in one step")
            .show(ui)
            .clicked()
        {
            // (a second one while the first runs is refused: say so, as the white balance picker does)
            if let Err(e) = app.run("develop.autoFix", json!({})) {
                app.toast(ui.ctx(), e);
            }
        }
    });
    if let Some(why) = &preview_only {
        egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.section)).show(ui, |ui| preview_only_panel_notice(app, ui, "edit", id, why));
    }
    super::negative::edit_link(app, ui, &d);
    let n = app.session.selection.ids.len();
    if n > 1 && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid) {
        quick_develop(app, ui, n);
    }
    if app.session.auto_sync && n > 1 {
        egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.section)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(crate::i18n::tr_format!("Auto Sync: edits apply to {n} photos", n = n))
                        .font(Tokens::role(ui, TypeRole::Label))
                        .color(t.accent),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if text_button_quiet(ui, "autoSyncOff", crate::i18n::tr("Turn Off"), false).clicked() {
                        let _ = app.run("develop.autoSync", json!({"on": false}));
                    }
                });
            });
        });
    }
    divider(ui);
    // profile row
    egui::Frame::NONE.inner_margin(panel_margin(gap.section, gap.section)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Profile")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            // a long name is cut short before Browse Profiles: a wider row would widen the whole panel's
            // content, and the sliders below would run past its edge
            let max = ui.available_width() - 28.0 - ui.spacing().item_spacing.x;
            let r = crate::widgets::dropdown_within(
                ui,
                "profile",
                &super::profiles::applied_profile_label(app, &d.profile.id),
                Tokens::role(ui, TypeRole::Body),
                t.text_label,
                max,
            );
            if let Some(look) = lightcraft_engine::camera_looks::find(&d.profile.id) {
                let _ = r.clone().on_hover_text(crate::i18n::tr(&look.description));
            }
            // a speculative pass (egui sizing, an SDK measure) shows no menu: its rows would claim the real run's ids
            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                use craft::ui::contract::ShowContainer as _;
                use craft::ui::contract::overlay::Trigger;
                craft::ui::menu::Menu::new(crate::i18n::tr("Profile").to_owned())
                    .id_salt(("profile-menu", app.session.active()))
                    .opened_by(&r, Trigger::Click)
                    .show(ui, |ui, _| profile_menu(app, ui, &d));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::widgets::icon_button(
                    ui,
                    "profileBrowser",
                    Icon::ProfileGrid,
                    vec2(28.0, 28.0),
                    false,
                    true,
                    crate::i18n::tr("Browse Profiles"),
                )
                .clicked()
                    // a measuring run of the panel (the framework sizes it before placing it) never acts
                    && !ui.is_sizing_pass()
                    && !craft::ui::runtime::measure::active(ui.ctx())
                {
                    let _ = app.run("panel.profiles", json!({}));
                }
            });
        });
    });
    super::profiles::missing_look_notice(app, ui, id);
    let local_tone = app.session.source_info(id).local_tone.is_some();
    let infrared = app.session.catalog.photo(id).filter(|p| p.fitted_look() && !is_dcp_id(&p.develop.profile.id)).map(|p| p.develop.infrared);
    if super::profiles::shows_profile_amount(app, &d.profile.id) {
        control(app, ui, &d, "profile.amount", true);
        ui.add_space(if local_tone || infrared.is_some() { gap.row } else { gap.section });
    } else {
        end_hidden_drag(app, "profile.amount");
    }
    if local_tone || infrared.is_some() {
        egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.section)).show(ui, |ui| {
            if local_tone
                && let Some(on) = profile_checkbox(
                    ui,
                    id,
                    "check:profile.cameraLocalTone",
                    crate::i18n::tr("Camera local tone mapping"),
                    crate::i18n::tr("Apply the local tone mapping stored in the raw (Apple ProRAW), as the camera renders it"),
                    d.profile.camera_local_tone,
                )
            {
                let _ = app.run("develop.merge", json!({"settings": {"profile": {"camera_local_tone": on}}, "label": "Camera Local Tone Mapping"}));
            }
            if let Some(current) = infrared
                && let Some(enabled) = profile_checkbox(
                    ui,
                    id,
                    "check:profile.infrared",
                    crate::i18n::tr("Infrared camera look"),
                    crate::i18n::tr("For infrared-converted cameras, use a look fitted to this RAW photo’s embedded JPEG. A fit may be unavailable."),
                    current,
                )
                && app.session.active() == Some(id)
            {
                match app.run("develop.infrared", json!({"enabled": enabled})) {
                    Ok(_) => ui.ctx().request_repaint(),
                    Err(error) => app.toast(ui.ctx(), error),
                }
            }
        });
    }
    divider(ui);

    section(app, ui, &d, "light", "Light", |app, ui, d| {
        hdr_row(app, ui, d, id);
        for c in ["light.exposure", "light.contrast", "light.highlights", "light.shadows", "light.whites", "light.blacks"] {
            light_controls::control(app, ui, d, c, true);
        }
        ui.add_space(gap.stack);
        if d.hdr.enabled {
            let open = app.ui.flyout_open("sdrRendition");
            if flyout_row(ui, "sdrRendition", "SDR Rendition", Icon::Sliders, open).clicked() {
                app.ui.toggle_flyout("sdrRendition");
            }
            if open {
                for c in ["hdr.sdrBrightness", "hdr.sdrContrast", "hdr.sdrHighlights", "hdr.sdrShadows", "hdr.sdrWhites", "hdr.sdrClarity"] {
                    control(app, ui, d, c, true);
                }
                ui.add_space(gap.stack);
            }
        }
        let open = app.ui.flyout_open("curve");
        if flyout_row(ui, "curve", crate::i18n::tr("Curve"), Icon::Curve, open).clicked() {
            app.ui.toggle_flyout("curve");
        }
        if open {
            curve_editor(app, ui, id, d, CurveTarget::Photo);
        }
        ui.add_space(gap.section);
    });
    let bw = crate::is_bw(&d);
    section(app, ui, &d, "color", if bw { "Black & White" } else { "Color" }, |app, ui, d| {
        // White balance row
        // the eyedropper's glyph sits inside its button, so the button starts a little left to line up with the labels
        let mut margin = panel_row(ui);
        margin.left -= gap.inline as i8;
        egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap.inline;
                let active = app.ui.tool == "wbPicker";
                if crate::widgets::icon_button(
                    ui,
                    "wbPicker",
                    Icon::Picker,
                    vec2(28.0, 28.0),
                    active,
                    true,
                    crate::i18n::tr("White Balance Selector (W)"),
                )
                .clicked()
                {
                    if active {
                        app.ui.tool.clear();
                    } else if let Err(e) = app.run("tool.wbPicker", json!({})) {
                        // the same as W: from Compare, Survey or the grid it opens the photo in Detail
                        app.toast(ui.ctx(), e);
                    }
                }
                color_controls::preset(app, ui, d.wb.mode);
            });
        });
        if app.ui.tool == "wbPicker" {
            wb_options(app, ui);
        }
        color_controls::values(app, ui, d, raw);
        let strength = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
            color_controls::adjustment(app, ui, d, "color.vibrance");
            color_controls::adjustment(app, ui, d, "color.saturation");
        };
        if !bw {
            strength(app, ui);
        }
        ui.add_space(gap.stack);
        let open = app.ui.flyout_open("mixer");
        if flyout_row(ui, "mixer", if bw { "B&W Mixer" } else { "Color Mixer" }, Icon::Palette, open).clicked() {
            app.ui.toggle_flyout("mixer");
        }
        if open {
            mixer(app, ui, d);
        }
        // Chroma still scales a non-neutral band's contribution to lightness. Keep
        // these controls available without placing them ahead of the B&W mixer.
        if bw {
            let open = app.ui.flyout_open("bwConversion");
            if flyout_row(ui, "bwConversion", "Advanced Mix", Icon::Sliders, open).clicked() {
                app.ui.toggle_flyout("bwConversion");
            }
            if open {
                egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                    let note = crate::i18n::tr("Vibrance and Saturation can change the strength of the B&W mix.");
                    ui.label(egui::RichText::new(note).font(Tokens::role(ui, TypeRole::Body)).color(t.text_label));
                });
                strength(app, ui);
            }
        }
        let open = app.ui.flyout_open("grading");
        if flyout_row(ui, "grading", crate::i18n::tr("Color Grading"), Icon::GradeAll, open).clicked() {
            app.ui.toggle_flyout("grading");
        }
        if open {
            grading(app, ui, d, id);
        }
        ui.add_space(gap.section);
    });
    section(app, ui, &d, "effects", "Effects", |app, ui, d| {
        for c in ["effects.texture", "effects.clarity", "effects.dehaze"] {
            control(app, ui, d, c, true);
        }
        sub_title(ui, crate::i18n::tr("Vignette"));
        if let Some(style) = vignette_style(app, ui, id, d.vignette.style) {
            let _ =
                app.run("develop.merge", serde_json::json!({"settings": {"vignette": {"style": serde_json::to_value(style).unwrap_or_default()}}}));
        }
        for c in ["vignette.amount", "vignette.midpoint", "vignette.feather", "vignette.roundness", "vignette.highlights"] {
            let enabled = c == "vignette.amount" || d.vignette.amount != 0.0;
            control(app, ui, d, c, enabled);
        }
        vignette_center(app, ui, d);
        sub_title(ui, crate::i18n::tr("Grain"));
        // Size and Roughness also shape the grain a mask adds
        let grainy = d.grain.amount != 0.0
            || d.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.section_enabled("effects") && m.adjust.grain > 0.0);
        for c in ["grain.amount", "grain.size", "grain.roughness"] {
            control(app, ui, d, c, c == "grain.amount" || grainy);
        }
        glow(app, ui, d, id);
        ui.add_space(gap.section);
    });
    section(app, ui, &d, "detail", "Detail", |app, ui, d| {
        for c in ["detail.sharpenAmount", "detail.sharpenRadius", "detail.sharpenDetail", "detail.sharpenMasking"] {
            control(app, ui, d, c, c == "detail.sharpenAmount" || d.detail.sharpen_amount > 0.0);
        }
        // AI Denoise is its own tool, apart from the manual noise reduction sliders below it
        sub_title(ui, crate::i18n::tr("AI Denoise"));
        // AI Denoise: how much of the photo's cleaned picture to mix in (raw files only), and what that picture is doing
        let applicable = !matches!(app.session.denoise_photo_state(id), lightcraft_engine::denoise::PhotoState::NotApplicable);
        let on = d.enhance.denoise_enabled();
        super::denoise::detail_toggle(app, ui, id, on, applicable);
        let method_available = applicable && super::denoise::detail_model(app, ui, id);
        control(app, ui, d, "enhance.denoise", applicable && on);
        if method_available {
            super::denoise::detail_status(app, ui, id, if on { d.enhance.denoise } else { 0.0 });
        }
        sub_title(ui, crate::i18n::tr("Noise Reduction"));
        for c in ["detail.nrLuminance", "detail.nrDetail", "detail.nrContrast", "detail.nrColor", "detail.nrColorDetail", "detail.nrColorSmoothness"]
        {
            control(app, ui, d, c, true);
        }
        // single outlier photosites, replaced in the raw mosaic (#1345): raws only
        if app.session.catalog.photo(id).is_some_and(|p| p.develops_raw()) {
            egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                let mut on = d.detail.nr_outliers;
                if crate::dialogs::settings::check(ui, "detail.nrOutliers", &mut on, "Remove Hot Pixels") {
                    let _ = app.run("develop.merge", json!({"settings": {"detail": {"nr_outliers": on}}, "label": "Remove Hot Pixels"}));
                }
            });
        }
        ui.add_space(gap.section);
    });
    section(app, ui, &d, "optics", "Optics", |app, ui, d| {
        let has_lens = app.session.catalog.photo(id).is_some_and(|p| p.embedded_lens.is_some());
        egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
            let lp = optics_checkboxes(app, ui, id, d);
            if lp && let Some(p) = app.session.catalog.photo(id).cloned() {
                let text = crate::lens_db::readout(app, &p);
                if !text.is_empty() {
                    let r = ui.label(egui::RichText::new(text).font(Tokens::role(ui, TypeRole::Caption)).color(Tokens::get(ui.ctx()).text_dim));
                    crate::widgets::register(ui, "optics:lensProfile", r.rect);
                }
                lens_profile_choice(app, ui, id, &p);
            }
        });
        if d.optics.lens_profile {
            for c in ["optics.profileDistortion", "optics.profileVignetting"] {
                control(app, ui, d, c, has_lens);
            }
        }
        sub_title(ui, crate::i18n::tr("Manual"));
        for c in ["optics.distortion", "optics.vignetting"] {
            control(app, ui, d, c, true);
        }
        control(app, ui, d, "optics.vignettingMidpoint", d.optics.vignetting != 0.0);
        ui.add_space(gap.stack);
        let open = app.ui.flyout_open("defringe");
        if flyout_row(ui, "defringe", crate::i18n::tr("Defringe"), Icon::Picker, open).clicked() {
            app.ui.toggle_flyout("defringe");
        }
        if open {
            crate::panels::aidefringe::section(app, ui, id, d);
            sub_title(ui, crate::i18n::tr("Manual"));
            control(app, ui, d, "optics.defringePurple", true);
            let on = d.optics.defringe_purple_amount > 0.0;
            control(app, ui, d, "optics.defringePurpleHueLo", on);
            control(app, ui, d, "optics.defringePurpleHueHi", on);
            control(app, ui, d, "optics.defringeGreen", true);
            let on = d.optics.defringe_green_amount > 0.0;
            control(app, ui, d, "optics.defringeGreenHueLo", on);
            control(app, ui, d, "optics.defringeGreenHueHi", on);
            sub_title(ui, crate::i18n::tr("Lateral Chromatic Aberration"));
            control(app, ui, d, "optics.caRed", true);
            control(app, ui, d, "optics.caBlue", true);
        }
        ui.add_space(gap.section);
    });
    section(app, ui, &d, "lensBlur", "Lens Blur", |app, ui, d| {
        lens_blur(app, ui, d);
        ui.add_space(gap.section);
    });
    // A mixer Lightroom hasn't got, mainly for infrared: swap red and blue, or pull down a channel
    // white balance can't reach (issue #2158).
    section(app, ui, &d, "channelMixer", "Channel Mixer", |app, ui, d| {
        // the infrared workflow in two clicks: pick foliage to neutralize, then swap red and blue;
        // the row wraps, so a longer translation (Finnish) or a narrow panel drops the button to
        // its own line instead of past the panel's edge
        egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let active = app.ui.tool == "mixerPicker";
                if crate::widgets::icon_button(
                    ui,
                    "mixerPicker",
                    Icon::Picker,
                    vec2(28.0, 28.0),
                    active,
                    true,
                    "Click a spot that should be neutral (for infrared: foliage)",
                )
                .clicked()
                {
                    if active {
                        app.ui.tool.clear();
                    } else if let Err(e) = app.run("tool.mixerPicker", json!({})) {
                        app.toast(ui.ctx(), e);
                    }
                }
                if crate::widgets::text_button(ui, "mixerSwapRB", "Swap Red and Blue", false).clicked()
                    && let Err(e) = app.run("develop.mixerSwapRB", json!({}))
                {
                    app.toast(ui.ctx(), e);
                }
            });
        });
        for (title, k) in [("Red Output", "red"), ("Green Output", "green"), ("Blue Output", "blue")] {
            sub_title(ui, title);
            for (name, src) in [("Red", "red"), ("Green", "green"), ("Blue", "blue")] {
                control_override(app, ui, d, &format!("channelMixer.{k}.{src}"), true, Some(name));
            }
        }
        ui.add_space(gap.section);
    });
    // Lightroom Classic's Calibration panel (the cloud app hides it): last, like there.
    section(app, ui, &d, "calibration", "Calibration", |app, ui, d| {
        sub_title(ui, crate::i18n::tr("Shadows"));
        control(app, ui, d, "calibration.shadowsTint", true);
        for (title, k) in [("Red Primary", "red"), ("Green Primary", "green"), ("Blue Primary", "blue")] {
            sub_title(ui, title);
            control(app, ui, d, &format!("calibration.{k}Hue"), true);
            control(app, ui, d, &format!("calibration.{k}Sat"), true);
        }
        ui.add_space(gap.section);
    });
    // room to scroll the last section clear of the panel's end
    ui.add_space(craft::theme::Space::S32.px());
    // A pending numeric edit commits on blur before the explicit Reset takes precedence.
    if reset_clicked {
        let _ = app.run("develop.reset", json!({}));
    }
}

/// Optics ▸ Lens Profile: pick the photo's profile from the lens database by hand, for a lens its file doesn't name or
/// the database doesn't recognise (issue #1049). The list is the camera's mount's lenses, narrowed by what is typed.
fn lens_profile_choice(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, p: &lightcraft_catalog::Photo) {
    if !p.develops_raw() || lightcraft_engine::lens_profiles::database().is_none() {
        return;
    }
    let chosen = p.embedded_lens.as_ref().is_some_and(|l| l.source == lightcraft_develop::LensSource::Chosen).then(|| p.meta.lens.trim());
    // the list changes with the photo, its camera, the lens database in use and its order, and is asked for only then
    let order = match app.ui.settings.lens_order {
        lightcraft_engine::lens_profiles::LensOrder::Name => "name",
        lightcraft_engine::lens_profiles::LensOrder::MakerFocal => "maker",
    };
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (id.0, &p.meta.make, &p.meta.camera, lightcraft_engine::lens_profiles::generation(), order).hash(&mut h);
        h.finish()
    };
    let picked = ui
        .vertical(|ui| {
            lens_profile_picker::show(ui, key, chosen, || {
                app.run("lens.profiles", json!({"id": id.0, "order": order}))
                    .ok()
                    .and_then(|v| v["profiles"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()))
                    .unwrap_or_default()
            })
        })
        .inner;
    let Some(name) = picked else { return };
    // the photo the panel shows, as the other Optics controls: never the rest of the selection
    match app.run("photo.chooseLensProfile", json!({"ids": [id.0], "lens": name})) {
        // the photo couldn't be given it: say why (its file isn't there, a zoom needs a focal length…; the engine's
        // reason is in English)
        Ok(r) => {
            if let Some(why) = r["skipped"].as_array().and_then(|a| a.first()).and_then(|s| s["why"].as_str()) {
                app.toast_error(ui.ctx(), crate::i18n::tr_format!("{name} wasn't applied: {why}", name = name, why = why));
            }
        }
        Err(e) => app.toast_error(ui.ctx(), e),
    }
}

#[cfg(test)]
#[path = "optics_checkbox_port_tests.rs"]
mod optics_checkbox_port_tests;

#[cfg(test)]
mod vignette_style_flow_tests;

#[cfg(test)]
#[path = "edit/camera_local_tone_flow_tests.rs"]
mod camera_local_tone_flow_tests;
