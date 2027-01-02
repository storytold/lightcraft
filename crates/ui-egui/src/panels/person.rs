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
use craft::theme::TypeRole;

const PAD: f32 = 20.0;
/// How many look-alikes More asks for: the most `faces.person` gives. The engine scores every unnamed face whatever the
/// number, so a long list costs little more than a short one, and "all above" reaches further down.
const MORE: usize = 1000;
const SECTION_H: f32 = 56.0;

#[derive(Clone, Debug, Default)]
pub struct Selection {
    name: String,
    active: bool,
    faces: std::collections::HashSet<(u64, usize)>,
    anchor: Option<(usize, bool)>,
    before_click: Option<BeforeClick>,
    confirmed: Arc<[Face]>,
}

#[derive(Clone, Debug)]
struct BeforeClick {
    face: (u64, usize),
    faces: std::collections::HashSet<(u64, usize)>,
    anchor: Option<(usize, bool)>,
}

/// A double-click opens the photo without retaining the first click's range/anchor changes.
fn click_confirmed(selection: &mut Selection, faces: &[Face], target: &Face, shift: bool, double: bool) {
    if double {
        if let Some(before) = selection.before_click.take().filter(|before| before.face == (target.photo, target.index)) {
            selection.faces = before.faces;
            selection.anchor = before.anchor;
        }
    } else {
        selection.before_click = Some(BeforeClick { face: (target.photo, target.index), faces: selection.faces.clone(), anchor: selection.anchor });
        select_confirmed(selection, faces, target, shift);
    }
}

/// Repeat the anchor's include/exclude action over a range of confirmed faces.
fn select_confirmed(selection: &mut Selection, faces: &[Face], target: &Face, shift: bool) {
    let Some(index) = faces.iter().position(|f| f.photo == target.photo && f.index == target.index) else { return };
    let key = (target.photo, target.index);
    let (start, selecting) = selection.anchor.filter(|_| shift).unwrap_or((index, !selection.faces.contains(&key)));
    for face in faces.get(start.min(index)..=start.max(index)).unwrap_or_default() {
        if selecting {
            selection.faces.insert((face.photo, face.index));
        } else {
            selection.faces.remove(&(face.photo, face.index));
        }
    }
    if !shift || selection.anchor.is_none() {
        selection.anchor = Some((index, selecting));
    }
}

/// One face: which photo, which of its regions, its catalog box, and (for the "More" faces) how alike.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub photo: u64,
    pub index: usize,
    pub rect: lightcraft_geom::Rect,
    pub review_token: String,
    pub score: f32,
}

impl Face {
    fn reviewed(&self) -> Value {
        json!({"photo": self.photo, "index": self.index, "rect": self.rect, "reviewToken": self.review_token})
    }
}

/// What `faces.person` said about one person.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PersonPage {
    pub name: String,
    pub total: usize,
    pub ignored_total: usize,
    pub confirmed: Arc<[Face]>,
    pub more: Vec<Face>,
    /// Recognition is on, so an empty "More" means "none yet" and not "not looking".
    pub ready: bool,
    pub pending: usize,
    pub updating: bool,
    pub matching: (usize, usize),
}

/// Keep the catalog box for commands; the detector-aligned display box is resolved when drawing.
fn face_of(v: &Value) -> Option<Face> {
    let rect = |r: &Value| Some(lightcraft_geom::Rect { x0: r["x0"].as_f64()?, y0: r["y0"].as_f64()?, x1: r["x1"].as_f64()?, y1: r["y1"].as_f64()? });
    Some(Face {
        photo: v["photo"].as_u64()?,
        index: usize::try_from(v["index"].as_u64()?).ok()?,
        rect: rect(&v["rect"])?,
        review_token: v["reviewToken"].as_str()?.to_owned(),
        score: v["score"].as_f64().unwrap_or(0.0) as f32,
    })
}

/// The engine's answer as a page (anything that does not make sense is left out).
pub fn parse(v: &Value) -> PersonPage {
    let faces = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(face_of).collect::<Vec<_>>()).unwrap_or_default();
    PersonPage {
        name: v["name"].as_str().unwrap_or("").to_string(),
        total: v["total"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        ignored_total: v["ignoredTotal"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or_default(),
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

/// The page for `name`, polled as matching progresses and refreshed after catalog, index or matching settings changes.
fn page_for(app: &mut LightcraftApp, name: &str, now: f64) -> Arc<PersonPage> {
    app.check_face_matching();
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
    let v = app
        .session
        .execute("faces.person", &json!({"name": name, "more": MORE, "budgetMs": 4, "moreOnly": retained.is_some()}))
        .unwrap_or(Value::Null);
    let mut page = parse(&v);
    let confirmed_indexed = if let Some((i, previous)) = retained {
        page.name = previous.name.clone();
        page.total = previous.total;
        page.ignored_total = previous.ignored_total;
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
    OpenDouble,
    Confirm,
    ConfirmAbove,
    Dismiss,
    Ignore,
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
        .filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index)))
        .find(|f| {
            let widget = format!("more-face:{}:{}", f.photo, f.index);
            app.widgets.iter().any(|(id, rect)| id == &widget && pointer.is_some_and(|p| rect.contains(p)))
        })
        .or_else(|| {
            let focused = ctx.memory(|m| m.focused())?;
            let widget = app.widget_hits.iter().find(|(_, hit)| hit.id == focused).map(|(id, _)| id.as_str())?;
            page.more
                .iter()
                .filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index)))
                .find(|f| widget == format!("more-face:{}:{}", f.photo, f.index) || widget == format!("more-face-above:{}:{}", f.photo, f.index))
        });
    let Some(target) = target else { return false };
    let more: Vec<&Face> = page.more.iter().filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index))).collect();
    confirm_above(app, ctx, &name, &more, target.score);
    true
}

/// Render confirmed faces and More suggestions with explicit selection and ignore actions.
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, name: &str) {
    let t = Tokens::get(ui.ctx());
    let now = ui.input(|i| i.time);
    let page = page_for(app, name, now);
    if page.updating {
        ui.ctx().request_repaint();
    }
    let shown_name = if page.name.is_empty() { name.to_string() } else { page.name.clone() };
    if app.ui.person_selection.name != shown_name {
        app.ui.person_selection = Selection { name: shown_name.clone(), ..Default::default() };
    }
    let selection = &mut app.ui.person_selection;
    // A background scan can change the catalog without changing this person's face identities.
    // Compare the confirmed list, including review tokens, not the global revision.
    if !Arc::ptr_eq(&selection.confirmed, &page.confirmed) {
        if selection.confirmed != page.confirmed {
            selection.faces.clear();
            selection.anchor = None;
            selection.before_click = None;
        }
        selection.confirmed = page.confirmed.clone();
    }
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.item);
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
        ui.label(RichText::new(&shown_name).font(Tokens::role(ui, TypeRole::Heading)).color(t.text));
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
                // (from the People view, the grid toggle goes back to the grid last on show)
                let _ = app.run("view.gridToggle", json!({}));
            }
        });
    });
    ui.add_space(gap.item);
    ui.horizontal_wrapped(|ui| {
        ui.add_space(PAD);
        let real = super::detail::host::live(ui);
        let button = |ui: &mut egui::Ui, id, label, enabled| {
            let button = Button::new(label).id_salt(id).enabled(enabled).show(ui);
            if real {
                register_response(id, button.response.rect, &button.response);
            }
            real && button.clicked()
        };
        let active = app.ui.person_selection.active;
        let label = if active { crate::i18n::tr("Done selecting") } else { crate::i18n::tr("Select faces…") };
        if button(ui, "person:selectFaces", label, true) {
            app.ui.person_selection.active = !active;
            app.ui.person_selection.faces.clear();
            app.ui.person_selection.before_click = None;
            app.ui.person_selection.anchor = None;
        }
        if app.ui.person_selection.active {
            if button(ui, "person:selectAll", crate::i18n::tr("Select all"), true) {
                app.ui.person_selection.before_click = None;
                app.ui.person_selection.faces.extend(page.confirmed.iter().map(|f| (f.photo, f.index)));
            }
            if button(ui, "person:clearSelection", crate::i18n::tr("Clear selection"), true) {
                app.ui.person_selection.faces.clear();
                app.ui.person_selection.before_click = None;
                app.ui.person_selection.anchor = None;
            }
            let count = app.ui.person_selection.faces.len();
            if button(ui, "person:ignoreSelected", crate::i18n::tr("Ignore selected faces"), count > 0) {
                let faces: Vec<_> = page
                    .confirmed
                    .iter()
                    .filter(|face| app.ui.person_selection.faces.contains(&(face.photo, face.index)))
                    .map(Face::reviewed)
                    .collect();
                match app.run("faces.ignore", json!({"faces": faces})) {
                    Ok(_) => {
                        app.ui.person_selection.faces.clear();
                        app.ui.person_selection.before_click = None;
                        app.ui.person_selection.anchor = None;
                    }
                    Err(error) => app.toast(ui.ctx(), error),
                }
            }
        }
    });
    if app.ui.person_selection.active {
        ui.label(crate::i18n::tr("Click faces to select or deselect. Shift-click extends that action to a range. Double-click opens a photo."));
    }
    ui.add_space(gap.stack);
    if page.total == 0 {
        if page.ignored_total > 0 {
            ui.vertical_centered(|ui| {
                ui.label(crate::i18n::tr("This person's faces are ignored."));
                let id = "person:ignoredFaces";
                let button = Button::new(crate::i18n::tr("Ignored faces…")).id_salt(id).show(ui);
                if super::detail::host::live(ui) {
                    register_response(id, button.response.rect, &button.response);
                    if button.clicked() {
                        let _ = app.run("view.ignoredFaces", json!({}));
                    }
                }
            });
        } else {
            super::empty_message(
                ui,
                ui.available_rect_before_wrap(),
                "No faces by that name",
                "They may have been renamed or removed. Go back to People",
            );
        }
        return;
    }
    let dismissed = &app.ui.dismissed_faces;
    let more: Vec<&Face> = page.more.iter().filter(|f| !dismissed.contains(&(f.photo, f.index))).collect();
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
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, viewport| {
        let width = ui.available_width();
        let cols = super::people::columns(width, edge);
        let row_h = edge + super::people::TILE_GAP;
        let confirmed_rows = page.confirmed.len().div_ceil(cols);
        let more_rows = more.len().div_ceil(cols);
        let more_top = PAD + confirmed_rows as f32 * row_h + 12.0;
        let total_h = more_top + SECTION_H + more_rows as f32 * row_h + PAD;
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
                let action = tile(
                    app,
                    ui,
                    &TileSpec { r: Rect::from_min_size(min, vec2(edge, edge)), f, ppp, more: false, name: &shown_name, above_count: 0 },
                );
                if action == Hit::Ignore {
                    hit = Some((action, f.clone()));
                } else if matches!(action, Hit::Open | Hit::OpenDouble) {
                    let double = action == Hit::OpenDouble;
                    if app.ui.person_selection.active {
                        click_confirmed(&mut app.ui.person_selection, &page.confirmed, f, ui.input(|i| i.modifiers.shift), double);
                    }
                    if !app.ui.person_selection.active || double {
                        hit = Some((Hit::Open, f.clone()));
                    }
                }
                if app.ui.person_selection.active && app.ui.person_selection.faces.contains(&(f.photo, f.index)) {
                    let rect = Rect::from_min_size(min, vec2(edge, edge));
                    ui.painter().rect_stroke(rect.shrink(1.0), 3.0, Stroke::new(3.0, t.accent), StrokeKind::Inside);
                    ui.painter().rect_filled(Rect::from_min_size(min, vec2(24.0, 24.0)), 3.0, t.accent);
                    ui.painter().text(min + vec2(12.0, 12.0), Align2::CENTER_CENTER, "✓", t.font(16.0), Color32::WHITE);
                }
            }
        }
        // the "More" section
        let heading = pos2(area.left() + PAD, area.top() + more_top + 14.0);
        let title = ui.painter().text(heading, Align2::LEFT_CENTER, "More", Tokens::role(ui, TypeRole::Heading), t.text);
        let sub = match &note {
            Some(n) => n.clone(),
            None => format!("Faces that look like {shown_name}. Click to confirm one, ↑ for all above, or × to hide."),
        };
        ui.painter().text(
            pos2(area.left() + PAD, area.top() + more_top + 36.0),
            Align2::LEFT_CENTER,
            sub,
            Tokens::role(ui, TypeRole::Body),
            t.text_dim,
        );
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
        for row in visible(grid_top, more_rows) {
            for col in 0..cols {
                let Some(f) = more.get(row * cols + col) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + super::people::TILE_GAP), grid_top + row as f32 * row_h);
                let above_count = more.iter().filter(|candidate| candidate.score >= f.score).count();
                match tile(app, ui, &TileSpec { r: Rect::from_min_size(min, vec2(edge, edge)), f, ppp, more: true, name: &shown_name, above_count }) {
                    Hit::Confirm => hit = Some((Hit::Confirm, (*f).clone())),
                    Hit::ConfirmAbove => hit = Some((Hit::ConfirmAbove, (*f).clone())),
                    Hit::Dismiss => hit = Some((Hit::Dismiss, (*f).clone())),
                    Hit::Ignore => hit = Some((Hit::Ignore, (*f).clone())),
                    _ => {}
                }
            }
        }
        // the picture cache keeps every face on screen
        app.renderer.want_variants(shown);
    });
    if let Some((what, f)) = hit {
        match what {
            Hit::Open | Hit::OpenDouble => {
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
                app.ui.dismissed_faces.insert((f.photo, f.index));
            }
            Hit::Ignore => {
                if let Err(error) = app.run("faces.ignore", json!({"faces": [f.reviewed()]})) {
                    app.toast(ui.ctx(), error);
                }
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
    let target = host(name.to_string()).tooltip(tip);
    let target =
        if !more && app.ui.person_selection.active { target.selected(app.ui.person_selection.faces.contains(&(f.photo, f.index))) } else { target };
    // The context menu follows its opener's ID. A replacement at this slot must
    // be a new opener, even though its automation name still addresses the slot.
    let lightcraft_geom::Rect { x0, y0, x1, y1 } = f.rect;
    let box_key = [x0, y0, x1, y1].map(f64::to_bits);
    let owner = (salt, app.session.library_generation(), name, f.photo, f.index, box_key, &f.review_token);
    let resp = super::detail::host::target(ui, owner, r, target);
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
    let photo = lightcraft_catalog::PhotoId(f.photo);
    if let Some(job) = app.session.face_job(photo, app.session.face_view(photo, f.rect), (r.width() * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if hovered {
        p.rect_stroke(r, 3.0, Stroke::new(1.5, t.photo_mark), StrokeKind::Outside);
    }
    if more && hovered {
        // a check at the bottom right says a click confirms; × hides and ↑ names all above this score
        let badge = Rect::from_min_size(pos2(r.right() - 28.0, r.bottom() - 28.0), vec2(24.0, 24.0));
        p.circle_filled(badge.center(), 12.0, t.shade(220));
        let c = badge.center();
        let check = [pos2(c.x - 5.0, c.y), pos2(c.x - 1.5, c.y + 4.0), pos2(c.x + 5.5, c.y - 4.0)];
        p.line_segment([check[0], check[1]], Stroke::new(2.0, t.photo_mark));
        p.line_segment([check[1], check[2]], Stroke::new(2.0, t.photo_mark));
        p.circle_filled(x_rect.center(), 10.0, t.shade(220));
        let xc: Pos2 = x_rect.center();
        p.line_segment([pos2(xc.x - 3.5, xc.y - 3.5), pos2(xc.x + 3.5, xc.y + 3.5)], Stroke::new(1.6, t.photo_mark));
        p.line_segment([pos2(xc.x - 3.5, xc.y + 3.5), pos2(xc.x + 3.5, xc.y - 3.5)], Stroke::new(1.6, t.photo_mark));
        p.rect_filled(above_rect, 4.0, t.shade(220));
        let ac = above_rect.center();
        let arrow = Stroke::new(2.0, t.photo_mark);
        p.line_segment([pos2(ac.x, ac.y + 5.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x - 4.0, ac.y - 1.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x, ac.y - 5.0), pos2(ac.x + 4.0, ac.y - 1.0)], arrow);
    }
    let mut ignore = false;
    super::detail::host::context_menu(ui, &resp, name, |ui| {
        let row = craft::ui::menu::MenuItem::new(crate::i18n::tr("Ignore face (blurry / not a face)")).id_salt("person:ignoreFace").show(ui);
        if super::detail::host::live(ui) {
            register_response("person:ignoreFace", row.response.rect, &row.response);
            ignore = row.ran;
        }
    });
    if ignore {
        return Hit::Ignore;
    }
    if more {
        if x_resp.as_ref().is_some_and(|x| x.clicked()) {
            Hit::Dismiss
        } else if above_resp.as_ref().is_some_and(|x| x.clicked()) {
            Hit::ConfirmAbove
        } else if resp.clicked() {
            Hit::Confirm
        } else {
            Hit::Nothing
        }
    } else if resp.double_clicked() {
        Hit::OpenDouble
    } else if resp.clicked() {
        Hit::Open
    } else {
        Hit::Nothing
    }
}

#[cfg(test)]
#[path = "tests_named_person_actions.rs"]
mod named_person_actions_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_keep_the_catalog_box_instead_of_the_detector_view() {
        let catalog = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.8, y1: 0.9 };
        let view = lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.6, y1: 0.6 };
        let face = json!({"photo": 1, "index": 0, "rect": catalog, "view": view, "reviewToken": "reviewed"});
        let page = parse(&json!({"confirmed": [face.clone()], "more": [face]}));
        assert_eq!(page.confirmed[0].rect, catalog);
        assert_eq!(page.more[0].rect, catalog);
        assert!(
            face_of(&json!({"photo": 1, "index": 0, "view": view, "reviewToken": "reviewed"})).is_none(),
            "a display box cannot identify a catalog region"
        );
    }

    #[test]
    fn ignoring_all_confirmed_faces_offers_the_ignored_faces_review() {
        use lightcraft_catalog::Op;
        use lightcraft_meta::{Region, RegionKind};

        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let id = app.session.catalog.photos().next().unwrap().id;
        let mut meta = app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = vec![Region {
            rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 },
            kind: RegionKind::Face,
            name: Some("Person".into()),
            description: None,
        }];
        app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
        let timeout = std::time::Duration::from_secs(15);
        h.app.run("view.person", json!({"name": "Nobody"})).unwrap();
        h.settle(timeout);
        assert!(h.painted_text().iter().any(|text| text == crate::i18n::tr("No faces by that name")));
        assert!(!h.app.widgets.iter().any(|(id, _)| id == "person:ignoredFaces"));

        h.app.run("view.person", json!({"name": "Person"})).unwrap();
        h.settle(timeout);
        for widget in ["person:selectFaces", "person:selectAll", "person:ignoreSelected"] {
            assert_eq!(h.request("ui.clickWidget", json!({"id": widget}), timeout)["ok"], true, "{widget}");
            h.step();
        }
        h.settle(timeout);
        assert!(h.painted_text().iter().any(|text| text == crate::i18n::tr("This person's faces are ignored.")));
        assert!(!h.painted_text().iter().any(|text| text == crate::i18n::tr("No faces by that name")));
        assert_eq!(h.request("ui.clickWidget", json!({"id": "person:ignoredFaces"}), timeout)["ok"], true);
        h.step();
        assert!(h.app.ui.ignored_faces.is_some());
    }

    /// Even a stale page handed to the UI must not let either ignore action target an index's
    /// replacement. Deliberately retain the old response: normal revision refresh is a separate
    /// defense, and must not mask a missing rectangle in either command payload.
    #[test]
    fn person_ignore_actions_reject_reused_indices_without_an_undo_step() {
        use lightcraft_catalog::Op;
        use lightcraft_meta::{Region, RegionKind};
        let timeout = std::time::Duration::from_secs(15);
        for action in ["bulk", "confirmed", "more"] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
            let ids: Vec<_> = app.session.catalog.photos().take(2).map(|photo| photo.id).collect();
            let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 };
            let replacement = lightcraft_geom::Rect { x0: 0.5, y0: 0.2, x1: 0.8, y1: 0.6 };
            for (i, id) in ids.iter().enumerate() {
                let mut meta = app.session.catalog.photo(*id).unwrap().meta.clone();
                let name = (i != 0 || action != "more").then(|| "Person".into());
                meta.regions = vec![Region { rect, kind: RegionKind::Face, name, description: None }];
                if i == 0 {
                    meta.regions.push(Region { rect: replacement, ..meta.regions[0].clone() });
                }
                app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
            }
            let mut page = parse(&app.session.execute("faces.person", &json!({"name": "Person"})).unwrap());
            if action == "more" {
                let unnamed = app.session.execute("faces.unnamed", &json!({})).unwrap();
                page.more = vec![Face { score: 0.8, ..face_of(&unnamed["faces"][0]).unwrap() }];
                page.ready = true;
            }
            app.session.execute("photo.removeRegion", &json!({"id": ids[0].0, "index": 0})).unwrap();
            let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
            h.app.run("view.person", json!({"name": "Person"})).unwrap();
            // Inject an old rendered response, independent of the normal revision invalidation.
            h.app.caches.person_page =
                Some(("Person".into(), h.app.session.catalog.revision, h.app.session.face_index_generation(), h.time(), Arc::new(page)));
            h.settle(timeout);
            let before: Vec<_> = ids.iter().map(|id| h.app.session.catalog.photo(*id).unwrap().meta.regions.clone()).collect();
            let undo = h.app.session.undo.len();
            if action == "bulk" {
                h.app.ui.person_selection.active = true;
                h.app.ui.person_selection.faces.extend(ids.iter().map(|id| (id.0, 0)));
                h.step();
                assert_eq!(h.request("ui.clickWidget", json!({"id": "person:ignoreSelected"}), timeout)["ok"], true);
            } else {
                let prefix = if action == "more" { "more-face" } else { "person-face" };
                let opened = h.request("ui.clickWidget", json!({"id": format!("{prefix}:{}:0", ids[0].0), "button": "right"}), timeout);
                assert_eq!(opened["ok"], true, "{opened}");
                h.step();
                assert_eq!(h.request("ui.clickWidget", json!({"id": "person:ignoreFace"}), timeout)["ok"], true);
            }
            h.step();
            for (id, regions) in ids.iter().zip(&before) {
                assert_eq!(&h.app.session.catalog.photo(*id).unwrap().meta.regions, regions, "{action}: no selected face may change");
            }
            assert_eq!(h.app.session.undo.len(), undo, "{action}: a refused stale action adds no undo step");
        }
    }

    #[test]
    fn refreshing_a_confirmed_face_does_not_retarget_its_open_ignore_menu() {
        check_open_menu_after_refresh(false);
    }

    #[test]
    fn same_box_refresh_does_not_retarget_an_open_ignore_menu() {
        check_open_menu_after_refresh(true);
    }

    fn check_open_menu_after_refresh(same_box: bool) {
        let timeout = std::time::Duration::from_secs(15);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let id = app.session.active().unwrap();
        let original = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 };
        let replacement = if same_box { original } else { lightcraft_geom::Rect { x0: 0.5, y0: 0.2, x1: 0.8, y1: 0.6 } };
        let mut meta = app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions =
            vec![lightcraft_meta::Region { rect: original, kind: lightcraft_meta::RegionKind::Face, name: Some("Person".into()), description: None }];
        app.session.commit("setup", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.run("view.person", json!({"name": "Person"})).unwrap();
        h.settle(timeout);
        let tile = format!("person-face:{}:0", id.0);
        let opened = h.request("ui.clickWidget", json!({"id": tile, "button": "right"}), timeout);
        assert_eq!(opened["ok"], true, "{opened}");
        h.step();
        let old_action = h.app.widgets.iter().find(|(widget, _)| widget == "person:ignoreFace").expect("open Ignore menu").1.center();

        let token = h.app.caches.person_page.as_ref().unwrap().4.confirmed[0].review_token.clone();
        if same_box {
            let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
            meta.regions[0].description = Some("Replacement".into());
            h.app.session.commit("refresh", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        } else {
            h.app.run("photo.setRegion", json!({"id": id, "index": 0, "rect": replacement})).unwrap();
        }
        h.step();
        h.step();
        let (_, _, _, _, page) = h.app.caches.person_page.as_ref().unwrap();
        assert_ne!(page.confirmed[0].review_token, token);
        assert_eq!(page.confirmed[0].rect, replacement, "the rendered page has received the replacement");
        let undo = h.app.session.undo.len();
        let clicked = h.request("ui.click", json!({"x": old_action.x, "y": old_action.y}), timeout);
        assert_eq!(clicked["ok"], true, "{clicked}");
        let face = &h.app.session.catalog.photo(id).unwrap().meta.regions[0];
        assert_eq!(face.kind, lightcraft_meta::RegionKind::Face);
        assert_eq!(face.rect, replacement);
        assert_eq!(h.app.session.undo.len(), undo, "the stale menu cannot create an Undo step");

        assert_eq!(h.request("ui.clickWidget", json!({"id": tile, "button": "right"}), timeout)["ok"], true);
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "person:ignoreFace"}), timeout)["ok"], true);
        assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0].kind, lightcraft_meta::RegionKind::IgnoredFace);
    }

    /// The suggested-face context menu must persist ignoring, without confirming the suggestion.
    #[test]
    fn more_face_context_menu_ignores_the_suggestion_with_one_undo() {
        use std::time::Duration;
        let t = Duration::from_secs(15);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        let ids: Vec<_> = app.session.catalog.photos().map(|p| p.id).take(2).collect();
        assert_eq!(ids.len(), 2);
        let rect = lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.6, y1: 0.6 };
        for (i, id) in ids.iter().enumerate() {
            let mut meta = app.session.catalog.photo(*id).unwrap().meta.clone();
            meta.regions = vec![lightcraft_meta::Region {
                rect,
                kind: lightcraft_meta::RegionKind::Face,
                name: (i == 0).then(|| "Person".into()),
                description: None,
            }];
            app.session.commit("setup", lightcraft_catalog::Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
        }
        let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
        h.step();
        h.app.run("view.person", json!({"name": "Person"})).unwrap();
        let mut page = parse(&h.app.session.execute("faces.person", &json!({"name": "Person"})).unwrap());
        let unnamed = h.app.session.execute("faces.unnamed", &json!({})).unwrap();
        page.more = vec![Face { score: 0.8, ..face_of(&unnamed["faces"][0]).unwrap() }];
        page.ready = true;
        h.app.caches.person_page =
            Some(("Person".into(), h.app.session.catalog.revision, h.app.session.face_index_generation(), h.time(), Arc::new(page)));
        h.settle(t);
        let menu = h.request("ui.clickWidget", json!({"id": format!("more-face:{}:0", ids[1].0), "button": "right"}), t);
        assert_eq!(menu["ok"], true, "{menu}");
        h.step();
        if let Some(path) = std::env::var_os("LIGHTCRAFT_MORE_IGNORE_SCREENSHOT") {
            let shot = h.snapshot(t);
            let image = lightcraft_raster::Rgba8::from_fn(shot.size[0], shot.size[1], |x, y| shot.pixels[y * shot.size[0] + x].to_array());
            let png = lightcraft_engine::export::encode_image(
                &image,
                &lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() },
            )
            .unwrap();
            std::fs::write(path, png).unwrap();
        }
        let undo = h.app.session.undo.len();
        let ignored = h.request("ui.clickWidget", json!({"id": "person:ignoreFace"}), t);
        assert_eq!(ignored["ok"], true, "{ignored}");
        h.step();
        h.settle(t);
        let photo = h.app.session.catalog.photo(ids[1]).unwrap();
        assert_eq!(photo.meta.regions[0].kind, lightcraft_meta::RegionKind::IgnoredFace);
        assert!(photo.meta.regions[0].name.is_none(), "ignoring must not confirm the suggested name");
        assert_eq!(photo.meta.regions[0].rect, rect);
        assert_eq!(h.app.session.undo.len(), undo + 1);
        assert!(!h.app.widgets.iter().any(|(id, _)| id == &format!("more-face:{}:0", ids[1].0)));
        assert_eq!(h.app.session.catalog.photo(ids[0]).unwrap().meta.regions[0].name.as_deref(), Some("Person"));
        h.app.run("edit.undo", json!({})).unwrap();
        assert_eq!(h.app.session.catalog.photo(ids[1]).unwrap().meta.regions[0].kind, lightcraft_meta::RegionKind::Face);
        h.app.run("edit.redo", json!({})).unwrap();
        assert_eq!(h.app.session.catalog.photo(ids[1]).unwrap().meta.regions[0].kind, lightcraft_meta::RegionKind::IgnoredFace);
    }

    /// Confirmed tiles expose both states to screen readers, not only their names.
    #[test]
    fn confirmed_tiles_announce_selection() {
        use egui_kittest::{Harness, kittest::NodeT};
        for (active, selected) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
            app.ui.person_selection.active = active;
            if selected {
                app.ui.person_selection.faces.insert((99, 0));
            }
            let h = Harness::builder().build_ui_state(
                |ui, app: &mut LightcraftApp| {
                    let face = Face {
                        photo: 99,
                        index: 0,
                        rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 },
                        review_token: "fixture".into(),
                        score: 0.0,
                    };
                    tile(
                        app,
                        ui,
                        &TileSpec {
                            r: Rect::from_min_size(ui.cursor().min, vec2(100.0, 100.0)),
                            f: &face,
                            ppp: 1.0,
                            more: false,
                            name: "Person",
                            above_count: 0,
                        },
                    );
                },
                app,
            );
            let node = h.root().children_recursive().find(|n| n.accesskit_node().label().as_deref() == Some("Person")).unwrap();
            assert_eq!(
                node.accesskit_node().toggled(),
                active.then_some(if selected { egui::accesskit::Toggled::True } else { egui::accesskit::Toggled::False })
            );
        }
    }

    /// An unrelated catalog revision keeps selection, but a different face at the same index does not.
    #[test]
    fn confirmed_selection_survives_unrelated_changes_but_not_reused_indices() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let id = app.session.catalog.photos().next().unwrap().id;
        let mut meta = app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = (0..2)
            .map(|i| lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.1 + f64::from(i) * 0.3, y0: 0.1, x1: 0.3 + f64::from(i) * 0.3, y1: 0.4 },
                kind: lightcraft_meta::RegionKind::Face,
                name: Some("Person".into()),
                description: None,
            })
            .collect();
        app.session.commit("setup", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
        let timeout = std::time::Duration::from_secs(15);
        h.app.run("view.person", json!({"name": "Person"})).unwrap();
        h.settle(timeout);
        h.app.ui.person_selection.active = true;
        let faces = h.app.ui.person_selection.confirmed.clone();
        select_confirmed(&mut h.app.ui.person_selection, &faces, &faces[0], false);
        h.app.session.execute("photo.rate", &json!({"ids": [id.0], "rating": 4})).unwrap();
        h.step();
        assert_eq!(h.app.ui.person_selection.faces.len(), 1);
        assert!(h.app.ui.person_selection.anchor.is_some());
        let other = h.app.session.catalog.photos().find(|p| p.id != id).unwrap().id;
        let mut meta = h.app.session.catalog.photo(other).unwrap().meta.clone();
        let mut detected = h.app.session.catalog.photo(id).unwrap().meta.regions[0].clone();
        detected.name = None;
        meta.regions.push(detected);
        h.app.session.commit("background detections", lightcraft_catalog::Op::SetMeta { id: other, meta: Box::new(meta) }).unwrap();
        h.step();
        assert_eq!(h.app.ui.person_selection.faces.len(), 1);
        assert!(h.app.ui.person_selection.anchor.is_some());
        h.app.session.execute("photo.removeRegion", &json!({"id": id.0, "index": 0})).unwrap();
        h.step();
        assert!(h.app.ui.person_selection.faces.is_empty());
        assert!(h.app.ui.person_selection.anchor.is_none());
    }

    /// Double-click navigation restores the whole pre-click range and anchor on return.
    #[test]
    fn double_clicking_a_confirmed_face_preserves_selection_and_anchor() {
        let timeout = std::time::Duration::from_secs(15);
        for case in 0..3 {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
            let ids: Vec<_> = app.session.catalog.photos().take(4).map(|p| p.id).collect();
            for id in ids {
                let mut meta = app.session.catalog.photo(id).unwrap().meta.clone();
                meta.regions = vec![lightcraft_meta::Region {
                    rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 },
                    kind: lightcraft_meta::RegionKind::Face,
                    name: Some("Person".into()),
                    description: None,
                }];
                app.session.commit("setup", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
            }
            let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
            h.app.run("view.person", json!({"name": "Person"})).unwrap();
            h.settle(timeout);
            let faces = parse(&h.app.session.execute("faces.person", &json!({"name": "Person"})).unwrap()).confirmed;
            assert_eq!(faces.len(), 4);
            h.app.ui.person_selection.active = true;
            select_confirmed(&mut h.app.ui.person_selection, &faces, &faces[0], false);
            if case == 2 {
                select_confirmed(&mut h.app.ui.person_selection, &faces, &faces[3], true);
                select_confirmed(&mut h.app.ui.person_selection, &faces, &faces[1], false);
            }
            let before = h.app.ui.person_selection.clone();
            // Keep these two clicks separate from setup/navigation click bursts.
            for _ in 0..60 {
                h.step();
            }
            let widget = format!("person-face:{}:{}", faces[3].photo, faces[3].index);
            let params = json!({"id": widget, "shift": case != 0});
            assert_eq!(h.request("ui.clickWidget", params.clone(), timeout)["ok"], true);
            h.step();
            assert_ne!(h.app.ui.person_selection.faces, before.faces);
            assert_eq!(h.request("ui.clickWidget", params, timeout)["ok"], true);
            h.step();
            assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "case {case}");
            h.app.run("view.back", json!({})).unwrap();
            h.step();
            assert_eq!(h.app.ui.person_page.as_deref(), Some("Person"));
            assert_eq!(h.app.ui.person_selection.faces, before.faces, "case {case}");
            assert_eq!(h.app.ui.person_selection.anchor, before.anchor, "case {case}");
        }
    }

    /// Shift ranges repeat the anchor action for both inclusion and exclusion.
    #[test]
    fn confirmed_face_selection_extends_include_and_exclude_ranges() {
        let faces: Vec<_> = (0..4)
            .map(|photo| Face {
                photo,
                index: 0,
                rect: lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 },
                review_token: photo.to_string(),
                score: 0.0,
            })
            .collect();
        let mut selected = Selection::default();
        select_confirmed(&mut selected, &faces, &faces[0], false);
        select_confirmed(&mut selected, &faces, &faces[3], true);
        assert_eq!(selected.faces.len(), 4);
        select_confirmed(&mut selected, &faces, &faces[1], false);
        select_confirmed(&mut selected, &faces, &faces[3], true);
        assert_eq!(selected.faces, std::collections::HashSet::from([(0, 0)]));
    }

    #[test]
    fn all_above_uses_score_including_later_ties_and_only_visible_faces() {
        let face = |photo, score| Face {
            photo,
            index: 0,
            rect: lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 },
            review_token: photo.to_string(),
            score,
        };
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
                {"photo": 3, "index": 0, "reviewToken": "one", "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
                {"photo": 4, "index": 1, "reviewToken": "two"},
                {"photo": "x", "index": 0, "reviewToken": "three", "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
            ],
            "more": [{"photo": 9, "index": 2, "reviewToken": "four", "score": 0.5, "rect": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}}],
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
