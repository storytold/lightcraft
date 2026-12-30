use craft::theme::TypeRole;
use craft::ui::contract::{Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::layout_components::Stack;
use serde_json::json;

use super::controls::{self, button, choice, register};
use super::tags::{import_unknown_tags_warning, tag_field_width, tag_help_with, tag_toggle};
use super::{Color32, ImportDialog, LightcraftApp, Rect, Sense, Slot, Stroke, StrokeKind, Tokens, Value, Vec2, pos2, vec2};

/// The review dialog's first size (points), less in a smaller window. It can be resized; the photo grid takes the room.
pub(crate) const DIALOG_SIZE: [f32; 2] = [1160.0, 760.0];

/// The body's least width for the photos and the options side by side; in a narrower one the options go below.
const SIDE_BY_SIDE_MIN: f32 = 920.0;

/// The options' share of a side-by-side body, and its limits (points).
const OPTIONS_SHARE: f32 = 0.4;
const OPTIONS_WIDTH: std::ops::RangeInclusive<f32> = 400.0..=480.0;

/// The gap between the photos and the options.
const PANE_GAP: f32 = 16.0;

/// The photos' share of the height above stacked options, when a row of thumbnails fits in it.
const STACKED_PHOTOS_SHARE: f32 = 0.55;

/// The height stacked options keep when a row of large thumbnails takes more than the photos' share, and the least
/// they keep in a body too short for that.
const STACKED_OPTIONS_HEIGHT: f32 = 120.0;
const STACKED_OPTIONS_LEAST: f32 = 48.0;

/// What a thumbnail row takes besides the thumbnail: the file name and the gap under it.
const NAME_ROW: f32 = 26.0;

/// Height of the photos' header (counts, file types, size slider) in its last layout, and before the first.
const PHOTOS_HEADER: &str = "lc-import-photos-header";
const PHOTOS_HEADER_GUESS: f32 = 56.0;

/// What [`grid_height`] takes off [`DIALOG_SIZE`] when the dialog's height isn't known.
pub(super) const DEFAULT_BELOW_GRID: f32 = 360.0;

pub(crate) const THUMB_SIZE_MIN: f32 = 80.0;
pub(crate) const THUMB_SIZE_MAX: f32 = 320.0;
pub(crate) const THUMB_SIZE_DEFAULT: f32 = 116.0;

/// Bound values from saved preferences and the control channel before laying out the grid.
pub(crate) fn thumb_size(size: f32) -> f32 {
    if size.is_finite() { size.clamp(THUMB_SIZE_MIN, THUMB_SIZE_MAX) } else { THUMB_SIZE_DEFAULT }
}

/// A few physical-pixel sizes avoid decoding on every point of a slider drag. The engine caps
/// candidate previews at 1024 pixels; this covers the largest tile at up to 3× display density.
pub(crate) fn thumb_edge(size: f32, pixels_per_point: f32) -> usize {
    let scale = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point } else { 1.0 };
    let pixels = (thumb_size(size) - 8.0) * scale;
    [192, 384, 512, 768, 1024].into_iter().find(|edge| *edge as f32 >= pixels).unwrap_or(1024)
}

/// Use the shared control contract for pointer, keyboard, exact-value entry and reset interactions.
fn thumb_size_slider(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use lightcraft_develop::controls::{ControlSpec, Section, Track};
    const SIZE: ControlSpec = ControlSpec {
        id: "importThumbSize",
        label: "Thumbnail size",
        section: Section::Light,
        min: THUMB_SIZE_MIN as f64,
        max: THUMB_SIZE_MAX as f64,
        default: THUMB_SIZE_DEFAULT as f64,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    if let Some(size) = controls::number(ui, &SIZE, f64::from(thumb_size(app.ui.import_thumb_size))) {
        let _ = app.run("view.importThumbSize", json!({"size": SIZE.clamp(size)}));
    }
}

/// Height of the photo grid: what is `available` once `below` is left free,
/// in whole points so the window never grows by a fraction each frame, and at least `least`.
pub(crate) fn grid_height(available: f32, below: f32, least: f32) -> f32 {
    let h = (available - below.max(0.0)).floor();
    if h.is_finite() { h.max(least) } else { (DIALOG_SIZE[1] - DEFAULT_BELOW_GRID).max(least) }
}

/// Where the review dialog's body starts and the height it has to show, for the photo grid this frame.
const BODY_ROOM: &str = "lc-import-body-room";

/// Note the room the review dialog's body has (`room` points from where `ui` starts), for the panes in it.
///
/// Noted in every run of the body, measuring ones too: each run places the body elsewhere, and the body reads where its
/// own run starts.
///
/// A real run measures the room itself: the height of the body's visible part (its clip), which the dialog's own
/// chrome and the window's size decide; `room` stands in until a real run has measured it. A measuring run uses the
/// real run's room, so both size the body alike. A room that changed asks for another frame.
pub(crate) fn note_body_room(ui: &egui::Ui, room: f32) {
    let measuring = controls::measuring(ui);
    let top = ui.cursor().top();
    let seen = egui::Id::unique((BODY_ROOM, "seen"));
    let ctx = ui.ctx();
    if !measuring {
        let clip = ui.clip_rect();
        let visible = (clip.bottom() - top.max(clip.top())).floor();
        if visible.is_finite() && visible > 0.0 && ctx.data(|m| m.get_temp::<f32>(seen)).is_none_or(|kept| (kept - visible).abs() > 0.5) {
            ctx.data_mut(|m| m.insert_temp(seen, visible));
            ctx.request_repaint();
        }
    }
    let room = ctx.data(|m| m.get_temp::<f32>(seen)).unwrap_or(room);
    ctx.data_mut(|m| m.insert_temp(egui::Id::unique((BODY_ROOM, measuring)), (top, room)));
}

/// Skipped candidates: (already in the library, identical copies within the source, in Recently
/// Deleted). Files of photos in Recently Deleted are not "already in the library", and a file with
/// the same bytes as one earlier in the list (no library photo) is a copy in the source.
pub(super) fn dup_counts(d: &ImportDialog) -> (usize, usize, usize) {
    let trashed = d.trashed.iter().filter(|t| **t).count();
    // (a copy of a browsed photo that copying brings in, because it leaves the browsed one out, is neither)
    let twins = (0..d.candidates.len()).filter(|i| d.is_copy_twin(*i)).count();
    let in_source = d.candidates.iter().filter(|c| c.duplicate.as_deref() == Some("content") && c.existing.is_none()).count() - twins;
    // (a browsed photo isn't offered while copying: it counts as already there)
    let browsed = if d.copy { (0..d.candidates.len()).filter(|i| d.is_browsed(*i)).count() } else { 0 };
    let dups = (d.candidates.iter().filter(|c| c.duplicate.is_some()).count() + browsed).saturating_sub(trashed + twins).saturating_sub(in_source);
    (dups, in_source, trashed)
}

/// The one line that says what the scan left out, for the review's header: a folder walk that
/// stopped at its limit, folders it couldn't read, files that are not a supported photo type.
/// `None` when it left nothing out (the review then shows no line at all).
pub(crate) fn scan_note(d: &ImportDialog) -> Option<String> {
    scan_summary(d.scan_limited, d.unreadable, d.inaccessible, d.unsupported)
}

pub(super) fn scan_summary(limited: bool, unreadable: usize, inaccessible: usize, unsupported: usize) -> Option<String> {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let mut parts: Vec<String> = Vec::new();
    if limited {
        parts.push(crate::i18n::tr("Stopped at the scan limit: there may be more photos").to_string());
    }
    if unreadable > 0 {
        parts.push(crate::i18n::tr_format!("{n} folder{} could not be read", plural(unreadable), n = unreadable));
    }
    if inaccessible > 0 {
        parts.push(crate::i18n::tr_format!("{n} link target{} could not be read", plural(inaccessible), n = inaccessible));
    }
    if unsupported > 0 {
        parts.push(crate::i18n::tr_format!("{n} file{} skipped (not a supported photo type)", plural(unsupported), n = unsupported));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The import review's preset choices: None (""), then the presets under their group headings. Kept until the presets
/// or the language change, since a library can hold thousands of presets.
fn preset_entries(app: &LightcraftApp, ui: &egui::Ui) -> std::sync::Arc<Vec<craft::ui::contract::Entry<String>>> {
    use craft::ui::contract::Entry;
    use std::sync::Arc;
    type Cached = (u64, crate::i18n::Locale, Arc<Vec<Entry<String>>>);
    let generation = app.session.presets.generation();
    let language = crate::i18n::language();
    let cache = egui::Id::unique("import-preset-entries");
    if let Some((_, _, entries)) = ui.data(|data| data.get_temp::<Cached>(cache)).filter(|(old, locale, _)| *old == generation && *locale == language)
    {
        return entries;
    }
    let mut entries = vec![Entry::new(String::new(), crate::i18n::tr("None").to_owned())];
    let mut group = None;
    for preset in app.session.presets.iter() {
        if group != Some(preset.group.as_str()) {
            group = Some(preset.group.as_str());
            entries.push(Entry::heading(crate::i18n::builtin_label(&preset.group, preset.builtin).to_owned()));
        }
        entries.push(Entry::new(preset.id.clone(), crate::i18n::builtin_label(&preset.name, preset.builtin).to_owned()));
    }
    let entries = Arc::new(entries);
    ui.data_mut(|data| data.insert_temp(cache, (generation, language, Arc::clone(&entries))));
    entries
}

/// The room left in the dialog's body below `ui`'s cursor ([`note_body_room`]), less one row gap: the body's content
/// counts the gap after its last row, and a body a gap too tall scrolls. `None` until the dialog has noted it.
fn room_below(ui: &egui::Ui) -> Option<f32> {
    let (top, room) = ui.ctx().data(|m| m.get_temp::<(f32, f32)>(egui::Id::unique((BODY_ROOM, controls::measuring(ui)))))?;
    Some(top + room - ui.cursor().top() - ui.spacing().item_spacing.y)
}

/// The dialog body: the photos and the options, two panes that fill it and scroll on their own, so the dialog has
/// nothing to scroll (#7203): side by side, or in a body too narrow for that the photos above the options.
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let width = ui.available_width();
    // (until the dialog has noted its room, the room it opens with)
    let height = room_below(ui).map_or(DIALOG_SIZE[1] - 100.0, f32::floor).max(1.0);
    let area = Rect::from_min_size(ui.cursor().min, vec2(width, height));
    if controls::measuring(ui) {
        // its size is known without laying the panes out (which would use their scroll areas' ids twice in a pass)
        ui.allocate_rect(area, Sense::hover());
        return;
    }
    let (first, second) = if width >= SIDE_BY_SIDE_MIN {
        let options = (width * OPTIONS_SHARE).clamp(*OPTIONS_WIDTH.start(), *OPTIONS_WIDTH.end());
        let (left, right) = area.split_left_right_at_x(area.right() - options);
        (left.with_max_x(left.right() - PANE_GAP), right)
    } else {
        let header = ui.data(|m| m.get_temp::<f32>(egui::Id::unique(PHOTOS_HEADER))).unwrap_or(PHOTOS_HEADER_GUESS);
        let photos = stacked_photos_height(height, header, thumb_size(app.ui.import_thumb_size));
        let (top, bottom) = area.split_top_bottom_at_y(area.top() + photos + PANE_GAP);
        let line = Rect::from_min_size(pos2(area.left(), bottom.top() - PANE_GAP / 2.0), vec2(width, 1.0));
        craft::ui::display::Divider::horizontal().show(&mut ui.new_child(egui::UiBuilder::new().max_rect(line)));
        (top.with_max_y(top.top() + photos), bottom)
    };
    let pane = |rect: Rect, id: &str| egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)).id_salt(id.to_owned());
    let mut photos_pane = ui.new_child(pane(first, "import-photos"));
    // a new child isn't clipped to its rect: a header taller than a short pane must not cover the options
    // (the margin leaves room for focus rings)
    photos_pane.shrink_clip_rect(first.expand(PANE_GAP / 4.0));
    photos(app, &mut photos_pane, d, first.bottom());
    // the framework's scroll, not egui's: it brings the control Tab moves to into view
    Stack::new().fill().scroll(Scroll::vertical()).id_salt("import-options-scroll").show_at(ui, second, |ui, _| scrolled_options(app, ui, d));
    register(ui, "import:options", second);
    ui.allocate_rect(area, Sense::hover());
}

/// [`options`] as the body of their scroll. The scroll sizes its range from a measuring run, which stands in for a few
/// rows (the album picker, the source summary) with rows of another height: that run reserves at least the height the
/// last real run took, or the range would end short of the last rows.
fn scrolled_options(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let real_height = egui::Id::unique("lc-import-options-height");
    let top = ui.cursor().top();
    options(app, ui, d);
    let took = ui.min_rect().bottom() - top;
    let kept = ui.ctx().data(|m| m.get_temp::<f32>(real_height));
    if controls::measuring(ui) {
        if let Some(height) = kept.filter(|height| *height > took) {
            ui.allocate_space(vec2(0.0, height - took));
        }
    } else if kept.is_none_or(|height| (height - took).abs() > 0.5) {
        ui.ctx().data_mut(|m| m.insert_temp(real_height, took));
        ui.ctx().request_repaint();
    }
}

/// Height of the photos pane above stacked options, in a body `height` points high: its share, or what `header` and one
/// row of `thumb` thumbnails take if that is more, leaving the options their height. In a body too short for both, the
/// header and a row of the smallest thumbnails come first, down to the least the options keep.
fn stacked_photos_height(height: f32, header: f32, thumb: f32) -> f32 {
    let room = (height - PANE_GAP).max(0.0);
    (height * STACKED_PHOTOS_SHARE - PANE_GAP)
        .max(header + thumb + NAME_ROW)
        .min(room - STACKED_OPTIONS_HEIGHT)
        .max(header + THUMB_SIZE_MIN + NAME_ROW)
        .min(room - STACKED_OPTIONS_LEAST)
        .max(0.0)
        .floor()
}

/// What the scan found, which files are checked, and the grid of them, down to `bottom`.
fn photos(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, bottom: f32) {
    let t = Tokens::get(ui.ctx());
    let n = d.candidates.len();
    let (dups, in_source, trashed) = dup_counts(d);
    let sel = d.selected_count();
    // the buttons take their room first, and the counts wrap in what is left of the pane
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if button(ui, "importNone", crate::i18n::tr("Uncheck All"), false).clicked() {
                d.checked.iter_mut().for_each(|c| *c = false);
            }
            if button(ui, "importAll", crate::i18n::tr("Check All"), false).clicked() {
                if d.checked.len() < n {
                    d.checked.resize(n, false);
                }
                for i in 0..n {
                    d.checked[i] = d.checked_by_default(i);
                }
            }
            let counts = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), counts, |ui| {
                ui.label(egui::RichText::new(crate::i18n::tr_format!("{n} found · {sel} selected", n = n, sel = sel)).color(t.text));
                if dups > 0 {
                    ui.label(egui::RichText::new(crate::i18n::tr_format!("· {dups} already in the library", dups = dups)).color(t.text_dim));
                }
                if in_source > 0 {
                    ui.label(egui::RichText::new(crate::i18n::tr_format!("· {in_source} identical copies", in_source = in_source)).color(t.text_dim))
                        .on_hover_text(crate::i18n::tr("Files with the same content as another file in this import: only the first is imported."));
                }
                if trashed > 0 {
                    ui.label(egui::RichText::new(crate::i18n::tr_format!("· {trashed} in Recently Deleted", trashed = trashed)).color(t.text_dim));
                }
            });
        });
    });
    // what the scan left out, when it left something out
    if let Some(note) = scan_note(d) {
        let r = ui.label(egui::RichText::new(note).color(t.caution).small());
        register(ui, "label:importScanNote", r.rect);
    }
    // with more than one file type: a toggle per type checks or unchecks all of its files
    let types = d.file_types();
    if types.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("File types:")).color(t.text_dim));
            for (ty, count) in &types {
                let on = d.type_checked(ty);
                let r = button(ui, &format!("importType:{ty}"), &format!("{ty} · {count}"), on).on_hover_text(crate::i18n::tr(if on {
                    "Uncheck the files of this type"
                } else {
                    "Check the files of this type"
                }));
                if r.clicked() {
                    d.check_type(ty, !on);
                }
            }
        });
    }
    thumb_size_slider(app, ui);
    let header = ui.cursor().top() - ui.max_rect().top();
    let header_id = egui::Id::unique(PHOTOS_HEADER);
    if ui.data(|m| m.get_temp::<f32>(header_id)).is_none_or(|kept| (kept - header).abs() > 0.5) {
        ui.data_mut(|m| m.insert_temp(header_id, header));
        ui.ctx().request_repaint();
    }
    // what the pane leaves below its header, so resizing the dialog resizes the grid
    let grid_h = grid_height(bottom - ui.cursor().top(), 0.0, 1.0);
    // candidate grid: a thumbnail larger than the pane shrinks to it, so a whole one can be seen
    let avail = ui.available_width();
    let cell = thumb_size(app.ui.import_thumb_size).min(avail.max(1.0)).min((grid_h - NAME_ROW).max(THUMB_SIZE_MIN));
    photo_grid(app, ui, d, n, avail, cell, grid_h);
}

fn photo_grid(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, n: usize, avail: f32, cell: f32, grid_h: f32) {
    let cols = ((avail + 6.0) / (cell + 6.0)).floor().max(1.0) as usize;
    let rows = n.div_ceil(cols);
    let mut visible = std::collections::HashSet::new();
    let focus_id = egui::Id::unique("import-cell-focus");
    let roving_id = egui::Id::unique("import-cell-roving");
    let want_focus = (!controls::measuring(ui)).then(|| ui.data_mut(|m| m.remove_temp::<usize>(focus_id))).flatten();
    let stored_roving = (!controls::measuring(ui)).then(|| ui.data(|m| m.get_temp::<usize>(roving_id))).flatten();
    let mut focused = false;
    let mut move_to = None;
    let grid =
        egui::ScrollArea::vertical().id_salt("import-grid").max_height(grid_h).min_scrolled_height(0.0).auto_shrink([false, false]).show_viewport(
            ui,
            |ui, viewport| {
                let (area, _) = ui.allocate_exact_size(vec2(avail, rows as f32 * (cell + NAME_ROW)), Sense::hover());
                let overscan = viewport.expand(cell);
                let cell_local = |i: usize| {
                    let (c, r) = (i % cols, i / cols);
                    Rect::from_min_size(pos2(c as f32 * (cell + 6.0), r as f32 * (cell + NAME_ROW)), vec2(cell, cell + 20.0))
                };
                if let Some(target) = want_focus
                    && target < n
                {
                    ui.scroll_to_rect_animation(cell_local(target).translate(area.min.to_vec2()), None, egui::style::ScrollAnimation::none());
                }
                // Roving Tab stop: keep a single keyboard entry point for the whole grid so Tab
                // moves into the grid (even when duplicates or unreadable files fill the viewport
                // and overscan) and the next Tab exits cleanly into the options pane (#7203, #7470).
                let visible_roving = stored_roving.filter(|&i| i < n && d.importable(i) && cell_local(i).intersects(overscan));
                let first_visible_importable = (0..n).find(|&i| cell_local(i).intersects(overscan) && d.importable(i));
                let fallback_entry = first_visible_importable.is_none().then(|| (0..n).find(|&i| d.importable(i))).flatten();
                let tab_entry = want_focus.filter(|&i| i < n && d.importable(i)).or(visible_roving).or(first_visible_importable).or(fallback_entry);
                for i in 0..n {
                    let local = cell_local(i);
                    if !local.intersects(overscan) && fallback_entry != Some(i) && want_focus != Some(i) {
                        continue;
                    }
                    let Ok(slot) = u32::try_from(i) else { continue };
                    visible.insert(slot);
                    let rect = local.translate(area.min.to_vec2());
                    let cell_focus = if want_focus == Some(i) {
                        focused = true;
                        CellFocus::Request
                    } else if tab_entry == Some(i) {
                        CellFocus::TabStop
                    } else {
                        CellFocus::None
                    };
                    let moves = candidate_cell(app, ui, d, i, rect, cell_focus);
                    if !moves.is_empty()
                        && let Some(next) = next_importable_after(d, i, cols, &moves)
                    {
                        move_to = Some(next);
                    }
                }
            },
        );
    if !controls::measuring(ui) {
        if let Some(next) = move_to.or(want_focus.filter(|&target| !focused && target < n)) {
            ui.data_mut(|m| {
                m.insert_temp(focus_id, next);
                m.insert_temp(roving_id, next);
            });
            ui.ctx().request_repaint();
        }
        app.renderer.retain_imports(&visible);
    }
    register(ui, "import:grid", grid.inner_rect);
}

/// Where the files go and what is done to them on the way.
fn options(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    if !d.sources.is_empty() {
        field(ui, "Source", |ui| {
            // (whether each source is a folder is checked off the UI thread, once)
            let joined = d.sources.join("\n");
            let summary = (!controls::measuring(ui))
                .then(|| {
                    crate::panels::left::fs_cached(ui, "import-source", &joined, f64::INFINITY, |s| {
                        inspect_sources(&s.split('\n').map(str::to_string).collect::<Vec<_>>())
                    })
                })
                .flatten()
                .map(|summary| summary.display())
                .unwrap_or_else(|| crate::i18n::tr_format!("{} item{}", d.sources.len(), if d.sources.len() == 1 { "" } else { "s" }));
            let r = ui.label(egui::RichText::new(summary).color(t.text_label)).on_hover_text(joined);
            register(ui, "label:importSource", r.rect);
        });
        ui.label(
            egui::RichText::new(crate::i18n::tr("Importing scans the source for photos; it doesn't add the folder to Local (use Local → Browse Folder… to work in a folder without importing)."))
                .color(t.text_dim)
                .small(),
        );
    }
    field(ui, "Transfer", |ui| {
        ui.spacing_mut().item_spacing.x = gap.inline;
        let r = ui.add_enabled_ui(!d.staged, |ui| choice(ui, "importAdd", crate::i18n::tr("Add in place"), !d.copy)).inner;
        if r.on_hover_text(crate::i18n::tr("Reference the files where they are"))
            .on_disabled_hover_text(crate::i18n::tr("A camera's photos are in a temporary folder that the system clears: copy or move them"))
            .clicked()
        {
            d.set_transfer(false, false);
        }
        let can_copy = app.session.library.as_ref().is_some_and(|l| l.on_disk) || app.services.pick_folder.is_some();
        let r = ui.add_enabled_ui(can_copy, |ui| choice(ui, "importCopy", crate::i18n::tr("Copy"), d.copy && !d.move_files)).inner;
        if r.on_hover_text(crate::i18n::tr("Copy the files (into the library's Originals/, or a folder you choose)")).clicked() {
            d.set_transfer(true, false);
        }
        let r = ui.add_enabled_ui(can_copy, |ui| choice(ui, "importMove", crate::i18n::tr("Move"), d.copy && d.move_files)).inner;
        if r.on_hover_text(crate::i18n::tr("Move the files (into the library's Originals/, or a folder you choose), removing them from the source"))
            .clicked()
        {
            d.set_transfer(true, true);
        }
    });
    let r = ui.label(
        egui::RichText::new(crate::i18n::tr(match (d.copy, d.move_files) {
            (true, false) => {
                "Copy: the files are copied to the folder below and the library uses the copies; the originals are left as they are."
            }
            (true, true) => {
                "Move: the files are moved to the folder below; each original (and its XMP sidecar) is removed from the source only after its copy is verified. Duplicates and files that fail stay where they are."
            }
            _ => "Add in place: the library references the files where they are; nothing is copied or moved.",
        }))
        .color(if d.copy && d.move_files { t.caution } else { t.text_dim })
        .small(),
    );
    register(ui, "label:importModeHelp", r.rect);
    if d.copy {
        field(ui, if d.move_files { "Move to" } else { "Copy to" }, |ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            let shown = if d.destination.trim().is_empty() { crate::i18n::tr("Library Originals").to_string() } else { d.destination.clone() };
            ui.label(egui::RichText::new(shown).color(Tokens::get(ui.ctx()).text_label));
            if app.services.pick_folder.is_some()
                && button(ui, "importDest", crate::i18n::tr("Choose…"), false).clicked()
                && let Some(f) = app.services.pick_folder.as_mut().and_then(|f| f())
            {
                d.destination = f;
            }
            if !d.destination.is_empty() && button(ui, "importDestReset", crate::i18n::tr("Library"), false).clicked() {
                d.destination.clear();
            }
        });
        // an optional second, verified copy of each file, mirroring the destination's folders and names
        field(ui, "Backup to", |ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            let t = Tokens::get(ui.ctx());
            let none = d.backup.trim().is_empty();
            let shown = if none { crate::i18n::tr("No backup copy").to_string() } else { d.backup.clone() };
            let r = ui.label(egui::RichText::new(shown).color(if none { t.text_dim } else { t.text_label }));
            register(ui, "label:importBackup", r.rect);
            if app.services.pick_folder.is_some()
                && button(ui, "importBackup", crate::i18n::tr("Choose…"), false)
                    .on_hover_text(crate::i18n::tr(
                        "Also copy each file to this folder (a backup drive or a network share), with the same folders and names as above",
                    ))
                    .clicked()
                && let Some(f) = app.services.pick_folder.as_mut().and_then(|f| f())
            {
                d.backup = f;
            }
            if !none && button(ui, "importBackupClear", crate::i18n::tr("None"), false).clicked() {
                d.backup.clear();
            }
        });
        field(ui, "Folders", |ui| {
            if let Some(key) = super::organize_picker(ui, "importOrganize", &d.organize) {
                d.organize = key;
                if d.organize == "custom" && d.folder_template.trim().is_empty() {
                    d.folder_template = DEFAULT_FOLDER_TEMPLATE.into();
                }
            }
        });
        if d.organize == "custom" {
            let folders_id = egui::Id::unique("import-folder-template");
            let tags_open = field(ui, "Template", |ui| {
                ui.spacing_mut().item_spacing.x = gap.inline;
                let w = tag_field_width(ui);
                native_template(ui, "field:importFolderTemplate", &mut d.folder_template, folders_id, DEFAULT_FOLDER_TEMPLATE, w);
                native_tags(ui, "importFolders")
            });
            if tags_open {
                native_tag_help(ui, "importFolders", &mut d.folder_template, folders_id);
            }
            let t = Tokens::get(ui.ctx());
            match lightcraft_engine::rename::folder_template_error(&d.folder_template) {
                Some(e) => {
                    ui.label(egui::RichText::new(e).color(t.caution));
                }
                None => import_unknown_tags_warning(ui, &d.folder_template),
            }
            ui.label(
                egui::RichText::new(crate::i18n::tr(
                    "Each / starts a folder level; tags are filled in per photo (a level with missing metadata is \"unknown\").",
                ))
                .color(t.text_dim)
                .small(),
            );
        }
        if d.organize != "flat" {
            field(ui, "No capture date", |ui| {
                if let Some(key) = super::missing_date_picker(ui, "importMissingDate", d.missing_date) {
                    d.missing_date = key;
                }
            });
        }
        if !d.move_files {
            field(ui, "Raw files", |ui| {
                controls::check(ui, "check:importDng", "Copy as DNG", &mut d.dng);
            });
        }
        let rename_id = egui::Id::unique("import-rename");
        let tags_open = field(ui, "Rename", |ui| {
            ui.spacing_mut().item_spacing.x = gap.inline;
            let w = tag_field_width(ui);
            native_template(ui, "field:importRename", &mut d.rename, rename_id, crate::i18n::tr("keep names — or e.g. {date}_{seq:3}"), w);
            native_tags(ui, "importRename")
        });
        if tags_open {
            native_tag_help(ui, "importRename", &mut d.rename, rename_id);
        }
        import_unknown_tags_warning(ui, &d.rename);
        if d.needs_event(app) {
            field(ui, "Event name", |ui| {
                controls::text(ui, "field:importEvent", "Event name", &mut d.event, "For this import only", f32::INFINITY);
            });
        }
        if let Some(example) = example_destination(app, d) {
            let t = Tokens::get(ui.ctx());
            let r = ui.label(egui::RichText::new(crate::i18n::tr_format!("Example: {example}", example = example)).color(t.text_dim));
            register(ui, "label:importExample", r.rect);
            if let Some(b) = example_backup(app, d) {
                let r = ui.label(egui::RichText::new(crate::i18n::tr_format!("Backup: {example}", example = b)).color(t.text_dim));
                register(ui, "label:importBackupExample", r.rect);
            }
            let note = if d.organize == "flat" || d.missing_date == lightcraft_engine::import::MissingDate::File {
                crate::i18n::tr("Dates use the capture time, then the file date, then the import date. A sidecar can change the date at import.")
            } else {
                crate::i18n::tr(
                    "Import also checks sidecars for a capture date. Without one, photos go in the chosen folder and names use the file or import date.",
                )
            };
            ui.label(egui::RichText::new(note).color(t.text_dim).small());
        }
    }
    if d.options_skip_browsed() {
        let t = Tokens::get(ui.ctx());
        ui.label(
            egui::RichText::new(crate::i18n::tr("Keywords and presets apply to new files only, not to photos already in Local"))
                .color(t.text_dim)
                .small(),
        );
    }
    if d.trashed.iter().any(|t| *t) {
        field(ui, "In Recently Deleted", |ui| {
            if let Some(value) = controls::select(
                ui,
                "importOnDeleted",
                "Recently deleted files",
                &d.on_deleted,
                &[("restore", "Restore them"), ("fresh", "Import as new"), ("", "Leave them")],
                true,
            ) {
                d.set_on_deleted(&value);
            }
            let t = Tokens::get(ui.ctx());
            ui.label(
                egui::RichText::new(crate::i18n::tr("Restore keeps their edits; Import as new deletes the old record first."))
                    .color(t.text_dim)
                    .small(),
            );
        });
    }
    let mut albums = crate::album_picker::entries_from(&app.session.catalog, |_| None);
    albums.retain(|a| a.folder || !a.smart);
    // Catalog changes while the review is open must not leave a hidden, unselectable destination.
    d.album = d.album.filter(|id| albums.iter().any(|a| a.id == *id && !a.folder));
    field(ui, "Album", |ui| {
        ui.vertical(|ui| {
            if controls::measuring(ui) {
                // The retained native picker must not register its real widget or mutate focus.
                ui.allocate_exact_size(vec2(ui.available_width(), ui.spacing().interact_size.y), Sense::hover());
                if d.album.is_none()
                    && let Some(name) = &mut d.new_album
                {
                    controls::text(ui, "field:importAlbumName", "New album", name, "", f32::INFINITY);
                }
                return;
            }
            let mut chosen = d.album;
            let mut extra = None;
            let empty = crate::i18n::tr(if d.new_album.is_none() { "None" } else { "New album" });
            let response = crate::album_picker::AlbumPicker::new("import-album", &mut chosen, &albums)
                .width(ui.available_width())
                .empty_text(empty)
                .show_with_choices(ui, |ui| {
                    // The picker's own choices before its albums: framework rows, the current one selected.
                    for (name, label, new, current) in [
                        ("importAlbum:none", "None", false, d.album.is_none() && d.new_album.is_none()),
                        ("importAlbum:new", "New album…", true, d.album.is_none() && d.new_album.is_some()),
                    ] {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ui.spacing().interact_size.y.max(24.0)), Sense::hover());
                        let row = craft::ui::buttons::Button::new(crate::i18n::tr(label).to_owned())
                            .id_salt(("import-album-choice", name))
                            .variant(craft::theme::Variant::GHOST)
                            .align(craft::ui::primitives::HAlign::Start)
                            .selected(current)
                            .show_at(ui, rect);
                        crate::widgets::register_response(name, rect, &row.response);
                        if row.clicked() {
                            extra = Some(new);
                        }
                    }
                    craft::ui::display::Divider::horizontal().show(ui);
                    extra.is_some()
                });
            if response.changed() {
                d.album = chosen;
                d.new_album = None;
            }
            if let Some(new) = extra {
                d.album = None;
                if !new {
                    d.new_album = None;
                } else if d.new_album.as_deref().is_none_or(|name| name.trim().is_empty()) {
                    d.new_album = Some(crate::i18n::tr("Imported Photos").into());
                }
            }
            if d.album.is_none()
                && let Some(name) = &mut d.new_album
            {
                controls::text(ui, "field:importAlbumName", "New album", name, "", f32::INFINITY);
            }
        });
    });
    field(ui, "Preset", |ui| {
        // "" is no preset; a preset that has gone shows as None until another is chosen
        let entries = preset_entries(app, ui);
        if let Some(pid) = crate::widgets::select(
            ui,
            "combo:importPreset",
            crate::i18n::tr("Preset"),
            d.preset.clone(),
            entries.as_slice(),
            Some(crate::i18n::tr("None").to_owned()),
            None,
        ) {
            d.preset = pid;
        }
    });
    if !app.session.metadata_presets.is_empty() {
        field(ui, "Metadata", |ui| {
            let mut options = vec![("", crate::i18n::tr("None"))];
            options.extend(app.session.metadata_presets.iter().map(|m| (m.name.as_str(), m.name.as_str())));
            if let Some(value) = controls::select(ui, "importMetadata", "Metadata preset", &d.metadata_preset, &options, false) {
                d.metadata_preset = value;
            }
        });
    }
    field(ui, "Keywords", |ui| {
        controls::text(ui, "field:importKeywords", "Keywords", &mut d.keywords, "comma, separated", f32::INFINITY);
    });
    recipe_section(app, ui, d);
}

/// The remaining caret-aware native editors are never mounted by speculative layout.
fn native_template(ui: &mut egui::Ui, key: &str, value: &mut String, id: egui::Id, hint: &str, width: f32) {
    if controls::measuring(ui) {
        ui.allocate_exact_size(vec2(width, ui.spacing().interact_size.y), Sense::hover());
    } else {
        super::tags::template_field(ui, key, crate::i18n::tr("Template"), value, id, hint, width);
    }
}

fn native_tags(ui: &mut egui::Ui, key: &str) -> bool {
    if controls::measuring(ui) {
        ui.allocate_exact_size(vec2(crate::widgets::text_button_size(ui, "Tags"), 24.0), Sense::hover());
        ui.ctx().data(|data| data.get_temp::<bool>(egui::Id::unique((key, "tags-open")))).unwrap_or(false)
    } else {
        tag_toggle(ui, key)
    }
}

fn native_tag_help(ui: &mut egui::Ui, key: &str, text: &mut String, id: egui::Id) {
    let height_key = egui::Id::unique((key, "native-help-height"));
    if controls::measuring(ui) {
        // Reuse the last visible height. A first speculative pass reserves the bounded scroll
        // section plus its explanatory line and frame; it never mounts native tag buttons.
        let height = ui.ctx().data(|data| data.get_temp::<f32>(height_key)).unwrap_or(212.0);
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    } else {
        let tags = lightcraft_engine::import::IMPORT_TOKENS.iter().map(|(tag, example)| (tag, crate::i18n::tr(example).to_owned()));
        let shown = ui.scope(|ui| tag_help_with(ui, key, text, id, tags));
        ui.ctx().data_mut(|data| data.insert_temp(height_key, shown.response.rect.height()));
    }
}

/// The develop controls offered in the import review's optional batch-edit recipe: the everyday
/// adjustments, not a second editor. Each must be one a recipe may name (`library.import` refuses
/// the others: no white balance, geometry or crop); a test holds the list to that. Anything else is
/// reached by choosing or saving a preset.
pub(super) const RECIPE_CONTROLS: &[&str] = &[
    "light.exposure",
    "light.contrast",
    "light.highlights",
    "light.shadows",
    "light.whites",
    "light.blacks",
    "color.vibrance",
    "color.saturation",
    "effects.clarity",
    "effects.texture",
    "effects.dehaze",
    "detail.sharpenAmount",
    "grain.amount",
    "vignette.amount",
];

/// A recipe as the `recipe` param of `library.import` and `preset.saveRecipe`.
pub(super) fn recipe_items(recipe: &std::collections::BTreeMap<String, f64>) -> Value {
    Value::Array(recipe.iter().map(|(id, v)| json!({"id": id, "value": v})).collect())
}

/// Record a slider's new value in the recipe: a control back at its default is no longer named.
pub(super) fn note_recipe_value(recipe: &mut std::collections::BTreeMap<String, f64>, spec: &lightcraft_develop::controls::ControlSpec, value: f64) {
    if (value - spec.default).abs() < 1e-9 {
        recipe.remove(spec.id);
    } else {
        recipe.insert(spec.id.to_string(), value);
    }
}

/// The optional "Batch edits" section of the import review: a small recipe of develop controls set
/// on every photo this import adds, on top of its XMP sidecar, camera default and the chosen preset.
/// The recipe lives only in the dialog until the import runs, so cancelling changes neither the
/// catalog nor the preset collections; "Save as Preset" is the explicit way to keep one for reuse.
fn recipe_section(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    let open_id = egui::Id::unique("import-recipe-open");
    let mut open = ui.ctx().data(|m| m.get_temp::<bool>(open_id)).unwrap_or(false);
    field(ui, "Batch edits", |ui| {
        ui.spacing_mut().item_spacing.x = gap.inline;
        if choice(ui, "importRecipeToggle", if open { "Hide adjustments" } else { "Adjust…" }, open).clicked() {
            open = !open;
        }
        let n = d.recipe.len();
        let summary = if n == 0 { crate::i18n::tr("None").to_string() } else { crate::i18n::tr_format!("Adjustments: {n}", n = n) };
        ui.label(egui::RichText::new(summary).color(if n == 0 { t.text_dim } else { t.text_label }));
    });
    if !controls::measuring(ui) {
        ui.ctx().data_mut(|m| m.insert_temp(open_id, open));
    }
    if !open {
        return;
    }
    ui.label(
        egui::RichText::new(crate::i18n::tr(
            "Set on every photo this import adds, after its XMP sidecar and the preset above; photos the library already has are left alone. A slider left at its default changes nothing. Nothing is saved unless you save it as a preset.",
        ))
        .color(t.text_dim)
        .small(),
    );
    for &id in RECIPE_CONTROLS {
        let Some(spec) = lightcraft_develop::controls::find(id) else { continue };
        let v = d.recipe.get(id).copied().unwrap_or(spec.default);
        if let Some(nv) = controls::number(ui, spec, v) {
            note_recipe_value(&mut d.recipe, spec, nv);
        }
    }
    field(ui, "Recipe", |ui| {
        ui.spacing_mut().item_spacing.x = gap.inline;
        controls::text(ui, "field:importRecipeName", "Recipe name", &mut d.recipe_name, "name for a saved preset", 160.0);
        let can = !d.recipe.is_empty() && !d.recipe_name.trim().is_empty();
        let b = ui.add_enabled_ui(can, |ui| button(ui, "importRecipeSave", "Save as Preset", false)).inner;
        if b.clicked() {
            let params = json!({"name": d.recipe_name.trim(), "recipe": recipe_items(&d.recipe)});
            match app.run("preset.saveRecipe", params) {
                Ok(_) => app.toast(ui.ctx(), crate::i18n::tr("Saved as a preset")),
                Err(e) => app.toast_error(ui.ctx(), e),
            }
        }
    });
}

/// A cell's tooltip: path, size, format and capture time, after, for an unreadable file, the error
/// the scan hit (issue #3342), so "Unreadable" says why. The error comes first, without the path a
/// scan error starts with: a tooltip doesn't scroll, so what a deep path pushes past the window's
/// edge is lost.
pub(super) fn candidate_tip(c: &super::ImportCandidate) -> String {
    let reason = |e: &'_ str| e.strip_prefix(c.path.as_str()).and_then(|r| r.strip_prefix(':')).map(str::to_owned).unwrap_or_else(|| e.to_owned());
    let error = c.error.as_deref().map(reason);
    let error = error.as_deref().map(str::trim).filter(|e| !e.is_empty());
    format!(
        "{}{}\n{} × {} · {} · {:.1} MB{}",
        error.map(|e| format!("{e}\n")).unwrap_or_default(),
        c.path,
        c.width,
        c.height,
        c.format,
        c.file_size as f64 / 1e6,
        c.captured.as_deref().map(|d| format!("\n{}", d.replace('T', " "))).unwrap_or_default()
    )
}

fn candidate_label(name: &str, badge: Option<&str>) -> String {
    match badge {
        Some(b) => format!("{name}, {}", crate::i18n::tr(b)),
        None => name.to_string(),
    }
}

fn candidate_badge(
    app: &LightcraftApp,
    d: &ImportDialog,
    i: usize,
    c: &super::ImportCandidate,
    on: bool,
    refused: Option<&str>,
) -> Option<&'static str> {
    let in_trash = c.existing.is_some_and(|id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted));
    match (&c.duplicate, &c.error) {
        // checked with "Leave them", the file goes without `onDeleted`: the engine restores it
        (Some(_), _) if in_trash && on => Some(if d.on_deleted == "fresh" { "Will be replaced" } else { "Will be restored" }),
        (Some(_), _) if d.is_copy_twin(i) => None,
        // (a restore would be refused: the tooltip says why)
        (Some(_), _) if in_trash => Some("In Recently Deleted"),
        (Some(r), _) if r == "path" => Some("In library"),
        (Some(_), _) => Some("Duplicate"),
        // (its restore would be refused: the tooltip says why)
        (None, None) if refused.is_some() => Some("In Recently Deleted"),
        (None, None) if d.copy && d.is_browsed(i) => Some("In library"),
        (None, Some(_)) => Some("Unreadable"),
        _ => None,
    }
}

fn next_importable(d: &ImportDialog, i: usize, cols: usize, mv: craft::behavior::NavMove) -> Option<usize> {
    use craft::behavior::NavMove;
    let n = d.candidates.len();
    let step = |cur: usize| match mv {
        NavMove::Back => cur.checked_sub(1),
        NavMove::Forward => (cur + 1 < n).then_some(cur + 1),
        NavMove::Up => cur.checked_sub(cols),
        NavMove::Down => (cur + cols < n).then_some(cur + cols),
        _ => None,
    };
    let mut cur = step(i)?;
    loop {
        if d.importable(cur) {
            return Some(cur);
        }
        cur = step(cur)?;
    }
}

fn next_importable_after(d: &ImportDialog, start: usize, cols: usize, moves: &[craft::behavior::NavMove]) -> Option<usize> {
    let mut cur = start;
    let mut moved = false;
    for &mv in moves {
        if let Some(next) = next_importable(d, cur, cols, mv) {
            cur = next;
            moved = true;
        }
    }
    moved.then_some(cur)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CellFocus {
    None,
    TabStop,
    Request,
}

/// Draw one import-dialog candidate cell: register `import:{i}`, request the cell's thumbnail,
/// paint the selection checkbox, and label duplicates, unreadable or trashed files. A click or
/// Space/Enter on an importable cell toggles it (Shift extends the range); arrow keys move focus
/// to the next importable cell. `rect` is the full cell and the thumbnail uses its width as height.
fn candidate_cell(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &mut ImportDialog,
    i: usize,
    rect: Rect,
    focus: CellFocus,
) -> Vec<craft::behavior::NavMove> {
    let t = Tokens::get(ui.ctx());
    let Some(c) = d.candidates.get(i).cloned() else { return Vec::new() };
    let Ok(slot_index) = u32::try_from(i) else { return Vec::new() };
    let ok = d.importable(i);
    let img = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width()));
    let refused = d.restore_refused(i).map(str::to_owned);
    let tip = match &refused {
        Some(why) => format!("{why}\n{}", candidate_tip(&c)),
        None => candidate_tip(&c),
    };
    let on = d.checked.get(i).copied().unwrap_or(false) && ok;
    let badge = candidate_badge(app, d, i, &c, on, refused.as_deref());
    let accessible = candidate_label(&c.name, badge);
    // The cell is host-painted; only the roving importable cell is a Tab stop with arrow
    // navigation so Tab moves past a large grid in one step while arrow keys traverse every
    // importable cell. Non-importable cells stay hover-only labels (#3342, #7470).
    let (mut clicked, mut focused_now, mut arrows) = (false, false, Vec::new());
    if !controls::measuring(ui) {
        let spec = if !ok {
            crate::panels::detail::host::Target::new(accessible).tooltip(tip).hover_only()
        } else if focus != CellFocus::None {
            crate::panels::detail::host::Target::new(accessible).tooltip(tip).selected(on).arrows()
        } else {
            crate::panels::detail::host::Target::new(accessible).tooltip(tip).selected(on).pointer_only()
        };
        let out = crate::panels::detail::host::target(ui, ("import-cell", i), img, spec);
        if focus == CellFocus::Request && ok {
            out.response.request_focus();
        }
        if ok && out.response.gained_focus() {
            let clip = ui.clip_rect();
            let in_view = if img.height() <= clip.height() && img.width() <= clip.width() { clip.contains_rect(img) } else { clip.intersects(img) };
            if !in_view {
                ui.scroll_to_rect_animation(img, None, egui::style::ScrollAnimation::none());
                ui.ctx().request_discard("import cell focused outside the visible grid");
            }
        }
        focused_now = ok && out.response.has_focus();
        clicked = out.clicked();
        if ok && (focused_now || clicked) {
            ui.data_mut(|m| m.insert_temp(egui::Id::unique("import-cell-roving"), i));
        }
        arrows = out.arrows().iter().map(|(mv, _)| *mv).collect();
        crate::widgets::register_response(format!("import:{i}"), img, &out.response);
    }
    let p = ui.painter();
    p.rect_filled(img, 3.0, t.skeleton);
    // thumbnail (background job; the grid only asks for the cells in view)
    let slot = Slot::Import(slot_index);
    let edge = thumb_edge(img.width(), ui.ctx().pixels_per_point());
    if !controls::measuring(ui) {
        app.renderer.import_preview(&mut app.session, &c, slot_index, edge);
    }
    if let Some(tex) = app.renderer.textures.get(&slot) {
        let [tw, th] = tex.size;
        let s = ((img.width() - 8.0) / tw as f32).min((img.height() - 8.0) / th as f32);
        let fit = Rect::from_center_size(img.center(), vec2(tw as f32 * s, th as f32 * s));
        // an image tint, not a theme colour: it greys a file that can't be imported
        let tint = if ok { Color32::WHITE } else { crate::theme::UNAVAILABLE_TINT };
        p.image(tex.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
    }
    if on {
        p.rect_stroke(img, 3.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    if focused_now {
        p.rect_stroke(img.expand(1.0), 3.0, Stroke::new(1.5, t.accent), StrokeKind::Outside);
    }
    // checkbox
    let cb = Rect::from_min_size(img.min + vec2(6.0, 6.0), vec2(16.0, 16.0));
    p.rect(cb, 3.0, if on { t.accent } else { t.shade(150) }, Stroke::new(1.0, t.photo_text), StrokeKind::Inside);
    if on {
        p.line_segment([cb.left_center() + vec2(3.5, 0.5), cb.center_bottom() + vec2(-1.0, -4.0)], Stroke::new(2.0, t.on_accent));
        p.line_segment([cb.center_bottom() + vec2(-1.0, -4.0), cb.right_top() + vec2(-3.5, 4.0)], Stroke::new(2.0, t.on_accent));
    }
    if let Some(b) = badge {
        let mut label = egui::text::LayoutJob::simple_singleline(crate::i18n::tr(b).to_string(), Tokens::role(ui, TypeRole::Caption), t.photo_mark);
        label.wrap.max_width = (img.width() - 16.0).max(1.0);
        label.wrap.max_rows = 1;
        let g = p.layout_job(label);
        let br = badge_rect(img, cb, g.size());
        p.rect_filled(br, 3.0, t.photo_error.gamma_multiply_u8(220));
        p.galley(br.min + vec2(4.0, 2.0), g, t.photo_mark);
    }
    let color = if ok { t.text_label } else { t.text_dim };
    let mut name = egui::text::LayoutJob::simple_singleline(c.name.clone(), Tokens::role(ui, TypeRole::Caption), color);
    name.wrap.max_width = (rect.width() - 4.0).max(1.0);
    name.wrap.max_rows = 1;
    let name = p.layout_job(name);
    p.galley(pos2(rect.left() + 2.0, img.bottom() + 2.0), name, color);
    if clicked && ok {
        let shift = ui.input(|input| input.modifiers.shift);
        d.click(i, shift);
    }
    arrows
}

/// Where a cell's badge goes: top right, or under the checkbox when the text is too wide to sit
/// beside it — drawn over the checkbox it hid it (issue #1285).
pub(super) fn badge_rect(img: Rect, cb: Rect, text: Vec2) -> Rect {
    let size = text + vec2(8.0, 4.0);
    let left = img.right() - size.x - 4.0;
    let top = if left < cb.right() + 4.0 { cb.bottom() + 4.0 } else { img.top() + 6.0 };
    Rect::from_min_size(pos2(left, top), size)
}

/// The folder template the Custom choice starts with (`2026/20260114/`).
pub const DEFAULT_FOLDER_TEMPLATE: &str = "{date:%Y}/{date:%Y%m%d}";

/// Where the first selected photo would be copied to (destination, folders, name), for the
/// dialog's example line; `None` without a photo or with an unusable folder template.
pub fn example_destination(app: &LightcraftApp, d: &ImportDialog) -> Option<String> {
    let root = if d.destination.trim().is_empty() {
        app.session.library.as_ref().map_or_else(|| "Originals".to_string(), |l| l.dir.join("Originals").to_string_lossy().to_string())
    } else {
        d.destination.trim().trim_end_matches(['/', '\\']).to_string()
    };
    example_under(app, d, root)
}

/// Where the backup of that photo would go: the same folders and name, in the backup folder.
pub fn example_backup(app: &LightcraftApp, d: &ImportDialog) -> Option<String> {
    let root = d.backup.trim().trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return None;
    }
    example_under(app, d, root.to_string())
}

/// The first selected photo's folders and name as the import gives them, under `root`.
fn example_under(app: &LightcraftApp, d: &ImportDialog, root: String) -> Option<String> {
    let event = d.event.trim();
    if d.needs_event(app) && event.is_empty() {
        return None;
    }
    let c = d.candidates.iter().zip(&d.checked).enumerate().find(|(i, (_, on))| **on && d.importable(*i)).map(|(_, (c, _))| c)?;
    let organize = match d.organize_param().ok()? {
        Some(o) => lightcraft_engine::import::Organize::parse(&o)?,
        None => Default::default(),
    };
    let mut q = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(0),
        lightcraft_catalog::Source::File { path: c.path.clone() },
        &c.name,
        &c.format,
        0,
        0,
        // a photo without a capture time is dated by the import (now)
        &(app.session.clock)(),
    );
    q.captured = c.captured.clone();
    // the probe's metadata, so {camera}, {title}… preview as they will import
    let probe = app.session.import_probes.get(&c.path);
    // The probe knows whether the file itself has a capture date. A scanned candidate says when its
    // date came from the file. A browsed one has only the catalog's date, which can be the file's
    // own: without a probe its folder can't be told, so no example is given where it would matter.
    let has_capture = match probe {
        Some(info) => info.captured.is_some(),
        None if c.local => {
            if d.missing_date != lightcraft_engine::import::MissingDate::File && organize != lightcraft_engine::import::Organize::Flat {
                return None;
            }
            true
        }
        None => c.captured.is_some() && !c.date_from_file,
    };
    if let Some(info) = probe {
        q.meta = info.meta.clone();
    }
    let name = if d.rename.trim().is_empty() { c.name.clone() } else { lightcraft_engine::import::file_name(d.rename.trim(), &q, 1, event) };
    let sep = std::path::MAIN_SEPARATOR_STR;
    let mut parts = vec![root];
    parts.extend(organize.import_folders(&q, event, has_capture, d.missing_date));
    parts.push(name);
    Some(parts.join(sep))
}

/// The import source in a few words: a folder's name, a file's name, or "N files and folders".
pub fn source_summary(sources: &[String]) -> String {
    inspect_sources(sources).display()
}

/// Facts cached by the filesystem worker, formatted in the UI thread's active language.
/// Caching a translated String on the worker would always use its default language (English)
/// and also retain that language after the user changes the UI language.
#[derive(Clone)]
enum SourceSummary {
    Folder(String),
    File(String),
    Many { files: usize, folders: usize },
}

impl SourceSummary {
    fn display(&self) -> String {
        match self {
            Self::Folder(name) => crate::i18n::tr_format!("Folder “{}” (and its subfolders)", name),
            Self::File(name) => name.clone(),
            Self::Many { files, folders } => match (files, folders) {
                (_, 0) => crate::i18n::tr_format!("{} files", files),
                (0, f) => crate::i18n::tr_format!("{f} folders (and their subfolders)", f = f),
                (_, f) => crate::i18n::tr_format!("{} files and {f} folder{}", files, if *f == 1 { "" } else { "s" }, f = f),
            },
        }
    }
}

fn inspect_sources(sources: &[String]) -> SourceSummary {
    let name = |p: &str| std::path::Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().to_string());
    match sources {
        [one] if std::path::Path::new(one).is_dir() => SourceSummary::Folder(name(one)),
        [one] => SourceSummary::File(name(one)),
        many => {
            let folders = many.iter().filter(|p| std::path::Path::new(p.as_str()).is_dir()).count();
            SourceSummary::Many { files: many.len().saturating_sub(folders), folders }
        }
    }
}

/// A labelled row (fixed label column). What doesn't fit beside the label wraps: the options pane is narrow and only
/// scrolls down, so a long folder name must not push its buttons out of it.
fn field<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(78.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(78.0);
            ui.label(egui::RichText::new(crate::i18n::tr(label)).color(t.text_label));
        });
        ui.horizontal_wrapped(add).inner
    })
    .inner
}

#[cfg(test)]
#[path = "recipe_controls_flow_tests.rs"]
mod recipe_controls_flow_tests;

#[cfg(test)]
mod a11y_tests {
    use super::*;
    use craft::behavior::NavMove;
    use lightcraft_engine::import::ImportCandidate;

    #[test]
    fn candidate_label_appends_badge_text() {
        assert_eq!(candidate_label("IMG_0001.JPG", None), "IMG_0001.JPG");
        assert_eq!(candidate_label("IMG_0001.JPG", Some("Duplicate")), "IMG_0001.JPG, Duplicate");
        assert_eq!(candidate_label("bad.ARW", Some("Unreadable")), "bad.ARW, Unreadable");
    }

    #[test]
    fn next_importable_skips_unimportable_candidates() {
        let ok = |name: &str| ImportCandidate { name: name.into(), format: "JPG".into(), ..Default::default() };
        let bad = |name: &str| ImportCandidate { name: name.into(), format: "ARW".into(), error: Some("unreadable".into()), ..Default::default() };
        let d = ImportDialog::new(vec![ok("0.jpg"), bad("1.arw"), ok("2.jpg"), bad("3.arw"), ok("4.jpg")]);
        assert_eq!(next_importable(&d, 0, 2, NavMove::Forward), Some(2));
        assert_eq!(next_importable(&d, 2, 2, NavMove::Back), Some(0));
        assert_eq!(next_importable(&d, 0, 2, NavMove::Down), Some(2));
        assert_eq!(next_importable(&d, 2, 2, NavMove::Up), Some(0));
        assert_eq!(next_importable(&d, 0, 2, NavMove::Back), None);
        assert_eq!(next_importable(&d, 4, 2, NavMove::Forward), None);
        assert_eq!(next_importable_after(&d, 0, 2, &[NavMove::Forward, NavMove::Forward]), Some(4));
        assert_eq!(next_importable_after(&d, 0, 2, &[NavMove::Forward, NavMove::Back]), Some(0));
        assert_eq!(next_importable_after(&d, 2, 2, &[NavMove::Forward, NavMove::Forward]), Some(4));
    }
}
