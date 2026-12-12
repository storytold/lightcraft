//! The Keyword List (Lightroom Classic's Keyword List panel), in the right panel's Keywords: every
//! keyword of the library, those without photos too, as a tree with photo counts. A tick box per
//! keyword gives it to the selected photos or takes it away; the arrow shows the photos with it.

use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::access::SetPosition;
use craft::ui::runtime::focus::focused_rec;
use craft::ui::text::TextField;
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::keywords::{KeywordInfo, KeywordNode, same};
use lightcraft_catalog::{Catalog, PhotoId};
use serde_json::json;

use crate::LightcraftApp;
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;

mod controls;
use controls::Face;

/// Rows are this tall; each level is indented this much.
const ROW_H: f32 = 24.0;
const INDENT: f32 = 14.0;

/// The Keyword List section: a filter box, then the rows.
/// Where the filter's text is kept, from one frame to the next.
const FILTER: &str = "keyword-list-filter";

/// The widget names of a Keyword List row's controls, each followed by the keyword's path.
const ROW_PARTS: [&str; 4] = ["keywordRow:", "keywordRowToggle:", "keywordCheck:", "keywordShow:"];

/// `ui.revealWidget` on a Keyword List row (`keywordRow:<path>` or one of its controls): the levels
/// above the keyword open, and the list scrolls to its row next frame. Only the rows near the view
/// are built, so a script reveals a far row before it clicks or hovers it. Refused, saying why, when
/// the list isn't shown, there is no such keyword, or the filter leaves it out.
pub(crate) fn reveal(app: &mut LightcraftApp, ctx: &egui::Context, id: &str) -> Result<(), String> {
    let Some(path) = ROW_PARTS.iter().find_map(|part| id.strip_prefix(part)) else {
        return Err(format!(
            "ui.revealWidget: `{id}` is not a Keyword List row ({}<keyword>): only those are revealed",
            ROW_PARTS.join("<keyword>, ")
        ));
    };
    if app.ui.right != crate::state::RightPanel::Keywords || app.ui.section_folded("keywordList") {
        return Err("ui.revealWidget: the Keyword List isn't shown (ui.set {\"right\": \"keywords\"}, and its title unfolded)".into());
    }
    let flat = app.caches.keyword_flat(&app.session.catalog);
    let Some(place) = flat.place(path) else { return Err(format!("ui.revealWidget: there is no keyword `{path}`")) };
    let filter: String = ctx.data(|d| d.get_temp(egui::Id::unique(FILTER))).unwrap_or_default();
    if filter.trim().is_empty() {
        // the levels above it open, as a person would open them to get to it
        let levels: Vec<&str> = flat.path(place).split('|').collect();
        for n in 1..levels.len() {
            let above = levels.get(..n).map(|l| l.join("|").to_lowercase()).unwrap_or_default();
            if !app.ui.keyword_list_open.iter().any(|o| same(o, &above)) {
                app.ui.keyword_list_open.push(above);
            }
        }
    } else {
        let (_, rows) = app.caches.keyword_rows(&app.session.catalog, &filter, &app.ui.keyword_list_open);
        if rows.binary_search_by_key(&place, |s| s.at as usize).is_err() {
            return Err(format!("ui.revealWidget: `{path}` is not in the Keyword List: its filter `{}` leaves it out", filter.trim()));
        }
    }
    app.ui.keyword_list_reveal = Some(path.to_string());
    Ok(())
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    crate::widgets::divider(ui);
    // the title, where a dragged keyword goes back to the top level
    let (_, title) = ui.allocate_space(vec2(ui.available_width(), 46.0));
    // (the framework target is the title's pointer and keyboard sensing; the fold title paints over it)
    let title_resp = crate::panels::detail::host::target(
        ui,
        "keyword-list-title",
        title,
        crate::panels::detail::host::Target::new(crate::i18n::tr("Keyword List")),
    )
    .response;
    register(ui, "keywordList:topLevel", title);
    let dragging = app.ui.dragging_keyword.clone();
    let (pointer, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
    let over_title = shown_under(ui, title, pointer);
    if dragging.is_some() && over_title {
        ui.painter().rect_stroke(title.shrink2(vec2(16.0, 6.0)), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    }
    // (it folds the list shut; while a keyword is dragged it says where the drop goes)
    let heading = if dragging.is_some() { crate::i18n::tr("Drop here for the top level") } else { crate::i18n::tr("Keyword List") };
    let open = super::right::fold_title(app, ui, "keywordList", title, &title_resp, heading);
    if released
        && over_title
        && let Some(k) = dragging.clone()
    {
        drop_keyword(app, ui.ctx(), &k, None);
    }
    if !open {
        return;
    }
    let fid = egui::Id::unique(FILTER);
    let mut filter: String = ui.data(|d| d.get_temp(fid)).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        // The field and its real neighboring actions share the SDK's focus ownership.
        // Porting the filter alone strands Tab in the SDK before the native +.
        let width = ui.available_width() - 82.0;
        live_filter(ui, &mut filter, width);
        // + creates a keyword (inside the picked one), − deletes the picked one.
        if header_action(ui, "keywordList:create", "+", "Create Keyword Tag", true) {
            app.ui.dialog = Some(create_dialog(app));
        }
        let picked = app.ui.keyword_list_selected.clone().filter(|k| app.caches.keyword_flat(&app.session.catalog).has(k));
        if header_action(ui, "keywordList:delete", "−", "Delete Keyword", picked.is_some())
            && let Some(k) = picked
        {
            app.ui.dialog = Some(delete_dialog(app, &k));
        }
    });
    ui.data_mut(|d| d.insert_temp(fid, filter.clone()));
    ui.add_space(6.0);
    let (flat, rows) = app.caches.keyword_rows(&app.session.catalog, &filter, &app.ui.keyword_list_open);
    if rows.is_empty() {
        let none = if filter.trim().is_empty() { "No keywords yet" } else { "No keywords match" };
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            ui.label(egui::RichText::new(crate::i18n::tr(none)).color(t.text_dim));
        });
    }
    let selection = app.session.selected();
    let ticks = app.caches.keyword_ticks(&app.session.catalog, &selection);
    // Only the rows in view (and one either side) are laid out, drawn and listed; the others keep
    // their room, so the panel scrolls as far as before. A library's vocabulary can run to
    // 200 000 keywords, and building every row each frame took seconds (issue #4353).
    let pitch = ROW_H + ui.spacing().item_spacing.y;
    let top = ui.cursor().top();
    let (first, end) = crate::widgets::visible_rows(top, pitch, rows.len(), ui.clip_rect().expand2(vec2(0.0, pitch)));
    // A row out of view is built still while it has keyboard focus (with the rows either side, where
    // Tab and Shift+Tab go next) or its menu open: a control that isn't built loses its focus, and
    // its menu closes.
    let held = Held::get(ui.ctx());
    // (rows are in the keywords' order: a binary search finds a keyword's row)
    let at = |path: &str| flat.place(path).and_then(|p| rows.binary_search_by_key(&p, |s| s.at as usize).ok());
    let mut built: Vec<usize> = (first..end).collect();
    if let Some(i) = held.focus.as_ref().and_then(|(_, path)| at(path)) {
        built.extend([i.saturating_sub(1), i, i + 1].into_iter().filter(|&i| i < rows.len()));
    }
    built.extend(held.menu.as_deref().and_then(at));
    // A row a script asked to see (`ui.revealWidget`): scrolled to at once and drawn again, so the
    // next request finds it built and in view.
    let reveal = if measuring(ui) { None } else { app.ui.keyword_list_reveal.take() };
    if let Some(i) = reveal.as_deref().and_then(at) {
        let rect = Rect::from_min_size(pos2(ui.max_rect().left(), top + i as f32 * pitch), vec2(ui.available_width(), ROW_H));
        ui.scroll_to_rect_animation(rect, Some(egui::Align::Center), egui::style::ScrollAnimation::none());
        ui.ctx().request_discard("a script revealed a Keyword List row");
        built.push(i);
    }
    built.sort_unstable();
    built.dedup();
    let mut next = Held { focus: None, menu: None, focused: focused_rec(ui.ctx()).map(|rec| rec.stop.id) };
    let (default_parent, shortcuts) = app.caches.keyword_marks(&app.session.catalog);
    let list = List {
        selection: &selection,
        ticks: &ticks,
        can_fold: filter.trim().is_empty(),
        last: &held,
        default_parent: default_parent.as_deref(),
        shortcuts: &*shortcuts,
    };
    let mut after = 0;
    for i in built {
        let Some(r) = rows.get(i).and_then(|&s| flat.row(s)) else { continue };
        if i > after {
            ui.add_space((i - after) as f32 * pitch);
        }
        let place = SetPosition::new(i).of(rows.len());
        row(app, ui, &r, place, &list, &mut next);
        after = i + 1;
    }
    if after < rows.len() {
        ui.add_space((rows.len() - after) as f32 * pitch);
    }
    if !measuring(ui) {
        next.put(ui.ctx());
    }
    ui.add_space(12.0);
}

/// What keeps a Keyword List row built while it is out of view, from one pass to the next: the
/// keyword whose control has keyboard focus (with that control's id), and the keyword whose menu is
/// open.
#[derive(Clone, Debug, Default)]
struct Held {
    focus: Option<(egui::Id, String)>,
    menu: Option<String>,
    /// The focus stop when the pass began: a row's control that has it newly is scrolled into view.
    focused: Option<egui::Id>,
}

/// What every row of the list shares in a pass.
#[derive(Clone, Copy)]
struct List<'a> {
    selection: &'a [PhotoId],
    ticks: &'a Ticks,
    /// The triangle opens and closes the level (not while a filter opens it).
    can_fold: bool,
    /// What kept rows built last pass.
    last: &'a Held,
    /// Library-wide default parent (`Put New Keywords Inside This Keyword`), if set.
    default_parent: Option<&'a str>,
    /// Cleaned, lowercased paths of keywords in the keyword shortcut (`⇧K`).
    shortcuts: &'a std::collections::HashSet<String>,
}

impl Held {
    fn key() -> egui::Id {
        egui::Id::unique("keyword-list-held")
    }

    /// What the last pass kept. The focused row is built once more even when the focus has moved
    /// on: Tab from a row to its own arrow moves the focus before the list is laid out, and the
    /// arrow has to be built to keep it. A row that no longer has the focus is not kept after that.
    fn get(ctx: &egui::Context) -> Held {
        ctx.data(|d| d.get_temp(Self::key())).unwrap_or_default()
    }

    fn put(self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(Self::key(), self));
    }
}

/// Only caller visibility lifetime is remembered here. The SDK owns editing, selection,
/// clipboard, IME and traversal; the filter is still the caller's temporary UI value.
#[derive(Clone, Default)]
struct FilterLifetime {
    pass: Option<u64>,
    epoch: u64,
}

fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn live_filter(ui: &mut egui::Ui, filter: &mut String, width: f32) {
    const WIDGET: &str = "field:keywordFilter";
    let key = crate::text_field::id(WIDGET).with("sdk-live-filter");
    let pass = ui.ctx().cumulative_pass_nr();
    let mut lifetime: FilterLifetime = ui.data(|data| data.get_temp(key)).unwrap_or_default();
    // As on the native path, a hidden panel keeps its filter, not an abandoned edit.
    if lifetime.pass.is_some_and(|last| last != pass && last.checked_add(1) != Some(pass)) {
        lifetime.epoch = lifetime.epoch.wrapping_add(1);
    }
    let field = key.with(lifetime.epoch);
    let width = width.min(ui.available_width()).max(1.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
    let label = crate::i18n::tr("Filter Keywords");
    let enabled = ui.is_enabled();
    // the inspect record only matters while the field can show its context menu: under the pointer or
    // focused (a right-click focuses the field, so the menu stays recorded once the pointer leaves)
    let menuable = ui.rect_contains_pointer(rect) || ui.memory(|m| m.has_focus(field));
    let (shown, record) = if menuable {
        craft::ui::runtime::inspect::record(ui, field.with("inspect"), |ui| {
            TextField::new(label, Bind::bound(filter)).id(field).enabled(enabled).placeholder(label).limit(None).submits().show_at(ui, rect)
        })
    } else {
        (TextField::new(label, Bind::bound(filter)).id(field).enabled(enabled).placeholder(label).limit(None).submits().show_at(ui, rect), None)
    };
    if measuring(ui) {
        return;
    }
    // Name the SDK's actual menu hit owners, never hover-only stand-ins over a popup.
    if let Some(record) = record.as_deref() {
        for element in &record.elements {
            if element.component != "MenuItem" {
                continue;
            }
            let name = element.facts.as_ref().and_then(|facts| facts.name.as_deref());
            let action = [("Cut", "cut"), ("Copy", "copy"), ("Paste", "paste"), ("Select All", "selectAll")]
                .into_iter()
                .find(|(label, _)| name == Some(crate::i18n::tr(label)));
            if let Some((_, action)) = action
                && let Some(response) = ui.ctx().read_response(element.id)
            {
                crate::widgets::register_response(format!("{WIDGET}:{action}"), response.rect, &response);
            }
        }
    }
    if shown.response.interact_rect.is_positive() {
        crate::widgets::register_response(WIDGET, rect, &shown.response);
    } else {
        crate::widgets::register_geometry(ui.ctx(), WIDGET, rect);
    }
    // SDK Enter commits but stays focused; the caller's single-line field ends editing.
    if (shown.submitted || shown.escaped)
        && let Some(focused) = focused_rec(ui.ctx()).filter(|rec| rec.stop.id == field)
    {
        ui.memory_mut(|memory| memory.surrender_focus(focused.stop.root));
    }
    lifetime.pass = Some(pass);
    ui.data_mut(|data| data.insert_temp(key, lifetime));
}

/// A genuine SDK button: keyboard and pointer activation take the same caller action.
fn header_action(ui: &mut egui::Ui, widget: &str, face: &'static str, label: &'static str, enabled: bool) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
    // (the glyph is LightCraft's own + or −: a text face does not fit the 24-point button and is cut to dots)
    let icon = if face == "+" { crate::icons::Icon::Plus } else { crate::icons::Icon::Minus };
    let glyph = crate::panels::detail::host::IconGlyph(icon);
    let shown = IconButton::new(IconSpec::glyph(&glyph))
        .id(egui::Id::unique(widget))
        .label(crate::i18n::tr(label).to_owned())
        .enabled(enabled && ui.is_enabled())
        .show_at(ui, rect);
    if measuring(ui) {
        return false;
    }
    crate::widgets::register_response(widget, rect, &shown.response);
    let _ = shown.response.clone().on_hover_text(crate::i18n::tr(label));
    shown.clicked()
}

/// After the keyword `from` became `to` (renamed, moved or merged), the list's pick and open
/// levels follow it, and the levels containing it open so that it stays in sight.
pub(crate) fn follow(app: &mut LightcraftApp, from: &str, to: &str) {
    use lightcraft_catalog::keywords::{is_under, reparent};
    let to = app.session.catalog.keyword_path(to).unwrap_or_else(|| to.to_string());
    if let Some(k) = app.ui.keyword_list_selected.clone()
        && is_under(&k, from)
    {
        app.ui.keyword_list_selected = Some(reparent(&k, from, &to));
    }
    for o in &mut app.ui.keyword_list_open {
        if is_under(o, from) {
            *o = reparent(o, from, &to).to_lowercase();
        }
    }
    let levels: Vec<&str> = to.split('|').collect();
    for n in 1..levels.len() {
        let parent = levels.get(..n).map(|l| l.join("|").to_lowercase()).unwrap_or_default();
        if !app.ui.keyword_list_open.iter().any(|o| same(o, &parent)) {
            app.ui.keyword_list_open.push(parent);
        }
    }
}

/// The pointer is on the part of `rect` that is shown: inside it and inside the panel's visible
/// (scrolled) area, so a drop never lands on a row or title hidden under the top bar.
fn shown_under(ui: &egui::Ui, rect: Rect, pointer: Option<egui::Pos2>) -> bool {
    crate::docking::drop_target(ui, rect, pointer)
}

/// What the dragged keyword's label says this frame instead of its name (a row refusing it sets it).
const KEYWORD_HINT: &str = "drag-keyword-hint";

/// A keyword being dragged, each frame (after the panels, which take the drop): its name follows
/// the pointer, and the drag ends with the button's release wherever it is (the list may be gone
/// by then). Esc ends it earlier in the frame (`LightcraftApp::end_drags`).
pub fn drag_feedback(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(keyword) = app.ui.dragging_keyword.clone() else { return };
    let (released, down, at) = ctx.input(|i| (i.pointer.any_released(), i.pointer.any_down(), i.pointer.latest_pos()));
    if released || !down {
        app.ui.dragging_keyword = None;
        return;
    }
    let Some(at) = at else { return };
    let t = Tokens::get(ctx);
    // (a row that refuses it has set the not-allowed cursor this frame: it stays)
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::NotAllowed {
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    let frame = ctx.cumulative_frame_nr();
    let hint = ctx.data(|d| d.get_temp::<(u64, String)>(egui::Id::unique(KEYWORD_HINT))).filter(|(f, _)| *f == frame).map(|(_, text)| text);
    let name = hint.unwrap_or_else(|| drag_leaf(&keyword));
    egui::Area::new(egui::Id::unique("drag-keyword")).order(egui::Order::Tooltip).interactable(false).fixed_pos(at + vec2(14.0, 10.0)).show(
        ctx,
        |ui| {
            egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
                ui.label(egui::RichText::new(name).color(Color32::WHITE).font(t.semibold(12.0)));
            });
        },
    );
}

/// Drop the dragged `keyword` inside `parent` (`None`: the top level). Where one of its name is
/// already, ask before merging the two; where it is already, nothing happens.
fn drop_keyword(app: &mut LightcraftApp, ctx: &egui::Context, keyword: &str, parent: Option<&str>) {
    app.ui.dragging_keyword = None;
    let cat = &app.session.catalog;
    let leaf = keyword.rsplit('|').next().unwrap_or(keyword);
    let parent = parent.map(|p| cat.keyword_path(p).unwrap_or_else(|| p.to_string()));
    if parent.as_deref().is_some_and(|p| lightcraft_catalog::keywords::is_under(p, keyword)) {
        return;
    }
    let to = parent.as_deref().map_or_else(|| leaf.to_string(), |p| format!("{p}|{leaf}"));
    if same(&to, keyword) {
        return;
    }
    if cat.has_keyword(&to) {
        app.ui.dialog = Some(Dialog::MoveKeyword { keyword: keyword.to_string(), parent });
        return;
    }
    match app.run("keyword.move", json!({"keyword": keyword, "parent": parent})) {
        Ok(_) => follow(app, keyword, &to),
        Err(e) => app.toast(ctx, e),
    }
}

/// The name a dragged keyword's label shows: its last level, on one line.
fn drag_leaf(keyword: &str) -> String {
    spoken_path(keyword.rsplit('|').next().unwrap_or(keyword))
}

/// A keyword's path as it is read out: on one line, as its name is painted.
fn spoken_path(path: &str) -> String {
    lightcraft_catalog::keywords::one_line(path).into_owned()
}

/// A keyword's path as its row's hover text shows it: on one line, levels joined by ›.
fn hover_path(path: &str) -> String {
    spoken_path(path).replace('|', " › ")
}

/// The Create Keyword Tag dialog's "Put inside …" tick box: the parent keyword on one line, levels joined by ›.
pub(crate) fn put_inside_label(parent: &str) -> String {
    crate::i18n::tr_format!("Put inside “{parent}”", parent = hover_path(parent))
}

/// One keyword's row: the triangle, the tick box, the name, the count, and on hover the arrow.
/// `can_fold`: the triangle opens and closes the level (not while a filter opens it).
/// `place`: its place in the list, which screen readers say. `next`: what keeps rows built next pass.
fn row(app: &mut LightcraftApp, ui: &mut egui::Ui, r: &Row, place: SetPosition, list: &List, next: &mut Held) {
    let List { selection, ticks, can_fold, last, default_parent, shortcuts } = *list;
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let picked = app.ui.keyword_list_selected.as_deref().is_some_and(|k| same(k, r.path));
    let visible_path = spoken_path(r.path);
    let place = place.level(r.depth + 1);
    let resp = controls::show(ui, &format!("keywordRow:{}", r.path), rect, Face::Row { selected: picked, place }, visible_path.clone(), true, t);
    if measuring(ui) {
        return;
    }
    // a control of the row with keyboard focus keeps the row built; newly focused by the keyboard,
    // it is scrolled into view, so Tab builds the row after it (a click focuses a control already
    // under the pointer: scrolling then would move the list under it before a second click)
    let mut note = |response: &egui::Response| {
        if next.focused == Some(response.id) {
            next.focus = Some((response.id, r.path.to_string()));
            let walked = super::scroll_focus::walked(&response.ctx) && !response.ctx.input(|i| i.pointer.any_pressed() || i.pointer.any_down());
            if last.focused != Some(response.id) && walked {
                response.scroll_to_me(None);
            }
        }
    };
    note(&resp);
    if resp.drag_started() {
        app.ui.dragging_keyword = Some(r.path.to_string());
    }
    // SDK consumes Escape when it cancels its captured row press. Retire this caller's
    // drag from the genuine owner's cancellation, not by rereading a consumed key.
    if resp.cancelled && app.ui.dragging_keyword.as_deref().is_some_and(|path| same(path, r.path)) {
        app.ui.dragging_keyword = None;
    }
    if app.ui.dragging_keyword.is_some() || app.ui.dragging_photos.is_some() {
        drop_target(app, ui, rect, r.path);
    }
    let inner = Rect::from_min_max(rect.min + vec2(16.0, 0.0), rect.max - vec2(16.0, 0.0));
    let x = inner.left() + 4.0 + r.depth as f32 * INDENT;
    let cy = rect.center().y;
    // the triangle
    if r.has_children {
        let c = pos2(x + 6.0, cy);
        let tri = Rect::from_center_size(c, vec2(16.0, 16.0));
        let tr = controls::show(
            ui,
            &format!("keywordRowToggle:{}", r.path),
            tri,
            Face::Disclosure { open: r.open, can_fold },
            super::left::disclosure_name(r.open, r.name),
            true,
            t,
        );
        note(&tr);
        if tr.clicked() && can_fold {
            let key = r.path.to_lowercase();
            if r.open {
                app.ui.keyword_list_open.retain(|o| !same(o, &key));
            } else {
                app.ui.keyword_list_open.push(key);
            }
        }
    }
    // the tick box: does the selection have it?
    let state = ticks.tick(r.path);
    let inside = ticks.inside(r.path);
    let boxr = Rect::from_center_size(pos2(x + 22.0, cy), vec2(13.0, 13.0));
    let on = !selection.is_empty();
    // The actual SDK tick owns CLICK|DRAG|FOCUS when enabled, so moving a press
    // on it cannot become a drag on the row underneath. No photo selection: no stop.
    let tb = controls::show(
        ui,
        &format!("keywordCheck:{}", r.path),
        boxr.expand(3.0),
        Face::Check { state, inside: !inside.is_empty(), on },
        format!("{} {}", crate::i18n::tr("Keyword"), visible_path),
        on,
        t,
    );
    note(&tb);
    if state == Tick::No && !inside.is_empty() {
        let dot = Rect::from_center_size(boxr.center(), vec2(5.0, 5.0));
        crate::widgets::register_geometry(ui.ctx(), format!("keywordInside:{}", r.path), dot);
    }
    // Keep published visual geometry separate from the larger real tick hit area.
    // register_response uses the visual rect for automation and the actual owner's hit.
    // (with nothing selected it does nothing, and says nothing)
    let tb = if on && tb.hovered() {
        let does = crate::i18n::tr(match state {
            Tick::All => "Remove from Selected Photos",
            _ => "Add to Selected Photos",
        });
        // what is inside comes first: it is what the box shows
        match inside_said(inside) {
            Some(said) => tb.on_hover_text(format!("{said}\n{does}")),
            None => tb.on_hover_text(does),
        }
    } else {
        tb
    };
    if tb.clicked() {
        let key = if state == Tick::All { "removeKeywords" } else { "addKeywords" };
        let _ = app.run("photo.setMeta", json!({key: [r.path]}));
    }
    // the count, then the arrow left of it (shown on hover)
    let count = ui.painter().layout_no_wrap(r.count.to_string(), t.font(12.0), t.text_dim);
    let count_rect = Rect::from_min_size(pos2(inner.right() - 6.0 - count.size().x, cy - count.size().y / 2.0), count.size());
    crate::widgets::register_geometry(ui.ctx(), format!("keywordCount:{}", r.path), count_rect);
    ui.painter().galley(count_rect.min, count, t.text_dim);
    let arrow = Rect::from_center_size(pos2(count_rect.left() - 12.0, cy), vec2(16.0, 16.0));
    let ar = controls::show(
        ui,
        &format!("keywordShow:{}", r.path),
        arrow,
        Face::Arrow { revealed: resp.hovered() },
        crate::i18n::tr("Show photos").to_owned(),
        true,
        t,
    );
    note(&ar);
    let ar = if ar.hovered() { ar.on_hover_text(crate::i18n::tr("Show Photos with Keyword")) } else { ar };
    if ar.clicked() {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": r.path}));
    }
    // the name, cut short before the arrow, leaving room for the dot and the + that follow it
    let is_default = default_parent.is_some_and(|k| same(k, r.path));
    let in_shortcut = !shortcuts.is_empty() && shortcuts.contains(&lightcraft_catalog::keywords::clean(r.path).to_lowercase());
    let font = t.font(13.0);
    let color = if picked { t.text } else { t.text_label };
    let measure = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), color).size().x;
    let marks = if is_default { 10.0 } else { 0.0 } + if in_shortcut { 5.0 + measure("+") } else { 0.0 };
    let room = (arrow.left() - 4.0 - (x + 34.0) - marks).max(0.0);
    let flat = lightcraft_catalog::keywords::one_line(r.name);
    // one shaping per row: lay the name out once and paint the galley, eliding only when it does not fit
    let mut galley = ui.painter().layout_no_wrap(flat.to_string(), font.clone(), color);
    if galley.size().x > room {
        galley = ui.painter().layout_no_wrap(crate::widgets::elide_head(&flat, room, &measure), font.clone(), color);
    }
    let label = Rect::from_min_size(pos2(x + 34.0, cy - galley.size().y * 0.5), galley.size());
    ui.painter().galley(label.min, galley, color);
    // where new keywords go (Put New Keywords Inside This Keyword): a dot after the name
    let mut after = label.right();
    if is_default {
        let dot = Rect::from_center_size(pos2(label.right() + 7.0, cy), vec2(6.0, 6.0));
        ui.painter().circle_filled(dot.center(), 3.0, t.accent);
        crate::widgets::register_geometry(ui.ctx(), format!("keywordDefault:{}", r.path), dot);
        after = dot.right();
    }
    // part of the keyword shortcut (⇧K adds it): a + after the name
    if in_shortcut {
        let plus = Rect::from_min_size(pos2(after + 5.0, cy - 8.0), vec2(measure("+"), 16.0));
        // (a label that only shows its tooltip: the framework target draws nothing, the "+" is painted above)
        ui.painter().text(plus.left_center(), Align2::LEFT_CENTER, "+", font.clone(), t.accent);
        crate::panels::detail::host::target(
            ui,
            ("keyword-list-shortcut", r.path.to_lowercase()),
            plus,
            crate::panels::detail::host::Target::new(crate::i18n::tr("Part of the keyword shortcut"))
                .tooltip(crate::i18n::tr("Part of the keyword shortcut"))
                .hover_only(),
        );
        crate::widgets::register_geometry(ui.ctx(), format!("keywordShortcut:{}", r.path), plus);
    }
    let resp = if resp.hovered() { resp.on_hover_text(hover_path(r.path)) } else { resp };
    if resp.clicked() {
        app.ui.keyword_list_selected = Some(r.path.to_string());
    }
    if resp.double_clicked() {
        app.ui.dialog = Some(edit_dialog(app, r.path));
    }
    if !crate::widgets::carrying(ui.ctx())
        && (resp.hovered() || resp.response.has_focus() || resp.secondary_clicked() || picked || last.menu.as_deref().is_some_and(|m| same(m, r.path)))
    {
        Menu::context(r.path.to_string(), &resp.response).id_salt(("keyword-context", r.path)).show(ui, |ui, _| {
            // (its menu open, the row is built next pass too, out of view or not)
            next.menu = Some(r.path.to_string());
            menu(app, ui, r.path, selection);
        });
    }
}

/// How many of the keywords inside one are named before the rest are counted.
const INSIDE_NAMED: usize = 4;

/// "Inside: Rome, Venice": the applied keywords inside a keyword, the first few by name.
fn inside_said(inside: &[String]) -> Option<String> {
    let named = inside.iter().take(INSIDE_NAMED).map(|name| spoken_path(name)).collect::<Vec<_>>().join(", ");
    let more = inside.len().saturating_sub(INSIDE_NAMED);
    let names = if more > 0 { format!("{named} {}", crate::i18n::tr_format!("+{n} more", n = more)) } else { named };
    (!inside.is_empty()).then(|| crate::i18n::tr_format!("Inside: {names}", names = names))
}

/// A row while a keyword or photos are dragged: outlined under the pointer when the drop would
/// do something (a keyword never goes inside itself), and a release there does it: nests the
/// keyword inside this one, or gives this keyword to the photos.
fn drop_target(app: &mut LightcraftApp, ui: &mut egui::Ui, rect: Rect, path: &str) {
    // a dragged keyword drops on any button's release (it began with any button); photos only on the primary's
    let (pointer, released) =
        ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_released() || (app.ui.dragging_keyword.is_some() && i.pointer.any_released())));
    if !shown_under(ui, rect, pointer) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let outline = |ui: &egui::Ui| {
        ui.painter().rect_stroke(rect.shrink2(vec2(16.0, 1.0)), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    };
    if let Some(k) = app.ui.dragging_keyword.clone() {
        if lightcraft_catalog::keywords::is_under(path, &k) {
            // never inside itself or what is inside it: the not-allowed cursor, and the dragged
            // label says why; a release does nothing
            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.insert_temp(egui::Id::unique(KEYWORD_HINT), (frame, crate::i18n::tr("Can't go inside itself").to_string())));
            return;
        }
        outline(ui);
        if released {
            drop_keyword(app, ui.ctx(), &k, Some(path));
        }
    } else if let Some(ids) = app.ui.dragging_photos.clone() {
        drop_photos_on_keyword(app, ui, &ids, path, &outline);
    }
}

/// Photos dragged over the keyword row `path`: only the photos that don't have it get it. `outline`
/// marks the row when a release would give it to some.
fn drop_photos_on_keyword(app: &mut LightcraftApp, ui: &mut egui::Ui, ids: &[u64], path: &str, outline: &dyn Fn(&egui::Ui)) {
    // (photos drop on the primary's release only, like the album and folder rows)
    let released = ui.input(|i| i.pointer.primary_released());
    let lacking = |id: &u64| {
        app.session.catalog.photo(PhotoId(*id)).is_some_and(|p| !p.meta.keywords.iter().any(|k| same(&lightcraft_catalog::keywords::clean(k), path)))
    };
    let n = ids.iter().filter(|id| lacking(id)).count();
    if n == 0 {
        super::grid::drag_hint(ui.ctx(), crate::i18n::tr("Already on these photos").to_string());
        if released {
            app.ui.dragging_photos = None;
        }
        return;
    }
    let keyword = hover_path(path);
    super::grid::drag_hint(
        ui.ctx(),
        crate::i18n::tr_format!("Add “{keyword}” to {n} photo{}", if n == 1 { "" } else { "s" }, keyword = keyword, n = n),
    );
    outline(ui);
    if released {
        app.ui.dragging_photos = None;
        give_keyword(app, ui.ctx(), ids, path, n);
    }
}

/// Gives the keyword `path` to the dragged photos and toasts how many (`n`) lacked it.
fn give_keyword(app: &mut LightcraftApp, ctx: &egui::Context, ids: &[u64], path: &str, n: usize) {
    let keyword = hover_path(path);
    match app.run("photo.setMeta", json!({"ids": ids, "addKeywords": [path]})) {
        Ok(_) => app.toast(ctx, crate::i18n::tr_format!("Added “{keyword}” to {n} photo{}", if n == 1 { "" } else { "s" }, keyword = keyword, n = n)),
        Err(e) => app.toast(ctx, e),
    }
}

/// A keyword's context menu.
fn menu(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str, selection: &[PhotoId]) {
    let name = hover_path(path);
    let item = |ui: &mut egui::Ui, id: &str, label: &str, enabled: bool| {
        let shown = MenuItem::new(label.to_owned()).id_salt(("keyword-menu", path, id)).enabled(enabled).show(ui);
        if !measuring(ui) {
            crate::widgets::register_response(format!("keywordMenu:{id}"), shown.response.rect, &shown.response);
        }
        !measuring(ui) && shown.ran
    };
    if item(ui, "create", &crate::i18n::tr_format!("Create Keyword Tag Inside “{name}”…", name = name), true) {
        let mut d = create_dialog(app);
        if let Dialog::KeywordTag { parent, inside, .. } = &mut d {
            *parent = Some(path.to_string());
            *inside = true;
        }
        app.ui.dialog = Some(d);
    }
    if item(ui, "edit", crate::i18n::tr("Edit Keyword Tag…"), true) {
        app.ui.dialog = Some(edit_dialog(app, path));
    }
    let is_default = app.session.catalog.default_keyword_parent().as_deref().is_some_and(|k| same(k, path));
    let label = format!("{}{}", if is_default { "✓ " } else { "" }, crate::i18n::tr("Put New Keywords Inside This Keyword"));
    if item(ui, "defaultParent", &label, true) {
        let _ = app.run("keyword.setDefaultParent", json!({"keyword": if is_default { serde_json::Value::Null } else { json!(path) }}));
    }
    // the keyword shortcut becomes this keyword alone
    if item(ui, "useAsShortcut", crate::i18n::tr("Use This as Keyword Shortcut"), true) {
        let _ = app.run("keyword.setShortcut", json!({"keywords": [path]}));
    }
    ui.separator();
    let some = !selection.is_empty();
    if item(ui, "add", crate::i18n::tr("Add to Selected Photos"), some) {
        let _ = app.run("photo.setMeta", json!({"addKeywords": [path]}));
    }
    if item(ui, "remove", crate::i18n::tr("Remove from Selected Photos"), some) {
        let _ = app.run("photo.setMeta", json!({"removeKeywords": [path]}));
    }
    if item(ui, "show", crate::i18n::tr("Show Photos with Keyword"), true) {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": path}));
    }
    ui.separator();
    if item(ui, "purge", crate::i18n::tr("Purge Unused Keywords"), true) {
        let _ = app.run("keyword.purgeUnused", json!({}));
    }
    if item(ui, "delete", crate::i18n::tr("Delete Keyword…"), true) {
        app.ui.dialog = Some(delete_dialog(app, path));
    }
}

/// Create Keyword Tag: inside the keyword picked in the list, else the default parent.
pub(crate) fn create_dialog(app: &LightcraftApp) -> Dialog {
    let picked = app.ui.keyword_list_selected.clone().filter(|k| app.session.catalog.has_keyword(k));
    create_dialog_inside(app, picked)
}

/// Create Keyword Tag for a keyword inside `parent`, else inside the default parent (Put New
/// Keywords Inside This Keyword), else at the top level.
pub(crate) fn create_dialog_inside(app: &LightcraftApp, parent: Option<String>) -> Dialog {
    let parent = parent.or_else(|| app.session.catalog.default_keyword_parent());
    let d = KeywordInfo::default();
    Dialog::KeywordTag {
        editing: None,
        name: String::new(),
        inside: parent.is_some(),
        parent,
        synonyms: String::new(),
        include_on_export: d.include_on_export,
        export_containing: d.export_containing,
        export_synonyms: d.export_synonyms,
        person: d.person,
        add_to_selected: false,
        reveal: false,
    }
}

/// Edit Keyword Tag for `path`, showing its name and attributes.
pub(crate) fn edit_dialog(app: &LightcraftApp, path: &str) -> Dialog {
    let path = app.session.catalog.keyword_path(path).unwrap_or_else(|| path.to_string());
    let info = app.session.catalog.keyword_info(&path).cloned().unwrap_or_default();
    Dialog::KeywordTag {
        name: path.rsplit('|').next().unwrap_or(&path).to_string(),
        editing: Some(path),
        parent: None,
        inside: false,
        synonyms: info.synonyms.join(", "),
        include_on_export: info.include_on_export,
        export_containing: info.export_containing,
        export_synonyms: info.export_synonyms,
        person: info.person,
        add_to_selected: false,
        reveal: false,
    }
}

/// Delete Keyword, saying how many photos have it.
pub(crate) fn delete_dialog(app: &LightcraftApp, path: &str) -> Dialog {
    let keyword = app.session.catalog.keyword_path(path).unwrap_or_else(|| path.to_string());
    let count = app
        .session
        .catalog
        .photos()
        .filter(|p| p.in_library() && p.meta.keywords.iter().any(|k| lightcraft_catalog::keywords::is_under(k, &keyword)))
        .count();
    Dialog::DeleteKeyword { keyword, count }
}

/// One row of the Keyword List as drawn, borrowing its names from [`Flat`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row<'a> {
    pub path: &'a str,
    pub name: &'a str,
    /// Levels below the top (0 = a top-level keyword).
    pub depth: usize,
    pub count: usize,
    pub has_children: bool,
    /// Its children are shown.
    pub open: bool,
}

/// A row of the list: its keyword's place in [`Flat`], and whether its children are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    at: u32,
    open: bool,
}

/// One keyword of [`Layout`].
#[derive(Debug)]
struct Node {
    path: String,
    name: String,
    /// Its name in lower case, which the filter looks in.
    lower: String,
    depth: usize,
    /// The place after it and every keyword inside it.
    end: usize,
}

/// Every keyword of the tree in the order the list shows it, every level, and where each is.
#[derive(Debug, Default)]
struct Layout {
    nodes: Vec<Node>,
    /// The place of each keyword, by its path in lower case.
    at: std::collections::HashMap<String, usize>,
}

/// The keyword tree laid out in the order the list shows it, with each keyword's photo count. A
/// vocabulary can run to 200 000 keywords: with this, the rows for a filter and the open levels take
/// one pass with no lower-casing, and a frame that changes neither takes none (issue #4353).
///
/// The layout is made again only when the keywords change. Rating or flagging a photo makes a new
/// keyword tree too (its counts can change): then the layout is kept and only the counts are read
/// ([`Flat::after`]).
#[derive(Debug, Default)]
pub(crate) struct Flat {
    layout: std::sync::Arc<Layout>,
    /// Photos with each keyword or one inside it, by place.
    counts: Vec<usize>,
}

impl Flat {
    #[cfg(test)]
    pub(crate) fn of(tree: &[KeywordNode]) -> Flat {
        Flat::after(None, tree)
    }

    /// `tree` laid out, keeping `last`'s layout when the tree has the same keywords in the same order.
    pub(crate) fn after(last: Option<&Flat>, tree: &[KeywordNode]) -> Flat {
        // (the same keywords: each one's path matches, place by place, and none is left over)
        fn read(nodes: &[KeywordNode], layout: &Layout, counts: &mut Vec<usize>) -> bool {
            nodes.iter().all(|n| {
                let same = layout.nodes.get(counts.len()).is_some_and(|m| m.path == n.path);
                counts.push(n.count);
                same && read(&n.children, layout, counts)
            })
        }
        if let Some(last) = last {
            let mut counts = Vec::with_capacity(last.counts.len());
            if read(tree, &last.layout, &mut counts) && counts.len() == last.layout.nodes.len() {
                return Flat { layout: last.layout.clone(), counts };
            }
        }
        fn add(nodes: &[KeywordNode], depth: usize, layout: &mut Layout, counts: &mut Vec<usize>) {
            for n in nodes {
                let at = layout.nodes.len();
                layout.at.insert(n.path.to_lowercase(), at);
                layout.nodes.push(Node { path: n.path.clone(), name: n.name.clone(), lower: n.name.to_lowercase(), depth, end: at + 1 });
                counts.push(n.count);
                add(&n.children, depth + 1, layout, counts);
                let end = layout.nodes.len();
                if let Some(node) = layout.nodes.get_mut(at) {
                    node.end = end;
                }
            }
        }
        let (mut layout, mut counts) = (Layout::default(), Vec::new());
        add(tree, 0, &mut layout, &mut counts);
        Flat { layout: std::sync::Arc::new(layout), counts }
    }

    /// Whether `other` has the same keywords in the same order, so the same rows (their counts aside).
    pub(crate) fn same_layout(&self, other: &Flat) -> bool {
        std::sync::Arc::ptr_eq(&self.layout, &other.layout)
    }

    /// The place of the keyword `path` (any case), when the library has it.
    fn place(&self, path: &str) -> Option<usize> {
        self.layout.at.get(&path.to_lowercase()).copied()
    }

    /// The path of the keyword at `place`, as the library spells it.
    fn path(&self, place: usize) -> &str {
        self.layout.nodes.get(place).map_or("", |n| n.path.as_str())
    }

    /// The library has the keyword `path` (any case).
    fn has(&self, path: &str) -> bool {
        self.place(path).is_some()
    }

    /// The rows to draw: the tree with its levels open as `open` says (by path, any case). With a
    /// `filter`, the keywords whose name contains it (any case) and the keywords containing them,
    /// opened so that they show.
    pub(crate) fn rows(&self, filter: &str, open: &[String]) -> Vec<Shown> {
        let filter = filter.trim().to_lowercase();
        // (a filter opens the levels itself: then `open` is not read)
        let open: std::collections::HashSet<usize> =
            if filter.is_empty() { open.iter().filter_map(|o| self.place(o)).collect() } else { Default::default() };
        // with a filter: how many keywords before each place match, so a keyword holds a match below
        // it when the count goes up between its first child and its end
        let mut matched = Vec::new();
        if !filter.is_empty() {
            matched.reserve(self.layout.nodes.len() + 1);
            matched.push(0usize);
            for n in &self.layout.nodes {
                matched.push(matched.last().copied().unwrap_or(0) + usize::from(n.lower.contains(&filter)));
            }
        }
        let below = |at: usize, end: usize| matched.get(end).zip(matched.get(at + 1)).is_some_and(|(e, s)| e > s);
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(n) = self.layout.nodes.get(at) {
            let is_open = if filter.is_empty() {
                open.contains(&at)
            } else {
                let below = below(at, n.end);
                // filtering: a match, or a keyword containing one, opened down to it
                if !below && !n.lower.contains(&filter) {
                    at = n.end;
                    continue;
                }
                below
            };
            out.push(Shown { at: at as u32, open: is_open });
            at = if is_open { at + 1 } else { n.end };
        }
        out
    }

    /// The row `s` as drawn.
    pub(crate) fn row(&self, s: Shown) -> Option<Row<'_>> {
        let at = s.at as usize;
        let n = self.layout.nodes.get(at)?;
        Some(Row {
            path: &n.path,
            name: &n.name,
            depth: n.depth,
            count: self.counts.get(at).copied().unwrap_or(0),
            has_children: n.end > at + 1,
            open: s.open,
        })
    }
}

/// Whether the selected photos have a keyword: the tick box's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// None of them (or nothing is selected).
    No,
    /// Some of them: the box shows a dash.
    Some,
    /// All of them.
    All,
}

/// How many of a selection's photos have each keyword itself, counted once per selection (and
/// library change) rather than per row and frame: a long list with thousands of photos selected
/// stays fast.
#[derive(Debug, Default)]
pub(crate) struct Ticks {
    photos: usize,
    /// Photos with it, by cleaned lower-case keyword.
    counts: std::collections::HashMap<String, usize>,
    /// The applied keywords inside each keyword (by cleaned lower-case keyword): their own names,
    /// in order, each once. What a folded keyword's box says of what it holds.
    inside: std::collections::HashMap<String, Vec<String>>,
}

impl Ticks {
    pub(crate) fn of(catalog: &Catalog, photos: &[PhotoId]) -> Ticks {
        let photos = super::keywording::distinct(catalog, photos);
        let mut counts: std::collections::HashMap<String, usize> = Default::default();
        // (each keyword as it was first written, to name it by)
        let mut shown: std::collections::HashMap<String, String> = Default::default();
        let mut seen = std::collections::HashSet::new();
        for p in &photos {
            seen.clear();
            for k in &p.meta.keywords {
                let clean = lightcraft_catalog::keywords::clean(k);
                let key = clean.to_lowercase();
                if seen.insert(key.clone()) {
                    *counts.entry(key.clone()).or_default() += 1;
                    shown.entry(key).or_insert(clean);
                }
            }
        }
        // every keyword above an applied one holds it: worked out here, once per selection, from the
        // keywords the selection has (not per row and frame)
        let mut inside: std::collections::HashMap<String, Vec<String>> = Default::default();
        let mut applied: Vec<(&String, &String)> = shown.iter().collect();
        applied.sort();
        for (key, as_written) in applied {
            let name = as_written.rsplit('|').next().unwrap_or(as_written);
            for (at, _) in key.match_indices('|') {
                let Some(above) = key.get(..at) else { continue };
                let names = inside.entry(above.to_string()).or_default();
                if !names.iter().any(|n| same(n, name)) {
                    names.push(name.to_string());
                }
            }
        }
        Ticks { photos: photos.len(), counts, inside }
    }

    /// The applied keywords inside `path` (their own names): what the selection has of the
    /// keywords below it, at any depth. Empty for a keyword with nothing applied inside.
    pub(crate) fn inside(&self, path: &str) -> &[String] {
        self.inside.get(&lightcraft_catalog::keywords::clean(path).to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// The tick box of `path`: a photo counts when it has the keyword itself (any case); one with
    /// only a keyword below it doesn't.
    pub(crate) fn tick(&self, path: &str) -> Tick {
        match self.counts.get(&lightcraft_catalog::keywords::clean(path).to_lowercase()).copied().unwrap_or(0) {
            0 => Tick::No,
            n if n >= self.photos => Tick::All,
            _ => Tick::Some,
        }
    }
}

/// The labels the Keyword List and its dialogs pass to `tr` through variables, out of reach of a
/// literal search: the translation gaps report (`i18n`) checks them.
#[cfg(test)]
pub(crate) const VARIABLE_LABELS: &[&str] = &[
    "Include on Export",
    "Export Containing Keywords",
    "Export Synonyms",
    "Person",
    "Merge Keywords",
    "No keywords yet",
    "No keywords match",
    "Add to Selected Photos",
    "Remove from Selected Photos",
    "Keywords",
    "& Containing",
    "Will Export",
    "No keywords are exported",
    "Add to All Selected Photos",
    "Set name",
    "Edit Set…",
    "Edit Keyword Set",
    "A keyword set needs a name",
    "Recent Keywords",
    "Keywords (⌥1–⌥9)",
    "Save as a new set",
    "Import Keywords…",
    "Export Keywords…",
];

#[cfg(test)]
mod tests {
    use lightcraft_catalog::{Op, Photo, Source};

    use super::*;

    /// A path holding line breaks (CR, LF, U+2028, U+2029) is read out and hovered on one line, as its
    /// name is painted (CodeRabbit on #2922).
    #[test]
    fn a_keyword_path_with_line_breaks_is_read_and_hovered_on_one_line() {
        let path = "Wedding|Bride\r\nGroom\u{2028}Guests\u{2029}Cake";
        let breaks = |s: &str| s.contains(['\r', '\n', '\u{2028}', '\u{2029}']);
        assert!(!breaks(&spoken_path(path)), "{:?}", spoken_path(path));
        assert!(!breaks(&hover_path(path)), "{:?}", hover_path(path));
        assert!(hover_path(path).starts_with("Wedding › Bride"), "{:?}", hover_path(path));
    }

    /// The dragged keyword's label and the tick box's "Inside: …" name keywords on one line too (CodeRabbit on
    /// #2922).
    #[test]
    fn a_dragged_keyword_and_the_keywords_inside_one_are_named_on_one_line() {
        let breaks = |s: &str| s.contains(['\r', '\n', '\u{2028}', '\u{2029}']);
        assert_eq!(drag_leaf("Wedding|Bride\nGroom"), "Bride Groom");
        let inside = inside_said(&["Rome\r\nCentre".to_string(), "Venice\u{2029}Lido".to_string()]).unwrap();
        assert!(!breaks(&inside), "{inside:?}");
        assert!(inside.contains("Rome Centre") && inside.contains("Venice Lido"), "{inside:?}");
    }

    /// The Create Keyword Tag dialog names a parent keyword holding line breaks on one line (CodeRabbit on #2922).
    #[test]
    fn the_put_inside_box_names_its_parent_on_one_line() {
        let label = put_inside_label("Wedding|Bride\r\nGroom\u{2028}Guests");
        assert!(!label.contains(['\r', '\n', '\u{2028}', '\u{2029}']), "{label:?}");
        assert!(label.contains("Wedding › Bride Groom"), "{label:?}");
    }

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

    /// The rows of `flat` for `filter` and the `open` levels, as drawn.
    fn rows<'a>(flat: &'a Flat, filter: &str, open: &[&str]) -> Vec<Row<'a>> {
        let open: Vec<String> = open.iter().map(|o| o.to_string()).collect();
        flat.rows(filter, &open).into_iter().filter_map(|s| flat.row(s)).collect()
    }

    fn shown(rows: &[Row]) -> Vec<(String, usize, usize)> {
        rows.iter().map(|r| (r.path.to_string(), r.depth, r.count)).collect()
    }

    /// The list shows the top level, and the keywords below a level once it is open.
    #[test]
    fn the_list_shows_the_levels_that_are_open() {
        let (c, _) = library(&[&["travel|Italy|Rome", "beach"], &["travel|Spain"]]);
        let tree = Flat::of(&c.keyword_tree());
        let closed = rows(&tree, "", &[]);
        assert_eq!(shown(&closed), [("beach".to_string(), 0, 1), ("travel".to_string(), 0, 2)]);
        assert!(closed[1].has_children && !closed[1].open && !closed[0].has_children);
        let open = rows(&tree, "", &["TRAVEL"]);
        assert_eq!(
            shown(&open),
            [("beach".to_string(), 0, 1), ("travel".to_string(), 0, 2), ("travel|Italy".to_string(), 1, 1), ("travel|Spain".to_string(), 1, 1)]
        );
    }

    /// Filtering shows the keywords whose name holds the text, whatever its case, with the keywords
    /// containing them opened down to them; keywords below a match aren't shown unless they match.
    #[test]
    fn filtering_shows_the_matches_with_their_parents() {
        let (c, _) = library(&[&["travel|Italy|Rome", "travel|Spain|Ronda", "beach"]]);
        let tree = Flat::of(&c.keyword_tree());
        let found = rows(&tree, "RO", &[]);
        assert_eq!(
            found.iter().map(|r| r.path).collect::<Vec<_>>(),
            ["travel", "travel|Italy", "travel|Italy|Rome", "travel|Spain", "travel|Spain|Ronda"]
        );
        assert!(found.iter().filter(|r| r.has_children).all(|r| r.open));
        assert_eq!(rows(&tree, "italy", &[]).iter().map(|r| r.path).collect::<Vec<_>>(), ["travel", "travel|Italy"]);
        assert!(rows(&tree, "lisbon", &[]).is_empty());
    }

    /// A new keyword tree with the same keywords (a photo's keywords or rating changed) keeps the
    /// layout and shows the new counts; one with another keyword is laid out again and shows it.
    #[test]
    fn a_new_tree_keeps_the_layout_while_the_keywords_stay_the_same() {
        let (mut c, _) = library(&[&["travel|Italy", "beach"]]);
        let first = Flat::of(&c.keyword_tree());
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, "b.jpg", "JPEG", 3, 2, "2026-01-01");
        p.meta.keywords = vec!["travel|Italy".into()];
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let second = Flat::after(Some(&first), &c.keyword_tree());
        assert!(second.same_layout(&first));
        let travel = |f: &Flat| rows(f, "", &["travel"]).iter().find(|r| r.path == "travel|Italy").map(|r| r.count);
        assert!(travel(&second) > travel(&first), "the counts are the new tree's: {:?} then {:?}", travel(&first), travel(&second));
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, "c.jpg", "JPEG", 3, 2, "2026-01-01");
        p.meta.keywords = vec!["travel|Spain".into()];
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let third = Flat::after(Some(&second), &c.keyword_tree());
        assert!(!third.same_layout(&second));
        assert!(rows(&third, "", &["travel"]).iter().any(|r| r.path == "travel|Spain"));
    }

    /// The tick box: ticked when every selected photo has the keyword itself, a dash when some do,
    /// empty when none do or nothing is selected. Counted once per selection.
    #[test]
    fn the_tick_box_says_how_many_selected_photos_have_the_keyword() {
        let (c, ids) = library(&[&["Travel|Italy"], &["travel|italy", "beach"], &["travel|spain"]]);
        assert_eq!(Ticks::of(&c, &ids[..2]).tick("travel|Italy"), Tick::All, "whatever the case");
        let all = Ticks::of(&c, &ids);
        assert_eq!(all.tick("travel|Italy"), Tick::Some);
        assert_eq!(all.tick("travel"), Tick::No, "a keyword below doesn't tick its parent");
        assert_eq!(Ticks::of(&c, &[]).tick("beach"), Tick::No);
        assert_eq!(Ticks::of(&c, &ids[2..]).tick("beach"), Tick::No);
        // any letter's case, not only ASCII; a photo with it twice counts once
        let (c, ids) = library(&[&["Ärzte", "ÄRZTE"], &[]]);
        assert_eq!(Ticks::of(&c, &ids).tick("ärzte"), Tick::Some);
    }

    /// Given photos that have keywords inside other keywords, when the list is asked what is
    /// inside a keyword for the selection, then every keyword above an applied one names it (by
    /// its own name, once, in order), whichever case it was written in and however deep; a keyword
    /// with nothing applied inside, a keyword that is itself the applied one, and an empty
    /// selection name nothing.
    #[test]
    fn a_keyword_names_the_applied_keywords_inside_it() {
        let (c, ids) = library(&[&["Travel|Italy|Rome", "beach"], &["travel|italy|venice", "travel|Spain"], &["travel|italy|ROME"]]);
        let all = Ticks::of(&c, &ids);
        assert_eq!(all.inside("travel"), ["Italy|Rome", "Italy|venice", "Spain"].map(|k| k.rsplit('|').next().unwrap()));
        assert_eq!(all.inside("Travel|Italy"), ["Rome", "venice"]);
        assert_eq!(all.inside("travel|italy|rome"), [] as [&str; 0], "nothing is inside the applied keyword itself");
        assert_eq!(all.inside("travel|spain"), [] as [&str; 0]);
        assert_eq!(all.inside("beach"), [] as [&str; 0]);
        assert_eq!(all.inside("weddings"), [] as [&str; 0], "a keyword no photo has anything of");
        // the selection decides: the third photo alone has nothing of Spain or Venice
        assert_eq!(Ticks::of(&c, &ids[2..]).inside("travel"), ["ROME"]);
        assert_eq!(Ticks::of(&c, &[]).inside("travel"), [] as [&str; 0]);
        // a keyword applied itself and with one inside: the tick is its own, and what is inside is still named
        let (c, ids) = library(&[&["travel", "travel|Italy"]]);
        let t = Ticks::of(&c, &ids);
        assert_eq!((t.tick("travel"), t.inside("travel")), (Tick::All, &["Italy".to_string()][..]));
        // a name that only starts like another is not inside it
        let (c, ids) = library(&[&["travelling|Rome"]]);
        assert_eq!(Ticks::of(&c, &ids).inside("travel"), [] as [&str; 0]);
    }
}

#[cfg(test)]
mod focus_tests;

#[cfg(test)]
mod clip_tests;
