//! Render to DNG in the app (#4893): the photos render on a worker thread with a row in the
//! activity stack, and the DNGs are then added to the library, stacked on their originals.

use std::time::Duration;

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::LightcraftApp;

/// The test's folder, removed when the test ends, also when an assertion fails.
struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn render_to_dng_runs_in_the_background_and_adds_a_stacked_dng() {
    // declared first, so the app and its session are gone before the folder is removed
    let guard = Dir(std::env::temp_dir().join(format!("lc-ui-render-dng-{}", std::process::id())));
    let dir = guard.0.clone();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(32, 20, |x, y| [(x * 7) as u8, (y * 11) as u8, 90, 255]);
    let png = dir.join("pier.png");
    std::fs::write(&png, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": [png.to_string_lossy()]})).unwrap();
    let orig = PhotoId(r["imported"][0].as_u64().unwrap());
    let mut app = LightcraftApp::new(session, crate::Services::default());
    let ctx = egui::Context::default();
    let photos = app.session.catalog.photos().count();

    let r = app.run("photo.renderDng", json!({"ids": [orig.0]})).unwrap();
    assert_eq!(r, json!({"background": true, "count": 1}));
    let rows = app.session.activity.list();
    let row = rows.iter().find(|r| r.label == crate::render_dng::LABEL).unwrap_or_else(|| panic!("no row: {rows:?}"));
    assert!(row.cancellable, "the row's ✕ stops it");
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(60)));
    assert!(app.session.activity.list().iter().all(|r| r.label != crate::render_dng::LABEL), "the row goes with the task");

    assert_eq!(app.session.catalog.photos().count(), photos + 1);
    let new = app.session.active().unwrap();
    assert_ne!(new, orig);
    let st = app.session.catalog.stack_of(new).expect("stacked");
    assert_eq!((st.top(), st.photos.contains(&orig)), (new, true));
    assert!(dir.join("pier-Rendered.dng").exists());
    assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t == "Rendered 1 of 1 to DNG"), "{:?}", app.ui.toast);
}

/// A duplicate render the engine couldn't remove is said in the toast, not only in the command's
/// result (CodeRabbit on #4896).
#[test]
fn the_toast_says_when_a_duplicate_render_stays_on_disk() {
    let w = "/p/a-Rendered-2.dng is the same render as the photo already in the library and could not be removed: denied";
    let r = json!({"rendered": [{"id": 2, "reused": true, "warning": w}], "failed": [], "cancelled": false});
    let m = crate::render_dng::summary(&r, 1);
    assert!(m.starts_with("Rendered 1 of 1 to DNG") && m.contains(w), "{m}");
}

/// When another library was opened while it rendered, the toast says files were written only when
/// some were: a render stopped before it started wrote none (eliets2 on #4896).
#[test]
fn the_other_library_toast_says_when_nothing_was_written() {
    let mut session = lightcraft_engine::Session::with_demo();
    // a demo photo is refused at plan time; an empty plan still yields a render that wrote nothing
    let id = session.active().unwrap();
    let plan = lightcraft_engine::cmd::render_dng::plan(&mut session, &json!({"ids": [id.0]})).unwrap();
    let mut write = |path: &str, _: &[u8], _: &lightcraft_engine::cmd::render_dng::HeldPaths| Ok(path.to_string());
    let rendered = plan.render(&mut write, &std::sync::atomic::AtomicBool::new(true), &mut |_, _| {});
    assert_eq!(rendered.written(), 0);
    let m = crate::render_dng::other_library(&rendered);
    assert!(m.contains("no files were written"), "{m}");
}

/// When none of the photos can be rendered, the app says so, and why, at once: the menu item would otherwise look like it
/// did nothing (wanikhawar on #4896).
#[test]
fn a_render_with_nothing_to_render_says_why() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
    let id = app.session.active().unwrap();
    let r = app.run("photo.renderDng", json!({"ids": [id.0]})).unwrap();
    let why = r["failed"][0]["error"].as_str().unwrap_or_else(|| panic!("{r}"));
    let toast = app.ui.toast.as_ref().map(|(t, _, _)| t.clone()).unwrap_or_default();
    assert!(toast.contains("0 of 1") && toast.contains(why), "{toast:?}");
}
