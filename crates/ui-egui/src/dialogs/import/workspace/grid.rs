//! The middle of the full-window import screen: which of the found photos are shown and in what order, the grid of
//! them, the keys that work on them and the bar of tools underneath.

use std::sync::Arc;

use craft::theme::TypeRole;
use egui::{Align2, Key, Modifiers, Rect, Stroke, StrokeKind, UiBuilder, pos2, vec2};

use super::super::body::{Cell, paint_candidate, thumb_size, thumb_size_slider, type_toggles};
use super::super::{ImportDialog, controls};
use super::loupe;
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::panels::detail::host::{Target, target};
use crate::theme::Tokens;

const SPACE: f32 = 8.0;
const NAME: f32 = 20.0;
const HEADER: f32 = 30.0;
const TOOLS: f32 = 34.0;

/// Memory: how many photos fit in a row of the grid, for the up and down keys.
const COLUMNS: &str = "import-ws-columns";

/// Memory: each candidate's folder ([`folders`]).
const FOLDERS: &str = "import-ws-folders";

/// The photos shown, as indices of candidates: in groups under a heading when grouped by folder.
#[derive(Default)]
pub(super) struct Order {
    pub groups: Vec<(Option<String>, Vec<usize>)>,
    pub flat: Vec<usize>,
}

pub(super) fn order(app: &LightcraftApp, ui: &egui::Ui, d: &ImportDialog) -> Order {
    let new = |i: &usize| d.candidates.get(*i).is_some_and(|c| c.duplicate.is_none()) || d.importable(*i);
    let mut flat: Vec<usize> = (0..d.candidates.len()).filter(|i| d.filter != "new" || new(i)).collect();
    let key = |i: usize| d.candidates.get(i).map(|c| (c.captured.as_deref().unwrap_or_default(), c.name.as_str(), c.path.as_str()));
    let checked = |i: usize| !d.checked.get(i).copied().unwrap_or(false);
    let format = |i: usize| d.candidates.get(i).map(|c| c.format.as_str());
    let name = |i: usize| d.candidates.get(i).map(|c| c.name.to_lowercase());
    match d.sort.as_str() {
        "name" => flat.sort_by_cached_key(|i| (name(*i), key(*i))),
        "type" => flat.sort_by(|a, b| format(*a).cmp(&format(*b)).then_with(|| key(*a).cmp(&key(*b)))),
        "checked" => flat.sort_by(|a, b| checked(*a).cmp(&checked(*b)).then_with(|| key(*a).cmp(&key(*b)))),
        _ => flat.sort_by(|a, b| key(*a).cmp(&key(*b))),
    }
    if d.sort_desc {
        flat.reverse();
    }
    if d.filter != "folders" {
        return Order { groups: vec![(None, flat.clone())], flat };
    }
    let folders = folders(app, ui, d);
    let mut groups: std::collections::BTreeMap<&str, Vec<usize>> = Default::default();
    for i in flat {
        groups.entry(folders.get(i).map(String::as_str).unwrap_or_default()).or_default().push(i);
    }
    let groups: Vec<(Option<String>, Vec<usize>)> = groups.into_iter().map(|(name, photos)| (Some(name.to_owned()), photos)).collect();
    let flat = groups.iter().flat_map(|(_, photos)| photos.iter().copied()).collect();
    Order { groups, flat }
}

/// Each candidate's folder: the one it goes to when copied, else the one it is in. Kept until something that decides
/// it changes or a scan ends ([`forget_folders`]), since a card holds thousands of photos.
pub(super) fn folders(app: &LightcraftApp, ui: &egui::Ui, d: &ImportDialog) -> Arc<Vec<String>> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    (d.copy, &d.organize, &d.folder_template, &d.event, &d.sources, d.candidates.len()).hash(&mut hasher);
    (d.missing_date as u8, d.subfolders).hash(&mut hasher);
    let key = hasher.finish();
    let id = egui::Id::unique(FOLDERS);
    if let Some((_, kept)) = ui.ctx().data(|m| m.get_temp::<(u64, Arc<Vec<String>>)>(id)).filter(|(old, _)| *old == key) {
        return kept;
    }
    let all = Arc::new(d.candidates.iter().map(|c| folder_of(app, d, c)).collect::<Vec<_>>());
    ui.ctx().data_mut(|m| m.insert_temp(id, (key, Arc::clone(&all))));
    all
}

/// Other photos are about to be listed: the folders kept for the ones before are not theirs.
pub(in super::super) fn forget_folders(ctx: &egui::Context) {
    ctx.data_mut(|m| m.remove::<(u64, Arc<Vec<String>>)>(egui::Id::unique(FOLDERS)));
}

fn folder_of(app: &LightcraftApp, d: &ImportDialog, c: &lightcraft_engine::import::ImportCandidate) -> String {
    if d.copy {
        super::super::body::candidate_folders(app, d, c).map(|(_, f)| f.join("/")).unwrap_or_default()
    } else {
        std::path::Path::new(&c.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// Check or uncheck photo `i`, and every highlighted one with it when it is highlighted.
pub(super) fn set_checked(d: &mut ImportDialog, i: usize, on: bool) {
    let several: Vec<usize> = if !d.loupe && d.highlighted.contains(&i) { d.highlighted.iter().copied().collect() } else { vec![i] };
    for k in several {
        if d.importable(k)
            && let Some(c) = d.checked.get_mut(k)
        {
            *c = on;
        }
    }
}

/// A click on photo `i`: it alone is highlighted, or the range to it (`shift`), or it joins or leaves the highlighted
/// ones (`add`).
fn highlight(d: &mut ImportDialog, order: &[usize], i: usize, shift: bool, add: bool) {
    let at = |k: usize| order.iter().position(|o| *o == k);
    if shift && let (Some(a), Some(b)) = (d.active.and_then(at), at(i)) {
        d.highlighted = order.get(a.min(b)..=a.max(b)).unwrap_or_default().iter().copied().collect();
        return; // (the range keeps its start)
    }
    if add {
        if !d.highlighted.remove(&i) {
            d.highlighted.insert(i);
        }
    } else {
        d.highlighted = std::iter::once(i).collect();
    }
    d.active = Some(i);
}

/// Go `by` photos along the shown ones from the active one; with none active, to the first, or to the last for
/// `isize::MAX` (End).
pub(super) fn step(d: &mut ImportDialog, order: &[usize], by: isize) {
    let Some(last) = order.len().checked_sub(1) else { return };
    let to = match d.active.and_then(|a| order.iter().position(|o| *o == a)) {
        Some(at) => at.saturating_add_signed(by).min(last),
        None if by == isize::MAX => last,
        None => 0,
    };
    let Some(i) = order.get(to).copied() else { return };
    d.active = Some(i);
    d.highlighted = std::iter::once(i).collect();
    d.reveal = true;
}

/// Open the active photo in the loupe (the first one when none is), or go back to the grid.
pub(super) fn show_loupe(d: &mut ImportDialog, order: &[usize], on: bool) {
    if on && d.active.is_none_or(|a| !order.contains(&a)) {
        d.active = order.first().copied();
    }
    d.loupe = on && d.active.is_some();
    d.zoomed = false;
    d.reveal = true;
}

#[derive(Clone, Copy)]
enum Act {
    Step(isize),
    Row(isize),
    First,
    Last,
    Check(Option<bool>),
    Loupe,
    Grid,
    Zoom,
    Wide,
    HighlightAll,
}

/// The screen's keys, in the order they were pressed: X then → leaves out the photo being left, → then X the next one.
/// A field being typed in, an open menu and a prompt over the dialog keep theirs.
pub(super) fn keyboard(app: &LightcraftApp, ui: &egui::Ui, d: &mut ImportDialog, order: &Order) {
    let ctx = ui.ctx();
    if !ui.is_enabled() || egui::Popup::is_any_open(ctx) || crate::dialogs::popup_open(ctx) || crate::widgets::escape_taken(ctx) {
        return;
    }
    if crate::text_field::typing(ctx) || ctx.egui_wants_keyboard_input() {
        return;
    }
    let acts = ctx.input_mut(|input| {
        let mut acts = Vec::new();
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
            let act = match (key, *modifiers) {
                (Key::A, m) if m.command && !m.shift && !m.alt => Act::HighlightAll,
                (_, m) if m != Modifiers::NONE => return true,
                (Key::ArrowRight, _) => Act::Step(1),
                (Key::ArrowLeft, _) => Act::Step(-1),
                (Key::ArrowDown, _) => Act::Row(1),
                (Key::ArrowUp, _) => Act::Row(-1),
                (Key::Home, _) => Act::First,
                (Key::End, _) => Act::Last,
                (Key::P, _) => Act::Check(Some(true)),
                (Key::X | Key::U, _) => Act::Check(Some(false)),
                (Key::Space | Key::Backtick, _) => Act::Check(None),
                (Key::E, _) => Act::Loupe,
                (Key::Z, _) => Act::Zoom,
                (Key::F, _) => Act::Wide,
                (Key::G, _) => Act::Grid,
                _ => return true,
            };
            acts.push(act);
            false
        });
        acts
    });
    let columns = ctx.data(|m| m.get_temp::<usize>(egui::Id::unique(COLUMNS))).unwrap_or(1);
    let columns = isize::try_from(columns).unwrap_or(1);
    let all = &order.flat;
    for act in acts {
        match act {
            Act::Step(by) => step(d, all, by),
            Act::Row(by) => step(d, all, if d.loupe { by } else { by.saturating_mul(columns) }),
            Act::First => step(d, all, isize::MIN),
            Act::Last => step(d, all, isize::MAX),
            Act::Check(on) => check_active(app, d, all, on),
            Act::Loupe => show_loupe(d, all, true),
            Act::Grid => show_loupe(d, all, false),
            Act::Wide => {
                d.wide = !(d.loupe && d.wide);
                if !d.loupe {
                    show_loupe(d, all, true);
                }
            }
            Act::Zoom if d.loupe => d.zoomed = !d.zoomed,
            Act::Zoom => {
                show_loupe(d, all, true);
                d.zoomed = d.loupe;
            }
            Act::HighlightAll => d.highlighted = all.iter().copied().collect(),
        }
    }
}

/// Check (`Some(true)`), uncheck or switch the active photo from the keyboard, then go on to the next one if asked to.
fn check_active(app: &LightcraftApp, d: &mut ImportDialog, order: &[usize], on: Option<bool>) {
    let Some(i) = d.active.filter(|a| order.contains(a)) else { return };
    let to = on.unwrap_or(!d.checked.get(i).copied().unwrap_or(false));
    set_checked(d, i, to);
    // (Space looks at the same photo again: only a decision moves on)
    if d.loupe && on.is_some() && app.ui.import_advance {
        step(d, order, 1);
    }
}

pub(super) fn centre(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &Order) {
    let rect = ui.max_rect();
    if d.sources.is_empty() {
        return empty(ui, rect, "Select a source", "Choose a card or a folder on the left to see its photos.");
    }
    if let Some((done, total)) = super::super::scan::review_scan(app) {
        return scanning(app, ui, d, rect, done, total);
    }
    if d.candidates.is_empty() {
        return empty(ui, rect, "No photos found", "There are no photos to import in the chosen source.");
    }
    let tools = Rect::from_min_max(pos2(rect.left(), rect.bottom() - TOOLS), rect.max);
    let mut top = rect.top();
    if !d.loupe {
        let mut head = ui.new_child(UiBuilder::new().id_salt("import-ws-filters").max_rect(rect));
        filters(&mut head, d);
        top = head.min_rect().bottom() + 6.0;
    }
    let main = Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), tools.top() - 4.0));
    let mut visible = std::collections::HashSet::new();
    let mut child = ui.new_child(UiBuilder::new().id_salt("import-ws-photos").max_rect(main));
    child.set_clip_rect(main.intersect(ui.clip_rect()));
    if d.loupe && d.active.is_some() {
        loupe::show(app, &mut child, d, &order.flat, &mut visible);
    } else {
        cells(app, &mut child, d, order, &mut visible);
    }
    app.renderer.retain_imports(&visible);
    d.reveal = false;
    let mut bar = ui.new_child(UiBuilder::new().id_salt("import-ws-tools").max_rect(tools));
    toolbar(app, &mut bar, d, &order.flat);
}

fn empty(ui: &mut egui::Ui, rect: Rect, title: &str, text: &str) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter();
    p.text(rect.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, tr(title), Tokens::role(ui, TypeRole::Title), t.text);
    p.text(rect.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, tr(text), Tokens::role(ui, TypeRole::Body), t.text_dim);
}

fn scanning(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, rect: Rect, done: usize, total: usize) {
    let t = Tokens::get(ui.ctx());
    let text = if total == 0 {
        tr("Looking for photos…").to_owned()
    } else {
        crate::i18n::tr_format!("Reading photo {done} of {total}", done = done, total = total)
    };
    ui.painter().text(rect.center() - vec2(0.0, 26.0), Align2::CENTER_CENTER, text, Tokens::role(ui, TypeRole::Body), t.text);
    let track = Rect::from_center_size(rect.center(), vec2(260.0f32.min(rect.width()), 4.0));
    ui.painter().rect_filled(track, 2.0, t.track);
    if total > 0 {
        let share = (done as f32 / total as f32).clamp(0.0, 1.0);
        ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(track.width() * share, track.height())), 2.0, t.accent);
    }
    let width = crate::widgets::text_button_size(ui, "Stop");
    let place = Rect::from_center_size(rect.center() + vec2(0.0, 28.0), vec2(width, 24.0));
    let mut child = ui.new_child(UiBuilder::new().id_salt("import-ws-stop").max_rect(place));
    if controls::button(&mut child, "importStopScan", "Stop", false).clicked() {
        super::super::scan::stop_review_scan(app);
        d.sources.clear();
    }
}

/// Which photos are shown, and a switch for each file type.
fn filters(ui: &mut egui::Ui, d: &mut ImportDialog) {
    ui.horizontal(|ui| {
        let items = [("All", ""), ("New", "new"), (if d.copy { "By Destination" } else { "Folders" }, "folders")];
        let named = [(items[0].0, "all"), (items[1].0, "new"), (items[2].0, "folders")];
        let active = items.iter().position(|(_, key)| *key == d.filter);
        let picked = crate::widgets::segmented_joined(ui, "importShow", &named, active, 390.0f32.min(ui.available_width()));
        if let Some((_, key)) = picked.and_then(|i| items.get(i)) {
            d.filter = (*key).to_owned();
            d.reveal = true;
        }
    });
    type_toggles(ui, d);
}

fn cells(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &Order, visible: &mut std::collections::HashSet<u32>) {
    let t = Tokens::get(ui.ctx());
    let width = (ui.available_width() - 12.0).max(1.0);
    let cell = thumb_size(app.ui.import_thumb_size).min(width);
    let columns = ((width + SPACE) / (cell + SPACE)).floor().max(1.0) as usize;
    ui.ctx().data_mut(|m| m.insert_temp(egui::Id::unique(COLUMNS), columns));
    // the room left over goes between the columns, so the grid fills the middle
    let pitch = if columns > 1 { cell + ((width - cell * columns as f32) / (columns - 1) as f32).min(SPACE * 4.0) } else { cell };
    let row = cell + NAME + SPACE;
    let height: f32 =
        order.groups.iter().map(|(name, photos)| photos.len().div_ceil(columns) as f32 * row + if name.is_some() { HEADER } else { 0.0 }).sum();
    egui::ScrollArea::vertical().id_salt("import-ws-grid").auto_shrink([false, false]).show_viewport(ui, |ui, viewport| {
        let (_, area) = ui.allocate_space(vec2(width, height));
        let mut y = 0.0;
        for (name, photos) in &order.groups {
            if let Some(name) = name {
                let r = Rect::from_min_size(area.min + vec2(0.0, y), vec2(width, HEADER));
                if viewport.expand(HEADER).y_range().contains(y) {
                    group_heading(ui, d, r, name, photos);
                }
                y += HEADER;
            }
            for (at, i) in photos.iter().enumerate() {
                let local = Rect::from_min_size(pos2((at % columns) as f32 * pitch, y + (at / columns) as f32 * row), vec2(cell, cell + NAME));
                let rect = local.translate(area.min.to_vec2());
                if d.reveal && d.active == Some(*i) {
                    ui.scroll_to_rect(rect.expand(SPACE), None);
                }
                if !local.intersects(viewport.expand2(vec2(0.0, cell))) {
                    continue;
                }
                if let Ok(slot) = u32::try_from(*i) {
                    visible.insert(slot);
                }
                photo(app, ui, d, &order.flat, *i, rect);
            }
            y += photos.len().div_ceil(columns) as f32 * row;
        }
        ui.painter().line_segment([area.left_bottom(), area.left_bottom()], Stroke::new(0.0, t.divider));
    });
}

/// A folder's name over its photos, with a box that checks or unchecks all of them.
fn group_heading(ui: &mut egui::Ui, d: &mut ImportDialog, r: Rect, name: &str, photos: &[usize]) {
    let mut child =
        ui.new_child(UiBuilder::new().id_salt(("import-ws-group", name)).max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let count = photos.iter().filter(|i| d.importable(**i) && d.checked.get(**i).copied().unwrap_or(false)).count();
    let was = count > 0;
    let mut on = was;
    let shown = if name.is_empty() { tr("Destination folder") } else { name };
    controls::check(&mut child, &format!("check:importGroup:{name}"), &format!("{shown} · {count}/{}", photos.len()), &mut on);
    if on != was {
        for i in photos {
            let to = on && d.checked_by_default(*i);
            if let Some(c) = d.checked.get_mut(*i) {
                *c = to;
            }
        }
    }
}

/// One photo of the grid. A click highlights it, a double click opens it large, and its box checks it (and the
/// highlighted ones with it).
fn photo(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &[usize], i: usize, rect: Rect) {
    let t = Tokens::get(ui.ctx());
    let Some(c) = d.candidates.get(i) else { return };
    let tip = super::super::body::candidate_tip(c);
    let lit = d.highlighted.contains(&i);
    let out = target(ui, ("import-ws-cell", i), rect, Target::new(c.name.clone()).tooltip(tip).selected(lit).list_item().pointer_only());
    crate::widgets::register_response(format!("import:{i}"), rect, &out.response);
    if lit {
        ui.painter().rect_filled(rect.expand(3.0), 4.0, t.cell_selected);
    } else if out.hovered() {
        ui.painter().rect_filled(rect.expand(3.0), 4.0, t.hover);
    }
    paint_candidate(app, ui, d, i, rect, Cell { named: true, asks: true });
    if d.active == Some(i) {
        ui.painter().rect_stroke(rect.expand(3.0), 4.0, Stroke::new(2.0, t.ring_active), StrokeKind::Inside);
    }
    let boxed = Rect::from_min_size(rect.min, vec2(28.0, 28.0));
    let on = d.checked.get(i).copied().unwrap_or(false);
    let importable = d.importable(i);
    if importable {
        let hit = target(ui, ("import-ws-check", i), boxed, Target::new(tr("Import this photo")).selected(on).pointer_only());
        crate::widgets::register_response(format!("importCheck:{i}"), boxed, &hit.response);
        if hit.clicked() {
            set_checked(d, i, !on);
            d.active = Some(i);
            return;
        }
    }
    if out.double_clicked() {
        d.active = Some(i);
        show_loupe(d, order, true);
    } else if out.clicked() {
        let m = ui.input(|input| input.modifiers);
        highlight(d, order, i, m.shift, m.command);
    }
}

fn toolbar(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, order: &[usize]) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let size = vec2(28.0, 24.0);
        if crate::widgets::icon_button(ui, "importGrid", Icon::GridPhoto, size, !d.loupe, true, tr("Grid (G)")).clicked() {
            show_loupe(d, order, false);
        }
        if crate::widgets::icon_button(ui, "importLoupe", Icon::Single, size, d.loupe, !order.is_empty(), tr("Large preview (E)")).clicked() {
            show_loupe(d, order, true);
        }
        ui.add_space(6.0);
        if d.loupe {
            return loupe::tools(app, ui, d, order);
        }
        if controls::button(ui, "importAll", "Check All", false).clicked() {
            for i in order {
                let on = d.checked_by_default(*i);
                if let Some(c) = d.checked.get_mut(*i) {
                    *c = on;
                }
            }
        }
        if controls::button(ui, "importNone", "Uncheck All", false).clicked() {
            for i in order {
                if let Some(c) = d.checked.get_mut(*i) {
                    *c = false;
                }
            }
        }
        ui.add_space(6.0);
        ui.label(egui::RichText::new(tr("Sort:")).color(t.text_dim));
        let sorts = [("", "Capture Time"), ("checked", "Checked"), ("name", "File Name"), ("type", "File Type")];
        if let Some(sort) = controls::select(ui, "importSort", "Sort photos by", &d.sort, &sorts, true) {
            d.sort = sort;
        }
        let arrow = if d.sort_desc { Icon::ChevronDown } else { Icon::ChevronUp };
        if crate::widgets::icon_button(ui, "importSortDirection", arrow, size, false, true, tr("Reverse the order")).clicked() {
            d.sort_desc = !d.sort_desc;
        }
        if ui.available_width() > 290.0 {
            ui.add_space(6.0);
            thumb_size_slider(app, ui);
        }
    });
}
