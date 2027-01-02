//! Showing a Local folder picks the active photo the way every other source does (issue #1447):
//! the current one when the folder shows it, else the folder's first photo, so Photo Grid marks
//! it, the info and histogram describe it, and Detail opens on it instead of a photo from
//! another source.

use std::time::Duration;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::headless::Headless;
use crate::state::ViewMode;

const T: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.view = ViewMode::PhotoGrid;
    Headless::new(app, [1300.0, 900.0], 1.0)
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command} {params}: {r}");
    h.settle(SETTLE);
    r
}

/// A folder of `n` small PNGs (different bytes each) in the temporary folder.
fn folder(name: &str, n: u8) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    for i in 0..n {
        let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40 * i, 255]);
        std::fs::write(dir.join(format!("p{i}.png")), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    }
    dir
}

fn active(h: &Headless) -> Option<PhotoId> {
    h.app.session.selection.active
}

#[test]
fn browsing_a_local_folder_makes_its_first_photo_active() {
    let mut h = demo();
    h.settle(SETTLE);
    let dir = folder("browse-active", 3);
    // a library photo is active: the folder doesn't show it
    let before = h.app.session.visible_cloned()[0];
    exec(&mut h, "library.select", json!({"ids": [before.0]}));
    exec(&mut h, "library.browse", json!({"path": dir.to_string_lossy()}));
    let vis = h.app.session.visible_cloned();
    assert_eq!(vis.len(), 3);
    assert_eq!(active(&h), Some(vis[0]), "the folder's first photo is active, not a photo the grid doesn't show");
    assert_eq!(h.app.session.selection.ids, vec![vis[0]], "and selected");
    // the grid marks it, and Detail opens on it
    assert!(h.app.widgets.iter().any(|(w, _)| *w == format!("thumb:{}", vis[0].0)));
    h.request("ui.set", json!({"view": "detail"}), T);
    h.settle(SETTLE);
    assert_eq!(active(&h), Some(vis[0]));

    // the folder shows the current photo again: it stays active
    h.request("ui.set", json!({"view": "photoGrid"}), T);
    exec(&mut h, "library.select", json!({"ids": [vis[2].0]}));
    exec(&mut h, "library.source", json!({"kind": "all"}));
    assert_ne!(active(&h), Some(vis[2]), "All Photos doesn't list Local photos");
    exec(&mut h, "library.select", json!({"ids": [vis[2].0]}));
    exec(&mut h, "library.browse", json!({"path": dir.to_string_lossy()}));
    assert_eq!(active(&h), Some(vis[2]), "a photo the folder shows stays active");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn local_delete_leaves_the_photo_in_place_when_trash_is_unavailable() {
    crate::panels::trash_files::NO_TRASH.set(true);
    // its file, that is: with no Trash to move it to, the photo goes to Recently Deleted
    let mut h = demo();
    let dir = folder("local-trash-unavailable", 1);
    exec(&mut h, "library.browse", json!({"path": dir}));
    let id = active(&h).unwrap();
    let bar = crate::menubar::menu_bar(&h.app);
    let photo = &bar.iter().find(|(title, _)| title == "Photo").unwrap().1;
    assert!(photo.iter().any(|item| matches!(item, crate::menubar::MenuNode::Item { id, enabled: true, .. } if id == "photo.delete")));
    let r = h.request("ui.key", json!({"key": "Delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::ConfirmDelete { count: 1 })), "{:?}", h.app.ui.dialog);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.catalog.photo(id).is_some_and(|p| p.deleted) && dir.join("p0.png").exists());
    exec(&mut h, "library.browse", json!({"path": dir}));
    assert!(h.app.session.visible_cloned().is_empty(), "the deleted photo stays out of the folder");
    std::fs::remove_dir_all(dir).unwrap();
}

/// An album behaves the same (it already did: kept here as the rule's reference).
#[test]
fn choosing_an_album_keeps_or_picks_the_active_photo() {
    let mut h = demo();
    h.settle(SETTLE);
    let album = h.app.session.catalog.albums().find(|a| !a.folder && !a.is_smart() && a.photos.len() > 1).map(|a| (a.id, a.photos.clone()));
    let (album, photos) = album.expect("the demo library has an album");
    let outside = h.app.session.visible_cloned().into_iter().find(|p| !photos.contains(p)).expect("a photo outside the album");
    exec(&mut h, "library.select", json!({"ids": [outside.0]}));
    exec(&mut h, "library.source", json!({"kind": "album", "id": album.0}));
    let vis = h.app.session.visible_cloned();
    assert_eq!(active(&h), vis.first().copied());
    exec(&mut h, "library.select", json!({"ids": [vis[1].0]}));
    exec(&mut h, "library.source", json!({"kind": "all"}));
    exec(&mut h, "library.source", json!({"kind": "album", "id": album.0}));
    assert_eq!(active(&h), Some(vis[1]));
}

/// A Local folder whose reading thread can't start (the system is out of threads) is an error that
/// leaves the view as it was: the source, the folder and the photos shown, and the probe cache (#7789). The next try
/// works.
#[test]
fn a_browse_whose_worker_cannot_start_leaves_the_view_as_it_was() {
    let mut h = demo();
    h.settle(SETTLE);
    let dir = folder("browse-refused", 2);
    let before = (h.app.session.source, h.app.session.browse.clone(), h.app.session.visible_cloned());
    assert_ne!(before.0, lightcraft_engine::LibrarySource::Folder);
    let kept = dir.join("cached.png").to_string_lossy().into_owned();
    h.app.session.import_probes.insert(kept.clone(), lightcraft_engine::media::ProbeInfo::default());
    crate::tasks::refused::next(1);
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("could not start"), "{r}");
    h.settle(SETTLE);
    assert_eq!((h.app.session.source, h.app.session.browse.clone(), h.app.session.visible_cloned()), before);
    assert!(h.app.scan.is_none());
    assert!(h.app.session.import_probes.contains_key(&kept), "the probe cache went back to the session");
    exec(&mut h, "library.browse", json!({"path": dir.to_string_lossy()}));
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::Folder);
    assert_eq!(h.app.session.visible_cloned().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same while another Local folder is still being read: that scan goes on, and its photos arrive (#7789).
#[test]
fn a_browse_whose_worker_cannot_start_leaves_the_running_browse_reading() {
    let mut h = demo();
    h.settle(SETTLE);
    let (reading, refused) = (folder("browse-reading", 2), folder("browse-reading-refused", 1));
    let given = reading.to_string_lossy().into_owned();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    crate::import::browse(&mut h.app, &given, None).unwrap();
    let before = (h.app.session.source, h.app.session.browse.clone());
    crate::tasks::refused::next(1);
    let r = crate::import::browse(&mut h.app, &refused.to_string_lossy(), None);
    assert!(r.as_ref().is_err_and(|e| e.contains("could not start")), "{r:?}");
    h.step();
    assert!(h.app.scan.is_some(), "the first folder is still being read");
    assert_eq!((h.app.session.source, h.app.session.browse.clone()), before);
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    h.settle(SETTLE);
    assert!(h.app.scan.is_none());
    let shown: Vec<_> = h.app.session.visible_cloned().into_iter().map(|id| h.app.session.catalog.photo(id).unwrap().file_name.clone()).collect();
    assert_eq!(shown.len(), 2, "its photos arrived: {shown:?}");
    for dir in [reading, refused] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
