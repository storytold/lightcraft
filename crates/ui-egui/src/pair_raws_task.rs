//! A JPEG goes only once its raw has been read and holds what the library recorded (`lightcraft_engine::check_raws`).
//! In the window that reading is done on a worker thread, under a row in the activity stack that can stop, and the
//! command that asked for it (Delete JPEGs, Keep Raws, its Redo, or erasing what it could not move to the Trash) runs
//! afterwards with what was read. Nothing has changed until then, so a stop, another library or a quit leaves all as
//! it was. (Move Files to Trash reads the raws on its own worker, `trash_run`.)

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::i18n::tr;
use crate::menus::AskedFile;
use crate::{CommandError, LightcraftApp};

pub(crate) const LABEL: &str = "Checking raws";
const KIND: &str = "checkRaws";

/// Start reading for the command `id`; `None` when it reads no raw and can run at once.
pub(crate) fn command(app: &mut LightcraftApp, id: &str, params: &Value) -> Option<Result<Value, CommandError>> {
    // (the browser has no files to read)
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    let (raws, params) = app.session.raws_to_read(id, params)?;
    if app.tasks.is_running(LABEL) {
        return Some(Err(tr("Raws are already being checked").to_string().into()));
    }
    let count = raws.len();
    // the JPEGs as they are now: one relinked or replaced meanwhile is not the one asked about
    let jpegs: HashMap<u64, AskedFile> = raws
        .iter()
        .filter(|_| id == "photo.deletePairJpegs")
        .filter_map(|k| app.session.catalog.photo(k.jpeg))
        .map(|p| (p.id.0, AskedFile::of(p)))
        .collect();
    let redo = (id == "edit.redo").then(|| raws.clone());
    let library = app.session.library_generation();
    let reply = app.tasks.reply_later.take();
    let report_erase = std::mem::take(&mut app.tasks.report_erase);
    let id = id.to_string();
    let cancel = Arc::new(AtomicBool::new(false));
    let (flag, stopped, other_library) = (cancel.clone(), cancel.clone(), cancel.clone());
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        lightcraft_engine::guard::catch(LABEL, || {
            lightcraft_engine::check_raws(raws, &flag, &|done, total, name| {
                task.progress(done, total);
                task.detail(name);
            })
        })
    };
    let started = crate::tasks::spawn_tracked(app, LABEL, KIND, cancel, work, move |app, ctx, checked| {
        let refused = if app.session.library_generation() != library {
            Some(tr("Another library was opened while the raws were being checked: nothing was deleted").to_string())
        } else if stopped.load(Ordering::Relaxed) {
            Some(tr("Stopped checking raws: nothing was deleted").to_string())
        } else if redo.is_some() && app.session.redo_kept_raws() != redo {
            Some(tr("The library changed while the raws were being checked: nothing was redone").to_string())
        } else {
            None
        };
        let checked = match refused.map_or(checked, Err) {
            Ok(checked) => checked,
            Err(why) => {
                if !reply.is_some_and(|reply| reply.send(crate::control::failure(&why)).is_ok()) {
                    app.toast_error(ctx, why);
                }
                return;
            }
        };
        let mut params = params;
        if let Some(pairs) = params.get_mut("reviewed").and_then(Value::as_array_mut) {
            let same =
                |jpeg: u64| jpegs.get(&jpeg).is_some_and(|was| app.session.catalog.photo(PhotoId(jpeg)).is_some_and(|p| AskedFile::of(p) == *was));
            pairs.retain(|pair| pair[0].as_u64().is_some_and(same));
        }
        app.tasks.reply_later = reply;
        // (the command is the app's own again, so that it is saved, redone and told of as ever)
        app.session.set_checked_raws(Some(checked));
        let r = app.run_typed(&id, params);
        app.session.set_checked_raws(None);
        // (a Redo that moves files hands the request on, to be answered once they have moved)
        let heard = app.tasks.reply_later.take().is_some_and(|reply| {
            let answer = match &r {
                Ok(v) => crate::control::success(v.clone()),
                Err(e) => crate::control::failure(&e.message),
            };
            reply.send(answer).is_ok()
        });
        match r {
            Ok(v) if report_erase => crate::panels::trash_files::report(app, &v, library, false),
            Err(e) if !heard => app.toast_error(ctx, tr(&e.message)),
            _ => {}
        }
    });
    if let Err(why) = started {
        return Some(Err(why.into()));
    }
    crate::tasks::follow(app, library, move |guard, open| {
        guard.set_unit(lightcraft_engine::activity::Unit::Bytes);
        if open != library {
            other_library.store(true, Ordering::Relaxed);
        }
    });
    Some(Ok(json!({"pending": true, "checkingRaws": count})))
}
