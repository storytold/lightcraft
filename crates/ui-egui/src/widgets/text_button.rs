//! The legacy dense text-button face on the SDK component pipeline.
//!
//! This is not `buttons::Button`: its private style cannot express our exact Label-role
//! label (`text_button_font`), +18/min-37 width and 24 pt height. Keep that face/measurement here; the framework
//! owns sensing, primary activation, cancellation, focus, keyboard and accessibility.

use std::ops::Deref;
use std::sync::Arc;

use craft::behavior::Metrics;
use craft::theme::{Stateful, States};
use craft::ui::contract::{Common, Component, Cx, MeasureCx, NoValue, Outcome, PaintUi, Props as _, Role, Show as _};
use craft::ui::style::{ComponentStyle, FocusLook, StyleCx, SurfaceLook};
use egui::{Color32, CornerRadius, Galley, Response, Stroke, Ui, Vec2, vec2};

use crate::theme::Tokens;

/// All face colours participate in the style key, including the currently installed app theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Palette {
    button: Color32,
    hover: Color32,
    pressed: Color32,
    text: Color32,
    focus: Color32,
    border: Color32,
}

impl From<&Tokens> for Palette {
    fn from(t: &Tokens) -> Self {
        Self { button: t.button, hover: t.hover, pressed: t.pressed, text: t.text, focus: t.focus, border: t.button_border }
    }
}

#[derive(Clone, Debug, PartialEq, ComponentStyle)]
struct DenseStyle {
    #[style(surface)]
    surface: SurfaceLook,
    #[style(focus)]
    focus: FocusLook,
    #[style(metrics)]
    metrics: Metrics,
}

/// How the dense button is painted. `Outlined` is for a strip filled with the canvas colour,
/// where the plain fill would vanish. `Quiet` has no fill until hovered (the Ghost rule in
/// `button.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Face {
    Filled,
    Outlined,
    Quiet,
}

#[derive(Component)]
struct DenseTextButton {
    #[common]
    common: Common,
    #[style_key]
    palette: Palette,
    #[style_key]
    active: bool,
    #[style_key]
    face: Face,
    galley: Arc<Galley>,
    opacity: f32,
    /// A width fixed by the row the button shares, in place of the label's own.
    width: Option<f32>,
}

impl DenseTextButton {
    fn new(ui: &Ui, label: &str, active: bool, face: Face) -> Self {
        let t = Tokens::get(ui.ctx());
        let galley = ui.painter().layout_no_wrap(label.to_owned(), crate::widgets::text_button_font(ui), t.text);
        Self { common: Common::new(), palette: Palette::from(&t), active, face, galley, opacity: ui.opacity(), width: None }
            .label(label.to_owned())
            .selected(active)
    }

    fn desired_size(&self) -> Vec2 {
        vec2(self.width.unwrap_or_else(|| super::text_button_width(self.galley.size().x)), 24.0)
    }
}

impl Component for DenseTextButton {
    const ROLE: Role = Role::BUTTON;
    const OVERLAYS: bool = false;
    const PARTS: bool = false;
    type Style = DenseStyle;
    type Output = TextButtonOutput;

    fn style(cx: &StyleCx<'_>, key: DenseTextButtonStyleKey) -> DenseStyle {
        let p = key.palette;
        let color = |value: Color32| cx.color(craft::theme::Rgba::from(value));
        // The original selected face stays pressed even when hovered. A disabled scope already
        // fades its painter; do not fade its colours twice or change the selected surface.
        let fill = if key.active {
            Stateful::new(color(p.pressed))
        } else if key.face == Face::Quiet {
            let idle = color(Color32::TRANSPARENT);
            Stateful::new(idle).off(States::new(idle, color(p.hover), color(p.pressed), idle))
        } else {
            Stateful::new(color(p.button)).off(States::new(color(p.button), color(p.hover), color(p.hover), color(p.button)))
        };
        let surface = SurfaceLook::new(fill).radius(CornerRadius::same(4));
        let surface = if key.face == Face::Outlined { surface.border(Stateful::new(color(p.border)), 1.0) } else { surface };
        DenseStyle {
            surface,
            // Inside the control so narrow/mobile clipping never hides the keyboard focus ring.
            focus: FocusLook::new(Stroke::new(2.0, p.focus), -2.0),
            metrics: Metrics::new(),
        }
    }

    fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
        self.desired_size()
    }

    fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
        // A reserved SDK paint slot keeps the exact existing galley, under the pipeline's clip
        // and focus ring. It creates no widget, id, focus stop or second interaction owner.
        let shape = egui::epaint::TextShape::new(cx.rect.center() - self.galley.size() / 2.0, Arc::clone(&self.galley), self.palette.text)
            .with_opacity_factor(self.opacity);
        ui.reserve_slot(cx.visible).extend(&cx.response.ctx, vec![shape.into()]);
    }

    fn finish(self, cx: Cx<'_, Self>) -> TextButtonOutput {
        TextButtonOutput { response: cx.response.clone() }
    }
}

/// A dense button's SDK activation and its egui geometry/hover response.
///
/// `clicked()` follows the SDK's primary-release rule (including key/AT activation), not
/// egui's independent pointer duration limit. Keep the output through tooltip chains; a menu
/// the button opens is a framework `Menu` opened by `response` with `Trigger::Click`.
/// No response flags or pointer/keyboard events are synthesized or rewritten by this adapter.
#[derive(Clone, Debug)]
pub struct TextButtonOutput {
    pub response: Response,
}

impl TextButtonOutput {
    pub fn clicked(&self) -> bool {
        craft::ui::contract::clicked(&self.response)
    }

    pub fn on_hover_text(mut self, text: impl Into<egui::WidgetText>) -> Self {
        self.response = self.response.on_hover_text(text);
        self
    }
}

impl Deref for TextButtonOutput {
    type Target = Response;

    fn deref(&self) -> &Response {
        &self.response
    }
}

impl Outcome for TextButtonOutput {
    type Value = NoValue;

    fn response(&self) -> &Response {
        &self.response
    }
}

pub(super) fn show(ui: &mut Ui, id: &str, label: &str, name: Option<&str>, active: bool, face: Face) -> TextButtonOutput {
    show_wide(ui, id, label, name, active, face, None)
}

/// [`show`] `width` wide (when given) in place of the label's own width.
pub(super) fn show_wide(ui: &mut Ui, id: &str, label: &str, name: Option<&str>, active: bool, face: Face, width: Option<f32>) -> TextButtonOutput {
    let label = if id.starts_with("labelSet-") { label } else { crate::i18n::tr(label) };
    let mut button = DenseTextButton::new(ui, label, active, face);
    if let Some(name) = name {
        button = button.label(name.to_owned());
    }
    button.width = width.filter(|w| w.is_finite()).map(|w| w.max(1.0));
    // Use the existing egui layout allocation, not SDK flow allocation, to retain horizontal_wrapped
    // rows and RTL placement. It reserves the room and senses nothing: only the SDK leaf owns clicks.
    let (_, rect) = ui.allocate_space(button.desired_size());
    let response = button.id_salt(("lightcraft-text-button", id)).show_at(ui, rect);
    // Framework Pages/layout can run this closure to measure before the real draw. Publishing
    // that invisible run would produce a duplicate automation registration with a stale rect.
    if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
        super::register_response(format!("button:{id}"), rect, &response);
    }
    response
}

#[cfg(test)]
#[path = "tests_text_button.rs"]
mod tests;
