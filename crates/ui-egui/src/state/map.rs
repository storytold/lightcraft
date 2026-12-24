use serde::{Deserialize, Serialize};

/// How many track logs Recent Tracklogs keeps.
pub const RECENT_TRACKS: usize = 5;

/// State for the Map module (viewport center, zoom, locked, filters). The tile source is a
/// library preference in the engine (`map.tileSource`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MapUi {
    pub center_lat: f64,
    pub center_lon: f64,
    pub zoom: f64,
    pub navigator_zoom: f64,
    pub filter: lightcraft_engine::map::LocationFilter,
    pub show_filter_bar: bool,
    pub locked: bool,
    pub active_pin_photo: Option<lightcraft_catalog::PhotoId>,
    pub tracklog_path: Option<String>,
    pub tracklog_visible: bool,
    pub legend_open: bool,
    pub navigator_open: bool,
    /// The navigator panel's width (dragging its edge, `map.navigatorWidth`; saved), within
    /// [`crate::panels::map::NAVIGATOR_WIDTH`].
    pub navigator_width: f32,
    /// The photo pins are shown (H in the Map view, `map.showPins`); hidden pins can't be clicked,
    /// hovered or dragged, and saved locations and track logs stay.
    pub show_pins: bool,
    /// The track logs loaded last (paths, newest first, at most [`RECENT_TRACKS`]): the Tracklog
    /// menu's Recent Tracklogs. Saved with the window state (`ui.json`), not with a library.
    pub recent_tracks: Vec<String>,
    /// The unit Edit Radius… shows a saved location's radius in: m, km, ft or mi (saved).
    pub radius_unit: String,
    /// The Map view's Albums section is open (under the saved locations; saved).
    pub albums_open: bool,
    /// The bottom toolbar's items hidden from its end menu (`TOOLBAR_ITEMS` keys; saved).
    pub toolbar_hidden: Vec<String>,
    /// The view was set (fitted, moved, zoomed) this session: the first showing fits the photos
    /// only while this is false. Not saved.
    #[serde(skip)]
    pub fitted: bool,
    /// The map canvas last drawn (Fit to Photos sizes the view to it). Not saved.
    #[serde(skip)]
    pub last_canvas: Option<egui::Rect>,
    /// A single photo's pin being dragged to a new place. Not saved.
    #[serde(skip)]
    pub pin_drag: Option<crate::panels::map::PinDrag>,
    /// The photos of the pin whose right-click menu is open (none: the menu of the empty map). Not saved.
    #[serde(skip)]
    pub menu_for: Vec<u64>,
    /// Where on the map (lat, lon) the right-click menu was opened; `None` when no menu is open. Not saved.
    #[serde(skip)]
    pub menu_at: Option<(f64, f64)>,
    /// Where an Alt-drag zoom box started (screen point), while it is drawn. Not saved.
    #[serde(skip)]
    pub zoom_box: Option<egui::Pos2>,
    /// The zoom box's rectangle this frame, drawn by `show` over the tiles and pins. Not saved.
    #[serde(skip)]
    pub zoom_rect: Option<egui::Rect>,
    /// The position Copy Coordinates took (lat, lon), for Paste Coordinates. Not saved.
    #[serde(skip)]
    pub copied_gps: Option<(f64, f64)>,
    /// The search field's text, the places it found (listed under it) or why none were. Not saved.
    #[serde(skip)]
    pub search: String,
    #[serde(skip)]
    pub search_hits: Vec<crate::panels::map::search::Hit>,
    #[serde(skip)]
    pub search_error: Option<String>,
    /// The places file is still being read: the search is repeated until it answers. Not saved.
    #[serde(skip)]
    pub search_loading: bool,
    /// Return was pressed meanwhile: the map goes to the first place once it is found. Not saved.
    #[serde(skip)]
    pub search_go: bool,
    /// The place the last search went to, drawn as the search pin until Esc or the next search. Not saved.
    #[serde(skip)]
    pub search_pin: Option<crate::panels::map::search::Hit>,
    /// The height the box under the search field last needed for what it shows (0: not drawn yet). Not saved.
    #[serde(skip)]
    pub search_card_h: f32,
    /// The area Visible on Map narrows the photos to (the view's, once it rested). Not saved.
    #[serde(skip)]
    pub applied_area: Option<lightcraft_catalog::rules::GpsArea>,
    /// The view's area last seen, and when it was first seen (to wait for the view to rest).
    #[serde(skip)]
    pub seen_area: Option<(lightcraft_catalog::rules::GpsArea, f64)>,
    /// The saved location picked in the list (its handles are shown). Not saved.
    #[serde(skip)]
    pub active_location: Option<u64>,
    /// The active location's handle being dragged. Not saved.
    #[serde(skip)]
    pub location_drag: Option<crate::panels::map::locations::LocationDrag>,
    /// The location being renamed in the list, and the name typed so far. Not saved.
    #[serde(skip)]
    pub renaming: Option<(u64, String)>,
    /// The location whose Delete… asks for confirmation. Not saved.
    #[serde(skip)]
    pub confirm_delete: Option<u64>,
    /// The location folder picked in the list: new locations and folders go into it. Not saved.
    #[serde(skip)]
    pub active_folder: Option<u64>,
    /// The location folder being renamed in the list, and the name typed so far. Not saved.
    #[serde(skip)]
    pub renaming_folder: Option<(u64, String)>,
    /// The location folder whose Delete… asks for confirmation. Not saved.
    #[serde(skip)]
    pub confirm_delete_folder: Option<u64>,
    /// The location whose Edit Radius… is open, and the number typed so far. Not saved.
    #[serde(skip)]
    pub editing_radius: Option<(u64, String)>,
    /// A number was typed in Edit Radius… (so a change of unit keeps it, read in the new unit). Not saved.
    #[serde(skip)]
    pub radius_typed: bool,
    /// The hover card shown over a pin (kept while the pointer is on it). Not saved.
    #[serde(skip)]
    pub hover_card: Option<crate::panels::map::HoverCard>,
    /// The keyboard-focused group's photos and the one its card shows, kept while another pin's
    /// card is shown, so Shift+arrows go on from it. Not saved.
    #[serde(skip)]
    pub focus_card: Option<(Vec<u64>, usize)>,
    /// What the list last did to a row that may not be on screen afterwards (a move into a closed
    /// folder), shown and announced until the next thing it does. Not saved.
    #[serde(skip)]
    pub said: Option<String>,
    /// Photos in a private location whose Info panel map was asked for (Show Map): the photo, the
    /// location's id and its centre (bits), so another location, or another place under a reused id,
    /// asks again. Cleared when another library is opened. Not saved.
    #[serde(skip)]
    pub private_shown: Vec<(u64, u64, u64, u64)>,
    /// Private saved locations whose surroundings the Map view was asked to show (Show Map): the
    /// location's id and its centre (bits), as for [`MapUi::private_shown`]. While the view's centre is
    /// inside a private location not listed here, the Map view fetches no tiles. Cleared when another
    /// library is opened. Not saved.
    #[serde(skip)]
    pub private_view_shown: Vec<(u64, u64, u64)>,
    /// The maps were asked to show tiles (Show Map) while the saved locations are incomplete (one
    /// left out may have been private): one approval for the Map view and the Info panel. Cleared
    /// when another library is opened. Not saved.
    #[serde(skip)]
    pub incomplete_shown: bool,
}

impl MapUi {
    /// `ui.set` rebuilds the window state from its saved form, which leaves the fields that aren't
    /// saved at their defaults: take those from `old` (a copied position, Show Map approvals, a menu,
    /// drag or rename in progress). Every field is named, so a new one has to be sorted in here.
    pub fn keep_unsaved(&mut self, old: &MapUi) {
        let MapUi {
            center_lat: _,
            center_lon: _,
            zoom: _,
            navigator_zoom: _,
            filter: _,
            show_filter_bar: _,
            locked: _,
            active_pin_photo: _,
            tracklog_path: _,
            tracklog_visible: _,
            legend_open: _,
            navigator_open: _,
            navigator_width: _,
            show_pins: _,
            recent_tracks: _,
            radius_unit: _,
            albums_open: _,
            toolbar_hidden: _,
            fitted,
            last_canvas,
            pin_drag,
            menu_for,
            menu_at,
            zoom_box,
            zoom_rect,
            copied_gps,
            search,
            search_hits,
            search_error,
            search_loading,
            search_go,
            search_pin,
            search_card_h,
            applied_area,
            seen_area,
            active_location,
            location_drag,
            renaming,
            confirm_delete,
            active_folder,
            renaming_folder,
            confirm_delete_folder,
            editing_radius,
            radius_typed,
            hover_card,
            focus_card,
            said,
            private_shown,
            private_view_shown,
            incomplete_shown,
        } = old.clone();
        *self = MapUi {
            fitted,
            last_canvas,
            pin_drag,
            menu_for,
            menu_at,
            zoom_box,
            zoom_rect,
            copied_gps,
            search,
            search_hits,
            search_error,
            search_loading,
            search_go,
            search_pin,
            search_card_h,
            applied_area,
            seen_area,
            active_location,
            location_drag,
            renaming,
            confirm_delete,
            active_folder,
            renaming_folder,
            confirm_delete_folder,
            editing_radius,
            radius_typed,
            hover_card,
            focus_card,
            said,
            private_shown,
            private_view_shown,
            incomplete_shown,
            ..std::mem::take(self)
        };
    }

    /// Another library was opened: forget what names its photos or saved locations (ids are per
    /// library, so library B's location 3 must not inherit library A's Delete… confirmation), and
    /// fit the map to the new photos. The view itself (centre, zoom, style, panels) stays.
    pub fn library_changed(&mut self) {
        self.active_pin_photo = None;
        self.fitted = false;
        self.pin_drag = None;
        self.menu_for.clear();
        self.menu_at = None;
        self.active_location = None;
        self.location_drag = None;
        self.renaming = None;
        self.confirm_delete = None;
        self.active_folder = None;
        self.renaming_folder = None;
        self.confirm_delete_folder = None;
        self.editing_radius = None;
        self.radius_typed = false;
        self.hover_card = None;
        self.focus_card = None;
        self.said = None;
        self.private_shown.clear();
        self.private_view_shown.clear();
        self.incomplete_shown = false;
    }
}

impl Default for MapUi {
    fn default() -> Self {
        Self {
            center_lat: 45.57,
            center_lon: -73.2,
            zoom: 12.0,
            navigator_zoom: 3.0,
            filter: lightcraft_engine::map::LocationFilter::None,
            show_filter_bar: true,
            locked: false,
            active_pin_photo: None,
            tracklog_path: None,
            tracklog_visible: true,
            legend_open: true,
            navigator_open: true,
            navigator_width: crate::panels::map::NAVIGATOR_WIDTH.default,
            show_pins: true,
            recent_tracks: Vec::new(),
            radius_unit: "km".into(),
            albums_open: false,
            toolbar_hidden: Vec::new(),
            fitted: false,
            last_canvas: None,
            pin_drag: None,
            menu_for: Vec::new(),
            menu_at: None,
            zoom_box: None,
            zoom_rect: None,
            copied_gps: None,
            search: String::new(),
            search_hits: Vec::new(),
            search_error: None,
            search_loading: false,
            search_go: false,
            search_pin: None,
            search_card_h: 0.0,
            applied_area: None,
            seen_area: None,
            active_location: None,
            location_drag: None,
            renaming: None,
            confirm_delete: None,
            active_folder: None,
            renaming_folder: None,
            confirm_delete_folder: None,
            editing_radius: None,
            radius_typed: false,
            hover_card: None,
            focus_card: None,
            said: None,
            private_shown: Vec::new(),
            private_view_shown: Vec::new(),
            incomplete_shown: false,
        }
    }
}
