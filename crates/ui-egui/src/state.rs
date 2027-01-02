//! UI state (serde: saved as preferences, readable/settable through the control channel).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

mod dialog;
mod map;
mod settings;
mod view;

pub(crate) use dialog::RegionTarget;
pub use dialog::{ClearedAlbumFilters, Dialog, NameEdit, SyncCounts, default_preset_groups};
pub use map::{MapUi, RECENT_TRACKS};
pub use settings::{
    AppSettings, AppearanceMode, DarkTheme, EditFile, EditFormat, EditSpace, GridBadges, HOT_PIXEL_LIMIT_DEFAULT, HOT_PIXEL_LIMITS, KeywordChips,
    LOUPE_EDGE_CEILING, LOUPE_EDGE_STEP, LaunchLibrary, LightTheme, LightroomImport, MIN_TEXTURE_SIDE, PHOTOCRAFT, PREVIEW_LIMITS, RECENT_LIBRARIES,
    STANDARD_PREVIEW_EDGE, StartupView, TitleBarLogoMode, WINDOW_FRAME_CEILING,
};
pub use view::{
    BRIEF_INFO_SECS, BeforeAfter, BriefInfo, CLICK_ZOOMS, ClickZoom, CropOverlay, FILM_HEIGHT_MAX, FILM_HEIGHT_MIN, FILM_HEIGHT_STEP,
    FOCUS_KEYWORDS_PASSES, InfoOverlay, KeywordingView, LEFT_WIDTH, LayoutImage, LightsOut, LoupeBackground, LoupeInfo, LoupeInfoField, MAX_ZOOM,
    MIN_PHOTO_WIDTH, PanelWidth, RIGHT_WIDTH, RightPanel, SecondView, THUMB_SIZE_MAX, THUMB_SIZE_MIN, THUMB_SIZE_STEP, ToolOverlay, ViewMode, Zoom,
    film_height,
};

/// Distribution shown in the Edit panel's histogram.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistogramMode {
    #[default]
    Rgb,
    Lab,
}

/// Which photo to show on the second display. Photo ids only apply
/// to the open library, so a lock lives for that session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecondFollow {
    #[default]
    Normal,
    Live,
    Locked(lightcraft_catalog::PhotoId),
}

/// A scope the Edit panel can show under its histogram ([`crate::panels::scopes`]). Several can be on at
/// once ([`ScopeStack`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scope {
    /// Chroma on the BT.709 Cb/Cr plane, with the skin tone range.
    Vectorscope,
    /// Luma against position across the photo.
    Waveform,
}

impl Scope {
    pub const ALL: [Self; 2] = [Self::Vectorscope, Self::Waveform];
}

/// Which scopes are on, in the order they were turned on, and which of them is in front of the tabs under the
/// histogram. Where each scope is drawn, under the histogram or in a dock panel, is the dock workspace's to say
/// ([`crate::docking`]), apart from how they draw ([`VectorscopeSettings`], [`WaveformSettings`]). Never holds a scope twice, and `front` is always one of `on`
/// (also after a hand-edited settings file is read).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawScopeStack", rename_all = "camelCase")]
pub struct ScopeStack {
    on: Vec<Scope>,
    front: Option<Scope>,
}

/// What a settings file says of a [`ScopeStack`], before it is made consistent.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawScopeStack {
    on: Vec<Scope>,
    front: Option<Scope>,
}

impl From<RawScopeStack> for ScopeStack {
    fn from(raw: RawScopeStack) -> Self {
        let mut on: Vec<Scope> = Vec::new();
        for s in raw.on {
            if !on.contains(&s) {
                on.push(s);
            }
        }
        // (a front that is not on, or none among scopes that are, falls to the last one turned on)
        let front = raw.front.filter(|f| on.contains(f)).or_else(|| on.last().copied());
        ScopeStack { on, front }
    }
}

impl ScopeStack {
    /// The scopes that are on, in the order they were turned on.
    pub fn on(&self) -> &[Scope] {
        &self.on
    }

    /// The scope in front, if any is on.
    pub fn front(&self) -> Option<Scope> {
        self.front
    }

    pub fn is_on(&self, scope: Scope) -> bool {
        self.on.contains(&scope)
    }

    pub fn is_empty(&self) -> bool {
        self.on.is_empty()
    }

    /// Turn `scope` on (after the others, if it was off) and bring it to the front.
    pub fn show(&mut self, scope: Scope) {
        if !self.is_on(scope) {
            self.on.push(scope);
        }
        self.front = Some(scope);
    }

    /// Turn `scope` on without changing which one is in front (a scope with a dock panel of its own).
    pub fn turn_on(&mut self, scope: Scope) {
        if !self.is_on(scope) {
            self.on.push(scope);
        }
        self.front = self.front.or(Some(scope));
    }

    /// Turn `scope` off. When it was in front, the next one in order comes forward, else the previous one.
    pub fn hide(&mut self, scope: Scope) {
        let Some(at) = self.on.iter().position(|s| *s == scope) else { return };
        self.on.remove(at);
        if self.front == Some(scope) {
            self.front = self.on.get(at).or_else(|| at.checked_sub(1).and_then(|p| self.on.get(p))).copied();
        }
    }

    /// Bring `scope` to the front; false, and no change, when it is off.
    pub fn bring_to_front(&mut self, scope: Scope) -> bool {
        let on = self.is_on(scope);
        if on {
            self.front = Some(scope);
        }
        on
    }
}

/// The colour spaces the scopes can measure in, in the order the settings menus list them
/// ([`UiState::scope_space`]): the one table the menus and the commands read.
pub const SCOPE_SPACES: [lightcraft_engine::pipeline::OutputSpace; 4] = {
    use lightcraft_engine::pipeline::OutputSpace;
    [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb, OutputSpace::Rec2020]
};

/// The scopes share a rectangle on one photo. Never carry it to another photo or save it in preferences.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScopeRegion {
    /// Two libraries can assign the same photo id.
    pub library: u64,
    pub photo: Option<lightcraft_catalog::PhotoId>,
    pub area: Option<lightcraft_engine::scope::ScopeArea>,
    pub selecting: bool,
    /// A key of the photo's frame (crop, rotation, flips, orientation) the area is measured in; 0 until seen.
    pub frame: u64,
}

impl ScopeRegion {
    /// Validate the selection between commands as well as between frames. Ordinary
    /// adjustments keep the same bounds, but a change of crop or perspective does not.
    pub(crate) fn for_session(self, session: &lightcraft_engine::Session) -> Self {
        if self.library != session.library_generation() || self.photo != session.active() {
            return Self::default();
        }
        if self.area.is_some()
            && let Some(settings) = self.photo.and_then(|id| session.develop_of(id))
        {
            return self.in_frame(Self::frame_key(&settings));
        }
        self
    }

    pub fn for_photo(self, photo: Option<lightcraft_catalog::PhotoId>) -> Self {
        if self.photo == photo { self } else { Self::default() }
    }

    /// A key of what shapes the frame of the photo with these settings (never 0).
    pub fn frame_key(settings: &lightcraft_develop::DevelopSettings) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        // Disabled geometry renders as the identity regardless of its stored sliders.
        let neutral = Default::default();
        let geometry = if settings.section_enabled("geometry") { &settings.geometry } else { &neutral };
        // The aspect lock constrains the next crop edit. Only the resulting
        // rectangle, rotation and flips change the pixels under the selection.
        let crop = &settings.crop;
        let shape = serde_json::to_string(&(geometry, &crop.geometry, crop.flip_h, crop.flip_v, &settings.orientation)).unwrap_or_default();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        shape.hash(&mut hasher);
        hasher.finish() | 1
    }

    /// The area is fractions of the cropped, rotated frame: when that frame (`key`) changes it covers other
    /// pixels, so it is cleared (the controls stay as they are).
    pub fn in_frame(mut self, key: u64) -> Self {
        if self.frame != 0 && self.frame != key {
            self.area = None;
        }
        self.frame = key;
        self
    }
}

/// The orientation of the vectorscope's chroma axes. The underlying measurement stays the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VectorscopeOrientation {
    #[default]
    Standard,
    RedRight,
}

/// How the vectorscope draws (its settings menu, `view.vectorscope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VectorscopeSettings {
    pub orientation: VectorscopeOrientation,
    /// The skin tone line and its band.
    pub skin_tones: bool,
    /// The dashed rings at fixed saturations (off unless asked for).
    pub rings: bool,
    /// The spoke to each colour's dot on the rim, with the box where 75 % of it lands.
    pub targets: bool,
    /// How many times the plot is magnified ([`VectorscopeSettings::ZOOMS`]), to spread out the
    /// colours near grey; more saturated ones sit on the rim.
    pub zoom: u8,
    /// The points in the colours of their pixels; off, in one neutral tone.
    pub color: bool,
    /// An outline round the furthest each hue reaches.
    pub extents: bool,
    /// How strongly the points are drawn.
    pub brightness: TraceBrightness,
}

impl VectorscopeSettings {
    pub const ZOOMS: [u8; 3] = [1, 2, 4];

    /// The magnification, 1 for a value that is none of [`Self::ZOOMS`] (a hand-edited settings file).
    pub fn zoom_factor(&self) -> f32 {
        if Self::ZOOMS.contains(&self.zoom) { f32::from(self.zoom) } else { 1.0 }
    }
}

impl Default for VectorscopeSettings {
    fn default() -> Self {
        VectorscopeSettings {
            orientation: VectorscopeOrientation::Standard,
            skin_tones: true,
            rings: false,
            targets: true,
            zoom: 1,
            color: true,
            extents: false,
            brightness: TraceBrightness::Normal,
        }
    }
}

/// How the Named People cards are sorted (`people.sort`, the Sort menu in the People view's header).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeopleSort {
    /// The most photos first, then by name.
    #[default]
    Photos,
    /// A to Z, ignoring capitals.
    Name,
}

impl PeopleSort {
    /// The `by` of `people.sort`.
    pub fn as_str(self) -> &'static str {
        match self {
            PeopleSort::Photos => "photos",
            PeopleSort::Name => "name",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "photos" => Some(PeopleSort::Photos),
            "name" => Some(PeopleSort::Name),
            _ => None,
        }
    }
}

/// One end of the histogram, for its clipping warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClippingEnd {
    Shadows,
    Highlights,
}

/// Which clipping warnings are shown ([`UiState::show_clipping`]): both or neither (`true`, `false`), or those of one
/// end alone (`"shadows"`, `"highlights"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClippingWarnings {
    Both(bool),
    One(ClippingEnd),
}

impl ClippingWarnings {
    pub fn shows(self, end: ClippingEnd) -> bool {
        match self {
            Self::Both(on) => on,
            Self::One(shown) => shown == end,
        }
    }

    pub fn any(self) -> bool {
        self != Self::Both(false)
    }

    /// With the warnings of `end` switched on or off, the other end's left as they are.
    pub fn toggled(self, end: ClippingEnd) -> Self {
        let other = match end {
            ClippingEnd::Shadows => ClippingEnd::Highlights,
            ClippingEnd::Highlights => ClippingEnd::Shadows,
        };
        match (self.shows(end), self.shows(other)) {
            (true, true) => Self::One(other),
            (true, false) => Self::Both(false),
            (false, true) => Self::Both(true),
            (false, false) => Self::One(end),
        }
    }
}

/// Which values the waveform plots ([`WaveformSettings::channels`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WaveformChannels {
    /// The photo's brightness.
    #[default]
    Luma,
    /// The red, green and blue values, drawn together on one plot.
    Rgb,
    Red,
    Green,
    Blue,
}

/// How the waveform draws (its settings menu, `view.waveform`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WaveformSettings {
    /// Which values are plotted: the brightness, the three channels together, or one channel alone.
    pub channels: WaveformChannels,
    /// The points in the colours of their pixels; off, in the theme's text colour.
    pub color: bool,
    /// Lines at 0, 25, 50, 75 and 100 %, labelled 0, 50 and 100.
    pub graticule: bool,
    /// Marks above the columns that hold pure white and below those that hold pure black.
    pub clipping: bool,
    /// How brightly the points are drawn ([`WaveformSettings::GAINS`]); the photo is unchanged.
    pub gain: f32,
}

impl WaveformSettings {
    /// The gains on offer: a quarter, half, 1, 2 and 4 times.
    pub const GAINS: [f32; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];

    /// The gain, 1 for a value that is none of [`Self::GAINS`] (a hand-edited settings file).
    pub fn gain_factor(&self) -> f32 {
        if Self::GAINS.contains(&self.gain) { self.gain } else { 1.0 }
    }
}

impl Default for WaveformSettings {
    fn default() -> Self {
        WaveformSettings { channels: WaveformChannels::Luma, color: true, graticule: true, clipping: true, gain: 1.0 }
    }
}

/// How strongly the vectorscope draws its points: lower to see where most of the photo is, higher
/// to see the few pixels of a colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TraceBrightness {
    Low,
    #[default]
    Normal,
    High,
}

impl TraceBrightness {
    pub const ALL: [TraceBrightness; 3] = [TraceBrightness::Low, TraceBrightness::Normal, TraceBrightness::High];

    /// The name its menu row shows (English; translated where shown).
    pub fn label(self) -> &'static str {
        match self {
            TraceBrightness::Low => "Dim",
            TraceBrightness::Normal => "Normal",
            TraceBrightness::High => "Bright",
        }
    }
}

/// How the pixel readout under the histogram writes a colour ([`crate::panels::pixel_values`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PixelFormat {
    /// 0..255 per channel.
    #[default]
    Rgb,
    /// 0..100 % per channel.
    RgbPercent,
    /// Hue, saturation, lightness.
    Hsl,
    /// Hue, saturation, brightness.
    Hsb,
    /// CIE L*a*b* (D65).
    Lab,
}

impl PixelFormat {
    pub const ALL: [PixelFormat; 5] = [PixelFormat::Rgb, PixelFormat::RgbPercent, PixelFormat::Hsl, PixelFormat::Hsb, PixelFormat::Lab];

    /// The name the format's menu shows (English; translated where shown).
    pub fn label(self) -> &'static str {
        match self {
            PixelFormat::Rgb => "RGB",
            PixelFormat::RgbPercent => "RGB %",
            PixelFormat::Hsl => "HSL",
            PixelFormat::Hsb => "HSB",
            PixelFormat::Lab => "Lab",
        }
    }
}

/// The aspect ratio picked from the crop menu, by what the user picked: a saved ratio by its name, or a built-in by its
/// key (`4x5`). Two of them can be the same shape, and the menu shows and ticks the one picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickedAspect {
    Saved(String),
    Builtin(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UiState {
    /// How large the app's window was and whether it was zoomed, to open it like that again (the
    /// desktop app; absent until a window has rested at a size). Read leniently: a window that
    /// is not one reads as none, and never costs the other settings.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "crate::window_place::WindowPlace::lenient")]
    pub window: Option<crate::window_place::WindowPlace>,
    /// Shared panel arrangement; absent in legacy settings until their first layout.
    pub docking: Option<crate::docking::Docked>,
    /// The arrangement generation `docking` was saved in ([`crate::docking::DOCKING_VERSION`]);
    /// settings files are read through [`crate::docking::drop_outdated`].
    pub docking_version: u32,
    #[serde(default = "crate::i18n::default_language")]
    pub language: crate::i18n::Locale,
    /// Settings ▸ General ▸ Language ▸ "Sync with System": `language` is the host's default
    /// ([`crate::i18n::default_language`]) at each start, not the one saved. On for a fresh install
    /// (its first language is the system's, not a choice), off for a file without it (the settings
    /// of an older build hold a chosen language); written only while on, so a file of an explicit
    /// choice reads unchanged by an older build, which also keeps the language saved beside it
    /// when it reads a file with the flag on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow_system_language: bool,
    /// Saving the library is failing (announced with a toast; the top bar shows a warning until
    /// a later save succeeds).
    #[serde(skip)]
    pub unsaved_seen: bool,
    /// A toast that tells of more than a failing save, and what of it still holds once the library is saved: that
    /// replaces it then, in place of "Library saved". A save that starts failing while it is up is added to it.
    #[serde(skip)]
    pub toast_once_saved: Option<(String, String)>,
    /// Help ▸ Debug ▸ Frame Rate (`view.frameRate`): the frame-rate display
    /// (`crate::frame_rate`). A debugging aid, never saved; `LIGHTCRAFT_FPS=1` starts with it on.
    #[serde(skip)]
    pub frame_rate: bool,
    /// The Lightroom-style crop display offset (screen points), derived each frame from
    /// `crop_pan_norm` through the photo's current display, so it follows zoom and flips.
    #[serde(skip)]
    pub crop_pan: egui::Vec2,
    /// The pan in normalized photo coordinates: the applied rect's movement since the pan began.
    /// It survives the release so the photo keeps sitting where the pan left it while the tool
    /// stays open; the tool closing, another photo, or the rect changing outside a crop gesture
    /// (undo, Reset, a command) clears it.
    #[serde(skip)]
    pub crop_pan_norm: [f64; 2],
    /// The crop rect the surviving pan was last valid for.
    #[serde(skip)]
    pub crop_pan_rect: Option<lightcraft_geom::Rect>,
    /// Which photo the surviving pan (see `crop_pan`) belongs to, as the library's generation and
    /// the photo's id (ids are per catalog): it is cleared when either changes, so the next photo
    /// is not drawn with the previous one's offset.
    #[serde(skip)]
    pub crop_pan_photo: Option<(u64, u64)>,
    pub view: ViewMode,
    /// The grid last on show (Photo Grid or Square Grid): where Esc and G from a photo, and the
    /// paths that bring up the grid, go back to (see [`UiState::grid`]).
    pub last_grid: ViewMode,
    pub left_panel: bool,
    pub right: RightPanel,
    /// The right panel F8 (`view.rightPanel`) hid, which the next F8 shows again.
    #[serde(skip)]
    pub right_hidden: RightPanel,
    /// Set while Window ▸ Hide All Panels (Shift+Tab, `view.allPanels`) is in effect: what to bring
    /// back. Showing any panel by hand makes it stale (see [`UiState::all_panels_hidden`]).
    #[serde(skip)]
    pub hidden_panels: Option<HiddenPanels>,
    /// The panel F8 just showed again, until [`UiState::note_right`] sees it: a tool coming back this way still closes
    /// to the panel before it, while a tool opened any other way on a hidden column closes to the hidden column.
    #[serde(skip)]
    pub right_shown_by_f8: Option<RightPanel>,
    /// The panel on show before a tool panel ([`RightPanel::is_tool`]) took its place, put back
    /// when the tool closes ([`RightPanel::None`]: the panel was hidden, and stays hidden).
    #[serde(skip)]
    pub tool_return: Option<RightPanel>,
    /// The panels toggles (a panel key or button: I, M, R, Q…) opened, each with what the right column showed before
    /// it and that one's [`UiState::tool_return`], the latest last: toggling the panel on show off puts back exactly
    /// that, closed included (test notes 2026-10-24 note 21), and the one below it is then on show with its own
    /// record (Edit → I → K → K → I = Edit). Forgotten once another panel is shown (not when F8 hides the panel and
    /// shows it again). At most [`TOGGLE_HISTORY`] deep.
    #[serde(skip)]
    /// Each record also holds the on-canvas tool of the panel it replaced (Masking's Brush, Remove's Heal or Clone),
    /// put back with that panel (`None`: a tool opened by a command, which leaves the tool as it is).
    pub toggle_return: Vec<(RightPanel, RightPanel, Option<RightPanel>, Option<String>)>,
    /// The panel [`UiState::note_right`] last saw.
    #[serde(skip)]
    pub right_seen: RightPanel,
    /// Widths of the left sidebar and of the right panel in points (dragging their inner edge
    /// resizes them; within [`LEFT_WIDTH`] / [`RIGHT_WIDTH`]).
    pub left_width: f32,
    pub right_width: f32,
    /// Presets column open (opens to the left of the Edit panel).
    pub presets: bool,
    /// Presets column: show a live thumbnail of the photo with each preset.
    pub preset_thumbs: bool,
    pub filmstrip: bool,
    /// The filmstrip's height in points, set by dragging its top edge ([`film_height`]; issue #4110). Read
    /// leniently: a stored value that is not a number is the usual height, never the other settings lost.
    #[serde(deserialize_with = "lenient_film_height")]
    pub film_height: f32,
    pub zoom: Zoom,
    /// Pan offset of the loupe when zoomed (image-normalized centre).
    pub pan: (f32, f32),
    /// Keep the fixed percentage numeric so older hosts can still read the entire settings file.
    pub click_zoom: u32,
    /// Use the session's last manual zoom instead of the fixed percentage.
    pub click_zoom_last_used: bool,
    /// Animate the loupe rect toward its target (set by a click-zoom).
    #[serde(skip)]
    pub zoom_anim: bool,
    pub before_after: BeforeAfter,
    pub thumb_size: f32,
    /// Import review thumbnail size in points, independent of the library grid.
    pub import_thumb_size: f32,
    /// Open Edit sections by id.
    pub open_sections: Vec<String>,
    /// Open flyouts (curve, mixer, grading…).
    pub open_flyouts: Vec<String>,
    /// Solo Mode (`view.soloSections`): opening one Edit section closes the others.
    pub single_panel: bool,
    /// Clipping warnings (J, the histogram's corner buttons): clipped pixels painted over the
    /// photo. For this session only: [`UiState::sanitized`] turns them off when settings load, as
    /// a settings file from before #3638 kept them on when they only drew a frame, and every photo
    /// opened painted after the update (#3888). The control channel still reads and sets them.
    pub show_clipping: ClippingWarnings,
    /// Session-only thirds over the loupe and Survey photos, independent of Crop's guides.
    pub composition_grid: bool,
    pub histogram: bool,
    pub histogram_mode: HistogramMode,
    /// L*, a*, b*, in display order. At least one stays visible.
    pub lab_channels: [bool; 3],
    /// The scopes on under the histogram in the Edit panel, and the one in front (Window ▸ Vectorscope,
    /// Waveform); with two or more on they are tabs.
    pub scopes: ScopeStack,
    #[serde(skip)]
    pub scope_region: ScopeRegion,
    /// Legacy: the one scope an older settings file saved. Only read: [`UiState::sanitized`] turns it on and in
    /// front in `scopes` when it loads, and it is never written.
    #[serde(rename = "scope", skip_serializing)]
    pub legacy_scope: Option<Scope>,
    pub vectorscope: VectorscopeSettings,
    pub waveform: WaveformSettings,
    /// The colour space both scopes and the pixel readout measure in ([`SCOPE_SPACES`]); sRGB unless
    /// chosen (either scope's settings menu, `view.vectorscope` / `view.waveform` `space`).
    pub scope_space: lightcraft_engine::pipeline::OutputSpace,
    /// The strip under the histogram with the values of the pixel under the pointer (Window ▸
    /// Pixel Values), and how it writes them.
    pub pixel_values: bool,
    pub pixel_format: PixelFormat,
    /// The points pinned on photos, whose values stand under the strip.
    #[serde(skip)]
    pub pixel_pins: crate::pixel_pins::PixelPins,
    /// Soft proofing (S in the loupe): render as `proof` would hold the photo.
    pub soft_proof: bool,
    pub proof: lightcraft_engine::pipeline::Proof,
    /// Soft proofing against a printer / paper ICC profile: (file, name), the intent and Simulate
    /// Paper & Ink. With a profile, `proof.profile` names its table.
    #[serde(skip)]
    pub proof_profile: Option<(String, String)>,
    #[serde(skip)]
    pub proof_intent: lightcraft_engine::proof::ProofIntent,
    pub proof_paper_ink: bool,
    /// Masking: the selected mask's overlay switched on to stay (O, the panel's eye: "Always"),
    /// how it is drawn (`MaskView` name, ⇧O cycles), in which colour and opacity (0..100, colour
    /// views), and whether pins are drawn. Without it the overlay shows only by the one rule of
    /// [`crate::panels::detail::overlay_mask`]: a mask without settings yet, or the mask whose pin
    /// or component row the pointer is on. Not kept between sessions: the photo opens without it.
    #[serde(skip)]
    pub mask_overlay: bool,
    /// A preview of one revision only. Leaving Masking or editing the photo restores its masks.
    #[serde(skip)]
    pub masks_hidden: Option<(lightcraft_catalog::PhotoId, std::sync::Arc<lightcraft_develop::DevelopSettings>)>,
    /// The mask whose pin or component row the pointer is on, this frame and the last (the overlay
    /// shows it), with the photo it is on: a mask of the same id on another photo is another mask.
    /// Not the mask's own row: there its effect is judged.
    #[serde(skip)]
    pub mask_hover: Option<(lightcraft_engine::catalog::PhotoId, u32)>,
    #[serde(skip)]
    pub mask_hover_prev: Option<(lightcraft_engine::catalog::PhotoId, u32)>,
    /// The masks (of their photos) whose automatic overlay O hid, each until O shows it again.
    #[serde(skip)]
    pub mask_overlay_hidden: Vec<(lightcraft_engine::catalog::PhotoId, u32)>,
    pub mask_overlay_mode: String,
    pub mask_overlay_color: [u8; 3],
    /// The user's own overlay colour, offered beside the preset swatches; kept while a preset is in use.
    pub mask_overlay_custom_color: Option<[u8; 3]>,
    pub mask_overlay_opacity: f32,
    pub mask_pins: bool,
    /// When the Remove tool's spot pins and the mask pins show (Shift+H cycles). Mask pins also
    /// need [`mask_pins`](Self::mask_pins).
    pub tool_overlay: ToolOverlay,
    /// Masking: show every visible mask's region as one overlay at once (Ctrl+Shift+O / Cmd+Shift+O),
    /// instead of just the selected mask's ([`mask_overlay`]).
    pub mask_overlay_all: bool,
    /// The overlay (on, mode) to go back to when Show Luminance Map is turned off.
    #[serde(skip)]
    pub luminance_map_restore: Option<(bool, String)>,
    /// Mirroring of the triangle / spiral crop guides (0..4).
    pub crop_overlay_orient: u8,
    pub crop_overlay: CropOverlay,
    /// Last explicitly chosen aspect, retained across photos and app launches; `None` (nothing
    /// chosen yet) crops locked to the photo's own shape, as Lightroom starts (#991).
    pub crop_default_aspect: Option<serde_json::Value>,
    /// Photos reset since the last aspect choice, keyed by library generation and photo id.
    /// A remembered ratio may only offer a full-frame crop on them.
    #[serde(skip)]
    pub crop_reset_photos: HashSet<(u64, lightcraft_catalog::PhotoId)>,
    /// The saved or built-in aspect ratio picked in the aspect menu, for each photo it was picked on: a saved ratio and
    /// another saved one or a built-in can be the same shape (or the photo's own), and the menu shows the one picked
    /// while that photo's crop is locked to its shape (review of #3762). Another photo's crop of the same shape is not
    /// named by it.
    #[serde(skip)]
    pub crop_aspect_picked: std::collections::HashMap<lightcraft_catalog::PhotoId, PickedAspect>,
    /// The ratio picked with the remembered ratio ([`Self::crop_default_aspect`]): an untouched photo, which shows that
    /// ratio, shows this one, and a photo cropped to the remembered ratio is named by it.
    #[serde(skip)]
    pub crop_aspect_picked_last: Option<PickedAspect>,
    pub show_filenames: bool,
    /// What the square grid's caption shows: `filename`, `exposure` (shutter · aperture · ISO ·
    /// focal length) or `date`; any other value is drawn as `filename`. Captions off is `show_filenames`.
    pub grid_info: String,
    /// Photo counts next to sources and albums in the left panel.
    pub show_counts: bool,
    /// Face / pet boxes (read from XMP) over the photo in the loupe.
    pub face_boxes: bool,
    /// The left sidebar's sections: their order, which are hidden and which are folded shut.
    pub sidebar: crate::sidebar::SidebarLayout,
    /// What settings files said before [`UiState::sidebar`]: the ids of the folded sections. Read
    /// so they stay folded ([`UiState::sanitized`] moves them over), never written.
    #[serde(skip_serializing)]
    pub collapsed_sidebar: Vec<String>,
    /// The order generation `sidebar` was saved in ([`crate::sidebar::ORDER_VERSION`]). Settings
    /// without it hold generation 0; [`UiState::sanitized`] moves Folders above Local once in a
    /// layout still in generation 0's usual order, then records the current one, so a person who
    /// later drags Folders back keeps that order.
    #[serde(default, deserialize_with = "lenient_generation")]
    pub sidebar_order_version: u32,
    /// A face's name being typed in the loupe.
    #[serde(skip)]
    pub name_edit: Option<NameEdit>,
    /// The person whose page the People view shows (their faces and the faces that look like them); `None`: everyone.
    #[serde(skip)]
    pub person_page: Option<String>,
    /// The person page a photo in the loupe was opened from (`None`: the People view's unnamed faces), and that photo:
    /// Escape goes back there (not to the grid), also after stepping to other photos, until the loupe is left.
    #[serde(skip)]
    pub person_from: Option<(Option<String>, u64)>,
    /// The last person page left: the People view offers a way back to it next to its title.
    #[serde(skip)]
    pub last_person: Option<String>,
    /// How the Named People cards are sorted (`people.sort`). Saved. Read leniently: an order this build doesn't know is
    /// the default, never the other settings lost.
    #[serde(deserialize_with = "settings::lenient")]
    pub people_sort: PeopleSort,
    /// Assisted Culling's burst settings last confirmed (gap in seconds, similarity), for this
    /// session; `None` until the dialog is first confirmed (then 10 s, 0.93).
    #[serde(skip)]
    pub cull_burst: Option<(f32, f32)>,
    /// Whether Assisted Culling stacked its bursts the last time it was confirmed (this session).
    #[serde(skip)]
    pub cull_stack: bool,
    /// "More" faces the user hid with ×, for this session: (photo, region index).
    #[serde(skip)]
    pub dismissed_faces: std::collections::HashSet<(u64, usize)>,
    /// The unnamed faces selected in the People view (photo, region), the name being typed for them, the face last
    /// clicked (Shift-click selects a range from it) and whether the name box should take the keyboard.
    #[serde(skip)]
    pub unnamed_selected: std::collections::HashSet<(u64, usize)>,
    #[serde(skip)]
    pub unnamed_name: String,
    #[serde(skip)]
    pub unnamed_anchor: Option<usize>,
    #[serde(skip)]
    pub unnamed_focus: bool,
    /// Local sidebar locations hidden with “Remove from Local” (folders on disk are untouched).
    pub hidden_locations: Vec<String>,
    /// Copies opened in an external editor this session (reloaded when the window is focused
    /// again).
    #[serde(skip)]
    pub external_edits: Vec<u64>,
    /// Those whose read failure has been reported, so each focus doesn't report it again.
    #[serde(skip)]
    pub external_failed: Vec<u64>,
    /// Whether the window had focus last frame.
    #[serde(skip)]
    pub was_focused: bool,
    /// When the watched folder was last scanned (monotonic app time, so a hidden window keeps
    /// scanning).
    #[serde(skip)]
    pub auto_import_at: f64,
    /// The watched folder that couldn't be listed and why, as the last listing found it: logged once when it
    /// starts and once when the folder can be read again, and shown in Settings ▸ Import.
    #[serde(skip)]
    pub auto_import_error: Option<(String, String)>,
    /// When the automatic XMP writes that failed were last tried again (monotonic app time).
    #[serde(skip)]
    pub sidecar_retry_at: f64,
    /// The library generation for which the UI reported waiting writes. A new
    /// library's empty queue says nothing about whether those writes succeeded.
    #[serde(skip)]
    pub sidecars_waiting_in: Option<u64>,
    /// The cards and cameras already seen (volume roots, camera ids) while Settings → Import → "Show the
    /// import review when a camera or card is connected" is on; `None` = not looked yet.
    #[serde(skip)]
    pub known_cards: Option<Vec<String>>,
    /// The develop control whose slider is being dragged (geometry sliders show a grid).
    #[serde(skip)]
    pub dragging_control: Option<String>,
    /// The shared slider's control and engine interaction. Other controls can show a drag without owning this.
    #[serde(skip)]
    pub dragging_interaction: Option<SliderInteraction>,
    /// The global sample and live slider that can preview its range. Mask sliders share the same control ids.
    #[serde(skip)]
    pub point_color_drag: Option<(usize, SliderInteraction)>,
    /// The point being dragged in a mask's Curve, and whose it is.
    #[serde(skip)]
    pub mask_curve_drag: Option<crate::panels::edit::MaskCurveDrag>,
    /// Alt (Option on macOS) is held this frame: a dragged Edit slider can show a temporary preview.
    #[serde(skip)]
    pub alt_held: bool,
    /// The crop as it stood when a Straighten slider or Angle field drag began, so every step of
    /// that drag is measured against the drawn crop rather than the previous step's shrunken one
    /// (issue #1794).
    #[serde(skip)]
    pub crop_angle_from: Option<lightcraft_geom::CropGeometry>,
    pub search: String,
    /// Focus the search field on the next frame (Edit → Find…).
    #[serde(skip)]
    pub focus_search: bool,
    /// Put the cursor in the Keywords panel's Add keyword box (Add Keywords): the egui pass it was
    /// asked on. A box drawn more than [`FOCUS_KEYWORDS_PASSES`] passes later doesn't take it, so
    /// a request made while the panel can't show expires.
    #[serde(skip)]
    pub focus_keywords: Option<u64>,
    /// A mask being renamed in the Masks list: its id and the edited name.
    #[serde(skip)]
    pub renaming_mask: Option<(u32, String)>,
    /// The Describe field (AI mask from a text prompt) while open: how the selection combines
    /// (`new` mask, or `add`/`subtract`/`intersect` on the selected one) and the text typed.
    #[serde(skip)]
    pub describe: Option<(String, String)>,
    /// A SAM 3 download was started from the app (to report its end once).
    #[serde(skip)]
    pub sam_downloading: bool,
    /// When to start the zoomed-in detail pass of an AI mask (app time) and which mask: set by
    /// each click or description, so the pass runs once the clicking stops (monotonic app time).
    #[serde(skip)]
    pub detail_due: Option<(f64, u32)>,
    /// A mask component being renamed inline: (mask id, component index, name). Not saved; `ui.set` keeps it.
    #[serde(skip)]
    pub renaming_component: Option<(u32, usize, String)>,
    /// Close the window on the next frame (File → Quit).
    #[serde(skip)]
    pub quit: bool,
    /// Photos being dragged from the grid (dropped on an album to add them).
    #[serde(skip)]
    pub dragging_photos: Option<Vec<u64>>,
    /// An album just made: the Albums tree opens the folders down to it, once.
    #[serde(skip)]
    pub reveal_album: Option<u64>,
    /// A keyword just made from the sidebar: Keywords opens down to it, once.
    #[serde(skip)]
    pub reveal_keyword: Option<String>,
    /// A folder Photo ▸ Show in Folders went to, or one just made with New Folder on Disk… (its
    /// Folders row's path): the sidebar's Folders section opens down to it and scrolls to it, once.
    #[serde(skip)]
    pub reveal_folder: Option<String>,
    /// An album or folder row being dragged in the sidebar (dropped on a folder to move it there).
    #[serde(skip)]
    pub dragging_album: Option<u64>,
    /// A sidebar section being dragged by its header (dropped between sections to move it there).
    #[serde(skip)]
    pub dragging_section: Option<crate::sidebar::SidebarSection>,
    /// Selected curve channel in the Curve flyout.
    pub curve_channel: String,
    /// Selected channel of a mask's Curve (no parametric one): "master" | "red" | "green" | "blue".
    pub mask_curve_channel: String,
    /// The colour band shown in the Color Mixer's Color mode (one of `MIXER_BANDS`).
    pub mixer_mode: String,
    /// The Color Mixer's tab: "mixer" | "point" (Point Color). Remembered.
    pub mixer_tab: String,
    /// What the Mixer adjusts by: "hsl" (eight sliders per Hue / Saturation / Luminance) |
    /// "color" (one colour at a time). Remembered; HSL by default.
    pub mixer_adjust: String,
    /// The HSL group shown: "hue" | "sat" | "lum" | "all". Remembered.
    pub mixer_group: String,
    /// Selected colour grading tab: "3way" | "shadows" | "midtones" | "highlights" | "global".
    pub grading_mode: String,
    /// Colour grading wheels (shadows, midtones, highlights, global) hidden for viewing by their eye, and
    /// the photo that applies to: not an edit, and forgotten on moving to another photo or quitting.
    #[serde(skip)]
    pub grading_hidden: Option<(lightcraft_catalog::PhotoId, [bool; 4])>,
    /// The library, photo and wheel for the armed Color Grading eyedropper.
    #[serde(skip)]
    pub grading_pick_target: Option<(u64, lightcraft_catalog::PhotoId, &'static str)>,
    /// Active on-canvas tool: "", "brush", "linear", "radial", "wbPicker", "mixerPicker", "gradingPicker", "negBase", "negGray", "straighten", "remove",
    /// "lensBlurFocus" / "lensBlurBlur" (Lens Blur Brush Refinement, in the Edit panel).
    /// "draw:linear" / "draw:radial": picked, the next drag on the photo draws one ("draw:linear:subtract",
    /// …: as a component of the selected mask).
    pub tool: String,
    /// The Color Range component the "colorRange" tool was armed for, when it was not simply the mask's first: read
    /// through [`crate::panels::masking::color_range_component`].
    #[serde(skip)]
    pub color_range_target: Option<crate::panels::masking::ColorRangeTarget>,
    /// Guided Upright: the selected guide (photo id + index) while the tool is open. A Delete /
    /// Backspace on it removes that guide alone; a click away or leaving the tool clears it.
    #[serde(skip)]
    pub selected_guide: Option<(u64, usize)>,
    pub brush_size: f32,
    pub brush_feather: f32,
    pub brush_flow: f32,
    /// Brush Density (1..100): the most a stroke covers, however much flow builds up.
    pub brush_density: f32,
    pub brush_erase: bool,
    /// Brush Auto Mask: dabs stick to areas like the one under the brush centre.
    pub brush_auto_mask: bool,
    /// Brush Pen Pressure: a pen's pressure scales each dab's size and flow (a mouse paints at full pressure).
    pub brush_pressure: bool,
    /// Lens Blur Brush Refinement: how far a stroke refines the focus, 1..100 (size, feather,
    /// flow, Auto Mask and pressure are the brush's above).
    pub lens_blur_brush_amount: f32,
    /// Remove tool brush: size (fraction of the long edge), feather and opacity (0..100).
    pub remove_size: f32,
    pub remove_feather: f32,
    pub remove_opacity: f32,
    /// Selected Point Color sample.
    pub point_color: usize,
    /// Selected Point Color sample of the Masking panel's selected mask.
    pub mask_point_color: usize,
    /// Point Color "Visualize range": the selected sample's range in colour, the rest grey.
    pub point_color_visualize: bool,
    /// Light panel "Visualize HDR": grey below SDR white, colour bands above (HDR edits).
    pub hdr_visualize: bool,
    /// Red Eye panel: selected correction, and whether new ones are pet eyes.
    pub eye: usize,
    pub eye_pet: bool,
    /// Remove tool: Visualize Spots (high-pass black/white view) and its threshold 0..100.
    pub visualize_spots: bool,
    pub spots_threshold: f32,
    /// Remove tool: Find Film Defects, its sensitivity 0..100 and whether it searches only the crop. `None`: the user has
    /// not moved the slider, so it shows (and the command uses) the default for what is searched.
    pub film_defect_sensitivity: Option<f32>,
    pub film_defect_crop: bool,
    /// The button that started the search had the keyboard focus: it takes it back when the search ends, while the panel
    /// stays on this photo. With the last frame that drew the button. Not saved: it means something only in this session.
    #[serde(skip)]
    pub film_defects_refocus: Option<(lightcraft_catalog::PhotoId, u64)>,
    /// The library filter bar above the grid.
    pub filter_bar: bool,
    /// The optional capture-date chart. Auto drills down as the date filter narrows.
    pub timeline: Option<lightcraft_catalog::GroupBy>,
    /// Folders kept in Local (Browse Folder…, Keep in Local / Add to Local; `local.addRoot`):
    /// listed after the built-in locations, across restarts, whatever is browsed.
    pub local_roots: Vec<String>,
    /// The top-level Local row listed for this session only, for a browsed folder outside every
    /// kept location; it stays while browsing below it (see `panels::left::local_places`).
    #[serde(skip)]
    pub local_browse_root: Option<String>,
    /// Culling: after a rating, flag or colour-label key, move to the next photo.
    pub auto_advance: bool,
    /// Full-screen preview (F): the photo alone on black, no chrome.
    pub fullscreen: bool,
    /// Lights Out (Shift+L): not saved, every launch starts with the lights on.
    #[serde(skip)]
    pub lights_out: LightsOut,
    /// Window ▸ Second Window.
    pub second_window: bool,
    pub second_view: SecondView,
    #[serde(skip)]
    pub second_follow: SecondFollow,
    /// The second window keeps its own left and right photos as focus moves between them.
    #[serde(skip)]
    pub second_compare: Option<(lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId)>,
    /// Grid or filmstrip thumbnail under the pointer or keyboard focus this frame.
    #[serde(skip)]
    pub second_hover: Option<lightcraft_catalog::PhotoId>,
    /// The keyword painter: clicking a photo in the grid toggles this keyword on it.
    #[serde(skip)]
    pub keyword_painter: Option<String>,
    /// The text of the Keywords panel's painter box: the keyword Enable Painting paints.
    #[serde(skip)]
    pub keyword_painter_text: String,
    /// What the Keywording box shows (Lightroom Classic's Keyword Tags views).
    pub keywording_view: KeywordingView,
    /// The Keywording box: every keyword of this selection (its hash) is shown, however
    /// many lines that takes ("+N more" was clicked). Another selection's list is short again.
    #[serde(skip)]
    pub keyword_chips_all: Option<u64>,
    /// Sections of the right panel folded shut by a click on their title (`keywording`,
    /// `keywordList`); the others are open.
    #[serde(deserialize_with = "lenient_ids")]
    pub folded_sections: Vec<String>,
    /// The Crop panel's Manual Adjustments (the seven Geometry sliders) are open. Saved with the other panel state
    /// (`cropManualOpen`); closed when a preferences file from before it has no such field.
    pub crop_manual_open: bool,
    /// The photo the Masking panel's New Mask tiles were opened for (the New Mask button): they show although the
    /// photo has masks, and only for that photo. Choosing a tile closes them. Not kept between sessions.
    #[serde(skip)]
    pub mask_create_open: Option<lightcraft_catalog::PhotoId>,
    /// The groups of a mask's sliders that are open in the Masking panel (`maskLight`, `maskColor`,
    /// `maskEffectsGroup`, `maskDetail`), its Curve (`maskCurve`) and its Point Color (`maskPointColor`); the others are
    /// folded. Only Light is open at first.
    #[serde(deserialize_with = "lenient_ids")]
    pub mask_open_groups: Vec<String>,
    /// The Keyword List's open levels (lower-case paths).
    pub keyword_list_open: Vec<String>,
    /// The keyword picked in the Keyword List (− deletes it, Edit edits it).
    #[serde(skip)]
    pub keyword_list_selected: Option<String>,
    /// A keyword the Keyword List scrolls to next frame (`ui.revealWidget`), once.
    #[serde(skip)]
    pub keyword_list_reveal: Option<String>,
    /// A keyword being dragged in the Keyword List (onto another to nest it).
    #[serde(skip)]
    pub dragging_keyword: Option<String>,
    /// A running slideshow (full screen; see [`crate::panels::slideshow`]).
    #[serde(skip)]
    pub slideshow: Option<Box<crate::panels::slideshow::Run>>,
    /// Info overlay on the loupe.
    pub info_overlay: InfoOverlay,
    /// When the loupe last changed photo (View Options' Show Briefly When Photo Changes).
    #[serde(skip)]
    pub brief_info: BriefInfo,
    /// The loupe's layout image overlay (View ▸ Loupe Overlay).
    pub layout_image: LayoutImage,
    /// Navigator mini map in the loupe while zoomed in.
    pub navigator: bool,
    /// App preferences (Settings dialog).
    #[serde(deserialize_with = "settings::deserialize_app_settings")]
    pub settings: AppSettings,
    /// Window full screen requested (⇧⌘F, ⌃⌘F on macOS); the host applies it (`None` = no change pending).
    #[serde(skip)]
    pub window_fullscreen: Option<bool>,
    /// Compare view: (select, candidate) photo ids.
    #[serde(skip)]
    pub compare: Option<(u64, u64)>,
    /// Keep the Select above the Candidate across Compare sessions.
    pub compare_top_bottom: bool,
    /// Reference view: the reference photo.
    #[serde(skip)]
    pub reference: Option<u64>,
    /// Transient toast text, expiry (seconds of app time), and optional colour-label styling.
    #[serde(skip)]
    pub toast: Option<(String, f64, Option<lightcraft_catalog::ColorLabel>)>,
    /// The expiry and text of a picker refusal, and its owning layer (`crate::pick::toast_owner`). A menu in a
    /// dialog shares the dialog's ownership, so closing the menu keeps the refusal above that dialog. The mark is
    /// dropped when no overlay is open or the owner changes. Its expiry is one step past the error toasts'
    /// (`crate::pick::tell`), so no ordinary toast set in the same instant shares it.
    #[serde(skip)]
    pub toast_over_dialogs: Option<(f64, String, Option<egui::Id>)>,
    /// The toast renderer received an explicit dismissal for the host to consume.
    #[serde(skip)]
    pub toast_dismissed: bool,
    /// This session already said that Sky ran without SAM 3.
    #[serde(skip)]
    pub legacy_sky_noticed: bool,
    /// Subject / Background said once this session that they ran without SAM 3.
    #[serde(skip)]
    pub legacy_subject_noticed: bool,
    /// The "Auto white balance kept" warning a command left, with its expiry. It is drawn (and announced) under the
    /// toast, each while it has not expired: a toast set meanwhile does not replace it or shorten it.
    #[serde(skip)]
    pub kept_wb_toast: Option<(String, f64)>,
    /// The error a Read Metadata from File or Save Metadata to File left for photos it couldn't read or write, with its
    /// expiry. Drawn (and announced) on its own line under the toast, so a read's kept-profile notice in the toast
    /// stays beside it.
    #[serde(skip)]
    pub metadata_failed_toast: Option<(String, f64)>,
    /// The result of the last Find Missing Photos (it searches in the background).
    #[serde(skip)]
    pub last_find_missing: Option<serde_json::Value>,
    /// The outcome (success or error) of the last Find Missing Photos task.
    #[serde(skip)]
    pub last_find_missing_result: Option<Result<serde_json::Value, String>>,
    /// Injected delay for Find Missing Photos worker (test-only, for timeout testing).
    #[cfg(test)]
    #[serde(skip)]
    pub find_missing_test_delay: Option<std::time::Duration>,
    /// The library (its `Session::library_generation`) whose preview-only raws were rechecked
    /// (`crate::recheck`).
    #[serde(skip)]
    pub rechecked_library: Option<u64>,
    /// The first-run lens database download was considered this run (`crate::lens_db`).
    #[serde(skip)]
    pub lens_download_checked: bool,
    /// The library, lens database generation and database replacement count whose raws were last looked up for a
    /// lens profile (`crate::lens_db::lookup_key`).
    #[serde(skip)]
    pub lens_refreshed: Option<(u64, u64, u64)>,
    /// Photos to look up for a lens profile on the next frame (Enable Lens Corrections ticked without one).
    #[serde(skip)]
    pub lens_lookup_ids: Vec<lightcraft_catalog::PhotoId>,
    /// Local database profiles already saved by an explicit lookup waiting to resume.
    #[serde(skip)]
    pub lens_lookup_committed_local: HashSet<lightcraft_catalog::PhotoId>,
    /// Local photos whose database profiles need replacing after an interrupted explicit lookup.
    #[serde(skip)]
    pub lens_replacement_ids: Vec<lightcraft_catalog::PhotoId>,
    /// Library generation that owns the queued photo IDs.
    #[serde(skip)]
    pub lens_lookup_library: Option<u64>,
    #[serde(skip)]
    pub status: String,
    #[serde(skip)]
    pub dialog: Option<Dialog>,
    /// The last app version whose startup dialog was shown; `None` = the dialog was never
    /// presented (never run, pre-feature settings, or a file saved before it was shown — that is
    /// why `None` serializes, as `null`, instead of being omitted: a settings file from this
    /// version without a seen version must not read as a pre-feature file).
    #[serde(default)]
    pub seen_version: Option<String>,
    /// The Print dialog's page, selection and drag.
    #[serde(skip)]
    pub print: crate::print_view::PrintUi,
    /// The Map module's state (viewport center, zoom, provider, locked, filters).
    #[serde(default)]
    pub map: MapUi,
}

/// How many panel toggles [`UiState::toggle_return`] remembers (pressing I and K in turn would grow it without end).
pub const TOGGLE_HISTORY: usize = 16;

/// The masking and Lens Blur brushes' smallest and largest radius, as fractions of the photo's long
/// edge (the engine's, which effect presets share).
pub const BRUSH_SIZE: (f32, f32) =
    (lightcraft_engine::cmd::mask_effects::BRUSH_SIZE.0 as f32, lightcraft_engine::cmd::mask_effects::BRUSH_SIZE.1 as f32);

/// The brush radius the Size slider's `position` (1 to 100) stands for: [`BRUSH_SIZE`]'s smallest at
/// 1 and largest at 100, growing by the same factor at every step, so small brushes get as many
/// steps as large ones.
pub fn brush_size_at(position: f64) -> f32 {
    let (lo, hi) = (f64::from(BRUSH_SIZE.0), f64::from(BRUSH_SIZE.1));
    let t = ((position - 1.0) / 99.0).clamp(0.0, 1.0);
    (lo * (hi / lo).powf(t)) as f32
}

/// The Size slider position (1 to 100) of a brush radius: the inverse of [`brush_size_at`].
pub fn brush_size_position(size: f32) -> f64 {
    let (lo, hi) = (f64::from(BRUSH_SIZE.0), f64::from(BRUSH_SIZE.1));
    let s = f64::from(size).clamp(lo, hi);
    1.0 + 99.0 * (s / lo).ln() / (hi / lo).ln()
}

impl UiState {
    /// The caption a Square Grid cell shows, as View ▸ Grid Info names it: `none` when captions are off,
    /// else `exposure` or `date`, and `filename` for that and any other value (as the grid paints it).
    pub(crate) fn grid_caption(&self) -> &str {
        match self.grid_info.as_str() {
            _ if !self.show_filenames => "none",
            i @ ("exposure" | "date") => i,
            _ => "filename",
        }
    }

    /// Older clients select a fixed ratio by sending `ui.set` only the numeric percentage.
    pub(crate) fn settle_click_zoom(&mut self, asked_for: &serde_json::Value) {
        if asked_for.get("clickZoom").is_some() && asked_for.get("clickZoomLastUsed").is_none() {
            self.click_zoom_last_used = false;
        }
    }

    pub(crate) fn click_zoom_mode(&self) -> ClickZoom {
        if self.click_zoom_last_used { ClickZoom::LastUsed } else { ClickZoom::Fixed(self.click_zoom) }
    }

    pub(crate) fn lens_lookup_queue(&mut self, library: u64) -> &mut Vec<lightcraft_catalog::PhotoId> {
        if self.lens_lookup_library != Some(library) {
            self.lens_lookup_ids.clear();
            self.lens_lookup_committed_local.clear();
            self.lens_replacement_ids.clear();
            self.lens_lookup_library = Some(library);
        }
        &mut self.lens_lookup_ids
    }

    /// The grid to go to: the one on show, or else the one last on show.
    pub fn grid(&self) -> ViewMode {
        if self.view.is_grid() { self.view } else { self.last_grid }
    }

    /// Notes the grid on show, for [`UiState::grid`].
    pub fn note_grid(&mut self) {
        if self.view.is_grid() {
            self.last_grid = self.view;
        }
    }

    /// Notes the panel on show: a tool panel opened from another panel (or from none) remembers
    /// that one, to put it back when the tool closes; any other panel forgets it.
    pub fn note_right(&mut self) {
        self.note_right_from(None);
    }

    /// [`UiState::note_right`], told which panel a toggle ([`UiState::toggle_panel`]) just opened (its record is
    /// on the history already).
    fn note_right_from(&mut self, toggled: Option<RightPanel>) {
        let shown_by_f8 = self.right_shown_by_f8.take();
        if self.right == self.right_seen {
            return;
        }
        // F8 showing a tool it hid: the panel before that tool still holds (`None` is F8's hidden column, not
        // what the tool came from). A tool opened another way on the hidden column came from the hidden column.
        let back_from_f8 = self.right_seen == RightPanel::None && shown_by_f8 == Some(self.right);
        // A tool opened by a command, not a toggle (B, a mask tool from Crop…), is recorded like a toggle: closing
        // it shows exactly what the column showed before (Info → Crop → B → Done = Crop), and the records below it
        // stay (Crop closed = Info, I = Edit). That holds when the history already ends with this tool: F8 hiding it
        // kept its record, and opening it again by a command on the hidden column (Info → Remove → F8 → Visualize
        // Spots) closes it back to the hidden column, not to Info.
        let opened_directly = self.right.is_tool() && !back_from_f8 && toggled != Some(self.right);
        if opened_directly {
            if self.toggle_return.len() >= TOGGLE_HISTORY {
                self.toggle_return.remove(0);
            }
            self.toggle_return.push((self.right, self.right_seen, self.tool_return, None));
        }
        // F8 hiding the panel a toggle opened keeps its record, for F8 showing it again
        let f8_hid = |opened: RightPanel| self.right == RightPanel::None && self.right_hidden == opened;
        if !opened_directly && self.toggle_return.last().is_some_and(|&(opened, ..)| opened != self.right && !f8_hid(opened)) {
            self.toggle_return.clear();
        }
        if self.right.is_tool() {
            if !self.right_seen.is_tool() && !back_from_f8 {
                self.tool_return = Some(self.right_seen);
            }
        } else if !(self.right == RightPanel::None && self.right_seen.is_tool() && self.right_hidden == self.right_seen) {
            // any panel but F8 hiding the tool on show forgets it
            self.tool_return = None;
        }
        self.right_seen = self.right;
    }

    /// The panel to show when the tool panel on show closes: the one shown before it, or none
    /// when the panel was hidden (Edit when nothing is known).
    pub fn leave_tool(&mut self) -> RightPanel {
        self.note_right();
        if let Some(back) = self.untoggle() {
            return back;
        }
        let back = self.tool_fallback();
        self.tool_return = None;
        back
    }

    fn tool_fallback(&self) -> RightPanel {
        let back = self.tool_return.unwrap_or(RightPanel::Edit);
        if back.is_tool() { RightPanel::Edit } else { back }
    }

    fn recorded_panel(&self) -> Option<RightPanel> {
        self.toggle_return.last().filter(|&&(opened, ..)| opened == self.right).map(|&(_, before, ..)| before)
    }

    /// A locked workspace may switch back to the previous tool. Refuse only a toggle that
    /// would remove the Tools column, before consuming its return history or editing visibility.
    pub(crate) fn refuses_panel_toggle(&mut self, p: RightPanel, exposed: bool) -> bool {
        if self.docking.as_ref().is_none_or(|w| !w.locked) || self.right != p || !exposed {
            return false;
        }
        self.note_right();
        self.recorded_panel().unwrap_or_else(|| if p.is_tool() { self.tool_fallback() } else { RightPanel::None }) == RightPanel::None
    }

    /// A panel toggle (`panel.info`, `panel.masking`…) for `p`: when `p` is on show (`exposed`: not hidden behind
    /// another dock tab) it goes and the right column shows exactly what it showed before the toggle opened it, or
    /// stays closed when it was (note 21); otherwise `p` comes up and what was there is remembered. Returns whether
    /// `p` is now on.
    pub fn toggle_panel(&mut self, p: RightPanel, exposed: bool) -> bool {
        self.note_right();
        if self.right == p && exposed {
            self.right = match self.untoggle() {
                Some(back) => back,
                None if p.is_tool() => self.leave_tool(),
                None => RightPanel::None,
            };
            self.note_right();
            false
        } else {
            // (a column hidden behind another dock tab comes back hidden, with no on-canvas tool: what it held
            // wasn't on show)
            let saved =
                if exposed { (p, self.right, self.tool_return, Some(self.tool.clone())) } else { (p, RightPanel::None, self.tool_return, None) };
            if self.toggle_return.len() >= TOGGLE_HISTORY {
                self.toggle_return.remove(0);
            }
            // (on the history before `note_right` sees `p`: the panel it replaced keeps its own record below it)
            self.toggle_return.push(saved);
            self.right = p;
            self.note_right_from(Some(p));
            true
        }
    }

    /// What the toggle that opened the panel on show replaced (see [`UiState::toggle_panel`]), with its own tool
    /// memory and on-canvas tool put back, or `None` when that panel wasn't opened by a toggle.
    fn untoggle(&mut self) -> Option<RightPanel> {
        let before = self.recorded_panel()?;
        let (_, _, tool_return, tool) = self.toggle_return.pop()?;
        if let Some(tool) = tool {
            self.tool = tool;
        }
        self.tool_return = tool_return;
        // seen already: `note_right` must not take the panel being left for the one this came back from
        self.right_seen = before;
        Some(before)
    }
}

impl Default for UiState {
    /// Initialize the library and import review sizes as independent app preferences.
    fn default() -> Self {
        UiState {
            window: None,
            docking: None,
            docking_version: crate::docking::DOCKING_VERSION,
            language: crate::i18n::default_language(),
            follow_system_language: true,
            unsaved_seen: false,
            toast_once_saved: None,
            frame_rate: std::env::var("LIGHTCRAFT_FPS").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes")),
            crop_pan: egui::Vec2::ZERO,
            crop_pan_norm: [0.0; 2],
            crop_pan_rect: None,
            crop_pan_photo: None,
            luminance_map_restore: None,
            view: ViewMode::Detail,
            last_grid: ViewMode::PhotoGrid,
            left_panel: false,
            left_width: LEFT_WIDTH.default,
            right_width: RIGHT_WIDTH.default,
            right: RightPanel::Edit,
            right_hidden: RightPanel::None,
            hidden_panels: None,
            tool_return: None,
            toggle_return: Vec::new(),
            right_shown_by_f8: None,
            right_seen: RightPanel::Edit,
            presets: false,
            preset_thumbs: false,
            filmstrip: true,
            film_height: FILM_HEIGHT_MIN,
            zoom: Zoom::Fit,
            pan: (0.5, 0.5),
            click_zoom: 100,
            click_zoom_last_used: false,
            zoom_anim: false,
            before_after: BeforeAfter::Off,
            thumb_size: 220.0,
            import_thumb_size: crate::import::THUMB_SIZE_DEFAULT,
            open_sections: vec!["light".into()],
            open_flyouts: vec![],
            single_panel: false,
            show_clipping: ClippingWarnings::Both(false),
            composition_grid: false,
            histogram: true,
            histogram_mode: HistogramMode::Rgb,
            lab_channels: [true; 3],
            scopes: ScopeStack::default(),
            legacy_scope: None,
            vectorscope: VectorscopeSettings::default(),
            waveform: WaveformSettings::default(),
            scope_space: lightcraft_engine::pipeline::OutputSpace::Srgb,
            scope_region: ScopeRegion::default(),
            pixel_values: true,
            pixel_format: PixelFormat::default(),
            pixel_pins: Default::default(),
            soft_proof: false,
            proof: lightcraft_engine::pipeline::Proof { dest_warning: false, ..Default::default() },
            proof_profile: None,
            proof_intent: lightcraft_engine::proof::ProofIntent::Perceptual,
            proof_paper_ink: false,
            mask_overlay: false,
            masks_hidden: None,
            mask_hover: None,
            mask_hover_prev: None,
            mask_overlay_hidden: Vec::new(),
            mask_overlay_mode: "color".into(),
            mask_overlay_color: [230, 30, 40],
            mask_overlay_custom_color: None,
            mask_overlay_opacity: 50.0,
            mask_pins: true,
            tool_overlay: ToolOverlay::Auto,
            mask_overlay_all: false,
            crop_overlay: CropOverlay::Thirds,
            crop_default_aspect: None,
            crop_reset_photos: Default::default(),
            crop_aspect_picked: Default::default(),
            crop_aspect_picked_last: None,
            crop_overlay_orient: 0,
            show_filenames: true,
            grid_info: "filename".into(),
            show_counts: true,
            face_boxes: true,
            sidebar: Default::default(),
            collapsed_sidebar: Vec::new(),
            sidebar_order_version: crate::sidebar::ORDER_VERSION,
            name_edit: None,
            person_page: None,
            person_from: None,
            last_person: None,
            people_sort: PeopleSort::Photos,
            cull_burst: None,
            cull_stack: false,
            dismissed_faces: Default::default(),
            unnamed_selected: Default::default(),
            unnamed_name: String::new(),
            unnamed_anchor: None,
            unnamed_focus: false,
            hidden_locations: Vec::new(),
            dragging_control: None,
            dragging_interaction: None,
            point_color_drag: None,
            mask_curve_drag: None,
            alt_held: false,
            crop_angle_from: None,
            external_edits: Vec::new(),
            external_failed: Vec::new(),
            was_focused: true,
            auto_import_at: 0.0,
            auto_import_error: None,
            sidecar_retry_at: 0.0,
            sidecars_waiting_in: None,
            known_cards: None,
            search: String::new(),
            focus_search: false,
            focus_keywords: None,
            renaming_mask: None,
            describe: None,
            detail_due: None,
            sam_downloading: false,
            renaming_component: None,
            quit: false,
            dragging_photos: None,
            reveal_album: None,
            reveal_keyword: None,
            reveal_folder: None,
            dragging_album: None,
            dragging_section: None,
            curve_channel: "parametric".into(),
            mask_curve_channel: "master".into(),
            mixer_mode: "red".into(),
            mixer_tab: "mixer".into(),
            mixer_adjust: "hsl".into(),
            mixer_group: "hue".into(),
            grading_mode: "3way".into(),
            grading_hidden: None,
            grading_pick_target: None,
            tool: String::new(),
            color_range_target: None,
            selected_guide: None,
            brush_size: 0.04,
            brush_feather: 50.0,
            brush_flow: 60.0,
            brush_density: 100.0,
            brush_erase: false,
            brush_auto_mask: false,
            brush_pressure: true,
            lens_blur_brush_amount: 100.0,
            remove_size: 0.02,
            remove_feather: 50.0,
            remove_opacity: 100.0,
            point_color: 0,
            mask_point_color: 0,
            point_color_visualize: false,
            hdr_visualize: false,
            eye: 0,
            eye_pet: false,
            visualize_spots: false,
            spots_threshold: 50.0,
            film_defect_sensitivity: None,
            film_defect_crop: false,
            film_defects_refocus: None,
            auto_advance: false,
            fullscreen: false,
            lights_out: LightsOut::On,
            slideshow: None,
            second_window: false,
            second_view: SecondView::Loupe,
            second_follow: SecondFollow::Normal,
            second_compare: None,
            second_hover: None,
            keyword_painter: None,
            keyword_painter_text: String::new(),
            keywording_view: KeywordingView::default(),
            keyword_chips_all: None,
            folded_sections: Vec::new(),
            crop_manual_open: false,
            mask_create_open: None,
            mask_open_groups: vec!["maskLight".into()],
            keyword_list_open: Vec::new(),
            keyword_list_selected: None,
            keyword_list_reveal: None,
            dragging_keyword: None,
            info_overlay: InfoOverlay::Off,
            brief_info: BriefInfo::default(),
            layout_image: LayoutImage::default(),
            navigator: true,
            settings: AppSettings::default(),
            window_fullscreen: None,
            filter_bar: false,
            timeline: None,
            local_roots: Vec::new(),
            local_browse_root: None,
            compare: None,
            compare_top_bottom: false,
            reference: None,
            toast: None,
            toast_over_dialogs: None,
            toast_dismissed: false,
            legacy_sky_noticed: false,
            legacy_subject_noticed: false,
            kept_wb_toast: None,
            metadata_failed_toast: None,
            last_find_missing: None,
            last_find_missing_result: None,
            #[cfg(test)]
            find_missing_test_delay: None,
            rechecked_library: None,
            seen_version: None,
            lens_download_checked: false,
            lens_refreshed: None,
            lens_lookup_ids: Vec::new(),
            lens_lookup_committed_local: HashSet::new(),
            lens_replacement_ids: Vec::new(),
            lens_lookup_library: None,
            status: String::new(),
            dialog: None,
            print: Default::default(),
            map: MapUi::default(),
        }
    }
}

/// The panels Hide All Panels (Shift+Tab) hid, to bring back exactly those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenPanels {
    pub left_panel: bool,
    pub right: RightPanel,
    pub presets: bool,
    pub filmstrip: bool,
    /// The scopes that were showing in dock panels.
    pub vectorscope: bool,
    pub waveform: bool,
}

impl UiState {
    /// The custom overlay colour: the one in use when it is not a preset (settings saved before the custom
    /// colour was kept), else the stored one. A stored colour that is one of the presets (a hand-edited
    /// `ui.json`, `ui.set`) is ignored, so the presets and the custom entry stay distinct.
    pub(crate) fn overlay_custom_color(&self) -> Option<[u8; 3]> {
        if crate::panels::masking::OVERLAY_COLORS.contains(&self.mask_overlay_color) {
            self.mask_overlay_custom_color.filter(|c| !crate::panels::masking::OVERLAY_COLORS.contains(c))
        } else {
            Some(self.mask_overlay_color)
        }
    }

    /// Use `rgb` for the mask overlay, keeping the custom colour when `rgb` is a preset.
    pub(crate) fn set_overlay_color(&mut self, rgb: [u8; 3]) {
        self.mask_overlay_custom_color = self.overlay_custom_color();
        if !crate::panels::masking::OVERLAY_COLORS.contains(&rgb) {
            self.mask_overlay_custom_color = Some(rgb);
        }
        self.mask_overlay_color = rgb;
    }

    /// Settle the custom overlay colour of `self`, the state a `ui.set` merged over `before`, as
    /// [`Self::set_overlay_color`] would have: the custom colour in use before is kept unless the request
    /// gave one (`asked_custom`), and a colour in use that is not a preset is the custom colour.
    pub(crate) fn settle_overlay_custom_color(&mut self, before: &UiState, asked_custom: bool) {
        if !asked_custom {
            self.mask_overlay_custom_color = before.overlay_custom_color();
        }
        if !crate::panels::masking::OVERLAY_COLORS.contains(&self.mask_overlay_color) {
            self.mask_overlay_custom_color = Some(self.mask_overlay_color);
        }
    }

    /// The side panels, the Presets column and the filmstrip are all hidden.
    /// Detached scopes also count as panels.
    pub fn no_panel_shown(&self) -> bool {
        !self.left_panel
            && self.right == RightPanel::None
            && !self.presets
            && !self.filmstrip
            && !Scope::ALL.iter().any(|&scope| self.docked_scope_shown(scope))
    }

    /// Whether `scope` has a dock panel in the layout.
    pub fn docked_scope_shown(&self, scope: Scope) -> bool {
        self.docking.as_ref().is_some_and(|workspace| workspace.layout().contains(&crate::docking::Panel::of_scope(scope)))
    }

    /// Hide All Panels is in effect: its snapshot is kept and nothing has been shown since. (Showing
    /// a panel by hand drops it out of this state, so the next Shift+Tab hides again instead of
    /// bringing back panels the user had put away.)
    pub fn all_panels_hidden(&self) -> bool {
        self.hidden_panels.is_some() && self.no_panel_shown()
    }

    /// Drop Hide All Panels' snapshot once a panel is shown, so closing that panel again and
    /// pressing Shift+Tab shows the usual panels instead of the old arrangement. Run after each
    /// UI command and once a frame (for panels shown by a click).
    pub fn forget_hidden_panels_once_shown(&mut self) {
        if self.hidden_panels.is_some() && !self.no_panel_shown() {
            self.hidden_panels = None;
        }
    }

    /// Keep the second window's pane order across `ui.set` even when the right photo is active.
    pub(crate) fn keep_second_compare(&mut self, current: &Self) {
        if self.second_window && self.second_view == SecondView::Compare {
            self.second_compare = current.second_compare;
        }
    }

    /// Whether photos, an album, a sidebar section or a keyword are being dragged.
    pub fn drag_active(&self) -> bool {
        self.dragging_photos.is_some() || self.dragging_album.is_some() || self.dragging_section.is_some() || self.dragging_keyword.is_some()
    }

    pub(crate) fn grading_pick_wheel(&self, session: &lightcraft_engine::Session) -> Option<&'static str> {
        let (library, photo, wheel) = self.grading_pick_target?;
        (self.tool == "gradingPicker"
            && self.view == ViewMode::Detail
            && !self.fullscreen
            && self.right == RightPanel::Edit
            && self.section_open("color")
            && self.flyout_open("grading")
            && self.grading_mode == wheel
            && session.library_generation() == library
            && session.active() == Some(photo))
        .then_some(wheel)
    }

    pub(crate) fn cancel_stale_grading_pick(&mut self, session: &lightcraft_engine::Session) -> bool {
        if self.grading_pick_wheel(session).is_some() {
            return false;
        }
        self.grading_pick_target = None;
        if self.tool == "gradingPicker" {
            self.tool.clear();
            return true;
        }
        false
    }

    /// Which colour grading wheels (shadows, midtones, highlights, global) are hidden for viewing `photo`.
    pub fn grading_hidden_for(&self, photo: lightcraft_catalog::PhotoId) -> [bool; 4] {
        match self.grading_hidden {
            Some((p, h)) if p == photo => h,
            _ => [false; 4],
        }
    }

    /// Show or hide colour grading wheel `i` (0 shadows, 1 midtones, 2 highlights, 3 global) on `photo`.
    pub fn set_grading_hidden(&mut self, photo: lightcraft_catalog::PhotoId, i: usize, hidden: bool) {
        let mut h = self.grading_hidden_for(photo);
        if let Some(slot) = h.get_mut(i) {
            *slot = hidden;
        }
        self.grading_hidden = h.iter().any(|x| *x).then_some((photo, h));
    }

    /// A right-panel section that folds by its title is folded shut.
    pub fn section_folded(&self, id: &str) -> bool {
        self.folded_sections.iter().any(|s| s == id)
    }
    pub fn toggle_folded(&mut self, id: &str) {
        if self.section_folded(id) {
            self.folded_sections.retain(|s| s != id);
        } else {
            self.folded_sections.push(id.to_string());
        }
    }

    /// Whether a group of the Masking panel's sliders is open.
    pub fn mask_group_open(&self, id: &str) -> bool {
        self.mask_open_groups.iter().any(|s| s == id)
    }
    pub fn toggle_mask_group(&mut self, id: &str) {
        if self.mask_group_open(id) {
            self.mask_open_groups.retain(|s| s != id);
        } else {
            self.mask_open_groups.push(id.to_string());
        }
    }

    pub fn section_open(&self, id: &str) -> bool {
        self.open_sections.iter().any(|s| s == id)
    }
    pub fn toggle_section(&mut self, id: &str) {
        if self.section_open(id) {
            self.open_sections.retain(|s| s != id);
        } else if self.single_panel {
            self.solo_section(id);
        } else {
            self.open_sections.push(id.to_string());
        }
    }
    /// Opens `id` and closes every other Edit section (⌥-click on a section header).
    pub fn solo_section(&mut self, id: &str) {
        self.open_sections.clear();
        self.open_sections.push(id.to_string());
    }
    /// Turns Solo Mode on or off. Turning it on keeps only the section opened last.
    pub fn set_single_panel(&mut self, on: bool) {
        self.single_panel = on;
        if on {
            let keep = self.open_sections.len().saturating_sub(1);
            self.open_sections.drain(..keep);
        }
    }
    /// Whether the sidebar section with this id is folded shut (an unknown id: no).
    pub fn sidebar_section_collapsed(&self, id: &str) -> bool {
        crate::sidebar::SidebarSection::from_id(id).is_some_and(|s| self.sidebar.is_collapsed(s))
    }
    pub fn flyout_open(&self, id: &str) -> bool {
        self.open_flyouts.iter().any(|s| s == id)
    }
    pub fn toggle_flyout(&mut self, id: &str) {
        if self.flyout_open(id) {
            self.open_flyouts.retain(|s| s != id);
        } else {
            self.open_flyouts.push(id.to_string());
        }
    }
    /// Syncing with the system's language: the language is the host's now ([`crate::i18n::default_language`]).
    pub fn resolve_language(&mut self) {
        if self.follow_system_language {
            self.language = crate::i18n::default_language();
        }
    }
    /// Carry the runtime crop aspect state across `ui.set`. The last picked name goes with the remembered ratio.
    /// A ratio sent as `[3, 2]` is the one stored as `[3.0, 2.0]`. Says whether the remembered ratio was left as it is.
    pub(crate) fn keep_crop_aspect_state(&mut self, now: &Self) -> bool {
        self.crop_aspect_picked = now.crop_aspect_picked.clone();
        let same_ratio = match (&self.crop_default_aspect, &now.crop_default_aspect) {
            (Some(serde_json::Value::Array(a)), Some(serde_json::Value::Array(b))) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y || x.as_f64().is_some_and(|x| y.as_f64() == Some(x)))
            }
            (a, b) => a == b,
        };
        if same_ratio {
            self.crop_reset_photos.clone_from(&now.crop_reset_photos);
            self.crop_aspect_picked_last = now.crop_aspect_picked_last.clone();
        }
        same_ratio
    }

    /// `ui.set`'s older `scope` key (what scripts from before several scopes send), given in the params `p`: the scope it
    /// names is the only one on and in front, `null` turns every scope off. Giving it with `scopes` is an error.
    pub(crate) fn fold_legacy_scope_key(&mut self, p: &serde_json::Value) -> Result<(), String> {
        let legacy = self.legacy_scope.take();
        if p.get("scope").is_none() {
            return Ok(());
        }
        if p.get("scopes").is_some() {
            return Err("ui.set: give `scopes` or the older `scope`, not both".to_string());
        }
        self.scopes = ScopeStack::default();
        if let Some(scope) = legacy {
            self.scopes.show(scope);
        }
        Ok(())
    }

    /// Clamp values restored from disk.
    pub fn sanitized(mut self) -> Self {
        self.resolve_language();
        if !self.lab_channels.contains(&true) {
            self.lab_channels = [true; 3];
        }
        self.thumb_size = self.thumb_size.clamp(THUMB_SIZE_MIN, THUMB_SIZE_MAX);
        self.film_height = film_height(self.film_height, f32::INFINITY);
        self.import_thumb_size = crate::import::thumb_size(self.import_thumb_size);
        self.left_width = LEFT_WIDTH.clamp(self.left_width);
        self.right_width = RIGHT_WIDTH.clamp(self.right_width);
        self.brush_size = self.brush_size.clamp(BRUSH_SIZE.0, BRUSH_SIZE.1);
        // (a settings file from before Density has none: the default fills it in)
        self.brush_density = if self.brush_density.is_finite() { self.brush_density.clamp(1.0, 100.0) } else { 100.0 };
        // (a hand-edited settings file may name a group the Masking panel doesn't have, or one twice)
        let mut groups: Vec<String> = Vec::new();
        for id in std::mem::take(&mut self.mask_open_groups) {
            if crate::panels::masking::is_mask_group(&id) && !groups.contains(&id) {
                groups.push(id);
            }
        }
        self.mask_open_groups = groups;
        self.sidebar.adopt_collapsed(&std::mem::take(&mut self.collapsed_sidebar));
        self.sidebar.adopt_order_version(self.sidebar_order_version);
        self.sidebar_order_version = self.sidebar_order_version.max(crate::sidebar::ORDER_VERSION);
        self.dialog = None;
        self.fullscreen = false;
        self.show_clipping = ClippingWarnings::Both(false);
        self.composition_grid = false;
        // (a hand-edited settings file may name a space the scopes don't offer)
        if !SCOPE_SPACES.contains(&self.scope_space) {
            self.scope_space = lightcraft_engine::pipeline::OutputSpace::Srgb;
        }
        // (a settings file from before several scopes could be on: its one scope is on, and in front)
        if let Some(legacy) = self.legacy_scope.take()
            && self.scopes.is_empty()
        {
            self.scopes.show(legacy);
        }
        if !crate::state::PREVIEW_LIMITS.contains(&self.settings.preview_limit) {
            self.settings.preview_limit = AppSettings::default().preview_limit;
        }
        if !self.last_grid.is_grid() {
            self.last_grid = ViewMode::PhotoGrid;
        }
        self.note_grid();
        match self.settings.startup_view {
            StartupView::Last => {}
            StartupView::Grid => self.view = self.last_grid,
            StartupView::Detail => self.view = ViewMode::Detail,
        }
        self
    }

    /// Record that the startup dialog for the running version has been presented.
    ///
    /// Record-on-show semantics: `seen_version` is set when the dialog is laid out in a UI pass
    /// (`dialogs::show`), not when the logic tick picks it — a host that quits before a visible
    /// frame does not burn the tour — and a crash while the dialog is up does not re-trigger it
    /// on every subsequent launch.
    pub fn record_startup_dialog_seen(&mut self) {
        self.seen_version = Some(env!("CARGO_PKG_VERSION").to_string());
    }
}

/// The filmstrip height read leniently: anything but a number is [`FILM_HEIGHT_MIN`] (the range is
/// [`UiState::sanitized`]'s).
fn lenient_film_height<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_f64().map_or(FILM_HEIGHT_MIN, |v| v as f32))
}

/// A generation number read leniently: what isn't a whole number that fits reads as 0, the
/// generation of settings from before the number was written.
fn lenient_generation<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0))
}

/// A list of ids read leniently: what isn't a list is none, and what isn't text in it is left out.
fn lenient_ids<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingCropReset {
    pub(crate) library: u64,
    pub(crate) interaction: u64,
    pub(crate) photo: lightcraft_catalog::PhotoId,
    /// The interaction's cancel comes back to a cropped photo: a cancel that finds it uncropped was restored from a
    /// commit made after the Reset.
    pub(crate) restores_crop: bool,
}

/// The engine interaction a UI gesture began, so the gesture cancels only that one. An automation client can
/// begin its own interaction in the middle of a drag (`develop.beginInteraction` ends the drag's); cancelling by
/// the control's id alone would then restore the client's settings instead of the drag's, and close its edit.
#[derive(Clone, Debug)]
pub struct InteractionOwner {
    serial: u64,
    /// Serials are session-local. Keep the original settings to distinguish sessions too.
    original: std::sync::Arc<lightcraft_develop::DevelopSettings>,
}

impl InteractionOwner {
    /// The owner of `interaction`, for the gesture that began it.
    pub fn of(interaction: &lightcraft_engine::Interaction) -> Self {
        Self { serial: interaction.serial, original: interaction.original.clone() }
    }

    /// Whether `interaction` is the one this owner began.
    pub fn owns(&self, interaction: &lightcraft_engine::Interaction) -> bool {
        interaction.serial == self.serial && std::sync::Arc::ptr_eq(&interaction.original, &self.original)
    }

    /// Whether the session's live interaction is this one. `false` once another client replaced it, so the
    /// gesture that began it has nothing left to cancel.
    pub fn is_live(&self, session: &lightcraft_engine::Session) -> bool {
        session.interaction.as_ref().is_some_and(|interaction| self.owns(interaction))
    }
}

/// A shared slider owns both its control and the specific engine interaction it began.
#[derive(Clone, Debug)]
pub struct SliderInteraction {
    pub(crate) control: &'static str,
    pub(crate) owner: InteractionOwner,
}

impl SliderInteraction {
    pub(crate) fn same_drag(&self, other: &Self) -> bool {
        self.control == other.control
            && self.owner.serial == other.owner.serial
            && std::sync::Arc::ptr_eq(&self.owner.original, &other.owner.original)
    }
}

/// The navigation/document/modal/panel state a gesture was admitted under. The same automation
/// id can mean a different control after any of these changes; the request is canceled rather
/// than retargeted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GestureFrame {
    pub(crate) view: crate::state::ViewMode,
    pub(crate) active: Option<lightcraft_catalog::PhotoId>,
    pub(crate) library: u64,
    pub(crate) dialog: Option<std::mem::Discriminant<crate::state::Dialog>>,
    pub(crate) left_panel: bool,
    pub(crate) right: crate::state::RightPanel,
    pub(crate) presets: bool,
    pub(crate) filmstrip: bool,
}

/// A pointer press delivered to the UI, kept so a canceled gesture knows that a button is down.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InjectedPress {
    pub(crate) button: egui::PointerButton,
}

/// A file `ui.dropFiles` delivers as dropped, as a real OS drop arrives in `raw.dropped_files`.
#[derive(Debug)]
pub(crate) struct InjectedDrop(pub(crate) std::path::PathBuf);

impl egui::DroppedFile for InjectedDrop {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }

    #[cfg(target_arch = "wasm32")]
    fn bytes_async(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + '_>> {
        Box::pin(async { Err("the web build has no files to read".to_string()) })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::{ClippingEnd, ClippingWarnings, UiState};

    /// Issue #3888: a settings file saved with the clipping warnings on (as one from before #3638,
    /// when J only drew a frame) opens with them off; the other saved view settings still load.
    #[test]
    fn clipping_warnings_are_not_restored_from_settings() {
        // both values: one of them is the default, which would pass without reading the setting
        for histogram in [true, false] {
            let saved = json!({"showClipping": true, "histogram": histogram});
            let ui = serde_json::from_value::<UiState>(saved).expect("deserialize").sanitized();
            assert!(!ui.show_clipping.any(), "a saved showClipping must not turn the warnings on");
            assert_eq!(ui.histogram, histogram, "the other saved view settings still load");
        }
    }

    /// Builds from before the warnings could be shown for one end read `showClipping` as a bool, and set the whole
    /// settings file aside for anything else.
    #[test]
    fn settings_saved_with_one_clipping_warning_on_still_load_in_older_builds() {
        for end in [ClippingEnd::Shadows, ClippingEnd::Highlights] {
            let ui = UiState { show_clipping: ClippingWarnings::One(end), thumb_size: 210.0, ..Default::default() };
            let saved: serde_json::Value = serde_json::from_slice(&crate::docking::encode_prefs(&ui).unwrap()).unwrap();
            assert!(saved["showClipping"].is_boolean(), "{end:?}: {}", saved["showClipping"]);
            assert_eq!(saved["thumbSize"], json!(210.0), "the other settings are saved as they are");
        }
    }

    /// A rename left open when the app closes doesn't come back on the next launch.
    #[test]
    fn an_open_mask_component_rename_is_not_saved() {
        let ui = UiState { renaming_component: Some((1, 0, "Sky".into())), ..Default::default() };
        let saved = serde_json::to_value(&ui).unwrap();
        assert_eq!(serde_json::from_value::<UiState>(saved).unwrap().renaming_component, None);
    }

    /// The control channel goes through the same serde as the settings file: `ui.inspect` shows
    /// the clipping warnings, `ui.set` turns them on and off, and another `ui.set` keeps them.
    #[test]
    fn control_channel_reads_and_sets_clipping_warnings() {
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let mut h = crate::headless::Headless::new(app, [480.0, 320.0], 1.0);
        let t = Duration::from_secs(10);
        let shown = |h: &mut crate::headless::Headless| h.request("ui.inspect", json!({}), t)["result"]["ui"]["showClipping"].clone();
        assert_eq!(shown(&mut h), json!(false));
        let r = h.request("ui.set", json!({"showClipping": true}), t);
        assert_eq!(r["result"]["showClipping"], json!(true), "{r}");
        assert!(h.app.ui.show_clipping.any());
        assert_eq!(shown(&mut h), json!(true));
        h.request("ui.set", json!({"histogram": true}), t);
        assert!(h.app.ui.show_clipping.any(), "a ui.set of another field keeps the warnings on");
        h.request("ui.set", json!({"showClipping": false}), t);
        assert!(!h.app.ui.show_clipping.any());
        // one end alone
        h.request("ui.set", json!({"showClipping": "highlights"}), t);
        assert_eq!(shown(&mut h), json!("highlights"));
        assert_eq!([ClippingEnd::Shadows, ClippingEnd::Highlights].map(|end| h.app.ui.show_clipping.shows(end)), [false, true]);
    }
}

#[cfg(test)]
mod scope_stack_tests {
    use super::{Scope, ScopeStack};

    #[test]
    fn unlocking_the_crop_keeps_the_scope_area_until_the_frame_changes() {
        use super::ScopeRegion;
        use serde_json::json;

        let mut session = lightcraft_engine::Session::with_demo();
        let photo = session.active().unwrap();
        session.execute("crop.aspect", &json!({"aspect": [1, 1]})).unwrap();
        let settings = session.develop_of(photo).unwrap();
        let region = ScopeRegion {
            library: session.library_generation(),
            photo: Some(photo),
            area: lightcraft_engine::scope::ScopeArea::new([0.1, 0.2, 0.5, 0.9]),
            frame: ScopeRegion::frame_key(&settings),
            selecting: false,
        };
        session.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
        let unlocked = session.develop_of(photo).unwrap();
        assert!(unlocked.crop.aspect.is_none());
        assert_eq!(unlocked.crop.geometry, settings.crop.geometry);
        assert!(region.for_session(&session).area.is_some());
        session.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap();
        assert!(region.for_session(&session).area.is_none());
    }

    /// Hiding the front scope brings the next one in order forward, else the previous; hiding another leaves it.
    #[test]
    fn hiding_the_front_picks_the_next_then_the_previous() {
        let mut s = ScopeStack::default();
        s.show(Scope::Vectorscope);
        s.show(Scope::Waveform);
        assert_eq!(s.front(), Some(Scope::Waveform), "the one shown last is in front");
        s.hide(Scope::Waveform);
        assert_eq!((s.front(), s.on()), (Some(Scope::Vectorscope), &[Scope::Vectorscope][..]), "no next: the previous");
        s.show(Scope::Waveform);
        assert!(s.bring_to_front(Scope::Vectorscope));
        s.hide(Scope::Waveform);
        assert_eq!(s.front(), Some(Scope::Vectorscope), "hiding another leaves the front");
        s.hide(Scope::Vectorscope);
        assert!(s.is_empty() && s.front().is_none());
        assert!(!s.bring_to_front(Scope::Waveform), "off: refused");
        assert!(s.front().is_none());
    }

    /// A hand-edited file cannot break the invariants.
    #[test]
    fn a_hand_edited_stack_is_made_consistent() {
        let s: ScopeStack = serde_json::from_str(r#"{"on":["waveform","waveform","vectorscope"],"front":"waveform"}"#).unwrap();
        assert_eq!(s.on(), &[Scope::Waveform, Scope::Vectorscope]);
        let s: ScopeStack = serde_json::from_str(r#"{"on":[],"front":"waveform"}"#).unwrap();
        assert!(s.is_empty() && s.front().is_none(), "a front that is not on");
        let s: ScopeStack = serde_json::from_str(r#"{"on":["vectorscope"]}"#).unwrap();
        assert_eq!(s.front(), Some(Scope::Vectorscope), "some scope is in front when any is on");
    }
}
