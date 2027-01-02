use craft::theme::TypeRole;
use craft::ui::choice::{Checkbox, Swatch};
use craft::ui::contract::{Bind, Props as _, Show as _};

use super::curve::set_tat;
use super::sliders::{control, sub_title};
use super::{
    BAND_COLORS, Color32, DevelopSettings, Icon, LightcraftApp, Sense, Stroke, Tokens, apply_slider_out, controls, hex, json, paint, register,
    text_button, vec2,
};
use egui::{Align2, pos2};

use crate::panels::detail::host;

// ------------------------------------------------------------------------------ colour mixer

/// The Color Mixer's tabs (Mixer | Point Color), the Mixer's Adjust choice (HSL | Color) and the
/// HSL groups (Hue | Saturation | Luminance | All), as (label, key).
pub(crate) const MIXER_TABS: [(&str, &str); 2] = [("Mixer", "mixer"), ("Point Color", "point")];
pub(crate) const MIXER_ADJUST: [(&str, &str); 2] = [("HSL", "hsl"), ("Color", "color")];
pub(crate) const MIXER_GROUPS: [(&str, &str); 4] = [("Hue", "hue"), ("Saturation", "sat"), ("Luminance", "lum"), ("All", "all")];
/// The mixer bands' names, as the HSL sliders are labelled (parallel to `MIXER_BANDS`).
const BAND_NAMES: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

/// A Color Mixer targeted adjustment (`tat:hue|sat|lum`) whose button the mixer's layout no
/// longer shows is put down: a B&W photo shows Luminance's only, Point Color none, HSL only the chosen group's (all three in
/// All), Color mode all three. Dragging on the photo would otherwise change a hidden group.
pub(crate) fn drop_hidden_mixer_tool(app: &mut LightcraftApp) {
    // a B&W photo's mixer is its B&W mix, with only the Luminance targeted adjustment
    let bw = app.session.active().and_then(|id| app.session.develop_of(id)).is_some_and(|d| crate::is_bw(&d));
    // Point Color's picker lives on its own tab, which a B&W photo doesn't have
    if app.ui.tool == "pointColor" {
        if bw || app.ui.mixer_tab != "point" {
            app.ui.tool.clear();
        }
        return;
    }
    let Some(key) = app.ui.tool.strip_prefix("tat:") else { return };
    if !matches!(key, "hue" | "sat" | "lum") {
        return;
    }
    let shown = if bw {
        key == "lum"
    } else {
        app.ui.mixer_tab != "point" && (app.ui.mixer_adjust == "color" || app.ui.mixer_group == "all" || app.ui.mixer_group == key)
    };
    if !shown {
        app.ui.tool.clear();
    }
}

/// One UI-only band choice; the engine and the current frame's scalar snapshot remain unchanged.
pub(in crate::panels) fn mixer_band_picker(ui: &mut egui::Ui, selected: usize, bw: bool, locator: &str) -> Option<usize> {
    use craft::behavior::{NavShape, Proposal};
    use craft::ui::choice::RadioGroup;
    use craft::ui::contract::ShowContainer as _;

    let bands = lightcraft_develop::MIXER_BANDS;
    let label = crate::i18n::tr(if bw { "B&W Mixer" } else { "Color Mixer" });
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let interactive = real && ui.is_enabled();
    egui::Frame::NONE
        .inner_margin(crate::widgets::panel_row(ui))
        .show(ui, |ui| {
            let width = ui.available_width().min((ui.clip_rect().right() - ui.cursor().left()).max(1.0)).max(1.0);
            let measure = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).sizing_pass().invisible());
            let sizes: Vec<_> = bands
                .iter()
                .enumerate()
                .map(|(index, band)| {
                    Swatch::new(crate::i18n::tr(band).to_owned(), point_color_srgb(hex(BAND_COLORS[index])))
                        .member(index as u8)
                        .measure_in(&measure, Proposal::Ideal)
                })
                .collect();
            let side = sizes.iter().map(|size| size.x.max(size.y)).fold(1.0_f32, f32::max);
            let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
            // a narrow panel tightens the gap first, so all the faces keep one row
            let fit = ((width - bands.len() as f32 * side) / (bands.len() - 1) as f32).floor();
            let gap = if fit >= 1.0 { gap.min(fit) } else { gap };
            let mut columns = bands.len();
            while columns > 1 && columns as f32 * side + (columns - 1) as f32 * gap > width {
                columns /= 2;
            }
            let mut activated = None;
            let mut body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
                ui.spacing_mut().item_spacing.y = gap;
                for start in (0..bands.len()).step_by(columns) {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for index in start..(start + columns).min(bands.len()) {
                            let band = bands[index];
                            let shown = Swatch::new(crate::i18n::tr(band).to_owned(), point_color_srgb(hex(BAND_COLORS[index])))
                                .member(index as u8)
                                .id_salt(("mixer-band", band))
                                .show(ui);
                            if real && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                                crate::widgets::register_response(format!("{locator}:{band}"), shown.response.interact_rect, &shown.response);
                                if interactive && shown.response.enabled() && shown.clicked {
                                    activated = Some(index);
                                }
                            }
                        }
                    });
                }
            };
            let chosen = selected as u8;
            let size = RadioGroup::new(label.to_owned(), Bind::given(chosen))
                .id_salt("mixer-band-picker")
                .nav(NavShape::Flat)
                .enabled(interactive)
                .measure_in(&measure, Proposal::Ideal, &mut body);
            let (rect, _) = ui.allocate_exact_size(vec2(width, size.y.max(side)), Sense::hover());
            if !real {
                return None;
            }
            let shown = RadioGroup::new(label.to_owned(), Bind::given(chosen))
                .id_salt("mixer-band-picker")
                .nav(NavShape::Flat)
                .enabled(interactive)
                .show_at(ui, rect, &mut body);
            if interactive { shown.output.events.committed().copied().map(usize::from).or(activated) } else { None }
        })
        .inner
}

/// The Color Mixer, laid out as in Lightroom Classic: "Mixer | Point Color" tabs; the Mixer
/// adjusts by HSL (Hue | Saturation | Luminance | All: eight colour sliders per group, each group
/// with its targeted adjustment) or by Color (one colour at a time). The same develop controls
/// (`mixer.<band>.<hue|sat|lum>`) either way; a B&W photo shows its B&W mix.
pub(super) fn mixer(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    // (the B&W mix keeps its own Luminance targeted adjustment; a picker it doesn't show is put down first)
    if crate::is_bw(d) {
        drop_hidden_mixer_tool(app);
        mixer_by_color(app, ui, d);
        return;
    }
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let pick = |ui: &mut egui::Ui, id: &str, items: &[(&str, &str)], current: &str| {
        let at = items.iter().position(|(_, k)| *k == current).unwrap_or(0);
        egui::Frame::NONE
            .inner_margin(crate::widgets::panel_row(ui))
            .show(ui, |ui| crate::widgets::segmented(ui, id, items, Some(at), items.len()))
            .inner
            .and_then(|i| items.get(i).map(|(_, k)| k.to_string()))
    };
    if let Some(k) = pick(ui, "mixerTab", &MIXER_TABS, &app.ui.mixer_tab) {
        app.ui.mixer_tab = k;
    }
    drop_hidden_mixer_tool(app);
    if app.ui.mixer_tab == "point" {
        point_color(app, ui, d);
        return;
    }
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(gap.row, 0.0)).show(ui, |ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Adjust")).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
    });
    if let Some(k) = pick(ui, "mixerAdjust", &MIXER_ADJUST, &app.ui.mixer_adjust) {
        app.ui.mixer_adjust = k;
        drop_hidden_mixer_tool(app);
    }
    if app.ui.mixer_adjust == "color" {
        mixer_by_color(app, ui, d);
        return;
    }
    // HSL: Hue | Saturation | Luminance | All
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            // the tabs are bare words, so they need more than a bar's gap to read apart
            ui.spacing_mut().item_spacing.x = gap.section;
            for (label, key) in MIXER_GROUPS {
                if group_tab(ui, &format!("mixerGroup-{key}"), crate::i18n::tr(label), app.ui.mixer_group == key).clicked() {
                    app.ui.mixer_group = key.to_string();
                    drop_hidden_mixer_tool(app);
                }
            }
        });
    });
    let groups: &[(&str, &str)] = match app.ui.mixer_group.as_str() {
        "sat" => &MIXER_GROUPS[1..2],
        "lum" => &MIXER_GROUPS[2..3],
        "all" => &MIXER_GROUPS[..3],
        _ => &MIXER_GROUPS[..1],
    };
    let all = groups.len() > 1;
    for (label, key) in groups {
        // the group's targeted adjustment (and, in All, its heading)
        // the target icon sits inside its button, so the button starts a little left for the icon to line up with the labels
        let mut margin = crate::widgets::panel_margin(if all { gap.section } else { gap.row }, 0.0);
        margin.left -= gap.inline as i8;
        egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap.inline;
                let tool = format!("tat:{key}");
                let active = app.ui.tool == tool;
                let button = crate::widgets::icon_button(
                    ui,
                    &format!("tatMixer-{key}"),
                    Icon::Target,
                    vec2(24.0, 24.0),
                    active,
                    true,
                    "Targeted adjustment: drag up/down on the photo to adjust the colours there",
                );
                // (named by its group for a screen reader: All shows three of them)
                crate::widgets::screen_reader_name(
                    ui.ctx(),
                    button.id,
                    &format!("{} ({})", crate::i18n::tr("Targeted Adjustment"), crate::i18n::tr(label)),
                );
                if button.clicked() {
                    set_tat(app, ui.ctx(), &tool, active);
                }
                if all {
                    let r = ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
                    register(ui, format!("mixerHeading:{key}"), r.rect);
                }
            });
        });
        for (band, name) in lightcraft_develop::MIXER_BANDS.iter().zip(BAND_NAMES) {
            let id = format!("mixer.{band}.{key}");
            let Some(spec) = controls::find(&id) else { continue };
            // labelled by the colour alone: the group says what it adjusts (a screen reader hears both)
            let v = controls::get(d, &id).unwrap_or(spec.default);
            // (both parts translated; the brackets read the same in every language the app has)
            let spoken = format!("{} ({})", crate::i18n::tr(name), crate::i18n::tr(label));
            let owner = app.session.active();
            let out = ui.push_id(("mixer-photo", owner), |ui| crate::widgets::slider_named(ui, spec, v, true, Some(name), Some(&spoken))).inner;
            apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
        }
    }
}

/// A word tab (Hue, Saturation…): bright and underlined when it is the one shown.
fn group_tab(ui: &mut egui::Ui, id: &str, label: &str, active: bool) -> crate::widgets::HitAreaOutput {
    let t = Tokens::get(ui.ctx());
    let font = Tokens::role(ui, TypeRole::Label);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), t.text);
    let (_, r) = ui.allocate_space(vec2(galley.size().x, 20.0));
    let resp = crate::widgets::HitArea::new(label.to_owned(), ui.scope_id().with(("mixer-group", id)))
        .widget(format!("button:{id}"))
        .selected(active)
        .show_at(ui, r);
    let colour = if active || resp.hovered() { t.text } else { t.text_dim };
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, label, font, colour);
    if active {
        ui.painter().line_segment([pos2(r.left(), r.bottom() - 1.0), pos2(r.right(), r.bottom() - 1.0)], Stroke::new(1.5, t.text));
    }
    resp.face_under_ring();
    resp
}

/// The Mixer by colour (and a B&W photo's mix): a dot per colour, then that colour's sliders.
fn mixer_by_color(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let bands = lightcraft_develop::MIXER_BANDS;
    let sel = bands.iter().position(|b| *b == app.ui.mixer_mode).unwrap_or(0);
    if let Some(index) = mixer_band_picker(ui, sel, crate::is_bw(d), "mixerBand")
        && let Some(band) = bands.get(index)
    {
        app.ui.mixer_mode = (*band).to_owned();
    }
    // targeted adjustment: pick the attribute, then drag on the photo
    // The swatch row above already leaves gap.row, so this row only adds its own below.
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.row)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            // as tall as the buttons, so the target sits level with them
            let (r, _) = ui.allocate_exact_size(vec2(20.0, 28.0), Sense::hover());
            paint(ui.painter(), egui::Rect::from_center_size(r.center(), vec2(20.0, 20.0)), Icon::Target, t.icon);
            let items: &[(&str, &str, Icon)] = if crate::is_bw(d) {
                &[("lum", "B&W Mix", Icon::Sun)]
            } else {
                &[("hue", "Hue", Icon::Hue), ("sat", "Saturation", Icon::Saturation), ("lum", "Luminance", Icon::Sun)]
            };
            for &(k, label, icon) in items {
                let tool = format!("tat:{k}");
                let active = app.ui.tool == tool;
                let name = crate::i18n::tr(label);
                let hint = crate::i18n::tr("Targeted adjustment: drag up/down on the photo to adjust the colours there");
                let tip = format!("{name}\n{hint}");
                let button = crate::widgets::icon_button_filled(ui, &format!("tatMixer-{k}"), icon, vec2(36.0, 28.0), active, true, &tip);
                crate::widgets::screen_reader_name(ui.ctx(), button.id, name);
                if button.clicked() {
                    set_tat(app, ui.ctx(), &tool, active);
                }
            }
        });
    });
    let b = bands[sel];
    if crate::is_bw(d) {
        egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.row)).show(ui, |ui| {
            ui.horizontal(|ui| {
                if crate::widgets::text_button(ui, "bwAuto", crate::i18n::tr("Auto"), false)
                    .on_hover_text(crate::i18n::tr("Set the mix from the photo's colours"))
                    .clicked()
                {
                    let _ = app.run("develop.autoBwMix", json!({}));
                }
            });
        });
        control(app, ui, d, &format!("bw.{b}"), true);
    } else {
        for k in ["hue", "sat", "lum"] {
            control(app, ui, d, &format!("mixer.{b}.{k}"), true);
        }
    }
}

// ------------------------------------------------------------------------------ point color

/// Display colour of an OkLCh sample (lightness, chroma, hue in degrees).
pub(super) fn oklch_color(l: f64, c: f64, h_deg: f64) -> Color32 {
    use lightcraft_color::perceptual::{lch_to_lab, oklab_to_2020};
    let lin = oklab_to_2020(lch_to_lab([l as f32, c as f32, (h_deg as f32).to_radians()]));
    let s = lightcraft_color::REC2020.to_space(&lightcraft_color::SRGB).apply_f32(lin);
    let e = s.map(|v| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8);
    Color32::from_rgb(e[0], e[1], e[2])
}

/// Preserve the already quantized display colour: SDK Srgba is encoded, not linear.
fn point_color_srgb(color: Color32) -> craft::theme::Srgba {
    craft::theme::Srgba::rgb(color.r() as f32 / 255.0, color.g() as f32 / 255.0, color.b() as f32 / 255.0)
}

enum PointSwatchAction {
    Select(usize),
    Delete(usize),
}

/// One radio choice per sample (arrows move the focus, Space, Enter or a click selects it).
/// Each swatch also has a context menu that acts on its own sample.
fn point_color_swatches(ui: &mut egui::Ui, prefix: &str, colors: &[Color32], selected: usize, salt: egui::Id) -> Option<PointSwatchAction> {
    use craft::behavior::NavShape;
    use craft::ui::choice::RadioGroup;
    use craft::ui::contract::ShowContainer as _;
    let live = host::live(ui);
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        ui.horizontal(|ui| {
            let mut deleted = None;
            ui.spacing_mut().item_spacing.x = gap.inline;
            for (index, color) in colors.iter().enumerate() {
                let id = format!("{prefix}:{index}");
                let label = format!("{} {}", crate::i18n::tr("Point Color"), index + 1);
                let shown = Swatch::new(label.clone(), point_color_srgb(*color)).member(index as u8).id_salt((salt, id.as_str())).show(ui);
                if host::live(ui) {
                    crate::widgets::register_response(&id, shown.response.rect, &shown.response);
                    if point_swatch_delete(ui, &shown.response, &id, &label) {
                        deleted = Some(PointSwatchAction::Delete(index));
                    }
                }
            }
            deleted
        })
        .inner
    };
    let group_enabled = ui.is_enabled();
    let group = || {
        RadioGroup::new(crate::i18n::tr("Point Color").to_owned(), Bind::given(selected.min(usize::from(u8::MAX)) as u8))
            .id_salt((salt, prefix))
            .nav(NavShape::Flat)
            .enabled(group_enabled)
    };
    // Measured in an invisible sizing child, then shown at the room it takes in a real run only: the swatches join
    // their group's arena in a real run alone, never in egui's sizing pass or an SDK measure.
    let width = ui.available_width().max(1.0);
    let child = ui
        .new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(ui.cursor().min, vec2(width, f32::INFINITY))).sizing_pass().invisible());
    let size = group().measure_in(&child, craft::behavior::Proposal::Ideal, body);
    let (rect, _) = ui.allocate_exact_size(vec2(size.x.min(width), size.y.max(24.0)), Sense::hover());
    if !live {
        return None;
    }
    let shown = group().show_at(ui, rect, body);
    if !ui.is_enabled() {
        return None;
    }
    shown.inner.flatten().or_else(|| shown.output.events.committed().copied().map(|index| PointSwatchAction::Select(usize::from(index))))
}

fn point_swatch_delete(ui: &mut egui::Ui, response: &egui::Response, id: &str, label: &str) -> bool {
    if !response.enabled() {
        return false;
    }
    let mut delete = false;
    host::context_menu(ui, response, label, |ui| {
        let item = craft::ui::menu::MenuItem::new(crate::i18n::tr("Delete")).show(ui);
        if host::live(ui) {
            crate::widgets::register_response(format!("{id}:delete"), item.response.rect, &item.response);
            delete |= item.ran;
        }
    });
    delete
}

/// Bind a local copy so speculative SDK/egui sizing never changes application UI state.
fn point_color_visualize(ui: &mut egui::Ui, value: &mut bool) {
    let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
    let mut local = *value;
    let shown = Checkbox::new(Bind::bound(&mut local)).id_salt("pointColorVisualize").label(crate::i18n::tr("Visualize range").to_owned()).show(ui);
    if measuring {
        return;
    }
    crate::widgets::register_response("pointColorVisualize", shown.response.rect, &shown.response);
    if let Some(edit) = shown.value() {
        *value = *edit;
    }
}

/// What a Point Color block edits: the photo's own samples or one mask's.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PointTarget {
    Develop,
    Mask(u32),
}

impl PointTarget {
    /// The eyedropper tool this block arms (`UiState::tool`); the photo click is routed by it.
    fn tool(self) -> &'static str {
        match self {
            Self::Develop => "pointColor",
            Self::Mask(_) => "maskPointColor",
        }
    }

    /// Prefix of the widget ids (`<prefix>Picker`, `<prefix>:<i>`, `<prefix>Delete`).
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Develop => "pointColor",
            Self::Mask(_) => "maskPointColor",
        }
    }

    fn selected(self, app: &LightcraftApp) -> usize {
        match self {
            Self::Develop => app.ui.point_color,
            Self::Mask(_) => app.ui.mask_point_color,
        }
    }

    fn select(self, app: &mut LightcraftApp, i: usize) {
        match self {
            Self::Develop => app.ui.point_color = i,
            Self::Mask(_) => app.ui.mask_point_color = i,
        }
    }

    /// Set field `k` (`hueShift`, `range`, ...) of sample `sel`.
    pub(super) fn set(self, app: &mut LightcraftApp, sel: usize, k: &str, v: f64) -> Result<serde_json::Value, String> {
        match self {
            Self::Develop => app.run("develop.set", json!({"control": format!("pointColor.{sel}.{k}"), "value": v})),
            Self::Mask(id) => app.run("mask.pointColor.set", json!({"id": id, "index": sel, k: v})),
        }
    }

    fn delete(self, app: &mut LightcraftApp, index: usize) -> bool {
        let result = match self {
            Self::Develop => app.run("pointColor.delete", json!({"index": index})),
            Self::Mask(id) => app.run("mask.pointColor.delete", json!({"id": id, "index": index})),
        };
        if result.is_err() {
            return false;
        }
        let selected = self.selected(app);
        if index < selected {
            self.select(app, selected - 1);
        }
        true
    }
}

fn sample_field(p: &lightcraft_develop::PointColor, k: &str) -> f64 {
    match k {
        "hueShift" => p.hue_shift,
        "satShift" => p.sat_shift,
        "lumShift" => p.lum_shift,
        "variance" => p.variance,
        "range" => p.range,
        "hueRange" => p.hue_range,
        "satRange" => p.sat_range,
        _ => p.lum_range,
    }
}

/// Point Color of the photo: swatches of the samples (+ the eyedropper), the selected sample's shifts and
/// range, and "Visualize range".
pub(super) fn point_color(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    point_color_block(app, ui, PointTarget::Develop, &d.point_colors);
}

/// Point Color of mask `id`, through the `mask.pointColor.*` commands. No "Visualize range": the overlay
/// (`Overlay::PointColorRange`) reads the photo's samples only.
pub(crate) fn mask_point_color(app: &mut LightcraftApp, ui: &mut egui::Ui, id: u32, samples: &[lightcraft_develop::PointColor]) {
    point_color_block(app, ui, PointTarget::Mask(id), samples);
}

fn point_color_block(app: &mut LightcraftApp, ui: &mut egui::Ui, target: PointTarget, samples: &[lightcraft_develop::PointColor]) {
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let n = samples.len();
    // The last sample may have just been deleted. Lay out a valid sample even in
    // a measuring pass, but leave selection recovery to the next real frame.
    let sel = if n == 0 { target.selected(app) } else { target.selected(app).min(n - 1) };
    if n > 0 && host::live(ui) {
        target.select(app, sel);
    }
    let salt = match target {
        PointTarget::Develop => egui::Id::unique(app.session.active()),
        PointTarget::Mask(id) => egui::Id::unique((app.session.active(), id)),
    };
    let prefix = target.prefix();
    let mut action = None;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            let active = app.ui.tool == target.tool();
            let full = n >= lightcraft_develop::MAX_POINT_COLORS;
            if crate::widgets::icon_button(
                ui,
                &format!("{prefix}Picker"),
                Icon::Picker,
                vec2(26.0, 26.0),
                active,
                !full,
                crate::i18n::tr("Sample a colour on the photo"),
            )
            .clicked()
            {
                app.ui.tool = if active { String::new() } else { target.tool().into() };
            }
            if !samples.is_empty() {
                let colors: Vec<Color32> = samples.iter().map(|p| oklch_color(p.lum, p.chroma, p.hue)).collect();
                // The menu belongs to this photo or mask and this set of sample slots.
                let swatch_salt = salt.with((app.session.library_generation(), &colors));
                action = point_color_swatches(ui, prefix, &colors, sel, swatch_salt);
            }
        });
    });
    match action {
        Some(PointSwatchAction::Select(index)) => target.select(app, index),
        Some(PointSwatchAction::Delete(index)) => {
            if target.delete(app, index) {
                app.toast(ui.ctx(), crate::i18n::tr("Point Color sample deleted."));
            }
            // The remaining controls use the sample slice from before the deletion.
            return;
        }
        None => {}
    }
    let Some(sample) = samples.get(sel) else {
        egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
            ui.label(
                egui::RichText::new(crate::i18n::tr("Pick a colour on the photo with the eyedropper."))
                    .font(Tokens::role(ui, TypeRole::Label))
                    .color(t.text_dim),
            );
        });
        return;
    };
    // a typed draft or a gesture belongs to the photo (and mask) it began on
    super::point_color_field::show(app, ui, target, sel, sample, salt);
    let field = |app: &mut LightcraftApp, ui: &mut egui::Ui, k: &str| {
        let Some(spec) = controls::find(&format!("pointColor.{sel}.{k}")) else { return };
        let out = crate::widgets::slider_salted(ui, spec, sample_field(sample, k), true, None, salt);
        let ended = out.drag_stopped || out.cancelled;
        if apply_slider_out(app, spec, out, |app, v| target.set(app, sel, k, v)) {
            // Capture even without Alt: the modifier can change while the pointer is still.
            app.ui.point_color_drag = match target {
                PointTarget::Develop => app.ui.dragging_interaction.clone().map(|drag| (sel, drag)),
                PointTarget::Mask(_) => None,
            };
        } else if ended {
            app.ui.point_color_drag = None;
        }
    };
    for k in ["hueShift", "satShift", "lumShift", "variance"] {
        field(app, ui, k);
    }
    sub_title(ui, crate::i18n::tr("Range"));
    for k in ["range", "hueRange", "satRange", "lumRange"] {
        field(app, ui, k);
    }
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal(|ui| {
            if target == PointTarget::Develop {
                point_color_visualize(ui, &mut app.ui.point_color_visualize);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, &format!("{prefix}Delete"), crate::i18n::tr("Delete"), false).clicked() {
                    target.delete(app, sel);
                }
            });
        });
    });
}

#[cfg(test)]
#[path = "point_color_controls_tests.rs"]
mod point_color_controls_tests;

#[cfg(test)]
#[path = "mixer_band_flow_tests.rs"]
mod mixer_band_flow_tests;
