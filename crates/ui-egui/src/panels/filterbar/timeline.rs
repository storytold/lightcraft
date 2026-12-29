//! A capture-date histogram of this grid. Only a bounded slice of the current view
//! is counted per frame, including on the web. A partial count is dropped as soon as the
//! photos in the view or their capture dates change, or the level does; an edit of anything
//! else (a rating, a flag, a keyword) keeps the count, the page and a pending range start. A new
//! source or filter starts again at the first page.
use std::sync::Arc;

use egui::{Align2, Rect, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::{Filter, GroupBy, PhotoId, dates::DateHistogram};
use lightcraft_engine::{Browse, LibrarySource, Session};
use serde_json::{Value, json};

use super::{filter_action, filter_choice, measuring};
use crate::LightcraftApp;
use crate::caches::{READS_CAPTURED, still_right};
use crate::panels::detail::host::{Target, target};
use crate::theme::Tokens;
use crate::widgets::{announce_live, register_response};
use craft::theme::TypeRole;

const SLICE: usize = 512;

#[cfg(test)]
mod tests;

pub(crate) struct Timeline {
    generation: u64,
    /// The catalog revision and photo list the counts were made from.
    revision: u64,
    ids: Arc<[PhotoId]>,
    /// The filter and source of that list, to tell an edit of the catalog from a new view.
    filter: Filter,
    source: LibrarySource,
    library: u64,
    library_folder: Option<String>,
    browse: Option<Browse>,
    scanned: usize,
    peak: usize,
    data: DateHistogram,
    first: usize,
    anchor: Option<String>,
}

fn resolution(by: GroupBy, filter: &Filter) -> GroupBy {
    // A range keeps the level of its bounds, so a range of months still shows months to narrow.
    let bounds = filter.date_from.iter().chain(&filter.date_to).map(String::len).max();
    match (by, filter.date.as_deref().map(str::len), bounds) {
        (GroupBy::Auto, Some(4), _) => GroupBy::Month,
        (GroupBy::Auto, Some(7 | 10), _) => GroupBy::Day,
        (GroupBy::Auto, None, Some(7)) => GroupBy::Month,
        (GroupBy::Auto, None, Some(10)) => GroupBy::Day,
        (GroupBy::Auto | GroupBy::None, _, _) => GroupBy::Year,
        _ => by,
    }
}

fn range(a: &str, b: &str) -> Value {
    let (from, to) = if a <= b { (a, b) } else { (b, a) };
    json!({"date":null,"dateFrom":from,"dateTo":to})
}

fn single(date: Option<&str>) -> Value {
    json!({"date":date,"dateFrom":null,"dateTo":null})
}

fn selected(f: &Filter, key: &str) -> bool {
    if let Some(date) = &f.date {
        return key.starts_with(date) || date.starts_with(key);
    }
    (f.date_from.is_some() || f.date_to.is_some())
        && f.date_from.as_deref().is_none_or(|from| key >= from || from.starts_with(key))
        && f.date_to.as_deref().is_none_or(|to| key <= to || key.starts_with(to))
}

pub(in crate::panels) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, by: GroupBy) {
    if measuring(ui) {
        return;
    }
    let (generation, ids) = app.session.visible_shared();
    let f = &app.session.filter;
    let level = resolution(by, f);
    let catalog = &app.session.catalog;
    let fresh = || Timeline::new(generation, &ids, level, &app.session);
    let chart = app.caches.timeline.get_or_insert_with(fresh);
    if chart.data.by != level || chart.library != app.session.library_generation() {
        *chart = fresh();
    } else if chart.generation != generation {
        // A new filter or folder starts a new range, even if it happens to contain
        // exactly the same photos. A catalog edit alone keeps the user's place.
        let same_view = chart.filter == *f
            && chart.source == app.session.source
            && chart.library_folder == app.session.library_folder
            && chart.browse == app.session.browse;
        let (first, anchor) = if same_view { (chart.first, chart.anchor.take()) } else { (0, None) };
        if *chart.ids == *ids && still_right(catalog, chart.revision, READS_CAPTURED) {
            // Reuse the tally independently of the page and pending range.
            chart.generation = generation;
            chart.revision = catalog.revision;
            chart.filter.clone_from(f);
            chart.source = app.session.source;
            chart.library_folder.clone_from(&app.session.library_folder);
            chart.browse.clone_from(&app.session.browse);
        } else {
            *chart = fresh();
        }
        chart.first = first;
        chart.anchor = anchor;
    }
    if chart.scanned < ids.len() {
        let end = (chart.scanned + SLICE).min(ids.len());
        chart.data.extend(&app.session.catalog, &ids[chart.scanned..end]);
        chart.scanned = end;
        if end == ids.len() {
            // Every page uses the same scale, so a busy month stays distinguishable
            // from a quiet one when browsing across page boundaries.
            chart.peak = chart.data.counts.values().copied().max().unwrap_or_default();
        }
    }
    let mut group = None;
    let mut change = None;
    let per_page = ((ui.available_width() / 84.0) as usize).clamp(1, 24);
    let total = chart.data.counts.len();
    let ready = chart.scanned == ids.len();
    app.caches.timeline_pending = !ready;
    if ready {
        // A kept page may lie past the end of a smaller count.
        chart.first = chart.first.min(total.saturating_sub(1));
    }
    let dated = f.date.is_some() || f.date_from.is_some() || f.date_to.is_some();
    ui.horizontal_wrapped(|ui| {
        for (by, label) in [(GroupBy::Year, "Years"), (GroupBy::Month, "Months"), (GroupBy::Day, "Days")] {
            if filter_choice(ui, &format!("button:timeline{label}"), label, by == level) {
                group = Some(by);
            }
        }
        if filter_action(ui, "button:timelineAll", "All dates", dated) {
            change = Some(single(None));
            group = Some(GroupBy::Auto);
        }
        if ready && (total > per_page || chart.first > 0) {
            if filter_action(ui, "button:timelinePrevious", "Earlier", chart.first > 0) {
                chart.first = chart.first.saturating_sub(per_page);
            }
            if filter_action(ui, "button:timelineNext", "Later", chart.first + per_page < total) {
                chart.first += per_page;
            }
        }
        if chart.anchor.is_some() && filter_action(ui, "button:timelineCancel", "Cancel range", true) {
            chart.anchor = None;
        }
        let status = if !ready {
            crate::i18n::tr_format!("Counting capture dates… {} of {}", chart.scanned, ids.len())
        } else if let Some(anchor) = &chart.anchor {
            crate::i18n::tr_format!("Range starts at {}. Choose the other end.", anchor)
        } else if total == 0 {
            crate::i18n::tr("No capture dates in this view").to_owned()
        } else {
            crate::i18n::tr_format!("{} photos with a capture date, {} without", ids.len() - chart.data.undated, chart.data.undated)
        };
        // Only a finished count is announced: the progress changes every frame and would be read each time.
        let label = ui.label(status);
        if ready {
            announce_live(&label);
        }
    });
    if !ready {
        ui.ctx().request_repaint();
    } else if total > 0 {
        if let Some(patch) = chart.bars(ui, f, per_page) {
            if patch["date"].is_string() {
                group = Some(GroupBy::Auto);
            }
            change = Some(patch);
        }
        ui.small(crate::i18n::tr("Choose a date to zoom in. Drag across dates or Shift-select the first date, then choose the last."));
    }
    if let Some(patch) = change {
        super::filter(app, patch);
    }
    if let Some(by) = group {
        let _ = app.run("view.timeline", json!({"by": by}));
    }
}

impl Timeline {
    fn new(generation: u64, ids: &Arc<[PhotoId]>, by: GroupBy, session: &Session) -> Self {
        let catalog = &session.catalog;
        Self {
            generation,
            revision: catalog.revision,
            ids: ids.clone(),
            filter: session.filter.clone(),
            source: session.source,
            library: session.library_generation(),
            library_folder: session.library_folder.clone(),
            browse: session.browse.clone(),
            scanned: 0,
            peak: 0,
            data: catalog.date_histogram(&[], by),
            first: 0,
            anchor: None,
        }
    }

    fn bars(&mut self, ui: &mut egui::Ui, f: &Filter, per_page: usize) -> Option<Value> {
        let t = Tokens::get(ui.ctx());
        let page: Vec<_> = self.data.counts.iter().skip(self.first).take(per_page).collect();
        if page.is_empty() || self.peak == 0 {
            return None;
        }
        let max = self.peak as f32;
        let (plot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 92.0), egui::Sense::hover());
        let width = (plot.width() / page.len() as f32).min(128.0);
        let mut action = None;
        for (i, &(key, count)) in page.iter().enumerate() {
            let rect = Rect::from_min_size(plot.min + vec2(i as f32 * width, 0.0), vec2(width, plot.height())).shrink(2.0);
            let name = crate::i18n::tr_format!("{date}, {n} photos", date = key, n = count);
            let chosen = self.anchor.as_ref() == Some(key) || selected(f, key);
            let hit = target(ui, ("timeline", key), rect, Target::new(name.clone()).selected(chosen).tooltip(name).drag());
            register_response(format!("timeline:{key}"), rect, &hit.response);
            let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            let x = rect.center().x;
            let base = rect.bottom() - 21.0;
            let height = ((base - rect.top() - 21.0) * (*count as f32 / max)).max(2.0);
            let bar = Rect::from_min_max(pos2(rect.left() + 8.0, base - height), pos2(rect.right() - 8.0, base));
            if hit.hovered() {
                painter.rect_filled(rect, 3.0, t.hover);
            }
            painter.rect_filled(bar, 2.0, if chosen { t.accent } else { t.text_label });
            painter.text(pos2(x, rect.top() + 3.0), Align2::CENTER_TOP, count.to_string(), Tokens::role(ui, TypeRole::Label), t.text);
            painter.text(pos2(x, rect.bottom() - 3.0), Align2::CENTER_BOTTOM, key, Tokens::role(ui, TypeRole::Caption), t.text);
            if chosen || hit.has_focus() {
                let stroke = Stroke::new(if hit.has_focus() { 2.0 } else { 1.0 }, if hit.has_focus() { t.focus } else { t.accent });
                painter.rect_stroke(rect, 3.0, stroke, StrokeKind::Inside);
            }
            if hit.clicked() {
                if let Some(start) = self.anchor.take() {
                    action = Some(range(&start, key));
                } else if ui.input(|input| input.modifiers.shift) {
                    self.anchor = Some(key.clone());
                } else {
                    action = Some(single(Some(key)));
                }
            } else if (hit.dragged() || hit.drag_ended())
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let end = (((pos.x - plot.left()) / width) as usize).min(page.len() - 1);
                let left = plot.left() + i.min(end) as f32 * width;
                let right = plot.left() + (i.max(end) + 1) as f32 * width;
                let band = Rect::from_min_max(pos2(left, plot.top()), pos2(right, plot.bottom()));
                ui.painter().rect_stroke(band, 2.0, Stroke::new(2.0, t.focus), StrokeKind::Inside);
                if hit.drag_ended() && ui.input(|input| input.pointer.primary_released()) {
                    self.anchor = None;
                    action = Some(range(key, page[end].0));
                }
            }
        }
        action
    }
}
