//! Render to DNG in the app: the photos are rendered on a worker thread (a full-size float render
//! takes seconds per photo), with a row in the activity stack that counts them and can stop. The
//! DNGs are then added to the library here, stacked on their originals, unless another library was
//! opened meanwhile. Agents get the same with `wait: true`, which runs the engine's command in place.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_engine::cmd::render_dng;
use serde_json::{Value, json};

use crate::LightcraftApp;

/// The activity stack's label while the photos render (the menu item's name).
pub const LABEL: &str = "Render to DNG";

/// `photo.renderDng` from the app: start rendering the targeted photos in the background →
/// `{background: true, count}`. `None` hands the command to the engine: with `wait: true`, in the
/// browser build (no folders to write next to). When no targeted photo can be rendered the engine's
/// answer, what it refused, is given at once, and said.
pub fn command(app: &mut LightcraftApp, p: &Value) -> Option<Result<Value, String>> {
    if cfg!(target_arch = "wasm32") || p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let plan = match render_dng::plan(&mut app.session, p) {
        Ok(plan) => plan,
        Err(e) => return Some(Err(e.to_string())),
    };
    let (count, asked) = (plan.len(), plan.asked());
    if plan.is_empty() {
        // (nothing to render, so nothing to wait for; the menu drops the reply, so a toast says why)
        let r = app.session.execute("photo.renderDng", p).map_err(|e| e.to_string());
        if let Ok(v) = &r {
            let ctx = app.tasks.repaint.clone().unwrap_or_default();
            app.toast_error(&ctx, summary(v, asked));
        }
        return Some(r);
    }
    let library = app.session.library_generation();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let work = move |task: lightcraft_engine::activity::TaskHandle| {
        let total = count as u64;
        task.progress(0, total);
        plan.render(&mut render_dng::write_new, &flag, &mut |done, name| {
            task.progress(done as u64, total);
            task.detail(name);
        })
    };
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, rendered: render_dng::Rendered| {
        if app.session.library_generation() != library {
            return app.toast(ctx, other_library(&rendered));
        }
        match app.session.execute_fn("photo.renderDng", |s| render_dng::apply(s, rendered)) {
            Ok(r) => app.toast(ctx, summary(&r, asked)),
            Err(e) => app.toast_error(ctx, e.to_string()),
        }
    };
    if let Err(e) = crate::tasks::spawn_tracked(app, LABEL, "export", cancel, work, done) {
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "count": count})))
}

/// What a Render to DNG says when another library was opened while it rendered: its DNGs aren't
/// added to that one.
pub(crate) fn other_library(r: &render_dng::Rendered) -> &'static str {
    match r.written() {
        0 => crate::i18n::tr("Render to DNG: no files were written"),
        _ => crate::i18n::tr("Render to DNG: the files were written, but another library is open now, so they weren't added"),
    }
}

/// What a finished Render to DNG says: how many of the `count` photos asked were rendered, the first
/// failure, the first warning (a duplicate render left on disk, or a DNG that isn't on its original)
/// and whether it was stopped.
pub(crate) fn summary(r: &Value, count: usize) -> String {
    let n = |k: &str| r.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let (ok, failed) = (n("rendered"), n("failed"));
    let mut m = crate::i18n::tr_format!("Rendered {ok} of {count} to DNG", ok = ok, count = count);
    if let Some(first) = r["failed"].get(0) {
        m += &crate::i18n::tr_format!(" · {} failed: {}", failed, first["error"].as_str().unwrap_or("error"));
    }
    let rendered = r["rendered"].as_array().map(Vec::as_slice).unwrap_or_default();
    if let Some(w) = rendered.iter().find_map(|v| v["warning"].as_str()) {
        m += &format!(" · {w}");
    }
    if r["cancelled"] == true {
        m += &format!(" · {}", crate::i18n::tr("stopped"));
    }
    m
}
