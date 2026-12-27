//! Browsing in a second viewport. The main viewport owns its own scroll,
//! compare pair, survey animation, zoom, gesture state and canvas rect.

use super::{LightcraftApp, PhotoId, Rect, SecondView, Slot, json, pos2, vec2};
use crate::panels::{compare, detail, detail::host, grid as thumbnails};
use crate::theme::Tokens;
use crate::widgets::{announce_live, register_response};
use craft::theme::TypeRole;

/// Keep a focus stop one row beyond each edge for Tab and Shift+Tab.
/// Only visible thumbnails need painting or a cache entry.
pub(super) fn grid(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let (generation, ids) = app.session.visible_shared();
    if ids.is_empty() {
        announce_live(&ui.label(crate::i18n::tr("No photos to show")));
        return;
    }
    let width = (ui.available_width() - ui.spacing().scroll.allocated_width()).max(1.0);
    let columns = ((width / app.ui.thumb_size.max(1.0)).floor() as usize).clamp(1, ids.len());
    let edge = (width / columns as f32).min(app.ui.thumb_size * 1.5);
    let mut scroll = egui::ScrollArea::vertical().id_salt("second-grid").auto_shrink([false, false]);
    let active = app.session.active();
    let follow = thumbnails::follow_active(ui.ctx(), egui::Id::unique("second-grid-follow"), thumbnails::Seen::strip(app));
    // this grid has no date headers, so a new order only brings the active photo into view; a filter or stack
    // change does while it was on screen
    let position = active.and_then(|id| app.session.visible_position(generation, &ids, id));
    let seen_key = egui::Id::unique("second-grid-active-seen");
    let was_in_view = thumbnails::was_in_view(ui.ctx(), seen_key);
    let keep = follow == thumbnails::Follow::Rearranged && was_in_view;
    let follow = follow.scrolls(was_in_view);
    let offset_key = egui::Id::unique("second-grid-offset");
    if keep && let Some(index) = position {
        // set outright, as in the filmstrip, and only as far as needed from where the grid was
        let (pitch, height) = (edge + ui.spacing().item_spacing.y, ui.available_height());
        let top = (index / columns) as f32 * pitch;
        let was = ui.ctx().data(|d| d.get_temp::<f32>(offset_key)).unwrap_or(0.0);
        let total = (ids.len().div_ceil(columns) - 1) as f32 * pitch + edge;
        scroll = scroll.vertical_scroll_offset(was.max(top + edge - height).min(top).min(total - height).max(0.0));
    }
    scroll.show_viewport(ui, |ui, viewport| {
        ui.ctx().data_mut(|d| d.insert_temp(offset_key, viewport.top()));
        let rows = ids.len().div_ceil(columns);
        let pitch = edge + ui.spacing().item_spacing.y;
        let height = (rows - 1) as f32 * pitch + edge;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
        let step = (area.width() / columns as f32).min(edge);
        // as in the main grid: only as far as needed, so a clicked photo stays under the pointer
        if let Some(index) = position {
            let at = Rect::from_min_size(area.min + vec2((index % columns) as f32 * step, (index / columns) as f32 * pitch), vec2(step, edge));
            let scrolls = follow && !keep && !ui.clip_rect().contains_rect(at);
            if scrolls {
                ui.scroll_to_rect(at, None);
            }
            thumbnails::note_in_view(ui.ctx(), seen_key, scrolls, keep, ui.clip_rect().intersects(at));
        } else {
            // as in the filmstrip: a photo hidden from the grid is no longer on screen
            thumbnails::note_in_view(ui.ctx(), seen_key, false, false, false);
        }
        let (first, end) = crate::widgets::visible_rows(area.top(), pitch, rows, ui.clip_rect().expand2(vec2(0.0, pitch)));
        for row in first..end {
            for (i, &id) in ids.iter().skip(row * columns).take(columns).enumerate() {
                let cell = Rect::from_min_size(area.min + vec2(i as f32 * step, row as f32 * pitch), vec2(step, edge));
                tile(app, ui, id, cell, None);
            }
        }
        crate::panels::scroll_focus::reveal_focus(ui, egui::Id::unique("second-grid-focus"));
    });
    // When the main grid isn't open, this grid can be the only view scrolling through
    // the library. Trim here too, keeping the loupe's neighbours and both windows' requests.
    let main_grid = !app.ui.fullscreen && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid);
    if !main_grid && app.renderer.thumbs_over_limit() {
        let keep = active
            .filter(|_| app.ui.fullscreen || app.ui.view == crate::state::ViewMode::Detail)
            .map_or_else(Default::default, |id| detail::thumbs_around(app, id));
        app.renderer.evict_thumbs(&keep);
    }
}

/// The Compare pair the next draw shows: the stored pair while it still holds the active photo, is
/// selected and is live, else one chosen from the selection (and stored).
pub(super) fn pair(app: &mut LightcraftApp) -> Option<(PhotoId, PhotoId)> {
    if let Some((a, b)) = app.ui.second_compare
        && app.session.active().is_some_and(|id| id == a || id == b)
        && [a, b].into_iter().all(|id| app.session.selection.contains(id) && compare::live(app, id))
    {
        return Some((a, b));
    }
    app.ui.second_compare = compare::pair_for_selection(app);
    app.ui.second_compare
}

pub(super) fn tiles(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let area = ui.available_rect_before_wrap();
    let (photos, cells) = if app.ui.second_view == SecondView::Compare {
        let Some((a, b)) = pair(app) else {
            announce_live(&ui.label(crate::i18n::tr("Choose two photos to compare")));
            app.renderer.release_second_tiles();
            return;
        };
        let x = area.center().x;
        (vec![a, b], vec![Rect::from_min_max(area.min, pos2(x, area.bottom())), Rect::from_min_max(pos2(x, area.top()), area.max)])
    } else {
        let photos = compare::survey_photos(app);
        if photos.is_empty() {
            announce_live(&ui.label(crate::i18n::tr("Nothing to survey")));
            app.renderer.release_second_tiles();
            return;
        }
        if app.session.selection.ids.len() > photos.len() {
            announce_live(&ui.label(crate::i18n::tr_format!("Showing {} of {}", photos.len(), app.session.selection.ids.len())));
        }
        let aspects: Vec<_> = photos.iter().map(|&id| thumbnails::shape_of(&app.session.catalog, id)).collect();
        let cells = compare::survey::cells(&aspects, ui.available_rect_before_wrap());
        (photos, cells)
    };
    ui.allocate_rect(ui.available_rect_before_wrap(), egui::Sense::hover());
    // each photo keeps its slot (and so its render) while others join or leave
    let slots = app.renderer.assign_second_tiles(&photos);
    for ((&id, cell), i) in photos.iter().zip(cells).zip(slots) {
        tile(app, ui, id, cell, Some(Slot::SecondTile(i)));
    }
}

fn tile(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, cell: Rect, slot: Option<Slot>) {
    let Some(photo) = app.session.catalog.photo(id) else { return };
    let mut spoken = thumbnails::photo_spoken(&app.session.catalog, photo);
    let painted = (slot.is_some() || ui.is_rect_visible(cell)).then(|| photo.clone()).map(|photo| {
        let status = paint_tile(app, ui, &photo, cell, slot);
        (photo, status)
    });
    // (asked once the tile is painted, which is what requests its thumbnail; a render's wait has a pill of its own)
    if matches!(painted, Some((_, Painted::Thumbnail { .. }))) && thumbnails::thumb_loading(app, id) {
        spoken.push_str(&format!(", {}", crate::i18n::tr("Thumbnail loading")));
    }
    // A release can already be in this frame's input when the library changes.
    let key = ("second-photo", app.session.library_generation(), id.0);
    let hit = host::target(ui, key, cell, host::Target::new(spoken).selected(app.session.selection.contains(id)));
    // Synthetic pointer input goes to the main viewport. A separate native
    // window has its own coordinates and still handles its own physical input.
    if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
        register_response(format!("{}{}", super::PHOTO_WIDGET_PREFIX, id.0), cell, &hit);
    }
    // after the tile's own target, so the failure's hover text is on top of it
    if let Some((photo, status)) = painted {
        paint_status(app, ui, &photo, status);
    }
    if hit.clicked() {
        let m = ui.input(|i| i.modifiers);
        let result = if app.ui.view == crate::state::ViewMode::Compare {
            // Just as in the main filmstrip, the rating target must stay on screen.
            if m.command || m.shift {
                compare::select_with_modifier(app, id, !m.command)
            } else {
                app.run("compare.set", json!({"id":id.0, "keepSelection":slot.is_some()}))
            }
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

/// What [`paint_tile`] drew, for [`paint_status`] to say what is missing from it.
enum Painted {
    Thumbnail { rect: Rect, failure: Option<String> },
    Render { slot: Slot, area: Rect, drawn: Rect, requested: Option<u64> },
}

fn paint_tile(app: &mut LightcraftApp, ui: &egui::Ui, photo: &lightcraft_catalog::Photo, cell: Rect, slot: Option<Slot>) -> Painted {
    let id = photo.id;
    let t = Tokens::get(ui.ctx());
    let state = app.session.selection.state_of(id);
    let gap = compare::survey::GAP.min(cell.width().min(cell.height()) * 0.1);
    let mut image = cell.shrink(gap);
    let caption = ui.painter().layout_no_wrap(photo.file_name.clone(), Tokens::role(ui, TypeRole::Label), t.text);
    if image.height() > caption.size().y * 3.0 {
        let text = pos2(image.center().x - caption.size().x / 2.0, image.bottom() - caption.size().y);
        ui.painter().with_clip_rect(image).galley(text, caption, t.text);
        image.max.y = text.y - gap;
    }
    // Compare and Survey use a thumbnail while the fitted render loads.
    // Keep it visible to the main grid's eviction pass just like a Grid cell.
    app.renderer.second_grid.insert(id);
    if let Some(slot) = slot {
        compare::request_thumb(app, id);
        let (drawn, requested) = super::fit_photo(app, ui, id, image, slot);
        let drawn = drawn.unwrap_or(image);
        thumbnails::selection_ring(ui.painter(), &t, drawn, state);
        Painted::Render { slot, area: image, drawn, requested }
    } else {
        let flags = thumbnails::ThumbFlags { state, onscreen: true, ppp: ui.ctx().pixels_per_point(), aspect: thumbnails::photo_aspect(Some(photo)) };
        let (rect, failure) = thumbnails::paint_cell_thumbnail(app, ui.painter(), &t, id, image, flags);
        Painted::Thumbnail { rect, failure }
    }
}

/// Why a grid photo has no thumbnail, or that a tile's render is on its way or failed, as the
/// main window's grid and Compare say it.
fn paint_status(app: &LightcraftApp, ui: &mut egui::Ui, photo: &lightcraft_catalog::Photo, painted: Painted) {
    let id = photo.id;
    match painted {
        Painted::Thumbnail { rect, failure } => {
            if let Some(error) = failure {
                crate::thumb::second_failure(app, ui, photo, rect, error);
            }
        }
        Painted::Render { slot, area, drawn, requested } => {
            let r = &app.renderer;
            let key = r.textures.get(&slot).filter(|t| t.photo == id).map(|t| t.key);
            let dragging = app.session.interaction.is_some() && app.session.selection.active == Some(id);
            let coming = r.is_pending(slot) && !r.retrying(slot) && !dragging;
            let now = ui.input(|i| i.time);
            // (the wait belongs to the photo in the tile: one moved in starts its own)
            let rendering = ui.ctx().data_mut(|d| {
                let state = d.get_temp_mut_or(egui::Id::unique(("second-rendering", slot)), (id, None));
                detail::rendering_overdue_for(state, id, [key, None, None, None], coming, now, detail::RENDERING_AFTER_SECS)
            });
            let failed = requested
                .filter(|&wanted| !rendering && key != Some(wanted) && (!r.is_pending(slot) || r.retrying(slot)))
                .and_then(|wanted| r.failure_for_key(slot, id, wanted));
            let over = drawn.intersect(area);
            let over = if over.is_positive() { over } else { area };
            let Slot::SecondTile(i) = slot else { return };
            if let Some(e) = failed {
                detail::failed_pill(ui, app, photo, area, over, None, &format!("second:renderFailed:{i}"), e);
            } else if rendering {
                detail::loupe_pill(ui, area, over, None, &format!("second:rendering:{i}"), crate::i18n::tr("Rendering…"), false);
            }
        }
    }
}
