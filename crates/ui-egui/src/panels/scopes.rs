//! The scopes under the Edit panel's histogram (Window ▸ Vectorscope, Waveform).
//!
//! Every scope measures one small sRGB render of the photo ([`Slot::Scopes`], kept as
//! [`crate::render::ScopeFrame`]), requested only while a scope is shown. Each kind draws itself
//! in its own module; an RGB parade joins as a [`Scope`] variant, a module here and
//! the measurement in `lightcraft_raster::scope`, reading the same frame.
//!
//! Hovering the photo marks the colour under the pointer on the scope, and the pixel readout under
//! the histogram ([`crate::panels::pixel_values`]) writes it out: both read it from the scopes'
//! frame at the same place in the cropped photo ([`hovered_color`]).

use egui::{Pos2, Rect};
use lightcraft_catalog::PhotoId;

use crate::LightcraftApp;
use crate::render::{ScopeFrame, ScopeMeasurement, Slot};
use crate::state::{BeforeAfter, Scope};

mod vectorscope;
mod waveform;

/// One scope the user can show: the table [`SCOPES`] drives the Window menu's check marks and the histogram's
/// right-click menu, so the two cannot drift. An RGB parade (#5359) adds one row here.
pub(crate) struct ScopeRow {
    pub scope: Scope,
    /// The toggling command (it takes no params to toggle).
    pub command: &'static str,
    /// The English label, also the key of its translation.
    pub label: &'static str,
    /// The automation id of its row in the histogram's menu.
    pub widget: &'static str,
    /// What the menu announces after the scope is shown, and after it is hidden.
    pub shown_message: &'static str,
    pub hidden_message: &'static str,
}

pub(crate) const SCOPES: [ScopeRow; 2] = [
    ScopeRow {
        scope: Scope::Vectorscope,
        command: "view.vectorscope",
        label: "Vectorscope",
        widget: "histogramMenu:vectorscope",
        shown_message: "Vectorscope shown",
        hidden_message: "Vectorscope hidden",
    },
    ScopeRow {
        scope: Scope::Waveform,
        command: "view.waveform",
        label: "Waveform",
        widget: "histogramMenu:waveform",
        shown_message: "Waveform shown",
        hidden_message: "Waveform hidden",
    },
];

/// Whether `scope` is the one shown under the histogram.
pub(crate) fn shown(ui: &crate::state::UiState, scope: Scope) -> bool {
    ui.scope == Some(scope)
}

/// Whether the toggling command `command` of a scope has its scope shown, `None` for any other command.
pub(crate) fn command_checked(ui: &crate::state::UiState, command: &str) -> Option<bool> {
    SCOPES.iter().find(|row| row.command == command).map(|row| shown(ui, row.scope))
}

/// The long edge of the render the scopes measure, in pixels: enough for a smooth plot and a
/// point under the pointer that follows the photo's detail, small enough to keep up with a drag.
pub const EDGE: usize = 512;

/// Below the photo on screen (the loupe's own render) and the histograms' renders.
const PRIORITY: u32 = 80;

/// Ask for the scopes' frame of `id` while anything reads it: a scope is shown, or the pixel
/// readout is on and the pointer is over the photo (only then: the readout alone costs no render
/// while the pointer is elsewhere). Only the pass that draws for real asks.
pub(crate) fn request_frame(app: &mut LightcraftApp, ui: &egui::Ui, id: PhotoId) {
    let needed = app.ui.scope.is_some() || (app.ui.pixel_values && hovered_point(app, ui.ctx()).is_some());
    if needed && crate::panels::detail::host::live(ui) {
        request(app, id);
    }
}

/// Draw the scope `app.ui.scope` names for photo `id`, if any.
pub(crate) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let Some(scope) = app.ui.scope else { return };
    match scope {
        Scope::Vectorscope => vectorscope::show(app, ui, id),
        Scope::Waveform => waveform::show(app, ui, id),
    }
}

/// Ask for the scopes' render of `id` as the loupe shows it: cropped, soft-proofed and with hidden
/// grading wheels hidden, a draft while a control is being dragged.
fn request(app: &mut LightcraftApp, id: PhotoId) {
    let Some(job) = app.session.render_job(id, EDGE, EDGE, false, true) else { return };
    let job = if app.session.interaction.is_some() { job.draft() } else { job };
    let job = job.with_proof(app.ui.soft_proof.then_some(app.ui.proof)).with_hidden_grading(app.ui.grading_hidden_for(id));
    app.renderer.request(Slot::Scopes, job, PRIORITY);
}

/// The scopes' frame for `id`, once one has been measured (the last one while the next renders).
fn frame(app: &LightcraftApp, id: PhotoId) -> Option<&ScopeFrame> {
    app.renderer.scope_frame.as_ref().filter(|f| f.photo == id)
}

/// What a scope can say about its photo: measured (the last measurement while the next is made),
/// still on its way, or not to be had.
enum State<'a> {
    Measured(&'a ScopeMeasurement),
    Measuring,
    Unavailable,
}

fn state(app: &LightcraftApp, id: PhotoId) -> State<'_> {
    // (a measurement that lacks the scope shown is none for it)
    if let Some(m) = app.renderer.scope_measurement.as_deref().filter(|m| m.photo == id && app.ui.scope.is_some_and(|s| m.has(s))) {
        return State::Measured(m);
    }
    match frame(app, id) {
        Some(_) if app.renderer.scope_measure_failed() => State::Unavailable,
        Some(_) => State::Measuring,
        None if app.renderer.failure_of(Slot::Scopes, id).is_some() && !app.renderer.is_pending(Slot::Scopes) => State::Unavailable,
        // a video has no render to measure
        None if app.session.catalog.photo(id).is_some_and(|p| p.is_video()) => State::Unavailable,
        None => State::Measuring,
    }
}

/// The colour of the photo under the pointer (sRGB), once the scopes' frame of `id` is measured.
pub(crate) fn hovered_color(app: &LightcraftApp, ctx: &egui::Context, id: PhotoId) -> Option<[u8; 3]> {
    let frame = frame(app, id)?;
    lightcraft_raster::scope::color_at(&frame.image, hovered_point(app, ctx)?)
}

/// The point of the photo under the pointer, as a fraction of the cropped photo's width and
/// height, while the pointer is over the edited photo in the loupe.
pub(crate) fn hovered_point(app: &LightcraftApp, ctx: &egui::Context) -> Option<[f32; 2]> {
    if app.ui.view != crate::state::ViewMode::Detail {
        return None;
    }
    let before_held = ctx.input(|i| i.key_down(egui::Key::Backslash));
    let canvas = app.canvas_rect?;
    let pane = app.after_pane.unwrap_or(canvas);
    frame_point(ctx.pointer_hover_pos()?, app.image_rect?, canvas, pane, app.ui.before_after, before_held)
}

/// Where `pos` falls on the photo drawn at `img` in the loupe's `canvas`, as a fraction of the
/// photo's width and height. `None` off the photo, outside `pane` (where the edited photo is shown:
/// the After pane of a two-view Before/After, otherwise the canvas), and over the Before view
/// (another rendering of the photo than the one the scopes measure).
fn frame_point(pos: Pos2, img: Rect, canvas: Rect, pane: Rect, mode: BeforeAfter, before_held: bool) -> Option<[f32; 2]> {
    if !img.intersect(canvas).intersect(pane).contains(pos) || img.width() <= 0.0 || img.height() <= 0.0 {
        return None;
    }
    if mode == BeforeAfter::Original || before_held {
        return None;
    }
    // a wipe shows the Before left of (or above) its line
    let line = crate::region::wipe_line(img, canvas);
    match mode {
        BeforeAfter::Split if pos.x < line.x => return None,
        BeforeAfter::SplitTopBottom if pos.y < line.y => return None,
        _ => {}
    }
    Some([(pos.x - img.left()) / img.width(), (pos.y - img.top()) / img.height()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    /// The point under the pointer is its place on the photo, also zoomed in past the canvas; off
    /// the photo, or over the Before side of a Before/After view, there is none.
    #[test]
    fn the_pointer_reads_the_after_photo_only() {
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 300.0));
        let img = Rect::from_min_max(pos2(50.0, 50.0), pos2(350.0, 250.0));
        let at = |pos, mode, held| frame_point(pos, img, canvas, canvas, mode, held);
        let p = at(pos2(125.0, 100.0), BeforeAfter::Off, false).unwrap_or_default();
        assert!((p[0] - 0.25).abs() < 1e-6 && (p[1] - 0.25).abs() < 1e-6, "{p:?}");
        assert_eq!(at(pos2(20.0, 100.0), BeforeAfter::Off, false), None, "off the photo");
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Original, false), None, "the Before view");
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Off, true), None, "\\ held: the Before view");
        // a wipe: Before left of the line (and above it, stacked), After on the other side
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Split, false), None);
        assert!(at(pos2(300.0, 100.0), BeforeAfter::Split, false).is_some());
        assert_eq!(at(pos2(300.0, 100.0), BeforeAfter::SplitTopBottom, false), None);
        assert!(at(pos2(300.0, 200.0), BeforeAfter::SplitTopBottom, false).is_some());
        // zoomed in, the photo reaches past the canvas: only what is on screen counts
        let zoomed = Rect::from_min_max(pos2(-400.0, -300.0), pos2(800.0, 600.0));
        let center = frame_point(pos2(200.0, 150.0), zoomed, canvas, canvas, BeforeAfter::Off, false).unwrap_or_default();
        assert!((center[0] - 0.5).abs() < 1e-6 && (center[1] - 0.5).abs() < 1e-6, "{center:?}");
        assert_eq!(frame_point(pos2(500.0, 150.0), zoomed, canvas, canvas, BeforeAfter::Off, false), None, "past the canvas");
        // side by side, zoomed in: the After photo reaches into the Before pane, but is drawn only in its own
        let after = Rect::from_min_max(pos2(206.0, 0.0), pos2(400.0, 300.0));
        let side = |pos| frame_point(pos, zoomed, canvas, after, BeforeAfter::SideBySide, false);
        assert_eq!(side(pos2(100.0, 150.0)), None, "the Before pane");
        assert!(side(pos2(300.0, 150.0)).is_some(), "the After pane");
    }
}
