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

/// Draw the horizontal filmstrip in `r`: selectable thumbnail cells with names and format when
/// film names are on (else only under the pointer or with the keyboard focus), badges when film
/// badges are on, and stack counts, following the active photo and scrolling sideways with the
/// wheel. Clicks select: Command toggles and Shift extends
/// the range; in Compare they adjust the pair's selection, and a plain click replaces the active
/// side. `view_h` is the height of the view the strip shares with the photo, which caps how tall it goes
/// ([`crate::state::film_height`]): the caller's, so the drag, End and the splitter's range use the cap it laid out with.
pub(crate) fn filmstrip(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, view_h: f32) {
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.canvas);
    // The top edge is a theme divider, like the other panel edges (#5595).
    ui.painter().line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, t.divider));
    // its top edge resizes it, as in Lightroom: drag up for bigger thumbnails, double-click for the usual
    // height (issue #4110). The height is kept with the window layout.
    let edge = Rect::from_min_size(r.min, vec2(r.width(), 6.0));
    let grip = ui.interact(edge, egui::Id::unique("filmstripResize"), Sense::click_and_drag());
    register(ui, "filmstripResize", edge);
    let tallest = crate::state::film_height(crate::state::FILM_HEIGHT_MAX, view_h);
    describe_height_grip(ui, &grip, r.height(), tallest);
    // only the primary button resizes, as only it drags a photo from the strip
    let resizing = grip.dragged_by(egui::PointerButton::Primary);
    if grip.hovered() || resizing {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    // the edge follows the pointer from where it was pressed, so after a drag past a limit it turns back only once the
    // pointer reaches it again; until the pointer moves nothing changes, so a press held still keeps a height a short
    // window caps
    let drag_from = egui::Id::unique("filmstripResizeFrom");
    if grip.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().data_mut(|d| d.insert_temp(drag_from, (r.height(), false)));
    }
    if resizing
        && let Some((from, moved)) = ui.ctx().data(|d| d.get_temp::<(f32, bool)>(drag_from))
        && let (Some(origin), Some(at)) = (ui.input(|i| i.pointer.press_origin()), grip.interact_pointer_pos())
        && (moved || at != origin)
    {
        ui.ctx().data_mut(|d| d.insert_temp(drag_from, (from, true)));
        app.ui.film_height = crate::state::film_height(from + origin.y - at.y, view_h);
    }
    if grip.double_clicked() {
        app.ui.film_height = crate::state::FILM_HEIGHT_MIN;
    }
    if grip.has_focus() {
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width(), 2.0)), 0.0, t.accent);
    }
    match height_keys(ui, &grip) {
        Some(HeightKey::Steps(n)) => app.ui.film_height = crate::state::film_height(r.height() + n * crate::state::FILM_HEIGHT_STEP, view_h),
        Some(HeightKey::Usual) => app.ui.film_height = crate::state::FILM_HEIGHT_MIN,
        Some(HeightKey::Tallest) => app.ui.film_height = tallest,
        None => {}
    }
    // the shared list, not a copy: a frame must not cost what the view holds (a library of millions)
    let (visible_gen, ids) = app.session.visible_shared();
    let active = app.session.selection.active;
    // the cells grow with the strip, so a taller strip shows bigger thumbnails (the usual height: 120)
    let cell_w = 120.0 * (r.height() / crate::state::FILM_HEIGHT_MIN).max(1.0);
    let ppp = ui.ctx().pixels_per_point();
    if ids.is_empty() {
        let why = if app.session.hidden_in_view() > 0 {
            // (also with a filter on: these match it)
            crate::i18n::tr("These photos are hidden (View → Show Hidden Photos)")
        } else if app.session.filter != Default::default() {
            "No photos match the filters (View → Clear Filters)"
        } else {
            "No photos"
        };
        // a label, not painted text, so a screen reader reads the reason; the region keeps the strip navigable
        let mut empty = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)));
        crate::widgets::announce_region(&empty, egui::accesskit::Role::Region, crate::i18n::tr("Filmstrip"));
        empty.add(egui::Label::new(egui::RichText::new(why).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim)).selectable(false));
        return;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(0.0, 4.0))));
    crate::widgets::announce_region(&child, egui::accesskit::Role::Region, crate::i18n::tr("Filmstrip"));
    // a vertical mouse wheel scrolls the strip sideways (horizontal trackpad scrolls still work)
    child.style_mut().always_scroll_the_only_direction = true;
    // a new active photo, the strip appearing or another order (sort, reshuffle) scrolls it; see
    // `grid::follow_active`
    let follow = crate::panels::grid::follow_active(child.ctx(), egui::Id::unique("film-follow-active"), crate::panels::grid::Seen::strip(app))
        != crate::panels::grid::Follow::Stay;
    // a wheel notch scrolls a third of its width; see `grid::wheel_step`
    register(ui, "filmstrip", child.max_rect());
    let wheel = crate::panels::grid::wheel_step(&child, egui::Id::unique("film-wheel"), child.max_rect(), child.max_rect().width(), true);
    let mut area = egui::ScrollArea::horizontal().id_salt("filmstrip").auto_shrink([false, false]).scroll_source(crate::panels::grid::WHEEL_OFF);
    // a new height resizes every cell, so the same offset would show other photos: keep the active photo where it
    // was (or, with it out of view, the photo in the middle). A narrower strip scrolls just far enough to keep an
    // active photo that was in view whole
    let last_cells = egui::Id::unique("film-cell-w");
    let strip_w = child.max_rect().width();
    if let Some((was_w, saved_left, width)) = ui.ctx().data(|d| d.get_temp::<(f32, f32, f32)>(last_cells))
        && (was_w != cell_w || strip_w < width)
    {
        // egui limits the offset to the content only at the end of a frame, so the saved one is what the strip had
        // before that: when only the width changed, the offset the strip really kept is at most the largest the
        // previous width allowed (a strip that widened at its right end keeps less than it was saved with)
        let left = if was_w == cell_w { saved_left.min((ids.len() as f32 * was_w - width).max(0.0)) } else { saved_left };
        let active_x = active
            .and_then(|id| app.look_ahead.position(&ids, visible_gen, id))
            .map(|i| (i as f32 + 0.5) * was_w)
            .filter(|x| (left..=left + width).contains(x));
        let mut offset = if was_w == cell_w {
            left
        } else {
            let anchor = active_x.unwrap_or(left + width / 2.0);
            anchor * cell_w / was_w - (anchor - left)
        };
        if strip_w < width
            && let Some(x) = active_x
        {
            let centre = x * cell_w / was_w;
            // the right end wins in a strip narrower than a cell
            offset = offset.min(centre - cell_w / 2.0).max(centre + cell_w / 2.0 - strip_w);
        }
        // setting an offset cancels a scroll still under way (to a photo just selected), so a strip that only got
        // narrower sets one when it has to move
        if was_w != cell_w || offset != left {
            area = area.horizontal_scroll_offset(offset.max(0.0));
        }
    }
    area.show_viewport(&mut child, |ui, vp| {
        ui.ctx().data_mut(|d| d.insert_temp(last_cells, (cell_w, vp.left(), strip_w)));
        if wheel != egui::Vec2::ZERO {
            ui.scroll_with_delta_animation(wheel, egui::style::ScrollAnimation::none());
        }
        let (area, _) = ui.allocate_exact_size(vec2(ids.len() as f32 * cell_w, r.height() - 16.0), Sense::hover());
        app.film_scroll = Some(vp.left());
        app.film_hover = None;
        // a pointer over a cell wins over the keyboard focus of another (whichever comes first)
        let mut pointer = false;
        let cell = |i: usize| Rect::from_min_size(pos2(area.left() + i as f32 * cell_w, area.top()), vec2(cell_w, area.height()));
        if follow && let Some(i) = active.and_then(|id| app.look_ahead.position(&ids, visible_gen, id)) {
            let left = i as f32 * cell_w;
            if left < vp.left() || left + cell_w > vp.right() {
                ui.scroll_to_rect(cell(i), Some(egui::Align::Center));
            }
        }
        let padded = vp.expand2(vec2(cell_w * 4.0, 0.0));
        let start = ((padded.left() / cell_w).ceil() as usize).saturating_sub(1).min(ids.len());
        let end = ((padded.right() / cell_w) as usize).saturating_add(1).min(ids.len());
        // Only the cells in view and one beyond each edge (where Tab and Shift+Tab go next) are built; the
        // rest of the padding only requests thumbnails.
        let near = ui.clip_rect().expand2(vec2(cell_w, 0.0));
        let interactions = CellInteractions::new(ui.ctx());
        for (i, id) in ids.iter().enumerate().take(end).skip(start) {
            let cr = cell(i);
            let img_area = Rect::from_min_max(cr.min + vec2(10.0, 22.0), cr.max - vec2(10.0, 8.0));
            // at least the usual size; a taller strip draws its thumbnails bigger, so it asks for a picture that big
            let px = ((256.0 * ppp.min(2.0) / 2.0) as usize * 2).max(crate::panels::grid::thumb_px(img_area.width().max(img_area.height()), ppp));
            crate::panels::grid::request_thumb(app, *id, px, 8);
            if !cr.intersects(near) && !interactions.keeps_near(&ids, i, "film", crate::thumb::Surface::Film) {
                continue;
            }
            // the cells begin under the grip's lowest points, which stay the grip's
            let hit = Rect::from_min_max(pos2(cr.left(), cr.top().max(edge.bottom())), cr.max);
            let resp = ui.interact(hit, egui::Id::unique(("film", id.0)), Sense::click_and_drag());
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
                let video = photo.is_video();
                let (photo_rect, failure) = if let Some(tex) = app.renderer.thumb(*id) {
                    let [tw, th] = tex.size;
                    let s = (img_area.width() / tw as f32).min(img_area.height() / th as f32);
                    let fr = Rect::from_center_size(img_area.center(), vec2(tw as f32 * s, th as f32 * s));
                    p.image(tex.id(), fr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    film_ring(p, &t, fr, state);
                    (fr, None)
                } else if video {
                    crate::panels::grid::paint_video_placeholder(p, &t, img_area);
                    film_ring(p, &t, img_area, state);
                    (img_area, None)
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
                // A catalogued video has no frame yet: its running time reads it at a glance in the
                // strip too (the grid and the loupe show the same badges and card).
                if video && let Some(d) = photo.duration {
                    let text = crate::widgets::format_duration(d);
                    let has_time = !text.is_empty();
                    let g = p.layout_no_wrap(text, Tokens::role(ui, TypeRole::Caption), Color32::WHITE);
                    let w = g.size().x + 20.0;
                    if has_time && w + 4.0 <= img_area.width() && img_area.height() >= 18.0 {
                        let br = Rect::from_min_size(pos2(img_area.right() - w - 2.0, img_area.bottom() - 16.0), vec2(w, 14.0));
                        p.rect_filled(br, 3.0, Color32::from_black_alpha(175));
                        crate::icons::paint(
                            p,
                            Rect::from_center_size(pos2(br.left() + 8.0, br.center().y), vec2(9.0, 9.0)),
                            crate::icons::Icon::Video,
                            Color32::WHITE,
                        );
                        p.galley(pos2(br.left() + 14.0, br.center().y - g.size().y / 2.0), g, Color32::WHITE);
                    }
                }
                let stack = app.session.catalog.stack_of(*id).map(|st| (st.id, st.position(*id).unwrap_or(0)));
                let overlay = crate::thumb::Thumb {
                    // the marks grow with the strip, as its thumbnails do (#4110)
                    marks_scale: (r.height() / crate::state::FILM_HEIGHT_MIN).max(1.0),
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

/// The filmstrip's top edge to a screen reader: a splitter named "Filmstrip height" whose value is the strip's
/// height in points, between the usual height and the tallest it can be in this window.
fn describe_height_grip(ui: &egui::Ui, grip: &egui::Response, height: f32, tallest: f32) {
    let name = crate::i18n::tr("Filmstrip height").to_string();
    grip.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::Splitter, true, name.clone());
        info.value = Some(f64::from(height));
        info
    });
    ui.ctx().accesskit_node_builder(grip.id, |node| {
        // the photo above and the strip below: a horizontal divider
        node.set_orientation(egui::accesskit::Orientation::Horizontal);
        node.set_min_numeric_value(f64::from(crate::state::FILM_HEIGHT_MIN));
        node.set_max_numeric_value(f64::from(tallest));
        node.set_numeric_value_step(f64::from(crate::state::FILM_HEIGHT_STEP));
        if height < tallest {
            node.add_action(egui::accesskit::Action::Increment);
        }
        if height > crate::state::FILM_HEIGHT_MIN {
            node.add_action(egui::accesskit::Action::Decrement);
        }
    });
}

/// A height change asked of the filmstrip's top edge from the keyboard or a screen reader.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeightKey {
    /// Taller (positive) or shorter by this many steps: Up / Down (Shift: four steps), or a screen reader's
    /// increment / decrement.
    Steps(f32),
    /// Home: the usual height, as a double click on the edge.
    Usual,
    /// End: the tallest it can be.
    Tallest,
}

/// What the keys did to the focused top edge this frame. While it has the focus it keeps the up and down
/// arrows, so they resize the strip instead of moving the focus.
fn height_keys(ui: &egui::Ui, grip: &egui::Response) -> Option<HeightKey> {
    use egui::{Key, Modifiers};
    let mut steps = ui.input(|i| {
        i.num_accesskit_action_requests(grip.id, egui::accesskit::Action::Increment) as f32
            - i.num_accesskit_action_requests(grip.id, egui::accesskit::Action::Decrement) as f32
    });
    let mut jump = None;
    if grip.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(grip.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
        ui.input_mut(|i| {
            // only the plain keys and Shift+arrows: egui's match on no modifiers would also take Alt and Shift
            // chords, which belong to other shortcuts
            i.events.retain(|e| {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { return true };
                let shift = match *modifiers {
                    Modifiers::NONE => false,
                    Modifiers::SHIFT => true,
                    _ => return true,
                };
                match (key, shift) {
                    (Key::ArrowUp, _) => steps += if shift { 4.0 } else { 1.0 },
                    (Key::ArrowDown, _) => steps -= if shift { 4.0 } else { 1.0 },
                    (Key::Home, false) => jump = Some(HeightKey::Usual),
                    (Key::End, false) => jump = Some(HeightKey::Tallest),
                    _ => return true,
                }
                false
            });
        });
    }
    jump.or((steps != 0.0).then_some(HeightKey::Steps(steps)))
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
