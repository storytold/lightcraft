//! Host-painted click targets and context menus on the SDK pipeline.
//!
//! The detail, compare, filmstrip and faces pages paint their own pictures (photo canvases, thumbnails, face
//! crops, badges). What was a raw `ui.interact(.., Sense::click())` over such a picture is a [`HostTarget`]: the host
//! still paints the face, and the SDK owns sensing, the press machine (double click), keyboard activation, the focus
//! ring and the accessibility node, as the keyword list's and the Profiles tiles' controls do.

use std::hash::Hash;
use std::ops::Deref;

use craft::behavior::{Granularity, Metrics, NavMove, PressPhase, Sense};
use craft::keymap::{Chord, Key};
use craft::ui::contract::ShowContainer as _;
use craft::ui::contract::overlay::opened_from;
use craft::ui::contract::{Common, Component, Cx, Focus as _, NoValue, Outcome, PaintUi, Pointer as _, Props as _, Role, Show as _, Trigger};
use craft::ui::menu::Menu;
use craft::ui::runtime::access::Access;
use craft::ui::runtime::focus::{ActivateKeys, KeepKeys, KeyUse, NudgeMods, focus_in_scope, is_focused};
use craft::ui::style::{ComponentStyle, FocusLook, StyleCx};
use egui::{Color32, Rect, Response, Ui};

#[derive(Clone, Debug, PartialEq, ComponentStyle)]
struct TargetStyle {
    #[style(focus)]
    focus: FocusLook,
    #[style(metrics)]
    metrics: Metrics,
}

/// How a host-painted target takes part in input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Mode {
    /// A control: it activates, takes the keyboard focus (a Tab stop) and shows the focus ring.
    Control,
    /// A pointer-only control (a cell or a caption that resets on a double click): it activates from the pointer but is
    /// no Tab stop.
    Pointer,
    /// A label over a canvas that only explains itself on hover; it takes no press, so the canvas beneath keeps its clicks.
    Hover,
}

const RETURN: &[Chord] = &[Chord::plain(Key::Enter)];

#[derive(craft::ui::contract::Component)]
struct HostTarget {
    #[common]
    common: Common,
    drag: bool,
    own_return: bool,
    returned: bool,
    /// Announced as a selectable list item (a photo's thumbnail), not a button.
    list_item: bool,
    /// The tooltip repeats part of the name, so it is not the description too ([`Target::tooltip_in_name`]).
    tooltip_in_name: bool,
    /// Keeps the four arrows while focused and reports them ([`Target::arrows`]).
    arrows: bool,
    /// The arrows taken this pass.
    taken: Vec<(NavMove, bool)>,
    #[style_key]
    mode: Mode,
}

impl Component for HostTarget {
    const ROLE: Role = Role::BUTTON;
    const PARTS: bool = false;
    const OVERLAYS: bool = false;
    type Style = TargetStyle;
    type Output = HostOutput;

    /// The focus ring is the framework's own, as every control's.
    fn style(cx: &StyleCx<'_>, _: HostTargetStyleKey) -> TargetStyle {
        TargetStyle { focus: cx.focus_look(), metrics: Metrics::new() }
    }

    const ALT_ROLES: &'static [Role] = &[Role::LABEL, Role::LIST_ITEM];

    fn sense(&self) -> Sense {
        match self.mode {
            Mode::Pointer if self.drag => Sense::CLICK | Sense::DRAG,
            Mode::Pointer => Sense::CLICK,
            Mode::Control if self.drag => Sense::CLICK | Sense::DRAG | Sense::FOCUS,
            Mode::Control => Sense::CLICK | Sense::FOCUS,
            Mode::Hover => Sense::HOVER,
        }
    }

    fn access(&self, access: &mut Access, _: &Cx<'_, Self>) {
        if self.tooltip_in_name {
            access.untipped();
        }
        match self.mode {
            // a list item carries AccessKit's selected state, which macOS reads as "selected"; a button's selected
            // state is published as toggled, which macOS reads as a check box
            Mode::Control | Mode::Pointer if self.list_item => {
                access.role(Role::LIST_ITEM);
            }
            Mode::Control | Mode::Pointer => {}
            Mode::Hover => {
                access.role(Role::LABEL);
            }
        }
    }

    fn keys(&self) -> KeyUse {
        let keys = if self.own_return { Self::KEYS.with_activate(ActivateKeys::Space).with_claims(RETURN) } else { Self::KEYS };
        if self.arrows {
            // plain and Shift arrows only: Cmd/Ctrl and Alt with an arrow stay the app's
            keys.with_keep(KeepKeys::BlockArrows).with_moves().with_nudge_mods(NudgeMods::STEPS)
        } else {
            keys
        }
    }

    fn update(&mut self, cx: &mut Cx<'_, Self>) {
        self.returned = self.own_return && cx.take_claimed(RETURN[0]);
        if !self.arrows {
            return;
        }
        while let Some((mv, mods)) = cx.intents().take_move_where(|mv, mods| {
            matches!(mv, NavMove::Back | NavMove::Forward | NavMove::Up | NavMove::Down) && !mods.lead && !mods.fine && mods.by == Granularity::Unit
        }) {
            self.taken.push((mv, mods.extend));
        }
    }

    /// The host paints the face.
    fn paint(&mut self, _: &mut PaintUi<'_>, _: &Cx<'_, Self>) {}

    fn finish(self, cx: Cx<'_, Self>) -> HostOutput {
        let clicks = if cx.activation().is_some() {
            match cx.press().phase {
                PressPhase::Release { start, click: true, .. } => start.clicks,
                _ => 1,
            }
        } else {
            0
        };
        let by_key = cx.activation().is_some_and(|activation| activation.by_key);
        // egui's drag_stopped is only set while the press is still down, so the pass of the release is read from the
        // press itself (as mask_controls' HitOutput does)
        let drag_ended = matches!(cx.press().phase, PressPhase::Release { click: false, .. } | PressPhase::Cancel { .. });
        HostOutput { response: cx.response.clone(), clicks, by_key, returned: self.returned, drag_ended, arrows: self.taken }
    }
}

/// What a host-painted target reports: its response, whether it was activated (pointer or keyboard) and whether
/// that was a double click.
pub(crate) struct HostOutput {
    pub response: Response,
    clicks: u32,
    by_key: bool,
    returned: bool,
    drag_ended: bool,
    arrows: Vec<(NavMove, bool)>,
}

impl HostOutput {
    /// Activated this pass, by pointer release or keyboard.
    pub fn clicked(&self) -> bool {
        craft::ui::contract::clicked(&self.response)
    }

    /// The activation was the second press of a double click.
    pub fn double_clicked(&self) -> bool {
        self.clicked() && self.clicks >= 2
    }

    /// Activated this pass from the keyboard, or by a screen reader's click.
    pub fn by_key(&self) -> bool {
        self.by_key
    }

    /// Return was pressed on it (a target with its own Return).
    pub fn returned(&self) -> bool {
        self.returned
    }

    /// A press that moved past the click slop ended this pass: released, or cancelled. This stands in for egui's
    /// `drag_stopped`, which the framework's response does not report on the pass of the release.
    pub fn drag_ended(&self) -> bool {
        self.drag_ended
    }

    /// The arrow moves a [`Target::arrows`] control took this pass, in order, each with whether Shift was held.
    pub fn arrows(&self) -> &[(NavMove, bool)] {
        &self.arrows
    }
}

impl Deref for HostOutput {
    type Target = Response;

    fn deref(&self) -> &Response {
        &self.response
    }
}

impl Outcome for HostOutput {
    type Value = NoValue;

    fn response(&self) -> &Response {
        &self.response
    }
}

/// What a target needs besides where it is.
pub(crate) struct Target<'a> {
    /// The accessible name.
    pub label: String,
    /// A hover tooltip; empty for none.
    pub tooltip: String,
    /// Whether the name already says what the tooltip does ([`Target::tooltip_in_name`]).
    pub tooltip_in_name: bool,
    /// Whether a press may become a drag (the host reads `drag_started` from the response).
    pub drag: bool,
    /// Whether the target reads as the selected one.
    pub selected: bool,
    /// Whether Return is the host's to read (it does something else than a click); Space alone activates then.
    pub own_return: bool,
    /// Whether it reads as a selectable list item (a photo's thumbnail) rather than a button.
    pub list_item: bool,
    /// Whether it keeps the four arrow keys while focused.
    pub arrows: bool,
    /// How it takes part in input.
    pub mode: Mode,
    _lifetime: std::marker::PhantomData<&'a ()>,
}

impl<'a> Target<'a> {
    pub fn new(label: impl Into<String>) -> Self {
        Target {
            label: label.into(),
            tooltip: String::new(),
            tooltip_in_name: false,
            drag: false,
            selected: false,
            own_return: false,
            list_item: false,
            arrows: false,
            mode: Mode::Control,
            _lifetime: std::marker::PhantomData,
        }
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = tooltip.into();
        self
    }

    /// A tooltip that shows what the name already says: it is not read a second time as the description.
    pub fn tooltip_in_name(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip_in_name = true;
        self.tooltip(tooltip)
    }

    pub fn drag(mut self) -> Self {
        self.drag = true;
        self
    }

    /// Keep the plain and Shift arrows while focused; [`HostOutput::arrows`] reports them.
    pub fn arrows(mut self) -> Self {
        self.arrows = true;
        self
    }

    /// A label that only shows its tooltip on hover.
    pub fn hover_only(mut self) -> Self {
        self.mode = Mode::Hover;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Return is the host's to read, and only Space activates.
    pub fn own_return(mut self) -> Self {
        self.own_return = true;
        self
    }

    /// A photo's thumbnail: a selectable list item, selected or not, as the filmstrip's (`widgets::announce_cell`).
    pub fn list_item(mut self) -> Self {
        self.list_item = true;
        self
    }

    /// Pointer-only: no Tab stop.
    pub fn pointer_only(mut self) -> Self {
        self.mode = Mode::Pointer;
        self
    }
}

/// Show a host-painted target over `rect`, named `key` for egui. The caller registers its automation name with
/// `register_response` when the pass is a live one.
pub(crate) fn target(ui: &mut Ui, key: impl Hash + std::fmt::Debug, rect: Rect, spec: Target<'_>) -> HostOutput {
    let mut control = HostTarget {
        common: Common::new(),
        drag: spec.drag,
        own_return: spec.own_return,
        returned: false,
        list_item: spec.list_item,
        tooltip_in_name: spec.tooltip_in_name,
        arrows: spec.arrows,
        taken: Vec::new(),
        mode: spec.mode,
    }
    .id(egui::Id::unique(key))
    .label(spec.label)
    .selected(spec.selected)
    .enabled(ui.is_enabled());
    if !spec.tooltip.is_empty() {
        control = control.tooltip(spec.tooltip);
    }
    let out = control.show_at(ui, rect);
    // A pointer click acts and leaves no keyboard focus behind, as the raw click targets these replace did: a focused
    // control makes the shell treat the next Escape as a text field's (so Escape would not go back from the photo) and
    // leaves an earlier sidebar list owning arrows and Space (#5836). A key activation keeps its focus.
    if out.clicked() && !out.by_key {
        let stale = (!craft::ui::runtime::overlay::any_open(ui.ctx(), craft::ui::runtime::overlay::OpenFilter::Keys))
            .then(|| craft::ui::runtime::focus::focused_rec(ui.ctx()).map(|rec| rec.stop.root))
            .flatten();
        ui.ctx().memory_mut(|memory| {
            memory.surrender_focus(out.response.id);
            if let Some(root) = stale {
                memory.surrender_focus(root);
            }
        });
    }
    out
}

/// Whether this pass draws and acts: not an invisible sizing pass and not an SDK measuring run.
pub(crate) fn live(ui: &Ui) -> bool {
    !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx())
}

/// The SDK context menu of `response`: secondary click and Shift+F10 open it. While photos are carried, or in a
/// measuring pass, it shows nothing. The body shows `MenuItem`s (or submenu rows), whose run closes the menu.
pub(crate) fn context_menu(ui: &mut Ui, response: &Response, label: &str, body: impl FnMut(&mut Ui)) {
    context_menu_with_badge(ui, response, None, label, body);
}

/// An overlapping badge and its photo open one menu, not two menus at the same pointer position.
pub(super) fn context_menu_with_badge(ui: &mut Ui, response: &Response, badge: Option<&Response>, label: &str, mut body: impl FnMut(&mut Ui)) {
    if !live(ui) || crate::widgets::carrying(ui.ctx()) {
        return;
    }
    let menu = Menu::context(label.to_owned(), response).id_salt(("lc-context-menu", response.id));
    let menu = if let Some(badge) = badge { menu.opened_by(badge, Trigger::Context) } else { menu };
    // A closing menu gives the keyboard focus to its opener, also when the opener did not have it. The photo or control
    // then kept the arrows from Previous / Next Photo. So the opener keeps the focus only when it had it as the menu
    // opened: from the keyboard and for a screen reader it does, for a right-click only when it was focused before.
    let ctx = ui.ctx().clone();
    let focused = || [Some(response), badge].into_iter().flatten().any(|opener| is_focused(&ctx, opener.id));
    let had_focus = focused();
    let shown = menu.show(ui, |ui, _| body(ui));
    // (the menu closes in this pass with the focus still on one of its rows)
    let closing_inside = shown.closed.is_some() && focus_in_scope(&ctx, shown.response.id) == Some(true);
    let open = opened_from(&ctx, response.id);
    // (wherever the button came up: the menu opens under the pointer, which may have moved on to this photo since)
    let right_click = ctx.input(|input| input.pointer.secondary_released());
    // the last menu shown here: the frame it closed in (this one while it is open), whether it is open, and whether the
    // opener keeps the focus, which comes back up to two frames after that (and one frame more, for a caller that leaves
    // the menu out of a frame, as the Color Grading wheels do)
    let key = response.id.with("lc-context-menu-focus");
    let frame = ctx.cumulative_frame_nr();
    let last = ctx.data(|data| data.get_temp::<(u64, bool, bool)>(key)).filter(|(at, ..)| at.saturating_add(3) >= frame);
    let (at, keeps) = match last {
        // (a right-click in the place of a menu that just closed: the focus may be on its way back from that one. While
        // the menu stays open, a right-click's menu holds the focus itself, so an opener that has it was given it by a
        // request, as a screen reader's, which it keeps)
        Some((at, was_open, keeps)) if was_open || !open || right_click => {
            (if was_open || open { frame } else { at }, keeps || (was_open && open && had_focus))
        }
        _ if open => (frame, had_focus),
        _ => return,
    };
    ctx.data_mut(|data| data.insert_temp(key, (at, open, keeps)));
    if !keeps {
        // (from the widget that holds it: the opener, or for a control in a docked panel the dock. In the pass the menu
        // closes it is still in the menu: dropped there, the framework has nothing to give back, and the arrows of the
        // next frames reach the photos)
        if (focused() || closing_inside)
            && let Some(holder) = ctx.memory(|memory| memory.focused())
        {
            ctx.memory_mut(|memory| memory.surrender_focus(holder));
        }
        if !open {
            ctx.request_repaint();
        }
    }
}

/// LightCraft's own vector icon as the glyph of a framework button (a leading or trailing icon, 16 points).
#[derive(craft::ui::contract::MemoProps)]
pub(crate) struct IconGlyph(pub crate::icons::Icon);

impl craft::ui::primitives::Glyph for IconGlyph {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: Rect, color: Color32, _: bool) {
        crate::icons::paint(painter, Rect::from_center_size(rect.center(), egui::vec2(16.0, 16.0)), self.0, color);
    }
}
