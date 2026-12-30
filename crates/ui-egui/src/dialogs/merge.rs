//! Photo Merge in the UI: the HDR / Panorama / HDR Panorama dialog (options + live preview) and
//! the background merge jobs.
//!
//! Previews and the final merge run [`lightcraft_engine::merge::MergeJob`]s on worker threads with
//! progress and cancellation; the window stays responsive. Changing an option cancels the running
//! preview and starts a new one. The final merge keeps running after the dialog closes (progress
//! in the activity stack); when it finishes, the result is written, imported and selected
//! ([`lightcraft_engine::Session::finish_merge`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use craft::behavior::Proposal;
use craft::theme::TypeRole;
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::text::NumberField;
use craft::ui::value_drag::Slider;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::activity::{Cancel, TaskGuard, Unit};
use lightcraft_engine::merge::{MergeJob, MergeOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LightcraftApp;

/// The dialog's options (also the parameters of the `merge.*` commands).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MergeDialog {
    /// "merge.hdr" | "merge.panorama" | "merge.hdrPanorama".
    pub command: String,
    pub align: bool,
    /// none | low | medium | high
    pub deghost: String,
    pub show_overlay: bool,
    pub auto_settings: bool,
    pub stack: bool,
    /// auto | spherical | cylindrical | perspective
    pub projection: String,
    pub boundary_warp: f64,
    pub auto_crop: bool,
    pub fill_edges: bool,
    /// HDR panorama: photos per bracket (0 = from EXIF).
    pub bracket: u32,
}

impl Default for MergeDialog {
    fn default() -> Self {
        MergeDialog {
            command: "merge.hdr".into(),
            align: true,
            deghost: "none".into(),
            show_overlay: false,
            auto_settings: true,
            stack: false,
            projection: "auto".into(),
            boundary_warp: 0.0,
            auto_crop: true,
            fill_edges: false,
            bracket: 0,
        }
    }
}

impl MergeDialog {
    pub fn for_command(command: &str) -> MergeDialog {
        MergeDialog { command: command.into(), ..Default::default() }
    }
    pub fn title(&self) -> &'static str {
        match self.command.as_str() {
            "merge.panorama" => "Panorama Merge Preview",
            "merge.hdrPanorama" => "HDR Panorama Merge Preview",
            _ => "HDR Merge Preview",
        }
    }
    pub fn is_hdr(&self) -> bool {
        self.command != "merge.panorama"
    }
    pub fn is_pano(&self) -> bool {
        self.command != "merge.hdr"
    }
    pub fn params(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// A merge waiting to start or running on a worker thread.
pub struct MergeTask {
    pub preview: bool,
    pub job: MergeJob,
    /// The dialog options it was started with.
    pub options: MergeDialog,
    /// The photos it merges.
    pub ids: Vec<PhotoId>,
    pub progress: Arc<Mutex<(f32, String)>>,
    pub cancel: Arc<AtomicBool>,
    rx: Option<Receiver<Result<MergeOutput, String>>>,
    /// The final merge's row in the activity stack (previews have none).
    guard: Option<TaskGuard>,
}

/// Merge state of the app.
#[derive(Default)]
pub struct MergeState {
    pub preview_task: Option<MergeTask>,
    pub final_task: Option<MergeTask>,
    /// A cancelled preview whose thread has not ended yet. No new preview starts until it has, so a slider drag never
    /// has several full-size decodes running at once.
    pub retiring: Option<MergeTask>,
    /// The latest preview (texture, size, its options, stats) and the latest error.
    pub preview: Option<(egui::TextureHandle, [usize; 2], MergeDialog, Value)>,
    pub preview_pixels: Option<Arc<egui::ColorImage>>,
    pub error: Option<String>,
    /// The photos and options whose preview failed (not retried until either changes or the dialog
    /// opens again).
    pub failed_options: Option<(Vec<PhotoId>, MergeDialog)>,
    /// The preview zoomed in by a click: the point of it (0..1 across and down) at the middle of
    /// the box. `None` fits it in the box. Kept while the options change, to compare them there.
    pub zoom: Option<(f32, f32)>,
    /// The last finished merge (`{id, path, …}`).
    pub last_result: Option<Value>,
    /// Photos the dialog merges (the selection when it opened, a photo and its virtual copies as one).
    pub ids: Vec<PhotoId>,
    /// The photos the merge was asked for, before a photo and its virtual copies were made one (`ids` without that
    /// reduction): the merge is checked against all of these, as the settings of each of them count, the copy's too.
    pub named: Vec<PhotoId>,
    /// HDR for Each Bracket Set: the sets still to merge after the running one, each as its photos (one per file,
    /// `ids`) and the photos asked for of those files (`named`, [`MergeState::named`]).
    pub batch: std::collections::VecDeque<(Vec<PhotoId>, Vec<PhotoId>)>,
    /// HDR for Each Bracket Set: the sets of the running batch refused so far, each as `{photos, error}`. A toast shows
    /// one message at a time, so the message after each later merge of the batch tells them again.
    pub refused: Vec<Value>,
    /// A finished panorama's list of omitted photos, waiting for the dialog open when it finished to close.
    pub pending_result: Option<crate::state::Dialog>,
    /// The user agreed to the smaller panorama the latest preview's forecast names ([`smaller_notice`]). The merge may
    /// then go under 40 MP to fit memory, and is refused when memory holds it below the size named by the time it runs
    /// ([`lightcraft_engine::merge::MergeJob::agree`]). Never saved with the options, and cleared by each new preview
    /// and each time the dialog opens, so it answers only the size it was shown.
    pub smaller_agreed: bool,
}

impl MergeState {
    /// A preview or a merge is running.
    pub fn busy(&self) -> bool {
        self.preview_task.is_some() || self.final_task.is_some() || self.retiring.is_some()
    }

    /// Cancel a preview. It is kept in `retiring` until its thread ends, if that is free; otherwise it is dropped (it
    /// still stops at its next photo).
    fn retire(&mut self, t: MergeTask) {
        t.cancel.store(true, Ordering::Relaxed);
        if self.retiring.is_none() {
            self.retiring = Some(t);
        }
    }

    /// Drop a finished preview's result before another job samples RAM.
    fn reap_preview(&mut self) {
        if self.retiring.as_ref().is_some_and(|task| task.try_result().is_some()) {
            self.retiring = None;
        }
    }
}

impl MergeTask {
    /// Plan the merge of `ids`, the photos it merges. The settings of the photos of `named` (see
    /// [`MergeState::named`]) count as well as theirs.
    fn prepare(app: &LightcraftApp, options: &MergeDialog, ids: &[PhotoId], named: &[PhotoId], preview: bool) -> Result<Self, String> {
        let (kind, finish) = lightcraft_engine::merge::parse(&options.command, &options.params()).map_err(|e| e.to_string())?;
        let job = app.session.plan_merge_asked(kind, finish, ids, named, preview).map_err(|e| e.to_string())?;
        let stage = if !preview && app.merge.retiring.is_some() { "Waiting for preview" } else { "Starting" };
        let progress = Arc::new(Mutex::new((0.0, stage.to_owned())));
        let cancel = Arc::new(AtomicBool::new(false));
        Ok(Self { preview, job, options: options.clone(), ids: ids.to_vec(), progress, cancel, rx: None, guard: None })
    }

    fn launch(&mut self) -> Result<(), String> {
        let (tx, rx) = channel();
        let (job, progress, cancel) = (self.job.clone(), self.progress.clone(), self.cancel.clone());
        let work = move || {
            let run = || {
                job.run(&|f, stage| {
                    if let Ok(mut g) = progress.lock() {
                        *g = (f, stage.to_owned());
                    }
                    !cancel.load(Ordering::Relaxed)
                })
            };
            // Report a panicking merge as an error so the activity can finish.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("the merge failed unexpectedly".into()));
            let _ = tx.send(result);
        };
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::Builder::new().name("photo-merge".into()).spawn(work).map_err(|e| e.to_string())?;
        #[cfg(target_arch = "wasm32")]
        work();
        self.rx = Some(rx);
        Ok(())
    }

    fn try_result(&self) -> Option<Result<MergeOutput, String>> {
        match self.rx.as_ref()?.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err("the merge failed unexpectedly".into())),
            Err(TryRecvError::Empty) => None,
        }
    }

    fn poll_final(&mut self, preview_retiring: bool) -> Option<Result<MergeOutput, String>> {
        if self.rx.is_none() {
            if self.cancel.load(Ordering::Relaxed) {
                return Some(Err("cancelled".into()));
            }
            if preview_retiring {
                return None;
            }
            if let Err(e) = self.launch() {
                return Some(Err(e));
            }
        }
        self.try_result()
    }
}

/// The options of the last merge of kind `command` started (kept in the library preferences), or
/// the defaults the first time. Fields missing from an older or hand-edited prefs.json take their
/// defaults; options that don't parse at all fall back to the defaults.
pub fn last_options(app: &LightcraftApp, command: &str) -> MergeDialog {
    let saved = app.session.last_merge.get(command).and_then(|v| serde_json::from_value::<MergeDialog>(v.clone()).ok());
    MergeDialog { command: command.into(), ..saved.unwrap_or_default() }
}

/// Set the photos the dialog merges (`named`: the photos asked for, [`MergeState::named`]). A preview of other photos
/// is dropped and its task cancelled: the dialog compares a preview's options only, so it would go on describing the
/// photos it was made from. A failed preview is forgotten with them (its error too) when the photos asked for change,
/// even if the photos merged don't: a virtual copy gone from the selection may have been what it was refused for.
fn set_ids(app: &mut LightcraftApp, ids: Vec<PhotoId>, named: Vec<PhotoId>) {
    if app.merge.ids != ids || app.merge.named != named {
        app.merge.failed_options = None;
        app.merge.error = None;
    }
    app.merge.ids = ids;
    app.merge.named = named;
    app.merge.preview = None;
    app.merge.preview_pixels = None;
    app.merge.smaller_agreed = false;
    app.merge.zoom = None;
    if let Some(t) = app.merge.preview_task.take() {
        app.merge.retire(t);
    }
}

/// A successful library switch ends the old library's merge dialog and retires its preview.
pub(crate) fn library_switched(app: &mut LightcraftApp) {
    set_ids(app, Vec::new(), Vec::new());
    app.merge.error = None;
    app.merge.failed_options = None;
    app.merge.last_result = None;
    app.merge.pending_result = None;
    if matches!(app.ui.dialog, Some(crate::state::Dialog::Merge { .. } | crate::state::Dialog::MergeResult { .. })) {
        app.ui.dialog = None;
    }
}

/// The selected photos, one per file, and the selection as it is ([`MergeState::named`]). Fewer than two files are
/// refused, and the refusal is toasted where it is made: the menu items stay enabled for a photo and its virtual copy
/// (two photos selected), and no menu, shortcut or context menu shows the error of a merge command by itself.
fn selected_files(app: &mut LightcraftApp) -> Result<(Vec<PhotoId>, Vec<PhotoId>), String> {
    // a photo and its virtual copy are one file: counted, shown and merged as one photo
    let selected = app.session.selected();
    let ids = app.session.catalog.one_per_file(&selected);
    if ids.len() < 2 {
        let e = "select at least 2 photos to merge";
        app.toast_error_now(e);
        return Err(e.into());
    }
    Ok((ids, selected))
}

/// Open the merge dialog for the selection, with the options of the last merge of this kind.
pub fn open(app: &mut LightcraftApp, command: &str) -> Result<Value, String> {
    let (ids, named) = selected_files(app)?;
    set_ids(app, ids, named);
    app.merge.error = None;
    // a preview that failed before is tried again, or the dialog would show neither a preview nor its error (#2708)
    app.merge.failed_options = None;
    app.ui.dialog = Some(crate::state::Dialog::Merge { opts: last_options(app, command) });
    Ok(json!({"photos": app.merge.ids.len()}))
}

/// The dialog's Merge button / `ui.dialog.confirm`: the full-resolution merge, once the preview has said what size it
/// makes and the user has agreed to a smaller one ([`holdup`]). It is started from that forecast: memory is measured
/// again when it runs, and it is refused when that now holds the panorama below the size the dialog showed.
pub fn confirm(app: &mut LightcraftApp, opts: &MergeDialog) -> Result<Value, String> {
    if let Some(why) = holdup(app, opts) {
        return Err(why);
    }
    let forecast = forecast(app, opts).clone();
    start(app, opts, &forecast)
}

/// Start the full-resolution merge without the dialog's notice (Merge with Last Settings, HDR for
/// Each Bracket Set): nobody agreed to a smaller panorama, so one memory can't hold at its 40 MP floor is refused.
pub fn start_final(app: &mut LightcraftApp, opts: &MergeDialog) -> Result<Value, String> {
    start(app, opts, &Value::Null)
}

/// Start the full-resolution merge, held to the size `forecast` names (`null`: to none).
fn start(app: &mut LightcraftApp, opts: &MergeDialog, forecast: &Value) -> Result<Value, String> {
    if app.merge.final_task.is_some() {
        return Err("a merge is already running".into());
    }
    if let Some(t) = app.merge.preview_task.take() {
        app.merge.retire(t);
    }
    app.merge.reap_preview();
    let (ids, named) = (app.merge.ids.clone(), app.merge.named.clone());
    let mut task = MergeTask::prepare(app, opts, &ids, &named, false)?;
    task.job.agree(forecast)?;
    if app.merge.retiring.is_none() {
        task.launch()?;
    }
    let guard = app.session.activity.start("merge", "Merging", Cancel::Flag(task.cancel.clone()));
    guard.set_unit(Unit::Percent);
    guard.progress(0, 1000);
    task.guard = Some(guard);
    app.merge.final_task = Some(task);
    // sets refused in a batch belong to its merges ([`next_in_batch`] keeps them): no other merge tells them
    app.merge.refused.clear();
    app.session.last_merge.insert(opts.command.clone(), opts.params());
    if let Err(e) = app.session.save_prefs() {
        log::warn!("merge: {e}");
    }
    Ok(json!({"started": true, "photos": ids.len()}))
}

/// Merge the selection without the dialog, with the options last used for `command` (the
/// defaults the first time). A refusal is toasted, as in [`selected_files`].
pub fn start_last(app: &mut LightcraftApp, command: &str) -> Result<Value, String> {
    let (ids, named) = selected_files(app)?;
    set_ids(app, ids, named);
    let opts = last_options(app, command);
    start_final(app, &opts).inspect_err(|e| app.toast_error_now(e.clone()))
}

/// HDR for Each Bracket Set (`merge.hdrBatch`): merge each bracket set among the photos in the background, one after
/// the other, with the options last used for HDR (the defaults the first time). A refusal (nothing to merge, a merge
/// already running) is toasted where it is made, as in [`selected_files`]: no menu or shortcut shows this command's
/// error by itself, and the item stays enabled whatever the selection is.
pub fn start_batch(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let r = batch(app, p);
    if let Err(e) = &r {
        app.toast_error_now(e.clone());
    }
    r
}

fn batch(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.merge.final_task.is_some() {
        return Err("a merge is already running".into());
    }
    let ids = app.session.targets(p).map_err(|e| e.to_string())?;
    let sets = app.session.catalog.bracket_sets(&ids);
    if sets.is_empty() {
        return Err(lightcraft_engine::merge::NO_BRACKET_SETS.into());
    }
    let n = sets.len();
    // a set keeps one photo per file; a virtual copy asked for in its photo's place still counts for the infrared check
    app.merge.batch = sets
        .into_iter()
        .map(|set| {
            let named = [set.clone(), app.session.catalog.asked_as_frames(&set, &ids)].concat();
            (set, named)
        })
        .collect();
    app.merge.refused.clear();
    let failed = next_in_batch(app);
    if failed.len() == n {
        // every set was refused: the one message for all of them, as the error of the command (its caller toasts it)
        return Err(refusal_message(&failed, None, false));
    }
    if !failed.is_empty() {
        app.toast_error_now(refusal_message(&failed, None, true));
    }
    Ok(json!({"started": true, "sets": n - failed.len(), "failed": failed}))
}

/// Start the next bracket set of a batch, if any. One that can't be merged doesn't stop the others. Returns every set
/// of the batch refused so far ([`MergeState::refused`]), and the caller tells the user of them all in one message
/// ([`refusal_message`]). They are forgotten when no merge is left running, as the batch is over then.
fn next_in_batch(app: &mut LightcraftApp) -> Vec<Value> {
    // held here while the next set starts, as [`start_final`] forgets them
    let mut refused = std::mem::take(&mut app.merge.refused);
    while let Some((ids, named)) = app.merge.batch.pop_front() {
        let photos: Vec<u64> = ids.iter().map(|id| id.0).collect();
        set_ids(app, ids, named);
        let opts = last_options(app, "merge.hdr");
        let Err(e) = start_final(app, &opts) else { break };
        refused.push(json!({"photos": photos, "error": e}));
    }
    if app.merge.final_task.is_some() {
        app.merge.refused.clone_from(&refused);
    }
    refused
}

/// The one message for the bracket sets [`next_in_batch`] returned as refused (`failed`, not empty): the first error
/// when one set was refused, its count and the first error when several were. `prefixed` puts "HDR merge failed:"
/// before a single error. `earlier` is the message the user is reading already (the merge that just ended), which stays
/// in front of it.
pub(crate) fn refusal_message(failed: &[Value], earlier: Option<&str>, prefixed: bool) -> String {
    let first = failed.first().and_then(|f| f["error"].as_str()).unwrap_or_default();
    let message = if failed.len() > 1 {
        crate::i18n::tr_format!("{n} bracket sets were not merged: {e}", n = failed.len(), e = first)
    } else if prefixed {
        crate::i18n::tr_format!("{what} merge failed: {e}", e = first, what = crate::i18n::tr("HDR"))
    } else {
        first.to_string()
    };
    match earlier {
        Some(earlier) if !earlier.is_empty() => format!("{earlier}. {message}"),
        _ => message,
    }
}

/// Per frame: keep the preview in sync with the dialog's options, collect finished jobs.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    app.merge.reap_preview();
    if app.merge.retiring.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
    // Preview for the open dialog, while there is no final merge waiting or running.
    let dialog_opts = match &app.ui.dialog {
        Some(crate::state::Dialog::Merge { opts }) if app.merge.final_task.is_none() => Some(opts.clone()),
        _ => None,
    };
    match &dialog_opts {
        Some(opts) => {
            let current = app.merge.preview_task.as_ref().map(|t| &t.options).or(app.merge.preview.as_ref().map(|p| &p.2));
            let stale = current != Some(opts) && !last_failed_matches(app, opts);
            if stale {
                if let Some(t) = app.merge.preview_task.take() {
                    app.merge.retire(t);
                }
                // the new preview waits for the old one to end, then uses the options the dialog has by then
                if app.merge.retiring.is_none() {
                    let (ids, named) = (app.merge.ids.clone(), app.merge.named.clone());
                    let preview = MergeTask::prepare(app, opts, &ids, &named, true).and_then(|mut task| {
                        task.launch()?;
                        Ok(task)
                    });
                    match preview {
                        Ok(t) => {
                            app.merge.error = None;
                            app.merge.preview_task = Some(t);
                        }
                        Err(e) => {
                            app.merge.error = Some(e);
                            app.merge.failed_options = Some((ids, opts.clone()));
                        }
                    }
                }
            }
        }
        None => {
            if let Some(t) = app.merge.preview_task.take() {
                app.merge.retire(t);
            }
        }
    }
    if let Some(t) = &app.merge.preview_task {
        match t.try_result() {
            Some(Ok(out)) => {
                let Some(t) = app.merge.preview_task.take() else { return };
                if let Some(mut img) = out.preview {
                    // shown through the monitor profile like every other preview
                    if let Some(d) = app.renderer.display()
                        && let Err(e) = d.profile.from_srgb(&mut img)
                    {
                        log::warn!("display profile: {e}");
                    }
                    let color = Arc::new(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes()));
                    let tex = ctx.load_texture("merge-preview", color.clone(), egui::TextureOptions::LINEAR);
                    app.merge.preview_pixels = Some(color);
                    app.merge.preview = Some((tex, [img.width, img.height], t.options, out.info));
                    // agreed to the size the last preview named, not this one's
                    app.merge.smaller_agreed = false;
                }
            }
            Some(Err(e)) => {
                let Some(t) = app.merge.preview_task.take() else { return };
                if e != "cancelled" {
                    app.merge.error = Some(e);
                    app.merge.failed_options = Some((t.ids, t.options));
                }
            }
            None => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
        }
    }
    // the final merge
    let preview_retiring = app.merge.retiring.is_some();
    if let Some(t) = &mut app.merge.final_task {
        match t.poll_final(preview_retiring) {
            Some(r) => {
                let Some(t) = app.merge.final_task.take() else { return };
                if t.cancel.load(Ordering::Relaxed) {
                    // cancelling one merge of a batch stops the batch, also when that merge was done already
                    app.merge.batch.clear();
                }
                let what = crate::i18n::tr(if t.options.command == "merge.panorama" {
                    "Panorama"
                } else if t.options.command == "merge.hdrPanorama" {
                    "HDR panorama"
                } else {
                    "HDR"
                });
                match r.map_err(lightcraft_engine::EngineError::Other).and_then(|out| app.session.finish_merge(&t.job, out)) {
                    Ok(v) => finished(app, ctx, what, v),
                    Err(_) if t.cancel.load(Ordering::Relaxed) => app.toast(ctx, crate::i18n::tr_format!("{what} merge cancelled", what = what)),
                    Err(e) => {
                        app.ui.status = e.to_string();
                        app.toast(ctx, crate::i18n::tr_format!("{what} merge failed: {e}", e = e, what = what));
                    }
                }
                // a failed set doesn't stop the others; the sets refused so far in the batch are told in one message,
                // after the one of the merge that just ended (every arm above toasted one), which they would replace
                let failed = next_in_batch(app);
                if !failed.is_empty() {
                    let earlier = app.ui.toast.as_ref().map(|t| t.0.clone());
                    app.toast_error_now(refusal_message(&failed, earlier.as_deref(), true));
                    ctx.request_repaint();
                }
            }
            None => {
                let (f, stage) = t.progress.lock().map(|g| g.clone()).unwrap_or_default();
                if let Some(guard) = &t.guard {
                    let f = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
                    guard.progress((f * 1000.0) as u64, 1000);
                    guard.detail(crate::i18n::tr(&stage));
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }
    // (never over a dialog the user has open: it waits until that one closes)
    if app.ui.dialog.is_none()
        && let Some(dialog) = app.merge.pending_result.take()
    {
        app.ui.dialog = Some(dialog);
    }
}

/// A merge finished and was added (`what`: "Panorama", …; `info`: its result): say so, and when it left photos out,
/// name them in a dialog that stays until closed (shown by [`poll`] once no other dialog is open).
pub(crate) fn finished(app: &mut LightcraftApp, ctx: &egui::Context, what: &str, info: Value) {
    let message = added_message(what, &info);
    if let Some(dialog) = result_dialog(&message, &info) {
        app.merge.pending_result = Some(dialog);
    }
    app.merge.last_result = Some(info);
    app.toast(ctx, message);
}

/// The dialog that names the photos a finished panorama left out, from that result's own source paths (the
/// preview registered smaller copies, so it can leave out other photos). `None` when it left none out.
fn result_dialog(message: &str, info: &Value) -> Option<crate::state::Dialog> {
    let omitted: Vec<String> = info["omitted"].as_array()?.iter().filter_map(|p| p["path"].as_str().map(str::to_string)).collect();
    (!omitted.is_empty()).then(|| crate::state::Dialog::MergeResult { summary: message.to_string(), omitted })
}

/// The body of the result dialog: the completion message (a live region: the dialog opens when a background merge
/// finishes, away from where the user is) and the omitted files' names.
pub fn result_body(ui: &mut egui::Ui, summary: &str, omitted: &[String]) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let r = ui.add(egui::Label::new(egui::RichText::new(summary).strong().color(t.caution)).wrap());
    ui.ctx().accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
    ui.label(crate::i18n::tr("LightCraft could not align these photos with the included set, so the panorama leaves them out."));
    omitted_names(ui, omitted.iter().map(String::as_str));
}

/// The message for a finished merge (`what`: "Panorama", …; `info`: its result): a panorama
/// smaller than its photos' resolution says why (issue #1455).
fn added_message(what: &str, info: &Value) -> String {
    let size = |k: &str| info[k].as_f64().map(|mp| format!("{mp:.0} MP"));
    let message = match (info["limit"].as_str(), size("megapixels"), size("nativeMegapixels")) {
        // held by the memory free when the merge started, not by this computer's total: closing other apps can raise it
        (Some("memory"), Some(mp), Some(full)) if info["memoryBound"].as_str() == Some("available") => crate::i18n::tr_format!(
            "{what} merge added at {mp}: its full size, {full}, needs more memory than was free when it started",
            what = what,
            mp = mp,
            full = full
        ),
        (Some("memory"), Some(mp), Some(full)) => crate::i18n::tr_format!(
            "{what} merge added at {mp}: its full size, {full}, needs more memory than this computer has",
            what = what,
            mp = mp,
            full = full
        ),
        (Some("size"), Some(mp), Some(full)) => crate::i18n::tr_format!(
            "{what} merge added at {mp}, the largest a panorama can be (its full size is {full})",
            what = what,
            mp = mp,
            full = full
        ),
        _ => crate::i18n::tr_format!("{what} merge added", what = what),
    };
    if info["used"].is_array() && info["omitted"].is_array() { format!("{message}\n{}", inclusion_summary(info)) } else { message }
}

fn inclusion_summary(info: &Value) -> String {
    let used = info["used"].as_array().map_or(0, Vec::len);
    let omitted = info["omitted"].as_array().map_or(0, Vec::len);
    crate::i18n::tr_format!("{used} of {total} photos included", used = used, total = used.saturating_add(omitted))
}

/// Names come from this result's source paths, not the current selection or an older preview.
fn omitted_photos(ui: &mut egui::Ui, info: &Value) {
    let Some(omitted) = info["omitted"].as_array().filter(|v| !v.is_empty()) else { return };
    let t = crate::theme::Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(inclusion_summary(info)).strong().color(t.caution));
    ui.label(crate::i18n::tr("LightCraft could not align these photos with the included set. Review the preview before merging."));
    omitted_names(ui, omitted.iter().filter_map(|photo| photo["path"].as_str()));
}

/// The omitted photos' file names, scrolling past a few; each one's full path on hover.
fn omitted_names<'a>(ui: &mut egui::Ui, paths: impl Iterator<Item = &'a str>) {
    egui::ScrollArea::vertical().id_salt("merge-omitted").max_height(76.0).show(ui, |ui| {
        for path in paths {
            let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or(path);
            ui.add(egui::Label::new(name).wrap()).on_hover_text(path);
        }
    });
}

/// The latest preview's `forecast` of the full-size merge (`null` when none: an HDR, a preview of
/// other options, or a size that can't be told; [`lightcraft_engine::merge::MergeJob::agree`]).
fn forecast<'a>(app: &'a LightcraftApp, opts: &MergeDialog) -> &'a Value {
    match &app.merge.preview {
        Some((_, _, _, info)) if previewed(app, opts) && opts.is_pano() => &info["forecast"],
        _ => &Value::Null,
    }
}

/// The latest preview is of `opts` (and of the photos the dialog merges: [`set_ids`] drops one of others).
fn previewed(app: &LightcraftApp, opts: &MergeDialog) -> bool {
    app.merge.preview.as_ref().is_some_and(|p| &p.2 == opts)
}

/// What the dialog says under the preview when the panorama won't fit memory at its full size
/// (`forecast`: [`forecast`]): the size it will be made at, which the user agrees to before Merge
/// works ([`MergeState::smaller_agreed`]), or why it can't be made at all.
pub(crate) fn smaller_notice(forecast: &Value) -> Option<String> {
    if let Some(e) = forecast["refused"].as_str() {
        return Some(crate::i18n::tr_format!("This panorama can't be merged: {e}. If more memory is free now, open the merge again.", e = e));
    }
    // whole megapixels, as the merge's own message names them; tenths under 10 MP, where a whole
    // one would hide much of the difference, and as many more decimals as tell the two sizes apart
    let mp = |k: &str| forecast[k].as_f64().unwrap_or(0.0);
    // what more memory would give: the photos' own resolution may be more than a panorama can have
    let full_size = if forecast["fullMegapixels"].is_number() { "fullMegapixels" } else { "nativeMegapixels" };
    let (made, full) = (mp("megapixels"), mp(full_size));
    let least = if made.min(full) < 10.0 { 1 } else { 0 };
    let decimals = (least..3).find(|&d| format!("{made:.d$}") != format!("{full:.d$}")).unwrap_or(3);
    let size = |k: &str| forecast[k].as_f64().map(|mp| format!("{mp:.decimals$} MP"));
    match (forecast["limit"].as_str(), size("megapixels"), size(full_size)) {
        (Some("memory"), Some(mp), Some(full)) => Some(crate::i18n::tr_format!(
            "Not enough memory for the full size, {full}: the panorama will be made at about {mp}",
            mp = mp,
            full = full
        )),
        _ => None,
    }
}

/// Why the dialog's Merge doesn't work yet (`None`: it does): a panorama's preview is still
/// working out the size the merge makes, the merge can't be made, or it will be made smaller to
/// fit memory and the user hasn't agreed to that. Without a preview (it failed) the merge runs
/// as the command does, at its 40 MP floor.
pub(crate) fn holdup(app: &LightcraftApp, opts: &MergeDialog) -> Option<String> {
    if !opts.is_pano() {
        return None;
    }
    if !previewed(app, opts) && !last_failed_matches(app, opts) {
        return Some(crate::i18n::tr("wait for the preview: it works out the size the panorama is made at").to_owned());
    }
    let f = forecast(app, opts);
    match smaller_notice(f) {
        Some(e) if f["refused"].is_string() => Some(e),
        Some(_) if !app.merge.smaller_agreed => {
            Some(crate::i18n::tr("the panorama will be made smaller to fit memory: agree to its size first").to_owned())
        }
        _ => None,
    }
}

fn last_failed_matches(app: &LightcraftApp, opts: &MergeDialog) -> bool {
    app.merge.failed_options.as_ref().is_some_and(|(ids, o)| ids == &app.merge.ids && o == opts)
}

/// Where a preview of `size` pixels is drawn in `area`: fitted, or zoomed in on the point `zoom`
/// to one preview pixel per screen pixel (at least twice the fitted size), kept over the box
/// where it covers it. Returns the rectangle and the point actually at the middle.
fn preview_rect(area: egui::Rect, size: [usize; 2], ppp: f32, zoom: Option<(f32, f32)>) -> (egui::Rect, Option<(f32, f32)>) {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let fit = (area.width() / w).min(area.height() / h);
    let Some((u, v)) = zoom else {
        return (egui::Rect::from_center_size(area.center(), egui::vec2(w * fit, h * fit)), None);
    };
    let s = (1.0 / ppp.max(0.1)).max(fit * 2.0);
    let img = egui::vec2(w * s, h * s);
    // the point clicked to the middle, but no gap at an edge where the image covers the box
    let axis = |t: f32, len: f32, lo: f32, centre: f32, span: f32| -> (f32, f32) {
        if len <= span {
            return (centre - len / 2.0, 0.5);
        }
        let start = (centre - t.clamp(0.0, 1.0) * len).clamp(lo + span - len, lo);
        (start, (centre - start) / len)
    };
    let (x, u) = axis(u, img.x, area.left(), area.center().x, area.width());
    let (y, v) = axis(v, img.y, area.top(), area.center().y, area.height());
    (egui::Rect::from_min_size(egui::pos2(x, y), img), Some((u, v)))
}

/// Click on the preview: zoom in on the point clicked, or back out; drag pans while zoomed in.
fn preview_input(app: &mut LightcraftApp, ui: &egui::Ui, clicked: bool, resp: &egui::Response, img: egui::Rect) {
    let zoomed = app.merge.zoom.is_some();
    if resp.hovered() {
        let cursor = match (zoomed, resp.dragged()) {
            (false, _) => egui::CursorIcon::ZoomIn,
            (true, false) => egui::CursorIcon::Grab,
            (true, true) => egui::CursorIcon::Grabbing,
        };
        ui.ctx().set_cursor_icon(cursor);
    }
    if clicked {
        app.merge.zoom = if zoomed {
            None
        } else {
            resp.interact_pointer_pos()
                .map(|q| (((q.x - img.left()) / img.width()).clamp(0.0, 1.0), ((q.y - img.top()) / img.height()).clamp(0.0, 1.0)))
        };
    } else if resp.dragged()
        && let Some((u, v)) = app.merge.zoom
    {
        let d = resp.drag_delta();
        app.merge.zoom = Some((u - d.x / img.width(), v - d.y / img.height()));
    }
}

/// The dialog body (options on the left, preview on the right).
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, opts: &mut MergeDialog) {
    let t = crate::theme::Tokens::get(ui.ctx());
    ui.horizontal_top(|ui| {
        // preview
        ui.vertical(|ui| {
            ui.set_width(520.0);
            let box_size = egui::vec2(520.0, 360.0);
            let (rect, _) = ui.allocate_exact_size(box_size, egui::Sense::hover());
            ui.painter().rect_filled(rect, 4.0, t.canvas);
            // The preview is app-painted; the framework senses it (click to zoom, drag to pan, its accessible node), no Tab stop.
            let target = crate::panels::detail::host::live(ui).then(|| {
                let out = crate::panels::detail::host::target(
                    ui,
                    "merge-preview",
                    rect,
                    crate::panels::detail::host::Target::new(crate::i18n::tr("Merge preview")).drag().pointer_only(),
                );
                crate::widgets::register_response("merge.preview", rect, &out.response);
                (out.clicked(), out.response.clone())
            });
            if let Some((tex, size, _, _)) = &app.merge.preview {
                let (tex, size) = (tex.id(), *size);
                let (r, zoom) = preview_rect(rect, size, ui.ctx().pixels_per_point(), app.merge.zoom);
                app.merge.zoom = zoom;
                ui.painter_at(rect).image(tex, r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                if let Some((clicked, resp)) = &target {
                    preview_input(app, ui, *clicked, resp, r);
                }
            }
            if let Some(task) = &app.merge.preview_task {
                let (f, stage) = task.progress.lock().map(|g| g.clone()).unwrap_or_default();
                ui.painter().text(
                    rect.center_bottom() - egui::vec2(0.0, 14.0),
                    egui::Align2::CENTER_CENTER,
                    crate::i18n::tr_format!("{stage}… {:.0}%", f * 100.0, stage = stage),
                    crate::theme::Tokens::role(ui, TypeRole::Body),
                    t.text,
                );
            } else if app.merge.retiring.is_some() || app.merge.final_task.is_some() {
                // A real label, so screen readers hear it; `place` leaves the layout below the preview alone.
                // While a final merge runs no preview starts (`poll`): say it waits, not just that it updates.
                let at = egui::Rect::from_center_size(rect.center_bottom() - egui::vec2(0.0, 14.0), egui::vec2(rect.width(), 20.0));
                let label = if app.merge.retiring.is_some() {
                    crate::i18n::tr("Updating preview…")
                } else {
                    crate::i18n::tr("The preview starts when the running merge finishes")
                };
                let text = egui::RichText::new(label).font(crate::theme::Tokens::role(ui, TypeRole::Body)).color(t.text);
                let status = ui.place(at, egui::Label::new(text).selectable(false));
                if target.is_some() {
                    crate::widgets::announce_live(&status);
                }
            }
            if let Some(e) = &app.merge.error {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, e, crate::theme::Tokens::role(ui, TypeRole::Body), t.text);
            }
            // A previous preview may stay visible while the options change. Only describe
            // inclusions once this preview is current and its replacement has finished.
            let info = app.merge.preview.as_ref().filter(|p| p.2 == *opts && app.merge.preview_task.is_none()).map(|p| &p.3);
            if let Some(info) = info {
                let txt = if opts.is_pano() {
                    crate::i18n::tr_format!(
                        "{} photos · {} · {:.0}° × {:.0}°",
                        info["used"].as_array().map_or(0, Vec::len),
                        info["projection"].as_str().unwrap_or(""),
                        info["fov"][0].as_f64().unwrap_or(0.0),
                        info["fov"][1].as_f64().unwrap_or(0.0)
                    )
                } else {
                    let ev: Vec<String> =
                        info["ev"].as_array().map(|a| a.iter().filter_map(Value::as_f64).map(|v| format!("{v:+.1}")).collect()).unwrap_or_default();
                    crate::i18n::tr_format!("{} photos · exposures {} EV", ev.len(), ev.join(" / "))
                };
                ui.label(egui::RichText::new(txt).color(t.text_dim));
                if let Some(why) = info["linearReason"].as_str().and_then(linear_notice) {
                    ui.add(egui::Label::new(egui::RichText::new(why).color(t.caution)).wrap());
                }
                if opts.is_pano() {
                    omitted_photos(ui, info);
                }
            }
            if opts.is_pano() && !previewed(app, opts) && !last_failed_matches(app, opts) {
                let text = crate::i18n::tr("Merge waits for the preview, which works out the panorama's size");
                let waits = ui.add(egui::Label::new(egui::RichText::new(text).color(t.text_dim)).wrap());
                if !measuring(ui) {
                    crate::widgets::announce_live(&waits);
                }
            }
            smaller_size(app, ui, opts);
        });
        ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.section);
        // Options edit only the dialog draft. Preview invalidation and final merge remain in poll/start_final.
        ui.vertical(|ui| {
            ui.set_width(220.0);
            options(ui, opts, app.merge.ids.len());
        });
    });
}

/// What the dialog says under the preview when the panorama won't fit memory at its full size
/// ([`smaller_notice`]) and, when it can be made smaller, the box that agrees to that
/// ([`MergeState::smaller_agreed`]). A measuring run edits nothing: only a real one answers for the
/// user, as [`options`] writes only the draft of a real one.
fn smaller_size(app: &mut LightcraftApp, ui: &mut egui::Ui, opts: &MergeDialog) {
    let Some(notice) = smaller_notice(forecast(app, opts)) else { return };
    let t = crate::theme::Tokens::get(ui.ctx());
    // it comes with the preview, away from where the user is
    let shown = ui.add(egui::Label::new(egui::RichText::new(notice).color(t.text)).wrap());
    if !measuring(ui) {
        crate::widgets::announce_live(&shown);
    }
    if forecast(app, opts)["refused"].is_null() {
        let mut agreed = app.merge.smaller_agreed;
        check(ui, "check:merge.fitMemory", "Merge at the smaller size", &mut agreed, true);
        if !measuring(ui) {
            app.merge.smaller_agreed = agreed;
        }
    }
}

/// What the dialog says when JPEG (or other display-encoded) brackets are merged without undoing the camera's tone
/// curve: `code` is the merge's `linearReason` (`lightcraft_merge::response::Linear::code`).
fn linear_notice(code: &str) -> Option<&'static str> {
    Some(crate::i18n::tr(match code {
        "noExposureTimes" => "Merged without undoing the camera's tone curve: a photo has no exposure time to measure it with.",
        "sameExposure" => "Merged without undoing the camera's tone curve: the photos have the same exposure, so it can't be measured.",
        "tooFewSamples" => "Merged without undoing the camera's tone curve: the photos have too few smooth areas to measure it.",
        "tooFewLevels" => "Merged without undoing the camera's tone curve: the photos cover too few tones to measure it.",
        "noFit" => "Merged without undoing the camera's tone curve: it could not be measured.",
        "noGain" => "Merged without undoing the camera's tone curve: the photos show no clear curve to undo.",
        "mixed" => "Merged without undoing the camera's tone curve: only some positions are JPEG brackets, and one curve can't serve them all.",
        _ => return None,
    }))
}

/// Both layout systems can measure speculatively. Never publish automation hits or draft edits then.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn register(ui: &egui::Ui, id: impl Into<String>, response: &egui::Response) {
    if !measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

fn check(ui: &mut egui::Ui, id: &str, label: &str, value: &mut bool, enabled: bool) {
    let shown = Checkbox::new(Bind::bound(value)).id_salt(id).label(crate::i18n::tr(label).to_owned()).enabled(enabled).show(ui);
    // The labelled row is the checkbox's hit (box and label), as egui keeps its response: register that, not the box.
    if !measuring(ui) {
        crate::widgets::register_response(id, shown.response.interact_rect, &shown.response);
    }
}

/// One keyboard group per parameter; retain the deghost button ids already used by scripts.
fn choices(ui: &mut egui::Ui, id: &str, label: &str, options: &[(&str, &str)], value: &mut String, horizontal: bool) {
    Text::new(crate::i18n::tr(label).to_owned()).shade(Shade::Muted).show(ui);
    let body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let members = |ui: &mut egui::Ui| {
            for (index, (key, label)) in options.iter().enumerate() {
                let response = Radio::new((*key).to_owned()).id_salt((id, index)).label(crate::i18n::tr(label).to_owned()).show(ui);
                register(ui, format!("button:{id}-{index}"), &response);
            }
        };
        if horizontal {
            ui.horizontal_wrapped(members);
        } else {
            ui.vertical(members);
        }
    };
    // Native columns and SDK containers do not share a flow cursor. Measure in the actual column,
    // then mount once there, rather than filling the enclosing dialog a second time.
    let width = ui.available_width().max(1.0);
    let mut probe = value.clone();
    let child = ui.new_child(
        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY))).sizing_pass().invisible(),
    );
    let size =
        RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(&mut probe)).id_salt(id).measure_in(&child, Proposal::Width(width), body);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
    RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(value)).id_salt(id).show_at(ui, rect, body);
}

/// Only the draft is written here: no preference save, merge job, selection or file operation.
fn options(ui: &mut egui::Ui, opts: &mut MergeDialog, photo_count: usize) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let mut draft = opts.clone();
    if draft.is_pano() {
        choices(
            ui,
            "mergeProjection",
            "Projection",
            &[("auto", "Auto Select"), ("spherical", "Spherical"), ("cylindrical", "Cylindrical"), ("perspective", "Perspective")],
            &mut draft.projection,
            false,
        );
        ui.add_space(gap.row);
        let mut warp = draft.boundary_warp;
        if num(ui, &BOUNDARY_WARP, &mut warp) {
            draft.boundary_warp = warp.round();
        }
        check(ui, "check:merge.fillEdges", "Fill Edges", &mut draft.fill_edges, true);
        check(ui, "check:merge.autoCrop", "Auto Crop", &mut draft.auto_crop, true);
        ui.add_space(gap.row);
    }
    if draft.is_hdr() {
        check(ui, "check:merge.align", "Auto Align", &mut draft.align, true);
        choices(
            ui,
            "mergeDeghost",
            "Deghost Amount",
            &[("none", "None"), ("low", "Low"), ("medium", "Med"), ("high", "High")],
            &mut draft.deghost,
            true,
        );
        if draft.command == "merge.hdr" {
            let enabled = draft.deghost != "none";
            check(ui, "check:merge.showOverlay", "Show Deghost Overlay", &mut draft.show_overlay, enabled);
        }
        if draft.command == "merge.hdrPanorama" {
            let mut bracket = f64::from(draft.bracket);
            if num(ui, &BRACKET, &mut bracket) {
                draft.bracket = bracket.round() as u32;
            }
        }
        ui.add_space(gap.row);
    }
    check(ui, "check:merge.autoSettings", "Auto Settings", &mut draft.auto_settings, true);
    check(ui, "check:merge.stack", "Create Stack", &mut draft.stack, true);
    ui.add_space(gap.item);
    Text::new(crate::i18n::tr_format!("{} photos", photo_count)).shade(Shade::Muted).show(ui);
    if !measuring(ui) {
        *opts = draft;
    }
}

const BOUNDARY_WARP: lightcraft_develop::ControlSpec = lightcraft_develop::ControlSpec {
    id: "merge.boundaryWarp",
    label: "Boundary Warp",
    section: lightcraft_develop::Section::Light,
    min: 0.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: lightcraft_develop::Track::Plain,
};
const BRACKET: lightcraft_develop::ControlSpec = lightcraft_develop::ControlSpec {
    id: "merge.bracket",
    label: "Photos per bracket (0 = auto)",
    section: lightcraft_develop::Section::Light,
    min: 0.0,
    max: 9.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: lightcraft_develop::Track::Plain,
};

/// Keep the product's hover Up/Down shortcut (Shift = five steps) beside the SDK's
/// focused slider navigation. Text editing always owns its own arrow keys.
fn hover_keys(ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, row: egui::Rect, track_key: egui::Id, value: &mut f64) {
    if measuring(ui)
        || !ui.is_enabled()
        || !ui.rect_contains_pointer(row)
        || craft::ui::runtime::focus::focused_rec(ui.ctx()).is_some_and(|focus| focus.stop.text)
    {
        return;
    }
    let (up, down, shift) = ui.input_mut(|input| {
        let shift = input.modifiers.shift;
        let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        (input.consume_key(modifiers, egui::Key::ArrowUp), input.consume_key(modifiers, egui::Key::ArrowDown), shift)
    });
    if up || down {
        // The runtime has already routed a focused slider its own copy of the key.
        // Settle only the matching move for this track: the app owns hovered Up/Down
        // (Shift = 5), while the SDK still owns other axes, editing and accessibility.
        use craft::ui::runtime::{focus, keys};
        if let Some(track) =
            ui.data(|d| d.get_temp::<egui::Id>(track_key)).filter(|id| focus::focused_rec(ui.ctx()).is_some_and(|f| f.stop.id == *id))
        {
            let mut intents = keys::intents_of(ui.ctx(), Some(track), false);
            let took = intents.take_move_where(|mv, mods| {
                mods.extend == shift && !mods.fine && !mods.lead && ((up && mv == keys::NavMove::Up) || (down && mv == keys::NavMove::Down))
            });
            if took.is_some() {
                keys::settle(ui.ctx(), Some(track), &intents);
            }
        }
        *value = crate::widgets::nudged(spec, *value, if up { 1.0 } else { -1.0 } * if shift { 5.0 } else { 1.0 });
    }
    let (dx, dy) = ui.input(|input| (input.smooth_scroll_delta.x, input.smooth_scroll_delta.y));
    let key = ui.scope_id().with(("merge-side-wheel", spec.id));
    if dx.abs() <= dy.abs() {
        ui.data_mut(|data| data.remove::<f32>(key));
        return;
    }
    ui.input_mut(|input| input.smooth_scroll_delta = egui::Vec2::ZERO);
    let unit = crate::theme::WHEEL_LINE_POINTS;
    let remainder = ui.data(|data| data.get_temp::<f32>(key)).unwrap_or(0.0);
    let total = (remainder + dx).clamp(-10.0 * unit, 10.0 * unit);
    let steps = (total / unit).trunc();
    ui.data_mut(|data| data.insert_temp(key, total - steps * unit));
    if steps != 0.0 {
        *value = crate::widgets::nudged(spec, *value, f64::from(steps));
    }
}

fn num(ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, value: &mut f64) -> bool {
    let before = *value;
    let mut current = before;
    let label = ui.label(crate::i18n::tr(spec.label));
    // The caption resets the value on a double click: the framework senses it, as a pointer-only target.
    if !measuring(ui) {
        let caption = crate::panels::detail::host::target(
            ui,
            ("merge-caption", spec.id),
            label.rect,
            crate::panels::detail::host::Target::new(crate::i18n::tr(spec.label)).pointer_only(),
        );
        crate::widgets::register_response(format!("sliderLabel:{}", spec.id), label.rect, &caption.response);
        if caption.double_clicked() {
            current = spec.default;
        }
    }
    let row = egui::Rect::from_min_max(label.rect.min, egui::pos2(ui.max_rect().right(), ui.cursor().min.y + 24.0));
    let track_key = ui.scope_id().with(("merge-focused-track", spec.id));
    hover_keys(ui, spec, row, track_key, &mut current);
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 72.0).max(1.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::hover());
        let record_id = ui.scope_id().with(("merge-track", spec.id));
        let (shown, record) = craft::ui::runtime::inspect::record(ui, record_id, |ui| {
            Slider::new(Bind::bound(&mut current).reset(spec.default), spec.min..=spec.max)
                .id_salt(("merge-slider", spec.id))
                .label(crate::i18n::tr(spec.label))
                .step(spec.step)
                // LightCraft's slider keys: Shift steps five times, as the develop sliders do (`widgets::slider`).
                .key_policy(craft::ui::runtime::keys::ScalarKeyPolicy::new(spec.step).model_step(spec.step).shift_factor(5.0))
                .show_at(ui, rect)
        });
        // Automation fractions describe the value span, which runs between the endpoint thumb centres.
        let half_thumb = record
            .as_ref()
            .and_then(|record| {
                record.hits.iter().find(|hit| hit.owner == shown.response.id && hit.part.is_some_and(|part| part.key == Slider::THUMB))
            })
            .map_or(0.0, |hit| hit.bounds.width() * 0.5);
        let span = shown.response.rect.shrink2(egui::vec2(half_thumb, 0.0));
        if !measuring(ui) {
            ui.data_mut(|d| d.insert_temp(track_key, shown.response.id));
            crate::widgets::register_response(format!("slider:{}", spec.id), span, &shown.response);
        }
        let mut exact = Some(current);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 24.0), egui::Sense::hover());
        let shown = NumberField::new(crate::i18n::tr(spec.label), Bind::bound(&mut exact).reset(Some(spec.default)))
            .id_salt(("merge-number", spec.id))
            .range(spec.min..=spec.max)
            .step(spec.step)
            .snap_typed(true)
            .commit_decimals(spec.decimals as usize)
            .fixed_decimals(spec.decimals as usize)
            .show_at(ui, rect);
        register(ui, format!("sliderValue:{}", spec.id), &shown.response);
        register(ui, format!("sliderField:{}", spec.id), &shown.response);
        // A field's Escape abandons its draft, not the whole merge dialog.
        if !measuring(ui) && shown.events.iter().any(|event| matches!(event, craft::behavior::EditEvent::Cancel { .. })) {
            crate::widgets::take_escape(ui.ctx());
        }
        if let Some(exact) = exact.filter(|v| v.is_finite()) {
            current = exact;
        }
    });
    if !measuring(ui) {
        *value = current;
    }
    *value != before
}

#[cfg(test)]
#[path = "merge_sdk155_tests.rs"]
mod merge_sdk155_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with_merge_dialog() -> (LightcraftApp, MergeDialog) {
        use lightcraft_catalog::{Op, Photo, Source};

        let mut session = lightcraft_engine::Session::new();
        let ids: Vec<_> = ["one.jpg", "two.jpg"]
            .into_iter()
            .map(|name| {
                let id = session.catalog.alloc_photo_id();
                let photo = Photo::new(id, Source::File { path: name.into() }, name, "JPEG", 600, 400, "2026-01-14T05:58:48");
                session.commit("fixture", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
                id
            })
            .collect();
        let mut app = LightcraftApp::new(session, crate::Services { local_places: Some(vec![]), ..Default::default() });
        app.merge.named = ids.clone();
        app.merge.ids = ids;
        let opts = MergeDialog::for_command("merge.hdr");
        app.ui.dialog = Some(crate::state::Dialog::Merge { opts: opts.clone() });
        (app, opts)
    }

    #[test]
    fn switching_libraries_closes_the_merge_dialog_and_retires_its_preview() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, opts) = app_with_merge_dialog();
        let mut preview = MergeTask::prepare(&app, &opts, &app.merge.ids, &app.merge.named, true).unwrap();
        let cancelled = preview.cancel.clone();
        let (_hold_preview, rx) = channel();
        preview.rx = Some(rx);
        app.merge.preview_task = Some(preview);
        let library = app.session.library_generation();

        app.run("app.openLibrary", json!({"path": dir.path()})).unwrap();

        assert_ne!(app.session.library_generation(), library);
        assert!(app.ui.dialog.is_none());
        assert!(app.merge.ids.is_empty());
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(app.merge.preview_task.is_none() && app.merge.retiring.is_some());
    }

    #[test]
    fn the_final_merge_waits_for_a_paused_preview_to_retire() {
        let (mut app, opts) = app_with_merge_dialog();
        let mut preview = MergeTask::prepare(&app, &opts, &app.merge.ids, &app.merge.named, true).unwrap();
        let preview_cancel = preview.cancel.clone();
        let (finish_preview, rx) = channel();
        preview.rx = Some(rx);
        app.merge.preview_task = Some(preview);

        assert!(crate::panels::settings::can_switch_library(&app).is_ok(), "a preview alone permits switching");
        start_final(&mut app, &opts).unwrap();
        assert!(crate::panels::settings::can_switch_library(&app).is_err(), "a waiting final merge blocks switching");
        assert!(preview_cancel.load(Ordering::Relaxed));
        assert!(!app.session.activity.list().is_empty(), "the waiting merge is already cancellable");
        let (read, read_started) = channel();
        let final_task = app.merge.final_task.as_mut().unwrap();
        assert!(final_task.rx.is_none(), "final planning must not start while the preview is alive");
        final_task.job.read = Arc::new(move |_| {
            let _ = read.send(());
            Err("fixture read".into())
        });
        let ctx = egui::Context::default();
        poll(&mut app, &ctx);
        assert!(app.merge.retiring.is_some() && app.merge.preview_task.is_none());
        assert!(app.merge.final_task.as_ref().unwrap().rx.is_none());

        assert!(
            finish_preview
                .send(Ok(MergeOutput { dng: Vec::new(), preview: Some(lightcraft_raster::Rgba8::new(1, 1)), crop: None, info: Value::Null }))
                .is_ok()
        );
        poll(&mut app, &ctx);
        assert!(app.merge.retiring.is_none() && app.merge.preview_task.is_none());
        assert!(app.merge.preview_pixels.is_none(), "the cancelled preview's result was discarded");
        read_started.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }

    /// The user agrees to a size only when the notice shows it is another than the full one.
    #[test]
    fn the_smaller_notice_tells_the_two_sizes_apart() {
        for (made, full) in [(2.4, 6.1), (2.42, 2.44), (19.99, 20.0), (39.7, 40.2), (99.0, 100.0)] {
            let notice = smaller_notice(&json!({"megapixels": made, "nativeMegapixels": full, "limit": "memory"})).unwrap();
            let sizes: Vec<&str> = notice.split(" MP").filter_map(|s| s.rsplit(' ').next()).filter(|s| s.parse::<f64>().is_ok()).collect();
            assert!(sizes.len() == 2 && sizes[0] != sizes[1], "{notice}");
        }
    }

    /// The full size it names is one more memory would give, not the photos' resolution past the largest a panorama can be.
    #[test]
    fn the_smaller_notice_names_the_largest_size_the_panorama_can_have() {
        let notice = smaller_notice(&json!({"megapixels": 400.0, "nativeMegapixels": 600.0, "fullMegapixels": 512.0, "limit": "memory"})).unwrap();
        assert!(notice.contains("512 MP") && !notice.contains("600"), "{notice}");
    }

    /// A merge refused once its dialog has closed, for memory that dropped since its preview, says why where any failed
    /// merge does; the dialog isn't opened again over what the user is doing by then.
    #[test]
    fn a_merge_refused_in_the_background_says_why_and_leaves_the_dialog_closed() {
        let (mut app, opts) = app_with_merge_dialog();
        app.ui.dialog = None;
        let mut task = MergeTask::prepare(&app, &opts, &app.merge.ids, &app.merge.named, false).unwrap();
        let (refuse, rx) = channel();
        task.rx = Some(rx);
        app.merge.final_task = Some(task);
        let why = "not enough memory for this panorama, and open the merge again";
        assert!(refuse.send(Err(why.into())).is_ok());
        poll(&mut app, &egui::Context::default());
        assert!(app.merge.final_task.is_none() && app.ui.dialog.is_none());
        assert!(app.ui.toast.as_ref().is_some_and(|t| t.0.contains(why)), "{:?}", app.ui.toast.as_ref().map(|t| &t.0));
    }

    #[test]
    fn the_dialog_says_the_preview_waits_for_a_running_merge() {
        use crate::headless::Headless;

        let (mut app, opts) = app_with_merge_dialog();
        let mut final_task = MergeTask::prepare(&app, &opts, &app.merge.ids, &app.merge.named, false).unwrap();
        let (_hold_final, rx) = channel();
        final_task.rx = Some(rx);
        app.merge.final_task = Some(final_task);
        let mut view = Headless::new(app, [1400.0, 1000.0], 1.0);
        for _ in 0..4 {
            view.step();
        }
        let waits = |view: &Headless| view.painted_text().iter().any(|t| t.contains("The preview starts when the running merge finishes"));
        assert!(waits(&view), "{:?}", view.painted_text());
        assert!(view.app.merge.preview_task.is_none(), "no preview starts while the merge runs");
        view.app.merge.final_task = None;
        for _ in 0..4 {
            view.step();
        }
        assert!(!waits(&view), "the notice goes when the merge has ended");
    }

    #[test]
    fn a_batch_that_cannot_start_discards_its_remaining_sets() {
        use lightcraft_catalog::{Op, Photo, Source};

        let mut session = lightcraft_engine::Session::new();
        let ids: Vec<_> = ["a1.jpg", "a2.jpg", "b1.jpg", "b2.jpg"]
            .into_iter()
            .map(|name| {
                let id = session.catalog.alloc_photo_id();
                let photo = Photo::new(id, Source::Demo { scene: 0 }, name, "JPEG", 600, 400, "2026-01-14T05:58:48");
                session.commit("fixture", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
                id
            })
            .collect();
        for set in ids.chunks(2) {
            let op = session.catalog.group_ops(set[0], set, true).unwrap();
            session.commit("fixture", op).unwrap();
        }
        assert_eq!(session.catalog.bracket_sets(&ids).len(), 2);
        let mut app = LightcraftApp::new(session, crate::Services { local_places: Some(vec![]), ..Default::default() });

        let error = start_batch(&mut app, &json!({"ids": ids})).unwrap_err();
        assert!(error.contains("Photo Merge needs photo files"), "{error}");
        assert!(app.merge.final_task.is_none());
        assert!(app.merge.batch.is_empty());
    }

    /// A batch cancelled when its running merge is already done, and only not collected yet: that merge is added, and
    /// the next set isn't started.
    #[test]
    fn cancelling_a_batch_as_a_merge_ends_stops_the_sets_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for (i, bytes) in lightcraft_merge::synth::bracket_dngs(96, 64, &[-2.0, 0.0, -1.0, 1.0]).unwrap().into_iter().enumerate() {
            let path = dir.path().join(format!("{i}.dng"));
            std::fs::write(&path, bytes).unwrap();
            paths.push(path.to_string_lossy().into_owned());
        }
        let mut session = lightcraft_engine::Session::new().with_fs();
        let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
        let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        for set in ids.chunks(2) {
            session.execute("stack.group", &json!({"ids": set})).unwrap();
        }
        let mut app = LightcraftApp::new(session, crate::Services { local_places: Some(vec![]), ..Default::default() });
        assert_eq!(start_batch(&mut app, &json!({"ids": ids})).unwrap()["sets"], 2);
        let task = app.merge.final_task.as_mut().unwrap();
        let output = task.rx.take().unwrap().recv().unwrap();
        assert!(output.is_ok(), "{:?}", output.err());
        let (tx, rx) = channel();
        tx.send(output).unwrap();
        task.rx = Some(rx);
        task.cancel.store(true, Ordering::Relaxed);
        poll(&mut app, &egui::Context::default());
        assert_eq!(app.session.catalog.len(), ids.len() + 1, "the finished merge is added");
        assert!(app.merge.final_task.is_none() && app.merge.batch.is_empty(), "no other set is merged");
    }

    fn area() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(520.0, 360.0))
    }

    #[test]
    fn the_preview_fits_until_clicked() {
        let (r, zoom) = preview_rect(area(), [1024, 683], 1.0, None);
        assert_eq!(zoom, None);
        assert!((r.width() - 520.0).abs() < 0.5 && r.height() < 360.0 && (r.center() - area().center()).length() < 0.5, "{r:?}");
    }

    /// Like Lightroom's: a click zooms in to one preview pixel per screen pixel on the point clicked.
    #[test]
    fn a_click_zooms_in_on_the_point_clicked() {
        // a panorama preview, wide enough that one pixel per pixel is more than twice the fitted size
        let (r, zoom) = preview_rect(area(), [1600, 1000], 1.0, Some((0.4, 0.55)));
        assert_eq!(r.size(), egui::vec2(1600.0, 1000.0));
        let (u, v) = zoom.unwrap();
        assert!((u - 0.4).abs() < 1e-4 && (v - 0.55).abs() < 1e-4, "{u} {v}");
        let at = r.min + egui::vec2(r.width() * 0.4, r.height() * 0.55);
        assert!((at - area().center()).length() < 0.5, "the point clicked is in the middle: {at:?}");
        // on a Retina screen, one preview pixel per physical pixel, but always at least twice the fitted size
        let (r, _) = preview_rect(area(), [1024, 683], 2.0, Some((0.5, 0.5)));
        assert!((r.width() - 1040.0).abs() < 0.5, "{r:?}");
    }

    /// Zoomed in near a corner (or panned past it), the image still covers the box.
    #[test]
    fn a_zoomed_preview_stays_over_the_box() {
        for p in [(0.0, 0.0), (1.0, 1.0), (-3.0, 7.0)] {
            let (r, zoom) = preview_rect(area(), [1024, 683], 1.0, Some(p));
            assert!(r.contains_rect(area()), "{p:?}: {r:?}");
            let (u, v) = zoom.unwrap();
            assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v), "{p:?}: {u} {v}");
        }
        // a wide panorama is shorter than the box: centred up and down
        let (r, _) = preview_rect(area(), [1024, 120], 1.0, Some((0.9, 0.0)));
        assert!((r.center().y - area().center().y).abs() < 0.5 && r.left() < area().left() && r.right() >= area().right(), "{r:?}");
    }

    #[test]
    fn completed_panorama_reports_its_actual_inclusion_count() {
        for (what, used, omitted) in
            [("Panorama", vec![71, 9], vec![401]), ("HDR panorama", vec![71, 9, 401, 3], vec![6, 12]), ("Panorama", vec![1, 2], vec![])]
        {
            let info = json!({"used": used, "omitted": omitted.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()});
            let message = added_message(what, &info);
            let mut lines = message.lines();
            assert_eq!(lines.next(), Some(added_message(what, &Value::Null).as_str()));
            let count = lines.next().expect("the completion message reports inclusion");
            let numbers = count.split_whitespace().filter_map(|word| word.parse::<usize>().ok());
            assert!(numbers.eq([used.len(), used.len() + omitted.len()]), "{count}");
        }
    }

    /// Issue #1455: a panorama held to the computer's memory, or to the largest size, says so.
    #[test]
    fn a_smaller_panorama_says_why() {
        let added = |info: Value| added_message("Panorama", &info);
        assert_eq!(
            added(json!({"limit": "memory", "megapixels": 166.2, "nativeMegapixels": 194.0})),
            "Panorama merge added at 166 MP: its full size, 194 MP, needs more memory than this computer has"
        );
        let free = added(json!({"limit": "memory", "memoryBound": "available", "megapixels": 166.2, "nativeMegapixels": 194.0}));
        assert_eq!(free, "Panorama merge added at 166 MP: its full size, 194 MP, needs more memory than was free when it started");
        assert_ne!(free, added(json!({"limit": "memory", "memoryBound": "total", "megapixels": 166.2, "nativeMegapixels": 194.0})));
        assert_eq!(
            added(json!({"limit": "size", "megapixels": 512.0, "nativeMegapixels": 700.4})),
            "Panorama merge added at 512 MP, the largest a panorama can be (its full size is 700 MP)"
        );
        assert_eq!(added(json!({"limit": null, "megapixels": 90.0, "nativeMegapixels": 90.0})), "Panorama merge added");
        assert_eq!(added(json!({"limit": "asked", "megapixels": 20.0, "nativeMegapixels": 90.0})), "Panorama merge added");
        assert_eq!(added_message("HDR", &json!({"ev": [0.0]})), "HDR merge added");
    }
}

#[cfg(test)]
#[path = "merge_parent_flow_tests.rs"]
mod merge_parent_flow_tests;
