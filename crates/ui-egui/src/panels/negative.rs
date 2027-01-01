//! The Convert Negative panel (Photo ▸ Convert Negative): a scanned film negative as a positive.
//!
//! Simple shows the film preset and six sliders. Advanced adds the film base and a gray point
//! picked from the scan with the selector (the `negBase` / `negGray` canvas tools, which run
//! `develop.negativePick`), how the measurement balances colour, the tone profile, white balance,
//! colour look, the tone sliders and the toning controls (colour separation, highlight, shadow and
//! mid-tone tints, roll-offs). The sliders are develop controls (`negative.*`); everything else,
//! the measurement border included, goes through `develop.negative`.
//!
//! On a converted photo the Edit panel has a row that leads back here ([`edit_link`]).

use craft::theme::TypeRole;
use egui::{Color32, Sense, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, DevelopSettings, controls};
use lightcraft_pipeline::negative::film::PRESETS;
use serde_json::{Value, json};

use super::edit::control;
use super::right::header;
use crate::LightcraftApp;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{divider, register, text_button, text_button_quiet};

/// The Simple panel's sliders.
const SIMPLE: [&str; 6] = ["negative.exposure", "negative.brightness", "negative.contrast", "negative.temp", "negative.tint", "negative.saturation"];

/// The tone sliders Advanced adds, above Dynamic Range ([`range_slider`]).
const ADVANCED: [&str; 6] = ["negative.highlights", "negative.shadows", "negative.whites", "negative.blacks", "negative.fade", "negative.glow"];

/// The toning controls under the tone sliders: colour separation, then each tint under its small
/// heading, then the roll-offs.
const TONING: [(Option<&str>, &[&str]); 5] = [
    (None, &["negative.separation"]),
    (Some("Highlight Tint"), &["negative.highlightHue", "negative.highlightAmount", "negative.highlightReach"]),
    (Some("Shadow Tint"), &["negative.shadowHue", "negative.shadowAmount", "negative.shadowReach"]),
    (Some("Mid-tone Tint"), &["negative.midHue", "negative.midAmount"]),
    (None, &["negative.highlightRolloff", "negative.shadowRolloff"]),
];

/// The Border slider: the share of each edge the measurement leaves out, in percent. It is not a
/// develop control (it belongs to the measurement, which `develop.negative` makes), so it has its
/// own spec.
const BORDER: lightcraft_develop::ControlSpec = lightcraft_develop::ControlSpec {
    id: "negative.border",
    label: "Border",
    section: lightcraft_develop::Section::Negative,
    min: 0.0,
    max: 45.0,
    default: lightcraft_develop::DEFAULT_MEASURE_BORDER * 100.0,
    step: 0.5,
    decimals: 1,
    track: lightcraft_develop::Track::Plain,
};

/// The Border slider. A drag or a typed value is shown as it moves, and the scan is measured again
/// once, when it ends: one undo step, with the border the photo keeps for later measurements.
fn border_slider(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, stored: f64) {
    let draft_key = egui::Id::unique(("negative-border-draft", id.0));
    let stored = (stored * 1e8).round() / 1e6;
    // A draft belongs to a drag that goes on from frame to frame. When the row was not drawn in the
    // frame before (Simple, another photo, the panel closed), that drag is over and its gesture end
    // never reaches this row: the stored border shows.
    let seen_key = egui::Id::unique(("negative-border-seen", id.0));
    let frame = ui.ctx().cumulative_frame_nr();
    if ui.data(|d| d.get_temp::<u64>(seen_key)).is_none_or(|seen| frame > seen.saturating_add(1)) {
        ui.data_mut(|d| d.remove_temp::<f64>(draft_key));
    }
    ui.data_mut(|d| d.insert_temp(seen_key, frame));
    let draft = ui.data(|d| d.get_temp::<f64>(draft_key));
    let out = crate::widgets::slider_salted(ui, &BORDER, draft.unwrap_or(stored), true, None, egui::Id::unique(id.0));
    if out.cancelled {
        ui.data_mut(|d| d.remove_temp::<f64>(draft_key));
        return;
    }
    let value = out.value.or(draft);
    if out.drag_stopped {
        ui.data_mut(|d| d.remove_temp::<f64>(draft_key));
        if let Some(v) = value.filter(|v| (v - stored).abs() > 1e-9) {
            set(app, ui, json!({"border": v}));
        }
    } else if let Some(v) = out.value {
        ui.data_mut(|d| d.insert_temp(draft_key, v));
    }
}

/// Menu labels of the tone profiles, colour looks and white-balance presets, by the film model's
/// names.
const TONES: [(&str, &str); 14] = [
    ("film", "Film"),
    ("lab_standard", "Lab Standard"),
    ("lab_soft", "Lab Soft"),
    ("lab_hard", "Lab Hard"),
    ("lab_highlight_soft", "Lab Highlight Soft"),
    ("lab_highlight_hard", "Lab Highlight Hard"),
    ("lab_shadow_soft", "Lab Shadow Soft"),
    ("lab_shadow_hard", "Lab Shadow Hard"),
    ("linear", "Linear"),
    ("linear_deep", "Linear Deep"),
    ("linear_flat", "Linear Flat"),
    ("cinematic", "Cinematic"),
    ("cinematic_flat", "Cinematic Flat"),
    ("cinematic_rich", "Cinematic Rich"),
];
const LOOKS: [(&str, &str); 5] = [("neutral", "Neutral"), ("lab_warm", "Lab Warm"), ("lab_cool", "Lab Cool"), ("print", "Print"), ("clean", "Clean")];
const WBS: [(&str, &str); 4] = [("as_is", "As Shot"), ("warm", "Warm"), ("cool", "Cool"), ("tungsten_film", "Tungsten Film")];
/// How the measurement balances colour: the channel medians brought together (a grey scene
/// average), or the scene's own colour kept.
const BALANCES: [(&str, &str); 2] = [("neutral", "Neutral"), ("scene", "Scene Color")];

fn padded(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(gap.stack, gap.stack)).show(ui, add);
}

/// Runs `develop.negative` with `p`, telling the user when it fails.
fn set(app: &mut LightcraftApp, ui: &egui::Ui, p: Value) {
    if let Err(e) = app.run("develop.negative", p) {
        app.toast(ui.ctx(), e);
    }
}

/// A labelled dropdown of `options` (value, label) plus "From Preset" (the empty value) when
/// `from_preset` names what the preset uses; picking one sets `key`.
fn choice(app: &mut LightcraftApp, ui: &mut egui::Ui, key: &str, label: &str, current: &str, options: &[(&str, &str)], from_preset: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    let from = from_preset.map(|p| format!("{} ({})", crate::i18n::tr("From Preset"), crate::i18n::tr(p)));
    let mut items: Vec<(&str, &str, &str)> = Vec::with_capacity(options.len() + 1);
    if let Some(from) = &from {
        items.push(("", from, "preset"));
    }
    items.extend(options.iter().map(|(value, name)| (*value, *name, *value)));
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            if let Some(value) = crate::widgets::menu_dropdown(ui, &format!("negative-{key}"), label, "", &items, current) {
                set(app, ui, json!({ key: value }));
            }
        });
    });
}

/// A linear channel as 0–255 sRGB, as a colour picker reports it.
fn enc(v: f64) -> u8 {
    (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0) as f32) * 255.0).round() as u8
}

/// The film base / gray point row: a swatch of the picked colour (none: what is used instead),
/// the selector and a clear button.
fn picker_row(app: &mut LightcraftApp, ui: &mut egui::Ui, tool: &str, label: &str, picked: Option<[f64; 3]>, fallback: &str) {
    let t = Tokens::get(ui.ctx());
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            // (the swatch is painted: its node carries the name and the colour's numbers)
            let name = crate::i18n::tr(if tool == "negBase" { "Film Base color" } else { "Gray Point color" });
            let value = match picked {
                Some(c) => format!("RGB {} {} {}", enc(c[0]), enc(c[1]), enc(c[2])),
                None => crate::i18n::tr(fallback).to_string(),
            };
            ui.ctx().accesskit_node_builder(resp.id, |node| {
                node.set_role(egui::accesskit::Role::Image);
                node.set_label(name);
                node.set_value(value.clone());
            });
            match picked {
                Some(c) => {
                    let colour = Color32::from_rgb(enc(c[0]), enc(c[1]), enc(c[2]));
                    ui.painter().rect_filled(r, 4.0, colour);
                    ui.painter().rect_stroke(r, 4.0, egui::Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
                    // (the numbers of the colour shown, 0–255 sRGB, as a colour picker reports them)
                    resp.on_hover_text(value);
                }
                None => {
                    ui.painter().rect_stroke(r, 4.0, egui::Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
                    ui.label(egui::RichText::new(crate::i18n::tr(fallback)).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let active = app.ui.tool == tool;
                // (named by the row's label, the instruction as its hint)
                let how = if tool == "negBase" { "Pick the film base from the unexposed border" } else { "Pick something that should be gray" };
                let tip = format!("{} ({})", crate::i18n::tr(label), crate::i18n::tr(how));
                if crate::widgets::icon_button(ui, tool, Icon::Picker, vec2(28.0, 28.0), active, true, &tip).clicked() {
                    if active {
                        app.ui.tool.clear();
                    } else if let Err(e) = app.run(&format!("tool.{tool}"), json!({})) {
                        app.toast(ui.ctx(), e);
                    }
                }
                let clear = if tool == "negBase" { "clearBase" } else { "clearGray" };
                if picked.is_some() {
                    let b = text_button_quiet(ui, &format!("negative-{clear}"), "Clear", false);
                    // (the visible text stays "Clear"; the name says which row it clears)
                    let name = if tool == "negBase" { "Clear Film Base" } else { "Clear Gray Point" };
                    crate::widgets::screen_reader_name(ui.ctx(), b.response.id, crate::i18n::tr(name));
                    if b.clicked() {
                        set(app, ui, json!({ clear: true }));
                    }
                }
            });
        });
    });
}

/// Set when [`edit_link`]'s button was activated by keyboard or a screen reader: the focus follows
/// into this panel, to its checkbox.
fn focus_request() -> egui::Id {
    egui::Id::unique("lc-negative-link-focus")
}

/// The Edit panel's row for a converted photo (the conversion on and its section's eye on): that it
/// is one, and the way back to the conversion.
pub(super) fn edit_link(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    if !(d.negative.enabled && d.section_enabled("negative")) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.section)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Converted from a negative")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            let b = text_button(ui, "negative-settings", "Conversion Settings", false);
            if b.clicked() {
                match app.run("panel.negative", json!({})) {
                    // (a pointer click moves no focus: a focused control would keep keys from the app's shortcuts)
                    Ok(_) if !crate::widgets::pointer_clicked(&b) => ui.data_mut(|d| {
                        d.insert_temp(focus_request(), true);
                    }),
                    Ok(_) => {}
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        });
    });
}

/// Whether the active photo converts and shows its Film Base and Gray Point rows: the conversion is
/// on in Advanced and its section is shown (the eye is on). The selector tools need all of it, so a
/// click can't switch another photo's conversion on.
pub fn selectors_available(app: &LightcraftApp) -> bool {
    app.session
        .active()
        .and_then(|id| app.session.develop_of(id))
        .is_some_and(|d| d.negative.enabled && d.negative.advanced && d.section_enabled("negative"))
}

/// Puts away an armed Film Base or Gray Point selector (its row is gone, or the conversion is off).
pub fn put_selector_away(app: &mut LightcraftApp) {
    if matches!(app.ui.tool.as_str(), "negBase" | "negGray") {
        app.ui.tool.clear();
    }
}

/// Film formats Crop to Frame can be told (value for `crop.toFilmFrame`'s `format`, label).
pub(crate) const FORMATS: [(&str, &str); 9] = [
    ("auto", "Auto"),
    ("35mm", "35 mm"),
    ("half", "Half frame"),
    ("pano", "Panoramic"),
    ("6x4.5", "6×4.5"),
    ("6x6", "6×6"),
    ("6x7", "6×7"),
    ("6x8", "6×8"),
    ("6x9", "6×9"),
];

/// The detectors Crop to Frame can use (value for `crop.toFilmFrame`'s `method`, label).
pub(crate) const METHODS: [(&str, &str); 3] = [("auto", "Auto"), ("holder", "Film holder"), ("picture", "Picture")];

/// The labels of the two Crop to Frame choices.
pub(crate) const FORMAT_LABEL: &str = "Film format";
pub(crate) const METHOD_LABEL: &str = "Method";

/// The messages after Crop to Frame, by the method that found the frame.
pub(crate) const CROPPED_FROM_HOLDER: &str = "Cropped to the frame found from the film holder";
pub(crate) const CROPPED_FROM_PICTURE: &str = "Cropped to the frame found from the picture";

/// The saved choice `value` when `options` has it, else the first (Auto): a settings file from
/// another version may hold a name this one does not know.
fn known<'a>(value: &'a str, options: &[(&'a str, &str)]) -> &'a str {
    options.iter().map(|(v, _)| *v).find(|v| *v == value).unwrap_or("auto")
}

/// The Film format and Method choices for Crop to Frame, remembered in the settings.
fn frame_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    for (key, label, options) in [("negative-frameFormat", FORMAT_LABEL, &FORMATS[..]), ("negative-frameMethod", METHOD_LABEL, &METHODS[..])] {
        let current =
            known(if key == "negative-frameFormat" { &app.ui.settings.film_format } else { &app.ui.settings.frame_method }, options).to_string();
        let items: Vec<(&str, &str, &str)> = options.iter().map(|(v, name)| (*v, *name, *v)).collect();
        padded(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
                if let Some(value) = crate::widgets::menu_dropdown(ui, key, label, "", &items, &current) {
                    let slot = if key == "negative-frameFormat" { &mut app.ui.settings.film_format } else { &mut app.ui.settings.frame_method };
                    *slot = value.to_string();
                }
            });
        });
    }
}

/// The Crop to Frame button: `crop.toFilmFrame` with the saved Film format and Method, saying which
/// method found the frame, or why none did and which method was tried.
fn crop_to_frame_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if text_button(ui, "negative-crop-frame", "Crop to Frame", false).clicked() {
        let format = known(&app.ui.settings.film_format, &FORMATS).to_string();
        let method = known(&app.ui.settings.frame_method, &METHODS).to_string();
        // the command refuses to run over a slider drag, so the click ends it first
        app.end_drag();
        match app.run("crop.toFilmFrame", json!({"format": format, "method": method})) {
            Ok(r) => {
                let text = match r.get("method").and_then(Value::as_str) {
                    Some("holder") => CROPPED_FROM_HOLDER,
                    _ => CROPPED_FROM_PICTURE,
                };
                let mut message = crate::i18n::tr(text).to_string();
                // what the command did besides cropping: said, not shown as a plain success
                let fell_back = r.get("note").is_some();
                if fell_back {
                    message = crate::i18n::tr_format!(
                        "{cropped}. The picked film base found no frame, so the base estimated from the scan was used",
                        cropped = message
                    );
                }
                let not_measured = r.get("notMeasured").and_then(Value::as_str);
                if let Some(why) = not_measured {
                    message = crate::i18n::tr_format!(
                        "{cropped}. The crop could not be measured, so the film preset's levels are used: {why}",
                        cropped = message,
                        why = why
                    );
                }
                if fell_back || not_measured.is_some() {
                    app.toast_for(ui.ctx(), message, 6.0);
                } else {
                    app.toast(ui.ctx(), message);
                }
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
}

/// The Done button: as Return (`tool.done`), back to the Edit panel.
fn done_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if text_button(ui, "negative-done", "Done", false).clicked()
        && let Err(error) = app.run("tool.done", json!({}))
    {
        app.toast_error(ui.ctx(), error);
    }
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let d = app.session.develop_of(id).unwrap_or_default();
    let n = d.negative.clone();
    let t = Tokens::get(ui.ctx());
    // an armed selector belongs to the photo it was armed on: another photo's panel may have no row for it
    // (the renderer converts only while the section's eye is on too, so the panel shows that as on)
    let hidden = n.enabled && !d.section_enabled("negative");
    let shown = n.enabled && !hidden;
    if !shown || !n.advanced {
        put_selector_away(app);
    }
    header(ui, "Convert Negative");
    padded(ui, |ui| {
        let mut on = shown;
        let r = ui.checkbox(&mut on, crate::i18n::tr("Film negative"));
        register(ui, "check:negativeOn", r.rect);
        if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) && ui.data_mut(|d| d.remove_temp::<bool>(focus_request())).is_some()
        {
            craft::ui::runtime::focus::request(ui.ctx(), craft::ui::runtime::focus::FocusTarget::Id(r.id));
            r.scroll_to_me(None);
        }
        if r.changed() {
            if !on {
                put_selector_away(app);
            }
            set(app, ui, json!({"on": on}));
        }
        ui.add_space(gap.stack);
        if shown {
            let note = crate::i18n::tr("These are negative conversion edits. Further settings are in Edit, after conversion.");
            let r = ui.label(egui::RichText::new(note).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
            register(ui, "negativeNote", r.rect);
            ui.add_space(gap.stack);
        }
        // (a conversion whose section is hidden keeps its mode until it is shown: a mode change sends
        // `on`, and either value would change more than the mode)
        ui.add_enabled_ui(!hidden, |ui| {
            ui.horizontal(|ui| {
                for (label, advanced) in [("Simple", false), ("Advanced", true)] {
                    let key = if advanced { "negativeMode-advanced" } else { "negativeMode-simple" };
                    if text_button(ui, key, label, n.advanced == advanced).clicked() && n.advanced != advanced {
                        if !advanced {
                            put_selector_away(app);
                        }
                        // (the mode alone: a conversion that is off stays off)
                        set(app, ui, json!({"advanced": advanced, "on": n.enabled}));
                    }
                }
            });
        });
    });
    if !shown {
        padded(ui, |ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Switch on to render this scan of a film negative as a positive.")).color(t.text_dim));
            ui.add_space(gap.stack);
            ui.horizontal_wrapped(|ui| {
                crop_to_frame_button(app, ui);
                done_button(app, ui);
            });
        });
        frame_options(app, ui);
        return;
    }
    let preset = lightcraft_pipeline::negative::preset_of(&n);
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Film")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            let items: Vec<(&str, &str, &str)> = PRESETS.iter().map(|p| (p.name, p.name, p.name)).collect();
            if let Some(name) = crate::widgets::menu_dropdown(ui, "negative-preset", "Film", "", &items, preset.name) {
                set(app, ui, json!({"preset": name}));
            }
        });
    });
    if n.advanced {
        picker_row(app, ui, "negBase", "Film Base", n.base, if n.measured.is_some() { "Measured" } else { "From Preset" });
        picker_row(app, ui, "negGray", "Gray Point", n.gray, "None");
        choice(app, ui, "balance", "Measure", if n.measure_neutral { "neutral" } else { "scene" }, &BALANCES, None);
        border_slider(app, ui, id, n.measure_border);
    }
    for c in SIMPLE {
        control(app, ui, &d, c, true);
    }
    if n.advanced {
        divider(ui);
        choice(app, ui, "tone", "Tone", &n.tone, &TONES, Some(label_of(&TONES, lightcraft_pipeline::negative::preset_tone(&d).name())));
        choice(app, ui, "look", "Color", &n.look, &LOOKS, Some(label_of(&LOOKS, preset.look.name())));
        let wb = if n.wb.is_empty() { "as_is" } else { n.wb.as_str() };
        choice(app, ui, "wb", "White Balance", wb, &WBS, None);
        for c in ADVANCED {
            control(app, ui, &d, c, true);
        }
        range_slider(app, ui, &d);
        for (title, ids) in TONING {
            if let Some(title) = title {
                crate::panels::edit::sub_title(ui, title);
            }
            for c in ids {
                control(app, ui, &d, c, true);
            }
        }
    }
    divider(ui);
    frame_options(app, ui);
    padded(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            crop_to_frame_button(app, ui);
            if text_button(ui, "negative-measure", "Measure Again", false).clicked() {
                set(app, ui, json!({"measure": true}));
            }
            done_button(app, ui);
        });
        // (several frames selected: they are measured as the frames of one roll)
        if app.session.selected().len() > 1
            && text_button(ui, "negative-roll", "Measure Selection as a Roll", false)
                .on_hover_text(crate::i18n::tr(
                    "Each frame keeps its own brightness and takes the color of the roll. Photos on a process before V53 share one measurement instead.",
                ))
                .clicked()
        {
            // (a slider drag still open on one of the frames would make the command refuse)
            app.end_drag();
            if let Err(e) = app.run("develop.negativeRoll", json!({})) {
                app.toast_error(ui.ctx(), e);
            }
        }
        ui.add_space(gap.stack);
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!(
                "The film base and levels are measured inside the crop, {} % in from each edge. Crop to Frame finds the picture and measures it again. Measure Again alone re-reads the current crop.",
                format!("{}", (n.measure_border * 1e8).round() / 1e6)
            ))
            .font(Tokens::role(ui, TypeRole::Label))
            .color(t.text_dim),
        );
    });
}

/// The slider's reset value: under its range, so no edit lands on it, and a reset is a change also where the range set
/// is the automatic number.
const RESET_RANGE: f64 = 0.0;

/// The Dynamic Range slider: at the automatic range until one is set, and back to it on a reset. Any other edit sets the
/// range, also to the automatic number.
fn range_slider(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let Some(spec) = controls::find(controls::RANGE) else { return };
    let spec = ControlSpec { default: RESET_RANGE, ..*spec };
    let raw = app.session.active().is_some_and(|id| app.session.source_info(id).raw);
    let shown = lightcraft_pipeline::negative::dynamic_range(d, raw);
    let out = crate::widgets::slider_salted(ui, &spec, shown, true, None, egui::Id::unique(app.session.active()));
    crate::panels::edit::apply_slider_out(app, &spec, out, |app, v| {
        if v == RESET_RANGE {
            app.run("develop.resetControl", json!({"control": spec.id}))
        } else {
            app.run("develop.set", json!({"control": spec.id, "value": v}))
        }
    });
}

fn label_of(options: &[(&'static str, &'static str)], name: &str) -> &'static str {
    options.iter().find(|(k, _)| *k == name).map_or("", |(_, l)| *l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_pipeline::negative::film::{Look, Tone, WbPreset};

    use std::collections::BTreeSet;

    /// The film model's names are what `develop.negative` takes: each menu lists every one of them,
    /// once.
    #[test]
    fn menus_name_every_choice_of_the_film_model() {
        let keys = |m: &[(&'static str, &'static str)]| m.iter().map(|(k, _)| *k).collect::<Vec<_>>();
        let set = |v: Vec<&'static str>| v.into_iter().collect::<BTreeSet<_>>();
        for (menu, model) in [
            (keys(&TONES), Tone::ALL.iter().map(|(_, n)| *n).collect::<Vec<_>>()),
            (keys(&LOOKS), Look::ALL.iter().map(|(_, n)| *n).collect()),
            (keys(&WBS), WbPreset::ALL.iter().map(|(_, n)| *n).collect()),
        ] {
            assert_eq!(set(menu.clone()).len(), menu.len(), "no entry twice: {menu:?}");
            assert_eq!(set(menu), set(model));
        }
    }
}
