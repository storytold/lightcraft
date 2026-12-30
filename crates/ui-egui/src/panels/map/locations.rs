//! Saved locations on the Map view (LRC-MAP-LOCATIONS): every location in view is a circle with its
//! name; the active one (picked in the list) has a centre and a radius handle that move it (unless
//! Lock Markers is on), saved when let go (`map.location.update`).
//!
//! The list in the navigator panel is a tree: folders (nested up to 16 levels) and the locations in
//! them. Each row shows the photos in view inside it and has a checkbox selecting them. A folder has a
//! disclosure button (open or closed, saved) and its count and checkbox cover every location inside it;
//! a location has a private mark. Right-click menus: a location's has Go To, Select Photos, Rename…,
//! Private, Delete… (with a confirmation) and Move To; a folder's has New Folder Inside, Rename…,
//! Delete… (with a confirmation; what it holds moves up) and Move To (the top level and every folder, by
//! depth). A row can be dragged onto a folder, or onto the list's header for the top level. `+` makes a
//! location at the map's centre, or around the selected photos with a position, and the folder button
//! next to it a folder, both in the folder picked (which opens, so the new row is named in place).
//! Distances are along the Earth's surface (`lightcraft_catalog::rules::GpsCircle`), so circles
//! across the antimeridian and around a pole work. Ported in spirit from PR #906 (Jason Baldwin).

use craft::theme::TypeRole;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use egui::{Align2, Painter, Pos2, Rect, Stroke, pos2, vec2};
use lightcraft_catalog::rules::{EARTH_RADIUS_M, distance_m};
use lightcraft_engine::locations::{LocationFolder, MAX_DEPTH, SavedLocation};
use lightcraft_engine::map::Viewport;
use lightcraft_geom::{LatLon, Point};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::MapUi;
use crate::theme::Tokens;

/// How far from a handle a press still takes it (points).
const HANDLE_HIT: f32 = 9.0;
/// A handle of the active location being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle {
    Centre,
    Radius,
}

/// The active location's handle being dragged: which location and handle, and where it is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocationDrag {
    pub id: u64,
    pub handle: Handle,
    pub at: Pos2,
}

/// A location as drawn this frame (`map.state` → `locations`).
#[derive(Clone, Debug)]
pub struct DrawnLocation {
    pub id: u64,
    pub at: Pos2,
    pub radius_px: f32,
    pub active: bool,
}

/// Screen points per metre at latitude `lat` for view `vp` (0 when it can't be told).
fn px_per_metre(vp: &Viewport, lat: f64) -> f64 {
    let world = lightcraft_engine::map::mercator::world_size(vp.zoom);
    let metres_round = 2.0 * std::f64::consts::PI * EARTH_RADIUS_M * lat.to_radians().cos().abs();
    if metres_round > 1.0 { world / metres_round } else { 0.0 }
}

/// Where `l` is drawn on a canvas at `origin`: centre and radius in points (the radius capped so a
/// huge circle stays drawable).
fn placed(l: &SavedLocation, vp: &Viewport, origin: Pos2) -> Option<(Pos2, f32)> {
    let c = LatLon::new(l.lat, l.lon)?;
    let p = vp.to_screen(c);
    let r = (l.radius * px_per_metre(vp, l.lat)).min(1e6) as f32;
    let at = pos2(origin.x + p.x as f32, origin.y + p.y as f32);
    (at.x.is_finite() && at.y.is_finite() && r.is_finite()).then_some((at, r))
}

/// The location `id` with a handle drag applied (what is drawn while dragging, and saved on release).
fn dragged(l: &SavedLocation, d: &LocationDrag, vp: &Viewport, origin: Pos2) -> SavedLocation {
    let mut l = l.clone();
    let p = vp.to_lat_lon(Point::new(f64::from(d.at.x - origin.x), f64::from(d.at.y - origin.y)));
    match d.handle {
        Handle::Centre => {
            l.lat = p.lat;
            l.lon = p.lon;
        }
        Handle::Radius => {
            let r = distance_m(l.lat, l.lon, p.lat, p.lon);
            if r.is_finite() {
                l.radius = r.clamp(lightcraft_catalog::rules::MIN_RADIUS_M, lightcraft_catalog::rules::MAX_RADIUS_M);
            }
        }
    }
    l
}

/// A press at `at` on the active location's handle (unless markers are locked): the drag it starts.
pub fn grab(app: &LightcraftApp, m: &MapUi, vp: &Viewport, origin: Pos2, at: Pos2) -> Option<LocationDrag> {
    if m.locked {
        return None;
    }
    let id = m.active_location?;
    let l = app.session.map.locations.get(id)?;
    let (c, r) = placed(l, vp, origin)?;
    let radius_handle = pos2(c.x + r, c.y);
    if at.distance(radius_handle) <= HANDLE_HIT {
        Some(LocationDrag { id, handle: Handle::Radius, at: radius_handle })
    } else if at.distance(c) <= HANDLE_HIT {
        Some(LocationDrag { id, handle: Handle::Centre, at: c })
    } else {
        None
    }
}

/// Save a handle drag that ended over the map (`map.location.update`).
pub fn drop_drag(app: &mut LightcraftApp, ctx: &egui::Context, d: &LocationDrag, vp: &Viewport, origin: Pos2) {
    let Some(l) = app.session.map.locations.get(d.id).cloned() else { return };
    let moved = dragged(&l, d, vp, origin);
    let p = match d.handle {
        Handle::Centre => json!({"id": d.id, "lat": moved.lat, "lon": moved.lon}),
        Handle::Radius => json!({"id": d.id, "radius": moved.radius}),
    };
    if let Err(e) = app.run("map.location.update", p) {
        app.toast(ctx, e);
    }
}

/// Draw every saved location in view (the active one with its handles), and record them.
pub fn draw(app: &mut LightcraftApp, painter: &Painter, canvas: Rect, vp: &Viewport, m: &MapUi) {
    let origin = canvas.min;
    let t = Tokens::get(painter.ctx());
    let list: Vec<SavedLocation> = app.session.map.locations.list().to_vec();
    for l in &list {
        let shown = match m.location_drag {
            Some(d) if d.id == l.id => dragged(l, &d, vp, origin),
            _ => l.clone(),
        };
        let Some((c, r)) = placed(&shown, vp, origin) else { continue };
        if !canvas.expand(r).contains(c) && !canvas.intersects(Rect::from_center_size(c, vec2(2.0 * r, 2.0 * r))) {
            continue;
        }
        let active = m.active_location == Some(l.id);
        let colour = if l.private { t.map_location_private } else { t.map_location };
        painter.circle_filled(c, r.max(3.0), colour.gamma_multiply(if active { 0.16 } else { 0.08 }));
        painter.circle_stroke(c, r.max(3.0), Stroke::new(if active { 2.0 } else { 1.5 }, colour.gamma_multiply(0.85)));
        painter.text(
            pos2(c.x, c.y - r.max(3.0) - 4.0),
            Align2::CENTER_BOTTOM,
            &l.name,
            Tokens::role_ctx(painter.ctx(), TypeRole::Label),
            t.map_location_label,
        );
        if active && !m.locked {
            for h in [c, pos2(c.x + r, c.y)] {
                painter.circle(h, 5.0, t.map_edge_hover, Stroke::new(1.5, colour));
            }
        }
        app.map_drawn.locations.push(DrawnLocation { id: l.id, at: c, radius_px: r, active });
    }
}

/// Zoom that shows a circle of `radius` metres in a map of ~800 points.
pub fn zoom_for(radius: f64) -> f64 {
    let r = if radius.is_finite() { radius.max(1.0) } else { 1000.0 };
    (40_075_016.0 / (r * 2.0 * 3.0)).log2().clamp(2.0, 17.0)
}

/// A row dragged in the list (egui's drag-and-drop payload, with the library it was picked up in):
/// it moves into the folder it is dropped on, or to the top level when dropped on the list's header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Moving {
    Location(u64),
    Folder(u64),
}

/// What a row of the list, its menu or a drop asked for (acted on once the list is drawn).
enum Ask {
    Location(u64, &'static str, Value),
    Folder(u64, &'static str, Value),
    NewFolder(Option<u64>),
    /// A row moved into a folder (none: the top level).
    Move(Moving, Option<u64>),
}

/// Edit Radius…'s units: (unit, menu label, key) and metres per unit in [`metres_per`].
const UNITS: [(&str, &str, &str); 4] = [("m", "m", "m"), ("km", "km", "km"), ("ft", "ft", "ft"), ("mi", "mi", "mi")];

/// The saved unit, or km when it isn't one of [`UNITS`].
fn unit_of(saved: &str) -> &'static str {
    UNITS.iter().map(|u| u.0).find(|u| *u == saved).unwrap_or("km")
}

/// Whether a comma in `typed` could be a thousands separator as well as a decimal comma: it is followed by
/// exactly three digits ("1,500").
fn comma_is_ambiguous(typed: &str) -> bool {
    typed.split(',').skip(1).any(|tail| tail.len() == 3 && tail.bytes().all(|b| b.is_ascii_digit()))
}

fn metres_per(unit: &str) -> f64 {
    match unit {
        "m" => 1.0,
        "ft" => 0.3048,
        "mi" => 1609.344,
        _ => 1000.0,
    }
}

/// A radius in metres shown in `unit`: at most 3 decimals, no trailing zeros.
fn radius_text(metres: f64, unit: &str) -> String {
    let s = format!("{:.3}", metres / metres_per(unit));
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Points of indent per folder level.
const INDENT: f32 = 14.0;
/// Levels past which a row is indented no further, so that it and its count stay inside the panel.
const MAX_INDENT_LEVELS: usize = 4;
/// Width kept free at the end of a row for its count (points).
const COUNT_ROOM: f32 = 44.0;
/// The least width a row's name gets, however far in it is (points).
const MIN_NAME_WIDTH: f32 = 24.0;
/// The tallest the Move To submenu grows before it scrolls (points).
const MOVE_MENU_HEIGHT: f32 = 320.0;

/// Points of indent for a row `depth` levels down.
fn indent(depth: usize) -> f32 {
    INDENT * depth.min(MAX_INDENT_LEVELS) as f32
}

/// A row's name as a selectable label cut short with … where the row would run past the panel,
/// leaving room for its count; the whole name shows on hover when it was cut.
fn name_label(ui: &mut egui::Ui, selected: bool, text: &str) -> egui::Response {
    let room = (ui.available_width() - COUNT_ROOM).max(MIN_NAME_WIDTH);
    let font = egui::TextStyle::Button.resolve(ui.style());
    let wide = ui.painter().layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER).size().x + 2.0 * ui.spacing().button_padding.x > room;
    let r = ui
        .scope(|ui| {
            ui.set_max_width(room);
            ui.add(egui::Button::selectable(selected, text).truncate())
        })
        .inner;
    if wide { r.on_hover_text(text) } else { r }
}

/// The folders and locations directly in each folder (none: the top level).
type Children<'a> = HashMap<Option<u64>, (Vec<&'a LocationFolder>, Vec<&'a SavedLocation>)>;

/// [`Children`] of `locations` and `folders`, grouped once per frame: folders by name, then
/// locations in the order they were made.
fn group<'a>(locations: &'a [SavedLocation], folders: &'a [LocationFolder]) -> Children<'a> {
    let mut by: Children<'a> = HashMap::new();
    for f in folders {
        by.entry(f.parent).or_default().0.push(f);
    }
    for l in locations {
        by.entry(l.folder).or_default().1.push(l);
    }
    for (f, _) in by.values_mut() {
        f.sort_by_cached_key(|f| f.name.to_lowercase());
    }
    by
}

/// The photos each folder holds (any location in it, at any depth, each photo once), from the
/// locations' photos `held`. A folder's are its own locations' plus its subfolders', merged deepest
/// first, so a location's photos are gone through once, not again for every folder above it.
fn folder_photos(locations: &[SavedLocation], folders: &[LocationFolder], held: &HashMap<u64, Vec<u64>>) -> HashMap<u64, Vec<u64>> {
    let parent: HashMap<u64, Option<u64>> = folders.iter().map(|f| (f.id, f.parent)).collect();
    // levels above a folder (a loop, or a folder that is missing, ends the walk)
    let depth = |id: u64| {
        let mut at = parent.get(&id).copied().flatten();
        let mut d = 0;
        while let Some(p) = at.filter(|_| d < MAX_DEPTH) {
            d += 1;
            at = parent.get(&p).copied().flatten();
        }
        d
    };
    let mut sets: HashMap<u64, HashSet<u64>> = HashMap::new();
    for l in locations {
        if let Some(f) = l.folder.filter(|f| parent.contains_key(f)) {
            sets.entry(f).or_default().extend(held.get(&l.id).into_iter().flatten().copied());
        }
    }
    let mut order: Vec<&LocationFolder> = folders.iter().collect();
    order.sort_by_key(|f| std::cmp::Reverse(depth(f.id)));
    for f in order {
        if let Some(p) = f.parent.filter(|p| parent.contains_key(p))
            && let Some(mine) = sets.remove(&f.id)
        {
            sets.entry(p).or_default().extend(mine.iter().copied());
            sets.insert(f.id, mine);
        }
    }
    sets.into_iter().map(|(f, s)| (f, s.into_iter().collect())).collect()
}

/// The folders whose photos (see [`folder_photos`]) are all selected; each folder's photos are
/// gone through once, and a folder stops at its first photo not selected.
fn folders_all_selected(folder_held: &HashMap<u64, Vec<u64>>, selected: &HashSet<u64>) -> HashSet<u64> {
    folder_held
        .iter()
        .filter(|(_, ids)| !ids.is_empty() && ids.len() <= selected.len() && ids.iter().all(|id| selected.contains(id)))
        .map(|(f, _)| *f)
        .collect()
}

/// A row's own scope: its widget ids come from `key` (`push_id` would still mix in the draw order).
fn row_scope(ui: &egui::Ui, key: (&str, u64)) -> egui::UiBuilder {
    egui::UiBuilder::new().scope_id(ui.scope_id().with(("map-row", key)))
}

/// What the list draws from: the saved locations and folders, and the photos in view inside each.
struct Tree<'a> {
    by_parent: Children<'a>,
    /// photos in view inside each location, by id; and how many each folder holds
    held: &'a HashMap<u64, Vec<u64>>,
    held_folders: &'a HashMap<u64, Vec<u64>>,
    /// the folders whose photos are all selected (see [`folders_all_selected`])
    folder_all: &'a HashSet<u64>,
    selected: &'a HashSet<u64>,
    t: &'a Tokens,
    /// Photos are carried from the filmstrip: a location row takes them (its centre becomes theirs).
    carrying: bool,
    /// The library open ([`lightcraft_engine::Session::library_generation`]): a row's drag payload
    /// carries it, so a row picked up before another library was opened moves nothing there.
    library: u64,
    /// The rows drawn, in order, for the keys; and the key the focused row took this frame.
    nav: RefCell<Vec<NavRow>>,
    key: Cell<Option<(Moving, egui::Key)>>,
}

/// Where the list keeps its rows' widget names and focus ids (egui temp data).
pub(crate) fn rows_focus_id() -> egui::Id {
    egui::Id::unique("map-location-rows")
}

/// A row drawn: the widget that takes the focus, what it is, the folder holding it, and whether
/// it is an open folder.
struct NavRow {
    focus: egui::Id,
    /// Where it is drawn, so the list scrolls to it when a key moves the focus there.
    rect: Rect,
    row: Moving,
    parent: Option<u64>,
    open: bool,
}

impl<'a> Tree<'a> {
    /// The folders and locations directly in `parent`: folders by name, then locations in the
    /// order they were made.
    fn children(&self, parent: Option<u64>) -> (&[&'a LocationFolder], &[&'a SavedLocation]) {
        self.by_parent.get(&parent).map_or((&[], &[]), |(f, l)| (f.as_slice(), l.as_slice()))
    }

    /// The folders and locations a row is drawn for now: those whose folders above are all open.
    fn visible(&self) -> (HashSet<u64>, HashSet<u64>) {
        fn walk(t: &Tree<'_>, parent: Option<u64>, depth: usize, out: &mut (HashSet<u64>, HashSet<u64>)) {
            if depth > MAX_DEPTH {
                return;
            }
            let (folders, locations) = t.children(parent);
            out.1.extend(locations.iter().map(|l| l.id));
            for f in folders {
                out.0.insert(f.id);
                if f.open {
                    walk(t, Some(f.id), depth + 1, out);
                }
            }
        }
        let mut out = (HashSet::new(), HashSet::new());
        walk(self, None, 0, &mut out);
        out
    }

    /// The folder `row` is in now (`Some(None)`: the top level; `None`: it isn't listed).
    fn parent_of(&self, row: Moving) -> Option<Option<u64>> {
        self.by_parent.iter().find_map(|(parent, (folders, locations))| match row {
            Moving::Folder(id) => folders.iter().any(|f| f.id == id).then_some(*parent),
            Moving::Location(id) => locations.iter().any(|l| l.id == id).then_some(*parent),
        })
    }

    /// Whether dropping `row` into `to` changes anything (not a row onto the folder it is in or onto
    /// itself, which a slipped click makes).
    fn moves(&self, row: Moving, to: Option<u64>) -> bool {
        to.is_none_or(|t| row != Moving::Folder(t)) && self.parent_of(row).is_some_and(|now| now != to)
    }

    /// How many levels folder `id` takes: itself and the folders inside it, at most [`MAX_DEPTH`].
    fn levels(&self, id: u64, from: usize) -> usize {
        if from >= MAX_DEPTH {
            return 1;
        }
        1 + self.children(Some(id)).0.iter().map(|f| self.levels(f.id, from + 1)).max().unwrap_or(0)
    }

    /// Draw the rows of `parent` (and, when open, of the folders in it) at `depth`.
    fn level(&self, ui: &mut egui::Ui, m: &mut MapUi, parent: Option<u64>, depth: usize, ask: &mut Option<Ask>) {
        // (the model never nests deeper; a guard against a loop all the same)
        if depth > MAX_DEPTH {
            return;
        }
        let (folders, locations) = self.children(parent);
        // each row's widget ids come from what it shows, not where it is drawn: a folder opening above
        // the focused row leaves the focus on it
        for f in folders {
            ui.scope_builder(row_scope(ui, ("folder", f.id)), |ui| self.folder_row(ui, m, f, depth, ask));
            if f.open {
                self.level(ui, m, Some(f.id), depth + 1, ask);
            }
        }
        for l in locations {
            ui.scope_builder(row_scope(ui, ("location", l.id)), |ui| self.location_row(ui, m, l, depth, ask));
        }
    }

    /// Keep `resp` (a row's name) for the keys; when it has the focus, the arrows and F2 are its
    /// (not egui's move to the next widget) and the one pressed is acted on once the list is drawn.
    fn nav_row(&self, ui: &egui::Ui, resp: &egui::Response, row: Moving, parent: Option<u64>, open: bool) {
        self.nav.borrow_mut().push(NavRow { focus: resp.id, rect: resp.rect, row, parent, open });
        // an editor on this row just closed: the keyboard comes back to the row
        if ui.data(|d| d.get_temp::<Moving>(refocus_key())) == Some(row) {
            ui.data_mut(|d| d.remove::<Moving>(refocus_key()));
            resp.request_focus();
        }
        if !resp.has_focus() {
            return;
        }
        if resp.gained_focus() {
            resp.scroll_to_me(None);
        }
        ui.painter().rect_stroke(resp.rect, 3.0, Stroke::new(1.5, self.t.accent), egui::StrokeKind::Inside);
        // the app's shortcuts leave this row its keys ([`row_has_focus`])
        ui.data_mut(|d| d.insert_temp(row_focus_key(), resp.id));
        // its menu is open (Shift+F10): the arrows are the menu's
        if egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(resp)) {
            return;
        }
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(resp.id, egui::EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: false })
        });
        use egui::Key;
        let key = ui.input_mut(|i| {
            [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight, Key::F2].into_iter().find(|k| i.consume_key(egui::Modifiers::NONE, *k))
        });
        if let Some(k) = key {
            // egui may have picked a neighbour to focus from the same key: cancel that
            ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            self.key.set(Some((row, k)));
        }
    }

    /// The key the focused row took: Up / Down move between rows, Right opens a folder (open: to its
    /// first row), Left closes it (else to the folder holding the row), F2 renames.
    fn keys(&self, ui: &egui::Ui, ask: &mut Option<Ask>) {
        use egui::Key;
        let rows = self.nav.borrow();
        // each row's widget name and focus id, so a row can be given the focus by its name (tests)
        let named: Vec<(String, egui::Id)> = rows
            .iter()
            .map(|r| match r.row {
                Moving::Location(id) => (format!("map:location:{id}"), r.focus),
                Moving::Folder(id) => (format!("map:folder:{id}"), r.focus),
            })
            .collect();
        ui.data_mut(|d| d.insert_temp(rows_focus_id(), named));
        // a row that wasn't drawn (inside a closed folder, or gone) can't take the focus back
        if ui.data(|d| d.get_temp::<Moving>(refocus_key())).is_some_and(|p| !rows.iter().any(|r| r.row == p)) {
            ui.data_mut(|d| d.remove::<Moving>(refocus_key()));
        }
        let Some((row, key)) = self.key.take() else { return };
        let Some((i, this)) = rows.iter().enumerate().find(|(_, r)| r.row == row) else { return };
        let focus = |j: Option<usize>| {
            if let Some(r) = j.and_then(|j| rows.get(j)) {
                ui.memory_mut(|m| m.request_focus(r.focus));
                // (the row was drawn already, so it is scrolled to now: the next pass wouldn't see it gain the focus)
                ui.scroll_to_rect(r.rect, None);
            }
        };
        match (key, row) {
            (Key::ArrowDown, _) => focus(Some(i + 1)),
            (Key::ArrowUp, _) => focus(i.checked_sub(1)),
            (Key::ArrowRight, Moving::Folder(id)) if !this.open => *ask = Some(Ask::Folder(id, "open", json!(true))),
            (Key::ArrowRight, Moving::Folder(id)) => focus(Some(i + 1).filter(|j| rows.get(*j).is_some_and(|n| n.parent == Some(id)))),
            (Key::ArrowLeft, Moving::Folder(id)) if this.open => *ask = Some(Ask::Folder(id, "open", json!(false))),
            (Key::ArrowLeft, _) => focus(this.parent.and_then(|p| rows.iter().position(|r| r.row == Moving::Folder(p)))),
            (Key::F2, Moving::Location(id)) => *ask = Some(Ask::Location(id, "rename", Value::Null)),
            (Key::F2, Moving::Folder(id)) => *ask = Some(Ask::Folder(id, "rename", Value::Null)),
            _ => {}
        }
    }

    /// The checkbox selecting `inside` (ticked when all of it is selected), named after the row's
    /// `name` for screen readers: `Some(ticked)` when clicked.
    fn checkbox(&self, ui: &mut egui::Ui, widget: String, name: &str, enabled: bool, mut all: bool) -> Option<bool> {
        let cb = ui.add_enabled(enabled, egui::Checkbox::without_text(&mut all));
        cb.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::CheckBox, cb.enabled(), all, crate::i18n::tr_format!("Select the photos in “{name}”", name = name))
        });
        crate::widgets::register(ui, widget, cb.rect);
        cb.changed().then_some(all)
    }

    fn count(&self, ui: &mut egui::Ui, n: usize) {
        let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(gap.item);
            ui.label(egui::RichText::new(n.to_string()).small().color(self.t.text_dim));
        });
    }

    fn folder_row(&self, ui: &mut egui::Ui, m: &mut MapUi, f: &LocationFolder, depth: usize, ask: &mut Option<Ask>) {
        let count = self.held_folders.get(&f.id).map_or(0, Vec::len);
        let all = self.folder_all.contains(&f.id);
        let row = ui.horizontal(|ui| {
            ui.add_space(6.0 + indent(depth));
            // (named whole: a folder called "Trips (2019)" has no key hint in its brackets)
            let toggle = crate::widgets::icon_button_named(
                ui,
                &format!("map:folder:toggle:{}", f.id),
                if f.open { Icon::ChevronDown } else { Icon::ChevronRight },
                vec2(16.0, 16.0),
                false,
                true,
                &crate::panels::left::disclosure_name(f.open, &f.name),
            );
            if toggle.clicked() {
                *ask = Some(Ask::Folder(f.id, "open", json!(!f.open)));
            }
            if let Some(all) = self.checkbox(ui, format!("map:folder:check:{}", f.id), &f.name, count > 0, all) {
                *ask = Some(Ask::Folder(f.id, if all { "select" } else { "deselect" }, Value::Null));
            }
            // (the icon only decorates: the row's name says it is a folder)
            let (_, icon) = ui.allocate_space(vec2(16.0, 16.0));
            paint(ui.painter(), icon, Icon::Folder, self.t.icon);
            if let Some((id, text)) = m.renaming_folder.as_mut()
                && *id == f.id
            {
                let label = crate::i18n::tr_format!("Rename folder “{name}”", name = f.name);
                if let Some(done) = rename_field(ui, "field:folderName", &label, text) {
                    *ask = Some(Ask::Folder(f.id, "rename", done.map_or(Value::Null, |n| json!(n))));
                }
                return;
            }
            let picked = m.active_folder == Some(f.id);
            let resp = name_label(ui, picked, &f.name).interact(egui::Sense::click_and_drag());
            // a folder and a location of one name are told apart
            let spoken = crate::i18n::tr_format!("{name} (folder)", name = f.name);
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, resp.enabled(), picked, spoken.clone()));
            crate::widgets::register_response(format!("map:folder:{}", f.id), resp.rect, &resp);
            resp.dnd_set_drag_payload((self.library, Moving::Folder(f.id)));
            self.nav_row(ui, &resp, Moving::Folder(f.id), f.parent, f.open);
            if resp.clicked() {
                *ask = Some(Ask::Folder(f.id, "pick", Value::Null));
            }
            row_menu(ui, &resp, |ui| {
                for (key, label) in [("newFolder", "New Folder Inside"), ("rename", "Rename…"), ("delete", "Delete…")] {
                    // (a folder at the deepest level can't hold another)
                    let fits = key != "newFolder" || depth + 1 < MAX_DEPTH;
                    let b = ui.add_enabled(fits, egui::Button::new(crate::i18n::tr(label)));
                    crate::widgets::register(ui, format!("map:folder:menu:{key}"), b.rect);
                    if b.clicked() {
                        *ask = Some(if key == "newFolder" { Ask::NewFolder(Some(f.id)) } else { Ask::Folder(f.id, key, Value::Null) });
                        ui.close();
                    }
                }
                if let Some(to) = self.move_menu(ui, Moving::Folder(f.id), f.parent) {
                    *ask = Some(Ask::Move(Moving::Folder(f.id), to));
                    ui.close();
                }
            });
            self.count(ui, count);
        });
        // a row dropped on a folder goes into it (not onto itself or the folder it is in: nothing to do;
        // a folder onto one it holds: the model refuses)
        // (one picked up in another library: nothing)
        if let Some(p) = row.response.dnd_release_payload::<(u64, Moving)>().filter(|p| p.0 == self.library) {
            if self.moves(p.1, Some(f.id)) {
                *ask = Some(Ask::Move(p.1, Some(f.id)));
            }
        } else if row.response.dnd_hover_payload::<(u64, Moving)>().is_some_and(|p| p.0 == self.library) {
            ui.painter().rect_stroke(row.response.rect, 3.0, Stroke::new(1.5, self.t.pick), egui::StrokeKind::Inside);
        }
        // Delete… asks first
        if m.confirm_delete_folder == Some(f.id) {
            // (wrapped: the question and its buttons stay inside the panel)
            ui.horizontal_wrapped(|ui| {
                ui.add_space(24.0 + indent(depth));
                let q = crate::i18n::tr_format!("Delete “{name}”? What it holds moves up.", name = f.name);
                ui.label(egui::RichText::new(q).small().color(self.t.text));
                let d = ui.small_button(crate::i18n::tr("Delete"));
                crate::widgets::register(ui, "map:folder:confirmDelete", d.rect);
                if d.clicked() {
                    *ask = Some(Ask::Folder(f.id, "remove", Value::Null));
                }
                if ui.small_button(crate::i18n::tr("Cancel")).clicked() {
                    m.confirm_delete_folder = None;
                }
            });
        }
    }

    fn location_row(&self, ui: &mut egui::Ui, m: &mut MapUi, l: &SavedLocation, depth: usize, ask: &mut Option<Ask>) {
        let inside: &[u64] = self.held.get(&l.id).map_or(&[], Vec::as_slice);
        ui.horizontal(|ui| {
            // (past a folder's disclosure button, so the checkboxes of a level line up)
            ui.add_space(6.0 + indent(depth) + 16.0 + ui.spacing().item_spacing.x);
            if let Some(all) = self.checkbox(
                ui,
                format!("map:location:check:{}", l.id),
                &l.name,
                !inside.is_empty(),
                !inside.is_empty() && inside.iter().all(|id| self.selected.contains(id)),
            ) {
                *ask = Some(Ask::Location(l.id, if all { "select" } else { "deselect" }, Value::Null));
            }
            if let Some((id, text)) = m.renaming.as_mut()
                && *id == l.id
            {
                let label = crate::i18n::tr_format!("Rename location “{name}”", name = l.name);
                if let Some(done) = rename_field(ui, "field:locationName", &label, text) {
                    *ask = Some(Ask::Location(l.id, "rename", done.map_or(Value::Null, |n| json!(n))));
                }
                return;
            }
            let label = if l.private { format!("🔒 {}", l.name) } else { l.name.clone() };
            let resp = name_label(ui, m.active_location == Some(l.id), &label).interact(egui::Sense::click_and_drag());
            crate::widgets::register_response(format!("map:location:{}", l.id), resp.rect, &resp);
            resp.dnd_set_drag_payload((self.library, Moving::Location(l.id)));
            self.nav_row(ui, &resp, Moving::Location(l.id), l.folder, false);
            if resp.clicked() {
                *ask = Some(Ask::Location(l.id, "goto", Value::Null));
            }
            // only where the row can be seen: one scrolled out of the list keeps its rect, under the
            // mini-map or the Albums section (nor one under a floating panel)
            if self.carrying && crate::docking::document_drop_target(ui, resp.rect, ui.input(|i| i.pointer.latest_pos())) {
                ui.painter().rect_stroke(resp.rect.expand(1.0), 3.0, Stroke::new(1.5, self.t.accent), egui::StrokeKind::Outside);
                crate::panels::grid::drag_hint(ui.ctx(), crate::i18n::tr_format!("Place at “{name}”", name = l.name));
                if ui.input(|i| i.pointer.primary_released()) {
                    *ask = Some(Ask::Location(l.id, "dropPhotos", Value::Null));
                }
            }
            row_menu(ui, &resp, |ui| {
                for (key, label) in [
                    ("goto", "Go To"),
                    ("select", "Select Photos"),
                    ("rename", "Rename…"),
                    ("radius", "Edit Radius…"),
                    ("private", "Private"),
                    ("delete", "Delete…"),
                ] {
                    let b = if key == "private" {
                        let mut on = l.private;
                        let r = ui.checkbox(&mut on, crate::i18n::tr(label));
                        if r.clicked() {
                            *ask = Some(Ask::Location(l.id, "private", json!(on)));
                            ui.close();
                        }
                        r
                    } else {
                        let r = ui.button(crate::i18n::tr(label));
                        if r.clicked() {
                            *ask = Some(Ask::Location(l.id, key, Value::Null));
                            ui.close();
                        }
                        r
                    };
                    crate::widgets::register(ui, format!("map:location:menu:{key}"), b.rect);
                }
                if let Some(to) = self.move_menu(ui, Moving::Location(l.id), l.folder) {
                    *ask = Some(Ask::Move(Moving::Location(l.id), to));
                    ui.close();
                }
            });
            self.count(ui, inside.len());
        });
        // Delete… asks first
        if m.confirm_delete == Some(l.id) {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(24.0 + indent(depth));
                ui.label(egui::RichText::new(crate::i18n::tr_format!("Delete “{name}”?", name = l.name)).small().color(self.t.text));
                let d = ui.small_button(crate::i18n::tr("Delete"));
                crate::widgets::register(ui, "map:location:confirmDelete", d.rect);
                if d.clicked() {
                    *ask = Some(Ask::Location(l.id, "remove", Value::Null));
                }
                if ui.small_button(crate::i18n::tr("Cancel")).clicked() {
                    m.confirm_delete = None;
                }
            });
        }
        // Edit Radius…: a number in the unit picked, applied on Return or Apply
        if let Some((id, mut text)) = m.editing_radius.clone()
            && id == l.id
        {
            let unit = unit_of(&m.radius_unit);
            let mut done = None;
            // untouched, the draft follows the radius (the map's handle or a command may change it meanwhile)
            if !m.radius_typed {
                text = radius_text(l.radius, unit);
            }
            // wrapped: at the panel's least width the field, unit, Apply and Cancel don't fit on one line
            ui.horizontal_wrapped(|ui| {
                ui.add_space(24.0 + indent(depth));
                let before = text.clone();
                let begin = ui.data_mut(|d| d.remove_temp::<bool>(radius_begin_key())).unwrap_or(false);
                // typing or a paste in the field is an edit, even one leaving the text as shown
                let typing = crate::text_field::focused(ui.ctx(), "field:locationRadius")
                    && ui.input(|i| {
                        i.events.iter().any(|e| {
                            matches!(
                                e,
                                egui::Event::Text(_)
                                    | egui::Event::Paste(_)
                                    | egui::Event::Key { key: egui::Key::Backspace | egui::Key::Delete, pressed: true, .. }
                            )
                        })
                    });
                let r = crate::text_field::TextField::singleline("field:locationRadius", &mut text)
                    .begin_edit(begin)
                    .label(crate::i18n::tr("Radius"))
                    .width(64.0)
                    .select_on_focus(true)
                    .show(ui);
                // (the text compared: the framework field doesn't mark its response changed)
                m.radius_typed |= typing || text != before;
                if r.ending == Some(crate::text_field::Ending::Return) {
                    done = Some(true);
                } else if escaped(ui.ctx(), &r, "field:locationRadius") {
                    done = Some(false);
                }
                if let Some(u) = crate::widgets::menu_dropdown(ui, "map:radiusUnit", "Unit", "", &UNITS, unit) {
                    // unedited, the field shows the radius in the new unit; a number typed is kept as typed,
                    // read in the unit picked ("2", then mi: 2 miles)
                    if !m.radius_typed {
                        text = radius_text(l.radius, u);
                    }
                    m.radius_unit = u.to_string();
                }
                let apply = ui.small_button(crate::i18n::tr("Apply"));
                crate::widgets::register(ui, "map:location:radiusApply", apply.rect);
                if apply.clicked() {
                    done = Some(true);
                }
                if ui.small_button(crate::i18n::tr("Cancel")).clicked() {
                    done = Some(false);
                }
            });
            match done {
                // kept as the draft: a refused value stays in the editor to correct (a success closes it)
                Some(true) => {
                    m.editing_radius = Some((id, text.clone()));
                    *ask = Some(Ask::Location(l.id, "setRadius", json!(text)));
                }
                Some(false) => {
                    m.editing_radius = None;
                    give_back_focus(ui.ctx(), Moving::Location(l.id), true);
                }
                None => m.editing_radius = Some((id, text)),
            }
        }
    }

    /// A row's Move To submenu: the top level, then every folder by depth (a folder itself and
    /// those inside it left out; where the row is now, and folders too deep to hold it, greyed).
    /// Returns where to (none: the top level).
    fn move_menu(&self, ui: &mut egui::Ui, row: Moving, now: Option<u64>) -> Option<Option<u64>> {
        let mut to = None;
        let levels = match row {
            Moving::Folder(id) => self.levels(id, 0),
            Moving::Location(_) => 0,
        };
        let menu = ui.menu_button(crate::i18n::tr("Move To"), |ui| {
            // (a library may hold 1,000 folders: the list scrolls)
            egui::ScrollArea::vertical().max_height(MOVE_MENU_HEIGHT).id_salt("map-move-targets").show(ui, |ui| {
                let top = ui.add_enabled(now.is_some(), egui::Button::new(crate::i18n::tr("Top Level")));
                crate::widgets::register(ui, "map:move:top", top.rect);
                if top.clicked() {
                    to = Some(None);
                }
                let at = Targets { row, now, levels };
                self.move_targets(ui, &at, (None, 0), "", &mut to);
            });
        });
        crate::widgets::register(ui, "map:menu:moveTo", menu.response.rect);
        to
    }

    /// The folders inside `place` (`(parent, depth)`, whose names run `path`) as Move To entries.
    fn move_targets(&self, ui: &mut egui::Ui, at: &Targets, place: (Option<u64>, usize), path: &str, to: &mut Option<Option<u64>>) {
        let (parent, depth) = place;
        if depth >= MAX_DEPTH {
            return;
        }
        for f in self.children(parent).0 {
            if at.row == Moving::Folder(f.id) {
                continue;
            }
            // the folder is level depth + 1: the row and the folders it holds go under it, and the model refuses a nesting past MAX_DEPTH
            let fits = depth + 1 + at.levels <= MAX_DEPTH;
            let b = ui.add_enabled(at.now != Some(f.id) && fits, egui::Button::new(format!("{}{}", "    ".repeat(depth), f.name)));
            // (its place is in its name: the indent says it only to the eye)
            let spoken = if path.is_empty() { f.name.clone() } else { crate::i18n::tr_format!("{name}, in {path}", name = f.name, path = path) };
            b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, b.enabled(), spoken.clone()));
            crate::widgets::register(ui, format!("map:move:{}", f.id), b.rect);
            if b.clicked() {
                *to = Some(Some(f.id));
            }
            let inside = if path.is_empty() { f.name.clone() } else { format!("{path} / {}", f.name) };
            self.move_targets(ui, at, (Some(f.id), depth + 1), &inside, to);
        }
    }
}

/// The row an editor (rename, Edit Radius…) just closed on: it takes the keyboard back when it is drawn.
fn refocus_key() -> egui::Id {
    egui::Id::unique("map-location-refocus")
}

/// Set by a rename field that ended with Return or Esc: the row takes the keyboard back once the
/// rename is done ([`give_back_focus`]; a click or Tab away leaves the focus where it went).
fn ended_by_key() -> egui::Id {
    egui::Id::unique("map-location-ended-by-key")
}

/// `row` takes the keyboard back when it is next drawn: after an editor on it closed, when the editor was ended
/// by a key (`by_key`: the rename flag [`ended_by_key`] set, which this takes).
fn give_back_focus(ctx: &egui::Context, row: Moving, by_key: bool) {
    let flagged = ctx.data_mut(|d| d.remove_temp::<bool>(ended_by_key())).unwrap_or(false);
    if by_key || flagged {
        ctx.data_mut(|d| d.insert_temp(refocus_key(), row));
    }
}

/// Esc in the field `widget`: also when its text was left as it was, which the field reports as no ending
/// (the runtime holds the Esc for the focused stop, as for the search field).
fn escaped(ctx: &egui::Context, r: &crate::text_field::TextFieldResponse, widget: &str) -> bool {
    r.cancelled() || {
        let field = crate::text_field::id(widget);
        crate::shortcuts::take_focused_cancel(ctx, |rec| rec.stop.id == field || rec.stop.root == field)
    }
}

fn row_focus_key() -> egui::Id {
    egui::Id::unique("map-location-row-focused")
}

/// Whether a saved-location or folder row holds the keyboard focus: it keeps the arrows, Return,
/// Space, F2 and its menu keys (Menu, Shift+F10) from the app's shortcuts (F2: Rename Photos…).
pub(crate) fn row_has_focus(ctx: &egui::Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    focused.is_some() && focused == ctx.data(|d| d.get_temp::<egui::Id>(row_focus_key()))
}

/// Set when Edit Radius… opens: its field takes the keyboard the first time it shows.
fn radius_begin_key() -> egui::Id {
    egui::Id::unique("map-location-radius-begin")
}

/// What a Move To submenu moves: the row, where it is now, and how many levels it takes (0 for a
/// location, else the folder and the folders inside it).
struct Targets {
    row: Moving,
    now: Option<u64>,
    levels: usize,
}

/// A row's right-click menu, which the Menu key or Shift+F10 also opens while the row has the
/// focus: then under the row (a context menu opens at the pointer, and a key press has none), its
/// first entry has the keyboard (the arrows move in the menu, not in the tree), and the row has it
/// back when the menu closes.
fn row_menu(ui: &egui::Ui, resp: &egui::Response, add: impl FnOnce(&mut egui::Ui)) {
    // no menu while photos are being carried
    if resp.secondary_clicked() && crate::widgets::carrying(ui.ctx()) {
        return;
    }
    let popup_id = egui::Popup::default_response_id(resp);
    let (by_key, entered, was_open) = (popup_id.with("by-key"), popup_id.with("entered"), popup_id.with("was-open"));
    let pressed = resp.has_focus()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Menu) || i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
    if pressed {
        ui.data_mut(|d| {
            d.insert_temp(by_key, true);
            d.remove::<bool>(entered);
        });
    } else if resp.secondary_clicked() {
        ui.data_mut(|d| d.remove::<bool>(by_key));
    }
    // a right-click on a row whose menu is open moves it, instead of flashing it shut
    let keyed = ui.data(|d| d.get_temp::<bool>(by_key)).unwrap_or(false);
    let mut popup = egui::Popup::context_menu(resp).close_behavior(crate::widgets::context_menu_close(resp, egui::PopupCloseBehavior::CloseOnClick));
    if keyed {
        popup = popup.at_position(resp.rect.left_bottom());
    }
    if pressed {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    popup.show(|ui| {
        let first = ui.next_auto_id();
        add(ui);
        if keyed && !ui.data(|d| d.get_temp::<bool>(entered)).unwrap_or(false) {
            ui.data_mut(|d| d.insert_temp(entered, true));
            ui.memory_mut(|m| m.request_focus(first));
        }
    });
    let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    let was = ui.data(|d| d.get_temp::<bool>(was_open)).unwrap_or(false);
    // closed after a key opened it (an entry chosen, Esc): the row has the keyboard back, unless a click went elsewhere
    if was && !open && keyed && !ui.input(|i| i.pointer.any_pressed()) {
        resp.request_focus();
    }
    ui.data_mut(|d| d.insert_temp(was_open, open));
}

/// An inline rename field `widget` (a location's and a folder's have their own ids, as both can be on
/// screen), named `label` for screen readers: `Some(Some(name))` when committed, `Some(None)` when
/// cancelled or left.
fn rename_field(ui: &mut egui::Ui, widget: &str, label: &str, text: &mut String) -> Option<Option<String>> {
    // what the row's controls leave, so a deep row's field ends inside a narrow navigator
    let r = crate::text_field::TextField::singleline(widget, text).label(label).width(ui.available_width().min(120.0)).show(ui);
    if !r.editing {
        crate::text_field::focus(ui.ctx(), widget);
        // a row just made may be below the part of the list shown: bring it in view to type into
        if r.ending.is_none() {
            r.response.scroll_to_me(Some(egui::Align::Center));
        }
    }
    let escaped = escaped(ui.ctx(), &r, widget);
    // Return or Esc: the row gets the keyboard back (Tab or a click elsewhere took it on)
    if escaped || r.ending == Some(crate::text_field::Ending::Return) {
        ui.data_mut(|d| d.insert_temp(ended_by_key(), true));
    }
    if r.committed() {
        Some(Some(text.clone()))
    } else if escaped || !r.editing && !r.response.has_focus() && r.ending.is_some() {
        Some(None)
    } else {
        None
    }
}

/// The navigator panel's list: saved locations and their folders as a tree, each row with the
/// photos in view inside it, a checkbox selecting them and a right-click menu (Move To among
/// them); a folder opens and closes, and a row dragged onto a folder goes into it (onto the
/// header: to the top level). `+` makes a location and the folder button a folder, in the folder
/// picked.
pub fn list(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &mut MapUi, center: &mut LatLon, zoom: &mut f64) {
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let mut ask: Option<Ask> = None;
    let mut dropped_on_header: Option<Moving> = None;
    let header = ui.horizontal(|ui| {
        ui.add_space(gap.item);
        ui.label(egui::RichText::new(crate::i18n::tr("Saved Locations")).strong().color(t.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(gap.item);
            let b = ui
                .add(egui::Button::new("+").frame_when_inactive(false))
                .on_hover_text(crate::i18n::tr("New saved location: around the selected photos, or at the map's centre"));
            crate::widgets::register(ui, "map:location:new", b.rect);
            if b.clicked() {
                new_location(app, ui.ctx(), m, *center);
            }
            if crate::widgets::icon_button(ui, "map:folder:new", Icon::Folder, vec2(22.0, 22.0), false, true, "New location folder").clicked() {
                ask = Some(Ask::NewFolder(m.active_folder));
            }
        });
    });
    crate::widgets::register(ui, "map:locations:header", header.response.rect);
    // a row dropped on the header goes to the top level (one picked up in another library: nothing)
    let library = app.session.library_generation();
    if let Some(p) = header.response.dnd_release_payload::<(u64, Moving)>().filter(|p| p.0 == library) {
        // (tree is made below: the drop is checked there)
        dropped_on_header = Some(p.1);
    } else if header.response.dnd_hover_payload::<(u64, Moving)>().is_some_and(|p| p.0 == library) {
        ui.painter().rect_stroke(header.response.rect, 3.0, Stroke::new(1.5, t.pick), egui::StrokeKind::Inside);
    }
    ui.add_space(gap.stack);
    // entries of locations.json were left out: exports protect every located photo until the list is kept
    if app.session.map.locations.is_incomplete() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(gap.item);
            // a file blocked at open (unreadable, or its copy couldn't be kept) can't be kept as it is
            // (map.locations.confirm refuses): it is read again on reopening
            if app.session.locations_writable().is_err() {
                let note = crate::i18n::tr(
                    "Saved locations couldn't be read or kept safe, so exports leave out the location of every photo that has one. Make locations.json readable and its folder writable, then reopen the library.",
                );
                ui.label(egui::RichText::new(note).small().color(t.text));
                return;
            }
            let note = crate::i18n::tr("Some saved locations couldn't be read, so exports leave out the location of every photo that has one.");
            ui.label(egui::RichText::new(note).small().color(t.text));
            let b = ui.small_button(crate::i18n::tr("Keep This List"));
            crate::widgets::register(ui, "map:locations:confirm", b.rect);
            if b.clicked()
                && let Err(e) = app.run("map.locations.confirm", json!({}))
            {
                app.toast(ui.ctx(), e);
            }
        });
        ui.add_space(gap.row);
    }
    let selected: HashSet<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
    // which photos each location and folder holds: found again only when the points, what the
    // locations hold or the location filter's narrowing change (not when a folder is opened or closed)
    let revision = app.session.map.locations.membership_revision();
    // while the location filter narrows the photos in view, only the ones it leaves (the selection follows it)
    let narrowed = app.session.narrow.is_some().then(|| app.session.visible_shared());
    let key = (revision, narrowed.as_ref().map_or(0, |(g, _)| *g));
    let locations = app.session.map.locations.list().to_vec();
    let folders = app.session.map.locations.folders().to_vec();
    if app.map_points.inside.as_ref().is_none_or(|(k, _)| *k != key) {
        let shown: Option<HashSet<u64>> = narrowed.map(|(_, ids)| ids.iter().map(|p| p.0).collect());
        // one index of the points by latitude: each circle looks only at those in its band
        // shortcut: each location keeps the ids of its photos (its checkbox selects them), so many large
        // overlapping locations hold many ids; keep counts and find the ids on a click if that shows up
        let index = lightcraft_engine::locations::PositionIndex::new(
            app.map_points.points.iter().filter(|p| shown.as_ref().is_none_or(|s| s.contains(&p.id))).map(|p| (p.id, Some((p.pos.lat, p.pos.lon)))),
        );
        let inside: HashMap<u64, Vec<u64>> = locations.iter().map(|l| (l.id, index.inside(&l.circle()))).collect();
        app.map_points.folder_inside = folder_photos(&locations, &folders, &inside);
        app.map_points.inside = Some((key, inside));
    }
    let none = HashMap::new();
    let held = app.map_points.inside.as_ref().map_or(&none, |(_, h)| h);
    let folder_all = folders_all_selected(&app.map_points.folder_inside, &selected);
    let tree = Tree {
        by_parent: group(&locations, &folders),
        held,
        held_folders: &app.map_points.folder_inside,
        folder_all: &folder_all,
        selected: &selected,
        t: &t,
        carrying: app.ui.dragging_photos.is_some(),
        library,
        nav: RefCell::new(Vec::new()),
        key: Cell::new(None),
    };
    if let Some(p) = dropped_on_header
        && tree.moves(p, None)
    {
        ask = Some(Ask::Move(p, None));
    }
    // a question or a rename field for a row that is hidden (its folder closed) or gone is dropped
    let (shown_folders, shown_locations) = tree.visible();
    if m.confirm_delete_folder.is_some_and(|f| !shown_folders.contains(&f)) {
        m.confirm_delete_folder = None;
    }
    if m.renaming_folder.as_ref().is_some_and(|(f, _)| !shown_folders.contains(f)) {
        m.renaming_folder = None;
    }
    if m.confirm_delete.is_some_and(|l| !shown_locations.contains(&l)) {
        m.confirm_delete = None;
    }
    if m.renaming.as_ref().is_some_and(|(l, _)| !shown_locations.contains(l)) {
        m.renaming = None;
    }
    if let Some(said) = &m.said {
        // (what a move did, said to screen readers as it happens)
        let r = ui.horizontal_wrapped(|ui| {
            ui.add_space(gap.item);
            ui.label(egui::RichText::new(said).small().color(t.text_dim))
        });
        crate::widgets::announce_live(&r.inner);
    }
    egui::ScrollArea::vertical().id_salt("map-locations").show(ui, |ui| {
        if locations.is_empty() && folders.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(gap.section);
                ui.label(egui::RichText::new(crate::i18n::tr("No saved locations. Click + to save.")).small().italics().color(t.text_dim));
            });
        }
        tree.level(ui, m, None, 0, &mut ask);
        tree.keys(ui, &mut ask);
    });
    let ctx = ui.ctx().clone();
    if ask.is_some() {
        m.said = None;
    }
    match ask {
        Some(Ask::Location(id, what, v)) => act(app, &ctx, m, (center, zoom), id, what, v),
        Some(Ask::Folder(id, what, v)) => act_folder(app, &ctx, m, id, what, v),
        Some(Ask::NewFolder(parent)) => new_folder(app, &ctx, m, parent),
        Some(Ask::Move(row, to)) => {
            let (r, name) = match row {
                Moving::Location(id) => {
                    (app.run("map.location.update", json!({"id": id, "folder": to})), app.session.map.locations.get(id).map(|l| l.name.clone()))
                }
                Moving::Folder(id) => {
                    (app.run("map.folder.update", json!({"id": id, "parent": to})), app.session.map.locations.folder(id).map(|f| f.name.clone()))
                }
            };
            match r {
                // moved perhaps into a closed folder, where it can't be seen: say so
                Ok(v) => {
                    report(app, &ctx, Ok(v));
                    let name = name.unwrap_or_default();
                    m.said = Some(match to.and_then(|f| app.session.map.locations.folder(f)) {
                        Some(f) => crate::i18n::tr_format!("Moved “{name}” into “{folder}”", name = name, folder = f.name),
                        None => crate::i18n::tr_format!("Moved “{name}” to the top level", name = name),
                    });
                }
                Err(e) => app.toast(&ctx, e),
            }
        }
        None => {}
    }
}

/// `+`: a location around the selected photos that have a position, else at the map's centre, in
/// the folder picked.
fn new_location(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, center: LatLon) {
    let n = app.session.map.locations.len() + 1;
    let name = crate::i18n::tr_format!("Location {n}", n = n);
    let any_placed = app
        .session
        .selection
        .ids
        .iter()
        .any(|id| app.session.catalog.photo(*id).is_some_and(|p| lightcraft_engine::map::from_gps(p.meta.gps).is_some()));
    let mut p = if any_placed {
        json!({"name": name, "fromSelection": true})
    } else {
        json!({"name": name, "lat": center.lat, "lon": center.lon, "radius": 1000.0})
    };
    if let Some(f) = m.active_folder.filter(|f| app.session.map.locations.folder(*f).is_some()) {
        p["folder"] = json!(f);
    }
    match app.run("map.location.add", p) {
        Ok(v) => {
            // made, but maybe not written (`notSaved`): said once, after the reveal's own writes
            match reveal(app, v["folder"].as_u64()) {
                Ok(last) => report(app, ctx, Ok(last.unwrap_or_else(|| v.clone()))),
                Err(e) => app.toast(ctx, e),
            }
            m.active_location = v["id"].as_u64();
            // one name at a time: a folder's open field is left
            m.renaming_folder = None;
            m.renaming = m.active_location.map(|id| (id, name));
            m.renaming_folder = None;
        }
        Err(e) => app.toast(ctx, e),
    }
}

/// Open `folder` and every folder above it, so a row just made in it is listed (and named in place).
/// Returns the answer of the last write, if any: each write saves the whole file, so a later one that
/// succeeds clears an earlier `notSaved`, and a failing one keeps it.
pub(super) fn reveal(app: &mut LightcraftApp, folder: Option<u64>) -> Result<Option<Value>, String> {
    let mut last = None;
    let mut at = folder;
    for _ in 0..MAX_DEPTH {
        let Some(f) = at.and_then(|id| app.session.map.locations.folder(id).cloned()) else { break };
        if !f.open {
            last = Some(app.run("map.folder.update", json!({"id": f.id, "open": true}))?);
        }
        at = f.parent;
    }
    Ok(last)
}

/// A refusal, or a change made but not written to disk (`notSaved`: the engine keeps it and
/// writes it with the next change), as a toast.
fn report(app: &mut LightcraftApp, ctx: &egui::Context, r: Result<Value, String>) {
    match r {
        Err(e) => app.toast(ctx, e),
        Ok(v) => {
            if let Some(e) = v.get("notSaved").and_then(Value::as_str) {
                app.toast(ctx, crate::i18n::tr_format!("Changed, but the saved locations could not be written: {error}", error = e));
            }
        }
    }
}

/// The folder button and New Folder Inside: a folder in `parent` (which opens, with those above it),
/// named in place. The folder picked stays as it was, so the next row still goes where it went.
fn new_folder(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, parent: Option<u64>) {
    let n = app.session.map.locations.folders().len() + 1;
    let name = crate::i18n::tr_format!("Folder {n}", n = n);
    let parent = parent.filter(|f| app.session.map.locations.folder(*f).is_some());
    match app.run("map.folder.add", json!({"name": name, "parent": parent})) {
        Ok(v) => {
            match reveal(app, parent) {
                Ok(last) => report(app, ctx, Ok(last.unwrap_or_else(|| v.clone()))),
                Err(e) => app.toast(ctx, e),
            }
            m.renaming_folder = v["id"].as_u64().map(|id| (id, name));
            m.renaming = None;
        }
        Err(e) => app.toast(ctx, e),
    }
}

/// What a folder row, its menu or the confirmation asked for.
fn act_folder(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, id: u64, what: &str, v: Value) {
    let r = match what {
        // a second click lets the folder go: new locations and folders then land at the top level again
        "pick" => {
            // the picked one again: unpicked, so new rows go to the top level
            m.active_folder = (m.active_folder != Some(id)).then_some(id);
            Ok(Value::Null)
        }
        "open" => app.run("map.folder.update", json!({"id": id, "open": v})),
        "select" | "deselect" => select_inside(app, "map.folder.photos", id, what == "select"),
        "rename" if v.is_null() => {
            // the field of this folder left: stop; asked from the menu: start (another one's stops)
            m.renaming_folder = match m.renaming_folder.take() {
                Some((cur, _)) if cur == id => None,
                _ => app.session.map.locations.folder(id).map(|f| (id, f.name.clone())),
            };
            if m.renaming_folder.is_some() {
                m.renaming = None;
            }
            give_back_focus(ctx, Moving::Folder(id), false);
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming_folder = None;
            give_back_focus(ctx, Moving::Folder(id), false);
            app.run("map.folder.update", json!({"id": id, "name": v}))
        }
        "delete" => {
            // one question at a time
            m.confirm_delete_folder = Some(id);
            m.confirm_delete = None;
            Ok(Value::Null)
        }
        "remove" => {
            m.confirm_delete_folder = None;
            if m.renaming_folder.as_ref().is_some_and(|(f, _)| *f == id) {
                m.renaming_folder = None;
            }
            if m.active_folder == Some(id) {
                m.active_folder = None;
            }
            app.run("map.folder.remove", json!({"id": id}))
        }
        _ => Ok(Value::Null),
    };
    report(app, ctx, r);
}

/// Add the photos in view inside location or folder `id` (`command`: its `….photos`) to the
/// selection, or take them out of it (the active one kept when it stays).
fn select_inside(app: &mut LightcraftApp, command: &str, id: u64, add: bool) -> Result<Value, String> {
    let found = app.session.execute(command, &json!({"id": id, "inView": true})).map_err(|e| e.to_string())?;
    let mut inside: Vec<u64> = found["ids"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    // while the location filter narrows the photos in view, only the ones it leaves: the selection follows it
    if app.session.narrow.is_some() {
        let (_, shown) = app.session.visible_shared();
        let shown: HashSet<u64> = shown.iter().map(|p| p.0).collect();
        inside.retain(|id| shown.contains(id));
    }
    if add {
        return app.run("library.select", json!({"ids": inside, "mode": "add"}));
    }
    // a set, so unticking a large location over a large selection stays linear
    let inside: HashSet<u64> = inside.into_iter().collect();
    let rest: Vec<u64> = app.session.selection.ids.iter().map(|p| p.0).filter(|p| !inside.contains(p)).collect();
    let active = app.session.selection.active.map(|a| a.0).filter(|a| rest.contains(a));
    let mut q = json!({"ids": rest});
    if let Some(a) = active {
        q["active"] = json!(a);
    }
    app.run("library.select", q)
}

/// What a list row, its menu or the confirmation asked for.
/// (`view`: the map's centre and zoom, which Go To moves)
fn act(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, view: (&mut LatLon, &mut f64), id: u64, what: &str, v: Value) {
    let (center, zoom) = view;
    let r = match what {
        "goto" => {
            if let Some(l) = app.session.map.locations.get(id)
                && let Some(c) = LatLon::new(l.lat, l.lon)
            {
                *center = c;
                *zoom = zoom_for(l.radius);
                m.fitted = true;
            }
            m.active_location = Some(id);
            // a location at the top level was picked: new ones go there too, not into the folder picked before
            if app.session.map.locations.get(id).is_some_and(|l| l.folder.is_none()) {
                m.active_folder = None;
            }
            Ok(Value::Null)
        }
        "select" | "deselect" => select_inside(app, "map.location.photos", id, what == "select"),
        "rename" if v.is_null() => {
            // the field of this location left: stop; asked from the menu: start (another one's stops)
            m.renaming = match m.renaming.take() {
                Some((cur, _)) if cur == id => None,
                _ => app.session.map.locations.get(id).map(|l| (id, l.name.clone())),
            };
            if m.renaming.is_some() {
                m.renaming_folder = None;
            }
            give_back_focus(ctx, Moving::Location(id), false);
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming = None;
            give_back_focus(ctx, Moving::Location(id), false);
            app.run("map.location.update", json!({"id": id, "name": v}))
        }
        "radius" => {
            m.editing_radius = app.session.map.locations.get(id).map(|l| (id, radius_text(l.radius, unit_of(&m.radius_unit))));
            m.radius_typed = false;
            // the field takes the keyboard when it first shows (it doesn't exist yet)
            ctx.data_mut(|d| d.insert_temp(radius_begin_key(), true));
            Ok(Value::Null)
        }
        // the number typed, in the unit picked (a decimal comma is read as a point); the engine
        // refuses what is out of range, and the editor stays open to correct it
        "setRadius" => {
            let raw = v.as_str().unwrap_or_default().trim();
            let unit = unit_of(&m.radius_unit);
            let typed = raw.replace(',', ".");
            if !m.radius_typed && app.session.map.locations.get(id).is_some() {
                // nothing typed: the radius is kept as it is, whatever the text says (its shown decimals may
                // have rounded it, and it may have changed since the editor opened); a number typed is read
                // in the unit picked, even one that matches the rounded display
                m.editing_radius = None;
                give_back_focus(ctx, Moving::Location(id), true);
                Ok(Value::Null)
            } else if comma_is_ambiguous(raw) {
                // "1,500" could be 1.5 or 1500: refused, not guessed (a private location's circle would
                // shrink a thousandfold)
                Err(crate::i18n::tr("Write the radius with a decimal point and no thousands separator").to_string())
            } else {
                match typed.parse::<f64>().ok().filter(|r| r.is_finite()) {
                    None => Err(crate::i18n::tr("The radius is a number").to_string()),
                    Some(r) => {
                        let metres = r * metres_per(unit);
                        // a value too large for the metres overflows to infinity: refused here, not sent as null
                        if metres.is_finite() {
                            app.run("map.location.update", json!({"id": id, "radius": metres})).inspect(|_| {
                                m.editing_radius = None;
                                give_back_focus(ctx, Moving::Location(id), true);
                            })
                        } else {
                            Err(crate::i18n::tr("The radius is out of range").to_string())
                        }
                    }
                }
            }
        }
        "private" => app.run("map.location.update", json!({"id": id, "private": v})),
        "delete" => {
            // one question at a time
            m.confirm_delete = Some(id);
            m.confirm_delete_folder = None;
            Ok(Value::Null)
        }
        "remove" => {
            m.confirm_delete = None;
            if m.renaming.as_ref().is_some_and(|(l, _)| *l == id) {
                m.renaming = None;
            }
            if m.active_location == Some(id) {
                m.active_location = None;
            }
            app.run("map.location.remove", json!({"id": id}))
        }
        // photos carried from the filmstrip and let go on the row: they get its centre (one undo step)
        "dropPhotos" => match (app.ui.dragging_photos.take(), app.session.map.locations.get(id)) {
            (Some(ids), Some(l)) => {
                let (lat, lon) = (l.lat, l.lon);
                app.run("photo.setGps", json!({"ids": ids, "lat": lat, "lon": lon}))
            }
            _ => Ok(Value::Null),
        },
        _ => Ok(Value::Null),
    };
    report(app, ctx, r);
}

/// `map.state` → `locations`: each location drawn last frame `{id, x, y, radiusPx, active}`.
pub fn state(app: &LightcraftApp) -> Value {
    json!(
        app.map_drawn
            .locations
            .iter()
            .map(|l| json!({"id": l.id, "x": l.at.x, "y": l.at.y, "radiusPx": l.radius_px, "active": l.active}))
            .collect::<Vec<_>>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's checkbox is ticked only when every photo in it, at any depth, is selected.
    #[test]
    fn a_folder_is_all_selected_only_when_every_photo_in_it_is() {
        let folders = [
            LocationFolder { id: 1, name: "Trips".into(), parent: None, open: true },
            LocationFolder { id: 2, name: "Inner".into(), parent: Some(1), open: true },
        ];
        let loc = |id: u64, folder: u64| SavedLocation {
            id,
            name: format!("L{id}"),
            lat: 1.0,
            lon: 1.0,
            radius: 100.0,
            private: false,
            folder: Some(folder),
        };
        let locations = [loc(10, 1), loc(11, 2)];
        // (photo 7 is in both locations: the outer folder holds it once)
        let held = HashMap::from([(10, vec![7]), (11, vec![7, 8, 9])]);
        let photos = folder_photos(&locations, &folders, &held);
        assert_eq!(photos.get(&1).map(Vec::len), Some(3), "{photos:?}");
        let all = folders_all_selected(&photos, &HashSet::from([7, 8, 9]));
        assert!(all.contains(&1) && all.contains(&2));
        let some = folders_all_selected(&photos, &HashSet::from([7, 8]));
        assert!(!some.contains(&1) && !some.contains(&2));
    }

    /// A saved location, two folders' worth of rows and a context to run `act` on.
    fn app_with_rows() -> (LightcraftApp, egui::Context, u64, u64, u64) {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let mut add = |name: &str| {
            app.run("map.location.add", json!({"name": name, "lat": 10.0, "lon": 10.0, "radius": 1500})).unwrap()["id"].as_u64().unwrap()
        };
        let (a, b) = (add("Aaa"), add("Bbb"));
        let folder = app.run("map.folder.add", json!({"name": "Europe"})).unwrap()["id"].as_u64().unwrap();
        (app, egui::Context::default(), a, b, folder)
    }

    fn act_on(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, id: u64, what: &str, v: Value) {
        let (mut center, mut zoom) = (LatLon { lat: 0.0, lon: 0.0 }, 5.0);
        act(app, ctx, m, (&mut center, &mut zoom), id, what, v);
    }

    /// Given a location being renamed, When Rename… is asked for another row, Then that row's field opens
    /// (the first one's text is dropped); asked again for the same row it closes; and a folder's rename and a
    /// location's are never open together.
    #[test]
    fn a_rename_asked_for_another_row_opens_it_and_only_one_field_is_open() {
        let (mut app, ctx, a, b, folder) = app_with_rows();
        let mut m = MapUi::default();
        act_on(&mut app, &ctx, &mut m, a, "rename", Value::Null);
        m.renaming.as_mut().unwrap().1 = "typed".into();
        act_on(&mut app, &ctx, &mut m, b, "rename", Value::Null);
        assert_eq!(m.renaming.as_ref().map(|r| r.0), Some(b), "the other row's field opened");
        act_on(&mut app, &ctx, &mut m, b, "rename", Value::Null);
        assert!(m.renaming.is_none(), "asked again for the same row: closed");
        act_on(&mut app, &ctx, &mut m, a, "rename", Value::Null);
        act_folder(&mut app, &ctx, &mut m, folder, "rename", Value::Null);
        assert!(m.renaming.is_none() && m.renaming_folder.is_some(), "a folder's rename took the location's place");
        act_on(&mut app, &ctx, &mut m, a, "rename", Value::Null);
        assert!(m.renaming.is_some() && m.renaming_folder.is_none(), "and the other way round");
    }

    /// Given Edit Radius… open and nothing typed, When the radius changed meanwhile and Apply is pressed, Then the
    /// new radius stays; a number typed that could be read two ways ("1,500") is refused.
    #[test]
    fn edit_radius_unedited_keeps_a_radius_changed_meanwhile_and_refuses_an_ambiguous_comma() {
        let (mut app, ctx, a, _, _) = app_with_rows();
        let mut m = MapUi::default();
        let radius = |app: &LightcraftApp| app.session.map.locations.get(a).unwrap().radius;
        act_on(&mut app, &ctx, &mut m, a, "radius", Value::Null);
        app.run("map.location.update", json!({"id": a, "radius": 3000})).unwrap();
        act_on(&mut app, &ctx, &mut m, a, "setRadius", json!("1.5"));
        assert_eq!(radius(&app), 3000.0, "the draft wasn't typed: the radius as it is now");
        assert!(m.editing_radius.is_none(), "closed");
        act_on(&mut app, &ctx, &mut m, a, "radius", Value::Null);
        m.radius_typed = true;
        act_on(&mut app, &ctx, &mut m, a, "setRadius", json!("1,500"));
        assert_eq!(radius(&app), 3000.0, "1,500 km isn't guessed");
        assert!(m.editing_radius.is_some(), "the editor stays open to correct it");
        act_on(&mut app, &ctx, &mut m, a, "setRadius", json!("1,5"));
        assert_eq!(radius(&app), 1500.0, "a decimal comma is read as a point");
    }

    /// Given a folder picked, When it is clicked again, Then it is let go; picking a top-level location lets go too.
    #[test]
    fn a_picked_folder_can_be_unpicked() {
        let (mut app, ctx, a, _, folder) = app_with_rows();
        let mut m = MapUi::default();
        act_folder(&mut app, &ctx, &mut m, folder, "pick", Value::Null);
        assert_eq!(m.active_folder, Some(folder));
        act_folder(&mut app, &ctx, &mut m, folder, "pick", Value::Null);
        assert_eq!(m.active_folder, None, "a second click");
        act_folder(&mut app, &ctx, &mut m, folder, "pick", Value::Null);
        act_on(&mut app, &ctx, &mut m, a, "goto", Value::Null);
        assert_eq!(m.active_folder, None, "a location at the top level was picked");
    }

    /// A screen reader tells the rows' checkboxes apart by the folder or location they select.
    #[test]
    fn row_checkboxes_are_named_after_their_row() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let folders = [LocationFolder { id: 1, name: "Trips".into(), parent: None, open: true }];
        let locations = [SavedLocation { id: 2, name: "Home".into(), lat: 1.0, lon: 1.0, radius: 100.0, private: false, folder: Some(1) }];
        let (held, held_folders) = (HashMap::from([(2, vec![7])]), HashMap::from([(1, vec![7])]));
        let selected = HashSet::new();
        let t = Tokens::get(&ctx);
        let tree = Tree {
            by_parent: group(&locations, &folders),
            held: &held,
            held_folders: &held_folders,
            folder_all: &HashSet::new(),
            selected: &selected,
            t: &t,
            carrying: false,
            library: 0,
            nav: RefCell::new(Vec::new()),
            key: Cell::new(None),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| tree.level(ui, &mut MapUi::default(), None, 0, &mut None));
        out.textures_delta.clear();
        let names: Vec<String> = out
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|u| &u.nodes)
            .filter(|(_, n)| n.role() == egui::accesskit::Role::CheckBox)
            .filter_map(|(_, n)| n.label().map(str::to_owned))
            .collect();
        for row in ["Trips", "Home"] {
            assert!(names.iter().any(|n| n.contains(row)), "{row} in {names:?}");
        }
    }
}
