//! Saved locations on the Map view (LRC-MAP-LOCATIONS): every location in view is a circle with its
//! name; the active one (picked in the list) has a centre and a radius handle that move it (unless
//! Lock Markers is on), saved when let go (`map.location.update`). The list in the navigator panel
//! shows each location with the photos in view inside it, a checkbox selecting them, a private
//! mark, and a right-click menu (Go To, Select Photos, Rename…, Private, Delete… with a
//! confirmation). `+` makes one at the map's centre, or around the selected photos with a position.
//! Distances are along the Earth's surface (`lightcraft_catalog::rules::GpsCircle`), so circles
//! across the antimeridian and around a pole work. Ported in spirit from PR #906 (Jason Baldwin).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, pos2, vec2};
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

/// Width a row keeps past its levels' indent for its lead, controls, name and count.
const ROW_ROOM: f32 = 140.0;

/// The indent of a row `depth` levels deep after `lead`: deep rows in a narrow panel indent less, so
/// their controls and name stay in sight (the list scrolls only up and down).
fn indent(ui: &egui::Ui, lead: f32, depth: usize) -> f32 {
    lead + (INDENT * depth as f32).min((ui.available_width() - ROW_ROOM).max(0.0))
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

/// What the list draws from: the saved locations and folders, and the photos in view inside each.
struct Tree<'a> {
    kids: Kids<'a>,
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
    row: Moving,
    parent: Option<u64>,
    open: bool,
}

/// The folders and locations directly in each folder (`None`: the top level), found in one pass:
/// folders by name, then locations in the order they were made.
fn children_by_parent<'a>(folders: &'a [LocationFolder], locations: &'a [SavedLocation]) -> Kids<'a> {
    let mut kids = Kids::new();
    for f in folders {
        kids.entry(f.parent).or_default().0.push(f);
    }
    for l in locations {
        kids.entry(l.folder).or_default().1.push(l);
    }
    for (folders, _) in kids.values_mut() {
        folders.sort_by_cached_key(|f| f.name.to_lowercase());
    }
    kids
}

/// A row's own scope: its widget ids come from `key` (`push_id` would still mix in the draw order).
fn row_scope(ui: &egui::Ui, key: (&str, u64)) -> egui::UiBuilder {
    egui::UiBuilder::new().scope_id(ui.scope_id().with(("map-row", key)))
}

type Kids<'a> = HashMap<Option<u64>, (Vec<&'a LocationFolder>, Vec<&'a SavedLocation>)>;

impl Tree<'_> {
    /// The folders and locations directly in `parent` (see [`children_by_parent`]).
    fn children(&self, parent: Option<u64>) -> (&[&LocationFolder], &[&SavedLocation]) {
        self.kids.get(&parent).map_or((&[], &[]), |(f, l)| (f.as_slice(), l.as_slice()))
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
        self.nav.borrow_mut().push(NavRow { focus: resp.id, row, parent, open });
        if !resp.has_focus() {
            return;
        }
        if resp.gained_focus() {
            resp.scroll_to_me(None);
        }
        ui.painter().rect_stroke(resp.rect, 3.0, Stroke::new(1.5, self.t.accent), egui::StrokeKind::Inside);
        // the app's shortcuts leave this row its keys ([`row_has_focus`])
        ui.data_mut(|d| d.insert_temp(row_focus_key(), resp.id));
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
        let Some((row, key)) = self.key.take() else { return };
        let Some((i, this)) = rows.iter().enumerate().find(|(_, r)| r.row == row) else { return };
        let focus = |j: Option<usize>| {
            if let Some(r) = j.and_then(|j| rows.get(j)) {
                ui.memory_mut(|m| m.request_focus(r.focus));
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

    /// A row's name, cut short with … to leave room for its count of `n` photos, so a long name never
    /// runs past the panel; a name cut short shows in full on hover and to screen readers.
    fn name(&self, ui: &mut egui::Ui, selected: bool, name: &str, n: usize) -> egui::Response {
        let count =
            crate::widgets::one_line(ui.painter(), &n.to_string(), egui::TextStyle::Small.resolve(ui.style()), Color32::PLACEHOLDER, f32::INFINITY);
        let room = ui.available_width() - count.size().x - 8.0 - 2.0 * ui.spacing().item_spacing.x - 2.0 * ui.spacing().button_padding.x;
        let galley = crate::widgets::one_line(ui.painter(), name, egui::TextStyle::Button.resolve(ui.style()), Color32::PLACEHOLDER, room);
        let elided = galley.elided;
        let resp = ui.add(egui::Button::selectable(selected, galley)).interact(egui::Sense::click_and_drag());
        if !elided {
            return resp;
        }
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name));
        resp.on_hover_text(name)
    }

    fn count(&self, ui: &mut egui::Ui, n: usize) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(n.to_string()).small().color(self.t.text_dim));
        });
    }

    fn folder_row(&self, ui: &mut egui::Ui, m: &mut MapUi, f: &LocationFolder, depth: usize, ask: &mut Option<Ask>) {
        let count = self.held_folders.get(&f.id).map_or(0, Vec::len);
        let all = self.folder_all.contains(&f.id);
        let row = ui.horizontal(|ui| {
            ui.add_space(indent(ui, 6.0, depth));
            let toggle = crate::widgets::icon_button(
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
            let (icon, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
            paint(ui.painter(), icon, Icon::Folder, self.t.icon);
            if let Some((id, text)) = m.renaming_folder.as_mut()
                && *id == f.id
            {
                if let Some(done) = rename_field(ui, &format!("field:folderName:{}", f.id), text) {
                    *ask = Some(Ask::Folder(f.id, "rename", done.map_or(Value::Null, |n| json!(n))));
                }
                return;
            }
            let resp = self.name(ui, m.active_folder == Some(f.id), &f.name, count);
            crate::widgets::register_response(format!("map:folder:{}", f.id), resp.rect, &resp);
            resp.dnd_set_drag_payload((self.library, Moving::Folder(f.id)));
            self.nav_row(ui, &resp, Moving::Folder(f.id), f.parent, f.open);
            if resp.clicked() {
                *ask = Some(Ask::Folder(f.id, "pick", Value::Null));
            }
            row_menu(ui, &resp, |ui| {
                for (key, label) in [("newFolder", "New Folder Inside"), ("rename", "Rename…"), ("delete", "Delete…")] {
                    let b = ui.button(crate::i18n::tr(label));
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
        // a row dropped on a folder goes into it (a folder into itself: the model refuses)
        if let Some(p) = row.response.dnd_release_payload::<(u64, Moving)>().filter(|p| p.0 == self.library) {
            *ask = Some(Ask::Move(p.1, Some(f.id)));
        } else if row.response.dnd_hover_payload::<(u64, Moving)>().is_some_and(|p| p.0 == self.library) {
            ui.painter().rect_stroke(row.response.rect, 3.0, Stroke::new(1.5, self.t.pick), egui::StrokeKind::Inside);
        }
        // Delete… asks first
        if m.confirm_delete_folder == Some(f.id) {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(indent(ui, 24.0, depth));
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
            ui.add_space(indent(ui, 6.0 + 16.0 + ui.spacing().item_spacing.x, depth));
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
                if let Some(done) = rename_field(ui, &format!("field:locationName:{}", l.id), text) {
                    *ask = Some(Ask::Location(l.id, "rename", done.map_or(Value::Null, |n| json!(n))));
                }
                return;
            }
            let label = if l.private { format!("🔒 {}", l.name) } else { l.name.clone() };
            let resp = self.name(ui, m.active_location == Some(l.id), &label, inside.len());
            crate::widgets::register_response(format!("map:location:{}", l.id), resp.rect, &resp);
            resp.dnd_set_drag_payload((self.library, Moving::Location(l.id)));
            self.nav_row(ui, &resp, Moving::Location(l.id), l.folder, false);
            if resp.clicked() {
                *ask = Some(Ask::Location(l.id, "goto", Value::Null));
            }
            // only where the row can be seen: one scrolled out of the list keeps its rect, under the
            // mini-map or the Albums section
            if self.carrying && ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| resp.rect.contains(p) && ui.clip_rect().contains(p)) {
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
                ui.add_space(indent(ui, 24.0, depth));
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
            // wrapped: at the panel's least width the field, unit, Apply and Cancel don't fit on one line
            ui.horizontal_wrapped(|ui| {
                ui.add_space(indent(ui, 24.0, depth));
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
                } else if r.cancelled() {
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
                Some(false) => m.editing_radius = None,
                None => m.editing_radius = Some((id, text)),
            }
        }
    }

    /// How many levels the folders inside `id` add below it (0 when it holds none), as the engine
    /// counts them; never past [`MAX_DEPTH`].
    fn height(&self, id: u64) -> usize {
        let mut level = vec![id];
        for h in 0..MAX_DEPTH {
            level = level.iter().flat_map(|p| self.children(Some(*p)).0.iter().map(|f| f.id)).collect();
            if level.is_empty() {
                return h;
            }
        }
        MAX_DEPTH
    }

    /// A row's Move To submenu: the top level, then every folder by depth (a folder itself and
    /// those inside it left out; where the row is now, and a folder a moved folder would nest past
    /// [`MAX_DEPTH`] in, greyed). Returns where to (none: the top level).
    fn move_menu(&self, ui: &mut egui::Ui, row: Moving, now: Option<u64>) -> Option<Option<u64>> {
        let mut to = None;
        let menu = ui.menu_button(crate::i18n::tr("Move To"), |ui| {
            let top = ui.add_enabled(now.is_some(), egui::Button::new(crate::i18n::tr("Top Level")));
            crate::widgets::register(ui, "map:move:top", top.rect);
            if top.clicked() {
                to = Some(None);
            }
            self.move_targets(ui, row, now, None, 0, &mut to);
        });
        crate::widgets::register(ui, "map:menu:moveTo", menu.response.rect);
        to
    }

    fn move_targets(&self, ui: &mut egui::Ui, row: Moving, now: Option<u64>, parent: Option<u64>, depth: usize, to: &mut Option<Option<u64>>) {
        if depth >= MAX_DEPTH {
            return;
        }
        // the levels the row adds inside a folder: a location none, a folder itself and those it holds
        let added = match row {
            Moving::Folder(id) => 1 + self.height(id),
            Moving::Location(_) => 0,
        };
        // (a folder here is `depth + 1` deep; the engine refuses past MAX_DEPTH)
        let fits = depth + 1 + added <= MAX_DEPTH;
        for f in self.children(parent).0 {
            if row == Moving::Folder(f.id) {
                continue;
            }
            let b = ui.add_enabled(fits && now != Some(f.id), egui::Button::new(format!("{}{}", "    ".repeat(depth), f.name)));
            crate::widgets::register(ui, format!("map:move:{}", f.id), b.rect);
            if b.clicked() {
                *to = Some(Some(f.id));
            }
            self.move_targets(ui, row, now, Some(f.id), depth + 1, to);
        }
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

/// A row's right-click menu, which the Menu key or Shift+F10 also opens while the row has the
/// focus: then under the row (a context menu opens at the pointer, and a key press has none).
fn row_menu(ui: &egui::Ui, resp: &egui::Response, add: impl FnOnce(&mut egui::Ui)) {
    let by_key = egui::Popup::default_response_id(resp).with("by-key");
    let pressed = resp.has_focus()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Menu) || i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
    if pressed {
        ui.data_mut(|d| d.insert_temp(by_key, true));
    } else if resp.secondary_clicked() {
        ui.data_mut(|d| d.remove::<bool>(by_key));
    }
    let mut popup = egui::Popup::context_menu(resp);
    if ui.data(|d| d.get_temp::<bool>(by_key)).unwrap_or(false) {
        popup = popup.at_position(resp.rect.left_bottom());
    }
    if pressed {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    popup.show(add);
}

/// An inline rename field, its id `name` its row's own: `Some(Some(name))` when committed,
/// `Some(None)` when cancelled or left.
fn rename_field(ui: &mut egui::Ui, name: &str, text: &mut String) -> Option<Option<String>> {
    // what the row's controls leave, so a deep row's field ends inside a narrow navigator
    let r = crate::text_field::TextField::singleline(name, text).width(ui.available_width().min(120.0)).show(ui);
    if !r.editing {
        crate::text_field::focus(ui.ctx(), name);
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
    // a row dropped on the header goes to the top level (one picked up in another library: nothing)
    let library = app.session.library_generation();
    if let Some(p) = header.response.dnd_release_payload::<(u64, Moving)>().filter(|p| p.0 == library) {
        ask = Some(Ask::Move(p.1, None));
    } else if header.response.dnd_hover_payload::<(u64, Moving)>().is_some_and(|p| p.0 == library) {
        ui.painter().rect_stroke(header.response.rect, 3.0, Stroke::new(1.5, t.pick), egui::StrokeKind::Inside);
    }
    // entries were lost from locations.json: every export leaves location out until the list is checked
    if app.session.map.locations.is_incomplete() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(crate::i18n::tr(
                    "Some saved locations were lost, so exports leave out every photo's location. Check the list, then:",
                ))
                .small()
                .color(t.text),
            );
            let b = ui.small_button(crate::i18n::tr("Mark Complete"));
            crate::widgets::register(ui, "map:locations:markComplete", b.rect);
            if b.clicked()
                && let Err(e) = app.run("map.locations.markComplete", json!({}))
            {
                app.toast(ui.ctx(), e);
            }
        });
    }
    ui.add_space(6.0);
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
        kids: children_by_parent(&folders, &locations),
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
    egui::ScrollArea::vertical().id_salt("map-locations").show(ui, |ui| {
        if locations.is_empty() && folders.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(egui::RichText::new(crate::i18n::tr("No saved locations. Click + to save.")).small().italics().color(t.text_dim));
            });
        }
        tree.level(ui, m, None, 0, &mut ask);
        tree.keys(ui, &mut ask);
    });
    let ctx = ui.ctx().clone();
    match ask {
        Some(Ask::Location(id, what, v)) => act(app, &ctx, m, (center, zoom), id, what, v),
        Some(Ask::Folder(id, what, v)) => act_folder(app, &ctx, m, id, what, v),
        Some(Ask::NewFolder(parent)) => new_folder(app, &ctx, m, parent),
        Some(Ask::Move(row, to)) => {
            let r = match row {
                Moving::Location(id) => app.run("map.location.update", json!({"id": id, "folder": to})),
                Moving::Folder(id) => app.run("map.folder.update", json!({"id": id, "parent": to})),
            };
            report(app, &ctx, r);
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
            m.active_location = v["id"].as_u64();
            m.renaming = m.active_location.map(|id| (id, name));
            // made, but maybe not written (`notSaved`): said once, after the reveal's own writes, and
            // still named in place
            let last = reveal(app, ctx, v["folder"].as_u64(), v);
            report(app, ctx, Ok(last));
        }
        Err(e) => app.toast(ctx, e),
    }
}

/// Open `folder` and every folder above it, so a row just made in it is listed (and named in place).
/// Returns the answer of the last write, starting from `made` (the create's): each write saves the
/// whole file, so a later one that succeeds clears an earlier `notSaved`, and a failing one keeps it.
fn reveal(app: &mut LightcraftApp, ctx: &egui::Context, folder: Option<u64>, made: Value) -> Value {
    let mut last = made;
    let mut at = folder;
    for _ in 0..MAX_DEPTH {
        let Some(f) = at.and_then(|id| app.session.map.locations.folder(id).cloned()) else { break };
        if !f.open {
            match app.run("map.folder.update", json!({"id": f.id, "open": true})) {
                Ok(v) => last = v,
                Err(e) => app.toast(ctx, e),
            }
        }
        at = f.parent;
    }
    last
}

/// The folder button and New Folder Inside: a folder in `parent` (which opens, with those above it), picked
/// and named in place.
fn new_folder(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, parent: Option<u64>) {
    let n = app.session.map.locations.folders().len() + 1;
    let name = crate::i18n::tr_format!("Folder {n}", n = n);
    let parent = parent.filter(|f| app.session.map.locations.folder(*f).is_some());
    match app.run("map.folder.add", json!({"name": name, "parent": parent})) {
        Ok(v) => {
            m.active_folder = v["id"].as_u64();
            m.renaming_folder = m.active_folder.map(|id| (id, name));
            let last = reveal(app, ctx, parent, v);
            report(app, ctx, Ok(last));
        }
        Err(e) => app.toast(ctx, e),
    }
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

/// What a folder row, its menu or the confirmation asked for.
fn act_folder(app: &mut LightcraftApp, ctx: &egui::Context, m: &mut MapUi, id: u64, what: &str, v: Value) {
    let r = match what {
        "pick" => {
            m.active_folder = Some(id);
            Ok(Value::Null)
        }
        "open" => app.run("map.folder.update", json!({"id": id, "open": v})),
        "select" | "deselect" => select_inside(app, "map.folder.photos", id, what == "select"),
        "rename" if v.is_null() => {
            // this folder's field left: stop; asked from a menu or F2: start on this folder (a draft
            // of another, hidden in a folder closed since, is dropped)
            m.renaming_folder = match m.renaming_folder.take() {
                Some((r, _)) if r == id => None,
                _ => app.session.map.locations.folder(id).map(|f| (id, f.name.clone())),
            };
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming_folder = None;
            app.run("map.folder.update", json!({"id": id, "name": v}))
        }
        "delete" => {
            m.confirm_delete_folder = Some(id);
            Ok(Value::Null)
        }
        "remove" => {
            m.confirm_delete_folder = None;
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
            Ok(Value::Null)
        }
        "select" | "deselect" => select_inside(app, "map.location.photos", id, what == "select"),
        "rename" if v.is_null() => {
            // this location's field left: stop; asked from a menu or F2: start on this location (a
            // draft of another, hidden in a folder closed since, is dropped)
            m.renaming = match m.renaming.take() {
                Some((r, _)) if r == id => None,
                _ => app.session.map.locations.get(id).map(|l| (id, l.name.clone())),
            };
            Ok(Value::Null)
        }
        "rename" => {
            m.renaming = None;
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
            let typed = v.as_str().unwrap_or_default().trim().replace(',', ".");
            let unit = unit_of(&m.radius_unit);
            // unedited (only shown, maybe rounded, maybe since changed elsewhere): the radius is kept as
            // it is now; a number typed is read in the unit picked, even one that matches the rounded display
            let unchanged = !m.radius_typed;
            match typed.parse::<f64>().ok().filter(|r| r.is_finite()) {
                Some(_) if unchanged => {
                    m.editing_radius = None;
                    Ok(Value::Null)
                }
                None => Err(crate::i18n::tr("The radius is a number").to_string()),
                Some(r) => {
                    let metres = r * metres_per(unit);
                    // a value too large for the metres overflows to infinity: refused here, not sent as null
                    if metres.is_finite() {
                        app.run("map.location.update", json!({"id": id, "radius": metres})).inspect(|_| m.editing_radius = None)
                    } else {
                        Err(crate::i18n::tr("The radius is out of range").to_string())
                    }
                }
            }
        }
        "private" => app.run("map.location.update", json!({"id": id, "private": v})),
        "delete" => {
            m.confirm_delete = Some(id);
            Ok(Value::Null)
        }
        "remove" => {
            m.confirm_delete = None;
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
            kids: children_by_parent(&folders, &locations),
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
