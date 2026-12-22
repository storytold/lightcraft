//! The Keywording box (the top of the right panel's Keywords): the keywords of the selected photos,
//! not only the active one's, as Lightroom Classic shows them. A keyword only some of the selected
//! photos have is marked as such.

mod add;

#[cfg(test)]
mod flow_tests;

pub(crate) use add::{add_field, field_focused, painter_field};

use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Badge, Divider, Elide, Shade, Text};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::{HAlign, IconSpec};
use craft::ui::style::TypeRole;
use lightcraft_catalog::{Catalog, PhotoId};
use serde_json::json;

use crate::LightcraftApp;
use crate::theme::Tokens;

/// The Keywording box's view: the keywords as text (Enter Keywords), the keywords (chips), them
/// with the keywords containing them, or what exported files will carry.
pub fn view_switch(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use crate::state::KeywordingView as V;
    ui.horizontal_wrapped(|ui| {
        let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
        ui.spacing_mut().item_spacing = egui::vec2(gap.inline, gap.row);
        for (view, id, label) in [
            (V::Enter, "enter", "Enter Keywords"),
            (V::Keywords, "keywords", "Keywords"),
            (V::Containing, "containing", "& Containing"),
            (V::WillExport, "willExport", "Will Export"),
        ] {
            let key = format!("keywordView:{id}");
            // (a toggle button: the chosen view stays pressed, in the framework's own on look)
            let shown = craft::ui::buttons::ToggleButton::new(
                crate::i18n::tr(label).to_owned(),
                craft::ui::contract::Bind::given(app.ui.keywording_view == view),
            )
            .id_salt(&key)
            .size(craft::theme::ControlSize::Sm)
            .show(ui);
            if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
                continue;
            }
            crate::widgets::register_response(key, shown.response.rect, &shown.response);
            if ui.is_enabled() && shown.events.committed().is_some() {
                app.ui.keywording_view = view;
            }
        }
    });
}

/// Whether this pass draws nothing the user can reach: a sizing or measuring run publishes no
/// automation names and runs no command.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// A caption in the framework's text in `shade`; the response is its box.
fn note(ui: &mut egui::Ui, text: String, role: TypeRole, shade: Shade) -> egui::Response {
    Text::new(text).role(role).shade(shade).show(ui)
}

/// A read-only view of the selection's keywords: with the keywords containing them, or what
/// exported files will carry. One only some of the photos have is marked with an asterisk.
pub fn names_row(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let selection = app.session.selected();
    let export = app.ui.keywording_view == crate::state::KeywordingView::WillExport;
    let names = app.caches.keyword_names(&app.session.catalog, &selection, export);
    if names.is_empty() {
        note(ui, crate::i18n::tr(if export { "No keywords are exported" } else { "No keywords yet" }).to_owned(), TypeRole::Body, Shade::Muted);
        return;
    }
    let prefix = if export { "keywordExport" } else { "keywordContaining" };
    ui.horizontal_wrapped(|ui| {
        for n in names.iter() {
            let tip = if n.on_all() {
                n.path.clone()
            } else {
                let count = crate::i18n::tr_format!("On {have} of {of} selected photos", have = n.have, of = n.of);
                format!("{}\n{count}", n.path)
            };
            let drawn = chip(ui, &n.path, &n.path, !n.on_all(), false, ui.max_rect().width(), tip);
            if !measuring(ui) {
                crate::widgets::register_response(format!("{prefix}:{}", n.path), drawn.body.rect, &drawn.body);
            }
        }
    });
}

/// Chips on a line of the grouped box are this far apart.
pub(crate) const GAP: f32 = 6.0;
/// The × at a chip's end is a target this wide, and as tall as the chip.
const CROSS_W: f32 = 22.0;

/// The room a chip needs besides its name: the space before it and, with a ×, the ×'s target (the
/// × sits in the middle of it, which leaves the name its space), else the space after it.
fn chip_edges(cross: bool) -> f32 {
    8.0 + if cross { CROSS_W } else { 8.0 }
}

/// What a chip shows of `name` in a row `row_w` wide (cut short to fit it), and the chip's width.
fn chip_size(ui: &mut egui::Ui, name: &str, partial: bool, cross: bool, row_w: f32) -> (String, f32) {
    let font = Tokens::role(ui, TypeRole::Body);
    let room = (row_w - chip_edges(cross)).max(24.0);
    let measure = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), egui::Color32::WHITE).size().x;
    let shown = chip_label(name, partial, room, measure);
    let w = if cross {
        // (the name's button measures itself: its padding is the framework's, so the text is never cut to dots)
        chip_button_width(ui, name, &shown) + CROSS_W
    } else {
        measure(&shown) + chip_edges(cross)
    };
    (shown, w)
}

/// The width of the push button that shows `shown` for the keyword `name`.
fn chip_button_width(ui: &mut egui::Ui, name: &str, shown: &str) -> f32 {
    let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).sizing_pass().invisible());
    Button::new(name.to_owned()).painted(shown.to_owned()).size(craft::theme::ControlSize::Sm).measure_in(&child, craft::behavior::Proposal::Ideal).x
}

/// What [`chip`] drew: the name's response, and for a chip with a × the ×'s response and whether
/// this pass pressed it.
struct Drawn {
    body: egui::Response,
    cross: Option<egui::Response>,
    removed: bool,
}

/// One chip of the keyword `path`, measured before it is placed so that a wrapping row moves it
/// whole to the next line: `name` (the path, or what the grouped box shows of it; cut short to fit
/// a row `row_w` wide) and, with `cross`, a × at its end. A `partial` one (only some of the
/// selected photos) is marked with an asterisk. `tip` is the name's tooltip. A chip with a ×
/// is the framework's push button for the name beside its close button; one without is a badge.
fn chip(ui: &mut egui::Ui, path: &str, name: &str, partial: bool, cross: bool, row_w: f32, tip: String) -> Drawn {
    use egui::{Rect, Sense, pos2, vec2};
    let (shown, w) = chip_size(ui, name, partial, cross, row_w);
    // the row places it; its name and × answer under ids of their own keyword, so an open menu
    // stays with its keyword when the chips change
    let (rect, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    let id = egui::Id::unique(("keyword-chip", path.to_lowercase(), cross));
    let full = path.replace('|', " › ");
    if !cross {
        let body = Badge::new(shown).id(id).variant(craft::theme::Variant::SECONDARY).tooltip(tip).show_at(ui, rect);
        return Drawn { body, cross: None, removed: false };
    }
    // the ×: the whole end of the chip, so that it is hard to miss and easy to tell from the name. The name's button
    // spans the whole chip so that its outline holds the ×, which sits over its end (the later widget takes the press).
    let body = Rect::from_min_max(rect.min, pos2(rect.right() - CROSS_W, rect.bottom()));
    let end = Rect::from_min_max(pos2(rect.right() - CROSS_W, rect.top()), rect.max);
    let mut name =
        Button::new(full.clone()).painted(shown).id(id).size(craft::theme::ControlSize::Sm).align(HAlign::Start).tooltip(tip).show_at(ui, rect);
    // (the name answers as the part of the chip that is not the ×)
    name.response.rect = body;
    name.response.interact_rect = name.response.interact_rect.intersect(body);
    let said = crate::i18n::tr_format!("Remove “{name}”", name = full);
    let x = IconButton::new(IconSpec::svg(craft::behavior::IconId::new("close")))
        .id(id.with("remove"))
        .label(said)
        .tooltip(crate::i18n::tr("Remove from Selected Photos").to_owned())
        .show_at(ui, end);
    let removed = !measuring(ui) && ui.is_enabled() && x.clicked();
    Drawn { body: name.response, cross: Some(x.response), removed }
}

/// Take the chip's keyword off the selected photos. Several photos losing it at once is said, with
/// the way back (one photo's chip going is enough); a refusal is said too.
fn remove(app: &mut LightcraftApp, ctx: &egui::Context, chip: &Chip) {
    match app.run("photo.setMeta", json!({"removeKeywords": [chip.path]})) {
        Ok(_) if chip.have > 1 => {
            let name = chip.path.replace('|', " › ");
            app.toast_for(
                ctx,
                crate::i18n::tr_format!("Removed “{name}” from {n} photos. Edit → Undo puts it back.", name = name, n = chip.have),
                6.0,
            );
        }
        Ok(_) => {}
        Err(e) => app.toast_error(ctx, e),
    }
}

/// A chip's menu: it acts on the selected photos (deleting a keyword from the whole library is the
/// Keyword List's).
fn menu(app: &mut LightcraftApp, ui: &mut egui::Ui, chip: &Chip) {
    let item = |ui: &mut egui::Ui, id: &str, label: &str| {
        let row = MenuItem::new(label.replace('&', "&&")).id_salt(id).show(ui);
        if measuring(ui) {
            return false;
        }
        crate::widgets::register_response(format!("keywordChipMenu:{id}"), row.response.rect, &row.response);
        row.ran
    };
    if !chip.on_all() && item(ui, "add", crate::i18n::tr("Add to All Selected Photos")) {
        let _ = app.run("photo.setMeta", json!({"addKeywords": [chip.path]}));
    }
    if item(ui, "remove", crate::i18n::tr("Remove from Selected Photos")) {
        remove(app, ui.ctx(), chip);
    }
    if item(ui, "show", crate::i18n::tr("Show Photos with Keyword")) {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": chip.path}));
    }
    Divider::horizontal().show(ui);
    if item(ui, "edit", crate::i18n::tr("Edit Keyword Tag…")) {
        app.ui.dialog = Some(super::keyword_list::edit_dialog(app, &chip.path));
    }
}

/// With several photos selected, how many the box's keywords are of (`keywordScope`): what a ×
/// or a keyword typed here acts on.
pub fn scope(app: &mut LightcraftApp, ui: &mut egui::Ui, selection: &[PhotoId]) {
    let photos = app.caches.selected_photos(&app.session.catalog, selection);
    if photos < 2 {
        return;
    }
    let said = crate::i18n::tr_format!("Keywords of {n} selected photos", n = photos);
    let r = note(ui, said, TypeRole::Caption, Shade::Normal);
    if !measuring(ui) {
        crate::widgets::register_response("keywordScope", r.rect, &r);
    }
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.row);
}

/// The selection's keywords as chips: the name (right-click for its menu), and × to take it off
/// every selected photo. One only some of them have is marked with an asterisk. Whole names, or
/// grouped by the keyword they are inside (Settings ▸ Interface). Either way a long list stops
/// after [`LINES`] lines with "+N more".
pub fn chip_row(app: &mut LightcraftApp, ui: &mut egui::Ui, selection: &[PhotoId]) {
    let chips = app.caches.keyword_chips(&app.session.catalog, selection);
    if chips.is_empty() {
        let r = note(ui, crate::i18n::tr("No keywords yet").to_owned(), TypeRole::Body, Shade::Muted);
        if !measuring(ui) {
            crate::widgets::register_response("keywordChipsEmpty", r.rect, &r);
        }
        return;
    }
    if app.ui.settings.keyword_chips == crate::state::KeywordChips::Grouped {
        let groups = app.caches.keyword_groups(&app.session.catalog, selection);
        chip_groups(app, ui, &groups, crate::key_of(selection));
        return;
    }
    chip_paths(app, ui, &chips, crate::key_of(selection));
}

/// The whole-name box: a chip per keyword, side by side, and "+N more" where a long list stops.
/// A shortened list measures and plans only the chips that can reach its lines.
fn chip_paths(app: &mut LightcraftApp, ui: &mut egui::Ui, chips: &[Chip], selection: u64) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let avail = ui.available_width();
    let all = app.ui.keyword_chips_all == Some(selection);
    let planned = if all { chips.len() } else { chips.len().min(measured(avail)) };
    let widths: Vec<f32> = chips.iter().take(planned).map(|c| chip_size(ui, &c.path, !c.on_all(), true, avail).1).collect();
    for (i, line) in path_lines(widths, chips.len(), avail, GAP, all).into_iter().enumerate() {
        match line {
            Line::Chips(_, row) => {
                ui.add_space(if i == 0 { 0.0 } else { gap.row });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for c in chips.get(row).into_iter().flatten() {
                        let drawn = chip(ui, &c.path, &c.path, !c.on_all(), true, avail, chip_tip(c));
                        chip_acts(app, ui, c, drawn);
                    }
                });
            }
            Line::Heading(_) => {}
            other => more_or_fewer(app, ui, &other, selection),
        }
    }
}

/// The lines of the whole-name box, planned from the `widths` of its first chips (all of them when
/// `all` is asked for), of `total` chips in all. "+N more" counts every chip not shown, planned or
/// not. A shortened list is given at least [`measured`] chips, more than its lines can hold.
pub(crate) fn path_lines(widths: Vec<f32>, total: usize, avail: f32, gap: f32, all: bool) -> Vec<Line> {
    let mut out = lines(&[(false, widths)], avail, gap, all);
    let shown: usize = out.iter().map(|l| if let Line::Chips(_, row) = l { row.len() } else { 0 }).sum();
    match out.last_mut() {
        Some(Line::More(left)) => *left = total.saturating_sub(shown),
        // (chips left out of the plan are never dropped unsaid)
        _ if shown < total && !all => out.push(Line::More(total - shown)),
        _ => {}
    }
    out
}

/// "+N more" under a shortened list (it shows the whole list, for this selection), or "Show fewer"
/// under a list shown whole.
fn more_or_fewer(app: &mut LightcraftApp, ui: &mut egui::Ui, line: &Line, selection: u64) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    match line {
        Line::More(n) => {
            ui.add_space(gap.stack);
            let label = crate::i18n::tr_format!("+{n} more", n = n);
            let shown = Button::new(label)
                .id(egui::Id::unique(("keyword-chips-more", selection)))
                .size(craft::theme::ControlSize::Sm)
                .tooltip(crate::i18n::tr("Show every keyword of the selected photos").to_owned())
                .show(ui);
            if !measuring(ui) {
                crate::widgets::register_response("keywordChipsMore", shown.response.rect, &shown.response);
                if ui.is_enabled() && shown.clicked() {
                    app.ui.keyword_chips_all = Some(selection);
                }
            }
        }
        Line::Fewer => {
            ui.add_space(gap.stack);
            let shown = Button::new(crate::i18n::tr("Show fewer"))
                .id(egui::Id::unique(("keyword-chips-fewer", selection)))
                .size(craft::theme::ControlSize::Sm)
                .show(ui);
            if !measuring(ui) {
                crate::widgets::register_response("keywordChipsFewer", shown.response.rect, &shown.response);
                if ui.is_enabled() && shown.clicked() {
                    app.ui.keyword_chips_all = None;
                }
            }
        }
        Line::Heading(_) | Line::Chips(..) => {}
    }
}

/// One tooltip for a chip: the whole name (it may be cut short), and how many photos have it.
fn chip_tip(c: &Chip) -> String {
    let full = c.path.replace('|', " › ");
    if c.on_all() {
        full
    } else {
        let n = crate::i18n::tr_format!("On {have} of {of} selected photos", have = c.have, of = c.of);
        format!("{full}\n{n}")
    }
}

/// A drawn chip does its work: its × takes the keyword off the selected photos, its name has the
/// menu.
fn chip_acts(app: &mut LightcraftApp, ui: &mut egui::Ui, c: &Chip, drawn: Drawn) {
    if !measuring(ui) {
        crate::widgets::register_response(format!("keywordChip:{}", c.path), drawn.body.rect, &drawn.body);
        if !c.on_all() {
            crate::widgets::register_response(format!("keywordChipPartial:{}", c.path), drawn.body.rect, &drawn.body);
        }
        if let Some(x) = &drawn.cross {
            crate::widgets::register_response(format!("keywordChipRemove:{}", c.path), x.rect, x);
        }
    }
    if drawn.removed {
        remove(app, ui.ctx(), c);
    }
    // While photos are carried (dragged from the grid) a right-click opens nothing here.
    if measuring(ui) || (drawn.body.secondary_clicked() && crate::widgets::carrying(ui.ctx())) {
        return;
    }
    let c = c.clone();
    Menu::context(crate::i18n::tr("Keyword"), &drawn.body).id_salt(("keyword-chip-menu", c.path.to_lowercase())).show(ui, |ui, _| menu(app, ui, &c));
}

/// When a list is shortened, only this many chips are measured for it: more than the lines it
/// can show hold in rows `avail` wide, however short their names are. The others are planned a
/// line each, past the lines shown.
pub(crate) fn measured(avail: f32) -> usize {
    // the narrowest chip: its edges and a letter
    let narrowest = chip_edges(true) + 4.0;
    let row = if avail.is_finite() && avail > narrowest { ((avail / narrowest) as usize).min(4096) } else { 1 };
    row.saturating_add(1).saturating_mul(LINES + SLACK + 1)
}

/// The grouped box: each group's parent on a line of its own, its chips under it side by side,
/// and "+N more" where a long list stops.
fn chip_groups(app: &mut LightcraftApp, ui: &mut egui::Ui, groups: &[Group], selection: u64) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    use egui::{Sense, vec2};
    let avail = ui.available_width();
    // the whole list only for the selection it was asked of
    let all = app.ui.keyword_chips_all == Some(selection);
    let limit = measured(avail);
    // the widths the lines are planned with (past what a shortened list can show: a line each)
    let mut measured = 0_usize;
    let sizes: Vec<(bool, Vec<f32>)> = groups
        .iter()
        .map(|g| {
            let widths = g
                .chips
                .iter()
                .map(|(name, c)| {
                    measured = measured.saturating_add(1);
                    if all || measured <= limit { chip_size(ui, name, !c.on_all(), true, avail).1 } else { avail }
                })
                .collect();
            (!g.parent.is_empty(), widths)
        })
        .collect();
    for (i, line) in lines(&sizes, avail, GAP, all).into_iter().enumerate() {
        match line {
            Line::Heading(g) => {
                let Some(group) = groups.get(g) else { continue };
                ui.add_space(if i == 0 { 0.0 } else { gap.item });
                let (r, _) = ui.allocate_exact_size(vec2(avail, 18.0), Sense::hover());
                // (cut short at its start, it says its whole name on hover, as a chip does)
                let full = group.parent.replace('|', " › ");
                Text::new(full).role(TypeRole::Caption).shade(Shade::Muted).elide(Elide::Start).show_at(ui, r);
                if !measuring(ui) {
                    crate::widgets::register(ui, format!("keywordGroup:{}", group.parent), r);
                }
            }
            Line::Chips(g, row) => {
                let Some(group) = groups.get(g) else { continue };
                ui.add_space(if i == 0 { 0.0 } else { gap.row });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for (name, c) in group.chips.get(row).into_iter().flatten() {
                        let drawn = chip(ui, &c.path, name, !c.on_all(), true, avail, chip_tip(c));
                        chip_acts(app, ui, c, drawn);
                    }
                });
            }
            other => more_or_fewer(app, ui, &other, selection),
        }
    }
}

/// What the grouped box's suggestions say of the keywords `paths`: each one's own name, or its
/// whole path (" › " between its levels) when another of them has the same name.
pub(crate) fn suggestion_names(paths: &[String]) -> Vec<String> {
    use lightcraft_catalog::keywords::SEP;
    let leaf = |p: &str| p.rsplit(SEP).next().unwrap_or(p).to_lowercase();
    let mut named: std::collections::HashMap<String, usize> = Default::default();
    for p in paths {
        *named.entry(leaf(p)).or_default() += 1;
    }
    paths
        .iter()
        .map(|p| if named.get(&leaf(p)).is_some_and(|n| *n > 1) { p.replace(SEP, " › ") } else { p.rsplit(SEP).next().unwrap_or(p).to_string() })
        .collect()
}

/// A chip's label within `room` (as `measure` measures text): the keyword's path with " › "
/// between its levels, and an asterisk when it is `partial`. Too long, it is cut from the front so
/// that the keyword's own name and the asterisk stay ("…Lisbon › Belém tower *").
pub(crate) fn chip_label(path: &str, partial: bool, room: f32, measure: impl Fn(&str) -> f32) -> String {
    let full = path.replace('|', " › ");
    let marker = if partial { " *" } else { "" };
    let whole = format!("{full}{marker}");
    if measure(&whole) <= room {
        return whole;
    }
    // the longest end of the path that fits after "…"
    let chars: Vec<char> = full.chars().collect();
    let mut best = format!("…{marker}");
    for start in (0..chars.len()).rev() {
        let tail: String = chars.get(start..).map(|c| c.iter().collect()).unwrap_or_default();
        let candidate = format!("…{}{marker}", tail.trim_start());
        if measure(&candidate) > room {
            break;
        }
        best = candidate;
    }
    best
}

/// The Add keyword box offers at most this many of the library's keywords.
pub(crate) const OFFERS: usize = 8;

/// What the Add keyword box offers under itself for the text typed in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Offers {
    /// The library's keywords matching the text (those starting with it first, then the most
    /// used), without the ones every selected photo has.
    pub keywords: Vec<String>,
    /// The keyword Return would create, when the library has none of that name: where it would go
    /// (inside the default parent, if there is one).
    pub create: Option<String>,
}

/// The text being typed in the Add keyword box: what follows its last comma.
pub(crate) fn typing(text: &str) -> &str {
    text.rsplit(',').next().unwrap_or("").trim()
}

/// The keywords typed before the last comma, each where the library would put it.
pub(crate) fn typed_before(catalog: &Catalog, text: &str) -> Vec<String> {
    let Some((before, _)) = text.rsplit_once(',') else { return Vec::new() };
    typed_names(catalog, before)
}

/// The keywords typed in the Add keyword box's `text`, split at commas, each where the library
/// would put it. `>` and `<` mark a hierarchy as `|` does (see `typed_levels`).
pub(crate) fn typed_names(catalog: &Catalog, text: &str) -> Vec<String> {
    text.split(',').map(|s| catalog.typed_keyword(&typed_levels(catalog, s).unwrap_or_else(|| s.to_string()))).filter(|s| !s.is_empty()).collect()
}

/// `typed` with `>` and `<` read as hierarchy marks (see `levels`), cleaned, when that changes it
/// and no keyword of the library holds the name as written as whole levels of its path (`a > b`,
/// `Inbox|a > b` or `a > b|c` for `a > b`).
fn typed_levels(catalog: &Catalog, typed: &str) -> Option<String> {
    typed_levels_among(catalog, typed, || catalog.photos().filter(|p| p.in_library()).flat_map(|p| p.meta.keywords.iter().map(String::as_str)))
}

/// [`typed_levels`], with `on_photos` giving the in-library photos' keywords when they are needed.
fn typed_levels_among<'a, I: Iterator<Item = &'a str>>(catalog: &'a Catalog, typed: &str, on_photos: impl FnOnce() -> I) -> Option<String> {
    use lightcraft_catalog::keywords::{SEP, clean, same};
    let written = clean(typed);
    let leveled = clean(&levels(typed));
    if leveled == written {
        return None;
    }
    // whole levels of a path, anywhere in it
    let levels_of = format!("{SEP}{}{SEP}", written.to_lowercase());
    let spelled = |p: &str| same(p, &written) || format!("{SEP}{}{SEP}", p.to_lowercase()).contains(&levels_of);
    // the listed keywords, then the photos' own, stopping at the first match
    let known = catalog.listed_keywords().any(|l| spelled(&l.path)) || on_photos().any(spelled);
    (!known).then_some(leveled)
}

/// What the box offers for `typed`, for photos that all have the `current` keywords.
pub(crate) fn offers(catalog: &Catalog, current: &[String], typed: &str) -> Offers {
    use lightcraft_catalog::keywords::{SEP, clean};
    // the photos' keywords, gathered from the library once for the hierarchy check and the offers
    let on_photos = std::cell::OnceCell::new();
    // `>` and `<` read as hierarchy marks, as Return reads them (see `typed_names`)
    let as_written = clean(typed);
    let leveled = typed_levels_among(catalog, typed, || on_photos.get_or_init(|| catalog.keywords()).iter().map(|(k, _)| k.as_str()));
    let name = leveled.clone().unwrap_or(as_written);
    if name.is_empty() {
        return Offers::default();
    }
    let on_photos = on_photos.into_inner().unwrap_or_else(|| catalog.keywords());
    // (a keyword two photos spell differently is one offer, the first spelling)
    let mut seen = std::collections::HashSet::new();
    // with `>` or `<` read as levels, the keywords for that first, then those for the text as
    // written (a keyword whose own name holds `>` or `<`)
    let mut keywords = leveled.as_deref().map(|l| catalog.keyword_suggestions_among(on_photos.clone(), current, l, OFFERS)).unwrap_or_default();
    keywords.extend(catalog.keyword_suggestions_among(on_photos, current, typed, OFFERS));
    keywords.retain(|k| seen.insert(k.to_lowercase()));
    keywords.truncate(OFFERS);
    // where Return would put a name the library lacks, as `Catalog::typed_keyword` does, without
    // looking through the library a second time
    let create = (!catalog.has_keyword(&name)).then(|| match catalog.default_keyword_parent() {
        Some(parent) if !name.contains(SEP) => format!("{parent}{SEP}{name}"),
        _ => name,
    });
    Offers { keywords, create }
}

/// What was chosen from the offers under the Add keyword box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Picked {
    /// One of the library's keywords.
    Keyword(String),
    /// The new keyword, as typed.
    Typed,
}

/// The offers under the Add keyword box (`below` is the box): the library's keywords matching
/// what is typed, each by its own name with the keyword it is inside after it, the one at `at`
/// highlighted (↑ / ↓); then, for a name the library doesn't have, the keyword Return creates.
/// They go above the box where the window has no room for them under it. Returns the offer
/// clicked and where the offers were drawn.
pub(crate) fn offers_below(ui: &egui::Ui, below: egui::Rect, offers: &Offers, at: Option<&str>) -> (Option<Picked>, egui::Rect) {
    use egui::emath::GuiRounding as _;
    use egui::{Align2, Sense, vec2};
    use lightcraft_catalog::keywords::SEP;
    const ROW_HEIGHT: f32 = 24.0;
    let t = Tokens::get(ui.ctx());
    let mut picked = None;
    let width = (below.width() - 10.0).max(60.0);
    let space = craft::ui::runtime::env::Env::of(ui).tokens.space;
    let frame = egui::Frame::popup(ui.style()).inner_margin(space.pad.chip);
    let frame_margin = frame.total_margin().sum();
    let field_gap = space.gap.tight;
    let divider_gap = space.gap.inline.round_ui();
    let divider_height = Divider::horizontal().measure_in(ui, craft::behavior::Proposal::Width(width)).y;
    let window = ui.ctx().content_rect();
    let create = usize::from(offers.create.is_some());
    let wanted = offers.keywords.len() + create;
    let height = |rows: usize| {
        // Create shares a divider with the matching keywords only when both are shown.
        let separator = if create == 1 && rows > 1 { divider_height + 2.0 * divider_gap } else { 0.0 };
        frame_margin.y + rows as f32 * ROW_HEIGHT + separator
    };
    let fits = |room: f32| (1..=wanted).rev().find(|&rows| height(rows) + field_gap <= room).unwrap_or(0);
    if wanted == 0 {
        return (None, egui::Rect::NOTHING);
    }
    let (room_under, room_above) = (window.bottom() - below.bottom(), below.top() - window.top());
    let (under, above) = (fits(room_under), fits(room_above));
    // where no side fits a row, one row goes on the side with more room
    let (over, rows) = if above == 0 && under == 0 { (room_above > room_under, 1) } else { (above > under, above.max(under)) };
    let lit = at.and_then(|k| offers.keywords.iter().position(|x| x == k));
    // one row alone is what Return gives: the highlighted keyword, else the one it creates
    let new = offers.create.as_ref().filter(|_| rows > 1 || lit.is_none());
    // the keywords shown: those up to the highlighted one when not all fit
    let count = rows - usize::from(new.is_some());
    let first = lit.map_or(0, |a| a.saturating_add(1).saturating_sub(count)).min(offers.keywords.len().saturating_sub(count));
    let listed = offers.keywords.iter().skip(first).take(count);
    let area = egui::Area::new(egui::Id::unique("keyword-offers"))
        .order(egui::Order::Foreground)
        .default_size(vec2(width + frame_margin.x, height(rows)))
        .max_height_from_constrain(true);
    let area = if over {
        area.pivot(Align2::LEFT_BOTTOM).fixed_pos(below.left_top() - vec2(0.0, field_gap))
    } else {
        area.fixed_pos(below.left_bottom() + vec2(0.0, field_gap))
    };
    let shown = area.show(ui.ctx(), |ui| {
        frame.show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            // a line: the keyword's own name, then (dimmer, cut from the front) where it is; the framework's
            // push button, as wide as the offers, whose text starts at its edge
            let line = |ui: &mut egui::Ui, id: egui::Id, name: &str, place: &str, said: &str, lit: bool, tip: Option<String>| {
                let (r, _) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::hover());
                let shown_name = chip_label(name, false, width - 16.0, |s| {
                    ui.painter().layout_no_wrap(s.to_string(), Tokens::role(ui, TypeRole::Body), t.text).size().x
                });
                let text = if place.is_empty() { shown_name } else { format!("{shown_name}   ·   {}", place.replace(SEP, " › ")) };
                let mut button =
                    Button::new(said.to_owned()).painted(text).id(id).variant(craft::theme::Variant::GHOST).align(HAlign::Start).selected(lit);
                if let Some(tip) = tip {
                    button = button.tooltip(tip);
                }
                let shown = button.show_at(ui, r);
                (r, shown)
            };
            for k in listed {
                let (place, name) = k.rsplit_once(SEP).unwrap_or(("", k));
                let whole = k.replace(SEP, " › ");
                let lit = at == Some(k.as_str());
                let (_, shown) = line(ui, egui::Id::unique(("keyword-offer", k.to_lowercase())), name, place, &whole, lit, None);
                if !measuring(ui) {
                    crate::widgets::register_response(format!("kwComplete:{k}"), shown.response.rect, &shown.response);
                    if lit {
                        crate::widgets::register_response(format!("kwCompleteAt:{k}"), shown.response.rect, &shown.response);
                    }
                    if shown.clicked() {
                        picked = Some(Picked::Keyword(k.clone()));
                    }
                }
            }
            if let Some(new) = new {
                if count > 0 {
                    ui.add_space(divider_gap);
                    let (divider, _) = ui.allocate_exact_size(vec2(width, divider_height), Sense::hover());
                    Divider::horizontal().show_at(ui, divider);
                    ui.add_space(divider_gap);
                }
                let (place, name) = new.rsplit_once(SEP).unwrap_or(("", new));
                let whole = new.replace(SEP, " › ");
                // (its place is said in words: not a path to cut from the front)
                let (place, said) = if place.is_empty() {
                    (crate::i18n::tr("new keyword").to_string(), crate::i18n::tr_format!("Create the keyword “{name}”", name = whole))
                } else {
                    let inside = place.replace(SEP, " › ");
                    (
                        crate::i18n::tr_format!("new, inside {parent}", parent = inside),
                        crate::i18n::tr_format!("Create the keyword “{name}”", name = whole),
                    )
                };
                // (Return gives the highlighted offer instead, while there is one)
                let tip = at.is_none().then(|| crate::i18n::tr("Return creates this keyword and gives it to the selected photos").to_owned());
                let (_, shown) = line(ui, egui::Id::unique("keyword-offer-create"), name, &place, &said, false, tip);
                if !measuring(ui) {
                    crate::widgets::register_response("kwCompleteCreate", shown.response.rect, &shown.response);
                    if shown.clicked() {
                        picked = Some(Picked::Typed);
                    }
                }
            }
        })
    });
    (picked, shown.inner.response.rect)
}

/// Keywords of the selection that are inside the same keyword, as the grouped box shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    /// The keyword they are inside, spelled as the first of them spells it; empty for the keywords
    /// that share none with another.
    pub parent: String,
    /// Each keyword's name below `parent`, and its chip.
    pub chips: Vec<(String, Chip)>,
}

/// The chips grouped by the keyword they are inside: the deepest one a chip shares with another
/// chip ("Places|Italy" for "Places|Italy|Rome" next to "Places|Italy|Venice"; "Transport" for
/// "Transport|Rail|Night Train" next to "Transport|Ferry"). Those that share none come first, in a group
/// without a parent; then the groups by name, each in the chips' order.
pub(crate) fn grouped(chips: &[Chip]) -> Vec<Group> {
    use lightcraft_catalog::keywords::SEP;
    let sep = SEP.to_string();
    // a path's first `depth` levels, and the rest
    let head = |levels: &[&str], depth: usize| levels.get(..depth).unwrap_or_default().join(&sep);
    let tail = |levels: &[&str], depth: usize| levels.get(depth..).unwrap_or_default().join(&sep);
    // how many chips are inside each keyword (by its lower-case path)
    let mut inside: std::collections::HashMap<String, usize> = Default::default();
    for c in chips {
        let levels: Vec<&str> = c.path.split(SEP).collect();
        for depth in 1..levels.len() {
            *inside.entry(head(&levels, depth).to_lowercase()).or_default() += 1;
        }
    }
    let mut groups: std::collections::BTreeMap<String, Group> = Default::default();
    for c in chips {
        let levels: Vec<&str> = c.path.split(SEP).collect();
        let shared = |depth: &usize| inside.get(&head(&levels, *depth).to_lowercase()).is_some_and(|n| *n > 1);
        let depth = (1..levels.len()).rev().find(shared).unwrap_or(0);
        let parent = head(&levels, depth);
        // (ordered level by level: "Port › Docks" follows "Port", before "Portugal")
        let key = parent.to_lowercase().replace(SEP, "\u{1}");
        groups.entry(key).or_insert_with(|| Group { parent, chips: Vec::new() }).chips.push((tail(&levels, depth), c.clone()));
    }
    groups.into_values().collect()
}

/// Items `widths` wide laid out left to right in rows `avail` wide, `gap` apart: the items of each
/// row. An item wider than a row has a row to itself.
pub(crate) fn rows_of(widths: &[f32], avail: f32, gap: f32) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0.0_f32);
    for (i, w) in widths.iter().enumerate() {
        let w = if w.is_finite() { w.max(0.0) } else { 0.0 };
        if i > start && used + gap + w > avail {
            rows.push(start..i);
            (start, used) = (i, w);
        } else {
            used = if i == start { w } else { used + gap + w };
        }
    }
    if start < widths.len() {
        rows.push(start..widths.len());
    }
    rows
}

/// A line of the Keywording box (the whole-name box has no headings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// The name of a group's parent.
    Heading(usize),
    /// Chips of a group (by their place in it).
    Chips(usize, std::ops::Range<usize>),
    /// "+N more": this many chips are not shown.
    More(usize),
    /// "Show fewer", under a list shown whole that would otherwise be shortened.
    Fewer,
}

/// The Keywording box shows this many lines of a long list (then "+N more")…
pub(crate) const LINES: usize = 8;
/// …but a list only this many lines longer is shown whole: "+1 more" saves nothing.
pub(crate) const SLACK: usize = 2;

/// The lines of the grouped box: for each group whether it has a heading and how wide its chips
/// are, in rows `avail` wide with chips `gap` apart. A list longer than [`LINES`] + [`SLACK`]
/// lines stops after [`LINES`] and says how many chips are left, unless `all` of it is asked for.
pub(crate) fn lines(groups: &[(bool, Vec<f32>)], avail: f32, gap: f32, all: bool) -> Vec<Line> {
    let mut out = Vec::new();
    for (g, (heading, widths)) in groups.iter().enumerate() {
        if widths.is_empty() {
            continue;
        }
        if *heading {
            out.push(Line::Heading(g));
        }
        out.extend(rows_of(widths, avail, gap).into_iter().map(|row| Line::Chips(g, row)));
    }
    if out.len() <= LINES + SLACK {
        return out;
    }
    if all {
        out.push(Line::Fewer);
        return out;
    }
    out.truncate(LINES);
    if matches!(out.last(), Some(Line::Heading(_))) {
        out.pop();
    }
    let count = |lines: &[Line]| lines.iter().map(|l| if let Line::Chips(_, row) = l { row.len() } else { 0 }).sum::<usize>();
    let total: usize = groups.iter().map(|(_, widths)| widths.len()).sum();
    let left = total.saturating_sub(count(&out));
    out.push(Line::More(left));
    out
}

/// A keyword of the selection, as a chip shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chip {
    /// The keyword, spelled as the library spells it.
    pub path: String,
    /// Selected photos that have it.
    pub have: usize,
    /// Selected photos.
    pub of: usize,
}

impl Chip {
    /// Every selected photo has it.
    pub fn on_all(&self) -> bool {
        self.have >= self.of
    }
}

/// "Will Export" (Lightroom Classic's Keyword Tags ▸ Will Export): the names exported files carry
/// for the selected `photos`, as the keyword tag options say, each with how many of them carry it;
/// by name.
pub(crate) fn will_export(catalog: &Catalog, photos: &[PhotoId]) -> Vec<Chip> {
    let photos = distinct(catalog, photos);
    let mut have: std::collections::BTreeMap<String, (String, usize)> = Default::default();
    for p in &photos {
        for name in catalog.export_keywords(&p.meta.keywords).flat {
            have.entry(name.to_lowercase()).or_insert_with(|| (name.clone(), 0)).1 += 1;
        }
    }
    have.into_values().map(|(path, have)| Chip { path, have, of: photos.len() }).collect()
}

/// "Keywords & Containing Keywords": the names of the selection's keywords and of the keywords
/// containing them, each with how many of the selected photos have it (itself or below it); by
/// name.
pub(crate) fn with_containing(catalog: &Catalog, photos: &[PhotoId]) -> Vec<Chip> {
    use lightcraft_catalog::keywords::{SEP, clean};
    let photos = distinct(catalog, photos);
    let mut have: std::collections::BTreeMap<String, (String, usize)> = Default::default();
    let mut seen = std::collections::HashSet::new();
    for p in &photos {
        seen.clear();
        for k in &p.meta.keywords {
            for name in clean(k).split(SEP) {
                if !name.is_empty() && seen.insert(name.to_lowercase()) {
                    have.entry(name.to_lowercase()).or_insert_with(|| (name.to_string(), 0)).1 += 1;
                }
            }
        }
    }
    have.into_values().map(|(path, have)| Chip { path, have, of: photos.len() }).collect()
}

/// The selected photos, each once, those the library has: what "N of M" counts.
pub(crate) fn distinct<'a>(catalog: &'a Catalog, photos: &[PhotoId]) -> Vec<&'a lightcraft_catalog::Photo> {
    let mut seen = std::collections::HashSet::new();
    photos.iter().filter(|id| seen.insert(**id)).filter_map(|id| catalog.photo(*id).map(|p| &**p)).collect()
}

/// The keywords of the selected `photos`, each once whatever its case, with how many of them have
/// it; by name.
pub(crate) fn chips(catalog: &Catalog, photos: &[PhotoId]) -> Vec<Chip> {
    use lightcraft_catalog::keywords::clean;
    let photos = distinct(catalog, photos);
    // by lower-case keyword: as first seen, and the photos with it (each once)
    let mut have: std::collections::BTreeMap<String, (String, usize)> = Default::default();
    let mut seen = std::collections::HashSet::new();
    for p in &photos {
        seen.clear();
        for k in &p.meta.keywords {
            let k = clean(k);
            if k.is_empty() || !seen.insert(k.to_lowercase()) {
                continue;
            }
            have.entry(k.to_lowercase()).or_insert_with(|| (k.clone(), 0)).1 += 1;
        }
    }
    // spelled as the keyword list spells it, else as first seen (no scan of the library)
    have.into_values().map(|(k, n)| Chip { path: catalog.listed_path(&k).map(str::to_string).unwrap_or(k), have: n, of: photos.len() }).collect()
}

/// The Enter Keywords text of the selection's keywords `chips`: each keyword's path, with commas
/// between them and an asterisk after a keyword only some of the selected photos have. A keyword
/// whose name holds a comma, a new line, a double quote, `>` or `<` is written in double quotes
/// (before its asterisk), each double quote inside written twice, so that it reads as one name as
/// written, in this selection or another one. A keyword every
/// photo has whose name ends in an asterisk is also written in double quotes, so that it reads
/// differently from a partial keyword marked with the asterisk.
pub(crate) fn entered_text(chips: &[Chip]) -> String {
    chips
        .iter()
        .map(|c| {
            let in_quotes = || format!("\"{}\"", c.path.replace('"', "\"\""));
            let held = c.path.contains([',', '\n', '"', '>', '<']);
            if !c.on_all() && held {
                format!("{}*", in_quotes())
            } else if !c.on_all() {
                format!("{}*", c.path)
            } else if held || c.path.ends_with('*') {
                in_quotes()
            } else {
                c.path.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The name inside `token` when it is in double quotes, each double quote inside it written twice
/// (a single one inside means it is not).
fn quoted(token: &str) -> Option<String> {
    let inside = token.strip_prefix('"')?.strip_suffix('"')?;
    let mut name = String::with_capacity(inside.len());
    let mut chars = inside.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' && chars.next() != Some('"') {
            return None;
        }
        name.push(ch);
    }
    Some(name)
}

/// What an edit of the Enter Keywords text gives to and takes off the selected photos.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entered {
    /// Keywords for every selected photo.
    pub add: Vec<String>,
    /// Keywords taken off every selected photo.
    pub remove: Vec<String>,
}

impl Entered {
    /// The edit changes no photo.
    pub fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// The names in the Enter Keywords `text`, trimmed: the text split at commas and new lines, except
/// where a name opened with a double quote closes with one (the next piece holding a double quote
/// not written twice ends with it, or with it and an asterisk), only commas lie between or the
/// name spells a keyword of `start` the text has not named yet, and each double quote inside is
/// written twice; or where pieces joined by their separators spell a keyword of `start` whose name
/// holds a comma or a new line (with or without its asterisk or its quotes) that the text has not
/// named yet, unless each of those pieces is a keyword of `start` by itself. Either stays one name.
fn entered_names<'a>(start: &[Chip], text: &'a str) -> Vec<&'a str> {
    use lightcraft_catalog::keywords::{clean, same};
    let is_separator = |ch: char| ch == ',' || ch == '\n';
    let spells = |s: &str, c: &Chip| {
        let marked = s.strip_suffix('*');
        let inside = [quoted(s), marked.and_then(quoted)];
        // as written, and with `>` and `<` read as hierarchy marks (a name without them reads the same)
        let leveled: Vec<String> = [Some(s), marked].into_iter().flatten().filter(|n| n.contains(['>', '<'])).map(levels).collect();
        [Some(s), marked]
            .into_iter()
            .flatten()
            .chain(inside.iter().flatten().map(String::as_str))
            .chain(leveled.iter().map(String::as_str))
            .any(|n| same(&clean(n), &c.path))
    };
    // a piece holding a double quote that is not one written twice
    let unpaired = |s: &str| s.split(|ch| ch != '"').any(|run| run.len() % 2 == 1);
    // a piece that closes a name in double quotes: it ends with one (before an asterisk or not)
    // that is not one written twice
    let closes = |s: &str| s.strip_suffix('*').unwrap_or(s).chars().rev().take_while(|&ch| ch == '"').count() % 2 == 1;
    // the keywords of `start` the text has named so far
    let mut named = vec![false; start.len()];
    let unnamed = |s: &str, named: &[bool]| start.iter().zip(named).position(|(c, n)| !n && spells(s, c));
    // each piece's byte range in the text
    let mut pieces: Vec<std::ops::Range<usize>> = Vec::new();
    let mut from = 0;
    for piece in text.split(is_separator) {
        pieces.push(from..from + piece.len());
        from += piece.len() + 1;
    }
    let piece = |p: &std::ops::Range<usize>| text.get(p.clone()).unwrap_or_default().trim();
    // how many separators the names of `start` hold, each count once, the most first
    let mut counts: Vec<usize> = start.iter().map(|c| c.path.matches(is_separator).count()).filter(|&n| n > 0).collect();
    counts.sort_unstable_by(|a, b| b.cmp(a));
    counts.dedup();
    let mut names = Vec::new();
    let mut i = 0;
    while let Some(first) = pieces.get(i) {
        // a name in double quotes, up to the piece that closes it (an unclosed one is plain pieces)
        let opened = piece(first).strip_prefix('"').is_some_and(|rest| !closes(rest));
        let quoted_run = opened
            .then(|| {
                pieces
                    .iter()
                    .enumerate()
                    .skip(i + 1)
                    .find(|(_, p)| unpaired(piece(p)))
                    .filter(|(_, p)| closes(piece(p)))
                    .and_then(|(j, p)| Some((j - i, text.get(first.start..p.end)?.trim())))
                    .filter(|&(_, s)| quoted(s.strip_suffix('*').unwrap_or(s)).is_some())
                    .filter(|&(_, s)| !s.contains('\n') || unnamed(s, &named).is_some())
            })
            .flatten();
        // else the most pieces that spell a keyword with separators not named yet, unless each
        // piece is a keyword by itself
        let one_each =
            |from: usize, to: usize| pieces.get(from..=to).is_some_and(|run| run.iter().all(|p| start.iter().any(|c| spells(piece(p), c))));
        let joined = quoted_run.or_else(|| {
            counts.iter().find_map(|&separators| {
                let last = pieces.get(i + separators)?;
                let s = text.get(first.start..last.end)?.trim();
                unnamed(s, &named).filter(|_| !one_each(i, i + separators)).map(|_| (separators, s))
            })
        });
        let (separators, name) = joined.unwrap_or((0, text.get(first.clone()).unwrap_or_default().trim()));
        if let Some(n) = unnamed(name, &named) {
            named[n] = true;
        }
        if !name.is_empty() {
            names.push(name);
        }
        i += separators + 1;
    }
    names
}

/// `name` with `>` and `<` read as hierarchy marks, as `|` is: `animal > dog` and `dog < animal`
/// are both `animal|dog`. The parts between `>` go in order, and the parts between `<` inside each
/// of them go from the last.
fn levels(name: &str) -> String {
    name.split('>').flat_map(|part| part.rsplit('<')).collect::<Vec<_>>().join("|")
}

/// Reads the Enter Keywords `text` against `start`, the selection's keywords when the edit began.
/// Keywords are separated by commas or new lines; a name in double quotes holding commas (or new
/// lines, when it is a keyword of `start`), and a keyword of `start` whose name holds a comma
/// written without its quotes, are each read as one name (see `entered_names`). A keyword of
/// `start` left out of the text is taken off every selected photo. A name without an asterisk goes
/// to every selected photo (a keyword of `start` keeps its spelling, and a new name goes where
/// `Catalog::typed_keyword` puts it). A keyword only some photos have, still marked with its
/// asterisk, stays on those photos only, the name in double quotes before the asterisk included. A
/// name in double quotes is read as written, an asterisk at its end included, and a double quote
/// written twice inside it is one double quote. A keyword every photo has whose own name ends in an
/// asterisk is also kept when written without its quotes, unless a keyword only some photos have
/// reads the same. An asterisk after any other name is refused: the error is the name as typed.
/// Outside double quotes, `>` and `<` mark a hierarchy as `|` does (see `levels`), unless the name
/// as written is a keyword of `start`.
pub(crate) fn entered(catalog: &Catalog, start: &[Chip], text: &str) -> Result<Entered, String> {
    use lightcraft_catalog::keywords::{clean, same};
    let mut kept: Vec<String> = Vec::new();
    let mut add: Vec<String> = Vec::new();
    for token in entered_names(start, text) {
        let literal = quoted(token);
        if let Some(marked) = token.strip_suffix('*').filter(|_| literal.is_none()) {
            let (whole, name) = (clean(token), clean(marked));
            // the name inside the quotes of a marked name in double quotes
            let inner = quoted(marked).map(|n| clean(&n));
            // a marked name without quotes, with `>` and `<` read as hierarchy marks
            let leveled = inner.is_none().then(|| clean(&levels(marked)));
            // a partial keyword marked (as written, else inside its quotes, else as a hierarchy),
            // or else a keyword on every photo named with the asterisk; one not named yet first
            let on_all = |c: &Chip| c.on_all() && same(&c.path, &whole);
            let partial = |c: &Chip, name: &str| !c.on_all() && same(&c.path, name);
            let either = |c: &Chip| [Some(name.as_str()), inner.as_deref(), leveled.as_deref()].into_iter().flatten().any(|n| partial(c, n));
            let fresh = |c: &Chip| !kept.iter().any(|k| same(k, &c.path));
            let found = start
                .iter()
                .find(|c| fresh(c) && partial(c, &name))
                .or_else(|| inner.as_deref().and_then(|n| start.iter().find(|c| fresh(c) && partial(c, n))))
                .or_else(|| leveled.as_deref().and_then(|n| start.iter().find(|c| fresh(c) && partial(c, n))))
                .or_else(|| start.iter().find(|c| fresh(c) && on_all(c)))
                .or_else(|| start.iter().find(|c| either(c) || on_all(c)))
                .ok_or_else(|| token.to_string())?;
            kept.push(found.path.clone());
            continue;
        }
        let written = literal.as_deref().unwrap_or(token);
        let typed = clean(written);
        // a name without quotes, with `>` and `<` read as hierarchy marks
        let path = if literal.is_some() { written.to_string() } else { levels(written) };
        let leveled = clean(&path);
        let (name, on_all) = match start.iter().find(|c| same(&c.path, &typed)).or_else(|| start.iter().find(|c| same(&c.path, &leveled))) {
            Some(c) => (c.path.clone(), c.on_all()),
            None if typed.ends_with('*') => return Err(token.to_string()),
            None => (catalog.typed_keyword(&path), false),
        };
        if name.is_empty() {
            continue;
        }
        if !on_all && !add.iter().any(|a| same(a, &name)) {
            add.push(name.clone());
        }
        kept.push(name);
    }
    let remove = start.iter().filter(|c| !kept.iter().any(|k| same(k, &c.path))).map(|c| c.path.clone()).collect();
    Ok(Entered { add, remove })
}

#[cfg(test)]
mod tests {
    use lightcraft_catalog::{Op, Photo, Source};

    use super::*;

    fn library(keywords: &[&[&str]]) -> (Catalog, Vec<PhotoId>) {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for k in keywords {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
            p.meta.keywords = k.iter().map(|s| s.to_string()).collect();
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        (c, ids)
    }

    fn shown(chips: &[Chip]) -> Vec<(&str, usize, usize)> {
        chips.iter().map(|c| (c.path.as_str(), c.have, c.of)).collect()
    }

    /// The chips are the keywords of every selected photo, by name, each saying how many of the
    /// selected photos have it.
    #[test]
    fn the_chips_are_the_selections_keywords() {
        let (c, ids) = library(&[&["travel|Italy", "beach"], &["beach", "Weddings"], &["sea"]]);
        assert_eq!(shown(&chips(&c, &ids[..2])), [("beach", 2, 2), ("travel|Italy", 1, 2), ("Weddings", 1, 2)]);
        assert!(chips(&c, &ids[..2])[0].on_all() && !chips(&c, &ids[..2])[1].on_all());
        assert_eq!(shown(&chips(&c, &ids[2..])), [("sea", 1, 1)]);
        assert!(chips(&c, &[]).is_empty());
    }

    /// A keyword two photos spell differently is one chip, spelled as the library spells it.
    #[test]
    fn a_keyword_spelled_two_ways_is_one_chip() {
        let (c, ids) = library(&[&["Beach"], &["beach"], &["BEACH", "beach"]]);
        assert_eq!(shown(&chips(&c, &ids)), [("Beach", 3, 3)]);
    }

    /// "Will Export": the names exported files carry for the selection, as the keyword tag options
    /// say (a keyword left out goes, its parents and synonyms come), each with how many of the
    /// selected photos carry it.
    #[test]
    fn will_export_shows_what_exported_files_carry() {
        use lightcraft_catalog::keywords::KeywordInfo;
        let (mut c, ids) = library(&[&["Places|Lisbon", "draft"], &["Places|Lisbon"]]);
        let out = KeywordInfo { include_on_export: false, ..KeywordInfo::default() };
        c.apply(Op::SetKeyword { path: "Places".into(), info: Some(out.clone()) }).unwrap();
        c.apply(Op::SetKeyword { path: "draft".into(), info: Some(out) }).unwrap();
        c.apply(Op::SetKeyword {
            path: "Places|Lisbon".into(),
            info: Some(KeywordInfo { synonyms: vec!["Lisboa".into()], ..KeywordInfo::default() }),
        })
        .unwrap();
        assert_eq!(shown(&will_export(&c, &ids)), [("Lisboa", 2, 2), ("Lisbon", 2, 2)]);
        assert!(will_export(&c, &[]).is_empty());
    }

    /// A chip too long for its row is cut from the front: the keyword's own name and the asterisk
    /// of a partial one stay.
    #[test]
    fn a_long_chip_keeps_its_name_and_asterisk() {
        let chars = |s: &str| s.chars().count() as f32;
        assert_eq!(chip_label("travel|Lisbon", false, 40.0, chars), "travel › Lisbon");
        assert_eq!(chip_label("travel|Lisbon", true, 40.0, chars), "travel › Lisbon *");
        let cut = chip_label("Places|Portugal|Lisbon|Belém tower", true, 24.0, chars);
        assert_eq!(cut, "…Lisbon › Belém tower *");
        assert!(chars(&cut) <= 24.0);
        assert!(chip_label("Places|Lisbon", false, 4.0, chars).starts_with('…'), "even with hardly any room");
    }

    /// A photo listed twice in the selection counts once, and one that isn't in the library not at
    /// all: "On 1 of 2", not "On 2 of 4".
    #[test]
    fn the_counts_are_of_photos_not_ids() {
        let (c, ids) = library(&[&["beach"], &["sea"]]);
        let selection = [ids[0], ids[0], ids[1], PhotoId(999)];
        assert_eq!(shown(&chips(&c, &selection)), [("beach", 1, 2), ("sea", 1, 2)]);
        assert_eq!(shown(&will_export(&c, &selection)), [("beach", 1, 2), ("sea", 1, 2)]);
        let ticks = crate::panels::keyword_list::Ticks::of(&c, &selection);
        assert_eq!(ticks.tick("beach"), crate::panels::keyword_list::Tick::Some);
        assert_eq!(crate::panels::keyword_list::Ticks::of(&c, &[ids[0], ids[0]]).tick("beach"), crate::panels::keyword_list::Tick::All);
    }

    /// A keyword the Keyword List has is spelled as it spells it.
    #[test]
    fn a_listed_keyword_is_spelled_as_listed() {
        use lightcraft_catalog::keywords::KeywordInfo;
        let (mut c, ids) = library(&[&["beach"]]);
        c.apply(Op::SetKeyword { path: "Beach".into(), info: Some(KeywordInfo::default()) }).unwrap();
        assert_eq!(shown(&chips(&c, &ids)), [("Beach", 1, 1)]);
    }

    /// Screen readers hear a chip by its whole keyword (even when cut short on screen) and its ×
    /// as removing that keyword.
    #[test]
    fn chips_describe_themselves() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        ctx.enable_accesskit();
        let mut found = Vec::new();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_max_width(120.0);
                let path = "Places|Portugal|Lisbon|Belém tower";
                let _ = chip(ui, path, "Belém tower", true, true, 120.0, path.to_owned());
            });
            out.textures_delta.clear();
            if let Some(update) = out.platform_output.accesskit_update.take() {
                found = update.nodes.iter().map(|(_, n)| (format!("{:?}", n.role()), n.label().unwrap_or_default().to_string())).collect();
            }
        }
        let has = |role: &str, label: &str| found.iter().any(|(r, l)| r == role && l == label);
        assert!(has("Button", "Places › Portugal › Lisbon › Belém tower"), "{found:?}");
        assert!(has("Button", "Remove “Places › Portugal › Lisbon › Belém tower”"), "{found:?}");
    }

    fn chip_of(path: &str) -> Chip {
        Chip { path: path.into(), have: 1, of: 1 }
    }

    fn groups_of(paths: &[&str]) -> Vec<(String, Vec<String>)> {
        let chips: Vec<Chip> = paths.iter().map(|p| chip_of(p)).collect();
        grouped(&chips).into_iter().map(|g| (g.parent, g.chips.into_iter().map(|(name, _)| name).collect())).collect()
    }

    /// Given keywords inside the same keyword, when the box groups them, then they share a line
    /// naming that keyword and each says only what is below it; a keyword alone below its parent
    /// joins the nearest keyword it shares with another, and one that shares none comes first
    /// under no name.
    #[test]
    fn keywords_group_under_the_keyword_they_share() {
        let got = groups_of(&[
            "beach",
            "Places|Italy|Florence",
            "Places|Italy|Rome",
            "Places|Portugal|Lisbon",
            "Places|Portugal|Porto",
            "Transport|Ferry",
            "Transport|Rail|Night Train",
        ]);
        let want: Vec<(String, Vec<String>)> = [
            ("", vec!["beach"]),
            ("Places|Italy", vec!["Florence", "Rome"]),
            ("Places|Portugal", vec!["Lisbon", "Porto"]),
            ("Transport", vec!["Ferry", "Rail|Night Train"]),
        ]
        .into_iter()
        .map(|(p, c)| (p.to_string(), c.into_iter().map(str::to_string).collect()))
        .collect();
        assert_eq!(got, want);
    }

    /// A keyword and one inside it are both inside their shared parent; a hierarchy with one
    /// keyword stays whole, under no name; spelling differences of the parent don't split a group.
    #[test]
    fn grouping_holds_at_the_edges() {
        assert_eq!(groups_of(&["A|B", "A|B|C"]), [("A".to_string(), vec!["B".to_string(), "B|C".to_string()])]);
        assert_eq!(groups_of(&["Places|Portugal|Lisbon"]), [(String::new(), vec!["Places|Portugal|Lisbon".to_string()])]);
        assert_eq!(groups_of(&["Places|Rome", "places|Athens"]), [("Places".to_string(), vec!["Rome".to_string(), "Athens".to_string()])]);
        assert_eq!(groups_of(&["İstanbul|Köprü", "i̇stanbul|Kule"]).len(), 1, "a parent whose lower case is longer");
        assert!(groups_of(&[]).is_empty());
        // every chip is in exactly one group
        let paths = ["a", "a|b", "a|b|c", "a|d", "e|f", "g"];
        let n: usize = groups_of(&paths).iter().map(|(_, c)| c.len()).sum();
        assert_eq!(n, paths.len());
    }

    /// Chips fill a row until the next would not fit; one wider than the row has a row to itself,
    /// and widths that are not numbers don't break the layout.
    #[test]
    fn chips_fill_rows() {
        assert_eq!(rows_of(&[40.0, 40.0, 40.0], 100.0, 6.0), [0..2, 2..3]);
        assert_eq!(rows_of(&[40.0, 54.0], 100.0, 6.0).len(), 1, "exactly fits");
        assert_eq!(rows_of(&[300.0, 20.0], 100.0, 6.0), [0..1, 1..2]);
        assert_eq!(rows_of(&[20.0, 300.0, 20.0], 100.0, 6.0), [0..1, 1..2, 2..3]);
        assert!(rows_of(&[], 100.0, 6.0).is_empty());
        assert_eq!(rows_of(&[f32::NAN, f32::INFINITY, 10.0], 100.0, 6.0).iter().map(|r| r.len()).sum::<usize>(), 3);
        assert_eq!(rows_of(&[10.0, 10.0], 0.0, 6.0), [0..1, 1..2], "no room at all");
    }

    /// Given a whole-name list of 15,000 chips planned from only the first ones it can show, when
    /// it is shortened, then "+N more" counts every chip not shown, planned or not; and a plan
    /// that fits its lines still says what was left out of it.
    #[test]
    fn a_shortened_whole_name_list_counts_the_chips_it_did_not_plan() {
        let total = 15_000;
        let (avail, narrow) = (300.0, 40.0);
        let planned = measured(avail);
        assert!(planned < total);
        let plan = path_lines(vec![narrow; planned], total, avail, GAP, false);
        let shown: usize = plan.iter().map(|l| if let Line::Chips(_, row) = l { row.len() } else { 0 }).sum();
        assert!(shown > 0 && shown < planned, "{shown} of {planned}");
        assert_eq!(plan.last(), Some(&Line::More(total - shown)), "{plan:?}");
        // a plan that would fit its lines (here: one chip) still counts the rest
        assert_eq!(path_lines(vec![narrow], 3, avail, GAP, false).last(), Some(&Line::More(2)));
        // asked for whole, every chip is planned and nothing is counted
        let whole = path_lines(vec![narrow; 200], 200, avail, GAP, true);
        assert!(!whole.iter().any(|l| matches!(l, Line::More(_))));
    }

    /// Given a list of more than LINES + SLACK lines, when it isn't asked for whole, then LINES
    /// lines show and the rest is counted; a heading is never the last line shown. Asked for
    /// whole, it ends in "Show fewer". A shorter list is shown as it is.
    #[test]
    fn a_long_list_is_shortened_and_says_how_much_is_left() {
        // a heading and 3 chips, a heading and 9 (one chip a row): 14 lines
        let groups = vec![(true, vec![90.0; 3]), (true, vec![90.0; 9])];
        let short = lines(&groups, 100.0, 6.0, false);
        assert_eq!(short.len(), LINES + 1, "{short:?}");
        assert_eq!(short.last(), Some(&Line::More(6)), "3 + 3 chips shown: {short:?}");
        let whole = lines(&groups, 100.0, 6.0, true);
        assert_eq!(whole.len(), 15);
        assert_eq!(whole.last(), Some(&Line::Fewer));
        // the eighth line would be the second group's heading: it goes too
        let cut = lines(&[(false, vec![90.0; 7]), (true, vec![90.0; 6])], 100.0, 6.0, false);
        assert_eq!(cut.len(), LINES, "{cut:?}");
        assert_eq!(cut.last(), Some(&Line::More(6)));
        assert!(cut.iter().all(|l| !matches!(l, Line::Heading(_))), "{cut:?}");
        // within the slack: whole, with neither button
        let fits = lines(&[(true, vec![90.0; 9])], 100.0, 6.0, false);
        assert_eq!(fits.len(), 10);
        assert!(fits.iter().all(|l| matches!(l, Line::Heading(_) | Line::Chips(..))));
        assert_eq!(lines(&[(true, vec![90.0; 9])], 100.0, 6.0, true), fits, "nothing to show fewer of");
        assert!(lines(&[], 100.0, 6.0, false).is_empty());
        assert!(lines(&[(true, vec![])], 100.0, 6.0, false).is_empty(), "a group without chips has no heading");
    }

    /// Given a library with Places › Lisbon, the box offers it for "lis" (not for photos that all
    /// have it), says a name the library lacks would be created (inside the default parent when
    /// there is one), and offers nothing for nothing.
    #[test]
    fn the_box_offers_what_matches_and_says_what_is_new() {
        use lightcraft_catalog::keywords::KeywordInfo;
        let (mut c, _) = library(&[&["Places|Lisbon", "sea"], &["Places|Porto"]]);
        let got = offers(&c, &[], "lis");
        assert_eq!(got.keywords, ["Places|Lisbon"]);
        assert_eq!(got.create.as_deref(), Some("lis"), "“lis” itself is no keyword");
        assert!(offers(&c, &["Places|Lisbon".into()], "lis").keywords.is_empty(), "they all have it");
        assert_eq!(offers(&c, &[], " SEA ").create, None, "the library has sea");
        assert_eq!(offers(&c, &[], "places").create, None, "and Places, which holds keywords");
        assert_eq!(offers(&c, &[], "  "), Offers::default());
        assert_eq!(offers(&c, &[], " | "), Offers::default());
        c.apply(Op::SetKeyword { path: "Inbox".into(), info: Some(KeywordInfo { new_keywords_inside: true, ..KeywordInfo::default() }) }).unwrap();
        assert_eq!(offers(&c, &[], "harbour").create.as_deref(), Some("Inbox|harbour"));
        assert_eq!(offers(&c, &[], "a|b").create.as_deref(), Some("a|b"), "a path typed whole goes where it says");
        assert!(offers(&c, &[], "p").keywords.len() <= OFFERS);
    }

    #[test]
    fn keyword_popup_moves_above_when_its_frame_or_divider_does_not_fit_below() {
        check_popup_above(Vec::new(), 36.0);
        check_popup_above(vec!["Harbour lights".to_owned()], 82.0);
    }

    fn check_popup_above(keywords: Vec<String>, below: f32) {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.visuals.window_stroke.width = 12.0);
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 132.0 + below));
        let field = egui::Rect::from_min_size(egui::pos2(24.0, 120.0), egui::vec2(160.0, 12.0));
        let offers = Offers { keywords, create: Some("Harbour".to_owned()) };
        let mut popup = egui::Rect::NOTHING;
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(window), ..Default::default() }, |ui| {
                popup = offers_below(ui, field, &offers, None).1;
            });
            out.textures_delta.clear();
        }
        assert!(popup.is_positive() && window.contains_rect(popup), "{popup:?}");
        assert!(popup.bottom() <= field.top(), "{popup:?} overlaps or is below {field:?}");
    }

    /// Return gives the highlighted keyword, so it is on screen however little room there is: a single row shows it
    /// and not the keyword Return would create without a highlight (issue #6456).
    #[test]
    fn the_highlighted_offer_shows_at_every_height() {
        let offers = Offers { keywords: vec!["Harbour lights".to_owned(), "Old harbour".to_owned()], create: Some("Harbour".to_owned()) };
        let field = egui::Rect::from_min_size(egui::pos2(24.0, 0.0), egui::vec2(160.0, 12.0));
        // whether the highlighted keyword and the new one are drawn in a window this high
        let drawn = |height: f32, at: Option<&str>| {
            let ctx = egui::Context::default();
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, height));
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(window), ..Default::default() }, |ui| {
                    offers_below(ui, field, &offers, at);
                });
                out.textures_delta.clear();
            }
            let shown = |id| ctx.read_response(id).is_some();
            (shown(egui::Id::unique(("keyword-offer", "old harbour"))), shown(egui::Id::unique("keyword-offer-create")))
        };
        let heights = || (30..=200).step_by(5).map(|h| h as f32);
        for h in heights() {
            assert!(drawn(h, Some("Old harbour")).0, "the highlighted keyword is hidden in a window {h} high");
        }
        assert!(heights().any(|h| !drawn(h, Some("Old harbour")).1), "no height had room for one row only");
        assert_eq!(drawn(200.0, Some("Old harbour")), (true, true), "both where there is room");
        assert!(heights().all(|h| drawn(h, None).1), "without a highlight Return creates the new one: it shows");
    }

    /// A keyword two photos spell differently is offered once.
    #[test]
    fn a_keyword_spelled_two_ways_is_one_offer() {
        let (c, _) = library(&[&["Lisbon"], &["lisbon"], &["LISBON", "Lisboa"]]);
        let got = offers(&c, &[], "lis").keywords;
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().any(|k| k.eq_ignore_ascii_case("lisbon")) && got.contains(&"Lisboa".to_string()));
    }

    /// Groups follow the tree: a keyword's groups come right after it, before a keyword whose name
    /// merely starts the same.
    #[test]
    fn groups_are_in_the_trees_order() {
        let parents: Vec<String> =
            groups_of(&["Portugal|a", "Portugal|b", "Port|Docks|j", "Port|Docks|k", "Port|x", "Port|y"]).into_iter().map(|(p, _)| p).collect();
        assert_eq!(parents, ["Port", "Port|Docks", "Portugal"]);
    }

    /// However wide the box, more chips are measured than a shortened list can show: the lines
    /// shown are planned with their real widths.
    #[test]
    fn enough_chips_are_measured_for_the_lines_shown() {
        for avail in [0.0, 60.0, 224.0, 474.0, 1500.0, 6000.0, f32::NAN, f32::INFINITY, -5.0] {
            let limit = measured(avail);
            assert!(limit > LINES + SLACK, "{avail}: {limit}");
            if avail.is_finite() && avail > 0.0 {
                // the narrowest chips there can be, a gap apart: those of the lines shown
                let narrowest = chip_edges(true) + 4.0;
                let fit = (LINES + SLACK + 1) * ((avail / (narrowest + GAP)) as usize + 1);
                assert!(limit >= fit, "{avail}: {limit} < {fit}");
            }
        }
        // a wide box: the lines shown are full rows, not one chip each past the 128th
        let widths = vec![40.0; 300];
        let limit = measured(1500.0);
        let planned: Vec<f32> = widths.iter().enumerate().map(|(i, w)| if i < limit { *w } else { 1500.0 }).collect();
        assert_eq!(lines(&[(false, planned)], 1500.0, GAP, false), lines(&[(false, widths)], 1500.0, GAP, false));
    }

    /// What is typed is what follows the last comma; what came before it goes along when an offer
    /// is taken.
    #[test]
    fn typing_is_what_follows_the_last_comma() {
        let (c, _) = library(&[&["sea"]]);
        assert_eq!(typing("sea, lis "), "lis");
        assert_eq!(typing("lis"), "lis");
        assert_eq!(typing("sea,"), "");
        assert_eq!(typing(""), "");
        assert_eq!(typed_before(&c, "sea, , beach ,lis"), ["sea", "beach"]);
        assert!(typed_before(&c, "lis").is_empty());
    }

    /// In the Add keyword box, `>` and `<` mark a hierarchy as `|` does, unless the name as written
    /// is a keyword the library has.
    #[test]
    fn the_add_keyword_box_reads_greater_and_less_than_as_levels() {
        let (c, _) = library(&[&["sea", "a > b"]]);
        assert_eq!(typed_names(&c, "animal > dog, cat < animal, x|y"), ["animal|dog", "animal|cat", "x|y"]);
        assert_eq!(typed_names(&c, "a > b, sea"), ["a > b", "sea"], "a keyword the library has is read as written");
        assert_eq!(typed_before(&c, "animal > dog, lis"), ["animal|dog"]);
        // the offers say what Return gives
        assert_eq!(offers(&c, &[], "animal > dog").create.as_deref(), Some("animal|dog"));
        assert_eq!(offers(&c, &[], "a > b").create, None, "the library has `a > b`");
        let (c, _) = library(&[&["animal|dog"]]);
        let got = offers(&c, &[], "dog < animal");
        assert_eq!((got.keywords, got.create), (vec!["animal|dog".to_string()], None), "the library has animal|dog");
        // a keyword inside another whose own name holds `>` is read as written too
        let (c, _) = library(&[&["Inbox|a > b"]]);
        assert_eq!(typed_names(&c, "a > b, x > y"), ["a > b", "x|y"]);
        assert_eq!(offers(&c, &[], "a > b").keywords, ["Inbox|a > b"]);
        // a part of such a name still offers it, after the keywords for the levels
        let (c, _) = library(&[&["a > boat", "a|bow"]]);
        assert_eq!(offers(&c, &[], "a > bo").keywords, ["a|bow", "a > boat"]);
    }

    /// The grouped box's suggestions say a keyword's own name; two with the same name say their
    /// whole paths, so they can be told apart.
    #[test]
    fn suggestions_are_named_apart() {
        let paths: Vec<String> = ["Italy|Rome|Market", "Spain|Madrid|market", "Places|Lisbon", "sea"].iter().map(|s| s.to_string()).collect();
        assert_eq!(suggestion_names(&paths), ["Italy › Rome › Market", "Spain › Madrid › market", "Lisbon", "sea"]);
        assert!(suggestion_names(&[]).is_empty());
    }

    /// "Keywords & Containing Keywords": every level of the selection's keywords, flat, each
    /// counted once per photo.
    #[test]
    fn containing_keywords_are_every_level() {
        let (c, ids) = library(&[&["travel|Italy|Rome", "travel|Spain"], &["travel|Italy"]]);
        assert_eq!(shown(&with_containing(&c, &ids)), [("Italy", 2, 2), ("Rome", 1, 2), ("Spain", 1, 2), ("travel", 2, 2)]);
    }

    fn edit(add: &[&str], remove: &[&str]) -> Entered {
        Entered { add: add.iter().map(|s| s.to_string()).collect(), remove: remove.iter().map(|s| s.to_string()).collect() }
    }

    /// The Enter Keywords text is the selection's keywords with their paths, commas between them, and
    /// an asterisk after one only some of the selected photos have; left as it is, it changes nothing.
    #[test]
    fn the_entered_text_is_the_selections_keywords() {
        let (c, ids) = library(&[&["Places|Lisbon", "beach"], &["beach"]]);
        let start = chips(&c, &ids);
        let text = entered_text(&start);
        assert_eq!(text, "beach, Places|Lisbon*");
        assert_eq!(entered(&c, &start, &text), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, " beach ,\nPlaces | Lisbon * "), Ok(Entered::default()), "spaces and new lines");
        assert_eq!(entered(&c, &start, "BEACH, places|lisbon*"), Ok(Entered::default()), "another case is the same keyword");
        assert_eq!(entered_text(&[]), "");
    }

    /// A keyword left out of the text is taken off every selected photo; a name typed goes to every
    /// one of them; a partial keyword without its asterisk goes to all of them.
    #[test]
    fn an_edit_adds_and_removes_for_every_selected_photo() {
        let (c, ids) = library(&[&["Places|Lisbon", "beach"], &["beach", "sea"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, "Places|Lisbon*, sea*"), Ok(edit(&[], &["beach"])));
        assert_eq!(entered(&c, &start, "beach, Places|Lisbon*, sea*, harbor, Places|Porto"), Ok(edit(&["harbor", "Places|Porto"], &[])));
        assert_eq!(entered(&c, &start, "beach, Places|Lisbon, sea*"), Ok(edit(&["Places|Lisbon"], &[])), "made common");
        assert_eq!(entered(&c, &start, "beach, harbor, HARBOR"), Ok(edit(&["harbor"], &["Places|Lisbon", "sea"])), "named once");
        assert_eq!(entered(&c, &start, ""), Ok(edit(&[], &["beach", "Places|Lisbon", "sea"])), "an empty box clears them");
        assert_eq!(entered(&c, &start, " , | ,"), Ok(edit(&[], &["beach", "Places|Lisbon", "sea"])), "nothing but separators");
    }

    /// Containing keywords and synonyms are not part of the text: they stay derived, and an edit
    /// never assigns them.
    #[test]
    fn containing_keywords_and_synonyms_stay_out_of_the_text() {
        use lightcraft_catalog::keywords::KeywordInfo;
        let (mut c, ids) = library(&[&["Places|Lisbon"]]);
        c.apply(Op::SetKeyword {
            path: "Places|Lisbon".into(),
            info: Some(KeywordInfo { synonyms: vec!["Lisboa".into()], ..KeywordInfo::default() }),
        })
        .unwrap();
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "Places|Lisbon");
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()));
    }

    /// An asterisk marks a keyword only some photos have; after any other name it is refused, and the
    /// error names what was typed.
    #[test]
    fn an_asterisk_after_another_name_is_refused() {
        let (c, ids) = library(&[&["beach", "sea"], &["beach"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, "beach*, sea*"), Err("beach*".to_string()), "every photo has beach");
        assert_eq!(entered(&c, &start, "beach, sea*, harbor*"), Err("harbor*".to_string()), "a new name");
        assert_eq!(entered(&c, &start, "beach, *"), Err("*".to_string()));
    }

    /// A keyword whose name holds a comma is one name in the text: left as it is, it changes
    /// nothing, and it can be marked, made common or taken off like any other.
    #[test]
    fn a_keyword_with_a_comma_is_one_name() {
        let (c, ids) = library(&[&["Places|Paris, France", "beach", "Lyon, Rhône, France"], &["beach"]]);
        let start = chips(&c, &ids);
        let text = entered_text(&start);
        assert_eq!(text, "beach, \"Lyon, Rhône, France\"*, \"Places|Paris, France\"*");
        assert_eq!(entered(&c, &start, &text), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, \"Places|Paris, France\""), Ok(edit(&["Places|Paris, France"], &["Lyon, Rhône, France"])));
        assert_eq!(entered(&c, &start, "beach,\nPlaces | Paris, France * , Lyon, Rhône, France*"), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, Places|Paris, France"), Ok(edit(&["Places|Paris, France"], &["Lyon, Rhône, France"])));
        assert_eq!(entered(&c, &start, "Paris, France"), Ok(edit(&["Paris", "France"], &["beach", "Lyon, Rhône, France", "Places|Paris, France"])));
        let (c, ids) = library(&[&["Paris, France"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()), "on every photo");
        // beside keywords named by its pieces, a name with a comma is the quoted one only
        let (c, ids) = library(&[&["a", "b", "a, b"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "a, \"a, b\", b");
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "b, \"a, b\", a"), Ok(Entered::default()), "reordered");
        assert_eq!(entered(&c, &start, "a, b"), Ok(edit(&[], &["a, b"])), "its entry deleted");
        assert_eq!(entered(&c, &start, "a, b, a, b"), Ok(edit(&[], &["a, b"])));
        assert_eq!(entered(&c, &start, "\"a, b\", a"), Ok(edit(&[], &["b"])));
        // the same when it is a partial keyword
        let (c, ids) = library(&[&["a", "b", "a, b"], &["a", "b"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "a, \"a, b\"*, b");
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "a, b"), Ok(edit(&[], &["a, b"])), "its entry deleted");
        assert_eq!(entered(&c, &start, "a, b, \"a, b\""), Ok(edit(&["a, b"], &[])), "made common");
    }

    /// A name in double quotes holding a comma is read as one name, whether the selection, the
    /// library or neither has it; an unclosed quote leaves the pieces apart.
    #[test]
    fn a_quoted_name_with_a_comma_is_one_name() {
        let (c, ids) = library(&[&["beach"], &["beach"], &["Places|Rome, Italy"]]);
        let start = chips(&c, &ids[..2]);
        assert_eq!(entered(&c, &start, "beach, \"Paris, France\""), Ok(edit(&["Paris, France"], &[])), "a new name");
        assert_eq!(entered(&c, &start, " \"Places|Rome, Italy\" ,beach"), Ok(edit(&["Places|Rome, Italy"], &[])), "in the library");
        assert_eq!(entered(&c, &start, "\"a, b, c\""), Ok(edit(&["a, b, c"], &["beach"])));
        assert_eq!(entered(&c, &start, "beach, \"Paris, France"), Ok(edit(&["\"Paris", "France"], &[])), "unclosed");
        assert_eq!(entered(&c, &start, "\"Paris\nFrance\", beach"), Ok(edit(&["\"Paris", "France\""], &[])), "not across a new line");
    }

    /// A keyword whose name holds a new line is read as one name, as one holding a comma is.
    #[test]
    fn a_keyword_with_a_line_break_is_one_name() {
        let (c, ids) = library(&[&["a\nb", "beach", "x,\ny"], &["beach"]]);
        let start = chips(&c, &ids);
        let text = entered_text(&start);
        assert_eq!(text, "\"a\nb\"*, beach, \"x,\ny\"*");
        assert_eq!(entered(&c, &start, &text), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, a\nb"), Ok(edit(&["a\nb"], &["x,\ny"])));
        assert_eq!(entered(&c, &start, "beach\na"), Ok(edit(&["a"], &["a\nb", "x,\ny"])));
        let (c, ids) = library(&[&["a\nb"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()), "on every photo");
    }

    /// A keyword on every photo whose own name ends in an asterisk is written in quotes and kept when
    /// the text is left as it is; one only some photos have is marked with a second asterisk.
    #[test]
    fn a_keyword_ending_in_an_asterisk_is_kept() {
        let (c, ids) = library(&[&["star*", "beach", "sea*"], &["star*", "beach"]]);
        let start = chips(&c, &ids);
        let text = entered_text(&start);
        assert_eq!(text, "beach, sea**, \"star*\"");
        assert_eq!(entered(&c, &start, &text), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, star*"), Ok(edit(&[], &["sea*"])), "without its quotes");
        assert_eq!(entered(&c, &start, "beach, \"sea*\", \"star*\""), Ok(edit(&["sea*"], &[])), "a quoted partial goes to all");
        assert_eq!(entered(&c, &start, "beach, \"harbor*\""), Err("\"harbor*\"".to_string()), "a new name with an asterisk");
        // a partial `star` beside a common `star*`: each reads differently, and either can go
        let (c, ids) = library(&[&["star*", "star"], &["star*"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "star*, \"star*\"");
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "\"star*\""), Ok(edit(&[], &["star"])));
        assert_eq!(entered(&c, &start, "star*"), Ok(edit(&[], &["star*"])));
        // a keyword every photo has that is itself in quotes keeps them
        let (c, ids) = library(&[&["\"quoted\""]]);
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "\"\"\"quoted\"\"\"");
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()));
    }

    /// A keyword whose name holds a double quote is written in double quotes with that one written
    /// twice, so that the text left as it is changes nothing, beside keywords spelled like its pieces
    /// too.
    #[test]
    fn a_keyword_with_a_double_quote_reads_back() {
        let sets: [&[&str]; 6] = [
            &["a", "b\"", "a\", b"],
            &["a", "b\"", "a\"", "b"],
            &["a\", b"],
            &["\"b", "c\""],
            &["\"quoted\"", "say \"hi\", there", "\"a, b"],
            &["x", "a\"\"b"],
        ];
        for set in sets {
            let (c, ids) = library(&[set]);
            let start = chips(&c, &ids);
            assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()), "{set:?} on every photo: {}", entered_text(&start));
            // each one only some photos have
            let (c, ids) = library(&[set, &["x"]]);
            let start = chips(&c, &ids);
            assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()), "{set:?} partial: {}", entered_text(&start));
        }
        let (c, ids) = library(&[&["a", "b\"", "a\", b"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered_text(&start), "a, \"a\"\", b\", \"b\"\"\"");
        assert_eq!(entered(&c, &start, "a, \"b\"\"\""), Ok(edit(&[], &["a\", b"])), "its entry deleted");
        assert_eq!(entered(&c, &start, "a, b\""), Ok(edit(&[], &["a\", b"])), "written without its quotes");
    }

    /// A new name goes inside the default parent, as one typed in the Add keyword box does.
    #[test]
    fn a_new_name_goes_inside_the_default_parent() {
        use lightcraft_catalog::keywords::KeywordInfo;
        let (mut c, ids) = library(&[&["beach"]]);
        c.apply(Op::SetKeyword { path: "Inbox".into(), info: Some(KeywordInfo { new_keywords_inside: true, ..KeywordInfo::default() }) }).unwrap();
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, "beach, harbor"), Ok(edit(&["Inbox|harbor"], &[])));
    }

    /// `>` and `<` mark a hierarchy as `|` does: `animal > dog` and `dog < animal` are both
    /// `animal|dog`, for a new name, a keyword of the selection and one marked with its asterisk. A
    /// keyword whose own name holds one of them, and a name in double quotes, are read as written.
    #[test]
    fn a_hierarchy_is_written_with_greater_or_less_than() {
        let (c, ids) = library(&[&["beach", "Places|Lisbon"], &["beach"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, "beach, Places|Lisbon*, animal > dog, cat < animal"), Ok(edit(&["animal|dog", "animal|cat"], &[])));
        assert_eq!(entered(&c, &start, "beach, Places > Lisbon*"), Ok(Entered::default()), "a partial keyword marked");
        assert_eq!(entered(&c, &start, "beach, Lisbon < Places*"), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, Places > Lisbon"), Ok(edit(&["Places|Lisbon"], &[])), "made common");
        assert_eq!(entered(&c, &start, "beach, a > b > c, z < y < x"), Ok(edit(&["a|b|c", "x|y|z"], &["Places|Lisbon"])), "deeper levels");
        assert_eq!(entered(&c, &start, "beach, \"a > b\""), Ok(edit(&["a > b"], &["Places|Lisbon"])), "in quotes, as written");
        assert_eq!(entered(&c, &start, "beach, Places|Lisbon*, animal >"), Ok(edit(&["animal"], &[])), "an empty level after a mark");
        assert_eq!(entered(&c, &start, "beach, Places|Lisbon*, < animal"), Ok(edit(&["animal"], &[])), "an empty level before a mark");
        // a keyword whose name holds a comma is one name written with `>` too
        let (c, ids) = library(&[&["Places|Paris, France", "beach"], &["beach"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, "beach, Places > Paris, France*"), Ok(Entered::default()));
        assert_eq!(entered(&c, &start, "beach, Places > Paris, France"), Ok(edit(&["Places|Paris, France"], &[])));
        let (c, ids) = library(&[&["x>y"], &["beach"]]);
        let start = chips(&c, &ids);
        assert_eq!(entered(&c, &start, &entered_text(&start)), Ok(Entered::default()), "a name holding > reads back");
        assert_eq!(entered(&c, &start, "x>y, beach*"), Ok(edit(&["x>y"], &[])), "made common as written");
        // the text of a keyword holding `>` or `<`, pasted into the box of photos without it
        let (c, ids) = library(&[&["x>y", "y<z"], &["beach"]]);
        let text = entered_text(&chips(&c, &ids[..1]));
        assert_eq!(text, "\"x>y\", \"y<z\"");
        let other = chips(&c, &ids[1..]);
        assert_eq!(entered(&c, &other, &format!("beach, {text}")), Ok(edit(&["x>y", "y<z"], &[])), "read as written in another selection");
    }
}
