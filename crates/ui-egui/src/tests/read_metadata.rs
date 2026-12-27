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

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [3], "wait": true})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert!(app.ui.toast.is_none() && app.ui.metadata_failed_toast.is_none(), "nothing failed: {:?}", app.ui.toast);

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2, 3], "wait": true})).unwrap();
    let reason = read["failed"][0]["error"].as_str().unwrap();
    // (the failure has its own toast line, under any notice the same read gave)
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("2 photos") && toast.contains(reason), "{toast:?} / {read}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In the app Read Metadata from File returns at once and reads the files on a worker thread; what the worker read goes
/// on the photos when it is done, except a photo edited meanwhile, which keeps its edit and is said to have failed.
#[test]
fn read_metadata_reads_the_files_in_the_background() {
    let dir = std::env::temp_dir().join(format!("lc-ui-read-metadata-bg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "one.jpg"), (2, "two.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(dir.join(name).with_extension("xmp"), packet).unwrap();
    }
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let ctx = egui::Context::default();

    let r = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2]})).unwrap();
    assert_eq!(r, json!({"background": true, "count": 2}));
    assert!(app.tasks.is_running(crate::metadata_read::LABEL));
    assert!(app.session.activity.list().iter().any(|r| r.kind == "readMetadata"));
    // photo 2 is rated before the files are merged: the sidecar must not replace that
    app.run("photo.rate", json!({"ids": [2], "rating": 5})).unwrap();
    assert!(crate::tasks::wait(&mut app, &ctx, std::time::Duration::from_secs(10)));
    assert_eq!(app.session.catalog.photo(PhotoId(1)).unwrap().rating, 4, "the sidecar was read");
    assert_eq!(app.session.catalog.photo(PhotoId(2)).unwrap().rating, 5, "the edit was kept");
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("1 photo") && toast.contains("changed"), "{toast:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
