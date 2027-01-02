use super::sliders::control;
use super::{
    Align2, Color32, DevelopSettings, Icon, LightcraftApp, Mesh, PARAM_AMOUNTS, ParametricGraph, PhotoId, Point, Pos2, Rect, RichText, Sense, Stroke,
    Tokens, Value, Vertex, controls, json, paint, pos2, text_button_quiet, vec2,
};
use super::{Histogram, Slot};
use crate::panels::detail::{MASK_CURVE_DRAG, host};
use crate::state::InteractionOwner;
use crate::widgets::release_settle::ReleaseSettle;
use craft::theme::TypeRole;
use lightcraft_develop::ToneCurve;
use std::sync::Arc;

// ------------------------------------------------------------------------------ tone curve

/// A 256-point, peak-normalized display profile of the photo histogram.
/// For HDR, only the SDR portion maps to a curve's input (0..1).
fn curve_histogram_profile(h: &lightcraft_raster::Histogram, channel: &str) -> [f32; 256] {
    let source = match channel {
        "red" => &h.r,
        "green" => &h.g,
        "blue" => &h.b,
        _ => &h.luma,
    };
    let bins = h.hdr.map_or(256, |hdr| hdr.from.clamp(2, 256));
    let samples: [f32; 256] = std::array::from_fn(|i| {
        let j = i * (bins - 1) / 255;
        let start = j.saturating_sub(2);
        let end = (j + 3).min(bins);
        let sum: f32 = (start..end).map(|k| source.get(k).copied().unwrap_or(0) as f32).sum();
        sum / (end - start) as f32
    });
    let peak = samples.iter().copied().fold(1.0_f32, f32::max);
    samples.map(|v| (v / peak).sqrt())
}

/// A channel's graph colour: red, green or blue, else the neutral line.
fn channel_color(t: &Tokens, channel: &str) -> Color32 {
    match channel {
        "red" => t.plot_red,
        "green" => t.plot_green,
        "blue" => t.plot_blue,
        _ => t.plot_line,
    }
}

/// Draw the selected curve's input behind its handles. Sampling is asynchronous.
fn draw_curve_histogram(p: &egui::Painter, r: Rect, h: &lightcraft_raster::Histogram, channel: &str, t: &Tokens) {
    let profile = curve_histogram_profile(h, channel);
    let color = match channel {
        "red" | "green" | "blue" => channel_color(t, channel),
        _ => t.plot_fill,
    }
    .gamma_multiply(0.27);
    let mut mesh = Mesh::default();
    for (i, height) in profile.into_iter().enumerate() {
        let x = r.left() + r.width() * i as f32 / 255.0;
        let top = pos2(x, r.bottom() - r.height() * height);
        mesh.vertices.push(Vertex { pos: top, uv: Pos2::ZERO, color });
        mesh.vertices.push(Vertex { pos: pos2(x, r.bottom()), uv: Pos2::ZERO, color });
        if i > 0 {
            let k = i as u32 * 2;
            mesh.indices.extend([k - 2, k - 1, k, k - 1, k + 1, k]);
        }
    }
    p.add(mesh);
}

/// Segments the graph's curve line is drawn with.
pub(crate) const CURVE_SAMPLES: i32 = 96;

/// The closest two points of a point curve may be in x (a fraction of the graph's width). A drag
/// stops there, and no point is added closer than that to one already on the graph: the curve would
/// fall off a cliff between the two.
const POINT_GAP: f64 = 0.01;

/// `pts` with a point added at (`x`, `y`), and where it went; `None` when a point is already within
/// [`POINT_GAP`] of `x` (a click level with a point, above or below it).
fn with_point(pts: &[Point], x: f64, y: f64) -> Option<(usize, Vec<Point>)> {
    if pts.iter().any(|p| (p.x - x).abs() < POINT_GAP) {
        return None;
    }
    let i = pts.iter().position(|p| p.x > x).unwrap_or(pts.len());
    let mut v = pts.to_vec();
    v.insert(i, Point::new(x, y));
    Some((i, v))
}

/// Close a graph drag's `develop` interaction, as one undo step.
///
/// It is closed when the drag ends *or* the pointer comes up without egui reporting `drag_stopped`
/// for this widget (released outside the window, over a popup, or on a frame the widget does not
/// run). A dangling interaction would make every later edit a silent preview — Undo would then
/// appear to do nothing at all. Returns whether the drag is over, so the caller clears its state.
fn commit_interaction(app: &mut LightcraftApp, ui: &egui::Ui, dragging: bool, stopped: bool) -> bool {
    if !drag_ends(ui, dragging, stopped) {
        return false;
    }
    let _ = app.run("develop.endInteraction", json!({}));
    true
}

/// Whether a graph drag ends this frame: egui says so, or the pointer came up without it saying so
/// (see [`commit_interaction`]).
fn drag_ends(ui: &egui::Ui, dragging: bool, stopped: bool) -> bool {
    let released = ui.input(|i| i.pointer.any_released()) || !ui.input(|i| i.pointer.primary_down());
    dragging && (stopped || released)
}

/// What a graph drag keeps in temp data for [`settled_release`]: the history, and what it was
/// taken on, so that it is not put back onto another photo or a curve changed from outside.
#[derive(Clone)]
struct DragSettle<V: Copy> {
    history: ReleaseSettle<V>,
    /// The `develop` interaction the drag began.
    interaction: Option<u64>,
    /// The dragged curve as the drag's own last write left it.
    left: ToneCurve,
}

// for `remove_temp`
impl<V: Copy> Default for DragSettle<V> {
    fn default() -> Self {
        Self { history: ReleaseSettle::default(), interaction: None, left: ToneCurve::default() }
    }
}

fn active_develop(app: &LightcraftApp) -> Option<Arc<DevelopSettings>> {
    app.session.active().and_then(|id| app.session.develop_of(id))
}

/// Begin a graph drag's history for [`settled_release`] at the press, which egui's first dragged
/// frame has usually left already (past the drag threshold).
fn start_drag_settle<V: Copy + Send + Sync + 'static>(app: &LightcraftApp, ui: &egui::Ui, id: egui::Id, press: Pos2, target: CurveTarget) {
    let settle = DragSettle {
        history: ReleaseSettle::<V>::from_press([press.x, press.y]),
        interaction: app.session.interaction_serial(),
        left: active_develop(app).map(|d| target.curve(&d)).unwrap_or_default(),
    };
    ui.data_mut(|d| d.insert_temp(id, settle));
}

/// Drop a graph drag's history, for the rest of the drag, once its interaction has ended (another
/// photo was picked) or the curve is no longer what the drag left. Run before the frame's own write.
fn check_drag_settle<V: Copy + Send + Sync + 'static>(app: &LightcraftApp, ui: &egui::Ui, id: egui::Id, target: CurveTarget) {
    let interaction = app.session.interaction_serial();
    let current = active_develop(app);
    ui.data_mut(|d| {
        if let Some(s) = d.remove_temp::<DragSettle<V>>(id)
            && s.interaction == interaction
            && current.is_some_and(|d| target.curve(&d) == s.left)
        {
            d.insert_temp(id, s);
        }
    });
}

/// Note the curve the drag's own write of this frame left, for [`check_drag_settle`].
fn note_drag_write<V: Copy + Send + Sync + 'static>(app: &LightcraftApp, ui: &egui::Ui, id: egui::Id, target: CurveTarget) {
    let Some(current) = active_develop(app) else { return };
    ui.data_mut(|d| {
        if let Some(mut s) = d.remove_temp::<DragSettle<V>>(id) {
            s.left = target.curve(&current);
            d.insert_temp(id, s);
        }
    });
}

/// Keep one frame of a graph drag (the time, the pointer, the value it set) for [`settled_release`].
fn record_drag_frame<V: Copy + Send + Sync + 'static>(ui: &egui::Ui, id: egui::Id, value: V) {
    let (t, pos) = ui.input(|i| (i.time, i.pointer.latest_pos()));
    if let Some(pos) = pos {
        ui.data_mut(|d| {
            if let Some(mut s) = d.remove_temp::<DragSettle<V>>(id) {
                s.history.push(t, [pos.x, pos.y], value);
                d.insert_temp(id, s);
            }
        });
    }
}

/// The value a graph drag ending this frame should end on instead of its last one, and forget the
/// drag's frames. A rocking finger that lifts rolls back, and its contact point slides for a few
/// frames before the click ends: that motion arrives as drag motion and would land in the undo step.
/// When the pointer rested and then only jerked like that, this is the value from the rest (#4228).
fn settled_release<V: Copy + Send + Sync + 'static>(ui: &egui::Ui, id: egui::Id) -> Option<V> {
    // the release's own frame records nothing, so where it left the pointer is passed on
    let (t, at) = ui.input(|i| (i.time, i.pointer.latest_pos()));
    ui.data_mut(|d| d.remove_temp::<DragSettle<V>>(id)).and_then(|s| s.history.on_release(t, at.map(|p| [p.x, p.y])))
}

/// How close (screen points) to the curve a press counts as grabbing it.
const PARAM_GRAB: f32 = 14.0;

/// The parametric curve's own drag: the graph shows the curve and nothing else, and dragging the
/// line bends the region the pointer is over, with that region's slider following on the same frame.
///
/// The whole gesture runs inside one `develop` interaction, so it is one undo step (Ctrl+Z takes the
/// gesture back, not the last frame of it), and every write goes through `develop.set`, so the
/// slider, the curve and what is drawn are the same state rather than three things kept in step.
fn param_drag(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, resp: &egui::Response, d: &DevelopSettings, model: &ParametricGraph) {
    if r.width() <= 1.0 || r.height() <= 1.0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let to_screen = |x: f64, y: f64| pos2(r.left() + x as f32 * r.width(), r.bottom() - y as f32 * r.height());
    let from_screen_x = |q: Pos2| ((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64;
    // the graph x of a point, and how far it is from the drawn curve (in screen points)
    let near_curve = |q: Pos2| {
        let x = from_screen_x(q);
        to_screen(x, model.at(x)).distance(q)
    };
    let drag_id = egui::Id::unique("curve-param-drag");
    let cursor_id = egui::Id::unique("curve-param-cursor");
    let settle_id = egui::Id::unique("curve-param-settle");
    // (region, x, initial_amount, start_y): the region being dragged, the graph x the drag is anchored
    // at, the region's starting amount, and the starting screen Y position.
    let mut dragged: Option<(usize, f64, f64, f32)> = ui.data(|dd| dd.get_temp::<Option<(usize, f64, f64, f32)>>(drag_id)).flatten();
    let hovered = dragged.is_none() && resp.hover_pos().is_some_and(|q| near_curve(q) <= PARAM_GRAB);
    let mut set: Option<(&'static str, f64)> = None;
    // the press, not where the pointer is once the drag threshold has passed: a press slightly off
    // the line is still a grab, and the pointer has usually left that spot by the time it starts
    let press = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
    if dragged.is_some() {
        check_drag_settle::<f64>(app, ui, settle_id, CurveTarget::Photo);
    }
    if resp.drag_started()
        && let Some(q) = press
        && near_curve(q) <= PARAM_GRAB
    {
        let x = from_screen_x(q);
        let _ = app.run("develop.beginInteraction", json!({"label": "Parametric Curve"}));
        let region = model.region_at(x);
        let initial_amount = model.amount(region);
        let start_pos = to_screen(x, model.at(x));
        dragged = Some((region, x, initial_amount, start_pos.y));
        ui.data_mut(|dd| dd.insert_temp(cursor_id, start_pos));
        start_drag_settle::<f64>(app, ui, settle_id, q, CurveTarget::Photo);
    }
    if let Some((region, x, initial_amount, start_y)) = dragged
        && resp.dragged()
    {
        // Follow the pointer's motion from where the curve was grabbed, so the press itself moves
        // nothing and the line tracks the hand. ⌥ = a tenth of the motion, as the point curve does.
        let alt = ui.input(|i| i.modifiers.alt);
        let dd = ui.input(|i| i.pointer.delta());
        let step = if alt { vec2(dd.x * 0.1, dd.y * 0.1) } else { vec2(dd.x, dd.y) };
        let cursor = ui.data(|d| d.get_temp::<Pos2>(cursor_id)).unwrap_or(pos2(0.0, start_y)) + step;
        ui.data_mut(|d| d.insert_temp(cursor_id, cursor));
        let delta_y = start_y - cursor.y;
        let delta_level = (delta_y / r.height()) as f64;
        let new_amount = model.dragged_amount(region, x, initial_amount, delta_level);
        if let Some(&id) = PARAM_AMOUNTS.get(region) {
            set = Some((id, new_amount));
        }
        record_drag_frame(ui, settle_id, new_amount);
    }
    let dropped = resp.drag_stopped();
    // the release's own frame moves nothing (egui no longer reports it dragged), so `set` is empty here
    if drag_ends(ui, dragged.is_some(), dropped)
        && let Some((region, ..)) = dragged
        && let Some(v) = settled_release::<f64>(ui, settle_id)
        && let Some(&id) = PARAM_AMOUNTS.get(region)
    {
        set = Some((id, v));
    }
    if let Some((id, v)) = set {
        let _ = app.run("develop.set", json!({"control": id, "value": v}));
        note_drag_write::<f64>(app, ui, settle_id, CurveTarget::Photo);
    }
    if commit_interaction(app, ui, dragged.is_some(), dropped) {
        dragged = None;
        ui.data_mut(|d| {
            d.remove::<Pos2>(cursor_id);
            d.remove::<Option<(usize, f64, f64, f32)>>(drag_id);
        });
    }
    ui.data_mut(|dd| dd.insert_temp(drag_id, dragged));
    if dragged.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    // the region under the pointer (or the one in hand), named as its slider below reads it
    let shown = dragged.map(|(region, ..)| region).or_else(|| hovered.then(|| resp.hover_pos()).flatten().map(|q| model.region_at(from_screen_x(q))));
    if let Some(region) = shown
        && let Some(&id) = PARAM_AMOUNTS.get(region)
        && let Some(v) = set.and_then(|(s_id, v)| (s_id == id).then_some(v)).or_else(|| controls::get(d, id))
    {
        let name = controls::find(id).map_or("", |s| s.label);
        ui.painter().text(r.left_top() + vec2(6.0, 4.0), Align2::LEFT_TOP, format!("{name} {v:.0}"), Tokens::role(ui, TypeRole::Caption), t.text_dim);
    }
}

/// Request a small diagnostic of the whole crop. Never fall back to output pixels or to another
/// photo/edit/channel while this request is pending, even when a late completion has just landed.
fn curve_input_histogram(app: &mut LightcraftApp, id: PhotoId, channel: &str) -> Option<Histogram> {
    use lightcraft_engine::pipeline::curve_input::{CurveInput, EDGE};
    let input = match channel {
        "master" => CurveInput::Master,
        "red" => CurveInput::Red,
        "green" => CurveInput::Green,
        "blue" => CurveInput::Blue,
        "parametric" => CurveInput::Parametric,
        _ => CurveInput::Master,
    };
    let job =
        app.session.thumb_job(id, EDGE)?.with_hidden_grading(app.ui.grading_hidden_for(id)).with_proof(app.ui.soft_proof.then_some(app.ui.proof));
    let job = app.renderer.curve_input_job(job, input);
    let job = app.renderer.job_for(Slot::CurveHistogram, job);
    let key = job.key;
    app.renderer.request(Slot::CurveHistogram, job, 90);
    app.renderer.curve_histogram.as_ref().filter(|h| h.0 == id && h.1 == key).map(|h| h.2.clone())
}

/// Show sampling status in every layout pass, but request work and publish accessibility only live.
fn show_curve_input_histogram(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, ch: &str, live: bool, t: &Tokens) -> Option<Histogram> {
    let input_histogram = if live { curve_input_histogram(app, id, ch) } else { None };
    let status = if input_histogram.is_some() {
        "Sampled input"
    } else if app.renderer.failure_of(Slot::CurveHistogram, id).is_some() && !app.renderer.is_pending(Slot::CurveHistogram) {
        "Input histogram unavailable"
    } else {
        "Loading input histogram..."
    };
    let label = ui
        .horizontal(|ui| {
            ui.add_space(crate::widgets::PANEL_LEFT);
            ui.label(RichText::new(crate::i18n::tr(status)).font(Tokens::role(ui, TypeRole::Caption)).color(t.text_label))
        })
        .inner;
    if live {
        crate::widgets::register_response("curve:inputHistogram", label.rect, &label);
        crate::widgets::announce_live(&label);
        label.on_hover_text(crate::i18n::tr("Sampled tones entering the selected curve, across the whole crop. Parametric comes first, then Point, then Red, Green and Blue. Point and Parametric show a luminance summary. HDR edits use the SDR preview rendition."));
    }
    input_histogram
}

/// Whose point curves a curve editor edits: the photo's Tone Curve, or one mask's local Curve (the
/// same editor without the parametric curve, Refine Saturation, the targeted adjustment and the
/// sampled input histogram; the curve commands take the mask's id as `mask`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CurveTarget {
    Photo,
    Mask(u32),
}

impl CurveTarget {
    /// The name of one of the editor's widgets: `curve…` for the Tone Curve, `maskCurve…` for a mask's.
    fn widget(self, suffix: &str) -> String {
        match self {
            CurveTarget::Photo => format!("curve{suffix}"),
            CurveTarget::Mask(_) => format!("maskCurve{suffix}"),
        }
    }
    /// Command parameters `p` for this target (`mask` added for a mask's curve).
    fn params(self, mut p: Value) -> Value {
        if let (CurveTarget::Mask(m), Some(o)) = (self, p.as_object_mut()) {
            o.insert("mask".into(), json!(m));
        }
        p
    }
    /// The point curves this target edits in `d` (a mask that is gone has none).
    fn points(self, d: &DevelopSettings) -> lightcraft_develop::PointCurves {
        match self {
            CurveTarget::Photo => d.curve.points(),
            CurveTarget::Mask(m) => d.masks.iter().find(|x| x.id == m).map(|x| x.curve.clone()).unwrap_or_default(),
        }
    }
    /// The curve this target edits in `d`, for telling whether something else changed it: a mask has point curves only.
    fn curve(self, d: &DevelopSettings) -> ToneCurve {
        match self {
            CurveTarget::Photo => d.curve.clone(),
            CurveTarget::Mask(_) => {
                let lightcraft_develop::PointCurves { master, red, green, blue } = self.points(d);
                ToneCurve { master, red, green, blue, ..Default::default() }
            }
        }
    }
    /// Whose widgets and drags the editor's are: another mask's (or the same id's on another photo) are other ones.
    fn key(self, app: &LightcraftApp, photo: PhotoId) -> Option<(u64, u64, u32)> {
        match self {
            CurveTarget::Photo => None,
            CurveTarget::Mask(mask) => Some((app.session.library_generation(), photo.0, mask)),
        }
    }
    /// Whether a point drag of channel `ch` remembered for this target goes on. A mask's belongs to the interaction it
    /// began, on that mask, and is noted as `shown` by a live pass (see [`frame_begin`]).
    fn resume_drag(self, app: &mut LightcraftApp, ch: &str, shown: bool) -> bool {
        let CurveTarget::Mask(mask) = self else { return true };
        let Some(drag) = app.ui.mask_curve_drag.as_mut().filter(|d| d.mask == mask && d.channel == ch && d.owner.is_live(&app.session)) else {
            return false;
        };
        drag.seen |= shown;
        true
    }
    /// Note a point drag of a mask's curve that has just begun its interaction. It hides the mask overlay, as the
    /// mask's sliders do (`detail::adjusting`).
    fn note_drag(self, app: &mut LightcraftApp, ch: &str) {
        let (CurveTarget::Mask(mask), Some(interaction)) = (self, app.session.interaction.as_ref()) else { return };
        app.ui.mask_curve_drag = Some(MaskCurveDrag { mask, channel: ch.into(), owner: InteractionOwner::of(interaction), seen: true });
        app.ui.dragging_control = Some(MASK_CURVE_DRAG.into());
    }
    /// The channels the editor offers: a mask has no parametric curve.
    fn channels(self) -> &'static [&'static str] {
        const ALL: &[&str] = &["parametric", "master", "red", "green", "blue"];
        match self {
            CurveTarget::Photo => ALL,
            CurveTarget::Mask(_) => &lightcraft_develop::PointCurves::CHANNELS,
        }
    }
    /// The channel shown: the Tone Curve's and the masks' are remembered apart.
    fn channel(self, app: &LightcraftApp) -> String {
        match self {
            CurveTarget::Photo => app.ui.curve_channel.clone(),
            CurveTarget::Mask(_) => app.ui.mask_curve_channel.clone(),
        }
    }
    fn set_channel(self, app: &mut LightcraftApp, ch: &str) {
        match self {
            CurveTarget::Photo => app.ui.curve_channel = ch.into(),
            CurveTarget::Mask(_) => app.ui.mask_curve_channel = ch.into(),
        }
    }
    /// The graph's name and the undo label of a drag.
    fn label(self) -> &'static str {
        match self {
            CurveTarget::Photo => "Tone Curve",
            CurveTarget::Mask(_) => "Mask Curve",
        }
    }
}

/// The point drag under way in a mask's Curve ([`crate::state::UiState::mask_curve_drag`]): the mask and channel it
/// began on and the engine interaction it opened. The panel shows the selected mask, so a drag that outlives the
/// selection, the panel or the photo must not go on in whatever the editor shows next.
#[derive(Clone, Debug)]
pub struct MaskCurveDrag {
    mask: u32,
    channel: String,
    owner: InteractionOwner,
    /// The editor showed this drag since the last frame began.
    seen: bool,
}

impl crate::state::UiState {
    /// Forget a mask's curve drag; the overlay it hid comes back.
    fn forget_mask_curve_drag(&mut self) {
        self.mask_curve_drag = None;
        if self.dragging_control.as_deref() == Some(MASK_CURVE_DRAG) {
            self.dragging_control = None;
        }
    }
}

impl LightcraftApp {
    /// End a mask's curve drag whose mask is no longer the selected one, keeping what it did as one undo step. Run
    /// after every command, so the drag's next move can't land on the mask or photo just picked.
    pub(crate) fn end_stale_mask_curve_drag(&mut self) {
        if self.ui.mask_curve_drag.as_ref().is_some_and(|d| self.session.active_mask != Some(d.mask) || !d.owner.is_live(&self.session)) {
            self.end_mask_curve_drag();
        }
    }

    fn end_mask_curve_drag(&mut self) {
        let Some(drag) = self.ui.mask_curve_drag.take() else { return };
        self.ui.forget_mask_curve_drag();
        // (an interaction that replaced the drag's own is not this drag's to end)
        if drag.owner.is_live(&self.session) {
            let _ = self.run("develop.endInteraction", json!({"interaction": self.session.interaction_serial()}));
        }
    }
}

/// Once a frame, before the panels: end a mask's curve drag the last frame did not show (the panel closed, the group
/// folded, another channel or mask shown). Its release would otherwise never be seen, and the interaction left open.
pub(crate) fn frame_begin(app: &mut LightcraftApp) {
    let shown = app.ui.mask_curve_drag.as_mut().is_none_or(|drag| std::mem::take(&mut drag.seen));
    if !shown {
        app.end_mask_curve_drag();
    }
    app.end_stale_mask_curve_drag();
}

/// The Tone Curve editor (`CurveTarget::Photo`) or a mask's local Curve editor.
pub(crate) fn curve_editor(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, target: CurveTarget) {
    let t = Tokens::get(ui.ctx());
    let photo = target == CurveTarget::Photo;
    if !photo && !lightcraft_develop::PointCurves::CHANNELS.contains(&target.channel(app).as_str()) {
        target.set_channel(app, "master");
    }
    let key = target.key(app, id);
    // channel selector
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal(|ui| {
            for &ch in target.channels() {
                let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                let sel = target.channel(app) == ch;
                let name = match ch {
                    "parametric" => "Parametric curve",
                    "master" => "Point curve",
                    "red" => "Red channel",
                    "green" => "Green channel",
                    _ => "Blue channel",
                };
                // The framework senses the channel (click, double-click, keyboard, focus ring, its node); the
                // panel paints its face.
                let out = host::live(ui).then(|| {
                    host::target(
                        ui,
                        (target.widget("-channel"), key, ch),
                        r,
                        host::Target::new(format!("{} {ch}", crate::i18n::tr("Curve channel")))
                            .tooltip(crate::i18n::tr_format!("{name} — double-click to reset it", name = name))
                            .selected(sel),
                    )
                });
                if let Some(out) = &out {
                    crate::widgets::register_response(target.widget(&format!("Channel:{ch}")), r, &out.response);
                }
                if ch == "parametric" {
                    paint(ui.painter(), r.shrink(4.0), Icon::Curve, if sel { t.text } else { t.icon });
                } else {
                    let c = channel_color(&t, ch);
                    ui.painter().circle_stroke(r.center(), 7.0, Stroke::new(2.0, c));
                    if sel {
                        ui.painter().circle_filled(r.center(), 3.5, c);
                    }
                }
                if sel {
                    ui.painter().line_segment([r.left_bottom() + vec2(4.0, 1.0), r.right_bottom() + vec2(-4.0, 1.0)], Stroke::new(2.0, t.text));
                }
                if let Some(out) = out {
                    if out.double_clicked() {
                        target.set_channel(app, ch);
                        let _ = app.run("curve.reset", target.params(json!({"channel": ch})));
                    } else if out.clicked() {
                        target.set_channel(app, ch);
                    }
                }
            }
            if photo {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tat_button(app, ui, "tat:curve", "Targeted adjustment: drag up/down on the photo to adjust the curve there");
                });
            }
        });
    });
    let ch = target.channel(app);
    let live = host::live(ui);
    // (the sampled input is the photo's Tone Curve's: a mask's curve comes after it)
    let input_histogram = if photo { show_curve_input_histogram(app, ui, id, &ch, live, &t) } else { None };
    let w = ui.available_width();
    let side = (w - 48.0).max(80.0);
    let (outer, _) = ui.allocate_exact_size(vec2(w, side + 12.0), Sense::hover());
    let r = Rect::from_min_size(pos2(outer.left() + 24.0, outer.top() + 6.0), vec2(side, side));
    // The graph is painted by the panel; the framework senses it (press, drag, double-click, its node) and owns its
    // context menu. A measuring run senses nothing.
    let out = live.then(|| host::target(ui, (target.widget(""), key, &ch), r, host::Target::new(crate::i18n::tr(target.label())).drag()));
    let resp = out.as_ref().map_or_else(|| ui.response(), |out| out.response.clone());
    let double_clicked = out.as_ref().is_some_and(host::HostOutput::double_clicked);
    // the release of a drag (the framework's response reports no drag_stopped on that pass)
    let drag_ended = resp.drag_stopped() || out.as_ref().is_some_and(host::HostOutput::drag_ended);
    if let Some(out) = &out {
        crate::widgets::register_response(target.widget(""), r, &out.response);
        host::context_menu(ui, &out.response, crate::i18n::tr(target.label()), |ui| curve_reset_menu(app, ui, &ch, target));
    }
    let p = ui.painter();
    p.rect_filled(r, 2.0, t.canvas);
    if let Some(hist) = input_histogram {
        draw_curve_histogram(p, r, &hist, &ch, &t);
    }
    for i in 1..4 {
        let f = i as f32 / 4.0;
        p.line_segment([pos2(r.left() + r.width() * f, r.top()), pos2(r.left() + r.width() * f, r.bottom())], Stroke::new(1.0, t.plot_grid));
        p.line_segment([pos2(r.left(), r.top() + r.height() * f), pos2(r.right(), r.top() + r.height() * f)], Stroke::new(1.0, t.plot_grid));
    }
    p.line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.0, t.plot_mark.gamma_multiply(0.5)));
    let to_screen = |x: f64, y: f64| pos2(r.left() + x as f32 * r.width(), r.bottom() - y as f32 * r.height());
    let from_screen = |q: Pos2| (((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64, ((r.bottom() - q.y) / r.height()).clamp(0.0, 1.0) as f64);
    if ch == "parametric" && photo {
        // The Effective curve: the one the renderer builds from the four region sliders for this
        // process (the fitted regions under V18 at the default splits), sampled here and rebuilt every
        // frame. The graph holds no state of its own, so a slider moved by hand, a Reset or an Undo
        // redraws it from the settings in the same frame it changes.
        let model = ParametricGraph::new(d);
        let pts: Vec<Pos2> =
            (0..=CURVE_SAMPLES).map(|i| to_screen(i as f64 / CURVE_SAMPLES as f64, model.at(i as f64 / CURVE_SAMPLES as f64))).collect();
        p.add(egui::Shape::line(pts, Stroke::new(2.0, t.plot_line)));
        param_drag(app, ui, r, &resp, d, &model);
        curve_footer(app, ui, d, target);
        for &c in PARAM_AMOUNTS.iter().rev() {
            control(app, ui, d, c, true);
        }
        control(app, ui, d, "curve.refineSaturation", true);
        return;
    }
    let curves = target.points(d);
    let pts_of = |c: &lightcraft_develop::PointCurves| -> Vec<Point> {
        let v = c.channel(&ch).map_or(&c.master, |v| v);
        // in the order the curve is drawn (points from a sidecar, a preset or an agent can come
        // unsorted or not finite): the drag below keeps each point between its neighbours
        let mut v: Vec<Point> = v.iter().copied().filter(|q| q.x.is_finite() && q.y.is_finite()).collect();
        v.sort_by(|a, b| a.x.total_cmp(&b.x));
        if v.len() < 2 { vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)] } else { v }
    };
    let pts = pts_of(&curves);
    let curve = lightcraft_color::spline::MonotoneCurve::new(&pts.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>());
    let color = channel_color(&t, &ch);
    let line: Vec<Pos2> = (0..=96).map(|i| to_screen(i as f64 / 96.0, curve.eval(i as f64 / 96.0).clamp(0.0, 1.0))).collect();
    p.add(egui::Shape::line(line, Stroke::new(2.0, color)));
    // interaction: drag a point (both axes, between its neighbours; ⌥ = fine), drag empty space to add and
    // drag a new point, click empty space to add, double-click a point to delete it
    let drag_id = egui::Id::unique(("curve-drag", key, &ch));
    let settle_id = egui::Id::unique(("curve-settle", key, &ch));
    // the point drag under way (stored as an `Option`, so a stale value can be cleared); a mask's lasts no longer than
    // the interaction it began
    let mut drag: Option<PointDrag> =
        ui.data(|dd| dd.get_temp::<Option<PointDrag>>(drag_id)).flatten().filter(|_| target.resume_drag(app, &ch, live));
    let dragging = drag.map(|d| d.i);
    let nearest = |q: Pos2| pts.iter().enumerate().map(|(i, p)| (i, to_screen(p.x, p.y).distance(q))).min_by(|a, b| a.1.total_cmp(&b.1));
    let hovered = resp.hover_pos().and_then(nearest).filter(|(_, dist)| *dist < 10.0).map(|(i, _)| i);
    draw_points(ui, r, &pts, dragging, hovered, color);
    if dragging.is_some() {
        check_drag_settle::<Point>(app, ui, settle_id, target);
    }
    let mut new_pts = None;
    if double_clicked
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((i, dist)) = nearest(q)
        && dist < 10.0
        && i != 0
        && i != pts.len() - 1
    {
        let mut v = pts.clone();
        v.remove(i);
        new_pts = Some(v);
    } else if live
        && resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        // pick the point under the press, not where the pointer is once the drag threshold passed
        let (x, y) = from_screen(q);
        let grabbed = match nearest(q) {
            Some((i, dist)) if dist < 10.0 => PointDrag::of(&pts, i).map(|d| (d, None)),
            _ => with_point(&pts, x, y).and_then(|(i, v)| PointDrag::of(&v, i).map(|d| (d, Some(v)))),
        };
        // a press that grabs nothing and may add nothing starts no interaction (it would never be closed)
        if let Some((point, added)) = grabbed {
            let _ = app.run("develop.beginInteraction", json!({"label": target.label()}));
            target.note_drag(app, &ch);
            start_drag_settle::<Point>(app, ui, settle_id, q, target);
            drag = Some(point);
            new_pts = added;
        }
    } else if resp.dragged()
        && let (Some(point), Some(q)) = (drag.as_mut(), resp.interact_pointer_pos())
    {
        // ⌥-drag = fine adjustment, as in Lightroom: the point moves a tenth of the pointer's
        // motion (relative to where it is, so pressing ⌥ mid-drag doesn't make it jump)
        let fine = ui.input(|i| i.modifiers.alt);
        let (x, y) = match pts.get(point.i) {
            Some(cur) if fine => {
                let dd = ui.input(|i| i.pointer.delta());
                ((cur.x + (dd.x / r.width()) as f64 * 0.1).clamp(0.0, 1.0), (cur.y - (dd.y / r.height()) as f64 * 0.1).clamp(0.0, 1.0))
            }
            _ => from_screen(q),
        };
        new_pts = with_moved(&pts, point, x, y);
        if let Some(&moved) = new_pts.as_ref().and_then(|v| v.get(point.i)) {
            record_drag_frame(ui, settle_id, moved);
        }
    } else if live
        && resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && nearest(q).is_none_or(|(_, dist)| dist >= 10.0)
    {
        // the new point goes on the curve at the clicked x, as in Lightroom Classic: adding a
        // point doesn't change the curve until it is dragged
        let (x, _) = from_screen(q);
        let y = curve.eval(x).clamp(0.0, 1.0);
        new_pts = with_point(&pts, x, y).map(|(_, v)| v);
    }
    if let Some(v) = settled_point_release(ui, settle_id, &pts, drag.map(|d| d.i), drag_ended) {
        new_pts = Some(v);
    }
    if let Some(v) = new_pts {
        let arr: Vec<[f64; 2]> = v.iter().map(|p| [p.x, p.y]).collect();
        let _ = app.run("develop.curve", target.params(json!({"channel": ch, "points": arr})));
        note_drag_write::<Point>(app, ui, settle_id, target);
    }
    // the drag is over when egui says so, or when the pointer comes up without it saying so (a
    // release outside the window would otherwise leave the interaction open, and every later edit a
    // silent preview that Undo cannot take back)
    if commit_interaction(app, ui, drag.is_some(), drag_ended) {
        drag = None;
        app.ui.forget_mask_curve_drag();
    }
    ui.data_mut(|dd| dd.insert_temp(drag_id, drag));
    curve_footer(app, ui, d, target);
    if photo {
        control(app, ui, d, "curve.refineSaturation", true);
    }
}

/// Draw a point curve's points, the dragged or hovered one larger, with the pointer's shape and the dragged point's
/// readout.
fn draw_points(ui: &egui::Ui, r: Rect, pts: &[Point], dragging: Option<usize>, hovered: Option<usize>, color: Color32) {
    let (t, p) = (Tokens::get(ui.ctx()), ui.painter());
    if dragging.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    for (i, q) in pts.iter().enumerate() {
        let c = pos2(r.left() + q.x as f32 * r.width(), r.bottom() - q.y as f32 * r.height());
        if dragging == Some(i) || (dragging.is_none() && hovered == Some(i)) {
            p.circle_filled(c, 5.5, color);
            p.circle_stroke(c, 5.5, Stroke::new(1.0, t.canvas));
        } else {
            p.circle_filled(c, 4.0, color);
        }
    }
    // input / output readout of the point being dragged (0–255 like the histogram)
    if let Some(q) = dragging.and_then(|i| pts.get(i)) {
        p.text(
            r.left_top() + vec2(6.0, 4.0),
            Align2::LEFT_TOP,
            format!("{} / {}", (q.x * 255.0).round(), (q.y * 255.0).round()),
            Tokens::role(ui, TypeRole::Caption),
            t.text_dim,
        );
    }
}

/// [`settled_release`] for a point drag ending this frame: `pts` with the dragged point back where
/// the rest left it, or `None` to keep them as they are. `stopped` is the same end-of-drag signal
/// the caller commits the interaction with, so the two decide alike.
fn settled_point_release(ui: &egui::Ui, id: egui::Id, pts: &[Point], dragging: Option<usize>, stopped: bool) -> Option<Vec<Point>> {
    let i = dragging.filter(|_| drag_ends(ui, true, stopped))?;
    let rested = settled_release::<Point>(ui, id)?;
    let mut v = pts.to_vec();
    *v.get_mut(i)? = rested;
    Some(v)
}

/// The row under the curve graph: point-curve presets and reset every curve.
fn curve_footer(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, target: CurveTarget) {
    use lightcraft_engine::cmd::curves::{all_presets, matching_points_preset};
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Point Curve")).font(Tokens::role(ui, TypeRole::Label)).color(t.text_label));
            let current = matching_points_preset(&app.session, &target.points(d));
            let builtin = current.as_ref().is_none_or(|name| all_presets(&app.session).iter().any(|p| p.builtin && &p.name == name));
            let label = crate::i18n::builtin_label(current.as_deref().unwrap_or("Custom"), builtin);
            use craft::ui::contract::Show as _;
            let face = craft::ui::buttons::Button::new(crate::i18n::tr("Point Curve preset"))
                .painted(label.to_owned())
                .id_salt(target.widget("Preset"))
                .show(ui);
            let activated = face.clicked();
            let r = face.response;
            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                crate::widgets::register_response(format!("dropdown:{}", target.widget("Preset")), r.rect, &r);
            }
            let active = ui.is_enabled() && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
            // Keep traversal, contextual actions and dismissal in the same SDK menu system.
            // A framework-owned opener is reachable from other SDK controls before the menu is open.
            use craft::ui::contract::overlay::Trigger;
            use craft::ui::contract::{Props as _, ShowContainer as _};
            use craft::ui::menu::Menu;
            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                // Use the button's SDK activation, not the external pointer-only press trigger.
                // Forget the open state after the panel stops drawing, as in Presets options.
                let pass = ui.ctx().cumulative_pass_nr();
                let slot = r.id.with("menu-open");
                let mut open = ui
                    .data(|d| d.get_temp::<(u64, bool)>(slot))
                    .filter(|(last, _)| *last == pass || last.saturating_add(1) == pass)
                    .is_some_and(|(_, open)| open);
                if active && activated {
                    open = !open;
                }
                Menu::new(crate::i18n::tr("Point Curve"))
                    .id_salt(target.widget("-preset-menu"))
                    .tab_exits()
                    .opened_by(&r, Trigger::Manual)
                    .open(craft::ui::contract::Bind::bound(&mut open))
                    .show(ui, |ui, _| {
                        ui.set_min_width(180.0);
                        let presets = all_presets(&app.session);
                        let mut user_seen = false;
                        for p in &presets {
                            if !p.builtin && !user_seen {
                                user_seen = true;
                                crate::widgets::menu_divider(ui);
                            }
                            let id = target.widget(&format!("Preset:{}", p.name));
                            let (r, ran) = preset_item(
                                ui,
                                &id,
                                crate::i18n::builtin_label(&p.name, p.builtin),
                                Some(current.as_deref() == Some(p.name.as_str())),
                                active,
                                true,
                            );
                            if ran {
                                let _ = app.run("curve.applyPreset", target.params(json!({"name": p.name})));
                            }
                            if active && !p.builtin && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                                Menu::context(crate::i18n::tr("Delete Preset"), &r).id_salt(("curve-preset-context", &p.name)).show(ui, |ui, _| {
                                    if preset_item(
                                        ui,
                                        &target.widget(&format!("PresetDelete:{}", p.name)),
                                        crate::i18n::tr("Delete Preset"),
                                        None,
                                        active,
                                        true,
                                    )
                                    .1
                                    {
                                        let _ = app.run("curve.deletePreset", json!({"name":p.name}));
                                    }
                                });
                            }
                        }
                        crate::widgets::menu_divider(ui);
                        let shaped = current.as_deref() != Some("Linear");
                        if preset_item(ui, &target.widget("PresetMenu:save"), crate::i18n::tr("Save Point Curve…"), None, active, shaped).1 {
                            crate::panels::dialogs::prompt(
                                app,
                                "Save Point Curve Preset",
                                "Preset name",
                                "",
                                "curve.savePreset",
                                target.params(json!({})),
                                "name",
                            );
                        }
                        if preset_item(
                            ui,
                            &target.widget("PresetMenu:import"),
                            crate::i18n::tr("Import Presets…"),
                            None,
                            active,
                            app.services.pick_curve_preset_files.is_some(),
                        )
                        .1
                        {
                            let _ = app.run("file.importCurvePresets", json!({}));
                        }
                        let can_export = app.services.save_curve_preset_file.is_some() && !app.session.curve_presets.is_empty();
                        if preset_item(ui, &target.widget("PresetMenu:export"), crate::i18n::tr("Export Presets…"), None, active, can_export).1 {
                            let _ = app.run("file.exportCurvePresets", json!({}));
                        }
                        if presets.iter().any(|p| !p.builtin) {
                            ui.label(
                                RichText::new(crate::i18n::tr("Right-click a preset to delete it"))
                                    .font(Tokens::role(ui, TypeRole::Caption))
                                    .color(t.text_dim),
                            );
                        }
                    });
                ui.data_mut(|d| {
                    if open {
                        d.insert_temp(slot, (pass, true));
                    } else {
                        d.remove::<(u64, bool)>(slot);
                    }
                });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tip = match target {
                    CurveTarget::Photo => {
                        "Reset all curves: point curves (all channels) and parametric (double-click a channel to reset only that one)"
                    }
                    CurveTarget::Mask(_) => "Reset the mask's curve, all channels (double-click a channel to reset only that one)",
                };
                let r = text_button_quiet(ui, &target.widget("Reset"), crate::i18n::tr("Reset"), false).on_hover_text(crate::i18n::tr(tip));
                if r.clicked() {
                    let _ = app.run("curve.reset", target.params(json!({"channel": "all"})));
                }
            });
        });
    });
}

/// A drag of a point of a point curve: which point, the x it began at and the x of the neighbours it began between
/// (`None`: no point on that side).
#[derive(Clone, Copy)]
struct PointDrag {
    i: usize,
    from: f64,
    neighbours: [Option<f64>; 2],
}

impl PointDrag {
    /// A drag beginning at point `i` of `pts` (in x order); `None` when there is no point `i`.
    fn of(pts: &[Point], i: usize) -> Option<PointDrag> {
        let from = pts.get(i)?.x;
        let neighbours = [i.checked_sub(1).and_then(|j| pts.get(j)), pts.get(i + 1)].map(|p| p.map(|p| p.x));
        Some(PointDrag { i, from, neighbours })
    }
}

/// `pts` with the dragged point moved to (`x`, `y`), kept [`POINT_GAP`] clear of its neighbours, or no closer to one
/// than it began where the points (from a file) were already closer; `None` when the point is no longer there. If the
/// neighbours are not the ones the drag began between (an agent's `develop.curve` during the drag), the drag first
/// begins again from where the point is now: the x it began at says nothing about the new ones.
fn with_moved(pts: &[Point], drag: &mut PointDrag, mut x: f64, y: f64) -> Option<Vec<Point>> {
    let now = PointDrag::of(pts, drag.i)?;
    if now.neighbours != drag.neighbours {
        *drag = now;
    }
    // (a neighbour already closer than the gap doesn't push the point away: a drag up or down leaves it at its x.
    // `from` is between the neighbours, so the point can't pass either of them)
    let [left, right] = drag.neighbours;
    if let Some(left) = left {
        x = x.max((left + POINT_GAP).min(drag.from));
    }
    if let Some(right) = right {
        x = x.min((right - POINT_GAP).max(drag.from));
    }
    let mut v = pts.to_vec();
    v[drag.i] = Point::new(x, y);
    Some(v)
}

/// Render one SDK row inside the Point Curve menu. Its real response also owns secondary-click deletion.
fn preset_item(ui: &mut egui::Ui, id: &str, label: &str, checked: Option<bool>, parent_active: bool, enabled: bool) -> (egui::Response, bool) {
    use craft::ui::contract::{Props as _, Show as _};
    let ordinary = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let mut item = craft::ui::menu::MenuItem::new(label.to_owned()).id_salt(("curve-preset-menu", id)).enabled(parent_active && enabled);
    if let Some(selected) = checked {
        item = item.entry_checked(selected);
    }
    let out = ui.add_enabled_ui(parent_active && enabled, |ui| item.show(ui)).inner;
    if parent_active && ordinary {
        crate::widgets::register_response(id, out.response.rect, &out.response);
    }
    (out.response, parent_active && ordinary && enabled && ui.is_enabled() && out.ran)
}

/// Right-click menu of the curve graph.
fn curve_reset_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, ch: &str, target: CurveTarget) {
    let label = if ch == "parametric" {
        crate::i18n::tr("Reset Parametric Curve").to_string()
    } else {
        crate::i18n::tr_format!("Reset {} Channel", crate::i18n::tr(channel_label(ch)))
    };
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::MenuItem;

    let item = |ui: &mut egui::Ui, id: &str, label: String| {
        let shown = MenuItem::new(label).id_salt(("curve-reset-menu", id)).show(ui);
        // SDK measurement renders these rows too: it may neither publish invisible automation targets nor
        // dispatch a reset.
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        if real {
            crate::widgets::register_response(id, shown.response.rect, &shown.response);
        }
        real && shown.ran
    };
    if item(ui, &target.widget("Menu:resetChannel"), label) {
        let _ = app.run("curve.reset", target.params(json!({"channel": ch})));
    }
    if item(ui, &target.widget("Menu:resetAll"), crate::i18n::tr("Reset All Curves").to_string()) {
        let _ = app.run("curve.reset", target.params(json!({"channel": "all"})));
    }
}

fn channel_label(ch: &str) -> &'static str {
    match ch {
        "red" => "Red",
        "green" => "Green",
        "blue" => "Blue",
        _ => "RGB",
    }
}

/// Toggle for a targeted-adjustment tool (`tool` = `tat:<target>`).
fn tat_button(app: &mut LightcraftApp, ui: &mut egui::Ui, tool: &str, tip: &str) {
    let active = app.ui.tool == tool;
    let id = tool.replace(':', "-");
    if crate::widgets::icon_button(ui, &id, Icon::Target, vec2(26.0, 26.0), active, true, tip).clicked() {
        set_tat(app, ui.ctx(), tool, active);
    }
}

/// Turn targeted-adjustment tool `tool` off (`active`) or on. Turning it on says how to use and
/// leave it: while it is on, dragging on the photo adjusts instead of zooming or panning, which is
/// easy to miss when the button looks like a tab.
pub(super) fn set_tat(app: &mut LightcraftApp, ctx: &egui::Context, tool: &str, active: bool) {
    if active {
        app.ui.tool.clear();
    } else {
        app.ui.tool = tool.to_string();
        app.toast(ctx, crate::i18n::tr("Targeted adjustment on: drag up or down on the photo · Esc to stop"));
    }
}

#[cfg(test)]
mod curve_histogram_tests {
    use super::*;

    #[test]
    fn curve_backdrop_tracks_luma_and_selected_channel() {
        let img = lightcraft_raster::Rgba8::from_fn(64, 32, |x, _| if x < 32 { [32, 100, 32, 255] } else { [224, 100, 224, 255] });
        let h = lightcraft_raster::Histogram::of_srgb8(&img);
        let red = curve_histogram_profile(&h, "red");
        let green = curve_histogram_profile(&h, "green");
        let luma = curve_histogram_profile(&h, "master");
        assert!(red[32] > red[150] && red[224] > red[150]);
        assert!(green[100] > green[32] && green[100] > green[224]);
        assert!(luma.iter().any(|v| *v > 0.0));
    }

    #[test]
    fn hdr_backdrop_uses_only_the_sdr_bins_and_never_overflows() {
        let h = lightcraft_raster::Histogram::of_hdr(&[[0.1, 0.1, 0.1], [1.0, 1.0, 1.0], [8.0, 8.0, 8.0]], 4.0);
        let values = curve_histogram_profile(&h, "parametric");
        assert!(values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        assert!(values.iter().any(|v| *v > 0.0));
    }

    /// The curve changed during a drag: wherever the pointer then goes, the point keeps the gap from its new neighbours,
    /// or, where it is now already closer than that, comes no closer.
    #[test]
    fn a_stale_drag_start_does_not_let_the_point_pass_a_neighbour() {
        let pts = |[a, b, c]: [f64; 3]| vec![Point::new(a, 0.0), Point::new(b, 0.5), Point::new(c, 1.0)];
        for (began, now) in [
            ([0.2, 0.3, 0.9], [0.35, 0.4, 0.9]),
            ([0.1, 0.8, 0.9], [0.1, 0.2, 0.3]),
            ([0.1, 0.3, 0.9], [0.299, 0.6, 0.9]),
            ([0.1, 0.5, 0.9], [0.1, 0.2, 0.205]),
            ([0.0, 0.0, 0.9], [0.5, 0.505, 0.51]),
        ] {
            let mut drag = PointDrag::of(&pts(began), 1).expect("point 1 exists");
            let mut p = pts(now);
            let least = [(now[1] - now[0]).min(POINT_GAP), (now[2] - now[1]).min(POINT_GAP)].map(|g| g - 1e-9);
            for x in [0.2, 0.0, 0.1, 0.25, 0.3, 0.5, 0.8, 1.0, 0.0] {
                p = with_moved(&p, &mut drag, x, 0.5).expect("point 1 exists");
                assert!(p[1].x - p[0].x >= least[0] && p[2].x - p[1].x >= least[1], "began {began:?}, now {now:?}, x {x}: {:?}", p[1]);
            }
        }
    }
}

#[cfg(test)]
#[path = "curve_reset_menu_tests.rs"]
mod curve_reset_menu_tests;

#[cfg(test)]
#[path = "curve_preset_workflow_tests.rs"]
mod curve_preset_workflow_tests;
