//! The file size at the top of the Export dialog: the first photo is exported in memory with the dialog's settings, on a worker
//! thread, once they have been left alone for a moment. Nothing is written.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lightcraft_catalog::PhotoId;
use lightcraft_engine::export::{ExportOptions, NO_MEMORY, SizeBasis, SizeEstimate, prepare_size_estimate};
use serde_json::Value;

use super::{LightcraftApp, Tokens};

/// How long the settings stay as they are before the photo is rendered (seconds): a slider drag asks once, at its end.
const SETTLE: f64 = 0.6;

/// How long an estimate there was no memory for waits before it is tried again (seconds).
const RETRY: f64 = 5.0;

/// The params that name and place files, and so don't change their size.
const NOT_SIZE: [&str; 7] = ["naming", "startNumber", "destinationMode", "subfolder", "conflict", "addToPhotos", "photosAlbum"];

struct Run {
    rx: Receiver<Result<Option<SizeEstimate>, String>>,
    cancel: Arc<AtomicBool>,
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
    /// When to try again (seconds of app time), after there was no memory for it.
    again: Option<f64>,
}

impl Sizing {
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<&Result<SizeEstimate, String>> {
        self.done.as_ref()
    }

    /// As if there had been no memory for the estimate shown, and it was time to try again.
    #[cfg(test)]
    pub(crate) fn refuse(&mut self) {
        (self.done, self.again) = (Some(Err(NO_MEMORY.to_owned())), Some(0.0));
    }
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
    // (a private saved location takes a photo's location out of its file)
    (app.session.catalog.revision, app.session.map.locations.revision()).hash(&mut h);
    ids.hash(&mut h);
    // (the first photo is not rendered before its denoised picture and its AI Defringe correction are made)
    ids.first().map(|id| app.session.denoise_photo_state(*id) == lightcraft_engine::denoise::PhotoState::Ready).hash(&mut h);
    let defringed = ids.first().map(|id| matches!(app.session.aidefringe_state(*id), lightcraft_engine::aidefringe::PhotoState::Ready { .. }));
    defringed.hash(&mut h);
    h.finish()
}

fn start(app: &mut LightcraftApp, ctx: &egui::Context, params: &Value, ids: &[PhotoId]) -> Result<Run, String> {
    let job = prepare_size_estimate(&mut app.session, ids, &ExportOptions::from_json(params))?;
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (stop, repaint) = (cancel.clone(), ctx.clone());
    std::thread::Builder::new()
        .name("lc-export-size".into())
        .spawn(move || {
            let _ = tx.send(job.run(&stop));
            repaint.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(Run { rx, cancel })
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
        Some(Err(e)) => (crate::i18n::tr("file size not available").to_owned(), Some(e.clone())),
        Some(Ok(size)) => {
            let bytes = crate::panels::right::human_size(size.bytes);
            let why = match size.basis {
                SizeBasis::Measured => None,
                SizeBasis::Projected => Some("Projected from the first photo. Photos with more detail take more room."),
                SizeBasis::Originals => Some("The size of the original files, without their XMP sidecars."),
            };
            let text = if why.is_some() { crate::i18n::tr_format!("about {size}", size = bytes) } else { bytes };
            (text, why.map(|why| crate::i18n::tr(why).to_owned()))
        }
    };
    let mut shown = ui.label(egui::RichText::new(format!("{count} · {text}")).color(t.text_dim));
    if let Some(why) = why {
        shown = shown.on_hover_text(why);
    }
    if !measuring {
        crate::widgets::register_response("label:exportFileSize", shown.rect, &shown);
        crate::widgets::announce_live(&shown);
    }
}

/// Every frame, whatever is drawn: forget the estimate once the dialog is closed. A render for it that waits is of no use,
/// and would hold the memory an export needs.
pub(crate) fn forget_when_closed(app: &mut LightcraftApp) {
    if !matches!(app.ui.dialog, Some(crate::state::Dialog::Export { .. })) {
        app.export_size = Default::default();
    }
}

/// Take a finished estimate; start one for settings that have settled; drop one for settings that changed.
fn update(app: &mut LightcraftApp, ctx: &egui::Context, params: &Value, photos: Option<&[PhotoId]>) {
    let ids = photos.map_or_else(|| crate::control::export_selection(app), <[PhotoId]>::to_vec);
    let (now, key) = (app.tick_now(), key(app, params, &ids));
    if app.export_size.of.is_none_or(|(of, _)| of != key) {
        app.export_size = Sizing { of: Some((key, now)), ..Default::default() };
    }
    // (what it said stays while another try is under way)
    if app.export_size.done.is_some() && app.export_size.run.is_none() {
        match app.export_size.again.map(|at| at - now) {
            None => return,
            Some(left) if left > 0.0 => return ctx.request_repaint_after(std::time::Duration::from_secs_f64(left)),
            Some(_) => app.export_size.again = None,
        }
    }
    let result = match app.export_size.run.as_ref().map(|run| run.rx.try_recv()) {
        Some(Err(TryRecvError::Empty)) => return,
        Some(Ok(Ok(Some(size)))) => Some(Ok(size)),
        Some(Ok(Ok(None)) | Err(TryRecvError::Disconnected)) => Some(Err("the estimate stopped".to_owned())),
        Some(Ok(Err(e))) => Some(Err(e)),
        None => None,
    };
    if result.is_some() {
        app.export_size.again = matches!(&result, Some(Err(e)) if e == NO_MEMORY).then_some(now + RETRY);
        (app.export_size.done, app.export_size.run) = (result, None);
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
    match start(app, ctx, params, &ids) {
        Ok(run) => app.export_size.run = Some(run),
        Err(e) => app.export_size.done = Some(Err(e)),
    }
}
