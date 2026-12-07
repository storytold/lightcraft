//! Nikon High Efficiency NEF through Adobe DNG Converter in the app (issue #3921): the conversion runs on a worker
//! thread with a row in the activity stack (`dngConvert`, cancellable), and what came of it is applied back here as
//! Reload from Disk is ([`crate::reload`]). The Preview only notice says what is happening: converting, why a
//! conversion failed, or how to get the converter. Agents get the engine's command with `wait: true`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::EngineError;
use lightcraft_engine::cmd::dng_convert;
use serde_json::{Value, json};

use crate::LightcraftApp;

/// The activity stack's label while files are converted.
pub const LABEL: &str = "Converting with Adobe DNG Converter";

/// What the app knows about conversions this session.
#[derive(Debug, Default)]
pub struct DngState {
    /// Photos being converted now.
    pub running: BTreeSet<PhotoId>,
    /// Photos waiting for the conversion running now to finish, converted together after it (one batch at a time: the converter is a heavy
    /// program, and several batches would start [`lightcraft_engine::dng_converter::PARALLEL`] copies each).
    pub queue: Vec<PhotoId>,
    /// Why a photo's last conversion failed.
    pub failed: BTreeMap<PhotoId, String>,
    /// Photos converted automatically once already (opened in Edit with Settings ▸ Performance ▸ Convert … when opened):
    /// a failure isn't retried on every frame.
    pub tried: BTreeSet<PhotoId>,
    /// The library (`Session::library_generation`) that the photo ids above belong to: each library numbers its photos
    /// from 1, so they are forgotten when another library opens ([`DngState::for_library`]).
    library: u64,
    /// The last converter lookup ([`converter`]): the notices and Settings ask on every frame, the file system is
    /// asked again only when the setting changes or after [`LOOKUP_TTL`].
    found: std::sync::Mutex<Option<Found>>,
}

impl DngState {
    /// Forget the photos of another library: `library` is the generation of the library open now. A batch still
    /// running for the other library is not stopped; its result is dropped when it ends.
    fn for_library(&mut self, library: u64) {
        if self.library != library {
            self.library = library;
            self.running.clear();
            self.queue.clear();
            self.failed.clear();
            self.tried.clear();
        }
    }
}

/// A converter lookup: for which setting, when, and what it found.
#[derive(Debug)]
struct Found {
    setting: String,
    at: web_time::Instant,
    path: Option<std::path::PathBuf>,
}

/// How long a converter lookup or the cache usage shown in Settings is reused (an install is noticed this late).
pub const LOOKUP_TTL: web_time::Duration = web_time::Duration::from_secs(2);

/// What the Preview only notice shows for a High Efficiency NEF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Being converted.
    Converting,
    /// Waiting for the conversion running now.
    Queued,
    /// The last conversion failed, and why.
    Failed(String),
    /// The converter is installed: it can be run.
    Ready,
    /// No converter is installed (or none where the setting says).
    NotFound,
}

/// The converter this app's settings point to (Settings ▸ Performance), if it is installed. The app's own settings,
/// not the engine's process-wide copy of them ([`lightcraft_engine::dng_converter::settings`], which the app keeps in
/// step), so what the notice offers and what runs are the same.
pub fn converter(app: &LightcraftApp) -> Option<std::path::PathBuf> {
    use lightcraft_engine::dng_converter as dc;
    let set = app.ui.settings.dng_converter_path.trim();
    let mut found = app.dng.found.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(f) = found.as_ref()
        && f.setting == set
        && f.at.elapsed() < LOOKUP_TTL
    {
        return f.path.clone();
    }
    let path = dc::resolve((!set.is_empty()).then(|| std::path::Path::new(set)), &dc::default_locations(), std::path::Path::is_file);
    *found = Some(Found { setting: set.to_string(), at: web_time::Instant::now(), path: path.clone() });
    path
}

/// Where Settings ▸ Performance keeps the cache usage it shows ([`LOOKUP_TTL`]; dropped after a Delete).
pub fn usage_id() -> egui::Id {
    egui::Id::unique("dng-cache-usage")
}

/// The notice's status for photo `id`; `None` when it isn't a High Efficiency NEF shown from its preview.
pub fn status(app: &LightcraftApp, id: PhotoId) -> Option<Status> {
    let p = app.session.catalog.photo(id)?;
    if !dng_convert::is_candidate(p) {
        return None;
    }
    // (entries made in another library are about other photos)
    let here = app.dng.library == app.session.library_generation();
    Some(if here && app.dng.running.contains(&id) {
        Status::Converting
    } else if here && app.dng.queue.contains(&id) {
        Status::Queued
    } else if let Some(e) = app.dng.failed.get(&id).filter(|_| here) {
        Status::Failed(e.clone())
    } else if converter(app).is_some() {
        Status::Ready
    } else {
        Status::NotFound
    })
}

/// Start converting photo `id`, open in Edit, when the user turned automatic conversion on (once a session; a
/// photo merely selected in the grid isn't converted, also not with the Edit panel open beside the grid).
pub fn auto_convert(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) {
    app.dng.for_library(app.session.library_generation());
    if !app.ui.settings.dng_converter_auto || app.dng.tried.contains(&id) {
        return;
    }
    // (the Edit panel can be open beside the grid: a photo selected there isn't opened)
    if matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid) {
        return;
    }
    if !matches!(status(app, id), Some(Status::Ready)) {
        return;
    }
    app.dng.tried.insert(id);
    convert(app, ctx, id);
}

/// Convert photo `id` now, or after the conversion running now; says so when it can't start.
pub fn convert(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) {
    app.dng.for_library(app.session.library_generation());
    if app.dng.running.contains(&id) || app.dng.queue.contains(&id) {
        return;
    }
    if !app.dng.running.is_empty() {
        enqueue(app, id);
        return;
    }
    start_batch(app, ctx, &[id]);
}

/// The notice's Convert button on photo `id`: when `id` is one of several selected photos, every selected High
/// Efficiency NEF that can be converted (not converted, converting or waiting already) is converted with it, in one
/// batch (after the batch running now, if one runs), so a whole shoot converts with one click; otherwise [`convert`]
/// for `id` alone.
pub fn convert_selection(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) {
    app.dng.for_library(app.session.library_generation());
    let ids = selection_to_convert(app, id);
    if ids.len() <= 1 {
        return convert(app, ctx, id);
    }
    if !app.dng.running.is_empty() {
        for i in ids {
            enqueue(app, i);
        }
        return;
    }
    start_batch(app, ctx, &ids);
}

/// The photos the notice's Convert on photo `id` converts with it: the selected High Efficiency NEFs that can be
/// converted, when `id` is selected (empty otherwise).
fn selection_to_convert(app: &LightcraftApp, id: PhotoId) -> Vec<PhotoId> {
    let selected = app.session.selected();
    if !selected.contains(&id) {
        return Vec::new();
    }
    selected.into_iter().filter(|s| matches!(status(app, *s), Some(Status::Ready | Status::Failed(_)))).collect()
}

/// How many photos the notice's Convert on photo `id` converts ([`convert_selection`]): at least 1. Counted only when
/// its status (`shown`) shows the button, as it runs every frame.
pub fn convert_count(app: &LightcraftApp, id: PhotoId, shown: Option<&Status>) -> usize {
    if !matches!(shown, Some(Status::Ready | Status::Failed(_))) {
        return 1;
    }
    selection_to_convert(app, id).len().max(1)
}

/// Photo `id` waits for the batch running now; [`start_queued`] converts every waiting photo in one batch after it.
fn enqueue(app: &mut LightcraftApp, id: PhotoId) {
    if !app.dng.queue.contains(&id) {
        app.dng.failed.remove(&id);
        app.dng.queue.push(id);
    }
}

/// Start one background batch for `ids` (nothing runs now); says so when it can't start. When none of them can be
/// converted, the engine answers why.
fn start_batch(app: &mut LightcraftApp, ctx: &egui::Context, ids: &[PhotoId]) {
    let ids: Vec<u64> = ids.iter().map(|i| i.0).collect();
    match command(app, &json!({ "ids": ids })) {
        Some(Err(e)) => app.toast_error(ctx, e),
        None => {
            // nothing to convert here: the engine says why
            if let Err(e) = app.run("photo.convertHighEfficiency", json!({"ids": ids, "wait": true})) {
                app.toast_error(ctx, e);
            }
        }
        Some(Ok(_)) => {}
    }
}

/// Once nothing runs, every waiting photo that still needs converting, in one batch.
fn start_queued(app: &mut LightcraftApp, ctx: &egui::Context) {
    if !app.dng.running.is_empty() || app.dng.queue.is_empty() {
        return;
    }
    let ids: Vec<PhotoId> = std::mem::take(&mut app.dng.queue)
        .into_iter()
        .filter(|id| app.session.catalog.photo(*id).is_some_and(|p| dng_convert::is_candidate(p)))
        .collect();
    if !ids.is_empty() {
        start_batch(app, ctx, &ids);
    }
}

/// `photo.convertHighEfficiency` from the app: start converting the targeted High Efficiency NEFs in the background →
/// `{background: true, count}`. `None` hands the command to the engine: with `wait: true`, or when nothing targeted
/// can be converted (it then answers with the reason).
pub fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    app.dng.for_library(app.session.library_generation());
    let planned = match dng_convert::plan(&mut app.session, p) {
        Ok(planned) => planned,
        Err(EngineError::BadParams { cmd, msg }) if cmd.is_empty() => {
            return Some(Err(EngineError::BadParams { cmd: "photo.convertHighEfficiency".into(), msg }.to_string()));
        }
        Err(e) => return Some(Err(e.to_string())),
    };
    if planned.is_empty() {
        return None;
    }
    // (photos already converting in the background are not handed to the engine, which would convert them again on
    // this thread or report them as failed)
    let planned: Vec<_> = planned.into_iter().filter(|p| !app.dng.running.contains(&p.item.id)).collect();
    if planned.is_empty() {
        return Some(Ok(json!({"background": true, "count": 0})));
    }
    // (one batch at a time: a command while one runs, from the Photo menu or an agent, waits for it)
    if !app.dng.running.is_empty() {
        for p in &planned {
            enqueue(app, p.item.id);
        }
        return Some(Ok(json!({"background": true, "count": planned.len(), "queued": true})));
    }
    let converter = match converter(app) {
        Some(c) => c,
        None => {
            return Some(Err(dng_convert::converter_or_err()
                .err()
                .map_or_else(|| "Adobe DNG Converter was not found".to_string(), |e| e.to_string())));
        }
    };
    let count = planned.len();
    let ids: Vec<PhotoId> = planned.iter().map(|p| p.item.id).collect();
    for id in &ids {
        app.dng.running.insert(*id);
        app.dng.failed.remove(id);
        app.dng.queue.retain(|q| q != id);
    }
    let library = app.session.library_generation();
    let probe = lightcraft_engine::cmd::reload::file_probe(&app.session);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopped = cancel.clone();
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = planned.len() as u64;
        task.progress(0, total);
        let outcome = dng_convert::run(&converter, probe.as_ref(), &planned, &flag, &|done| task.progress(done as u64, total));
        (planned, outcome)
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, (planned, outcome): (Vec<dng_convert::Planned>, dng_convert::Outcome)| {
        // (another library is open: its state no longer holds these photos, and their ids may be its own photos')
        if app.session.library_generation() != library {
            app.dng.for_library(app.session.library_generation());
            return;
        }
        for p in &planned {
            app.dng.running.remove(&p.item.id);
        }
        for (p, r) in planned.iter().zip(&outcome.converted) {
            if let Err(e) = r {
                app.dng.failed.insert(p.item.id, e.clone());
            }
        }
        let r = app.session.execute_fn("photo.convertHighEfficiency", |s| dng_convert::apply(s, planned, outcome));
        match r {
            Err(e) => app.toast_error(ctx, e.to_string()),
            Ok(v) => {
                // (also the photos converted but not developed from their DNG after the re-read: their notice says why)
                for f in v["failed"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(e)) = (f["id"].as_u64(), f["error"].as_str()) {
                        app.dng.failed.entry(PhotoId(id)).or_insert_with(|| e.to_string());
                    }
                }
                let converted = v["converted"].as_array().map_or(0, Vec::len);
                let failed = v["failed"].as_array().map_or(0, Vec::len);
                let message = match (converted, failed) {
                    (0, _) => crate::i18n::tr("Adobe DNG Converter could not convert this raw: it still shows its embedded preview").to_string(),
                    (1, 0) => crate::i18n::tr("This raw is now developed from its raw data").to_string(),
                    (n, 0) => crate::i18n::tr_format!("{n} raws can now be developed from their raw data", n = n),
                    (n, f) => crate::i18n::tr_format!("{n} raws converted, {f} failed", n = n, f = f),
                };
                // (a batch the user stopped needs no error: its photos say so in their notice)
                if converted == 0 {
                    if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        app.toast_error(ctx, message);
                    }
                } else {
                    app.toast(ctx, message);
                }
            }
        }
        // (a stopped batch stops what waits for it too)
        if stopped.load(std::sync::atomic::Ordering::Relaxed) {
            app.dng.queue.clear();
        }
        start_queued(app, ctx);
    };
    let label = crate::i18n::tr(LABEL).to_string();
    if let Err(e) = crate::tasks::spawn_tracked(app, &label, "dngConvert", cancel, work, done) {
        for id in ids {
            app.dng.running.remove(&id);
        }
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "count": count})))
}

/// Settings ▸ Performance ▸ Converted DNGs ▸ Delete: the converted DNGs are deleted, and this library's photos that developed from them are
/// read again in the background (Reload from Disk), so they show their embedded preview.
pub fn clear_cache(app: &mut LightcraftApp, ctx: &egui::Context) {
    let r = app.run("library.clearDngCache", json!({"reload": false}));
    ctx.data_mut(|d| d.remove::<(f64, (usize, u64))>(usage_id()));
    match r {
        Err(e) => app.toast_error(ctx, e),
        Ok(r) => {
            let failed = r["failedFiles"].as_u64().unwrap_or(0);
            if failed > 0 {
                app.toast_error(ctx, crate::i18n::tr_format!("{n} converted DNGs could not be deleted (see the log)", n = failed));
            }
            let ids = r["converted"].clone();
            if ids.as_array().is_some_and(|a| !a.is_empty())
                && let Err(e) = app.run("photo.reload", json!({"ids": ids}))
            {
                app.toast_error(ctx, e);
            }
        }
    }
}

#[cfg(test)]
mod tests;
