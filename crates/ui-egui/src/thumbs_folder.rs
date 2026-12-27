//! Changing where the library keeps its thumbnail cache (`library.thumbnailCacheLocation` with
//! `path` or `reset`, issue #903) from Settings or the control channel, without the window waiting
//! on a folder: the check of the old and new folders runs on a worker, and the change is made on
//! the UI thread when it ends, without waiting for a write to the old folder in flight (see
//! [`lightcraft_engine::cmd::previews::thumbs_change_job`]). A move or delete asked to `wait` for
//! runs on a worker too, and is answered when it ends; so is a request from the control channel
//! that only asks where the folder is (whether it is there is looked at on a worker), and Discard
//! Preview Cache with a chosen folder (its thumbnails are deleted on a worker, [`discard`]).

use std::sync::mpsc::Sender;

use serde_json::Value;

use crate::LightcraftApp;
use crate::control::{self, Outcome};

/// The task's name (`ui.inspect` → `tasks`).
const LABEL: &str = "Thumbnail Cache Location";
/// The name of the task that looks at the folder for a request that only asks where it is.
const STATUS: &str = "Thumbnail Cache Status";
/// The name of the task that runs a move or delete asked to `wait` for (its activity row is the
/// job's own, kind `thumbnailFolder`).
const WAITED: &str = "Thumbnail Cache Move";

/// The name of the task that deletes a chosen folder's thumbnails for Discard Preview Cache (its
/// activity row is the engine's, kind `thumbnailFolder`).
const DISCARD: &str = "Discard Preview Cache";

/// Discard Preview Cache when the library keeps its thumbnails in a folder chosen for it (issue
/// #903): the previews in memory go at once, and the folder's thumbnails are deleted on a worker
/// (the folder may be on a sleeping share: the window never waits on it). `done` gets the
/// command's answer on the UI thread when that ends (`Some(Ok(()))`: started), or never when it was
/// refused at once (`Some(Err(why))`). `None`: the library keeps them in its own folder, which the
/// command clears in place, as it always did.
pub(crate) fn discard(
    app: &mut LightcraftApp,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<Value, String>) + Send + 'static,
) -> Option<Result<(), String>> {
    app.session.thumbs_dir.as_ref()?;
    let rest = match lightcraft_engine::cmd::previews::clear_previews_job(&mut app.session) {
        Ok(Some(rest)) => rest,
        Ok(None) => return None,
        Err(e) => return Some(Err(e.to_string())),
    };
    let started = crate::tasks::spawn(
        app,
        DISCARD,
        None,
        move || lightcraft_engine::guard::catch(DISCARD, rest),
        move |app, ctx, ended| {
            let r = match ended {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(e.to_string()),
                Err(panicked) => Err(panicked),
            };
            done(app, ctx, r);
        },
    );
    // (not started: the previews in memory were discarded, the folder's thumbnails stay)
    Some(started.map_err(|e| {
        format!("library.clearPreviews: the previews in memory were discarded, but the thumbnails in the folder could not be deleted: {e}")
    }))
}

/// [`discard`] from a menu, a shortcut or Settings: what it ends with is said as the command's
/// end always is (a toast).
pub(crate) fn discard_command(app: &mut LightcraftApp) -> Option<Result<Value, String>> {
    const ID: &str = "library.clearPreviews";
    let started = discard(app, |app, _, r| app.after_command(ID, &Value::Null, &r.map_err(crate::CommandError::from)))?;
    Some(match started {
        Ok(()) => Ok(serde_json::json!({"pending": true})),
        Err(e) => {
            let r = Err(e.clone());
            app.after_command(ID, &Value::Null, &r.map_err(crate::CommandError::from));
            Err(e)
        }
    })
}

/// Discard Preview Cache from the control channel with a chosen folder ([`discard`]): answered
/// when the folder's thumbnails are deleted. `None`: run in place, as always.
pub(crate) fn ask_discard(app: &mut LightcraftApp, reply: Sender<Value>) -> Option<Outcome> {
    const ID: &str = "library.clearPreviews";
    let started = discard(app, move |app, _, r| {
        let answer = match &r {
            Ok(v) => control::success(v.clone()),
            Err(e) => control::failure(e),
        };
        // (a caller that gave up: the person is told what happened instead)
        if reply.send(answer).is_err() {
            app.after_command(ID, &Value::Null, &r.map_err(crate::CommandError::from));
        }
    })?;
    Some(match started {
        Ok(()) => Outcome::Later,
        Err(e) => Outcome::Done(control::failure(e)),
    })
}

/// Whether a change of the thumbnail cache folder is being checked.
pub(crate) fn checking(app: &LightcraftApp) -> bool {
    app.tasks.is_running(LABEL)
}

/// Start the change `p` asks for. `done` gets, on the UI thread, the command's answer or why the
/// change was refused (by the check, or because the session changed meanwhile). `Ok(false)`: `p`
/// asks for no change (only where the folder is): nothing was started.
pub(crate) fn change(
    app: &mut LightcraftApp,
    p: &Value,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<Value, String>) + Send + 'static,
) -> Result<bool, String> {
    let check = match lightcraft_engine::cmd::previews::thumbs_change_job(&app.session, p) {
        Ok(Some(check)) => check,
        Ok(None) => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    if checking(app) {
        return Err("library.thumbnailCacheLocation: a change of the thumbnail cache folder is being checked: wait for it".into());
    }
    crate::tasks::spawn(
        app,
        LABEL,
        None,
        move || lightcraft_engine::guard::catch(LABEL, check),
        move |app, ctx, found| {
            use lightcraft_engine::cmd::previews::{ThumbsApplied, thumbs_change_make};
            let r = match found {
                Ok(Ok(checked)) => match thumbs_change_make(&mut app.session, checked) {
                    Ok(ThumbsApplied::Made(v)) => Ok(v),
                    Ok(ThumbsApplied::Waiting(work)) => return run_waited(app, ctx, work, done),
                    Err(e) => Err(e.to_string()),
                },
                Ok(Err(e)) => Err(e.to_string()),
                Err(panicked) => Err(panicked),
            };
            done(app, ctx, r);
        },
    )?;
    Ok(true)
}

/// Run the move or delete of a change asked to `wait` for on a worker (it may wait on a sleeping
/// share), and give `done` the answer when it ends: once, also when no worker can be started.
fn run_waited(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    work: lightcraft_engine::cmd::previews::ThumbsWork,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<Value, String>) + Send + 'static,
) {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let answer = slot.clone();
    let started = crate::tasks::spawn(
        app,
        WAITED,
        None,
        move || lightcraft_engine::guard::catch(WAITED, move || work.run()),
        move |app, ctx, ended| {
            let r = ended.map(|ended| lightcraft_engine::cmd::previews::thumbs_change_ended(&mut app.session, ended));
            if let Some(done) = answer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                done(app, ctx, r);
            }
        },
    );
    if let Err(e) = started
        && let Some(done) = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    {
        // (the work was dropped unrun: its job ended as stopped, and the thumbnails stay in the old folder)
        done(app, ctx, Err(format!("library.thumbnailCacheLocation: the folder changed, but its thumbnails could not be moved or deleted: {e}")));
    }
}

/// `library.thumbnailCacheLocation` from the control channel: a change is answered when it is made
/// or refused; a request that only asks where the folder is, when a worker has looked at the folder
/// (a sleeping share, say: the window never waits on it). A refusal nobody waits for any more is
/// shown to the person.
pub(crate) fn ask(app: &mut LightcraftApp, p: &Value, reply: Sender<Value>) -> Option<Outcome> {
    let status_reply = reply.clone();
    let started = change(app, p, move |app, ctx, r| {
        let answer = match &r {
            Ok(v) => control::success(v.clone()),
            Err(e) => control::failure(e),
        };
        if reply.send(answer).is_err()
            && let Err(e) = r
        {
            app.toast(ctx, e);
        }
    });
    match started {
        Ok(true) => Some(Outcome::Later),
        Ok(false) => Some(status(app, status_reply)),
        Err(e) => Some(Outcome::Done(control::failure(e))),
    }
}

/// Which folder of which library a status is of (what a look at the folder is shared by).
fn status_key(app: &LightcraftApp, status: &Value) -> String {
    format!("{}|{}|{}", app.session.library_generation(), status["custom"], status["path"])
}

/// Answer a request that only asks where the thumbnail cache folder is: the status (no file system
/// work) and what a worker finds of the folder, when it has looked. A look already running for the
/// same library and folder answers this request too: a caller that asks again and again while the
/// folder does not answer (a sleeping share) starts one. The status is built again when the look
/// ends (its job and size as they are then, for every request it answers), unless another library
/// or folder is in use by then: the look was of the one in the status built here.
fn status(app: &mut LightcraftApp, reply: Sender<Value>) -> Outcome {
    use lightcraft_engine::cmd::previews::{thumbs_status_job, with_thumbs_probe};
    let (mut status, probe) = thumbs_status_job(&app.session);
    let key = status_key(app, &status);
    let running = app.thumbs_status_waiting.iter().any(|(k, _)| *k == key);
    app.thumbs_status_waiting.push((key.clone(), reply));
    if running {
        return Outcome::Later;
    }
    let ended = key.clone();
    let started = crate::tasks::spawn(
        app,
        STATUS,
        None,
        move || lightcraft_engine::guard::catch(STATUS, probe),
        move |app, _, found| {
            let answer = match found {
                Ok(found) => {
                    let now = thumbs_status_job(&app.session).0;
                    if status_key(app, &now) == ended {
                        status = now;
                    }
                    with_thumbs_probe(&mut status, &found);
                    control::success(status)
                }
                Err(e) => control::failure(e),
            };
            // (a caller that gave up has no one to send to)
            for (_, reply) in app.thumbs_status_waiting.extract_if(.., |(k, _)| *k == ended) {
                let _ = reply.send(answer.clone());
            }
        },
    );
    match started {
        Ok(()) => Outcome::Later,
        Err(e) => {
            let answer = control::failure(e);
            // (this caller is answered by the return; any other waiting for it, here)
            let mut waiting: Vec<_> = app.thumbs_status_waiting.extract_if(.., |(k, _)| *k == key).map(|(_, r)| r).collect();
            waiting.pop();
            for reply in waiting {
                let _ = reply.send(answer.clone());
            }
            Outcome::Done(answer)
        }
    }
}
