//! The sidebar's Show in File Manager on a folder row: where the host reveals on a worker thread
//! (`Services::reveal_many`, Linux), the menu item never runs the in-place `reveal` on the UI
//! thread, frames keep coming while the file manager is slow, and the reveal shows its row in the
//! activity stack until it ends.

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Revealed, Services};

const T: std::time::Duration = std::time::Duration::from_secs(10);

/// One photo in a fresh temp folder, with the Folders section in the sidebar.
fn app() -> (Headless, PathBuf, String) {
    use lightcraft_catalog::{Op, Photo, Source};
    let root = std::env::temp_dir().join(format!("lc-sidebar-reveal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 160, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(root.join("beach.png"), png).unwrap();
    let id = session.catalog.alloc_photo_id();
    let photo =
        Photo::new(id, Source::File { path: root.join("beach.png").to_string_lossy().into() }, "beach.png", "PNG", 8, 8, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 1200.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "sidebar": ["folders"]}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..8 {
        h.step();
    }
    let row = format!("source:libfolder:{}", root.to_string_lossy().replace('\\', "/"));
    (h, root, row)
}

#[test]
fn a_folder_rows_reveal_runs_off_the_ui_thread() {
    let (mut h, root, row) = app();
    h.app.services.reveal = Some(Box::new(|_: &str| panic!("the sidebar must use the worker-thread reveal")));
    let (started, entered) = channel::<Vec<String>>();
    let (release, held) = channel::<()>();
    let held = Mutex::new(held);
    h.app.services.reveal_many = Some(Arc::new(move |paths: &[String]| {
        started.send(paths.to_vec()).map_err(|e| e.to_string())?;
        held.lock().unwrap().recv_timeout(T).map_err(|e| e.to_string())?;
        Ok(Revealed::All)
    }));
    let r = h.request("ui.clickWidget", json!({"id": row, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": "folder:showInFileManager"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let paths = entered.recv_timeout(T).expect("the reveal started");
    assert_eq!(paths.len(), 1);
    assert_eq!(PathBuf::from(&paths[0]), root, "the folder itself is revealed");
    let frames = h.frames();
    h.step();
    assert_eq!(h.frames(), frames + 1, "frames keep coming while the reveal is held");
    assert!(h.app.session.activity.list().iter().any(|row| row.kind == "revealFiles"), "the reveal shows a row while it runs");
    release.send(()).unwrap();
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()));
    assert!(!h.app.session.activity.list().iter().any(|row| row.kind == "revealFiles"), "the row ends with the reveal");
    assert!(h.app.ui.toast.is_none(), "a reveal that showed everything adds no toast");
    let _ = std::fs::remove_dir_all(&root);
}
