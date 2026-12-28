//! One button for the whole interface: what it is for ([`Kind`]: Primary, Secondary, Danger,
//! Ghost), how big ([`Size`]: Small, Medium, Large), and what it shows (text, an icon and text,
//! or an icon alone, which then needs a name for screen readers). It looks the same everywhere,
//! answers hover, press and the keyboard the same way, and its text always reads at WCAG AA on
//! its fill.
//!
//! # Which kind goes where
//!
//! - Primary: one per place, the step to take.
//! - Secondary: an action that needs weight: one of a group of peers inside a panel (the Edit
//!   panel's Auto, B&W, HDR), or one standing alone among text, where without a fill it would
//!   read as a label.
//! - Ghost: what sits beside the thing it acts on: toolbar actions, a panel or section header's
//!   actions (Reset, Clear, browse and options buttons), a banner's action. A banner filled with
//!   a strong colour keeps Secondary.
//! - Danger: the removal being asked for.
//!
//! The dense `text_button` follows the same rule (`text_button` is its Secondary,
//! `text_button_quiet` its Ghost), and so do framework buttons (`Variant::GHOST`).
//!
//! ```ignore
//! if Button::new("Import Photos…").primary().widget("button:emptyImportPhotos").show(ui).clicked() { … }
//! Button::icon_only(Icon::Trash, "Delete mask").ghost().small().show(ui);
//! Button::new("Remove").icon(Icon::Trash).danger().show(ui);
//! ```

use std::ops::Deref;
use std::sync::Arc;

use craft::behavior::{Metrics, Sense};
use craft::theme::{Stateful, States};
use craft::ui::contract::{Access, Common, Component, Cx, MeasureCx, NoValue, Outcome, PaintUi, Props as _, Role, Show as _, Styled as _};
use craft::ui::primitives::{Glyph, IconSpec};
use craft::ui::style::{ComponentStyle, FocusLook, StyleColor, StyleCx, UiTokens};
use egui::{Color32, CornerRadius, Galley, Painter, Rect, Response, Stroke, Ui, Vec2, pos2, vec2};

use crate::icons::Icon;
use crate::theme::Tokens;

/// What a button is for, which decides how loud it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The step to take: filled with the accent. One per place (a dialog's confirm, the welcome's
    /// Import Photos…).
    Primary,
    /// Any other action: a neutral fill, raised off its panel, with no border.
    #[default]
    Secondary,
    /// A step that removes or erases something, when it is the one being asked for: filled red.
    Danger,
    /// A quiet action beside what it acts on (a toolbar, a header's Reset, a banner's Hide): no
    /// fill until hovered.
    Ghost,
}

/// How big a button is: its height, padding, text and icon size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Size {
    /// 24 points: in toolbars, banners and dense rows.
    Small,
    /// 30 points: dialogs and panels.
    #[default]
    Medium,
    /// 36 points: a page's one main action (the welcome, About's Discord link).
    Large,
}

impl Size {
    pub const fn height(self) -> f32 {
        match self {
            Size::Small => 24.0,
            Size::Medium => 30.0,
            Size::Large => 36.0,
        }
    }
    fn padding(self) -> f32 {
        match self {
            Size::Small => 8.0,
            Size::Medium => 12.0,
            Size::Large => 16.0,
        }
    }
    fn text(self) -> f32 {
        match self {
            Size::Small => 12.0,
            Size::Medium => 13.0,
            Size::Large => 14.0,
        }
    }
    fn icon(self) -> f32 {
        match self {
            Size::Small => 14.0,
            Size::Medium => 16.0,
            Size::Large => 18.0,
        }
    }
    fn gap(self) -> f32 {
        match self {
            Size::Small => 4.0,
            Size::Medium => 6.0,
            Size::Large => 8.0,
        }
    }
    fn radius(self) -> f32 {
        match self {
            Size::Small => 4.0,
            Size::Medium => 5.0,
            Size::Large => 6.0,
        }
    }
}

/// Where the pointer and the keyboard are, for the colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Hovered,
    Pressed,
    Disabled,
}

/// The colours a button of `kind` takes in `state`: fill (if any), border (if any), and what is
/// drawn on it (text and icon).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub fill: Option<Color32>,
    pub border: Option<Color32>,
    pub content: Color32,
}

/// WCAG 2 contrast of two opaque colours.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let ch = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c` toward black by `amount` (0 to 1).
fn darker(c: Color32, amount: f32) -> Color32 {
    // literal black: the end of a darkening, not a colour that is drawn
    crate::widgets::lerp(c, Color32::BLACK, amount)
}

/// `fill`, darkened as little as needed for `ink` to read on it at 4.5:1 (a light theme's or a bright red's
/// fill would otherwise be too pale for white text).
fn fill_for_white(fill: Color32, ink: Color32) -> Color32 {
    let mut f = fill;
    for _ in 0..20 {
        if contrast(ink, f) >= 4.5 {
            break;
        }
        f = darker(f, 0.06);
    }
    f
}

/// The theme colours a button's looks come from. All of them are part of the style key, so a theme change restyles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Palette {
    accent: Color32,
    focus: Color32,
    reject: Color32,
    on_accent: Color32,
    button: Color32,
    hover: Color32,
    pressed: Color32,
    text: Color32,
}

impl From<&Tokens> for Palette {
    fn from(t: &Tokens) -> Self {
        Self {
            accent: t.accent,
            focus: t.focus,
            reject: t.reject,
            on_accent: t.on_accent,
            button: t.button,
            hover: t.hover,
            pressed: t.pressed,
            text: t.text,
        }
    }
}

/// The colours of a `kind` button in `state` with the theme `t`.
pub fn look(t: &Tokens, kind: Kind, state: State) -> Look {
    look_in(&Palette::from(t), kind, state)
}

fn look_in(p: &Palette, kind: Kind, state: State) -> Look {
    let filled = |base: Color32| {
        let base = fill_for_white(base, p.on_accent);
        // hover and press go darker: white on them only reads better
        let fill = match state {
            State::Idle | State::Disabled => base,
            State::Hovered => darker(base, 0.12),
            State::Pressed => darker(base, 0.22),
        };
        Look { fill: Some(fill), border: None, content: p.on_accent }
    };
    let look = match kind {
        Kind::Primary => filled(p.accent),
        Kind::Danger => filled(p.reject),
        Kind::Secondary => Look {
            fill: Some(match state {
                State::Idle | State::Disabled => p.button,
                State::Hovered => p.hover,
                State::Pressed => p.pressed,
            }),
            border: None,
            content: p.text,
        },
        Kind::Ghost => Look {
            fill: match state {
                State::Idle | State::Disabled => None,
                State::Hovered => Some(p.hover),
                State::Pressed => Some(p.pressed),
            },
            border: None,
            content: p.text,
        },
    };
    if state == State::Disabled {
        let fade = |c: Color32| c.gamma_multiply(0.45);
        Look { fill: look.fill.map(fade), border: look.border.map(fade), content: fade(look.content) }
    } else {
        look
    }
}

/// The face of a button: the fill and border by state, the content (text and icon) by state, and the focus ring.
#[derive(Clone, Debug, PartialEq, ComponentStyle)]
struct FaceStyle {
    #[style(surface)]
    surface: craft::ui::style::SurfaceLook,
    #[style(focus)]
    focus: FocusLook,
    #[style(metrics)]
    metrics: Metrics,
    content: Stateful<StyleColor>,
}

#[derive(craft::ui::contract::MemoProps)]
struct ButtonGlyph(Icon);

impl Glyph for ButtonGlyph {
    fn paint(&self, painter: &Painter, _: &UiTokens, rect: Rect, color: Color32, _: bool) {
        // LightCraft's own vector drawings, not a substituted SDK icon set.
        crate::icons::paint(painter, rect, self.0, color);
    }
}

/// The leaf a [`Button`] shows: the framework owns sensing, primary-release activation, cancellation, focus, the
/// keyboard and the access node; only this face (its fill, border, content and spinner) is local.
#[derive(craft::ui::contract::Component)]
struct FaceButton {
    #[common]
    common: Common,
    #[style_key]
    palette: Palette,
    #[style_key]
    kind: Kind,
    #[style_key]
    size: Size,
    #[style_key]
    busy: bool,
    galley: Option<Arc<Galley>>,
    icon: Option<Icon>,
    desired: Vec2,
    opacity: f32,
}

impl Component for FaceButton {
    const ROLE: Role = Role::BUTTON;
    const OVERLAYS: bool = false;
    const PARTS: bool = false;
    type Style = FaceStyle;
    type Output = ButtonOutput;

    fn style(cx: &StyleCx<'_>, key: FaceButtonStyleKey) -> FaceStyle {
        let color = |value: Color32| cx.color(craft::theme::Rgba::from(value));
        // a busy button shows no hover or press: there is nothing to press
        let at = |state: State| look_in(&key.palette, key.kind, if key.busy && state != State::Disabled { State::Idle } else { state });
        let states = [at(State::Idle), at(State::Hovered), at(State::Pressed), at(State::Disabled)];
        let by_state = |pick: fn(&Look) -> Color32| {
            Stateful::new(color(pick(&states[0]))).off(States::new(
                color(pick(&states[0])),
                color(pick(&states[1])),
                color(pick(&states[2])),
                color(pick(&states[3])),
            ))
        };
        let surface_fill = by_state(|l| l.fill.unwrap_or(Color32::TRANSPARENT));
        let border = by_state(|l| l.border.unwrap_or(Color32::TRANSPARENT));
        let content = by_state(|l| l.content);
        FaceStyle {
            surface: craft::ui::style::SurfaceLook::new(surface_fill).radius(CornerRadius::same(key.size.radius() as u8)).border(border, 1.0),
            // inside the control, so a narrow panel's clipping never hides the keyboard focus ring
            focus: FocusLook::new(Stroke::new(2.0, key.palette.focus), -2.0),
            metrics: Metrics::new(),
            content,
        }
    }

    fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
        self.desired
    }

    fn sense(&self) -> Sense {
        // a busy button is still reachable by the keyboard, but there is nothing to press
        if self.busy { Sense::HOVER | Sense::FOCUS } else { Sense::CLICK | Sense::FOCUS }
    }

    fn access(&self, access: &mut Access, _: &Cx<'_, Self>) {
        if self.busy {
            access.busy(true);
        }
    }

    fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
        let content = cx.resolve(&cx.style.content);
        let rect = cx.rect;
        let icon_s = self.size.icon();
        // busy: the spinner is the icon's slot; with text alone it is a smaller one in the button's own padding (a
        // little tighter), so the button never grows
        let spinner_only = self.busy && self.icon.is_none() && self.galley.is_some();
        let (slot, gap) = if spinner_only { ((self.size.padding() * 2.0 - 12.0).clamp(8.0, icon_s), 4.0) } else { (icon_s, self.size.gap()) };
        let has_slot = self.icon.is_some() || spinner_only;
        let content_w = match (&self.galley, has_slot) {
            (Some(g), true) => slot + gap + g.size().x,
            (Some(g), false) => g.size().x,
            (None, true) => slot,
            (None, false) => 0.0,
        };
        let mut x = rect.center().x - content_w / 2.0;
        let mut slot_rect = None;
        if has_slot {
            slot_rect = Some(Rect::from_center_size(pos2(x + slot / 2.0, rect.center().y), vec2(slot, slot)));
            x += slot + gap;
        }
        if let Some(slot_rect) = slot_rect {
            if self.busy {
                if cx.visible.intersects(rect) {
                    let ctx = &cx.response.ctx;
                    let painter = Painter::new(ctx.clone(), cx.response.layer_id, cx.visible);
                    crate::progress::paint_spinner(&painter, slot_rect, content.egui(), ctx.input(|i| i.time), crate::motion::reduced(ctx));
                    ctx.request_repaint_after(std::time::Duration::from_millis(33));
                }
            } else if let Some(icon) = self.icon {
                ui.draw().icon(slot_rect, &IconSpec::glyph(&ButtonGlyph(icon)).color(content));
            }
        }
        if let Some(g) = &self.galley {
            // A reserved SDK paint slot keeps the exact galley under the pipeline's clip and focus ring.
            let at = pos2(x, rect.center().y - g.size().y / 2.0);
            let shape = egui::epaint::TextShape::new(at, Arc::clone(g), content.egui()).with_opacity_factor(self.opacity);
            ui.reserve_slot(cx.visible).extend(&cx.response.ctx, vec![shape.into()]);
        }
    }

    fn finish(self, cx: Cx<'_, Self>) -> ButtonOutput {
        ButtonOutput { response: cx.response.clone() }
    }
}

/// What a [`Button`] reports: its egui geometry and hover response, and the framework's activation.
///
/// `clicked()` follows the framework's primary-release rule (including key and accessibility activation), not egui's
/// independent pointer duration limit; a busy or disabled button never reports one. Keep the output through tooltip
/// chains.
#[derive(Clone, Debug)]
pub struct ButtonOutput {
    pub response: Response,
}

impl ButtonOutput {
    pub fn clicked(&self) -> bool {
        craft::ui::contract::clicked(&self.response)
    }

    pub fn on_hover_text(mut self, text: impl Into<egui::WidgetText>) -> Self {
        self.response = self.response.on_hover_text(text);
        self
    }
}

impl Deref for ButtonOutput {
    type Target = Response;

    fn deref(&self) -> &Response {
        &self.response
    }
}

impl Outcome for ButtonOutput {
    type Value = NoValue;

    fn response(&self) -> &Response {
        &self.response
    }
}

/// A button, built and then shown with [`Button::show`] (in the layout) or [`Button::show_at`]
/// (in a given rectangle).
#[derive(Clone, Debug)]
pub struct Button<'a> {
    text: Option<&'a str>,
    icon: Option<Icon>,
    name: Option<&'a str>,
    kind: Kind,
    size: Size,
    enabled: bool,
    busy: bool,
    widget: Option<String>,
    tooltip: Option<&'a str>,
    min_width: f32,
    id_salt: Option<egui::Id>,
}

impl<'a> Button<'a> {
    /// A button with `text` (an English string, translated when drawn).
    pub fn new(text: &'a str) -> Self {
        Button {
            text: Some(text),
            icon: None,
            name: None,
            kind: Kind::default(),
            size: Size::default(),
            enabled: true,
            busy: false,
            widget: None,
            tooltip: None,
            min_width: 0.0,
            id_salt: None,
        }
    }

    /// A button showing `icon` alone; `name` is what a screen reader says and the tooltip shows.
    pub fn icon_only(icon: Icon, name: &'a str) -> Self {
        Button { text: None, icon: Some(icon), name: Some(name), ..Button::new("") }
    }

    /// An icon before the text.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }
    pub fn primary(self) -> Self {
        self.kind(Kind::Primary)
    }
    pub fn secondary(self) -> Self {
        self.kind(Kind::Secondary)
    }
    pub fn danger(self) -> Self {
        self.kind(Kind::Danger)
    }
    pub fn ghost(self) -> Self {
        self.kind(Kind::Ghost)
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }
    pub fn small(self) -> Self {
        self.size(Size::Small)
    }
    pub fn large(self) -> Self {
        self.size(Size::Large)
    }

    /// Off: drawn faded, and a click does nothing.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Working on what it was pressed for: a spinner takes the icon's place (or sits before the
    /// text, inside the button's own padding, so the button keeps its width), a click does nothing,
    /// and screen readers hear it is busy.
    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// Registered under this id (`button:…`) for scripts, tests and `ui.clickWidget`; unique on
    /// screen, as every registered id is.
    pub fn widget(mut self, id: impl Into<String>) -> Self {
        self.widget = Some(id.into());
        self
    }

    /// Shown on hover (an icon-only button shows its name without one).
    pub fn tooltip(mut self, text: &'a str) -> Self {
        self.tooltip = Some(text);
        self
    }

    /// Told apart from buttons of the same widget id in other places (each dialog's confirm is
    /// `button:dialogOk`: salted with the dialog, the keyboard's place doesn't carry from one
    /// dialog to the next).
    pub fn id_salt(mut self, salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        self.id_salt = Some(egui::Id::NULL.with(salt));
        self
    }

    /// At least this wide (a row of buttons of one width).
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    fn font(&self, t: &Tokens) -> egui::FontId {
        // the loud kinds speak a little bolder
        match self.kind {
            Kind::Primary | Kind::Danger => t.semibold(self.size.text()),
            Kind::Secondary | Kind::Ghost => t.font(self.size.text()),
        }
    }

    fn galley(&self, ui: &Ui) -> Option<Arc<Galley>> {
        let t = Tokens::get(ui.ctx());
        // laid out in no colour of its own: the face paints it in the colour of the button's state
        self.text.filter(|s| !s.is_empty()).map(|s| ui.painter().layout_no_wrap(crate::i18n::tr(s).to_string(), self.font(&t), Color32::PLACEHOLDER))
    }

    /// How big it is drawn.
    pub fn desired_size(&self, ui: &Ui) -> Vec2 {
        let h = self.size.height();
        let text_w = self.galley(ui).map_or(0.0, |g| g.size().x);
        let w = match (self.icon.is_some(), text_w > 0.0) {
            // an icon alone: a square
            (true, false) => h,
            (true, true) => self.size.padding() * 2.0 + self.size.icon() + self.size.gap() + text_w,
            (false, _) => self.size.padding() * 2.0 + text_w,
        };
        vec2(w.max(self.min_width), h)
    }

    /// Show it where the layout puts it.
    pub fn show(self, ui: &mut Ui) -> ButtonOutput {
        let size = self.desired_size(ui);
        // the layout's room, sensing nothing: the framework leaf owns the pointer
        let (_, rect) = ui.allocate_space(size);
        self.show_at(ui, rect)
    }

    /// Show it in `rect` (sized by the caller, e.g. a row of equal buttons).
    pub fn show_at(self, ui: &mut Ui, rect: Rect) -> ButtonOutput {
        let t = Tokens::get(ui.ctx());
        // stable across frames and moves: its widget id (with its salt) when it has one, else its
        // place in the ui (moved on, so the next button in the same ui gets another)
        let id = match &self.widget {
            Some(w) => ui.scope_id().with(("lc-button", w.as_str(), self.id_salt)),
            None => {
                let id = ui.auto_id_with(("lc-button", self.text.or(self.name), self.id_salt));
                ui.skip_ahead_auto_ids(1);
                id
            }
        };
        // a button in a disabled part of the window is disabled too
        let enabled = self.enabled && ui.is_enabled();
        let words = crate::i18n::tr(self.name.or(self.text).unwrap_or_default()).to_string();
        // the tooltip, or an icon's name, also while disabled (what the button would do)
        let tip = self.tooltip.or(if self.text.is_none() { self.name } else { None }).map(|tip| crate::i18n::tr(tip).to_string());
        let mut face = FaceButton {
            common: Common::new(),
            palette: Palette::from(&t),
            kind: self.kind,
            size: self.size,
            busy: self.busy,
            galley: self.galley(ui),
            icon: self.icon,
            desired: self.desired_size(ui),
            opacity: ui.opacity(),
        }
        .id(id)
        .label(words)
        .enabled(enabled);
        if let Some(tip) = tip {
            face = face.tooltip(tip);
        }
        let shown = face.show_at(ui, rect);
        if let Some(w) = self.widget
            && !super::measuring(ui)
        {
            super::register_response(w, rect, &shown.response);
        }
        shown
    }
}
