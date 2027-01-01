//! Design tokens (colours, sizes, fonts). The surfaces are layered by design (canvas, field, panel,
//! control, hover, pressed), each a clear step from the one below, and the tests in this file hold
//! those relations; everything is our own code.
//!
//! Themes come in two families, picked by the Appearance Mode setting (Settings ▸ Interface):
//! - dark: **Charcoal** (the default dark look) and **Midnight** (near black);
//! - light: **Silver** (light grey chrome) and **Paper** (near white).

use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals};

pub const FONT_SEMIBOLD: &str = "semibold";
const WEB_CHINESE_FONT: &str = "web Noto Sans CJK SC";

/// Shared colour-label palette for badges, thumbnail surrounds and feedback.
pub fn label_color(label: lightcraft_catalog::ColorLabel) -> Color32 {
    use lightcraft_catalog::ColorLabel;
    match label {
        ColorLabel::Red => Color32::from_rgb(222, 72, 72),
        ColorLabel::Yellow => Color32::from_rgb(232, 196, 58),
        ColorLabel::Green => Color32::from_rgb(88, 176, 92),
        ColorLabel::Blue => Color32::from_rgb(72, 130, 222),
        ColorLabel::Purple => Color32::from_rgb(158, 100, 210),
    }
}

/// A translucent label colour over thumbnail chrome; selection remains brighter.
pub fn label_background(base: Color32, label: Option<lightcraft_catalog::ColorLabel>, selected: bool) -> Color32 {
    label.map_or(base, |l| base.lerp_to_gamma(label_color(l), if selected { 0.32 } else { 0.22 }))
}

/// Label confirmations use a pale colour and dark text, distinct from neutral/error HUDs.
pub fn label_toast_colors(label: lightcraft_catalog::ColorLabel) -> (Color32, Color32) {
    (Color32::WHITE.lerp_to_gamma(label_color(label), 0.3), Color32::from_rgb(36, 24, 24))
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    /// Top bar, side panels, bottom bar, tool strip.
    pub chrome: Color32,
    /// Photo canvas (detail view) and filmstrip.
    pub canvas: Color32,
    /// Grid background behind the cells.
    pub grid_bg: Color32,
    pub cell: Color32,
    pub cell_selected: Color32,
    /// A thumbnail's place while its picture is still being made: static, apart from the grid, the
    /// cells and the canvas in every theme.
    pub skeleton: Color32,
    /// The ring round the active photo (the grid's outer line, 3 pt): 3:1 or more against the grid
    /// and the square grid's cells. In the grid the photo itself is parted from it by
    /// [`Tokens::ring_inner`]. The filmstrip draws this colour at 2 pt, set apart from the photo by
    /// a gap and without the inner line.
    pub ring_active: Color32,
    /// The thin line (the grid's 1 pt) between the active photo and its ring: the ring's opposite,
    /// so the ring reads on a photo of any brightness. The filmstrip does not draw it.
    pub ring_inner: Color32,
    /// The ring round the other selected photos (the grid's 1.5 pt, against the active one's 3 pt):
    /// 3:1 or more against the grid. The filmstrip draws this colour at 1 pt, set apart from the
    /// photo by a gap.
    pub ring_selected: Color32,
    pub divider: Color32,
    pub inset: Color32,
    /// The scopes' plot surface: dark in every theme, so the traces keep the contrast they were chosen for.
    pub scope_plot: Color32,
    /// A scope's graticule lines on [`Tokens::scope_plot`]: 3:1 or more against it.
    pub scope_grid: Color32,
    /// The red channel's trace on [`Tokens::scope_plot`]: 3:1 or more against it.
    pub scope_red: Color32,
    /// The green channel's trace: 3:1 or more against [`Tokens::scope_plot`]; the three summed come out near neutral.
    pub scope_green: Color32,
    /// The blue channel's trace: 3:1 or more against [`Tokens::scope_plot`].
    pub scope_blue: Color32,
    pub field: Color32,
    pub field_border: Color32,
    pub button: Color32,
    pub button_border: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub tool_active: Color32,
    pub text: Color32,
    pub text_label: Color32,
    pub text_dim: Color32,
    pub text_disabled: Color32,
    /// Icon glyphs in the chrome.
    pub icon: Color32,
    pub track: Color32,
    pub thumb: Color32,
    pub thumb_hover: Color32,
    pub accent: Color32,
    /// The keyboard focus ring: 3:1 or more against the controls, their hover and pressed fills.
    /// The accent in the light themes; a lighter blue in the dark ones, where the accent is too dark.
    pub focus: Color32,
    pub star: Color32,
    pub pick: Color32,
    pub reject: Color32,
    /// Cautionary notices (e.g. a raw shown from its embedded preview): a muted amber; 4.5:1 or more
    /// as text on the chrome, canvas and field.
    pub caution: Color32,
    /// Error text and notices: 4.5:1 or more as text on the chrome, canvas and field.
    pub error: Color32,
    pub mask_overlay: Color32,
    // The Map view's marks. They are drawn on map tiles, which are pictures no theme changes, so every
    // theme starts from the same colours, picked to stand out on light streets, green parks and blue
    // water; a theme that needs others sets them here.
    /// A photo's pin, and the pins' legend dot.
    pub map_pin: Color32,
    /// A selected photo's pin, and a cluster badge with a selected photo in it.
    pub map_pin_selected: Color32,
    /// A cluster's badge.
    pub map_badge: Color32,
    /// The outline of a mark, and of a hovered one.
    pub map_edge: Color32,
    pub map_edge_hover: Color32,
    /// Text and dots on a mark, and dark text on the light selected badge.
    pub map_mark_text: Color32,
    pub map_mark_text_on_light: Color32,
    /// The selected-count bubble on a badge.
    pub map_selected_bubble: Color32,
    /// The tile credit: dark text on a light plate, as on the tiles it sits on.
    pub map_credit_text: Color32,
    pub map_credit_plate: Color32,
    /// A saved location's circle, a private one's, and the name written over the map.
    pub map_location: Color32,
    pub map_location_private: Color32,
    pub map_location_label: Color32,
    /// A track log, and the casing that lifts it off the tiles.
    pub map_track: Color32,
    pub map_track_casing: Color32,
    // Marks drawn over a photo (a thumbnail, a face crop, the canvas, the grading wheel) or on a dark
    // plate over one. No theme changes the picture under them, so every theme starts from the same
    // colours, picked to read on light and dark pictures alike; a theme that needs others sets them here.
    /// Lines, handles, ticks and strong text over a photo.
    pub photo_mark: Color32,
    /// The dark casing, plate or veil under a mark over a photo; translucent through [`Tokens::shade`].
    pub photo_shade: Color32,
    /// Text on a dark plate: 4.5:1 or more on [`Tokens::photo_plate`].
    pub photo_text: Color32,
    /// Quieter text on a dark plate, and a mark at rest: 4.5:1 or more on [`Tokens::photo_plate`].
    pub photo_text_dim: Color32,
    /// The plate behind a face's name.
    pub photo_plate: Color32,
    /// A selection outline, a hovered handle and a guide: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_accent: Color32,
    /// A fill under a white mark (a selected pin, a check disc): 4.5:1 or more for [`Tokens::photo_mark`].
    pub photo_accent_fill: Color32,
    /// The straighten and upright guide: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_guide: Color32,
    /// A focus point and "include" strokes: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_include: Color32,
    /// "Exclude" strokes: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_exclude: Color32,
    /// A caution glyph over a photo or a dark plate: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_caution: Color32,
    /// A reject flag over a photo or a dark plate: 3:1 or more on [`Tokens::photo_shade`].
    pub photo_reject: Color32,
    /// A badge's fill under [`Tokens::photo_mark`] text: 4.5:1 or more for the text.
    pub photo_error: Color32,
    /// Text and marks on the accent: 4.5:1 or more on it.
    pub on_accent: Color32,
    // Graphs drawn on the panel: the curve graph on the canvas, the histogram on the field, the channel
    // rings on the chrome.
    /// A neutral line: 3:1 or more on the canvas, field and chrome.
    pub plot_line: Color32,
    /// A division that carries meaning (a stop line, SDR white): 3:1 or more on the canvas and field.
    pub plot_mark: Color32,
    /// The area under a curve, decorative; the caller sets its translucency.
    pub plot_fill: Color32,
    /// A decorative grid line.
    pub plot_grid: Color32,
    /// The red channel: 3:1 or more on the canvas, field and chrome.
    pub plot_red: Color32,
    /// The green channel: 3:1 or more on the canvas, field and chrome.
    pub plot_green: Color32,
    /// The blue channel: 3:1 or more on the canvas, field and chrome.
    pub plot_blue: Color32,
    // Paper, swatches and the blank map, the same in every theme: the print page and the proof surround
    // are paper.
    /// The print page's margin guides.
    pub page_guide: Color32,
    /// The outline of a cell on the print page.
    pub page_cell: Color32,
    /// The print page's grid.
    pub page_grid: Color32,
    /// The fill where a photo on the print page is still to come.
    pub page_photo: Color32,
    /// The fill of a place with no photo on the print page.
    pub page_empty: Color32,
    /// The surround of a proof.
    pub proof_surround: Color32,
    /// Text on [`Tokens::proof_surround`].
    pub proof_text: Color32,
    /// The border of a colour swatch, which shows a user's colour whatever the theme.
    pub swatch_border: Color32,
    /// The map where no tile is drawn.
    pub map_blank: Color32,
    /// Text on [`Tokens::map_blank`].
    pub map_blank_text: Color32,
    // The frame-rate HUD's graph, always drawn on a dark plate: a bar per frame and two reference lines.
    /// The waiting part of a frame within 60 fps, and the 60 fps line.
    pub hud_good: Color32,
    /// The waiting part of a frame slower than 60 fps but within 30.
    pub hud_slow: Color32,
    /// The waiting part of a frame slower than 30 fps, and the 30 fps line.
    pub hud_late: Color32,
    /// The UI thread's CPU part of a frame.
    pub hud_busy: Color32,
    // metrics (points)
    pub top_bar_h: f32,
    pub bottom_bar_h: f32,
    pub panel_w: f32,
    pub strip_w: f32,
    pub slider_row_h: f32,
    pub section_h: f32,
}

/// An interface theme. Each belongs to the dark or the light family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeKind {
    #[default]
    Charcoal,
    Midnight,
    Silver,
    Paper,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 4] = [ThemeKind::Charcoal, ThemeKind::Midnight, ThemeKind::Silver, ThemeKind::Paper];

    pub fn is_dark(self) -> bool {
        matches!(self, ThemeKind::Charcoal | ThemeKind::Midnight)
    }

    /// The theme's id (settings value and command suffix).
    pub fn id(self) -> &'static str {
        match self {
            ThemeKind::Charcoal => "charcoal",
            ThemeKind::Midnight => "midnight",
            ThemeKind::Silver => "silver",
            ThemeKind::Paper => "paper",
        }
    }

    /// The English display name.
    pub fn label(self) -> &'static str {
        match self {
            ThemeKind::Charcoal => "Charcoal",
            ThemeKind::Midnight => "Midnight",
            ThemeKind::Silver => "Silver",
            ThemeKind::Paper => "Paper",
        }
    }
}

impl Default for Tokens {
    fn default() -> Self {
        Tokens {
            chrome: Color32::from_rgb(0x1d, 0x1d, 0x1d),
            canvas: Color32::from_rgb(0x12, 0x12, 0x12),
            grid_bg: Color32::from_rgb(0x0f, 0x0f, 0x0f),
            cell: Color32::from_rgb(0x1c, 0x1c, 0x1c),
            cell_selected: Color32::from_rgb(0x2d, 0x2d, 0x2d),
            skeleton: Color32::from_rgb(0x25, 0x25, 0x25),
            ring_active: Color32::from_rgb(0xff, 0xff, 0xff),
            ring_inner: Color32::from_rgb(0x00, 0x00, 0x00),
            ring_selected: Color32::from_rgb(0xc0, 0xc0, 0xc0),
            divider: Color32::from_rgb(0x2c, 0x2c, 0x2c),
            inset: Color32::from_rgb(0x26, 0x26, 0x26),
            scope_plot: Color32::from_rgb(0x10, 0x12, 0x17),
            scope_grid: Color32::from_rgb(0x7a, 0x7e, 0x88),
            scope_red: Color32::from_rgb(255, 70, 56),
            scope_green: Color32::from_rgb(52, 224, 84),
            scope_blue: Color32::from_rgb(60, 96, 255),
            field: Color32::from_rgb(0x16, 0x16, 0x16),
            field_border: Color32::from_rgb(0x3c, 0x3c, 0x3c),
            button: Color32::from_rgb(0x2f, 0x2f, 0x2f),
            button_border: Color32::from_rgb(0x4c, 0x4c, 0x4c),
            hover: Color32::from_rgb(0x3a, 0x3a, 0x3a),
            pressed: Color32::from_rgb(0x48, 0x48, 0x48),
            tool_active: Color32::from_rgb(0x13, 0x36, 0x60),
            text: Color32::from_rgb(0xe2, 0xe2, 0xe2),
            text_label: Color32::from_rgb(0xbc, 0xbc, 0xbc),
            text_dim: Color32::from_rgb(0xa6, 0xa6, 0xa6),
            text_disabled: Color32::from_rgb(0x5c, 0x5c, 0x5c),
            icon: Color32::from_rgb(0x9a, 0x9a, 0x9a),
            track: Color32::from_rgb(0x5a, 0x5a, 0x5a),
            thumb: Color32::from_rgb(0xa0, 0xa0, 0xa0),
            thumb_hover: Color32::from_rgb(0xe0, 0xe0, 0xe0),
            accent: Color32::from_rgb(0x01, 0x65, 0xdd),
            focus: Color32::from_rgb(0x5a, 0x9b, 0xff),
            star: Color32::from_rgb(0xd8, 0xd8, 0xd8),
            pick: Color32::from_rgb(0xf0, 0xf0, 0xf0),
            reject: Color32::from_rgb(0xe0, 0x4a, 0x4a),
            caution: Color32::from_rgb(0xe3, 0xa8, 0x3c),
            error: Color32::from_rgb(0xe8, 0x65, 0x5a),
            mask_overlay: Color32::from_rgba_unmultiplied(0xe0, 0x20, 0x30, 110),
            map_pin: Color32::from_rgb(255, 115, 0),
            map_pin_selected: Color32::from_rgb(255, 204, 0),
            map_badge: Color32::from_rgb(240, 100, 20),
            map_edge: Color32::from_black_alpha(170),
            map_edge_hover: Color32::WHITE,
            map_mark_text: Color32::WHITE,
            map_mark_text_on_light: Color32::BLACK,
            map_selected_bubble: Color32::from_rgb(30, 110, 230),
            map_credit_text: Color32::from_gray(38),
            map_credit_plate: Color32::from_rgba_premultiplied(205, 205, 205, 205),
            map_location: Color32::from_rgb(255, 204, 0),
            map_location_private: Color32::from_rgb(230, 80, 80),
            map_location_label: Color32::from_gray(20),
            map_track: Color32::from_rgb(0xff, 0x3d, 0x8b),
            map_track_casing: Color32::from_rgba_premultiplied(0x10, 0x10, 0x18, 0xb0),
            photo_mark: Color32::WHITE,
            photo_shade: Color32::BLACK,
            photo_text: Color32::from_rgb(0xe2, 0xe2, 0xe2),
            photo_text_dim: Color32::from_gray(190),
            photo_plate: Color32::from_gray(56),
            photo_accent: Color32::from_rgb(110, 160, 255),
            photo_accent_fill: Color32::from_rgb(1, 101, 221),
            photo_guide: Color32::from_rgb(255, 196, 40),
            photo_include: Color32::from_rgb(90, 230, 110),
            photo_exclude: Color32::from_rgb(230, 60, 60),
            photo_caution: Color32::from_rgb(0xe3, 0xa8, 0x3c),
            photo_reject: Color32::from_rgb(0xe0, 0x4a, 0x4a),
            photo_error: Color32::from_rgb(170, 60, 50),
            on_accent: Color32::WHITE,
            plot_line: Color32::from_rgb(0xe1, 0xe1, 0xe1),
            plot_mark: Color32::from_rgb(0x96, 0x96, 0x96),
            plot_fill: Color32::from_rgb(0x78, 0x78, 0x78),
            plot_grid: Color32::from_rgb(0x34, 0x34, 0x34),
            plot_red: Color32::from_rgb(0xdd, 0x33, 0x33),
            plot_green: Color32::from_rgb(0x33, 0xbb, 0x55),
            plot_blue: Color32::from_rgb(0x33, 0x77, 0xee),
            page_guide: Color32::from_rgb(90, 160, 240),
            page_cell: Color32::from_rgba_unmultiplied(120, 150, 190, 150),
            page_grid: Color32::from_rgba_unmultiplied(120, 120, 120, 70),
            page_photo: Color32::from_gray(52),
            page_empty: Color32::from_gray(200),
            proof_surround: Color32::from_gray(238),
            proof_text: Color32::from_gray(60),
            swatch_border: Color32::from_gray(128),
            map_blank: Color32::from_rgb(214, 218, 222),
            map_blank_text: Color32::from_rgb(90, 96, 104),
            hud_good: Color32::from_rgb(110, 190, 110),
            hud_slow: Color32::from_rgb(235, 160, 60),
            hud_late: Color32::from_rgb(230, 80, 70),
            hud_busy: Color32::from_rgb(90, 150, 240),
            top_bar_h: 42.0,
            bottom_bar_h: 48.0,
            panel_w: 270.0,
            strip_w: 48.0,
            slider_row_h: 45.0,
            section_h: 57.0,
        }
    }
}

impl Tokens {
    /// The tokens of `kind`. Metrics are shared; only colours change.
    pub fn for_kind(kind: ThemeKind) -> Tokens {
        let rgb = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        let base = Tokens::default();
        match kind {
            ThemeKind::Charcoal => base,
            ThemeKind::Midnight => Tokens {
                chrome: rgb(0x161616),
                canvas: rgb(0x0a0a0a),
                grid_bg: rgb(0x080808),
                cell: rgb(0x121212),
                cell_selected: rgb(0x262626),
                skeleton: rgb(0x1d1d1d),
                divider: rgb(0x262626),
                inset: rgb(0x202020),
                field: rgb(0x0e0e0e),
                field_border: rgb(0x333333),
                button: rgb(0x262626),
                button_border: rgb(0x404040),
                hover: rgb(0x313131),
                pressed: rgb(0x404040),
                tool_active: rgb(0x0f325c),
                text_dim: rgb(0x9e9e9e),
                ..base
            },
            ThemeKind::Silver => Tokens {
                ring_active: rgb(0x141414),
                ring_inner: rgb(0xffffff),
                ring_selected: rgb(0x4a4a4a),
                chrome: rgb(0xe6e6e6),
                canvas: rgb(0xcfcfcf),
                grid_bg: rgb(0xd9d9d9),
                cell: rgb(0xcbcbcb),
                cell_selected: rgb(0xb8b8b8),
                skeleton: rgb(0xa6a6a6),
                divider: rgb(0xc4c4c4),
                inset: rgb(0xdcdcdc),
                field: rgb(0xf0f0f0),
                field_border: rgb(0xb8b8b8),
                button: rgb(0xffffff),
                button_border: rgb(0xb0b0b0),
                hover: rgb(0xd6d6d6),
                pressed: rgb(0xbebebe),
                tool_active: rgb(0xb6c9e1),
                text: rgb(0x1c1c1c),
                text_label: rgb(0x383838),
                text_dim: rgb(0x484848),
                text_disabled: rgb(0xa2a2a2),
                icon: rgb(0x555555),
                track: rgb(0xa8a8a8),
                thumb: rgb(0x5e5e5e),
                thumb_hover: rgb(0x262626),
                accent: rgb(0x0a62d0),
                focus: rgb(0x0a62d0),
                star: rgb(0x3a3a3a),
                pick: rgb(0x2a2a2a),
                reject: rgb(0xc83434),
                caution: rgb(0x7a4f08),
                error: rgb(0xa42424),
                plot_line: rgb(0x262626),
                plot_mark: rgb(0x5a5a5a),
                plot_grid: rgb(0xb4b4b4),
                plot_red: rgb(0xb82020),
                plot_green: rgb(0x1c7034),
                plot_blue: rgb(0x1f5bc4),
                ..base
            },
            ThemeKind::Paper => Tokens {
                ring_active: rgb(0x141414),
                ring_inner: rgb(0xffffff),
                ring_selected: rgb(0x4a4a4a),
                chrome: rgb(0xfafafa),
                canvas: rgb(0xececec),
                grid_bg: rgb(0xf2f2f2),
                cell: rgb(0xe8e8e8),
                cell_selected: rgb(0xd2d2d2),
                skeleton: rgb(0xbcbcbc),
                divider: rgb(0xe0e0e0),
                inset: rgb(0xf0f0f0),
                field: rgb(0xffffff),
                field_border: rgb(0xcccccc),
                button: rgb(0xebebeb),
                button_border: rgb(0xc6c6c6),
                hover: rgb(0xdcdcdc),
                pressed: rgb(0xc6c6c6),
                tool_active: rgb(0xc5d9f1),
                text: rgb(0x161616),
                text_label: rgb(0x343434),
                text_dim: rgb(0x5a5a5a),
                text_disabled: rgb(0xababab),
                icon: rgb(0x585858),
                track: rgb(0xbdbdbd),
                thumb: rgb(0x606060),
                thumb_hover: rgb(0x202020),
                accent: rgb(0x0a62d0),
                focus: rgb(0x0a62d0),
                star: rgb(0x3a3a3a),
                pick: rgb(0x2a2a2a),
                reject: rgb(0xc83434),
                caution: rgb(0x7a4f08),
                error: rgb(0xa42424),
                plot_line: rgb(0x262626),
                plot_mark: rgb(0x5a5a5a),
                plot_grid: rgb(0xb4b4b4),
                plot_red: rgb(0xb82020),
                plot_green: rgb(0x1c7034),
                plot_blue: rgb(0x1f5bc4),
                ..base
            },
        }
    }

    /// [`Tokens::photo_mark`] at `alpha` (what `Color32::from_white_alpha` gave).
    pub fn mark(&self, alpha: u8) -> Color32 {
        self.photo_mark.gamma_multiply_u8(alpha)
    }
    /// [`Tokens::photo_shade`] at `alpha` (what `Color32::from_black_alpha` gave).
    pub fn shade(&self, alpha: u8) -> Color32 {
        self.photo_shade.gamma_multiply_u8(alpha)
    }

    pub fn get(ctx: &egui::Context) -> Tokens {
        ctx.data(|d| d.get_temp::<Tokens>(egui::Id::NULL)).unwrap_or_default()
    }
    pub fn font(&self, size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn semibold(&self, size: f32) -> FontId {
        FontId::new(size, FontFamily::Name(FONT_SEMIBOLD.into()))
    }
    /// The font of a type role. Text with a job takes its role here; `font` and `semibold` stay
    /// for panels not yet moved and for drawn surfaces that compute a size.
    pub fn role(ui: &egui::Ui, role: craft::theme::TypeRole) -> FontId {
        Self::role_font(role, craft::ui::runtime::env::Env::of(ui).tokens.typography.get(role))
    }
    /// [`Self::role`] where only the context is at hand (an area, a tooltip or a painter outside a `Ui`): the role as
    /// the app's root sets it.
    pub fn role_ctx(ctx: &egui::Context, role: craft::theme::TypeRole) -> FontId {
        Self::role_font(role, craft::ui::runtime::env::Env::of_root(ctx).tokens.typography.get(role))
    }
    /// The role's face from the framework, at the size LightCraft sets for it ([`crate::app::role_size`]).
    fn role_font(role: craft::theme::TypeRole, style: craft::theme::TypeStyle) -> FontId {
        let family = match style.font {
            craft::theme::FontSlot::Ui => FontFamily::Proportional,
            craft::theme::FontSlot::Mono => FontFamily::Monospace,
            craft::theme::FontSlot::UiSemibold | craft::theme::FontSlot::UiCondensed => FontFamily::Name(FONT_SEMIBOLD.into()),
        };
        FontId::new(crate::app::role_size(role).unwrap_or(style.size), family)
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    install_fonts_with_chinese(ctx, None);
}

/// Install the browser's separately downloaded Chinese face alongside the embedded faces,
/// without OS system font fallback (for headless views, scratch contexts, and tests).
pub fn install_fonts_with_chinese(ctx: &egui::Context, chinese: Option<&Arc<FontData>>) {
    let definitions = font_definitions_with_chinese(lightcraft_engine::CRAFT_FONTS, chinese);
    ctx.data_mut(|d| d.insert_temp(installed_fonts_id(), Arc::new(definitions.clone())));
    ctx.set_fonts(definitions);
}

/// Install the app's fonts together with on-demand OS system font fallback (non-WASM) so Indic
/// and other scripts not covered by `CRAFT_FONTS` still render without boxes on desktop.
///
/// `candidates` names the files to try: `SystemCandidates` in the app, a fixed list in tests.
///
/// Note: on-demand faces register asynchronously over a couple of UI passes (and after Linux's
/// fontconfig scan for CJK), because `craft::ui::fonts` does not expose a pending-face query.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_fonts_with_os_fallback(ctx: &egui::Context, chinese: Option<&Arc<FontData>>, candidates: Arc<dyn craft::ui::fonts::FontCandidates>) {
    install_fonts_with_craft_and_os_fallback(ctx, chinese, lightcraft_engine::CRAFT_FONTS, candidates);
}

#[cfg(not(target_arch = "wasm32"))]
fn install_fonts_with_craft_and_os_fallback(
    ctx: &egui::Context,
    chinese: Option<&Arc<FontData>>,
    craft: &'static [lightcraft_engine::CraftFont],
    candidates: Arc<dyn craft::ui::fonts::FontCandidates>,
) {
    use craft::ui::fonts::{OnDemandFonts, han_for_locale};
    let definitions = font_definitions_with_chinese(craft, chinese);
    ctx.data_mut(|d| d.insert_temp(installed_fonts_id(), Arc::new(definitions.clone())));
    ctx.set_fonts(definitions);
    let os_locale = craft::i18n::Region::system();
    let han = han_for_locale(crate::i18n::language().code(), Some(os_locale.time.as_str()));
    OnDemandFonts::new(candidates, han).install(ctx);
}

/// Install the UI font stack with served craft-fonts faces (`fonts/ui/`) fetched on demand via
/// `fetcher` (used on WASM; also exercised directly by tests). The fonts the web host lists (`host`) come before the
/// app's served faces for the same script, as the host asked for them, and after the embedded ones and `chinese`: those
/// draw their script before a host's font is there, and it isn't to change once a file arrives for some other text. They
/// have no bold style, so bold text of their script can change to a host's font.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn install_fonts_with_served(
    ctx: &egui::Context,
    chinese: Option<&Arc<FontData>>,
    craft: &'static [lightcraft_engine::CraftFont],
    host: &[lightcraft_engine::ServedFace],
    served: &'static [lightcraft_engine::ServedFace],
    fetcher: Option<Arc<dyn craft::ui::fonts::FontFetcher>>,
) {
    use craft::ui::fonts::{Family, FontRef, I18nScripts, NoCandidates, OnDemandFonts, SystemFonts, UiFonts, han_for_locale};
    let embedded: Vec<craft_fonts_build::EmbeddedFace> = craft
        .iter()
        .map(|f| craft_fonts_build::EmbeddedFace { family: f.family, style: f.style, scripts: f.scripts, index: 0, bytes: f.bytes, role: None })
        .collect();
    let language = crate::i18n::language();
    // The initial downloads are planned before we insert the separately loaded SC face.
    // Preserve the Han locale, but do not request another face for its covered script.
    struct BrowserScripts {
        chinese_loaded: bool,
    }
    impl craft::ui::fonts::LanguageScripts for BrowserScripts {
        fn scripts(&self, language: &str) -> Vec<&'static str> {
            let mut scripts = I18nScripts.scripts(language);
            if self.chinese_loaded {
                scripts.retain(|s| !matches!(*s, "Hani" | "Hans" | "Hant"));
            }
            scripts
        }
        fn han(&self, language: &str) -> Option<craft::i18n::Han> {
            I18nScripts.han(language)
        }
    }
    let prefer_chinese = chinese.is_some() && matches!(language.script(), "Hans" | "Hant");
    let scripts = BrowserScripts { chinese_loaded: prefer_chinese };
    let mut fonts = UiFonts::new(&scripts)
        .ui_language(language.code())
        .family(Family::monospace())
        .family(Family::named(FONT_SEMIBOLD).weight(600))
        .craft_faces(&embedded)
        .served_faces(host)
        .served_faces(served)
        .system_fonts(SystemFonts::Off);
    if let Some(fetcher) = fetcher {
        fonts = fonts.fetcher(fetcher);
    }
    // app_face replaces the suite's primary faces. Insert the separate SC fallback into
    // the built stack instead, so the served loader also retains this order after a fetch.
    let mut stack = fonts.stack();
    if let Some(data) = chinese {
        let japanese: Vec<_> = embedded
            .iter()
            .filter(|face| face.has_script("Jpan"))
            .map(|face| face.name())
            .chain(host.iter().chain(served).filter(|face| face.has_script("Jpan")).map(|face| face.name()))
            .collect();
        // (a host's Traditional Chinese font stays first: this face isn't made for that script)
        let host_simplified: Vec<_> = host.iter().filter(|face| face.has_script("Hans") || face.has_script("Hani")).map(|face| face.name()).collect();
        for (family, bold) in [(FontRef::proportional(), false), (FontRef::named(FONT_SEMIBOLD), true), (FontRef::monospace(), false)] {
            let chain = stack.chain(&family);
            let is_one = |name: &str, faces: &[String]| faces.iter().any(|face| name.starts_with(face.as_str()));
            let index = chain
                .iter()
                .position(|name| (prefer_chinese && is_one(name, &japanese)) || (!bold && is_one(name, &host_simplified)))
                .unwrap_or(chain.len());
            stack.insert(&family, index, WEB_CHINESE_FONT, FontData::clone(data));
        }
    }
    // UiFonts omits the optional egui monochrome faces. Keep both at fallback priority.
    let defaults = FontDefinitions::default();
    for name in ["NotoEmoji-Regular", "emoji-icon-font"] {
        if let Some(data) = defaults.font_data.get(name) {
            for family in [FontRef::proportional(), FontRef::named(FONT_SEMIBOLD), FontRef::monospace()] {
                stack.insert(&family, stack.chain(&family).len(), name, FontData::clone(data));
            }
        }
    }
    stack.install(ctx);
    OnDemandFonts::new(Arc::new(NoCandidates), han_for_locale(language.code(), None)).install(ctx);
    let definitions = stack.flat_definitions();
    ctx.data_mut(|d| d.insert_temp(installed_fonts_id(), Arc::new(definitions)));
}

fn installed_fonts_id() -> egui::Id {
    egui::Id::unique("lightcraft-installed-fonts")
}

/// The framework lays its text out by what it knows of the fonts installed through it: whether a `semibold` family
/// exists (strong text, titles and section headers draw in it, else in the regular face) and the leading face's
/// line height (control and row heights). LightCraft installs its own definitions, which the framework never sees,
/// so its headings drew regular and its rows short. Installing the framework's default stack first records those
/// facts: its proportional face is the same Inter, and its `semibold` family has the same name as
/// [`FONT_SEMIBOLD`]. LightCraft's definitions then replace the stack's faces. (A framework gap: an app with its own
/// font definitions has no call that records them; see the port's framework-gaps.md.)
///
/// Once per context, before a pass (`LightcraftApp::try_install_framework`): inside a pass the framework's install asks
/// for the pass to be run again. LightCraft's own definitions, when they are installed already, go back at once.
pub fn tell_framework_fonts(ctx: &egui::Context) {
    use craft::ui::fonts::{I18nScripts, UiFonts};
    let told = egui::Id::unique("lightcraft-framework-fonts-told");
    if ctx.data(|d| d.get_temp::<bool>(told)).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(told, true));
    let _ = UiFonts::new(&I18nScripts).install(ctx);
    if let Some(definitions) = ctx.data(|d| d.get_temp::<Arc<FontDefinitions>>(installed_fonts_id())) {
        ctx.set_fonts(FontDefinitions::clone(&definitions));
    }
}

/// Inter remains the default UI face. Egui's default faces and craft-fonts cover other scripts;
/// the browser's separate Chinese face precedes Japanese faces within the CJK fallback list.
/// On desktop, [`install_fonts_with_os_fallback`] fills in installed system fonts on demand;
/// without OS fallback (web builds, headless views, and tests), CJK text without craft-fonts or
/// that separate face shows boxes.
pub fn font_definitions(craft: &'static [lightcraft_engine::CraftFont]) -> FontDefinitions {
    font_definitions_with_chinese(craft, None)
}

/// The web build keeps the large Simplified Chinese face outside the size-limited WASM module.
/// Prefer it for Chinese UI text, including Traditional Chinese until it has its own face.
pub fn font_definitions_with_chinese(craft: &'static [lightcraft_engine::CraftFont], chinese: Option<&Arc<FontData>>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("Inter".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-Regular.ttf"))));
    fonts.font_data.insert("Inter-SemiBold".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"))));
    // Craft-fonts faces in preference order for a family drawn in `style`.
    let fallback = |style: &str| {
        lightcraft_engine::fonts::ui_fallback(craft, crate::i18n::language().script(), style)
            .into_iter()
            .map(craft_font_name)
            .collect::<Vec<String>>()
    };
    let (mut regular, mut bold) = (fallback("Regular"), fallback("Bold"));
    for name in regular.iter().chain(bold.iter()) {
        if let Some(font) = craft.iter().find(|font| &craft_font_name(font) == name) {
            fonts.font_data.insert(name.clone(), Arc::new(FontData::from_static(font.bytes)));
        }
    }
    // A variable face holds every weight in its one file: strong text draws it heavier, from the
    // same bytes. A face with one fixed weight stays as it is.
    for name in &mut bold {
        let Some(font) = craft.iter().find(|font| &craft_font_name(font) == name) else { continue };
        let Some(heavier) = strong_weight(font.bytes) else { continue };
        *name = format!("{name} strong");
        fonts.font_data.insert(name.clone(), Arc::new(heavier));
    }
    let script = crate::i18n::language().script();
    let prefer_chinese = chinese.is_some() && matches!(script, "Hans" | "Hant");
    if let Some(font) = chinese {
        fonts.font_data.insert(WEB_CHINESE_FONT.into(), font.clone());
        if prefer_chinese {
            regular.insert(0, WEB_CHINESE_FONT.into());
            bold.insert(0, WEB_CHINESE_FONT.into());
        } else {
            regular.push(WEB_CHINESE_FONT.into());
            bold.push(WEB_CHINESE_FONT.into());
        }
    }
    let defaults: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut prop = vec!["Inter".to_string()];
    prop.extend(defaults.iter().cloned());
    prop.extend(regular);
    fonts.families.insert(FontFamily::Proportional, prop);
    let mut semi = vec!["Inter-SemiBold".to_string()];
    semi.extend(defaults);
    semi.extend(bold);
    fonts.families.insert(FontFamily::Name(FONT_SEMIBOLD.into()), semi);
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    let mut mono_fallback = fallback("Regular");
    if prefer_chinese {
        mono_fallback.insert(0, WEB_CHINESE_FONT.into());
    }
    if chinese.is_some() && !prefer_chinese {
        mono_fallback.push(WEB_CHINESE_FONT.into());
    }
    mono.extend(mono_fallback);
    fonts
}

/// The name the font credit gives the embedded craft-fonts: a phrase, so every catalog translates it.
pub(crate) const CRAFT_FONTS_GROUP: &str = "the craft-fonts families";

/// The font families used by this app instance, including the browser's separately loaded face.
///
/// The embedded craft-fonts are named as a group, not family by family: the list is long, and the About dialog
/// (which does not scroll) grew taller than a short window with it.
pub fn font_credits(chinese_loaded: bool) -> String {
    let mut families = vec!["Inter"];
    if !lightcraft_engine::CRAFT_FONTS.is_empty() {
        families.push(crate::i18n::tr(CRAFT_FONTS_GROUP));
    }
    if chinese_loaded && !lightcraft_engine::CRAFT_FONTS.iter().any(|f| f.family == "Noto Sans CJK SC") {
        families.push("Noto Sans CJK SC");
    }
    families.join(" / ")
}

/// The weight of strong text in a variable face, to go with Inter SemiBold.
const STRONG_WEIGHT: f32 = 600.0;

/// `bytes` as a face drawn at [`STRONG_WEIGHT`], when it is a variable font whose weight axis goes
/// heavier than the weight it draws at by default. The bytes are borrowed, not copied.
fn strong_weight(bytes: &'static [u8]) -> Option<FontData> {
    let face = FontData::from_static(bytes);
    let axis = face.variation_axes().into_iter().find(|axis| axis.tag.to_be_bytes() == *b"wght")?;
    let weight = STRONG_WEIGHT.min(axis.range.max);
    if weight.partial_cmp(&axis.default) != Some(std::cmp::Ordering::Greater) {
        return None;
    }
    let tweak = egui::FontTweak { coords: egui::epaint::text::VariationCoords::new([(axis.tag, weight)]), ..Default::default() };
    Some(face.tweak(tweak))
}

fn craft_font_name(f: &lightcraft_engine::CraftFont) -> String {
    format!("craft-fonts {} {}", f.family, f.style)
}

/// Points one mouse-wheel notch (a line) scrolls.
pub const WHEEL_LINE_POINTS: f32 = 100.0;

/// Share of its visible size one mouse-wheel notch scrolls the photo grid and the filmstrip (Lightroom
/// Classic: three notches move a photo from one edge to the other, at any window size).
pub const WHEEL_STRIP_SHARE: f32 = 1.0 / 3.0;

/// Zoom per wheel point (`exp(speed × points)`): egui's 1/200 at its stock 40-point notch, rescaled so
/// one notch still zooms the same amount now that it scrolls [`WHEEL_LINE_POINTS`].
pub const WHEEL_ZOOM_PER_POINT: f32 = 40.0 / 200.0 / WHEEL_LINE_POINTS;

fn theme_id() -> egui::Id {
    egui::Id::unique("lightcraft-theme")
}

/// The framework theme for `kind`: the suite default with LightCraft's own colours pinned on the framework's
/// surfaces, text, lines, hover and pressed fills and accent (selection, focus and text-selection looks stay the
/// framework's: suite-wide look changes come as a group, UI522), so framework panels, docks, dialogs and controls sit in the same
/// colours as LightCraft's own chrome (the suite default's lighter grey panels and dialogs looked like a different
/// app). One definition per theme for the life of the process, so the framework's token cache keeps its identity.
pub fn framework_theme(kind: ThemeKind) -> Option<Arc<craft::theme::ThemeDef>> {
    static THEMES: std::sync::OnceLock<Vec<Option<Arc<craft::theme::ThemeDef>>>> = std::sync::OnceLock::new();
    let all = THEMES.get_or_init(|| ThemeKind::ALL.iter().map(|&kind| build_framework_theme(kind).map(Arc::new)).collect());
    ThemeKind::ALL.iter().position(|&k| k == kind).and_then(|at| all.get(at)).cloned().flatten()
}

/// The dim behind a modal dialog: the window's colours at about 45%, as LightCraft's dialogs always dimmed it.
pub const SCRIM_ALPHA: u8 = 140;

// Fixed data colours: they show something that is not interface chrome, so no theme changes them. Each is named
// here (#5666) instead of sitting as a literal where it is drawn, and `fixed_data_colours_do_their_job`
// checks them. Colours that are computed (a hue wheel's mesh, a slider track's gradient) or picked by the user
// (a mask overlay, a print page, a slideshow backdrop) stay where they are made.

/// The keyline round a grading wheel: darker than every hue at the wheel's rim, in every theme.
pub const WHEEL_RIM: Color32 = Color32::from_gray(40);
/// The tint of an import thumbnail whose file can't be imported: the picture dimmed, not a theme colour.
pub const UNAVAILABLE_TINT: Color32 = Color32::from_gray(110);
/// The photo drawn in a theme card (Settings, Appearance): its own colours, the same in every theme. The sky.
pub const CARD_PHOTO_SKY: Color32 = Color32::from_rgb(0x6f, 0x8f, 0xb4);
/// The far hill of the theme card's photo.
pub const CARD_PHOTO_FAR_HILL: Color32 = Color32::from_rgb(0x4a, 0x55, 0x66);
/// The near hill of the theme card's photo.
pub const CARD_PHOTO_NEAR_HILL: Color32 = Color32::from_rgb(0x5a, 0x63, 0x72);
/// The ground of the theme card's photo.
pub const CARD_PHOTO_GROUND: Color32 = Color32::from_rgb(0x3d, 0x5a, 0x3a);
/// The first filmstrip thumbnail's colour in a theme card; each further one is 8 brighter in red.
pub const CARD_THUMB_BASE: [u8; 3] = [0x6f, 0x80, 0x8f];

fn build_framework_theme(kind: ThemeKind) -> Option<craft::theme::ThemeDef> {
    use craft::theme::{ColorToken as C, ModeSeeds, Rgba, ThemeId, Variants};
    let base = craft::theme::builtins().iter().find(|theme| theme.id.as_str() == craft::theme::SUITE_DEFAULT)?;
    let t = Tokens::for_kind(kind);
    let mut theme = base.clone();
    theme.id = ThemeId::parse(&format!("lightcraft.{}", kind.id())).ok()?;
    theme.name = format!("LightCraft {}", kind.label());
    theme.apps.clear();
    theme.mode_seeds = ModeSeeds::default();
    theme.seeds.neutral = Rgba::from(t.chrome);
    theme.seeds.accent = Rgba::from(t.accent);
    theme.variants = if kind.is_dark() { Variants::DarkOnly } else { Variants::LightOnly };
    let pins = if kind.is_dark() { &mut theme.pins.dark } else { &mut theme.pins.light };
    // (the suite default's own pins stay for every token not set here: its selection and focus looks among them)
    for (token, color) in [
        // the dock's tab strip: a shade darker than the panels, so the shown tab reads as part of its panel
        (C::SurfaceBackground, t.inset),
        (C::SurfaceChrome, t.chrome),
        (C::SurfacePanel, t.chrome),
        (C::SurfaceCanvas, t.canvas),
        (C::SurfaceSunken, t.field),
        (C::SurfaceControl, t.button),
        (C::TextNormal, t.text),
        (C::TextMuted, t.text_label),
        (C::TextFaint, t.text_dim),
        (C::TextDisabled, t.text_disabled),
        (C::LineDivider, t.divider),
        (C::LineBorder, t.field_border),
        (C::LineControlEdge, t.button_border),
        (C::StateHover, t.hover),
        (C::StatePressed, t.pressed),
        // AccentFill is derived from this indicator so text on accent fills stays readable.
        (C::AccentIndicator, t.accent),
    ] {
        pins.colors.insert(token, Rgba::from(color));
    }
    pins.colors.insert(C::SurfaceScrim, Rgba::BLACK.with_alpha(SCRIM_ALPHA));
    Some(theme)
}

/// The theme `ctx` is styled with (none before the first [`apply_kind`]).
pub fn current(ctx: &egui::Context) -> Option<ThemeKind> {
    ctx.data(|d| d.get_temp::<ThemeKind>(theme_id()))
}

/// Windows only: tell the window its theme again, the first time it has focus. A first theme that
/// reaches a focused window as it comes up changes the title's colour but not the caption's, so
/// with LightCraft dark on a light system the title is white on a light caption (it looks blank),
/// and light on dark is dark on dark, until focus next moves (#3381). The same command repaints
/// the caption once the window is up. A window that opens without focus shows the right colours
/// from the start.
pub fn refresh_window_on_first_focus(ctx: &egui::Context) {
    let done = egui::Id::unique("lightcraft-window-theme-refreshed");
    if !cfg!(target_os = "windows") || !ctx.input(|i| i.focused) || ctx.data(|d| d.get_temp::<bool>(done)).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(done, true));
    let theme = match ctx.theme() {
        egui::Theme::Dark => egui::SystemTheme::Dark,
        egui::Theme::Light => egui::SystemTheme::Light,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(theme));
}

/// Style `ctx` with the default theme.
pub fn apply(ctx: &egui::Context) {
    apply_kind(ctx, ThemeKind::default());
}

/// Style `ctx` with `kind`. The visuals go to both of egui's styles, so egui following the
/// system's dark/light setting on its own never swaps in its stock look.
pub fn apply_kind(ctx: &egui::Context, kind: ThemeKind) {
    // Keep photo zoom shortcuts from resizing egui itself.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    // A mouse wheel notch scrolls 100 points (egui's default 40 took 50+ notches through an open
    // Edit panel; Lightroom moves about this much per notch). Trackpads report points and are
    // unaffected.
    // A modifier-wheel (and the loupe's plain-wheel) zoom notch stays about 1.22x, as it was at 40 points.
    ctx.options_mut(|o| {
        o.input_options.line_scroll_speed = WHEEL_LINE_POINTS;
        o.input_options.scroll_zoom_speed = WHEEL_ZOOM_PER_POINT;
    });
    let t = Tokens::for_kind(kind);
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::NULL, t);
        d.insert_temp(theme_id(), kind);
    });
    let dark = kind.is_dark();
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = t.chrome;
    v.window_fill = t.chrome;
    v.extreme_bg_color = t.field;
    v.faint_bg_color = t.inset;
    v.window_stroke = Stroke::new(1.0, t.button_border);
    v.window_corner_radius = CornerRadius::same(6);
    v.menu_corner_radius = CornerRadius::same(6);
    v.selection.bg_fill = t.accent.gamma_multiply(0.6);
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.override_text_color = Some(t.text_label);
    let (popup, window) = if dark { (140, 160) } else { (50, 60) };
    v.popup_shadow = egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(popup) };
    v.window_shadow = egui::epaint::Shadow { offset: [0, 8], blur: 30, spread: 0, color: Color32::from_black_alpha(window) };
    let w = &mut v.widgets;
    // Each widget state's fills, radius and foreground; the borders follow below.
    for (widget, fill) in [
        (&mut w.noninteractive, t.chrome),
        (&mut w.inactive, t.button),
        (&mut w.hovered, t.hover),
        (&mut w.active, t.pressed),
        (&mut w.open, t.hover),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.corner_radius = CornerRadius::same(4);
        widget.fg_stroke = Stroke::new(1.0, t.text_label);
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, t.divider);
    w.inactive.bg_stroke = Stroke::new(1.0, t.button_border);
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    let animation_time = crate::motion::animation_time(crate::motion::reduced(ctx));
    ctx.all_styles_mut(|s| {
        // Plain labels sense nothing (as framework text doesn't): a selectable label is an egui widget with an id of
        // its own, which the framework's measuring run lays out a second time in the same pass. Labels that should be
        // copyable say so with `Label::selectable(true)`.
        s.interaction.selectable_labels = false;
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.interact_size.y = 22.0;
        // egui's own text styles, for the egui widgets that read them: exact sizes, not LightCraft text (that takes
        // its size from the type roles)
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(13.0));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(13.0));
        s.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.0));
        s.text_styles.insert(egui::TextStyle::Heading, FontId::new(16.0, FontFamily::Name(FONT_SEMIBOLD.into())));
        s.animation_time = animation_time;
        // Captions and headings are not text to select (#1885); text meant for copying opts in
        // with `Label::selectable(true)`.
        s.interaction.selectable_labels = false;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::contrast;
    use crate::i18n::{Locale, set_language};

    /// The About dialog does not scroll, so its font line must not grow with the number of embedded families.
    #[test]
    fn the_font_credit_does_not_list_every_embedded_family() {
        let credit = font_credits(true);
        assert!(credit.starts_with("Inter"), "{credit}");
        assert!(credit.chars().count() < 80, "{credit}");
    }

    /// The selection ring is a mark on the grid: 3:1 or more against what it is drawn over, in
    /// every theme. The active photo's ring reads on the grid and on a selected or unselected
    /// square-grid cell; the other selected photos' ring on the grid. Both also read on the
    /// filmstrip, whose cells have no selected fill.
    #[test]
    fn selection_rings_stand_out_from_the_grid_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (what, surface) in [("grid", t.grid_bg), ("cell", t.cell), ("selected cell", t.cell_selected)] {
                assert!(contrast(t.ring_active, surface) >= 3.0, "{kind:?}: active ring on the {what}: {:.2}", contrast(t.ring_active, surface));
            }
            // the filmstrip's rings sit on the strip: plain, label-tinted or hovered
            let hover_fill = t.cell_selected.gamma_multiply(0.6);
            let hovered = t.canvas.blend(hover_fill);
            let mut strip = vec![("strip", t.canvas), ("hovered strip cell", hovered)];
            for label in lightcraft_catalog::ColorLabel::ALL {
                strip.push(("labelled strip cell", label_background(t.canvas, Some(label), true)));
                // the label tint over the hover fill, as the filmstrip paints a hovered, labelled cell
                strip.push(("hovered labelled strip cell", t.canvas.blend(label_background(hover_fill, Some(label), true))));
            }
            for (what, surface) in strip {
                for (ring, color) in [("active", t.ring_active), ("selected", t.ring_selected)] {
                    assert!(contrast(color, surface) >= 3.0, "{kind:?}: {ring} ring on the {what}: {:.2}", contrast(color, surface));
                }
            }
            // the selected ring also sits on a selected square-grid cell, label-tinted or not
            let mut selected_cells = vec![("grid", t.grid_bg), ("selected cell", t.cell_selected)];
            for label in lightcraft_catalog::ColorLabel::ALL {
                selected_cells.push(("labelled selected cell", label_background(t.cell_selected, Some(label), true)));
            }
            for (what, surface) in selected_cells {
                assert!(
                    contrast(t.ring_selected, surface) >= 3.0,
                    "{kind:?}: selected ring on the {what}: {:.2}",
                    contrast(t.ring_selected, surface)
                );
            }
            // the thin inner line of the active ring is the ring's opposite: it parts the ring from the photo's edge
            assert!(contrast(t.ring_inner, t.ring_active) >= 3.0, "{kind:?}: inner line against the active ring");
        }
    }

    /// `a` is lighter than `b` (contrast against black rises with luminance).
    fn lighter(a: Color32, b: Color32) -> bool {
        contrast(a, Color32::BLACK) > contrast(b, Color32::BLACK)
    }

    /// #5668, #5667: text reaches 4.5:1 on every surface it is written on (panels, cells, insets,
    /// fields, buttons in rest and hover, the selected cell and the active tool), in every theme,
    /// so dim secondary text stays readable. Text and labels also read on a pressed button.
    #[test]
    fn text_is_legible_on_every_surface_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            let surfaces = [
                ("chrome", t.chrome),
                ("cell", t.cell),
                ("inset", t.inset),
                ("field", t.field),
                ("button", t.button),
                ("hover", t.hover),
                ("selected cell", t.cell_selected),
                ("active tool", t.tool_active),
            ];
            for (name, ink) in [("text", t.text), ("text_label", t.text_label), ("text_dim", t.text_dim)] {
                for (what, surface) in surfaces {
                    let ratio = contrast(ink, surface);
                    assert!(ratio >= 4.5, "{kind:?}: {name} on {what}: {ratio:.2}");
                }
            }
            for (name, ink) in [("text", t.text), ("text_label", t.text_label)] {
                let ratio = contrast(ink, t.pressed);
                assert!(ratio >= 4.5, "{kind:?}: {name} on pressed: {ratio:.2}");
            }
        }
    }

    /// #5666: caution and error notices read as text on the chrome, canvas and field, and white on the
    /// accent reads, in every theme.
    #[test]
    fn status_text_and_text_on_accent_are_legible_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (name, ink) in [("caution", t.caution), ("error", t.error)] {
                for (what, surface) in [("chrome", t.chrome), ("canvas", t.canvas), ("field", t.field)] {
                    let ratio = contrast(ink, surface);
                    assert!(ratio >= 4.5, "{kind:?}: {name} on {what}: {ratio:.2}");
                }
            }
            let ratio = contrast(t.on_accent, t.accent);
            assert!(ratio >= 4.5, "{kind:?}: on_accent on accent: {ratio:.2}");
        }
    }

    /// #5666: the graph colours are 3:1 or more on the surfaces graphs are drawn on (the curve graph on the
    /// canvas, the histogram on the field; the channel lines and the neutral line also on the chrome, where
    /// the channel rings sit), in every theme.
    #[test]
    fn graph_colours_read_on_the_panel_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (name, ink) in [
                ("plot_line", t.plot_line),
                ("plot_mark", t.plot_mark),
                ("plot_red", t.plot_red),
                ("plot_green", t.plot_green),
                ("plot_blue", t.plot_blue),
            ] {
                for (what, surface) in [("canvas", t.canvas), ("field", t.field)] {
                    let ratio = contrast(ink, surface);
                    assert!(ratio >= 3.0, "{kind:?}: {name} on {what}: {ratio:.2}");
                }
            }
            for (name, ink) in [("plot_line", t.plot_line), ("plot_red", t.plot_red), ("plot_green", t.plot_green), ("plot_blue", t.plot_blue)] {
                let ratio = contrast(ink, t.chrome);
                assert!(ratio >= 3.0, "{kind:?}: {name} on chrome: {ratio:.2}");
            }
        }
    }

    /// #5666: the marks drawn over a photo read on the plates and veils they sit on, in every theme: text on
    /// the face-name plate, white on the accent fill and the badge fill, and the coloured marks on the veil.
    #[test]
    fn marks_over_a_photo_read_on_their_plates_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (name, ink) in [("photo_text", t.photo_text), ("photo_text_dim", t.photo_text_dim)] {
                let ratio = contrast(ink, t.photo_plate);
                assert!(ratio >= 4.5, "{kind:?}: {name} on photo_plate: {ratio:.2}");
            }
            for (what, fill) in [("photo_accent_fill", t.photo_accent_fill), ("photo_error", t.photo_error)] {
                let ratio = contrast(t.photo_mark, fill);
                assert!(ratio >= 4.5, "{kind:?}: photo_mark on {what}: {ratio:.2}");
            }
            let marks = [
                ("photo_accent", t.photo_accent),
                ("photo_guide", t.photo_guide),
                ("photo_include", t.photo_include),
                ("photo_exclude", t.photo_exclude),
                ("photo_caution", t.photo_caution),
                ("photo_reject", t.photo_reject),
            ];
            for (name, ink) in marks {
                let ratio = contrast(ink, t.photo_shade);
                assert!(ratio >= 3.0, "{kind:?}: {name} on photo_shade: {ratio:.2}");
            }
        }
    }

    /// #5666: the fixed data colours do their job, whatever the theme: the wheel's rim is darker than every hue it
    /// borders, a file that can't be imported shows clearly dimmer than one that can, and the theme card's photo
    /// keeps its hills and ground apart from its sky.
    #[test]
    fn fixed_data_colours_do_their_job() {
        let rim_hues = [(255, 0, 0), (255, 255, 0), (0, 255, 0), (0, 255, 255), (0, 0, 255), (255, 0, 255)];
        for (r, g, b) in rim_hues {
            let ratio = contrast(Color32::from_rgb(r, g, b), WHEEL_RIM);
            assert!(ratio >= 1.5, "WHEEL_RIM on ({r}, {g}, {b}): {ratio:.2}");
        }
        let dimmed = contrast(Color32::WHITE, UNAVAILABLE_TINT);
        assert!(dimmed >= 3.0, "UNAVAILABLE_TINT against an untinted thumbnail: {dimmed:.2}");
        for (name, part) in [("far hill", CARD_PHOTO_FAR_HILL), ("near hill", CARD_PHOTO_NEAR_HILL), ("ground", CARD_PHOTO_GROUND)] {
            let ratio = contrast(part, CARD_PHOTO_SKY);
            assert!(ratio >= 1.5, "{name} against the sky: {ratio:.2}");
        }
        assert!(u16::from(CARD_THUMB_BASE[0]) + 8 * 4 <= 255, "the card's five thumbnails stay in range");
    }

    /// #5667: a control is a clear step off the panel it sits on, in every theme, and the
    /// surfaces layer: dark themes rise from the canvas to the pressed fill; light themes keep
    /// the panel under the canvas and the field above the panel, with its border.
    #[test]
    fn controls_are_a_clear_step_off_their_panel_in_every_theme() {
        const STEP: f32 = 1.12;
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            let (on_chrome, on_hover) = (contrast(t.button, t.chrome), contrast(t.button, t.hover));
            assert!(on_chrome >= STEP, "{kind:?}: button off the panel: {on_chrome:.2}");
            assert!(on_hover >= STEP, "{kind:?}: button off hover: {on_hover:.2}");
            if kind.is_dark() {
                let stack = [("canvas", t.canvas), ("chrome", t.chrome), ("button", t.button), ("hover", t.hover), ("pressed", t.pressed)];
                for pair in stack.windows(2) {
                    let ((below, under), (above, over)) = (pair[0], pair[1]);
                    assert!(lighter(over, under), "{kind:?}: {above} is not lighter than {below}");
                }
            } else {
                assert!(lighter(t.chrome, t.canvas), "{kind:?}: chrome is not lighter than canvas");
                assert!(lighter(t.field, t.chrome), "{kind:?}: field is not lighter than chrome");
                let ratio = contrast(t.field_border, t.field);
                assert!(ratio >= 1.3, "{kind:?}: the field's border barely shows: {ratio:.2}");
            }
        }
    }

    /// #5667: the surfaces a control or a row is drawn on stay a visible step off their panel and
    /// off the control, in every theme: a button on a scope card (the card is a field), the
    /// selected cell (the Library's selected row in the dark themes), and, in the dark themes, the
    /// inset (Library row hover, mask tiles, flyout rows).
    #[test]
    fn inset_and_card_surfaces_stay_visible_in_every_theme() {
        const STEP: f32 = 1.1;
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            let on_card = contrast(t.button, t.field);
            assert!(on_card >= STEP, "{kind:?}: a button on a scope card: {on_card:.2}");
            // strips filled with the canvas (filter chips, the preview-only notice) outline their
            // text buttons, because Paper's button fill is within 1.01:1 of its canvas
            let outline = contrast(t.button_border, t.canvas);
            assert!(outline >= 1.3, "{kind:?}: the outline of a button on the canvas: {outline:.2}");
            let cell = contrast(t.cell_selected, t.chrome);
            assert!(cell >= STEP, "{kind:?}: the selected cell off the panel: {cell:.2}");
            if kind.is_dark() {
                let inset = contrast(t.inset, t.chrome);
                assert!(inset >= STEP, "{kind:?}: the inset off the panel: {inset:.2}");
            }
        }
    }

    /// #5667: hover and pressed are two different fills, in every theme.
    #[test]
    fn hover_and_pressed_differ_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            let ratio = contrast(t.hover, t.pressed);
            assert!(ratio >= 1.2, "{kind:?}: hover against pressed: {ratio:.2}");
        }
    }

    /// #5667: the active tool is tinted with a hue, where a pressed button is grey, and its
    /// icon still reads on it, in every theme.
    #[test]
    fn the_active_tool_is_tinted_not_pressed_in_every_theme() {
        let spread = |c: Color32| c.r().max(c.g()).max(c.b()) - c.r().min(c.g()).min(c.b());
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            assert_ne!(t.tool_active, t.pressed, "{kind:?}: the active tool looks pressed");
            assert!(spread(t.tool_active) >= 16, "{kind:?}: the active tool has no hue: {}", spread(t.tool_active));
            assert_eq!(spread(t.pressed), 0, "{kind:?}: the pressed fill is not grey");
            // the active tool's glyph is painted in `pick`, not `icon`
            let ratio = contrast(t.pick, t.tool_active);
            assert!(ratio >= 3.0, "{kind:?}: the glyph on the active tool: {ratio:.2}");
        }
    }

    /// #5667: the tool strip's glyphs reach 3:1 as they are drawn (the icon on the bare panel at
    /// rest, the brighter glyph on the translucent hover plate when hovered or pressed), and the
    /// keyboard focus ring reaches 3:1 on the panel and on a control at rest, hovered and
    /// pressed, in every theme.
    #[test]
    fn icons_and_focus_rings_read_on_every_control_state() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            // the icon button's plate: clear at rest, the hover fill at 70 % over the panel when hovered or pressed
            let plate = t.chrome.lerp_to_gamma(t.hover, 0.7);
            let icon = contrast(t.icon, t.chrome);
            assert!(icon >= 3.0, "{kind:?}: icon on the panel: {icon:.2}");
            let hovered = contrast(t.text, plate);
            assert!(hovered >= 3.0, "{kind:?}: hovered glyph on its plate: {hovered:.2}");
            for (what, surface) in [("panel", t.chrome), ("button", t.button), ("hover", t.hover), ("pressed", t.pressed)] {
                let ring = contrast(t.focus, surface);
                assert!(ring >= 3.0, "{kind:?}: focus ring on {what}: {ring:.2}");
            }
        }
    }

    /// The `SetTheme(Light)` commands one frame of `ctx` sends the window, with or without
    /// [`refresh_window_on_first_focus`] in it.
    #[cfg(target_os = "windows")]
    fn light_theme_commands(ctx: &egui::Context, focused: bool, refresh: bool) -> usize {
        let raw = egui::RawInput { focused, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            if refresh {
                refresh_window_on_first_focus(ui.ctx());
            }
        });
        out.textures_delta.clear();
        let commands = out.viewport_output.remove(&egui::ViewportId::ROOT).map(|v| v.commands).unwrap_or_default();
        commands.iter().filter(|c| matches!(c, egui::ViewportCommand::SetTheme(egui::SystemTheme::Light))).count()
    }

    /// #3381: egui sends the theme with the first frame, and the window hears it once more the
    /// first time it has focus, not on every later focus.
    #[cfg(target_os = "windows")]
    #[test]
    fn the_window_hears_its_theme_again_the_first_time_it_has_focus() {
        let ctx = egui::Context::default();
        apply_kind(&ctx, ThemeKind::Silver);
        let sent = |focused: bool| light_theme_commands(&ctx, focused, true);
        assert_eq!(sent(false), 1, "egui's own, with the first frame");
        assert_eq!(sent(false), 0, "no focus yet");
        assert_eq!(sent(true), 1, "the first frame with focus");
        assert_eq!(sent(true), 0, "still focused");
        assert_eq!(sent(false), 0, "focus lost");
        assert_eq!(sent(true), 0, "focus back: Windows repaints this by itself");
    }

    /// #3381: a window that has focus from its very first frame hears the theme once more in that
    /// frame, on top of egui's own command. (In the app the first frame never gets here: `ui`
    /// returns before the fonts are ready, so egui's command always goes a frame earlier.)
    #[cfg(target_os = "windows")]
    #[test]
    fn a_window_focused_from_its_first_frame_hears_its_theme_again_in_that_frame() {
        let first_frame = |refresh: bool| {
            let ctx = egui::Context::default();
            apply_kind(&ctx, ThemeKind::Silver);
            light_theme_commands(&ctx, true, refresh)
        };
        assert_eq!(first_frame(true), first_frame(false) + 1);
    }

    /// The framework draws its panels, docks and dialogs in LightCraft's own colours in every theme (the suite
    /// default's lighter grey looked like another app), and one definition per theme keeps the token cache's identity.
    #[test]
    fn the_framework_theme_carries_lightcraft_colours_in_every_theme() {
        use craft::theme::{ColorToken, Rgba};
        for kind in ThemeKind::ALL {
            let theme = framework_theme(kind).expect("a framework theme");
            let t = Tokens::for_kind(kind);
            let pins = if kind.is_dark() { &theme.pins.dark } else { &theme.pins.light };
            for (token, color) in [(ColorToken::SurfacePanel, t.chrome), (ColorToken::TextNormal, t.text), (ColorToken::AccentIndicator, t.accent)] {
                assert_eq!(pins.get(token), Some(Rgba::from(color)), "{kind:?}: {}", token.path());
            }
            assert_eq!(pins.get(ColorToken::SurfaceScrim).map(Rgba::a), Some(SCRIM_ALPHA), "{kind:?}: one dim behind every dialog");
            assert!(Arc::ptr_eq(&theme, &framework_theme(kind).expect("a framework theme")), "{kind:?}");
        }
    }

    /// Every theme scrolls 100 points a wheel notch, and a zoom notch stays egui's stock ~1.22x
    /// (`exp(40 / 200)`) instead of growing with the longer scroll.
    #[test]
    fn a_wheel_notch_scrolls_further_but_zooms_as_before_in_every_theme() {
        for kind in [ThemeKind::Charcoal, ThemeKind::Midnight, ThemeKind::Silver, ThemeKind::Paper] {
            let ctx = egui::Context::default();
            apply_kind(&ctx, kind);
            let (line, zoom) = ctx.options(|o| (o.input_options.line_scroll_speed, o.input_options.scroll_zoom_speed));
            assert_eq!(line, WHEEL_LINE_POINTS, "{kind:?}");
            assert!(((zoom * line).exp() - (40.0_f32 / 200.0).exp()).abs() < 1e-4, "{kind:?}: a notch zooms {}", (zoom * line).exp());
        }
    }

    /// Drag the pointer across `label` from end to end, press Copy, and return what egui copied.
    fn drag_and_copy(label: impl Fn() -> egui::Label) -> Option<String> {
        let ctx = egui::Context::default();
        apply_kind(&ctx, ThemeKind::default());
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut rect = egui::Rect::NOTHING;
            let mut out = ctx.run_ui(input, |ui| rect = ui.add(label()).rect);
            out.textures_delta.clear();
            (out.platform_output.commands, rect)
        };
        let (_, rect) = frame(vec![]);
        let (from, to) = (rect.left_center() + egui::vec2(1.0, 0.0), rect.right_center() - egui::vec2(1.0, 0.0));
        let button =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut commands = Vec::new();
        for events in [
            vec![egui::Event::PointerMoved(from)],
            vec![button(from, true)],
            vec![egui::Event::PointerMoved(to)],
            vec![button(to, false)],
            vec![egui::Event::Copy],
        ] {
            commands.extend(frame(events).0);
        }
        commands.into_iter().find_map(|c| if let egui::OutputCommand::CopyText(text) = c { Some(text) } else { None })
    }

    /// #1885: a panel caption is not text to select, as in Lightroom; text a dialog offers for
    /// copying (a path) opts in and still copies.
    #[test]
    fn static_labels_cannot_be_drag_selected_but_opted_in_text_can() {
        assert_eq!(drag_and_copy(|| egui::Label::new("Exposure")), None, "a plain label was selected and copied");
        assert_eq!(drag_and_copy(|| egui::Label::new("/Users/me/Pictures").selectable(true)).as_deref(), Some("/Users/me/Pictures"));
    }

    /// #736: the release input must carry Thai, not silently skip the check with an older pin.
    /// Exercise the Thai characters of the reported folder name through every egui family.
    #[test]
    fn thai_folder_name_has_glyphs_in_every_ui_family() {
        folder_name_has_glyphs_in_every_ui_family("Thai", "Studio34 ถ่ายภาพงานแต่งงาน");
    }

    /// #1915: Hebrew folder names drew as boxes. The release input carries Noto Sans Hebrew, and
    /// every egui family reaches it (letters, final forms, maqaf, geresh and gershayim, niqqud).
    /// No ₪ here: Inter and Hack draw it before the Hebrew face, and Hack also holds monospace's
    /// replacement glyph, where `has_glyph` answers false (the engine test checks ₪ in the face).
    #[test]
    fn hebrew_folder_name_has_glyphs_in_every_ui_family() {
        folder_name_has_glyphs_in_every_ui_family("Hebr", "תמונות טנזניה 2024 ךםןףץ ־ ׳ ״ שָׁלוֹם");
    }

    /// The craft-fonts face for `script` is in every UI family and draws the non-ASCII
    /// characters of `name` in each of them.
    fn folder_name_has_glyphs_in_every_ui_family(script: &str, name: &str) {
        if lightcraft_engine::CRAFT_FONTS.is_empty() {
            lightcraft_testkit::skip!(Fonts, "built without CRAFT_FONTS_DIR: no craft-fonts to check");
            return;
        }
        let face = lightcraft_engine::CRAFT_FONTS.iter().find(|f| f.covers(script)).unwrap_or_else(|| panic!("font input includes {script}"));
        set_language(Locale::En);
        let definitions = font_definitions(lightcraft_engine::CRAFT_FONTS);
        let face_name = craft_font_name(face);
        assert!(definitions.font_data.contains_key(&face_name));
        // (The strong family has the face's heavier twin instead when it is a variable font.)
        let strong = format!("{face_name} strong");
        for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert!(names.contains(&face_name) || (family == semibold_family() && names.contains(&strong)), "{family:?} falls back on {face_name}");
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        ctx.fonts_mut(|fonts| {
            for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
                let id = FontId::new(13.0, family);
                // Check the non-ASCII portion; egui 0.36's has_glyph reports false for characters
                // in the replacement glyph's own face (including normal monospace Latin).
                for ch in name.chars().filter(|ch| !ch.is_ascii()) {
                    assert!(fonts.has_glyph(&id, ch), "{id:?} has {ch} (U+{:04X})", ch as u32);
                }
            }
        });
    }

    #[test]
    fn native_chinese_face_falls_back_after_default_faces() {
        static FACES: &[lightcraft_engine::CraftFont] = &[
            lightcraft_engine::CraftFont {
                family: "BIZ UDPGothic",
                style: "Regular",
                scripts: &["Jpan", "Latn"],
                bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
            },
            lightcraft_engine::CraftFont {
                family: "Noto Sans CJK SC",
                style: "Regular",
                scripts: &["Hans", "Latn"],
                bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
            },
        ];
        set_language(Locale::ZhHans);
        let definitions = font_definitions(FACES);
        let defaults = FontDefinitions::default();
        let default_prop = defaults.families.get(&FontFamily::Proportional).expect("default proportional fonts");
        let chinese = "craft-fonts Noto Sans CJK SC Regular";
        for (family, primary) in [(FontFamily::Proportional, "Inter"), (FontFamily::Name(FONT_SEMIBOLD.into()), "Inter-SemiBold")] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert_eq!(names.first().map(String::as_str), Some(primary));
            assert_eq!(names.get(1), default_prop.first());
            assert!(names.iter().position(|name| name == chinese).is_some_and(|position| position > default_prop.len()));
        }
        let mono = definitions.families.get(&FontFamily::Monospace).expect("monospace font family");
        let default_mono = defaults.families.get(&FontFamily::Monospace).expect("default monospace fonts");
        assert_eq!(mono.first(), default_mono.first());
        assert!(mono.iter().position(|name| name == chinese).is_some_and(|position| position >= default_mono.len()));
        set_language(Locale::En);
    }

    fn web_chinese_test_face() -> Arc<FontData> {
        let bytes = lightcraft_engine::CRAFT_FONTS
            .iter()
            .find(|face| face.family == "Noto Sans CJK SC" && face.style == "Regular")
            .map_or(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice(), |face| face.bytes);
        Arc::new(FontData::from_static(bytes))
    }

    #[test]
    fn served_stack_preserves_primary_faces_and_locale_order() {
        static JAPANESE: &[lightcraft_engine::CraftFont] = &[lightcraft_engine::CraftFont {
            family: "BIZ UDPGothic",
            style: "Regular",
            scripts: &["Jpan", "Latn"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        let chinese = web_chinese_test_face();
        for (locale, chinese_first) in [(Locale::Ja, false), (Locale::ZhHans, true)] {
            set_language(locale);
            let ctx = egui::Context::default();
            install_fonts_with_served(&ctx, Some(&chinese), JAPANESE, &[], &[], None);
            let definitions = ctx.data(|d| d.get_temp::<Arc<FontDefinitions>>(installed_fonts_id())).expect("installed fonts");
            for (family, primary) in [
                (FontFamily::Proportional, "Inter-Regular"),
                (FontFamily::Name(FONT_SEMIBOLD.into()), "Inter-SemiBold"),
                (FontFamily::Monospace, "Hack"),
            ] {
                let names = definitions.families.get(&family).expect("UI family");
                assert_eq!(names.first().map(String::as_str), Some(primary), "{names:?}");
                let jp = names.iter().position(|name| name.starts_with("BIZ UDPGothic")).expect("Japanese fallback");
                let sc = names.iter().position(|name| name == WEB_CHINESE_FONT).expect("Chinese fallback");
                assert_eq!(sc < jp, chinese_first, "{names:?}");
            }
        }
        set_language(Locale::En);
    }

    #[test]
    fn separate_web_chinese_face_is_available_in_every_ui_family() {
        // Simulate the WASM build, which embeds only the Japanese face. The Chinese face arrives
        // as a separate file and must precede that face when the UI uses Chinese.
        static JAPANESE: &[lightcraft_engine::CraftFont] = &[lightcraft_engine::CraftFont {
            family: "BIZ UDPGothic",
            style: "Regular",
            scripts: &["Jpan", "Latn"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        let embedded = lightcraft_engine::CRAFT_FONTS.iter().find(|font| font.family == "Noto Sans CJK SC" && font.style == "Regular");
        let fallback: &'static [u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let source = embedded.map_or(fallback, |font| font.bytes);
        let chinese = Arc::new(FontData::from_static(source));
        set_language(Locale::ZhHans);
        let definitions = font_definitions_with_chinese(JAPANESE, Some(&chinese));
        let default_count = FontDefinitions::default().families.get(&FontFamily::Proportional).map_or(0, Vec::len);
        for (family, primary) in [(FontFamily::Proportional, "Inter"), (FontFamily::Name(FONT_SEMIBOLD.into()), "Inter-SemiBold")] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert_eq!(names.first().map(String::as_str), Some(primary));
            assert_eq!(names.get(1 + default_count).map(String::as_str), Some(WEB_CHINESE_FONT));
        }
        assert!(definitions.families.get(&FontFamily::Monospace).is_some_and(|names| names.contains(&WEB_CHINESE_FONT.to_string())));

        if embedded.is_some() {
            let ctx = egui::Context::default();
            ctx.set_fonts(definitions);
            let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
            frame.textures_delta.clear();
            ctx.fonts_mut(|fonts| {
                for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
                    let id = FontId::new(13.0, family);
                    assert!("简体中文字".chars().all(|ch| fonts.has_glyph(&id, ch)), "{id:?}");
                }
            });
        }

        set_language(Locale::Ja);
        let japanese = font_definitions_with_chinese(JAPANESE, Some(&chinese));
        let names = japanese.families.get(&FontFamily::Proportional).expect("proportional fonts");
        assert_eq!(names.get(1 + default_count).map(String::as_str), Some("craft-fonts BIZ UDPGothic Regular"));
        assert_eq!(names.get(2 + default_count).map(String::as_str), Some(WEB_CHINESE_FONT));
        set_language(Locale::En);
    }

    const ARABIC_WORD: &str = "الصور";

    fn semibold_family() -> FontFamily {
        FontFamily::Name(FONT_SEMIBOLD.into())
    }

    /// The width of `text` in `family` at the body size, and the ink its glyphs put in the font
    /// atlas (summed coverage), with `definitions` installed.
    fn width_and_ink(definitions: FontDefinitions, text: &str, family: FontFamily) -> (f32, u64) {
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        ctx.fonts_mut(|fonts| {
            let galley = fonts.layout_no_wrap(text.into(), FontId::new(13.0, family), Color32::WHITE);
            let atlas = fonts.image();
            let mut ink = 0_u64;
            for glyph in galley.rows.iter().flat_map(|row| row.glyphs.iter()) {
                let (min, max) = (glyph.uv_rect.min, glyph.uv_rect.max);
                for y in min[1]..max[1] {
                    for x in min[0]..max[0] {
                        ink += u64::from(atlas[(usize::from(x), usize::from(y))].a());
                    }
                }
            }
            (galley.size().x, ink)
        })
    }

    /// The craft-fonts face for Arabic, when it is a variable font with a weight axis.
    fn variable_arabic_face() -> Option<&'static lightcraft_engine::CraftFont> {
        let face = lightcraft_engine::CRAFT_FONTS.iter().find(|font| font.covers("Arab"))?;
        FontData::from_static(face.bytes).variation_axes().iter().any(|axis| axis.tag.to_be_bytes() == *b"wght").then_some(face)
    }

    /// Strong text in a script whose fallback face is a variable font is really heavier: an Arabic
    /// tab name used to be drawn at regular weight beside a bold Latin one.
    #[test]
    fn strong_arabic_text_is_heavier_than_regular_with_a_variable_face() {
        // Given a build with craft-fonts whose Arabic face has a weight axis
        if variable_arabic_face().is_none() {
            eprintln!("skipped: built without a variable-weight craft-fonts face for Arabic");
            return;
        }
        set_language(Locale::En);
        // When an Arabic word is laid out regular and strong at the same size
        let (regular_width, regular_ink) = width_and_ink(font_definitions(lightcraft_engine::CRAFT_FONTS), ARABIC_WORD, FontFamily::Proportional);
        let (strong_width, strong_ink) = width_and_ink(font_definitions(lightcraft_engine::CRAFT_FONTS), ARABIC_WORD, semibold_family());
        eprintln!("{ARABIC_WORD}: regular {regular_width} px, ink {regular_ink}; strong {strong_width} px, ink {strong_ink}");
        // Then the strong one is wider and puts down more ink
        assert!(strong_width > regular_width, "strong Arabic is wider than regular: strong {strong_width} px, regular {regular_width} px");
        assert!(strong_ink as f64 > regular_ink as f64 * 1.05, "strong Arabic has more ink than regular: strong {strong_ink}, regular {regular_ink}");
    }

    /// The heavier face is for strong text only: regular and monospace text keep the face as the
    /// font file has it, and Latin text keeps Inter in both weights.
    #[test]
    fn regular_text_and_latin_are_unchanged_by_the_strong_variable_face() {
        // Given a build with craft-fonts whose Arabic face has a weight axis
        let Some(arabic) = variable_arabic_face() else {
            eprintln!("skipped: built without a variable-weight craft-fonts face for Arabic");
            return;
        };
        set_language(Locale::En);
        // When the UI builds its fonts
        let definitions = font_definitions(lightcraft_engine::CRAFT_FONTS);
        // Then the regular Arabic face is the font file untouched, and the only Arabic face of
        // the regular and monospace families
        let name = craft_font_name(arabic);
        assert_eq!(definitions.font_data.get(&name).map(|data| &data.tweak), Some(&egui::FontTweak::default()));
        let plain_weight = egui::epaint::text::VariationCoords::default();
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert!(names.contains(&name), "{family:?} falls back on {name}");
            for other in names.iter().filter(|other| **other != name) {
                let coords = definitions.font_data.get(other).map(|data| data.tweak.coords.clone()).unwrap_or_default();
                assert_eq!(coords, plain_weight, "{family:?}: {other} is drawn at the weight its file has");
            }
        }
        // And regular Arabic text is as wide as with that face alone after Inter
        let mut plain = FontDefinitions::default();
        plain.font_data.insert("Inter".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-Regular.ttf"))));
        plain.font_data.insert("Arabic".into(), Arc::new(FontData::from_static(arabic.bytes)));
        plain.families.insert(FontFamily::Proportional, vec!["Inter".into(), "Arabic".into()]);
        let (width, ink) = width_and_ink(definitions.clone(), ARABIC_WORD, FontFamily::Proportional);
        assert_eq!((width, ink), width_and_ink(plain, ARABIC_WORD, FontFamily::Proportional));
        // And Latin text, strong and regular, is as it is without craft-fonts
        for family in [FontFamily::Proportional, semibold_family()] {
            assert_eq!(
                width_and_ink(definitions.clone(), "Library", family.clone()),
                width_and_ink(font_definitions(&[]), "Library", family.clone()),
                "{family:?}"
            );
        }
        let (regular, _) = width_and_ink(definitions.clone(), "Library", FontFamily::Proportional);
        let (strong, _) = width_and_ink(definitions, "Library", semibold_family());
        assert!(strong > regular, "strong Latin stays wider than regular: {strong} px, {regular} px");
    }

    /// A face with one fixed weight is registered once: nothing heavier can be asked of it. Without
    /// craft-fonts there is nothing to register at all.
    #[test]
    fn a_static_face_has_no_strong_twin() {
        // Given a face without a weight axis for another script
        static FACES: &[lightcraft_engine::CraftFont] = &[lightcraft_engine::CraftFont {
            family: "Static Sans",
            style: "Regular",
            scripts: &["Thai"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        set_language(Locale::En);
        for craft in [FACES, &[]] {
            // When the UI builds its fonts
            let definitions = font_definitions(craft);
            // Then no face is drawn at another weight than its file has, and the strong family
            // holds what the regular one does after Inter
            assert!(definitions.font_data.values().all(|data| data.tweak.coords == egui::epaint::text::VariationCoords::default()));
            let regular = definitions.families.get(&FontFamily::Proportional).expect("regular family");
            let strong = definitions.families.get(&semibold_family()).expect("strong family");
            assert_eq!(regular.get(1..), strong.get(1..));
            assert_eq!(definitions.font_data.len(), FontDefinitions::default().font_data.len() + 2 + craft.len());
        }
    }

    /// A fixed "system": one font file, offered for one script. The fallback then behaves the same
    /// on every host, whatever fonts it has installed.
    #[cfg(not(target_arch = "wasm32"))]
    struct OneFile {
        script: &'static str,
        file: std::path::PathBuf,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl craft::ui::fonts::FontCandidates for OneFile {
        fn files(&self, script: &str, _han: Option<craft::i18n::Han>) -> Vec<std::path::PathBuf> {
            if script == self.script { vec![self.file.clone()] } else { vec![] }
        }
        fn covers(&self, data: &[u8], c: char) -> Option<u32> {
            craft::ui::fonts::SystemCandidates.covers(data, c)
        }
    }

    /// With the OS fallback installed via [`install_fonts_with_craft_and_os_fallback`] and no
    /// embedded `CRAFT_FONTS`, Hindi text starts uncovered and loads a Devanagari face from the
    /// fallback's candidates on demand, so it renders without missing-glyph boxes in every UI font
    /// family. The candidate is craft-fonts' Devanagari face written to a file, so the assertions
    /// run on every host with craft-fonts, not only on hosts with a Devanagari system font.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hindi_renders_without_boxes_even_without_craft_fonts() {
        use craft::ui::fonts::on_demand_registered;
        let Some(face) = lightcraft_engine::CRAFT_FONTS.iter().find(|f| f.covers("Deva")) else {
            lightcraft_testkit::skip!(Fonts, "no Devanagari face in craft-fonts to offer as a system font");
            return;
        };
        let file = std::env::temp_dir().join(format!("lightcraft-os-fallback-deva-{}.ttf", std::process::id()));
        std::fs::write(&file, face.bytes).expect("write the Devanagari face");
        let candidates = OneFile { script: "Deva", file: file.clone() };
        set_language(Locale::En);
        let ctx = egui::Context::default();
        install_fonts_with_craft_and_os_fallback(&ctx, None, &[], Arc::new(candidates));
        let text = "नमस्ते दुनिया";
        let families = [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace];
        // Pass 1 initializes egui's fonts; OnDemandFonts skips this pass (`skip_pass`), so
        // Devanagari has no glyphs yet and no on-demand face is registered.
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        assert!(on_demand_registered(&ctx).is_empty(), "no OS face registered before drawing Hindi");
        ctx.fonts_mut(|fonts| {
            for family in &families {
                let id = FontId::new(13.0, family.clone());
                for ch in text.chars().filter(|ch| !ch.is_ascii()) {
                    assert!(!fonts.has_glyph(&id, ch), "{id:?} unexpectedly covered {ch} (U+{:04X}) before OS fallback", ch as u32);
                }
            }
        });
        let all_covered = || {
            ctx.fonts_mut(|fonts| {
                families.iter().all(|family| {
                    let id = FontId::new(13.0, family.clone());
                    text.chars().filter(|ch| !ch.is_ascii()).all(|ch| fonts.has_glyph(&id, ch))
                })
            })
        };
        for _ in 0..10 {
            let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label(text);
            });
            frame.textures_delta.clear();
            if all_covered() {
                break;
            }
        }
        let registered = on_demand_registered(&ctx);
        let _ = std::fs::remove_file(&file);
        assert!(registered.iter().any(|(_, path, _)| *path == file), "OS fallback registered the offered face: {registered:?}");
        ctx.fonts_mut(|fonts| {
            for family in &families {
                let id = FontId::new(13.0, family.clone());
                for ch in text.chars().filter(|ch| !ch.is_ascii()) {
                    assert!(fonts.has_glyph(&id, ch), "{id:?} has {ch} (U+{:04X})", ch as u32);
                }
            }
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct FakeFetcher {
        url: &'static str,
        bytes: &'static [u8],
        fetched: Arc<std::sync::Mutex<Vec<&'static str>>>,
        pending: std::sync::Mutex<Vec<(&'static str, craft::ui::fonts::FetchDone)>>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl FakeFetcher {
        fn flush(&self) {
            let queued = self.pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
            for (url, done) in queued {
                if url.split('#').next() == Some(self.url) {
                    done(Ok(self.bytes.to_vec()));
                } else {
                    done(Err(format!("unexpected font URL: {url}")));
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl craft::ui::fonts::FontFetcher for FakeFetcher {
        fn fetch(&self, url: &'static str, _integrity: &'static str, done: craft::ui::fonts::FetchDone) {
            if let Ok(mut list) = self.fetched.lock() {
                list.push(url);
            }
            if let Ok(mut pending) = self.pending.lock() {
                pending.push((url, done));
            }
        }
        fn now(&self) -> f64 {
            0.0
        }
        fn after(&self, _seconds: f64, _wake: craft::ui::fonts::FetchWake) {}
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn loaded_chinese_does_not_prefetch_japanese_bold() {
        static SERVED: &[lightcraft_engine::ServedFace] = &[lightcraft_engine::ServedFace {
            family: "BIZ UDPGothic",
            style: "Bold",
            scripts: &["Jpan", "Latn"],
            index: 0,
            url: "fonts/ui/bold.ttf",
            size: 1,
            integrity: "",
            coverage: &[],
        }];
        set_language(Locale::ZhHans);
        for loaded in [false, true] {
            let fetched = Arc::new(std::sync::Mutex::new(Vec::new()));
            let fetcher = Arc::new(FakeFetcher { url: SERVED[0].url, bytes: &[], fetched: fetched.clone(), pending: Default::default() });
            let ctx = egui::Context::default();
            let chinese = loaded.then(web_chinese_test_face);
            install_fonts_with_served(&ctx, chinese.as_ref(), &[], &[], SERVED, Some(fetcher));
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
            assert_eq!(fetched.lock().unwrap().is_empty(), loaded);
        }
        set_language(Locale::En);
    }

    /// With no embedded `CRAFT_FONTS` and a served Devanagari face registered through
    /// [`install_fonts_with_served`], drawing Hindi text fetches the served face on demand and
    /// resolves every Devanagari glyph in every UI font family.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hindi_resolves_via_served_faces() {
        let Some(face) = lightcraft_engine::CRAFT_FONTS.iter().find(|f| f.covers("Deva")) else {
            lightcraft_testkit::skip!(Fonts, "no Devanagari face in craft-fonts to serve");
            return;
        };
        let Some(coverage) = craft_fonts_build::coverage::of_face(face.bytes, 0) else {
            lightcraft_testkit::skip!(Fonts, "Devanagari face has no readable cmap");
            return;
        };
        let url = "fonts/ui/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf";
        let coverage: &'static [u8] = Box::leak(coverage.into_boxed_slice());
        let served: &'static [lightcraft_engine::ServedFace] = Box::leak(Box::new([lightcraft_engine::ServedFace {
            family: face.family,
            style: face.style,
            scripts: face.scripts,
            index: 0,
            url,
            size: face.bytes.len() as u64,
            integrity: "",
            coverage,
        }]));
        let fetched = Arc::new(std::sync::Mutex::new(Vec::new()));
        let fetcher = Arc::new(FakeFetcher { url, bytes: face.bytes, fetched: Arc::clone(&fetched), pending: std::sync::Mutex::default() });
        set_language(Locale::En);
        let ctx = egui::Context::default();
        let chinese = web_chinese_test_face();
        install_fonts_with_served(&ctx, Some(&chinese), &[], &[], served, Some(Arc::clone(&fetcher) as Arc<dyn craft::ui::fonts::FontFetcher>));
        let text = "नमस्ते दुनिया";
        let families = [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace];
        // Before drawing Hindi, the served face has not been fetched yet.
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        assert!(fetched.lock().map(|f| f.is_empty()).unwrap_or(false), "served face should not be fetched before Hindi is drawn");
        // Drawing Hindi queues the on-demand fetch; deliver it between frames (as browser async fetch does)
        // so `Loader::arrived` does not re-enter `egui::Context` while `run_ui` holds its lock.
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label(text);
        });
        frame.textures_delta.clear();
        fetcher.flush();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label(text);
        });
        frame.textures_delta.clear();
        let requested = fetched.lock().map(|f| f.clone()).unwrap_or_default();
        assert!(requested.contains(&url), "expected fetch of {url}, got {requested:?}");
        ctx.fonts_mut(|fonts| {
            for family in &families {
                let id = FontId::new(13.0, family.clone());
                for ch in text.chars().filter(|ch| !ch.is_ascii()) {
                    assert!(fonts.has_glyph(&id, ch), "{id:?} has {ch} (U+{:04X})", ch as u32);
                }
            }
        });
    }

    /// The app's own served Arabic faces, as a web build lists them.
    #[cfg(not(target_arch = "wasm32"))]
    static OWN_ARABIC: &[lightcraft_engine::ServedFace] =
        &[own_arabic("Regular", "fonts/ui/arabic.ttf"), own_arabic("Bold", "fonts/ui/arabic-bold.ttf")];

    #[cfg(not(target_arch = "wasm32"))]
    const fn own_arabic(style: &'static str, url: &'static str) -> lightcraft_engine::ServedFace {
        lightcraft_engine::ServedFace {
            family: "Noto Sans Arabic",
            style,
            scripts: &["Arab"],
            index: 0,
            url,
            size: 1,
            integrity: "",
            // every character, as `craft_fonts_build::coverage` writes it
            coverage: &[0, 0xFF, 0xFF, 0x43],
        }
    }

    /// A page whose host lists fonts.
    #[cfg(not(target_arch = "wasm32"))]
    struct HostPage {
        ctx: egui::Context,
        fonts: Arc<crate::host_fonts::HostFonts>,
        fetcher: Arc<FakeFetcher>,
        embedded: &'static [lightcraft_engine::CraftFont],
        chinese: Arc<FontData>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl HostPage {
        const URL: &'static str = "fonts/v.ttf";

        /// `file` is what the host sends for its font.
        fn new(file: &'static [u8]) -> Self {
            Self::with(file, &[("Vazirmatn", Self::URL, "Arab,Latn")], &[])
        }

        /// The host lists `fonts` (family, file, scripts), and the build has `embedded` faces.
        fn with(file: &'static [u8], fonts: &[(&str, &str, &str)], embedded: &'static [lightcraft_engine::CraftFont]) -> Self {
            let line = |(family, url, scripts): &(&str, &str, &str)| {
                format!("{family} | Regular | {url} | {scripts} | OFL-1.1 | fonts/OFL.txt | - | https://example.com\n")
            };
            let host = lightcraft_engine::host_fonts::read_manifest(&fonts.iter().map(line).collect::<String>()).faces;
            let fetcher = Arc::new(FakeFetcher { url: Self::URL, bytes: file, fetched: Default::default(), pending: Default::default() });
            let fonts = Arc::new(crate::host_fonts::HostFonts::new(host, fetcher.clone()));
            set_language(Locale::En);
            let page = Self { ctx: egui::Context::default(), fonts, fetcher, embedded, chinese: web_chinese_test_face() };
            page.install();
            page
        }

        fn install(&self) {
            install_fonts_with_served(&self.ctx, Some(&self.chinese), self.embedded, &self.fonts.faces(), OWN_ARABIC, Some(self.fonts.clone()));
        }

        /// Draw `text`, regular and strong: every file asked for so far.
        fn draw(&self, text: &str) -> Vec<&'static str> {
            let mut frame = self.ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label(text);
                ui.label(egui::RichText::new(text).font(FontId::new(13.0, FontFamily::Name(FONT_SEMIBOLD.into()))));
            });
            frame.textures_delta.clear();
            self.fetcher.fetched.lock().unwrap().clone()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_host_font_is_asked_for_its_script_in_place_of_the_apps_own() {
        let page = HostPage::new(&[]);
        assert!(page.draw("Hello").is_empty(), "Inter draws Latin");
        assert_eq!(page.draw("سلام"), [HostPage::URL], "one file, for regular and strong text");
    }

    /// What a host may list a font for is what text asks fonts for: a script of the list whose text asks for none would
    /// take the font and never show it. In a build with the app's own Chinese font, that one draws some of them, and the
    /// host is told which of its fonts that concerns.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_host_font_is_asked_for_every_script_it_can_be_listed_for() {
        let text = [
            ("Arab", "س"),
            ("Armn", "Ա"),
            ("Beng", "ক"),
            ("Bopo", "ㄅ"),
            ("Deva", "क"),
            ("Ethi", "ሀ"),
            ("Geor", "ა"),
            ("Gujr", "ક"),
            ("Guru", "ਕ"),
            ("Hang", "한"),
            ("Hani", "漢"),
            ("Hans", "漢"),
            ("Hant", "漢"),
            ("Hant-HK", "漢"),
            ("Hebr", "ש"),
            ("Hira", "あ"),
            ("Jpan", "あ"),
            ("Kana", "ア"),
            ("Khmr", "ក"),
            ("Knda", "ಕ"),
            ("Kore", "한"),
            ("Laoo", "ກ"),
            ("Mlym", "ക"),
            ("Mong", "ᠠ"),
            ("Mymr", "က"),
            ("Orya", "କ"),
            ("Sinh", "ක"),
            ("Syrc", "ܐ"),
            ("Taml", "க"),
            ("Telu", "క"),
            ("Thaa", "ހ"),
            ("Thai", "ก"),
            ("Tibt", "ཀ"),
            ("Zmth", "⨌"),
            ("Zsye", "🫠"),
            ("Zsym", "🯀"),
        ];
        assert_eq!(text.map(|(script, _)| script).as_slice(), lightcraft_engine::host_fonts::SCRIPTS);
        use lightcraft_engine::host_fonts::{behind_chinese_font, read_coverage};
        let chinese = read_coverage((*web_chinese_test_face().font).as_ref(), 0).unwrap();
        let mut deaf = Vec::new();
        for (script, text) in text {
            let page = HostPage::with(&[], &[("Host", HostPage::URL, script)], &[]);
            if text.chars().all(|c| craft_fonts_build::coverage::contains(&chinese, c)) {
                assert!(page.draw(text).is_empty(), "{script}: the app's own font draws it");
                assert_eq!(behind_chinese_font(&page.fonts.faces()), ["Host"], "{script}");
            } else if page.draw(text) != [HostPage::URL] {
                deaf.push(script);
            }
        }
        assert!(deaf.is_empty(), "listed, but no text asks for the font: {deaf:?}");
    }

    /// A host's file that lacks the characters, or isn't a font at all, leaves them to the app's own faces.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_host_font_without_the_characters_leaves_them_to_the_apps_own() {
        let inter = include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice();
        for file in [inter, b"<!DOCTYPE html>".as_slice()] {
            let page = HostPage::new(file);
            page.draw("سلام");
            page.fetcher.flush();
            assert!(page.fonts.take_changed(), "the file told which characters it has");
            page.install();
            let asked = page.draw("سلام");
            assert!(OWN_ARABIC.iter().all(|face| asked.contains(&face.url)), "{asked:?}");
            assert_eq!(asked.iter().filter(|url| **url == HostPage::URL).count(), 1, "{asked:?}");
        }
    }

    /// egui panics on a font it can't read, so an index the file doesn't have must not get there with the file.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_wrong_index_leaves_the_other_font_of_the_file() {
        let inter = include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice();
        let page = HostPage::with(inter, &[("Vazirmatn", HostPage::URL, "Arab"), ("No Such Font", "fonts/v.ttf#9", "Hebr")], &[]);
        page.draw("سلام שלום");
        page.fetcher.flush();
        page.install();
        page.draw("سلام שלום");
        let usable = |family: &str| page.fonts.faces().iter().filter(|f| f.family.starts_with(family)).all(|f| !f.coverage.is_empty());
        assert!(usable("Vazirmatn") && !usable("No Such Font"), "{:?}", page.fonts.faces());
    }

    /// The font built in for a script draws it before a host's file arrives, and still does after.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_host_font_does_not_take_a_script_from_a_built_in_one() {
        static THAI: &[lightcraft_engine::CraftFont] = &[lightcraft_engine::CraftFont {
            family: "Noto Sans Thai",
            style: "Regular",
            scripts: &["Thai"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        let page = HostPage::with(THAI[0].bytes, &[("Vazirmatn", HostPage::URL, "Arab,Thai,Hans")], THAI);
        page.draw("سلام");
        page.fetcher.flush();
        page.install();
        page.draw("سلام");
        let order = page.ctx.fonts(|fonts| fonts.definitions().families[&FontFamily::Proportional].clone());
        let place = |family: &str| order.iter().position(|name| name.starts_with(family)).unwrap_or_else(|| panic!("no {family} in {order:?}"));
        assert!(place("Noto Sans Thai") < place("Vazirmatn"), "{order:?}");
        assert!(place(WEB_CHINESE_FONT) < place("Vazirmatn"), "{order:?}");
    }
}
