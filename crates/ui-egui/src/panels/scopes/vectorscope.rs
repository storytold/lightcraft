//! The Vectorscope: the photo's colours on the Cb/Cr plane of the colour space the scopes measure in (BT.709
//! weights in sRGB, the space's own in another; grey at the centre, hue round it, saturation outwards), drawn in
//! their own colours inside a rim coloured by hue. Dots on the
//! rim mark the primaries and secondaries, with a dashed spoke and a box at 75 % saturation;
//! dashed rings mark fixed saturations; a band with a person badge on its line
//! marks the skin tone range; a ring marks the colour under the pointer when it is over the photo
//! (its values are in the pixel readout above). Everything is placed by that space's own Cb/Cr: the targets,
//! the 75 % boxes, the skin band. In a space other than sRGB, the header names it and a dashed outline marks
//! where the sRGB gamut lies on the plot, so a colour can be judged against it.
//!
//! Its settings menu (the header's button, or `view.vectorscope`) turns the skin tone line and the
//! points' own colours off and on, outlines how far each hue reaches (extents), magnifies the plot
//! 2 or 4 times to spread out the colours near grey, sets how strongly the points are drawn, and chooses the
//! colour space (shared with the waveform and the pixel readout).
//!
//! The layout follows the usual video-scope conventions; the drawing, glyphs and colours are our own.

use craft::theme::TypeRole;
use std::sync::Arc;

use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::emath::Rot2;
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Align2, Color32, Pos2, Rect, Sense, Shape, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_raster::scope::{ScopeSpace, SkinTones, Vectorscope, chroma_in, srgb_outline};
use serde_json::json;

use super::{Mode, State};
use crate::LightcraftApp;
use crate::icons::Icon;
use crate::state::{Scope, TraceBrightness, VectorscopeOrientation, VectorscopeSettings};
use crate::theme::Tokens;
use crate::widgets::button::Button;

/// The strip above the plot, with its name; and the room under the plot.
const HEADER: f32 = 22.0;
const FOOTER: f32 = 6.0;
/// The plot's largest side, in points; it shrinks with a narrow panel.
const MAX_SIDE: f32 = 220.0;
const MIN_SIDE: f32 = 80.0;
/// Room round the plot's rim for the dots and the skin badge that sit on it.
const MARGIN: f32 = 9.0;
/// The 100 % primaries and secondaries, counter-clockwise from red, as colours (their places on the plot are
/// [`ScopeSpace::targets`]), and their names.
const TARGETS: [[u8; 3]; 6] = [[255, 0, 0], [255, 0, 255], [0, 0, 255], [0, 255, 255], [0, 255, 0], [255, 255, 0]];
const TARGET_NAMES: [&str; 6] = ["Red", "Magenta", "Blue", "Cyan", "Green", "Yellow"];

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, mode: Mode) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let set = app.ui.vectorscope;
    // the header's labels, and the colour space's name on a line of its own when it doesn't fit beside them
    let labels = header_labels(set, mode);
    let wraps = super::space_wraps(ui, &t, w, &labels, app.ui.scope_space);
    let header_h = HEADER + if wraps { super::SPACE_LINE } else { 0.0 };
    let side = match mode {
        Mode::Strip => (w - 24.0).clamp(MIN_SIDE, MAX_SIDE),
        Mode::Docked { height } => (w - 24.0).min(height - header_h - FOOTER).max(MIN_SIDE),
    };
    let (r, _) = ui.allocate_exact_size(vec2(w, header_h + side + FOOTER), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(r, 0.0, t.field);
    // a hairline between it and the histogram above
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, t.divider));
    header(app, ui, r, &t, set, &labels, wraps);
    // (read after the header: its menu may have chosen another space in this pass)
    let space = app.ui.scope_space.scope_space();
    let outer = Rect::from_center_size(pos2(r.center().x, r.top() + header_h + side / 2.0), vec2(side, side));
    // the data inside the rim; the rim's dots and badge reach into the margin
    let plot = Plot::new(outer.shrink(MARGIN), set.orientation, &space);
    let reach = Vectorscope::REACH / set.zoom_factor();
    paint_backdrop(&p, plot.rect, &t);
    let state = super::state(app, id, Scope::Vectorscope);
    if let State::Measured(measured) = &state
        && let Some(scope) = measured.vectorscope(set.zoom)
    {
        let tex = density_texture(ui.ctx(), measured.key, scope, &t, set, &measured.space.scope_space());
        p.add(Shape::mesh(plot.density_mesh(tex.id())));
        if set.extents {
            paint_extents(&p, plot, scope, &t);
        }
    }
    paint_graticule(&p, plot, &t, reach, set, &space);
    // the colour under the pointer, while it is over the photo (of a frame in the space being shown: a frame of
    // another one is never put on this graticule)
    if let Some((rgb, _)) = super::marker(app, ui.ctx(), id, &state) {
        paint_marker(&p, plot, reach, rgb, &t, &space);
    }
    // with nothing to plot yet, why, in its place
    if let Some(status) = status(&state) {
        p.text(plot.rect.center(), Align2::CENTER_CENTER, status, Tokens::role(ui, TypeRole::Body), t.text_label);
    }
    if crate::panels::detail::host::live(ui) {
        targets(ui, id, plot, reach, set, &space);
    }
}

/// The header's labels before the colour space: its name (in a dock panel the tab says it), and its zoom when it is
/// magnified.
fn header_labels(set: VectorscopeSettings, mode: Mode) -> Vec<String> {
    let mut labels = Vec::new();
    if matches!(mode, Mode::Strip) {
        labels.push(crate::i18n::tr("Vectorscope").to_owned());
    }
    if set.zoom_factor() > 1.0 {
        labels.push(format!("{}×", set.zoom));
    }
    labels
}

/// The name over the plot, its zoom when it is magnified and the colour space when it isn't sRGB (said in words,
/// not only by the plot), and the settings menu at the other end.
fn header(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, t: &Tokens, set: VectorscopeSettings, labels: &[String], wraps: bool) {
    let p = ui.painter().clone();
    let y = r.top() + HEADER / 2.0 + 2.0;
    super::paint_header_labels(&p, pos2(r.left() + 12.0, y), t, labels, app.ui.scope_space, wraps);
    let at = Rect::from_center_size(pos2(r.right() - 18.0, y), vec2(24.0, 20.0));
    let face = Button::icon_only(Icon::More, "Vectorscope settings")
        .ghost()
        .widget("button:vectorscopeSettings")
        .id_salt("vectorscope-settings")
        .show_at(ui, at);
    let (mut picked, mut place) = (None, None);
    let current = crate::docking::scope_place(app, Scope::Vectorscope);
    let locked = app.ui.docking.as_ref().is_some_and(|workspace| workspace.locked);
    Menu::new(crate::i18n::tr("Vectorscope settings").to_owned())
        .id_salt("vectorscope-settings-menu")
        .opened_by(&face.response, Trigger::Click)
        .show(ui, |ui, _| {
            settings_menu(ui, set, app.ui.scope_space, &mut picked);
            super::place_rows(ui, Scope::Vectorscope, current, locked, &mut place);
        });
    if crate::panels::detail::host::live(ui) {
        if let Some(params) = picked {
            let _ = app.run("view.vectorscope", params);
        }
        if let Some(place) = place {
            super::move_scope(app, ui, Scope::Vectorscope, place);
        }
    }
}

/// The settings menu's rows; the one chosen leaves its `view.vectorscope` params in `picked`. The menu stays
/// open, so the plot changes behind it as each is chosen.
fn settings_menu(
    ui: &mut egui::Ui,
    set: VectorscopeSettings,
    space: lightcraft_engine::pipeline::OutputSpace,
    picked: &mut Option<serde_json::Value>,
) {
    let live = crate::panels::detail::host::live(ui);
    let mut row = |ui: &mut egui::Ui, label: &str, checked: bool, params: serde_json::Value| {
        let shown = MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt(("vectorscope-setting", label)).check(checked).keep_open(true).show(ui);
        if live && shown.ran {
            *picked = Some(params);
        }
        shown.response
    };
    MenuItem::heading(crate::i18n::tr("Points").to_owned()).show(ui);
    row(ui, "Color", set.color, json!({"color": !set.color}));
    row(ui, "Extents", set.extents, json!({"extents": !set.extents}));
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Guides").to_owned()).show(ui);
    row(ui, "Skin Tone Line", set.skin_tones, json!({"skinTones": !set.skin_tones}));
    row(ui, "Saturation Rings", set.rings, json!({"rings": !set.rings}));
    row(ui, "Color Targets", set.targets, json!({"targets": !set.targets}));
    let red_right = set.orientation == VectorscopeOrientation::RedRight;
    let next = if red_right { VectorscopeOrientation::Standard } else { VectorscopeOrientation::RedRight };
    let toggle = row(ui, "Red on the Right", red_right, json!({"orientation": next}));
    if live {
        crate::widgets::register_response("vectorscopeOrientation", toggle.rect, &toggle);
    }
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Zoom").to_owned()).show(ui);
    for (z, label) in VectorscopeSettings::ZOOMS.into_iter().zip(ZOOM_LABELS) {
        row(ui, label, set.zoom == z, json!({"zoom": z}));
    }
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Brightness").to_owned()).show(ui);
    for b in TraceBrightness::ALL {
        row(ui, b.label(), set.brightness == b, json!({"brightness": b}));
    }
    Divider::horizontal().show(ui);
    super::space_rows(ui, "vectorscopeSpace", "vectorscope-space", space, picked);
}

/// The zoom rows' names, for 1, 2 and 4 times.
const ZOOM_LABELS: [&str; 3] = ["1×", "2×", "4×"];

/// What the framework senses over the plot: the plot itself, a Tab stop named for its visible label; and the
/// skin badge, which says what its band is (on hover or focus) while it is shown.
fn targets(ui: &mut egui::Ui, id: PhotoId, plot: Plot, reach: f32, set: VectorscopeSettings, space: &ScopeSpace) {
    use crate::panels::detail::host::{Target, target};
    let shown = target(ui, ("vectorscope", id), plot.rect, Target::new(crate::i18n::tr("Vectorscope")));
    crate::widgets::register_response("vectorscope", plot.rect, &shown.response);
    // each 75 % box says what it marks, on hover (a label, no Tab stop: the plot is the stop)
    if set.targets {
        for (c, name) in space.targets().into_iter().zip(TARGET_NAMES) {
            let Some(at) = target_box(plot, reach, c) else { continue };
            let what = crate::i18n::tr_format!("{color} at 75 % saturation", color = crate::i18n::tr(name));
            let area = at.expand(3.0);
            let shown = target(ui, ("vectorscopeTarget", name, id), area, Target::new(what.clone()).tooltip(what).hover_only());
            crate::widgets::register_response(format!("vectorscopeTarget:{}", name.to_lowercase()), area, &shown.response);
        }
    }
    if set.skin_tones {
        let badge = Rect::from_center_size(at_angle(plot, SkinTones::center_in(space), plot.rect.width() / 2.0), vec2(BADGE * 2.0, BADGE * 2.0));
        let tip = crate::i18n::tr("Skin tones of every complexion fall along this line");
        let skin = target(ui, ("vectorscopeSkin", id), badge, Target::new(crate::i18n::tr("Skin tone range")).tooltip(tip));
        crate::widgets::register_response("vectorscopeSkin", badge, &skin.response);
    }
}

/// The outline round the furthest each hue reaches ([`Vectorscope::extents`]); a hue no pixel has pulls it in
/// to the centre. Past the rim (zoomed in), it follows the rim.
fn paint_extents(p: &egui::Painter, plot: Plot, scope: &Vectorscope, t: &Tokens) {
    if scope.extents.iter().all(|&e| e <= 0.0) {
        return;
    }
    let n = scope.extents.len() as f32;
    let points: Vec<Pos2> = scope
        .extents
        .iter()
        .enumerate()
        .map(|(i, &e)| {
            let degrees = (i as f32 + 0.5) / n * 360.0;
            at_angle(plot, degrees, (e / scope.reach).min(1.0) * plot.rect.width() / 2.0)
        })
        .collect();
    p.add(Shape::closed_line(points, Stroke::new(1.25, t.text)));
}

/// The skin badge's radius.
const BADGE: f32 = 8.5;

/// Why the plot is empty, while it is: its measurement is on its way, or can't be had.
fn status(state: &State<'_>) -> Option<String> {
    match state {
        State::Measured(_) => None,
        State::Measuring => Some(crate::i18n::tr("Measuring…").to_string()),
        State::Unavailable => Some(crate::i18n::tr("No vectorscope for this photo").to_string()),
    }
}

/// Turn the density texture and all chroma positions about the same centre. The boxes, badge
/// and text at those positions stay upright. Changing orientation needs no new measurement.
#[derive(Clone, Copy)]
struct Plot {
    rect: Rect,
    rotation: Rot2,
}

impl Plot {
    fn new(rect: Rect, orientation: VectorscopeOrientation, space: &ScopeSpace) -> Self {
        let rotation = match orientation {
            VectorscopeOrientation::Standard => Rot2::IDENTITY,
            VectorscopeOrientation::RedRight => {
                // Cr points up and the screen's y axis points down. Cancel red's screen angle
                // in the selected colour space, which need not be sRGB.
                let [cb, cr] = chroma_in([255, 0, 0], space);
                Rot2::from_angle(cr.atan2(cb))
            }
        };
        Self { rect, rotation }
    }

    fn point(self, reach: f32, chroma: [f32; 2]) -> Pos2 {
        let c = self.rect.center();
        c + self.rotation * (on_plot(self.rect, reach, chroma) - c)
    }

    fn density_mesh(self, texture: egui::TextureId) -> Mesh {
        let mut mesh = Mesh::with_texture(texture);
        mesh.add_rect_with_uv(self.rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        mesh.rotate(self.rotation, self.rect.center());
        mesh
    }
}

/// Where a chroma point is drawn on `plot`, whose rim is at chroma `reach`.
fn on_plot(plot: Rect, reach: f32, c: [f32; 2]) -> Pos2 {
    let [u, v] = Vectorscope::plot_position_within(c, reach);
    pos2(plot.left() + u * plot.width(), plot.top() + v * plot.height())
}

/// The point at `degrees` (counter-clockwise from +Cb) and `radius` points from the plot's centre.
fn at_angle(plot: Plot, degrees: f32, radius: f32) -> Pos2 {
    let a = degrees.to_radians();
    plot.rect.center() + plot.rotation * vec2(a.cos(), -a.sin()) * radius
}

/// The disc the points are drawn on.
fn paint_backdrop(p: &egui::Painter, plot: Rect, t: &Tokens) {
    p.circle_filled(plot.center(), plot.width() / 2.0, t.inset);
}

/// Where the 75 % box of the colour at chroma `c` is drawn, while it is inside the rim (zoomed in, it is
/// past it).
fn target_box(plot: Plot, reach: f32, c: [f32; 2]) -> Option<Rect> {
    let three_quarters = c.map(|v| v * 0.75);
    (three_quarters[0].hypot(three_quarters[1]) < reach).then(|| Rect::from_center_size(plot.point(reach, three_quarters), vec2(7.0, 7.0)))
}

/// The skin tone range, the saturation rings and the colour targets (each when shown), the hue rim and its dots, and the skin badge,
/// over the points; the rim is at chroma `reach`.
fn paint_graticule(p: &egui::Painter, plot: Plot, t: &Tokens, reach: f32, set: VectorscopeSettings, space: &ScopeSpace) {
    let (c, rim) = (plot.rect.center(), plot.rect.width() / 2.0);
    if set.rings {
        paint_rings(p, plot, t, reach);
    }
    // where sRGB's gamut ends, in a wider space (in sRGB itself it would only trace the rim)
    if !space.is_srgb() {
        paint_srgb_gamut(p, plot, t, reach, space);
    }
    if set.targets {
        paint_targets(p, plot, t, reach, space);
    }
    if set.skin_tones {
        paint_skin_range(p, plot, t, reach, space);
    }
    // the rim, coloured by hue all the way round
    let steps = 120;
    for i in 0..steps {
        let (a, b) = (360.0 * i as f32 / steps as f32, 360.0 * (i + 1) as f32 / steps as f32);
        let color = vivid(hue_color_at((a + b) / 2.0));
        p.line_segment([at_angle(plot, a, rim), at_angle(plot, b, rim)], Stroke::new(2.5, color));
    }
    // each colour's dot on the rim, at its own hue
    for (rgb, chroma) in TARGETS.into_iter().zip(space.targets()) {
        let dot = c + (plot.point(Vectorscope::REACH, chroma) - c).normalized() * rim;
        p.circle_filled(dot, 4.5, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        p.circle_stroke(dot, 4.5, Stroke::new(1.5, t.field));
    }
    if set.skin_tones {
        paint_skin_badge(p, at_angle(plot, SkinTones::center_in(space), rim), t);
    }
}

/// How many hue bins the sRGB gamut outline is drawn with.
const GAMUT_BINS: usize = 180;

/// A dashed closed outline of the furthest sRGB's gamut reaches in each direction of `space`'s plane, so a
/// colour past it is known to be out of sRGB. Past the rim (zoomed in), it follows the rim.
fn paint_srgb_gamut(p: &egui::Painter, plot: Plot, t: &Tokens, reach: f32, space: &ScopeSpace) {
    let outline = srgb_outline_cached(p.ctx(), space);
    let n = outline.len().max(1) as f32;
    let mut points: Vec<Pos2> = outline
        .iter()
        .enumerate()
        .map(|(i, &e)| at_angle(plot, (i as f32 + 0.5) / n * 360.0, (e / reach).min(1.0) * plot.rect.width() / 2.0))
        .collect();
    if let Some(&first) = points.first() {
        points.push(first);
        p.extend(Shape::dashed_line(&points, Stroke::new(1.0, t.text_dim), 4.0, 3.0));
    }
}

/// [`srgb_outline`] of `space` at [`GAMUT_BINS`], made again only for another space or bin count (it samples the
/// sRGB cube's surface: thousands of colours).
fn srgb_outline_cached(ctx: &egui::Context, space: &ScopeSpace) -> Arc<[f32]> {
    type Made = (ScopeSpace, usize, Arc<[f32]>);
    let id = egui::Id::unique("vectorscope-srgb-outline");
    if let Some((s, bins, outline)) = ctx.data(|d| d.get_temp::<Made>(id))
        && s == *space
        && bins == GAMUT_BINS
    {
        return outline;
    }
    let outline: Arc<[f32]> = srgb_outline(space, GAMUT_BINS).into();
    ctx.data_mut(|d| d.insert_temp(id, (*space, GAMUT_BINS, outline.clone())));
    outline
}

/// Dashed rings at fixed saturations.
fn paint_rings(p: &egui::Painter, plot: Plot, t: &Tokens, reach: f32) {
    let (c, rim) = (plot.rect.center(), plot.rect.width() / 2.0);
    // dashed rings at fixed saturations, to judge them by eye (as the colour grading wheel does): a
    // quarter, half and three quarters of the way to the unzoomed rim. They zoom with the points, so
    // zoomed in, the outer ones are past the rim.
    for f in [0.25f32, 0.5, 0.75] {
        let radius = rim * Vectorscope::REACH * f / reach;
        if radius > rim * 0.97 {
            continue;
        }
        let n = (radius * std::f32::consts::TAU / 2.0).max(8.0) as usize;
        let ring: Vec<Pos2> = (0..=n).map(|k| c + plot.rotation * egui::Vec2::angled(k as f32 / n as f32 * std::f32::consts::TAU) * radius).collect();
        p.extend(Shape::dashed_line(&ring, Stroke::new(0.8, t.text_dim.gamma_multiply(0.5)), 4.0, 3.5));
    }
}

/// A dashed spoke to each colour's dot on the rim, with a box where 75 % of that colour lands.
fn paint_targets(p: &egui::Painter, plot: Plot, t: &Tokens, reach: f32, space: &ScopeSpace) {
    let (c, rim) = (plot.rect.center(), plot.rect.width() / 2.0);
    // a dashed spoke to each colour, with a box where 75 % of that colour lands (while that is on
    // the plot: zoomed in, it is past the rim)
    for chroma in space.targets() {
        let dir = (plot.point(Vectorscope::REACH, chroma) - c).normalized();
        p.extend(Shape::dashed_line(&[c, c + dir * rim], Stroke::new(1.0, t.text_dim.gamma_multiply(0.7)), 3.0, 3.0));
        // its 75 % target: a small box on its spoke (its colour is the rim's dot at the spoke's end)
        if let Some(target) = target_box(plot, reach, chroma) {
            p.rect_stroke(target, 1.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Middle);
        }
    }
}

/// The skin tone range: the band of hues skin takes, from near grey out to the saturation skin
/// reaches, and its middle line out to the badge on the rim.
fn paint_skin_range(p: &egui::Painter, plot: Plot, t: &Tokens, reach: f32, space: &ScopeSpace) {
    let center = SkinTones::center_in(space);
    let rim = plot.rect.width() / 2.0;
    let (inner, outer) = ((rim * SkinTones::MIN_CHROMA / reach).min(rim), (rim * SkinTones::MAX_CHROMA / reach).min(rim));
    let (from, to) = (center - SkinTones::HALF_WIDTH, center + SkinTones::HALF_WIDTH);
    let fill = t.text_label.gamma_multiply(0.2);
    let mut mesh = Mesh::default();
    let steps = 16u32;
    for i in 0..=steps {
        let a = from + (to - from) * i as f32 / steps as f32;
        for radius in [inner, outer] {
            mesh.vertices.push(Vertex { pos: at_angle(plot, a, radius), uv: WHITE_UV, color: fill });
        }
    }
    for i in 0..steps {
        let (k, n) = (i * 2, (i + 1) * 2);
        mesh.add_triangle(k, n, k + 1);
        mesh.add_triangle(n, n + 1, k + 1);
    }
    p.add(Shape::mesh(mesh));
    // its outline, so the band reads without its tint
    let edge = Stroke::new(1.0, t.text_label.gamma_multiply(0.7));
    let arc = |radius: f32| (0..=steps).map(move |i| at_angle(plot, from + (to - from) * i as f32 / steps as f32, radius));
    let mut outline: Vec<Pos2> = arc(outer).collect();
    outline.extend(arc(inner).collect::<Vec<_>>().into_iter().rev());
    p.add(Shape::closed_line(outline, edge));
    p.line_segment([plot.rect.center(), at_angle(plot, center, rim)], Stroke::new(1.25, t.text_label));
}

/// The skin badge on the rim: a head and shoulders in a ring (our own glyph).
fn paint_skin_badge(p: &egui::Painter, at: Pos2, t: &Tokens) {
    p.circle_filled(at, BADGE, t.field);
    p.circle_stroke(at, BADGE, Stroke::new(1.25, t.text_label));
    p.circle_filled(at + vec2(0.0, -2.4), 2.4, t.text_label);
    let shoulders: Vec<Pos2> = (0..=10)
        .map(|i| {
            let a = std::f32::consts::PI * i as f32 / 10.0;
            at + vec2(-a.cos() * 4.4, 5.6 - a.sin() * 4.4)
        })
        .collect();
    p.add(Shape::convex_polygon(shoulders, t.text_label, Stroke::NONE));
}

/// The colour under the pointer (encoded in `space`): a ring on the plot filled with that colour as the screen
/// shows it, in two strokes so it stands out over dark and light plots alike.
fn paint_marker(p: &egui::Painter, plot: Plot, reach: f32, rgb: [u8; 3], t: &Tokens, space: &ScopeSpace) {
    let at = plot.point(reach, chroma_in(rgb, space));
    let [r, g, b] = space.to_srgb8(rgb);
    p.circle_filled(at, 5.0, Color32::from_rgb(r, g, b));
    p.circle_stroke(at, 6.0, Stroke::new(2.5, t.canvas));
    p.circle_stroke(at, 6.0, Stroke::new(1.25, t.text));
    p.line_segment([at - vec2(11.0, 0.0), at - vec2(8.0, 0.0)], Stroke::new(1.25, t.text));
    p.line_segment([at + vec2(8.0, 0.0), at + vec2(11.0, 0.0)], Stroke::new(1.25, t.text));
    p.line_segment([at - vec2(0.0, 11.0), at - vec2(0.0, 8.0)], Stroke::new(1.25, t.text));
    p.line_segment([at + vec2(0.0, 8.0), at + vec2(0.0, 11.0)], Stroke::new(1.25, t.text));
}

/// The plot's points as a texture, made again only for a new frame, another theme or other settings.
/// Each cell shows the colour of the pixels in it (or, with Color off, the theme's text colour),
/// brightened so dark pixels still show, more opaque the more pixels it holds (on a log scale, so a
/// few pixels of a colour still show; how strongly, the Brightness setting). On a dark plot the
/// points glow; on a light one they keep their colour, darker, and greys take the theme's text
/// colour.
fn density_texture(
    ctx: &egui::Context,
    key: u64,
    scope: &Arc<Vectorscope>,
    t: &Tokens,
    set: VectorscopeSettings,
    space: &ScopeSpace,
) -> egui::TextureHandle {
    let id = egui::Id::unique("vectorscope-texture");
    let made_for = (key, t.text, t.inset, set.zoom, set.color, set.brightness);
    type MadeFor = (u64, Color32, Color32, u8, bool, TraceBrightness);
    if let Some((k, tex)) = ctx.data(|d| d.get_temp::<(MadeFor, egui::TextureHandle)>(id))
        && k == made_for
    {
        return tex;
    }
    let neutral = t.text;
    let look = Look { neutral, dark: is_dark(t.inset), color: set.color, brightness: set.brightness, space: *space };
    let image = density_image(scope, look);
    let tex = ctx.load_texture("vectorscope", image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, (made_for, tex.clone())));
    tex
}

/// Whether a backdrop is dark (points glow on it).
pub(super) fn is_dark(c: Color32) -> bool {
    0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b()) < 128.0
}

/// How the points are drawn: the theme's text colour (for greys, and every point with `color` off),
/// whether the plot is dark, and how strongly.
#[derive(Clone, Copy)]
struct Look {
    neutral: Color32,
    dark: bool,
    color: bool,
    brightness: TraceBrightness,
    /// The space the pixels' colours are encoded in.
    space: ScopeSpace,
}

/// How opaque a cell is for `share`, its count's place between none and the busiest cell (log scale,
/// 0..1): low brightness leaves the sparse cells faint, high lifts them nearly to the busiest.
fn opacity(share: f32, brightness: TraceBrightness) -> f32 {
    let share = share.clamp(0.0, 1.0);
    match brightness {
        TraceBrightness::Low => 0.12 + 0.68 * share * share,
        TraceBrightness::Normal => 0.35 + 0.65 * share,
        TraceBrightness::High => 0.65 + 0.35 * share.sqrt(),
    }
}

/// The colour a trace point is drawn in for the mean colour `rgb` (encoded in `space`) of the pixels it stands for: their own
/// colour at full brightness (on a dark plot lifted towards white, on a light one held darker); near-greys
/// blend into the theme's text colour `neutral`, so they read on any plot, and every point does with `color` off.
pub(super) fn trace_color(rgb: [u8; 3], space: &ScopeSpace, neutral: Color32, dark: bool, color: bool) -> [u8; 3] {
    // (as the screen shows it: the colour of a pixel of a wide space, in sRGB)
    let rgb = space.to_srgb8(rgb);
    let c = lightcraft_raster::scope::chroma(rgb);
    let [r, g, b] = rgb.map(|v| f32::from(v) / 255.0);
    let top = r.max(g).max(b).max(1e-3);
    let (scale, lift) = if dark { (1.0 / top, 0.25) } else { (0.7 / top, 0.0) };
    let shown = [r, g, b].map(|v| v * scale * (1.0 - lift) + lift);
    let gray = if color { (1.0 - c[0].hypot(c[1]) / 0.06).clamp(0.0, 1.0) } else { 1.0 };
    let mix = |v: f32, n: u8| ((v * (1.0 - gray) + f32::from(n) / 255.0 * gray).clamp(0.0, 1.0) * 255.0).round() as u8;
    [mix(shown[0], neutral.r()), mix(shown[1], neutral.g()), mix(shown[2], neutral.b())]
}

fn density_image(scope: &Vectorscope, look: Look) -> egui::ColorImage {
    let Look { neutral, dark, color, brightness, space } = look;
    let n = scope.size;
    let ln_peak = (1.0 + scope.peak() as f32).ln().max(1e-6);
    let pixels = (0..n * n)
        .map(|i| {
            let (Some(count), Some(rgb)) = (scope.counts.get(i).copied(), scope.mean_color(i)) else {
                return Color32::TRANSPARENT;
            };
            let alpha = opacity((1.0 + count as f32).ln() / ln_peak, brightness);
            let [r, g, b] = trace_color(rgb, &space, neutral, dark, color);
            Color32::from_rgba_unmultiplied(r, g, b, (alpha.clamp(0.0, 1.0) * 255.0) as u8)
        })
        .collect();
    egui::ColorImage { size: [n, n], source_size: vec2(n as f32, n as f32), pixels }
}

/// The colour of the hue at `degrees` on the plot, 0..1 per channel.
fn hue_color_at(degrees: f32) -> [f32; 3] {
    let a = degrees.to_radians();
    let (cb, cr) = (a.cos() * 0.45, a.sin() * 0.45);
    let y = 0.5;
    let r = y + 1.5748 * cr;
    let b = y + 1.8556 * cb;
    let g = (y - 0.2126 * r - 0.0722 * b) / 0.7152;
    [r, g, b].map(|v| v.clamp(0.0, 1.0))
}

/// A 0..1 colour at full brightness, as a paint colour.
fn vivid(c: [f32; 3]) -> Color32 {
    let top = c[0].max(c[1]).max(c[2]).max(1e-3);
    let [r, g, b] = c.map(|v| (v / top * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

#[cfg(test)]
mod tests {
    use lightcraft_raster::scope::hue_degrees;

    use super::*;

    #[test]
    fn red_right_turns_the_points_marker_and_guides_together_in_every_space() {
        let rect = Rect::from_min_size(pos2(32.0, 76.0), vec2(200.0, 200.0));
        for space in crate::state::SCOPE_SPACES {
            let space = space.scope_space();
            let plot = Plot::new(rect, VectorscopeOrientation::RedRight, &space);
            let red = plot.point(Vectorscope::REACH, chroma_in([255, 0, 0], &space));
            assert!(red.x > rect.center().x && (red.y - rect.center().y).abs() < 0.01);
            // Locate a density cell through the texture's actual rotated mesh. Its marker
            // and its spoke must still coincide, even when the point is pinned to the rim.
            let mesh = plot.density_mesh(egui::TextureId::default());
            let vertex = |u, v| mesh.vertices.iter().find(|p| p.uv == pos2(u, v)).unwrap().pos;
            let origin = vertex(0.0, 0.0);
            for c in space.targets() {
                for zoom in VectorscopeSettings::ZOOMS {
                    let reach = Vectorscope::REACH / f32::from(zoom);
                    let [u, v] = Vectorscope::plot_position_within(c, reach);
                    let density = origin + (vertex(1.0, 0.0) - origin) * u + (vertex(0.0, 1.0) - origin) * v;
                    let marker = plot.point(reach, c);
                    let spoke = at_angle(plot, c[1].atan2(c[0]).to_degrees(), marker.distance(rect.center()));
                    assert!(marker.distance(density) < 0.01 && marker.distance(spoke) < 0.01);
                }
            }
        }
    }

    /// Each target sits where its own colour's pixels land, inside the rim.
    #[test]
    fn targets_sit_where_their_colors_land() {
        let plot = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 200.0));
        let img = lightcraft_raster::Rgba8::from_fn(1, 1, |_, _| [255, 0, 0, 255]);
        let scope = Vectorscope::of_srgb8(&img);
        let cell = scope.counts.iter().position(|&c| c > 0).unwrap_or(0);
        let n = scope.size as f32;
        let drawn = pos2(plot.left() + ((cell % scope.size) as f32 + 0.5) / n * 200.0, plot.top() + ((cell / scope.size) as f32 + 0.5) / n * 200.0);
        let target = on_plot(plot, Vectorscope::REACH, chroma_in([255, 0, 0], &ScopeSpace::SRGB));
        assert!(drawn.distance(target) < 2.0, "red's pixels at {drawn:?}, its target at {target:?}");
        assert!(target.distance(plot.center()) <= 100.0, "inside the rim");
    }

    /// The drawn points take their pixels' own colour, brighter than a dark pixel on a dark plot;
    /// the rim's colour at a target's angle is that target's hue; a photo with no pixels draws
    /// nothing.
    #[test]
    fn points_and_rim_take_their_own_hue() {
        let img = lightcraft_raster::Rgba8::from_fn(1, 1, |_, _| [90, 20, 20, 255]);
        let scope = Vectorscope::of_srgb8(&img);
        let cell = scope.counts.iter().position(|&c| c > 0).unwrap_or(0);
        for dark in [true, false] {
            let p = density_image(&scope, look(dark)).pixels[cell];
            assert!(p.r() > p.g() + 40 && p.r() > p.b() + 40, "{dark}: {p:?}");
            if dark {
                assert!(p.r() > 90, "lifted on a dark plot: {p:?}");
            }
        }
        for (rgb, main) in [([255, 0, 0], 0), ([0, 255, 0], 1), ([0, 0, 255], 2)] {
            let rim = hue_color_at(hue_degrees(chroma_in(rgb, &ScopeSpace::SRGB)).unwrap_or(0.0));
            assert!((0..3).all(|k| k == main || rim[main] > rim[k]), "{rgb:?}: {rim:?}");
        }
        let empty = Vectorscope::of_srgb8(&lightcraft_raster::Rgba8::from_fn(0, 0, |_, _| [0; 4]));
        assert!(density_image(&empty, look(true)).pixels.iter().all(|p| *p == Color32::TRANSPARENT));
    }

    fn look(dark: bool) -> Look {
        Look { neutral: Color32::WHITE, dark, color: true, brightness: TraceBrightness::Normal, space: ScopeSpace::SRGB }
    }

    /// With Color off every point takes the neutral tone; each Brightness draws every cell at least
    /// as strongly as the one below it, a sparse cell clearly more.
    #[test]
    fn color_and_brightness_change_how_points_show() {
        let img = lightcraft_raster::Rgba8::from_fn(1, 1, |_, _| [200, 40, 40, 255]);
        let scope = Vectorscope::of_srgb8(&img);
        let cell = scope.counts.iter().position(|&c| c > 0).unwrap_or(0);
        let mono = density_image(&scope, Look { color: false, ..look(true) }).pixels[cell];
        assert!(mono.r() == mono.g() && mono.g() == mono.b(), "{mono:?}");
        let sparse: Vec<f32> = TraceBrightness::ALL.iter().map(|&b| opacity(0.2, b)).collect();
        assert!(sparse.windows(2).all(|w| w[0] < w[1]), "{sparse:?}");
        for share in [0.0, 0.5, 1.0] {
            let at: Vec<f32> = TraceBrightness::ALL.iter().map(|&b| opacity(share, b)).collect();
            assert!(at.windows(2).all(|w| w[0] <= w[1]) && at.iter().all(|a| (0.0..=1.0).contains(a)), "{share}: {at:?}");
        }
    }
}
