//! Reload from Disk in the app: the files are read on a worker thread (a raw's decode takes a
//! second or more, and a selection of them froze the window), with a row in the activity stack
//! that counts the files and can stop. What came of it is applied back here through the session's
//! command wrapper (one undo step, saved, sidecars auto-written), unless another library was opened
//! meanwhile or a reload started later has already been applied to the photo. Agents get the same with `wait: true`, which runs
//! the engine's command in place.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_engine::EngineError;
use lightcraft_engine::cmd::reload;
use serde_json::{Value, json};

use crate::LightcraftApp;

/// The activity stack's label while the files are read (the menu item's name, already translated).
pub const LABEL: &str = "Reload from Disk";

/// The toast for a Reload from Disk after which a raw is still shown from its embedded preview: `damaged` when its
/// reason says the file's raw data is damaged (the file needs copying again), not a variant we can't decode.
pub(crate) fn still_preview_only_text(damaged: bool) -> &'static str {
    if damaged {
        crate::i18n::tr("This raw file still looks damaged or incomplete")
    } else {
        crate::i18n::tr("This raw variant still can't be decoded")
    }
}

/// Report a Reload error while leaving keyboard focus on the original control. The toast carries the
/// polite live node screen readers announce.
pub(crate) fn report_error(app: &mut LightcraftApp, ctx: &egui::Context, message: String) {
    app.toast_error(ctx, message);
}

/// Report the photos a Reload couldn't read: how many, and the first one's error.
pub(crate) fn report_read_failures(app: &mut LightcraftApp, ctx: &egui::Context, failed: usize, error: &str) {
    let message = if failed == 1 {
        crate::i18n::tr_format!("Could not read this photo. {error}", error = error)
    } else {
        crate::i18n::tr_format!("Could not read {n} photos. {error}", n = failed, error = error)
    };
    report_error(app, ctx, message);
}

/// `photo.reload` from the app: start reading the targeted files in the background →
/// `{background: true, count}`. `None` hands the command to the engine: with `wait: true`, or when
/// no targeted photo has a file (it then answers at once, refusing an empty selection as usual).
pub fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let mut items = match reload::plan(&mut app.session, p) {
        Ok(items) => items,
        // named as `Session::execute` names a shared parameter check's refusal
        Err(EngineError::BadParams { cmd, msg }) if cmd.is_empty() => {
            return Some(Err(EngineError::BadParams { cmd: "photo.reload".into(), msg }.to_string()));
        }
        Err(e) => return Some(Err(e.to_string())),
    };
    if items.is_empty() {
        return None;
    }
    let count = items.len();
    let library = app.session.library_generation();
    // Let the engine report an unavailable file reader before a task starts.
    let probe = reload::file_probe(&app.session)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopped = cancel.clone();
    let upgrade = reload::upgrade_job(&mut app.session, &items);
    let params = p.clone();
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = items.len() as u64;
        task.progress(0, total);
        let mut results = reload::probe(Some(&probe), &items, &flag, &|done| task.progress(done as u64, total));
        upgrade(&mut items, &mut results, &flag);
        (items, results)
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, (items, results): (Vec<reload::Item>, _)| {
        if app.session.library_generation() != library {
            return;
        }
        let preview_only: std::collections::HashSet<_> = items
            .iter()
            .flat_map(|i| i.metadata_targets.iter().copied())
            .filter(|id| app.session.catalog.photo(*id).is_some_and(|ph| ph.preview_only.is_some()))
            .collect();
        let mut cleared = 0;
        let mut still_preview_only = false;
        let mut still_damaged = false;
        let mut failed = None;
        let mut held = None;
        // the interaction the call named may have ended while the files were read (issue #7246)
        if let Err(e) = app.check_interaction("photo.reload", &params) {
            return report_error(app, ctx, e.message);
        }
        // as the command: one undo step, the durable save and the automatic XMP sidecar write
        if let Err(e) = app.session.execute_fn("photo.reload", |s| {
            let out = reload::apply(s, items, results)?;
            cleared = out.reloaded.iter().filter(|id| preview_only.contains(id) && s.catalog.photo(**id).is_some_and(|ph| ph.develops_raw())).count();
            still_preview_only =
                out.checked.iter().any(|id| preview_only.contains(id) && s.catalog.photo(*id).is_some_and(|ph| ph.preview_only.is_some()));
            still_damaged = out.checked.iter().any(|id| {
                preview_only.contains(id)
                    && s.catalog.photo(*id).is_some_and(|ph| ph.preview_only.as_deref().is_some_and(lightcraft_engine::files::preview_only_damaged))
            });
            failed = out.failed.first().map(|failure| (out.failed.len(), failure.error.clone()));
            held = out.warnings.first().cloned();
            Ok(out.to_json())
        }) {
            return report_error(app, ctx, e.to_string());
        }
        // stopped before the files were read: they weren't tried again, so say nothing about them
        // (a raw that did decode before the stop is still reported)
        if stopped.load(std::sync::atomic::Ordering::Relaxed) && cleared == 0 {
            return;
        }
        let message = match (count, preview_only.len(), cleared) {
            (1, 1, 1) => Some(crate::i18n::tr("This raw is now developed from its raw data").to_string()),
            (1, 1, _) if still_preview_only => Some(still_preview_only_text(still_damaged).to_string()),
            (_, _, 0) => None,
            (_, _, 1) => Some(crate::i18n::tr("1 raw can now be developed from its raw data").to_string()),
            (_, _, n) => Some(crate::i18n::tr_format!("{n} raws can now be developed from their raw data", n = n)),
        };
        if let Some(message) = message {
            app.toast(ctx, message);
        }
        // last, so the error is the toast that stays
        if !stopped.load(std::sync::atomic::Ordering::Relaxed)
            && let Some((n, error)) = failed
        {
            report_read_failures(app, ctx, n, &error);
        } else if !stopped.load(std::sync::atomic::Ordering::Relaxed)
            && let Some(why) = held
        {
            // the files were read and applied; only the switch to raw decoding waits
            app.toast(ctx, crate::i18n::tr_format!("Reloaded, but not yet developed from the raw data. {why}", why = why));
        }
    };
    if let Err(e) = crate::tasks::spawn_tracked(app, LABEL, "reload", cancel, work, done) {
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "count": count})))
}
