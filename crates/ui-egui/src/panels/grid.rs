//! Photo Grid (justified rows) and Square Grid. Thumbnails are prefetched around the viewport.

#[cfg(test)]
mod folder_header_boundary_flow_tests;
#[cfg(test)]
mod folder_header_flow_tests;
#[cfg(test)]
mod folder_header_sdk_flow_tests;
#[cfg(test)]
mod header_tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use craft::theme::{TypeRole, Variant};
use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::{Catalog, ColorLabel, DateRun, GroupBy, PhotoId, SortKey, StackId};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::render::Slot;
use crate::state::ViewMode;
use crate::theme::Tokens;
use crate::widgets::register;

use super::detail::host;

/// Thumbnail render size (pixels, long edge) for a cell of `pts` points.
pub(crate) fn thumb_px(pts: f32, ppp: f32) -> usize {
    let px = (pts * ppp).ceil() as usize;
    if px <= 256 {
        256
    } else if px <= 384 {
        384
    } else {
        512
    }
}

/// Counters of the grid's work, cumulative over frames (benchmarks and tests: an unchanged frame
/// must not rebuild the view, its layout or its indexes, and visits only the cells near the screen).
#[derive(Clone, Debug, Default)]
pub struct GridStats {
    /// Frames the grid was drawn.
    pub frames: u64,
    /// Cells looked at (tested against the viewport or drawn).
    pub cells_visited: u64,
    /// Layouts computed.
    pub layout_builds: u64,
    /// Per-view data (date runs, row index) built.
    pub view_builds: u64,
    /// Photos whose date and shape were read from the catalog (every photo of a list read whole;
    /// only the photos an edit touched of one followed: [`GridCache`]).
    pub photos_read: u64,
    /// Stack indexes built.
    pub stack_index_builds: u64,
    /// Wall-clock time of the last [`show`].
    pub last_show: web_time::Duration,
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t0 = web_time::Instant::now();
    show_inner(app, ui);
    app.caches.grid_stats.frames += 1;
    app.caches.grid_stats.last_show = t0.elapsed();
}

/// Photo → (stack, position in the stack).
type StackIndex = HashMap<PhotoId, (StackId, usize)>;

/// What the date runs depend on: the visible list's generation, the date the grid groups by
/// (`None`: no headers) and the grouping.
type RunsKey = (u64, Option<SortKey>, GroupBy);

/// The most photos an edit may touch for the grid to read only those again (each costs a lookup
/// and a date parse; past this, reading the whole list is as quick).
const MAX_FOLLOWED: usize = 4096;

/// What the grid derives from the visible photos, kept across frames. Everything is keyed by the
/// session's visible-list generation ([`lightcraft_engine::Session::visible_shared`]), which
/// changes whenever the list is recomputed (a change to what the view reads: dates, stacks, photos;
/// or another source, filter or sort) — so an unchanged frame neither copies nor hashes the ids.
/// A develop edit keeps the list of a view that reads no develop state, but photo shapes (crop,
/// orientation) are develop state: the photos it touched have their shapes read again, and the
/// justified layout is made again only when one of them changed (`shapes`, [`GridCache::reshape`]).
#[derive(Default)]
pub struct GridCache {
    runs: Option<(RunsKey, Arc<Vec<DateRun>>)>,
    /// Layout by (runs key, width, thumbnail size, square, `shapes`).
    layout: Option<((RunsKey, u32, u32, bool, u64), Arc<GridLayout>)>,
    /// Moves on when a cell's shape in a kept list changed ([`GridCache::reshape`]): the justified layout is keyed
    /// on it, so an exposure tick, which changes no shape, doesn't lay the grid out again.
    shapes: u64,
    /// Stack index by generation.
    stacks: Option<(u64, Arc<StackIndex>)>,
    /// How many of the photos are browsed (Local) ones, by generation.
    local: Option<(u64, usize)>,
    /// What was read of each photo of the list last shown.
    read: Option<ListRead>,
}

/// What the grid read of each photo of a list, position by position: its own date group (a
/// stack's members take their first photo's when the runs are made) and its cell's shape. A new
/// list that differs from this one by the photos an edit touched (an import's batch, a capture
/// time, a crop) is read again only for those: at 180,000 photos, reading every photo again took
/// most of a 100 ms frame for each batch an import added.
struct ListRead {
    ids: Arc<[PhotoId]>,
    /// The catalog revision it was read at (or its shapes were kept up with to: [`GridCache::reshape`]).
    revision: u64,
    /// The date and grouping of the groups (`None`: the list has no date runs, no group is read).
    dates: Option<(SortKey, GroupBy)>,
    /// Each photo's group, an index into `names`.
    groups: Vec<u32>,
    names: Vec<String>,
    named: HashMap<String, u32>,
    /// Each photo's shape; `None` for the square grid, whose cells are all alike.
    shapes: Option<Vec<f32>>,
    /// Each photo's position, made the first time a develop edit to the list's photos asks for it.
    places: Option<HashMap<PhotoId, usize>>,
}

impl ListRead {
    fn new(ids: Arc<[PhotoId]>, revision: u64, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> ListRead {
        let n = ids.len();
        let groups = Vec::with_capacity(if dates.is_some() { n } else { 0 });
        ListRead {
            ids,
            revision,
            dates,
            groups,
            names: Vec::new(),
            named: HashMap::new(),
            shapes: shaped.then(|| Vec::with_capacity(n)),
            places: None,
        }
    }

    /// Read photo `id` from the catalog and put it next.
    fn read(&mut self, cat: &Catalog, id: PhotoId) {
        if let Some((key, by)) = self.dates {
            let name = cat.date_group(id, key, by);
            let next = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
            let g = match self.named.get(&name) {
                Some(g) => *g,
                None => {
                    self.named.insert(name.clone(), next);
                    self.names.push(name);
                    next
                }
            };
            self.groups.push(g);
        }
        if let Some(shapes) = self.shapes.as_mut() {
            shapes.push(shape_of(cat, id));
        }
    }

    /// Read every photo of `ids`.
    fn whole(stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> ListRead {
        let mut r = ListRead::new(ids.clone(), cat.revision, dates, shaped);
        if r.dates.is_some() || shaped {
            for id in ids.iter() {
                r.read(cat, *id);
            }
            stats.photos_read += ids.len() as u64;
        }
        r
    }

    /// `ids` from what was read of the list before it: the photos the catalog says changed since
    /// are read again, the others are taken over. `None` when the list is not this one with
    /// those photos changed, added or removed (another view, order or grouping; an edit to more
    /// than photos of its own, such as a stack): read it whole then.
    fn follow(self, stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> Option<ListRead> {
        if self.dates != dates || self.shapes.is_some() != shaped {
            // (a switch between the photo grid and the square grid reads every photo once, on
            // purpose: the other mode's data was never read, so there is nothing to follow)
            return None;
        }
        let touched: HashSet<PhotoId> = cat.touched_since(self.revision)?.into_iter().collect();
        if touched.len() > MAX_FOLLOWED {
            return None;
        }
        let mut r = ListRead::new(ids.clone(), cat.revision, dates, shaped);
        // (the groups' names go on, unpruned: pruning would renumber every photo's group; they are
        // only reset by a whole read, and grow by a short string per day or month an edit puts a
        // photo in that no photo was in before)
        r.names = self.names;
        r.named = self.named;
        let mut was = 0;
        let mut fresh = 0u64;
        for id in ids.iter() {
            if touched.contains(id) {
                r.read(cat, *id);
                fresh += 1;
                continue;
            }
            // (the photos touched are read again wherever they are now)
            while self.ids.get(was).is_some_and(|w| touched.contains(w)) {
                was += 1;
            }
            // an untouched photo is where it was, among the others: else this is another list
            if self.ids.get(was) != Some(id) {
                return None;
            }
            if dates.is_some() {
                r.groups.push(*self.groups.get(was)?);
            }
            if let (Some(to), Some(from)) = (r.shapes.as_mut(), self.shapes.as_ref()) {
                to.push(*from.get(was)?);
            }
            was += 1;
        }
        // no untouched photo left the list
        if self.ids.get(was..).is_some_and(|rest| rest.iter().any(|w| !touched.contains(w))) {
            return None;
        }
        stats.photos_read += fresh;
        Some(r)
    }
}

impl GridCache {
    /// The date runs of `ids`, reading what has to be read of them (`square`: the cells' shapes
    /// are not wanted).
    fn runs(&mut self, stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, key: RunsKey, square: bool) -> Arc<Vec<DateRun>> {
        let shaped = !square;
        match &self.runs {
            Some((k, r)) if *k == key && self.read.as_ref().is_some_and(|read| read.shapes.is_some() == shaped) => r.clone(),
            _ => {
                stats.view_builds += 1;
                // (each photo's own group is the same for Automatic and Day, so the read follows the
                // list across the two; only the folding below differs)
                let read_by = if key.2 == GroupBy::Auto { GroupBy::Day } else { key.2 };
                let dates = key.1.map(|sort| (sort, read_by)).filter(|(sort, by)| lightcraft_catalog::dates::groups_by_date(*sort, *by));
                let read = match self.read.take() {
                    // (the same list, read at this revision)
                    Some(r) if Arc::ptr_eq(&r.ids, ids) && r.revision == cat.revision && r.dates == dates && r.shapes.is_some() == shaped => r,
                    Some(r) => r.follow(stats, cat, ids, dates, shaped).unwrap_or_else(|| ListRead::whole(stats, cat, ids, dates, shaped)),
                    None => ListRead::whole(stats, cat, ids, dates, shaped),
                };
                let r = Arc::new(match dates {
                    Some(_) if !ids.is_empty() => {
                        let stacks = self.stacks(stats, cat, key.0);
                        let group = |i: usize, _: PhotoId| read.groups.get(i).and_then(|g| read.names.get(*g as usize)).map_or("", String::as_str);
                        lightcraft_catalog::dates::date_runs_of(ids, &stacks, key.2, group)
                    }
                    _ => Vec::new(),
                });
                self.read = Some(read);
                self.runs = Some((key, r.clone()));
                r
            }
        }
    }

    /// The shape of each cell of the list last shown (width / height), in list order; empty for
    /// the square grid.
    fn shapes(&self) -> &[f32] {
        self.read.as_ref().and_then(|r| r.shapes.as_deref()).unwrap_or(&[])
    }

    /// The catalog revision the shapes of the list last shown are up to date with; `None` before a list was read.
    fn read_revision(&self) -> Option<u64> {
        self.read.as_ref().map(|r| r.revision)
    }

    /// The date runs and the cell shapes the grid shows now (tests compare them with a grid made
    /// afresh).
    #[cfg(test)]
    pub(crate) fn runs_and_shapes(&self) -> Option<(Arc<Vec<DateRun>>, Vec<f32>)> {
        Some((self.runs.as_ref()?.1.clone(), self.shapes().to_vec()))
    }

    fn stacks(&mut self, stats: &mut GridStats, cat: &Catalog, generation: u64) -> Arc<StackIndex> {
        match &self.stacks {
            Some((g, s)) if *g == generation => s.clone(),
            _ => {
                stats.stack_index_builds += 1;
                let s = Arc::new(cat.stack_index());
                self.stacks = Some((generation, s.clone()));
                s
            }
        }
    }

    /// The cells' shapes of the list last shown kept up with the catalog, when the list itself was kept: an edit
    /// to nothing the view reads (a slider tick, a crop, a rotation) leaves the list and its generation as they
    /// were, but a crop or a rotation changes a cell's shape. The photos the edit touched are read again (all of
    /// them when the catalog can't say which); returns [`GridCache::shapes`], what the justified layout is
    /// keyed on, moved on only when one of the shapes read is not what it was.
    fn reshape(&mut self, stats: &mut GridStats, cat: &Catalog) -> u64 {
        let Some(read) = self.read.as_mut().filter(|r| r.revision != cat.revision) else { return self.shapes };
        if let Some(shapes) = read.shapes.as_mut() {
            // (the list was kept, so only develop state changed: the groups read stay right)
            let reread = |shape: &mut f32, cat: &Catalog, id: PhotoId| {
                let now = shape_of(cat, id);
                // (bit for bit: a shape that can't be told apart from what it was is no change)
                let changed = now.to_bits() != shape.to_bits();
                *shape = now;
                changed
            };
            let mut moved = false;
            let touched = cat.touched_since(read.revision).filter(|t| t.len() <= MAX_FOLLOWED);
            match touched {
                Some(touched) => {
                    let ids = &read.ids;
                    let places = read.places.get_or_insert_with(|| ids.iter().enumerate().map(|(i, id)| (*id, i)).collect());
                    for id in touched {
                        // (a photo folded into a stack, or not in this view, has no cell)
                        if let Some(shape) = places.get(&id).and_then(|i| shapes.get_mut(*i)) {
                            moved |= reread(shape, cat, id);
                            stats.photos_read += 1;
                        }
                    }
                }
                None => {
                    for (shape, id) in shapes.iter_mut().zip(read.ids.iter()) {
                        moved |= reread(shape, cat, *id);
                    }
                    stats.photos_read += read.ids.len() as u64;
                }
            }
            if moved {
                self.shapes = self.shapes.wrapping_add(1);
            }
        }
        read.revision = cat.revision;
        self.shapes
    }

    fn local(&mut self, cat: &Catalog, ids: &[PhotoId], generation: u64) -> usize {
        match self.local {
            Some((g, n)) if g == generation => n,
            _ => {
                let n = ids.iter().filter(|id| cat.photo(**id).is_some_and(|p| p.local)).count();
                self.local = Some((generation, n));
                n
            }
        }
    }
}

/// The empty view's way in: the sentence, and Import Photos' shortcut as this platform writes it
/// and as it is bound (the menu bar's own text), `None` when it is unbound.
pub(crate) fn import_way_in(keymap: &crate::shortcuts::Keymap, mac: bool) -> (&'static str, Option<String>) {
    let way = crate::i18n::tr("Import photos with File → Import Photos…, or drop them here");
    (way, crate::shortcuts::shortcut_of(keymap, "file.addPhotos").map(|sc| crate::menubar::shortcut_text(sc, mac)))
}

/// [`photo_aspect`] of photo `id` of the catalog.
pub(crate) fn shape_of(cat: &Catalog, id: PhotoId) -> f32 {
    photo_aspect(cat.photo(id).map(|p| &**p))
}

/// Width / height of a photo's cell: its cropped, oriented shape.
pub(crate) fn photo_aspect(p: Option<&lightcraft_catalog::Photo>) -> f32 {
    let (w, h) = p.map(|p| (p.width.max(1) as f32, p.height.max(1) as f32)).unwrap_or((3.0, 2.0));
    let swap = p.is_some_and(|p| p.develop.orientation.swaps_axes());
    let crop = p.map(|p| p.develop.crop.geometry.rect).unwrap_or(lightcraft_geom::Rect::UNIT);
    let (w, h) = if swap { (h, w) } else { (w, h) };
    (w * crop.width() as f32) / (h * crop.height() as f32).max(1e-3)
}

/// The rows (of a layout's `rows`, top to bottom) that meet the y range `top..=bottom`, found by
/// binary search.
pub fn rows_between(rows: &[GridRow], top: f32, bottom: f32) -> &[GridRow] {
    let first = rows.partition_point(|r| r.bottom < top);
    let rest = rows.get(first..).unwrap_or(&[]);
    let n = rest.partition_point(|r| r.top <= bottom);
    rest.get(..n).unwrap_or(&[])
}

fn show_inner(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let (generation, ids) = app.session.visible_shared();
    // header: source title + count
    let sel_n = app.session.selection.ids.len();
    let chips = lightcraft_engine::filter_chips(&app.session.filter, &app.session.catalog);
    let total = app.session.source_total();
    let counted = super::chips::count_text(ids.len(), total, !chips.is_empty());
    let cnt = if sel_n > 0 { crate::i18n::tr_format!("{sel_n} selected · {counted}", counted = counted, sel_n = sel_n) } else { counted };
    match app.session.browse.clone().filter(|_| app.session.source == lightcraft_engine::LibrarySource::Folder) {
        Some(b) => {
            let local = app.caches.grid.local(&app.session.catalog, &ids, generation);
            folder_header(app, ui, &b, &ids, local, &cnt);
        }
        None => {
            library_header(app, ui, &cnt);
        }
    }
    super::chips::show(app, ui, &chips);
    if app.ui.filter_bar {
        super::filterbar::show(app, ui);
        if let Some(by) = app.ui.timeline {
            super::filterbar::timeline::show(app, ui, by);
        }
    }
    let pages = ui.ctx().data_mut(|d| d.remove_temp::<Vec<f32>>(egui::Id::unique("grid-page-scroll"))).unwrap_or_default();
    app.canvas_rect = Some(ui.max_rect());
    if ids.is_empty() {
        // an album on a loop is empty because of the loop, whatever filters are on
        let loop_note = match app.session.source {
            lightcraft_engine::LibrarySource::Album(id) => crate::i18n::album_loop_note(&app.session.catalog, id),
            _ => None,
        };
        if let Some((title, body)) = loop_note {
            super::empty_message(ui, ui.max_rect(), &title, &body);
        } else if !chips.is_empty() {
            let body = match total {
                Some(n) if n > 0 => {
                    crate::i18n::tr_format!("{n} photos in {} are hidden by the filters above", crate::i18n::source_title(&app.session), n = n)
                }
                _ => "Remove a filter above, or choose Clear all".to_string(),
            };
            super::empty_message(ui, ui.max_rect(), "No photos match the active filters", &body);
        } else if app.session.filter != Default::default() {
            super::empty_message(
                ui,
                ui.max_rect(),
                "No matching photos",
                "A filter is hiding this view's photos: change it, or clear it (View → Clear Filters)",
            );
        } else if app.session.source == lightcraft_engine::LibrarySource::Folder {
            super::empty_message(ui, ui.max_rect(), "No photos in this folder", empty_folder_hint(app.session.browse.as_ref()));
        } else if super::empty_library::shown(&app.session) {
            super::empty_library::show(app, ui, ui.max_rect());
        } else {
            let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
            // wrapped to the grid's width, the shortcut on its own line under it
            let (way, key) = import_way_in(&app.ui.settings.keymap, mac);
            super::empty_state(ui, ui.max_rect(), "No photos", way, &[], key.as_deref());
        }
        return;
    }
    let ppp = ui.ctx().pixels_per_point();
    let square = app.ui.view == ViewMode::SquareGrid;
    let target = app.ui.thumb_size;
    let avail_w = ui.available_width() - 8.0;
    let by = resolve_group(app.session.sort.group, target);
    // (a Custom Order left over from an album groups as the capture date it sorts by elsewhere)
    let group_key = app.session.source.group_key(app.session.view_sort().key);
    let runs_key = (generation, group_key, by);
    let stats = &mut app.caches.grid_stats;
    let runs = app.caches.grid.runs(stats, &app.session.catalog, &ids, runs_key, square);
    // the layout only changes with the photos (and their shapes), the grouping, the width and
    // the thumbnail size; a develop edit (crop, rotation) can change a shape and leave the list
    let shapes = app.caches.grid.reshape(stats, &app.session.catalog);
    let lay_key = (runs_key, avail_w.to_bits(), target.to_bits(), square, shapes);
    let lay = match &app.caches.grid.layout {
        Some((k, l)) if *k == lay_key => l.clone(),
        _ => {
            stats.layout_builds += 1;
            let ones;
            let shapes = if square {
                ones = vec![1.0; ids.len()];
                &ones[..]
            } else {
                app.caches.grid.shapes()
            };
            let spans: Vec<(usize, usize)> = runs.iter().map(|r| (r.start, r.count)).collect();
            let l = Arc::new(layout(shapes, &spans, avail_w, target, square));
            app.caches.grid.layout = Some((lay_key, l.clone()));
            l
        }
    };
    let stacks = app.caches.grid.stacks(stats, &app.session.catalog, generation);
    let total_h = lay.height + 12.0;
    let active = app.session.selection.active;
    // bring the active photo into view when it changes (keyboard, click, command) or the grid
    // comes back on screen; a new order (sort, reshuffle, grouping) keeps it in view if it was, else
    // starts at the top; otherwise the scroll position is the user's
    let seen_key = egui::Id::unique("grid-active-seen");
    let (was_seen, settle_until) = ui.ctx().data(|d| d.get_temp::<(bool, f64)>(seen_key)).unwrap_or((false, 0.0));
    let was_in_view = was_seen || ui.ctx().input(|i| i.time) < settle_until;
    let follow = follow_active(ui.ctx(), egui::Id::unique("grid-follow-active"), Seen::grid(app));
    let active_cell = match follow {
        Follow::Stay => None,
        Follow::Active | Follow::NewOrder => {
            active.and_then(|id| app.session.visible_position(generation, &ids, id)).and_then(|i| lay.cells.get(i).copied())
        }
    };
    let scroll_to: Option<Rect> = match follow {
        Follow::Active => active_cell,
        Follow::NewOrder if was_in_view => active_cell,
        Follow::NewOrder | Follow::Stay => None,
    };
    // The photos are one Tab stop, the active photo's cell (the first photo's with none active): Tab enters the grid
    // there and leaves it with the next Tab, and the arrows move the active photo and the focus with it, so the
    // focused photo is always the one the photo keys act on (#5713)
    let stop_at =
        stop_position(ui.ctx(), generation, active, |id| app.session.visible_position(generation, &ids, id)).or((!ids.is_empty()).then_some(0));
    // Tab came to the stop: bring its photo into view from any distance, as a move of the active photo does
    let tabbed_to = stop_at.filter(|&i| ids.get(i).is_some_and(|id| entered_by_key(ui.ctx(), egui::Id::unique(cell_key(*id)))));
    let scroll_to = scroll_to.or_else(|| tabbed_to.and_then(|i| lay.cells.get(i).copied()));
    let to_top = follow == Follow::NewOrder && scroll_to.is_none();
    let mut active_seen = false;
    let mut prefetched_ids = HashSet::new();
    let mut visited = 0u64;
    // a wheel notch scrolls a third of the grid's height
    let scroll_rect = ui.available_rect_before_wrap();
    crate::widgets::register(ui, "grid:scroll", scroll_rect);
    let wheel = wheel_step(ui, egui::Id::unique("grid-wheel"), scroll_rect, scroll_rect.height(), false);
    // The menu key (Shift+F10, the Menu key, a screen reader's Show Menu) on the focused photo opens its menu in this
    // pass: a photo wholly out of view (scrolled away, or not yet in view on the way there) comes wholly into view at
    // once, not gliding, so the menu hangs from it whatever frame the key comes in. Judged at the offset this pass
    // draws from, which a scroll of the last pass has already moved, not where the last pass drew the photo
    let at = egui::scroll_area::State::load(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new("grid-scroll"))).map(|state| state.clamped_offset().y);
    let menu_at = stop_at
        .filter(|&i| ids.get(i).is_some_and(|id| menu_asked(ui.ctx(), egui::Id::unique(cell_key(*id)))))
        .and_then(|i| lay.cells.get(i).copied())
        .zip(at)
        .and_then(|(cell, top)| into_view(cell, top, scroll_rect.height(), total_h, ui.spacing().item_spacing.y));
    let area = egui::ScrollArea::vertical().id_salt("grid-scroll").auto_shrink([false, false]).scroll_source(WHEEL_OFF);
    let area = match menu_at {
        Some(top) => area.vertical_scroll_offset(top),
        None => area,
    };
    area.show_viewport(ui, |ui, viewport| {
        let limit = (total_h - viewport.height()).max(0.0);
        let target = pages.iter().fold(viewport.top(), |y, step| (y + step * viewport.height()).clamp(0.0, limit));
        let delta = wheel + vec2(0.0, viewport.top() - target);
        if delta != egui::Vec2::ZERO {
            ui.scroll_with_delta_animation(delta, egui::style::ScrollAnimation::none());
        }
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), total_h), Sense::hover());
        let origin = area.min;
        app.grid_scroll = Some(viewport.top());
        if let Some(r) = scroll_to {
            ui.scroll_to_rect(r.translate(origin.to_vec2()), None);
        } else if to_top {
            ui.scroll_to_rect(Rect::from_min_size(origin, vec2(1.0, 1.0)), Some(egui::Align::Min));
        }
        let clip = ui.clip_rect();
        let interactions = CellInteractions::new(ui.ctx());
        // Keep the thumbnails for the rows on screen and a screen above and below it. Only the rows in
        // view, and the row beyond each edge, get full cells: the ring of a selected photo reaches into
        // the gap there, and an arrow from an edge row moves the active photo (and the focus on it)
        // into it. The rest of the prefetch only requests thumbnails.
        let prefetch = viewport.expand2(vec2(0.0, viewport.height()));
        let rows = rows_between(&lay.rows, prefetch.top(), prefetch.bottom());
        let in_view = |row: &GridRow| row.bottom + origin.y >= clip.top() && row.top + origin.y <= clip.bottom();
        let built_rows = rows.iter().position(in_view).zip(rows.iter().rposition(in_view)).map(|(first, last)| first.saturating_sub(1)..=last + 1);
        // the stop is built wherever it is, so Tab still reaches the photos when the active one is scrolled away, and
        // the focus can follow a move (Page Down, End) to a photo outside the rows built this pass. Far from the view
        // it is built in its place in the grid's order (before the rows built here, or after them), so a screen
        // reader's list stays in order, and it paints and requests nothing there
        let far_stop = stop_at.filter(|&i| rows.first().is_none_or(|row| i < row.start) || rows.last().is_some_and(|row| i >= row.end));
        let build_far_stop = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
            if let Some(i) = far_stop
                && let (Some(&id), Some(&rect)) = (ids.get(i), lay.cells.get(i))
            {
                let r = rect.translate(origin.to_vec2());
                cell(app, ui, id, r, CellView { square, onscreen: false, ppp, stack: stacks.get(&id).copied(), stop: true, far: true });
            }
        };
        if far_stop.is_some_and(|i| rows.first().is_none_or(|row| i < row.start)) {
            build_far_stop(app, ui);
        }
        for (n, row) in rows.iter().enumerate() {
            let near = built_rows.as_ref().is_some_and(|built| built.contains(&n));
            for i in row.start..row.end {
                let (Some(&id), Some(&rect)) = (ids.get(i), lay.cells.get(i)) else { continue };
                visited += 1;
                if !rect.intersects(prefetch) && stop_at != Some(i) {
                    continue;
                }
                prefetched_ids.insert(id);
                let r = rect.translate(origin.to_vec2());
                let onscreen = rect.intersects(viewport);
                active_seen |= onscreen && Some(id) == active;
                let stop = stop_at == Some(i);
                if near || stop || r.intersects(clip) || interactions.keeps_near(&ids, i, "cell", crate::thumb::Surface::Grid) {
                    cell(app, ui, id, r, CellView { square, onscreen, ppp, stack: stacks.get(&id).copied(), stop, far: false });
                } else {
                    request_cell_thumb(app, id, cell_image_rect(r, square), ppp, onscreen);
                }
            }
        }
        if far_stop.is_some_and(|i| rows.last().is_some_and(|row| i >= row.end)) {
            build_far_stop(app, ui);
        }
        // date headers (top to bottom); the current group's header sticks to the top while its
        // photos scroll by
        let first = lay.headers.partition_point(|h| h.bottom() < viewport.top());
        for (g, hr) in lay.headers.iter().enumerate().skip(first) {
            if hr.top() > viewport.bottom() {
                break;
            }
            if let Some(run) = runs.get(g) {
                group_header(app, ui, run, &ids, hr.translate(origin.to_vec2()), false);
            }
        }
        let sticky = lay.headers.partition_point(|h| h.top() <= viewport.top()).checked_sub(1);
        if let Some(g) = sticky
            && let Some(head) = lay.headers.get(g)
            && head.top() < viewport.top()
            && let Some(run) = runs.get(g)
        {
            // pushed up by the next header as it arrives
            let next_top = lay.headers.get(g + 1).map(|h| h.top()).unwrap_or(f32::INFINITY);
            let y = viewport.top().min(next_top - HEADER_H);
            let hr = Rect::from_min_size(pos2(0.0, y), vec2(area.width(), HEADER_H)).translate(origin.to_vec2());
            group_header(app, ui, run, &ids, hr, true);
        }
    });
    // remembered for a new order next pass: the active photo is on screen, or a scroll to it was just asked
    // for and may still be gliding (`SCROLL_SETTLE`)
    let now = ui.ctx().input(|i| i.time);
    let settled = if scroll_to.is_some() {
        (true, now + SCROLL_SETTLE)
    } else if to_top {
        (false, 0.0)
    } else {
        (active_seen || now < settle_until, settle_until)
    };
    ui.ctx().data_mut(|d| d.insert_temp(seen_key, settled));
    app.caches.grid_stats.cells_visited += visited;
    app.renderer.evict_thumbs(&prefetched_ids);
    // never painted
    let _ = (Color32::BLACK, StrokeKind::Inside, Stroke::NONE);
}

/// How long a scroll to the active photo may glide (egui's scroll animation lasts a fraction of a second):
/// until then the photo counts as being on screen for the next new order.
const SCROLL_SETTLE: f64 = 0.5;

/// What a scrolling photo strip (the grid, the filmstrip) showed last pass, to tell what changed.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Seen {
    pub active: Option<PhotoId>,
    pub source: lightcraft_engine::LibrarySource,
    /// Which order the photos were in (key, direction, shuffle seed): see [`arrangement`].
    pub order: (SortKey, bool, u64),
    /// The date grouping chosen, and what it comes to at the thumbnail size (`Auto` is days, months or years).
    pub group: GroupBy,
    pub shown: GroupBy,
}

impl Seen {
    /// What the grid shows: the order and the date headers that lay it out.
    pub(crate) fn grid(app: &LightcraftApp) -> Self {
        Self::of(&app.session.view_sort(), app.session.source, app.session.selection.active, Some(app.ui.thumb_size))
    }

    /// What the filmstrip shows: the order (it has no date headers).
    pub(crate) fn strip(app: &LightcraftApp) -> Self {
        Self::of(&app.session.view_sort(), app.session.source, app.session.selection.active, None)
    }

    /// `thumb_size` is the grid's thumbnail size, which resolves its date grouping; `None` is the filmstrip.
    fn of(sort: &lightcraft_catalog::Sort, source: lightcraft_engine::LibrarySource, active: Option<PhotoId>, thumb_size: Option<f32>) -> Self {
        let (order, group) = arrangement(sort, source, thumb_size.is_some());
        let shown = thumb_size.map_or(group, |size| resolve_group(group, size));
        Seen { active, source, order, group, shown }
    }
}

/// What the person chose that moves the photos in this source: the key, the direction and (only for a
/// shuffle) its seed; and, in the grid, the date grouping of a source that shows date headers (a date
/// key, Recently Added; not Recently Deleted), which moves photos around the layout though not in the
/// order. Recently Added is always newest import first, so its sort does not matter. A seed or grouping
/// the view ignores changes nothing the person can see. (`Auto` is compared as `Auto`, not as the day,
/// month or year it comes to at this thumbnail size, so dragging the size slider never counts.)
fn arrangement(sort: &lightcraft_catalog::Sort, source: lightcraft_engine::LibrarySource, grid: bool) -> ((SortKey, bool, u64), GroupBy) {
    use lightcraft_engine::LibrarySource;
    let order = match source {
        LibrarySource::RecentlyAdded => (SortKey::ImportDate, false, 0),
        _ => (sort.key, sort.ascending, if sort.key == SortKey::Random { sort.seed } else { 0 }),
    };
    let dated = match source {
        LibrarySource::RecentlyDeleted => false,
        LibrarySource::RecentlyAdded => true,
        _ => matches!(sort.key, SortKey::CaptureDate | SortKey::ImportDate | SortKey::EditDate),
    };
    (order, if grid && dated { sort.group } else { GroupBy::Auto })
}

/// What a scrolling photo strip does on this pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Follow {
    /// The scroll position is the user's.
    Stay,
    /// Bring the active photo into view.
    Active,
    /// The person asked for another arrangement (a sort, a reshuffle, a date grouping) and nothing
    /// else changed: the photos moved. The grid brings the active photo into view if it was on screen
    /// before, else it starts over at the top. The filmstrip has no start-over: it centres the active
    /// photo when it is outside the strip's view, and does nothing without an active photo.
    NewOrder,
}

/// Should a scrolling photo strip (`key`: the grid, the filmstrip) bring the active photo into
/// view on this pass? Yes when the active photo changed since the strip was last drawn, or when
/// the strip was not drawn on the previous pass (view switch, panel shown again), or when the
/// person asked for another arrangement (sort key, direction, shuffle or date grouping; the grid
/// then brings the photo into view only if it was on screen, else starts at the top, see
/// [`Follow::NewOrder`]). Otherwise the scroll position
/// is the user's: time passing, finished renders, edits to the photo (even one that moves it in
/// the order, a rating under a rating sort) or a released scroll bar never move it (issue #11).
pub(crate) fn follow_active(ctx: &egui::Context, key: egui::Id, now: Seen) -> Follow {
    let pass = ctx.cumulative_pass_nr();
    let last: Option<(Seen, u64)> = ctx.data(|d| d.get_temp(key));
    ctx.data_mut(|d| d.insert_temp(key, (now, pass)));
    match last {
        Some((was, drawn)) => follow_changed(was, drawn, now, pass),
        None => Follow::Active,
    }
}

/// Scroll when the active photo changes, the strip was not drawn last pass, or the same photo
/// sits in a different library source (another album) (#1142); a new order alone is [`Follow::NewOrder`].
pub(crate) fn follow_changed(was: Seen, drawn: u64, now: Seen, pass: u64) -> Follow {
    // another grouping counts when the choice changed and what it comes to at this size did too
    // (`Month` picked while `Auto` already comes to months lays out nothing again; `Day` is not `Auto`
    // at day size, which folds sparse neighbouring days into one header)
    let regrouped = was.group != now.group && was.shown != now.shown;
    if was.active != now.active || was.source != now.source || drawn + 1 < pass {
        Follow::Active
    } else if was.order != now.order || regrouped {
        Follow::NewOrder
    } else {
        Follow::Stay
    }
}

/// How far a mouse wheel scrolls a photo strip this frame (`area`: its rect on screen; `span`: its visible height, or
/// width when `sideways`), for `Ui::scroll_with_delta_animation` inside its `ScrollArea`, which reads no wheel itself
/// ([`WHEEL_OFF`]). A notch scrolls [`crate::theme::WHEEL_STRIP_SHARE`] (a third) of `span`, as in Lightroom (about two
/// rows of a six-row grid), instead of the [`crate::theme::WHEEL_LINE_POINTS`] a side panel scrolls. Not whole rows:
/// the photos land somewhere else after each notch, so the move shows. It jumps at once instead of gliding, so the
/// photos stay sharp while scrolling. Trackpads report points and scroll those points. A vertical wheel scrolls a
/// `sideways` strip. A wheel with Cmd, Ctrl or Alt held is no scroll here (it zooms, or is someone else's).
pub(crate) fn wheel_step(ui: &egui::Ui, _key: egui::Id, area: Rect, span: f32, sideways: bool) -> egui::Vec2 {
    if !ui.rect_contains_pointer(area) || !span.is_finite() {
        return egui::Vec2::ZERO;
    }
    let step = span * crate::theme::WHEEL_STRIP_SHARE;
    let delta = ui.input(|i| {
        i.events.iter().fold(egui::Vec2::ZERO, |sum, e| match e {
            egui::Event::MouseWheel { unit, delta, modifiers, .. }
                if delta.is_finite() && !modifiers.command && !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd =>
            {
                match unit {
                    egui::MouseWheelUnit::Line if *modifiers == egui::Modifiers::NONE => sum + *delta * step,
                    egui::MouseWheelUnit::Line => sum,
                    egui::MouseWheelUnit::Point => sum + *delta,
                    egui::MouseWheelUnit::Page => sum + *delta * span,
                }
            }
            _ => sum,
        })
    });
    if sideways { egui::vec2(delta.x + delta.y, 0.0) } else { egui::vec2(0.0, delta.y) }
}

/// Have the grid and the filmstrip bring the active photo into view on their next pass, as if it
/// had just changed (Show in Folders, when the photo was already active in a folder already shown).
pub(crate) fn follow_active_again(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove::<(Seen, u64)>(egui::Id::unique("grid-follow-active"));
        d.remove::<(Seen, u64)>(egui::Id::unique("film-follow-active"));
    });
}

/// The scroll sources of the photo strips' `ScrollArea`s: the bar and touch drags, but not the wheel, which
/// [`wheel_step`] reads (egui's own glide of a notch would add to the notch's third).
pub(crate) const WHEEL_OFF: egui::scroll_area::ScrollSource =
    egui::scroll_area::ScrollSource { scroll_bar: true, drag: egui::scroll_area::DragScroll::OnTouch, mouse_wheel: false };

/// Height of a date header row (points).
pub const HEADER_H: f32 = 40.0;

/// Cell rectangles (one per photo, in order), date-header rectangles (one per group, top to
/// bottom), the rows of cells (top to bottom, for finding the visible ones by binary search) and
/// the total height of the grid content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridLayout {
    pub cells: Vec<Rect>,
    pub headers: Vec<Rect>,
    pub rows: Vec<GridRow>,
    pub height: f32,
}

/// The cell straight above (`down` false) or below cell `i`: in the adjacent row, the one whose
/// centre is nearest horizontally (justified rows don't line up in columns). None in the first /
/// last row or for an index outside the layout.
pub fn vertical_neighbor(lay: &GridLayout, i: usize, down: bool) -> Option<usize> {
    // Rows of groups in list order are sorted by index, so a binary search finds the row; a layout whose
    // groups run in another order than their indices falls back to a scan.
    let row = lay.rows.partition_point(|r| r.end <= i);
    let row = match lay.rows.get(row) {
        Some(r) if (r.start..r.end).contains(&i) => row,
        _ => lay.rows.iter().position(|r| (r.start..r.end).contains(&i))?,
    };
    let next = if down { row.checked_add(1)? } else { row.checked_sub(1)? };
    let target = lay.rows.get(next)?;
    let x = lay.cells.get(i)?.center().x;
    (target.start..target.end).filter_map(|k| Some((k, (lay.cells.get(k)?.center().x - x).abs()))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(k, _)| k)
}

/// Up / Down in the grids: the photo in the cell above / below the active one in the grid as last
/// laid out, and how many photos `library.up` / `library.down` move to reach it; None when the
/// grid isn't laid out for the current photos, or (Photo Grid's justified rows) when the catalog
/// changed since the shapes were read, so a crop or rotation may not be in the rows yet. The step
/// is then one photo, as in the filmstrip. A cell that stays put (top / bottom row) is the active
/// photo itself, 0 photos away.
pub fn row_move(app: &mut LightcraftApp, down: bool) -> Option<(PhotoId, u64)> {
    if !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid) {
        return None;
    }
    let active = app.session.selection.active?;
    let (key, lay) = app.caches.grid.layout.as_ref()?;
    let (generation, ids) = app.session.visible_shared();
    if key.0.0 != generation {
        return None;
    }
    // a crop or rotation keeps the list and its generation, and reaches the justified rows only when
    // the grid is next drawn (`GridCache::reshape`); square cells have no shape to fall behind
    let square = key.3;
    if !square && app.caches.grid.read_revision() != Some(app.session.catalog.revision) {
        return None;
    }
    let i = app.session.visible_position(generation, &ids, active)?;
    // at the top / bottom row there's no cell to go to: stay put rather than step sideways
    let j = vertical_neighbor(lay, i, down).unwrap_or(i);
    Some((*ids.get(j)?, j.abs_diff(i) as u64))
}

/// One row of cells: `cells[start..end]`, between `top` and `bottom`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridRow {
    pub top: f32,
    pub bottom: f32,
    pub start: usize,
    pub end: usize,
}

/// The grouping actually shown: `Auto` is days with large thumbnails (`GroupBy::Auto` itself, which
/// folds neighbouring sparse days of a month under one header), months with medium ones and years
/// when zoomed far out. An explicit day, month or year is never folded.
pub fn resolve_group(by: GroupBy, thumb_size: f32) -> GroupBy {
    match by {
        GroupBy::Auto if thumb_size >= 150.0 => GroupBy::Auto,
        GroupBy::Auto if thumb_size >= 110.0 => GroupBy::Month,
        GroupBy::Auto => GroupBy::Year,
        other => other,
    }
}

/// Lay out the grid: `aspects` (width / height per photo; ignored for the square grid) in
/// `groups` (`(start, count)` runs; empty = one group without a header), `avail_w` wide, rows
/// about `target` high (square cells about `target` wide). Every group starts on a new row
/// below its header. Justified rows fill the width exactly except a group's last row, which keeps
/// the target height.
pub fn layout(aspects: &[f32], groups: &[(usize, usize)], avail_w: f32, target: f32, square: bool) -> GridLayout {
    let n = aspects.len();
    let whole = [(0, n)];
    let (groups, headed) = if groups.is_empty() { (&whole[..], false) } else { (groups, true) };
    let gap = if square { 1.0 } else { 6.0 };
    let mut out = GridLayout { cells: vec![Rect::NOTHING; n], headers: Vec::with_capacity(groups.len()), rows: Vec::new(), height: 0.0 };
    let mut y = 4.0f32;
    for &(start, count) in groups {
        let end = (start + count).min(n);
        if headed {
            out.headers.push(Rect::from_min_size(pos2(0.0, y), vec2(avail_w + 8.0, HEADER_H)));
            y += HEADER_H;
        }
        if start >= end {
            continue;
        }
        if square {
            let cols = ((avail_w + gap) / (target + gap)).floor().max(1.0);
            let cw = (avail_w - gap * (cols - 1.0)) / cols;
            for i in start..end {
                let k = (i - start) as f32;
                let (c, r) = (k % cols, (k / cols).floor());
                out.cells[i] = Rect::from_min_size(pos2(4.0 + c * (cw + gap), y + r * (cw + gap)), vec2(cw, cw));
            }
            let per_row = (cols as usize).max(1);
            for (r, row_start) in (start..end).step_by(per_row).enumerate() {
                let top = y + r as f32 * (cw + gap);
                out.rows.push(GridRow { top, bottom: top + cw, start: row_start, end: (row_start + per_row).min(end) });
            }
            let rows = ((end - start) as f32 / cols).ceil();
            y += rows * (cw + gap);
        } else {
            // justified rows: accumulate aspect ratios until the row is full
            let mut i = start;
            while i < end {
                let mut sum = 0.0;
                let mut j = i;
                while j < end {
                    sum += aspects[j].max(0.05);
                    let h = (avail_w - gap * (j - i) as f32) / sum;
                    j += 1;
                    if h <= target {
                        break;
                    }
                }
                let row_h = (avail_w - gap * (j - i - 1) as f32) / sum;
                let h = if j < end || row_h <= target { row_h } else { target };
                let mut x = 4.0;
                for k in i..j {
                    let w = aspects[k].max(0.05) * h;
                    out.cells[k] = Rect::from_min_size(pos2(x, y), vec2(w, h));
                    x += w + gap;
                }
                out.rows.push(GridRow { top: y, bottom: y + h, start: i, end: j });
                y += h + gap;
                i = j;
            }
        }
        if headed {
            y += 8.0;
        }
    }
    out.height = y;
    out
}

/// The ring round a selected photo, drawn outside `photo`. The active one is 3 pt in
/// [`Tokens::ring_active`] with a 1 pt line in [`Tokens::ring_inner`] over its inner edge, against
/// the photo (so the ring reads on a white photo and on a black one). The others are a single 1.5 pt line in
/// [`Tokens::ring_selected`]; the two are told apart by weight, not by lightness alone.
pub(crate) fn selection_ring(p: &egui::Painter, t: &Tokens, photo: Rect, state: lightcraft_engine::SelectionState) {
    use lightcraft_engine::SelectionState;
    match state {
        SelectionState::Active => {
            // both on the same rect, so no seam opens between them at a fractional scale
            p.rect_stroke(photo, 0.0, Stroke::new(3.0, t.ring_active), StrokeKind::Outside);
            p.rect_stroke(photo, 0.0, Stroke::new(1.0, t.ring_inner), StrokeKind::Outside);
        }
        SelectionState::Selected => {
            p.rect_stroke(photo, 0.0, Stroke::new(1.5, t.ring_selected), StrokeKind::Outside);
        }
        SelectionState::NotSelected => {}
    }
}

/// A date header: "Wednesday, 30 September 2026 · 12 photos" (a fold of sparse days reads
/// "September 2026, 1–18 · 5 photos"). Clicking it selects the group (Cmd/Shift: adds to the
/// selection).
fn group_header(app: &mut LightcraftApp, ui: &mut egui::Ui, run: &DateRun, ids: &[PhotoId], r: Rect, pinned: bool) {
    let t = Tokens::get(ui.ctx());
    // the header's name is the text it shows (date, then count), so Voice Control's "click Sunday" finds it
    let label = crate::i18n::date_group_label(&run.key, false);
    let n = run.count;
    let count = crate::i18n::tr_format!("· {n} photo{}", if n == 1 { "" } else { "s" }, n = n);
    // sizing and SDK measuring passes only paint: they sense, publish and act on nothing
    let resp = host::live(ui).then(|| host::target(ui, ("group-header", run.start, pinned), r, host::Target::new(format!("{label} {count}"))));
    if !pinned && let Some(resp) = &resp {
        crate::widgets::register_response(format!("group:{}", if run.key.is_empty() { "unknown" } else { &run.key }), r, resp);
    }
    let hovered = resp.as_ref().is_some_and(|resp| resp.hovered());
    let p = ui.painter();
    if pinned {
        p.rect_filled(r, 0.0, t.canvas);
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0, t.divider));
    }
    let g = p.layout_no_wrap(label, Tokens::role(ui, TypeRole::Title), if hovered { t.text } else { t.text_label });
    let x = r.left() + 8.0;
    let gw = g.size().x;
    p.galley(pos2(x, r.center().y - g.size().y / 2.0), g, t.text);
    p.text(pos2(x + gw + 10.0, r.center().y), Align2::LEFT_CENTER, count, Tokens::role(ui, TypeRole::Label), t.text_dim);
    if resp.is_some_and(|resp| resp.clicked()) {
        let group: Vec<u64> = ids[run.start..(run.start + run.count).min(ids.len())].iter().map(|p| p.0).collect();
        let m = ui.input(|i| i.modifiers);
        let mode = if m.command || m.shift { "add" } else { "replace" };
        let _ = app.run("library.select", json!({"ids": group, "mode": mode}));
    }
}

/// Request a grid/filmstrip thumbnail at `priority`. An unedited raw without a thumbnail texture
/// gets its embedded camera preview, and the render of the raw behind it follows in the background
/// — except where that render would only redraw what the embedded JPEG already shows (see
/// [`lightcraft_engine::media::Session::embedded_thumb_is_final`]), which for a folder of raws on a
/// network share is the difference between reading every file whole and reading a preview each.
pub fn request_thumb(app: &mut LightcraftApp, id: PhotoId, size: usize, priority: u32) {
    request_thumb_with(app, id, size, priority, true);
}

/// [`request_thumb`] for the loupe's look-ahead too: with `fallback` false, an unedited raw's camera
/// preview that can't be read is not made good by developing the original (its room was not set
/// aside, see `NeighbourPlan::thumbnail_fallback`), and nothing is recorded as failed: a view that
/// asks for the thumbnail later gets the ordinary fallback.
pub(crate) fn request_thumb_with(app: &mut LightcraftApp, id: PhotoId, size: usize, priority: u32, fallback: bool) {
    // (the grid's trim keeps what any view asked for in this frame or the last, see `evict_thumbs`)
    app.renderer.thumb_asked(id);
    // A slider drag changes the photo every frame: its thumbnail follows once the drag ends, so its
    // renders (a raw decode the first time) don't compete with the loupe's drafts.
    if app.session.interaction.as_ref().is_some_and(|i| i.photo == id) && app.renderer.thumb(id).is_some() {
        return;
    }
    let bucket = lightcraft_engine::media::thumb_bucket(size);
    if let Some(photo) = app.session.catalog.photo(id)
        && app.renderer.thumb_current(photo, bucket, priority)
    {
        return;
    }
    // The camera's embedded preview is this photo's thumbnail (unedited raw): once its quick render
    // has arrived there is nothing left to ask for. Without this the grid would rebuild the render
    // job — and its cache key — on every frame, which is what the embedded-thumbnail record settles.
    if let Some(photo) = app.session.catalog.photo(id)
        && (app.renderer.thumb_quick_is_final(photo, bucket, priority) || app.renderer.thumb_quick_pending(photo, bucket, priority))
    {
        return;
    }
    // Several cells can show one photo at different sizes (a print page's cells). Before any
    // thumbnail arrives, a caller at another bucket would replace the pending request every frame
    // and restart it, so none of them ever gets a picture: keep the request in flight. A higher
    // priority caller may take it over once; the caller it replaced then coalesces behind it.
    if let Some(photo) = app.session.catalog.photo(id)
        && app.renderer.thumb_pending_other_bucket(photo, bucket, priority)
    {
        return;
    }
    let Some(job) = app.session.thumb_job(id, size) else { return };
    #[cfg(test)]
    {
        app.renderer.thumb_jobs_built += 1;
    }
    let mut quick = if app.renderer.textures.contains_key(&Slot::Thumb(id)) { None } else { app.session.quick_thumb_job(&job) };
    // (a thumbnail left behind by an edit undone suppresses the preview request, and the direct render
    // below would develop the original: not for a request made without room for that)
    if !fallback && quick.is_none() && app.session.catalog.photo(id).is_some_and(|p| app.session.embedded_thumb_is_final(p)) {
        return;
    }
    // A cached render is a stand-in for whatever comes next; an embedded camera preview of an
    // unedited raw is the picture itself, so no sensor decode is scheduled behind it.
    let embedded_is_final =
        quick.is_some() && app.session.catalog.photo(id).is_some_and(|p| skips_the_real_render(app.session.embedded_thumb_is_final(p), true));
    let deferred = embedded_is_final && !fallback;
    if deferred && let Some(q) = quick.as_mut() {
        q.small = None;
    }
    if let Some(photo) = app.session.catalog.photo(id) {
        if embedded_is_final {
            app.renderer.remember_embedded_thumb(photo, bucket, job.key, priority);
        } else {
            app.renderer.remember_thumb(photo, bucket, job.key, quick.is_some(), priority);
        }
    }
    match quick {
        Some(q) => {
            let before = app.renderer.request_id(Slot::ThumbQuick(id));
            app.renderer.request_quick(Slot::ThumbQuick(id), q, priority + 1);
            if deferred {
                app.renderer.note_deferred_fallback(Slot::ThumbQuick(id), before);
            }
            if !embedded_is_final && !app.renderer.is_pending(Slot::ThumbQuick(id)) {
                app.renderer.request(Slot::Thumb(id), job, BACKGROUND_THUMB_PRIORITY);
            }
        }
        None => app.renderer.request(Slot::Thumb(id), job, priority),
    }
}

/// Whether a photo's grid thumbnail is already the picture it should show, so the render of the raw
/// behind it is skipped. `embedded_is_final` is the engine's answer
/// ([`lightcraft_engine::media::Session::embedded_thumb_is_final`]: the photo is an unedited raw
/// whose camera JPEG the viewer is showing) and `from_embedded` says the stand-in actually came from
/// the embedded preview rather than a cached render of the file.
///
/// Skipping matters where the file is expensive to read: decoding a 56 MB Fuji RAF to draw a 512 px
/// thumbnail — which the 4 416 × 2 944 embedded JPEG already covers — cost 45 s a photo over a
/// 1.2 MB/s share, and the queue it built delayed the render the user was waiting for.
pub(crate) fn skips_the_real_render(embedded_is_final: bool, from_embedded: bool) -> bool {
    embedded_is_final && from_embedded
}

/// Rendered thumbnails replacing embedded previews: after everything on screen.
pub const BACKGROUND_THUMB_PRIORITY: u32 = 3;

/// What can still need a cell that is out of view, from the last pass and the input of this one:
/// a press, drag or accessibility action aimed at it, the keyboard focus on it (and Tab's next
/// stop either side of it), or its open context menu.
pub(super) struct CellInteractions {
    ctx: egui::Context,
    ids: Vec<egui::Id>,
    focus: Option<egui::Id>,
    accesskit: Vec<egui::accesskit::NodeId>,
    /// Some layer is open, so a cell's menu may be.
    layers: bool,
}

impl CellInteractions {
    pub(super) fn new(ctx: &egui::Context) -> Self {
        let mut ids: Vec<_> = ctx.interaction_snapshot(|i| [i.clicked, i.long_touched, i.dragged, i.drag_stopped].into_iter().flatten().collect());
        let focus = ctx.memory(|m| m.focused());
        ids.extend(focus);
        let (press, accesskit) = ctx.input(|i| {
            let requests = i.events.iter().filter_map(|event| match event {
                egui::Event::AccessKitActionRequest(request) if request.target_tree == egui::accesskit::TreeId::ROOT => Some(request.target_node),
                _ => None,
            });
            (i.pointer.any_down() || i.pointer.any_released(), requests.collect())
        });
        if press {
            // Keep a held press even before egui decides whether it is a click or a drag.
            let targets = craft::ui::runtime::pointer::with_pass_pointer(ctx, |p| p.press_targets);
            ids.extend([targets.click, targets.drag].into_iter().flatten());
        }
        let layers = craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Any);
        Self { ctx: ctx.clone(), ids, focus, accesskit, layers }
    }

    /// The cell of `id` (its widgets are `key` and the stack badge of `surface`) is the target of input
    /// or has its context menu open.
    pub(super) fn keeps(&self, id: PhotoId, key: &str, surface: crate::thumb::Surface) -> bool {
        if self.ids.is_empty() && self.accesskit.is_empty() && !self.layers {
            return false;
        }
        let cell = egui::Id::unique((key, id.0));
        let badge = surface.stack_badge_id(id);
        // (the menu of a cell or of its badge hangs from the cell's own response)
        [cell, badge].into_iter().any(|id| self.ids.contains(&id) || self.accesskit.contains(&id.accesskit_id()))
            || (self.layers && [cell, badge].into_iter().any(|opener| craft::ui::contract::overlay::opened_from(&self.ctx, opener)))
    }

    /// [`Self::keeps`] the cell at `ids[at]`, or the keyboard focus is on a cell next to it in the photos' order:
    /// Tab and Shift+Tab go to a stop built in the last pass.
    pub(super) fn keeps_near(&self, ids: &[PhotoId], at: usize, key: &str, surface: crate::thumb::Surface) -> bool {
        if self.keeps(ids[at], key, surface) {
            return true;
        }
        let Some(focus) = self.focus else { return false };
        [at.checked_sub(1), at.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|i| ids.get(i))
            .any(|id| focus == egui::Id::unique((key, id.0)) || focus == surface.stack_badge_id(*id))
    }
}

fn cell_image_rect(r: Rect, square: bool) -> Rect {
    if square { Rect::from_min_max(r.min + vec2(10.0, 24.0), r.max - vec2(10.0, 10.0)) } else { r }
}

fn cell(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, r: Rect, view: CellView) {
    let CellView { square, onscreen, ppp, stack, stop, far } = view;
    let t = Tokens::get(ui.ctx());
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    let state = app.session.selection.state_of(id);
    let selected = state != lightcraft_engine::SelectionState::NotSelected;
    let p = ui.painter();
    if square && !far {
        let base = if selected { t.cell_selected } else { t.cell };
        p.rect_filled(r, 0.0, crate::theme::label_background(base, photo.label, selected));
    }
    let flags = ThumbFlags { state, onscreen, ppp, aspect: photo_aspect(Some(&*photo)) };
    // (a far stop is out of view and out of the prefetch: no thumbnail request for it)
    let (photo_rect, failure) =
        if far { (cell_image_rect(r, square), None) } else { paint_cell_thumbnail(app, p, &t, id, cell_image_rect(r, square), flags) };
    let mut spoken = photo_spoken(&app.session.catalog, &photo);
    if thumb_loading(app, id) {
        spoken.push_str(&format!(", {}", crate::i18n::tr("Thumbnail loading")));
    }
    // sizing and SDK measuring passes only paint: they sense, publish and act on nothing. A selectable list item, as
    // the filmstrip's thumbnail (`widgets::announce_cell`)
    let mut target = host::Target::new(spoken).drag().selected(selected).list_item();
    if let Some(note) = deleted_note(&photo) {
        // (`photo_spoken` ends with it)
        target = target.tooltip_in_name(note);
    }
    // the grid's one Tab stop is the active photo's cell (see `show_inner`); the others take the pointer only
    let target = if stop { target } else { target.pointer_only() };
    let resp = host::live(ui).then(|| host::target(ui, cell_key(id), r, target));
    if let Some(resp) = &resp {
        crate::widgets::register_response(format!("thumb:{}", id.0), r, resp);
        super::second::thumbnail(app, id, resp);
        if stop {
            ui.ctx().data_mut(|d| d.insert_temp(grid_stop_key(), PhotoStop { widget: resp.id, photo: id }));
            // (the shortcuts have usually done this already, before the photo keys of the pass: `sync_photo_focus`)
            // (only on the stop: a photo key of the pass may have made another photo active and the stop since)
            enter_by_key(app, ui.ctx(), resp.id, id);
        }
        follow_focus(ui.ctx(), resp, id, app.session.active());
    }
    if far {
        // (still the focused photo's target there, for a screen reader's Click: it names the photo, so it selects it)
        if let Some(resp) = &resp {
            cell_interaction(app, ui, resp, id, None);
        }
        return;
    }
    let hovered = resp.as_ref().is_some_and(|resp| resp.hovered());
    let p = ui.painter();
    // labels and badges
    paint_cell_caption(app, p, &t, &photo, r, square);
    // Stars on hover: the decision marks (flag, colour label) always show; the stars and the edited
    // mark only while the photo is hovered or selected, so a mostly rated library stays clean.
    let engaged = hovered || selected;
    let (show_marks, show_extras) = match app.ui.settings.grid_badges {
        crate::state::GridBadges::Auto => (true, engaged),
        crate::state::GridBadges::Always => (true, true),
        crate::state::GridBadges::Never => (false, false),
    };
    let overlay = crate::thumb::Thumb {
        marks_scale: 1.0,
        surface: crate::thumb::Surface::Grid,
        photo: &photo,
        rect: photo_rect,
        stack,
        marks: show_marks,
        extras: show_extras,
        hot: engaged,
        failure,
        surround: square,
    };
    let badge = crate::thumb::overlay(app, ui, &overlay);
    if let Some(resp) = &resp {
        cell_interaction(app, ui, resp, id, badge);
    }
}

/// Whether a request for the menu of `widget` (Shift+F10, the Menu key, a screen reader's Show Menu) came this pass.
fn menu_asked(ctx: &egui::Context, widget: egui::Id) -> bool {
    use craft::ui::runtime::keys::{Intent, intents_of};
    intents_of(ctx, Some(widget), false).untaken(&Intent::ContextMenu)
}

/// The scroll offset that puts `cell` (in the grid's content), wholly out of a view `height` high scrolled to `top`,
/// wholly in it, moving as little as a scroll to the active photo does (with the same `gap`); `None` when some of it is
/// in view (a menu hangs from that part, as from a right click). `total` is the content's height.
fn into_view(cell: Rect, top: f32, height: f32, total: f32, gap: f32) -> Option<f32> {
    let to = if cell.bottom() <= top {
        cell.top() - gap
    } else if cell.top() >= top + height {
        cell.bottom() + gap - height
    } else {
        return None;
    };
    Some(to.clamp(0.0, (total - height).max(0.0)))
}

/// Where the grid's Tab stop is, `active`'s place among the `generation`'s photos (`lookup`), or `None` when it is not
/// among them (filtered out). A miss is remembered for the generation and the active photo, so a library of n photos
/// whose active photo the filter hides costs one scan of n ids when that changes, not one on every pass.
fn stop_position(ctx: &egui::Context, generation: u64, active: Option<PhotoId>, lookup: impl FnOnce(PhotoId) -> Option<usize>) -> Option<usize> {
    let active = active?;
    let key = egui::Id::unique("lc-grid-stop-miss");
    if ctx.data(|d| d.get_temp::<(u64, PhotoId)>(key)) == Some((generation, active)) {
        return None;
    }
    let at = lookup(active);
    ctx.data_mut(|d| {
        if at.is_none() {
            d.insert_temp(key, (generation, active));
        } else {
            d.remove::<(u64, PhotoId)>(key);
        }
    });
    at
}

/// A photo surface's Tab stop as the last pass built it: its widget and its photo. The grid's is the active photo's
/// cell, the Detail view's its photo.
#[derive(Clone, Copy)]
struct PhotoStop {
    widget: egui::Id,
    photo: PhotoId,
}

fn grid_stop_key() -> egui::Id {
    egui::Id::unique("lc-grid-tab-stop")
}

fn detail_stop_key() -> egui::Id {
    egui::Id::unique("lc-detail-tab-stop")
}

/// Registers the Detail view's photo, `widget` showing `photo`, as a photo surface's Tab stop, so the focus Tab brings
/// to it counts as the photo's from the start of the next pass: see [`sync_photo_focus`].
pub(crate) fn register_detail_stop(ctx: &egui::Context, widget: egui::Id, photo: PhotoId) {
    ctx.data_mut(|d| d.insert_temp(detail_stop_key(), PhotoStop { widget, photo }));
}

/// Whether the grid's stop `widget`, the cell of `photo`, gained the focus this pass from the keyboard (Tab,
/// Shift+Tab), not a click. When it did and `photo` is not the active one (the stop fell back to the first photo
/// because the active one is filtered out of the grid), the selection follows the focus, so the photo keys act on the
/// photo that is announced, not on a hidden one.
fn enter_by_key(app: &mut LightcraftApp, ctx: &egui::Context, widget: egui::Id, photo: PhotoId) {
    if entered_by_key(ctx, widget) && app.session.active() != Some(photo) {
        let _ = app.run("library.select", serde_json::json!({"ids": [photo.0], "active": photo.0}));
    }
}

/// Whether `widget` gained the keyboard focus this pass from the keyboard (Tab, Shift+Tab), not a click.
fn entered_by_key(ctx: &egui::Context, widget: egui::Id) -> bool {
    let gained = ctx.memory(|m| m.focused() == Some(widget) && !m.had_focus_last_frame(widget));
    gained && !ctx.input(|i| i.pointer.any_pressed() || i.pointer.any_released())
}

/// The key of `photo`'s grid cell, from which its widget's id is made.
fn cell_key(photo: PhotoId) -> (&'static str, u64) {
    ("cell", photo.0)
}

/// Makes a photo surface's Tab stop (the grid's, the Detail view's photo) the photo focus as soon as it has the focus,
/// before the app's shortcuts read this pass's keys. The focus moves at the start of the pass (Tab, Shift+Tab) but the
/// surface is drawn after the shortcuts, so without this an arrow, Home, End, a page key or a rating typed right after
/// the Tab, in the same pass, would find no photo focus and be lost or act on a hidden photo (#5713). On the grid's
/// stop, the photo the focus landed on also becomes the active one.
pub(crate) fn sync_photo_focus(app: &mut LightcraftApp, ctx: &egui::Context) {
    // (a stop from a pass its surface was not drawn in is not registered or lost the focus, so the focus is not on it)
    let focused = ctx.memory(|m| m.focused());
    for key in [grid_stop_key(), detail_stop_key()] {
        let Some(stop) = ctx.data(|d| d.get_temp::<PhotoStop>(key)) else { continue };
        if focused != Some(stop.widget) {
            continue;
        }
        if key == grid_stop_key() {
            enter_by_key(app, ctx, stop.widget, stop.photo);
        }
        let gained = ctx.memory(|m| !m.had_focus_last_frame(stop.widget));
        // the Detail photo keeps the arrows from egui's focus moves at once, not only from its draw on (the framework
        // already cancels the arrow focus move of the pass a Tab moved the focus in)
        if gained && key == detail_stop_key() {
            ctx.memory_mut(|m| m.request_focus_with_filter(stop.widget, PHOTO_KEYS));
        }
        record_photo_focus(ctx, stop.widget, gained, Some(stop.photo));
    }
}

/// The keys a focused photo surface keeps from egui's focus moves: the arrows are the photos'.
pub(crate) const PHOTO_KEYS: egui::EventFilter = egui::EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: false };

/// The photo surface that had the keyboard focus (a grid cell, the Detail view's photo), with the photo that was active
/// then and the pass it was recorded in.
#[derive(Clone, Copy)]
struct PhotoFocus {
    widget: egui::Id,
    active: Option<PhotoId>,
    pass: u64,
}

fn photo_focus_key() -> egui::Id {
    egui::Id::unique("lc-photo-surface-focus")
}

/// Records that `response`, a photo surface (a grid cell, the Detail view's photo), has the keyboard focus, with
/// `active`, the active photo when the focus came to it: [`photos_have_focus`] then holds, so the photo keys reach
/// photo navigation. While the surface keeps the focus it keeps the photo it was recorded with, so [`follow_focus`]
/// and [`photo_changed_under_focus`] see the active photo change whichever surface is drawn first; a surface that
/// gains the focus again is recorded afresh.
pub(crate) fn mark_photo_focus(ctx: &egui::Context, response: &egui::Response, active: Option<PhotoId>) {
    if !response.has_focus() {
        return;
    }
    // (read before the lock: the focus lives in the same context)
    record_photo_focus(ctx, response.id, response.gained_focus(), active);
}

/// Records `widget`, a photo surface the focus has just come to, as the photo focus with `active`, the photo it shows
/// now, whatever was recorded earlier in the pass.
pub(crate) fn photo_focus_arrived(ctx: &egui::Context, widget: egui::Id, active: Option<PhotoId>) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(photo_focus_key(), PhotoFocus { widget, active, pass }));
}

/// Records `widget` as the photo focus with `active` unless it is already: a surface that `gained` the focus is
/// recorded afresh once per pass, so a record [`sync_photo_focus`] made at the start of the pass, before the photo keys
/// moved the active photo, keeps the photo the focus came to when the surface is drawn.
fn record_photo_focus(ctx: &egui::Context, widget: egui::Id, gained: bool, active: Option<PhotoId>) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let was = d.get_temp::<PhotoFocus>(photo_focus_key());
        if was.is_none_or(|was| was.widget != widget || (gained && was.pass != pass)) {
            d.insert_temp(photo_focus_key(), PhotoFocus { widget, active, pass });
        }
    });
}

/// Whether the keyboard focus is on a photo surface (a grid cell, the Detail view's photo): the photo keys (the
/// arrows, Home, End, Page Up and Page Down) then move between photos, as with nothing focused, instead of being kept
/// by the focused control (#5713).
pub(crate) fn photos_have_focus(ctx: &egui::Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    focused.is_some() && focused == ctx.data(|d| d.get_temp::<PhotoFocus>(photo_focus_key())).map(|f| f.widget)
}

/// Whether the photo surface `response` has kept the keyboard focus while the active photo changed from the one it
/// was focused with: a screen reader may not read the new name of a node that keeps the focus.
pub(crate) fn photo_changed_under_focus(ctx: &egui::Context, response: &egui::Response, active: Option<PhotoId>) -> bool {
    response.has_focus()
        && ctx.data(|d| d.get_temp::<PhotoFocus>(photo_focus_key())).is_some_and(|was| was.widget == response.id && was.active != active)
}

/// Keeps the keyboard focus on the grid's one Tab stop, the active photo's cell: while a cell has the focus and the
/// active photo changes (an arrow, Home, End or a page key moved it), the active photo's cell takes the focus, so the
/// focus ring, the screen reader and the next photo key follow the selection.
fn follow_focus(ctx: &egui::Context, response: &egui::Response, id: PhotoId, active: Option<PhotoId>) {
    if response.has_focus() {
        mark_photo_focus(ctx, response, active);
        return;
    }
    if active != Some(id) || !photos_have_focus(ctx) {
        return;
    }
    let Some(was) = ctx.data(|d| d.get_temp::<PhotoFocus>(photo_focus_key())) else { return };
    if was.active != active {
        response.request_focus();
        photo_focus_arrived(ctx, response.id, active);
    }
}

/// When a photo in Recently Deleted was moved there, as its thumbnail's hover and spoken name say it.
pub(crate) fn deleted_note(photo: &lightcraft_catalog::Photo) -> Option<String> {
    photo.deleted.then(|| match &photo.deleted_at {
        Some(at) => crate::i18n::tr_format!("Deleted {date}", date = crate::i18n::display_time(at)),
        None => crate::i18n::tr("Deletion date not recorded").into(),
    })
}

/// What a screen reader says for a photo's thumbnail, in the grid and in the filmstrip: the file,
/// then rating / flag / label, and for a photo in Recently Deleted when it was moved there.
pub(crate) fn photo_spoken(catalog: &lightcraft_catalog::Catalog, photo: &lightcraft_catalog::Photo) -> String {
    let mut spoken = photo.file_name.clone();
    if photo.rating > 0 {
        spoken.push_str(&crate::thumb::spoken_rating(photo.rating));
    }
    match photo.flag {
        lightcraft_catalog::Flag::Pick => spoken.push_str(crate::i18n::tr(", picked")),
        lightcraft_catalog::Flag::Reject => spoken.push_str(crate::i18n::tr(", rejected")),
        lightcraft_catalog::Flag::None => {}
    }
    if let Some(l) = photo.label {
        spoken.push_str(&crate::i18n::tr_format!(", {} label", crate::i18n::color_label(catalog, l)));
    }
    if let Some(note) = deleted_note(photo) {
        spoken.push_str(&format!(", {note}"));
    }
    spoken
}

fn request_cell_thumb(app: &mut LightcraftApp, id: PhotoId, image: Rect, ppp: f32, onscreen: bool) {
    let size = thumb_px(image.width().max(image.height()), ppp);
    request_thumb(app, id, size, if onscreen { 10 } else { 5 });
}

pub(super) fn paint_cell_thumbnail(
    app: &mut LightcraftApp,
    p: &egui::Painter,
    t: &Tokens,
    id: PhotoId,
    img_rect: Rect,
    flags: ThumbFlags,
) -> (Rect, Option<String>) {
    let ThumbFlags { state, onscreen, ppp, aspect } = flags;
    request_cell_thumb(app, id, img_rect, ppp, onscreen);
    let (photo_rect, failure) = if let Some(tex) = app.renderer.thumb(id) {
        let [tw, th] = tex.size;
        // Preserve the decoded preview's ratio when it differs from the catalog dimensions.
        let fit = super::detail::fit_texture_rect(img_rect, [tw, th]);
        p.image(tex.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        selection_ring(p, t, fit, state);
        (fit, None)
    } else {
        let ph = crate::thumb::placeholder_rect(img_rect, aspect);
        crate::thumb::paint_placeholder(p, ph, t);
        // not drawn yet (or unreadable): the selection is still visible
        selection_ring(p, t, ph, state);
        let failure = app.renderer.thumb_failure(id).map(str::to_owned);
        if failure.is_none() && thumb_may_arrive(app, id) {
            paint_loading_cue(p, t, img_rect, ph, "badge:loading:", id.0);
        }
        (ph, failure)
    };
    (photo_rect, failure)
}

/// Whether a thumbnail of `id` can still arrive, so its placeholder says so with the loading cue: no
/// thumbnail job is ever asked for a video (`Session::thumb_job`: the image decoders can't read one), and
/// its placeholder stays plain; nor for a photo the catalog no longer has.
pub(crate) fn thumb_may_arrive(app: &LightcraftApp, id: PhotoId) -> bool {
    app.session.catalog.photo(id).is_some_and(|p| !p.is_video())
}

/// Whether `id`'s cell is waiting for its thumbnail: none is drawn, none failed, and one can still arrive (what the
/// loading cue shows, and what the cell's and the filmstrip tile's accessible names say).
pub(crate) fn thumb_loading(app: &LightcraftApp, id: PhotoId) -> bool {
    app.renderer.thumb(id).is_none() && app.renderer.thumb_failure(id).is_none() && thumb_may_arrive(app, id)
}

/// A quiet cue on a thumbnail's placeholder while the picture is still on its way (an unreadable one
/// shows the failure mark instead): three small dots in the middle, in the icon color (3:1 on every theme's placeholder). It stands still, so
/// Reduce motion has nothing to stop. It is left off tiles too small to hold it: judged by the
/// `tile` (the placeholder's cell, smaller than 32 pt either way) and by the `rect` (the
/// placeholder, which must have room for the dots). Registered as `{prefix}{id}` (the grid's
/// `badge:loading:{id}`, the filmstrip's `film:badge:loading:{id}`).
pub(crate) fn paint_loading_cue(p: &egui::Painter, t: &Tokens, tile: Rect, rect: Rect, prefix: &str, id: u64) {
    const RADIUS: f32 = 1.75;
    const GAP: f32 = 7.0;
    const CUE_W: f32 = 2.0 * (GAP + RADIUS);
    const CUE_H: f32 = 2.0 * RADIUS;
    if tile.width().min(tile.height()) < 32.0 || rect.width() < CUE_W || rect.height() < CUE_H {
        return;
    }
    let middle = rect.center();
    for dx in [-GAP, 0.0, GAP] {
        p.circle_filled(middle + vec2(dx, 0.0), RADIUS, t.icon);
    }
    crate::widgets::register_geometry(p.ctx(), format!("{prefix}{id}"), Rect::from_center_size(middle, vec2(CUE_W, CUE_H)));
}

fn paint_cell_caption(app: &LightcraftApp, p: &egui::Painter, t: &Tokens, photo: &lightcraft_catalog::Photo, r: Rect, square: bool) {
    if square && app.ui.show_filenames {
        let m = &photo.meta;
        let name = match app.ui.grid_info.as_str() {
            "exposure" => {
                let parts: Vec<String> = [
                    // whole seconds read "8 s"; fractions as written ("1/250")
                    (!m.shutter.is_empty())
                        .then(|| if m.shutter.contains('/') || m.shutter.ends_with('s') { m.shutter.clone() } else { format!("{} s", m.shutter) }),
                    m.aperture.map(|a| format!("f/{a:.1}").replace(".0", "")),
                    m.iso.map(|i| format!("ISO {i}")),
                    m.focal_mm.map(|f| format!("{f:.0} mm")),
                ]
                .into_iter()
                .flatten()
                .collect();
                if parts.is_empty() { "—".to_string() } else { parts.join(" · ") }
            }
            "date" => photo.captured.as_deref().map(crate::i18n::display_time).unwrap_or_else(|| crate::i18n::tr("No date").into()),
            _ => photo.file_name.rsplit_once('.').map(|(n, _)| n.to_string()).unwrap_or(photo.file_name.clone()),
        };
        p.text(pos2(r.left() + 8.0, r.top() + 12.0), Align2::LEFT_CENTER, name, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.text_dim);
        let fmt = photo.format.clone();
        let g = p.layout_no_wrap(fmt, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.text_label);
        let br = Rect::from_min_size(pos2(r.right() - g.size().x - 14.0, r.top() + 5.0), g.size() + vec2(8.0, 3.0));
        p.rect_filled(br, 2.0, t.inset);
        p.galley(br.min + vec2(4.0, 1.5), g, t.text_label);
    }
}

/// What a click on the grid's photo `id` does, with `modifiers` held: with the keyword painter on, it toggles the
/// painter's keyword on the photo; otherwise it selects the photo, alone, with the range from the active photo (Shift)
/// or in or out of the selection (the command key). A cell's click and a screen reader's Click the shortcuts take
/// with a typed Enter or Space of the same pass (`shortcuts::return_photo_moves`) both act through it.
pub(crate) fn click_photo(app: &mut LightcraftApp, id: PhotoId, modifiers: egui::Modifiers) {
    if let Some(k) = app.ui.keyword_painter.clone() {
        let has = app.session.catalog.photo(id).is_some_and(|photo| photo.meta.keywords.iter().any(|x| x.eq_ignore_ascii_case(&k)));
        let key = if has { "removeKeywords" } else { "addKeywords" };
        let _ = app.run("photo.setMeta", json!({"ids": [id.0], key: [k]}));
        return;
    }
    let mode = if modifiers.shift {
        "range"
    } else if modifiers.command {
        "toggle"
    } else {
        "replace"
    };
    let _ = app.run("library.select", json!({"ids": [id.0], "mode": mode}));
}

/// The photo of the grid's Tab stop when that stop has the keyboard focus.
pub(crate) fn focused_grid_photo(ctx: &egui::Context) -> Option<PhotoId> {
    let stop = ctx.data(|d| d.get_temp::<PhotoStop>(grid_stop_key()))?;
    (ctx.memory(|m| m.focused()) == Some(stop.widget)).then_some(stop.photo)
}

fn cell_interaction(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, id: PhotoId, badge: Option<egui::Response>) {
    let painting = app.ui.keyword_painter.is_some();
    if painting && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if resp.clicked() {
        click_photo(app, id, ui.input(|i| i.modifiers));
    }
    if painting {
        return;
    }
    if resp.double_clicked() {
        let _ = app.run("library.select", json!({"ids": [id.0]}));
        let _ = app.run("view.detail", json!({}));
    }
    // only the primary button drags, so a right-button drag leaves the selection alone
    if resp.drag_started_by(egui::PointerButton::Primary) {
        begin_photo_drag(app, id);
    } else if ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| resp.rect.contains(p) && ui.clip_rect().contains(p))
        && let Some(dragged) = app.ui.dragging_photos.clone()
    {
        // only the cell under the pointer copies the dragged ids
        reorder_drop(app, ui, id, resp.rect, &dragged);
    }
    // a right-click on a photo outside the selection selects it first; the menu then acts on the selection
    if resp.secondary_clicked() && !crate::widgets::carrying(ui.ctx()) && !app.session.selection.contains(id) {
        let _ = app.run("library.select", json!({"ids": [id.0]}));
    }
    host::context_menu(ui, resp, crate::i18n::tr("Photo"), |ui| context_menu(app, ui, id));
    // (the stack badge covers part of the cell: it opens the same menu)
    if let Some(badge) = badge {
        host::context_menu(ui, &badge, crate::i18n::tr("Photo"), |ui| context_menu(app, ui, id));
    }
}

pub(super) struct ThumbFlags {
    pub state: lightcraft_engine::SelectionState,
    pub onscreen: bool,
    pub ppp: f32,
    pub aspect: f32,
}

/// How `cell` is drawn: the layout, whether it is on screen, the pixel scale, and the photo's stack position.
struct CellView {
    square: bool,
    onscreen: bool,
    ppp: f32,
    stack: Option<(lightcraft_catalog::StackId, usize)>,
    /// The grid's one Tab stop: the active photo's cell.
    stop: bool,
    /// The stop built far out of view: only its target (focus, name), nothing painted or requested.
    far: bool,
}

/// The regular album the library shows: the one whose photos can be put in Custom Order.
pub fn custom_order_album(app: &LightcraftApp) -> Option<lightcraft_catalog::AlbumId> {
    app.session.custom_order_album()
}

/// Photos dragged over a thumbnail of a regular album: a line on the side they would land
/// (before this photo, or after it), and on release they move there in Custom Order (switching the
/// sort to it, as Lightroom Classic does).
fn reorder_drop(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, r: Rect, dragged: &[u64]) {
    let Some(album) = custom_order_album(app).filter(|_| !dragged.contains(&id.0)) else { return };
    // the primary button carries the drag (`drag_feedback` ends it on that button's release)
    let (pos, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_released()));
    let Some(pos) = pos.filter(|p| r.contains(*p) && ui.clip_rect().contains(*p)) else { return };
    let t = Tokens::get(ui.ctx());
    let left = pos.x < r.center().x;
    let x = if left { r.left() - 2.0 } else { r.right() + 2.0 };
    ui.painter().line_segment([egui::pos2(x, r.top()), egui::pos2(x, r.bottom())], Stroke::new(3.0, t.accent));
    if !released {
        return;
    }
    let before = if left {
        Some(id)
    } else {
        let vis = app.session.visible_cloned();
        vis.iter().position(|v| *v == id).and_then(|i| vis.get(i + 1).copied())
    };
    app.ui.dragging_photos = None;
    // a stale selection can hold photos that are not in the album; they are left out here, as the command would refuse them
    let members: Vec<u64> =
        app.session.catalog.album(album).map(|a| dragged.iter().copied().filter(|d| a.photos.contains(&PhotoId(*d))).collect()).unwrap_or_default();
    if members.is_empty() {
        return;
    }
    if let Err(e) = app.run("album.orderPhotos", json!({"album": album.0, "ids": members, "before": before.map(|b| b.0)})) {
        app.toast(ui.ctx(), e);
    }
}

/// The header of a library view (All Photos, an album, a library folder…): the source's title and
/// the photo count.
fn library_header(app: &LightcraftApp, ui: &mut egui::Ui, cnt: &str) -> Rect {
    let t = Tokens::get(ui.ctx());
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
    ui.painter().rect_filled(hr, 0.0, t.canvas);
    let full = crate::i18n::source_title(&app.session);
    // the title gives way to the count: a long album or folder name is trimmed, in full on hover;
    // a count wider than all but the title's ellipsis (a narrow centre pane) is cut, as a Local
    // folder's is, and reads in full on hover
    let count_w = ui
        .painter()
        .layout_no_wrap(cnt.to_owned(), Tokens::role(ui, TypeRole::Label), t.text_dim)
        .size()
        .x
        .ceil()
        .min((hr.width() - 96.0).max(0.0).floor());
    let room = (hr.width() - 20.0 - count_w - 36.0).max(0.0);
    let font = Tokens::role(ui, TypeRole::Heading);
    let title = crate::widgets::elide_head(&full, room, |s| ui.painter().layout_no_wrap(s.to_string(), font.clone(), t.text).size().x);
    let title_rect = ui.painter().text(pos2(hr.left() + 20.0, hr.center().y), Align2::LEFT_CENTER, &title, font, t.text);
    let count_box = Rect::from_min_max(pos2(hr.right() - 20.0 - count_w, hr.top()), pos2(hr.right() - 20.0, hr.bottom()));
    let label = egui::Label::new(egui::RichText::new(cnt).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim))
        .truncate()
        .show_tooltip_when_elided(false);
    let count = ui
        .scope_builder(egui::UiBuilder::new().max_rect(count_box).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| ui.add(label))
        .inner;
    // the title reads in full on hover only where it was trimmed
    crate::widgets::register_with_tooltip(ui, "grid:title", title_rect, (title != full).then_some(full.as_str()));
    crate::widgets::register(ui, "grid:count", count.rect);
    craft::ui::contract::tooltip::attach(&count, &cnt.to_owned().into());
    hr
}

/// The line under "No photos in this folder". It names Include subfolders only while the
/// folder header shows that option turned off.
fn empty_folder_hint(browse: Option<&lightcraft_engine::Browse>) -> &'static str {
    match browse {
        Some(b) if !b.subfolders => "Turn on Include subfolders, or pick another folder under Local",
        _ => "Pick another folder under Local",
    }
}

/// The header of a Local folder view: the path as a breadcrumb (each part opens that folder),
/// Include subfolders, Add to My Photos.
fn folder_header(app: &mut LightcraftApp, ui: &mut egui::Ui, b: &lightcraft_engine::Browse, ids: &[PhotoId], local_n: usize, cnt: &str) -> Rect {
    let t = Tokens::get(ui.ctx());
    let space = craft::ui::runtime::env::Env::of(ui).tokens.space;
    let (gap, pad) = (space.gap, space.pad);
    // The path/count and actions need independent rows. The frame reserves the actual height,
    // including any wrapped actions, so the grid below never paints under the header.
    let header = egui::Frame::NONE.fill(t.canvas).inner_margin(egui::Margin::symmetric(craft::theme::Space::S16.px() as i8, pad.control as i8)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap.item;
                let count_w = ui
                    .painter()
                    .layout_no_wrap(cnt.to_owned(), Tokens::role(ui, TypeRole::Label), t.text_dim)
                    .size()
                    .x
                    .ceil()
                    .min((ui.available_width() * 0.45).floor());
                let path_w = (ui.available_width() - count_w - gap.item).max(0.0).floor();
                ui.allocate_ui_with_layout(vec2(path_w, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    folder_breadcrumbs(app, ui, &b.path);
                });
                let count = ui.add_sized(
                    vec2(count_w, 24.0),
                    egui::Label::new(egui::RichText::new(cnt).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim)).truncate(),
                );
                register(ui, "grid:count", count.rect);
                craft::ui::contract::tooltip::attach(&count, &cnt.to_owned().into());
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = gap.section;
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                use craft::behavior::Proposal;
                use craft::ui::contract::Bind;
                let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
                let interactive = real && ui.is_enabled();
                let sub = {
                    let checkbox = || {
                        craft::ui::choice::Checkbox::new(Bind::given(b.subfolders))
                            .id_salt(("folder-header-subfolders", &b.path))
                            .label(crate::i18n::tr("Include subfolders").to_owned())
                            .enabled(interactive)
                    };
                    if !real {
                        // Sizing and SDK measurement allocate only, with no capture, live alias or edit.
                        let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
                        let size = checkbox().measure_in(&child, Proposal::Width(ui.available_width()));
                        ui.allocate_exact_size(size, Sense::hover());
                        None
                    } else {
                        let shown = checkbox().show(ui);
                        crate::widgets::register_response("check:includeSubfolders", shown.response.interact_rect, &shown.response);
                        shown.events.committed().copied().filter(|sub| ui.is_enabled() && *sub != b.subfolders)
                    }
                };
                if let Some(sub) = sub {
                    let _ = app.run("library.browse", json!({"path": b.path, "subfolders": sub}));
                }
                // Counted once per view (cached); the ids are only gathered on a click.
                if local_n > 0 {
                    let label = crate::i18n::tr_format!("Add {local_n} to My Photos", local_n = local_n);
                    let clicked = {
                        // A release belongs to this folder/view, never a replacement visible set. The
                        // cached generation is constant-time; do not hash every visible photo each frame.
                        let generation = app.session.visible_shared().0;
                        let button = || {
                            craft::ui::buttons::Button::new(label.clone()).id_salt(("folder-header-add", &b.path, generation)).enabled(interactive)
                        };
                        if !real {
                            let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
                            let size = button().measure_in(&child, Proposal::Width(ui.available_width()));
                            ui.allocate_exact_size(size, Sense::hover());
                            false
                        } else {
                            let shown = button().show(ui);
                            crate::widgets::register_response("button:addToLibrary", shown.response.interact_rect, &shown.response);
                            ui.is_enabled() && shown.clicked()
                        }
                    };
                    if clicked {
                        let local: Vec<u64> =
                            ids.iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| p.local)).map(|id| id.0).collect();
                        let n = local.len();
                        match app.run("photo.addToLibrary", json!({"ids": local})) {
                            Ok(_) => {
                                app.toast(ui.ctx(), crate::i18n::tr_format!("Added {n} photo{} to My Photos", if n == 1 { "" } else { "s" }, n = n))
                            }
                            Err(e) => app.toast(ui.ctx(), e),
                        }
                    }
                }
            });
        },
    );
    register(ui, "grid:folderHeader", header.response.rect);
    header.response.rect
}

/// The folders a breadcrumb shows for `path`: each name with the path that opens it, spelled as
/// in `path` (its separators, a leading `/` or a UNC `\\server\share`; issue #538). A bare drive
/// (`C:`) gets its separator back: on its own it means the current folder on that drive.
pub(crate) fn crumbs(path: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in path.char_indices().chain(std::iter::once((path.len(), '/'))) {
        if c != '/' && c != '\\' {
            continue;
        }
        if let Some(part) = path.get(start..i).filter(|p| !p.is_empty()) {
            let mut to = path.get(..i).unwrap_or(path).to_string();
            if out.is_empty() && part.ends_with(':') && to == part {
                to.push(if path.contains('\\') { '\\' } else { '/' });
            }
            out.push((part, to));
        }
        start = i + c.len_utf8();
    }
    out
}

fn folder_breadcrumbs(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
    let crumbs = crumbs(path);
    let parts: Vec<&str> = crumbs.iter().map(|(name, _)| *name).collect();
    // With all sidebars open even four ellipses and their separators can exceed the row.
    // Prefer the current folder, showing more ancestors as space permits.
    let visible = ((ui.available_width() / 80.0) as usize).clamp(1, 4);
    let skip = parts.len().saturating_sub(visible);
    let separator = |ui: &mut egui::Ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 24.0), Sense::hover());
        paint(ui.painter(), Rect::from_center_size(r.center(), vec2(16.0, 16.0)), Icon::ChevronRight, t.text_dim);
    };
    if skip > 0 {
        let more = ui.label(egui::RichText::new("…").color(t.text_dim));
        craft::ui::contract::tooltip::attach(&more, &path.to_owned().into());
        separator(ui);
    }
    let separator_w = 16.0 + 2.0 * ui.spacing().item_spacing.x;
    for (i, part) in parts.iter().enumerate().skip(skip) {
        let remaining = parts.len() - i;
        let last = remaining == 1;
        // Share the bounded row among the remaining crumbs, leaving room for every separator.
        let width = ((ui.available_width() - separator_w * (remaining - 1) as f32) / remaining as f32).max(0.0).floor();
        let (rect, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
        if !host::live(ui) {
            // sizing and SDK measurement only reserve the room
            if !last {
                separator(ui);
            }
            continue;
        }
        if last {
            // the folder being shown: its name, with the whole path on hover
            let text = egui::RichText::new(*part).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text);
            let label = ui.put(rect, egui::Label::new(text).truncate());
            craft::ui::contract::tooltip::attach(&label, &path.to_owned().into());
            crate::widgets::register_response(format!("crumb:{i}"), rect, &label);
        } else {
            // an ancestor: a flat button that opens that folder
            let shown = Button::new((*part).to_owned())
                .id(egui::Id::unique(("folder-crumb", i, path)))
                .variant(Variant::GHOST)
                .tooltip(path.to_owned())
                .show_at(ui, rect);
            crate::widgets::register_response(format!("crumb:{i}"), rect, &shown.response);
            if shown.clicked()
                && let Some((_, to)) = crumbs.get(i)
            {
                let _ = app.run("library.browse", json!({"path": to}));
            }
            separator(ui);
        }
    }
}

/// A drag of photo `id` began (grid cell or filmstrip cell): the photos it carries are the selection,
/// which this photo joins, or replaces when it wasn't part of it.
pub(crate) fn begin_photo_drag(app: &mut LightcraftApp, id: PhotoId) {
    if !app.session.selection.contains(id) {
        let _ = app.run("library.select", json!({"ids": [id.0]}));
    }
    app.ui.dragging_photos = Some(app.session.selection.ids.iter().map(|p| p.0).collect());
}

/// While photos are dragged: a badge at the pointer; the drag ends when the button is up
/// (drop targets act on the release frame, before this runs).
/// What the label following dragged photos says this frame instead of how many there are: where a
/// drop would put them (set by the drop target under the pointer, read by [`drag_feedback`]).
pub fn drag_hint(ctx: &egui::Context, text: String) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("drag-photos-hint"), (frame, text)));
}

/// What a drop target that refuses the dragged photos does: the label says so, the cursor shows
/// it, and a release there toasts `why` and ends the drag, changing nothing.
pub fn refuse_drop(app: &mut LightcraftApp, ctx: &egui::Context, hint: String, why: &str, released: bool) {
    drag_hint(ctx, hint);
    ctx.set_cursor_icon(egui::CursorIcon::NotAllowed);
    if released {
        app.toast(ctx, why);
        app.ui.dragging_photos = None;
    }
}

pub fn drag_feedback(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(ids) = &app.ui.dragging_photos else { return };
    let (released, down, pos) = ctx.input(|i| (i.pointer.primary_released(), i.pointer.primary_down(), i.pointer.latest_pos()));
    if released || !down {
        app.ui.dragging_photos = None;
        return;
    }
    let Some(pos) = pos else { return };
    let t = Tokens::get(ctx);
    let n = ids.len();
    // (a row that refuses them has set the not-allowed cursor this frame: it stays)
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::NotAllowed {
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    // a drop target under the pointer says where they would go (only this frame's)
    let frame = ctx.cumulative_frame_nr();
    let hint = ctx.data(|d| d.get_temp::<(u64, String)>(egui::Id::unique("drag-photos-hint"))).filter(|(f, _)| *f == frame).map(|(_, text)| text);
    let text = hint.unwrap_or_else(|| crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n));
    egui::Area::new(egui::Id::unique("drag-photos")).order(egui::Order::Tooltip).interactable(false).fixed_pos(pos + vec2(14.0, 10.0)).show(
        ctx,
        |ui| {
            // Drag ghost: the same fixed pill shape as every drag ghost, not a layout gap.
            egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
                let label =
                    ui.add(egui::Label::new(egui::RichText::new(text).color(t.on_accent).font(Tokens::role(ui, TypeRole::BodyStrong))).extend());
                crate::widgets::register(ui, "dragPhotos", label.rect);
            });
        },
    );
}

pub use super::filterbar::label_color;

/// Albums hold library photos (issue #684): true when `ids` are photos and all of them are
/// browsed (Local) ones, which album views never show.
pub fn local_only(app: &LightcraftApp, ids: &[PhotoId]) -> bool {
    !ids.is_empty() && ids.iter().all(|id| app.session.catalog.photo(*id).is_some_and(|p| p.local))
}

/// Why an album action is off for Local photos.
pub fn albums_hint() -> String {
    crate::i18n::tr("Albums hold library photos: Add to My Photos first").to_string()
}

/// Tell the user when an album command skipped Local photos of the selection (`skipped` in its
/// result).
pub fn toast_skipped(app: &mut LightcraftApp, ctx: &egui::Context, r: &serde_json::Value) {
    if let Some(n) = r.get("skipped").and_then(serde_json::Value::as_u64).filter(|n| *n > 0) {
        app.toast(
            ctx,
            crate::i18n::tr_format!(
                "{n} Local photo{} skipped: albums hold library photos (Add to My Photos first)",
                if n == 1 { "" } else { "s" },
                n = n
            ),
        );
    }
}

/// "Set Color Label" items of photo `id`'s menu. Choosing one runs the command and the framework closes the menu.
/// Like the rating and flag rows it runs as the Photo menu's rows do (`menubar::run_item`): in Compare and Survey on
/// the right-clicked photo only, made active first (`compare::activate_for_menu`), then Auto Advance.
fn label_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let judged = crate::panels::compare::menu_photo(app, id);
    let current = judged.and_then(|id| app.session.catalog.photo(id)).and_then(|p| p.label);
    if let Some(l) = label_items(app, ui, current, "photoLabel")
        && crate::panels::compare::activate_for_menu(app, ui.ctx(), id)
    {
        let _ = crate::menubar::run_item(app, "photo.label", json!({"label": label_param(l)}));
    }
}

/// The colour label items of a menu (each on its label's colour, then None and Edit Label Names…),
/// `current` checked; each colour is widget `<widget>:<colour>` (`<widget>:none`) for the control
/// channel. Returns the choice (`Some(None)`: None).
pub fn label_items(app: &mut LightcraftApp, ui: &mut egui::Ui, current: Option<ColorLabel>, widget: &str) -> Option<Option<ColorLabel>> {
    let mut chosen = None;
    for l in ColorLabel::ALL {
        let name = crate::i18n::color_label(&app.session.catalog, l);
        let row = Row::new(name).check(current == Some(l)).tint(label_color(l)).named(format!("{widget}:{}", label_param(Some(l))));
        if row.show(ui) {
            chosen = Some(Some(l));
        }
    }
    if Row::new(crate::i18n::tr("None")).check(current.is_none()).named(format!("{widget}:none")).show(ui) {
        chosen = Some(None);
    }
    divider(ui);
    if Row::new(crate::i18n::tr("Edit Label Names…")).show(ui) {
        let _ = app.run("dialog.labelNames", json!({}));
    }
    chosen
}

/// A label as the `label` parameter of `photo.label` / `folder.label` names it.
pub fn label_param(l: Option<ColorLabel>) -> String {
    l.map_or_else(|| "none".to_string(), |l| format!("{l:?}").to_lowercase())
}

/// A click on a stack badge (grid or filmstrip): expand / collapse that photo's stack, selected or
/// not. The selection stays as it is (Compare keeps its pair).
pub fn toggle_stack(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) {
    if let Err(e) = app.run("stack.toggle", json!({"ids": [id.0]})) {
        app.toast(ctx, e);
    }
}

/// Whether `ui` only measures (a sizing pass or an SDK measuring run): its rows are shown for their size, and
/// run and publish nothing.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// Whether the menu layer `ui` draws in is a live one: not a measuring run, and not a body still fading out after
/// its menu closed (it publishes nothing and changes nothing).
fn menu_current(ui: &egui::Ui) -> bool {
    !measuring(ui) && egui::AreaState::load(ui.ctx(), ui.layer_id().id).is_none_or(|state| state.interactable)
}

/// Whether the live menu layer `ui` draws in shows its body for the first time in a run of passes: it did not show it
/// in the pass before. Its closing pass after a chosen row follows a pass that showed it.
fn menu_opens_now(ui: &egui::Ui) -> bool {
    let key = ui.layer_id().id.with("lc-photo-menu-pass");
    let now = ui.ctx().cumulative_pass_nr();
    let last: Option<u64> = ui.ctx().data_mut(|d| {
        let last = d.get_temp(key);
        d.insert_temp(key, now);
        last
    });
    // the same pass again (a discard pass repeating the frame) is not a new opening either
    last.is_none_or(|l| l.saturating_add(1) < now)
}

/// A divider between rows of the photo menu.
fn divider(ui: &mut egui::Ui) {
    Divider::horizontal().show(ui);
}

/// Publish a menu row's automation name for this pass, from a live menu only.
fn publish(ui: &egui::Ui, name: &str, response: &egui::Response) {
    if menu_current(ui) {
        crate::widgets::register_response(name, response.rect, response);
    }
}

/// One row of the photo menu, on the framework's `MenuItem`.
struct Row {
    label: String,
    enabled: bool,
    name: Option<String>,
    tooltip: Option<String>,
    tint: Option<Color32>,
    check: Option<bool>,
}

impl Row {
    fn new(label: impl Into<String>) -> Self {
        Row { label: label.into(), enabled: true, name: None, tooltip: None, tint: None, check: None }
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// The row's automation name (`ui.clickWidget`).
    fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// A user label colour behind the row.
    fn tint(mut self, color: Color32) -> Self {
        self.tint = Some(color);
        self
    }

    fn check(mut self, on: bool) -> Self {
        self.check = Some(on);
        self
    }

    /// Show the row; true when it ran this pass (the framework then closes the menu).
    fn show(self, ui: &mut egui::Ui) -> bool {
        let salt = self.name.clone().unwrap_or_else(|| self.label.clone());
        // `&` marks a mnemonic in a row's label: names of albums, presets and keywords may hold one
        let mut item = MenuItem::new(self.label.replace('&', "&&")).id_salt(("photo-menu", salt)).enabled(self.enabled && ui.is_enabled());
        if let Some(tooltip) = self.tooltip {
            item = item.tooltip(tooltip);
        }
        if let Some(color) = self.tint {
            item = item.tint(craft::theme::Rgba::from(color));
        }
        if let Some(on) = self.check {
            item = item.check(on);
        }
        let shown = item.show(ui);
        if !menu_current(ui) {
            return false;
        }
        if let Some(name) = &self.name {
            crate::widgets::register_response(name.clone(), shown.response.rect, &shown.response);
        }
        shown.ran && self.enabled && ui.is_enabled()
    }
}

/// The photo menu on photo `id`: Open and Edit, rating and labels, albums, files, stacks and edits, locate and
/// export, delete. It shows framework `MenuItem` rows, submenu rows and dividers, so it belongs in an SDK menu
/// body (see `detail::host::context_menu`).
pub fn context_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    context_menu_open_and_edit(app, ui, id);
    context_menu_rate(app, ui, id);
    context_menu_albums(app, ui, id);
    context_menu_file_actions(app, ui);
    context_menu_stack_and_edits(app, ui, id);
    context_menu_locate_and_export(app, ui, id);
    context_menu_delete(app, ui);
}

fn context_menu_open_and_edit(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    // the menu acts on the selection, which holds the photo it was opened on; only in the pass it opens: a row that
    // moves the selection on (Auto Advance) must not have the menu's closing pass select the photo again
    if menu_current(ui) && menu_opens_now(ui) && !app.session.selection.contains(id) {
        let _ = app.run("library.select", json!({"ids": [id.0]}));
    }
    if Row::new(crate::i18n::tr("Open in Detail")).show(ui) {
        let _ = app.run("view.detail", json!({}));
    }
    // Photo ▸ Edit In: a copy with this photo's edits, opened in PhotoCraft or another editor
    // (desktop only: the web can't start programs)
    let can_edit_in = crate::menus::ui_enabled(app, "photo.editInPhotoCraft");
    Menu::submenu_row_enabled(ui, crate::i18n::tr("Edit In"), can_edit_in, |ui, _| {
        if Row::new(crate::i18n::tr("Edit in PhotoCraft")).show(ui) {
            let _ = app.run("photo.editInPhotoCraft", json!({}));
        }
        if Row::new(crate::i18n::tr("Edit in Other Editor")).show(ui) {
            let _ = app.run("photo.editInExternal", json!({}));
        }
        // the raw itself, unrendered: for a raw developer set as the other editor
        let original = crate::menus::ui_enabled(app, "photo.openOriginalInExternal");
        if Row::new(crate::i18n::tr("Open Original in Other Editor (RAW, no copy)")).enabled(original).show(ui) {
            let _ = app.run("photo.openOriginalInExternal", json!({}));
        }
    });
    let can_search = lightcraft_engine::cmd::similar::no_search_running(&app.session).is_ok();
    if Row::new(crate::i18n::tr("Find Similar Photos")).enabled(can_search).show(ui)
        && let Err(e) = app.run("library.findSimilar", json!({"id": id.0}))
    {
        app.toast(ui.ctx(), e);
    }
    let live = super::compare::live(app, id);
    let mut reference = Row::new(crate::i18n::tr("Set as Reference Photo")).enabled(live);
    if !live {
        reference = reference.tooltip(crate::i18n::tr("Restore the photo to use it as the reference"));
    }
    if reference.show(ui)
        && let Err(e) = app.run("photo.setReference", json!({"id": id.0}))
    {
        app.toast(ui.ctx(), e);
    }
    divider(ui);
}

fn context_menu_rate(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let rating = Menu::submenu_row(ui, crate::i18n::tr("Set Rating"), |ui, _| {
        for r in 0..=5 {
            let row = Row::new(if r == 0 { crate::i18n::tr("No Stars").to_string() } else { "★".repeat(r) });
            if row.named(format!("button:contextRate:{r}")).show(ui) && crate::panels::compare::activate_for_menu(app, ui.ctx(), id) {
                let _ = crate::menubar::run_item(app, "photo.rate", json!({"rating": r}));
            }
        }
    });
    publish(ui, "button:contextSetRating", &rating.response);
    let flag = Menu::submenu_row(ui, crate::i18n::tr("Set Flag"), |ui, _| {
        for (l, f) in [("Pick", "pick"), ("Reject", "reject"), ("Unflagged", "none")] {
            if Row::new(crate::i18n::tr(l)).named(format!("button:contextFlag:{f}")).show(ui)
                && crate::panels::compare::activate_for_menu(app, ui.ctx(), id)
            {
                let _ = crate::menubar::run_item(app, "photo.flag", json!({"flag": f}));
            }
        }
    });
    publish(ui, "button:contextSetFlag", &flag.response);
    let label = Menu::submenu_row(ui, crate::i18n::tr("Set Color Label"), |ui, _| label_menu(app, ui, id));
    publish(ui, "button:contextSetLabel", &label.response);
    // the keyword shortcut (Set Keyword Shortcut…), given to the selected photos
    let keywords = app.session.catalog.keyword_shortcut();
    if !keywords.is_empty() {
        let names = keywords.iter().map(|k| k.replace('|', " › ")).collect::<Vec<_>>().join(", ");
        let add = Row::new(crate::i18n::tr_format!("Add Keyword “{keywords}”", keywords = names)).named("button:contextAddKeywordShortcut");
        if add.show(ui) {
            let _ = app.run("photo.setMeta", json!({"addKeywords": keywords}));
        }
    }
}

/// Show shared album destinations for library photos, then the actions specific to the open
/// album. Local-only selections keep their disabled Add to Album hint.
fn context_menu_albums(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    if local_only(app, &app.session.selected_with_stacks()) {
        // albums hold library photos (issue #684): nothing here to add until they join My Photos
        Row::new(crate::i18n::tr("Add to Album")).enabled(false).tooltip(albums_hint()).named("button:contextAddToAlbum").show(ui);
    } else {
        let add = Menu::submenu_row(ui, crate::i18n::tr("Add to Album"), |ui, _| {
            if let Some((command, params)) = crate::menubar::album_destinations_menu(app, ui) {
                match app.run(&command, params) {
                    Ok(r) if command == "album.addPhotos" => toast_skipped(app, ui.ctx(), &r),
                    Ok(_) => {}
                    Err(e) => app.toast(ui.ctx(), e),
                }
            }
        });
        publish(ui, "button:contextAddToAlbum", &add.response);
    }
    // in a (non-smart) album: take the selection out of it, or make this photo its cover
    if let lightcraft_engine::LibrarySource::Album(aid) = app.session.source
        && app.session.catalog.album(aid).is_some_and(|a| !a.folder && !a.is_smart())
    {
        if Row::new(crate::i18n::tr("Remove from Album")).show(ui) {
            let _ = app.run("album.removePhotos", json!({"id": aid.0}));
        }
        if Row::new(crate::i18n::tr("Set as Album Cover")).show(ui) {
            let _ = app.run("album.setCover", json!({"id": aid.0, "photo": id.0}));
        }
    }
}

fn context_menu_file_actions(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if Row::new(crate::i18n::tr("Rename…")).show(ui) {
        let _ = app.run("dialog.rename", json!({}));
    }
    let can_pick = app.services.pick_folder.is_some() || app.services.picker.is_some();
    if can_pick && Row::new(crate::i18n::tr("Move to Folder…")).named("button:contextMoveToFolder").show(ui) {
        // the folder dialog goes through the shared picker (off the UI thread where the host has
        // one: then photo.moveToFolder runs when it closes, on the photos selected now)
        let ids: Vec<u64> = app.session.selected().iter().map(|id| id.0).collect();
        let req = crate::pick::PickRequest::folder(crate::i18n::tr("Move to Folder…"));
        let picked = crate::pick::ask(app, "photo.moveToFolder", &json!({"ids": ids}), "folder", req, |s| {
            s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])
        });
        if let crate::pick::Picked::Now(v) = picked
            && let Some(into) = v.into_iter().next()
        {
            // as a drop on a Folders row: the photos that leave the view leave the selection
            match crate::panels::left::move_photos(app, Some(&ids), &into) {
                Ok(n) => app.toast(ui.ctx(), crate::panels::left::moved_text(n, &crate::pick::folder_name(&into))),
                Err(e) => app.toast(ui.ctx(), e),
            }
        }
    }
    if Row::new(crate::i18n::tr("Reload from Disk")).show(ui) {
        // the files are read in the background (activity row `reload`)
        if let Err(e) = app.run("photo.reload", json!({})) {
            app.toast_error(ui.ctx(), e);
        }
    }
    if Row::new(crate::i18n::tr("Create Virtual Copy")).show(ui) {
        let _ = app.run("photo.virtualCopy", json!({}));
    }
    if Row::new(crate::i18n::tr("Create Version")).show(ui) {
        let _ = app.run("version.create", json!({}));
    }
}

fn context_menu_stack_and_edits(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    Menu::submenu_row(ui, crate::i18n::tr("Stack"), |ui, _| {
        let stacked = app.session.catalog.stack_of(id).is_some();
        let several = app.session.selection.ids.len() > 1;
        for (label, cmd, on) in [
            ("Group into Stack", "stack.group", several),
            ("Ungroup Stack", "stack.ungroup", stacked),
            ("Remove from Stack", "stack.remove", stacked),
            ("Set as Top of Stack", "stack.setTop", stacked),
            ("Move Up in Stack", "stack.moveUp", stacked),
            ("Move Down in Stack", "stack.moveDown", stacked),
            ("Split Stack", "stack.split", stacked),
            ("Expand/Collapse Stack", "stack.toggle", stacked),
        ] {
            if Row::new(crate::i18n::tr(label)).enabled(on).show(ui) {
                let _ = app.run(cmd, json!({}));
            }
        }
        divider(ui);
        if Row::new(crate::i18n::tr("Auto-Stack by Capture Time…")).show(ui) {
            let _ = app.run("dialog.autoStack", json!({}));
        }
    });
    divider(ui);
    if Row::new(crate::i18n::tr("Copy Edit Settings")).show(ui) {
        let _ = app.run("develop.copy", json!({}));
    }
    let pasteable = app.session.clipboard.is_some();
    if Row::new(crate::i18n::tr("Paste Edit Settings")).enabled(pasteable).show(ui) {
        let _ = app.run("develop.paste", json!({}));
    }
    if Row::new(crate::i18n::tr("Paste Selected Settings…")).enabled(pasteable).show(ui) {
        let _ = app.run("dialog.pasteSettings", json!({}));
    }
    if Row::new(crate::i18n::tr("Auto Fix")).show(ui) {
        // (a second one while the first runs is refused: say so, as the Edit panel's button does)
        if let Err(e) = app.run("develop.autoFix", json!({})) {
            app.toast(ui.ctx(), e);
        }
    }
    if Row::new(crate::i18n::tr("Reset Edits")).show(ui) {
        let _ = app.run("develop.reset", json!({}));
    }
    Menu::submenu_row(ui, crate::i18n::tr("Photo Merge"), |ui, _| {
        let n = app.session.selected().len();
        for (id, label) in [("dialog.mergeHdr", "HDR…"), ("dialog.mergePanorama", "Panorama…"), ("dialog.mergeHdrPanorama", "HDR Panorama…")] {
            if Row::new(crate::i18n::tr(label)).enabled(n >= 2).show(ui) {
                let _ = app.run(id, json!({}));
            }
        }
    });
    divider(ui);
    if Row::new(crate::i18n::tr("Rotate Left")).show(ui) {
        let _ = app.run("photo.rotateLeft", json!({}));
    }
    if Row::new(crate::i18n::tr("Rotate Right")).show(ui) {
        let _ = app.run("photo.rotateRight", json!({}));
    }
    divider(ui);
}

fn context_menu_locate_and_export(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    // the original moved or its drive is gone: point the photo at the file again
    // (a cached answer, checked off the UI thread)
    let missing = matches!(&app.session.catalog.photo(id).map(|p| p.source.clone()), Some(lightcraft_catalog::Source::File { path }) if app.session.media.availability.is_offline(path));
    if missing
        && Row::new(crate::i18n::tr("Locate Missing File…")).show(ui)
        && let Err(e) = app.run("photo.locate", json!({"id": id.0}))
    {
        app.toast_error(ui.ctx(), e);
    }
    let reveal = crate::menus::ui_enabled(app, "app.showInFinder");
    if Row::new(crate::i18n::tr(crate::menus::reveal_label())).enabled(reveal).show(ui) {
        let _ = app.run("app.showInFinder", json!({}));
    }
    // the photo's folder in the sidebar's Folders section, as Lightroom's Go to Folder in Library
    // (the photo right-clicked, which a multi-selection may leave other than the active one)
    let in_folders = crate::menus::show_in_folders_enabled(app, Some(id));
    // (a photo the filter hides in its folder is refused with a toast, which the command shows itself)
    if Row::new(crate::i18n::tr("Show in Folders")).enabled(in_folders).named("button:contextShowInFolders").show(ui) {
        let _ = app.run("app.showInFolders", json!({"id": id.0}));
    }
    if Row::new(crate::i18n::tr("Show in Map")).show(ui) {
        let _ = app.run("photo.showInMap", json!({"id": id.0}));
    }
    if Row::new(crate::i18n::tr("Export…")).show(ui) {
        let _ = app.run("dialog.export", json!({}));
    }
    Menu::submenu_row(ui, crate::i18n::tr("Export with Preset"), |ui, _| {
        for (p, _) in app.session.all_export_presets() {
            let mut row = Row::new(p.name.clone());
            if let Some(note) = crate::dialogs::preset_lzw_note(&p.params) {
                row = row.tooltip(crate::i18n::tr(note));
            }
            if row.show(ui) {
                let o = lightcraft_engine::export::ExportOptions::from_json(&p.params);
                let r = app.run("app.export", json!({"preset": p.name, "background": true}));
                preset_export_done(app, ui.ctx(), r, o.limit_kb.map(|_| o.quality));
            }
        }
    });
    divider(ui);
}

/// What Export with Preset says once `app.export` returns. A background export says it when it finishes; one that
/// ran here (no background writer) says it now, with the photos that failed and its `warning`, which this toast would
/// otherwise replace, and the quality a size limit settled on. `limit_from` is the preset's quality when it sets a size
/// limit. The completion toast also reports possible transparency loss from Smart Previews.
pub(crate) fn preset_export_done(app: &mut LightcraftApp, ctx: &egui::Context, r: Result<Value, String>, limit_from: Option<u8>) {
    match r {
        Ok(r) if r.get("background").is_some() => {}
        Ok(r) => {
            let files = r["files"].as_array().map(Vec::as_slice).unwrap_or_default();
            let n = files.len();
            let failed = files.iter().any(|f| f.get("error").is_some());
            let needs_summary = failed || crate::export_task::transparency_note(files).is_some();
            let mut m = if needs_summary {
                // counts what was written, skipped and failed, and includes the export warnings
                crate::export_task::export_summary(files, None, n, false, limit_from)
            } else {
                let mut m = crate::i18n::tr_format!("Exported {n} photo{}", if n == 1 { "" } else { "s" }, n = n);
                if let Some(note) = limit_from.and_then(|q| crate::export_task::limit_quality_note(files, q)) {
                    m += " · ";
                    m += &note;
                }
                m
            };
            let warning = r["warning"].as_str();
            if let Some(w) = warning {
                m += " · ";
                m += crate::i18n::tr(w);
            }
            if needs_summary || warning.is_some() {
                app.toast_for(ctx, m, 15.0);
            } else {
                app.toast(ctx, m);
            }
        }
        Err(e) => app.toast(ctx, e),
    }
}

fn context_menu_delete(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if crate::panels::trash_files::local_delete(app) {
        if Row::new(crate::i18n::tr(crate::panels::trash_files::MENU_LABEL))
            .enabled(crate::panels::trash_files::local_delete_enabled(app))
            .named("button:contextTrashFiles")
            .show(ui)
            && let Err(e) = crate::menubar::run_item(app, "photo.delete", json!({}))
        {
            app.toast_error(ui.ctx(), e);
        }
        return;
    }
    if crate::menubar::selection_deleted(app) {
        if Row::new(crate::i18n::tr("Restore")).show(ui)
            && let Err(e) = app.run("photo.restore", json!({}))
        {
            // while files are being moved to the Trash the engine refuses this: say why
            app.toast(ui.ctx(), e);
        }
        if Row::new(crate::i18n::tr("Delete Permanently")).show(ui) {
            let _ = app.run("photo.deletePermanently", json!({}));
        }
    } else if Row::new(crate::i18n::tr("Delete Photo")).named("button:contextDeletePhoto").show(ui) {
        let _ = crate::menubar::run_item(app, "photo.delete", json!({}));
    }
    if app.session.source == lightcraft_engine::LibrarySource::RecentlyDeleted
        && crate::panels::trash_files::available()
        && Row::new(crate::i18n::tr("Move All Files in Recently Deleted to Trash…"))
            .enabled(app.trash_run.is_none() && !app.session.trash_busy())
            .named("button:contextEmptyTrashFiles")
            .show(ui)
        && let Err(e) = app.run("dialog.trashFiles", json!({"recentlyDeleted": true}))
    {
        app.toast(ui.ctx(), e);
    }
    if crate::menus::ui_enabled(app, "dialog.trashFiles")
        && Row::new(crate::i18n::tr("Move Files to Trash…")).named("button:contextTrashFiles").show(ui)
        && let Err(e) = app.run("dialog.trashFiles", json!({}))
    {
        app.toast(ui.ctx(), e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grid whose active photo the filter hides scans its photos for the Tab stop once per generation and active
    /// photo, not on every pass; a new generation, another active photo or a hit looks again.
    #[test]
    fn the_stop_lookup_scans_once_for_a_hidden_active_photo() {
        let ctx = egui::Context::default();
        let scans = std::cell::Cell::new(0);
        let lookup = |found: Option<usize>| {
            let scans = &scans;
            move |_| {
                scans.set(scans.get() + 1);
                found
            }
        };
        let (a, b) = (Some(PhotoId(1)), Some(PhotoId(2)));
        for _ in 0..5 {
            assert_eq!(stop_position(&ctx, 7, a, lookup(None)), None);
        }
        assert_eq!(scans.get(), 1, "a hidden active photo is looked for once in a generation");
        assert_eq!(stop_position(&ctx, 8, a, lookup(None)), None);
        assert_eq!(stop_position(&ctx, 8, b, lookup(None)), None);
        assert_eq!(scans.get(), 3, "a new generation or another active photo looks again");
        assert_eq!(stop_position(&ctx, 8, b, lookup(Some(4))), None, "the remembered miss stands for its generation");
        assert_eq!(stop_position(&ctx, 9, b, lookup(Some(4))), Some(4));
        assert_eq!(stop_position(&ctx, 9, b, lookup(Some(4))), Some(4), "a hit is not remembered as a miss");
        assert_eq!(scans.get(), 5);
        assert_eq!(stop_position(&ctx, 9, None, lookup(Some(0))), None, "no active photo: no lookup");
        assert_eq!(scans.get(), 5);
    }

    #[test]
    fn the_same_photo_in_another_source_scrolls_into_view() {
        let id = PhotoId(3);
        let all = lightcraft_engine::LibrarySource::All;
        let album = lightcraft_engine::LibrarySource::Album(lightcraft_catalog::AlbumId(9));
        let seen = |source| Seen::of(&lightcraft_catalog::Sort::default(), source, Some(id), Some(220.0));
        assert_eq!(follow_changed(seen(all), 4, seen(all), 5), Follow::Stay);
        assert_eq!(follow_changed(seen(all), 4, seen(album), 5), Follow::Active);
    }

    #[test]
    fn only_a_new_arrangement_is_a_new_order() {
        use lightcraft_catalog::Sort;
        use lightcraft_engine::LibrarySource;
        // 220 points is the default thumbnail size: `Auto` comes to days there
        let at = |sort: Sort, source: LibrarySource, grid: bool| Seen::of(&sort, source, None, grid.then_some(220.0));
        let all = LibrarySource::All;
        let sort = Sort::default();
        let flipped = Sort { ascending: !sort.ascending, ..sort };
        let regrouped = Sort { group: GroupBy::None, ..sort };
        let named = Sort { key: SortKey::FileName, ..sort };
        let named_regrouped = Sort { group: GroupBy::None, ..named };
        let seeded = Sort { seed: 9, ..sort };
        let new_order = |a: Seen, b: Seen| follow_changed(a, 4, b, 5);
        assert_eq!(new_order(at(sort, all, true), at(flipped, all, true)), Follow::NewOrder);
        assert_eq!(new_order(at(sort, all, true), at(regrouped, all, true)), Follow::NewOrder, "another grouping lays the photos out again");
        let days = Sort { group: GroupBy::Day, ..sort };
        // `Auto` at day size folds sparse neighbouring days into one header and `Day` does not
        assert_eq!(new_order(at(sort, all, true), at(days, all, true)), Follow::NewOrder, "Day lays out differently from Auto at day size");
        assert_eq!(new_order(at(days, all, true), at(sort, all, true)), Follow::NewOrder, "and back");
        assert_eq!(new_order(at(sort, all, true), at(Sort { group: GroupBy::Month, ..sort }, all, true)), Follow::NewOrder);
        // at 120 points `Auto` comes to months: picking Month then lays out nothing again
        let months = Sort { group: GroupBy::Month, ..sort };
        let small = |sort: Sort| Seen::of(&sort, all, None, Some(120.0));
        assert_eq!(new_order(small(sort), small(months)), Follow::Stay, "Month while Auto already shows months changes nothing");
        assert_eq!(new_order(small(months), small(sort)), Follow::Stay, "and back");
        // dragging the thumbnail-size slider moves what `Auto` comes to (days, then months) without choosing
        // anything else: the same choice is not another grouping
        let resized = |size: f32| Seen::of(&sort, all, None, Some(size));
        assert_ne!(resized(220.0).shown, resized(120.0).shown, "the slider changes what Auto comes to");
        assert_eq!(new_order(resized(220.0), resized(120.0)), Follow::Stay, "the thumbnail size alone is no new order");
        assert_eq!(new_order(at(sort, all, false), at(regrouped, all, false)), Follow::Stay, "the filmstrip has no date headers");
        assert_eq!(new_order(at(named, all, true), at(named_regrouped, all, true)), Follow::Stay, "a name sort has no date headers");
        assert_eq!(new_order(at(sort, all, true), at(seeded, all, true)), Follow::Stay, "only a shuffle has a seed");
        let shuffle = Sort { key: SortKey::Random, ..sort };
        assert_eq!(new_order(at(shuffle, all, true), at(Sort { seed: 9, ..shuffle }, all, true)), Follow::NewOrder);
        // Recently Added is always newest import first, grouped by import day: only the grouping counts
        let added = LibrarySource::RecentlyAdded;
        assert_eq!(new_order(at(sort, added, true), at(flipped, added, true)), Follow::Stay);
        assert_eq!(new_order(at(sort, added, true), at(Sort { key: SortKey::Random, seed: 3, ..sort }, added, true)), Follow::Stay);
        assert_eq!(new_order(at(named, added, true), at(named_regrouped, added, true)), Follow::NewOrder);
        // Recently Deleted has no date headers
        let deleted = LibrarySource::RecentlyDeleted;
        assert_eq!(new_order(at(sort, deleted, true), at(regrouped, deleted, true)), Follow::Stay);
        assert_eq!(new_order(at(sort, deleted, true), at(flipped, deleted, true)), Follow::NewOrder);
    }

    #[test]
    fn an_empty_folder_suggests_include_subfolders_only_while_it_is_off() {
        let off = lightcraft_engine::Browse { path: "/photos".into(), subfolders: false };
        let on = lightcraft_engine::Browse { path: "/photos".into(), subfolders: true };
        assert_eq!(empty_folder_hint(Some(&off)), "Turn on Include subfolders, or pick another folder under Local");
        assert_eq!(empty_folder_hint(Some(&on)), "Pick another folder under Local");
        assert_eq!(empty_folder_hint(None), "Pick another folder under Local");
    }

    #[test]
    fn ungrouped_justified_rows_fill_the_width() {
        let aspects = [1.5f32, 1.5, 0.66, 1.0, 1.5, 1.5, 1.5];
        let l = layout(&aspects, &[], 600.0, 150.0, false);
        assert!(l.headers.is_empty());
        assert_eq!(l.cells.len(), aspects.len());
        // full rows end at the right edge; rows are at most the target height
        let first_row: Vec<&Rect> = l.cells.iter().filter(|c| (c.top() - l.cells[0].top()).abs() < 0.01).collect();
        assert!(first_row.len() >= 2);
        assert!((first_row.last().unwrap().right() - 604.0).abs() < 0.5, "{first_row:?}");
        assert!(first_row.iter().all(|c| c.height() <= 150.0 + 0.01));
        let last = l.cells.last().unwrap();
        assert!(last.right() <= 604.0 + 0.5);
        assert!((l.height - (last.bottom() + 6.0)).abs() < 0.01);
    }

    #[test]
    fn vertical_navigation_uses_the_nearest_centre_in_uneven_rows() {
        let l = layout(&[2.0, 1.0, 1.0, 1.0, 1.0], &[(0, 2), (2, 3)], 300.0, 100.0, false);
        assert_eq!(vertical_neighbor(&l, 1, true), Some(4));
        assert_eq!(vertical_neighbor(&l, 4, false), Some(1));
        assert_eq!(vertical_neighbor(&l, 1, false), None, "first row");
        assert_eq!(vertical_neighbor(&l, 3, true), None, "last row");
        assert_eq!(vertical_neighbor(&l, l.cells.len(), false), None, "outside the layout");
    }

    #[test]
    fn groups_start_new_rows_below_their_headers() {
        let aspects = [1.5f32; 7];
        let l = layout(&aspects, &[(0, 2), (2, 5)], 1000.0, 200.0, false);
        assert_eq!(l.headers.len(), 2);
        assert_eq!(l.headers[0].top(), 4.0);
        assert_eq!(l.headers[0].height(), HEADER_H);
        // group 1: two photos in a short row below its header (not stretched)
        assert_eq!(l.cells[0].top(), l.headers[0].bottom());
        assert!((l.cells[0].height() - 200.0).abs() < 0.01);
        assert_eq!(l.cells[1].top(), l.cells[0].top());
        // group 2 starts on a new row below its own header, after group 1's photos
        assert!(l.headers[1].top() >= l.cells[1].bottom());
        assert_eq!(l.cells[2].top(), l.headers[1].bottom());
        assert!((l.cells[2].left() - 4.0).abs() < 0.01, "a group's first photo starts the row");
        for c in &l.cells[2..] {
            assert!(c.top() >= l.headers[1].bottom());
        }
        // every photo has a cell; nothing overlaps
        for (i, a) in l.cells.iter().enumerate() {
            assert!(a.width() > 0.0);
            for b in &l.cells[i + 1..] {
                assert!(!a.shrink(0.5).intersects(b.shrink(0.5)), "{a:?} {b:?}");
            }
            for h in &l.headers {
                assert!(!a.shrink(0.5).intersects(*h));
            }
        }
    }

    /// The row index covers every cell once, in order and top to bottom, so the visible cells
    /// are found by binary search.
    #[test]
    fn rows_index_every_cell_top_to_bottom() {
        let aspects: Vec<f32> = (0..500).map(|i| [1.5f32, 0.66, 1.0, 1.78][i % 4]).collect();
        let groups = [(0, 7), (7, 200), (207, 1), (208, 292)];
        for square in [false, true] {
            let l = layout(&aspects, &groups, 900.0, 140.0, square);
            let mut next = 0;
            for (k, row) in l.rows.iter().enumerate() {
                assert_eq!(row.start, next, "rows are contiguous");
                assert!(row.end > row.start);
                for c in &l.cells[row.start..row.end] {
                    assert!((c.top() - row.top).abs() < 0.01 && (c.bottom() - row.bottom).abs() < 0.01, "{c:?} {row:?}");
                }
                if let Some(prev) = k.checked_sub(1).map(|p| l.rows[p]) {
                    assert!(row.top > prev.bottom, "{prev:?} {row:?}");
                }
                next = row.end;
            }
            assert_eq!(next, aspects.len());
            // the binary search finds exactly the cells a linear scan does
            for (top, bottom) in [(0.0, 300.0), (1234.0, 2100.0), (l.height - 50.0, l.height + 900.0), (-500.0, -1.0)] {
                let band = Rect::from_min_max(pos2(0.0, top), pos2(2000.0, bottom));
                let want: Vec<usize> = (0..aspects.len()).filter(|i| l.cells[*i].intersects(band)).collect();
                let got: Vec<usize> = rows_between(&l.rows, top, bottom).iter().flat_map(|r| r.start..r.end).collect();
                assert_eq!(got, want, "square {square} {top}..{bottom}");
            }
        }
    }

    #[test]
    fn square_grid_groups_and_auto_levels() {
        let l = layout(&[1.0; 5], &[(0, 3), (3, 2)], 400.0, 100.0, true);
        // 4 columns: group 1 fills 3 cells of a row, group 2 starts a new row
        assert_eq!(l.cells[0].top(), l.cells[2].top());
        assert_eq!(l.cells[3].left(), 4.0);
        assert!(l.cells[3].top() > l.cells[0].bottom() + HEADER_H - 1.0);
        assert!((l.cells[0].width() - l.cells[0].height()).abs() < 0.01);
        assert_eq!(resolve_group(GroupBy::Auto, 220.0), GroupBy::Auto);
        assert_eq!(resolve_group(GroupBy::Day, 90.0), GroupBy::Day);
        assert_eq!(resolve_group(GroupBy::Auto, 120.0), GroupBy::Month);
        assert_eq!(resolve_group(GroupBy::Auto, 90.0), GroupBy::Year);
        assert_eq!(resolve_group(GroupBy::None, 220.0), GroupBy::None);
        assert_eq!(resolve_group(GroupBy::Year, 400.0), GroupBy::Year);
    }
}
