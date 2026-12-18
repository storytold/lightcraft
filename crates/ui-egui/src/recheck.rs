//! Preview-only raws rechecked when a library opens (issue #662): a raw imported while its format
//! couldn't be decoded is probed again when the library opens in another LightCraft version (see
//! `lightcraft_engine::cmd::recheck`). The probe runs on a worker thread, so opening never waits
//! for it; the result is applied back here, unless another library was opened meanwhile.

use lightcraft_engine::cmd::recheck;

use crate::LightcraftApp;

/// The activity stack's label while the files are read.
pub const LABEL: &str = "Checking raw files";

/// Once per opened library (called every frame): start the recheck when it has stale photos.
pub fn tick(app: &mut LightcraftApp) {
    let library = app.session.library_generation();
    if app.ui.rechecked_library == Some(library) {
        return;
    }
    app.ui.rechecked_library = Some(library);
    start(app, |s| recheck::stale(s, false));
}

/// Use the same offline preview safeguards when revisiting a Local folder.
pub fn browsed(app: &mut LightcraftApp, files: &[String]) {
    start(app, |s| recheck::browsed_orfs(s, files));
}

fn start(app: &mut LightcraftApp, plan: impl FnOnce(&mut lightcraft_engine::Session) -> Vec<recheck::Stale>) {
    let Some(probe) = recheck::file_probe(&app.session) else { return };
    let library = app.session.library_generation();
    let stale = plan(&mut app.session);
    if stale.is_empty() {
        return;
    }
    let work = recheck::probe_job(&mut app.session, probe, stale);
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, checked: recheck::Checked| {
        if app.session.library_generation() != library {
            return;
        }
        match recheck::apply(&mut app.session, checked.results) {
            Ok(r) => {
                let mut message = match r.cleared.len() {
                    0 => String::new(),
                    1 => crate::i18n::tr("1 raw can now be developed from its raw data").to_owned(),
                    n => crate::i18n::tr_format!("{n} raws can now be developed from their raw data", n = n),
                };
                if !checked.deferred.is_empty() {
                    if !message.is_empty() {
                        message.push('\n');
                    }
                    message.push_str(crate::i18n::tr(
                        "Some ORF photos still use their previous Smart Previews. Check that the Smart Previews folder is connected and writable, then recheck the photos.",
                    ));
                    app.toast_error(ctx, message);
                } else if !message.is_empty() {
                    app.toast(ctx, message);
                }
            }
            Err(e) => log::warn!("recheck of preview-only raws: {e}"),
        }
    };
    if let Err(e) = crate::tasks::spawn(app, LABEL, Some("recheck"), work, done) {
        log::warn!("{e}");
    }
}
