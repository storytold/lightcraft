//! One photo of the source as large as the screen allows, for choosing what to import: the photo with its zoom, a strip
//! of the ones around it, and the tools that go with it.

use craft::theme::TypeRole;
use egui::{Align2, Color32, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::super::body::{Cell, paint_candidate};
use super::super::{ImportDialog, controls};
use super::grid::{set_checked, step};
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::panels::detail::host::{Target, target};
use crate::render::Slot;
use crate::theme::Tokens;

const STRIP: f32 = 86.0;
const STRIP_CELL: f32 = 72.0;
/// The largest preview the zoom asks for, in pixels along the longer edge.
const ZOOM_EDGE: usize = 4096;

/// Memory: the point of the photo (0..1 across and down) the zoom is centred on.
const FOCUS: &str = "import-ws-zoom-focus";

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &[usize], visible: &mut std::collections::HashSet<u32>) {
    let all = ui.max_rect();
    // (with the panels out of the way the photo has the strip's room too)
    let below = if d.wide { 0.0 } else { STRIP + 6.0 };
    let main = Rect::from_min_max(all.min, pos2(all.right(), all.bottom() - below));
    let strip = Rect::from_min_max(pos2(all.left(), all.bottom() - STRIP), all.max);
    let Some(i) = d.active else { return };
    // the photos beside this one are readied too, so the next one is there when it is asked for
    let at = order.iter().position(|o| *o == i);
    let near =
        [Some(i), at.and_then(|a| order.get(a.saturating_add(1)).copied()), at.and_then(|a| a.checked_sub(1)).and_then(|a| order.get(a).copied())];
    let near: Vec<usize> = near.into_iter().flatten().collect();
    // (never larger than the graphics card takes: a bigger texture stops the program)
    let limit = ui.ctx().input(|i| i.max_texture_side);
    let edge = fit_edge(main, ui.ctx().pixels_per_point()).min(limit);
    let zoom = ZOOM_EDGE.min(limit);
    for (first, k) in near.iter().copied().enumerate().map(|(n, k)| (n == 0, k)) {
        let Ok(slot) = u32::try_from(k) else { continue };
        visible.insert(slot);
        if let Some(c) = d.candidates.get(k) {
            app.renderer.import_preview(&mut app.session, c, slot, if first && d.zoomed { zoom } else { edge });
        }
    }
    photo(app, ui, d, i, main);
    if !d.wide {
        filmstrip(app, ui, d, order, &near, strip, visible);
    }
}

/// The preview size that covers `main`, one of a few so that a resize does not decode the file at every step.
fn fit_edge(main: Rect, pixels_per_point: f32) -> usize {
    let pixels = main.width().max(main.height()) * pixels_per_point;
    [768, 1024, 1536, 2048, 3072].into_iter().find(|edge| *edge as f32 >= pixels).unwrap_or(ZOOM_EDGE)
}

fn photo(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, i: usize, main: Rect) {
    let t = Tokens::get(ui.ctx());
    let Some(c) = d.candidates.get(i).cloned() else { return };
    let Ok(slot) = u32::try_from(i).map(Slot::Import) else { return };
    let focus_id = egui::Id::unique(FOCUS);
    let out = target(ui, "import-ws-loupe", main, Target::new(c.name.clone()).drag().pointer_only());
    crate::widgets::register_response("import:loupe", main, &out.response);
    ui.painter().rect_filled(main, 0.0, t.canvas);
    let included = d.checked.get(i).copied().unwrap_or(false) && d.importable(i);
    if let Some(tex) = app.renderer.textures.get(&slot) {
        let [w, h] = tex.size;
        let pixels = vec2(w.max(1) as f32, h.max(1) as f32);
        let room = main.shrink(6.0);
        // (a photo smaller than the screen is shown at its own size)
        let fit = (room.width() / pixels.x).min(room.height() / pixels.y).min(1.0 / ui.ctx().pixels_per_point());
        let fitted = Rect::from_center_size(main.center(), pixels * fit);
        let mut focus = ui.ctx().data(|m| m.get_temp::<Vec2>(focus_id)).unwrap_or(vec2(0.5, 0.5));
        // (before anything is measured: the photo is drawn, and kept within its edges, at the size it has from now on)
        if out.clicked() {
            if !d.zoomed
                && let Some(p) = out.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos())
            {
                focus = (p - fitted.min) / fitted.size();
            }
            d.zoomed = !d.zoomed;
        }
        let scale = if d.zoomed { (1.0 / ui.ctx().pixels_per_point()).max(fit) } else { fit };
        let shown = pixels * scale;
        if d.zoomed {
            focus -= out.drag_delta() / shown;
        }
        // never past the photo's edge
        let half = (main.size() / shown / 2.0).min(vec2(0.5, 0.5));
        focus = focus.clamp(half, vec2(1.0, 1.0) - half);
        ui.ctx().data_mut(|m| m.insert_temp(focus_id, focus));
        let rect = if d.zoomed { Rect::from_min_size(main.center() - focus * shown, shown) } else { fitted };
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().with_clip_rect(main.intersect(ui.clip_rect())).image(tex.id(), rect, uv, Color32::WHITE);
        if out.hovered() {
            ui.ctx().set_cursor_icon(if d.zoomed { egui::CursorIcon::Grab } else { egui::CursorIcon::ZoomIn });
        }
    } else {
        let failed = c.error.is_some() || app.renderer.failure(slot).is_some();
        let text = tr(if failed { "Preview unavailable" } else { "Loading preview…" });
        ui.painter().text(main.center(), Align2::CENTER_CENTER, text, Tokens::role(ui, TypeRole::Body), t.text_dim);
    }
    if included {
        ui.painter().rect_stroke(main, 0.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    caption(app, ui, d, i, &c, main);
}

/// What the photo is, over its lower left corner, and why it can't be imported when it can't.
fn caption(app: &LightcraftApp, ui: &mut egui::Ui, d: &ImportDialog, i: usize, c: &lightcraft_engine::import::ImportCandidate, main: Rect) {
    let t = Tokens::get(ui.ctx());
    let mut lines = vec![c.name.clone()];
    let mut facts: Vec<String> = Vec::new();
    if let Some(date) = &c.captured {
        facts.push(date.replace('T', " "));
    }
    facts.push(format!("{} × {} · {} · {}", c.width, c.height, c.format, super::megabytes(c.file_size)));
    lines.push(facts.join(" · "));
    if let Some(info) = app.session.import_probes.get(&c.path) {
        let m = &info.meta;
        let shot: Vec<String> = [
            (!m.shutter.is_empty()).then(|| format!("{} s", m.shutter)),
            m.aperture.map(|f| format!("f/{f}")),
            m.iso.map(|iso| format!("ISO {iso}")),
            m.focal_mm.map(|mm| format!("{mm} mm")),
            m.camera_name(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !shot.is_empty() {
            lines.push(shot.join(" · "));
        }
    }
    let why = c.error.as_deref().map(tr).or_else(|| d.restore_refused(i)).map(str::to_owned).or_else(|| {
        (!d.importable(i))
            .then(|| if c.duplicate.as_deref() == Some("content") && c.existing.is_none() { tr("Duplicate") } else { tr("In library") }.to_owned())
    });
    let font = Tokens::role(ui, TypeRole::Caption);
    let max = (main.width() * 0.7).max(120.0);
    let mut rows: Vec<_> = lines.iter().map(|l| (crate::widgets::one_line(ui.painter(), l, font.clone(), t.photo_text, max), t.photo_text)).collect();
    if let Some(why) = why {
        rows.push((crate::widgets::one_line(ui.painter(), &why, font, t.photo_caution, max), t.photo_caution));
    }
    let size = rows.iter().fold(Vec2::ZERO, |s, (g, _)| vec2(s.x.max(g.size().x), s.y + g.size().y + 2.0));
    let plate = Rect::from_min_size(pos2(main.left() + 10.0, main.bottom() - size.y - 22.0), size + vec2(16.0, 12.0));
    ui.painter().rect_filled(plate, 4.0, t.photo_plate);
    let mut y = plate.top() + 6.0;
    for (line, colour) in rows {
        let h = line.size().y;
        ui.painter().galley(pos2(plate.left() + 8.0, y), line, colour);
        y += h + 2.0;
    }
}

fn filmstrip(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &mut ImportDialog,
    order: &[usize],
    large: &[usize],
    strip: Rect,
    visible: &mut std::collections::HashSet<u32>,
) {
    let t = Tokens::get(ui.ctx());
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-ws-strip").max_rect(strip));
    let pitch = STRIP_CELL + 6.0;
    egui::ScrollArea::horizontal().id_salt("import-ws-strip-scroll").auto_shrink([false, false]).show_viewport(&mut child, |ui, viewport| {
        let (_, area) = ui.allocate_space(vec2(order.len() as f32 * pitch, STRIP_CELL));
        for (at, i) in order.iter().enumerate() {
            let local = Rect::from_min_size(pos2(at as f32 * pitch, 0.0), vec2(STRIP_CELL, STRIP_CELL));
            let rect = local.translate(area.min.to_vec2());
            if d.reveal && d.active == Some(*i) {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
            if !local.intersects(viewport.expand(pitch)) {
                continue;
            }
            let Some(c) = d.candidates.get(*i) else { continue };
            if let Ok(slot) = u32::try_from(*i) {
                visible.insert(slot);
            }
            let out =
                target(ui, ("import-ws-strip-cell", *i), rect, Target::new(c.name.clone()).selected(d.active == Some(*i)).list_item().pointer_only());
            crate::widgets::register_response(format!("importStrip:{i}"), rect, &out.response);
            paint_candidate(app, ui, d, *i, rect, Cell { named: false, asks: !large.contains(i) });
            if d.active == Some(*i) {
                ui.painter().rect_stroke(rect.expand(2.0), 3.0, Stroke::new(2.0, t.ring_active), StrokeKind::Inside);
            }
            if out.clicked() {
                d.active = Some(*i);
                d.highlighted = std::iter::once(*i).collect();
                d.reveal = true;
            }
        }
    });
}

/// The loupe's tools: back and forth, whether this photo is imported, the zoom and going on by itself.
pub(super) fn tools(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &[usize]) {
    let t = Tokens::get(ui.ctx());
    let Some(i) = d.active else { return };
    let at = order.iter().position(|o| *o == i).unwrap_or(0);
    let size = vec2(28.0, 24.0);
    if crate::widgets::icon_button(ui, "importPrevious", Icon::ChevronLeft, size, false, at > 0, tr("Previous photo (←)")).clicked() {
        step(d, order, -1);
    }
    let text = crate::i18n::tr_format!("{at} of {n}", at = at.saturating_add(1), n = order.len());
    let r = ui.label(egui::RichText::new(text).color(t.text));
    controls::register(ui, "label:importPosition", r.rect);
    if crate::widgets::icon_button(ui, "importNext", Icon::ChevronRight, size, false, at.saturating_add(1) < order.len(), tr("Next photo (→)"))
        .clicked()
    {
        step(d, order, 1);
    }
    ui.add_space(6.0);
    let mut on = d.checked.get(i).copied().unwrap_or(false) && d.importable(i);
    let was = on;
    ui.add_enabled_ui(d.importable(i), |ui| controls::check(ui, "check:importThis", "Import this photo", &mut on));
    if on != was {
        set_checked(d, i, on);
    }
    if controls::choice(ui, "importZoom", "Zoom", d.zoomed).on_hover_text(tr("Show the photo's own pixels (Z, or click the photo)")).clicked() {
        d.zoomed = !d.zoomed;
    }
    if controls::choice(ui, "importWide", "Hide Panels", d.wide).on_hover_text(tr("Give the photo the whole window (F)")).clicked() {
        d.wide = !d.wide;
    }
    // (what no longer fits a narrow window is left out whole, never cut)
    if ui.available_width() < 150.0 {
        return;
    }
    controls::check(ui, "check:importAdvance", "Auto advance", &mut app.ui.import_advance);
    if ui.available_width() < 120.0 {
        return;
    }
    let keys = tr("P: import · X: leave out · Space: switch · G: grid");
    let font = Tokens::role(ui, TypeRole::Caption);
    let hint = crate::widgets::one_line(ui.painter(), keys, font, t.text_dim, ui.available_width());
    ui.label(hint);
}
