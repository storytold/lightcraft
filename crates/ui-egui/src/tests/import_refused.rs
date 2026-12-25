//! An import the library refuses: the message says that adding the photos failed and why, not that the files were not
//! readable, and an album named for the import is not left behind empty (#6873).

use std::time::Duration;

use lightcraft_catalog::{Catalog, MemStore, Store};
use lightcraft_engine::library::LibraryStores;
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);

/// A library folder whose snapshot can't be written: a library in an older format can't be upgraded there.
struct NoSnapshots(MemStore);

impl Store for NoSnapshots {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0.read(name)
    }
    fn write_atomic(&mut self, _name: &str, _data: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.0.truncate(name, len)
    }
    fn describe(&self) -> String {
        "no snapshots".into()
    }
}

/// The review of one photo, open in an older library that can't be upgraded, with a metadata preset that needs the
/// upgrade and a new album chosen.
fn review(dir: &std::path::Path) -> Headless {
    let data = (0..40 * 30).map(|i| [(i % 40 * 6) as u8, 90, 7, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: 40, height: 30, data };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(dir.join("photo.png"), png).unwrap();
    let files = MemStore::new();
    let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":30,"seq":0,"catalog":{}}}"#, Catalog::new().to_snapshot());
    files.set("catalog.snap", snapshot.into_bytes());
    let mut session = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "older".into(), catalog: Box::new(NoSnapshots(files)), files: Box::new(MemStore::new()), on_disk: false };
    session.open_library_in(stores, false).unwrap();
    let mut session = session.with_fs();
    session.execute("metadata.savePreset", &json!({"name": "Place", "fields": {"countryCode": "FR"}})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 1400.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), T);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens");
    let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("the review is open") };
    opts.metadata_preset = "Place".into();
    opts.new_album = "Holiday".into();
    h
}

#[test]
fn a_refused_import_says_why_and_leaves_no_album() {
    // (a copy is refused before it starts; photos added in place, when they are added)
    for copy in [false, true] {
        let dir = std::env::temp_dir().join(format!("lc-ui-import-refused-{copy}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card")).unwrap();
        let mut h = review(&dir.join("card"));
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = copy;
            opts.destination = dir.join("copies").to_string_lossy().into_owned();
        }
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        let t0 = std::time::Instant::now();
        while h.app.import.is_some() && t0.elapsed() < IMPORT_TIMEOUT {
            h.step();
        }
        assert!(h.app.import.is_none(), "the import finished");
        let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(toast.contains("disk full") && !toast.contains("not readable"), "copy {copy}: {toast}");
        assert_eq!(h.app.session.catalog.len(), 0);
        assert_eq!(h.app.session.catalog.albums().count(), 0, "copy {copy}: no empty album stays");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
