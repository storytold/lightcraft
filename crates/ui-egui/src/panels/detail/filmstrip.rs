use super::{Align2, Color32, LightcraftApp, PhotoId, Pos2, Rect, Sense, Stroke, StrokeKind, Tokens, host, json, pos2, register, vec2};
use crate::panels::grid::CellInteractions;
use craft::theme::TypeRole;

/// Size of the Navigator mini map (points).
const NAV_W: f32 = 180.0;

/// The Navigator: while zoomed in, a mini map of the photo at the canvas' bottom right with the
/// visible region outlined; click or drag on it to pan. `area` is what the photo is fitted into (its
/// pane beside Before). Returns the area it covers.
pub(super) fn navigator(app: &mut LightcraftApp, ui: &mut egui::Ui, (canvas, area): (Rect, Rect), img: Rect, id: PhotoId) -> Option<Rect> {
    let zoomed = img.width() > canvas.width() + 1.0 || img.height() > canvas.height() + 1.0;
    if !app.ui.navigator || !zoomed || app.ui.fullscreen {
        return None;
    }
    let aspect = img.width() / img.height().max(1.0);
    let (w, h) = if aspect >= 1.0 { (NAV_W, NAV_W / aspect) } else { (NAV_W * aspect, NAV_W) };
    let ppp = ui.ctx().pixels_per_point();
    let tex = app.renderer.thumb(id).or_else(|| app.renderer.main_for_fit(id, [w * ppp, h * ppp]));
    let frame = Rect::from_min_size(pos2(canvas.right() - w - 16.0, canvas.bottom() - h - 16.0), vec2(w, h));
    let p = ui.painter_at(canvas);
    let t = Tokens::get(ui.ctx());
    p.rect_filled(frame.expand(5.0), 4.0, t.shade(190));
    match tex {
        Some(thumb) => p.image(thumb.id(), frame, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE),
        None => p.rect_filled(frame, 0.0, t.skeleton),
    };
    // the visible part of the photo, in normalized image coordinates
    let vis = canvas.intersect(img);
    let n = |q: Pos2| pos2((q.x - img.left()) / img.width(), (q.y - img.top()) / img.height());
    let (a, b) = (n(vis.min), n(vis.max));
    let to_nav = |q: Pos2| pos2(frame.left() + q.x * frame.width(), frame.top() + q.y * frame.height());
    let view = Rect::from_min_max(to_nav(a), to_nav(b));
    p.rect_stroke(view, 0.0, Stroke::new(1.5, t.photo_mark), StrokeKind::Inside);
    p.rect_stroke(view.expand(1.5), 0.0, Stroke::new(1.0, t.shade(160)), StrokeKind::Outside);
    register(ui, "canvas:navigator", frame);
    let resp = ui.interact(frame.expand(5.0), egui::Id::unique("navigator"), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr("Navigator"));
    if (resp.clicked() || resp.dragged())
        && let Some(q) = resp.interact_pointer_pos()
    {
        // centre the view on the point under the pointer
        let u = ((q.x - frame.left()) / frame.width()).clamp(0.0, 1.0);
        let v = ((q.y - frame.top()) / frame.height()).clamp(0.0, 1.0);
        // Hold the renders while a drag moves the photo, as the loupe's own drag does: near the map's border the pan
        // changes but the photo stays at its edge. A click gets its sharp view at once.
        let drawn = |pan| super::geometry::bounded_pan(area, img.size(), pan);
        let moved = drawn(app.ui.pan) != drawn((u, v));
        app.ui.pan = (u, v);
        if moved && resp.dragged() {
            app.size_hold.extend(resp.ctx.input(|i| i.time));
            resp.ctx.request_repaint();
        }
    }
    Some(frame.expand(5.0))
}

// ------------------------------------------------------------------------ filmstrip

/// A filmstrip cell's file-name label: names longer than 14 characters are cut to 13 and an
/// ellipsis. Counts characters, not bytes, so a CJK name is never cut inside a character (#266).
pub(super) fn film_label(name: &str) -> String {
    if name.chars().nth(14).is_some() { format!("{}…", name.chars().take(13).collect::<String>()) } else { name.to_string() }
}

/// Room round a cell's picture: at each side, above it (the file name's line) and below it.
const CELL_SIDE: f32 = 10.0;
const CELL_TOP: f32 = 22.0;
const CELL_BOTTOM: f32 = 8.0;

/// The size of a filmstrip cell across `across` points of strip: `upright` cells are as wide as the strip, the others
/// as tall. The other side keeps the picture area at a fixed shape, so a bigger strip shows bigger thumbnails, up to
/// the strip's `length`, so that a whole one fits.
fn cell_size(upright: bool, across: f32, length: f32) -> egui::Vec2 {
    // the usual width, which holds a landscape photo in the usual height
    const USUAL: f32 = 120.0;
    let most = length.max(USUAL);
    if upright {
        let picture = (across - 2.0 * CELL_SIDE).max(1.0);
        vec2(across, (picture * 0.75 + CELL_TOP + CELL_BOTTOM).min(most))
    } else {
        vec2((USUAL * (across / FILM_BODY).max(1.0)).min(most), across)
    }
}

/// How tall a filmstrip below the photo is at its usual height, without the panel's header and the room its scroll bar
/// takes: what the sizes of cells and marks are measured against.
const FILM_BODY: f32 = 98.0;

/// Draw the filmstrip panel's body: selectable thumbnail cells with names and format when
/// film names are on (else only under the pointer or with the keyboard focus), badges when film
/// badges are on, and stack counts, following the active photo. It runs downwards when `upright`, else sideways, and
/// the wheel scrolls it either way. The cells fill the panel across that. Clicks select: Command toggles and Shift
/// extends the range; in Compare they adjust the pair's selection, and a plain click replaces the active side.
pub(crate) fn filmstrip(app: &mut LightcraftApp, ui: &mut egui::Ui, upright: bool) {
    let r = ui.max_rect();
    app.film_rect = Some(r);
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.canvas);
    // the shared list, not a copy: a frame must not cost what the view holds (a library of millions)
    let (visible_gen, ids) = app.session.visible_shared();
    let active = app.session.selection.active;
    let ppp = ui.ctx().pixels_per_point();
    if ids.is_empty() {
        let why = if app.session.filter != Default::default() { "No photos match the filters (View → Clear Filters)" } else { "No photos" };
        // a label, not painted text, so a screen reader reads the reason; the region keeps the strip navigable
        let mut empty = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)));
        crate::widgets::announce_region(&empty, egui::accesskit::Role::Region, crate::i18n::tr("Filmstrip"));
        empty.add(egui::Label::new(egui::RichText::new(why).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim)).selectable(false));
        return;
    }
    // the strip's own axis: `along` it the photos follow one another, `across` it the cells fill the panel
    let along = |v: egui::Vec2| if upright { v.y } else { v.x };
    let across = |v: egui::Vec2| if upright { v.x } else { v.y };
    let vec = |along: f32, across: f32| if upright { vec2(across, along) } else { vec2(along, across) };
    // the scroll bar has the rest
    let room = across(r.size()) - 16.0;
    if room <= CELL_TOP + CELL_BOTTOM {
        // a window this small has no room for a picture
        return;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec(0.0, 4.0))));
    crate::widgets::announce_region(&child, egui::accesskit::Role::Region, crate::i18n::tr("Filmstrip"));
    // a vertical mouse wheel scrolls a sideways strip too (horizontal trackpad scrolls still work)
    child.style_mut().always_scroll_the_only_direction = true;
    // the cells grow with the strip
    let length = along(child.max_rect().size());
    let cell_size = cell_size(upright, room, length);
    let step = along(cell_size);
    // a new active photo, the strip appearing or another order (sort, reshuffle) scrolls it; see
    // `grid::follow_active`
    let mut follow = crate::panels::grid::follow_active(child.ctx(), egui::Id::unique("film-follow-active"), crate::panels::grid::Seen::strip(app))
        != crate::panels::grid::Follow::Stay;
    // a wheel notch scrolls a third of its length; see `grid::wheel_step`
    register(ui, "filmstrip", child.max_rect());
    let wheel = crate::panels::grid::wheel_step(&child, egui::Id::unique("film-wheel"), child.max_rect(), length, !upright);
    let mut area =
        egui::ScrollArea::new([!upright, upright]).id_salt("filmstrip").auto_shrink([false, false]).scroll_source(crate::panels::grid::WHEEL_OFF);
    // a new size or direction moves every cell, so the same offset would show other photos: keep the active photo
    // where it was (or, with it out of view, the photo in the middle). A strip that only got shorter scrolls just far
    // enough to keep an active photo that was in view whole
    let last_cells = egui::Id::unique("film-cells");
    // the active photo while the strip still scrolls to it, until its middle shows or the user scrolls
    let heading_key = egui::Id::unique("film-heading");
    let scrolled = wheel != egui::Vec2::ZERO || child.input(|i| i.pointer.press_origin().is_some_and(|at| r.contains(at)));
    let heading = !scrolled && active.is_some() && child.data(|d| d.get_temp::<Option<PhotoId>>(heading_key)).flatten() == active;
    if let Some((was_upright, was_step, saved, span)) = ui.ctx().data(|d| d.get_temp::<(bool, f32, f32, f32)>(last_cells))
        && let moved = (was_upright, was_step) != (upright, step)
        && (moved || length < span)
    {
        // egui limits the offset to the content only at the end of a frame, so the saved one is what the strip had
        // before that: the one it really kept is at most the largest its length then allowed (a strip that got longer
        // while at its end keeps less than it was saved with)
        let start = saved.min((ids.len() as f32 * was_step - span).max(0.0));
        let active_at = active
            .and_then(|id| app.look_ahead.position(&ids, visible_gen, id))
            .map(|i| (i as f32 + 0.5) * was_step)
            .filter(|at| (start..=start + span).contains(at));
        let offset = if moved {
            let anchor = active_at.unwrap_or(start + span / 2.0);
            // the same share of the strip before it, so a turned strip, of another length, still shows it
            let mut before = (anchor - start) / span.max(1.0) * length;
            if active_at.is_some() && step <= length {
                // whole, not cut off at an end
                before = before.clamp(step / 2.0, length - step / 2.0);
            }
            anchor * step / was_step - before
        } else {
            // the far end wins in a strip shorter than a cell
            active_at.map_or(start, |at| start.min(at - step / 2.0).max(at + step / 2.0 - length))
        };
        // the photo it scrolls to is elsewhere now, and setting an offset cancels that scroll: it starts again from here
        follow |= heading;
        if moved || offset != start {
            area = area.scroll_offset(vec(offset.max(0.0), 0.0));
        }
    }
    area.show_viewport(&mut child, |ui, vp| {
        let (start, span) = (along(vp.min.to_vec2()), along(vp.size()));
        ui.ctx().data_mut(|d| d.insert_temp(last_cells, (upright, step, start, length)));
        if wheel != egui::Vec2::ZERO {
            ui.scroll_with_delta_animation(wheel, egui::style::ScrollAnimation::none());
        }
        let (area, _) = ui.allocate_exact_size(vec(ids.len() as f32 * step, across(cell_size)), Sense::hover());
        app.film_scroll = Some(start);
        // a pointer over a cell wins over the keyboard focus of another (whichever comes first)
        let mut pointer = false;
        let cell = |i: usize| Rect::from_min_size(area.min + vec(i as f32 * step, 0.0), cell_size);
        let mut still_heading = None;
        if (follow || heading)
            && let Some(i) = active.and_then(|id| app.look_ahead.position(&ids, visible_gen, id))
        {
            let at = i as f32 * step;
            if follow && (at < start || at + step > start + span) {
                ui.scroll_to_rect(cell(i), Some(egui::Align::Center));
            }
            still_heading = active.filter(|_| !(start..=start + span).contains(&(at + step / 2.0)));
        }
        ui.data_mut(|d| d.insert_temp(heading_key, still_heading));
        // the cells in view and a few more on each side
        let first = ((start / step).ceil().max(0.0) as usize).saturating_sub(5).min(ids.len());
        let last = (((start + span) / step).max(0.0) as usize).saturating_add(5).min(ids.len());
        // Only the cells in view and one beyond each edge (where Tab and Shift+Tab go next) are built; the
        // rest only request thumbnails.
        let near = ui.clip_rect().expand2(vec(step, 0.0));
        let interactions = CellInteractions::new(ui.ctx());
        for (i, id) in ids.iter().enumerate().take(last).skip(first) {
            let cr = cell(i);
            let img_area = Rect::from_min_max(cr.min + vec2(CELL_SIDE, CELL_TOP), cr.max - vec2(CELL_SIDE, CELL_BOTTOM));
            // at least the usual size; a taller strip draws its thumbnails bigger, so it asks for a picture that big
            let px = ((256.0 * ppp.min(2.0) / 2.0) as usize * 2).max(crate::panels::grid::thumb_px(img_area.width().max(img_area.height()), ppp));
            crate::panels::grid::request_thumb(app, *id, px, 8);
            if !cr.intersects(near) && !interactions.keeps_near(&ids, i, "film", crate::thumb::Surface::Film) {
                continue;
            }
            let resp = ui.interact(cr, egui::Id::unique(("film", id.0)), Sense::click_and_drag());
            let failure = app.renderer.thumb(*id).is_none().then(|| app.renderer.thumb_failure(*id)).flatten();
            let state = app.session.selection.state_of(*id);
            let selected = state != lightcraft_engine::SelectionState::NotSelected;
            // the same name as the grid's cell for this photo (file, rating, flag, label), and whether it is selected
            let name = app.session.catalog.photo(*id).map(|p| crate::panels::grid::photo_spoken(&app.session.catalog, p)).unwrap_or_default();
            let spoken = match failure {
                // not a failure: opening the photo downloads it
                Some(e) if crate::thumb::online_only(e) => film_spoken_online_only(&name),
                None if crate::panels::grid::thumb_loading(app, *id) => format!("{name}, {}", crate::i18n::tr("Thumbnail loading")),
                other => film_spoken(&name, other.is_some()),
            };
            crate::widgets::announce_cell(&resp, spoken, selected);
            register(ui, format!("film:{}", id.0), cr);
            crate::panels::second::thumbnail(app, *id, &resp);
            // a cell focused from the keyboard highlights its pin too (AGENTS.md rule 21)
            if resp.hovered() {
                app.film_hover = Some(id.0);
                pointer = true;
            } else if resp.has_focus() && !pointer {
                app.film_hover = Some(id.0);
            }
            let p = ui.painter();
            let label = app.session.catalog.photo(*id).and_then(|ph| ph.label);
            let base = if resp.hovered() { t.cell_selected.gamma_multiply(0.6) } else { t.canvas };
            p.rect_filled(cr, 0.0, crate::theme::label_background(base, label, selected));
            // contains_pointer, not hovered: the stack badge and failure mark sit on the cell and take its
            // hover, and the labels must not blink off there
            let names = app.ui.settings.film_names || resp.contains_pointer() || resp.has_focus();
            if let Some(ph) = app.session.catalog.photo(*id).filter(|_| names) {
                let name = ph.file_name.rsplit_once('.').map(|(n, _)| n).unwrap_or(&ph.file_name);
                let font = Tokens::role(ui, TypeRole::Caption);
                // the format is laid out first, right-aligned; the name is cut to the width that remains, so the two
                // never overlap in a cell of the usual width
                let format = p.layout_no_wrap(ph.format.clone(), font.clone(), t.text_dim);
                p.galley(pos2(cr.right() - 8.0 - format.size().x, cr.top() + 10.0 - format.size().y / 2.0), format.clone(), t.text_dim);
                let room = (cr.width() - 16.0 - format.size().x - 6.0).max(0.0);
                let shown =
                    crate::widgets::elide_head(&film_label(name), room, |s| p.layout_no_wrap(s.to_string(), font.clone(), t.text_dim).size().x);
                p.text(pos2(cr.left() + 8.0, cr.top() + 10.0), Align2::LEFT_CENTER, shown, font, t.text_dim);
            }
            let mut badge = None;
            if let Some(photo) = app.session.catalog.photo(*id).cloned() {
                let (photo_rect, failure) = if let Some(tex) = app.renderer.thumb(*id) {
                    let [tw, th] = tex.size;
                    let s = (img_area.width() / tw as f32).min(img_area.height() / th as f32);
                    let fr = Rect::from_center_size(img_area.center(), vec2(tw as f32 * s, th as f32 * s));
                    p.image(tex.id(), fr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    film_ring(p, &t, fr, state);
                    (fr, None)
                } else {
                    let ph = crate::thumb::placeholder_rect(img_area, crate::panels::grid::photo_aspect(Some(&*photo)));
                    crate::thumb::paint_placeholder(p, ph, &t);
                    film_ring(p, &t, ph, state);
                    let failure = app.renderer.thumb_failure(*id).map(str::to_owned);
                    if failure.is_none() && crate::panels::grid::thumb_may_arrive(app, *id) {
                        crate::panels::grid::paint_loading_cue(p, &t, img_area, ph, "film:badge:loading:", id.0);
                    }
                    (ph, failure)
                };
                let stack = app.session.catalog.stack_of(*id).map(|st| (st.id, st.position(*id).unwrap_or(0)));
                let overlay = crate::thumb::Thumb {
                    // the marks grow with the strip, as its thumbnails do (#4110)
                    marks_scale: (img_area.height() / (FILM_BODY - CELL_TOP - CELL_BOTTOM)).max(1.0),
                    surface: crate::thumb::Surface::Film,
                    photo: &photo,
                    rect: photo_rect,
                    stack,
                    marks: app.ui.settings.film_badges,
                    extras: app.ui.settings.film_badges,
                    hot: false,
                    failure,
                    surround: true,
                };
                badge = crate::thumb::overlay(app, ui, &overlay);
            }
            if resp.clicked() {
                let m = ui.input(|i| i.modifiers);
                let compare = app.ui.view == crate::state::ViewMode::Compare;
                let r = if compare && !m.command && !m.shift {
                    // Compare: the clicked photo replaces the active side (or swaps with the other one)
                    app.run("compare.set", json!({"id": id.0}))
                } else if compare {
                    // ⌘/Ctrl- and Shift-clicks change the selection; the pair on screen stays (#187)
                    crate::panels::compare::select_with_modifier(app, *id, !m.command)
                } else {
                    let mode = if m.command {
                        "toggle"
                    } else if m.shift {
                        "range"
                    } else {
                        "replace"
                    };
                    app.run("library.select", json!({"ids": [id.0], "mode": mode}))
                };
                if compare && let Err(e) = r {
                    app.toast(ui.ctx(), e);
                }
            }
            // drag the selection to a sidebar row, as from the grid (a plain click never starts one); in
            // Compare an unselected photo is dragged alone, so the pair and its active photo stay (#744).
            // Only the primary button drags: a right-button drag must not replace the selection
            if resp.drag_started_by(egui::PointerButton::Primary) {
                if app.ui.view == crate::state::ViewMode::Compare && !app.session.selection.contains(*id) {
                    app.ui.dragging_photos = Some(vec![id.0]);
                } else {
                    crate::panels::grid::begin_photo_drag(app, *id);
                }
            }
            // the same photo actions as the grid and loupe (Restore / Delete Permanently in Recently Deleted); in
            // Compare and Survey the right-clicked photo is the one the rating rows judge
            host::context_menu_with_badge(ui, &resp, badge.as_ref(), crate::i18n::tr("Photo"), |ui| {
                crate::panels::grid::context_menu(app, ui, *id);
            });
        }
    });
}

/// Gap between a filmstrip picture and its selection ring (points).
const FILM_RING_GAP: f32 = 2.0;

/// The ring round a selected filmstrip picture, set off from `photo` by a gap that shows the strip.
/// The active photo's is 2 pt in [`Tokens::ring_active`], the others' 1 pt in
/// [`Tokens::ring_selected`], so they are told apart by weight, not by lightness alone.
fn film_ring(p: &egui::Painter, t: &Tokens, photo: Rect, state: lightcraft_engine::SelectionState) {
    use lightcraft_engine::SelectionState;
    let stroke = match state {
        SelectionState::Active => Stroke::new(2.0, t.ring_active),
        SelectionState::Selected => Stroke::new(1.0, t.ring_selected),
        SelectionState::NotSelected => return,
    };
    p.rect_stroke(photo.expand(FILM_RING_GAP), 0.0, stroke, StrokeKind::Outside);
}

/// What a screen reader says for a filmstrip thumbnail whose original is online only (the cloud mark): the photo's
/// name as the grid says it, then the hint.
pub(crate) fn film_spoken_online_only(name: &str) -> String {
    let hint = crate::i18n::tr("Online only · no preview kept");
    if name.is_empty() { hint.to_string() } else { format!("{name}, {hint}") }
}

/// What a screen reader says for a filmstrip thumbnail: the photo's name as the grid says it
/// ([`crate::panels::grid::photo_spoken`]: file, rating, flag, label), and why there is no picture
/// when the thumbnail failed. The name is empty when the catalog no longer has the photo; the
/// reason then stands alone.
pub(crate) fn film_spoken(name: &str, failed: bool) -> String {
    match (name.is_empty(), failed) {
        (_, false) => name.to_string(),
        (true, true) => crate::i18n::tr("This photo can't be opened").to_string(),
        (false, true) => format!("{name}, {}", crate::i18n::tr("This photo can't be opened")),
    }
}

#[cfg(test)]
mod tests {
    use super::film_spoken;

    #[test]
    fn a_failed_thumbnail_says_why_it_has_no_picture_after_its_name_or_alone() {
        let why = crate::i18n::tr("This photo can't be opened");
        assert_eq!(film_spoken("a.jpg, 3 stars", false), "a.jpg, 3 stars", "a thumbnail that loaded is just its name");
        assert_eq!(film_spoken("", false), "", "no name and nothing wrong: nothing to say");
        assert_eq!(film_spoken("a.jpg, 3 stars", true), format!("a.jpg, 3 stars, {why}"), "the reason follows the name");
        assert_eq!(film_spoken("", true), why, "a photo the catalog no longer has: the reason stands alone");
    }
}
