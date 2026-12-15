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

use std::collections::{HashMap, HashSet};

use egui::{Align2, FontId, Painter, Pos2, Rect, Stroke, pos2, vec2};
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
        painter.text(pos2(c.x, c.y - r.max(3.0) - 4.0), Align2::CENTER_BOTTOM, &l.name, FontId::proportional(11.5), t.map_location_label);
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

/// A row dragged in the list (egui's drag-and-drop payload): it moves into the folder it is
/// dropped on, or to the top level when dropped on the list's header.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moving {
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

/// What the list draws from: the saved locations and folders, and the photos in view inside each.
struct Tree<'a> {
    by_parent: Children<'a>,
    /// photos in view inside each location, and inside each folder (every location in it), by id
    held: &'a HashMap<u64, Vec<u64>>,
    held_folders: &'a HashMap<u64, Vec<u64>>,
    selected: &'a HashSet<u64>,
    t: &'a Tokens,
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
        for f in folders {
            self.folder_row(ui, m, f, depth, ask);
            if f.open {
                self.level(ui, m, Some(f.id), depth + 1, ask);
            }
        }
        for l in locations {
            self.location_row(ui, m, l, depth, ask);
        }
    }

    /// The checkbox selecting `inside` (ticked when all of it is selected), named after the row's
    /// `name` for screen readers: `Some(ticked)` when clicked.
    fn checkbox(&self, ui: &mut egui::Ui, widget: String, name: &str, inside: &[u64]) -> Option<bool> {
        let mut all = !inside.is_empty() && inside.iter().all(|id| self.selected.contains(id));
        let cb = ui.add_enabled(!inside.is_empty(), egui::Checkbox::without_text(&mut all));
        cb.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::CheckBox, cb.enabled(), all, crate::i18n::tr_format!("Select the photos in “{name}”", name = name))
        });
        crate::widgets::register(ui, widget, cb.rect);
        cb.changed().then_some(all)
    }

    fn count(&self, ui: &mut egui::Ui, n: usize) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(n.to_string()).small().color(self.t.text_dim));
        });
    }

    fn folder_row(&self, ui: &mut egui::Ui, m: &mut MapUi, f: &LocationFolder, depth: usize, ask: &mut Option<Ask>) {
        let inside: &[u64] = self.held_folders.get(&f.id).map_or(&[], Vec::as_slice);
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
            if let Some(all) = self.checkbox(ui, format!("map:folder:check:{}", f.id), &f.name, inside) {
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
            resp.dnd_set_drag_payload(Moving::Folder(f.id));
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
            self.count(ui, inside.len());
        });
        // a row dropped on a folder goes into it (not onto itself or the folder it is in: nothing to do;
        // a folder onto one it holds: the model refuses)
        if let Some(p) = row.response.dnd_release_payload::<Moving>() {
            if self.moves(*p, Some(f.id)) {
                *ask = Some(Ask::Move(*p, Some(f.id)));
            }
        } else if row.response.dnd_hover_payload::<Moving>().is_some() {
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
            if let Some(all) = self.checkbox(ui, format!("map:location:check:{}", l.id), &l.name, inside) {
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
            resp.dnd_set_drag_payload(Moving::Location(l.id));
            if resp.clicked() {
                *ask = Some(Ask::Location(l.id, "goto", Value::Null));
            }
            row_menu(ui, &resp, |ui| {
                for (key, label) in
                    [("goto", "Go To"), ("select", "Select Photos"), ("rename", "Rename…"), ("private", "Private"), ("delete", "Delete…")]
                {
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
            ui.horizontal(|ui| {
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

/// What a Move To submenu moves: the row, where it is now, and how many levels it takes (0 for a
/// location, else the folder and the folders inside it).
struct Targets {
    row: Moving,
    now: Option<u64>,
    levels: usize,
}

/// A row's right-click menu, which the Menu key or Shift+F10 also opens while the row has the
/// focus: then under the row (a context menu opens at the pointer, and a key press has none).
fn row_menu(ui: &egui::Ui, resp: &egui::Response, add: impl FnOnce(&mut egui::Ui)) {
    // no menu while photos are being carried
    if resp.secondary_clicked() && crate::widgets::carrying(ui.ctx()) {
        return;
    }
    let by_key = egui::Popup::default_response_id(resp).with("by-key");
    let pressed = resp.has_focus()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Menu) || i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
    if pressed {
        ui.data_mut(|d| d.insert_temp(by_key, true));
    } else if resp.secondary_clicked() {
        ui.data_mut(|d| d.remove::<bool>(by_key));
    }
    // a right-click on a row whose menu is open moves it, instead of flashing it shut
    let mut popup = egui::Popup::context_menu(resp).close_behavior(crate::widgets::context_menu_close(resp, egui::PopupCloseBehavior::CloseOnClick));
    if ui.data(|d| d.get_temp::<bool>(by_key)).unwrap_or(false) {
        popup = popup.at_position(resp.rect.left_bottom());
    }
    if pressed {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    popup.show(add);
}

/// An inline rename field `id`, named `label` for screen readers: `Some(Some(name))` when committed,
/// `Some(None)` when cancelled or left.
fn rename_field(ui: &mut egui::Ui, id: &str, label: &str, text: &mut String) -> Option<Option<String>> {
    let r = crate::text_field::TextField::singleline(id, text).label(label).width(120.0).show(ui);
    if !r.editing {
        crate::text_field::focus(ui.ctx(), id);
        // a row just made may be below the part of the list shown: bring it in view to type into
        if r.ending.is_none() {
            r.response.scroll_to_me(Some(egui::Align::Center));
        }
    }
    if r.committed() {
        Some(Some(text.clone()))
    } else if r.cancelled() || !r.editing && !r.response.has_focus() && r.ending.is_some() {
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
    let mut ask: Option<Ask> = None;
    let mut dropped_on_header: Option<Moving> = None;
    let header = ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(crate::i18n::tr("Saved Locations")).strong().color(t.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(8.0);
            let b = ui.button("+").on_hover_text(crate::i18n::tr("New saved location: around the selected photos, or at the map's centre"));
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
    // a row dropped on the header goes to the top level
    if let Some(p) = header.response.dnd_release_payload::<Moving>() {
        // (tree is made below: the drop is checked there)
        dropped_on_header = Some(*p);
    } else if header.response.dnd_hover_payload::<Moving>().is_some() {
        ui.painter().rect_stroke(header.response.rect, 3.0, Stroke::new(1.5, t.pick), egui::StrokeKind::Inside);
    }
    ui.add_space(6.0);
    // entries of locations.json were left out: exports protect every located photo until the list is kept
    if app.session.map.locations.is_incomplete() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(8.0);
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
        ui.add_space(4.0);
    }
    let selected: HashSet<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
    // which photos each location and folder holds: found again only when the points or what the
    // locations hold change (not when a folder is opened or closed)
    let revision = app.session.map.locations.membership_revision();
    if app.map_points.inside.as_ref().is_none_or(|(r, _)| *r != revision) {
        let saved = &app.session.map.locations;
        // one index of the points by latitude: each circle looks only at those in its band
        // shortcut: each location keeps the ids of its photos (its checkbox selects them), so many large
        // overlapping locations hold many ids; keep counts and find the ids on a click if that shows up
        let index = lightcraft_engine::locations::PositionIndex::new(app.map_points.points.iter().map(|p| (p.id, Some((p.pos.lat, p.pos.lon)))));
        let inside: HashMap<u64, Vec<u64>> = saved.list().iter().map(|l| (l.id, index.inside(&l.circle()))).collect();
        let folders: HashMap<u64, Vec<u64>> = saved
            .folders()
            .iter()
            .map(|f| {
                let union: HashSet<u64> = saved.locations_in(f.id).iter().filter_map(|l| inside.get(&l.id)).flatten().copied().collect();
                (f.id, union.into_iter().collect())
            })
            .collect();
        app.map_points.inside = Some((revision, inside));
        app.map_points.folder_inside = folders;
    }
    let locations = app.session.map.locations.list().to_vec();
    let folders = app.session.map.locations.folders().to_vec();
    let none = HashMap::new();
    let tree = Tree {
        by_parent: group(&locations, &folders),
        held: app.map_points.inside.as_ref().map_or(&none, |(_, h)| h),
        held_folders: &app.map_points.folder_inside,
        selected: &selected,
        t: &t,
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
            ui.add_space(8.0);
            ui.label(egui::RichText::new(said).small().color(t.text_dim))
        });
        crate::widgets::announce_live(&r.inner);
    }
    egui::ScrollArea::vertical().id_salt("map-locations").show(ui, |ui| {
        if locations.is_empty() && folders.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(egui::RichText::new(crate::i18n::tr("No saved locations. Click + to save.")).small().italics().color(t.text_dim));
            });
        }
        tree.level(ui, m, None, 0, &mut ask);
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
                Ok(_) => {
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
            if let Err(e) = reveal(app, v["folder"].as_u64()) {
                app.toast(ctx, e);
            }
            m.active_location = v["id"].as_u64();
            m.renaming = m.active_location.map(|id| (id, name));
            m.renaming_folder = None;
        }
        Err(e) => app.toast(ctx, e),
    }
}

/// Open `folder` and every folder above it, so a row just made in it is listed (and named in place).
pub(super) fn reveal(app: &mut LightcraftApp, folder: Option<u64>) -> Result<(), String> {
    let mut at = folder;
    for _ in 0..MAX_DEPTH {
        let Some(f) = at.and_then(|id| app.session.map.locations.folder(id).cloned()) else { return Ok(()) };
        if !f.open {
            app.run("map.folder.update", json!({"id": f.id, "open": true}))?;
        }
        at = f.parent;
    }
    Ok(())
}

/// The folder button and New Folder Inside: a folder in `parent` (which opens, with those above it),
/// named in place. The folder picked stays as it was, so the next row still goes where it went.
fn new_folder(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, parent: Option<u64>) {
    let n = app.session.map.locations.folders().len() + 1;
    let name = crate::i18n::tr_format!("Folder {n}", n = n);
    let parent = parent.filter(|f| app.session.map.locations.folder(*f).is_some());
    match app.run("map.folder.add", json!({"name": name, "parent": parent})) {
        Ok(v) => {
            if let Err(e) = reveal(app, parent) {
                app.toast(ctx, e);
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
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming_folder = None;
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
    if let Err(e) = r {
        app.toast(ctx, e);
    }
}

/// Add the photos in view inside location or folder `id` (`command`: its `….photos`) to the
/// selection, or take them out of it (the active one kept when it stays).
fn select_inside(app: &mut LightcraftApp, command: &str, id: u64, add: bool) -> Result<Value, String> {
    let found = app.session.execute(command, &json!({"id": id, "inView": true})).map_err(|e| e.to_string())?;
    let inside: Vec<u64> = found["ids"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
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
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming = None;
            app.run("map.location.update", json!({"id": id, "name": v}))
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
        _ => Ok(Value::Null),
    };
    if let Err(e) = r {
        app.toast(ctx, e);
    }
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
        let tree = Tree { by_parent: group(&locations, &folders), held: &held, held_folders: &held_folders, selected: &selected, t: &t };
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
