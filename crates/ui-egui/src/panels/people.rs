//! People: a card per person named on faces (read from XMP): a close-up of their face and how many photos they are in
//! (a small number on the picture). A click opens that person's page (`person.rs`): only their cropped faces, and the
//! faces that look like them. Below the people, the faces nobody has named yet (`unnamed.rs`), to be named a group at a
//! time.
//!
//! The thumbnail-size slider in the bottom bar sizes the faces here too (with its own smaller and larger limits), and
//! every face is cut from the same kind of box (the detector's, once the scan has looked at it), so faces are shown
//! equally close. Only the rows on screen ask for a face render (the engine caches them, memory and disk).

use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::IconSpec;
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::Person;
use serde_json::json;

use crate::LightcraftApp;
use crate::theme::Tokens;
use craft::theme::TypeRole;

const GAP: f32 = 14.0;
pub(super) const PAD: f32 = 20.0;
const HEADER_H: f32 = 44.0;
/// The name under a card's picture.
const NAME_H: f32 = 26.0;
/// The unnamed-faces heading and its hints.
const SECTION_H: f32 = 70.0;

/// The people to offer for `typed` (trimmed, lower case) in a name box: the names that start with it, then those that have
/// it further in ("Doe, Jane" for "jane"), each in the order given.
pub(crate) fn names_matching<'a>(people: &'a [String], typed: &str) -> Vec<&'a String> {
    let found = people.iter().filter_map(|p| Some((p.to_lowercase().find(typed)? == 0, p)));
    let (mut names, inside): (Vec<_>, Vec<_>) = found.partition(|(first, _)| *first);
    names.extend(inside);
    names.into_iter().map(|(_, p)| p).collect()
}

/// `thumb` (the thumbnail slider, 90 to 480) as a position between `low` and `high`.
fn between(thumb: f32, low: f32, high: f32) -> f32 {
    let f = (thumb - 90.0) / (480.0 - 90.0);
    low + if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.4 } * (high - low)
}

/// A person card's face picture (points) for the thumbnail slider's value.
pub fn card_edge(thumb: f32) -> f32 {
    between(thumb, 84.0, 260.0)
}

/// A face tile's picture (points), for the unnamed faces and a person's page.
pub fn tile_edge(thumb: f32) -> f32 {
    between(thumb, 56.0, 180.0)
}

/// How many `edge`-wide cells (with the gap between them) fit across `width`.
pub(super) fn columns(width: f32, edge: f32) -> usize {
    (((width - PAD * 2.0 + GAP) / (edge + GAP)).floor() as usize).max(1)
}

pub(super) const TILE_GAP: f32 = GAP;

/// `text` shortened with "…" until it is no wider than `max_w` in `font` (measured, not guessed).
pub(super) fn fit(painter: &egui::Painter, text: &str, font: egui::FontId, max_w: f32) -> String {
    let width = |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    (1..chars.len()).rev().map(|n| chars[..n].iter().collect::<String>() + "…").find(|s| width(s) <= max_w).unwrap_or_else(|| "…".to_string())
}

/// The list of people was drawn, but its unnamed faces are held back while they are put in order
/// for the first time ([`super::unnamed::Unnamed::is_waiting`]): their pictures have not been asked
/// for yet, so the view has not said what it needs (issue #260).
pub fn holds_back_faces(app: &LightcraftApp) -> bool {
    app.ui.view == crate::state::ViewMode::People
        && app.ui.person_page.is_none()
        && app.caches.unnamed.as_ref().is_some_and(|(_, list)| list.is_waiting())
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if let Some(name) = app.ui.person_page.clone() {
        return super::person::show(app, ui, &name);
    }
    let t = Tokens::get(ui.ctx());
    let now = ui.input(|i| i.time);
    let thumb = app.ui.thumb_size;
    let people = app.caches.people(&app.session);
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
    let title = ui.painter().text(
        pos2(head.left() + PAD, head.center().y),
        Align2::LEFT_CENTER,
        crate::i18n::tr("Named People"),
        Tokens::role(ui, TypeRole::Heading),
        t.text,
    );
    // the source they come from, when the view shows a part of the library (an album, a folder, Picks…)
    let narrowed = app.session.people_follow_source();
    let title = if narrowed {
        let source = fit(ui.painter(), &crate::i18n::source_title(&app.session), Tokens::role(ui, TypeRole::Body), 260.0);
        let r = ui.painter().text(
            pos2(title.right() + 8.0, head.center().y),
            Align2::LEFT_CENTER,
            format!("· {source}"),
            Tokens::role(ui, TypeRole::Body),
            t.text_dim,
        );
        crate::widgets::register(ui, "people:source", r);
        ui.interact(r, egui::Id::unique("people-source"), Sense::hover())
            .on_hover_text(crate::i18n::tr("The people in the photos this view shows. Choose All Photos to see everyone."));
        title.union(r)
    } else {
        title
    };
    // the person page last left (a face opened from it, or its back button): one click returns to it
    if let Some(last) = app.ui.last_person.clone().filter(|n| people.iter().any(|p| &p.name == n)) {
        let label = fit(ui.painter(), &last, Tokens::role(ui, TypeRole::Body), 224.0);
        let width = ui.painter().layout_no_wrap(label.clone(), Tokens::role(ui, TypeRole::Body), Color32::WHITE).size().x + 44.0;
        let r = Rect::from_min_size(pos2(title.right() + 14.0, head.center().y - 12.0), vec2(width, 24.0));
        let back = Button::new(label)
            .id_salt("people:last")
            .variant(craft::theme::Variant::GHOST)
            .trailing_icon(IconSpec::glyph(&super::detail::host::IconGlyph(crate::icons::Icon::ChevronRight)))
            .tooltip(crate::i18n::tr("Back to this person"))
            .show_at(ui, r);
        if super::detail::host::live(ui) {
            crate::widgets::register_response("people:last", r, &back.response);
            if back.clicked() {
                let _ = app.run("view.person", json!({"name": last}));
            }
        }
    }
    ui.painter().text(
        pos2(head.right() - PAD, head.center().y),
        Align2::RIGHT_CENTER,
        people.len().to_string(),
        Tokens::role(ui, TypeRole::Body),
        t.text_dim,
    );
    // until face recognition is set up: what it takes, and a button that does the next step
    super::faces::setup_banner(app, ui);
    // the filters narrowing the list (a date, a keyword…), removable here
    let chips = lightcraft_engine::filter_chips(&app.session.filter, &app.session.catalog);
    super::chips::show(app, ui, &chips);
    // the unnamed faces of what the view shows now, asked for first: a selection that left the view's scope (its
    // source or filter changed while the view stayed open) is dropped before the box below can name it
    let unnamed = super::unnamed::faces(app, now);
    // what is selected below, and the box to name it with
    super::unnamed::naming_bar(app, ui);
    if app.caches.faces_ordering {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    let tiles: &[super::unnamed::UnnamedFace] = if unnamed.is_waiting() { &[] } else { &unnamed.faces };
    if people.is_empty() && unnamed.faces.is_empty() {
        let (title, body) = if !chips.is_empty() && narrowed {
            ("No named people in these photos", "Remove a filter above, or choose All Photos in the sidebar")
        } else if !chips.is_empty() {
            ("No named people in these photos", "Remove a filter above, or choose Clear all")
        } else if narrowed {
            ("No people in these photos", "Choose All Photos in the sidebar to see everyone")
        } else {
            ("No people yet", "Face names written to XMP by Lightroom and other apps show up here, and faces found in your photos can be named.")
        };
        super::empty_message(ui, ui.available_rect_before_wrap(), title, body);
        return;
    }
    let ppp = ui.ctx().pixels_per_point();
    let active = app.session.filter.person.clone();
    let (edge, tile) = (card_edge(thumb), tile_edge(thumb));
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, viewport| {
        let width = ui.available_width();
        let cols = columns(width, edge);
        let row_h = edge + NAME_H + GAP;
        let rows = people.len().div_ceil(cols);
        let named_h = if people.is_empty() { 40.0 } else { PAD + rows as f32 * row_h };
        let (tile_cols, tile_row) = (columns(width, tile), tile + GAP);
        let tile_rows = tiles.len().div_ceil(tile_cols);
        let section_top = named_h + 6.0;
        let (area, _) = ui.allocate_exact_size(vec2(width, section_top + SECTION_H + tile_rows as f32 * tile_row + PAD), Sense::hover());
        let visible = |top: f32, rows: usize, row_h: f32| {
            let first = ((viewport.top() - top) / row_h).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - top) / row_h).ceil().max(0.0) as usize).min(rows);
            first..last
        };
        if people.is_empty() {
            let none = if narrowed {
                "No one in these photos is named yet. Name the faces below."
            } else {
                "No named people yet. Name the faces below to start."
            };
            ui.painter().text(
                pos2(area.left() + PAD, area.top() + 24.0),
                Align2::LEFT_CENTER,
                crate::i18n::tr(none),
                Tokens::role(ui, TypeRole::Body),
                t.text_dim,
            );
        }
        let mut shown = 0;
        for row in visible(PAD, rows, row_h) {
            for col in 0..cols {
                let Some(person) = people.get(row * cols + col) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + GAP), PAD + row as f32 * row_h);
                let selected = active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&person.name));
                card(app, ui, person, Rect::from_min_size(min, vec2(edge, edge + NAME_H)), edge, ppp, selected);
            }
        }
        // the faces nobody has named
        let top = area.top() + section_top;
        ui.painter().line_segment([pos2(area.left() + PAD, top), pos2(area.right() - PAD, top)], Stroke::new(1.0, t.button_border));
        super::unnamed::section_header(app, ui, &unnamed, pos2(area.left() + PAD, top + 14.0), area.right() - PAD);
        let grid_top = section_top + SECTION_H;
        for row in visible(grid_top, tile_rows, tile_row) {
            for col in 0..tile_cols {
                let i = row * tile_cols + col;
                let Some(face) = tiles.get(i) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (tile + GAP), grid_top + row as f32 * tile_row);
                super::unnamed::tile(app, ui, &unnamed, i, Rect::from_min_size(min, vec2(tile, tile)), face, ppp);
            }
        }
        // the picture cache keeps all of them (a fixed budget would evict and re-request the same few every frame)
        app.renderer.want_variants(shown);
    });
}

/// The badge on a person's picture: the full number of photos (the app has no digit-grouping helper, so counts elsewhere are plain too).
fn badge_count(count: usize) -> String {
    count.to_string()
}

/// "6110 photos", for what assistive tools announce.
fn photo_count_text(count: usize) -> String {
    crate::i18n::tr_format!("{n} photo{}", if count == 1 { "" } else { "s" }, n = count)
}

fn card(app: &mut LightcraftApp, ui: &mut egui::Ui, person: &Person, r: Rect, edge: f32, ppp: f32, selected: bool) {
    let t = Tokens::get(ui.ctx());
    let face = Rect::from_min_size(r.min, vec2(edge, edge));
    let resp = super::detail::host::target(
        ui,
        ("person-card", &person.name),
        r,
        super::detail::host::Target::new(format!("{}, {}", person.name, photo_count_text(person.count)))
            .tooltip(crate::i18n::tr_format!("{} — show their photos", person.name)),
    );
    if super::detail::host::live(ui) {
        crate::widgets::register_response(format!("person:{}", person.name), r, &resp);
    }
    let view = app.session.face_view(person.photo, person.face);
    let p = ui.painter();
    p.rect_filled(face, 3.0, t.canvas);
    if let Some(job) = app.session.face_job(person.photo, view, (edge * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), face, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    // how many photos they are in, on the picture
    let g = p.layout_no_wrap(badge_count(person.count), Tokens::role(ui, TypeRole::Caption), t.photo_mark);
    let pill = Rect::from_min_size(
        pos2((face.right() - g.size().x - 14.0).max(face.left() + 2.0), face.bottom() - g.size().y - 11.0),
        g.size() + vec2(10.0, 6.0),
    );
    p.rect_filled(pill, 4.0, t.shade(175));
    p.galley(pill.min + vec2(5.0, 3.0), g, t.photo_mark);
    if selected {
        super::grid::selection_ring(p, &t, face, lightcraft_engine::SelectionState::Active);
    } else if resp.hovered() {
        p.rect_stroke(face, 3.0, Stroke::new(1.0, t.text_dim), StrokeKind::Outside);
    }
    // a long name must not run past the card
    let name = fit(p, &person.name, Tokens::role(ui, TypeRole::BodyStrong), edge);
    p.text(pos2(r.left() + 2.0, face.bottom() + 14.0), Align2::LEFT_CENTER, name, Tokens::role(ui, TypeRole::BodyStrong), t.text);
    let full = person.name.clone();
    super::detail::host::context_menu(ui, &resp, crate::i18n::tr("Person"), |ui| {
        let row = craft::ui::menu::MenuItem::new(crate::i18n::tr("Rename Person…")).id_salt("personMenu:rename").show(ui);
        if super::detail::host::live(ui) {
            crate::widgets::register_response("personMenu:rename", row.response.rect, &row.response);
            if row.ran {
                open_rename(app, &full);
            }
        }
    });
    if resp.clicked() {
        let _ = app.run("view.person", json!({"name": person.name}));
    }
}

/// The Rename Person dialog, prefilled with the name the card shows.
pub(crate) fn open_rename(app: &mut LightcraftApp, name: &str) {
    app.ui.dialog = Some(crate::state::Dialog::RenamePerson { from: name.to_string(), to: name.to_string(), merge: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_badge_shows_the_full_count_not_a_capped_one() {
        assert_eq!((badge_count(6110), badge_count(1), badge_count(999_999)), ("6110".to_string(), "1".to_string(), "999999".to_string()));
        assert_eq!(photo_count_text(6110), "6110 photos");
        assert_eq!(photo_count_text(1), "1 photo");
    }

    #[test]
    fn a_name_is_offered_wherever_it_has_what_is_typed_and_first_when_it_starts_with_it() {
        let people = ["Ann Smith", "Doe, Jane", "Jane Roe", "Zoë Janeway"].map(String::from);
        assert_eq!(names_matching(&people, "jane"), ["Jane Roe", "Doe, Jane", "Zoë Janeway"]);
        assert!(names_matching(&people, "janet").is_empty());
    }

    #[test]
    fn faces_follow_the_thumbnail_slider_within_their_own_limits() {
        assert_eq!((card_edge(90.0), card_edge(480.0)), (84.0, 260.0));
        assert_eq!((tile_edge(90.0), tile_edge(480.0)), (56.0, 180.0));
        // between, growing with the slider; beyond its ends, held at the limits; nonsense, a middle size
        assert!(card_edge(220.0) > card_edge(150.0) && tile_edge(300.0) > tile_edge(220.0));
        assert_eq!((card_edge(-5.0), card_edge(10_000.0)), (84.0, 260.0));
        assert!(card_edge(f32::NAN) > 84.0 && card_edge(f32::NAN) < 260.0);
        // there is always at least one column, whatever the width
        assert_eq!((columns(0.0, 260.0), columns(-50.0, 260.0), columns(f32::NAN, 100.0)), (1, 1, 1));
        assert!(columns(1400.0, 84.0) > columns(1400.0, 260.0));
    }
}
