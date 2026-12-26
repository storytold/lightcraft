//! The Map view's search field (top right): typed coordinates, or a place from the offline place
//! names (`map.search`: towns, and with the places file peaks, museums, beaches…) as you type. The place
//! picked centres the map and gets a search pin until Esc or the next search. It can then be written to
//! the selected photos' place fields (`map.applyPlace`) from the box under the field, which carries the
//! GeoNames credit.

use egui::{Painter, Pos2, Rect, Stroke, pos2, vec2};
use serde::Serialize;
use serde_json::{Value, json};

use lightcraft_engine::cmd::geocode::BuildState;

use crate::LightcraftApp;
use crate::state::MapUi;
use crate::text_field::{Ending, TextField};
use crate::theme::Tokens;

const WIDTH: f32 = 260.0;
const ROW_H: f32 = 24.0;
/// Places listed under the field.
const LIMIT: u64 = 8;

/// What a search result is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// The position typed.
    Coordinates,
    /// A place from the place names.
    Place,
}

/// A place the place names hold, with what `map.applyPlace` writes of it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FoundPlace {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    /// A sight inside a town: its own name; else empty.
    pub location: String,
    pub city: String,
    pub state: String,
    pub country: String,
    #[serde(rename = "countryCode")]
    pub country_code: String,
    /// A town: its position is only its centre.
    pub area: bool,
    /// Typed coordinates: no place text goes with them, so the photos' own (now wrong) text is cleared.
    #[serde(rename = "clearPlace")]
    pub clear_place: bool,
}

/// A search result: what the list shows, where it is, and how close the map shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub label: String,
    pub lat: f64,
    pub lon: f64,
    pub kind: Kind,
    pub(crate) zoom: f64,
    /// The place found, for the photos' place fields.
    pub place: Option<FoundPlace>,
}

impl Hit {
    /// The zoom the map shows it at.
    pub fn zoom(&self, max_zoom: f64) -> f64 {
        self.zoom.min(max_zoom)
    }
}

/// How close the map shows a kind of place: a museum closer than a town.
fn zoom_for(kind: &str) -> f64 {
    match kind {
        "museum" => 16.0,
        "beach" => 14.0,
        "peak" => 13.0,
        "town" => 11.0,
        "area" => 12.0,
        _ => 15.0,
    }
}

/// List what the field's text finds, or that the places file is still being read ([`field`] then asks again).
fn list_hits(app: &mut LightcraftApp, m: &mut MapUi) {
    let found = hits(app, &m.search, false);
    m.search_loading = matches!(found, Ok(None));
    (m.search_hits, m.search_error) = match found {
        Ok(h) => (h.unwrap_or_default(), None),
        Err(e) => (Vec::new(), Some(e)),
    };
}

/// What `query` finds: one hit for coordinates, else the places (best first). Blank: nothing. `None`: the places file is
/// still being read, and `wait` is false.
pub fn hits(app: &mut LightcraftApp, query: &str, wait: bool) -> Result<Option<Vec<Hit>>, String> {
    if query.trim().is_empty() {
        return Ok(Some(Vec::new()));
    }
    let r = app.session.execute("map.search", &json!({"query": query, "limit": LIMIT, "wait": wait})).map_err(|e| e.to_string())?;
    if r["loading"] == true {
        return Ok(None);
    }
    let num = |v: &Value, k: &str| v[k].as_f64().filter(|x| x.is_finite());
    if let Some(c) = r.get("coordinates")
        && let (Some(lat), Some(lon)) = (num(c, "lat"), num(c, "lon"))
    {
        let label = format!("{lat:.5}, {lon:.5}");
        // coordinates can be applied too: the GPS position replaces the photos' and their place text is cleared
        let place = FoundPlace {
            name: label.clone(),
            lat,
            lon,
            location: String::new(),
            city: String::new(),
            state: String::new(),
            country: String::new(),
            country_code: String::new(),
            area: false,
            clear_place: true,
        };
        return Ok(Some(vec![Hit { label, lat, lon, kind: Kind::Coordinates, zoom: 15.0, place: Some(place) }]));
    }
    let found: Vec<Hit> = r["places"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let (lat, lon) = (num(p, "lat")?, num(p, "lon")?);
            let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
            let label = match text("label") {
                l if l.is_empty() => {
                    ["name", "state", "country"].iter().filter_map(|k| p[*k].as_str().filter(|s| !s.is_empty())).collect::<Vec<_>>().join(", ")
                }
                l => l,
            };
            let place = FoundPlace {
                name: text("name"),
                lat,
                lon,
                location: text("location"),
                city: text("city"),
                state: text("state"),
                country: text("country"),
                country_code: text("iso"),
                area: p["area"].as_bool().unwrap_or(false),
                clear_place: false,
            };
            Some(Hit { label, lat, lon, kind: Kind::Place, zoom: zoom_for(p["kind"].as_str().unwrap_or_default()), place: Some(place) })
        })
        .collect();
    if found.is_empty() {
        return Err(crate::i18n::tr("No place or coordinates match this.").to_string());
    }
    Ok(Some(found))
}

/// Centre the map on `hit` and pin it (`map.find`).
pub fn go_to(m: &mut MapUi, hit: Hit, max_zoom: f64) {
    m.center_lat = hit.lat.clamp(-lightcraft_engine::map::MAX_LATITUDE, lightcraft_engine::map::MAX_LATITUDE);
    m.center_lon = lightcraft_engine::map::mercator::wrap_lon(hit.lon);
    m.zoom = hit.zoom(max_zoom);
    m.fitted = true;
    m.search_hits.clear();
    m.search_error = None;
    m.search_loading = false;
    m.search_pin = Some(hit);
}

/// Where the field goes: the canvas's top right, `top` points down; `None` when the canvas is too narrow.
fn origin(canvas: Rect, top: f32) -> Option<Pos2> {
    let at = pos2(canvas.right() - 16.0 - WIDTH, canvas.top() + top + 6.0);
    (at.x >= canvas.left() + 16.0).then_some(at)
}

/// How many rows fit between the field and the bottom toolbar, or the legend when it is open and
/// at the list's edge (at least one).
fn fit(canvas: Rect, at: Pos2, m: &MapUi) -> usize {
    let bottom = if m.legend_open { super::legend_box(canvas).top() } else { canvas.bottom() - super::TOOLBAR_H };
    ((bottom - at.y - 34.0) / ROW_H).floor().max(1.0) as usize
}

/// The places listed: as many as fit (at least one).
fn shown(canvas: Rect, at: Pos2, m: &MapUi) -> usize {
    m.search_hits.len().min(fit(canvas, at, m))
}

/// The list is open: places, a reason or the loading note to show.
fn open(m: &MapUi) -> bool {
    !m.search_hits.is_empty() || m.search_error.is_some() || m.search_loading
}

/// The list under the field: the places found that fit, or the reason (with the download button, three rows).
fn list_rect(canvas: Rect, at: Pos2, m: &MapUi) -> Rect {
    let rows = match &m.search_error {
        Some(e) if needs_names(e) => 3,
        Some(_) => 1,
        None if m.search_loading => 1,
        None => shown(canvas, at, m),
    };
    Rect::from_min_size(pos2(at.x, at.y + 30.0), vec2(WIDTH, ROW_H * rows as f32 + 4.0))
}

/// The place the search pin shows with its label, while the list is closed (the box under the field).
fn pinned_place(m: &MapUi) -> Option<(&str, &FoundPlace)> {
    m.search_pin.as_ref().and_then(|h| Some((h.label.as_str(), h.place.as_ref()?))).filter(|_| !open(m) && !m.search.trim().is_empty())
}

/// The box under the field for the pinned place: its name, a question or the button, a note, the credit. As tall as what was
/// last drawn in it (a long question or large text wraps to more lines), four rows at least.
fn card_rect(at: Pos2, m: &MapUi) -> Rect {
    Rect::from_min_size(pos2(at.x, at.y + 30.0), vec2(WIDTH, m.search_card_h.max(ROW_H * 4.0 + 4.0)))
}

/// The field and its open list (or the pinned place's box), which photos carried over the map aren't
/// dropped on.
pub fn area(canvas: Rect, m: &MapUi, top: f32) -> Option<Rect> {
    let at = origin(canvas, top)?;
    let field = Rect::from_min_size(at, vec2(WIDTH, 28.0));
    Some(if open(m) {
        field.union(list_rect(canvas, at, m))
    } else if pinned_place(m).is_some() {
        field.union(card_rect(at, m))
    } else {
        field
    })
}

/// The search field at the canvas's top right (under the filter bar when it is shown), with the
/// places found listed under it. Returns the hit picked (Return takes the first).
pub fn field(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, m: &mut MapUi, top: f32) -> Option<Hit> {
    let t = Tokens::get(ui.ctx());
    let at = origin(canvas, top)?;
    let mut field_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(at, vec2(WIDTH, 28.0))));
    // (the text compared: the framework field doesn't mark its response changed)
    let before = m.search.clone();
    let had_focus = crate::text_field::focused(ui.ctx(), "map:search") || crate::text_field::was_editing(ui.ctx(), "map:search");
    let r = TextField::singleline("map:search", &mut m.search)
        .hint(crate::i18n::tr("Search places or coordinates"))
        .label(crate::i18n::tr("Search the map"))
        .width(WIDTH)
        .select_on_focus(true)
        .show(&mut field_ui);
    // the place names came since the search said they were needed: look it up again (the field has no
    // focus by then, and no edit to do it)
    let downloading = app.session.place_names.downloading();
    let downloading_key = crate::text_field::id("map:search").with("downloading");
    let downloaded = ui.data(|d| d.get_temp::<bool>(downloading_key)).unwrap_or(false) && !downloading;
    ui.data_mut(|d| d.insert_temp(downloading_key, downloading));
    // another source chosen, or a places file just built: what is listed is the old names'
    let source = (app.session.place_names.all, app.session.place_names.build_state());
    let source_key = crate::text_field::id("map:search").with("source");
    let was = ui.data(|d| d.get_temp::<(bool, BuildState)>(source_key)).unwrap_or_else(|| source.clone());
    let outdated = open(m) && (was.0 != source.0 || (was.1 != source.1 && matches!(source.1, BuildState::Done { .. })));
    ui.data_mut(|d| d.insert_temp(source_key, source));
    // (Return was for the text there was)
    m.search_go &= m.search == before;
    if m.search != before || m.search_loading || outdated || (downloaded && m.search_error.as_deref().is_some_and(needs_names)) {
        list_hits(app, m);
    }
    let list = list_rect(canvas, at, m);
    let mut picked = None;
    // Return or Esc on the text kept, unedited (the framework field then reports no ending): Return
    // looks it up again, Esc clears it, as after an edit
    // (an Esc the field left: the runtime holds it for the focused stop, as the top bar's search does)
    let field_id = crate::text_field::id("map:search");
    let ending = r.ending.or_else(|| {
        if had_focus && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            Some(Ending::Return)
        } else {
            crate::shortcuts::take_focused_cancel(ui.ctx(), |rec| rec.stop.id == field_id || rec.stop.root == field_id).then_some(Ending::Escape)
        }
    });
    if r.ending.is_none() && ending.is_some() {
        // the field gives up the keyboard, as after an edit: the next key is a shortcut again
        crate::text_field::blur(ui.ctx(), "map:search");
    }
    match ending {
        // nothing listed (the text was picked before and kept, or the place names came since): look it up again
        Some(Ending::Return) if m.search_hits.is_empty() => {
            list_hits(app, m);
            picked = m.search_hits.first().cloned();
            m.search_go = m.search_loading;
        }
        Some(Ending::Return) => picked = m.search_hits.first().cloned(),
        Some(Ending::Escape) => {
            m.search.clear();
            m.search_hits.clear();
            m.search_error = None;
            m.search_loading = false;
            m.search_pin = None;
        }
        // a click elsewhere closes the list; Tab keeps it, so keyboard focus can reach its results (the
        // same Away ending: the field says whether it was Tab, as the key is no longer pressed by then)
        Some(Ending::Away) if !(r.left_by_tab || ui.input(|i| i.pointer.interact_pos().is_some_and(|p| list.contains(p)))) => {
            m.search_hits.clear();
            m.search_error = None;
            m.search_loading = false;
        }
        _ => {}
    }
    // a press outside the field and the list closes it too when the field no longer edits (Tab took
    // the focus to a result, then the map was clicked: the field reports no ending then)
    let field_rect = Rect::from_min_size(at, vec2(WIDTH, 28.0));
    if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !list.contains(p) && !field_rect.contains(p))) {
        m.search_hits.clear();
        m.search_error = None;
        m.search_loading = false;
    }
    // (after what closes the list: that gives the Return up too)
    if !m.search_loading && std::mem::take(&mut m.search_go) {
        picked = m.search_hits.first().cloned();
    }
    if picked.is_none() && open(m) {
        ui.painter().rect_filled(list, 4.0, t.chrome);
        ui.painter().rect_stroke(list, 4.0, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
        let mut list_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(list.shrink2(vec2(craft::theme::Space::S6.px(), craft::theme::Space::S2.px())))
                .layout(egui::Layout::top_down_justified(egui::Align::Min)),
        );
        list_ui.spacing_mut().item_spacing.y = 0.0;
        if let Some(e) = &m.search_error {
            not_found(app, &mut list_ui, e);
        }
        if m.search_loading {
            let says = list_ui.label(egui::RichText::new(crate::i18n::tr("Loading places…")).small());
            crate::widgets::announce_live(&says);
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        for (i, h) in m.search_hits.iter().take(shown(canvas, at, m)).enumerate() {
            let b = list_ui.add(egui::Button::new(&h.label).frame(false).truncate().min_size(vec2(0.0, ROW_H)));
            crate::widgets::register(&list_ui, format!("map:search:hit:{i}"), b.rect);
            if b.clicked() {
                picked = Some(h.clone());
            }
        }
    }
    if picked.is_none()
        && let Some((label, place)) = pinned_place(m).map(|(l, p)| (l.to_string(), p.clone()))
    {
        let height = pin_card(app, ui, &t, card_rect(at, m), &label, &place);
        if height != m.search_card_h {
            m.search_card_h = height;
            ui.ctx().request_repaint();
        }
    } else {
        // no box (no pin after Esc, a new search or a command, or a pin of coordinates): its replace question goes with
        // it, so pinning the same place again asks afresh
        ui.data_mut(|d| d.remove::<Question>(crate::text_field::id("map:search").with("replace")));
    }
    picked
}

/// The pinned place's box: which place it is (the field may hold a later text by now); Apply to Selected Photos (disabled, with why, when none is selected); a
/// question first when it would replace place text a photo has; the GeoNames credit. Returns the height it needs.
fn pin_card(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, rect: Rect, label: &str, place: &FoundPlace) -> f32 {
    ui.painter().rect_filled(rect, 4.0, t.chrome);
    ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
    let mut card =
        ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 2.0))).layout(egui::Layout::top_down_justified(egui::Align::Min)));
    card.spacing_mut().item_spacing.y = 0.0;
    card.label(egui::RichText::new(label).strong());
    // the place the replace question is asked for (a later pin doesn't inherit it)
    let asking_key = crate::text_field::id("map:search").with("replace");
    // what the question is about; dropped once the place, the selection, the library or anything in
    // it is another (a field typed since could be what a yes replaces)
    let (ids, stamp) = (selected_ids(app), stamp(app));
    let asked = card.data(|d| d.get_temp::<Question>(asking_key));
    let asking = asked.as_ref().filter(|(p, i, st, ..)| p == place && *i == ids && *st == stamp).map(|(.., r, a)| (*r, *a));
    if asked.is_some() && asking.is_none() {
        // asked for other photos: gone for good, a later Apply checks again
        card.data_mut(|d| d.remove::<Question>(asking_key));
    }
    // the button pressed went away (question asked or answered): the keyboard moves to what replaced it
    let refocus = card.data_mut(|d| d.remove_temp::<bool>(asking_key.with("focus"))).unwrap_or(false);
    let mut run = None;
    if let Some((replaces, area)) = asking {
        let says = match (replaces, area) {
            (true, false) => crate::i18n::tr("Replace the place text or GPS position some selected photos have?"),
            (false, _) => crate::i18n::tr("Set the GPS position of the selected photos to the centre of this area?"),
            (true, true) => crate::i18n::tr(
                "Replace the place text or GPS position some selected photos have, and set the others' GPS position to the centre of this area?",
            ),
        };
        let q = card.label(egui::RichText::new(says).small());
        crate::widgets::announce_live(&q);
        card.horizontal(|row| {
            let yes = row.add(egui::Button::new(crate::i18n::tr(if replaces { "Replace" } else { "Apply" })).min_size(vec2(0.0, ROW_H - 2.0)));
            crate::widgets::register(row, "map:search:replace", yes.rect);
            let no = row.add(egui::Button::new(crate::i18n::tr("Cancel")).min_size(vec2(0.0, ROW_H - 2.0)));
            crate::widgets::register(row, "map:search:keep", no.rect);
            if refocus {
                no.request_focus();
            }
            if yes.clicked() {
                run = Some(true);
            } else if no.clicked() {
                forget_question(row.ctx(), asking_key);
            }
        });
    } else {
        let selected = app.session.selected().len();
        let b = card
            .add_enabled(
                selected > 0,
                egui::Button::new(crate::i18n::tr(if place.clear_place { "Set GPS of Selected Photos" } else { "Apply to Selected Photos" }))
                    .min_size(vec2(0.0, ROW_H - 2.0)),
            )
            .on_hover_text(crate::i18n::tr(if place.clear_place {
                "Sets the GPS position of the selected photos to these coordinates and clears their Location, City, State/Province, Country and ISO country code, which no longer match. You're asked before any text or position is replaced."
            } else {
                "Writes this place's City, State/Province, Country, ISO country code, Location (a museum's or a street's own name) and GPS position to the selected photos. Empty fields are filled; you're asked before any text or position is replaced, and before photos get the centre of a larger area (a town, a region) as their position."
            }));
        crate::widgets::register(&card, "map:search:apply", b.rect);
        if refocus {
            b.request_focus();
        }
        if b.clicked() {
            run = Some(false);
        }
        let note = if selected == 0 {
            crate::i18n::tr("Select photos to apply this place to them.").to_string()
        } else {
            crate::i18n::tr_format!("{n} selected", n = selected)
        };
        card.label(egui::RichText::new(note).small());
    }
    let credit = card.label(egui::RichText::new(lightcraft_engine::cmd::geocode::GEONAMES_ATTRIBUTION).small().color(t.text_dim));
    crate::widgets::register(&card, "map:search:credit", credit.rect);
    let height = credit.rect.bottom() + 2.0 - rect.top();
    if let Some(overwrite) = run {
        apply_place(app, ui.ctx(), place, overwrite, asking_key);
    }
    height
}

fn forget_question(ctx: &egui::Context, key: egui::Id) {
    ctx.data_mut(|d| {
        if d.get_temp::<Question>(key).is_some() {
            d.remove::<Question>(key);
            d.insert_temp(key.with("focus"), true);
        }
    });
}

/// `map.applyPlace` with the pinned place on the selection: asks first (the box's question) when it
/// would replace text, then says what changed.
/// The replace question's subject: the place, whether text or a position would be replaced, whether
/// photos without GPS would get the centre of an area.
/// The question is for these photos only (the ids checked by the dry run), in the library as it was
/// then ([`stamp`]); then whether text or a position would be replaced, an area's centre given.
type Question = (FoundPlace, Vec<u64>, (u64, u64), bool, bool);

fn selected_ids(app: &LightcraftApp) -> Vec<u64> {
    app.session.selected().iter().map(|id| id.0).collect()
}

/// The open library and its revision: any edit, or another library, changes it.
fn stamp(app: &LightcraftApp) -> (u64, u64) {
    (app.session.library_generation(), app.session.catalog.revision)
}

fn apply_place(app: &mut LightcraftApp, ctx: &egui::Context, place: &FoundPlace, overwrite: bool, asking_key: egui::Id) {
    // the place as map.search gave it (its address parts and position), on the photos
    // checked: a yes applies to those the question was about, never to a selection changed since
    let (fields, ids) = (json!(place), selected_ids(app));
    if !overwrite {
        // (counted, not run: a dry run changes nothing)
        match app.session.execute("map.applyPlace", &json!({"ids": ids, "place": fields, "clearPlace": place.clear_place, "dryRun": true})) {
            Ok(r) if r["replaces"].as_u64().unwrap_or(0) > 0 || r["areaGps"].as_u64().unwrap_or(0) > 0 => {
                let question: Question =
                    (place.clone(), ids, stamp(app), r["replaces"].as_u64().unwrap_or(0) > 0, r["areaGps"].as_u64().unwrap_or(0) > 0);
                ctx.data_mut(|d| {
                    d.insert_temp(asking_key, question);
                    d.insert_temp(asking_key.with("focus"), true);
                });
                return;
            }
            Ok(_) => {}
            Err(e) => return app.toast_error(ctx, e.to_string()),
        }
    }
    forget_question(ctx, asking_key);
    match app.run("map.applyPlace", json!({"ids": ids, "place": fields, "clearPlace": place.clear_place, "overwrite": overwrite})) {
        Ok(r) => {
            let n = r["changed"].as_u64().unwrap_or(0);
            let says = match n {
                0 if r["gpsOwned"].as_u64().unwrap_or(0) > 0 => crate::i18n::tr(
                    "The selected photos already have this place. Their GPS position is now LightCraft's: saving metadata replaces the one in their sidecars.",
                )
                .to_string(),
                0 => crate::i18n::tr("The selected photos already have this place: nothing changed.").to_string(),
                1 => crate::i18n::tr("Place applied to 1 photo.").to_string(),
                n => crate::i18n::tr_format!("Place applied to {n} photos.", n = n),
            };
            app.toast(ctx, says);
        }
        Err(e) => app.toast_error(ctx, e),
    }
}

/// Why nothing was listed: the place names aren't downloaded (with the button that does it), or
/// the engine's reason.
fn not_found(app: &mut LightcraftApp, ui: &mut egui::Ui, error: &str) {
    // (a live region: a search that finds nothing is read out without the focus leaving the field)
    if !needs_names(error) {
        let says = ui.label(egui::RichText::new(error).small());
        crate::widgets::announce_live(&says);
        return;
    }
    let says = ui.label(egui::RichText::new(crate::i18n::tr("Search by name needs the place names (coordinates work without them).")).small());
    crate::widgets::announce_live(&says);
    // the web build can't download them
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let downloading = app.session.place_names.downloading();
    let b = ui
        .add_enabled(!downloading, egui::Button::new(crate::i18n::tr(if downloading { "Downloading Place Names…" } else { "Download Place Names" })));
    crate::widgets::register(ui, "map:search:download", b.rect);
    if b.clicked()
        && let Err(e) = app.run("metadata.downloadPlaceNames", json!({}))
    {
        app.toast(ui.ctx(), e);
    }
}

/// The engine refused the search because the place names aren't downloaded (`map.search`'s error).
fn needs_names(error: &str) -> bool {
    error.contains("download the place names")
}

/// The search pin for a screen reader: an image named for the place, in a polite live region, so a jump
/// to a place is read out where the focus is.
pub fn describe_pin(ui: &egui::Ui, at: Pos2, hit: &Hit) {
    let r = ui.interact(Rect::from_center_size(pos2(at.x, at.y - 10.0), vec2(28.0, 28.0)), egui::Id::unique("map-search-pin"), egui::Sense::hover());
    let name = crate::i18n::tr_format!("Search result: {label}", label = hit.label);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &name));
    crate::widgets::announce_live(&r);
}

/// The search pin: the accent colour, so it can't be taken for a photo's.
pub fn draw_pin(p: &Painter, t: &Tokens, at: Pos2) {
    let head = pos2(at.x, at.y - 12.0);
    p.line_segment([pos2(at.x, at.y - 5.0), at], Stroke::new(2.0, t.accent));
    p.circle_filled(head, 7.0, t.accent);
    p.circle_stroke(head, 7.0, Stroke::new(1.5, t.map_mark_text));
    p.circle_filled(head, 2.5, t.map_mark_text);
}
