//! The unnamed faces in the People view: every face nobody has named, as cropped pictures, with look-alikes next to each
//! other (once recognition has looked at them). As in the photo grids, click faces to select them (Shift-click selects a
//! range) and double-click one to open its photo; type a name in the bar above, press Enter: they are all named at once,
//! in one undo step. A face the named ones recognise carries the name they suggest; clicking that name accepts it for
//! that face alone.
//!
//! The engine does the looking (`faces.unnamed`) and the naming (`faces.nameFaces`); this draws and selects.

use std::sync::Arc;

use craft::ui::buttons::Button;
use craft::ui::contract::{Props, Show};

use egui::{Align2, Color32, Rect, RichText, Stroke, StrokeKind, pos2, vec2};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::theme::Tokens;
use craft::theme::TypeRole;

/// One unnamed face: which photo and region, the box to show it by, and a suggested name.
#[derive(Clone, Debug, PartialEq)]
pub struct UnnamedFace {
    pub photo: u64,
    pub index: usize,
    /// The region's own box, which says whether `index` is still the same face after a new detection.
    pub rect: lightcraft_geom::Rect,
    pub view: lightcraft_geom::Rect,
    pub suggestion: Option<String>,
}

/// How many unnamed faces the view lists: the most `faces.unnamed` gives. Only the rows on screen are drawn.
const LISTED: usize = 3000;

/// What `faces.unnamed` said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unnamed {
    /// Unnamed faces in the photos the view shows (more than are listed when the list was cut).
    pub total: usize,
    pub faces: Vec<UnnamedFace>,
    /// Look-alikes are next to each other.
    pub ordered: bool,
    /// Recognition is running.
    pub ready: bool,
    /// The faces are being put in order; until that is done they are in the last finished order.
    pub ordering: bool,
}

impl Unnamed {
    /// The faces are being put in order for the first time: shown now, every one of them would move when that is done.
    pub fn is_waiting(&self) -> bool {
        self.ordering && !self.ordered && !self.faces.is_empty()
    }
}

fn rect_of(v: &Value) -> Option<lightcraft_geom::Rect> {
    Some(lightcraft_geom::Rect { x0: v["x0"].as_f64()?, y0: v["y0"].as_f64()?, x1: v["x1"].as_f64()?, y1: v["y1"].as_f64()? })
}

fn face_of(v: &Value) -> Option<UnnamedFace> {
    Some(UnnamedFace {
        photo: v["photo"].as_u64()?,
        index: usize::try_from(v["index"].as_u64()?).ok()?,
        rect: rect_of(&v["rect"])?,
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
        ordering: v["ordering"] == true,
    }
}

/// While the scan runs, the list is asked for again at most this often (seconds): every answer starts putting the faces in
/// order again.
const SCAN_REFRESH: f64 = 10.0;

/// What there was to know when the list was asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Asked {
    /// The catalog's revision, and the part of it that was not the scan adding the faces it found.
    revision: u64,
    edits: u64,
    /// How many faces the scan has learned, and whether it is still at it.
    indexed: u64,
    scanning: bool,
    /// What the view shows ([`crate::Caches::people_scope`], hashed): another one is another list.
    scope: u64,
    /// How many times the engine finished putting the faces in order.
    orders_done: u64,
    /// How many of the orders that come in next are shown at once, even while the scan holds the list back: two after an
    /// edit (or when there was no list yet), since the first may be a run that was going before the edit and the next
    /// the one that includes it; one less for each that came in.
    after_edit: u8,
    at: f64,
}

impl Asked {
    pub fn now(app: &mut LightcraftApp, at: f64) -> Asked {
        use std::hash::{Hash, Hasher};
        let revision = app.session.catalog.revision;
        let mut scope = std::collections::hash_map::DefaultHasher::new();
        app.caches.people_scope(&app.session).hash(&mut scope);
        Asked {
            revision,
            edits: revision.wrapping_sub(app.caches.faces_scan_revisions),
            indexed: app.caches.faces_indexed,
            scanning: app.caches.faces_pending > 0,
            scope: scope.finish(),
            orders_done: app.caches.faces_orders_done,
            after_edit: 0,
            at,
        }
    }

    /// What [`Asked::after_edit`] is for this ask (made `self`), given the one before it and whether an order is on its way.
    fn shown_at_once(&self, before: Option<&Asked>, ordering: bool) -> u8 {
        match before {
            _ if !ordering => 0,
            Some(then) if then.edits == self.edits && then.scope == self.scope => {
                if then.orders_done != self.orders_done {
                    then.after_edit.saturating_sub(1)
                } else {
                    0
                }
            }
            _ => 2,
        }
    }

    /// Whether `list`, asked for then, is to be asked for again `now`: at once after an edit, and when the order came in.
    /// What the scan finds waits for [`SCAN_REFRESH`], unless there are no faces on screen yet; an order that comes in
    /// meanwhile waits with it, since asking would start the next one and the scan would have one going all the time.
    fn is_out_of_date(&self, list: &Unnamed, now: &Asked) -> bool {
        let scan_found = self.revision != now.revision || self.indexed != now.indexed;
        if self.edits != now.edits || self.scope != now.scope || (self.after_edit > 0 && self.orders_done != now.orders_done) {
            true
        } else if scan_found && now.scanning && !list.faces.is_empty() && !list.is_waiting() {
            now.at - self.at >= SCAN_REFRESH
        } else {
            scan_found || self.orders_done != now.orders_done
        }
    }
}

/// The unnamed faces in the photos the view shows (its source and filter bar), asked for again only when something changed
/// ([`Asked::is_out_of_date`]). The question never waits for the faces to be put in order: the last finished order is shown
/// until the next one comes in.
pub fn faces(app: &mut LightcraftApp, now: f64) -> Arc<Unnamed> {
    let mut asked = Asked::now(&mut *app, now);
    if let Some((then, list)) = &app.caches.unnamed
        && !then.is_out_of_date(list, &asked)
    {
        return list.clone();
    }
    let v = app.session.execute("faces.unnamed", &json!({"scope": "view", "wait": false, "limit": LISTED})).unwrap_or(Value::Null);
    let list = Arc::new(parse(&v));
    // only while an order is on its way is there one to be shown at once
    asked.after_edit = asked.shown_at_once(app.caches.unnamed.as_ref().map(|(then, _)| then), list.ordering);
    if list.ordering {
        // look for the result from the next frame on, not when the scan would next look for work
        app.caches.faces_ordering = true;
        app.caches.faces_next_pump = 0.0;
    }
    // what was selected and has since been named or removed, or replaced (a new detection reuses its number), is no
    // longer selected, nor where a Shift-click range starts
    let rects = |l: &Unnamed| l.faces.iter().map(|f| ((f.photo, f.index), f.rect)).collect::<std::collections::HashMap<_, _>>();
    let old = app.caches.unnamed.as_ref().map(|c| rects(&c.1)).unwrap_or_default();
    let new = rects(&list);
    let same = |k: &(u64, usize)| new.get(k).is_some_and(|r| old.get(k).is_none_or(|o| o == r));
    app.ui.unnamed_selected.retain(same);
    app.ui.unnamed_anchor = app.ui.unnamed_anchor.filter(same);
    if let Some(before) = &mut app.ui.unnamed_before_click {
        before.selected.retain(same);
        before.anchor = before.anchor.filter(same);
    }
    app.caches.unnamed = Some((asked, list.clone()));
    list
}

/// A click on face number `i` of `list`: select it (or deselect it), or with Shift every face from the last one clicked,
/// where it is now; if that one is gone, a Shift-click selects as a click does.
fn click(app: &mut LightcraftApp, list: &Unnamed, i: usize, shift: bool) {
    let Some(f) = list.faces.get(i) else { return };
    let anchor = app.ui.unnamed_anchor.filter(|_| shift).and_then(|k| list.faces.iter().position(|g| (g.photo, g.index) == k));
    match anchor {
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
            app.ui.unnamed_anchor = Some(key);
        }
    }
    // typing goes to the name box at once
    app.ui.unnamed_focus = !app.ui.unnamed_selected.is_empty();
}

/// Name `faces` (photo, region) `name`, as one undo step.
fn name(app: &mut LightcraftApp, faces: &[(u64, usize)], name: &str) {
    let list: Vec<Value> = faces.iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect();
    let _ = app.run("faces.nameFaces", json!({"faces": list, "name": name}));
}

/// The bar above the faces while some are selected: how many, a box to name them all, and the people already named.
pub fn naming_bar(app: &mut LightcraftApp, ui: &mut egui::Ui, any: bool) {
    // the row is there while there are unnamed faces, selected or not, so nothing moves when the first is selected
    // (and a double click's second click lands on the face its first one did)
    if app.ui.unnamed_selected.is_empty() {
        app.ui.unnamed_name.clear();
        if any {
            ui.horizontal(|ui| ui.set_height(super::person::bar_height(ui)));
            // a click that unselects the last face ends the row of names too: its space stays while that click may be
            // the first of a double click
            if let Some((height, shown)) = app.ui.unnamed_names_row {
                let left = shown + craft::behavior::press::MULTI_CLICK_TIME - ui.input(|i| i.time);
                if left > 0.0 {
                    ui.horizontal(|ui| ui.set_height(height));
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
                } else {
                    app.ui.unnamed_names_row = None;
                }
            }
        }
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
        let list = app.caches.unnamed.as_ref().map(|c| c.1.clone());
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
        ui.set_height(super::person::bar_height(ui));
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
    app.ui.unnamed_names_row = None;
    if !typed.is_empty() {
        let people = app.caches.person_names(&app.session.catalog);
        let matching: Vec<&String> =
            super::people::names_matching(&people, &typed).into_iter().filter(|p| p.to_lowercase() != typed).take(6).collect();
        if !matching.is_empty() {
            let row = ui.horizontal(|ui| {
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
            app.ui.unnamed_names_row = Some((row.response.rect.height(), ui.input(|i| i.time)));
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
    let waiting = list.is_waiting();
    let count = if list.total > list.faces.len() && !waiting { format!("{} of {}", list.faces.len(), list.total) } else { list.total.to_string() };
    let p = ui.painter();
    p.text(at, Align2::LEFT_CENTER, "Unnamed faces", Tokens::role(ui, TypeRole::Heading), t.text);
    p.text(pos2(right, at.y), Align2::RIGHT_CENTER, count, Tokens::role(ui, TypeRole::Body), t.text_dim);
    let sub = if !list.ready && list.faces.is_empty() {
        "Turn on face recognition in Settings to find the faces in your photos.".to_string()
    } else if list.faces.is_empty() && app.caches.faces_pending > 0 {
        format!("Looking through your photos… {} left", app.caches.faces_pending)
    } else if list.faces.is_empty() {
        "No unnamed faces. Faces found in your photos appear here until you name them.".to_string()
    } else if waiting {
        crate::i18n::tr("Putting the faces in order…").to_string()
    } else if list.ordered {
        crate::i18n::tr("Look-alikes sit together. Click to select, then type a name; double-click to see the photo.").to_string()
    } else {
        crate::i18n::tr("Click faces to select them, then type a name; double-click to see the photo.").to_string()
    };
    let select_all = (!list.faces.is_empty() && !waiting).then(|| Rect::from_min_size(pos2(right - 130.0, at.y + 12.0), vec2(130.0, 22.0)));
    let font = Tokens::role(ui, TypeRole::Body);
    let status_right = select_all.map_or(right, |r| r.left() - craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline).max(at.x);
    let status = super::people::fit(p, &sub, font.clone(), status_right - at.x);
    let clip = Rect::from_min_max(pos2(at.x, p.clip_rect().top()), pos2(status_right, p.clip_rect().bottom()));
    let line = p.with_clip_rect(clip).text(pos2(at.x, at.y + 24.0), Align2::LEFT_CENTER, &status, font, t.text_dim);
    if real {
        // the line is painted: this puts what it says in the accessibility tree
        let response = ui.interact(line.intersect(clip), ui.scope_id().with("unnamed-status"), egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &sub));
        if status != sub {
            response.on_hover_text(&sub);
        }
    }
    if !list.ready && list.faces.is_empty() {
        let r = Rect::from_min_size(pos2(at.x, at.y + 38.0), vec2(120.0, 22.0));
        let b = Button::new(crate::i18n::tr("Open Settings")).id_salt("unnamed:openSettings").show_at(ui, r);
        if real {
            crate::widgets::register_response("unnamed:openSettings", b.response.rect, &b.response);
        }
        if real && b.clicked() {
            let _ = app.run("app.settings", json!({"tab": "faces"}));
        }
    } else if let Some(r) = select_all {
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

/// One face tile, number `i` of `list`.
pub fn tile(app: &mut LightcraftApp, ui: &mut egui::Ui, list: &Unnamed, i: usize, r: Rect, f: &UnnamedFace, ppp: f32) {
    let t = Tokens::get(ui.ctx());
    let key = (f.photo, f.index);
    let selected = app.ui.unnamed_selected.contains(&key);
    // the targets paint their focus rings as they are shown: the picture goes under them (see `HitArea::face_under_ring`)
    let under = craft::ui::primitives::PaintSlot::reserve(ui.painter());
    let host = super::detail::host::target(
        ui,
        ("unnamed-face", f.photo, f.index),
        r,
        super::detail::host::Target::new(crate::i18n::tr("Unnamed face")).selected(selected).own_return(),
    );
    let real = super::detail::host::live(ui);
    if real {
        crate::widgets::register_response(format!("unnamed-face:{}:{}", f.photo, f.index), r, &host);
    }
    // a suggested name along the bottom: a click accepts it for this face (added after the tile, so it wins there)
    let strip = Rect::from_min_max(pos2(r.left(), r.bottom() - 20.0), r.right_bottom());
    let accept = f.suggestion.as_ref().map(|who| {
        super::detail::host::target(
            ui,
            ("unnamed-accept", f.photo, f.index),
            strip,
            super::detail::host::Target::new(format!("Name this face {who}")).tooltip(format!("Name this face {who}")),
        )
    });
    if real && let Some(a) = &accept {
        crate::widgets::register_response(format!("unnamed-accept:{}:{}", f.photo, f.index), strip, a);
    }
    let hovered = host.hovered() || accept.as_ref().is_some_and(|a| a.hovered());
    let after = craft::ui::primitives::PaintSlot::reserve(ui.painter());
    let p = ui.painter();
    p.rect_filled(r, 3.0, t.canvas);
    if let Some(job) = app.session.face_job(lightcraft_catalog::PhotoId(f.photo), f.view, (r.width() * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if selected {
        p.rect_filled(r, 3.0, t.photo_accent_fill.gamma_multiply_u8(55));
        p.rect_stroke(r, 3.0, Stroke::new(2.0, t.photo_accent), StrokeKind::Inside);
        super::person::selection_check(p, &t, r, true);
    } else if hovered || host.has_focus() {
        p.rect_stroke(r, 3.0, Stroke::new(1.0, t.photo_mark), StrokeKind::Inside);
        // what a click does: the selection's check, dark, and blue while the pointer is on it, as on a person's page
        super::person::selection_check(p, &t, r, super::person::pointing_at_check(ui, &host, r));
    }
    if let Some(name) = &f.suggestion {
        p.rect_filled(strip, 0.0, t.shade(165));
        let label = super::people::fit(p, name, Tokens::role(ui, TypeRole::Caption), r.width() - 18.0);
        p.text(pos2(r.left() + 5.0, strip.center().y), Align2::LEFT_CENTER, format!("{label}?"), Tokens::role(ui, TypeRole::Caption), t.photo_text);
    }
    under.extend(ui.ctx(), after.take_after(ui.ctx()));
    if let (Some(a), Some(who)) = (&accept, &f.suggestion)
        && a.clicked()
    {
        name(app, &[key], who);
        return;
    }
    // a double click (or Return) opens the photo, among the photos of its own folder, as in the grid
    let returned = host.returned();
    if host.double_clicked() || returned {
        // looking at a face doesn't change what is selected: undo what the double click's first click did
        if !returned
            && let Some(before) = app.ui.unnamed_before_click.take()
            && before.face == key
        {
            // only the faces still unnamed: one may have been named (or removed) since the first click
            app.ui.unnamed_selected = list.faces.iter().map(|f| (f.photo, f.index)).filter(|k| before.selected.contains(k)).collect();
            app.ui.unnamed_anchor = before.anchor;
            app.ui.unnamed_name = before.name;
            app.ui.unnamed_focus = false;
        }
        let before = super::person::Shown::of(&app.session);
        super::person::open_in_its_folder(app, f.photo);
        // Escape comes back to the faces, of the photos shown before
        app.ui.person_from = Some((None, f.photo));
        app.ui.person_opened_from = Some(super::person::OpenedFrom::now(app, before));
    } else if host.clicked() {
        let shift = ui.input(|i| i.modifiers.shift);
        app.ui.unnamed_before_click = Some(crate::state::UnnamedBeforeClick {
            face: key,
            selected: app.ui.unnamed_selected.clone(),
            anchor: app.ui.unnamed_anchor,
            name: app.ui.unnamed_name.clone(),
        });
        click(app, list, i, shift);
        // Space on the focused face keeps the keyboard there, to go on to the next one; a mouse click goes to the name
        if host.by_key() {
            app.ui.unnamed_focus = false;
        }
    }
}

#[cfg(test)]
#[path = "unnamed_faces_port_tests.rs"]
mod unnamed_faces_port_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_asked_for_again_at_once_after_an_edit_and_now_and_then_while_the_scan_finds_faces() {
        let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 };
        let face = UnnamedFace { photo: 1, index: 0, rect, view: rect, suggestion: None };
        let list = Unnamed { total: 1, faces: vec![face], ordered: true, ready: true, ordering: true };
        let then = Asked { revision: 5, edits: 5, indexed: 10, scanning: true, scope: 7, orders_done: 1, after_edit: 0, at: 100.0 };
        let soon = Asked { at: 100.1, ..then };
        assert!(!then.is_out_of_date(&list, &soon), "nothing changed");
        assert!(then.is_out_of_date(&list, &Asked { orders_done: 2, ..soon }), "the order came in");
        // the scan added a face to the catalog and learned it
        let found = Asked { revision: 6, indexed: 11, ..soon };
        assert!(!then.is_out_of_date(&list, &found));
        assert!(!then.is_out_of_date(&list, &Asked { orders_done: 2, ..found }), "an order that came in meanwhile waits too");
        assert!(then.is_out_of_date(&list, &Asked { at: then.at + SCAN_REFRESH, ..found }));
        assert!(then.is_out_of_date(&list, &Asked { scanning: false, ..found }), "the scan is done");
        // someone named a face meanwhile
        let edited = Asked { revision: 7, edits: 6, ..found };
        assert_eq!(edited.shown_at_once(Some(&then), true), 2);
        assert_eq!(edited.shown_at_once(Some(&then), false), 0, "no order is on its way");
        let named = Asked { after_edit: 2, ..edited };
        let scanned = Asked { revision: 8, indexed: 12, ..edited };
        assert!(!named.is_out_of_date(&list, &scanned), "the scan alone still waits");
        // a run was going when the face was named: its order comes in, and the ask for it starts the run that has the name
        let later = Asked { orders_done: 2, ..scanned };
        assert!(named.is_out_of_date(&list, &later), "the order that came in is shown at once");
        let again = Asked { at: 100.5, ..later };
        let second = Asked { after_edit: again.shown_at_once(Some(&named), true), ..again };
        assert_eq!(second.after_edit, 1);
        let last = Asked { revision: 9, indexed: 13, orders_done: 3, ..scanned };
        assert!(second.is_out_of_date(&list, &last), "so is the one that has the name");
        assert_eq!(last.shown_at_once(Some(&second), true), 0, "and then the scan waits again");
        assert!(!then.is_out_of_date(&list, &Asked { orders_done: 2, ..found }), "an ask that was not an edit waits");
        assert!(then.is_out_of_date(&list, &Asked { revision: 7, edits: 6, ..found }));
        // the view shows other photos now
        assert!(then.is_out_of_date(&list, &Asked { scope: 8, ..soon }));
        assert_eq!(Asked { scope: 8, ..soon }.shown_at_once(Some(&then), true), 2, "and its order is shown when it is ready");
        // with no faces on screen, what the scan finds is shown as it comes
        let first = Unnamed { ordered: false, ..list };
        assert!(first.is_waiting() && then.is_out_of_date(&first, &found));
        assert!(then.is_out_of_date(&Unnamed::default(), &found));
    }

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
