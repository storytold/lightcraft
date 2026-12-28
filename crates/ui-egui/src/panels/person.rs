//! A person's page in the People view: only cropped faces, never whole photos. First the faces already named, then a
//! "More" section with the unnamed faces that look like them (best first), to be confirmed one at a time or in a
//! user-chosen batch.
//!
//! The engine does the looking (`faces.person`); this draws it. Only the rows on screen ask for a face render.

use std::sync::Arc;

use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::IconSpec;
use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::register_response;

const PAD: f32 = 20.0;
const SECTION_H: f32 = 56.0;

/// One face: which photo, which of its regions, the box to show it by, and (for the "More" faces) how alike.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub photo: u64,
    pub index: usize,
    /// The face's own box: what tells it apart ([`super::keep_places`]).
    pub region: lightcraft_geom::Rect,
    /// The box it is shown by, which faces of a photo can share.
    pub rect: lightcraft_geom::Rect,
    pub score: f32,
}

impl Face {
    /// What a face hidden with × is remembered by.
    fn own_box(&self) -> (u64, [u64; 4]) {
        super::keep_places::own_box(self.photo, &self.region)
    }

    /// What a face keeps its place by.
    fn place_key(&self) -> (u64, lightcraft_geom::Rect) {
        (self.photo, self.region)
    }
}

/// What `faces.person` said about one person.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PersonPage {
    pub name: String,
    pub total: usize,
    pub confirmed: Arc<[Face]>,
    pub more: Vec<Face>,
    /// Recognition is on, so an empty "More" means "none yet" and not "not looking".
    pub ready: bool,
    pub pending: usize,
    pub updating: bool,
    pub matching: (usize, usize),
}

/// How a person's page lay in the window when it was last drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    cols: usize,
    row_h: f32,
    /// Where the "More" section started.
    more_top: f32,
    /// How far the page was scrolled.
    top: f32,
    /// The height of all there is to scroll through.
    height: f32,
}

/// Where the "More" section starts, below `confirmed` faces, `cols` a row.
fn more_top(confirmed: usize, cols: usize, row_h: f32) -> f32 {
    PAD + confirmed.div_ceil(cols.max(1)) as f32 * row_h + 12.0
}

fn face_of(v: &Value) -> Option<Face> {
    let rect = |r: &Value| Some(lightcraft_geom::Rect { x0: r["x0"].as_f64()?, y0: r["y0"].as_f64()?, x1: r["x1"].as_f64()?, y1: r["y1"].as_f64()? });
    Some(Face {
        photo: v["photo"].as_u64()?,
        index: usize::try_from(v["index"].as_u64()?).ok()?,
        region: rect(&v["rect"]).or_else(|| rect(&v["view"]))?,
        // shown by the detector's box when the scan has one: every face equally close
        rect: rect(&v["view"]).or_else(|| rect(&v["rect"]))?,
        score: v["score"].as_f64().unwrap_or(0.0) as f32,
    })
}

/// The engine's answer as a page (anything that does not make sense is left out).
pub fn parse(v: &Value) -> PersonPage {
    let faces = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(face_of).collect::<Vec<_>>()).unwrap_or_default();
    PersonPage {
        name: v["name"].as_str().unwrap_or("").to_string(),
        total: v["total"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        confirmed: faces("confirmed").into(),
        more: faces("more"),
        ready: v["ready"] == true,
        pending: v["pendingPhotos"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        updating: v["complete"] == false,
        matching: (
            v["matching"]["done"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
            v["matching"]["total"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
        ),
    }
}

/// The page for `name`, asked for again only when the catalog changed, or (while the scan runs) at most once a second
/// as it learns more faces.
fn page_for(app: &mut LightcraftApp, name: &str, now: f64) -> Arc<PersonPage> {
    let (rev, indexed) = (app.session.catalog.revision, app.session.face_index_generation());
    if let Some((n, r, i, at, page)) = &app.caches.person_page
        && n == name
        && *r == rev
        && !page.updating
        && ((*i == indexed && page.pending == 0) || now - *at < 1.0)
    {
        return page.clone();
    }
    let previous = app.caches.person_page.as_ref().filter(|(n, r, i, _, page)| n == name && *r == rev && (page.updating || *i == indexed));
    let retained = previous.map(|(_, _, i, _, page)| (*i, page.clone()));
    let v = app.session.execute("faces.person", &json!({"name": name, "budgetMs": 4, "moreOnly": retained.is_some()})).unwrap_or(Value::Null);
    let mut page = parse(&v);
    // More on the screen keeps its tiles in their places: each confirmation changes how alike every face is, and the
    // engine's order with it (the faces hidden with × are no tiles)
    if let Some((n, _, _, _, old)) = &app.caches.person_page
        && n == name
        && let Some(shown) = app.caches.more_seen.shown
    {
        let hidden = &app.ui.dismissed_faces;
        let is_tile = |f: &Face| !hidden.contains(&f.own_box());
        let on_screen: Vec<Face> = old.more.iter().filter(|f| is_tile(f)).cloned().collect();
        let (tiles, rest): (Vec<Face>, Vec<Face>) = std::mem::take(&mut page.more).into_iter().partition(is_tile);
        page.more = super::keep_places::keep_places(&on_screen, tiles, Face::place_key, shown, &mut app.caches.more_seen.left);
        page.more.extend(rest);
        app.caches.more_seen.kept = true;
    }
    let confirmed_indexed = if let Some((i, previous)) = retained {
        page.name = previous.name.clone();
        page.total = previous.total;
        page.confirmed = previous.confirmed.clone();
        i
    } else {
        indexed
    };
    let page = Arc::new(page);
    app.caches.person_page = Some((name.to_string(), rev, confirmed_indexed, now, page.clone()));
    page
}

#[derive(PartialEq)]
enum Hit {
    Nothing,
    Open,
    Confirm,
    ConfirmAbove,
    Dismiss,
}

/// The current, session-visible candidates at or above the selected score. The score, not the tile position, is the
/// boundary: a later tile with an equal score belongs to the batch too.
fn at_or_above(more: &[&Face], score: f32) -> Vec<(u64, usize)> {
    more.iter().filter(|f| f.score >= score).map(|f| (f.photo, f.index)).collect()
}

fn confirm_above(app: &mut LightcraftApp, ctx: &egui::Context, name: &str, more: &[&Face], score: f32) {
    let faces: Vec<Value> = at_or_above(more, score).into_iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect();
    if !faces.is_empty()
        && let Err(error) = app.run("faces.nameFaces", json!({"faces": faces, "name": name}))
    {
        app.toast(ctx, error);
    }
}

/// The page-scoped A key takes precedence over View ▸ Visualize Spots only for a visible More tile. Called before the
/// general shortcut dispatcher, using the previous frame's registered rectangles as the pointer's target.
pub(crate) fn handle_bulk_key(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    if app.ui.view != crate::state::ViewMode::People || app.ui.dialog.is_some() || ctx.text_edit_focused() {
        return false;
    }
    let Some(name) = app.ui.person_page.clone() else { return false };
    if !ctx.input(|i| i.modifiers == egui::Modifiers::NONE && i.key_pressed(egui::Key::A)) {
        return false;
    }

    let Some((cached_name, cached_revision, _, _, page)) = &app.caches.person_page else { return false };
    if *cached_name != name || *cached_revision != app.session.catalog.revision {
        return false;
    }
    let page = page.clone();
    let pointer = ctx.pointer_hover_pos();
    let target = page
        .more
        .iter()
        .filter(|f| !app.ui.dismissed_faces.contains(&f.own_box()))
        .find(|f| {
            let widget = format!("more-face:{}:{}", f.photo, f.index);
            app.widgets.iter().any(|(id, rect)| id == &widget && pointer.is_some_and(|p| rect.contains(p)))
        })
        .or_else(|| {
            page.more.iter().filter(|f| !app.ui.dismissed_faces.contains(&f.own_box())).find(|f| {
                ctx.memory(|m| {
                    m.has_focus(egui::Id::unique(("more-face", f.photo, f.index)))
                        || m.has_focus(egui::Id::unique(("more-face-above", f.photo, f.index)))
                })
            })
        });
    let Some(target) = target else { return false };
    let more: Vec<&Face> = page.more.iter().filter(|f| !app.ui.dismissed_faces.contains(&f.own_box())).collect();
    confirm_above(app, ctx, &name, &more, target.score);
    true
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, name: &str) {
    let t = Tokens::get(ui.ctx());
    let now = ui.input(|i| i.time);
    // (an off-screen screenshot counts its own passes: it is no visit)
    if !app.drawing_offscreen && app.caches.more_seen.visit(&name.trim().to_lowercase(), ui.ctx().cumulative_pass_nr()) {
        // opened again: More is in the engine's order, not where its faces were kept last time
        app.caches.person_page = None;
    }
    let page = page_for(app, name, now);
    if page.updating {
        ui.ctx().request_repaint();
    }
    let shown_name = if page.name.is_empty() { name.to_string() } else { page.name.clone() };
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.add_space(PAD - 4.0);
        let back = Button::new(crate::i18n::tr("People"))
            .id_salt("person:back")
            .variant(craft::theme::Variant::GHOST)
            .icon(IconSpec::glyph(&super::detail::host::IconGlyph(crate::icons::Icon::ChevronLeft)))
            .show(ui);
        // Measurement must not publish automation targets or dispatch page actions.
        if super::detail::host::live(ui) {
            register_response("person:back", back.response.rect, &back.response);
            if back.clicked() {
                let _ = app.run("view.people", json!({}));
            }
        }
        ui.label(RichText::new(&shown_name).font(t.semibold(15.0)).color(t.text));
        let rename = Button::new(crate::i18n::tr("Rename Person…")).id_salt("person:rename").variant(craft::theme::Variant::GHOST).show(ui);
        // Measurement must not publish automation targets or dispatch page actions.
        let real_pass = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        if real_pass {
            register_response("person:rename", rename.response.rect, &rename.response);
        }
        if real_pass && rename.clicked() {
            super::people::open_rename(app, &shown_name);
        }
        let count = if page.total == 1 { "1 face".to_string() } else { format!("{} faces", page.total) };
        ui.label(RichText::new(count).color(t.text_dim));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(PAD - 4.0);
            let photos = Button::new(crate::i18n::tr("Show photos"))
                .id_salt("person:photos")
                .variant(craft::theme::Variant::GHOST)
                .tooltip(crate::i18n::tr("Their photos in the grid"))
                .show(ui);
            let clicked = photos.clicked();
            let response = photos.response;
            let real_pass = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
            if real_pass {
                register_response("person:photos", response.rect, &response);
            }
            if real_pass && clicked {
                let _ = app.run("library.filter", json!({"person": shown_name}));
                let _ = app.run("view.photoGrid", json!({}));
            }
        });
    });
    ui.add_space(6.0);
    if page.total == 0 {
        super::empty_message(
            ui,
            ui.available_rect_before_wrap(),
            "No faces by that name",
            "They may have been renamed or removed. Go back to People",
        );
        return;
    }
    let dismissed = &app.ui.dismissed_faces;
    let more: Vec<&Face> = page.more.iter().filter(|f| !dismissed.contains(&f.own_box())).collect();
    // what the "More" section says when it has no faces to show
    let recognising = app.caches.faces_active || page.ready;
    // with a model installed the button switches recognition on; without one it opens Settings ▸ Faces
    let step = if recognising { super::faces::Setup::Running } else { super::faces::setup(app, ui.ctx()) };
    let note: Option<String> = if step == super::faces::Setup::TurnOn {
        Some(format!("Face recognition is off. Turn it on to find more photos of {shown_name}."))
    } else if !recognising {
        Some(format!("Face recognition needs a model, in Settings, to find more photos of {shown_name}."))
    } else if page.updating {
        Some(format!("{}  {} / {}", crate::i18n::tr("Finding faces"), page.matching.0, page.matching.1))
    } else if more.is_empty() && page.pending > 0 {
        Some(format!("Looking through your photos… {} left", page.pending))
    } else if more.is_empty() {
        Some(format!("No other faces look like {shown_name} yet. Faces appear here as your photos are scanned."))
    } else {
        None
    };
    let ppp = ui.ctx().pixels_per_point();
    let edge = super::people::tile_edge(app.ui.thumb_size);
    let mut hit: Option<(Hit, Face)> = None;
    let row_h = edge + super::people::TILE_GAP;
    let mut scroll = egui::ScrollArea::vertical().auto_shrink(false);
    // a row of confirmed faces that came or went above More moves the view by its height while faces of More are in view, so
    // that they stay where they are on the screen, under the pointer that confirms them. When all of More was confirmed and
    // comes back (an undo), it comes back to where it was on the screen
    let seen = &app.caches.more_seen;
    // how far down the page may reach past its last face to let the view stay where it is
    let mut room = 0.0;
    if let Some(was) = app.caches.person_layout.filter(|was| seen.in_view() && was.row_h == row_h) {
        let top = more_top(page.confirmed.len(), was.cols, row_h);
        let back = seen.back_at(more.len()).map(|at| top - at);
        let moves = back.is_some() || top != was.more_top;
        if moves {
            scroll = scroll.vertical_scroll_offset(back.unwrap_or(was.top + top - was.more_top).max(0.0));
        }
        // (no further than it did, unless the view is moved: scrolling past the end must not make the page longer; and an
        // empty list needs no room)
        if !more.is_empty() {
            room = if moves { f32::INFINITY } else { was.height };
        }
    }
    scroll.show_viewport(ui, |ui, viewport| {
        let width = ui.available_width();
        let cols = super::people::columns(width, edge);
        let confirmed_rows = page.confirmed.len().div_ceil(cols);
        let more_rows = more.len().div_ceil(cols);
        let more_top = more_top(page.confirmed.len(), cols, row_h);
        let total_h = more_top + SECTION_H + more_rows as f32 * row_h + PAD;
        // (at the end of the page a row of More that emptied leaves its room, or the view could not stay where it is)
        let total_h = total_h.max(viewport.bottom().min(room));
        // (an off-screen screenshot lays the page out for itself: the window did not move)
        let in_window = super::detail::host::live(ui) && !app.drawing_offscreen;
        if in_window {
            app.caches.person_layout = Some(Layout { cols, row_h, more_top, top: viewport.top(), height: total_h });
        }
        let (area, _) = ui.allocate_exact_size(vec2(width, total_h), Sense::hover());
        let visible = |top: f32, rows: usize| {
            let first = ((viewport.top() - top) / row_h).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - top) / row_h).ceil().max(0.0) as usize).min(rows);
            first..last
        };
        let mut shown = 0;
        for row in visible(PAD, confirmed_rows) {
            for col in 0..cols {
                let Some(f) = page.confirmed.get(row * cols + col) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + super::people::TILE_GAP), PAD + row as f32 * row_h);
                if let Hit::Open =
                    tile(app, ui, &TileSpec { r: Rect::from_min_size(min, vec2(edge, edge)), f, ppp, more: false, name: &shown_name, above_count: 0 })
                {
                    hit = Some((Hit::Open, f.clone()));
                }
            }
        }
        // the "More" section
        let heading = pos2(area.left() + PAD, area.top() + more_top + 14.0);
        let title = ui.painter().text(heading, Align2::LEFT_CENTER, "More", t.semibold(15.0), t.text);
        let sub = match &note {
            Some(n) => n.clone(),
            None => format!("Faces that look like {shown_name}. Click to confirm one, ↑ for all above, or × to hide."),
        };
        ui.painter().text(pos2(area.left() + PAD, area.top() + more_top + 36.0), Align2::LEFT_CENTER, sub, t.font(12.0), t.text_dim);
        if !recognising {
            // beside the heading, above the line of text (which can be long)
            let r = Rect::from_min_size(pos2(title.right() + 14.0, heading.y - 12.0), vec2(120.0, 24.0));
            let label = if step == super::faces::Setup::TurnOn { "Turn on" } else { "Open Settings" };
            let b = Button::new(label).id_salt("faces:setup").variant(craft::theme::Variant::GHOST).show_at(ui, r);
            if super::detail::host::live(ui) {
                register_response("faces:setup", r, &b.response);
                if b.clicked() {
                    if step == super::faces::Setup::TurnOn {
                        super::faces::take_step(app, ui.ctx(), step);
                    } else {
                        let _ = app.run("app.settings", json!({"tab": "faces"}));
                    }
                }
            }
        }
        let grid_top = more_top + SECTION_H;
        let rows_in_view = visible(grid_top, more_rows);
        if in_window {
            let below = grid_top >= viewport.bottom();
            app.caches.more_seen.see(rows_in_view.start * cols, rows_in_view.end * cols, more.len(), more_top - viewport.top(), below);
        }
        for row in rows_in_view {
            for col in 0..cols {
                let Some(f) = more.get(row * cols + col) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + super::people::TILE_GAP), grid_top + row as f32 * row_h);
                let above_count = more.iter().filter(|candidate| candidate.score >= f.score).count();
                match tile(app, ui, &TileSpec { r: Rect::from_min_size(min, vec2(edge, edge)), f, ppp, more: true, name: &shown_name, above_count }) {
                    Hit::Confirm => hit = Some((Hit::Confirm, (*f).clone())),
                    Hit::ConfirmAbove => hit = Some((Hit::ConfirmAbove, (*f).clone())),
                    Hit::Dismiss => hit = Some((Hit::Dismiss, (*f).clone())),
                    _ => {}
                }
            }
        }
        // the picture cache keeps every face on screen
        app.renderer.want_variants(shown);
    });
    if let Some((what, f)) = hit {
        match what {
            Hit::Open => {
                let _ = app.run("library.select", json!({"ids": [f.photo], "active": f.photo}));
                let _ = app.run("view.detail", json!({}));
                // Escape comes back to this page; the People button to everyone, with this person next to its title
                app.ui.person_from = Some((Some(shown_name.clone()), f.photo));
                app.ui.last_person = Some(shown_name.clone());
                app.ui.person_page = None;
            }
            Hit::Confirm => {
                let _ = app.run("faces.setName", json!({"id": f.photo, "index": f.index, "name": shown_name}));
            }
            Hit::ConfirmAbove => confirm_above(app, ui.ctx(), &shown_name, &more, f.score),
            Hit::Dismiss => {
                app.ui.dismissed_faces.insert(f.own_box());
            }
            Hit::Nothing => {}
        }
    }
}

/// What one face tile shows.
struct TileSpec<'a> {
    /// where it is drawn
    r: Rect,
    f: &'a Face,
    /// pixels per point, for the size of the face picture
    ppp: f32,
    /// a "More" tile (a face that looks like the person) rather than a confirmed one
    more: bool,
    /// the person's name
    name: &'a str,
    /// how many shown faces look at least as much like the person (for a "More" tile)
    above_count: usize,
}

/// One face tile. A confirmed one opens its photo when clicked; a "More" one is confirmed when clicked, and has a × that
/// hides it.
fn tile(app: &mut LightcraftApp, ui: &mut egui::Ui, spec: &TileSpec) -> Hit {
    let TileSpec { r, f, ppp, more, name, above_count } = *spec;
    let t = Tokens::get(ui.ctx());
    let salt = if more { "more-face" } else { "person-face" };
    let host = |label: String| super::detail::host::Target::new(label);
    let tip = if more {
        format!("Looks like {name} (similarity {:.2}). Click to confirm.", f.score)
    } else {
        format!("{name} — click to open this photo")
    };
    let resp = super::detail::host::target(ui, (salt, f.photo, f.index), r, host(name.to_string()).tooltip(tip));
    let real = super::detail::host::live(ui);
    if real {
        register_response(format!("{salt}:{}:{}", f.photo, f.index), r, &resp);
    }
    // the × is added after the tile, so it wins where they overlap
    let x_rect = Rect::from_min_size(pos2(r.right() - 24.0, r.top() + 4.0), vec2(20.0, 20.0));
    let x_resp =
        more.then(|| super::detail::host::target(ui, ("more-face-x", f.photo, f.index), x_rect, host(crate::i18n::tr("Hide this face").to_string())));
    let above_rect = Rect::from_min_size(pos2(r.left() + 4.0, r.top() + 4.0), vec2(24.0, 20.0));
    let above_resp = more.then(|| {
        let tip =
            format!("All above: confirm {above_count} faces as {name} (this face and every shown face with equal or higher similarity). Press A.");
        super::detail::host::target(
            ui,
            ("more-face-above", f.photo, f.index),
            above_rect,
            host(crate::i18n::tr("Confirm all above").to_string()).tooltip(tip),
        )
    });
    if more
        && real
        && let Some(above) = above_resp.as_ref()
    {
        register_response(format!("more-face-above:{}:{}", f.photo, f.index), above_rect, above);
    }
    let hovered = resp.hovered() || x_resp.as_ref().is_some_and(|x| x.hovered()) || above_resp.as_ref().is_some_and(|x| x.hovered());
    let p = ui.painter();
    p.rect_filled(r, 3.0, t.canvas);
    if let Some(job) = app.session.face_job(lightcraft_catalog::PhotoId(f.photo), f.rect, (r.width() * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if hovered {
        p.rect_stroke(r, 3.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Outside);
    }
    let mut hit = Hit::Nothing;
    if more && hovered {
        // a check at the bottom right says a click confirms; × hides and ↑ names all above this score
        let badge = Rect::from_min_size(pos2(r.right() - 28.0, r.bottom() - 28.0), vec2(24.0, 24.0));
        p.circle_filled(badge.center(), 12.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let c = badge.center();
        let check = [pos2(c.x - 5.0, c.y), pos2(c.x - 1.5, c.y + 4.0), pos2(c.x + 5.5, c.y - 4.0)];
        p.line_segment([check[0], check[1]], Stroke::new(2.0, Color32::WHITE));
        p.line_segment([check[1], check[2]], Stroke::new(2.0, Color32::WHITE));
        p.circle_filled(x_rect.center(), 10.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let xc: Pos2 = x_rect.center();
        p.line_segment([pos2(xc.x - 3.5, xc.y - 3.5), pos2(xc.x + 3.5, xc.y + 3.5)], Stroke::new(1.6, Color32::WHITE));
        p.line_segment([pos2(xc.x - 3.5, xc.y + 3.5), pos2(xc.x + 3.5, xc.y - 3.5)], Stroke::new(1.6, Color32::WHITE));
        p.rect_filled(above_rect, 4.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let ac = above_rect.center();
        let arrow = Stroke::new(2.0, Color32::WHITE);
        p.line_segment([pos2(ac.x, ac.y + 5.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x - 4.0, ac.y - 1.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x, ac.y - 5.0), pos2(ac.x + 4.0, ac.y - 1.0)], arrow);
    }
    if more {
        if x_resp.as_ref().is_some_and(|x| x.clicked()) {
            hit = Hit::Dismiss;
        } else if above_resp.as_ref().is_some_and(|x| x.clicked()) {
            hit = Hit::ConfirmAbove;
        } else if resp.clicked() {
            hit = Hit::Confirm;
        }
    } else if resp.clicked() {
        hit = Hit::Open;
    }
    hit
}

#[cfg(test)]
#[path = "tests_named_person_actions.rs"]
mod named_person_actions_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: lightcraft_geom::Rect = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };

    #[test]
    fn faces_of_a_photo_shown_by_the_same_box_do_not_take_each_others_place() {
        // photo 1 has two boxes that the detector found one face in
        let listed = |faces: &[(u64, f64)]| {
            let more: Vec<Value> = faces
                .iter()
                .map(|(photo, x0)| json!({"photo": photo, "index": 0, "rect": {"x0": x0, "y0": 0.1, "x1": 0.6, "y1": 0.6}, "view": {"x0": 0.3, "y0": 0.2, "x1": 0.5, "y1": 0.5}}))
                .collect();
            parse(&json!({"more": more})).more
        };
        let shown = super::super::keep_places::Shown { above: 0, on_screen: 4 };
        // the first of them is confirmed
        let (old, new) = (listed(&[(1, 0.1), (2, 0.1), (1, 0.2), (3, 0.1)]), listed(&[(2, 0.1), (1, 0.2), (3, 0.1)]));
        let placed = super::super::keep_places::keep_places(&old, new.clone(), Face::place_key, shown, &mut Vec::new());
        assert_eq!(placed, new, "the face after it takes its place, not the other box of the photo");
    }

    #[test]
    fn all_above_uses_score_including_later_ties_and_only_visible_faces() {
        let face = |photo, score| Face { photo, index: 0, region: WHOLE, rect: WHOLE, score };
        // The tie is deliberately after a lower-score tile: an index slice would miss it.
        let candidates = [face(1, 0.95), face(2, 0.80), face(3, 0.70), face(4, 0.80), face(5, 0.60)];
        let dismissed = (2_u64, 0_usize);
        let shown: Vec<&Face> = candidates.iter().filter(|f| (f.photo, f.index) != dismissed).collect();
        assert_eq!(at_or_above(&shown, 0.80), vec![(1, 0), (4, 0)], "the dismissed face is excluded and the late tie included");
        assert_eq!(at_or_above(&shown, 0.95), vec![(1, 0)], "the highest choice names only itself");
        assert_eq!(at_or_above(&shown, 0.60), vec![(1, 0), (3, 0), (4, 0), (5, 0)], "the lowest choice names the full displayed range");
    }

    #[test]
    fn the_engines_answer_becomes_a_page_and_odd_entries_are_left_out() {
        let v = json!({
            "name": "Jane Doe", "total": 2, "ready": true, "pendingPhotos": 7,
            "confirmed": [
                {"photo": 3, "index": 0, "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
                {"photo": 4, "index": 1},
                {"photo": "x", "index": 0, "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
            ],
            "more": [{"photo": 9, "index": 2, "score": 0.5, "rect": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}}],
        });
        let page = parse(&v);
        assert_eq!((page.name.as_str(), page.total, page.ready, page.pending), ("Jane Doe", 2, true, 7));
        assert_eq!(page.confirmed.len(), 1, "a face without a box or a photo is dropped");
        assert_eq!((page.confirmed[0].photo, page.confirmed[0].index), (3, 0));
        assert_eq!((page.more.len(), page.more[0].score), (1, 0.5));
        // nothing, or nonsense, is an empty page and not a crash
        for bad in [Value::Null, json!([]), json!({"confirmed": "x", "more": 5, "total": -1})] {
            assert_eq!(parse(&bad), PersonPage::default(), "{bad}");
        }
    }
}
