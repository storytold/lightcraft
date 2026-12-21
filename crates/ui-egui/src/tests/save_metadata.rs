//! Photo ▸ Save Metadata to File says which photos' sidecars it couldn't write, and why (#6440).

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{LightcraftApp, Services};

#[test]
fn photos_whose_metadata_cannot_be_saved_are_counted_with_the_first_reason() {
    let dir = std::env::temp_dir().join(format!("lc-ui-save-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // two photos are in a folder that is gone, so their sidecars can't be written
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "gone/one.jpg"), (2, "gone/two.jpg"), (3, "good.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    std::fs::write(dir.join("good.jpg"), b"jpg").unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });

    let saved = app.run("photo.saveMetadataToFile", json!({"ids": [1, 2, 3]})).unwrap();
    assert_eq!(saved["failed"].as_array().map(Vec::len), Some(2), "{saved}");
    let reason = saved["failed"][0]["error"].as_str().unwrap();
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("save metadata for 2 photos") && toast.contains(reason), "{toast:?} / {saved}");

    // a save that writes everything clears the earlier failure
    let saved = app.run("photo.saveMetadataToFile", json!({"ids": [3]})).unwrap();
    assert_eq!(saved["failed"], json!([]), "{saved}");
    assert!(app.ui.metadata_failed_toast.is_none(), "{:?}", app.ui.metadata_failed_toast);
    let _ = std::fs::remove_dir_all(&dir);
}
