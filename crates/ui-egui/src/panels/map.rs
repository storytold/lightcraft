//! Map module view: interactive slippy map canvas, photo pins and clusters, geotagging, loupe
//! popover and saved locations. Tiles come from the engine's tile service (OpenStreetMap by
//! default, under its tile usage policy) and are drawn by [`tiles`].
//!
//! - **Pins**: the photos of the current list (source, filter and sort, as the grid) with a valid
//!   position, projected once per change of the list ([`Points`]), grouped into world-anchored
//!   cells of about 60 px ([`lightcraft_engine::map::cluster`]) when the view, the points or the pin
//!   visibility change (a still map reuses the last grouping): panning never regroups them and
//!   zooming in only splits them. A click selects a pin's photos (⌘ adds), a double-click opens a
//!   single photo in Detail or zooms in on a cluster, hovering shows the first photo's thumbnail;
//!   "N photos without GPS" counts the rest.
//! - **Location filter** (the bar over the map, as Lightroom Classic's): Visible on Map, Tagged,
//!   Untagged or None, each with its count (`map.locationFilter`). It narrows the photos in view
//!   through [`lightcraft_engine::Session::narrow`] (the Has GPS / GPS Area rules `library.filter`
//!   and smart albums take), so the filmstrip, selection and keys follow it while the library's own
//!   filter stays as it is; leaving the Map view drops it ([`sync_location_filter`]). Visible on
//!   Map follows the view once it rests for [`AREA_SETTLE_S`] (commands apply at once). Pins come
//!   from the photos before it (none for Untagged). Ported from PR #819 (Jason Baldwin).
//! - **Moving**: drag to pan, wheel to zoom around the pointer, double-click to zoom in; Fit to
//!   Photos (also the first time the map is shown). Commands: `view.map`, `map.fit`, `map.setView`,
//!   `map.zoomIn`, `map.zoomOut`, `map.state`.
//! - **Geotagging**: photos dragged from the filmstrip and dropped on the map get the drop point's
//!   position; a drag that starts on a single photo's pin moves it (a cluster's drag pans, as in
//!   Lightroom Classic) unless Lock Markers is on (`map.lockMarkers`, ⌘K / Ctrl+K, saved in
//!   `ui.json`); a pin's right-click menu removes its photos' position. Each is one undo step
//!   (`photo.setGps`, `photo.removeGps`). Pin moves, the pin menu and the lock are ported from PR
//!   #810, the clustering from PR #797 (Jason Baldwin).

pub mod locations;
pub mod search;
pub mod tiles;
pub mod tracks;

use craft::theme::TypeRole;
use std::collections::HashSet;
use std::sync::Arc;

use egui::{Align2, Color32, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_catalog::rules::GpsArea;
use lightcraft_engine::map::{Bounds, CLUSTER_CELL, Cluster, LocationFilter, MapPoint, Viewport, fit_bounds};
use lightcraft_geom::{LatLon, Point};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::Icon;
use crate::state::ViewMode;
use crate::theme::Tokens;

/// Height of the map's bottom toolbar (Map Style, zoom, Lock Markers, credit).
const TOOLBAR_H: f32 = 36.0;
/// The navigator panel's width (its edge drags it, `map.navigatorWidth`), and the least the map keeps
/// beside it (no room for the panel's least width: the panel isn't drawn).
pub(crate) const NAVIGATOR_WIDTH: crate::state::PanelWidth = crate::state::PanelWidth { min: 180.0, default: 220.0, max: 420.0 };
const MIN_MAP_W: f32 = 240.0;

/// The navigator panel's width for a map view `room` wide: the one asked for, within the limits and
/// leaving the map [`MIN_MAP_W`]; `None` when even its least width leaves too little.
fn navigator_width(asked: f32, room: f32) -> Option<f32> {
    let w = NAVIGATOR_WIDTH.clamp(asked).min(room - MIN_MAP_W);
    (w >= NAVIGATOR_WIDTH.min).then_some(w)
}

/// Height of the location filter bar over the top of the map, with its margin.
const FILTER_BAR_H: f32 = 50.0;

/// How far from a pin's point a click or a hover still finds it (points).
const PIN_HIT: f64 = 16.0;

/// The deepest zoom Fit to Photos goes (a single photo isn't shown at street level).
pub(super) const FIT_MAX_ZOOM: f64 = 16.0;

/// The lowest zoom the map shows.
const MIN_ZOOM: f64 = 1.0;

/// The lowest zoom for a source whose deepest is `max_zoom`: [`MIN_ZOOM`], or less for a custom
/// source with no tiles past zoom 0 (`clamp` panics when its minimum is above its maximum).
fn min_zoom(max_zoom: f64) -> f64 {
    MIN_ZOOM.min(max_zoom)
}

/// How long the view must rest before Visible on Map narrows the filmstrip to it (seconds).
pub const AREA_SETTLE_S: f64 = 0.25;

/// The photos of the current list (before the location filter) that have a valid position,
/// projected once per change of the list (its generation from
/// [`lightcraft_engine::Session::visible_base_shared`]).
#[derive(Default)]
pub struct Points {
    generation: Option<u64>,
    pub points: Vec<MapPoint>,
    /// Photos of the list without a valid position.
    pub without: usize,
    /// Each saved location's photos among [`Points::points`] (by location id; while the location
    /// filter narrows, only those it leaves), and the saved locations' membership revision
    /// (`membership_revision()`: what the locations and folders hold, which opening, closing or renaming
    /// a folder leaves alone) and the narrowed list's generation (0: none) they were found for: found
    /// again only when the points (a new [`Points`]), what the locations hold or the narrowing change,
    /// not every frame.
    inside: Option<((u64, u64), std::collections::HashMap<u64, Vec<u64>>)>,
    /// The photos each location folder holds (every location inside it, at any depth, each photo
    /// once), found with [`Points::inside`] for the same key: its count and checkbox.
    folder_inside: std::collections::HashMap<u64, Vec<u64>>,
    /// The last grouping of these points into pins and clusters ([`Points::clusters`]) and what it was found
    /// for: drawn and hit-tested again on every frame whose view and pin visibility are the same, not grouped
    /// again (grouping walks every point). Points that change make a new [`Points`], which starts without it.
    clusters: std::cell::Cell<Option<(ClusterKey, Arc<[Cluster]>)>>,
}

/// What a grouping of [`Points::points`] depends on besides the points: whether the pins are shown (Hide
/// Pins, the Untagged filter) and the view, bit for bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClusterKey {
    shown: bool,
    view: [u64; 5],
}

impl Points {
    /// The pins and clusters of the points in `view` (none unless `shown`, as [`pins_shown`] says): the last
    /// grouping when it was found for the same, else grouped now and kept.
    fn clusters(&self, shown: bool, view: &Viewport) -> Arc<[Cluster]> {
        let (c, z) = (view.center, view.zoom);
        let key = ClusterKey { shown, view: [c.lat, c.lon, z, view.width, view.height].map(f64::to_bits) };
        let clusters = match self.clusters.take() {
            Some((k, clusters)) if k == key => clusters,
            _ => clusters_in(if shown { &self.points } else { &[] }, view).into(),
        };
        self.clusters.set(Some((key, Arc::clone(&clusters))));
        clusters
    }
}

/// The current list's points (recomputed only when the list changed).
fn refresh_points(app: &mut LightcraftApp) {
    let (generation, list) = app.session.visible_base_shared();
    if app.map_points.generation == Some(generation) {
        return;
    }
    let mut points = Vec::new();
    let mut without = 0;
    for id in list.iter() {
        match app.session.catalog.photo(*id).and_then(|p| lightcraft_engine::map::from_gps(p.meta.gps)) {
            Some(pos) => points.push(MapPoint::new(id.0, pos)),
            None => without += 1,
        }
    }
    // the same photos at the same places (a rating or a label changed the list): what each saved
    // location and folder holds is still right, so it isn't counted again
    let same = points == app.map_points.points;
    let inside = if same { app.map_points.inside.take() } else { None };
    let folder_inside = if same { std::mem::take(&mut app.map_points.folder_inside) } else { Default::default() };
    // …and neither is how they group
    let clusters = std::cell::Cell::new(if same { app.map_points.clusters.take() } else { None });
    app.map_points = Points { generation: Some(generation), points, without, inside, folder_inside, clusters };
}

/// The area the map shows now (`None` before it was first drawn): the whole world's width when the
/// view is wider than the world; west > east when it crosses ±180°.
fn view_area(m: &crate::state::MapUi) -> Option<GpsArea> {
    let r = m.last_canvas?;
    let center = LatLon::new(m.center_lat.clamp(-90.0, 90.0), lightcraft_engine::map::mercator::wrap_lon(m.center_lon))?;
    let (w, h) = (f64::from(r.width()), f64::from(r.height()));
    let vp = Viewport::new(center, m.zoom, w, h);
    let north = vp.to_lat_lon(Point::new(w / 2.0, 0.0)).lat;
    let south = vp.to_lat_lon(Point::new(w / 2.0, h)).lat;
    let (west, east) = if lightcraft_engine::map::mercator::world_size(vp.zoom) <= w {
        (-180.0, 180.0)
    } else {
        (vp.to_lat_lon(Point::new(0.0, h / 2.0)).lon, vp.to_lat_lon(Point::new(w, h / 2.0)).lon)
    };
    Some(GpsArea { south: south.min(north), west, north: north.max(south), east })
}

/// The rules the location filter narrows the photos in view with (`None`: no filter). Visible on
/// Map takes the area it was last applied to (none yet: no narrowing).
fn location_rules(m: &crate::state::MapUi) -> Option<lightcraft_catalog::RuleSet> {
    let rule = |field: &str, op: &str, value: Value| lightcraft_catalog::RuleSet {
        mode: lightcraft_catalog::Match::All,
        rules: vec![lightcraft_catalog::Rule::Field { field: field.into(), op: op.into(), value }],
    };
    match m.filter {
        LocationFilter::None => None,
        LocationFilter::Tagged => Some(rule("hasGps", "is", json!(true))),
        LocationFilter::Untagged => Some(rule("hasGps", "is", json!(false))),
        LocationFilter::VisibleOnMap => m.applied_area.map(|a| rule("gpsArea", "inside", a.to_value())),
    }
}

/// Narrow the photos in view by the location filter while the Map view is shown, and drop it once
/// it isn't: the library's own filter is never touched, so leaving the view brings back exactly
/// what the grid showed. Called every frame and after the map's commands.
/// A hover card left open (held, or kept) doesn't outlast the view either.
pub fn sync_location_filter(app: &mut LightcraftApp) {
    if app.ui.view != ViewMode::Map {
        app.ui.map.hover_card = None;
    }
    narrow_for(app, app.ui.view);
}

/// Narrow the photos in view as `view` does, which is on show or about to be.
pub(crate) fn narrow_for(app: &mut LightcraftApp, view: ViewMode) {
    let want = if view == ViewMode::Map { location_rules(&app.ui.map) } else { None };
    if app.session.narrow != want {
        app.session.narrow = want;
    }
}

/// The filter bar's counts: `{mode, visible, tagged, untagged, all, area, countMs}` (`area`: what
/// Visible on Map narrows to, null for the other modes; `visible`: photos with a position inside
/// the view now).
fn location_state(app: &LightcraftApp) -> Value {
    let m = &app.ui.map;
    let started = web_time::Instant::now();
    let visible = view_area(m).map_or(0, |a| app.map_points.points.iter().filter(|p| a.contains(p.pos.lat, p.pos.lon)).count());
    let count_ms = started.elapsed().as_secs_f64() * 1e3;
    let (tagged, untagged) = (app.map_points.points.len(), app.map_points.without);
    let area = m.applied_area.filter(|_| m.filter == LocationFilter::VisibleOnMap);
    json!({
        "mode": m.filter.id(),
        "visible": visible,
        "tagged": tagged,
        "untagged": untagged,
        "all": tagged + untagged,
        "area": area.map(GpsArea::to_value),
        "countMs": count_ms,
    })
}

/// Choose the location filter `mode` on `m`: Visible on Map starts from the view as it is now.
fn choose_location(m: &mut crate::state::MapUi, mode: LocationFilter) {
    m.filter = mode;
    m.applied_area = if mode == LocationFilter::VisibleOnMap { view_area(m) } else { None };
    m.seen_area = None;
}

/// The pins on the map: none with the Untagged filter (the filmstrip holds the photos without a
/// position) or with Hide Pins. A pin being dragged is checked against these; drawing and hit testing
/// share the rule, [`pins_shown`], through [`Points::clusters`], so a pin that isn't drawn can't be
/// clicked, hovered or dragged.
fn shown_points<'a>(points: &'a [MapPoint], map_ui: &crate::state::MapUi) -> &'a [MapPoint] {
    if pins_shown(map_ui) { points } else { &[] }
}

/// Whether the map draws its pins (not with Hide Pins or the Untagged filter).
fn pins_shown(map_ui: &crate::state::MapUi) -> bool {
    map_ui.filter != LocationFilter::Untagged && map_ui.show_pins
}

/// The location filter's choices as the menus list them: (mode, label).
pub struct LocationFilterChoice;

impl LocationFilterChoice {
    pub const ALL: [(LocationFilter, &'static str); 4] = [
        (LocationFilter::VisibleOnMap, "Visible On Map"),
        (LocationFilter::Tagged, "Tagged"),
        (LocationFilter::Untagged, "Untagged"),
        (LocationFilter::None, "None"),
    ];
}

/// The hover card shown over a pin: its photos, the one shown, where its pin is, and the area that
/// keeps it open (the card and the gap down to the pin), so the pointer can reach its buttons.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverCard {
    pub ids: Vec<u64>,
    /// The photo drawn (or, before the first draw, to draw).
    pub index: usize,
    /// A Previous / Next click: the photo the next frame draws.
    pub next: Option<usize>,
    pub at: Pos2,
    pub keep: Rect,
    /// Opened by `map.hoverCard`: stays open without the pointer, until closed or another pin is hovered
    /// (hidden, not closed, while photos are carried or a pin is moved).
    pub held: bool,
}

impl HoverCard {
    /// The photo shown and whether it stays held once the card is on the pin of photos `ids`: as it
    /// was on the same pin; a held card on the pin now holding its photo (a zoom split or merged its
    /// group) stays on that photo, held; another pin starts at its first photo.
    fn on(&self, ids: &[u64]) -> (usize, bool) {
        if self.ids == ids {
            return (self.next.unwrap_or(self.index), self.held);
        }
        let shown = self.ids.get(self.index).filter(|_| self.held);
        shown.and_then(|s| ids.iter().position(|i| i == s)).map_or((0, false), |i| (i, true))
    }
}

/// The photo the card on the pin of photos `ids` starts from and whether it is held (see
/// [`HoverCard::on`]); the focused group's (`own`) goes on from its own photo when another pin's
/// card was shown since, unless a held card followed its photo onto the group.
fn card_start(map_ui: &crate::state::MapUi, ids: &[u64], own: bool) -> (usize, bool) {
    let (index, held) = map_ui.hover_card.as_ref().map_or((0, false), |c| c.on(ids));
    let elsewhere = map_ui.hover_card.as_ref().is_none_or(|c| c.ids != ids);
    let focus = map_ui.focus_card.as_ref().filter(|(g, _)| own && elsewhere && !held && g == ids);
    (focus.map_or(index, |(_, i)| *i), held)
}

/// The drawn pin a kept card goes on: the copy of its own pin nearest where it was (the world repeats
/// at low zoom, and a focused copy may be the one shown); for a held card whose group a zoom split or
/// merged, the pin now holding the photo it shows. A copy inside `canvas` wins over one outside it.
fn card_pin(pins: &[DrawnPin], c: &HoverCard, canvas: Rect) -> Option<(Vec<u64>, Pos2)> {
    let key = |at: Pos2| (!canvas.contains(at), (at - c.at).length_sq());
    let nearest = |pick: &dyn Fn(&[u64]) -> bool| {
        pins.iter().filter(|p| pick(&p.ids)).map(|p| (p.ids.clone(), p.at)).reduce(|a, b| if key(b.1) < key(a.1) { b } else { a })
    };
    nearest(&|ids| ids == c.ids.as_slice()).or_else(|| {
        let shown = c.ids.get(c.index).filter(|_| c.held)?;
        nearest(&|ids| ids.contains(shown))
    })
}

/// A single photo's pin being dragged to a new place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinDrag {
    pub id: u64,
    /// The pin's point minus the pointer (so the pin doesn't jump under it).
    pub grab: egui::Vec2,
    /// Where the pin is drawn now (screen points).
    pub at: Pos2,
}

/// What the Map view drew in its last frame (`map.state`; tests and agents read it).
#[derive(Clone, Debug, Default)]
pub struct MapDrawn {
    /// The map canvas (screen points), `None` when the Map view wasn't drawn.
    pub canvas: Option<Rect>,
    /// Whether the filmstrip was drawn under the map.
    pub filmstrip: bool,
    /// Each pin or cluster: its photos, how many of them are selected, and where it is.
    pub pins: Vec<DrawnPin>,
    /// Photos carried over the map: how many, the pointer, and where they would land.
    pub drop: Option<(usize, Pos2, LatLon)>,
    /// A pin being moved: its photo and where it is drawn.
    pub moving: Option<(u64, Pos2)>,
    /// The photos of the pin under the pointer (its thumbnail is shown).
    pub hovered: Option<Vec<u64>>,
    /// The photo the hover card shows (a cluster's card steps through its photos).
    pub hover_photo: Option<u64>,
    /// The photo hovered in the filmstrip whose pin is highlighted, and where that pin is.
    pub strip_hover: Option<(u64, Pos2)>,
    /// Where the search pin was drawn (in view).
    pub search_pin: Option<Pos2>,
    /// Photos with and without a position in the current list.
    pub with_gps: usize,
    pub without_gps: usize,
    /// Time the clustering took this frame (ms; near 0 when the last grouping was reused).
    pub cluster_ms: f64,
    /// The saved locations drawn (circles in view).
    pub locations: Vec<locations::DrawnLocation>,
}

/// A pin or cluster as drawn: its photos, how many of them are selected, its screen point and
/// position.
#[derive(Clone, Debug)]
pub struct DrawnPin {
    pub ids: Vec<u64>,
    pub selected: usize,
    pub at: Pos2,
    pub pos: LatLon,
}

/// `map.state`: the view, the pins drawn last frame (each with `selected`, how many of its photos
/// are selected), a drop or a pin move in progress, and the counts.
pub fn state(app: &LightcraftApp) -> Value {
    let d = &app.map_drawn;
    let source = app.session.map.effective_source();
    let pins: Vec<Value> = d
        .pins
        .iter()
        .take(500)
        .map(|p| json!({"ids": p.ids, "count": p.ids.len(), "selected": p.selected, "x": p.at.x, "y": p.at.y, "lat": p.pos.lat, "lon": p.pos.lon}))
        .collect();
    let mut out = json!({
        "lat": app.ui.map.center_lat,
        "lon": app.ui.map.center_lon,
        "zoom": app.ui.map.zoom,
        "maxZoom": source.max_zoom(),
        "source": source.id(),
        "offline": source.is_offline(),
        "attribution": app.session.map.attribution(),
        "shown": app.ui.view == ViewMode::Map && d.canvas.is_some(),
        "canvas": d.canvas.map(|r| json!({"x": r.left(), "y": r.top(), "width": r.width(), "height": r.height()})),
        "filmstrip": d.filmstrip,
        "pins": pins,
        "clusterCount": d.pins.len(),
        "clusterMs": d.cluster_ms,
        "withGps": d.with_gps,
        "withoutGps": d.without_gps,
        "lockMarkers": app.ui.map.locked,
        "showPins": app.ui.map.show_pins,
        "showLocations": app.ui.map.navigator_open,
        "navigatorWidth": app.ui.map.navigator_width,
        "movingPin": d.moving.map(|(id, at)| json!({"id": id, "x": at.x, "y": at.y})),
        "hovered": d.hovered,
        "stripHover": d.strip_hover.map(|(id, at)| json!({"id": id, "x": at.x, "y": at.y})),
        "search": {
            "query": app.ui.map.search,
            "hits": app.ui.map.search_hits.iter().map(|h| json!({"label": h.label, "lat": h.lat, "lon": h.lon})).collect::<Vec<_>>(),
            "error": app.ui.map.search_error,
            "pin": app.ui.map.search_pin.as_ref().map(|h| json!({
                "label": h.label, "lat": h.lat, "lon": h.lon,
                "x": d.search_pin.map(|p| p.x), "y": d.search_pin.map(|p| p.y),
            })),
        },
        "drop": d.drop.map(|(n, at, to)| json!({"count": n, "x": at.x, "y": at.y, "lat": to.lat, "lon": to.lon})),
        "locationFilter": location_state(app),
        "locations": locations::state(app),
        "activeLocation": app.ui.map.active_location,
        "locationDrag": app.ui.map.location_drag.map(|d| json!({"id": d.id, "handle": format!("{:?}", d.handle).to_lowercase(), "x": d.at.x, "y": d.at.y})),
        // the Info panel's map, when it was drawn in the last frame
        "miniMap": app.mini_map.as_ref().map(|m| json!({
            "photo": m.photo,
            "lat": m.center.lat,
            "lon": m.center.lon,
            "zoom": m.zoom,
            "rect": {"x": m.rect.left(), "y": m.rect.top(), "width": m.rect.width(), "height": m.rect.height()},
            "pin": {"x": m.pin.x, "y": m.pin.y},
            "tiles": {"drawn": m.tiles.tiles, "fromParent": m.tiles.from_parent, "missing": m.tiles.missing, "offline": m.tiles.offline},
        })),
    });
    out["hoverPhoto"] = json!(d.hover_photo);
    out["hoverCard"] = json!(app.ui.map.hover_card.as_ref().map(|c| json!({"ids": c.ids, "index": c.index})));
    tracks::state(app, &mut out);
    out
}

/// The map's UI commands (`map.fit`, `map.setView`, `map.zoomIn`, `map.zoomOut`,
/// `map.lockMarkers`); `None` when `id` is none of them.
pub fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let max_zoom = f64::from(app.session.map.effective_source().max_zoom());
    let r = match id {
        "map.fit" => {
            fit(app);
            apply_view_area(app);
            Ok(state(app))
        }
        "map.setView" => set_view(app, p, max_zoom).map(|()| {
            apply_view_area(app);
            state(app)
        }),
        // {query}: the first place (or the coordinates) found, centred and pinned; blank clears the pin
        "map.find" => {
            let Some(query) = p.get("query").and_then(Value::as_str).map(str::to_string) else {
                return Some(Err("map.find: `query` is the text to look for (\"\" removes the search pin)".into()));
            };
            match search::hits(app, &query) {
                Err(e) => Err(e),
                Ok(hits) if query.trim().is_empty() => {
                    app.ui.map.search_pin = None;
                    app.ui.map.search_hits = hits;
                    app.ui.map.search.clear();
                    app.ui.map.search_error = None;
                    Ok(state(app))
                }
                Ok(hits) => match hits.into_iter().next() {
                    None => Err(format!("map.find: nothing found for \"{query}\"")),
                    Some(hit) => {
                        app.ui.map.search = query;
                        search::go_to(&mut app.ui.map, hit, max_zoom);
                        // drawn from the next frame: no screen point yet
                        app.map_drawn.search_pin = None;
                        apply_view_area(app);
                        Ok(state(app))
                    }
                },
            }
        }
        "map.zoomIn" | "map.zoomOut" => {
            let step = if id == "map.zoomIn" { 1.0 } else { -1.0 };
            let m = &mut app.ui.map;
            m.zoom = (m.zoom.round() + step).clamp(min_zoom(max_zoom), max_zoom);
            m.fitted = true;
            apply_view_area(app);
            Ok(state(app))
        }
        // the n-th style of the Map Style list (⌘1… in the Map view); past the list's end: refused
        style if style.starts_with("map.style") => {
            let n: usize = style.trim_start_matches("map.style").parse().unwrap_or(0);
            match n.checked_sub(1).and_then(|i| app.session.map.offered().into_iter().nth(i)) {
                Some(source) => {
                    let id = source.id().to_string();
                    app.run("map.tileSource", json!({"id": id}))
                }
                None => Err(format!("{style}: the Map Style list has no style {n}")),
            }
        }
        "map.trackLog" | "map.loadTrackLog" | "map.trackLog.fit" | "map.trackLog.setOffset" | "map.trackLog.autoTag" => {
            return tracks::command(app, id, p);
        }
        // {mode?: visible|tagged|untagged|none}: without it, reports
        "map.locationFilter" => {
            match p.get("mode") {
                None | Some(Value::Null) => {}
                Some(v) => match v.as_str().and_then(LocationFilter::parse) {
                    Some(mode) => choose_location(&mut app.ui.map, mode),
                    None => return Some(Err("map.locationFilter: mode is visible, tagged, untagged or none".into())),
                },
            }
            refresh_points(app);
            sync_location_filter(app);
            let mut s = location_state(app);
            s["shown"] = json!(app.session.visible().len());
            Ok(s)
        }
        // a saved location: centre the map on it (and make it the active one) / select its photos in
        // view / a new one at the map's centre or around the selected photos
        "map.location.show" | "map.location.select" => {
            let Some(loc) = p.get("id").and_then(Value::as_u64).filter(|l| app.session.map.locations.get(*l).is_some()) else {
                return Some(Err(format!("{id}: `id` is a saved location's id (map.locations)")));
            };
            if id == "map.location.show" {
                return Some(show_location(app, loc).map(|()| state(app)));
            }
            let ids = match app.session.execute("map.location.photos", &json!({"id": loc, "inView": true})) {
                Ok(r) => r["ids"].clone(),
                Err(e) => return Some(Err(e.to_string())),
            };
            app.run("library.select", json!({"ids": ids}))
        }
        "map.location.new" => {
            let name = p.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
                let n = app.session.map.locations.len() + 1;
                crate::i18n::tr_format!("Location {n}", n = n)
            });
            let placed = app
                .session
                .selection
                .ids
                .iter()
                .any(|id| app.session.catalog.photo(*id).is_some_and(|ph| lightcraft_engine::map::from_gps(ph.meta.gps).is_some()));
            let m = &app.ui.map;
            let mut q = if placed {
                json!({"name": name, "fromSelection": true})
            } else {
                json!({"name": name, "lat": m.center_lat, "lon": m.center_lon, "radius": 1000.0})
            };
            // into the folder picked in the list, as the list's + does
            let folder = m.active_folder.filter(|f| app.session.map.locations.folder(*f).is_some());
            if let Some(f) = folder {
                q["folder"] = json!(f);
            }
            let made = app.run("map.location.add", q);
            if let Ok(v) = &made {
                app.ui.map.active_location = v["id"].as_u64();
                let folder = v["folder"].as_u64();
                if let Err(e) = locations::reveal(app, folder) {
                    return Some(Err(e));
                }
            }
            made
        }
        // {on?}: without it, toggles (H in the Map view, the toolbar's Hide Pins)
        "map.showPins" => {
            let on = match p.get("on") {
                None | Some(Value::Null) => !app.ui.map.show_pins,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("map.showPins: `on` is true or false".into())),
                },
            };
            app.ui.map.show_pins = on;
            Ok(json!({"on": on}))
        }
        // {on?}: the navigator panel, which holds the saved locations list (O in the Map view)
        "map.showLocations" => {
            let on = match p.get("on") {
                None | Some(Value::Null) => !app.ui.map.navigator_open,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("map.showLocations: `on` is true or false".into())),
                },
            };
            app.ui.map.navigator_open = on;
            Ok(json!({"on": on}))
        }
        // {width}: the navigator panel's width (dragging its edge), kept within its limits
        "map.navigatorWidth" => {
            let Some(w) = p.get("width").and_then(Value::as_f64).filter(|w| w.is_finite()) else {
                return Some(Err("map.navigatorWidth: `width` is a number".into()));
            };
            // clamped as f64 first: a huge width would turn infinite as f32 (and fall back to the default)
            let w = w.clamp(f64::from(NAVIGATOR_WIDTH.min), f64::from(NAVIGATOR_WIDTH.max)) as f32;
            app.ui.map.navigator_width = NAVIGATOR_WIDTH.clamp(w);
            Ok(json!({"width": app.ui.map.navigator_width}))
        }
        // {photo?, step?, close?}: open the hover card on the pin holding `photo` (it stays open
        // without the pointer), step through the open card's photos, or close it
        "map.hoverCard" => {
            // every parameter is checked before anything changes (null is the same as absent)
            let close = match p.get("close") {
                None | Some(Value::Null) => false,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("map.hoverCard: `close` is true or false".into())),
                },
            };
            let photo = match p.get("photo") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_u64() {
                    Some(photo) => Some(photo),
                    None => return Some(Err("map.hoverCard: `photo` is a photo id".into())),
                },
            };
            let step = match p.get("step") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_i64() {
                    Some(step) => Some(step),
                    None => return Some(Err("map.hoverCard: `step` is a whole number".into())),
                },
            };
            if close {
                app.ui.map.hover_card = None;
                return Some(Ok(state(app)));
            }
            let pin = match photo {
                Some(photo) => {
                    // at low zoom the world repeats: the copy of the pin on the canvas, not one beside it
                    let canvas = app.map_drawn.canvas.unwrap_or(Rect::EVERYTHING);
                    let pins = &app.map_drawn.pins;
                    let holding = |pin: &&DrawnPin| pin.ids.contains(&photo);
                    match pins.iter().filter(holding).find(|pin| canvas.contains(pin.at)).or_else(|| pins.iter().find(holding)) {
                        Some(pin) => Some((photo, pin.ids.clone(), pin.at)),
                        None => return Some(Err(format!("map.hoverCard: photo {photo} has no pin on the map"))),
                    }
                }
                None => None,
            };
            if step.is_some() && pin.is_none() && !app.ui.map.hover_card.as_ref().is_some_and(|c| !c.ids.is_empty()) {
                return Some(Err("map.hoverCard: no hover card is open (give `photo`)".into()));
            }
            if let Some((photo, ids, at)) = pin {
                let index = ids.iter().position(|id| *id == photo).unwrap_or(0);
                app.ui.map.hover_card = Some(HoverCard { ids, index, next: None, at, keep: Rect::NOTHING, held: true });
            }
            if let Some(step) = step {
                let Some(card) = app.ui.map.hover_card.as_mut().filter(|c| !c.ids.is_empty()) else {
                    return Some(Err("map.hoverCard: no hover card is open (give `photo`)".into()));
                };
                // the step reduced first, so any whole number wraps without overflowing
                let n = card.ids.len();
                let ahead = usize::try_from(step.rem_euclid(i64::try_from(n).unwrap_or(1))).unwrap_or(0);
                card.index = (card.next.take().unwrap_or(card.index) % n + ahead) % n;
            }
            Ok(state(app))
        }
        // {on?}: the Albums section under the saved locations (opens and closes it without `on`)
        "map.showAlbums" => {
            let on = match p.get("on") {
                None | Some(Value::Null) => !app.ui.map.albums_open,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("map.showAlbums: `on` is true or false".into())),
                },
            };
            app.ui.map.albums_open = on;
            Ok(json!({"on": on}))
        }
        // {item, on?}: show / hide a toolbar item (toggles without `on`)
        "map.toolbar" => {
            let Some(item) = p.get("item").and_then(Value::as_str).filter(|i| TOOLBAR_ITEMS.iter().any(|(k, _)| k == i)) else {
                let keys: Vec<&str> = TOOLBAR_ITEMS.iter().map(|(k, _)| *k).collect();
                return Some(Err(format!("map.toolbar: `item` is one of {}", keys.join(", "))));
            };
            let on = match p.get("on") {
                None | Some(Value::Null) => app.ui.map.toolbar_hidden.iter().any(|h| h == item),
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("map.toolbar: `on` is true or false".into())),
                },
            };
            set_toolbar_item(&mut app.ui.map, item, on);
            Ok(json!({"item": item, "on": on, "hidden": app.ui.map.toolbar_hidden}))
        }
        // Settings ▸ Map (tile source, cache, the ArcGIS key)
        "map.settings" => app.run("app.settings", json!({"tab": "map"})),
        // {on?}: without it, toggles (Cmd/Ctrl+K in the Map view, the toolbar's Lock Markers)
        "map.lockMarkers" | "map.toggleLock" | "map.lock" => {
            let on = match p.get("on") {
                None | Some(Value::Null) => !app.ui.map.locked,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err(format!("{id}: `on` is true or false"))),
                },
            };
            app.ui.map.locked = on;
            Ok(json!({"on": on, "locked": on}))
        }
        _ => return None,
    };
    Some(r)
}

/// Centre the map on saved location `id`, zoomed to show it, and make it the active one.
fn show_location(app: &mut LightcraftApp, id: u64) -> Result<(), String> {
    let l = app.session.map.locations.get(id).cloned().ok_or_else(|| format!("no saved location {id}"))?;
    let m = &mut app.ui.map;
    m.center_lat = l.lat.clamp(-lightcraft_engine::map::MAX_LATITUDE, lightcraft_engine::map::MAX_LATITUDE);
    m.center_lon = l.lon;
    m.zoom = locations::zoom_for(l.radius);
    m.fitted = true;
    m.active_location = Some(id);
    apply_view_area(app);
    Ok(())
}

/// Visible on Map follows a view a command set at once (no wait for it to rest).
pub(super) fn apply_view_area(app: &mut LightcraftApp) {
    if app.ui.map.filter == LocationFilter::VisibleOnMap
        && let Some(a) = view_area(&app.ui.map)
    {
        app.ui.map.applied_area = Some(a);
        app.ui.map.seen_area = None;
        sync_location_filter(app);
    }
}

/// `map.setView {lat?, lon?, zoom?}`: what is given must be a finite number (lat −90…90, shown
/// within the map's ±85.05°; lon wrapped; zoom 0…24, shown within the map style's own range, so
/// `zoom: 22` on OpenStreetMap shows zoom 19), else nothing changes.
fn set_view(app: &mut LightcraftApp, p: &Value, max_zoom: f64) -> Result<(), String> {
    let num = |k: &str| -> Result<Option<f64>, String> {
        match p.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_f64().filter(|v| v.is_finite()).map(Some).ok_or_else(|| format!("map.setView: `{k}` must be a number")),
        }
    };
    let (lat, lon, zoom) = (num("lat")?, num("lon")?, num("zoom")?);
    if lat.is_some_and(|l| !(-90.0..=90.0).contains(&l)) {
        return Err("map.setView: `lat` must be −90…90".into());
    }
    if zoom.is_some_and(|z| !(0.0..=f64::from(lightcraft_engine::map::mercator::MAX_ZOOM)).contains(&z)) {
        return Err(format!("map.setView: `zoom` must be 0…{}", lightcraft_engine::map::mercator::MAX_ZOOM));
    }
    let m = &mut app.ui.map;
    if let Some(l) = lat {
        m.center_lat = l.clamp(-lightcraft_engine::map::MAX_LATITUDE, lightcraft_engine::map::MAX_LATITUDE);
    }
    if let Some(l) = lon {
        m.center_lon = lightcraft_engine::map::mercator::wrap_lon(l);
    }
    if let Some(z) = zoom {
        m.zoom = z.clamp(min_zoom(max_zoom), max_zoom);
    }
    m.fitted = true;
    Ok(())
}

/// Fit to Photos: the view that shows every pin of the current list (the canvas last drawn, or a
/// typical one before the map was shown). No photo with a position: the view stays.
fn fit(app: &mut LightcraftApp) {
    refresh_points(app);
    let max_zoom = f64::from(app.session.map.effective_source().max_zoom()).min(FIT_MAX_ZOOM);
    let size = app.ui.map.last_canvas.map_or((1000.0, 700.0), |r| (f64::from(r.width()), f64::from(r.height())));
    app.ui.map.fitted = true;
    let Some(b) = Bounds::of(app.map_points.points.iter().map(|p| (p.pos.lat, p.pos.lon))) else { return };
    // fit into the part of the map the filter bar and the toolbar leave free, then move the centre
    // so that part's middle shows the photos' middle
    let top = if app.ui.map.show_filter_bar { f64::from(FILTER_BAR_H) } else { 0.0 };
    let free = (size.1 - top - f64::from(TOOLBAR_H)).max(1.0);
    let v = fit_bounds(&b, size.0, free, 48.0, max_zoom);
    let target = top + free / 2.0;
    let full = Viewport::new(v.center, v.zoom, size.0, size.1);
    let center = full.to_lat_lon(Point::new(size.0 / 2.0, size.1 - target));
    let m = &mut app.ui.map;
    m.center_lat = center.lat;
    m.center_lon = center.lon;
    m.zoom = v.zoom.max(min_zoom(max_zoom));
}

/// Draw the Map view: the map, and the shared filmstrip under it when it is on (View ▸
/// Filmstrip, `/`), as in Detail. Photos dragged from the filmstrip onto the map get
/// the drop point's position (`photo.setGps`, one undo step).
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let full = ui.available_rect_before_wrap();
    app.map_drawn = MapDrawn::default();
    if full.width() <= 10.0 || full.height() <= 10.0 {
        return;
    }
    // the filmstrip takes the bottom, unless the window is too short to leave a map above it
    let want_h = crate::state::film_height(app.ui.film_height, full.height());
    let show_film = app.ui.filmstrip && !app.ui.fullscreen && full.height() - want_h >= 2.0 * TOOLBAR_H;
    let film_h = if show_film { want_h } else { 0.0 };
    let rect = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - film_h));
    // a hover the Detail view's strip left, or one from a strip that isn't drawn here, doesn't pulse a pin
    app.film_hover = None;
    if show_film {
        crate::panels::detail::filmstrip(app, ui, Rect::from_min_max(pos2(full.left(), rect.bottom()), full.max), full.height());
    }
    app.map_drawn.filmstrip = show_film;

    let source = app.session.map.effective_source();
    let max_zoom = f64::from(source.max_zoom());
    // the navigator panel only when the map keeps a usable width beside it (the setting stays: it
    // comes back when the window is wide enough)
    let navigator_w = navigator_width(app.ui.map.navigator_width, rect.width()).filter(|_| app.ui.map.navigator_open);
    let shows_navigator = navigator_w.is_some();
    let (left_w, navigator_h) = navigator_w.map_or((0.0, 0.0), |w| (w, 160.0_f32));
    let canvas_rect = Rect::from_min_max(pos2(rect.left() + left_w, rect.top()), rect.max);
    app.ui.map.last_canvas = Some(canvas_rect);
    refresh_points(app);
    // the first time the map is shown (this session) it fits the photos
    if !app.ui.map.fitted {
        fit(app);
    }

    let mut map_ui = app.ui.map.clone();
    let mut center = LatLon::new(map_ui.center_lat, map_ui.center_lon).unwrap_or(LatLon { lat: 45.57, lon: -73.2 });
    let mut zoom = if map_ui.zoom.is_finite() { map_ui.zoom.clamp(min_zoom(max_zoom), max_zoom) } else { min_zoom(max_zoom) };

    // 1. Background Map Canvas & Interaction
    let canvas_response = ui.allocate_rect(canvas_rect, Sense::click_and_drag());
    crate::widgets::register(ui, "map:canvas", canvas_rect);
    let painter = ui.painter_at(canvas_rect);
    let (w, h) = (f64::from(canvas_rect.width()), f64::from(canvas_rect.height()));
    let local = |p: Pos2| Point::new(f64::from(p.x - canvas_rect.min.x), f64::from(p.y - canvas_rect.min.y));
    let screen = |p: Point| pos2(canvas_rect.min.x + p.x as f32, canvas_rect.min.y + p.y as f32);
    // nothing lands under the search field or a panel floating over the map (carried photos, a moved pin, a
    // location's handle)
    let search_area = search::area(canvas_rect, &map_ui, if map_ui.show_filter_bar { FILTER_BAR_H } else { 0.0 });
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let over_search = pointer.is_some_and(|p| search_area.is_some_and(|r| r.contains(p)));
    let covered = over_search || !crate::docking::document_drop_target(ui, canvas_rect, pointer);
    let zone = if covered { Rect::NOTHING } else { drop_zone(canvas_rect, map_ui.show_filter_bar) };
    let vp = navigate(app, ui, &canvas_response, Viewport::new(center, zoom, w, h), (canvas_rect, zone, max_zoom), &mut map_ui);
    center = vp.center;
    zoom = vp.zoom;
    let carrying = app.ui.dragging_photos.is_some();

    follow_view_area(app, ui, &mut map_ui, center, zoom);

    let private_gate = draw_tiles(app, &painter, canvas_rect, (center, zoom), &map_ui);
    app.map_drawn.canvas = Some(canvas_rect);

    // Photos carried from the filmstrip: a pin with their count follows the pointer over the map;
    // a release there sets their position (overwriting one they had)
    let drop = drop_photos(app, ui, zone, |p| vp.to_lat_lon(local(p)));
    refresh_points(app);

    // 2. Cluster the pins of the view (world-anchored cells: panning never regroups them; a still view
    // reuses the last grouping)
    let started = web_time::Instant::now();
    let clusters = app.map_points.clusters(pins_shown(&map_ui), &vp);
    app.map_drawn.cluster_ms = started.elapsed().as_secs_f64() * 1e3;
    app.map_drawn.with_gps = app.map_points.points.len();
    app.map_drawn.without_gps = app.map_points.without;

    // 3. Render Clusters and Markers
    let PinInput { clicked, double_clicked_photo, zoom_target, hovered, hovered_at, focused, card_step, .. } =
        draw_pins(app, ui, &painter, &clusters, (canvas_rect, &canvas_response), &map_ui);
    if let Some((target, next_z)) = zoom_target {
        center = target;
        zoom = next_z.min(max_zoom);
    }
    if let Some((ids, m)) = clicked {
        select_pin(app, ui, &ids, m, &mut map_ui);
    }
    if let Some(id) = double_clicked_photo {
        let _ = app.run("library.select", json!({"ids": [id.0]}));
        app.ui.view = ViewMode::Detail;
    }
    pin_menu(app, &canvas_response, &clusters, (local, |p: Pos2| vp.to_lat_lon(local(p))), &mut map_ui);
    if let Some(d) = map_ui.pin_drag {
        app.map_drawn.moving = Some((d.id, d.at));
        render_single_pin(&painter, &t, d.at, app.session.selection.contains(PhotoId(d.id)), true);
    }

    // 4. Render Active Pin Loupe Popover Card
    let mut loupe_shown = None;
    if let Some(active_id) = map_ui.active_pin_photo {
        let pin_coord = app.session.catalog.photo(active_id).and_then(|ph| lightcraft_engine::map::from_gps(ph.meta.gps));
        if let Some(coord) = pin_coord {
            let pin_pos = screen(vp.to_screen(coord));
            // a focused group shows its card instead (Shift+arrows step it)
            let group_card = focused.as_ref().is_some_and(|(ids, _)| ids.len() > 1 && ids.contains(&active_id.0));
            // …and so does a card kept open for the pin (the pointer moved from the pin onto it): the loupe
            // would be under it, with a live button
            // (a card shown only for the pin's keyboard focus is not: the loupe takes its place)
            let pointer = ui.input(|i| i.pointer.hover_pos());
            let kept_card =
                map_ui.hover_card.as_ref().is_some_and(|c| c.ids.contains(&active_id.0) && (c.held || pointer.is_some_and(|p| c.keep.contains(p))));
            if canvas_rect.contains(pin_pos) && hovered.is_none() && map_ui.pin_drag.is_none() && !group_card && !kept_card {
                render_loupe_popover(app, ui, pin_pos, active_id, &mut map_ui);
                loupe_shown = Some(active_id.0);
            }
        }
    }

    // 4.5. The saved locations in view (the active one with its handles) and the track log, under
    // the pins
    locations::draw(app, &painter, canvas_rect, &vp, &map_ui);
    tracks::draw(app, &painter, &t, canvas_rect, &vp);
    if let Some(r) = map_ui.zoom_rect {
        painter.rect_filled(r, 0.0, t.map_edge_hover.gamma_multiply(0.11));
        painter.rect_stroke(r, 0.0, Stroke::new(1.5, t.map_edge_hover), egui::StrokeKind::Inside);
    }

    let hidden = carrying || map_ui.pin_drag.is_some();
    show_hover_card(
        app,
        ui,
        (&t, canvas_rect),
        &mut map_ui,
        HoverInput { hovered: hovered.clone(), hovered_at, focused, loupe_shown, card_step, hidden },
    );
    app.map_drawn.hovered = hovered;
    app.map_drawn.strip_hover = strip_pulse(app, &map_ui, canvas_rect);
    if let Some((_, at)) = app.map_drawn.strip_hover {
        strip_hover_ring(ui, &painter, at, t.map_edge_hover);
    }
    if let Some(h) = &map_ui.search_pin {
        let at = screen(vp.to_screen(LatLon { lat: h.lat, lon: h.lon }));
        if canvas_rect.contains(at) {
            search::draw_pin(&painter, &t, at);
            search::describe_pin(ui, at, h);
            app.map_drawn.search_pin = Some(at);
        }
    }

    if let Some((n, at, _)) = drop {
        drop_indicator(&painter, &t, at, n);
    }
    app.map_drawn.drop = drop;

    map_notes(app, ui, canvas_rect, &map_ui);
    if let Some(gate) = private_gate {
        private_view_note(ui, canvas_rect, gate, &mut map_ui);
    }

    // 5. Top Location Filter Bar & Breadcrumb
    if map_ui.show_filter_bar {
        render_top_filter_bar(app, ui, canvas_rect, &mut map_ui, center);
    }
    // the search field, under the filter bar; the place picked is shown from the next frame
    let bar = if map_ui.show_filter_bar { FILTER_BAR_H } else { 0.0 };
    if let Some(hit) = search::field(app, ui, canvas_rect, &mut map_ui, bar) {
        search::go_to(&mut map_ui, hit, max_zoom);
        app.map_drawn.search_pin = None;
        center = LatLon { lat: map_ui.center_lat, lon: map_ui.center_lon };
        zoom = map_ui.zoom;
        ui.ctx().request_repaint();
    }

    // 6. Bottom Map Toolbar (Style dropdown, Fit, Zoom slider, Lock button, Scale & Attribution)
    let fit_now = render_bottom_toolbar(app, ui, canvas_rect, &mut map_ui, &mut zoom);

    // 7. Map Legend Overlay
    if map_ui.legend_open {
        render_legend_overlay(ui, canvas_rect, &mut map_ui);
    }

    // 8. Left Navigator Mini-Map and Saved Locations Panel
    if shows_navigator {
        render_left_navigator(app, ui, (rect, canvas_rect), (left_w, navigator_h), &mut center, &mut zoom, &mut map_ui);
    }

    // Update persistent state
    map_ui.center_lat = center.lat;
    map_ui.center_lon = center.lon;
    map_ui.zoom = zoom;
    app.ui.map = map_ui;
    end_frame(app, fit_now);
}

/// What the pins and the keyboard told the hover card this frame.
struct HoverInput {
    /// The pin under the pointer (its photos), and where that copy of it is drawn.
    hovered: Option<Vec<u64>>,
    hovered_at: Option<Pos2>,
    /// The pin with the keyboard focus, and where that copy is drawn.
    focused: Option<(Vec<u64>, Pos2)>,
    /// The photo whose loupe is drawn (a focused pin's card isn't then: the loupe shows it).
    loupe_shown: Option<u64>,
    /// Shift+← / Shift+→ on the focused group: -1, 0 or 1.
    card_step: i64,
    /// Photos are carried over the map, or a pin is moved.
    hidden: bool,
}

/// The hover card of the frame: the hovered pin's thumbnail, else the focused one's (not while something is
/// carried); it stays while the pointer is on it, so a cluster's photos can be stepped through. Drawn over the
/// pins, and stored in `map_ui`.
fn show_hover_card(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    (t, canvas_rect): (&Tokens, Rect),
    map_ui: &mut crate::state::MapUi,
    input: HoverInput,
) {
    let HoverInput { hovered, hovered_at, focused, loupe_shown, card_step, hidden } = input;
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let focused_ids = focused.as_ref().map(|(ids, _)| ids.clone());
    // (the focused one's not when its loupe is drawn: the card already shows it)
    let focused = focused.filter(|(ids, _)| loupe_shown.is_none_or(|a| !ids.contains(&a)));
    // the pointer's pin (the copy under the pointer, not the first drawn), then a card held or kept
    // under the pointer, then the keyboard focus's copy (where it is: the world repeats at low zoom)
    let (pointer_card, focus_card) = (hovered.clone().zip(hovered_at), focused);
    // kept only while its pin is still drawn (pins hidden, or the photos' GPS removed: it closes), where it is now
    let kept = map_ui
        .hover_card
        .as_ref()
        .filter(|c| c.held || pointer.is_some_and(|p| c.keep.contains(p)))
        .and_then(|c| card_pin(&app.map_drawn.pins, c, canvas_rect));
    // Shift+arrows on a focused group show and step its card, over the pointer's or a held one
    let stepped = focus_card.clone().filter(|_| card_step != 0);
    // carried photos or a moved pin hide the card (`hidden`; a held one comes back when they are let go)
    let had_card = map_ui.hover_card.is_some();
    let held_card = map_ui.hover_card.clone().filter(|c| c.held && hidden);
    // the part of the map the filter bar and the toolbar leave free: the card goes above its pin there, or below
    let free = card_free(canvas_rect, map_ui.show_filter_bar);
    map_ui.hover_card = match stepped.or(pointer_card).or(kept).or(focus_card).filter(|_| !hidden) {
        Some((ids, at)) => {
            // Shift+arrows step the focused group's own card (wrapping), not another pin's
            let own = focused_ids.as_ref() == Some(&ids);
            let (index, held) = card_start(map_ui, &ids, own);
            let n = i64::try_from(ids.len()).unwrap_or(1).max(1);
            let index = usize::try_from((i64::try_from(index).unwrap_or(0) + if own { card_step } else { 0 }).rem_euclid(n)).unwrap_or(0);
            let drawn = index;
            let (next, keep) = hover_thumbnail(app, ui, t, (at, free), &ids, index);
            if own {
                map_ui.focus_card = Some((ids.clone(), next));
            }
            // a screen reader hears which of the focused group's photos the card shows (the one drawn:
            // a card button's click shows the next one from the next frame)
            if own && ids.len() > 1 {
                let shown = crate::i18n::tr_format!("{n} of {count}", n = drawn + 1, count = ids.len());
                ui.ctx().accesskit_node_builder(pin_focus_id(ids[0]), |node| node.set_value(shown));
            }
            // reported with the photo drawn; a click's photo waits for the next frame
            Some(HoverCard { ids, index: drawn, next: (next != drawn).then_some(next), at, keep, held })
        }
        None => held_card,
    };
    // the card closed: the loupe it was hiding comes back at once (no event may follow to draw it)
    if had_card && map_ui.hover_card.is_none() {
        ui.ctx().request_repaint();
    }
}

/// After the frame's map state is stored: the toolbar's Fit, a track fit asked for while the map
/// was hidden, and the location filter.
fn end_frame(app: &mut LightcraftApp, fit_now: bool) {
    if fit_now {
        fit(app);
        apply_view_area(app);
    }
    if std::mem::take(&mut app.map_tracks.fit_pending) {
        tracks::fit(app);
    }
    sync_location_filter(app);
}

/// The pointer on the map canvas: a drag that starts on a single photo's pin moves it (unless
/// markers are locked) and lands it where it is let go (outside `zone`: nothing changes); any
/// other drag (the empty map, a cluster) pans; the wheel zooms around the pointer and a
/// double-click on the empty map zooms in. Returns the view after them.
fn navigate(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    canvas_response: &egui::Response,
    mut vp: Viewport,
    (canvas_rect, zone, max_zoom): (Rect, Rect, f64),
    map_ui: &mut crate::state::MapUi,
) -> Viewport {
    let (w, h) = (vp.width, vp.height);
    let local = |p: Pos2| Point::new(f64::from(p.x - canvas_rect.min.x), f64::from(p.y - canvas_rect.min.y));
    let screen = |p: Point| pos2(canvas_rect.min.x + p.x as f32, canvas_rect.min.y + p.y as f32);
    let carrying = app.ui.dragging_photos.is_some();
    // the active saved location's handles come first; then a drag that starts on a single photo's
    // pin moves it (unless markers are locked); any other drag (the empty map, a cluster) pans
    let busy = drag_location(app, ui, canvas_response, &vp, (canvas_rect, zone), map_ui);
    let pins = shown_points(&app.map_points.points, map_ui);
    // a pin no longer drawn (Hide Pins, the Untagged filter) isn't moved: its drag is dropped and pans
    if map_ui.pin_drag.is_some_and(|d| !pins.iter().any(|p| p.id == d.id)) {
        map_ui.pin_drag = None;
    }
    // the pins as they were before this frame's navigation, looked up only for an event that hit-tests them
    // (the last frame's grouping when the view is unchanged; drawing keeps the one it finds)
    let start = vp;
    let (points, shown) = (&app.map_points, pins_shown(map_ui));
    let before = || points.clusters(shown, &start);
    if canvas_response.drag_started() {
        map_ui.pin_drag = None;
        map_ui.zoom_box = None;
        // Alt-drag draws a box the map zooms to (never over a saved location's handle, or with photos carried)
        if ui.input(|i| i.modifiers.alt) && !busy && !carrying {
            map_ui.zoom_box = ui.input(|i| i.pointer.press_origin());
        } else if !map_ui.locked
            && !busy
            && !carrying
            && let Some(origin) = ui.input(|i| i.pointer.press_origin()).filter(|o| !on_open_card(map_ui, carrying, *o))
            && let Some(c) = pin_at(&before(), local(origin))
            && let [id] = c.ids[..]
        {
            let at = screen(c.center);
            map_ui.pin_drag = Some(PinDrag { id, grab: at - origin, at });
        }
    } else if !canvas_response.dragged() && !canvas_response.drag_stopped() {
        map_ui.pin_drag = None;
    }
    let pointer = ui.input(|i| i.pointer.latest_pos());
    if let Some(d) = map_ui.pin_drag.as_mut()
        && let Some(p) = pointer
    {
        d.at = p + d.grab;
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    // the zoom box: its rectangle is drawn by show() over the tiles and pins, and zoomed to when let go
    map_ui.zoom_rect = None;
    if let Some(a) = map_ui.zoom_box {
        if let Some(p) = pointer {
            let r = Rect::from_two_pos(a, p).intersect(canvas_rect);
            map_ui.zoom_rect = Some(r);
            if canvas_response.drag_stopped() {
                let top = if map_ui.show_filter_bar { f64::from(FILTER_BAR_H) } else { 0.0 };
                vp = zoomed_to_box(vp, (local(r.min), local(r.max)), top, max_zoom);
                map_ui.fitted = true;
            }
        }
        if !canvas_response.dragged() {
            map_ui.zoom_box = None;
        }
    }

    // Pan with mouse drag
    if canvas_response.dragged() && !canvas_response.drag_started() && map_ui.pin_drag.is_none() && map_ui.zoom_box.is_none() && !busy {
        let d = canvas_response.drag_delta();
        vp = vp.panned(f64::from(d.x), f64::from(d.y));
    }

    // Scroll wheel zoom anchored to cursor; a double-click on the empty map zooms in
    let on_pin = || pointer.is_some_and(|p| canvas_rect.contains(p) && pin_at(&before(), local(p)).is_some());
    // (the open hover card takes the wheel and the double-click)
    let on_card = pointer.is_some_and(|p| on_open_card(map_ui, carrying, p));
    if crate::panels::wheel_hovered(ui.ctx(), canvas_response) && !on_card {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        let delta_zoom = if canvas_response.double_clicked() && !on_pin() {
            1.0
        } else if scroll.abs() > 0.5 {
            f64::from(scroll) * 0.005
        } else {
            0.0
        };
        if delta_zoom != 0.0 {
            let new_zoom = (vp.zoom + delta_zoom).clamp(min_zoom(max_zoom), max_zoom);
            let anchor = pointer.filter(|p| canvas_rect.contains(*p)).map_or(Point::new(w / 2.0, h / 2.0), local);
            vp = vp.zoomed_around(anchor, new_zoom);
        }
    }

    // a moved pin lands where it is let go (outside the map: nothing changes)
    if canvas_response.drag_stopped()
        && let Some(d) = map_ui.pin_drag.take()
        && pointer.is_some_and(|p| zone.contains(p))
    {
        let to = vp.to_lat_lon(local(d.at));
        if let Err(e) = app.run("photo.setGps", json!({"ids": [d.id], "lat": to.lat, "lon": to.lon})) {
            app.toast(ui.ctx(), e);
        }
        refresh_points(app);
    }

    vp
}

/// The active saved location's handles: a drag that starts on one moves the centre or the radius
/// (unless markers are locked), saved when let go over the map. Returns whether such a drag is
/// under way (or ended this frame), so the map doesn't pan.
fn drag_location(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    resp: &egui::Response,
    vp: &Viewport,
    (canvas, zone): (Rect, Rect),
    m: &mut crate::state::MapUi,
) -> bool {
    if resp.drag_started() {
        m.location_drag = ui.input(|i| i.pointer.press_origin()).and_then(|o| locations::grab(app, m, vp, canvas.min, o));
    } else if !resp.dragged() && !resp.drag_stopped() {
        m.location_drag = None;
    }
    let pointer = ui.input(|i| i.pointer.latest_pos());
    if let Some(d) = m.location_drag.as_mut()
        && let Some(p) = pointer
    {
        d.at = p;
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if resp.drag_stopped()
        && let Some(d) = m.location_drag.take()
    {
        if pointer.is_some_and(|p| zone.contains(p)) {
            locations::drop_drag(app, ui.ctx(), &d, vp, canvas.min);
        }
        return true;
    }
    m.location_drag.is_some()
}

/// Height of the Info panel's map of a photo's place.
pub const MINI_HEIGHT: f32 = 160.0;
/// Zoom of the Info panel's map (or the source's max when lower).
pub const MINI_ZOOM: f64 = 14.0;

/// What the Info panel's map drew this frame (`map.state` → `miniMap`).
#[derive(Clone, Debug)]
pub struct MiniShown {
    pub photo: u64,
    pub center: LatLon,
    pub zoom: f64,
    pub rect: Rect,
    pub pin: Pos2,
    pub tiles: tiles::Drawn,
}

/// The Info panel's map of `photo`'s place `pos`: `width` × [`MINI_HEIGHT`], zoom 14 (or the
/// source's max), the photo's pin and the tile credit, from the same tile service and textures as
/// the Map view. It asks for only the tiles it shows (no ring), and only while it is on screen:
/// scrolled out of view, or with the Info panel closed, nothing is fetched for it. It doesn't pan;
/// a click opens the Map view centred there. Offline it stays grey with the pin and "Map tiles are
/// off". Ported in spirit from PR #804 (Jason Baldwin).
pub fn mini_map(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, pos: LatLon, width: f32) {
    let t = Tokens::get(ui.ctx());
    let w = if width.is_finite() { width.clamp(0.0, ui.available_width().max(0.0)) } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, MINI_HEIGHT), Sense::click());
    if w < 1.0 || !ui.is_rect_visible(rect) {
        return;
    }
    crate::widgets::register(ui, "info:miniMap", rect);
    let zoom = MINI_ZOOM.min(f64::from(app.session.map.effective_source().max_zoom()));
    let vp = Viewport::new(pos, zoom, f64::from(w), f64::from(MINI_HEIGHT));
    let painter = ui.painter_at(rect);
    let drawn = tiles::draw(&mut app.session, &painter, rect, vp.center, zoom, 0);
    // the pin (near the poles the map stops short of the photo's place: keep it on the map)
    let p = vp.to_screen(pos);
    let pin = keep_on_map(pos2(rect.min.x + p.x as f32, rect.min.y + p.y as f32), rect);
    render_single_pin(&painter, &t, pin, true, false);
    // the tile provider's credit, always visible (tile licences require it)
    let credit = app.session.map.attribution();
    if !credit.is_empty() {
        let g = painter.layout(credit, Tokens::role_ctx(painter.ctx(), TypeRole::Caption), t.map_credit_text, (w - 8.0).max(20.0));
        let r = Rect::from_min_size(pos2(rect.right() - g.size().x - 6.0, rect.bottom() - g.size().y - 4.0), g.size() + vec2(6.0, 4.0));
        painter.rect_filled(r, 2.0, t.map_credit_plate);
        painter.galley(r.min + vec2(3.0, 2.0), g, t.map_credit_text);
        crate::widgets::register(ui, "info:miniMapAttribution", r);
    }
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, t.button_border), StrokeKind::Inside);
    app.mini_map = Some(MiniShown { photo: photo.0, center: vp.center, zoom, rect, pin, tiles: drawn });
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.on_hover_text(crate::i18n::tr("Show in the Map view")).clicked() {
        let shown = app.run("view.map", json!({}));
        let centred = app.run("map.setView", json!({"lat": pos.lat, "lon": pos.lon, "zoom": zoom}));
        if let Err(e) = shown.and(centred) {
            app.toast(ui.ctx(), e);
        }
    }
}

/// `pin` kept 8 points inside `rect` (the centre of a map narrower than that, or of a non-finite
/// point). From PR #804's review fix: `f32::clamp` panics when min > max.
pub(crate) fn keep_on_map(pin: Pos2, rect: Rect) -> Pos2 {
    if !(pin.x.is_finite() && pin.y.is_finite()) {
        return rect.center();
    }
    let lo = (rect.min + vec2(8.0, 8.0)).min(rect.center());
    let hi = (rect.max - vec2(8.0, 8.0)).max(rect.center());
    pin.clamp(lo, hi)
}

/// Visible on Map follows the view once it rests (a pan or zoom doesn't refilter the filmstrip
/// every frame); before any area was applied, the view's applies at once.
fn follow_view_area(app: &LightcraftApp, ui: &egui::Ui, map_ui: &mut crate::state::MapUi, center: LatLon, zoom: f64) {
    if map_ui.filter != LocationFilter::VisibleOnMap {
        return;
    }
    let probe = crate::state::MapUi { center_lat: center.lat, center_lon: center.lon, zoom, ..map_ui.clone() };
    let Some(area) = view_area(&probe) else { return };
    let now = app.tick_now();
    let since = match map_ui.seen_area {
        Some((a, at)) if a == area => at,
        _ => {
            map_ui.seen_area = Some((area, now));
            now
        }
    };
    if map_ui.applied_area != Some(area) {
        let wait = AREA_SETTLE_S - (now - since);
        if map_ui.applied_area.is_none() || wait <= 0.0 {
            map_ui.applied_area = Some(area);
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait.clamp(0.001, AREA_SETTLE_S)));
        }
    }
}

/// The notes over the map: what Untagged shows (and what to do with it), and "N photos without GPS"
/// at the bottom left.
/// The private saved location the Map view is centred inside, when it wasn't asked to show it (Show Map): its
/// approval key (its id and centre, so another place under a reused id asks again) and its name. While there is
/// one the view fetches no tiles, so a place the person marked private isn't sent to a tile server unasked, as
/// for the Info panel's map. Panning the view out of the location, or approving it, ends it. While the saved
/// locations are incomplete ([`incomplete_note`]) the same holds anywhere, inside a private location too: one
/// Show Map answers both ([`tile_gate`]; that approval is `incomplete_shown`).
fn private_view_gate(app: &LightcraftApp, center: LatLon, m: &crate::state::MapUi) -> Option<TileGate<(u64, u64, u64)>> {
    let at = Some((center.lat, center.lon));
    let private = app
        .session
        .map
        .locations
        .list()
        .iter()
        .filter(|l| l.private && l.contains(at))
        .map(|l| ((l.id, l.lat.to_bits(), l.lon.to_bits()), l.name.clone()))
        .find(|(key, _)| !m.private_view_shown.contains(key))
        .map(|(key, name)| (key, crate::i18n::tr_format!("In private location “{name}”", name = name)));
    tile_gate(app, m, private)
}

/// What holds a map's tiles back: the private location's approval key (if one does), whether the
/// incomplete list does too, and what to say. One Show Map approves both.
pub(crate) type TileGate<K> = (Option<K>, bool, String);

/// The private location a map is in (its key and note) and, while the saved locations are incomplete,
/// that note too, so one Show Map answers both; `None`: nothing to ask.
pub(crate) fn tile_gate<K>(app: &LightcraftApp, m: &crate::state::MapUi, private: Option<(K, String)>) -> Option<TileGate<K>> {
    let incomplete = incomplete_note(app, m);
    let (key, note) = private.unzip();
    let text: Vec<String> = note.into_iter().chain(incomplete.clone()).collect();
    (!text.is_empty()).then(|| (key, incomplete.is_some(), text.join("\n")))
}

/// Tiles (the service is asked for the view plus one ring), unless the view is centred inside a private
/// saved location nobody asked to see, or the saved locations are incomplete ([`private_view_gate`],
/// returned): then none are fetched, as for the Info panel's map.
fn draw_tiles(
    app: &mut LightcraftApp,
    painter: &egui::Painter,
    canvas_rect: Rect,
    (center, zoom): (LatLon, f64),
    m: &crate::state::MapUi,
) -> Option<TileGate<(u64, u64, u64)>> {
    let gate = private_view_gate(app, center, m);
    if gate.is_some() {
        painter.rect_filled(canvas_rect, 0.0, crate::theme::Tokens::get(painter.ctx()).map_blank);
    } else {
        tiles::draw(&mut app.session, painter, canvas_rect, center, zoom, 1);
    }
    gate
}

/// While the saved locations are incomplete (entries of locations.json were left out, or it couldn't be
/// read), one left out may have been private, so no map fetches tiles until Show Map, as exports then leave
/// out every photo's location. What the maps say instead; `None` once complete or asked (`incomplete_shown`).
pub(crate) fn incomplete_note(app: &LightcraftApp, m: &crate::state::MapUi) -> Option<String> {
    if !app.session.map.locations.is_incomplete() || m.incomplete_shown {
        return None;
    }
    // a file that couldn't be read can't be kept as it is (map.locations.confirm refuses): reopening reads it
    let note = if app.session.locations_writable().is_err() {
        crate::i18n::tr("Saved locations couldn't be read, so a private location may be here. Make locations.json readable, then reopen the library.")
    } else {
        crate::i18n::tr(
            "Some saved locations couldn't be read, so a private location may be here. Check the saved locations, then choose Keep This List.",
        )
    };
    Some(note.to_string())
}

/// What the Map view says in place of its tiles while [`private_view_gate`] holds them back, with Show Map.
/// Show Map records the approval in `m`.
fn private_view_note(ui: &mut egui::Ui, canvas_rect: Rect, (key, incomplete, text): TileGate<(u64, u64, u64)>, m: &mut crate::state::MapUi) {
    let t = Tokens::get(ui.ctx());
    let galley = ui.painter().layout(text, Tokens::role(ui, TypeRole::Body), t.text, (canvas_rect.width() - 80.0).max(120.0));
    let button_h = 24.0;
    let size = vec2(galley.size().x.max(120.0) + 24.0, galley.size().y + button_h + 30.0);
    let card = Rect::from_center_size(canvas_rect.center(), size);
    ui.painter().rect_filled(card, 6.0, t.chrome);
    ui.painter().rect_stroke(card, 6.0, Stroke::new(1.0, t.divider), StrokeKind::Inside);
    let label_at = pos2(card.center().x - galley.size().x / 2.0, card.top() + 12.0);
    let label_bottom = label_at.y + galley.size().y;
    ui.painter().galley(label_at, galley, t.text);
    crate::widgets::register(ui, "map:privateNote", card);
    let below = Rect::from_min_max(pos2(card.left(), label_bottom + 6.0), card.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(below));
    if child.vertical_centered(|ui| crate::widgets::text_button(ui, "showPrivateMapView", crate::i18n::tr("Show Map"), false).clicked()).inner {
        if let Some(key) = key {
            m.private_view_shown.push(key);
        }
        m.incomplete_shown |= incomplete;
    }
}

fn map_notes(app: &LightcraftApp, ui: &egui::Ui, canvas_rect: Rect, map_ui: &crate::state::MapUi) {
    let t = Tokens::get(ui.ctx());
    // Untagged: what the filmstrip holds, and what to do with it
    if map_ui.filter == LocationFilter::Untagged && app.map_points.without > 0 {
        let text = crate::i18n::tr("Untagged: the filmstrip shows the photos without a location. Drag them onto the map to place them.");
        let g = ui.painter().layout(text.to_string(), Tokens::role(ui, TypeRole::Body), t.text, (canvas_rect.width() - 80.0).max(120.0));
        let top = canvas_rect.top() + if map_ui.show_filter_bar { FILTER_BAR_H + 12.0 } else { 12.0 };
        let r = Rect::from_center_size(pos2(canvas_rect.center().x, top + g.size().y / 2.0 + 6.0), g.size() + vec2(20.0, 12.0));
        ui.painter().rect_filled(r, 6.0, t.chrome);
        ui.painter().galley(r.min + vec2(10.0, 6.0), g, t.text);
        crate::widgets::register(ui, "map:untaggedNote", r);
    }

    // "N photos without GPS", bottom left over the map
    if app.map_points.without > 0 {
        let n = app.map_points.without;
        let text = if n == 1 { crate::i18n::tr("1 photo without GPS").to_string() } else { crate::i18n::tr_format!("{n} photos without GPS", n = n) };
        let at = pos2(canvas_rect.left() + 12.0, canvas_rect.bottom() - TOOLBAR_H - 10.0);
        let galley = ui.painter().layout_no_wrap(text, Tokens::role(ui, TypeRole::Label), t.text);
        let r = Rect::from_min_size(pos2(at.x, at.y - galley.size().y - 8.0), galley.size() + vec2(14.0, 8.0));
        ui.painter().rect_filled(r, 4.0, t.chrome);
        ui.painter().galley(r.min + vec2(7.0, 4.0), galley, t.text);
        crate::widgets::register(ui, "map:withoutGps", r);
    }
}

/// Where photos or a pin may be dropped: the map, less its filter bar and bottom toolbar.
fn drop_zone(canvas: Rect, filter_bar: bool) -> Rect {
    let top = if filter_bar { canvas.top() + FILTER_BAR_H } else { canvas.top() };
    Rect::from_min_max(pos2(canvas.left(), top), pos2(canvas.right(), (canvas.bottom() - TOOLBAR_H).max(top)))
}

/// The pins and clusters of `points` in `view`.
fn clusters_in(points: &[MapPoint], view: &Viewport) -> Vec<Cluster> {
    #[cfg(test)]
    CLUSTER_PASSES.with(|n| n.set(n.get() + 1));
    lightcraft_engine::map::cluster::cluster(points, view, CLUSTER_CELL)
}

#[cfg(test)]
thread_local! {
    /// Tests: how often this thread's map grouped its points.
    pub(crate) static CLUSTER_PASSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The pin or cluster under canvas point `p` (nearest first), as a click finds it.
fn pin_at(clusters: &[Cluster], p: Point) -> Option<&Cluster> {
    lightcraft_engine::map::cluster::hit(clusters, p, |_| PIN_HIT).and_then(|i| clusters.get(i))
}

/// What the pointer did to the pins this frame.
struct PinInput {
    /// A pin's photos (a cluster: all of them) and the click's modifiers.
    clicked: Option<(Vec<PhotoId>, egui::Modifiers)>,
    double_clicked_photo: Option<PhotoId>,
    /// A double-clicked cluster: zoom in on it.
    zoom_target: Option<(LatLon, f64)>,
    /// The photos of the pin under the pointer, and where that copy of it is drawn (the world repeats at low zoom).
    hovered: Option<Vec<u64>>,
    hovered_at: Option<Pos2>,
    /// The photos of the pin with the keyboard focus, and where that copy of it is drawn.
    focused: Option<(Vec<u64>, Pos2)>,
    /// An arrow key pressed on the focused pin: where it is and the direction.
    move_from: Option<(Pos2, egui::Vec2)>,
    /// Shift+← / Shift+→ on the focused group: step its hover card back (-1) or on (1).
    card_step: i64,
}

/// The egui id of the pin (or cluster) whose first photo is `first`: pins take the keyboard focus
/// (Tab reaches them, the arrow keys move between them), never the pointer, which the canvas keeps.
pub(crate) fn pin_focus_id(first: u64) -> egui::Id {
    egui::Id::unique(("map-pin", first))
}

/// What a screen reader says for a pin of `n` photos, `selected` of them selected.
fn pin_name(n: usize, selected: usize) -> String {
    match n {
        1 if selected > 0 => crate::i18n::tr("Photo pin, selected").to_string(),
        1 => crate::i18n::tr("Photo pin").to_string(),
        _ => crate::i18n::tr_format!("Group of {n} photos, {selected} selected", n = n, selected = selected),
    }
}

/// Draw the pins and clusters (selected ones highlighted, a cluster with its selected count),
/// record them for `map.state` and read their clicks. Hover and clicks come from the canvas's
/// response, not the raw pointer: a widget over the map (the toolbar, the filter bar, a pin's
/// card) takes the pointer, so a click on it never also lands on a pin beneath.
fn draw_pins(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    painter: &Painter,
    clusters: &[Cluster],
    (canvas, canvas_response): (Rect, &egui::Response),
    map_ui: &crate::state::MapUi,
) -> PinInput {
    // (a pin under the open hover card isn't hovered: the pointer is the card's)
    let carrying = app.ui.dragging_photos.is_some();
    let pointer = canvas_response.hover_pos().filter(|p| !on_open_card(map_ui, carrying, *p));
    let mut input = PinInput {
        clicked: None,
        double_clicked_photo: None,
        zoom_target: None,
        hovered: None,
        hovered_at: None,
        focused: None,
        move_from: None,
        card_step: 0,
    };
    let t = Tokens::get(ui.ctx());
    let accent = t.accent;
    // while photos are carried over the map, or a pin is moved, pins are not hovered or clicked
    let busy = app.ui.dragging_photos.is_some() || map_ui.pin_drag.is_some();
    let selected: HashSet<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
    let moving = map_ui.pin_drag.map(|d| d.id);
    let to_screen = |c: &Cluster| pos2(canvas.min.x + c.center.x as f32, canvas.min.y + c.center.y as f32);
    let local = pointer.filter(|p| canvas.contains(*p)).map(|p| Point::new(f64::from(p.x - canvas.min.x), f64::from(p.y - canvas.min.y)));
    let hovered = if busy { None } else { local.and_then(|p| lightcraft_engine::map::cluster::hit(clusters, p, |_| PIN_HIT)) };
    // the pins the keyboard reaches: on the canvas (clusters reach a cell past it), and one copy of
    // a pin the world repeats at low zoom (one focus id per pin)
    let mut focusable: Vec<(u64, Pos2)> = Vec::new();
    for (i, c) in clusters.iter().enumerate() {
        let at = to_screen(c);
        let n_selected = c.ids.iter().filter(|id| selected.contains(id)).count();
        app.map_drawn.pins.push(DrawnPin { ids: c.ids.clone(), selected: n_selected, at, pos: c.pos });
        if let Some(first) = c.ids.first() {
            crate::widgets::register(ui, format!("map:pin:{first}"), Rect::from_center_size(at, vec2(32.0, 32.0)));
        }
        let is_hovered = hovered == Some(i);
        // keyboard: focus, Return selects (Cmd/Ctrl+Return adds), as a click does
        if let Some(&first) = c.ids.first()
            && canvas.contains(at)
            && !focusable.iter().any(|(f, _)| *f == first)
        {
            focusable.push((first, at));
            let focus = ui.interact(
                Rect::from_center_size(pos2(at.x, at.y - 10.0), vec2(28.0, 28.0)),
                pin_focus_id(first),
                Sense::focusable_noninteractive(),
            );
            let name = pin_name(c.len(), n_selected);
            focus.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, n_selected > 0, &name));
            // a screen reader's Click selects the pin, as Return does
            ui.ctx().accesskit_node_builder(focus.id, |node| node.add_action(egui::accesskit::Action::Click));
            if !busy && ui.input(|inp| inp.has_accesskit_action_request(focus.id, egui::accesskit::Action::Click)) {
                input.clicked = Some((c.ids.iter().map(|id| PhotoId(*id)).collect(), egui::Modifiers::NONE));
            }
            if focus.has_focus() && !busy {
                // the app's shortcuts leave this pin its arrows, Return and Space
                crate::canvas_keys::mark_focused(ui.ctx(), focus.id);
                painter.circle_stroke(pos2(at.x, at.y - 12.0), 13.0, Stroke::new(2.0, accent));
                input.focused = Some((c.ids.clone(), at));
                // the arrow keys move between pins (not to whatever widget is nearest)
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        focus.id,
                        egui::EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: false },
                    );
                });
                // Shift+← / → step a group's hover card (first: a plain arrow also takes Shift+arrow); a single
                // pin has no card to step, so its Shift+arrow is left to move on as a plain arrow does
                if c.len() > 1 {
                    input.card_step = ui.input_mut(|inp| {
                        i64::from(inp.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowRight))
                            - i64::from(inp.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowLeft))
                    });
                }
                let arrow = ui.input_mut(|inp| {
                    [
                        (egui::Key::ArrowLeft, vec2(-1.0, 0.0)),
                        (egui::Key::ArrowRight, vec2(1.0, 0.0)),
                        (egui::Key::ArrowUp, vec2(0.0, -1.0)),
                        (egui::Key::ArrowDown, vec2(0.0, 1.0)),
                    ]
                    .into_iter()
                    .find(|(k, _)| inp.consume_key(egui::Modifiers::NONE, *k))
                    .map(|(_, d)| d)
                });
                if let Some(d) = arrow {
                    // egui may have picked a neighbour to focus from the same key: cancel that
                    ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                    input.move_from = Some((at, d));
                }
                let enter = ui.input_mut(|inp| {
                    let m = inp.modifiers;
                    (inp.consume_key(m, egui::Key::Enter) || inp.consume_key(egui::Modifiers::NONE, egui::Key::Space)).then_some(m)
                });
                if let Some(m) = enter {
                    input.clicked = Some((c.ids.iter().map(|id| PhotoId(*id)).collect(), m));
                }
            }
        }
        if let [id] = c.ids[..] {
            if moving == Some(id) {
                // the pin being moved: a faint mark where it was
                painter.circle_stroke(pos2(at.x, at.y - 12.0), 7.0, Stroke::new(1.5, t.map_edge_hover.gamma_multiply(0.5)));
                continue;
            }
            render_single_pin(painter, &t, at, n_selected > 0, is_hovered);
        } else {
            render_cluster_badge(painter, &t, at, c.len(), n_selected, is_hovered);
        }
        if !is_hovered {
            continue;
        }
        input.hovered = Some(c.ids.clone());
        input.hovered_at = Some(at);
        let movable = c.len() == 1 && !map_ui.locked;
        ui.ctx().set_cursor_icon(if movable { egui::CursorIcon::Grab } else { egui::CursorIcon::PointingHand });
        if canvas_response.double_clicked() {
            match c.ids[..] {
                [id] => input.double_clicked_photo = Some(PhotoId(id)),
                _ => input.zoom_target = Some((c.pos, app.ui.map.zoom.round() + 2.0)),
            }
        }
        if canvas_response.clicked() {
            input.clicked = Some((c.ids.iter().map(|id| PhotoId(*id)).collect(), ui.input(|i| i.modifiers)));
        }
    }
    // the nearest pin that way (straight ahead counts more than off to the side)
    if let Some((from, d)) = input.move_from {
        let next = focusable
            .iter()
            .filter_map(|&(first, at)| {
                let v = at - from;
                let ahead = v.x * d.x + v.y * d.y;
                let side = (v.x * d.y - v.y * d.x).abs();
                (ahead > 1.0).then_some((ahead + 2.0 * side, first))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, first)| first);
        if let Some(first) = next {
            ui.memory_mut(|m| m.request_focus(pin_focus_id(first)));
        }
    }
    input
}

/// The view that shows the box from `a` to `b` (canvas points) in the part of the map the filter
/// bar (`top` points of it) and the toolbar leave free, as Fit to Photos does: zoomed in by how many
/// times the box fits that part (never past `max_zoom`) and centred there. A box under 8 points a
/// side changes nothing.
fn zoomed_to_box(vp: Viewport, (a, b): (Point, Point), top: f64, max_zoom: f64) -> Viewport {
    let (bw, bh) = ((a.x - b.x).abs(), (a.y - b.y).abs());
    if bw < 8.0 || bh < 8.0 {
        return vp;
    }
    let free = (vp.height - top - f64::from(TOOLBAR_H)).max(1.0);
    let mid = vp.to_lat_lon(Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0));
    let zoom = (vp.zoom + (vp.width / bw).min(free / bh).log2()).clamp(min_zoom(max_zoom), max_zoom);
    // the box's middle shows in the free part's middle
    let at_mid = Viewport::new(mid, zoom, vp.width, vp.height);
    let center = at_mid.to_lat_lon(Point::new(vp.width / 2.0, vp.height - (top + free / 2.0)));
    Viewport::new(center, zoom, vp.width, vp.height)
}

/// With Lock Markers on, the selected photos that have no position yet (the GPS entries of the empty
/// map's menu place only those); `None` when markers aren't locked, so every selected photo is set.
pub(crate) fn gps_targets(app: &LightcraftApp, locked: bool) -> Option<Vec<u64>> {
    locked.then(|| {
        // (no selection: the active photo, as the command takes without the lock)
        app.session
            .selected()
            .iter()
            .filter(|id| app.session.catalog.photo(**id).is_some_and(|p| lightcraft_catalog::rules::valid_gps(p.meta.gps).is_none()))
            .map(|id| id.0)
            .collect()
    })
}

/// The map's right-click menu. On a pin: Copy Coordinates (a single photo's), Create Album… (an
/// album of the pin's photos, from the Create Album dialog) and Remove GPS Coordinates. On the empty
/// map: Add GPS Coordinates to Selected Photos and Paste Coordinates to Selected Photos, at the point
/// clicked (one undo step each, `photo.setGps`).
fn pin_menu(
    app: &mut LightcraftApp,
    resp: &egui::Response,
    clusters: &[Cluster],
    (local, to_lat_lon): (impl Fn(Pos2) -> Point, impl Fn(Pos2) -> LatLon),
    map_ui: &mut crate::state::MapUi,
) {
    // (a right-click on the open hover card isn't the map's)
    let carrying = app.ui.dragging_photos.is_some();
    if resp.secondary_clicked() && !resp.interact_pointer_pos().is_some_and(|p| on_open_card(map_ui, carrying, p)) {
        let at = resp.interact_pointer_pos();
        map_ui.menu_for = at.map(&local).and_then(|p| pin_at(clusters, p)).map(|c| c.ids.clone()).unwrap_or_default();
        map_ui.menu_at = at.map(&to_lat_lon).map(|c| (c.lat, c.lon));
    }
    let Some((lat, lon)) = map_ui.menu_at else { return };
    let ids = map_ui.menu_for.clone();
    // the selection, or the active photo when nothing is selected (what the commands fall back to)
    let selected = !app.session.selected().is_empty();
    let copied = map_ui.copied_gps;
    let mut chosen: Option<&'static str> = None;
    let open = resp.context_menu(|ui| {
        let mut entry = |ui: &mut egui::Ui, key: &'static str, label: &str, enabled: bool| {
            let b = ui.add_enabled(enabled, egui::Button::new(crate::i18n::tr(label)));
            crate::widgets::register(ui, format!("map:pinMenu:{key}"), b.rect);
            if b.clicked() {
                chosen = Some(key);
                ui.close();
            }
        };
        if ids.is_empty() {
            entry(ui, "addGps", "Add GPS Coordinates to Selected Photos", selected);
            entry(ui, "pasteCoordinates", "Paste Coordinates to Selected Photos", selected && copied.is_some());
        } else {
            entry(ui, "copyCoordinates", "Copy Coordinates", ids.len() == 1);
            entry(ui, "createAlbum", "Create Album…", true);
            ui.separator();
            let label = if ids.len() == 1 { "Remove GPS Coordinates" } else { "Remove GPS Coordinates of These Photos" };
            entry(ui, "removeGps", label, true);
        }
    });
    // Lock Markers: only the selected photos without a position are placed
    let targets = gps_targets(app, map_ui.locked);
    // (photos the catalog no longer has aren't counted as placed)
    let left_alone = if map_ui.locked {
        let placed = |id: &&lightcraft_catalog::PhotoId| {
            app.session.catalog.photo(**id).is_some_and(|p| lightcraft_catalog::rules::valid_gps(p.meta.gps).is_some())
        };
        app.session.selected().iter().filter(placed).count()
    } else {
        0
    };
    let r = match chosen {
        Some("addGps") => match &targets {
            None => app.run("photo.setGps", json!({"lat": lat, "lon": lon})),
            Some(placeable) if placeable.is_empty() => {
                Err(crate::i18n::tr("Every selected photo already has a position, and Lock Markers leaves those alone").to_string())
            }
            Some(placeable) => app.run("photo.setGps", json!({"ids": placeable, "lat": lat, "lon": lon})),
        },
        Some("pasteCoordinates") => match &targets {
            None => app.run("map.pasteCoordinates", json!({})),
            Some(placeable) if placeable.is_empty() => {
                Err(crate::i18n::tr("Every selected photo already has a position, and Lock Markers leaves those alone").to_string())
            }
            Some(placeable) => app.run("map.pasteCoordinates", json!({"ids": placeable})),
        },
        Some("copyCoordinates") => app.run("map.copyCoordinates", json!({"id": ids.first()})).inspect(|v| {
            // (the frame writes `map_ui` back over `app.ui.map`: keep it there too)
            map_ui.copied_gps = v["lat"].as_f64().zip(v["lon"].as_f64());
        }),
        Some("createAlbum") => app.run("dialog.newAlbum", json!({"includeSelected": true, "ids": ids})),
        Some("removeGps") => app.run("photo.removeGps", json!({"ids": ids})),
        _ => Ok(Value::Null),
    };
    if let Err(e) = r {
        app.toast(&resp.ctx, e);
    } else if left_alone > 0 && matches!(chosen, Some("addGps" | "pasteCoordinates")) {
        let told = if left_alone == 1 {
            crate::i18n::tr("1 selected photo already has a position and was left alone").to_string()
        } else {
            crate::i18n::tr_format!("{n} selected photos already have a position and were left alone", n = left_alone)
        };
        app.toast(&resp.ctx, told);
    }
    if chosen.is_some() || open.is_none() {
        map_ui.menu_for.clear();
        map_ui.menu_at = None;
    }
}

/// The part of the map the filter bar and the toolbar leave free (where a hover card is placed).
fn card_free(canvas_rect: Rect, filter_bar: bool) -> Rect {
    Rect::from_min_max(
        pos2(canvas_rect.left(), canvas_rect.top() + if filter_bar { FILTER_BAR_H } else { 0.0 }),
        pos2(canvas_rect.right(), canvas_rect.bottom() - TOOLBAR_H),
    )
}

/// Whether `p` is on the open hover card (as last frame drew it, unless `hidden`): the pointer is the card's
/// then, not the map's or a pin's under it.
fn on_open_card(map_ui: &crate::state::MapUi, hidden: bool, p: Pos2) -> bool {
    let Some(canvas) = map_ui.last_canvas.filter(|_| !hidden && map_ui.pin_drag.is_none()) else { return false };
    map_ui.hover_card.as_ref().is_some_and(|c| !c.ids.is_empty() && card_rect(c.at, card_free(canvas, map_ui.show_filter_bar)).contains(p))
}

/// Where the hover card of a pin drawn at `at` goes: above it, or below it when the room above is short
/// (the filter bar is over the top of the map), as long as the room below is there (`free`: the part of the
/// map the bars leave).
fn card_rect(at: Pos2, free: Rect) -> Rect {
    let size = vec2(124.0, 96.0);
    let above = Rect::from_center_size(pos2(at.x, at.y - 34.0 - 60.0), size);
    let below = Rect::from_min_size(pos2(at.x - size.x / 2.0, at.y + 22.0), size);
    if above.top() >= free.top() || below.bottom() > free.bottom() { above } else { below }
}

/// The hovered pin's photo number `index` as a thumbnail card next to it; a cluster's card says which
/// of its photos it shows ("2 of 7") and has buttons to the previous and next one. The card takes the
/// pointer over the map (a click, a double-click or the wheel on it isn't the map's, and a pin under it
/// isn't hovered). Returns the index after a button click and the area that keeps the card open.
fn hover_thumbnail(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, (at, free): (Pos2, Rect), ids: &[u64], index: usize) -> (usize, Rect) {
    let card = card_rect(at, free);
    let keep = card.union(Rect::from_center_size(at, vec2(24.0, 24.0)));
    let mut index = index.min(ids.len().saturating_sub(1));
    let Some(&shown) = ids.get(index) else { return (index, keep) };
    crate::panels::grid::request_thumb(app, PhotoId(shown), 256, 6);
    app.map_drawn.hover_photo = Some(shown);
    // over the map, under its buttons: registered before them, so a button is the one hit where they overlap
    // (clicks and drags, not focus: a drag that starts on the card doesn't pan the map, and Tab goes
    // past the card, since `Sense::click_and_drag()` would make it focusable; Shift+arrows step it)
    let on_card = ui.interact(card, egui::Id::unique("map-hover-card"), Sense::CLICK | Sense::DRAG);
    // a screen reader gets the card as a group named by what it shows, and a step (or another pin's
    // card) is read out through a live region
    let name = if ids.len() > 1 {
        crate::i18n::tr_format!("{n} of {count} photos at this pin", n = index + 1, count = ids.len())
    } else {
        crate::i18n::tr("Photo at this pin").to_string()
    };
    on_card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, &name));
    let says = ui.interact(card, egui::Id::unique("map-hover-card-says"), Sense::hover());
    says.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &name));
    crate::widgets::announce_live(&says);
    let p = ui.painter();
    p.rect_filled(card, 6.0, t.chrome);
    p.rect_stroke(card, 6.0, Stroke::new(1.0, t.divider), StrokeKind::Inside);
    let area = card.shrink(6.0);
    match app.renderer.thumb(PhotoId(shown)) {
        Some(tex) => {
            let [tw, th] = tex.size;
            let s = (area.width() / tw.max(1) as f32).min(area.height() / th.max(1) as f32);
            let r = Rect::from_center_size(area.center(), vec2(tw as f32 * s, th as f32 * s));
            p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            p.rect_filled(area, 2.0, t.skeleton);
        }
    }
    crate::widgets::register(ui, "map:hoverThumb", card);
    if ids.len() > 1 {
        let text = crate::i18n::tr_format!("{n} of {count}", n = index + 1, count = ids.len());
        // sized from the text (a three-digit count is wider than the usual pill), right-aligned on the card
        let g = p.layout_no_wrap(text, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.text);
        let w = (g.size().x + 12.0).max(54.0);
        let b = Rect::from_min_size(pos2(card.right() - 4.0 - w, card.top() + 4.0), vec2(w, 16.0));
        p.rect_filled(b, 8.0, t.map_selected_bubble);
        p.galley(b.center() - g.size() / 2.0, g, t.text);
        // over the card: the next frame shows the photo stepped to
        for (icon, key, step, x) in
            [(Icon::ChevronLeft, "prev", ids.len() - 1, card.left() + 4.0), (Icon::ChevronRight, "next", 1, card.right() - 24.0)]
        {
            let r = Rect::from_min_size(pos2(x, card.bottom() - 24.0), vec2(20.0, 20.0));
            let button_name = crate::i18n::tr(if key == "prev" { "Previous photo" } else { "Next photo" });
            let b = ui.interact(r, egui::Id::unique(("map-hover-step", key)), Sense::CLICK);
            b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, button_name));
            crate::widgets::register_response(format!("icon:map:hoverThumb:{key}"), r, &b);
            if b.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                ui.painter().rect_filled(r, 4.0, t.hover.gamma_multiply(0.7));
            }
            crate::icons::paint(ui.painter(), r.shrink(3.0), icon, if b.hovered() { t.text } else { t.icon });
            if b.clicked() {
                index = (index + step) % ids.len();
                ui.ctx().request_repaint();
            }
        }
    }
    (index, keep)
}

/// A click on a pin selects its photos (a cluster: all of them, the first active), so the
/// filmstrip shows them selected and scrolls to the active one; Cmd/Ctrl adds them instead.
fn select_pin(app: &mut LightcraftApp, ui: &egui::Ui, ids: &[PhotoId], m: egui::Modifiers, map_ui: &mut crate::state::MapUi) {
    let Some(&first) = ids.first() else { return };
    map_ui.active_pin_photo = Some(first);
    let mode = if m.command { "add" } else { "replace" };
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    if let Err(e) = app.run("library.select", json!({"ids": raw, "active": first.0, "mode": mode})) {
        app.toast(ui.ctx(), e);
    }
}

fn render_single_pin(p: &Painter, t: &Tokens, pos: Pos2, selected: bool, hovered: bool) {
    let pin_color = if selected { t.map_pin_selected } else { t.map_pin };
    let border_color = if hovered { t.map_edge_hover } else { t.map_edge };

    // Pin head circle
    let head_center = pos2(pos.x, pos.y - 12.0);
    p.circle_filled(head_center, 7.0, pin_color);
    p.circle_stroke(head_center, 7.0, Stroke::new(1.5, border_color));

    // Center dot
    p.circle_filled(head_center, 2.5, t.map_mark_text);

    // Pin point
    p.line_segment([pos2(pos.x, pos.y - 5.0), pos], Stroke::new(2.0, pin_color));
}

/// A cluster's badge: its photo count, yellow when some of them are selected, and then a small
/// bubble at its top right with how many are selected.
fn render_cluster_badge(p: &Painter, t: &Tokens, pos: Pos2, count: usize, selected_count: usize, hovered: bool) {
    let selected = selected_count > 0;
    let badge_color = if selected { t.map_pin_selected } else { t.map_badge };
    // (dark on the light yellow, white on the orange)
    let text_color = if selected { t.map_mark_text_on_light } else { t.map_mark_text };
    let border_stroke = Stroke::new(if hovered { 2.0 } else { 1.2 }, if hovered { t.map_edge_hover } else { t.map_edge });

    let label = count.to_string();
    let badge_w = (label.len() as f32 * 8.0 + 16.0).max(28.0);
    let badge_rect = Rect::from_center_size(pos, vec2(badge_w, 22.0));

    p.rect_filled(badge_rect, 11.0, badge_color);
    p.rect_stroke(badge_rect, 11.0, border_stroke, StrokeKind::Inside);
    p.text(pos, Align2::CENTER_CENTER, label, Tokens::role_ctx(p.ctx(), TypeRole::Label), text_color);
    if selected {
        let text = selected_count.to_string();
        let w = (text.len() as f32 * 6.5 + 8.0).max(16.0);
        let bubble = Rect::from_center_size(pos2(badge_rect.right() - 2.0, badge_rect.top() - 2.0), vec2(w, 16.0));
        p.rect_filled(bubble, 8.0, t.map_selected_bubble);
        p.rect_stroke(bubble, 8.0, Stroke::new(1.0, t.map_edge_hover), StrokeKind::Inside);
        p.text(bubble.center(), Align2::CENTER_CENTER, text, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.map_mark_text);
    }
}

/// Photos carried from the filmstrip over the map (`zone`: not over its filter bar or toolbar):
/// returns how many, the pointer and where they would land (`place`: the latitude stays inside
/// Web Mercator's ±85.05°, the longitude wraps), and on the release frame sets their position
/// there (`photo.setGps`, one undo step, overwriting a position they had).
fn drop_photos(app: &mut LightcraftApp, ui: &egui::Ui, zone: Rect, place: impl Fn(Pos2) -> LatLon) -> Option<(usize, Pos2, LatLon)> {
    let ids = app.ui.dragging_photos.clone()?;
    let at = ui.input(|i| i.pointer.latest_pos()).filter(|p| zone.contains(*p))?;
    let to = place(at);
    if ui.input(|i| i.pointer.primary_released()) {
        app.ui.dragging_photos = None;
        if let Err(e) = app.run("photo.setGps", json!({"ids": ids, "lat": to.lat, "lon": to.lon})) {
            app.toast(ui.ctx(), e);
        }
        return None;
    }
    let n = ids.len();
    let hint = if n == 1 {
        crate::i18n::tr("Set the location of this photo").to_string()
    } else {
        crate::i18n::tr_format!("Set the location of {n} photos", n = n)
    };
    crate::panels::grid::drag_hint(ui.ctx(), hint);
    Some((n, at, to))
}

/// Where carried photos would land: a pin at the point with the photo count, and a ring.
fn drop_indicator(p: &Painter, t: &Tokens, at: Pos2, n: usize) {
    p.circle_stroke(at, 20.0, Stroke::new(2.0, t.accent.gamma_multiply(0.8)));
    render_single_pin(p, t, at, true, true);
    if n > 1 {
        let text = if n > 9999 { format!("{}k", n / 1000) } else { n.to_string() };
        let w = (text.len() as f32 * 6.5 + 10.0).max(18.0);
        let bubble = Rect::from_center_size(pos2(at.x + 12.0, at.y - 22.0), vec2(w, 16.0));
        p.rect_filled(bubble, 8.0, t.accent);
        p.text(bubble.center(), Align2::CENTER_CENTER, text, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.map_mark_text);
    }
}

fn render_top_filter_bar(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, map_ui: &mut crate::state::MapUi, center: LatLon) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    let bar_rect = filter_bar_box(canvas);
    crate::widgets::register(ui, "map:filterBar", bar_rect);

    let bar_bg = t.chrome;
    ui.painter().rect_filled(bar_rect, 6.0, bar_bg);
    ui.painter().rect_stroke(bar_rect, 6.0, Stroke::new(1.0, t.button_border), StrokeKind::Inside);

    // counted from the photos before the location filter, for the view as drawn this frame
    let counts = {
        let saved = std::mem::replace(&mut app.ui.map, map_ui.clone());
        let s = location_state(app);
        app.ui.map = saved;
        s
    };
    let count = |k: &str| counts[k].as_u64().unwrap_or(0);
    let mut chosen = None;
    let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
    bar_ui.horizontal_centered(|ui| {
        ui.add_space(gap.item);
        ui.label(egui::RichText::new(crate::i18n::tr("Location Filter:")).strong().color(t.text));
        ui.add_space(gap.item);

        let filters = [
            (LocationFilter::VisibleOnMap, "Visible On Map", count("visible")),
            (LocationFilter::Tagged, "Tagged", count("tagged")),
            (LocationFilter::Untagged, "Untagged", count("untagged")),
            (LocationFilter::None, "None", count("all")),
        ];

        for (f, name, n) in filters {
            let active = map_ui.filter == f;
            let btn = ui.selectable_label(active, format!("{} ({n})", crate::i18n::tr(name)));
            crate::widgets::register(ui, format!("map:filter:{}", f.id()), btn.rect);
            if btn.clicked() && !active {
                chosen = Some(f);
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(gap.item);
            ui.label(egui::RichText::new(format!("{:.4}°, {:.4}°", center.lat, center.lon)).small().color(t.text_dim));
        });
    });
    if let Some(f) = chosen {
        let mut probe = crate::state::MapUi { center_lat: center.lat, center_lon: center.lon, ..map_ui.clone() };
        choose_location(&mut probe, f);
        map_ui.filter = probe.filter;
        map_ui.applied_area = probe.applied_area;
        map_ui.seen_area = None;
    }
}

/// What the bottom toolbar can show, (key, label), in its order: its end menu hides and shows each
/// (`map.toolbar`); the commands behind them work either way.
pub const TOOLBAR_ITEMS: [(&str, &str); 6] =
    [("style", "Map Style"), ("tracklog", "Tracklog"), ("fit", "Fit to Photos"), ("zoom", "Zoom"), ("pins", "Hide Pins"), ("lock", "Lock Markers")];

fn render_bottom_toolbar(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, map_ui: &mut crate::state::MapUi, zoom: &mut f64) -> bool {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let mut fit_clicked = false;
    let hidden = map_ui.toolbar_hidden.clone();
    let shown = |key: &str| !hidden.iter().any(|h| h == key);
    let t = Tokens::get(ui.ctx());
    let bar_h = 36.0;
    let bar_rect = Rect::from_min_max(pos2(canvas.left(), canvas.bottom() - bar_h), canvas.max);

    ui.painter().rect_filled(bar_rect, 0.0, t.chrome);
    ui.painter().line_segment([pos2(bar_rect.left(), bar_rect.top()), pos2(bar_rect.right(), bar_rect.top())], Stroke::new(1.0, t.button_border));

    let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
    bar_ui.horizontal_centered(|ui| {
        // first, so it stays reachable when the bar is wider than the map: what the bar shows
        ui.add_space(gap.item);
        // the navigator panel folds and unfolds as the Library's side panel does (its sidebar button)
        let nav = "Show/hide the Navigator and Saved Locations panel (O)";
        if crate::widgets::icon_button(ui, "map:navigator:toggle", Icon::Sidebar, vec2(24.0, 24.0), map_ui.navigator_open, true, nav).clicked() {
            map_ui.navigator_open = !map_ui.navigator_open;
        }
        let menu = crate::widgets::icon_button(ui, "map:toolbar", Icon::ChevronDown, vec2(20.0, 20.0), false, true, "Choose what the toolbar shows");
        egui::Popup::menu(&menu).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            for (key, label) in TOOLBAR_ITEMS {
                let mut on = shown(key);
                let r = ui.checkbox(&mut on, crate::i18n::tr(label));
                crate::widgets::register(ui, format!("map:toolbar:{key}"), r.rect);
                if r.clicked() {
                    set_toolbar_item(map_ui, key, on);
                }
            }
        });
        let current = app.session.map.effective_source();
        let max_zoom = f64::from(current.max_zoom());
        if shown("style") {
            ui.add_space(gap.section);
            ui.label(egui::RichText::new(crate::i18n::tr("Map Style:")).small().color(t.text_dim));
            // only the sources usable now: the Esri layers are not offered (docs/map.md)
            let offered = app.session.map.offered();
            let items: Vec<(usize, &str, &str)> = offered.iter().enumerate().map(|(i, p)| (i, p.label(), p.id())).collect();
            let picked = offered.iter().position(|p| *p == current).unwrap_or(usize::MAX);
            let chosen = crate::widgets::menu_dropdown(ui, "map:style", "Map Style", "", &items, picked)
                .and_then(|i| offered.get(i))
                .filter(|p| **p != current)
                .map(|p| p.id().to_string());
            if let Some(id) = chosen
                && let Err(e) = app.run("map.tileSource", json!({"id": id}))
            {
                app.ui.toast = Some((e, app.tick_now() + 6.0, None));
            }
        }
        if shown("tracklog") {
            ui.add_space(gap.section);
            // the menu's Recent Tracklogs (Clear, and on the web a load) change app.ui.map, which this
            // frame's map_ui overwrites at its end: run it on the frame's list and keep what it leaves
            app.ui.map.recent_tracks = map_ui.recent_tracks.clone();
            tracks::button(app, ui);
            map_ui.recent_tracks = app.ui.map.recent_tracks.clone();
        }
        if shown("fit") {
            ui.add_space(gap.item);
            let fit = ui.add(egui::Button::new(crate::i18n::tr("Fit to Photos")).frame_when_inactive(false));
            crate::widgets::register(ui, "map:fit", fit.rect);
            fit_clicked = fit.clicked();
        }
        if shown("zoom") {
            ui.add_space(gap.section);
            if ui.add(egui::Button::new("-").frame_when_inactive(false)).clicked() {
                *zoom = (*zoom - 1.0).max(min_zoom(max_zoom));
            }
            let slider = ui.add(egui::Slider::new(zoom, min_zoom(max_zoom)..=max_zoom).show_value(false));
            crate::widgets::register(ui, "map:zoom", slider.rect);
            if ui.add(egui::Button::new("+").frame_when_inactive(false)).clicked() {
                *zoom = (*zoom + 1.0).min(max_zoom);
            }
        }
        if shown("pins") {
            ui.add_space(gap.section);
            let pins_btn = ui.selectable_label(!map_ui.show_pins, crate::i18n::tr("Hide Pins"));
            crate::widgets::register(ui, "map:hidePins", pins_btn.rect);
            if pins_btn.on_hover_text(crate::i18n::tr("Hide the photo pins (H); saved locations and the track log stay")).clicked() {
                map_ui.show_pins = !map_ui.show_pins;
            }
        }
        if shown("lock") {
            ui.add_space(gap.item);
            let lock_btn = ui.selectable_label(map_ui.locked, crate::i18n::tr("Lock Markers"));
            crate::widgets::register(ui, "map:lockMarkers", lock_btn.rect);
            if lock_btn.on_hover_text(crate::i18n::tr("Pins can't be dragged to move photos")).clicked() {
                map_ui.locked = !map_ui.locked;
            }
        }
    });
    // the tile provider's credit, always visible at the map's bottom right, just above the toolbar
    // (tile licences require it; in its own place so a long credit never covers the toolbar's
    // buttons); an Esri layer's comes from its metadata once fetched
    let credit = app.session.map.attribution();
    if !credit.is_empty() {
        let p = ui.painter();
        let g = p.layout(credit, Tokens::role_ctx(p.ctx(), TypeRole::Caption), t.map_credit_text, (canvas.width() - 24.0).max(40.0));
        let r = Rect::from_min_size(pos2(canvas.right() - g.size().x - 8.0, bar_rect.top() - g.size().y - 6.0), g.size() + vec2(8.0, 4.0));
        p.rect_filled(r, 2.0, t.map_credit_plate);
        p.galley(r.min + vec2(4.0, 2.0), g, t.map_credit_text);
        crate::widgets::register(ui, "map:attribution", r);
    }
    fit_clicked
}

/// The legend's box: above the tile credit (which sits just above the toolbar and must stay visible).
fn legend_box(canvas: Rect) -> Rect {
    Rect::from_min_size(pos2(canvas.right() - 210.0, canvas.bottom() - TOOLBAR_H - 30.0 - 124.0), vec2(196.0, 124.0))
}

/// The pulsing ring over the pin of the photo hovered in the filmstrip; under Reduce motion a fixed
/// ring, drawn once.
fn strip_hover_ring(ui: &egui::Ui, painter: &Painter, at: Pos2, colour: Color32) {
    let still = crate::motion::reduced(ui.ctx());
    let pulse = if still { 0.0 } else { (ui.input(|i| i.time) * 6.0).sin() as f32 };
    painter.circle_stroke(pos2(at.x, at.y - 12.0), 13.0 + 3.0 * pulse, Stroke::new(2.0, colour));
    if !still {
        ui.ctx().request_repaint();
    }
}

/// The photo hovered in the filmstrip, and the pin (or cluster) copy whose pulse shows most: the world
/// repeats at low zoom, and a toolbar or the legend can cover an on-canvas copy. Takes the hover.
fn strip_pulse(app: &mut LightcraftApp, map_ui: &crate::state::MapUi, canvas: Rect) -> Option<(u64, Pos2)> {
    let mut covered = vec![Rect::from_min_max(pos2(canvas.left(), canvas.bottom() - TOOLBAR_H), canvas.max)];
    if map_ui.show_filter_bar {
        covered.push(filter_bar_box(canvas));
    }
    if map_ui.legend_open {
        covered.push(legend_box(canvas));
    }
    // the search field and its list are drawn over the pins too
    if let Some(r) = search::area(canvas, map_ui, if map_ui.show_filter_bar { FILTER_BAR_H } else { 0.0 }) {
        covered.push(r);
    }
    let id = app.film_hover.take()?;
    app.map_drawn
        .pins
        .iter()
        .filter(|p| p.ids.contains(&id))
        .map(|p| (id, p.at))
        .reduce(|a, b| if pulse_shown(b.1, canvas, &covered) > pulse_shown(a.1, canvas, &covered) { b } else { a })
}

/// The top filter bar's box.
fn filter_bar_box(canvas: Rect) -> Rect {
    Rect::from_min_size(pos2(canvas.left() + 16.0, canvas.top() + 14.0), vec2(canvas.width() - 32.0, 36.0))
}

/// How much of a pin's pulse (a box above its point, see the strip hover) a user can see: the
/// sample points of the box that are on the canvas and under no overlay.
pub(crate) fn pulse_shown(at: Pos2, canvas: Rect, covered: &[Rect]) -> f32 {
    const N: usize = 8;
    let pulse = Rect::from_center_size(pos2(at.x, at.y - 12.0), vec2(32.0, 32.0));
    let step = pulse.width() / N as f32;
    let mut shown = 0;
    for i in 0..N {
        for j in 0..N {
            let p = pos2(pulse.left() + (i as f32 + 0.5) * step, pulse.top() + (j as f32 + 0.5) * step);
            if canvas.contains(p) && !covered.iter().any(|c| c.contains(p)) {
                shown += 1;
            }
        }
    }
    shown as f32
}

fn render_legend_overlay(ui: &mut egui::Ui, canvas: Rect, _map_ui: &mut crate::state::MapUi) {
    let t = Tokens::get(ui.ctx());
    let legend_rect = legend_box(canvas);
    let p = ui.painter();

    p.rect_filled(legend_rect, 6.0, t.chrome);
    p.rect_stroke(legend_rect, 6.0, Stroke::new(1.0, t.divider), StrokeKind::Inside);

    let items = [(t.map_pin, "Unselected photo"), (t.map_pin_selected, "Selected photo"), (t.map_badge, "Group / cluster")];

    for (i, (color, text)) in items.iter().enumerate() {
        let y = legend_rect.top() + 20.0 + i as f32 * 28.0;
        p.circle_filled(pos2(legend_rect.left() + 20.0, y), 5.0, *color);
        p.text(pos2(legend_rect.left() + 34.0, y), Align2::LEFT_CENTER, crate::i18n::tr(text), Tokens::role(ui, TypeRole::Label), t.text);
    }
}

fn render_loupe_popover(app: &mut LightcraftApp, ui: &mut egui::Ui, pin_pos: Pos2, photo_id: PhotoId, map_ui: &mut crate::state::MapUi) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    let card_w = 230.0;
    let card_h = 100.0;
    let card_rect = Rect::from_min_size(pos2(pin_pos.x - card_w / 2.0, pin_pos.y - card_h - 18.0), vec2(card_w, card_h));

    let p = ui.painter();
    p.rect_filled(card_rect, 6.0, t.chrome);
    p.rect_stroke(card_rect, 6.0, Stroke::new(1.2, t.divider), StrokeKind::Inside);

    let Some(ph) = app.session.catalog.photo(photo_id) else { return };
    let mut card_ui = ui.new_child(egui::UiBuilder::new().max_rect(card_rect));

    card_ui.vertical(|ui| {
        ui.add_space(gap.stack);
        ui.horizontal(|ui| {
            ui.add_space(gap.item);
            ui.label(egui::RichText::new(&ph.file_name).strong().color(t.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(gap.item);
                if ui.add(egui::Button::new("X").frame_when_inactive(false)).clicked() {
                    map_ui.active_pin_photo = None;
                }
            });
        });

        ui.add_space(gap.row);
        if let Some(ref cap) = ph.captured {
            ui.horizontal(|ui| {
                ui.add_space(gap.item);
                ui.label(egui::RichText::new(cap).small().color(t.text_dim));
            });
        }

        ui.add_space(gap.stack);
        ui.horizontal(|ui| {
            ui.add_space(gap.item);
            if ui.button(crate::i18n::tr("Open in Detail")).clicked() {
                app.ui.view = ViewMode::Detail;
            }
        });
    });
}

/// `center` moved by `delta` screen pixels at `zoom` (longitude wraps, latitude stops at the map's edge).
fn moved_by(center: LatLon, delta: egui::Vec2, zoom: f64) -> LatLon {
    use lightcraft_engine::map::mercator::{from_world, to_world};
    let w = to_world(center, zoom);
    from_world(Point::new(w.x + f64::from(delta.x), w.y + f64::from(delta.y)), zoom)
}

fn render_left_navigator(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    rects: (Rect, Rect),
    nav_dims: (f32, f32),
    center: &mut LatLon,
    zoom: &mut f64,
    map_ui: &mut crate::state::MapUi,
) {
    let (rect, canvas_rect) = rects;
    let (left_w, nav_h) = nav_dims;
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let left_rect = Rect::from_min_size(rect.min, vec2(left_w, rect.height()));

    ui.painter().rect_filled(left_rect, 0.0, t.chrome);
    // its edge resizes it: a drag, or Left / Right with the edge focused (Tab)
    let edge = Rect::from_x_y_ranges(left_rect.right() - 3.0..=left_rect.right() + 3.0, left_rect.y_range());
    let handle = ui.interact(edge, egui::Id::unique("map:navigator:resize"), Sense::click_and_drag());
    crate::widgets::register_response("map:navigator:resize", edge, &handle);
    handle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Splitter, true, crate::i18n::tr("Navigator panel width")));
    let mut step = handle.drag_delta().x;
    if handle.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(handle.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        step += ui.input_mut(|i| {
            16.0 * (f32::from(i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight))
                - f32::from(i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)))
        });
    }
    // within the limits and leaving the map its least width, as the next frame lays it out; stored
    // only when the drawn width changes, so a wider stored one comes back when the window widens
    let resized = navigator_width(left_w + step, rect.width()).unwrap_or(left_w);
    if step != 0.0 && resized != left_w {
        map_ui.navigator_width = resized;
    }
    let edge_hot = handle.hovered() || handle.dragged() || handle.has_focus();
    if handle.hovered() || handle.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let edge_stroke = if edge_hot { Stroke::new(2.0, t.accent) } else { Stroke::new(1.0, t.button_border) };
    ui.painter().line_segment([pos2(left_rect.right(), left_rect.top()), pos2(left_rect.right(), left_rect.bottom())], edge_stroke);

    let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(left_rect));
    // nothing in the panel (a long location name) is drawn over the map
    panel_ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
    panel_ui.vertical(|ui| {
        // Navigator mini-map header
        ui.add_space(gap.item);
        ui.horizontal(|ui| {
            ui.add_space(gap.item);
            ui.label(egui::RichText::new(crate::i18n::tr("Navigator")).strong().color(t.text));
        });

        ui.add_space(gap.row);
        // the mini-map lines up with the header's title, inset by the same gap on both sides
        let mini_w = left_w - 2.0 * gap.item;
        let mini_rect = Rect::from_min_size(pos2(left_rect.left() + gap.item, ui.cursor().top()), vec2(mini_w, nav_h));
        let nav_resp = ui.allocate_rect(mini_rect, Sense::click_and_drag());

        let nav_max = f64::from(app.session.map.effective_source().max_zoom().saturating_sub(2).max(1));
        let nav_zoom = map_ui.navigator_zoom.clamp(1.0, nav_max);

        if nav_resp.dragged() {
            *center = moved_by(*center, nav_resp.drag_delta(), nav_zoom);
            ui.ctx().request_repaint();
        } else if nav_resp.clicked()
            && let Some(pos) = nav_resp.interact_pointer_pos()
        {
            *center = moved_by(*center, pos - mini_rect.center(), nav_zoom);
            ui.ctx().request_repaint();
        }

        if nav_resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.5 {
                map_ui.navigator_zoom = (map_ui.navigator_zoom + (scroll as f64 * 0.005)).clamp(1.0, nav_max);
                ui.ctx().request_repaint();
            }
        }

        let nav_painter = ui.painter().with_clip_rect(mini_rect);
        nav_painter.rect_filled(mini_rect, 4.0, t.inset);

        // Render overview map tiles (only what it shows: no ring)
        // (not while the view is inside a private location it wasn't asked to show: the same view)
        if private_view_gate(app, *center, map_ui).is_none() {
            tiles::draw(&mut app.session, &nav_painter, mini_rect, *center, nav_zoom, 0);
        }

        // Viewport rectangle showing the visible area on the main map
        let scale_diff = 2.0_f64.powf(nav_zoom - *zoom);
        let box_w = (canvas_rect.width() as f64 * scale_diff) as f32;
        let box_h = (canvas_rect.height() as f64 * scale_diff) as f32;
        let box_w_clamped = box_w.clamp(6.0, mini_rect.width() * 1.5);
        let box_h_clamped = box_h.clamp(6.0, mini_rect.height() * 1.5);
        let view_rect = Rect::from_center_size(mini_rect.center(), vec2(box_w_clamped, box_h_clamped));

        nav_painter.rect_filled(view_rect, 1.0, t.map_edge_hover.gamma_multiply(0.14));
        nav_painter.rect_stroke(view_rect, 1.0, Stroke::new(1.5, t.map_edge_hover), StrokeKind::Middle);
        nav_painter.circle_filled(mini_rect.center(), 2.0, t.map_pin_selected);

        // Frame
        ui.painter().rect_stroke(mini_rect, 4.0, Stroke::new(1.0, t.button_border), StrokeKind::Inside);

        ui.add_space(gap.section);
        // the saved locations above, the albums below (open: about half the space left), so the
        // source can change without leaving the map; only the space below the mini-map is shared,
        // and when it is short the saved locations give way first (down to none), never overlapping
        let rest = Rect::from_min_max(pos2(left_rect.left(), ui.cursor().top().min(left_rect.bottom())), left_rect.max);
        let albums_h = if map_ui.albums_open { (rest.height() * 0.45).max(ALBUMS_HEADER_H) } else { ALBUMS_HEADER_H };
        let albums_h = albums_h.min(rest.height());
        let (top, bottom) = rest.split_top_bottom_at_y(rest.bottom() - albums_h);
        let mut locations_ui = ui.new_child(egui::UiBuilder::new().max_rect(top).layout(egui::Layout::top_down(egui::Align::Min)));
        locations::list(app, &mut locations_ui, map_ui, center, zoom);
        let mut albums_ui = ui.new_child(egui::UiBuilder::new().max_rect(bottom).layout(egui::Layout::top_down(egui::Align::Min)));
        albums(app, &mut albums_ui, map_ui);
    });
}

/// Show or hide toolbar item `key` (one of [`TOOLBAR_ITEMS`]).
fn set_toolbar_item(m: &mut crate::state::MapUi, key: &str, on: bool) {
    m.toolbar_hidden.retain(|h| h != key);
    if !on {
        m.toolbar_hidden.push(key.to_string());
    }
}

/// Height of the Map view's Albums header.
const ALBUMS_HEADER_H: f32 = 28.0;

/// The Map view's Albums section (opened and closed with its header, saved): the sidebar's album
/// tree, so another album's photos become the pins. With the sidebar closed it also does what the
/// sidebar does for its list: it follows an album drag, scrolls while one is held near its edge, offers the
/// top level as a drop target and opens the folders down to an album just made.
fn albums(app: &mut LightcraftApp, ui: &mut egui::Ui, map_ui: &mut crate::state::MapUi) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    use crate::panels::left;
    let t = Tokens::get(ui.ctx());
    // (with the sidebar drawn, it adopts the drag and takes the reveal: its list is the one that shows them)
    let sidebar = app.ui.left_panel;
    if !sidebar {
        left::adopt_drags(app, ui);
    }
    let reveal = if sidebar { None } else { app.ui.reveal_album.take() };
    if reveal.is_some() {
        map_ui.albums_open = true;
    }
    ui.painter().line_segment([ui.max_rect().left_top(), ui.max_rect().right_top()], Stroke::new(1.0, t.button_border));
    ui.add_space(gap.stack);
    let header = ui.horizontal(|ui| {
        ui.add_space(gap.stack);
        let open = map_ui.albums_open;
        let name = crate::i18n::tr("Albums");
        let toggle = crate::widgets::icon_button(
            ui,
            "map:albums:toggle",
            if open { Icon::ChevronDown } else { Icon::ChevronRight },
            vec2(16.0, 16.0),
            false,
            true,
            &left::disclosure_name(open, name),
        );
        // (the label toggles too, with the pointer; the button is the header's one stop for the keyboard)
        let label = ui.add(egui::Label::new(egui::RichText::new(name).strong().color(Tokens::get(ui.ctx()).text)).sense(Sense::CLICK));
        if toggle.clicked() || label.clicked() {
            map_ui.albums_open = !open;
        }
    });
    if map_ui.albums_open {
        egui::ScrollArea::vertical().id_salt("map-albums").show(ui, |ui| {
            left::drag_auto_scroll(app, ui);
            // the rows' counts sit at this list's edge, not the Library sidebar's
            let right = ui.clip_rect().right();
            left::with_visible_right(ui, right, |ui| left::albums_rows(app, ui, reveal, "map-albums"));
        });
    }
    left::top_level_drop_target(app, ui, header.response.rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use crate::headless::HeadlessView;

    /// The Navigator moves its centre a tile's worth of pixels per tile: at zoom 1 the world is two
    /// tiles wide, so half a tile east is a quarter turn; it wraps across 180° and stops at the poles.
    #[test]
    fn navigator_moves_the_centre_by_screen_pixels() {
        let at = |lat, lon| LatLon { lat, lon };
        let east = moved_by(at(0.0, 0.0), vec2(128.0, 0.0), 1.0);
        assert!((east.lon - 90.0).abs() < 1e-9 && east.lat.abs() < 1e-9, "{east:?}");
        // zoom 0: one 256-pixel tile is the whole 360°, so 20° east of 170° is −170°
        let across = moved_by(at(0.0, 170.0), vec2(256.0 / 18.0, 0.0), 0.0);
        assert!((across.lon + 170.0).abs() < 1e-6, "{across:?}");
        let north = moved_by(at(80.0, 0.0), vec2(0.0, -10_000.0), 2.0);
        assert!(north.lat > 85.0 && north.lat <= 85.06, "{north:?}");
    }

    /// The navigator panel's width stays within its limits and always leaves the map its least
    /// width; a view with no room for its least width leaves it out.
    #[test]
    fn the_navigator_width_is_clamped_and_leaves_the_map_room() {
        for asked in [0.0, 300.0, 10_000.0, f32::NAN, f32::NEG_INFINITY] {
            for room in [500.0, 900.0, 3000.0] {
                let w = navigator_width(asked, room).expect("room for the panel");
                assert!((NAVIGATOR_WIDTH.min..=NAVIGATOR_WIDTH.max).contains(&w), "{asked} in {room}: {w}");
                assert!(room - w >= MIN_MAP_W, "{asked} in {room}: the map keeps its least width beside {w}");
            }
        }
        assert!(navigator_width(300.0, NAVIGATOR_WIDTH.min + MIN_MAP_W - 1.0).is_none(), "too narrow: no panel");
    }

    /// Rating a photo rebuilds the list of points, but the photos are where they were: the photos
    /// each saved location holds aren't found again (a recount over every point and location).
    /// A photo moved: they are.
    #[test]
    fn a_rating_keeps_the_saved_locations_counts_and_a_move_drops_them() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        let ids: Vec<u64> = app.session.visible().iter().map(|p| p.0).collect();
        app.session.execute("photo.setGps", &json!({"ids": &ids[..2], "lat": 48.86, "lon": 2.33})).unwrap();
        refresh_points(&mut app);
        app.map_points.inside = Some(((7, 0), std::collections::HashMap::new()));
        app.session.execute("photo.rate", &json!({"ids": [ids[0]], "rating": 4})).unwrap();
        refresh_points(&mut app);
        assert!(app.map_points.inside.is_some(), "a rating: the counts stay");
        app.session.execute("photo.setGps", &json!({"ids": [ids[0]], "lat": 40.0, "lon": 2.33})).unwrap();
        refresh_points(&mut app);
        assert!(app.map_points.inside.is_none(), "a move: counted again");
    }

    #[test]
    fn headless_map_view_renders_cleanly() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        app.ui.view = ViewMode::Map;

        let mut view = HeadlessView::new();
        let raw = HeadlessView::raw_input(vec2(1000.0, 700.0), 1.0, 0.0, vec![]);
        view.run(raw, |ui| {
            show(&mut app, ui);
        });

        assert_eq!(app.ui.view, ViewMode::Map);
        assert_eq!(app.session.map.effective_source(), lightcraft_engine::map::TileSource::Osm);
    }

    #[test]
    fn continuous_zoom_and_pan_preserves_coordinates() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        app.ui.view = ViewMode::Map;
        app.ui.map.center_lat = 45.57;
        app.ui.map.center_lon = -73.2;
        app.ui.map.zoom = 10.35;

        let mut view = HeadlessView::new();
        let mut raw = HeadlessView::raw_input(vec2(1000.0, 700.0), 1.0, 0.0, vec![]);
        raw.events.push(egui::Event::PointerMoved(pos2(500.0, 350.0)));
        raw.events.push(egui::Event::PointerButton {
            pos: pos2(500.0, 350.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        raw.events.push(egui::Event::PointerMoved(pos2(550.0, 370.0)));

        view.run(raw, |ui| {
            show(&mut app, ui);
        });

        assert!(app.ui.map.center_lat.is_finite());
        assert!(app.ui.map.center_lon.is_finite());
        assert!((app.ui.map.center_lat - 45.57).abs() < 1.0);
        assert!((app.ui.map.center_lon - (-73.2)).abs() < 1.0);
    }

    #[test]
    fn navigator_zoom_is_independent_from_map_zoom() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        app.ui.view = ViewMode::Map;
        app.ui.map.zoom = 14.0;
        app.ui.map.navigator_zoom = 3.0;

        let mut view = HeadlessView::new();
        let raw = HeadlessView::raw_input(vec2(1000.0, 700.0), 1.0, 0.0, vec![]);
        view.run(raw, |ui| {
            show(&mut app, ui);
        });

        assert_eq!(app.ui.map.zoom, 14.0);
        assert_eq!(app.ui.map.navigator_zoom, 3.0);
    }

    /// A custom source may stop at zoom 0 (`maxZoom: 0` is accepted): drawing the map, the zoom
    /// commands, `map.setView` and Fit to Photos keep the view at 0 instead of panicking in `clamp`.
    #[test]
    fn a_source_with_no_zoom_past_zero_draws_and_zooms() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        app.session
            .execute(
                "map.tileSource",
                &json!({"id": "world", "urlTemplate": "https://tiles.test/{z}/{x}/{y}.png", "attribution": "© Test", "maxZoom": 0}),
            )
            .unwrap();
        app.ui.view = ViewMode::Map;
        app.ui.map.zoom = 5.0;
        let mut view = HeadlessView::new();
        let raw = HeadlessView::raw_input(vec2(1000.0, 700.0), 1.0, 0.0, vec![]);
        view.run(raw, |ui| show(&mut app, ui));
        for (id, p) in [("map.zoomIn", json!({})), ("map.zoomOut", json!({})), ("map.setView", json!({"zoom": 3})), ("map.fit", json!({}))] {
            command(&mut app, id, &p).unwrap().unwrap();
            assert_eq!(app.ui.map.zoom, 0.0, "{id}");
        }
    }

    /// A transport that serves a flat 256 × 256 PNG for every tile and records the URLs (never
    /// the internet).
    struct FakeTiles {
        urls: std::sync::Mutex<Vec<String>>,
        png: Vec<u8>,
        /// While set, requests wait, so a draw can't see a tile that arrives during it.
        hold: std::sync::atomic::AtomicBool,
    }

    impl lightcraft_engine::map::Transport for FakeTiles {
        fn get(
            &self,
            url: &str,
            _headers: &[(&'static str, String)],
            _max: usize,
            cancel: &std::sync::atomic::AtomicBool,
        ) -> Result<lightcraft_engine::map::HttpResponse, lightcraft_engine::map::TransportError> {
            while self.hold.load(std::sync::atomic::Ordering::Acquire) && !cancel.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            self.urls.lock().unwrap().push(url.to_string());
            Ok(lightcraft_engine::map::HttpResponse { status: 200, headers: vec![], body: self.png.clone() })
        }
    }

    fn fake_tiles() -> std::sync::Arc<FakeTiles> {
        use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, encode_png};
        let data: Vec<u8> = (0..256 * 256).flat_map(|_| [10u8, 120, 200, 255]).collect();
        let png = encode_png(&EncodeImage::new(256, 256, 4, Samples::U8(&data)), &EncodeMeta::default()).unwrap();
        std::sync::Arc::new(FakeTiles { urls: std::sync::Mutex::new(Vec::new()), png, hold: std::sync::atomic::AtomicBool::new(false) })
    }

    /// A session whose map uses `id` (a custom source, so tests don't share textures) served by
    /// the fake transport.
    fn session_with_fake_tiles(id: &str, fake: std::sync::Arc<FakeTiles>) -> lightcraft_engine::Session {
        use lightcraft_engine::map::{TileService, TileSource};
        let mut session = lightcraft_engine::Session::new();
        let source = TileSource::custom(Some(id), "https://tiles.test/{z}/{x}/{y}.png", Some("© Test tiles"), Some(19)).unwrap();
        session
            .execute(
                "map.tileSource",
                &json!({"id": id, "urlTemplate": "https://tiles.test/{z}/{x}/{y}.png", "attribution": "© Test tiles", "maxZoom": 19}),
            )
            .unwrap();
        session.map.set_service(TileService::with_transport(source, None, Some(fake)).with_activity(Some(session.activity.clone())));
        session
    }

    /// Draws `center` at `zoom` in a 512 × 512 map once and returns what was drawn.
    fn draw_once(session: &mut lightcraft_engine::Session, center: LatLon, zoom: f64) -> tiles::Drawn {
        let mut view = HeadlessView::new();
        let raw = HeadlessView::raw_input(vec2(600.0, 600.0), 1.0, 0.0, vec![]);
        let mut drawn = tiles::Drawn::default();
        view.run(raw, |ui| {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(512.0, 512.0));
            drawn = tiles::draw(session, &ui.painter_at(rect), rect, center, zoom, 1);
        });
        drawn
    }

    fn wait_idle(session: &lightcraft_engine::Session) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !session.map.service().is_some_and(|s| s.is_idle()) {
            assert!(std::time::Instant::now() < end, "the tile service never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Tiles come from the engine's tile service; one not loaded yet is drawn from a loaded
    /// ancestor (scaled) instead of a blank square.
    #[test]
    fn tiles_are_drawn_from_the_service_and_missing_ones_from_an_ancestor() {
        let fake = fake_tiles();
        let mut session = session_with_fake_tiles("ui-parent", fake.clone());
        let center = LatLon::new(48.8566, 2.3522).unwrap();
        // the transport is held during each draw that expects nothing loaded yet, so a tile can't
        // arrive mid-draw (the draw hands its tiles to the service before looking them up)
        fake.hold.store(true, std::sync::atomic::Ordering::Release);
        let first = draw_once(&mut session, center, 10.0);
        fake.hold.store(false, std::sync::atomic::Ordering::Release);
        assert!(first.missing > 0 && first.tiles == 0, "{first:?}");
        wait_idle(&session);
        let loaded = draw_once(&mut session, center, 10.0);
        assert!(loaded.tiles > 0 && loaded.missing == 0, "{loaded:?}");
        // two zooms in: none of those tiles is loaded yet, but their zoom-10 ancestors are
        fake.hold.store(true, std::sync::atomic::Ordering::Release);
        let deeper = draw_once(&mut session, center, 12.0);
        fake.hold.store(false, std::sync::atomic::Ordering::Release);
        assert!(deeper.from_parent > 0 && deeper.tiles == 0, "{deeper:?}");
        assert!(fake.urls.lock().unwrap().iter().all(|u| u.starts_with("https://tiles.test/")));
    }

    /// A view with more tiles than the service keeps decoded: the ones it let go of before they
    /// were drawn come from the arrival events, so none stays blank while the view doesn't change.
    #[test]
    fn tiles_evicted_before_they_were_drawn_are_still_drawn() {
        let fake = fake_tiles();
        let mut session = session_with_fake_tiles("ui-evicted", fake.clone());
        let center = LatLon::new(48.8566, 2.3522).unwrap();
        // one view across frames, as the app has: its textures keep what was drawn
        let mut view = HeadlessView::new();
        let mut draw = |session: &mut lightcraft_engine::Session| {
            let raw = HeadlessView::raw_input(vec2(600.0, 600.0), 1.0, 0.0, vec![]);
            let mut drawn = tiles::Drawn::default();
            view.run(raw, |ui| {
                // about 19 × 19 tiles: more than the service's MEMORY_TILES
                let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(4800.0, 4800.0));
                drawn = tiles::draw(session, &ui.painter_at(rect), rect, center, 10.0, 0);
            });
            drawn
        };
        let first = draw(&mut session);
        assert!(first.missing > lightcraft_engine::map::service::MEMORY_TILES, "{first:?}");
        wait_idle(&session);
        // a tile dropped before a frame took it is looked for again while in view (the map repaints
        // every 100 ms while one is missing)
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut loaded = draw(&mut session);
        while loaded.missing + loaded.from_parent > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
            loaded = draw(&mut session);
        }
        assert_eq!(loaded.missing + loaded.from_parent, 0, "{loaded:?}");
    }

    /// The offline source draws a grey map and starts no tile service (no threads, no network).
    #[test]
    fn the_offline_source_starts_no_tile_service() {
        let mut session = lightcraft_engine::Session::new();
        session.execute("map.tileSource", &json!({"offline": true})).unwrap();
        let drawn = draw_once(&mut session, LatLon::new(0.0, 0.0).unwrap(), 3.0);
        assert!(drawn.offline);
        assert!(session.map.service().is_none());
        assert!(session.activity.list().is_empty());
    }

    /// A session the host didn't put online never fetches: the Map view in tests (and any
    /// session without `with_default_map_cache`) stays off the network.
    #[test]
    fn a_session_not_put_online_never_fetches() {
        let mut session = lightcraft_engine::Session::new();
        let drawn = draw_once(&mut session, LatLon::new(51.5, -0.12).unwrap(), 6.0);
        assert!(!drawn.offline && drawn.tiles == 0);
        assert!(session.map.service().is_some_and(|s| s.is_idle() && s.stats().requests == 0));
    }

    /// The Esri layers are not in the Map Style list without an ArcGIS API key (docs/map.md).
    #[test]
    fn the_map_style_list_has_no_esri_layer_without_a_key() {
        let session = lightcraft_engine::Session::new();
        let offered: Vec<String> = session.map.offered().iter().map(|s| s.label().to_string()).collect();
        assert_eq!(offered, vec!["OpenStreetMap", "OpenTopoMap", "Offline (no tiles)"]);
    }

    #[test]
    fn a_copy_under_the_legend_shows_less_of_its_pulse_than_one_partly_on_the_canvas() {
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 600.0));
        let legend = legend_box(canvas);
        let under_legend = pulse_shown(pos2(507.0, 460.0), canvas, &[legend]);
        let partly_off_canvas = pulse_shown(pos2(-5.0, 460.0), canvas, &[legend]);
        assert!(partly_off_canvas > under_legend, "{partly_off_canvas} vs {under_legend}");
        // a short canvas, where the legend and the filter bar overlap: a partly shown pulse still beats a clipped one
        let short = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 180.0));
        let covered = [filter_bar_box(short), legend_box(short)];
        let partly = pulse_shown(pos2(485.0, 53.0), short, &covered);
        let clipped = pulse_shown(pos2(-27.0, 53.0), short, &covered);
        assert!(partly > clipped, "{partly} vs {clipped}");
    }
}
