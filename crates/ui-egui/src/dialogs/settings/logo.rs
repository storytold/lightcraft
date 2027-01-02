//! Settings ▸ Interface ▸ Logo: cross-platform three-card selector for the window title-bar icon
//! (`TitleBarLogoMode`: Full color, Astronomical red, Transparent).

use craft::behavior::NavShape;
use craft::theme::TypeRole;
use craft::ui::choice::{Radio, RadioGroup};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::runtime::focus::{self, FocusTarget};
use egui::{Color32, Pos2, Rect, Sense, Stroke, StrokeKind, TextureId, Ui, pos2, vec2};

use super::widgets::{heading, hint};
use super::{LightcraftApp, Tokens};
use crate::state::TitleBarLogoMode;

/// Renders the standalone cross-platform **Logo** section between **Appearance** and **Filmstrip**.
pub(super) fn logo_section(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let pad = craft::ui::runtime::env::Env::of(ui).tokens.space.pad.regular;
    heading(ui, t, "Logo");

    let live = super::controls::live(ui);
    let reading_filter = crate::dialogs::settings::reading_for_filter(ui.ctx());
    let textures = if reading_filter { None } else { crate::title_bar_logo::preview_textures(ui.ctx()) };
    let current = app.ui.settings.title_bar_logo_mode;
    let selected_idx = TitleBarLogoMode::ALL.iter().position(|&m| m == current).unwrap_or(0) as u8;

    let available = ui.available_width();
    let finite_available = if available.is_finite() { available } else { 520.0 };
    let horizontal = finite_available >= 430.0;
    let card_width = if horizontal {
        ((finite_available - 2.0 * gap.card_column) / 3.0).floor().clamp(134.0, 200.0)
    } else {
        finite_available.clamp(160.0, 520.0)
    };
    let preview_h = 40.0;
    let label_h = 24.0;
    let card_h = pad * 2.0 + preview_h + gap.tight + label_h;
    let group_size =
        if horizontal { vec2(card_width * 3.0 + gap.card_column * 2.0, card_h) } else { vec2(card_width, card_h * 3.0 + gap.tight * 2.0) };

    let (group_rect, _) = ui.allocate_exact_size(group_size, Sense::hover());

    if !live {
        // Sizing passes and Settings Filter scanning draw labels without registering live owners.
        for (index, mode) in TitleBarLogoMode::ALL.iter().copied().enumerate() {
            let card_rect = card_rect_at(group_rect.min, index, card_width, card_h, horizontal, gap.card_column, gap.tight);
            let label = crate::i18n::tr(mode.label());
            let selected = current == mode;
            let border = if selected { Stroke::new(1.5, t.accent) } else { Stroke::new(1.0, t.field_border) };
            ui.painter().rect(card_rect, 6.0, t.inset, border, StrokeKind::Inside);
            let preview_rect = Rect::from_min_size(card_rect.min + vec2(pad, pad), vec2((card_rect.width() - pad * 2.0).max(40.0), preview_h));
            paint_caption_bar_preview(ui.painter(), t, preview_rect, mode, None);
            let label_pos = pos2(card_rect.left() + pad, card_rect.top() + pad + preview_h + gap.tight + 4.0);
            let galley = ui.painter().layout(label.to_owned(), Tokens::role(ui, TypeRole::Body), t.text, (card_width - pad * 2.0).max(20.0));
            ui.painter().galley(label_pos, galley, t.text);
        }
    } else {
        let mut clicked_card: Option<(TitleBarLogoMode, egui::Id)> = None;
        let nav = if horizontal { NavShape::wrapped_grid(3) } else { NavShape::Flat };
        let mut body = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
            for (index, mode) in TitleBarLogoMode::ALL.iter().copied().enumerate() {
                let selected = current == mode;
                let card_rect = card_rect_at(group_rect.min, index, card_width, card_h, horizontal, gap.card_column, gap.tight);
                let label = crate::i18n::tr(mode.label());
                let tex = match (mode, textures) {
                    (TitleBarLogoMode::FullColor, Some((full, _, _))) => Some(full),
                    (TitleBarLogoMode::AstronomicalRed, Some((_, red, _))) => Some(red),
                    (TitleBarLogoMode::Transparent, Some((_, _, transparent))) => Some(transparent),
                    _ => None,
                };

                // Pointer-only hit area over the card preview; keyboard focus belongs to the Radio inside the RadioGroup.
                let card_sense = ui.interact(card_rect, ui.make_persistent_id(("settings-logo-card-hit", mode.id())), Sense::CLICK);
                let hovered = ui.is_enabled() && ui.ctx().pointer_hover_pos().is_some_and(|pt| card_rect.contains(pt));

                // Reserve a painter slot beneath the Radio so the card background paints behind it.
                let bg_slot = ui.painter().add(egui::Shape::Noop);

                // Place the craft-ui Radio inside the label row so it joins the RadioGroup roving arena.
                let badge_reserve = if selected { 18.0 } else { 0.0 };
                let radio_rect = Rect::from_min_max(
                    pos2(card_rect.left() + pad, card_rect.top() + pad + preview_h + gap.tight),
                    pos2((card_rect.right() - pad - badge_reserve).max(card_rect.left() + pad + 24.0), card_rect.bottom() - pad),
                );
                let radio_resp = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(radio_rect), |ui| {
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            Radio::new(index as u8).id_salt(("settings-title-bar-logo", mode.id())).label(label.to_owned()).show(ui)
                        })
                        .inner
                    })
                    .inner;
                let focused = radio_resp.has_focus() || focus::is_focused(ui.ctx(), radio_resp.id);
                crate::widgets::register_response(format!("radio:settings.logo-{}", mode.id()), card_rect, &radio_resp);

                // Now paint the card frame (using `focused`) into the slot behind the Radio, plus preview and checkmark badge.
                let fill = if hovered { t.hover } else { t.inset };
                let border_stroke = if focused {
                    Stroke::new(2.0, t.focus)
                } else if selected {
                    Stroke::new(1.5, t.accent)
                } else {
                    Stroke::new(1.0, t.field_border)
                };
                ui.painter().set(bg_slot, egui::Shape::rect_filled(card_rect, 6.0, fill));
                ui.painter().rect_stroke(card_rect, 6.0, border_stroke, StrokeKind::Inside);

                let preview_rect = Rect::from_min_size(card_rect.min + vec2(pad, pad), vec2((card_width - pad * 2.0).max(40.0), preview_h));
                paint_caption_bar_preview(ui.painter(), t, preview_rect, mode, tex);

                if selected {
                    let badge_center = pos2(card_rect.right() - pad - 7.0, radio_rect.center().y);
                    paint_checkmark_badge(ui.painter(), badge_center, t.accent, t.on_accent);
                }

                if ui.is_enabled() && card_sense.clicked() {
                    clicked_card = Some((mode, radio_resp.id));
                }
            }
        };

        let output = RadioGroup::new(crate::i18n::tr("Logo").to_owned(), Bind::given(selected_idx))
            .id_salt("settings-title-bar-logo-group")
            .nav(nav)
            .enabled(ui.is_enabled())
            .show_at(ui, group_rect, &mut body);

        if ui.is_enabled() {
            let mut next_mode = None;
            if let Some(index) = output.output.events.committed().copied()
                && let Some(&mode) = TitleBarLogoMode::ALL.get(index as usize)
            {
                next_mode = Some(mode);
            } else if let Some((mode, radio_id)) = clicked_card {
                let _ = focus::request(ui.ctx(), FocusTarget::Id(radio_id));
                next_mode = Some(mode);
            }
            if let Some(mode) = next_mode
                && mode != app.ui.settings.title_bar_logo_mode
            {
                let _ = crate::menus::run_ui_command(app, "view.appLogo", &serde_json::json!({"mode": mode.id()}));
            }
        }
    }

    ui.add_space(gap.tight);
    hint(
        ui,
        t,
        "Sets the application icon in the window title bar where supported by your operating system. Taskbar, dock, and app-switcher icons stay in full color.",
    );
}

fn card_rect_at(origin: Pos2, index: usize, width: f32, height: f32, horizontal: bool, col_gap: f32, row_gap: f32) -> Rect {
    let min = if horizontal {
        pos2(origin.x + index as f32 * (width + col_gap), origin.y)
    } else {
        pos2(origin.x, origin.y + index as f32 * (height + row_gap))
    };
    Rect::from_min_size(min, vec2(width, height))
}

/// Paints a mini window header bar preview inside `rect` showing how `mode` looks in a title bar.
fn paint_caption_bar_preview(painter: &egui::Painter, t: &Tokens, rect: Rect, mode: TitleBarLogoMode, texture: Option<TextureId>) {
    // Mini window body backdrop
    painter.rect(rect, 4.0, t.canvas, Stroke::new(1.0, t.field_border), StrokeKind::Inside);

    // Top caption strip inside the mini window
    let bar_h = (rect.height() * 0.68).round().clamp(24.0, 28.0);
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), bar_h));
    painter.rect_filled(bar, egui::CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, t.chrome);
    painter.line_segment([pos2(bar.left() + 1.0, bar.bottom()), pos2(bar.right() - 1.0, bar.bottom())], Stroke::new(1.0, t.divider));

    // Right-hand simulated window caption buttons (minimize, maximize, close)
    let cap_color = t.icon.gamma_multiply(0.75);
    let cy = bar.center().y;
    let close_x = bar.right() - 9.0;
    let max_x = close_x - 11.0;
    let min_x = max_x - 11.0;
    painter.line_segment([pos2(min_x - 2.5, cy + 1.5), pos2(min_x + 2.5, cy + 1.5)], Stroke::new(1.0, cap_color));
    painter.rect_stroke(Rect::from_center_size(pos2(max_x, cy), vec2(5.0, 5.0)), 0.5, Stroke::new(1.0, cap_color), StrokeKind::Inside);
    painter.line_segment([pos2(close_x - 2.5, cy - 2.5), pos2(close_x + 2.5, cy + 2.5)], Stroke::new(1.0, cap_color));
    painter.line_segment([pos2(close_x + 2.5, cy - 2.5), pos2(close_x - 2.5, cy + 2.5)], Stroke::new(1.0, cap_color));

    // Left-hand icon slot + simulated title bar text
    let icon_size = 18.0;
    let icon_rect = Rect::from_min_size(pos2(bar.left() + 7.0, cy - icon_size / 2.0), vec2(icon_size, icon_size));
    if let Some(tex) = texture {
        painter.image(tex, icon_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        match mode {
            TitleBarLogoMode::AstronomicalRed => {
                painter.rect_filled(icon_rect.shrink(2.0), 3.0, Color32::from_rgb(crate::title_bar_logo::ASTRONOMICAL_RED_MAX, 0, 0));
            }
            TitleBarLogoMode::Transparent => {
                painter.rect_stroke(icon_rect.shrink(2.0), 3.0, Stroke::new(1.0, t.icon.gamma_multiply(0.6)), StrokeKind::Inside);
            }
            TitleBarLogoMode::FullColor => {
                painter.rect_filled(icon_rect.shrink(2.0), 3.0, t.accent);
            }
        }
    }
    let title_left = icon_rect.right() + 7.0;

    let title_right = (min_x - 10.0).max(title_left + 12.0);
    let title_w = (title_right - title_left).min(46.0);
    if title_w >= 8.0 {
        let title_bar = Rect::from_min_size(pos2(title_left, cy - 1.5), vec2(title_w, 3.0));
        painter.rect_filled(title_bar, 1.5, t.text_dim.gamma_multiply(0.55));
    }
}

/// Paints a high-contrast circular selection checkmark badge centered at `center`.
fn paint_checkmark_badge(painter: &egui::Painter, center: Pos2, fill: Color32, glyph: Color32) {
    painter.circle_filled(center, 7.0, fill);
    let pts = [pos2(center.x - 3.2, center.y + 0.1), pos2(center.x - 0.8, center.y + 2.5), pos2(center.x + 3.4, center.y - 2.3)];
    painter.add(egui::Shape::line(pts.to_vec(), Stroke::new(1.6, glyph)));
}
