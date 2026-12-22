//! A folder browsed in Local holding files another app moved or copied there, whose photos My Photos is missing: the
//! folder bar says how many, and its Relink runs Find Missing Photos on the folder. Nothing is relinked by browsing.

use std::time::Duration;

use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::headless::Headless;
use crate::state::ViewMode;

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command} {params}: {r}");
    h.settle(SETTLE);
    r["result"].clone()
}

fn shows(h: &mut Headless, id: &str) -> bool {
    h.request("ui.widgets", json!({}), T).to_string().contains(&format!("\"{id}\""))
}

/// A library of `n` small PNGs imported from `<dir>/old`, and an empty `<dir>/new`: (the app, dir, old, new).
fn library(tag: &str, n: u8) -> (Headless, std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), services);
    app.ui.view = ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let dir = std::env::temp_dir().join(format!("lc-ui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    for i in 0..n {
        let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 90 * i, 255]);
        std::fs::write(old.join(format!("p{i}.png")), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    }
    exec(&mut h, "library.import", json!({"paths": [old.to_string_lossy()]}));
    (h, dir, old, new)
}

fn offered(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == "button:relinkMissingHere")
}

#[test]
fn a_folder_with_my_photos_missing_files_offers_to_relink_them() {
    let (mut h, dir, old, new) = library("missing-here", 3);
    h.view.ctx.enable_accesskit();
    let a = h.app.session.catalog.photos().find(|p| p.file_name == "p0.png").map(|p| p.id).unwrap();
    exec(&mut h, "photo.rate", json!({"ids": [a.0], "rating": 4}));
    // the file checks last saw it there: the note must not wait for something else to look again
    let was = old.join("p0.png").to_string_lossy().to_string();
    assert!(h.step_until(T, |h| h.app.session.media.availability.exists(&was) == Some(true)));
    // another app moves one file and copies the other; a third photo's file is gone, and another file here has only its
    // name and size
    std::fs::rename(old.join("p0.png"), new.join("p0.png")).unwrap();
    std::fs::copy(old.join("p1.png"), new.join("p1.png")).unwrap();
    let size = std::fs::metadata(old.join("p2.png")).unwrap().len();
    std::fs::remove_file(old.join("p2.png")).unwrap();
    std::fs::write(new.join("p2.png"), vec![7u8; size as usize]).unwrap();
    let other = h.app.session.catalog.photos().find(|p| p.file_name == "p2.png").map(|p| p.id).unwrap();
    exec(&mut h, "library.browse", json!({"path": new.to_string_lossy()}));
    let at_new = |h: &Headless| matches!(&h.app.session.catalog.photo(a).unwrap().source, lightcraft_catalog::Source::File { path } if std::path::Path::new(path).starts_with(&new));
    assert!(!at_new(&h), "browsing relinks nothing");
    // (once the answer that it is there is old enough to be checked again)
    let again = lightcraft_engine::availability::RECHECK * 3;
    assert!(h.step_until(again, offered), "the moved one is offered");
    let here = exec(&mut h, "library.missingHere", json!({}));
    assert_eq!(here["ids"], json!([a.0]), "the copied one's photo is not missing, and the look-alike isn't counted: {here}");
    // the next count is asked for on frames that reuse this one too: one drawn for something else in between
    // (a mouse move) would otherwise drop it, and the note would wait for the next input
    let ctx = egui::Context::default();
    let ids = h.app.session.visible_cloned();
    let mut delay = || {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            h.app.caches.grid.missing_here(ui.ctx(), &h.app.session, &ids, u64::MAX);
        });
        out.textures_delta.clear();
        out.viewport_output.values().map(|v| v.repaint_delay).min().unwrap_or(Duration::MAX)
    };
    // (a new context's first frames ask for more frames of their own; the count is made on the first)
    let (_, _, reused) = (delay(), delay(), delay());
    assert!(reused <= Duration::from_secs(5), "{reused:?}");
    assert!(shows(&mut h, "grid:missingHere"));
    h.step();
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    let note = tree.nodes.iter().find(|(_, n)| [n.value(), n.label()].into_iter().flatten().any(|t| t.contains("in My Photos match")));
    assert_eq!(note.expect("the note has a node").1.live(), Some(egui::accesskit::Live::Polite), "screen readers hear it come");
    let r = h.request("ui.clickWidget", json!({"id": "button:relinkMissingHere"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| at_new(h)), "Relink finds it here");
    assert_eq!(h.app.session.catalog.photo(a).map(|p| p.rating), Some(4), "with its rating");
    let at = |id| match &h.app.session.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => String::new(),
    };
    assert!(std::path::Path::new(&at(other)).starts_with(&old), "the look-alike isn't taken for a photo the note didn't count");
    assert!(h.step_until(T, |h| !offered(h)), "and the offer goes");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo whose file is only away (its disk unplugged) and comes back: the note goes, with nothing else changed.
#[test]
fn the_offer_goes_when_the_missing_file_comes_back() {
    let (mut h, dir, old, new) = library("missing-back", 1);
    std::fs::copy(old.join("p0.png"), new.join("p0.png")).unwrap();
    let away = dir.join("away");
    std::fs::rename(&old, &away).unwrap();
    exec(&mut h, "library.browse", json!({"path": new.to_string_lossy()}));
    let again = lightcraft_engine::availability::RECHECK * 3;
    assert!(h.step_until(again, offered), "missing while away");
    std::fs::rename(&away, &old).unwrap();
    assert!(h.step_until(again, |h| !offered(h)), "there again");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file here is replaced after the note counted it, by another picture of its name and size: Relink reads the file
/// again and leaves the photo missing.
#[test]
fn relink_leaves_the_photo_when_the_file_here_was_replaced() {
    let (mut h, dir, old, new) = library("missing-replaced", 1);
    let a = h.app.session.catalog.photos().find(|p| p.file_name == "p0.png").map(|p| p.id).unwrap();
    std::fs::rename(old.join("p0.png"), new.join("p0.png")).unwrap();
    exec(&mut h, "library.browse", json!({"path": new.to_string_lossy()}));
    let again = lightcraft_engine::availability::RECHECK * 3;
    assert!(h.step_until(again, offered), "the moved one is offered");
    let size = std::fs::metadata(new.join("p0.png")).unwrap().len();
    std::fs::write(new.join("p0.png"), vec![7u8; size as usize]).unwrap();
    let r = h.request("ui.clickWidget", json!({"id": "button:relinkMissingHere"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.ui.last_find_missing.is_some()), "the search ends");
    let lightcraft_catalog::Source::File { path } = &h.app.session.catalog.photo(a).unwrap().source else { panic!("a file") };
    assert!(std::path::Path::new(path).starts_with(&old), "{path}");
    let _ = std::fs::remove_dir_all(&dir);
}
