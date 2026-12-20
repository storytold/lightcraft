use craft::theme::TypeRole;
use craft::ui::runtime::env::Env;

use super::{Icon, LightcraftApp, PhotoId, Sense, Tokens, divider, header, json, padded, register, text_button, vec2};

pub(super) fn info(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let Some(p) = app.session.catalog.photo(id).cloned() else { return };
    header(ui, "Info");
    let t = Tokens::get(ui.ctx());
    let body = Tokens::role(ui, TypeRole::Body);
    let caption = Tokens::role(ui, TypeRole::Caption);
    // The card supplies its own inner padding. Leave room for all ten rating and
    // colour targets in the narrowest panel, with the camera keys aligned to the form.
    let space = &Env::of(ui).tokens.space;
    let margin = egui::Margin::symmetric(space.pad.roomy as i8, space.gap.stack as i8);
    egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
        camera_card(ui, &p, &body);
        ui.add_space(space.gap.item);
        if let Some(why) = &p.preview_only {
            if crate::widgets::preview_only_notice(ui, "info", why) {
                crate::panels::edit::reload_preview_only(app, ui.ctx(), id);
            }
            ui.add_space(space.gap.stack);
        }
        if let Some(name) = &p.copy_name {
            let of = p
                .copy_of
                .and_then(|m| app.session.catalog.photo(m))
                .map(|m| m.file_name.clone())
                .unwrap_or_else(|| crate::i18n::tr("a removed photo").into());
            ui.label(
                egui::RichText::new(crate::i18n::tr_format!("Virtual copy “{name}” of {of}", name = name, of = of))
                    .font(body.clone())
                    .color(t.text_label),
            );
        }
        rating_and_label(app, ui, &p, &t, &body);
    });
    divider(ui);
    // with several photos selected: Target Photo shows this photo's values, Selected Photos what
    // the selection shares (a field where they differ is empty and says Mixed)
    let selected = app.session.selected();
    let several = selected.len() > 1;
    let for_selected = several && app.ui.settings.info_selected_photos;
    let m = shown_meta(&app.session.catalog, &p, &selected, for_selected);
    let mixed = if for_selected { mixed_meta(&app.session.catalog, &selected, &m) } else { Vec::new() };
    // the photos an edit goes to: Target Photo edits the photo it shows
    let targets = if several && !for_selected { vec![id] } else { selected.clone() };
    padded(ui, |ui| {
        // The layout inserts one row gap after every label and field. Add the section
        // gap only after the field so a caption stays close to the value it describes.
        let gap = Env::of(ui).tokens.space.gap;
        ui.spacing_mut().item_spacing.y = gap.row;
        if several {
            metadata_for(app, ui);
        }
        for (label, key, value, lines) in [
            ("Title", "title", &m.title, 1),
            ("Caption", "caption", &m.caption, 2),
            ("Alt Text", "altText", &m.alt_text, 2),
            ("Extended Description", "extendedDescription", &m.extended_description, 3),
            ("Creator", "creator", &m.creator, 1),
        ] {
            meta_field(app, ui, label, key, value, lines, mixed.contains(&key), &targets);
        }
        // file: name (rename), path (reveal), capture time (edit)
        let small = |ui: &mut egui::Ui, text: &str| ui.label(egui::RichText::new(crate::i18n::tr(text)).font(body.clone()).color(t.text_label));
        small(ui, "File Name");
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), Env::of(ui).tokens.size.control.md),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if crate::widgets::icon_button(ui, "infoRename", Icon::Pencil, vec2(20.0, 20.0), false, true, "Rename…").clicked() {
                    let _ = app.run("dialog.rename", json!({}));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&p.file_name).font(body.clone()).color(t.text)).truncate());
                });
            },
        );
        ui.add_space(gap.section);
        small(ui, "File Path");
        ui.horizontal(|ui| {
            let path = match &p.source {
                lightcraft_catalog::Source::File { path } => path.clone(),
                lightcraft_catalog::Source::Demo { .. } => crate::i18n::tr("Generated demo photo").into(),
            };
            // Selectable so the source path can still be copied (#1885 turned plain labels off).
            ui.add(egui::Label::new(egui::RichText::new(path).font(body.clone()).color(t.text_label)).truncate().selectable(true));
            // this photo's path only: the menu's Show in File Manager takes the whole selection
            let has_file = matches!(p.source, lightcraft_catalog::Source::File { .. });
            if has_file && crate::menus::ui_enabled(app, "app.showInFinder") {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::widgets::icon_button(ui, "infoReveal", Icon::Folder, vec2(20.0, 20.0), false, true, crate::menus::reveal_label())
                        .clicked()
                    {
                        let _ = app.run("app.showInFinder", json!({"id": id.0}));
                    }
                });
            }
        });
        ui.add_space(gap.section);
        small(ui, "Captured");
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), Env::of(ui).tokens.size.control.md),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if crate::widgets::icon_button(ui, "editCaptureTime", Icon::Pencil, vec2(20.0, 20.0), false, true, "Edit Capture Time…").clicked() {
                    let _ = app.run("dialog.captureTime", json!({}));
                }
                let cap = p.captured.as_deref().map(crate::i18n::display_time).unwrap_or_else(|| "—".into());
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(cap).font(body.clone()).color(t.text)).truncate());
                });
            },
        );
        ui.add_space(gap.section);
        // Keep rights together below the file details so capture time remains within easy reach.
        meta_field(app, ui, "Copyright", "copyright", &m.copyright, 1, mixed.contains(&"copyright"), &targets);
        copyright_status(app, ui, m.copyright_status, mixed.contains(&"copyrightStatus"), &targets);
        for (label, key, value, lines) in
            [("Rights Usage Terms", "usageTerms", &m.usage_terms, 2), ("Copyright Info URL", "copyrightUrl", &m.copyright_url, 1)]
        {
            meta_field(app, ui, label, key, value, lines, mixed.contains(&key), &targets);
        }
        for (label, key, value) in [
            ("Location", "location", &m.location),
            ("City", "city", &m.city),
            ("State / Province", "state", &m.state),
            ("Country", "country", &m.country),
        ] {
            meta_field(app, ui, label, key, value, 1, mixed.contains(&key), &targets);
        }
        // GPS: typed as "lat, lon" (or degrees / minutes / seconds); empty clears it
        let gps_mixed = mixed.contains(&"gps");
        let gps = if gps_mixed { String::new() } else { m.gps.map(|(la, lo)| format!("{la:.6}, {lo:.6}")).unwrap_or_default() };
        let gid = egui::Id::unique("info-gps");
        ui.label(egui::RichText::new(crate::i18n::tr("GPS")).font(body.clone()).color(t.text_label));
        let mut edit: FieldEdit = draft(ui.ctx(), gid).unwrap_or_else(|| FieldEdit::new(&gps, gps_mixed, &targets));
        let hint = crate::i18n::tr(if gps_mixed { MIXED } else { "latitude, longitude" });
        let r = crate::text_field::TextField::singleline("field:gps", &mut edit.text).hint(hint).label(crate::i18n::tr("GPS")).show_control_rows(ui);
        edit.typed |= edit.text != edit.start;
        keep_edit(ui, gid, &edit, &r);
        // Return or leaving saves; Esc gives the edit up
        let text = edit.text.trim();
        if r.committed()
            && (text != edit.start || edit.clears())
            && let Err(e) = app.run("photo.setMeta", json!({"ids": edit.ids, "gps": text}))
        {
            app.toast(ui.ctx(), e);
        }
        // the fields' width (the map below keeps to it)
        let width = r.response.rect.width();
        // the map of the shown (active) photo's place, also while the selected photos' places
        // differ; a click on it opens the Map view there
        let gps = app.session.catalog.photo(id).and_then(|ph| ph.meta.gps);
        if let Some(pos) = lightcraft_engine::map::from_gps(gps) {
            // inside a private saved location: no map (and so no tiles of the place fetched) until asked
            // (the approval is for this photo in this location: in another one it asks again, also in a
            // different place that reuses a deleted location's id)
            // (else, while the saved locations are incomplete, the same for any place: one left out may be private)
            // (both at once: one Show Map approves both)
            let private = app
                .session
                .map
                .locations
                .private_at(gps)
                .map(|l| ((id.0, l.id, l.lat.to_bits(), l.lon.to_bits()), l.name.clone()))
                .filter(|(key, _)| !app.ui.map.private_shown.contains(key))
                .map(|(key, name)| (key, crate::i18n::tr_format!("In private location “{name}”", name = name)));
            let ask = crate::panels::map::tile_gate(app, &app.ui.map, private);
            ui.add_space(space.gap.stack);
            match ask {
                Some((key, incomplete, note)) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(note).font(caption.clone()).color(t.text_dim));
                        if text_button(ui, "showPrivateMap", crate::i18n::tr("Show Map"), false).clicked() {
                            if let Some(key) = key {
                                app.ui.map.private_shown.push(key);
                            }
                            app.ui.map.incomplete_shown |= incomplete;
                        }
                    });
                }
                None => crate::panels::map::mini_map(app, ui, id, pos, width),
            }
            ui.add_space(space.gap.row);
        }
        // (one photo's place: not shown while the selected photos' places differ)
        if let Some((la, lo)) = m.gps.filter(|_| !gps_mixed) {
            let pretty = format!("{:.5}° {}, {:.5}° {}", la.abs(), if la >= 0.0 { "N" } else { "S" }, lo.abs(), if lo >= 0.0 { "E" } else { "W" });
            ui.add(egui::Label::new(egui::RichText::new(pretty).font(caption.clone()).color(t.text_dim)).truncate());
            // the place's buttons, wrapping in a narrow panel
            ui.horizontal_wrapped(|ui| {
                // the button keeps its old widget id (`showOnMap`)
                if text_button(ui, "showOnMap", crate::i18n::tr("Open in Browser"), false)
                    .on_hover_text(crate::i18n::tr("Open the place in OpenStreetMap"))
                    .clicked()
                {
                    let url = format!("https://www.openstreetmap.org/?mlat={la:.6}&mlon={lo:.6}#map=15/{la:.6}/{lo:.6}");
                    if let Err(e) = crate::links::open(app, &url) {
                        app.toast(ui.ctx(), e);
                    }
                }
                if text_button(ui, "fillLocation", crate::i18n::tr("Fill Location"), false)
                    .on_hover_text(format!(
                        "{}
{}",
                        crate::i18n::tr("Fill empty City, State and Country from GPS (offline GeoNames place names)"),
                        crate::i18n::tr("The place names list towns of 15,000 people or more: in a smaller one, City gets the nearest larger town.")
                    ))
                    .clicked()
                    && let Err(e) = app.run("metadata.reverseGeocode", json!({}))
                {
                    app.toast_error(ui.ctx(), e);
                }
            });
        }
        // Fill Location works on every selected photo with GPS, not only the active one (#2329)
        let any_gps = lightcraft_engine::cmd::geocode::has_usable_gps(&app.session, &app.session.selected());
        super::super::locations::controls(app, ui, any_gps);
        // what was shot on a film photo (the camera card above names the scanner or the camera that copied it)
        let small_label = |ui: &mut egui::Ui, text: &str| {
            ui.label(egui::RichText::new(crate::i18n::tr(text)).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim))
        };
        small_label(ui, "Film");
        let values = app.caches.filter_values(&app.session.catalog);
        for (label, key, value, library, menu) in [
            ("Film stock", "filmStock", &m.film_stock, &values.film_stocks, "Film stock from library"),
            ("Film camera", "filmCamera", &m.film_camera, &values.film_cameras, "Film camera from library"),
            ("Film lens", "filmLens", &m.film_lens, &values.film_lenses, "Film lens from library"),
        ] {
            meta_field(app, ui, label, key, value, 1, mixed.contains(&key), &targets);
            from_library(app, ui, (label, menu), key, (!mixed.contains(&key)).then_some(value.as_str()), library, &targets);
        }
        if let Some(a) = p.analysis {
            let mut line = crate::i18n::tr_format!("Focus {:.0}", a.sharpness);
            if a.clipped > 0.02 {
                line.push_str(&crate::i18n::tr_format!(" · {:.0}% clipped", a.clipped * 100.0));
            }
            if a.group.is_some() {
                line.push_str(if a.best { " · best of its burst" } else { " · in a burst" });
            }
            ui.add_space(space.gap.row);
            ui.label(egui::RichText::new(line).font(body.clone()).color(t.text_dim));
        }
        // offline originals / smart previews
        // (cached answers, checked off the UI thread: unknown counts as online / no smart preview)
        if let lightcraft_catalog::Source::File { path } = &p.source {
            let avail = &app.session.media.availability;
            let online = !avail.is_offline(path);
            let smart = app.session.media.smart_dir.as_ref().is_some_and(|d| {
                let shard = lightcraft_engine::smart::sharded_file_path(d, &p);
                let legacy = d.join(lightcraft_engine::smart::file_name(&p));
                avail.exists(&shard.to_string_lossy()) == Some(true) || avail.exists(&legacy.to_string_lossy()) == Some(true)
            });
            if !online || smart {
                let text = match (online, smart) {
                    (false, true) => "Original offline · editing the smart preview",
                    (false, false) => "Original offline · no smart preview",
                    _ => "Smart preview available",
                };
                ui.add_space(space.gap.stack);
                ui.label(egui::RichText::new(crate::i18n::tr(text)).font(body.clone()).color(if online { t.text_dim } else { t.accent }));
            }
        }
        ui.add_space(space.gap.section);
        if text_button(ui, "allMetadata", crate::i18n::tr("All Metadata…"), false)
            .on_hover_text(crate::i18n::tr("EXIF, GPS, XMP and saved catalog metadata"))
            .clicked()
        {
            let _ = app.run("dialog.allMetadata", json!({}));
        }
    });
}

/// Keep rating and colour together, wrapping the swatches as one group on a narrow panel.
fn rating_and_label(app: &mut LightcraftApp, ui: &mut egui::Ui, p: &lightcraft_catalog::Photo, t: &Tokens, body: &egui::FontId) {
    let env = Env::of(ui);
    let gap = env.tokens.space.gap;
    let side = env.tokens.size.control.sm;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = gap.inline;
        if let Some(rating) = crate::rating::Rating::new("info", p.rating).show(ui) {
            let mut params = json!({"rating": rating});
            crate::panels::compare::target_active(app, &mut params);
            let _ = app.run("photo.rate", params);
        }
        let labels = lightcraft_catalog::ColorLabel::ALL;
        let width = side * labels.len() as f32 + gap.tight * labels.len().saturating_sub(1) as f32;
        ui.allocate_ui_with_layout(vec2(width, side), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = gap.tight;
            for l in labels {
                let (_, r) = ui.allocate_space(vec2(side, side));
                let colour = format!("{l:?}");
                let key = colour.to_lowercase();
                let on = p.label == Some(l);
                let name = crate::i18n::color_label(&app.session.catalog, l);
                let colour = crate::i18n::tr(&colour);
                let spoken = if name == colour { name } else { format!("{colour} · {name}") };
                let resp = crate::panels::detail::host::target(
                    ui,
                    ("info-label", &key),
                    r,
                    crate::panels::detail::host::Target::new(&spoken).selected(on).tooltip(&spoken),
                );
                if crate::panels::detail::host::live(ui) {
                    crate::widgets::register_response(format!("label:{key}"), r, &resp);
                }
                let radius = side * if on || resp.hovered() { 0.37 } else { 0.31 };
                ui.painter().circle_filled(r.center(), radius, crate::panels::grid::label_color(l));
                if on {
                    ui.painter().circle_stroke(r.center(), side * 0.46, egui::Stroke::new(1.5, t.text));
                }
                if resp.clicked() {
                    let mut params = json!({"label": if on { "none".to_string() } else { key }});
                    crate::panels::compare::target_active(app, &mut params);
                    let _ = app.run("photo.label", params);
                }
            }
        });
    });
    if let Some(l) = p.label {
        ui.label(egui::RichText::new(crate::i18n::color_label(&app.session.catalog, l)).font(body.clone()).color(t.text_label));
    }
}

/// Camera, optics, dimensions and exposure share a single raised surface.
fn camera_card(ui: &mut egui::Ui, p: &lightcraft_catalog::Photo, body: &egui::FontId) {
    let t = Tokens::get(ui.ctx());
    let m = &p.meta;
    let env = Env::of(ui);
    let gap = env.tokens.space.gap;
    let pad = env.tokens.space.pad.regular;
    let card = egui::Frame::NONE.fill(t.button).corner_radius(gap.inline).inner_margin(pad).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = gap.row;
        ui.spacing_mut().interact_size.y = ui.ctx().fonts_mut(|f| f.row_height(body));
        let rows = [
            ("Camera", m.camera_name()),
            ("Lens", (!m.lens.is_empty()).then(|| m.lens.clone())),
            ("Dimensions", Some(format!("{} × {}", p.width, p.height))),
            ("File size", Some(format!("{} · {}", human_size(p.file_size), p.format.to_uppercase()))),
            ("Focal length", m.focal_mm.map(|f| format!("{f:.1} mm").replace(".0 mm", " mm"))),
            ("Shutter speed", (!m.shutter.is_empty()).then(|| crate::i18n::tr_format!("{} sec", m.shutter))),
            ("Aperture", m.aperture.map(|f| format!("f / {f:.1}").replace(".0", ""))),
            ("ISO", m.iso.map(|i| i.to_string())),
            ("Focus", focus_text(m.focus.as_ref())),
        ];
        for (key, value) in rows {
            let Some(value) = value else { continue };
            let r = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap.inline;
                let label = crate::i18n::tr(key);
                let w = ui.available_width() * 0.42;
                ui.allocate_ui_with_layout(vec2(w, 0.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_width(w);
                    ui.add(egui::Label::new(egui::RichText::new(label).font(body.clone()).color(t.text_label)).truncate()).on_hover_text(label);
                });
                ui.add(egui::Label::new(egui::RichText::new(&value).font(body.clone()).color(t.text)).wrap());
            });
            if key == "Focus" {
                register(ui, "info:focus", r.response.rect);
            }
        }
    });
    register(ui, "info:camera", card.response.rect);
}

/// The camera's focus mode, AF area and tracking in the interface language ("AF-C · Wide · Animal Eye
/// Tracking"), or `None` when the photo has no focus point.
pub(crate) fn focus_text(f: Option<&lightcraft_meta::FocusPoint>) -> Option<String> {
    let f = f?;
    let words: Vec<&str> = f.words().into_iter().map(crate::i18n::tr).collect();
    Some(if words.is_empty() { crate::i18n::tr("Focus point").to_string() } else { words.join(" · ") })
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

/// What a metadata field shows while the selected photos' values differ (Selected Photos).
const MIXED: &str = "Mixed";

/// An Info panel field's edit under way, kept in egui memory between frames. A field saves when
/// its text is not the text the edit started from, so a field left as it was saves nothing, even
/// when what the panel shows changed during the edit. It saves to the photos it edited when the
/// edit started (the selected photos, or Target Photo's photo alone), also when the selection
/// changed since.
#[derive(Clone)]
struct FieldEdit {
    text: String,
    start: String,
    /// The photos the field edited when the edit started (`photo.setMeta` `ids`).
    ids: Vec<u64>,
    /// The field said Mixed when the edit started.
    mixed: bool,
    /// Something was typed or deleted since.
    typed: bool,
    /// The pass the edit was last under way in.
    seen: u64,
}

impl FieldEdit {
    fn new(value: &str, mixed: bool, targets: &[PhotoId]) -> Self {
        let ids = targets.iter().map(|id| id.0).collect();
        FieldEdit { text: value.to_string(), start: value.to_string(), ids, mixed, typed: false, seen: 0 }
    }

    /// A Mixed field that was typed in and left empty: it clears the field on every selected photo.
    fn clears(&self) -> bool {
        self.mixed && self.typed
    }
}

/// The Info panel's text fields, by their `photo.setMeta` key.
const META_TEXT_KEYS: [&str; 15] = [
    "title",
    "caption",
    "altText",
    "extendedDescription",
    "copyright",
    "usageTerms",
    "copyrightUrl",
    "creator",
    "filmStock",
    "filmCamera",
    "filmLens",
    "location",
    "city",
    "state",
    "country",
];

/// The value of one of [`META_TEXT_KEYS`].
fn meta_text<'a>(m: &'a lightcraft_catalog::Meta, key: &str) -> Option<&'a str> {
    Some(match key {
        "title" => &m.title,
        "caption" => &m.caption,
        "altText" => &m.alt_text,
        "extendedDescription" => &m.extended_description,
        "copyright" => &m.copyright,
        "usageTerms" => &m.usage_terms,
        "copyrightUrl" => &m.copyright_url,
        "creator" => &m.creator,
        "filmStock" => &m.film_stock,
        "filmCamera" => &m.film_camera,
        "filmLens" => &m.film_lens,
        "location" => &m.location,
        "city" => &m.city,
        "state" => &m.state,
        "country" => &m.country,
        _ => return None,
    })
}

/// The metadata the Info panel's fields show: the active photo `p`'s, or with `for_selected`
/// (Selected Photos) the active photo's when it is one of the `selected` photos, else the first
/// selected photo's.
pub(crate) fn shown_meta(
    catalog: &lightcraft_catalog::Catalog,
    p: &lightcraft_catalog::Photo,
    selected: &[PhotoId],
    for_selected: bool,
) -> lightcraft_catalog::Meta {
    if !for_selected || selected.contains(&p.id) {
        return p.meta.clone();
    }
    selected.iter().find_map(|&id| catalog.photo(id)).map_or_else(|| p.meta.clone(), |q| q.meta.clone())
}

/// The Info panel fields (`photo.setMeta` keys, plus `copyrightStatus` and `gps`) where one of
/// the photos `ids` has a value other than `shown`'s, the metadata the panel draws.
pub(crate) fn mixed_meta(catalog: &lightcraft_catalog::Catalog, ids: &[PhotoId], shown: &lightcraft_catalog::Meta) -> Vec<&'static str> {
    let mut mixed = Vec::new();
    for m in ids.iter().filter_map(|&id| catalog.photo(id)).map(|p| &p.meta) {
        for key in META_TEXT_KEYS {
            if !mixed.contains(&key) && meta_text(m, key) != meta_text(shown, key) {
                mixed.push(key);
            }
        }
        if !mixed.contains(&"copyrightStatus") && m.copyright_status != shown.copyright_status {
            mixed.push("copyrightStatus");
        }
        if !mixed.contains(&"gps") && m.gps != shown.gps {
            mixed.push("gps");
        }
        if mixed.len() == META_TEXT_KEYS.len() + 2 {
            break;
        }
    }
    mixed
}

/// A menu of the values the library's photos already hold for the text field `key`, so a film stock or camera named
/// on one photo is picked, not retyped, on the next: choosing a row sets the field on the photos `targets`. Its
/// button is named for the field (`label`, translated), and a pick is announced as `field` set to the value, since three of them sit on the panel. Nothing is drawn while
/// the library holds no value, and the row of the shown value is marked (`value` is `None` while the selected photos differ: no row is marked, and a row picked is given to all of them).
fn from_library(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    (field, label): (&str, &str),
    key: &str,
    value: Option<&str>,
    library: &[String],
    targets: &[PhotoId],
) {
    use craft::ui::contract::{Props as _, ShowContainer as _, Trigger};
    use craft::ui::menu::Menu;
    let gap = Env::of(ui).tokens.space.gap;
    if library.is_empty() {
        return;
    }
    let text = crate::i18n::tr(label).to_owned();
    let face = crate::panels::filterbar::dropdown_face(ui, &format!("info-{key}"), &text, false);
    // (a measuring or sizing run draws no menu: its rows would claim the menu's ids a second time in the pass)
    if crate::panels::filterbar::measuring(ui) {
        ui.add_space(gap.stack);
        return;
    }
    let mut chosen = None;
    Menu::new(text).id_salt(("info-library-menu", key)).values().opened_by(&face, Trigger::Click).show(ui, |ui, _| {
        for v in library {
            // a value the library names is data, shown as it is
            if crate::panels::filterbar::value_row(ui, (key, v.as_str()), v, Some(v.as_str()) == value) {
                chosen = Some(v.clone());
            }
        }
    });
    if let Some(v) = chosen {
        match app.run("photo.setMeta", json!({"ids": targets.iter().map(|id| id.0).collect::<Vec<_>>(), key: v})) {
            Ok(_) => {
                // the field changed away from the focus, which stays on the menu button: the toast is a polite live region
                let field = crate::i18n::tr(field);
                app.toast(ui.ctx(), crate::i18n::tr_format!("{field} set to {value}", field = field, value = v));
            }
            // (an edit that is applied but not saved comes back as an error too: say so)
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    ui.add_space(gap.stack);
}

/// Target Photo / Selected Photos: whose metadata the fields below show while several photos
/// are selected (`view.infoSelectedPhotos`).
fn metadata_for(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(crate::i18n::tr("Show Metadata For")).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
    ui.horizontal_wrapped(|ui| {
        let on = app.ui.settings.info_selected_photos;
        for (id, label, selected) in [("infoFor-target", "Target Photo", false), ("infoFor-selected", "Selected Photos", true)] {
            if text_button(ui, id, label, on == selected).clicked() && on != selected {
                let _ = app.run("view.infoSelectedPhotos", json!({"on": selected}));
            }
        }
    });
    ui.add_space(Env::of(ui).tokens.space.gap.stack);
}

/// Copyright Status: Unknown / Copyrighted / Public Domain (`xmpRights:Marked`). `mixed`: the
/// selected photos' statuses differ, and any status picked is given to all of them. A status
/// picked goes to the photos `targets`.
fn copyright_status(app: &mut LightcraftApp, ui: &mut egui::Ui, current: lightcraft_catalog::CopyrightStatus, mixed: bool, targets: &[PhotoId]) {
    use craft::behavior::Mixed;
    use craft::i18n::{Word, WordRows};
    use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
    use craft::ui::pickers::Select;
    use craft::ui::runtime::env::{WordsOverride, with_env};

    let t = Tokens::get(ui.ctx());
    let tokens = Env::of(ui).tokens.clone();
    let label = crate::i18n::tr("Copyright Status");
    ui.label(egui::RichText::new(label).font(Tokens::role(ui, TypeRole::Body)).color(t.text_label));
    let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
    let editable = ui.is_enabled() && !targets.is_empty() && !measuring;
    let entries: Vec<_> =
        lightcraft_catalog::CopyrightStatus::ALL.into_iter().map(|status| Entry::new(status, crate::i18n::tr(status.label()))).collect();
    let value = if mixed { Mixed::Mixed } else { Mixed::Same(current) };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), tokens.size.control.md), Sense::hover());
    // The fixed field has already reserved its measured size. A speculative pass must not
    // construct the interactive picker: a real press might otherwise open its popup here.
    if measuring {
        ui.add_space(tokens.space.gap.section);
        return;
    }
    // Keep LightCraft's translated Mixed label without replacing the SDK's mixed binding.
    let words = WordRows::new().row(Word::keyed("select.mixed", MIXED), crate::i18n::tr(MIXED));
    let shown = with_env(
        ui,
        |scope| scope.words = Some(WordsOverride::Overlay(words)),
        |ui| Select::new(label, Bind::given(value), &entries).id_salt("info-copyright-status").enabled(editable).show_at(ui, rect),
    );
    if !measuring {
        crate::widgets::register_response("field:copyrightStatus", shown.response.rect, &shown.response);
        // The SDK owns drafts, keyboard navigation and dismissal. Only its commit edits the
        // document; reselecting a common value must not create an Undo entry.
        if let Some(status) = shown.events.committed().filter(|status| mixed || **status != current)
            && editable
        {
            let ids: Vec<u64> = targets.iter().map(|id| id.0).collect();
            let _ = app.run("photo.setMeta", json!({"ids": ids, "copyrightStatus": status.id()}));
        }
    }
    ui.add_space(tokens.space.gap.section);
}

/// Keeps a field's edit in egui memory while it is under way, and forgets it once its end (saved or given up) was
/// reported. An edit that stops in a pass egui then runs again (`request_discard`) reports its end only in the pass run
/// again, so it is kept through the pass it was last under way in, and the one after.
fn keep_edit(ui: &egui::Ui, id: egui::Id, edit: &FieldEdit, r: &crate::text_field::TextFieldResponse) {
    let pass = ui.ctx().cumulative_pass_nr();
    if r.editing {
        ui.data_mut(|d| d.insert_temp(id, FieldEdit { seen: pass, ..edit.clone() }));
    } else if r.ending.is_some() || !current(edit.seen, pass) {
        ui.data_mut(|d| d.remove::<FieldEdit>(id));
    }
}

/// Whether an edit last under way in pass `seen` is still the field's in pass `pass`: the pass it was
/// under way in, and the one after (egui may run a pass again; see [`keep_edit`]). An older draft is
/// one the panel stopped drawing: it is given up rather than loaded onto another photo with the
/// photos it edited.
fn current(seen: u64, pass: u64) -> bool {
    seen.saturating_add(1) >= pass
}

/// The edit kept for the field `id`, when it is still the field's ([`current`]). A draft left behind
/// by a panel that stopped drawing is not this photo's text, so it is not shown (nor committed with
/// the other photo's `ids`).
fn draft(ctx: &egui::Context, id: egui::Id) -> Option<FieldEdit> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<FieldEdit>(id)).filter(|edit| current(edit.seen, pass))
}

/// A labeled metadata text field: the typed text lives in egui memory while focused and is
/// saved (photo.setMeta `key`) when the field loses focus. `mixed`: the selected photos' values
/// differ, so the field starts empty and says so, and is saved only when it was typed in (left
/// empty, it clears the field on every selected photo). The edit is saved to the photos `targets`.
#[allow(clippy::too_many_arguments)]
fn meta_field(app: &mut LightcraftApp, ui: &mut egui::Ui, label: &str, key: &str, value: &str, lines: usize, mixed: bool, targets: &[PhotoId]) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::Body)).color(t.text_label));
    let id = egui::Id::unique(("info-field", key));
    let value = if mixed { "" } else { value };
    let mut edit: FieldEdit = draft(ui.ctx(), id).unwrap_or_else(|| FieldEdit::new(value, mixed, targets));
    let widget = format!("field:{key}");
    let field = if lines > 1 {
        crate::text_field::TextField::multiline(&widget, &mut edit.text).rows(lines)
    } else {
        crate::text_field::TextField::singleline(&widget, &mut edit.text)
    };
    let field = if mixed { field.hint(crate::i18n::tr(MIXED)) } else { field };
    let r = field.label(crate::i18n::tr(label)).show_control_rows(ui);
    edit.typed |= edit.text != edit.start;
    // the typed text outlives frames while it is edited (the photo's value is drawn otherwise)
    keep_edit(ui, id, &edit, &r);
    // Return (one line) or leaving saves; Esc gives the edit up
    if r.committed() && (edit.text != edit.start || edit.clears()) {
        let _ = app.run("photo.setMeta", json!({"ids": edit.ids, key: edit.text}));
    }
    ui.add_space(Env::of(ui).tokens.space.gap.section);
}

#[cfg(test)]
#[path = "info_copyright_tests.rs"]
mod copyright_tests;

#[cfg(test)]
#[path = "info_draft_tests.rs"]
mod draft_tests;
