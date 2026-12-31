//! The file size at the top of the Export dialog: a few of the photos are exported in memory with the dialog's settings, on a
//! worker thread, once they have been left alone for a moment. The figure is updated after each one. Nothing is written.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Weak};

use lightcraft_catalog::PhotoId;
use lightcraft_engine::export::{
    ExportOptions, MEMORY_RETRIES, NO_MEMORY, NO_PHOTOS, NO_SUCH_PHOTO, NOT_DEFRINGED, NOT_DENOISED, ONLINE_ONLY, PREVIEW_NOT_ALLOWED, SizeBasis,
    SizeEstimate, SizeJob, TOO_LARGE, UNKNOWN_ORIGINAL_SIZE, prepare_size_estimate, sampled_photos, size_inputs,
};
use serde_json::Value;

use super::{LightcraftApp, Tokens};

/// How long the settings stay as they are before a photo is rendered (seconds): a slider drag asks once, at its end.
const SETTLE: f64 = 0.6;

/// How long an estimate there was no memory for, or an original to download, waits before it is tried again (seconds).
const RETRY: f64 = 5.0;

/// The estimate's own failure to finish.
const STOPPED: &str = "the estimate stopped";

/// The params that name and place files, and so don't change their size.
const NOT_SIZE: [&str; 7] = ["naming", "startNumber", "destinationMode", "subfolder", "conflict", "addToPhotos", "photosAlbum"];

/// What the worker sends: the estimate as it stands after each photo, then the answer, with the job when it left photos
/// out that are worth another try.
enum Sent {
    Sofar(SizeEstimate),
    Done(Result<Option<SizeEstimate>, String>, Option<Box<SizeJob>>),
}

struct Run {
    rx: Receiver<Sent>,
    cancel: Arc<AtomicBool>,
    /// Whether it only looks again at photos left out: the size shown stays until it is done.
    again: bool,
}

/// The selection in the export's order, and what it was worked out from: the library, the visible list's generation and
/// the selection as it was made.
struct Order {
    of: (u64, u64, Vec<PhotoId>),
    ids: Arc<[PhotoId]>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The estimate shown, under way or waited for.
#[derive(Default)]
pub(crate) struct Sizing {
    /// What it is of: the photos and the settings, and since when they are so (seconds of app time).
    of: Option<(u64, f64)>,
    run: Option<Run>,
    done: Option<Result<SizeEstimate, String>>,
    /// When to try again (seconds of app time), after a refusal that can pass, and how often it has been for memory.
    again: Option<f64>,
    tries: u32,
    /// The job of the size shown, with the photos it left out that are to be tried again.
    left: Option<Box<SizeJob>>,
    order: Option<Order>,
    /// The last [`size_inputs`], and what it was worked out for.
    inputs: Option<(u64, u64)>,
    /// Alive while a worker runs, a stopped one too: it finishes the photo it is on.
    worker: Weak<()>,
}

impl Sizing {
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<&Result<SizeEstimate, String>> {
        self.done.as_ref()
    }

    /// Take `result` at `now`, of a job that has `left` photos out: what is shown, and whether it is tried again.
    fn take(&mut self, result: Result<SizeEstimate, String>, left: Option<Box<SizeJob>>, now: f64) {
        let refused = |why: &str| matches!(&result, Err(e) if e == why);
        let busy = self.tries < MEMORY_RETRIES && refused(NO_MEMORY);
        // (a download can happen at any time, and only the worker may ask the disk whether it has; a job that left photos
        // out counts its own tries for memory)
        let retry = busy || refused(ONLINE_ONLY) || (result.is_ok() && left.is_some());
        self.tries += u32::from(busy);
        self.left = left.filter(|_| retry && result.is_ok());
        (self.again, self.done, self.run) = (retry.then_some(now + RETRY), Some(result), None);
    }

    /// The selection's order as it was last worked out.
    #[cfg(test)]
    pub(crate) fn order(&self) -> Option<Arc<[PhotoId]>> {
        self.order.as_ref().map(|order| order.ids.clone())
    }

    /// As if there had been no memory for the estimate shown, and it was time to try again.
    #[cfg(test)]
    pub(crate) fn refuse(&mut self) {
        self.take(Err(NO_MEMORY.to_owned()), None, -RETRY);
    }

    /// As if a stopped render were still under way, until the token is dropped.
    #[cfg(test)]
    pub(crate) fn occupy(&mut self) -> Arc<()> {
        let token = Arc::new(());
        self.worker = Arc::downgrade(&token);
        token
    }

    #[cfg(test)]
    pub(crate) fn retries_pending(&self) -> bool {
        self.again.is_some()
    }
}

/// The selection in the export's order, worked out again only when the selection or the visible list has changed: that
/// takes a pass over the whole list. One photo has no order.
fn export_order(app: &mut LightcraftApp) -> Arc<[PhotoId]> {
    match app.session.selection.ids.as_slice() {
        [] => return app.session.active().into_iter().collect(),
        [id] => return Arc::from([*id]),
        _ => {}
    }
    let (library, visible) = (app.session.library_generation(), app.session.visible_shared().0);
    let selected = &app.session.selection.ids;
    if let Some(Order { of: (l, v, s), ids }) = &app.export_size.order
        && (*l, *v) == (library, visible)
        && s == selected
    {
        return ids.clone();
    }
    let selected = selected.clone();
    let ids: Arc<[PhotoId]> = crate::control::export_selection(app).into();
    app.export_size.order = Some(Order { of: (library, visible, selected), ids: ids.clone() });
    ids
}

/// Which photos, in the export's order, and settings an estimate is for.
fn key(app: &mut LightcraftApp, params: &Value, ids: &[PhotoId]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut params = params.clone();
    if let Some(o) = params.as_object_mut() {
        o.retain(|k, _| !NOT_SIZE.contains(&k.as_str()));
    }
    params.to_string().hash(&mut h);
    ids.hash(&mut h);
    // what of the catalog decides the size, read again only after a change: background work changes it all the time
    let changed = {
        let mut c = h.clone();
        app.session.catalog.revision.hash(&mut c);
        c.finish()
    };
    let inputs = match app.export_size.inputs {
        Some((of, inputs)) if of == changed => inputs,
        _ => size_inputs(&app.session, ids, &ExportOptions::from_json(&params)),
    };
    app.export_size.inputs = Some((changed, inputs));
    inputs.hash(&mut h);
    // (a private saved location takes a photo's location out of its file)
    app.session.map.locations.revision().hash(&mut h);
    // what each rendered photo waits for
    let rendered = ExportOptions::from_json(&params).format.is_rendered();
    for id in sampled_photos(ids) {
        // (its denoised picture and its AI Defringe correction)
        if rendered {
            (app.session.denoise_photo_state(id) == lightcraft_engine::denoise::PhotoState::Ready).hash(&mut h);
            app.session.aidefringe_held(id).hash(&mut h);
        }
        // and its original or smart preview may come back (cached answers: nothing here waits on a disk)
        let media = &app.session.media;
        if let Some(p) = app.session.catalog.photo(id)
            && p.library_file().is_some_and(|f| media.availability.is_offline(f))
        {
            media.smart_dir.as_ref().is_some_and(|dir| media.smart_availability.exists(dir, p)).hash(&mut h);
        }
    }
    h.finish()
}

fn start(app: &mut LightcraftApp, ctx: &egui::Context, params: &Value, ids: &[PhotoId]) -> Result<Run, String> {
    // the photos left out of the size shown, or a new estimate
    let left = app.export_size.left.take();
    let again = left.is_some();
    let mut job = match left {
        Some(job) => job,
        None => Box::new(prepare_size_estimate(&mut app.session, ids, &ExportOptions::from_json(params))?),
    };
    let alive = Arc::new(());
    app.export_size.worker = Arc::downgrade(&alive);
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (stop, repaint) = (cancel.clone(), ctx.clone());
    std::thread::Builder::new()
        .name("lc-export-size".into())
        .spawn(move || {
            let done = job.run(&stop, |size| {
                let _ = tx.send(Sent::Sofar(size));
                repaint.request_repaint();
            });
            let left = [ONLINE_ONLY, NO_MEMORY].iter().any(|why| job.waits_for(why)).then_some(job);
            let _ = tx.send(Sent::Done(done, left));
            // before the repaint, which starts an estimate that waits for this one
            drop(alive);
            repaint.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(Run { rx, cancel, again })
}

/// `count`, the number of photos at the top of the dialog, with the size after it in the same label, where it takes no
/// room and stays in view: for the dialog's `params` and its captured `photos` (`None`: the selection).
pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, count: String, params: &Value, photos: Option<&[PhotoId]>) {
    // the browser build has no threads to render on
    if cfg!(target_arch = "wasm32") {
        ui.label(egui::RichText::new(count).color(t.text_dim));
        return;
    }
    let measuring = craft::ui::runtime::measure::active(ui.ctx()) || ui.is_sizing_pass();
    if !measuring {
        update(app, ui.ctx(), params, photos);
    }
    let (text, why) = match &app.export_size.done {
        None => (crate::i18n::tr("calculating the file size…").to_owned(), None),
        Some(Err(e)) => (crate::i18n::tr("file size not available").to_owned(), Some(reason(e))),
        Some(Ok(size)) => {
            let bytes = crate::panels::right::human_size(size.bytes);
            let why = match size.basis {
                SizeBasis::Measured => None,
                SizeBasis::Projected => Some(crate::i18n::tr_format!(
                    "Projected from {sampled} of {photos} photos. Photos with more detail take more room.",
                    sampled = size.sampled,
                    photos = size.photos
                )),
                SizeBasis::Originals => Some(crate::i18n::tr("The size of the original files, without their XMP sidecars.").to_owned()),
            };
            let text = if why.is_some() { crate::i18n::tr_format!("about {size}", size = bytes) } else { bytes };
            (text, why)
        }
    };
    let visible = format!("{count} · {text}");
    let shown = ui.label(egui::RichText::new(&visible).color(t.text_dim));
    if !measuring {
        crate::widgets::register_response("label:exportFileSize", shown.rect, &shown);
        // (read out once: not after every photo, nor again while a refusal or a photo left out is retried)
        if app.export_size.run.as_ref().is_none_or(|run| run.again) || matches!(app.export_size.done, Some(Err(_))) {
            crate::widgets::announce_live(&shown);
        }
        // the reason in the tooltip is read and announced with the text
        if let Some(why) = &why {
            shown.ctx.accesskit_node_builder(shown.id, |node| node.set_value(format!("{visible}. {why}")));
        }
    }
    if let Some(why) = why {
        shown.on_hover_text(why);
    }
}

/// Why there is no size, in the interface's language. An error of the export's own is shown as it is.
fn reason(e: &str) -> String {
    use crate::i18n::tr;
    match e {
        NO_MEMORY => tr("there is not enough free memory to work it out"),
        TOO_LARGE => tr("the photo is too large to work it out"),
        NOT_DENOISED => tr("AI Denoise has not run on the first photo yet: open that photo to run it"),
        NOT_DEFRINGED => tr("AI Defringe has not run on the first photo yet: open that photo to run it"),
        ONLINE_ONLY => tr("the first photo's original is online only: download it to see the size"),
        NO_PHOTOS => tr("no photos to export"),
        NO_SUCH_PHOTO => tr("no such photo"),
        UNKNOWN_ORIGINAL_SIZE => tr("the size of an original is not known"),
        PREVIEW_NOT_ALLOWED => {
            return crate::i18n::tr_format!("turn on “{option}” to see the size", option = tr(super::ALLOW_PREVIEW_ONLY_LABEL));
        }
        STOPPED => tr("the estimate stopped"),
        other => other,
    }
    .to_owned()
}

/// Every frame, whatever is drawn: forget the estimate once the dialog is closed. A render for it that waits is of no use,
/// and would hold the memory an export needs.
pub(crate) fn forget_when_closed(app: &mut LightcraftApp) {
    if !matches!(app.ui.dialog, Some(crate::state::Dialog::Export { .. })) {
        let worker = std::mem::take(&mut app.export_size.worker);
        app.export_size = Sizing { worker, ..Default::default() };
    }
}

/// Take a finished estimate; start one for settings that have settled; drop one for settings that changed.
fn update(app: &mut LightcraftApp, ctx: &egui::Context, params: &Value, photos: Option<&[PhotoId]>) {
    let order;
    let ids = match photos {
        Some(photos) => photos,
        None => {
            order = export_order(app);
            &order
        }
    };
    let (now, key) = (app.tick_now(), key(app, params, ids));
    if app.export_size.of.is_none_or(|(of, _)| of != key) {
        let old = std::mem::take(&mut app.export_size);
        app.export_size = Sizing { of: Some((key, now)), inputs: old.inputs, order: old.order, worker: old.worker, ..Default::default() };
    }
    // (what it said stays while another try is under way)
    if app.export_size.done.is_some() && app.export_size.run.is_none() {
        match app.export_size.again.map(|at| at - now) {
            None => return,
            Some(left) if left > 0.0 => return ctx.request_repaint_after(std::time::Duration::from_secs_f64(left)),
            Some(_) => {}
        }
    }
    let (mut result, mut left) = (None, None);
    while let Some(run) = app.export_size.run.as_ref() {
        match run.rx.try_recv() {
            Ok(Sent::Sofar(_)) if run.again => {}
            Ok(Sent::Sofar(size)) => app.export_size.done = Some(Ok(size)),
            Err(TryRecvError::Empty) => return,
            Ok(Sent::Done(Ok(Some(size)), job)) => (result, left) = (Some(Ok(size)), job),
            Ok(Sent::Done(Ok(None), _)) | Err(TryRecvError::Disconnected) => result = Some(Err(STOPPED.to_owned())),
            Ok(Sent::Done(Err(e), _)) => result = Some(Err(e)),
        }
        if result.is_some() {
            break;
        }
    }
    if let Some(result) = result {
        app.export_size.take(result, left, now);
        if app.export_size.again.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(RETRY));
        }
        return;
    }
    let left = app.export_size.of.map_or(0.0, |(_, since)| since + SETTLE - now);
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        return;
    }
    // one render at a time: a stopped one finishes its photo first, and its worker repaints when it has
    if app.export_size.worker.strong_count() > 0 {
        return;
    }
    app.export_size.again = None;
    match start(app, ctx, params, ids) {
        Ok(run) => app.export_size.run = Some(run),
        Err(e) => app.export_size.take(Err(e), None, now),
    }
}
