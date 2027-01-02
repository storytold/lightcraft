//! The Info panel's reveal button sits beside one photo's path, so it reveals that photo only,
//! also while several are selected. Its camera card names the format of a photo whose size is unknown.

use std::sync::Arc;
use std::sync::mpsc::channel;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Revealed, Services};

const T: std::time::Duration = std::time::Duration::from_secs(10);

#[test]
fn the_info_reveal_button_reveals_only_the_shown_photo() {
    use lightcraft_catalog::{Op, Photo, Source};
    let mut session = lightcraft_engine::Session::new();
    let mut ids = Vec::new();
    let mut files = Vec::new();
    for name in ["a.png", "b.png"] {
        let id = session.catalog.alloc_photo_id();
        let path = format!("/lc-info-reveal/{name}");
        let photo = Photo::new(id, Source::File { path: path.clone() }, name, "PNG", 8, 8, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id.0);
        files.push(path);
    }
    session.execute("library.select", &json!({"ids": ids, "active": ids[1]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 1600.0], 1.0);
    let (revealed, entered) = channel::<Vec<String>>();
    h.app.services.reveal_many = Some(Arc::new(move |paths: &[String]| {
        revealed.send(paths.to_vec()).map_err(|e| e.to_string())?;
        Ok(Revealed::All)
    }));
    let r = h.request("ui.set", json!({"view": "photoGrid", "right": "info"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..8 {
        h.step();
    }
    assert_eq!(h.app.session.selected().len(), 2);
    let r = h.request("ui.clickWidget", json!({"id": "icon:infoReveal"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let paths = entered.recv_timeout(T).expect("the reveal started");
    assert_eq!(paths, files[1..], "only the photo the panel shows");
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()));
}

/// A photo imported while its file was away has a format and no size.
#[test]
fn a_photo_of_unknown_size_still_names_its_format() {
    use lightcraft_catalog::{Op, Photo, Source};
    let mut session = lightcraft_engine::Session::new();
    let id = session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "/lc-info-format/a.dng".into() }, "a.dng", "DNG", 8, 8, "2026-01-01T10:00:00");
    assert_eq!(photo.file_size, 0, "a size not known yet");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    session.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 1600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "right": "info"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..8 {
        h.step();
    }
    let text = h.painted_text();
    assert!(text.iter().any(|t| t == "Dimensions"), "the camera card is shown: {text:?}");
    assert!(text.iter().any(|t| t == "Format") && text.iter().any(|t| t == "DNG"), "{text:?}");
    assert!(!text.iter().any(|t| t == "File size" || t.starts_with("0 B")), "{text:?}");
}
