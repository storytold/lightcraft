//! Active-filter chips under the grid header: one removable chip per constraint (search, rating,
//! date, keyword…), "+N more" for what does not fit, and "Clear all". The count next to them says
//! how many of the source's photos match, so an empty grid never looks like an empty folder.

use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::{Glyph, IconSpec};
use egui::{Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_engine::FilterChip;
use serde_json::json;

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::register;
use craft::theme::TypeRole;

pub const HEIGHT: f32 = 32.0;
const GAP: f32 = 6.0;
/// Room kept for "+N more" and "Clear all".
const TAIL: f32 = 170.0;

/// "14 of 120 photos" when a filter narrows the source, else "14 photos".
pub fn count_text(matching: usize, total: Option<usize>, filtering: bool) -> String {
    match total {
        // (a held view can show more than now match its source: no "3 of 2")
        Some(t) if filtering && t > matching => crate::i18n::tr_format!("{matching} of {t} photos", matching = matching, t = t),
        _ => crate::i18n::tr_format!("{matching} photos", matching = matching),
    }
}

/// Width of a chip with `label` (text + the × button).
fn chip_width(ui: &egui::Ui, label: &str, font: egui::FontId) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), font, egui::Color32::WHITE).size().x + 12.0 + 22.0
}

/// The colour labels a label chip names, in words ("Red or Blue").
fn label_names(filter: &lightcraft_catalog::Filter, catalog: &lightcraft_catalog::Catalog) -> String {
    use crate::i18n::tr;
    let shown = filter.labels_shown().unwrap_or_default();
    let name = |label: &lightcraft_catalog::ColorLabel| crate::i18n::color_label(catalog, *label);
    // the colours, then "No label" when the photos without one pass too
    let or = |labels: &[lightcraft_catalog::ColorLabel], none: bool| {
        labels.iter().map(name).chain(none.then(|| tr("No label").to_string())).collect::<Vec<_>>().join(&format!(" {} ", tr("or")))
    };
    if !shown.is_empty() || filter.unlabeled_shown() {
        return or(&shown, filter.unlabeled_shown());
    }
    let n = filter.labels.len() + usize::from(filter.unlabeled);
    let plural = if n > 1 { format!("({})", or(&filter.labels, filter.unlabeled)) } else { or(&filter.labels, filter.unlabeled) };
    format!("{} {} {plural}", filter.label.as_ref().map(name).unwrap_or_default(), tr("and"))
}

/// The value of a `prefix: value` chip, localised.
fn prefixed_value(prefix: &str, value: &str, filter: &lightcraft_catalog::Filter) -> String {
    use crate::i18n::{date_group_label, tr};
    let date = match prefix {
        "Type" => return tr(value).to_string(),
        "Date" => &filter.date,
        "Imported" => &filter.imported,
        _ => return value.to_string(),
    };
    date.as_ref().map_or_else(|| value.to_string(), |date| date_group_label(date, false))
}

/// Localise generated chip labels without rewriting search text or metadata values.
pub(crate) fn display_label(chip: &FilterChip, filter: &lightcraft_catalog::Filter, catalog: &lightcraft_catalog::Catalog) -> String {
    use crate::i18n::{date_group_label, rules_label, tr};
    if crate::i18n::language() == crate::i18n::Locale::En {
        return chip.label.clone();
    }
    if let Some(n) = chip.hidden() {
        return crate::i18n::tr_format!("{n} hidden", n = n);
    }
    if chip.clear.get("missing").is_some()
        && let Some(label) = filter.missing.as_deref().and_then(|field| lightcraft_catalog::rules::choice_label("missing", field))
    {
        return crate::i18n::tr_format!("Missing {field}", field = tr(label));
    }
    if chip.clear.get("ruleSet").is_some()
        && let Some(rules) = &filter.rule_set
    {
        return format!("{}: {}", tr("Rules"), rules_label(rules, catalog));
    }
    if chip.clear.get("label").is_some() {
        return format!("{}: {}", tr("Label"), label_names(filter, catalog));
    }
    if chip.clear.get("flags").is_some() {
        let shown = filter.flags_shown().unwrap_or_default();
        let name = |flag: &lightcraft_catalog::Flag| tr(&format!("{flag:?}").to_lowercase()).to_string();
        let or = |flags: &[lightcraft_catalog::Flag]| flags.iter().map(name).collect::<Vec<_>>().join(&format!(" {} ", tr("or")));
        let names = if shown.is_empty() {
            let plural = if filter.flags.len() > 1 { format!("({})", or(&filter.flags)) } else { or(&filter.flags) };
            format!("{} {} {plural}", filter.flag.as_ref().map(name).unwrap_or_default(), tr("and"))
        } else {
            or(&shown)
        };
        return format!("{}: {names}", tr("Flag"));
    }
    if chip.clear.get("dateFrom").is_some() || chip.clear.get("dateTo").is_some() {
        return match (&filter.date_from, &filter.date_to) {
            (Some(from), Some(to)) => format!("{} {} – {}", tr("Captured"), date_group_label(from, false), date_group_label(to, false)),
            (Some(from), None) => format!("{} {}", tr("Captured from"), date_group_label(from, false)),
            (None, Some(to)) => format!("{} {}", tr("Captured until"), date_group_label(to, false)),
            _ => chip.label.clone(),
        };
    }
    if chip.clear.get("only").is_some() {
        return format!("{} {}", tr("Only"), crate::i18n::tr_format!("{n} photos", n = if filter.only_none { 0 } else { filter.only.len() }));
    }
    if let Some((prefix, value)) = chip.label.split_once(": ") {
        return format!("{}: {}", tr(prefix), prefixed_value(prefix, value, filter));
    }
    if let Some(value) = chip.label.strip_prefix("Rating ") {
        return format!("{} {value}", tr("Rating"));
    }
    tr(&chip.label).to_string()
}

/// What a chip's × does, in words.
fn remove_tip(chip: &FilterChip) -> &'static str {
    crate::i18n::tr(if chip.hidden().is_some() { "Show Hidden Photos" } else { "Remove this filter" })
}

/// Take away what `chip` stands for.
fn remove(app: &mut LightcraftApp, chip: &FilterChip) {
    if chip.hidden().is_some() {
        let _ = app.run("library.showHidden", json!({}));
        return;
    }
    let _ = app.run("library.filter", chip.clear.clone());
    if chip.clear.get("text").is_some() {
        app.ui.search.clear();
    }
}

/// Take away everything `chips` stand for. (Photos hidden outside what the filters show have no chip among them: they
/// stay hidden, and get theirs once the filters are gone.)
pub(crate) fn clear_all(app: &mut LightcraftApp, chips: &[FilterChip]) {
    if chips.iter().any(|c| c.hidden().is_none()) {
        app.ui.search.clear();
        let _ = app.run("library.clearFilter", json!({}));
    }
    if chips.iter().any(|c| c.hidden().is_some()) {
        let _ = app.run("library.showHidden", json!({}));
    }
}

/// The existing seven-point cross, painted by the public SDK icon-button lifecycle.
#[derive(craft::ui::contract::MemoProps)]
struct ChipClose;

impl Glyph for ChipClose {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: Rect, color: egui::Color32, _: bool) {
        let (a, b) = (rect.center() - vec2(3.5, 3.5), rect.center() + vec2(3.5, 3.5));
        painter.line_segment([a, b], Stroke::new(1.3, color));
        painter.line_segment([pos2(a.x, b.y), pos2(b.x, a.y)], Stroke::new(1.3, color));
    }
}

/// Draws the strip; does nothing without chips.
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, chips: &[FilterChip]) {
    if chips.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    ui.painter().rect_filled(bar, 0.0, t.canvas);
    register(ui, "filterchips", bar);
    let font = Tokens::role(ui, TypeRole::Label);
    let right = bar.right() - 16.0;
    let mut x = bar.left() + 20.0;
    let mut shown = 0;
    for (i, c) in chips.iter().enumerate() {
        let label = display_label(c, &app.session.filter, &app.session.catalog);
        let w = chip_width(ui, &label, font.clone());
        // always show the first chip; keep room for the tail unless this is the last one that fits
        let room = right - x - if i + 1 == chips.len() { 90.0 } else { TAIL };
        if i > 0 && w > room {
            break;
        }
        let r = Rect::from_min_size(pos2(x, bar.center().y - 11.0), vec2(w.min(right - x), 22.0));
        ui.painter().rect(r, 11.0, t.field, Stroke::new(1.0, t.accent.gamma_multiply(0.6)), StrokeKind::Inside);
        let text_r = Rect::from_min_max(r.min, pos2(r.right() - 22.0, r.max.y));
        ui.painter().with_clip_rect(text_r).text(pos2(r.left() + 10.0, r.center().y), egui::Align2::LEFT_CENTER, &label, font.clone(), t.text);
        let xr = Rect::from_center_size(pos2(r.right() - 12.0, r.center().y), vec2(18.0, 18.0));
        let close = IconButton::new(IconSpec::glyph(&ChipClose))
            .id(egui::Id::unique(("filter-chip-x", i)))
            .label(format!("{}: {label}", remove_tip(c)))
            .tooltip(remove_tip(c))
            .show_at(ui, xr);
        let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
        if !measuring {
            crate::widgets::register_response(format!("chip:{i}"), xr, &close.response);
        }
        if !measuring && close.clicked() {
            remove(app, c);
        }
        x = r.right() + GAP;
        shown = i + 1;
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(pos2(x, bar.top() + 4.0), pos2(right, bar.bottom() - 4.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(&child).tokens.space.gap.item;
    let hidden = &chips[shown..];
    if !hidden.is_empty() {
        let more_label = crate::i18n::tr_format!("+{} more", hidden.len());
        let more = crate::widgets::text_button_outlined(&mut child, "chipsMore", &more_label, false);
        // The framework menu the button opens by its own activation (pointer, long press, keyboard); a pick closes it.
        if !child.is_sizing_pass() && !craft::ui::runtime::measure::active(child.ctx()) {
            use craft::ui::contract::{ShowContainer as _, Trigger};
            use craft::ui::menu::{Menu, MenuItem};
            Menu::new(more_label.clone()).id_salt("lc-chips-more").opened_by(&more.response, Trigger::Click).show(&mut child, |ui, _| {
                for (i, c) in hidden.iter().enumerate() {
                    let label = display_label(c, &app.session.filter, &app.session.catalog).replace('&', "&&");
                    let item = MenuItem::new(format!("{label}  ×")).id_salt(("lc-chips-more-item", i)).tooltip(remove_tip(c).to_owned()).show(ui);
                    if item.ran {
                        remove(app, c);
                    }
                }
            });
        }
    }
    if crate::widgets::text_button_quiet(&mut child, "chipsClearAll", crate::i18n::tr("Clear all"), false).clicked() {
        clear_all(app, chips);
    }
}

#[cfg(test)]
#[path = "filter_chip_removal_port_tests.rs"]
mod filter_chip_removal_port_tests;

#[cfg(test)]
mod tests {
    use super::count_text;

    #[test]
    fn count_says_matching_of_total_only_when_a_filter_narrows() {
        assert_eq!(count_text(0, Some(14), true), "0 of 14 photos");
        assert_eq!(count_text(14, Some(14), true), "14 photos");
        assert_eq!(count_text(5, Some(14), false), "5 photos");
        assert_eq!(count_text(3, None, true), "3 photos");
    }
}
