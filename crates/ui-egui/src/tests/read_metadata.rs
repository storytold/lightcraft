//! Photo ▸ Read Metadata from File says which photos it couldn't read, and why (#5535).

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{LightcraftApp, Services};

#[test]
fn photos_whose_metadata_cannot_be_read_are_counted_with_the_first_reason() {
    let dir = std::env::temp_dir().join(format!("lc-ui-read-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "one.jpg"), (2, "two.jpg"), (3, "good.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(dir.join("good.xmp"), packet).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [3]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert!(app.ui.toast.is_none() && app.ui.metadata_failed_toast.is_none(), "nothing failed: {:?}", app.ui.toast);

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2, 3]})).unwrap();
    let reason = read["failed"][0]["error"].as_str().unwrap();
    // (the failure has its own toast line, under any notice the same read gave)
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("2 photos") && toast.contains(reason), "{toast:?} / {read}");
    let _ = std::fs::remove_dir_all(&dir);
}
