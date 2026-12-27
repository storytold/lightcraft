//! The unnamed faces in the People view: every face nobody has named, as cropped pictures, with look-alikes next to each
//! other (once recognition has looked at them). Click faces to select them (Shift-click selects a range), type a name in
//! the bar above, press Enter: they are all named at once, in one undo step. A face the named ones recognise carries the
//! name they suggest. Under every face is its name strip: the suggested name, or a question mark. A click on it opens the
//! name box on the tile; the tick next to a suggested name accepts it for that face alone.
//!
//! The engine does the looking (`faces.unnamed`) and the naming (`faces.nameFaces`); this draws and selects.

use std::sync::Arc;

use craft::ui::buttons::Button;
use craft::ui::contract::{Props, Show};

use egui::{Align2, Color32, Rect, RichText, Stroke, StrokeKind, pos2, vec2};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::theme::Tokens;

/// One unnamed face: which photo and region, the box to show it by, and a suggested name.
#[derive(Clone, Debug, PartialEq)]
pub struct UnnamedFace {
    pub photo: u64,
    pub index: usize,
    pub view: lightcraft_geom::Rect,
    pub suggestion: Option<String>,
}

/// What `faces.unnamed` said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unnamed {
    /// Unnamed faces in the library (more than are listed when the list was cut).
    pub total: usize,
    pub faces: Vec<UnnamedFace>,
    /// Look-alikes are next to each other.
    pub ordered: bool,
    /// Recognition is running.
    pub ready: bool,
}

fn rect_of(v: &Value) -> Option<lightcraft_geom::Rect> {
    Some(lightcraft_geom::Rect { x0: v["x0"].as_f64()?, y0: v["y0"].as_f64()?, x1: v["x1"].as_f64()?, y1: v["y1"].as_f64()? })
}

fn face_of(v: &Value) -> Option<UnnamedFace> {
    Some(UnnamedFace {
        photo: v["photo"].as_u64()?,
        index: usize::try_from(v["index"].as_u64()?).ok()?,
        view: rect_of(&v["view"]).or_else(|| rect_of(&v["rect"]))?,
        suggestion: v["suggestion"]["name"].as_str().map(str::to_string),
    })
}

/// The engine's answer as a list (anything that does not make sense is left out).
pub fn parse(v: &Value) -> Unnamed {
    Unnamed {
        total: v["total"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        faces: v["faces"].as_array().map(|a| a.iter().filter_map(face_of).collect()).unwrap_or_default(),
        ordered: v["ordered"] == true,
        ready: v["ready"] == true,
    }
}

/// The unnamed faces, asked for again only when the catalog changed, or (while the scan runs and learns more faces) at
/// most every few seconds, since putting look-alikes together looks at every pair.
pub fn faces(app: &mut LightcraftApp, now: f64) -> Arc<Unnamed> {
    let (rev, indexed) = (app.session.catalog.revision, app.caches.faces_indexed);
    if let Some((r, i, at, list)) = &app.caches.unnamed
        && *r == rev
        && (*i == indexed || now - *at < 3.0)
    {
        return list.clone();
    }
    let v = app.session.execute("faces.unnamed", &json!({})).unwrap_or(Value::Null);
    let list = Arc::new(parse(&v));
    // what was selected and has since been named (or removed) is no longer selected
    let present: std::collections::HashSet<(u64, usize)> = list.faces.iter().map(|f| (f.photo, f.index)).collect();
    app.ui.unnamed_selected.retain(|k| present.contains(k));
    app.caches.unnamed = Some((rev, indexed, now, list.clone()));
    list
}

/// A click on face number `i` of `list`: select it (or deselect it), or with Shift every face from the last one clicked.
fn click(app: &mut LightcraftApp, list: &Unnamed, i: usize, shift: bool) {
    let Some(f) = list.faces.get(i) else { return };
    match app.ui.unnamed_anchor.filter(|_| shift) {
        Some(a) => {
            for f in list.faces.get(a.min(i)..=a.max(i)).unwrap_or_default() {
                app.ui.unnamed_selected.insert((f.photo, f.index));
            }
        }
        None => {
            let key = (f.photo, f.index);
            if !app.ui.unnamed_selected.remove(&key) {
                app.ui.unnamed_selected.insert(key);
            }
            app.ui.unnamed_anchor = Some(i);
        }
    }
    // typing goes to the name box at once
    app.ui.unnamed_focus = !app.ui.unnamed_selected.is_empty();
}

/// The name strip under a tile's picture (points).
pub const STRIP_H: f32 = 22.0;

/// The strip's text: the suggested name and a question mark, or a lone question mark.
fn strip_label(suggestion: Option<&str>) -> String {
    suggestion.map_or_else(|| "?".to_string(), |s| format!("{s}?"))
}

/// Open the name box on face `f`: its suggested name filled in and selected, or empty.
fn open(app: &mut LightcraftApp, ctx: &egui::Context, f: &UnnamedFace) {
    let input = crate::name_box::NameBoxState::open(f.suggestion.clone().unwrap_or_default(), ctx.cumulative_pass_nr());
    let photo = app.session.catalog.photo(lightcraft_catalog::PhotoId(f.photo));
    let rect = photo.and_then(|p| p.meta.regions.get(f.index)).map(|r| r.rect).unwrap_or_default();
    app.ui.name_edit = Some(crate::state::NameEdit { photo: f.photo, index: f.index, rect, input });
}

/// The photo's faces can change under an open name box (a command removes one): the box stays with its own face, and
/// closes when that is gone.
pub fn follow_edit(app: &mut LightcraftApp) {
    let Some(e) = app.ui.name_edit.as_mut() else { return };
    let photo = app.session.catalog.photo(lightcraft_catalog::PhotoId(e.photo));
    let regions = photo.map(|p| p.meta.regions.as_slice()).unwrap_or_default();
    if regions.get(e.index).is_none_or(|r| r.rect != e.rect) {
        match regions.iter().position(|r| r.rect == e.rect) {
            Some(index) => e.index = index,
            None => app.ui.name_edit = None,
        }
    }
}

/// The faces the name box on `face` names: every selected face, in the order shown, when `face` is one of them; else `face`
/// alone.
fn targets(selected: &std::collections::HashSet<(u64, usize)>, list: &Unnamed, face: (u64, usize)) -> Vec<(u64, usize)> {
    if selected.contains(&face) { list.faces.iter().map(|f| (f.photo, f.index)).filter(|k| selected.contains(k)).collect() } else { vec![face] }
}

/// The name each of `targets` gets when the box on `face`, showing `shown`, is confirmed as it opened: `face` the name
/// shown, though recognition may suggest another one by now; every other face the name suggested for it.
fn confirmed(list: &Unnamed, targets: &[(u64, usize)], face: (u64, usize), shown: &str) -> Vec<((u64, usize), String)> {
    let suggested = |k: (u64, usize)| list.faces.iter().find(|f| (f.photo, f.index) == k).and_then(|f| f.suggestion.clone());
    targets.iter().filter_map(|k| Some((*k, if *k == face { shown.to_string() } else { suggested(*k)? }))).collect()
}

/// Give each face its name, as one undo step (a face with an empty name is left alone). A naming that fails says why.
fn name_each(app: &mut LightcraftApp, ctx: &egui::Context, names: &[((u64, usize), String)]) {
    let faces: Vec<Value> = names
        .iter()
        .filter(|(_, name)| !name.trim().is_empty())
        .map(|((photo, index), name)| json!({"photo": photo, "index": index, "name": name}))
        .collect();
    if !faces.is_empty()
        && let Err(error) = app.run("faces.nameFaces", json!({"faces": faces}))
    {
        app.toast_error(ctx, error);
    }
}

/// The tile Tab (or Shift-Tab) leads to from tile `at`, going round, past the faces in `skip` (they are being named).
fn neighbour(list: &Unnamed, at: usize, step: crate::name_box::Step, skip: &[(u64, usize)]) -> Option<usize> {
    let n = list.faces.len();
    (1..n)
        .map(|d| if step == crate::name_box::Step::Next { (at + d) % n } else { (at + n - d) % n })
        .find(|i| list.faces.get(*i).is_some_and(|f| !skip.contains(&(f.photo, f.index))))
}

/// Draws the name box open on tile `at` of `list`, at `pos`, and applies how it ended. Returns the face a Tab moved to.
fn name_box(app: &mut LightcraftApp, ctx: &egui::Context, list: &Unnamed, at: usize, pos: egui::Pos2) -> Option<(u64, usize)> {
    use crate::name_box::Outcome;
    let f = list.faces.get(at)?;
    let key = (f.photo, f.index);
    let hints = super::faces::hints_for(app, f.photo);
    let candidates = hints.as_deref().and_then(|h| h.by_index.get(&f.index)).map(|h| h.candidates.clone()).unwrap_or_default();
    let people = app.caches.person_names(&app.session.catalog);
    let setup = super::faces::setup(app, ctx);
    let edit = app.ui.name_edit.as_mut().filter(|e| (e.photo, e.index) == key)?;
    let spec = crate::name_box::NameBox { id: "tileName", candidates: &candidates, people: &people, current: None, setup };
    let outcome = crate::name_box::show(ctx, pos, &mut edit.input, &spec);
    let touched = edit.input.touched();
    let targets = targets(&app.ui.unnamed_selected, list, key);
    let all = |name: &str| -> Vec<_> { targets.iter().map(|k| (*k, name.to_string())).collect() };
    match outcome {
        Outcome::Open => None,
        Outcome::Cancel | Outcome::Untouched => {
            app.ui.name_edit = None;
            None
        }
        Outcome::Setup => {
            app.ui.name_edit = None;
            super::faces::take_step(app, ctx, setup);
            None
        }
        // Enter on the text as it opened: this face gets the name shown, the others the name suggested for them
        Outcome::Save(name) => {
            app.ui.name_edit = None;
            let names = if touched { all(&name) } else { confirmed(list, &targets, key, &name) };
            name_each(app, ctx, &names);
            None
        }
        Outcome::Move { step, save } => {
            app.ui.name_edit = None;
            if let Some(name) = save.as_deref() {
                name_each(app, ctx, &all(name));
            }
            let skip: &[(u64, usize)] = if save.is_some() { &targets } else { &[] };
            let next = list.faces.get(neighbour(list, at, step, skip)?)?;
            open(app, ctx, next);
            Some((next.photo, next.index))
        }
    }
}

/// Name `faces` (photo, region) `name`, as one undo step.
fn name(app: &mut LightcraftApp, faces: &[(u64, usize)], name: &str) {
    let list: Vec<Value> = faces.iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect();
    let _ = app.run("faces.nameFaces", json!({"faces": list, "name": name}));
}

/// The bar above the faces while some are selected: how many, a box to name them all, and the people already named.
pub fn naming_bar(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if app.ui.unnamed_selected.is_empty() {
        app.ui.unnamed_name.clear();
        return;
    }
    let t = Tokens::get(ui.ctx());
    let selected: Vec<(u64, usize)> = {
        let mut v: Vec<_> = app.ui.unnamed_selected.iter().copied().collect();
        v.sort_unstable();
        v
    };
    // the name the named faces suggest, when every selected face has the same one
    let suggested: Option<String> = {
        let list = app.caches.unnamed.as_ref().map(|c| c.3.clone());
        list.and_then(|l| {
            let names: std::collections::BTreeSet<Option<&str>> =
                l.faces.iter().filter(|f| app.ui.unnamed_selected.contains(&(f.photo, f.index))).map(|f| f.suggestion.as_deref()).collect();
            (names.len() == 1).then(|| names.into_iter().next().flatten().map(str::to_string)).flatten()
        })
    };
    let mut submit: Option<String> = None;
    let mut clear = false;
    // Measuring must not publish targets or apply an action before the real pass.
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(super::people::PAD - 4.0);
        let n = selected.len();
        ui.label(RichText::new(if n == 1 { "1 face selected".to_string() } else { format!("{n} faces selected") }).color(t.text));
        let hint = suggested.clone().unwrap_or_else(|| "Name…".to_string());
        let field = crate::text_field::TextField::singleline("field:unnamedName", &mut app.ui.unnamed_name).hint(hint).width(240.0).show(ui);
        let edit = &field.response;
        if std::mem::take(&mut app.ui.unnamed_focus) {
            crate::text_field::focus_id(ui.ctx(), edit.id);
        }
        let typed = app.ui.unnamed_name.trim().to_string();
        let chosen = if typed.is_empty() { suggested.clone().unwrap_or_default() } else { typed.clone() };
        if field.ending == Some(crate::text_field::Ending::Return) && !chosen.is_empty() {
            submit = Some(chosen.clone());
        }
        let label = if n == 1 { "Name face".to_string() } else { format!("Name {n} faces") };
        let b = Button::new(label).id_salt("unnamed:name").enabled(!chosen.is_empty()).show(ui);
        if real {
            crate::widgets::register_response("unnamed:name", b.response.rect, &b.response);
        }
        if real && b.clicked() {
            submit = Some(chosen);
        }
        let c = Button::new(crate::i18n::tr("Clear")).id_salt("unnamed:clear").variant(craft::theme::Variant::GHOST).show(ui);
        if real {
            crate::widgets::register_response("unnamed:clear", c.response.rect, &c.response);
        }
        clear = real && (c.clicked() || field.cancelled());
    });
    // the people already named, matching what is typed (a click names the faces)
    let typed = app.ui.unnamed_name.trim().to_lowercase();
    if !typed.is_empty() {
        let people = app.caches.person_names(&app.session.catalog);
        let matching: Vec<&String> = people.iter().filter(|p| p.to_lowercase().starts_with(&typed) && p.to_lowercase() != typed).take(6).collect();
        if !matching.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(super::people::PAD - 4.0);
                for p in matching {
                    let b = Button::new(p.clone()).id_salt(("unnamed-pick", p)).variant(craft::theme::Variant::GHOST).show(ui);
                    if real {
                        crate::widgets::register_response(format!("unnamed:pick:{p}"), b.response.rect, &b.response);
                    }
                    if real && b.clicked() {
                        submit = Some(p.clone());
                    }
                }
            });
        }
    }
    if let Some(who) = submit {
        name(app, &selected, &who);
        app.ui.unnamed_selected.clear();
        app.ui.unnamed_name.clear();
        app.ui.unnamed_anchor = None;
    } else if clear {
        app.ui.unnamed_selected.clear();
        app.ui.unnamed_name.clear();
        app.ui.unnamed_anchor = None;
    }
}

/// The heading of the section, at `at`, and what it says about where the faces come from.
pub fn section_header(app: &mut LightcraftApp, ui: &mut egui::Ui, list: &Unnamed, at: egui::Pos2, right: f32) {
    let t = Tokens::get(ui.ctx());
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let count = if list.total > list.faces.len() { format!("{} of {}", list.faces.len(), list.total) } else { list.total.to_string() };
    let p = ui.painter();
    p.text(at, Align2::LEFT_CENTER, "Unnamed faces", t.semibold(15.0), t.text);
    p.text(pos2(right, at.y), Align2::RIGHT_CENTER, count, t.font(13.0), t.text_dim);
    let sub = if !list.ready && list.faces.is_empty() {
        "Turn on face recognition in Settings to find the faces in your photos.".to_string()
    } else if list.faces.is_empty() && app.caches.faces_pending > 0 {
        format!("Looking through your photos… {} left", app.caches.faces_pending)
    } else if list.faces.is_empty() {
        "No unnamed faces. Faces found in your photos appear here until you name them.".to_string()
    } else if list.ordered {
        "Faces that look alike are next to each other. Click to select, Shift-click for a range, then type a name.".to_string()
    } else {
        "Click faces to select them, Shift-click for a range, then type a name.".to_string()
    };
    p.text(pos2(at.x, at.y + 24.0), Align2::LEFT_CENTER, sub, t.font(12.0), t.text_dim);
    if !list.ready && list.faces.is_empty() {
        let r = Rect::from_min_size(pos2(at.x, at.y + 38.0), vec2(120.0, 22.0));
        let b = Button::new(crate::i18n::tr("Open Settings")).id_salt("unnamed:openSettings").show_at(ui, r);
        if real {
            crate::widgets::register_response("unnamed:openSettings", b.response.rect, &b.response);
        }
        if real && b.clicked() {
            let _ = app.run("app.settings", json!({"tab": "faces"}));
        }
    } else if !list.faces.is_empty() {
        let r = Rect::from_min_size(pos2(right - 130.0, at.y + 12.0), vec2(130.0, 22.0));
        let all = app.ui.unnamed_selected.len() == list.faces.len();
        let b = Button::new(crate::i18n::tr(if all { "Select none" } else { "Select all" }))
            .id_salt("unnamed:selectAll")
            .variant(craft::theme::Variant::GHOST)
            .show_at(ui, r);
        if real {
            crate::widgets::register_response("unnamed:selectAll", b.response.rect, &b.response);
        }
        if real && b.clicked() {
            app.ui.unnamed_selected.clear();
            if !all {
                app.ui.unnamed_selected.extend(list.faces.iter().map(|f| (f.photo, f.index)));
                app.ui.unnamed_focus = true;
            }
        }
    }
}

/// One face tile, number `i` of `list`, in `r`: the picture, and under it the name strip. Returns the face a Tab in the
/// name box moved to, so the caller can scroll to it.
pub fn tile(app: &mut LightcraftApp, ui: &mut egui::Ui, list: &Unnamed, i: usize, r: Rect, f: &UnnamedFace, ppp: f32) -> Option<(u64, usize)> {
    let t = Tokens::get(ui.ctx());
    let key = (f.photo, f.index);
    let strip = Rect::from_min_max(pos2(r.left(), r.bottom() - STRIP_H), r.max);
    let r = Rect::from_min_max(r.min, strip.right_top());
    let selected = app.ui.unnamed_selected.contains(&key);
    let host = super::detail::host::target(
        ui,
        ("unnamed-face", f.photo, f.index),
        r,
        super::detail::host::Target::new(crate::i18n::tr("Unnamed face")).selected(selected),
    );
    let real = super::detail::host::live(ui);
    if real {
        crate::widgets::register_response(format!("unnamed-face:{}:{}", f.photo, f.index), r, &host);
    }
    // the strip under the picture: the suggested name or a question mark (a click opens the name box here), and next to
    // a suggested name a tick that accepts it for this face
    let tick = Rect::from_min_max(pos2(strip.right() - STRIP_H, strip.top()), strip.max);
    let name_rect = if f.suggestion.is_some() { Rect::from_min_max(strip.min, tick.left_bottom()) } else { strip };
    let label = strip_label(f.suggestion.as_deref());
    let does = crate::i18n::tr("Name this face");
    // (a lone question mark says nothing when read aloud: that strip is named by what it does)
    let said = if f.suggestion.is_some() { format!("{label}, {does}") } else { does.to_string() };
    let naming = super::detail::host::target(ui, ("unnamed-name", f.photo, f.index), name_rect, super::detail::host::Target::new(said).tooltip(does));
    let accept = f.suggestion.as_ref().map(|who| {
        super::detail::host::target(
            ui,
            ("unnamed-accept", f.photo, f.index),
            tick,
            super::detail::host::Target::new(format!("Name this face {who}")).tooltip(format!("Name this face {who}")),
        )
    });
    if real {
        crate::widgets::register_response(format!("unnamed-name:{}:{}", f.photo, f.index), name_rect, &naming);
    }
    if real && let Some(a) = &accept {
        crate::widgets::register_response(format!("unnamed-accept:{}:{}", f.photo, f.index), tick, a);
    }
    let hovered = host.hovered();
    let p = ui.painter();
    p.rect_filled(r, 3.0, t.canvas);
    if let Some(job) = app.session.face_job(lightcraft_catalog::PhotoId(f.photo), f.view, (r.width() * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if selected {
        p.rect_filled(r, 3.0, Color32::from_rgba_unmultiplied(70, 130, 255, 55));
        p.rect_stroke(r, 3.0, Stroke::new(2.0, Color32::from_rgb(110, 160, 255)), StrokeKind::Inside);
        // a check at the top left
        let c = pos2(r.left() + 13.0, r.top() + 13.0);
        p.circle_filled(c, 9.0, Color32::from_rgb(70, 130, 255));
        p.line_segment([pos2(c.x - 4.0, c.y), pos2(c.x - 1.0, c.y + 3.5)], Stroke::new(1.8, Color32::WHITE));
        p.line_segment([pos2(c.x - 1.0, c.y + 3.5), pos2(c.x + 4.5, c.y - 3.5)], Stroke::new(1.8, Color32::WHITE));
    } else if hovered {
        p.rect_stroke(r, 3.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
    }
    let lit = |on: bool| if on { t.text } else { t.text_dim };
    let shown = super::people::fit(p, &label, t.font(12.0), name_rect.width() - 6.0);
    p.text(pos2(name_rect.left() + 3.0, strip.center().y), Align2::LEFT_CENTER, shown, t.font(12.0), lit(naming.hovered() || naming.has_focus()));
    if let Some(a) = &accept {
        let (c, pen) = (tick.center(), Stroke::new(1.6, lit(a.hovered() || a.has_focus())));
        p.line_segment([pos2(c.x - 4.5, c.y), pos2(c.x - 1.5, c.y + 3.5)], pen);
        p.line_segment([pos2(c.x - 1.5, c.y + 3.5), pos2(c.x + 4.5, c.y - 3.5)], pen);
    }
    if let (Some(a), Some(who)) = (&accept, &f.suggestion)
        && a.clicked()
    {
        name(app, &[key], who);
        return None;
    }
    let editing = |app: &LightcraftApp| app.ui.name_edit.as_ref().is_some_and(|e| (e.photo, e.index) == key);
    if real && naming.clicked() && !editing(app) {
        open(app, ui.ctx(), f);
    }
    // a double click opens the photo, as in the grid; its second click must not undo the first one's selection
    if host.double_clicked() {
        let _ = app.run("library.select", json!({"ids": [f.photo], "active": f.photo}));
        let _ = app.run("view.detail", json!({}));
        // Escape comes back to the faces
        app.ui.person_from = Some((None, f.photo));
    } else if host.clicked() {
        let shift = ui.input(|i| i.modifiers.shift);
        click(app, list, i, shift);
    }
    // the box lies over the strip, so the name is typed where it will show
    if editing(app) { name_box(app, ui.ctx(), list, i, strip.left_top()) } else { None }
}

#[cfg(test)]
#[path = "unnamed_faces_port_tests.rs"]
mod unnamed_faces_port_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engines_answer_becomes_a_list_and_odd_entries_are_left_out() {
        let v = json!({
            "total": 9, "ordered": true, "ready": true,
            "faces": [
                {"photo": 3, "index": 1, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.3, "y1": 0.4}, "view": {"x0": 0.12, "y0": 0.12, "x1": 0.28, "y1": 0.38}, "suggestion": {"name": "Jane Doe", "score": 0.7}},
                {"photo": 4, "index": 0, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.3, "y1": 0.4}, "suggestion": null},
                {"photo": 5, "index": 0},
                {"index": 0, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.3, "y1": 0.4}},
            ],
        });
        let list = parse(&v);
        assert_eq!((list.total, list.ordered, list.ready, list.faces.len()), (9, true, true, 2));
        assert_eq!(list.faces[0].suggestion.as_deref(), Some("Jane Doe"));
        assert_eq!(list.faces[0].view.x0, 0.12, "the view box is used when there is one");
        assert_eq!((list.faces[1].view.x0, list.faces[1].suggestion.clone()), (0.1, None), "else the face's own box");
        for bad in [Value::Null, json!([]), json!({"faces": 5, "total": -1})] {
            assert_eq!(parse(&bad), Unnamed::default(), "{bad}");
        }
    }
}
