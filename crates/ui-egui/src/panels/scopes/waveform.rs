//! The Waveform and the RGB Parade: the photo's values against its width. A point's place across is its place
//! across the photo, its height the value (0 % at the bottom, 100 % at the top), and how bright it is drawn is how
//! many pixels of that column have that value. Which values the Waveform plots is its Channels setting: the
//! brightness (luma of the values in the colour space the scopes measure in: BT.709 for sRGB, in the pixels' own colours), the red, green and blue values
//! drawn together on one plot (added, so equal channels come out white and a colour cast shows as coloured
//! fringes), or one channel alone in its colour. The RGB Parade (a scope of its own, Window ▸ RGB Parade) draws
//! the three channels side by side: red on the left third, green in the middle, blue on the right, each across
//! the whole photo's width. Each is measured, like any scope, while it is in front; the measurement holds every
//! grid, so switching between the Waveform's channels measures nothing again.
//! Lines mark 0, 25, 50, 75 and 100 %; short bars above the plot mark columns holding pure white
//! pixels (in a channel mode, that channel at 100 %) and below it those holding pure black ones (at 0 %),
//! which the line under the plot also says in words; a line and a dot (one per channel in RGB) mark the
//! pixel under the pointer when it is over the photo.
//!
//! Its settings menu (the header's button, or `view.waveform`) sets the channels, turns the points' own
//! colours (brightness only), the graticule and the clipping marks off and on, and sets how brightly the
//! points are drawn (gain), and chooses the colour space (shared with the vectorscope and the pixel readout;
//! the header names it when it isn't sRGB).
//!
//! The layout follows the usual video-scope conventions; the drawing, glyphs and colours are our own.

use std::sync::Arc;

use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::{Align2, Color32, Rect, Sense, Shape, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_raster::scope::{ColumnGrid, ScopeSpace, Waveform, luma_in};
use serde_json::json;

use super::State;
use super::vectorscope::{is_dark, trace_color};
use crate::LightcraftApp;
use crate::icons::Icon;
use crate::state::{ParadeSettings, WaveformChannels, WaveformSettings};
use crate::theme::Tokens;
use crate::widgets::button::Button;

/// The strip above the plot, with its name.
const HEADER: f32 = 22.0;
/// Room above and below the plot for the clipping marks, and the least room for the text under it (which wraps, and grows the card).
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

/// The Waveform's channels on offer, in the menu's order.
const MODES: [WaveformChannels; 5] =
    [WaveformChannels::Luma, WaveformChannels::Rgb, WaveformChannels::Red, WaveformChannels::Green, WaveformChannels::Blue];

/// What a plot draws: the Waveform's channels, or the parade (the RGB Parade scope).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plotted {
    Luma,
    Rgb,
    /// The red, green and blue values side by side, each on a third of the plot's width.
    Parade,
    Red,
    Green,
    Blue,
}

impl From<WaveformChannels> for Plotted {
    fn from(channels: WaveformChannels) -> Self {
        match channels {
            WaveformChannels::Luma => Plotted::Luma,
            WaveformChannels::Rgb => Plotted::Rgb,
            WaveformChannels::Red => Plotted::Red,
            WaveformChannels::Green => Plotted::Green,
            WaveformChannels::Blue => Plotted::Blue,
        }
    }
}

/// The scope this module draws, as it is set: the Waveform or the RGB Parade.
#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Waveform(WaveformSettings),
    Parade(ParadeSettings),
}

impl Panel {
    fn plotted(self) -> Plotted {
        match self {
            Panel::Waveform(set) => set.channels.into(),
            Panel::Parade(_) => Plotted::Parade,
        }
    }

    /// Its name (English; translated where shown).
    fn name(self) -> &'static str {
        match self {
            Panel::Waveform(_) => "Waveform",
            Panel::Parade(_) => "RGB Parade",
        }
    }

    /// The word its command and its automation ids are made of (`view.{key}`, `button:{key}Settings`, `{key}Space:<id>`).
    fn key(self) -> &'static str {
        match self {
            Panel::Waveform(_) => "waveform",
            Panel::Parade(_) => "parade",
        }
    }

    /// The points in their pixels' own colours (luma only: the channels are drawn in theirs).
    fn color(self) -> bool {
        match self {
            Panel::Waveform(set) => set.color,
            Panel::Parade(_) => true,
        }
    }

    fn graticule(self) -> bool {
        match self {
            Panel::Waveform(set) => set.graticule,
            Panel::Parade(set) => set.graticule,
        }
    }

    fn clipping(self) -> bool {
        match self {
            Panel::Waveform(set) => set.clipping,
            Panel::Parade(set) => set.clipping,
        }
    }

    fn gain_factor(self) -> f32 {
        match self {
            Panel::Waveform(set) => set.gain_factor(),
            Panel::Parade(set) => set.gain_factor(),
        }
    }
}

/// The parade's channels, left to right.
const PARADE: [Plotted; 3] = [Plotted::Red, Plotted::Green, Plotted::Blue];

/// A mode's name (English; translated where shown).
fn mode_label(mode: WaveformChannels) -> &'static str {
    match mode {
        WaveformChannels::Luma => "Luma",
        WaveformChannels::Rgb => "RGB",
        WaveformChannels::Red => "Red",
        WaveformChannels::Green => "Green",
        WaveformChannels::Blue => "Blue",
    }
}

/// The three channels' colours, red, green, blue.
fn channel_tones(t: &Tokens) -> [Color32; 3] {
    [t.scope_red, t.scope_green, t.scope_blue]
}

/// The grid a mode plots when it plots one: the luma grid for luma (and for RGB and the parade, which plot three).
fn grid_of(scope: &Waveform, mode: Plotted) -> &ColumnGrid {
    match mode {
        Plotted::Red => &scope.red,
        Plotted::Green => &scope.green,
        Plotted::Blue => &scope.blue,
        Plotted::Luma | Plotted::Rgb | Plotted::Parade => &scope.luma,
    }
}

/// The part of `plot` that the parade's channel `k` (0 red, 1 green, 2 blue) is drawn in: a third of its width.
fn parade_part(plot: Rect, k: usize) -> Rect {
    let third = plot.width() / 3.0;
    Rect::from_min_size(pos2(plot.left() + k as f32 * third, plot.top()), vec2(third, plot.height()))
}

/// The lines between the parade's thirds.
fn paint_parade_dividers(p: &egui::Painter, plot: Rect, t: &Tokens) {
    for k in 1..3 {
        let x = parade_part(plot, k).left();
        p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, t.scope_grid));
    }
}

/// Lines and text drawn over the (dark) plot: lighter than its graticule.
fn plot_ink(t: &Tokens) -> Color32 {
    t.scope_grid.lerp_to_gamma(Color32::WHITE, 0.5)
}

/// Draw the Waveform for photo `id`.
pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let set = Panel::Waveform(app.ui.waveform);
    show_panel(app, ui, id, set);
}

/// Draw the RGB Parade for photo `id`.
pub(super) fn show_parade(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let set = Panel::Parade(app.ui.parade);
    show_panel(app, ui, id, set);
}

fn show_panel(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, set: Panel) {
    let t = Tokens::get(ui.ctx());
    let plot_w = (ui.available_width() - GUTTER - RIGHT).max(40.0);
    let plot_h = (plot_w * ASPECT).clamp(MIN_HEIGHT, MAX_HEIGHT);
    let width = GUTTER + plot_w + RIGHT;
    // the header's labels, and the colour space's name on a line of its own when it doesn't fit beside them
    let labels = header_labels(set);
    let wraps = super::space_wraps(ui, &t, width, &labels, app.ui.scope_space);
    let header_h = HEADER + if wraps { super::SPACE_LINE } else { 0.0 };
    // the clipping note, wrapped to the card's width: the card grows to hold however many lines it takes
    let note = match &super::state(app, id) {
        State::Measured(measured) if set.clipping() => {
            measured.waveform().filter(|scope| scope.luma.columns > 0).and_then(|scope| clipped_note(scope, set.plotted()))
        }
        _ => None,
    };
    let note_galley = note.as_ref().map(|text| ui.painter().layout(text.clone(), t.font(11.0), t.text_dim, plot_w + RIGHT));
    let note_h = note_galley.as_ref().map_or(NOTE, |g| NOTE.max(g.size().y + 4.0));
    let (r, _) = ui.allocate_exact_size(vec2(width, header_h + MARK + plot_h + MARK + note_h), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(r, 0.0, t.field);
    // a hairline between it and the histogram above
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, t.divider));
    header(app, ui, r, &t, set, &labels, wraps);
    // (read after the header: its menu may have chosen another space in this pass)
    let space = app.ui.scope_space.scope_space();
    let plot = Rect::from_min_size(pos2(r.left() + GUTTER, r.top() + header_h + MARK), vec2(plot_w, plot_h));
    p.rect_filled(plot, 0.0, t.scope_plot);
    let state = super::state(app, id);
    let mut clear = false;
    if let State::Measured(measured) = &state
        && let Some(scope) = measured.waveform()
        && scope.luma.columns > 0
    {
        let ppp = ui.ctx().pixels_per_point();
        let size = [
            ((plot.width() * ppp).ceil() as usize).clamp(1, scope.luma.columns),
            ((plot.height() * ppp).ceil() as usize).clamp(1, scope.luma.levels),
        ];
        let tex = density_texture(ui.ctx(), measured.key, scope, size, &t, set, &measured.space.scope_space());
        p.image(tex.id(), plot, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        if set.plotted() == Plotted::Parade {
            paint_parade_dividers(&p, plot, &t);
        }
        if set.clipping() {
            paint_clipping(&p, plot, scope, set.plotted(), &t);
            if note.is_none() {
                clear = true;
            }
        }
    }
    if set.graticule() {
        paint_graticule(&p, plot, &t);
    }
    // the pixel under the pointer, while it is over the photo
    // (of a frame in the space being shown: a frame of another one is never put on this plot)
    let hovered = super::hovered_color(app, ui.ctx(), id).filter(|(_, of)| *of == app.ui.scope_space);
    if let (Some((rgb, _)), Some([fx, _])) = (hovered, super::hovered_point(app, ui.ctx())) {
        paint_marker(&p, plot, fx, rgb, set.plotted(), &t, &space);
    }
    if let Some(g) = note_galley {
        p.galley(pos2(plot.left(), plot.bottom() + MARK + (note_h - g.size().y) / 2.0), g, t.text_dim);
    }
    // with nothing to plot yet, why, in its place
    let status = status(&state, set);
    if let Some(status) = &status {
        p.text(plot.center(), Align2::CENTER_CENTER, status.as_str(), t.font(12.5), plot_ink(&t));
    }
    if crate::panels::detail::host::live(ui) {
        // what the plot says in words, for screen readers: the status, else the clipped note, else that nothing is clipped
        let says = status.or(note).or_else(|| clear.then(|| crate::i18n::tr("No clipping").to_string()));
        targets(ui, id, plot, says.as_deref(), set);
    }
}

/// The header's labels before the colour space: its name, the Waveform's channels when they aren't the brightness
/// and the gain when it isn't 1.
fn header_labels(set: Panel) -> Vec<String> {
    let mut labels = vec![crate::i18n::tr(set.name()).to_owned()];
    if let Panel::Waveform(w) = set
        && w.channels != WaveformChannels::Luma
    {
        labels.push(crate::i18n::tr(mode_label(w.channels)).to_owned());
    }
    if set.gain_factor() != 1.0 {
        let label = WaveformSettings::GAINS.iter().zip(GAIN_LABELS).find(|(g, _)| **g == set.gain_factor()).map_or("", |(_, l)| l);
        labels.push(crate::i18n::tr(label).to_owned());
    }
    labels
}

/// The name over the plot, the channels when they aren't the brightness, the gain when it isn't 1 and the colour space
/// when it isn't sRGB (said in words, not only by the plot), and the settings menu at the other end.
fn header(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, t: &Tokens, set: Panel, labels: &[String], wraps: bool) {
    let p = ui.painter().clone();
    let y = r.top() + HEADER / 2.0 + 2.0;
    super::paint_header_labels(&p, pos2(r.left() + 12.0, y), t, labels, app.ui.scope_space, wraps);
    let at = Rect::from_center_size(pos2(r.right() - 18.0, y), vec2(24.0, 20.0));
    let (title, command) = match set {
        Panel::Waveform(_) => ("Waveform settings", "view.waveform"),
        Panel::Parade(_) => ("RGB Parade settings", "view.parade"),
    };
    let key = set.key();
    let face = Button::icon_only(Icon::More, title).ghost().widget(format!("button:{key}Settings")).id_salt((key, "settings")).show_at(ui, at);
    let mut picked = None;
    Menu::new(crate::i18n::tr(title).to_owned())
        .id_salt((key, "settings-menu"))
        .opened_by(&face.response, Trigger::Click)
        .show(ui, |ui, _| settings_menu(ui, set, app.ui.scope_space, &mut picked));
    if crate::panels::detail::host::live(ui)
        && let Some(params) = picked
    {
        let _ = app.run(command, params);
    }
}

/// The gain rows' names, for a quarter, half, 1, 2 and 4 times.
const GAIN_LABELS: [&str; 5] = ["¼×", "½×", "1×", "2×", "4×"];

/// The settings menu's rows; the one chosen leaves its `view.waveform` (or `view.parade`) params in `picked`. The
/// menu stays open, so the plot changes behind it as each is chosen. The parade has no Channels and no Points.
fn settings_menu(ui: &mut egui::Ui, set: Panel, space: lightcraft_engine::pipeline::OutputSpace, picked: &mut Option<serde_json::Value>) {
    let key = set.key();
    let mut row = |ui: &mut egui::Ui, label: &str, checked: bool, params: serde_json::Value| {
        let shown = MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt((key, "setting", label)).entry_checked(checked).keep_open(true).show(ui);
        if shown.ran {
            *picked = Some(params);
        }
    };
    if let Panel::Waveform(w) = set {
        MenuItem::heading(crate::i18n::tr("Channels").to_owned()).show(ui);
        for mode in MODES {
            row(ui, mode_label(mode), w.channels == mode, json!({"channels": mode}));
        }
        Divider::horizontal().show(ui);
        if w.channels == WaveformChannels::Luma {
            MenuItem::heading(crate::i18n::tr("Points").to_owned()).show(ui);
            row(ui, "Color", w.color, json!({"color": !w.color}));
            Divider::horizontal().show(ui);
        }
    }
    MenuItem::heading(crate::i18n::tr("Guides").to_owned()).show(ui);
    row(ui, "Graticule", set.graticule(), json!({"graticule": !set.graticule()}));
    row(ui, "Clipping", set.clipping(), json!({"clipping": !set.clipping()}));
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Gain").to_owned()).show(ui);
    for (g, label) in WaveformSettings::GAINS.into_iter().zip(GAIN_LABELS) {
        row(ui, label, set.gain_factor() == g, json!({"gain": g}));
    }
    Divider::horizontal().show(ui);
    let (widget, setting) = match set {
        Panel::Waveform(_) => ("waveformSpace", "waveform-space"),
        Panel::Parade(_) => ("paradeSpace", "parade-space"),
    };
    super::space_rows(ui, widget, setting, space, picked);
}

/// What the plot shows, in words, for its description (English; translated where shown).
fn describe(mode: Plotted) -> &'static str {
    match mode {
        Plotted::Luma => "Brightness of the photo against position across it, from dark at the bottom to bright at the top",
        Plotted::Rgb => "Red, green and blue values of the photo against position across it, from 0 at the bottom to 100 % at the top",
        Plotted::Parade => {
            "Red, green and blue values of the photo side by side, each against position across it, from 0 at the bottom to 100 % at the top"
        }
        Plotted::Red => "Red values of the photo against position across it, from 0 at the bottom to 100 % at the top",
        Plotted::Green => "Green values of the photo against position across it, from 0 at the bottom to 100 % at the top",
        Plotted::Blue => "Blue values of the photo against position across it, from 0 at the bottom to 100 % at the top",
    }
}

/// What the framework senses over the plot: the plot itself, a Tab stop named for its visible label, with what
/// it shows as its description and what it says in words (`says`) as its value, in a polite live region.
fn targets(ui: &mut egui::Ui, id: PhotoId, plot: Rect, says: Option<&str>, set: Panel) {
    use crate::panels::detail::host::{Target, target};
    let what = crate::i18n::tr(describe(set.plotted()));
    let shown = target(ui, (set.key(), id), plot, Target::new(crate::i18n::tr(set.name())).tooltip(what));
    ui.ctx().accesskit_node_builder(shown.response.id, |node| {
        if let Some(says) = says {
            node.set_value(says);
        }
        node.set_live(egui::accesskit::Live::Polite);
    });
    crate::widgets::register_response(set.key(), plot, &shown.response);
}

/// Why the plot is empty, while it is: its measurement is on its way, or can't be had.
fn status(state: &State<'_>, set: Panel) -> Option<String> {
    let unavailable = match set {
        Panel::Waveform(_) => "No waveform for this photo",
        Panel::Parade(_) => "No RGB Parade for this photo",
    };
    match state {
        State::Measured(_) => None,
        State::Measuring => Some(crate::i18n::tr("Measuring…").to_string()),
        State::Unavailable => Some(crate::i18n::tr(unavailable).to_string()),
    }
}

/// `n` of `total` pixels as a percentage (a few clipped pixels are not "0.0 %": the marks show them).
fn percent(n: u32, total: u32) -> String {
    let share = f64::from(n) * 100.0 / f64::from(total);
    if n > 0 && share < 0.05 { "<0.1".to_string() } else { format!("{share:.1}") }
}

/// The line under the plot that says, in words, what the clipping marks show; `None` when nothing is clipped.
fn clipped_note(scope: &Waveform, mode: Plotted) -> Option<String> {
    match mode {
        Plotted::Luma => {
            let g = &scope.luma;
            if g.total == 0 || (g.clipped_high == 0 && g.clipped_low == 0) {
                return None;
            }
            Some(crate::i18n::tr_format!(
                "Clipped: {white} % white, {black} % black",
                white = percent(g.clipped_high, g.total),
                black = percent(g.clipped_low, g.total)
            ))
        }
        Plotted::Rgb | Plotted::Parade => {
            let mut parts = Vec::new();
            for (name, g) in [(crate::i18n::tr("Red"), &scope.red), (crate::i18n::tr("Green"), &scope.green), (crate::i18n::tr("Blue"), &scope.blue)]
            {
                if g.total == 0 {
                    continue;
                }
                if g.clipped_high > 0 {
                    parts.push(crate::i18n::tr_format!("{channel} {percent} % high", channel = name, percent = percent(g.clipped_high, g.total)));
                }
                if g.clipped_low > 0 {
                    parts.push(crate::i18n::tr_format!("{channel} {percent} % low", channel = name, percent = percent(g.clipped_low, g.total)));
                }
            }
            (!parts.is_empty()).then(|| format!("{} {}", crate::i18n::tr("Clipped:"), parts.join(", ")))
        }
        Plotted::Red | Plotted::Green | Plotted::Blue => {
            let g = grid_of(scope, mode);
            if g.total == 0 || (g.clipped_high == 0 && g.clipped_low == 0) {
                return None;
            }
            // only the end that clips, as in RGB
            Some(match (g.clipped_high > 0, g.clipped_low > 0) {
                (true, true) => crate::i18n::tr_format!(
                    "Clipped: {high} % high, {low} % low",
                    high = percent(g.clipped_high, g.total),
                    low = percent(g.clipped_low, g.total)
                ),
                (true, false) => crate::i18n::tr_format!("Clipped: {high} % high", high = percent(g.clipped_high, g.total)),
                _ => crate::i18n::tr_format!("Clipped: {low} % low", low = percent(g.clipped_low, g.total)),
            })
        }
    }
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
            p.extend(Shape::dashed_line(&line, Stroke::new(0.8, t.scope_grid.gamma_multiply(0.6)), 4.0, 3.5));
        } else {
            p.line_segment(line, Stroke::new(1.0, t.scope_grid));
            p.text(pos2(plot.left() - 5.0, y), Align2::RIGHT_CENTER, label, t.font(10.5), t.text_dim);
        }
    }
}

/// Whether column `col` holds a pixel clipped high and one clipped low, in the grids `mode` plots (for the parade,
/// in any of its three).
fn clips(scope: &Waveform, mode: Plotted, col: usize) -> (bool, bool) {
    match mode {
        Plotted::Rgb | Plotted::Parade => {
            let grids = [&scope.red, &scope.green, &scope.blue];
            (grids.iter().any(|g| g.clips_high(col)), grids.iter().any(|g| g.clips_low(col)))
        }
        _ => {
            let g = grid_of(scope, mode);
            (g.clips_high(col), g.clips_low(col))
        }
    }
}

/// Bars above the columns that hold clipped-high pixels and below those that hold clipped-low ones; in the parade,
/// over each third for its own channel.
fn paint_clipping(p: &egui::Painter, plot: Rect, scope: &Waveform, mode: Plotted, t: &Tokens) {
    if mode == Plotted::Parade {
        for (k, channel) in PARADE.into_iter().enumerate() {
            paint_clipping_in(p, parade_part(plot, k), scope, channel, t);
        }
    } else {
        paint_clipping_in(p, plot, scope, mode, t);
    }
}

/// The clipping bars of `mode` over `area`, its columns spread across its width.
fn paint_clipping_in(p: &egui::Painter, area: Rect, scope: &Waveform, mode: Plotted, t: &Tokens) {
    let column = area.width() / scope.luma.columns as f32;
    for col in 0..scope.luma.columns {
        let x = area.left() + col as f32 * column;
        let width = column.max(1.0);
        let (high, low) = clips(scope, mode, col);
        if high {
            p.rect_filled(Rect::from_min_size(pos2(x, area.top() - 4.0), vec2(width, 3.0)), 0.0, t.caution);
        }
        if low {
            p.rect_filled(Rect::from_min_size(pos2(x, area.bottom() + 1.0), vec2(width, 3.0)), 0.0, t.caution);
        }
    }
}

/// The pixel under the pointer: a line down its column and a dot at its value (one per channel in RGB, one for
/// the channel alone; in the parade, a line and a dot in each third), filled with its colour, in two strokes so it
/// stands out over dark and light points alike. `fx` is its place across the photo (0..1).
fn paint_marker(p: &egui::Painter, plot: Rect, fx: f32, rgb: [u8; 3], mode: Plotted, t: &Tokens, space: &ScopeSpace) {
    if mode == Plotted::Parade {
        for (k, channel) in PARADE.into_iter().enumerate() {
            paint_marker(p, parade_part(plot, k), fx, rgb, channel, t, space);
        }
        return;
    }
    let x = plot.left() + fx.clamp(0.0, 1.0) * plot.width();
    p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, plot_ink(t).gamma_multiply(0.7)));
    let tones = channel_tones(t);
    let dot = |value: f32, fill: Color32| {
        let at = pos2(x, level_y(plot, value));
        p.circle_filled(at, 4.0, fill);
        p.circle_stroke(at, 5.0, Stroke::new(2.5, t.canvas));
        p.circle_stroke(at, 5.0, Stroke::new(1.25, t.text));
    };
    let value = |c: usize| f32::from(rgb[c]) / 255.0;
    match mode {
        Plotted::Luma => {
            let [r, g, b] = space.to_srgb8(rgb);
            dot(luma_in(rgb, space), Color32::from_rgb(r, g, b));
        }
        // (the parade drew its three thirds above)
        Plotted::Rgb | Plotted::Parade => (0..3).for_each(|c| dot(value(c), tones[c])),
        Plotted::Red => dot(value(0), tones[0]),
        Plotted::Green => dot(value(1), tones[1]),
        Plotted::Blue => dot(value(2), tones[2]),
    }
}

/// The plot's points as a texture, made again only for a new frame, another theme or other settings.
/// Each cell shows the colour of the pixels in it (or, with Color off, the theme's text colour; in a channel
/// mode, the channel's own), more opaque the larger its share of its column (the gain lifts the sparse cells
/// or dims them). The image is binned to `size` (the plot's physical pixels, at most the scope's cells), as a
/// texture drawn smaller than it is would otherwise lose its thin traces to the sampler.
fn density_texture(
    ctx: &egui::Context,
    key: u64,
    scope: &Arc<Waveform>,
    size: [usize; 2],
    t: &Tokens,
    set: Panel,
    space: &ScopeSpace,
) -> egui::TextureHandle {
    let id = egui::Id::unique((set.key(), "texture"));
    let tones = channel_tones(t);
    let made_for = (key, size, plot_ink(t), t.scope_plot, set.color(), set.gain_factor().to_bits(), set.plotted(), tones);
    type MadeFor = (u64, [usize; 2], Color32, Color32, bool, u32, Plotted, [Color32; 3]);
    if let Some((k, tex)) = ctx.data(|d| d.get_temp::<(MadeFor, egui::TextureHandle)>(id))
        && k == made_for
    {
        return tex;
    }
    let look = Look {
        neutral: plot_ink(t),
        dark: is_dark(t.scope_plot),
        color: set.color(),
        gain: set.gain_factor(),
        channels: set.plotted(),
        tones,
        space: *space,
    };
    let tex = ctx.load_texture(set.key(), density_image(scope, size, look), egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, (made_for, tex.clone())));
    tex
}

/// How the points are drawn: the ink over the dark plot (for greys, and every point with `color` off),
/// whether the plot is dark, the gain, which channels are plotted and their colours.
#[derive(Clone, Copy)]
struct Look {
    neutral: Color32,
    dark: bool,
    color: bool,
    gain: f32,
    channels: Plotted,
    tones: [Color32; 3],
    /// The space the pixels' colours are encoded in.
    space: ScopeSpace,
}

/// How opaque a cell is for `density` (0..1): the gain lifts the sparse cells (above 1) or dims them (below).
fn opacity(density: f32, gain: f32) -> f32 {
    (density.clamp(0.0, 1.0).powf(0.5 / gain.max(0.01)) * 0.95).clamp(0.0, 1.0)
}

/// The colour of one bin made of the scope's cells `cells` (indices into the grids): clear when it holds none.
fn bin_color(scope: &Waveform, look: Look, cells: &mut dyn Iterator<Item = usize>) -> Color32 {
    let Look { neutral, dark, color, gain, channels, tones, space } = look;
    match channels {
        Plotted::Luma => {
            let (mut density, mut n, mut sums) = (0.0f32, 0u64, [0u64; 3]);
            for i in cells {
                density = density.max(scope.luma.density(i));
                n += u64::from(scope.luma.counts[i]);
                for (total, s) in sums.iter_mut().zip(scope.sums[i]) {
                    *total += u64::from(s);
                }
            }
            if n == 0 {
                return Color32::TRANSPARENT;
            }
            let mean = |s: u64| ((s + n / 2) / n).min(255) as u8;
            let [r, g, b] = trace_color([mean(sums[0]), mean(sums[1]), mean(sums[2])], &space, neutral, dark, color);
            Color32::from_rgba_unmultiplied(r, g, b, (opacity(density, gain) * 255.0) as u8)
        }
        // (`density_image` draws the parade a third at a time, each as its own channel)
        Plotted::Rgb | Plotted::Parade => {
            let grids = [&scope.red, &scope.green, &scope.blue];
            let mut density = [0.0f32; 3];
            for i in cells {
                for (d, g) in density.iter_mut().zip(grids) {
                    *d = d.max(g.density(i));
                }
            }
            let o = density.map(|d| if d > 0.0 { opacity(d, gain) } else { 0.0 });
            let top = o[0].max(o[1]).max(o[2]);
            if top <= 0.0 {
                return Color32::TRANSPARENT;
            }
            // premultiplied, so that blending over the plot adds the channels: equal ones reach white
            let sum = |k: usize| (0..3).map(|c| f32::from(tones[c].to_array()[k]) * o[c]).sum::<f32>().min(255.0).round() as u8;
            Color32::from_rgba_premultiplied(sum(0), sum(1), sum(2), (top * 255.0).round() as u8)
        }
        Plotted::Red | Plotted::Green | Plotted::Blue => {
            let grid = grid_of(scope, channels);
            let density = cells.map(|i| grid.density(i)).fold(0.0f32, f32::max);
            if density <= 0.0 {
                return Color32::TRANSPARENT;
            }
            let tone = tones[match channels {
                Plotted::Red => 0,
                Plotted::Green => 1,
                _ => 2,
            }];
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), (opacity(density, gain) * 255.0) as u8)
        }
    }
}

/// The scope's cells binned into `size` (`[w, h]`, each at least 1 and at most the scope's columns and levels;
/// the parade is at least 3 wide, a column per channel):
/// a bin is as opaque as its busiest cell and (in luma) has the mean colour of the pixels in it; an empty bin is clear.
/// The parade bins each third of the width as its own channel, every third holding all of the scope's columns.
fn density_image(scope: &Waveform, size: [usize; 2], look: Look) -> egui::ColorImage {
    let (c, l) = (scope.luma.columns, scope.luma.levels);
    if c == 0 || l == 0 {
        return egui::ColorImage { size: [0, 0], source_size: vec2(0.0, 0.0), pixels: Vec::new() };
    }
    let parade = look.channels == Plotted::Parade;
    // the parade needs a column per channel at least, each third holding all of the scope's columns
    let w = if parade { size[0].clamp(3, c.max(3)) } else { size[0].clamp(1, c) };
    let h = size[1].clamp(1, l);
    // each output column's channel and its place among the columns of its part: `(look, first, width)`
    let parts: Vec<(Look, usize, usize)> = if parade {
        // part `k` is the output columns `bound(k)..bound(k + 1)`: with `w >= 3` none is empty, and together
        // they cover every column once
        let bound = |k: usize| k * w / 3;
        (0..w)
            .map(|ox| {
                let k = (1..3).filter(|&k| bound(k) <= ox).count();
                let (start, end) = (bound(k), bound(k + 1));
                let channels = PARADE.get(k).copied().unwrap_or(Plotted::Red);
                (Look { channels, ..look }, start, end - start)
            })
            .collect()
    } else {
        vec![(look, 0, w); w]
    };
    let mut pixels = Vec::with_capacity(w * h);
    for oy in 0..h {
        for (ox, &(look, start, width)) in parts.iter().enumerate() {
            let at = ox - start;
            let cols = at * c / width..((at + 1) * c / width).max(at * c / width + 1).min(c);
            let mut cells = (oy * l / h..(oy + 1) * l / h).flat_map(move |row| cols.clone().map(move |col| row * c + col));
            pixels.push(bin_color(scope, look, &mut cells));
        }
    }
    egui::ColorImage { size: [w, h], source_size: vec2(w as f32, h as f32), pixels }
}

#[cfg(test)]
mod tests {
    use lightcraft_raster::Rgba8;

    use super::*;

    fn look(gain: f32) -> Look {
        Look {
            neutral: Color32::WHITE,
            dark: true,
            color: true,
            gain,
            channels: Plotted::Luma,
            tones: [Color32::from_rgb(255, 70, 56), Color32::from_rgb(52, 224, 84), Color32::from_rgb(60, 96, 255)],
            space: ScopeSpace::SRGB,
        }
    }

    /// The rows (from the top) of `image`'s lit cells.
    fn lit(image: &egui::ColorImage) -> Vec<usize> {
        let [w, _] = image.size;
        (0..image.pixels.len()).filter(|&i| image.pixels[i].a() > 0).map(|i| i / w).collect()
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
        let image = density_image(&scope, [scope.luma.columns, scope.luma.levels], look(1.0));
        let row_of = |col: usize| (0..scope.luma.levels).find(|&r| scope.luma.counts[r * scope.luma.columns + col] > 0).unwrap_or(0);
        assert!(row_of(1) > row_of(0), "the darker column is lower");
        let red = image.pixels[row_of(0) * scope.luma.columns];
        assert!(red.r() > red.g() + 40 && red.r() > red.b() + 40, "{red:?}");
        let mono =
            density_image(&scope, [scope.luma.columns, scope.luma.levels], Look { color: false, ..look(1.0) }).pixels[row_of(0) * scope.luma.columns];
        assert!(mono.r() == mono.g() && mono.g() == mono.b(), "{mono:?}");
        let empty = Waveform::of_srgb8(&Rgba8::from_fn(0, 0, |_, _| [0; 4]));
        assert!(density_image(&empty, [1, 1], look(1.0)).pixels.is_empty());
    }

    /// Binning the image into fewer rows never loses a thin trace: a flat grey is one row per column in the
    /// scope, and still shows clearly in every column however short the output.
    #[test]
    fn binning_keeps_a_thin_trace() {
        let img = Rgba8::from_fn(64, 8, |_, _| [128, 128, 128, 255]);
        let scope = Waveform::of_srgb8(&img);
        let image = density_image(&scope, [scope.luma.columns, 40], look(1.0));
        let [w, h] = image.size;
        assert!((0..w).all(|x| (0..h).any(|y| image.pixels[y * w + x].a() > 128)), "every column keeps its trace");
    }

    /// The clipped note appears only when something is clipped, and says both shares.
    #[test]
    fn the_note_says_what_is_clipped() {
        let clean = Waveform::of_srgb8(&Rgba8::from_fn(4, 1, |_, _| [100, 100, 100, 255]));
        assert_eq!(clipped_note(&clean, Plotted::Luma), None);
        let blown = Waveform::of_srgb8(&Rgba8::from_fn(4, 1, |x, _| if x < 1 { [255, 255, 255, 255] } else { [100, 100, 100, 255] }));
        let note = clipped_note(&blown, Plotted::Luma).unwrap_or_default();
        assert!(!note.is_empty(), "the blown note says something");
        // one clipped pixel in thousands still reads as some, not as none
        let speck = Waveform::of_srgb8(&Rgba8::from_fn(100, 30, |x, y| if (x, y) == (0, 0) { [255, 255, 255, 255] } else { [100, 100, 100, 255] }));
        let speck_note = clipped_note(&speck, Plotted::Luma).unwrap_or_default();
        assert_ne!(speck_note, note, "a speck reads differently from a quarter");
        assert!(!speck_note.contains("Clipped: 0.0"), "{speck_note}");
        assert!(speck_note.contains("<0.1"), "{speck_note}");
    }

    /// In RGB the channels add: a neutral grey comes out nearly colourless, a red-only photo clearly red.
    #[test]
    fn rgb_adds_the_channels() {
        let draw = |px: [u8; 4]| {
            let scope = Waveform::of_srgb8(&Rgba8::from_fn(4, 4, |_, _| px));
            let look = Look { channels: Plotted::Rgb, ..look(1.0) };
            let image = density_image(&scope, [scope.luma.columns, scope.luma.levels], look);
            // (the reddest cell: premultiplied colours add when blended)
            image.pixels.iter().copied().max_by_key(|p| p.r()).unwrap_or_default()
        };
        let grey = draw([128, 128, 128, 255]);
        let (hi, lo) = (grey.r().max(grey.g()).max(grey.b()), grey.r().min(grey.g()).min(grey.b()));
        assert!(hi > 0 && (hi - lo) * 5 < hi, "a grey is near neutral: {grey:?}");
        let red = draw([200, 0, 0, 255]);
        assert!(red.r() > red.g() + 60 && red.r() > red.b() + 60, "a red-only photo is red: {red:?}");
    }

    /// A single channel draws only its own values: pure red has Green at 0 %, the bottom row, and Red high up.
    #[test]
    fn a_single_channel_sits_at_its_own_value() {
        let scope = Waveform::of_srgb8(&Rgba8::from_fn(4, 4, |_, _| [200, 0, 0, 255]));
        let size = [scope.luma.columns, scope.luma.levels];
        let green = density_image(&scope, size, Look { channels: Plotted::Green, ..look(1.0) });
        let rows = lit(&green);
        assert!(!rows.is_empty() && rows.iter().all(|&r| r == size[1] - 1), "green is only in the bottom row: {rows:?}");
        let red = density_image(&scope, size, Look { channels: Plotted::Red, ..look(1.0) });
        assert!(lit(&red).iter().all(|&r| r < size[1] / 2), "red is in the upper half");
    }

    /// The parade draws each channel in its own third: pure red is high in the left third only, and green and blue
    /// lie on the bottom row of theirs; a neutral grey sits at the same height in all three.
    #[test]
    fn the_parade_puts_each_channel_in_its_third() {
        let scope = Waveform::of_srgb8(&Rgba8::from_fn(8, 4, |_, _| [200, 0, 0, 255]));
        let size = [scope.luma.columns, scope.luma.levels];
        let image = density_image(&scope, size, Look { channels: Plotted::Parade, ..look(1.0) });
        let [w, h] = image.size;
        assert_eq!(image.size, size, "the parade keeps the plot's size");
        let rows_in =
            |k: usize| -> Vec<usize> { (0..h).filter(|&y| (k * w / 3..(k + 1) * w / 3).any(|x| image.pixels[y * w + x].a() > 0)).collect() };
        let (red, green, blue) = (rows_in(0), rows_in(1), rows_in(2));
        assert!(!red.is_empty() && red.iter().all(|&r| r < h / 2), "red is high in the left third: {red:?}");
        assert!(!green.is_empty() && green.iter().all(|&r| r == h - 1), "green is at 0 in the middle third: {green:?}");
        assert!(!blue.is_empty() && blue.iter().all(|&r| r == h - 1), "blue is at 0 in the right third: {blue:?}");
        let reddest = (0..w / 3).flat_map(|x| (0..h).map(move |y| (x, y))).map(|(x, y)| image.pixels[y * w + x]).max_by_key(|p| p.a());
        let reddest = reddest.unwrap_or_default();
        assert!(reddest.r() > reddest.g() + 60 && reddest.r() > reddest.b() + 60, "the left third is drawn in red: {reddest:?}");
        // every third spans the photo's whole width: a ramp from dark to bright rises across each of them
        let ramp = Waveform::of_srgb8(&Rgba8::from_fn(64, 4, |x, _| {
            let v = (x * 4) as u8;
            [v, v, v, 255]
        }));
        let image = density_image(&ramp, [ramp.luma.columns, ramp.luma.levels], Look { channels: Plotted::Parade, ..look(1.0) });
        let [w, h] = image.size;
        let top_lit = |x: usize| (0..h).find(|&y| image.pixels[y * w + x].a() > 0).unwrap_or(h);
        for k in 0..3 {
            let (first, last) = (k * w / 3 + 1, (k + 1) * w / 3 - 2);
            assert!(top_lit(last) < top_lit(first), "third {k} rises from left to right");
        }
    }

    /// The channel each column of a parade `image` is drawn in (0 red, 1 green, 2 blue), from its most opaque pixel,
    /// or `None` for a column with nothing in it.
    fn parade_channels(image: &egui::ColorImage) -> Vec<Option<usize>> {
        let [w, h] = image.size;
        (0..w)
            .map(|x| {
                let p = (0..h).map(|y| image.pixels[y * w + x]).max_by_key(|p| p.a())?;
                (p.a() > 0).then(|| [p.r(), p.g(), p.b()].iter().enumerate().max_by_key(|&(_, v)| *v).map_or(0, |(k, _)| k))
            })
            .collect()
    }

    /// At any width every column of the parade maps a part of the photo: a white trace only at the photo's left
    /// and right edges (black in between) reaches the top at both ends of each third, and every column shows its
    /// third's channel, at widths that do and do not divide by 3.
    #[test]
    fn every_parade_column_maps_its_own_part_of_the_photo() {
        let scope = Waveform::of_srgb8(&Rgba8::from_fn(64, 4, |x, _| if x == 0 || x == 63 { [255; 4] } else { [0, 0, 0, 255] }));
        for w in [8, 9] {
            let image = density_image(&scope, [w, scope.luma.levels], Look { channels: Plotted::Parade, ..look(1.0) });
            assert_eq!(image.size[0], w);
            let bound = |k: usize| k * w / 3;
            let channels = parade_channels(&image);
            for k in 0..3 {
                for x in bound(k)..bound(k + 1) {
                    assert_eq!(channels[x], Some(k), "width {w}, column {x} is in third {k}: {channels:?}");
                }
                for x in [bound(k), bound(k + 1) - 1] {
                    assert!(image.pixels[x].a() > 0, "width {w}: the edge trace reaches the top at column {x}");
                }
                for x in bound(k) + 1..bound(k + 1) - 1 {
                    assert_eq!(image.pixels[x].a(), 0, "width {w}: the middle column {x} has no white");
                }
            }
        }
    }

    /// A photo one or two pixels wide still has all three channels in the parade, a column each at least.
    #[test]
    fn a_narrow_photo_keeps_every_parade_channel() {
        for width in [1, 2] {
            let scope = Waveform::of_srgb8(&Rgba8::from_fn(width, 4, |_, _| [200, 200, 200, 255]));
            for out in [1, scope.luma.columns, 3] {
                let image = density_image(&scope, [out, scope.luma.levels], Look { channels: Plotted::Parade, ..look(1.0) });
                assert_eq!(image.size[0], 3, "photo {width} wide, asked {out}");
                assert_eq!(parade_channels(&image), vec![Some(0), Some(1), Some(2)], "photo {width} wide, asked {out}");
            }
        }
    }

    /// In a channel mode the note names that channel's own clipping; in RGB only the channels that clip.
    #[test]
    fn the_note_follows_the_channels() {
        let img = Waveform::of_srgb8(&Rgba8::from_fn(4, 1, |_, _| [255, 100, 100, 255]));
        assert_eq!(clipped_note(&img, Plotted::Green), None, "green does not clip");
        let red = clipped_note(&img, Plotted::Red).unwrap_or_default();
        assert!(red.contains("high") && !red.contains("low"), "only the end that clips: {red}");
        let rgb = clipped_note(&img, Plotted::Rgb).unwrap_or_default();
        assert!(rgb.contains("Red") && !rgb.contains("Green") && !rgb.contains("Blue"), "{rgb}");
        assert_eq!(clipped_note(&img, Plotted::Luma), None, "luma clips only with all three");
    }
}
