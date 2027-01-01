//! CIE Lab on the same display-referred preview that Pixel Values reads.
use super::{LightcraftApp, PhotoId, Rect, Tokens, pos2, vec2};
use crate::i18n::tr;
use crate::panels::detail::host;
use crate::widgets::{announce_live, register_response};
use craft::theme::TypeRole;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};
use serde_json::json;

const CHANNELS: [(&str, &str, &str); 3] =
    [("l", "L*", "L* — Lightness from black to white"), ("a", "a*", "a* — Green to red"), ("b", "b*", "b* — Blue to yellow")];

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let live = host::live(ui);
    let key = if live { crate::panels::scopes::request(app, id) } else { None };
    ui.horizontal_wrapped(|ui| {
        ui.strong(tr("Lab · D65"));
        for ((key, label, tip), on) in CHANNELS.into_iter().zip(app.ui.lab_channels) {
            let mut value = on;
            let enabled = !on || app.ui.lab_channels.iter().filter(|v| **v).count() > 1;
            let shown = Checkbox::new(Bind::bound(&mut value)).id_salt(("histogram-lab", key)).label(tr(label).to_owned()).enabled(enabled).show(ui);
            if live {
                register_response(format!("histogram:lab:{key}"), shown.response.interact_rect, &shown.response);
                shown.response.on_hover_text(tr(tip));
                if enabled && value != on {
                    let _ = app.run("view.setHistogram", json!({(key):value}));
                }
            }
        }
    });
    let t = Tokens::get(ui.ctx());
    let (plot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), egui::Sense::hover());
    ui.painter().rect_filled(plot, 0.0, t.field);
    if !live {
        return;
    }
    let title = tr("Lab Histogram");
    let target = host::target(ui, ("edit-histogram", id), plot, host::Target::new(title));
    register_response("histogram", plot, &target.response);
    host::context_menu(ui, &target.response, title, |ui| super::scope_menu(app, ui));
    let unavailable = key.is_none_or(|key| app.renderer.scope_render_failed(key))
        || app.renderer.lab_measure_failed()
        || app.session.catalog.photo(id).is_some_and(|p| p.is_video());
    let data = app
        .renderer
        .lab_measurement()
        .filter(|m| m.photo == id && m.space == app.ui.scope_space)
        .and_then(|m| m.lab.as_ref())
        .filter(|_| !unavailable);
    let mut description = tr("Shift+F10 or the context-menu key opens the scope menu").to_owned();
    if let Some(h) = data.filter(|h| h.total > 0) {
        let visible = app.ui.lab_channels.iter().filter(|v| **v).count();
        let height = plot.height() / visible.max(1) as f32;
        let mut y = plot.top();
        for (((_, label, tip), bins), on) in CHANNELS.into_iter().zip([h.l.as_slice(), h.a.as_slice(), h.b.as_slice()]).zip(app.ui.lab_channels) {
            if on {
                let row = Rect::from_min_size(pos2(plot.left(), y), vec2(plot.width(), height));
                let peak = channel(ui, row, &t, label, bins);
                let summary = crate::i18n::tr_format!("{} · peak at {}", tr(tip), peak);
                description.push('\n');
                description.push_str(&summary);
                y += height;
            }
        }
    } else {
        let text = tr(if unavailable || data.is_some() { "Lab histogram unavailable" } else { "Measuring Lab histogram…" });
        ui.painter().text(plot.center(), egui::Align2::CENTER_CENTER, text, Tokens::role(ui, TypeRole::Label), t.text);
        description.push('\n');
        description.push_str(text);
    }
    ui.ctx().accesskit_node_builder(target.response.id, |node| node.set_description(description));
    if target.has_focus() {
        ui.painter().rect_stroke(plot, 2.0, egui::Stroke::new(2.0, t.focus), egui::StrokeKind::Inside);
    }
    announce_live(&target.response);
}

/// One scale per row. The neutral line and signed end labels distinguish
/// the chromatic axes from lightness without relying on colour.
fn channel(ui: &egui::Ui, row: Rect, t: &Tokens, label: &str, bins: &[u32]) -> i32 {
    let p = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
    let signed = bins.len() == 256;
    let offset = if signed { 128 } else { 0 };
    let (peak, high) = bins.iter().copied().enumerate().max_by_key(|(_, n)| *n).unwrap_or_default();
    let peak = peak as i32 - offset;
    let r = row.shrink2(vec2(6.0, 3.0));
    let bottom = r.bottom() - 14.0;
    let step = r.width() / bins.len() as f32;
    for (i, &n) in bins.iter().enumerate().filter(|(_, n)| **n != 0) {
        let height = ((bottom - r.top()) * (n as f32 / high.max(1) as f32).sqrt()).max(1.0);
        let x = r.left() + step * i as f32;
        p.rect_filled(Rect::from_min_max(pos2(x, bottom - height), pos2(x + step.max(1.0), bottom)), 0.0, t.text_label);
    }
    if signed {
        p.line_segment([pos2(r.center().x, r.top()), pos2(r.center().x, bottom)], egui::Stroke::new(1.0, t.accent));
    }
    // axis labels drawn inside the plot strip: an exact size, not a type role
    let (left, right) = if signed { ("−128", "+127") } else { ("0", "100") };
    p.text(r.left_bottom(), egui::Align2::LEFT_BOTTOM, left, t.font(11.0), t.text);
    p.text(r.right_bottom(), egui::Align2::RIGHT_BOTTOM, right, t.font(11.0), t.text);
    p.text(r.center_bottom(), egui::Align2::CENTER_BOTTOM, crate::i18n::tr_format!("{} · peak at {}", tr(label), peak), t.font(11.0), t.text);
    peak
}
