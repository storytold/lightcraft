//! The Waveform: the photo's brightness (BT.709 luma of its sRGB values) against its width. A point's
//! place across is its place across the photo, its height its brightness (0 % at the bottom, 100 %
//! at the top), and how bright it is drawn is how many pixels of that column have that brightness.
//! Lines mark 0, 25, 50, 75 and 100 %; short bars above the plot mark columns holding pure white
//! pixels and below it those holding pure black ones, which the line under the plot also says in
//! words; a line and a dot mark the pixel under the pointer when it is over the photo.
//!
//! Its settings menu (the header's button, or `view.waveform`) turns the points' own colours, the
//! graticule and the clipping marks off and on, and sets how brightly the points are drawn (gain).
//!
//! The layout follows the usual video-scope conventions; the drawing, glyphs and colours are our own.

use std::sync::Arc;

use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::{Align2, Color32, Rect, Sense, Shape, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_raster::scope::{Waveform, luma};
use serde_json::json;

use super::State;
use super::vectorscope::{is_dark, trace_color};
use crate::LightcraftApp;
use crate::icons::Icon;
use crate::state::WaveformSettings;
use crate::theme::Tokens;
use crate::widgets::button::Button;

/// The strip above the plot, with its name.
const HEADER: f32 = 22.0;
/// Room above and below the plot for the clipping marks, and the line of text under it.
const MARK: f32 = 6.0;
const NOTE: f32 = 16.0;
/// The left gutter, for the 0 / 50 / 100 labels, and the room at the right.
const GUTTER: f32 = 28.0;
const RIGHT: f32 = 12.0;
/// The plot's height as a share of its width, and its bounds in points.
const ASPECT: f32 = 0.6;
const MIN_HEIGHT: f32 = 90.0;
const MAX_HEIGHT: f32 = 150.0;
/// The graticule's levels, 0..1 from the bottom; the ones labelled are the major ones.
const LEVELS: [f32; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let plot_w = (w - GUTTER - RIGHT).max(40.0);
    let plot_h = (plot_w * ASPECT).clamp(MIN_HEIGHT, MAX_HEIGHT);
    let (r, _) = ui.allocate_exact_size(vec2(w, HEADER + MARK + plot_h + MARK + NOTE), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(r, 0.0, t.button);
    // a hairline between it and the histogram above
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, t.divider));
    let set = app.ui.waveform;
    header(app, ui, r, &t, set);
    let plot = Rect::from_min_size(pos2(r.left() + GUTTER, r.top() + HEADER + MARK), vec2(plot_w, plot_h));
    p.rect_filled(plot, 0.0, t.inset);
    let state = super::state(app, id);
    let mut note = None;
    if let State::Measured(measured) = &state
        && let Some(scope) = measured.waveform()
        && scope.columns > 0
    {
        let tex = density_texture(ui.ctx(), measured.key, scope, &t, set);
        p.image(tex.id(), plot, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        if set.clipping {
            paint_clipping(&p, plot, scope, &t);
            note = clipped_note(scope);
        }
    }
    if set.graticule {
        paint_graticule(&p, plot, &t);
    }
    // the pixel under the pointer, while it is over the photo
    if let (Some(rgb), Some([fx, _])) = (super::hovered_color(app, ui.ctx(), id), super::hovered_point(app, ui.ctx())) {
        paint_marker(&p, plot, fx, rgb, &t);
    }
    if let Some(note) = note {
        p.text(pos2(plot.left(), plot.bottom() + MARK + NOTE / 2.0), Align2::LEFT_CENTER, note, t.font(11.0), t.text_dim);
    }
    // with nothing to plot yet, why, in its place
    if let Some(status) = status(&state) {
        p.text(plot.center(), Align2::CENTER_CENTER, status, t.font(12.5), t.text_label);
    }
    if crate::panels::detail::host::live(ui) {
        targets(ui, id, plot);
    }
}

/// The name over the plot, its gain when it isn't 1 (said in words, not only by the plot), and the
/// settings menu at the other end.
fn header(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, t: &Tokens, set: WaveformSettings) {
    let p = ui.painter().clone();
    let y = r.top() + HEADER / 2.0 + 2.0;
    let name = p.text(pos2(r.left() + 12.0, y), Align2::LEFT_CENTER, crate::i18n::tr("Waveform"), t.font(12.5), t.text_label);
    if set.gain_factor() != 1.0 {
        let label = WaveformSettings::GAINS.iter().zip(GAIN_LABELS).find(|(g, _)| **g == set.gain_factor()).map_or("", |(_, l)| l);
        p.text(pos2(name.right() + 6.0, y), Align2::LEFT_CENTER, crate::i18n::tr(label), t.font(12.5), t.text_dim);
    }
    let at = Rect::from_center_size(pos2(r.right() - 18.0, y), vec2(24.0, 20.0));
    let face =
        Button::icon_only(Icon::More, "Waveform settings").ghost().widget("button:waveformSettings").id_salt("waveform-settings").show_at(ui, at);
    let mut picked = None;
    Menu::new(crate::i18n::tr("Waveform settings").to_owned())
        .id_salt("waveform-settings-menu")
        .opened_by(&face.response, Trigger::Click)
        .show(ui, |ui, _| settings_menu(ui, set, &mut picked));
    if crate::panels::detail::host::live(ui)
        && let Some(params) = picked
    {
        let _ = app.run("view.waveform", params);
    }
}

/// The gain rows' names, for a quarter, half, 1, 2 and 4 times.
const GAIN_LABELS: [&str; 5] = ["¼×", "½×", "1×", "2×", "4×"];

/// The settings menu's rows; the one chosen leaves its `view.waveform` params in `picked`. The menu stays
/// open, so the plot changes behind it as each is chosen.
fn settings_menu(ui: &mut egui::Ui, set: WaveformSettings, picked: &mut Option<serde_json::Value>) {
    let mut row = |ui: &mut egui::Ui, label: &str, checked: bool, params: serde_json::Value| {
        let shown =
            MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt(("waveform-setting", label)).entry_checked(checked).keep_open(true).show(ui);
        if shown.ran {
            *picked = Some(params);
        }
    };
    MenuItem::heading(crate::i18n::tr("Points").to_owned()).show(ui);
    row(ui, "Color", set.color, json!({"color": !set.color}));
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Guides").to_owned()).show(ui);
    row(ui, "Graticule", set.graticule, json!({"graticule": !set.graticule}));
    row(ui, "Clipping", set.clipping, json!({"clipping": !set.clipping}));
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Gain").to_owned()).show(ui);
    for (g, label) in WaveformSettings::GAINS.into_iter().zip(GAIN_LABELS) {
        row(ui, label, set.gain_factor() == g, json!({"gain": g}));
    }
}

/// What the framework senses over the plot: the plot itself, a Tab stop named for its visible label, with what
/// it shows as its description.
fn targets(ui: &mut egui::Ui, id: PhotoId, plot: Rect) {
    use crate::panels::detail::host::{Target, target};
    let what = crate::i18n::tr("Brightness of the photo against position across it, from dark at the bottom to bright at the top");
    let shown = target(ui, ("waveform", id), plot, Target::new(crate::i18n::tr("Waveform")).tooltip(what));
    crate::widgets::register_response("waveform", plot, &shown.response);
}

/// Why the plot is empty, while it is: its measurement is on its way, or can't be had.
fn status(state: &State<'_>) -> Option<String> {
    match state {
        State::Measured(_) => None,
        State::Measuring => Some(crate::i18n::tr("Measuring…").to_string()),
        State::Unavailable => Some(crate::i18n::tr("No waveform for this photo").to_string()),
    }
}

/// The line under the plot that says, in words, what the clipping marks show; `None` when nothing is clipped.
fn clipped_note(scope: &Waveform) -> Option<String> {
    if scope.total == 0 || (scope.clipped_white == 0 && scope.clipped_black == 0) {
        return None;
    }
    // (a few clipped pixels are not "0.0 %": the marks show them)
    let percent = |n: u32| {
        let share = f64::from(n) * 100.0 / f64::from(scope.total);
        if n > 0 && share < 0.05 { "<0.1".to_string() } else { format!("{share:.1}") }
    };
    Some(crate::i18n::tr_format!(
        "Clipped: {white} % white, {black} % black",
        white = percent(scope.clipped_white),
        black = percent(scope.clipped_black)
    ))
}

/// Where level `f` (0..1 from the bottom) is drawn on `plot`.
fn level_y(plot: Rect, f: f32) -> f32 {
    plot.bottom() - f.clamp(0.0, 1.0) * plot.height()
}

/// Lines at each level, the 0, 50 and 100 % ones solid and labelled, the others dashed and fainter.
fn paint_graticule(p: &egui::Painter, plot: Rect, t: &Tokens) {
    for (f, label) in LEVELS.into_iter().zip(["0", "", "50", "", "100"]) {
        let y = level_y(plot, f);
        let line = [pos2(plot.left(), y), pos2(plot.right(), y)];
        if label.is_empty() {
            p.extend(Shape::dashed_line(&line, Stroke::new(0.8, t.text_dim.gamma_multiply(0.5)), 4.0, 3.5));
        } else {
            p.line_segment(line, Stroke::new(1.0, t.text_dim.gamma_multiply(0.7)));
            p.text(pos2(plot.left() - 5.0, y), Align2::RIGHT_CENTER, label, t.font(10.5), t.text_dim);
        }
    }
}

/// Bars above the columns that hold pure white pixels and below those that hold pure black ones.
fn paint_clipping(p: &egui::Painter, plot: Rect, scope: &Waveform, t: &Tokens) {
    let column = plot.width() / scope.columns as f32;
    for col in 0..scope.columns {
        let x = plot.left() + col as f32 * column;
        let width = column.max(1.0);
        if scope.clips_white(col) {
            p.rect_filled(Rect::from_min_size(pos2(x, plot.top() - 4.0), vec2(width, 3.0)), 0.0, t.caution);
        }
        if scope.clips_black(col) {
            p.rect_filled(Rect::from_min_size(pos2(x, plot.bottom() + 1.0), vec2(width, 3.0)), 0.0, t.caution);
        }
    }
}

/// The pixel under the pointer: a line down its column and a dot at its brightness, filled with its colour,
/// in two strokes so it stands out over dark and light plots alike. `fx` is its place across the photo (0..1).
fn paint_marker(p: &egui::Painter, plot: Rect, fx: f32, rgb: [u8; 3], t: &Tokens) {
    let x = plot.left() + fx.clamp(0.0, 1.0) * plot.width();
    p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, t.text.gamma_multiply(0.6)));
    let at = pos2(x, level_y(plot, luma(rgb)));
    p.circle_filled(at, 4.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
    p.circle_stroke(at, 5.0, Stroke::new(2.5, t.canvas));
    p.circle_stroke(at, 5.0, Stroke::new(1.25, t.text));
}

/// The plot's points as a texture, made again only for a new frame, another theme or other settings.
/// Each cell shows the colour of the pixels in it (or, with Color off, the theme's text colour), more
/// opaque the larger its share of its column (the gain lifts the sparse cells or dims them).
fn density_texture(ctx: &egui::Context, key: u64, scope: &Arc<Waveform>, t: &Tokens, set: WaveformSettings) -> egui::TextureHandle {
    let id = egui::Id::unique("waveform-texture");
    let made_for = (key, t.text, t.inset, set.color, set.gain_factor().to_bits());
    type MadeFor = (u64, Color32, Color32, bool, u32);
    if let Some((k, tex)) = ctx.data(|d| d.get_temp::<(MadeFor, egui::TextureHandle)>(id))
        && k == made_for
    {
        return tex;
    }
    let look = Look { neutral: t.text, dark: is_dark(t.inset), color: set.color, gain: set.gain_factor() };
    let tex = ctx.load_texture("waveform", density_image(scope, look), egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, (made_for, tex.clone())));
    tex
}

/// How the points are drawn: the theme's text colour (for greys, and every point with `color` off),
/// whether the plot is dark, and the gain.
#[derive(Clone, Copy)]
struct Look {
    neutral: Color32,
    dark: bool,
    color: bool,
    gain: f32,
}

/// How opaque a cell is for `density` (0..1): the gain lifts the sparse cells (above 1) or dims them (below).
fn opacity(density: f32, gain: f32) -> f32 {
    (density.clamp(0.0, 1.0).powf(0.5 / gain.max(0.01)) * 0.95).clamp(0.0, 1.0)
}

fn density_image(scope: &Waveform, look: Look) -> egui::ColorImage {
    let Look { neutral, dark, color, gain } = look;
    let pixels = (0..scope.columns * scope.levels)
        .map(|i| {
            let Some(rgb) = scope.mean_color(i) else { return Color32::TRANSPARENT };
            let [r, g, b] = trace_color(rgb, neutral, dark, color);
            Color32::from_rgba_unmultiplied(r, g, b, (opacity(scope.density(i), gain) * 255.0) as u8)
        })
        .collect();
    egui::ColorImage { size: [scope.columns, scope.levels], source_size: vec2(scope.columns as f32, scope.levels as f32), pixels }
}

#[cfg(test)]
mod tests {
    use lightcraft_raster::Rgba8;

    use super::*;

    fn look(gain: f32) -> Look {
        Look { neutral: Color32::WHITE, dark: true, color: true, gain }
    }

    /// A higher gain draws a sparse cell at least as strongly; the busiest cell is drawn at about full strength at
    /// every gain, and an empty cell not at all.
    #[test]
    fn gain_lifts_the_sparse_cells() {
        for g in WaveformSettings::GAINS {
            assert!(opacity(1.0, g) > 0.9, "{g}");
            assert_eq!(opacity(0.0, g), 0.0, "{g}");
        }
        let sparse: Vec<f32> = WaveformSettings::GAINS.iter().map(|&g| opacity(0.1, g)).collect();
        assert!(sparse.windows(2).all(|w| w[0] < w[1]), "{sparse:?}");
    }

    /// The points take their pixels' own colour (a colourful one stays that hue), or the neutral tone with
    /// Color off, and a point sits in the row of its brightness: lower rows for darker pixels.
    #[test]
    fn points_take_their_color_and_sit_at_their_brightness() {
        let img = Rgba8::from_fn(2, 4, |x, _| if x == 0 { [200, 30, 30, 255] } else { [20, 20, 20, 255] });
        let scope = Waveform::of_srgb8(&img);
        let image = density_image(&scope, look(1.0));
        let row_of = |col: usize| (0..scope.levels).find(|&r| scope.counts[r * scope.columns + col] > 0).unwrap_or(0);
        assert!(row_of(1) > row_of(0), "the darker column is lower");
        let red = image.pixels[row_of(0) * scope.columns];
        assert!(red.r() > red.g() + 40 && red.r() > red.b() + 40, "{red:?}");
        let mono = density_image(&scope, Look { color: false, ..look(1.0) }).pixels[row_of(0) * scope.columns];
        assert!(mono.r() == mono.g() && mono.g() == mono.b(), "{mono:?}");
        let empty = Waveform::of_srgb8(&Rgba8::from_fn(0, 0, |_, _| [0; 4]));
        assert!(density_image(&empty, look(1.0)).pixels.is_empty());
    }

    /// The clipped note appears only when something is clipped, and says both shares.
    #[test]
    fn the_note_says_what_is_clipped() {
        let clean = Waveform::of_srgb8(&Rgba8::from_fn(4, 1, |_, _| [100, 100, 100, 255]));
        assert_eq!(clipped_note(&clean), None);
        let blown = Waveform::of_srgb8(&Rgba8::from_fn(4, 1, |x, _| if x < 1 { [255, 255, 255, 255] } else { [100, 100, 100, 255] }));
        let note = clipped_note(&blown).unwrap_or_default();
        assert!(note.contains("25.0") && note.contains("0.0"), "{note}");
        // one clipped pixel in thousands still reads as some, not as none
        let speck = Waveform::of_srgb8(&Rgba8::from_fn(100, 30, |x, y| if (x, y) == (0, 0) { [255, 255, 255, 255] } else { [100, 100, 100, 255] }));
        let note = clipped_note(&speck).unwrap_or_default();
        assert!(note.contains("<0.1"), "{note}");
    }
}
