//! Browsing in a second viewport. The main viewport owns its own scroll,
//! compare pair, survey animation, zoom, gesture state and canvas rect.

use super::{LightcraftApp, PhotoId, Rect, SecondView, Slot, json, pos2, vec2};
use crate::panels::{compare, detail::host, grid as thumbnails};
use crate::theme::Tokens;
use crate::widgets::{announce_live, register_response};

/// Keep a focus stop one row beyond each edge for Tab and Shift+Tab.
/// Only visible thumbnails need painting or a cache entry.
pub(super) fn grid(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let ids = app.session.visible_shared().1;
    if ids.is_empty() {
        announce_live(&ui.label(crate::i18n::tr("No photos to show")));
        return;
    }
    let width = (ui.available_width() - ui.spacing().scroll.allocated_width()).max(1.0);
    let columns = ((width / app.ui.thumb_size.max(1.0)).floor() as usize).clamp(1, ids.len());
    let edge = (width / columns as f32).min(app.ui.thumb_size * 1.5);
    let mut scroll = egui::ScrollArea::vertical().id_salt("second-grid").auto_shrink([false, false]);
    let active = app.session.active();
    if thumbnails::follow_active(ui.ctx(), egui::Id::unique("second-grid-follow"), active, app.session.source)
        && let Some(index) = active.and_then(|id| ids.iter().position(|&p| p == id))
    {
        let top = (index / columns) as f32 * (edge + ui.spacing().item_spacing.y);
        scroll = scroll.vertical_scroll_offset((top - (ui.available_height() - edge).max(0.0) * 0.5).max(0.0));
    }
    scroll.show(ui, |ui| {
        let rows = ids.len().div_ceil(columns);
        let pitch = edge + ui.spacing().item_spacing.y;
        let height = (rows - 1) as f32 * pitch + edge;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
        let step = (area.width() / columns as f32).min(edge);
        let (first, end) = crate::widgets::visible_rows(area.top(), pitch, rows, ui.clip_rect().expand2(vec2(0.0, pitch)));
        for row in first..end {
            for (i, &id) in ids.iter().skip(row * columns).take(columns).enumerate() {
                let cell = Rect::from_min_size(area.min + vec2(i as f32 * step, row as f32 * pitch), vec2(step, edge));
                tile(app, ui, id, cell, None);
            }
        }
        crate::panels::scroll_focus::reveal_focus(ui, egui::Id::unique("second-grid-focus"));
    });
    // The main grid and Detail manage the same thumbnail cache. In other
    // views the second grid can be the only one scrolling through a library.
    if !matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid | crate::state::ViewMode::Detail)
        && app.renderer.thumb_textures() > 600
    {
        app.renderer.evict_thumbs(&Default::default(), 600);
    }
}

fn pair(app: &mut LightcraftApp) -> Option<(PhotoId, PhotoId)> {
    if let Some((a, b)) = app.ui.second_compare
        && app.session.active().is_some_and(|id| id == a || id == b)
        && [a, b].into_iter().all(|id| app.session.selection.contains(id) && compare::live(app, id))
    {
        return Some((a, b));
    }
    app.ui.second_compare = compare::pair_for_selection(app);
    app.ui.second_compare
}

pub(super) fn tiles(app: &mut LightcraftApp, ui: &mut egui::Ui) -> usize {
    let area = ui.available_rect_before_wrap();
    let (photos, cells) = if app.ui.second_view == SecondView::Compare {
        let Some((a, b)) = pair(app) else {
            announce_live(&ui.label(crate::i18n::tr("Choose two photos to compare")));
            return 0;
        };
        let x = area.center().x;
        (vec![a, b], vec![Rect::from_min_max(area.min, pos2(x, area.bottom())), Rect::from_min_max(pos2(x, area.top()), area.max)])
    } else {
        let photos = compare::survey_photos(app);
        if photos.is_empty() {
            announce_live(&ui.label(crate::i18n::tr("Nothing to survey")));
            return 0;
        }
        if app.session.selection.ids.len() > photos.len() {
            announce_live(&ui.label(crate::i18n::tr_format!("Showing {} of {}", photos.len(), app.session.selection.ids.len())));
        }
        let aspects: Vec<_> = photos.iter().map(|&id| thumbnails::shape_of(&app.session.catalog, id)).collect();
        let cells = compare::survey::cells(&aspects, ui.available_rect_before_wrap());
        (photos, cells)
    };
    ui.allocate_rect(ui.available_rect_before_wrap(), egui::Sense::hover());
    for (i, (&id, cell)) in photos.iter().zip(cells).enumerate() {
        tile(app, ui, id, cell, Some(Slot::SecondTile(i)));
    }
    photos.len()
}

fn tile(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, cell: Rect, slot: Option<Slot>) {
    let Some(photo) = app.session.catalog.photo(id) else { return };
    let spoken = thumbnails::cell_description(app, photo);
    if slot.is_some() || ui.is_rect_visible(cell) {
        let photo = photo.clone();
        paint_tile(app, ui, &photo, cell, slot);
    }
    let hit = host::target(ui, ("second-photo", id.0), cell, host::Target::new(spoken).selected(app.session.selection.contains(id)));
    register_response(format!("secondPhoto:{}", id.0), cell, &hit);
    if hit.clicked() {
        let m = ui.input(|i| i.modifiers);
        let result = if app.ui.view == crate::state::ViewMode::Compare {
            // Just as in the main filmstrip, the rating target must stay on screen.
            if m.command || m.shift { compare::select_with_modifier(app, id, !m.command) } else { app.run("compare.set", json!({"id":id.0})) }
        } else {
            let mode = if m.command {
                "toggle"
            } else if m.shift {
                "range"
            } else if slot.is_some() {
                "add"
            } else {
                "replace"
            };
            app.run("library.select", json!({"ids":[id],"mode":mode}))
        };
        if let Err(e) = result {
            app.toast(ui.ctx(), e);
        }
    }
}

fn paint_tile(app: &mut LightcraftApp, ui: &egui::Ui, photo: &lightcraft_catalog::Photo, cell: Rect, slot: Option<Slot>) {
    let id = photo.id;
    let t = Tokens::get(ui.ctx());
    let state = app.session.selection.state_of(id);
    let gap = compare::survey::GAP.min(cell.width().min(cell.height()) * 0.1);
    let mut image = cell.shrink(gap);
    let caption = ui.painter().layout_no_wrap(photo.file_name.clone(), t.font(12.0), t.text);
    if image.height() > caption.size().y * 3.0 {
        let text = pos2(image.center().x - caption.size().x / 2.0, image.bottom() - caption.size().y);
        ui.painter().with_clip_rect(image).galley(text, caption, t.text);
        image.max.y = text.y - gap;
    }
    if let Some(slot) = slot {
        compare::request_thumb(app, id);
        let drawn = super::fit_photo(app, ui, id, image, slot).unwrap_or(image);
        thumbnails::selection_ring(ui.painter(), &t, drawn, state);
    } else {
        app.renderer.second_grid.insert(id);
        let flags = thumbnails::ThumbFlags { state, onscreen: true, ppp: ui.ctx().pixels_per_point(), aspect: thumbnails::photo_aspect(Some(photo)) };
        let _ = thumbnails::paint_cell_thumbnail(app, ui.painter(), &t, id, image, flags);
    }
}
