//! Read Metadata from File in the app: each photo's packet is read and its original probed on a worker thread (a raw
//! without a sidecar is read whole for its embedded packet, and the original is read and hashed in full: a selection of
//! them froze the window), with a row in the activity stack that counts the photos and can stop. What came of it is
//! merged back here through the session's command wrapper (one undo step, saved, the sidecars just read not written
//! back), and a photo edited or updated meanwhile is left as it is. Agents get the same with `wait: true`, which runs
//! the engine's command in place.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_engine::cmd::xmp;
use serde_json::{Value, json};

use crate::{CommandError, LightcraftApp};

/// The command this runs.
const ID: &str = "photo.readMetadataFromFile";

/// The activity stack's label while the files are read (the menu item's name, already translated).
pub const LABEL: &str = "Read Metadata from File";

/// `photo.readMetadataFromFile` from the app: start reading the targeted photos' files in the background →
/// `{background: true, count}`. `None` hands the command to the engine: with `wait: true`, or when the call names no
/// photo it can read (it then answers or refuses at once, as usual).
pub fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let items = xmp::read_plan(&app.session, p).ok().filter(|items| !items.is_empty())?;
    let count = items.len();
    let library = app.session.library_generation();
    let probe = xmp::read_probe(&app.session);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let params = p.clone();
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = items.len() as u64;
        task.progress(0, total);
        xmp::read_files(probe.as_ref(), &items, &flag, &|done| task.progress(done as u64, total))
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, files: Vec<xmp::ReadFiles>| {
        // another library was opened meanwhile: these photos are not in it
        if app.session.library_generation() != library {
            return;
        }
        // as the command: one undo step, the durable save, and no sidecar written for what was just read
        let r = app.session.execute_fn(ID, |s| {
            // the interaction the call named may have ended while the files were read (issue #7246)
            s.check_interaction_param(ID, &params)?;
            xmp::read_apply(s, files)
        });
        let r = r.map_err(CommandError::from);
        app.after_command(ID, &params, &r);
        if let Err(e) = &r {
            app.toast_error(ctx, e.message.clone());
        }
    };
    if let Err(e) = crate::tasks::spawn_tracked(app, LABEL, "readMetadata", cancel, work, done) {
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "count": count})))
}
