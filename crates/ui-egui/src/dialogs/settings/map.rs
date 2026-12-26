use super::widgets::{field, heading, hint, row};
use super::{LightcraftApp, RichText, Tokens, json, register};
use craft::theme::TypeRole;
use lightcraft_engine::activity::{Activity, Cancel};

// ----------------------------------------------------------------------------------------- Map

/// Where users get an ArcGIS Location Platform API key (free tier).
const ARCGIS_SIGN_UP: &str = "https://location.arcgis.com";

/// The project's map documentation (sources, the OSM policy, Esri, privacy).
const MAP_DOCS: &str = "https://github.com/storytold/lightcraft/blob/main/docs/map.md";

/// A measurement of the tile cache (bytes, tiles) running on a worker thread: it lands here.
type CacheJob = std::sync::Arc<std::sync::Mutex<Option<(u64, u64)>>>;

/// What measures the cache under a folder: bytes, tiles (a test puts a slow one in its place).
type Measure = std::sync::Arc<dyn Fn(&std::path::Path) -> (u64, u64) + Send + Sync>;

/// A measurement still running after this long shows in the activity stack, as the free-space read
/// does: most caches answer at once, and the tab measures every 5 s, so a row for each would flash.
const SHOW_ROW_AFTER: std::time::Duration = std::time::Duration::from_millis(200);

/// The activity stack's label for a slow measurement (English; the stack translates it).
const MEASURING_LABEL: &str = "Measuring the map tile cache";

/// What Settings ▸ Map remembers between frames (egui temporary memory: never saved): the custom
/// server's fields as typed, the last refusal, and the cache size with when it was measured.
#[derive(Clone, Default)]
struct MapDraft {
    template: String,
    attribution: String,
    max_zoom: String,
    /// The fields were filled from the current custom source (once, when the tab opened).
    seeded: bool,
    error: Option<String>,
    /// The last measurement that finished: bytes, tiles, when.
    cache: Option<(u64, u64, f64)>,
    /// A measurement under way (the last one stays shown meanwhile).
    measuring: Option<CacheJob>,
}

/// Measure the tile cache under `root` on a worker thread (it walks the cache folder, up to a
/// million files): the result lands in the job. Where no thread can be started (the web) it is
/// measured at once.
fn measure_cache(root: Option<std::path::PathBuf>, activity: &Activity) -> CacheJob {
    measure_cache_with(
        root,
        activity,
        std::sync::Arc::new(|root: &std::path::Path| {
            let info = std::panic::catch_unwind(|| lightcraft_engine::map::cache::info(root)).unwrap_or_default();
            (info.bytes, info.tiles)
        }),
    )
}

fn store(job: &CacheJob, r: (u64, u64)) {
    *job.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(r);
}

/// [`measure_cache`] with `measure` doing the walk. The walk runs on its own thread; once it has
/// taken more than [`SHOW_ROW_AFTER`] the worker shows it in the activity stack (it can't stop:
/// `Cancel::No`) until its result has landed in the job.
fn measure_cache_with(root: Option<std::path::PathBuf>, activity: &Activity, measure: Measure) -> CacheJob {
    let job = CacheJob::default();
    let Some(root) = root else {
        store(&job, (0, 0));
        return job;
    };
    let (out, worker_root, activity, inline) = (job.clone(), root.clone(), activity.clone(), measure.clone());
    let started = std::thread::Builder::new().name("map-cache-size".into()).spawn(move || {
        let row = |a: &Activity| a.start("cache", MEASURING_LABEL, Cancel::No);
        let (tx, rx) = std::sync::mpsc::channel();
        let (walk, walk_root) = (measure.clone(), worker_root.clone());
        let walking = std::thread::Builder::new().name("map-cache-walk".into()).spawn(move || {
            let _ = tx.send(walk(&walk_root));
        });
        // `_row` is dropped only after the result is stored
        let (r, _row) = match walking {
            Ok(_) => match rx.recv_timeout(SHOW_ROW_AFTER) {
                Ok(r) => (r, None),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let g = row(&activity);
                    (rx.recv().unwrap_or_default(), Some(g))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => ((0, 0), None),
            },
            // no second thread: the walk runs here, shown from the start
            Err(_) => {
                let g = row(&activity);
                (measure(&worker_root), Some(g))
            }
        };
        store(&out, r);
    });
    if started.is_err() {
        store(&job, inline(&root));
    }
    job
}

/// Settings ▸ Map: where tiles come from (the built-in sources, Offline, or a custom server applied
/// with Apply or Return, never while typing; a refused one shows why and changes nothing), the tile
/// cache's size with Delete Cached Tiles, what the tile server sees, then the Esri key. (After PR #921's
/// map settings, Jason Baldwin.)
pub(super) fn map_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let id = egui::Id::unique("settings:mapDraft");
    let mut d: MapDraft = ui.data_mut(|m| m.get_temp::<MapDraft>(id)).unwrap_or_default();
    if !d.seeded {
        if let lightcraft_engine::map::TileSource::Custom { url_template, attribution, max_zoom, .. } = app.session.map.source() {
            d.template = url_template.clone();
            d.attribution = attribution.clone();
            d.max_zoom = max_zoom.to_string();
        }
        d.seeded = true;
    }
    heading(ui, t, crate::i18n::tr("Map tiles"));
    let current = app.session.map.effective_source();
    let custom_now = matches!(current, lightcraft_engine::map::TileSource::Custom { .. });
    let mut chosen: Option<String> = None;
    row(ui, t, crate::i18n::tr("Tile source"), |ui| {
        ui.horizontal_wrapped(|ui| {
            for s in app.session.map.offered() {
                let r = ui.radio(s == current, crate::i18n::tr(s.label()));
                register(ui, format!("settings:mapSource:{}", s.id()), r.rect);
                if r.clicked() && s != current {
                    chosen = Some(s.id().to_string());
                }
            }
            let r = ui.radio(custom_now, crate::i18n::tr("Custom tile server"));
            register(ui, "settings:mapSource:custom", r.rect);
        });
    });
    if let Some(s) = chosen {
        match app.run("map.tileSource", json!({"id": s})) {
            Ok(_) => d.error = None,
            Err(e) => d.error = Some(e),
        }
    }
    // the custom server: applied on Apply or Return only
    let mut apply = false;
    row(ui, t, crate::i18n::tr("URL template"), |ui| {
        let r =
            field(ui, crate::text_field::TextField::singleline("field:mapTemplate", &mut d.template).hint("https://…/{z}/{x}/{y}.png").width(320.0));
        apply |= matches!(r.ending, Some(crate::text_field::Ending::Return));
    });
    row(ui, t, crate::i18n::tr("Attribution"), |ui| {
        let r = field(
            ui,
            crate::text_field::TextField::singleline("field:mapAttribution", &mut d.attribution).hint(crate::i18n::tr("© the provider")).width(320.0),
        );
        apply |= matches!(r.ending, Some(crate::text_field::Ending::Return));
    });
    row(ui, t, crate::i18n::tr("Max zoom"), |ui| {
        let r = field(ui, crate::text_field::TextField::singleline("field:mapMaxZoom", &mut d.max_zoom).hint("18").width(60.0));
        apply |= matches!(r.ending, Some(crate::text_field::Ending::Return));
        let b = ui.add_enabled(!d.template.trim().is_empty(), egui::Button::new(crate::i18n::tr("Apply")));
        register(ui, "button:mapCustomApply", b.rect);
        apply |= b.clicked();
    });
    if apply && !d.template.trim().is_empty() {
        let zoom = d.max_zoom.trim();
        let mut p = json!({"urlTemplate": d.template.trim(), "attribution": d.attribution.trim()});
        let bad_zoom = !zoom.is_empty() && zoom.parse::<u8>().is_err();
        if let Ok(z) = zoom.parse::<u8>() {
            p["maxZoom"] = json!(z);
        }
        d.error =
            if bad_zoom { Some(crate::i18n::tr("Max zoom is a whole number from 0 to 24").to_string()) } else { app.run("map.tileSource", p).err() };
    }
    if let Some(e) = &d.error {
        let r = ui.label(RichText::new(e).font(Tokens::role(ui, TypeRole::Label)).color(t.caution));
        register(ui, "settings:mapError", r.rect);
    }
    hint(
        ui,
        t,
        crate::i18n::tr(
            "A tile server sees which tiles you look at (so roughly which places), your IP address and LightCraft's name and version; nothing else leaves the machine. Offline fetches nothing. A custom server's address may carry your own key, on your own responsibility.",
        ),
    );
    // the cache, measured at most every 5 seconds on a worker thread (it walks the cache folder);
    // the last measurement stays shown until the next one lands
    let now = app.tick_now();
    if let Some(job) = &d.measuring {
        let landed = job.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        match landed {
            Some((bytes, tiles)) => {
                d.cache = Some((bytes, tiles, now));
                d.measuring = None;
            }
            None => ui.ctx().request_repaint_after(std::time::Duration::from_millis(100)),
        }
    }
    if d.measuring.is_none() && d.cache.is_none_or(|(_, _, at)| now - at > 5.0) {
        d.measuring = Some(measure_cache(app.session.map.cache_root.clone(), &app.session.activity));
        ui.ctx().request_repaint();
    }
    let (bytes, tiles, _) = d.cache.unwrap_or_default();
    row(ui, t, crate::i18n::tr("Tile cache"), |ui| {
        let text = if d.cache.is_some() {
            crate::i18n::tr_format!("{size} MB, {n} tiles", size = format!("{:.1}", bytes as f64 / 1_048_576.0), n = tiles)
        } else {
            crate::i18n::tr("Measuring…").to_string()
        };
        let r = ui.label(text);
        register(ui, "settings:mapCacheSize", r.rect);
        let b = ui.add_enabled(tiles > 0, egui::Button::new(crate::i18n::tr("Delete Cached Tiles")));
        register(ui, "button:mapClearCache", b.rect);
        if b.clicked() {
            if let Err(e) = app.run("map.clearCache", json!({})) {
                app.toast(ui.ctx(), e);
            }
            // measured again (a measurement from before the clear is dropped)
            d.cache = None;
            d.measuring = None;
        }
    });
    row(ui, t, "", |ui| {
        let r = ui.link(crate::i18n::tr("About map tiles and privacy (docs/map.md)"));
        register(ui, "link:mapDocs", r.rect);
        if r.clicked()
            && let Err(e) = crate::links::open(app, MAP_DOCS)
        {
            app.toast(ui.ctx(), e);
        }
    });
    ui.data_mut(|m| m.insert_temp(id, d));
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.item);
    esri_key(app, ui, t);
    ui.add_space(8.0);
    place_names(app, ui, t);
}

/// Which place names the Map search and Fill Location from GPS look in: the towns of 15 000 people or more (a small
/// download, Photo ▸ Metadata ▸ Download Place Names) or all places (the places file `places.lcpoi`: towns of 1 000
/// or more, peaks, museums, beaches and other sights).
fn place_names(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, crate::i18n::tr("Place names"));
    let state = lightcraft_engine::cmd::geocode::place_source_status(&app.session, &json!({}));
    let all = state["all"].as_bool().unwrap_or(false);
    let mut chosen = None;
    row(ui, t, crate::i18n::tr("Search and Fill Location use"), |ui| {
        ui.horizontal_wrapped(|ui| {
            for (value, label, id) in [(false, "Towns of 15,000+", "towns"), (true, "All places", "all")] {
                let r = ui.radio(all == value, crate::i18n::tr(label));
                register(ui, format!("settings:placeNames:{id}"), r.rect);
                if r.clicked() && all != value {
                    chosen = Some(value);
                }
            }
        });
    });
    if let Some(all) = chosen
        && let Err(e) = app.run("map.placeSource", json!({"all": all}))
    {
        app.toast(ui.ctx(), e);
    }
    let file = match state["placesFileBytes"].as_u64() {
        Some(b) => crate::i18n::tr_format!("Places file found ({size} MB).", size = format!("{:.0}", b as f64 / 1_048_576.0)).to_string(),
        None if state["sample"].as_bool() == Some(true) => {
            crate::i18n::tr("Only the built-in sample (Canada) is available: build the places file below for the whole world.").to_string()
        }
        None => crate::i18n::tr("No places file yet: build it below.").to_string(),
    };
    hint(
        ui,
        t,
        &format!(
            "{} {file}",
            crate::i18n::tr(
                "All places adds towns of 1,000 people or more, peaks, museums, beaches and other sights. Place names: GeoNames (geonames.org), CC-BY 4.0."
            )
        ),
    );
    if let Some(note) = state["notice"].as_str() {
        let r = ui.label(RichText::new(note).color(t.text));
        register(ui, "settings:placeNamesNotice", r.rect);
    }
    build_places(app, ui, t, &state["build"]);
}

/// Builds `places.lcpoi` from a GeoNames dump the user downloaded and unzipped by hand (`map.buildPlaces`, the same as
/// `lightcraft-cli places build`).
fn build_places(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, build: &serde_json::Value) {
    hint(
        ui,
        t,
        crate::i18n::tr(
            "To build the places file, download allCountries.zip (about 400 MB) from download.geonames.org/export/dump/, together with admin1CodesASCII.txt and countryInfo.txt, and unzip it into a folder yourself: allCountries.txt takes about 1.5 GB. Choose that folder here. Building takes about a minute and the file is about 130 MB.",
        ),
    );
    let draft_id = egui::Id::unique("settings:placesDumpFolder");
    let mut folder: String = ui.data_mut(|d| d.get_temp::<String>(draft_id)).unwrap_or_default();
    let running = build["state"].as_str() == Some("running");
    let mut start = false;
    row(ui, t, crate::i18n::tr("GeoNames folder"), |ui| {
        if app.services.pick_folder.is_some() {
            let c = ui.add_enabled(!running, egui::Button::new(crate::i18n::tr("Choose…")));
            register(ui, "button:placesChooseFolder", c.rect);
            if c.clicked()
                && let Some(pick) = app.services.pick_folder.as_mut()
                && let Some(d) = pick()
            {
                folder = d;
            }
        }
        crate::text_field::TextField::singleline("field:placesDumpFolder", &mut folder)
            .hint(crate::i18n::tr("Folder with allCountries.txt"))
            .width(260.0)
            .show(ui);
        let b = ui.add_enabled(!running && !folder.trim().is_empty(), egui::Button::new(crate::i18n::tr("Build Places File")));
        register(ui, "button:placesBuild", b.rect);
        start = b.clicked();
    });
    ui.data_mut(|d| d.insert_temp(draft_id, folder.clone()));
    if start && let Err(e) = app.run("map.buildPlaces", json!({"input": folder.trim()})) {
        app.toast(ui.ctx(), e);
    }
    let status = match build["state"].as_str() {
        Some("running") => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            Some(crate::i18n::tr("Building the places file… (progress is in the activity list)").to_string())
        }
        Some("done") if build["current"].as_bool() == Some(false) => Some(
            crate::i18n::tr("The places file built here has since been replaced or removed: the counts of that build no longer apply.").to_string(),
        ),
        Some("done") => Some(
            crate::i18n::tr_format!(
                "Built: {towns} towns and {sights} sights. Choose All places to use it.",
                towns = build["towns"].as_u64().unwrap_or(0),
                sights = build["sights"].as_u64().unwrap_or(0)
            )
            .to_string(),
        ),
        Some("failed") => build["error"].as_str().map(str::to_string),
        _ => None,
    };
    if let Some(s) = status {
        let r = ui.label(RichText::new(s).color(t.text));
        register(ui, "settings:placesBuildStatus", r.rect);
    }
}

/// The ArcGIS API key the Esri layers need. The key typed here is applied with Apply or Return
/// (never while typing), then the field empties: the key is never shown again, only whether one is
/// set. It is kept outside `ui.json` and the library (`map.setEsriKey`).
fn esri_key(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, crate::i18n::tr("Esri map layers"));
    hint(
        ui,
        t,
        crate::i18n::tr(
            "The Esri Streets and Esri Outdoor map styles need your own ArcGIS Location Platform API key. A free account gives a monthly tile allowance; tiles count against your key. Esri's server then sees which places you look at.",
        ),
    );
    let set = app.session.map.esri_key_set();
    row(ui, t, crate::i18n::tr("Status"), |ui| {
        let text = if set { crate::i18n::tr("A key is set") } else { crate::i18n::tr("No key: the Esri styles are not offered") };
        let r = ui.label(RichText::new(text).color(if set { t.text } else { t.text_dim }));
        register(ui, "settings:esriKeyStatus", r.rect);
    });
    // the draft lives in egui's temporary memory only (never saved with the window state)
    let draft_id = egui::Id::unique("settings:esriKeyDraft");
    let mut draft: String = ui.data_mut(|d| d.get_temp::<String>(draft_id)).unwrap_or_default();
    let mut apply = false;
    row(ui, t, crate::i18n::tr("ArcGIS API key"), |ui| {
        let shown = field(
            ui,
            crate::text_field::TextField::singleline("field:esriKey", &mut draft)
                .hint(crate::i18n::tr(if set { "Paste a new key to replace it" } else { "Paste your key" }))
                .width(260.0),
        );
        apply |= matches!(shown.ending, Some(crate::text_field::Ending::Return));
        let b = ui.add_enabled(!draft.trim().is_empty(), egui::Button::new(crate::i18n::tr("Apply")));
        register(ui, "button:esriKeyApply", b.rect);
        apply |= b.clicked();
        let c = ui.add_enabled(set, egui::Button::new(crate::i18n::tr("Remove Key")));
        register(ui, "button:esriKeyClear", c.rect);
        if c.clicked() {
            if let Err(e) = app.run("map.setEsriKey", json!({"key": ""})) {
                app.toast(ui.ctx(), e);
            }
            draft.clear();
        }
    });
    if apply && !draft.trim().is_empty() {
        match app.run("map.setEsriKey", json!({"key": draft.trim()})) {
            Ok(_) => draft.clear(),
            // a key of the wrong shape stays in the field to be corrected; nothing changed
            Err(e) => app.toast(ui.ctx(), e),
        }
    }
    ui.data_mut(|d| d.insert_temp(draft_id, draft));
    row(ui, t, "", |ui| {
        let r = ui.link(crate::i18n::tr("Get a free key at location.arcgis.com"));
        register(ui, "link:arcgisSignUp", r.rect);
        if r.clicked()
            && let Err(e) = crate::links::open(app, ARCGIS_SIGN_UP)
        {
            app.toast(ui.ctx(), e);
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Give the key only the static basemap tiles privilege. It is kept in LightCraft's settings folder (map-keys.json), never in your library, and sent only to Esri's tile server. Choose the style in the Map view's Map Style list.",
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A cache that takes its time to measure (a big one on a slow drive) shows in the activity
    /// stack until its size has landed (CodeRabbit on #4243).
    #[test]
    fn a_slow_measurement_shows_in_the_activity_stack_until_it_lands() {
        let activity = Activity::default();
        let (release, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let job = measure_cache_with(
            Some(std::env::temp_dir()),
            &activity,
            Arc::new(move |_: &std::path::Path| {
                // answers once the test lets it (or after 10 s, so a broken test can't hang)
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(10));
                (7, 3)
            }),
        );
        let shown = |a: &Activity| a.list().iter().any(|t| t.kind == "cache" && t.label == MEASURING_LABEL && !t.cancellable);
        wait_for("the slow measurement never showed in the activity stack", || shown(&activity));
        assert_eq!(*job.lock().unwrap(), None, "still measuring");
        release.send(()).unwrap();
        wait_for("the size never landed", || job.lock().unwrap().is_some());
        assert_eq!(*job.lock().unwrap(), Some((7, 3)));
        wait_for("the row stayed after the size landed", || !shown(&activity));
    }

    /// Without a cache folder there is nothing to walk: no thread, no row.
    #[test]
    fn no_cache_folder_measures_nothing() {
        let activity = Activity::default();
        let job = measure_cache_with(None, &activity, Arc::new(|_: &std::path::Path| (1, 1)));
        assert_eq!(*job.lock().unwrap(), Some((0, 0)));
        assert!(activity.list().is_empty());
    }
}
