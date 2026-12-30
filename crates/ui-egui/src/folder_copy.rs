//! Move Folder To… another drive: the folder is copied and checked off the UI thread
//! (`docs/background-tasks.md`), the photos then follow in one undo step, and the originals are removed last.
use crate::LightcraftApp;
use lightcraft_engine::activity::Unit;
use lightcraft_engine::cmd::{CopiedFolder, FolderCopy, Originals};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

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
    let flag = cancel.clone();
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
            Ok(copied) => finish(app, ctx, params, copied),
            Err(e) if e == "cancelled" => app.toast(ctx, crate::i18n::tr("Moving the folder stopped: it is where it was")),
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
        // (when the library could not be saved it still names the originals on disk: they stay)
        (Err(e), _) => {
            app.toast_error(ctx, e.message);
            // a refused copy is removed again, which can take a while on a share
            let _ = crate::tasks::spawn(app, REMOVING, None, move || drop(copied), |_, _, ()| {});
        }
        (Ok(_), None) => {}
    }
}

fn remove(app: &mut LightcraftApp, ctx: &egui::Context, mut answer: Value, originals: Originals) {
    let started = crate::tasks::spawn(
        app,
        REMOVING,
        Some("folderMove"),
        move || originals.remove(),
        move |app, ctx, kept| {
            if let Some(kept) = kept {
                answer["originalKept"] = json!(kept);
            }
            crate::panels::left::toast_folder_moved(app, ctx, &answer);
        },
    );
    if let Err(e) = started {
        app.toast_error(ctx, e);
    }
}
