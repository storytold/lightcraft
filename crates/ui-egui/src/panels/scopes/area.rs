//! A rectangle over the edited photo, also editable by keyboard as four percentage fields.

use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::Text;
use craft::ui::style::TypeRole;
use craft::ui::text::NumberField;
use egui::{Rect, Response, Ui};
use lightcraft_catalog::PhotoId;
use lightcraft_engine::scope::ScopeArea;
use serde_json::json;

use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};
use crate::panels::detail::host::live;
use crate::state::{BeforeAfter, RightPanel, ViewMode};
use crate::theme::Tokens;
use crate::widgets::register_response;

/// A small button: whether it was clicked, and its egui id (to move the focus to it).
fn button(ui: &mut Ui, id: &str, name: &str) -> (bool, egui::Id) {
    let b = Button::new(tr(name).to_owned()).id_salt(id).size(craft::theme::ControlSize::Sm).show(ui);
    if !live(ui) {
        return (false, b.response.id);
    }
    register_response(id.to_owned(), b.response.rect, &b.response);
    (b.clicked(), b.response.id)
}

/// What a screen reader says of the selected `area`.
fn describe(area: ScopeArea) -> String {
    let [l, t, r, b] = area.bounds().map(|edge| (edge * 100.0).round() as u32);
    tr_format!("Selected area {left}–{right}% across, {top}–{bottom}% down", left = l, right = r, top = t, bottom = b)
}

fn edge(ui: &mut Ui, id: &str, name: &str, value: f32, range: std::ops::RangeInclusive<f64>) -> Option<f32> {
    let shown = f64::from(value) * 100.0;
    let mut next = Some(shown);
    Text::new(tr(name).to_owned()).role(TypeRole::Caption).show(ui);
    let rect = ui.allocate_exact_size(egui::vec2(64.0, ui.spacing().interact_size.y), egui::Sense::hover()).0;
    let field = NumberField::new(tr(name).to_owned(), Bind::bound(&mut next)).id_salt(id).range(range).step(1.0).commit_decimals(2).show_at(ui, rect);
    if !live(ui) {
        return None;
    }
    register_response(id.to_owned(), field.response.rect, &field.response);
    next.filter(|&n| n.is_finite() && n != shown).map(|n| (n / 100.0) as f32)
}

fn can_draw(app: &LightcraftApp) -> bool {
    app.ui.view == ViewMode::Detail && app.ui.right == RightPanel::Edit && !app.ui.fullscreen && app.ui.before_after == BeforeAfter::Off
}

pub(super) fn controls(app: &mut LightcraftApp, ui: &mut Ui, id: PhotoId, command: &str) {
    let region = app.ui.scope_region.for_photo(Some(id));
    ui.horizontal_wrapped(|ui| {
        let (toggled, select) = button(ui, "button:scopeSelectArea", if region.selecting { "Done" } else { "Select Area…" });
        if toggled {
            let _ = app.run(command, json!({"selectArea": !region.selecting}));
        }
        // Whole Photo leaves with its click: the focus goes to the button that selects an area again
        if region.area.is_some() && button(ui, "button:scopeWhole", "Whole Photo").0 {
            let _ = app.run(command, json!({"area":null, "selectArea":false}));
            craft::ui::runtime::focus::request(ui.ctx(), craft::ui::runtime::focus::FocusTarget::Id(select));
        }
    });
    if let Some(area) = region.area {
        let description = describe(area);
        ui.label(egui::RichText::new(description.clone()).color(Tokens::get(ui.ctx()).text_label).small());
        // a polite live region says the area once a drag has ended, not each range the drag passes through
        let said = egui::Id::unique("lc-scope-area-said");
        let dragging = region.selecting && ui.input(|i| i.pointer.any_down());
        let text = if dragging {
            ui.data(|d| d.get_temp::<String>(said))
        } else {
            ui.data_mut(|d| d.insert_temp(said, description.clone()));
            Some(description)
        };
        if let Some(text) = text {
            let says = ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
            says.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.clone()));
            crate::widgets::announce_live(&says);
        }
    } else {
        ui.data_mut(|d| d.remove::<String>(egui::Id::unique("lc-scope-area-said")));
    }
    if !region.selecting {
        return;
    }
    let help = if can_draw(app) {
        "Drag across the photo or set the edges in percent."
    } else {
        "Set the edges in percent, or open a single edited photo to draw the area."
    };
    Text::new(tr(help).to_owned()).role(TypeRole::Caption).show(ui);
    let mut bounds = region.area.map_or([0.0, 0.0, 1.0, 1.0], ScopeArea::bounds);
    let mut changed = false;
    for pair in
        [[(0, "field:scopeLeft", "Left"), (2, "field:scopeRight", "Right")], [(1, "field:scopeTop", "Top"), (3, "field:scopeBottom", "Bottom")]]
    {
        ui.horizontal_wrapped(|ui| {
            for (i, key, label) in pair {
                let range = if i < 2 {
                    0.0..=(f64::from(bounds[i + 2]) * 100.0 - 0.01).max(0.0)
                } else {
                    (f64::from(bounds[i - 2]) * 100.0 + 0.01).min(100.0)..=100.0
                };
                if let Some(value) = edge(ui, key, label, bounds[i], range) {
                    bounds[i] = value;
                    changed = true;
                }
            }
        });
    }
    if changed && let Some(area) = ScopeArea::new(bounds) {
        let _ = app.run(command, json!({"area":area}));
    }
}

/// Take the loupe's primary drag only while the region editor is open. The selection is relative
/// to the full fitted photo so zooming or panning never changes what is measured.
pub(crate) fn select(app: &mut LightcraftApp, ui: &Ui, response: &Response, image: Rect, canvas: Rect) -> bool {
    let region = app.ui.scope_region.for_photo(app.session.active());
    // an armed tool (a picker, targeted adjustment, lens blur) keeps the photo's clicks and drags
    if !region.selecting || !can_draw(app) || !app.ui.tool.is_empty() || !image.is_positive() || ui.input(|i| i.key_down(egui::Key::Backslash)) {
        return false;
    }
    let Some(owner) = super::controls_owner(app) else { return false };
    let visible = canvas.intersect(image);
    let mut selected = region.area;
    if response.hovered() && ui.ctx().pointer_hover_pos().is_some_and(|p| visible.contains(p)) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if response.dragged_by(egui::PointerButton::Primary)
        && let Some((from, to)) = ui.input(|i| i.pointer.press_origin().zip(i.pointer.interact_pos()))
        && visible.contains(from)
    {
        let rect = Rect::from_two_pos(from, visible.clamp(to));
        let start = (rect.min - image.min) / image.size();
        let end = (rect.max - image.min) / image.size();
        if let Some(area) = ScopeArea::new([start.x, start.y, end.x, end.y])
            && Some(area) != selected
        {
            let _ = app.run(super::row_of(owner).command, json!({"area":area}));
            selected = Some(area);
        }
    }
    if let Some(area) = selected {
        let [l, t, r, b] = area.bounds();
        let at = |x, y| image.min + image.size() * egui::vec2(x, y);
        let rect = Rect::from_min_max(at(l, t), at(r, b));
        let painter = ui.painter_at(canvas);
        let tokens = Tokens::get(ui.ctx());
        let px = 1.0 / ui.ctx().pixels_per_point();
        for stroke in [egui::Stroke::new(3.0 * px, tokens.ring_inner), egui::Stroke::new(px, tokens.ring_active)] {
            painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Middle);
        }
        crate::widgets::register_geometry(ui.ctx(), "canvas:scopeArea", rect);
        // a node for screen readers (no Tab stop, no input: the percent fields are the keyboard way to set it)
        let node = ui.interact(rect, egui::Id::unique("lc-scope-area-overlay"), egui::Sense::hover());
        let name = describe(area);
        node.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, name.clone()));
    }
    true
}
