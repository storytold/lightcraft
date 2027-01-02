//! AI denoise in the interface: the method and progress under Detail, the defaults and models in Settings,
//! and the per-frame pump that keeps the engine's background work going.
//!
//! The Amount slider is an ordinary develop control (`enhance.denoise`); everything here is about the cleaned picture the
//! slider mixes in. It is cached data made in the background for the photos being looked at, and never a file in the
//! library. A model is fetched only when the user presses Download and accepts its terms.

use crate::i18n::{tr, tr_format};
use craft::theme::TypeRole;
use egui::RichText;
use lightcraft_catalog::PhotoId;
use lightcraft_engine::denoise::PhotoState;
use serde_json::{Value, json};

use super::settings::{check, choices, heading, hint};
use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::register;

/// How long a read of the model list is reused (it is a few small files, but not for every frame).
const REFRESH_SECS: f64 = 1.5;
/// Cache limits offered (GB).
const CACHE_LIMITS: [u32; 6] = [5, 10, 20, 50, 100, 250];
/// The task that checks the file picked with Install from file….
const CHECK_LABEL: &str = "Checking denoise model";

/// What the interface keeps between frames.
#[derive(Default)]
pub struct Ui {
    next_pump: f64,
    generation: u64,
    active: bool,
    /// (tiles done, tiles in all) of the photo being made.
    running: Option<(u64, u64)>,
    queued: u64,
    /// Bumped when a model is installed, removed or chosen, so Settings re-reads the list at once.
    pub epoch: u64,
    /// Models the user pressed Download for that have not been installed yet.
    dl_watch: Vec<String>,
    list: Option<(u64, f64, Value)>,
    /// The active photo's methods, invalidated by edits and model changes.
    photo_info: Option<(PhotoId, u64, u64, f64, Value)>,
    /// Why the last file picked with Install from file… was refused, shown under the button.
    rejected: Option<String>,
    /// Holds the next check of a picked file until this answers or its sender is dropped.
    #[cfg(test)]
    pub(crate) hold_check: Option<std::sync::mpsc::Receiver<()>>,
}

/// Called every frame: keeps the engine's denoise work going and asks for a redraw when a photo's picture appears (the
/// loupe and the thumbnails then render from it) or while one is being made (the progress).
/// `pump_background` plus the UI-input half, for hosts/tests that have no phase split (the app's
/// own `logic` and `ui_pass` keep them apart so a hidden tick never paces work from stale input).
pub fn pump(app: &mut LightcraftApp, ctx: &egui::Context) {
    let now = app.tick_now();
    pump_ui_input(app, ctx, now);
    pump_background(app, ctx, now);
}

/// The input-reading half: fresh pointer/key activity and its timestamp. UI phase only.
pub fn pump_ui_input(app: &mut LightcraftApp, ctx: &egui::Context, now: f64) {
    let (working, moving) = ctx.input(|i| {
        let keys = i.events.iter().any(|e| matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::MouseWheel { .. }));
        (i.pointer.any_down() || keys, i.pointer.is_moving())
    });
    if working {
        app.caches.last_input = now;
    }
    if moving || working {
        app.caches.last_move = now;
    }
}

/// Worker results and pacing on monotonic deadlines; safe in `logic`, including while hidden.
pub fn pump_background(app: &mut LightcraftApp, ctx: &egui::Context, now: f64) {
    watch_downloads(app, ctx);
    if now < app.caches.denoise.next_pump {
        return;
    }
    let watching = matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if tab == "denoise");
    let pace = window_pace(app, ctx, now, watching);
    let Ok(v) = app.session.execute("denoise.pump", &json!({"pace": pace})) else { return };
    let c = &mut app.caches.denoise;
    let generation = v["generation"].as_u64().unwrap_or(0);
    if generation != c.generation {
        c.generation = generation;
        ctx.request_repaint();
    }
    c.active = v["active"] == true;
    c.queued = v["queued"].as_u64().unwrap_or(0);
    c.running = v["running"].is_object().then(|| (v["running"]["done"].as_u64().unwrap_or(0), v["running"]["total"].as_u64().unwrap_or(0)));
    let busy = c.running.is_some() || c.queued > 0;
    c.next_pump = now
        + if busy {
            0.1
        } else if c.active {
            0.5
        } else {
            1.0
        };
    // frames are drawn only when something asks for one: while a photo is being made, ask again for its progress
    if busy {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// How long until the next pump is due, kept within the pump's own paces (one that is due now is
/// looked at again at the busy pace, not at once).
pub(crate) fn next_pump_in(app: &LightcraftApp, now: f64) -> std::time::Duration {
    let idle = std::time::Duration::from_secs(1);
    std::time::Duration::try_from_secs_f64((app.caches.denoise.next_pump - now).clamp(0.1, 1.0)).unwrap_or(idle)
}

/// The engine's model list, re-read at most every [`REFRESH_SECS`], or at once after an action changed it.
fn models(app: &mut LightcraftApp, _ctx: &egui::Context) -> Value {
    let now = app.tick_now();
    let epoch = app.caches.denoise.epoch;
    if let Some((e, at, v)) = &app.caches.denoise.list
        && *e == epoch
        && now - at < REFRESH_SECS
    {
        return v.clone();
    }
    let v = app.run("denoise.models.list", json!({})).unwrap_or(Value::Null);
    app.caches.denoise.list = Some((epoch, now, v.clone()));
    v
}

/// Follows the downloads the user started: keeps redrawing while one runs (the progress bar), and says so when a
/// model has been installed and set as the default (the engine does all of that by itself).
fn watch_downloads(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.caches.denoise.dl_watch.is_empty() {
        return;
    }
    let Ok(v) = app.session.execute("denoise.models.downloads", &json!({})) else {
        app.caches.denoise.dl_watch.clear();
        return;
    };
    let rows: Vec<Value> = v["downloads"].as_array().cloned().unwrap_or_default();
    let (mut keep, mut installed) = (Vec::new(), Vec::new());
    for id in std::mem::take(&mut app.caches.denoise.dl_watch) {
        match rows.iter().find(|r| r["id"] == id.as_str()).and_then(|r| r["state"].as_str()) {
            Some("running" | "done" | "installing") => keep.push(id),
            Some("installed") => installed.push(id),
            _ => {}
        }
    }
    app.caches.denoise.dl_watch = keep;
    for id in installed {
        let _ = app.session.execute("denoise.models.downloadCancel", &json!({"id": id}));
        app.caches.denoise.epoch += 1;
        let text = tr("The denoise model is installed. Choose a method for an individual photo under Detail.");
        app.ui.status = text.into();
        app.toast(ctx, text);
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(120));
}

/// Per-photo AI Denoise switch.
pub fn detail_toggle(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, on: bool, applicable: bool) {
    use craft::behavior::Proposal;
    use craft::ui::choice::Checkbox;
    use craft::ui::contract::{Bind, Props as _, Show as _, Sizing};
    egui::Frame::NONE.inner_margin(crate::widgets::panel_row(ui)).show(ui, |ui| {
        let checkbox =
            || Checkbox::new(Bind::given(on)).id_salt(("denoise:enabled", id)).label(crate::i18n::tr("AI Denoise")).sizing(Sizing::FillWidth);
        if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
            // Speculation receives real measured geometry without a live owner or proposal.
            let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
            let size = checkbox().measure_in(&child, Proposal::Ideal);
            ui.allocate_space(size);
            return;
        }
        let shown = ui.add_enabled_ui(applicable, |ui| checkbox().show(ui)).inner;
        crate::widgets::register_response("denoise:enabled", shown.response.interact_rect, &shown.response);
        if let Some(enabled) = shown.events.committed().copied().filter(|enabled| applicable && ui.is_enabled() && *enabled != on) {
            let _ = app.run("denoise.toggle", json!({"id":id.0,"enabled":enabled}));
        }
    });
}

fn photo_info(app: &mut LightcraftApp, id: PhotoId) -> Value {
    let now = app.tick_now();
    let (revision, epoch) = (app.session.catalog.revision, app.caches.denoise.epoch);
    if let Some((photo, rev, e, at, info)) = &app.caches.denoise.photo_info
        && *photo == id
        && *rev == revision
        && *e == epoch
        && now - at < REFRESH_SECS
    {
        return info.clone();
    }
    let info = app.session.execute("denoise.photo.info", &json!({"id": id.0})).unwrap_or(Value::Null);
    app.caches.denoise.photo_info = Some((id, revision, epoch, now, info.clone()));
    info
}

fn method_name(model: &Value, id: &str) -> String {
    if id == "builtin" {
        return tr("Built-in").into();
    }
    let name = model["name"].as_str().filter(|name| !name.trim().is_empty()).unwrap_or(id);
    match model["version"].as_str().filter(|version| !version.is_empty()) {
        Some(version) => tr_format!("{name} ({version})", name = name, version = version),
        None => name.to_string(),
    }
}

/// The chosen method is an edit for this photo, including while AI Denoise is off.
/// Returns whether to show the rendering status below the Amount slider.
pub fn detail_model(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) -> bool {
    let info = photo_info(app, id);
    let model = &info["model"];
    let Some(current) = model["id"].as_str() else { return true };
    let available = model["available"] == true;
    let label = tr("Denoise Method");
    let t = Tokens::get(ui.ctx());
    // The AI Denoise check box above already leaves gap.row, so this row only adds its own below.
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.row)).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(label).color(t.text_label)).wrap());
        use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
        use craft::ui::pickers::Select;

        let methods: Vec<_> = info["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["id"].as_str().map(|method| Entry::new(Some(method.to_owned()), method_name(row, method))))
            .collect();
        // If a saved version is unavailable, the installed replacement may have the same model ID.
        // It must be an unselected, commit-capable choice, not the current entry.
        let selected = available.then(|| current.to_owned());
        let owner = ui.make_persistent_id(("denoise-photo-model", id.0));
        let mut select = Select::new(label, Bind::given(selected.clone()), &methods).id(owner);
        if !available {
            select = select.unlisted_label(tr_format!("{name} (unavailable)", name = method_name(model, current)));
        }
        let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width().max(1.0), 24.0));
        let (shown, record) = craft::ui::runtime::inspect::record(ui, owner.with("method-options"), |ui| select.show_at(ui, rect));
        let live = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        if live {
            crate::widgets::register_response("denoise:method", shown.response.rect, &shown.response);
            if let Some(record) = record {
                register_method_options(ui.ctx(), owner, &methods, &record);
            }
        }
        if let Some(method) = shown.events.committed().filter(|next| live && ui.is_enabled() && **next != selected).and_then(|next| next.as_ref()) {
            if let Err(e) = app.run("denoise.photo.model", json!({"id": id.0, "model": method})) {
                app.toast_error(ui.ctx(), sentence(&e));
            }
            app.caches.denoise.photo_info = None;
            ui.ctx().request_repaint();
        }
        if !available {
            let warning = ui.add(
                egui::Label::new(
                    RichText::new(tr("The saved method is unavailable. Choose an installed method or reinstall the saved model."))
                        .color(t.text_label),
                )
                .wrap(),
            );
            ui.ctx().accesskit_node_builder(warning.id, |node| node.set_live(egui::accesskit::Live::Polite));
        }
    });
    available
}

/// Select does not expose its list rows in `EditResponse`. Read the mounted rows from this pass,
/// keyed by the pinned Select's entry index, so duplicate labels and clipped rows cannot alias.
fn register_method_options(
    ctx: &egui::Context,
    owner: egui::Id,
    methods: &[craft::ui::contract::Entry<Option<String>>],
    record: &craft::ui::runtime::inspect::Recorded,
) {
    use craft::ui::runtime::{memory::sub, overlay};
    use std::hash::{DefaultHasher, Hash, Hasher};
    let popup = sub(owner, ("popup", "list"));
    let list = owner.with("options");
    let Some(list_response) = ctx
        .read_response(list)
        .filter(|response| overlay::entry(ctx, popup).is_some_and(|entry| !entry.exiting) && crate::widgets::on_live_layer(response))
    else {
        return;
    };
    let mounted: egui::IdMap<_> = record
        .elements
        .iter()
        .enumerate()
        .filter(|(_, row)| row.component == "ListRow" && row.part.is_none())
        .map(|(index, row)| (row.id, index))
        .collect();
    for (index, method) in methods.iter().enumerate() {
        let mut hash = DefaultHasher::new();
        index.hash(&mut hash);
        let row = sub(list, ("key", hash.finish()));
        if let (Some(Some(method)), Some(&mounted)) = (method.value(), mounted.get(&row))
            && let Some(rect) = record.rect_in(ctx, mounted, list_response.layer_id)
        {
            // Select handles rows in the list's arena; they have no standalone egui response.
            // Alias the recorded row in that arena and clip it to the actual live list.
            let mut response = list_response.clone();
            response.id = row;
            response.rect = rect;
            response.interact_rect = rect.intersect(list_response.interact_rect);
            if response.interact_rect.is_positive() {
                crate::widgets::register_response(format!("denoise:method:{method}"), rect, &response);
            }
        }
    }
}

/// The bar under the Denoise slider while a photo's picture is made: at most 240 px wide, and
/// sweeping while the number of tiles is not known yet. The percentage is `progress::percent`, as the
/// bar's accessible value is: 100 % only once done.
pub(crate) fn detail_bar(ui: &mut egui::Ui, done: u64, total: u64) -> egui::Response {
    let fraction = crate::progress::fraction_of(done, total);
    let text = match fraction {
        Some(f) => tr_format!("Denoising… {}%", crate::progress::percent(f)),
        None => tr("Starting…").to_string(),
    };
    crate::progress::Progress::new(fraction).label(text).width(ui.available_width().min(240.0)).widget("denoise:progress").show(ui)
}

/// The bar in Settings, AI Denoise: 380 px wide however wide the tab is.
pub(crate) fn settings_bar(ui: &mut egui::Ui, done: u64, total: u64, text: String) -> egui::Response {
    crate::progress::Progress::new(crate::progress::fraction_of(done, total)).label(text).width(380.0).widget("denoise:settingsProgress").show(ui)
}

/// The line under the Denoise slider for the photo `id`, whose Amount is `amount`.
pub fn detail_status(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, amount: f64) {
    let t = Tokens::get(ui.ctx());
    let state = app.session.denoise_photo_state(id);
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let pad = crate::widgets::panel_margin(0.0, gap.row);
    let note = |ui: &mut egui::Ui, text: &str, color: egui::Color32| {
        ui.add(egui::Label::new(RichText::new(crate::i18n::tr(text)).font(Tokens::role(ui, craft::theme::TypeRole::Caption)).color(color)).wrap());
    };
    match state {
        PhotoState::NotApplicable | PhotoState::Ready => {}
        PhotoState::Idle => {
            if amount > 0.0 && app.session.denoise_auto() {
                // the pump has not met this photo yet: let it come round soon instead of waiting out its pause
                let now = app.tick_now();
                app.caches.denoise.next_pump = app.caches.denoise.next_pump.min(now + 0.05);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
                egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        crate::progress::spinner(ui, 12.0);
                        note(ui, "Waiting to start…", t.text_dim);
                    })
                });
            } else if amount > 0.0 {
                egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                    note(ui, "Not denoised yet. Automatic denoising is off (Settings, AI Denoise).", t.text_dim);
                    ui.add_space(gap.row);
                    let r = ui.small_button(crate::i18n::tr("Denoise now"));
                    register(ui, "denoise:make", r.rect);
                    if r.clicked() {
                        let _ = app.run("denoise.queue", json!({"ids": [id.0]}));
                    }
                });
            }
        }
        PhotoState::Queued { ahead } => {
            egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                let text = if ahead == 0 {
                    tr("Next up for AI Denoise…").to_string()
                } else {
                    tr_format!("In line for AI Denoise ({ahead} ahead)…", ahead = ahead)
                };
                note(ui, &text, t.text_dim);
            });
        }
        PhotoState::Running { done, total } => {
            egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                detail_bar(ui, done as u64, total as u64);
            });
        }
        PhotoState::Failed { why, unsupported } => {
            egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                let color = if unsupported { t.text_dim } else { t.caution };
                note(ui, &sentence(&why), color);
                if !unsupported {
                    ui.add_space(gap.row);
                    let r = ui.small_button(crate::i18n::tr("Try again"));
                    register(ui, "denoise:retry", r.rect);
                    if r.clicked() {
                        let _ = app.run("denoise.queue", json!({"ids": [id.0], "retry": true}));
                    }
                }
            });
        }
    }
}

/// Checks the model file at `path` on a worker thread (it may hash the whole file), then [`model_checked`].
fn check_model(app: &mut LightcraftApp, path: String) {
    app.caches.denoise.rejected = None;
    let job = app.session.denoise_inspect_job(path);
    let library = app.session.library_generation();
    #[cfg(test)]
    let hold = app.caches.denoise.hold_check.take();
    let work = move || {
        #[cfg(test)]
        let _ = hold.map(|hold| hold.recv());
        lightcraft_engine::guard::catch(CHECK_LABEL, job).and_then(|r| r.map_err(|e| plain(&e)))
    };
    let started = crate::tasks::spawn(app, CHECK_LABEL, Some("modelCheck"), work, move |app, ctx, checked| model_checked(app, ctx, library, checked));
    if let Err(e) = started {
        app.caches.denoise.rejected = Some(e);
    }
}

/// The picked file's terms open only where the user still waits for them: Settings ▸ AI Denoise, in the `library` the
/// file was picked in. Anywhere else a toast says how the check ended.
fn model_checked(app: &mut LightcraftApp, ctx: &egui::Context, library: u64, checked: Result<Value, String>) {
    let waiting =
        matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if tab == "denoise") && app.session.library_generation() == library;
    match checked {
        Ok(mut info) if waiting => {
            // the model list stayed usable during the check: a model removed or installed meanwhile changes what the
            // installer will do, so ask it the way it asks
            if let Some(id) = info["model"]["id"].as_str().map(str::to_owned) {
                app.caches.denoise.epoch += 1;
                info["alreadyInstalled"] = json!(app.session.denoise_model_present(&id));
            }
            app.ui.dialog = Some(crate::state::Dialog::DenoiseModel { info, accepted: false });
        }
        Ok(_) => app.toast(ctx, tr("The model file is checked but not installed. To install it, choose it again in Settings → AI Denoise.")),
        Err(why) => {
            if !waiting {
                app.toast_error(ctx, sentence(tr(&why)));
            }
            // under the button of the library the file was picked in only
            if app.session.library_generation() == library {
                app.caches.denoise.rejected = Some(why);
            }
        }
    }
}

/// Install from file…, and what became of the file picked with it: being checked, or why it was refused.
fn install_from_file(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, runtime: bool, installing: bool) {
    let can_install = runtime && app.services.pick_denoise_model.is_some();
    let checking = app.tasks.is_running(CHECK_LABEL);
    if install_button(ui, can_install, installing || checking)
        && let Some(path) = app.services.pick_denoise_model.as_mut().and_then(|f| f(true).into_iter().next())
    {
        check_model(app, path);
    }
    // both appear on their own, away from the focus
    let note = if checking { Some("Checking…") } else { app.caches.denoise.rejected.as_deref() };
    if let Some(note) = note {
        let line = ui.label(RichText::new(tr(note)).font(Tokens::role(ui, TypeRole::Caption)).color(t.text_dim));
        ui.ctx().accesskit_node_builder(line.id, |node| node.set_live(egui::accesskit::Live::Polite));
    }
}

/// The Settings ▸ Denoise tab.
pub fn settings_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let list = models(app, ui.ctx());
    heading(ui, t, "AI Denoise");
    if list["dir"].is_null() {
        hint(ui, t, "This version can't store your own denoise models. Use the desktop app for that.");
        return;
    }
    hint(
        ui,
        t,
        "Cleans noise out of raw photos before the picture is built: the AI Denoise Amount slider under Detail sets how much of it you see. \
         Your files are never changed and no extra files are made in your library: the cleaned picture is cached data that is made again when needed.",
    );
    let runtime = list["runtime"].as_bool() == Some(true);
    hint(ui, t, "The default applies when a photo is first denoised. Photos with a saved method keep it.");
    if list["model"].is_null() {
        hint(ui, t, "Default for new denoising: the built-in denoiser.");
    }
    if !runtime {
        hint(ui, t, "This build cannot run your own denoise models.");
    }
    let all: Vec<Value> = list["models"].as_array().cloned().unwrap_or_default();
    let pending: Vec<Value> = list["pendingRemovals"].as_array().cloned().unwrap_or_default();
    let downloads = app
        .session
        .execute("denoise.models.downloads", &json!({}))
        .map(|v| v["downloads"].as_array().cloned().unwrap_or_default())
        .unwrap_or_default();
    heading(ui, t, "Your own model (optional)");
    let installing = downloads.iter().any(|d| d["id"] == "local-install" && d["state"].as_str() == Some("installing"));
    install_from_file(app, ui, t, runtime, installing);
    manifest_help(ui, t);
    if all.is_empty() && pending.is_empty() {
        hint(
            ui,
            t,
            "To use a model of your own instead of the built-in denoiser, install an ONNX file with denoise-model.json beside it. This build offers no model downloads.",
        );
    }
    if let Some(job) = downloads.iter().find(|d| d["id"] == "local-install") {
        match job["state"].as_str() {
            Some("installing") => hint(ui, t, "Checking and installing the model…"),
            Some("failed") => hint(ui, t, job["error"].as_str().unwrap_or("Model installation failed")),
            _ => {}
        }
    }
    for p in &pending {
        pending_removal_row(app, ui, t, p);
    }
    for m in &all {
        let dl = downloads.iter().find(|d| d["id"] == m["id"]);
        model_row(app, ui, t, m, dl, runtime);
    }
    hint(
        ui,
        t,
        "Works on raw files from cameras with a standard (Bayer) sensor. The built-in denoiser also works on Fujifilm X-Trans raw files. Other files keep their normal noise reduction.",
    );
    work_section(app, ui, t, &list);
}

const MANIFEST_EXAMPLE: &str = r#"{
  "id": "my-bayer-model",
  "name": "My Bayer model",
  "version": "1",
  "domain": "bayerToRgb",
  "tile": 512,
  "overlap": 64,
  "gain": { "kind": "none" }
}"#;

#[cfg(test)]
mod manifest_help_tests {
    #[test]
    fn copied_example_is_accepted_by_the_model_manifest_parser() {
        let model = lightcraft_denoise::manifest::parse(super::MANIFEST_EXAMPLE.as_bytes()).unwrap();
        assert_eq!(model.tile, 512);
        assert_eq!(model.overlap, 64);
    }
}

fn manifest_help(ui: &mut egui::Ui, t: &Tokens) {
    let help = egui::CollapsingHeader::new(tr("Model manifest help")).id_salt("denoiseManifestHelp").show(ui, |ui| {
        hint(ui, t, "Save denoise-model.json beside the ONNX file. This example describes the format; tile, overlap and gain must match your model. A manifest cannot make an incompatible ONNX model compatible.");
        hint(ui, t, "Required: id, name, version, domain, tile, overlap and gain. Use a unique id of 1–64 lowercase letters, digits, dots, underscores or hyphens, starting with a letter or digit. Do not use builtin. name allows 1–80 characters; version allows 1–40.");
        hint(ui, t, "domain must be bayerToRgb: packed Bayer input, RGB output. tile is the model's input size in packed cells: a multiple of 16 from 64 to 2048. overlap must be even, at least 16 and less than half of tile.");
        hint(ui, t, "gain uses kind: none when output and input have the same scale. For matchMean, supply nominal (0.000001–1000000000000) and max_deviation (0–0.5). These values describe the model, not the desired denoising strength.");
        hint(ui, t, "Optional: licence, source, sha256, sizeBytes and provenance. source must be an HTTPS address; sha256 is 64 lowercase hexadecimal digits; sizeBytes is the ONNX file size, up to 2 GiB. The JSON file may be at most 64 KiB.");
        ui.label(RichText::new(MANIFEST_EXAMPLE).monospace());
        if crate::button::Button::new("Copy JSON example").widget("denoise:copyManifestExample").show(ui).clicked() {
            ui.ctx().copy_text(MANIFEST_EXAMPLE.to_owned());
        }
    });
    register(ui, "denoise:manifestHelp", help.header_response.rect);
}

/// What the cache holds, its limit, and what is being made.
fn work_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, list: &Value) {
    let status = app.session.execute("denoise.status", &json!({})).unwrap_or(Value::Null);
    if status["enabled"] != true {
        return;
    }
    speed_section(app, ui, t, list, &status);
    photos_section(app, ui, t, list, &status);
    cache_section(app, ui, t, list, &status);
}

/// Where the work runs.
fn speed_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, list: &Value, status: &Value) {
    heading(ui, t, "Speed");
    let current = list["runOn"].as_str().unwrap_or("auto").to_string();
    let mut run_on = current.as_str();
    let options = [("auto", "Automatic"), ("gpu", "Graphics card"), ("cpu", "Processor")];
    if ui.horizontal(|ui| choices(ui, "denoiseRunOn", &options, &mut run_on)).inner {
        let _ = app.run("denoise.settings", json!({"runOn": run_on}));
        app.caches.denoise.epoch += 1;
    }
    hint(
        ui,
        t,
        "For photos that can use the graphics card, Automatic times the graphics card and processor at setup and uses whichever is faster. X-Trans denoising always uses the processor.",
    );
    hint(ui, t, &device_line(&status["device"], run_on));
    if run_on != "cpu" && status["device"]["retry"] == true {
        use craft::behavior::Proposal;
        use craft::ui::contract::{Props as _, Show as _};
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let interactive = real && ui.is_enabled();
        let clicked = {
            let owner = egui::Id::unique(("denoise-work-retry", list["dir"].as_str(), app.session.library.as_ref().map(|library| &library.dir)));
            let control =
                || craft::ui::buttons::Button::new(crate::i18n::tr("Try the graphics card again").to_owned()).id(owner).enabled(interactive);
            if !real {
                let measure = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
                let size = control().measure_in(&measure, Proposal::Width(ui.available_width()));
                ui.allocate_space(size);
                false
            } else {
                let shown = control().show(ui);
                crate::widgets::register_response("denoise:retryGpu", shown.response.interact_rect, &shown.response);
                interactive && shown.clicked()
            }
        };
        if clicked {
            // choosing where it runs, even the same again, forgets the failed set-up
            let _ = app.run("denoise.settings", json!({"runOn": run_on}));
            app.caches.denoise.epoch += 1;
        }
    }
}

/// Whether photos are made as they are looked at, and the progress of what is being made.
fn photos_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, list: &Value, status: &Value) {
    heading(ui, t, "Photos");
    let mut auto = list["auto"].as_bool().unwrap_or(true);
    if check(ui, "settings.denoiseAuto", &mut auto, "Denoise photos automatically when I view them") {
        let _ = app.run("denoise.settings", json!({"auto": auto}));
        app.caches.denoise.epoch += 1;
    }
    hint(ui, t, "Applies to photos with AI Denoise above 0. Exports of those photos are always denoised, even when this is off.");
    let (running, queued) = (app.caches.denoise.running, app.caches.denoise.queued);
    progress_line(app, ui, t, status, running, queued);
    photos_queue_actions(ui, running, queued, |command, params| {
        let _ = app.run(command, params);
    });
}

/// Photos actions share their production rendering with command-recording tests; the callback
/// is synchronous command dispatch, never a background pump or inference entry point here.
fn photos_queue_actions(ui: &mut egui::Ui, running: Option<(u64, u64)>, queued: u64, mut run: impl FnMut(&str, Value)) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};

    ui.horizontal(|ui| {
        // Measurement must neither publish automation targets nor dispatch commands.
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let queue = Button::new(tr("Denoise all photos with AI Denoise above 0")).id_salt("denoise:queueAll").show(ui);
        if real {
            crate::widgets::register_response("denoise:queueAll", queue.response.rect, &queue.response);
        }
        if real && queue.clicked() {
            run("denoise.queue", json!({"scope": "withAmount"}));
        }
        if running.is_some() || queued > 0 {
            let stop = Button::new(tr("Stop")).id_salt("denoise:stop").show(ui);
            if real {
                crate::widgets::register_response("denoise:stop", stop.response.rect, &stop.response);
            }
            if real && stop.clicked() {
                run("denoise.cancel", json!({}));
            }
        }
    });
}

/// "Denoising {photo}: {done} of {total} tiles", and how many photos wait.
fn running_text(app: &LightcraftApp, status: &Value, done: u64, total: u64, queued: u64) -> String {
    let name =
        status["running"]["photo"].as_u64().and_then(|p| app.session.catalog.photo(PhotoId(p)).map(|p| p.file_name.clone())).unwrap_or_default();
    tr_format!("Denoising {name}: {done} of {total} tiles{}", waiting_suffix(queued), name = name, done = done, total = total)
}

/// " · N waiting" after the running photo, when any wait.
fn waiting_suffix(queued: u64) -> String {
    if queued > 0 { tr_format!(" · {queued} waiting", queued = queued) } else { String::new() }
}

/// What is being made now, or how many photos wait or are done.
fn progress_line(app: &LightcraftApp, ui: &mut egui::Ui, t: &Tokens, status: &Value, running: Option<(u64, u64)>, queued: u64) {
    match running {
        Some((done, total)) => {
            let text = running_text(app, status, done, total, queued);
            settings_bar(ui, done, total, text);
        }
        None if queued > 0 => hint(ui, t, &count(queued, "photo waiting", "photos waiting")),
        None => {
            let ready = status["ready"].as_u64().unwrap_or(0);
            hint(ui, t, &count(ready, "photo denoised.", "photos denoised."))
        }
    }
}

/// The cache's contents and limit.
fn cache_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, list: &Value, status: &Value) {
    heading(ui, t, "Cache");
    let (files, bytes) = (status["cache"]["files"].as_u64().unwrap_or(0), status["cache"]["bytes"].as_u64().unwrap_or(0));
    hint(
        ui,
        t,
        &tr_format!(
            "{} · {}. Stored in the library's “denoise” folder. When the limit is reached, the oldest unused ones are deleted first.",
            count(files, "cached file", "cached files"),
            mb(Some(bytes))
        ),
    );
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::i18n::tr("Limit")).color(t.text_label));
        let current = list["cacheGb"].as_u64().unwrap_or(20) as u32;
        use craft::behavior::Proposal;
        use craft::ui::contract::{Bind, Props as _, Show as _};
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let interactive = real && ui.is_enabled();
        // Settings are model-folder global, but a pending action also belongs to this library:
        // changing the budget immediately evicts there, and Clear must never retarget a new one.
        let owner = egui::Id::unique(("denoise-work-cache", list["dir"].as_str(), app.session.library.as_ref().map(|library| &library.dir)));
        let choice = {
            let entries =
                CACHE_LIMITS.into_iter().map(|gb| craft::ui::contract::Entry::new(gb, tr_format!("{size} GB", size = gb))).collect::<Vec<_>>();
            let control = || {
                craft::ui::pickers::Select::new(tr("Cache limit").to_owned(), Bind::given(current), &entries)
                    .id(owner.with("limit"))
                    .enabled(interactive)
            };
            if !real {
                let measure = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
                let size = control().measure_in(&measure, Proposal::Width(ui.available_width()));
                ui.allocate_space(size);
                None
            } else {
                let shown = control().show(ui);
                crate::widgets::register_response("denoise:cacheLimit", shown.response.interact_rect, &shown.response);
                shown.events.committed().copied().filter(|choice| interactive && *choice != current)
            }
        };
        if let Some(choice) = choice {
            let _ = app.run("denoise.settings", json!({"cacheGb": choice}));
            app.caches.denoise.epoch += 1;
        }
        let clicked = {
            let control = || craft::ui::buttons::Button::new(tr("Clear cache").to_owned()).id(owner.with("clear")).enabled(interactive);
            if !real {
                let measure = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
                let size = control().measure_in(&measure, Proposal::Width(ui.available_width()));
                ui.allocate_space(size);
                false
            } else {
                let shown = control().show(ui);
                crate::widgets::register_response("denoise:clear", shown.response.interact_rect, &shown.response);
                interactive && shown.clicked()
            }
        };
        if clicked {
            let _ = app.run("denoise.clear", json!({}));
        }
    });
}

/// Where the work runs, in a sentence (`denoise.status` → `device`), for the setting `run_on`. No timings: they are this
/// computer's, and only the comparison matters.
fn device_line(d: &Value, run_on: &str) -> String {
    match d["kind"].as_str() {
        _ if run_on == "cpu" => tr("Running on the processor.").into(),
        Some("gpu") => tr_format!("Running on {}.", d["adapter"].as_str().unwrap_or(tr("the graphics card"))),
        Some("cpu") => {
            tr_format!("Running on the processor: {}.", tr(d["reason"].as_str().unwrap_or("the graphics card is not used")).trim_end_matches('.'))
        }
        _ => tr(d["reason"].as_str().unwrap_or("The graphics card is set up when the next eligible photo is denoised.")).into(),
    }
}

/// A model row's button: a framework button that keeps its activation through the tooltip chain.
struct ModelButton {
    response: egui::Response,
    activated: bool,
}

impl ModelButton {
    fn clicked(&self) -> bool {
        self.activated
    }

    fn on_hover_text(mut self, text: impl Into<egui::WidgetText>) -> Self {
        self.response = self.response.on_hover_text(text);
        self
    }
}

/// A button of a model row (`widget` names it for the control channel), never acting while the framework only measures.
fn model_button(ui: &mut egui::Ui, widget: &str, label: &str) -> ModelButton {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let shown = Button::new(tr(label).to_owned()).id_salt(("denoise-model", widget)).show(ui);
    if real {
        crate::widgets::register_response(widget.to_owned(), shown.response.rect, &shown.response);
    }
    ModelButton { activated: real && ui.is_enabled() && shown.clicked(), response: shown.response }
}

/// Install from file… (`denoise:installFile`): busy while a file is checked or installed, disabled without a model chooser.
fn install_button(ui: &mut egui::Ui, enabled: bool, busy: bool) -> bool {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let shown = Button::new(tr("Install from file…").to_owned()).id_salt("denoise:installFile").enabled(enabled).loading(busy).show(ui);
    if real {
        crate::widgets::register_response("denoise:installFile", shown.response.rect, &shown.response);
    }
    real && enabled && ui.is_enabled() && shown.clicked()
}

fn pending_removal_row(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, p: &Value) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let Some(id) = p["id"].as_str().filter(|id| !id.is_empty()) else { return };
    let name = p["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(id);
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, gap.tight as i8)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).color(t.text));
                    ui.label(RichText::new(tr("removal incomplete")).color(t.caution));
                });
                ui.label(
                    RichText::new(tr("Leftover files from an earlier removal could not be deleted."))
                        .font(Tokens::role(ui, TypeRole::Label))
                        .color(t.text_dim),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = model_button(ui, &format!("denoise:retryRemove:{id}"), "Retry removal");
                if r.clicked() {
                    if let Err(e) = app.run("denoise.models.remove", json!({"id": id, "pendingOnly": true})) {
                        app.toast_error(ui.ctx(), sentence(&e));
                    }
                    app.caches.denoise.epoch += 1;
                }
            });
        });
    });
}

fn model_row(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, m: &Value, dl: Option<&Value>, can_run: bool) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let id = m["id"].as_str().unwrap_or("").to_string();
    let (installed, selected) = (m["installed"].as_bool() == Some(true), m["selected"].as_bool() == Some(true));
    let dl_state = if installed { None } else { dl.and_then(|d| d["state"].as_str()) };
    let host = if can_run { m["downloadHost"].as_str().unwrap_or("").to_string() } else { String::new() };
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, gap.tight as i8)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(m["name"].as_str().unwrap_or("")).color(t.text));
                    let size = mb(m["sizeBytes"].as_u64());
                    if !size.is_empty() {
                        ui.label(RichText::new(size).color(t.text_dim));
                    }
                    if selected {
                        ui.label(RichText::new(tr("default")).color(t.accent));
                    } else if installed {
                        ui.label(RichText::new(tr("installed")).color(t.text_dim));
                    }
                });
                ui.label(RichText::new(licence_line(m)).font(Tokens::role(ui, TypeRole::Label)).color(if m["licence"]["commercial"] == "yes" {
                    t.text_dim
                } else {
                    t.caution
                }));
                match m["accepted"]["selfTest"].as_object() {
                    Some(test) if test.get("ok").and_then(Value::as_bool) == Some(true) => {
                        ui.label(RichText::new(tr("Tested and works on this computer")).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
                    }
                    Some(_) => {
                        ui.label(RichText::new(tr("Failed its last test")).font(Tokens::role(ui, TypeRole::Label)).color(t.caution));
                    }
                    None => {}
                }
                match (dl_state, dl) {
                    (Some("running"), Some(d)) => {
                        let (got, total) = (d["bytes"].as_u64().unwrap_or(0), d["total"].as_u64().unwrap_or(0));
                        let text = if total > 0 && got >= total {
                            tr("Checking…").to_string()
                        } else {
                            tr_format!("{} of {} from {host}", mb(Some(got)), mb(Some(total)), host = host)
                        };
                        crate::progress::Progress::new(crate::progress::fraction_of(got, total))
                            .label(text)
                            .width(crate::progress::ROW_WIDTH.min(ui.available_width()))
                            .widget(format!("denoise:progress:{id}"))
                            .show(ui);
                    }
                    (Some("done" | "installing"), _) => {
                        ui.horizontal(|ui| {
                            crate::progress::spinner(ui, 12.0);
                            ui.label(
                                RichText::new(tr("Downloaded and checked. Installing…")).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim),
                            );
                        });
                    }
                    (Some("failed"), Some(d)) => {
                        let why = download_failure(d);
                        ui.add(egui::Label::new(RichText::new(why).font(Tokens::role(ui, TypeRole::Label)).color(t.caution)).wrap());
                    }
                    _ => {}
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if installed {
                    let r = model_button(ui, &format!("denoise:remove:{id}"), "Remove");
                    if r.clicked() {
                        if let Err(e) = app.run("denoise.models.remove", json!({"id": id})) {
                            app.toast_error(ui.ctx(), sentence(&e));
                        }
                        app.caches.denoise.epoch += 1;
                    }
                    if selected {
                        let r = model_button(ui, &format!("denoise:off:{id}"), "Use Built-in");
                        if r.clicked() {
                            let _ = app.run("denoise.models.select", json!({"id": null}));
                            app.caches.denoise.epoch += 1;
                        }
                    } else {
                        let r = model_button(ui, &format!("denoise:use:{id}"), "Set as Default");
                        if r.clicked() {
                            let _ = app.run("denoise.models.select", json!({"id": id}));
                            app.caches.denoise.epoch += 1;
                        }
                    }
                } else {
                    match dl_state {
                        Some("running") => {
                            let r = model_button(ui, &format!("denoise:cancelDownload:{id}"), "Cancel");
                            if r.clicked() {
                                let _ = app.run("denoise.models.downloadCancel", json!({"id": id}));
                                app.caches.denoise.dl_watch.retain(|w| w != &id);
                            }
                        }
                        // the engine installs it within a moment; nothing to press
                        Some("done" | "installing") => {}
                        _ => {
                            if let Some(url) = m["source"].as_str() {
                                let r = model_button(ui, &format!("denoise:get:{id}"), "Open page")
                                    .on_hover_text(tr("Opens the model's own page in your browser, to read about it or get the file yourself."));
                                if r.clicked() {
                                    open_page(app, url);
                                }
                            }
                            if !host.is_empty() {
                                let label = if dl_state == Some("failed") { "Try again" } else { "Download" };
                                let tip = tr_format!(
                                    "Shows the model's terms, then downloads and installs {} from {host}. Nothing else is sent.",
                                    mb(m["downloadSizeBytes"].as_u64()),
                                    host = host
                                );
                                let r = model_button(ui, &format!("denoise:download:{id}"), label).on_hover_text(tip);
                                if r.clicked() {
                                    open_download_dialog(app, m);
                                }
                            }
                        }
                    }
                }
            });
        });
    });
}

/// Pressing Download: the model's terms first, in the licence dialog. Accepting them starts the download;
/// nothing is fetched before.
fn open_download_dialog(app: &mut LightcraftApp, m: &Value) {
    let info = json!({
        "kind": "known",
        "domain": "denoise",
        "fileName": m["id"],
        "sizeBytes": m["downloadSizeBytes"],
        "model": m,
        "alreadyInstalled": false,
        "download": m["id"],
        "host": m["downloadHost"],
        "assumptions": [],
        "reason": null,
    });
    app.ui.dialog = Some(crate::state::Dialog::DenoiseModel { info, accepted: false });
}

/// The dialog's OK for a denoise model: start the download and watch it.
pub fn install(app: &mut LightcraftApp, info: &Value, accepted: bool) -> Result<Value, String> {
    if !accepted {
        return Err(tr("Tick the box to accept the model's terms first").into());
    }
    app.caches.denoise.epoch += 1;
    let (id, r) = if let Some(id) = info["download"].as_str() {
        (id.to_string(), app.run("denoise.models.download", json!({"id": id, "acknowledged": true})))
    } else {
        let path = info["path"].as_str().ok_or_else(|| tr("There is no model file to install").to_string())?;
        (
            "local-install".into(),
            app.run("denoise.models.install", json!({"path": path, "acknowledged": true, "background": true, "inspectedModel": &info["model"]})),
        )
    };
    if r.is_ok() {
        app.caches.denoise.dl_watch.push(id);
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "denoise".into() });
    }
    r
}

/// What an engine error says, without the command it came from (the install job's errors read the same way).
fn plain(e: &lightcraft_engine::EngineError) -> String {
    match e {
        lightcraft_engine::EngineError::BadParams { msg, .. } => msg.clone(),
        other => other.to_string(),
    }
}

/// "1 photo" / "3 photos": the count with the right noun.
fn count(n: u64, one: &str, many: &str) -> String {
    tr_format!("{n} {noun}", n = n, noun = tr(if n == 1 { one } else { many }))
}

/// The pace to ask the denoise worker for: "light" when minimized, "normal" while unfocused,
/// "pause" shortly after input, then "light"/"full"/"normal" according to move recency and
/// whether the Denoise settings tab is being watched.
pub(super) fn window_pace(app: &LightcraftApp, ctx: &egui::Context, now: f64, watching: bool) -> &'static str {
    let (focused, minimized) = ctx.input(|i| (i.raw.focused, i.viewport().minimized.unwrap_or(false)));
    pace_for(focused, minimized, now - app.caches.last_input, now - app.caches.last_move, watching)
}

fn pace_for(focused: bool, minimized: bool, worked: f64, moved: f64, watching: bool) -> &'static str {
    if minimized {
        "light"
    } else if !focused {
        // still on screen, but the user is working in another app: no input here to get in the way of
        "normal"
    } else if worked < 0.4 {
        "pause"
    } else if moved < 3.0 {
        "light"
    } else if watching {
        "full"
    } else {
        "normal"
    }
}

pub(super) fn mb(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) if b >= 10_000_000 => tr_format!("{} MB", (b as f64 / 1e6).round() as u64),
        Some(b) if b >= 1_000_000 => tr_format!("{:.1} MB", b as f64 / 1e6),
        Some(b) => tr_format!("{} KB", (b as f64 / 1e3).round().max(1.0) as u64),
        None => String::new(),
    }
}

/// Why a model download failed, as a sentence: the engine's reason, or, when it gave none, a message in the UI language.
pub(crate) fn download_failure(d: &Value) -> String {
    sentence(d["error"].as_str().unwrap_or_else(|| tr("The download failed")))
}

pub(super) fn sentence(s: &str) -> String {
    let s = s.trim();
    let mut out = crate::i18n::upper_first(s);
    if !out.is_empty() && !out.ends_with(['.', '!', '?', '。', '！', '？']) {
        out.push('.');
    }
    out
}

pub(super) fn licence_line(m: &Value) -> String {
    let name = m["licence"]["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Unknown licence");
    let terms = match m["licence"]["commercial"].as_str() {
        Some("yes") if name.starts_with("GPL") => "commercial use subject to GPL conditions",
        Some("yes") => "commercial use allowed",
        Some("no") => "non-commercial use only",
        _ => "terms unclear",
    };
    tr_format!("{name} · {terms}", name = tr(name), terms = tr(terms))
}

pub(super) fn open_page(app: &mut LightcraftApp, url: &str) {
    if let Some(f) = app.services.open_url.as_mut() {
        let _ = f(url);
    }
}

/// Draw the denoise model's terms dialog from the engine's model info: unsupported files show
/// why; otherwise the name/size, download host, licence and provenance, an optional page link,
/// and the acceptance checkbox in `accepted`.
pub fn model_dialog(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, info: &Value, accepted: &mut bool) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let kind = info["kind"].as_str().unwrap_or("unsupported");
    let file = info["fileName"].as_str().unwrap_or("");
    if kind == "unsupported" {
        ui.label(RichText::new(tr("This file cannot be used yet")).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.caution));
        ui.add(
            egui::Label::new(
                RichText::new(sentence(tr(info["reason"].as_str().unwrap_or("It is not a denoise model LightCraft understands"))))
                    .color(t.text_label),
            )
            .wrap(),
        );
        ui.label(RichText::new(tr_format!("{file} · {size}", file = file, size = mb(info["sizeBytes"].as_u64()))).color(t.text_dim));
        return;
    }
    let m = &info["model"];
    ui.horizontal(|ui| {
        ui.label(RichText::new(m["name"].as_str().unwrap_or(file)).font(Tokens::role(ui, TypeRole::Title)).color(t.text));
        ui.label(RichText::new(mb(info["sizeBytes"].as_u64())).color(t.text_dim));
    });
    if info["alreadyInstalled"] == true {
        ui.label(RichText::new(tr("Already installed. Remove it before installing a replacement.")).color(t.text_dim));
    }
    if info["ignoredManifest"] == true {
        hint(
            ui,
            t,
            "The adjacent denoise-model.json was ignored because it is unreadable or does not describe this model file. The catalog model and its terms are shown here.",
        );
    }
    let catalog = &info["catalogIdentity"];
    if let (Some(id), Some(version), Some(catalog_id), Some(catalog_version)) =
        (m["id"].as_str(), m["version"].as_str(), catalog["id"].as_str(), catalog["version"].as_str())
    {
        let message = tr_format!(
            "The adjacent manifest installs {id} ({version}). To restore {catalog_id} ({catalog_version}), import the ONNX from a folder without that manifest.",
            id = id,
            version = version,
            catalog_id = catalog_id,
            catalog_version = catalog_version
        );
        ui.add(egui::Label::new(RichText::new(message).color(t.text_label)).wrap());
    }
    let download = info["download"].is_string();
    if download {
        let host = info["host"].as_str().unwrap_or("its own repository");
        let text = if info["domain"] == "denoise" {
            tr_format!("Downloads from {host}. LightCraft then verifies and installs the model, keeping your current default if set.", host = host)
        } else {
            tr_format!("Downloads from {host}. LightCraft then verifies and installs the model, and makes AI Denoise available.", host = host)
        };
        ui.add(egui::Label::new(RichText::new(text).color(t.text_label)).wrap());
    } else if info["domain"] == "denoise" && info["alreadyInstalled"] != true {
        hint(ui, t, "Installs this model and sets it as the default for AI Denoise.");
    }
    let commercial = m["licence"]["commercial"].as_str().unwrap_or("unknown");
    ui.label(RichText::new(licence_line(m)).font(Tokens::role(ui, TypeRole::BodyStrong)).color(if commercial == "yes" { t.text } else { t.caution }));
    let notice = m["licence"]["notice"].as_str().unwrap_or("");
    if !notice.is_empty() {
        ui.add(egui::Label::new(RichText::new(notice).color(t.text_label)).wrap());
    }
    let provenance = m["provenance"].as_str().unwrap_or("");
    if !provenance.is_empty() {
        ui.add(egui::Label::new(RichText::new(tr_format!("Trained on: {provenance}", provenance = provenance)).color(t.text_dim)).wrap());
    }
    if kind == "draft" {
        ui.add_space(gap.tight);
        ui.label(RichText::new(tr("LightCraft does not know this model, so it assumed:")).color(t.text_label));
        for a in info["assumptions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            ui.add(
                egui::Label::new(
                    RichText::new(tr_format!("•  {assumption}", assumption = tr(a))).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim),
                )
                .wrap(),
            );
        }
    }
    if let Some(url) = m["source"].as_str().or(m["licence"]["url"].as_str()) {
        let r = ui.link(tr("Open the model's page"));
        register(ui, "denoiseModel:page", r.rect);
        if r.clicked() {
            open_page(app, url);
        }
    }
    ui.add_space(gap.row);
    check(ui, "denoiseModel.accept", accepted, "I have read these terms and accept them for my own use");
    let closing = if download {
        "Nothing is fetched until you accept. The model is kept on this computer only; LightCraft never uploads or shares it."
    } else {
        "The model is kept on this computer only. LightCraft never uploads or shares it."
    };
    ui.label(RichText::new(tr(closing)).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_shows_both_identities_when_a_sidecar_overrides_the_catalog() {
        use crate::headless::Headless;
        use crate::state::Dialog;

        let custom_id = "my-custom-rawnind-bayer-with-a-separate-identity-for-old-edits";
        let info = json!({
            "kind": "model", "domain": "denoise", "fileName": "model.onnx",
            "model": {"name": "RawNIND UtNet2 (Bayer)", "id": custom_id, "version": "custom-1", "licence": {"name": "CC-BY-4.0"}},
            "catalogIdentity": {"id": "rawnind-bayer", "version": "1.0"},
        });
        let describes_restore = |text: &str| text.contains(custom_id) && text.contains("rawnind-bayer (1.0)") && text.contains("To restore");
        for size in [[760.0, 520.0], [1040.0, 720.0]] {
            let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
            let mut h = Headless::new(app, size, 1.0);
            h.view.ctx.enable_accesskit();
            h.app.ui.dialog = Some(Dialog::DenoiseModel { info: info.clone(), accepted: false });
            h.step();
            h.step();
            assert!(h.painted_text().iter().any(|text| describes_restore(text)));
            let tree = h.view.accesskit.as_ref().expect("consent accessibility tree");
            assert!(tree.nodes.iter().any(|(_, node)| [node.value(), node.label()].into_iter().flatten().any(describes_restore)));
            assert!(h.app.widgets.iter().any(|(id, _)| id == "check:denoiseModel.accept"));
        }
    }

    #[test]
    fn a_download_failure_without_a_reason_is_said_in_the_ui_language() {
        let de = crate::i18n::Locale::De;
        crate::i18n::set_language(de);
        let said = download_failure(&json!({}));
        crate::i18n::set_language(crate::i18n::Locale::En);
        assert_eq!(said, sentence(de.tr("The download failed")));
        assert_eq!(download_failure(&json!({"error": "no space left"})), "No space left.", "the engine's own reason is shown as given");
        assert_eq!(sentence("下载失败。"), "下载失败。", "a Chinese or Japanese full stop ends the sentence");
    }
}

#[cfg(test)]
#[path = "denoise_queue_actions_tests.rs"]
mod queue_actions_tests;

#[cfg(test)]
#[path = "denoise_qualified_work_flow_tests.rs"]
mod qualified_work_flow_tests;

#[cfg(test)]
#[path = "denoise_per_photo_qualified_flow_tests.rs"]
mod per_photo_qualified_flow_tests;

#[cfg(test)]
#[path = "denoise_work_flow_tests.rs"]
mod work_flow_tests;
