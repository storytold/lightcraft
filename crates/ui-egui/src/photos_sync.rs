//! Apple Photos sync in the app (macOS): keeps the engine's sync going (`applePhotos.pump`), says how a run ended,
//! gives the thumbnails their mark and its words, and runs the menu commands. The sync itself is
//! `lightcraft_engine::photos_sync`; its settings are on Settings → Integrations.

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::thumb::PhotosMark;

/// How often a run in progress is asked for what it has done.
const BUSY_SECS: f64 = 0.25;
/// How often an idle sync is asked whether a run has started (a script can start one).
const IDLE_SECS: f64 = 0.5;

/// Whether this app has a Photos library to sync with (the Mac app).
pub(crate) fn available(app: &LightcraftApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.session.photos_library.is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
}

/// The mark photo `id` wears for its copy in Apple Photos.
pub(crate) fn mark(app: &mut LightcraftApp, id: PhotoId) -> PhotosMark {
    #[cfg(not(target_arch = "wasm32"))]
    if available(app) {
        use lightcraft_engine::photos_sync::Status;
        return match lightcraft_engine::photos_sync::status(&mut app.session, id) {
            Status::None => PhotosMark::None,
            Status::Current => PhotosMark::Current,
            Status::Waiting | Status::Outdated => PhotosMark::Pending,
            Status::Failed => PhotosMark::Failed,
        };
    }
    let _ = (app, id);
    PhotosMark::None
}

/// What photo `id`'s mark says in words (its tooltip and its accessible name).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tip(app: &LightcraftApp, id: PhotoId, mark: PhotosMark) -> Option<String> {
    use crate::i18n::tr;
    use lightcraft_engine::photos_sync::{copy_of, failure};
    let copy = copy_of(&app.session, id);
    Some(match mark {
        PhotosMark::None => return None,
        PhotosMark::Current => tr("In Apple Photos, up to date").to_string(),
        PhotosMark::Pending if copy.is_some() => format!("{}\n{}", tr("In Apple Photos, edited since"), tr("The next sync replaces the copy.")),
        PhotosMark::Pending => tr("Waiting to be added to Apple Photos").to_string(),
        PhotosMark::Failed => {
            let why = failure(&app.session, id).unwrap_or_default();
            format!("{}\n{why}", tr("Couldn't be sent to Apple Photos"))
        }
    })
}

/// The web build has no Apple Photos: no mark, no words.
#[cfg(target_arch = "wasm32")]
pub(crate) fn tip(_: &LightcraftApp, _: PhotoId, _: PhotosMark) -> Option<String> {
    None
}

/// `n` photos, in words.
fn photos(n: u64) -> String {
    if n == 1 { crate::i18n::tr("1 photo").to_string() } else { crate::i18n::tr_format!("{n} photos", n = n) }
}

/// What a finished run did, for its toast: `(text, whether it is an error to read)`. `None`: nothing worth saying
/// (an automatic run that went well, a run whose photos needed nothing any more).
pub(crate) fn outcome(last: &Value) -> Option<(String, bool)> {
    use crate::i18n::{tr, tr_format};
    let n = |key: &str| last[key].as_u64().unwrap_or(0);
    if let Some(why) = last["stopped"].as_str() {
        return Some((tr_format!("Apple Photos sync stopped: {why}", why = why), true));
    }
    let (added, updated, removed, failed) = (n("added"), n("updated"), n("removed"), n("failed"));
    let mut parts = Vec::new();
    if added > 0 {
        parts.push(tr_format!("{photos} added", photos = photos(added)));
    }
    if updated > 0 {
        parts.push(tr_format!("{photos} updated", photos = photos(updated)));
    }
    if removed > 0 {
        parts.push(tr_format!("{photos} removed", photos = photos(removed)));
    }
    if failed > 0 {
        let why = last["firstError"].as_str().unwrap_or_default();
        parts.push(tr_format!("{photos} failed ({why})", photos = photos(failed), why = why));
    }
    if last["cancelled"] == true {
        parts.push(tr("stopped before the end").to_string());
    }
    if last["automatic"] == true && failed == 0 {
        return None;
    }
    if parts.is_empty() {
        // a sync the user asked for that found every copy in place
        return (n("total") == 0).then(|| (tr("Apple Photos is up to date").to_string(), false));
    }
    Some((format!("{}: {}", tr("Apple Photos"), parts.join(", ")), failed > 0))
}

/// The photo the user has open: the active one, in a view of one photo. Back in the grid it has been left, also while
/// an editing panel stays out.
fn open_photo(app: &LightcraftApp) -> Option<u64> {
    use crate::state::{RightPanel, ViewMode};
    // (Survey is a view of several, but its Edit panel works on one)
    let one = matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare | ViewMode::Reference)
        || (app.ui.view == ViewMode::Survey && app.ui.right == RightPanel::Edit);
    app.session.active().filter(|_| one).map(|id| id.0)
}

/// Called every frame: cheap while nothing runs.
pub fn pump(app: &mut LightcraftApp, ctx: &egui::Context, now: f64) {
    if !available(app) {
        return;
    }
    let open = open_photo(app);
    // (leaving a photo is when its copy is brought up to date: told at once)
    if now < app.caches.photos_next_pump && open == app.caches.photos_open {
        return;
    }
    app.caches.photos_open = open;
    let Ok(v) = app.session.execute("applePhotos.pump", &json!({"open": open})) else { return };
    let finished = v["finished"].as_u64().unwrap_or(0);
    if finished != app.caches.photos_finished {
        // (a library just opened starts at 0 again: nothing ended)
        if finished > app.caches.photos_finished
            && let Some((text, error)) = outcome(&v["last"])
        {
            if error { app.toast_error(ctx, text) } else { app.toast(ctx, text) }
        }
        app.caches.photos_finished = finished;
    }
    if v["active"] == true {
        app.caches.photos_next_pump = now + BUSY_SECS;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    } else {
        app.caches.photos_next_pump = now + IDLE_SECS;
        #[cfg(not(target_arch = "wasm32"))]
        if v["watching"] == true {
            ctx.request_repaint_after(lightcraft_engine::photos_sync::AUTO_EVERY);
        }
    }
}

/// The menu commands: run in the engine, and say so when there was nothing to do (a run that starts shows in the
/// activity stack and says how it ended).
pub(crate) fn run(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    use crate::i18n::tr;
    let v = app.session.execute(id, p).map_err(|e| e.to_string())?;
    app.caches.photos_next_pump = 0.0;
    ctx.request_repaint();
    if v["queued"] == 0 && v["running"] == false {
        app.toast(
            ctx,
            match id {
                "applePhotos.keep" => tr("Already in Apple Photos, up to date"),
                "applePhotos.remove" => tr("No copy in Apple Photos to remove"),
                _ => tr("Apple Photos is up to date"),
            },
        );
    }
    Ok(v)
}
