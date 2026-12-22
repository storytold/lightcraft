//! The White Balance Selector's loupe: the pixels round the point a pick would sample, magnified, with the
//! reading `develop.wbSample` gives there. It follows the pointer or the selector's keyboard cursor
//! ([`point_pick`]), whichever moved last, and is painted beside that point, never over it. It takes no input.
//!
//! It reads the source from memory only; when that isn't there, one load runs on its own thread.

use std::sync::mpsc::{Receiver, TryRecvError};

use craft::theme::TypeRole;
use egui::{Align2, Color32, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use lightcraft_engine::wb_sample::{WbLoaded, WbLoupeSample, WbSourceKey};

use super::{CanvasMap, LightcraftApp, PhotoId, PhotoPlacement, point_pick};
use crate::theme::Tokens;

/// The side of the magnified square, at most (points).
const GRID: f32 = 168.0;
const PAD: f32 = 8.0;
/// Between the point and the loupe.
const GAP: f32 = 24.0;

#[derive(Default)]
pub(crate) struct State {
    /// The pass the loupe was last looked at in.
    pass: u64,
    /// Where the pointer was over the photo, and the keyboard cursor while it had the focus.
    pointer: Option<Pos2>,
    keys: Option<(f64, f64)>,
    /// The keyboard cursor was the last of the two to move.
    by_keys: bool,
    load: Load,
}

/// The one load made for a photo's source: started once, so a source the memory budget drops at once isn't
/// loaded over and over.
#[derive(Default)]
struct Load {
    of: Option<(PhotoId, WbSourceKey)>,
    /// `None` once it has finished: a source still not in memory then couldn't be read.
    pending: Option<Receiver<WbLoaded>>,
}

enum Content {
    Sample(WbLoupeSample),
    Reading,
    Failed,
}

/// Follow the pointer and the keyboard cursor, and paint the loupe for the one that moved last.
pub(super) fn show(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    placement: &PhotoPlacement,
    keys_view: &(CanvasMap, Rect, Rect),
) {
    let mut state = std::mem::take(&mut app.wb_loupe);
    update(app, ui, resp, map, placement, keys_view, &mut state);
    app.wb_loupe = state;
}

fn update(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    placement: &PhotoPlacement,
    keys_view: &(CanvasMap, Rect, Rect),
    state: &mut State,
) {
    let pass = ui.ctx().cumulative_pass_nr();
    if state.pass + 1 < pass {
        // (not looked at for a while: the selector was put away, or another view was up)
        (state.pointer, state.keys, state.by_keys) = (None, None, false);
        if state.load.pending.is_none() {
            state.load = Load::default();
        }
    }
    state.pass = pass;
    finish_load(app, &mut state.load);

    let pointer = resp.interact_pointer_pos().or_else(|| resp.hover_pos()).filter(|q| placement.img.contains(*q) && placement.canvas.contains(*q));
    if pointer.is_some() && (pointer != state.pointer || resp.clicked()) {
        state.by_keys = false;
    }
    state.pointer = pointer;
    let (keys_map, _, keys_pane) = keys_view;
    let keys = point_pick::focused_point(ui, keys_map);
    let place = keys.map(|(_, place)| place);
    if place.is_none() {
        // (the cursor lost the focus: the pointer, if it rests on the photo, has the loupe again)
        state.by_keys = false;
    } else if place != state.keys {
        state.by_keys = true;
    }
    state.keys = place;

    if app.space_hand.is_some() || !app.ui.settings.wb_loupe {
        return;
    }
    let target = if state.by_keys { keys.map(|(q, _)| (q, keys_map, *keys_pane)) } else { pointer.map(|q| (q, map, placement.canvas)) };
    let (Some((q, map, pane)), Some(id)) = (target, app.session.active()) else { return };
    // the point a pick there samples
    let n = map.photo_point(q);
    let size = app.ui.settings.wb_sample_size();
    let content = match app.session.wb_loupe_sample(id, n.x, n.y, size) {
        Some(sample) => {
            // (a source dropped later may be loaded again)
            state.load = Load::default();
            Content::Sample(sample)
        }
        None => {
            start_load(app, ui.ctx(), id, &mut state.load);
            if state.load.pending.is_some() { Content::Reading } else { Content::Failed }
        }
    };
    paint(ui, q, pane, &content, state.by_keys);
}

/// Hand a finished load to the session.
fn finish_load(app: &mut LightcraftApp, load: &mut Load) {
    let Some(pending) = &load.pending else { return };
    let loaded = match pending.try_recv() {
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => {
            load.pending = None;
            return;
        }
        Ok(loaded) => loaded,
    };
    load.pending = None;
    if let Err(e) = app.session.wb_finish_load(loaded) {
        log::warn!("white balance loupe: {e}");
    }
}

/// Load the source of photo `id`, unless it already was for the way the photo is decoded now.
fn start_load(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId, load: &mut Load) {
    let Some(key) = app.session.wb_source_key(id) else { return };
    let of = Some((id, key));
    if load.of == of {
        return;
    }
    *load = Load { of, pending: None };
    let Some(job) = app.session.wb_load_job(id) else { return };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let worker = job.clone();
        let spawned = std::thread::Builder::new().name("lc-wb-loupe".into()).spawn(move || {
            let _ = tx.send(worker.load());
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => {
                load.pending = Some(rx);
                return;
            }
            Err(e) => log::warn!("white balance loupe: can't start a thread ({e}); loading here"),
        }
    }
    if let Err(e) = app.session.wb_finish_load(job.load()) {
        log::warn!("white balance loupe: {e}");
    }
    // loaded here: the next pass shows it
    ctx.request_repaint();
}

/// Where a loupe `size` large goes: beside `q` (right, left, below, above), inside `bounds`, clear of `q`.
fn beside(q: Pos2, size: egui::Vec2, bounds: Rect) -> Option<Rect> {
    if !bounds.is_finite() {
        return None;
    }
    // (in a pane too small for the loupe the edge wins, and the check below refuses it)
    let along_x = |x: f32| x.clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    let along_y = |y: f32| y.clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    let (mid_x, mid_y) = (along_x(q.x - size.x / 2.0), along_y(q.y - size.y / 2.0));
    [pos2(q.x + GAP, mid_y), pos2(q.x - GAP - size.x, mid_y), pos2(mid_x, q.y + GAP), pos2(mid_x, q.y - GAP - size.y)]
        .into_iter()
        .map(|at| Rect::from_min_size(at, size))
        .find(|r| bounds.expand(0.5).contains_rect(*r) && !r.contains(q))
}

/// The reading is a named status node either way; `announce`: the loupe follows the keyboard cursor, so it is also
/// read out.
fn paint(ui: &mut egui::Ui, q: Pos2, pane: Rect, content: &Content, announce: bool) {
    let t = Tokens::get(ui.ctx());
    let lines: Vec<String> = match content {
        Content::Sample(s) => {
            let [r, g, b] = s.reading.rgb.map(|v| v.round() as i64);
            vec![
                crate::i18n::tr_format!("R {r}  G {g}  B {b} %", r = r, g = g, b = b),
                crate::i18n::tr_format!("Sample {n} × {n} px", n = s.reading.size),
            ]
        }
        Content::Reading => vec![crate::i18n::tr("Reading the photo…").to_string()],
        Content::Failed => vec![crate::i18n::tr("Couldn't read the photo").to_string()],
    };
    let font = Tokens::role(ui, TypeRole::Body);
    let galleys: Vec<_> = lines.iter().map(|l| ui.painter().layout_no_wrap(l.clone(), font.clone(), t.text)).collect();
    let text_width = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let text_height: f32 = galleys.iter().map(|g| g.size().y).sum();
    let size = vec2(text_width.max(GRID) + 2.0 * PAD, GRID + text_height + 3.0 * PAD);
    let bounds = pane.intersect(ui.clip_rect());
    let Some(frame) = beside(q, size, bounds) else { return };
    let painter = ui.painter_at(bounds);
    painter.rect_filled(frame, 6.0, t.chrome);
    painter.rect_stroke(frame, 6.0, Stroke::new(1.0, t.divider), StrokeKind::Inside);
    let square = Rect::from_min_size(pos2(frame.center().x - GRID / 2.0, frame.top() + PAD), vec2(GRID, GRID));
    if let Content::Sample(s) = content {
        let cell = (GRID / s.cells.max(1) as f32).floor().max(1.0);
        let origin = square.center() - vec2(cell, cell) * (s.cells as f32 / 2.0);
        let at = |i: usize, j: usize| origin + vec2(i as f32, j as f32) * cell;
        for (n, [r, g, b]) in s.colors.iter().enumerate() {
            let (i, j) = (n % s.cells.max(1), n / s.cells.max(1));
            painter.rect_filled(Rect::from_min_size(at(i, j), vec2(cell, cell)), 0.0, Color32::from_rgb(*r, *g, *b));
        }
        // the sample's outline in two tones, so it shows on light and dark
        let sample = Rect::from_min_max(at(s.sample.start, s.sample.start), at(s.sample.end, s.sample.end));
        painter.rect_stroke(sample, 0.0, Stroke::new(3.0, t.ring_inner), StrokeKind::Middle);
        painter.rect_stroke(sample, 0.0, Stroke::new(1.0, t.ring_active), StrokeKind::Middle);
    }
    let mut y = square.bottom() + PAD;
    for (line, galley) in lines.iter().zip(&galleys) {
        painter.text(pos2(frame.center().x, y), Align2::CENTER_TOP, line, font.clone(), t.text);
        y += galley.size().y;
    }
    crate::widgets::register(ui, "wbLoupe", frame);
    if let Some(reading) = lines.first() {
        let node = ui.interact(frame, egui::Id::unique("lc-wb-loupe-reading"), egui::Sense::hover());
        let name = crate::i18n::tr_format!("White Balance selector reading: {reading}", reading = reading);
        node.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Status, true, name.clone()));
        // only the keyboard cursor's moves are announced, not the pointer's
        if announce {
            crate::widgets::announce_live(&node);
        }
    }
}
