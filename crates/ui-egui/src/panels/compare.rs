//! Culling views: **Compare** (the "select" and a "candidate" side by side or stacked, with synced zoom and
//! pan) and **Survey** (the selected photos tiled). Rating, flag and label keys act on the active
//! photo only here, and with Auto Advance on they move to the next candidate / photo.

use craft::ui::contract::{Props as _, Show as _};
use craft::ui::menu::MenuItem;
use egui::{Align2, Color32, Rect, Stroke, pos2, vec2};
use lightcraft_catalog::{Flag, PhotoId};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::render::Slot;
use crate::state::{Dialog, PreviewSelection, ViewMode, Zoom};
use crate::theme::Tokens;
use crate::widgets::register;
use craft::theme::TypeRole;

pub mod survey;

#[cfg(test)]
#[path = "compare_external155_tests.rs"]
mod compare_external155_tests;

/// Most photos a survey shows.
pub const SURVEY_MAX: usize = 48;

/// Compare or Survey.
pub fn culling(app: &LightcraftApp) -> bool {
    matches!(app.ui.view, ViewMode::Compare | ViewMode::Survey)
}

/// The (select, candidate) pair, repaired or chosen if needed: the active photo against the next
/// selected photo, else against its neighbour in the view.
/// A photo that can be shown or pinned: in the catalog and not in Recently Deleted.
pub fn live(app: &LightcraftApp, id: PhotoId) -> bool {
    app.session.catalog.photo(id).is_some_and(|p| !p.deleted)
}

pub fn compare_pair(app: &mut LightcraftApp) -> Option<(PhotoId, PhotoId)> {
    if let Some((a, b)) = app.ui.compare {
        let (a, b) = (PhotoId(a), PhotoId(b));
        if a != b && live(app, a) && live(app, b) {
            return Some((a, b));
        }
    }
    let (sel, cand) = pair_for_selection(app)?;
    app.ui.compare = Some((sel.0, cand.0));
    Some((sel, cand))
}

/// A pair for a new comparison, without opening it in the main view.
pub(super) fn pair_for_selection(app: &mut LightcraftApp) -> Option<(PhotoId, PhotoId)> {
    let vis = app.session.visible_shared().1;
    let sel = app.session.active().or(vis.first().copied())?;
    let cand = app.session.selection.ids.iter().copied().find(|x| *x != sel).or_else(|| {
        let i = vis.iter().position(|x| *x == sel)?;
        vis.get(i + 1).or(i.checked_sub(1).and_then(|j| vis.get(j))).copied()
    })?;
    Some((sel, cand))
}

/// Enter Compare with the current selection (the active photo becomes the select).
pub fn enter_compare(app: &mut LightcraftApp) -> Result<Value, String> {
    app.ui.compare = None;
    let (a, b) = compare_pair(app).ok_or("Compare needs at least two photos")?;
    app.ui.view = ViewMode::Compare;
    // the candidate is active: rating/flag keys judge it against the select
    select_pair(app, a, b, b, false)?;
    Ok(json!({"select": a.0, "candidate": b.0}))
}

fn select_pair(app: &mut LightcraftApp, a: PhotoId, b: PhotoId, active: PhotoId, keep_selection: bool) -> Result<(), String> {
    let selection = if keep_selection {
        // Survey and the second comparison are drawn from this selection. Add both
        // sides, ending on the rating target, without replacing the other tiles.
        let other = if active == a { b } else { a };
        json!({"ids": [other, active], "mode": "add"})
    } else {
        json!({"ids": [a, b], "active": active})
    };
    let selected = app.session.execute("library.select", &selection);
    // NotSaved leaves the new selection in memory. Keep the rating target
    // visible even if saving an automatic version of the previous photo failed.
    if matches!(selected, Ok(_) | Err(lightcraft_engine::EngineError::NotSaved(_))) {
        app.ui.compare = Some((a.0, b.0));
    }
    selected.map(|_| ()).map_err(|e| e.to_string())
}

/// Move the candidate `d` photos through the view (skipping the select); it becomes active.
pub fn compare_step(app: &mut LightcraftApp, d: isize) -> Result<Value, String> {
    let (sel, cand) = compare_pair(app).ok_or("nothing to compare")?;
    let vis: Vec<PhotoId> = app.session.visible_cloned().into_iter().filter(|x| *x != sel).collect();
    let Some(i) = vis.iter().position(|x| *x == cand).or(if vis.is_empty() { None } else { Some(0) }) else { return Ok(Value::Null) };
    let j = (i as isize + d).clamp(0, vis.len() as isize - 1) as usize;
    select_pair(app, sel, vis[j], vis[j], false)?;
    Ok(json!({"candidate": vis[j].0}))
}

pub fn swap(app: &mut LightcraftApp) -> Result<Value, String> {
    let (a, b) = compare_pair(app).ok_or("nothing to compare")?;
    let active = app.session.active().unwrap_or(b);
    select_pair(app, b, a, active, false)?;
    Ok(Value::Null)
}

/// Show photo `id` on one side of the pair: `side` "select" or "candidate", else the side that is
/// active (the one the Edit panel and the rating keys act on). A photo already on the other side
/// swaps the two. The photo becomes the active one, so what is edited is always on screen.
pub fn set_photo(app: &mut LightcraftApp, id: PhotoId, side: Option<&str>, keep_selection: bool) -> Result<Value, String> {
    if app.session.catalog.photo(id).is_none_or(|p| p.deleted) {
        return Err(format!("no photo {}", id.0));
    }
    let (sel, cand) = compare_pair(app).ok_or("nothing to compare")?;
    let to_select = match side {
        Some("select") => true,
        Some("candidate") => false,
        Some(other) => return Err(format!("unknown side `{other}` (select or candidate)")),
        None => app.session.active() == Some(sel),
    };
    let (a, b) = match (to_select, id == sel, id == cand) {
        (true, _, true) | (false, true, _) => (cand, sel),
        (_, true, _) | (_, _, true) => (sel, cand),
        (true, false, false) => (id, cand),
        (false, false, false) => (sel, id),
    };
    select_pair(app, a, b, id, keep_selection)?;
    Ok(json!({"select": a.0, "candidate": b.0}))
}

/// A ⌘/Ctrl-click (`range: false`, toggles the photo) or Shift-click (`range: true`, extends
/// from the active photo) on the filmstrip in Compare: the selection changes as it does in the
/// grid, but the two photos shown stay selected and the active one stays active, so the photo the
/// rating keys act on is still on screen (#744). A plain click is [`set_photo`].
pub fn select_with_modifier(app: &mut LightcraftApp, id: PhotoId, range: bool) -> Result<Value, String> {
    if app.session.catalog.photo(id).is_none_or(|p| p.deleted) {
        return Err(format!("no photo {}", id.0));
    }
    let (sel, cand) = compare_pair(app).ok_or("nothing to compare")?;
    let mut next = app.session.selection.clone();
    if range {
        next.extend_to(id, &app.session.visible_cloned());
    } else {
        next.toggle(id);
    }
    for shown in [sel, cand] {
        if !next.contains(shown) {
            next.ids.push(shown);
        }
    }
    let active = app.session.selection.active.filter(|a| next.contains(*a)).unwrap_or(cand);
    let ids: Vec<u64> = next.ids.iter().map(|p| p.0).collect();
    app.session.execute("library.select", &json!({"ids": ids, "active": active.0})).map_err(|e| e.to_string())
}

/// The candidate becomes the select; the next photo becomes the candidate.
pub fn make_select(app: &mut LightcraftApp) -> Result<Value, String> {
    let (_, b) = compare_pair(app).ok_or("nothing to compare")?;
    let vis = app.session.visible_cloned();
    let i = vis.iter().position(|x| *x == b).unwrap_or(0);
    let next = vis.iter().skip(i + 1).chain(vis.iter().take(i).rev()).copied().find(|x| *x != b).ok_or("no next photo")?;
    select_pair(app, b, next, next, false)?;
    Ok(json!({"select": b.0, "candidate": next.0}))
}

/// The photos a survey shows: the selection (in view order), or the active photo alone.
pub fn survey_photos(app: &mut LightcraftApp) -> Vec<PhotoId> {
    // Both windows can draw this selection every frame. Stop when the tiles
    // are full instead of comparing every visible photo with every selection.
    let vis = app.session.visible_shared().1;
    let sel = &app.session.selection;
    let mut remaining: std::collections::HashSet<_> = sel.ids.iter().copied().collect();
    let mut photos = Vec::new();
    for &id in vis.iter() {
        if photos.len() == SURVEY_MAX || remaining.is_empty() {
            break;
        }
        if remaining.remove(&id) {
            photos.push(id);
        }
    }
    // Hidden photos (e.g. inside a collapsed stack) follow in selection order.
    let slots = SURVEY_MAX - photos.len();
    photos.extend(sel.ids.iter().copied().filter(|&id| remaining.contains(&id) && app.session.catalog.photo(id).is_some()).take(slots));
    if photos.is_empty() {
        photos.extend(app.session.active());
    }
    photos
}

/// Move the active photo `d` steps within the survey.
pub fn survey_step(app: &mut LightcraftApp, d: isize) -> Result<Value, String> {
    let v = survey_photos(app);
    if v.is_empty() {
        return Ok(Value::Null);
    }
    let i = app.session.selection.active.and_then(|a| v.iter().position(|x| *x == a)).unwrap_or(0);
    let j = (i as isize + d).clamp(0, v.len() as isize - 1) as usize;
    app.session.selection.active = Some(v[j]);
    Ok(json!({"active": v[j].0}))
}

/// Entering and leaving preview change the implicit edit target. Don't let
/// the normal selection hook mistake that switch for an external selection.
/// Leaving an edited photo can fail to save a version after the selection
/// changed in memory. Keep the original target and the shortlist for retry.
fn select_for_preview(app: &mut LightcraftApp, params: Value) -> Result<(), String> {
    let s = &app.session;
    let before = (s.selection.clone(), s.previous_active, s.active_mask, s.active_spot);
    let preview = std::mem::take(&mut app.ui.preview_selection);
    let result = app.run("library.select", params);
    app.ui.preview_selection = preview;
    if let Err(e) = result {
        let s = &mut app.session;
        (s.selection, s.previous_active, s.active_mask, s.active_spot) = before;
        return Err(e);
    }
    // A confirmation only applies to the photos selected when it was opened.
    if matches!(app.ui.dialog, Some(Dialog::ConfirmDelete { .. })) {
        app.ui.dialog = None;
    }
    Ok(())
}

/// An earlier attempt may already have queued the edit or auto-version.
/// A selection command with no new edits can succeed even if that write
/// still fails. Retry it before changing the target or leaving preview.
fn finish_preview_edit(app: &mut LightcraftApp) -> Result<(), String> {
    if app.session.unsaved().is_some() {
        app.session.persist().map_err(|e| e.to_string())?;
    }
    if app.session.interaction.is_some() {
        app.run("develop.endInteraction", json!({}))?;
    }
    Ok(())
}

pub(crate) fn begin_preview(app: &mut LightcraftApp, view: ViewMode) -> Result<PreviewSelection, String> {
    if !matches!(view, ViewMode::PhotoGrid | ViewMode::SquareGrid | ViewMode::Detail) || app.session.selection.ids.len() < 2 {
        return Ok(PreviewSelection::default());
    }
    finish_preview_edit(app)?;
    let order = app.session.selection.ids.clone();
    let Some(&first) = order.first() else { return Ok(PreviewSelection::default()) };
    let members: std::collections::HashSet<_> = order.iter().copied().collect();
    let active = app.session.active().filter(|id| members.contains(id)).unwrap_or(first);
    select_for_preview(app, json!({"ids":[active]}))?;
    Ok(PreviewSelection { library: app.session.library_generation(), order, members })
}

/// Restore the shortlist in selection order, without bringing back a photo that
/// was removed from the album, deleted, or filtered out during the preview.
pub(crate) fn finish_preview(app: &mut LightcraftApp) -> Result<(), String> {
    // Saving an interaction can fail after a command's in-memory changes.
    // Finish it separately, before the one-photo selection can be replaced.
    if app.ui.previewing_selection() {
        finish_preview_edit(app)?;
    }
    let preview = &app.ui.preview_selection;
    if !preview.order.is_empty() && preview.library == app.session.library_generation() {
        let visible: std::collections::HashSet<_> = app.session.visible().iter().copied().filter(|id| preview.members.contains(id)).collect();
        if !visible.is_empty() {
            let order: Vec<_> = preview.order.iter().filter(|id| visible.contains(id)).copied().collect();
            let active = app.session.active().filter(|id| visible.contains(id));
            select_for_preview(app, json!({"ids":order, "active":active}))?;
        }
    }
    app.ui.end_preview();
    Ok(())
}

/// A deletion or a rating that takes the photo out of the view can activate
/// an unselected neighbour. Keep the next action inside the shortlist.
pub(crate) fn after_preview_command(app: &mut LightcraftApp, command: &str) {
    let preview = &app.ui.preview_selection;
    let active = app.session.active();
    // The active photo and the implicit edit target can be set independently.
    let in_preview = active.is_some_and(|id| preview.members.contains(&id) && app.session.selection.ids.as_slice() == [id]);
    if preview.library != app.session.library_generation() || app.session.selection.ids.len() > 1 || (command.starts_with("library.") && !in_preview)
    {
        // A different library or a new explicit selection supersedes the old shortlist.
        app.ui.end_preview();
        return;
    }
    let left_view = matches!(command, "photo.restore" | "album.removePhotos" | "album.toggleTarget")
        && active.is_some_and(|id| !app.session.visible().contains(&id));
    if (!in_preview || left_view)
        && let Err(e) = preview_step(app, true, 1)
    {
        app.ui.end_preview();
        app.toast_error(&app.tasks.repaint.clone().unwrap_or_default(), e);
    }
}

/// Full-screen preview keeps the selection made when it opened. Walk it in the current
/// view's order, skipping photos that have since been filtered out or removed. As with
/// ordinary Next and Previous, stay on the end photo instead of wrapping.
pub(crate) fn preview_step(app: &mut LightcraftApp, forward: bool, steps: usize) -> Result<Value, String> {
    let order = app.session.visible_shared().1;
    let selected = &app.ui.preview_selection.members;
    let active = app.session.active();
    let current = active.and_then(|id| order.iter().position(|p| *p == id));
    let in_preview = |id: &PhotoId| selected.contains(id);
    let target = if forward {
        order[current.map_or(0, |i| i + 1)..]
            .iter()
            .copied()
            .filter(in_preview)
            .take(steps)
            .last()
            .or_else(|| order.iter().rev().copied().find(in_preview))
    } else {
        order[..current.unwrap_or(order.len())]
            .iter()
            .rev()
            .copied()
            .filter(in_preview)
            .take(steps)
            .last()
            .or_else(|| order.iter().copied().find(in_preview))
    };
    if let Some(id) = target {
        if Some(id) != active || app.session.selection.ids.as_slice() != [id] {
            app.run("library.select", json!({"ids":[id.0]}))?;
        }
    } else {
        // The last shortlisted photo has left the view.
        app.ui.end_preview();
        app.run("library.select", json!({"ids":[]}))?;
    }
    Ok(json!({"active":app.session.active().map(|id| id.0)}))
}

/// After rating/flagging with Auto Advance: next candidate (Compare), next photo in the survey,
/// else the next photo in the view. `was` is the active photo before the rating: a rating that took
/// it out of the view made the photo after it active already, and that is the next one (#2312).
pub fn advance(app: &mut LightcraftApp, was: Option<PhotoId>) {
    if app.ui.previewing_selection() {
        let current = app.session.active();
        if current == was || current.is_none_or(|id| !app.ui.preview_selection.members.contains(&id)) {
            let _ = preview_step(app, true, 1);
        }
        return;
    }
    let _ = match app.ui.view {
        ViewMode::Compare => compare_step(app, 1),
        ViewMode::Survey => survey_step(app, 1),
        _ if app.session.active() != was => Ok(Value::Null),
        _ => app.session.execute("library.next", &json!({})).map_err(|e| e.to_string()),
    };
}

/// In the culling views, point a photo command at the active photo only (not the whole selection).
pub fn target_active(app: &LightcraftApp, params: &mut Value) {
    if culling(app)
        && params.get("ids").is_none()
        && let Some(a) = app.session.active()
    {
        params["ids"] = json!([a.0]);
    }
}

fn area_and_filmstrip(app: &mut LightcraftApp, ui: &mut egui::Ui) -> Rect {
    let full = ui.max_rect();
    let film_h = if app.ui.filmstrip { crate::state::film_height(app.ui.film_height, full.height()) } else { 0.0 };
    let canvas = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - film_h));
    app.canvas_rect = Some(canvas);
    if app.ui.filmstrip {
        super::detail::filmstrip(app, ui, Rect::from_min_max(pos2(full.left(), canvas.bottom()), full.max), full.height());
    }
    canvas
}

/// Ask for the render of a tile (about `want` pixels on its long edge) and for the thumbnail shown meanwhile.
fn request_tile_renders(app: &mut LightcraftApp, id: PhotoId, slot: Slot, want: usize, aspect: f32) {
    let (rw, rh) = if aspect >= 1.0 { (want, (want as f32 / aspect) as usize) } else { ((want as f32 * aspect) as usize, want) };
    if let Some(job) = app.session.render_job(id, rw.max(8), rh.max(8), false, true) {
        app.renderer.request(slot, job, 60);
    }
    request_thumb(app, id);
}

/// Ask for the thumbnail a tile shows until its render is there.
pub(crate) fn request_thumb(app: &mut LightcraftApp, id: PhotoId) {
    app.renderer.thumb_asked(id);
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    let bucket = lightcraft_engine::media::thumb_bucket(256);
    // (a thumbnail already failed at this size is not asked again: asking would replace the filmstrip's failure with the same one)
    if app.renderer.thumb_failed_as_is(&photo, bucket) {
        return;
    }
    // A thumbnail already shown, or one on its way at another size (the filmstrip's, 512 px on a 2x
    // display), is a stand-in good enough for the tile until its render is there. Asking for 256 px
    // regardless replaced the filmstrip's request, which asked again once the 256 px one arrived,
    // so both sizes were rendered every frame.
    let shown = app.renderer.thumb(id).is_some();
    if app.renderer.thumb_current(&photo, bucket, 30) || app.renderer.thumb_pending_other_bucket(&photo, bucket, if shown { 0 } else { 30 }) {
        return;
    }
    if let Some(job) = app.session.thumb_job(id, 256) {
        // recorded as the grid records its own, so a failure here is held for this size like the grid's
        app.renderer.remember_thumb(&photo, bucket, job.key, false, 30);
        app.renderer.request(Slot::Thumb(id), job, 30);
    }
}

/// Survey always fits; interactive panes use the mode after this frame's zoom gesture.
fn tile_texture_zoom(app: &mut LightcraftApp, slot: Slot, zoom: Zoom) -> Zoom {
    let zoom = if matches!(app.ui.view, ViewMode::Compare | ViewMode::Reference) { app.ui.zoom } else { zoom };
    app.renderer.set_texture_zoom(slot, zoom);
    if let Slot::Compare(i) = slot {
        app.renderer.set_texture_zoom(Slot::CompareRegion(i), zoom);
    }
    zoom
}

/// The photo's frame as shown: cropped, rotated and lens-corrected.
fn frame_of(photo: &lightcraft_catalog::Photo) -> lightcraft_pipeline::geometry::Frame {
    lightcraft_pipeline::geometry::Frame::with_lens(
        photo.width.max(1) as usize,
        photo.height.max(1) as usize,
        &photo.develop,
        true,
        photo.embedded_lens.as_deref(),
    )
}

/// Pinch, scroll or drag a Compare or Reference pane's photo (`img`, in `area`). While that moves the view, and for
/// [`crate::region::HOLD_SECS`] after, no new windows are asked for ([`request_window`]). Returns whether a pinch or
/// scroll moved the photo in this frame; a drag shows in the next.
fn navigate_tile(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, area: Rect, img: Rect, aspect: f32, native: [usize; 2]) -> bool {
    let now = ui.input(|i| i.time);
    let gesture = super::detail::navigate_gesture(app, ui, resp, area, img, native);
    let mut moved = gesture;
    if !gesture && resp.dragged() {
        super::detail::pan_image(app, area, img, resp.drag_delta());
        // Motion is what is drawn: the pan itself also changes by a rounding error under a button held still, and
        // from past the photo's edge to the edge the photo is already drawn at.
        let next = super::detail::fit_rect(area, aspect, app.ui.zoom, native, ui.ctx().pixels_per_point(), app.ui.pan);
        moved = next.min.distance(img.min) > 0.01;
    }
    if moved {
        app.compare_hold_until = now + crate::region::HOLD_SECS;
    }
    // Asked on every held frame: the motion's own frames repaint at once, which drops a later wake.
    if app.compare_hold_until > now {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(crate::region::HOLD_SECS));
    }
    gesture
}

/// Draw one photo fitted into `area` (rendered at its display size into `slot`), with its caption
/// strip below. Returns the image rect and the click/drag response.
fn photo_tile(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    id: PhotoId,
    slot: Slot,
    area: Rect,
    label: &str,
    zoom: Zoom,
) -> (Rect, Rect, super::detail::host::HostOutput) {
    let t = Tokens::get(ui.ctx());
    let ppp = ui.ctx().pixels_per_point();
    // The pane is a control over a painted photo: it clicks (select, double-click zoom), drags (pan) and takes the
    // menu. It is a Tab stop, as it was: a context menu opened from a target the keyboard cannot reach would not hand
    // its Escape back to the menu.
    let resp = super::detail::host::target(
        ui,
        ("cull-tile", slot_index(slot), id.0),
        area,
        super::detail::host::Target::new(app.session.catalog.photo(id).map(|p| p.file_name.clone()).unwrap_or_default()).drag(),
    );
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return (area, area, resp) };
    let caption_h = 26.0;
    let img_area = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - caption_h));
    let frame = frame_of(&photo);
    let aspect = frame.aspect() as f32;
    let native = super::detail::output_px(&frame);
    let mut img = super::detail::fit_rect(img_area, aspect, zoom, native, ppp, app.ui.pan);
    if matches!(app.ui.view, ViewMode::Compare | ViewMode::Reference) && navigate_tile(app, ui, &resp, img_area, img, aspect, native) {
        img = super::detail::fit_rect(img_area, aspect, app.ui.zoom, native, ppp, app.ui.pan);
    }
    let zoom = tile_texture_zoom(app, slot, zoom);
    let texture_side = super::detail::texture_side(ui.ctx());
    let want =
        (img.width().max(img.height()).min(img_area.width().max(img_area.height()) * 4.0) * ppp).min(2560.0_f32.min(texture_side as f32)) as usize;
    // a gliding survey tile asks for its render once it has landed, not one per size it passes on
    // the way, and for its thumbnail (one size) meanwhile; tiles that stay put render as usual
    if app.ui.view == ViewMode::Survey && app.survey_motion.gliding(id, ui.input(|i| i.time)) {
        request_thumb(app, id);
    } else {
        request_tile_renders(app, id, slot, want, aspect);
    }
    // zoomed past what that render holds (1:1 to check focus): the part on screen as a window, as
    // in the loupe. Compare and Reference only; Survey tiles are fit views.
    let pane = match slot {
        Slot::Compare(i) if i < WINDOW_PANES && matches!(app.ui.view, ViewMode::Compare | ViewMode::Reference) => Some(i),
        _ => None,
    };
    let shown_aspect = app.renderer.textures.get(&slot).filter(|x| x.photo == id).map(|t| t.size[0].max(1) as f32 / t.size[1].max(1) as f32);
    let window = pane.and_then(|i| {
        let tile = TileView {
            pane: i,
            id,
            img,
            visible: img_area,
            aspect,
            native_long: native[0].max(native[1]),
            whole_edge: want,
            ppp,
            texture_side,
            now: ui.input(|i| i.time),
        };
        let plain = shown_aspect.is_none_or(|a| crate::region::same_aspect(a, aspect));
        let view = if plain { request_window(app, &tile) } else { None };
        app.compare_windows[i as usize] = view;
        if view.is_none() {
            app.compare_tiles.retain(|(p, _), _| *p != i);
            app.renderer.release(Slot::CompareRegion(i));
        }
        view.map(|_| i)
    });
    let p = ui.painter_at(img_area);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let mut display = img;
    if let Some(tex) = app.renderer.textures.get(&slot).filter(|x| x.photo == id) {
        let texture_aspect = tex.size[0].max(1) as f32 / tex.size[1].max(1) as f32;
        display = super::detail::fit_rect(img_area, texture_aspect, zoom, native, ppp, app.ui.pan);
        p.image(tex.id(), display, uv, Color32::WHITE);
        if let Some(i) = window {
            draw_window(&p, app, i, id, photo.develop.hash64(), img);
        }
    } else if let Some(tex) = app.renderer.textures.get(&Slot::Thumb(id)) {
        let texture_aspect = tex.size[0].max(1) as f32 / tex.size[1].max(1) as f32;
        display = super::detail::fit_rect(img_area, texture_aspect, zoom, native, ppp, app.ui.pan);
        p.image(tex.id(), display, uv, Color32::WHITE);
    } else {
        p.rect_filled(img.intersect(img_area), 0.0, t.skeleton);
    }
    if photo.flag == Flag::Reject {
        p.rect_filled(display, 0.0, t.shade(110));
    }
    let grid = app.ui.view == ViewMode::Survey && app.ui.composition_grid;
    super::detail::composition_grid(&p, &t, grid.then_some(display));
    if app.ui.settings.focus_point {
        super::detail::draw_focus_point(&p, display, &photo, &format!("compare:focusPoint:{}", id.0));
    }
    let active = app.session.selection.active == Some(id);
    if active {
        super::grid::selection_ring(&p, &t, display.intersect(img_area.shrink(3.0)), lightcraft_engine::SelectionState::Active);
    }
    // Compare and Reference are where sharpness is judged: as in the loupe, say when what is on
    // screen isn't the render on its way (a thumbnail, the last render after an edit, a magnified
    // frame under its window), or when that render failed
    if matches!(app.ui.view, ViewMode::Compare | ViewMode::Reference) {
        let i = slot_index(slot);
        let r = &app.renderer;
        let mine = |s: Slot| r.textures.get(&s).filter(|t| t.photo == id).map(|t| t.key);
        let waits = |s: Slot| r.is_pending(s) && !r.retrying(s);
        // a slider drag on this photo: Compare has no drafts, so its render can't keep up until the drag ends
        let dragging = app.session.interaction.is_some() && app.session.selection.active == Some(id);
        let coming = (waits(slot) && !dragging) || (window.is_some() && waits(Slot::CompareRegion(i)));
        let keys = [mine(slot), mine(Slot::CompareRegion(i)), None, None];
        let now = ui.input(|i| i.time);
        // (the wait belongs to the photo in the pane: one moved in starts its own)
        let rendering = ui.ctx().data_mut(|d| {
            let state = d.get_temp_mut_or(egui::Id::unique(("compare-rendering", i)), (id, None));
            super::detail::rendering_overdue_for(state, id, keys, coming, now, super::detail::RENDERING_AFTER_SECS)
        });
        let failed = (!rendering && mine(slot).is_none() && (!r.is_pending(slot) || r.retrying(slot))).then(|| r.failure_of(slot, id)).flatten();
        let over = display.intersect(img_area);
        let over = if over.is_positive() { over } else { img_area };
        if let Some(e) = failed {
            super::detail::failed_pill(ui, app, &photo, img_area, over, None, &format!("compare:renderFailed:{i}"), e);
        } else if rendering {
            super::detail::loupe_pill(ui, img_area, over, None, &format!("compare:rendering:{i}"), crate::i18n::tr("Rendering…"), false);
        }
    }
    // caption: label · file name · stars · flag · colour label
    // caption right under the image (at the bottom when zoomed in)
    let cap_top = (display.bottom() + 2.0).min(img_area.bottom());
    let cap = Rect::from_min_max(pos2(img.left().max(area.left()), cap_top), pos2(area.right(), cap_top + caption_h));
    let pt = ui.painter();
    let mut x = cap.left() + 4.0;
    if !label.is_empty() {
        let g =
            pt.layout_no_wrap(crate::i18n::tr(label).to_string(), Tokens::role(ui, TypeRole::BodyStrong), if active { t.text } else { t.text_label });
        pt.galley(pos2(x, cap.center().y - g.size().y / 2.0), g.clone(), t.text);
        x += g.size().x + 10.0;
    }
    let name = photo.copy_name.as_ref().map(|c| format!("{} ({c})", photo.file_name)).unwrap_or(photo.file_name.clone());
    let g = pt.layout_no_wrap(name, Tokens::role(ui, TypeRole::Label), t.text_dim);
    let name_w = g.size().x;
    if x + name_w + 110.0 < cap.right() {
        pt.galley(pos2(x, cap.center().y - g.size().y / 2.0), g, t.text_dim);
        x += name_w + 10.0;
    }
    for i in 0..5u8 {
        let filled = i < photo.rating;
        let r = Rect::from_min_size(pos2(x + i as f32 * 13.0, cap.center().y - 6.0), vec2(12.0, 12.0));
        if r.right() < cap.right() {
            crate::rating::paint_star(pt, r, filled, if filled { t.star } else { t.icon.gamma_multiply(0.6) });
        }
    }
    x += 5.0 * 13.0 + 4.0;
    let fr = Rect::from_min_size(pos2(x, cap.center().y - 7.0), vec2(14.0, 14.0));
    match photo.flag {
        Flag::Pick if fr.right() < cap.right() => paint(pt, fr, Icon::FlagPickFilled, t.pick),
        Flag::Reject if fr.right() < cap.right() => paint(pt, fr, Icon::FlagReject, t.reject),
        _ => {}
    }
    // the colour label as a dot, so labelling while culling shows on the photo (#2398)
    let lr = Rect::from_min_size(pos2(fr.right() + 6.0, cap.center().y - 5.0), vec2(10.0, 10.0));
    if let Some(l) = photo.label
        && lr.right() < cap.right()
    {
        pt.circle_filled(lr.center(), 5.0, super::grid::label_color(l));
        register(ui, format!("cull:{}:label", id.0), lr);
    }
    register(ui, format!("cull:{}", id.0), display);
    // The frame rect the window was requested in (`img`) and the texture's rect (`display`): they
    // differ when the texture's aspect differs from the frame's. The first is the window's
    // reference, the second is the photo as painted.
    (img, display, resp)
}

/// Panes that get window renders: Compare's Select and Candidate, Reference's two sides.
const WINDOW_PANES: u8 = 2;

/// One pane of Compare or Reference, as [`request_window`] needs it.
struct TileView {
    pane: u8,
    id: PhotoId,
    /// The rect the photo is drawn in (the zoomed frame).
    img: Rect,
    /// The area whose pixels are on screen.
    visible: Rect,
    aspect: f32,
    /// The photo's own long edge as shown.
    native_long: usize,
    /// Long edge of the pane's whole-frame render.
    whole_edge: usize,
    ppp: f32,
    texture_side: usize,
    /// The frame's time (s).
    now: f64,
}

/// Ask for the window of a pane's frame that is on screen, once the view is zoomed past what the
/// pane's whole-frame render holds (issue #323): cut from a frame of at most the photo's own pixels
/// (beyond 100 % the GPU magnifies it) and drawn over the whole-frame render. Remembers it so its
/// texture can be drawn where it belongs. `None`: no window is wanted (or possible): the pane shows
/// its whole-frame render alone, as before windows.
///
/// While a pinch, scroll or drag moves the view, and while the photo is being edited (a slider drag in Reference
/// view), the window there is stays: a new one per frame would render the photo's own pixels each
/// time. It is drawn magnified or with the old value until the gesture is quiet.
fn request_window(app: &mut LightcraftApp, v: &TileView) -> Option<crate::region::RegionView> {
    let drawn_long = v.img.width().max(v.img.height()) * v.ppp;
    let frame_edge = app.ui.settings.window_frame_edge(drawn_long, v.native_long);
    if frame_edge as f32 <= v.whole_edge as f32 * crate::region::WINDOW_RATIO {
        return None;
    }
    let editing = app.session.interaction.is_some() && app.session.active() == Some(v.id);
    if app.compare_hold_until > v.now || editing {
        return app.compare_windows[v.pane as usize].filter(|w| w.photo == v.id);
    }
    let (fw, fh) =
        if v.aspect >= 1.0 { (frame_edge as f32, frame_edge as f32 / v.aspect) } else { (frame_edge as f32 * v.aspect, frame_edge as f32) };
    let (fw, fh) = (fw.round().max(1.0) as usize, fh.round().max(1.0) as usize);
    // what is on screen, in pixels of the window's frame (the drawn frame, scaled)
    let to_px = v.ppp * frame_edge as f32 / drawn_long.max(1.0);
    let visible = (
        to_px * (v.visible.left() - v.img.left()),
        to_px * (v.visible.top() - v.img.top()),
        to_px * (v.visible.right() - v.img.left()),
        to_px * (v.visible.bottom() - v.img.top()),
    );
    let win = crate::region::window_for(fw, fh, visible, crate::region::max_span(v.texture_side))?;
    // refused: what the window reads (a spot's source, an Auto Mask stroke) is too far for one
    // render; the pane keeps its whole-frame render
    let job = app.session.region_job(v.id, fw, fh, win, true)?;
    // keyed as the renderer keys the texture (a display profile changes the key)
    let job = app.renderer.job_for(Slot::CompareRegion(v.pane), job);
    let look = job.settings.hash64();
    let view = crate::region::RegionView { photo: v.id, before: false, key: job.key, full: (fw, fh), window: win, settings: look };
    // windows of other photos, looks and zooms of this pane can't be drawn any more
    app.compare_tiles.retain(|(p, _), t| *p != v.pane || t.is_current(v.id, (fw, fh), look, false));
    app.compare_tiles.insert((v.pane, job.key), view);
    // after both panes' whole-frame renders (60): those are what a step to the next photo shows first
    app.renderer.request(Slot::CompareRegion(v.pane), job, 58);
    Some(view)
}

/// Draw pane `pane`'s window texture over its whole-frame render (`display`), if it shows this
/// photo with its current look (any look of it while it is being edited). A window made at another
/// zoom is drawn at its place in the frame, magnified or shrunk, until the new one arrives.
fn draw_window(p: &egui::Painter, app: &LightcraftApp, pane: u8, id: PhotoId, look: u64, display: Rect) {
    let Some(tex) = app.renderer.textures.get(&Slot::CompareRegion(pane)).filter(|t| t.photo == id) else { return };
    let editing = app.session.interaction.is_some() && app.session.active() == Some(id);
    let Some(tile) = app.compare_tiles.get(&(pane, tex.key)).filter(|t| t.photo == id && (editing || t.settings == look)) else {
        return;
    };
    let (fw, fh) = (tile.full.0.max(1) as f32, tile.full.1.max(1) as f32);
    let at = display.min + vec2(tile.window.x as f32 / fw * display.width(), tile.window.y as f32 / fh * display.height());
    let dst = Rect::from_min_size(at, vec2(tile.window.w as f32 / fw * display.width(), tile.window.h as f32 / fh * display.height()));
    p.image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// Per frame, before the central view is shown: Compare and Reference keep two photos' originals
/// decoded (their windows are cut from both); other views keep one and free the panes' windows.
/// The Detail view's photo keeps its original even over the memory budget (a zoomed 64 MP raw);
/// other views free the Detail view's windows (while one is shown the GPU copy of its original stays).
pub fn prepare(app: &mut LightcraftApp) {
    let shown = if app.ui.view == ViewMode::Detail { app.session.active() } else { None };
    app.session.media.set_on_screen(shown);
    if app.ui.view != ViewMode::Detail {
        app.region_view = None;
        app.region_before_view = None;
        app.region_tiles.clear();
        app.renderer.release(Slot::Region);
        app.renderer.release(Slot::RegionBefore);
    }
    // Reference with no live pin draws no panes: release them as other views do.
    let reference_shown = app.ui.reference.is_some_and(|r| live(app, PhotoId(r)));
    if app.ui.view == ViewMode::Compare || (app.ui.view == ViewMode::Reference && reference_shown) {
        app.session.media.set_full_capacity(WINDOW_PANES as usize);
        return;
    }
    if app.ui.view == ViewMode::Reference {
        // the reference (pane 0) and the active photo beside it (pane 1)
        app.renderer.release(Slot::Compare(0));
        app.renderer.release(Slot::Compare(1));
    }
    app.session.media.set_full_capacity(1);
    for i in 0..WINDOW_PANES {
        if app.compare_windows[i as usize].take().is_some() || app.renderer.textures.contains_key(&Slot::CompareRegion(i)) {
            app.renderer.release(Slot::CompareRegion(i));
        }
    }
    app.compare_tiles.clear();
}

fn slot_index(s: Slot) -> u8 {
    match s {
        Slot::Compare(i) => i,
        _ => 255,
    }
}

/// The photo whose rating, flag and color label the menu of photo `id` shows and sets: in Compare and Survey `id`
/// itself (a tile or its filmstrip thumbnail) when it is selected, as the keys judge the active photo; elsewhere the
/// active photo.
pub fn menu_photo(app: &LightcraftApp, id: PhotoId) -> Option<PhotoId> {
    if culling(app) && app.session.selection.contains(id) { Some(id) } else { app.session.active() }
}

/// Before a rating, flag or color label row of photo `id`'s menu runs in Compare or Survey, make `id` the active
/// photo when it is selected, so the row judges the photo that was right-clicked and Auto Advance moves on from it.
/// The selection stays and goes through `library.select`, as a click does (the active mask and spot of the old photo
/// are dropped). Only a chosen row does this: opening the menu and closing it changes nothing.
///
/// Returns whether the row may run: `false` when `id` could not be made active (the refusal is shown), so the row never
/// judges the photo that was active before. Only ids still in the library are kept: `library.select` refuses the whole
/// call for one that is gone (a selection can still hold the photos of an import that was undone).
pub fn activate_for_menu(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) -> bool {
    if !culling(app) || app.session.active() == Some(id) || !app.session.selection.contains(id) {
        return true;
    }
    let ids: Vec<u64> = app.session.selection.ids.iter().filter(|p| app.session.catalog.photo(**p).is_some()).map(|p| p.0).collect();
    if let Err(e) = app.run("library.select", json!({"ids": ids, "active": id.0})) {
        app.toast_error(ctx, e);
        return false;
    }
    app.session.active() == Some(id)
}

/// Keep automation on the actual SDK response; measuring a popup must not publish hits or act.
fn compare_action(ui: &mut egui::Ui, id: &'static str, label: &'static str) -> bool {
    let shown = MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt(id).enabled(ui.is_enabled()).show(ui);
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return false;
    }
    crate::widgets::register_response(id, shown.response.rect, &shown.response);
    // Running a row closes the SDK menu, by pointer or by key.
    shown.ran
}

/// Compare, Survey or Reference, whichever the view is, and then the thumbnail trim the grid and the
/// loupe make for themselves: scrolling the filmstrip through a large library would otherwise keep
/// every thumbnail and every failure it passed until the view changed. What the view shows asked for
/// its thumbnail in this frame (the filmstrip's cells through `grid::request_thumb`, the tiles
/// through `request_tile_renders`), and the trim keeps that (see `Renderer::evict_thumbs`).
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    match app.ui.view {
        ViewMode::Survey => show_survey(app, ui),
        ViewMode::Reference => show_reference(app, ui),
        _ => show_compare(app, ui),
    }
    app.renderer.evict_thumbs(&Default::default());
}

fn show_compare(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let canvas = area_and_filmstrip(app, ui);
    let Some((sel, cand)) = compare_pair(app) else {
        super::empty_message(ui, canvas, "Nothing to compare", "Select two photos, then choose View → Compare (Shift+C)");
        return;
    };
    let area = canvas.shrink(18.0);
    let (first, second, divider) = if app.ui.compare_top_bottom {
        let gap = vec2(0.0, 8.0);
        (
            Rect::from_min_max(area.min, area.right_center() - gap),
            Rect::from_min_max(area.left_center() + gap, area.max),
            [area.left_center(), area.right_center()],
        )
    } else {
        let gap = vec2(8.0, 0.0);
        (
            Rect::from_min_max(area.min, area.center_bottom() - gap),
            Rect::from_min_max(area.center_top() + gap, area.max),
            [area.center_top(), area.center_bottom()],
        )
    };
    let panes = [(sel, first, "Select", 0u8), (cand, second, "Candidate", 1u8)];
    let zoom = app.ui.zoom;
    for (id, r, label, i) in panes {
        let (img, _, resp) = photo_tile(app, ui, id, Slot::Compare(i), r, label, zoom);
        if i == 1 {
            app.image_rect = Some(img);
        }
        if resp.clicked()
            && let Err(error) = select_pair(app, sel, cand, id, false)
        {
            app.toast(ui.ctx(), error);
        }
        if resp.double_clicked() {
            app.ui.zoom = if app.ui.zoom == Zoom::Fit { Zoom::Percent(100.0) } else { Zoom::Fit };
        }
        super::detail::host::context_menu(ui, &resp, crate::i18n::tr("Compare"), |ui| {
            if compare_action(ui, "compare:swap", "Swap") {
                let _ = swap(app);
            }
            if compare_action(ui, "compare:makeSelect", "Make Candidate the Select") {
                let _ = make_select(app);
            }
            let label = if app.ui.compare_top_bottom { "Compare Side by Side" } else { "Compare Top and Bottom" };
            if compare_action(ui, "compare:topBottom", label) {
                let _ = app.run("compare.topBottom", json!({}));
            }
            craft::ui::display::Divider::horizontal().show(ui);
            super::grid::context_menu(app, ui, id);
        });
    }
    ui.painter().line_segment(divider, Stroke::new(1.0, Tokens::get(ui.ctx()).divider));
}

fn show_survey(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let canvas = area_and_filmstrip(app, ui);
    let photos = survey_photos(app);
    if photos.is_empty() {
        super::empty_message(ui, canvas, "Nothing to survey", "Select photos, then choose View → Survey (N)");
        return;
    }
    let area = canvas.shrink(14.0);
    let aspects: Vec<f32> = photos.iter().map(|id| app.session.catalog.photo(*id).map_or(1.5, |p| frame_of(p).aspect() as f32)).collect();
    let cells = survey::cells(&aspects, area);
    let now = ui.input(|i| i.time);
    let placed = app.survey_motion.place(&photos, &cells, area, ui.ctx().cumulative_frame_nr(), now);
    let (slots, freed) = app.survey_motion.assign_slots(&photos);
    for s in freed {
        app.renderer.release(Slot::Compare(s));
    }
    if app.survey_motion.moving(now) {
        ui.ctx().request_repaint();
    }
    for ((id, cell), slot) in photos.iter().zip(placed).zip(slots) {
        // (Survey tiles are fit views with no windows: what counts is the photo as painted)
        let (_, img, resp) = photo_tile(app, ui, *id, Slot::Compare(slot), cell.shrink(survey::GAP), "", Zoom::Fit);
        if app.session.selection.active == Some(*id) {
            app.image_rect = Some(img);
        }
        // ⌘/Ctrl-click removes the photo from the survey (deselects it), as the × does
        if resp.clicked() && ui.input(|i| i.modifiers.command) {
            if photos.len() > 1 {
                let _ = app.run("library.select", json!({"ids": [id.0], "mode": "toggle"}));
            }
        } else if resp.clicked() {
            app.session.selection.active = Some(*id);
        }
        if resp.double_clicked() {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
            app.ui.view = ViewMode::Detail;
        }
        // remove from the survey (deselect) on hover; the × stays while the pointer is on it, where
        // the tile has lost its hover to the × (tied to `hovered()`, it vanished before a click landed)
        if resp.contains_pointer() && photos.len() > 1 {
            let xr = Rect::from_min_size(pos2(img.right() - 26.0, img.top() + 6.0), vec2(20.0, 20.0));
            let xresp = super::detail::host::target(
                ui,
                ("survey-x", id.0),
                xr,
                super::detail::host::Target::new(crate::i18n::tr("Remove from survey")).tooltip(crate::i18n::tr("Remove from survey")),
            );
            ui.painter().circle_filled(xr.center(), 10.0, t.shade(if xresp.hovered() { 230 } else { 160 }));
            paint(ui.painter(), xr.shrink(4.0), Icon::Close, t.photo_text);
            if xresp.clicked() {
                let _ = app.run("library.select", json!({"ids": [id.0], "mode": "toggle"}));
            }
        }
        super::detail::host::context_menu(ui, &resp, crate::i18n::tr("Photo"), |ui| super::grid::context_menu(app, ui, *id));
    }
    let n = photos.len();
    let msg = if app.session.selection.ids.len() > SURVEY_MAX {
        crate::i18n::tr_format!("Showing {n} of {}", app.session.selection.ids.len(), n = n)
    } else {
        String::new()
    };
    if !msg.is_empty() {
        ui.painter().text(pos2(canvas.right() - 16.0, canvas.top() + 10.0), Align2::RIGHT_TOP, msg, Tokens::role(ui, TypeRole::Label), t.text_dim);
    }
}

/// Reference view: the reference photo (left, fixed) beside the active photo (right) — the one
/// the Edit panel works on, so a look can be matched by eye.
fn show_reference(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let canvas = area_and_filmstrip(app, ui);
    let reference = app.ui.reference.map(PhotoId).filter(|r| live(app, *r));
    let (Some(r), Some(active)) = (reference, app.session.active()) else {
        super::empty_message(ui, canvas, "No reference photo", "Right-click a photo → Set as Reference Photo, then View → Reference View (Shift+R)");
        return;
    };
    let area = canvas.shrink(18.0);
    let half = (area.width() - 16.0) / 2.0;
    let zoom = app.ui.zoom;
    let left = Rect::from_min_size(area.min, vec2(half, area.height()));
    let right = Rect::from_min_size(pos2(area.right() - half, area.top()), vec2(half, area.height()));
    let (_, _, lresp) = photo_tile(app, ui, r, Slot::Compare(0), left, "Reference", zoom);
    let (img, _, _) = photo_tile(app, ui, active, Slot::Compare(1), right, "Active", zoom);
    app.image_rect = Some(img);
    super::detail::host::context_menu(ui, &lresp, crate::i18n::tr("Reference"), |ui| {
        if compare_action(ui, "compare:clearReference", "Clear Reference") {
            app.ui.reference = None;
            app.ui.view = ViewMode::Detail;
        }
    });
    let mid = area.center().x;
    ui.painter().line_segment([pos2(mid, area.top()), pos2(mid, area.bottom())], Stroke::new(1.0, Tokens::get(ui.ctx()).divider));
}
