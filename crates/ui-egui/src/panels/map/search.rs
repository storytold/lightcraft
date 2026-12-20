//! The Map view's search field (top right): typed coordinates, or a place from the offline place
//! names (`map.search`). The place picked centres the map and gets a search pin until Esc or the
//! next search.

use egui::{Color32, Painter, Pos2, Rect, Stroke, pos2, vec2};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::MapUi;
use crate::text_field::{Ending, TextField};
use crate::theme::Tokens;

const WIDTH: f32 = 260.0;
const ROW_H: f32 = 24.0;
/// Places listed under the field.
const LIMIT: u64 = 8;

/// A search result: what the list shows, and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub label: String,
    pub lat: f64,
    pub lon: f64,
    /// A place (a town): shown less close than a typed position.
    pub place: bool,
}

impl Hit {
    /// The zoom the map shows it at.
    pub fn zoom(&self, max_zoom: f64) -> f64 {
        (if self.place { 11.0 } else { 15.0_f64 }).min(max_zoom)
    }
}

/// What `query` finds: one hit for coordinates, else the places (best first). Blank: nothing.
pub fn hits(app: &mut LightcraftApp, query: &str) -> Result<Vec<Hit>, String> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let r = app.session.execute("map.search", &json!({"query": query, "limit": LIMIT})).map_err(|e| e.to_string())?;
    let num = |v: &Value, k: &str| v[k].as_f64().filter(|x| x.is_finite());
    if let Some(c) = r.get("coordinates")
        && let (Some(lat), Some(lon)) = (num(c, "lat"), num(c, "lon"))
    {
        return Ok(vec![Hit { label: format!("{lat:.5}, {lon:.5}"), lat, lon, place: false }]);
    }
    let found: Vec<Hit> = r["places"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let label = ["name", "state", "country"].iter().filter_map(|k| p[*k].as_str().filter(|s| !s.is_empty())).collect::<Vec<_>>().join(", ");
            Some(Hit { label, lat: num(p, "lat")?, lon: num(p, "lon")?, place: true })
        })
        .collect();
    if found.is_empty() {
        return Err(crate::i18n::tr("No place or coordinates match this.").to_string());
    }
    Ok(found)
}

/// Centre the map on `hit` and pin it (`map.find`).
pub fn go_to(m: &mut MapUi, hit: Hit, max_zoom: f64) {
    m.center_lat = hit.lat.clamp(-lightcraft_engine::map::MAX_LATITUDE, lightcraft_engine::map::MAX_LATITUDE);
    m.center_lon = lightcraft_engine::map::mercator::wrap_lon(hit.lon);
    m.zoom = hit.zoom(max_zoom);
    m.fitted = true;
    m.search_hits.clear();
    m.search_error = None;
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

/// The list under the field: the places found that fit, or the reason (with the download button, three rows).
fn list_rect(canvas: Rect, at: Pos2, m: &MapUi) -> Rect {
    let rows = match &m.search_error {
        Some(e) if needs_names(e) => 3,
        Some(_) => 1,
        None => m.search_hits.len().min(fit(canvas, at, m)),
    };
    Rect::from_min_size(pos2(at.x, at.y + 30.0), vec2(WIDTH, ROW_H * rows as f32 + 4.0))
}

/// The field and its open list, which photos carried over the map aren't dropped on.
pub fn area(canvas: Rect, m: &MapUi, top: f32) -> Option<Rect> {
    let at = origin(canvas, top)?;
    let field = Rect::from_min_size(at, vec2(WIDTH, 28.0));
    let open = !m.search_hits.is_empty() || m.search_error.is_some();
    Some(if open { field.union(list_rect(canvas, at, m)) } else { field })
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
    if m.search != before || (downloaded && m.search_error.as_deref().is_some_and(needs_names)) {
        (m.search_hits, m.search_error) = match hits(app, &m.search) {
            Ok(h) => (h, None),
            Err(e) => (Vec::new(), Some(e)),
        };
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
        Some(Ending::Return) if m.search_hits.is_empty() => match hits(app, &m.search) {
            Ok(h) => {
                m.search_error = None;
                picked = h.into_iter().next();
            }
            Err(e) => m.search_error = Some(e),
        },
        Some(Ending::Return) => picked = m.search_hits.first().cloned(),
        Some(Ending::Escape) => {
            m.search.clear();
            m.search_hits.clear();
            m.search_error = None;
            m.search_pin = None;
        }
        // a click elsewhere closes the list; Tab keeps it, so keyboard focus can reach its results (the
        // same Away ending: the field says whether it was Tab, as the key is no longer pressed by then)
        Some(Ending::Away) if !(r.left_by_tab || ui.input(|i| i.pointer.interact_pos().is_some_and(|p| list.contains(p)))) => {
            m.search_hits.clear();
            m.search_error = None;
        }
        _ => {}
    }
    // a press outside the field and the list closes it too when the field no longer edits (Tab took
    // the focus to a result, then the map was clicked: the field reports no ending then)
    let field_rect = Rect::from_min_size(at, vec2(WIDTH, 28.0));
    if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !list.contains(p) && !field_rect.contains(p))) {
        m.search_hits.clear();
        m.search_error = None;
    }
    if picked.is_none() && (!m.search_hits.is_empty() || m.search_error.is_some()) {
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
        for (i, h) in m.search_hits.iter().take(fit(canvas, at, m)).enumerate() {
            let b = list_ui.add(egui::Button::new(&h.label).frame(false).truncate().min_size(vec2(0.0, ROW_H)));
            crate::widgets::register(&list_ui, format!("map:search:hit:{i}"), b.rect);
            if b.clicked() {
                picked = Some(h.clone());
            }
        }
    }
    picked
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
    p.circle_stroke(head, 7.0, Stroke::new(1.5, Color32::WHITE));
    p.circle_filled(head, 2.5, Color32::WHITE);
}
