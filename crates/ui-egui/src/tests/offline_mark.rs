//! A photo whose original goes offline after its thumbnail was drawn says so: a "!" mark on its tile
//! (as Lightroom does) and a pill in the loupe. Before, only a thumbnail that failed to draw told it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(60);

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has(h: &Headless, widget: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| *w == widget)
}

#[test]
fn an_original_that_goes_offline_shows_a_mark_on_its_tile_and_a_pill_in_the_loupe() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-offline-mark-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    let file = dir.0.join("one.png");
    std::fs::write(&file, lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());

    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.view = ViewMode::PhotoGrid;
    h.settled(SETTLE, "after setting ui.view");
    let (mark, failed) = (format!("badge:offline:{}", id.0), format!("badge:failed:{}", id.0));
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == format!("thumb:{}", id.0))), "the tile shows");
    h.settled(SETTLE, "the UI");
    assert!(!has(&h, &mark) && !has(&h, &failed), "the original is there");

    // the drive goes away; the drawn thumbnail stays
    h.app.session.media.availability.set_probe(Arc::new(|_| false));
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == format!("badge:offline:{}", id.0))), "the mark shows");
    assert!(!has(&h, &failed), "the thumbnail did not fail");

    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.view = ViewMode::Detail;
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == "loupe:offline" || *w == "loupe:renderFailed")), "the loupe says it");

    // back online: both go
    h.app.session.media.availability.set_probe(Arc::new(|p| std::path::Path::new(p).exists()));
    assert!(h.step_until(SETTLE, |h| !h.app.widgets.iter().any(|(w, _)| *w == "loupe:offline")), "the pill goes");
    h.app.ui.view = ViewMode::PhotoGrid;
    h.settled(SETTLE, "after setting ui.view");
    assert!(h.step_until(SETTLE, |h| !h.app.widgets.iter().any(|(w, _)| *w == format!("badge:offline:{}", id.0))), "the mark goes");
}

/// The loupe of a photo it already rendered: the original going offline shows exactly the offline pill
/// (not a render failure, the render is cached), and it goes when the original is back.
#[test]
fn a_rendered_loupe_shows_the_offline_pill_when_its_original_goes() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-offline-loupe-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    let file = dir.0.join("one.png");
    std::fs::write(&file, lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());

    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.view = ViewMode::Detail;
    assert!(
        h.step_until(SETTLE, |h| h.app.renderer.textures.contains_key(&crate::render::Slot::Main) && !has(h, "loupe:rendering")),
        "the loupe renders"
    );
    h.settled(SETTLE, "after setting ui.view");
    assert!(!has(&h, "loupe:offline") && !has(&h, "loupe:renderFailed"), "the original is there");

    h.app.session.media.availability.set_probe(Arc::new(|_| false));
    assert!(h.step_until(SETTLE, |h| has(h, "loupe:offline")), "the offline pill shows");
    assert!(!has(&h, "loupe:renderFailed"), "the cached render did not fail");

    h.app.session.media.availability.set_probe(Arc::new(|p| std::path::Path::new(p).exists()));
    assert!(h.step_until(SETTLE, |h| !has(h, "loupe:offline")), "the pill goes");
}
