//! Move Folder To… another drive: the folder is copied and checked off the UI thread
//! (`docs/background-tasks.md`), the photos then follow in one undo step, and the originals are removed last.
use crate::LightcraftApp;
use lightcraft_engine::activity::Unit;
use lightcraft_engine::cmd::{CopiedFolder, FolderCopy, Originals};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) const COPYING: &str = "Copying a folder to another drive";
pub(crate) const REMOVING: &str = "Removing the originals of a moved folder";
const ID: &str = "folder.move";

/// Starts moving the folder `path` into `into` when that is on another drive. `false`: it isn't (or the move can't be
/// planned), and `folder.move` does it, or refuses it, at once.
pub(crate) fn start(app: &mut LightcraftApp, ctx: &egui::Context, path: &str, into: &str) -> bool {
    let params = json!({"path": path, "into": into});
    let Ok(Some(copy)) = FolderCopy::plan(&mut app.session, &params) else { return false };
    if app.tasks.is_running(COPYING) || app.tasks.is_running(REMOVING) {
        app.toast_error(ctx, crate::i18n::tr("Wait for the folder that is being moved to another drive"));
        return true;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let (flag, stopped) = (cancel.clone(), cancel.clone());
    let started = crate::tasks::spawn_tracked(
        app,
        COPYING,
        "folderMove",
        cancel,
        move |task| {
            copy.run(&flag, &|done, total, name| {
                task.progress(done, total);
                task.detail(name);
            })
        },
        move |app, ctx, copied| match copied {
            // (stopped after the last file, before this frame: the row still offered it)
            Ok(copied) if stopped.load(Ordering::Relaxed) => {
                drop_copy(app, copied);
                say_stopped(app, ctx);
            }
            Ok(copied) => finish(app, ctx, params, copied),
            Err(e) if e == "cancelled" => say_stopped(app, ctx),
            Err(e) => app.toast_error(ctx, e),
        },
    );
    match started {
        Ok(()) => crate::tasks::follow(app, 0, |row, _| row.set_unit(Unit::Bytes)),
        Err(e) => app.toast_error(ctx, e),
    }
    true
}

fn finish(app: &mut LightcraftApp, ctx: &egui::Context, params: Value, mut copied: CopiedFolder) {
    let mut originals = None;
    let r = app.session.execute_fn(ID, |s| {
        let (answer, left) = copied.apply(s)?;
        originals = Some(left);
        Ok(answer)
    });
    let r = r.map_err(crate::CommandError::from);
    app.session.record_call(ID, params.clone());
    app.after_command(ID, &params, &r);
    match (r, originals) {
        (Ok(answer), Some(originals)) => remove(app, ctx, answer, originals),
        // the library could not be saved, so on disk it still names the originals: they stay, for Undo too
        (Err(e), Some(originals)) => keep(app, ctx, &e.message, originals),
        (Err(e), None) => {
            app.toast_error(ctx, e.message);
            drop_copy(app, copied);
        }
        (Ok(_), None) => {}
    }
}

fn say_stopped(app: &mut LightcraftApp, ctx: &egui::Context) {
    app.toast(ctx, crate::i18n::tr("Moving the folder stopped: it is where it was"));
}

/// Removes a copy that isn't used, off the UI thread: that can take a while on a share.
fn drop_copy(app: &mut LightcraftApp, copied: CopiedFolder) {
    let _ = crate::tasks::spawn(app, REMOVING, None, move || drop(copied), |_, _, ()| {});
}

fn keep(app: &mut LightcraftApp, ctx: &egui::Context, why: &str, originals: Originals) {
    originals.keep(&mut app.session);
    app.toast_error(ctx, format!("{why} {}", crate::i18n::tr("The original folder was kept beside the copy.")));
}

/// Removes the originals once the library on disk names the copy; while it can't be written, they stay. Undo needs to
/// know of any that stayed.
fn remove(app: &mut LightcraftApp, ctx: &egui::Context, mut answer: Value, mut originals: Originals) {
    let saved = app.session.flush_log_later().map_err(|e| e.to_string());
    let started = crate::tasks::spawn(
        app,
        REMOVING,
        Some("folderMove"),
        move || match saved.and_then(|wait| wait().map_err(|e| e.to_string())) {
            Ok(()) => (Ok(originals.remove()), originals),
            Err(e) => (Err(e), originals),
        },
        move |app, ctx, (removed, originals)| {
            match removed {
                Err(unsaved) => return keep(app, ctx, &unsaved, originals),
                Ok(Some(kept)) => {
                    originals.keep(&mut app.session);
                    answer["originalKept"] = json!(kept);
                }
                Ok(None) => {}
            }
            crate::panels::left::toast_folder_moved(app, ctx, &answer);
        },
    );
    if let Err(e) = started {
        app.toast_error(ctx, e);
    }
}
