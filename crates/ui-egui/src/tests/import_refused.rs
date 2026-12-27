//! An import the library refuses: the message says that adding the photos failed and why, not that the files were not
//! readable, and an album named for the import is not left behind empty (#6873). One the library takes but can't save
//! yet counts as added.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_catalog::{Catalog, MemStore, Store, WriteCheck};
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

/// A library folder that takes no more changes while the flag is set.
struct Full(MemStore, Arc<AtomicBool>);

impl Full {
    fn check(&self) -> std::io::Result<()> {
        if self.1.load(Ordering::Relaxed) { Err(std::io::Error::other("disk full")) } else { Ok(()) }
    }
}

impl Store for Full {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.0.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.0.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.0.truncate(name, len)
    }
    fn describe(&self) -> String {
        "full".into()
    }
}

/// A new folder for a test, with `photos` different pictures in its `card`.
fn card(name: &str, photos: u8) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("card")).unwrap();
    for n in 0..photos {
        let data = (0..40 * 30).map(|i| [(i % 40 * 6) as u8, 90, n, 255]).collect();
        let img = lightcraft_raster::Rgba8 { width: 40, height: 30, data };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("card").join(format!("photo{n:02}.png")), png).unwrap();
    }
    dir
}

/// A library in an older format, whose folder takes no snapshot: it can't be upgraded.
fn older() -> Box<dyn Store> {
    let files = MemStore::new();
    let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":30,"seq":0,"catalog":{}}}"#, Catalog::new().to_snapshot());
    files.set("catalog.snap", snapshot.into_bytes());
    Box::new(NoSnapshots(files))
}

/// The review of the photos in `dir`'s card with a new album chosen, open in the library `catalog` holds. `on_disk`: the
/// library has a folder of its own, so photos can be copied.
fn review(dir: &Path, catalog: Box<dyn Store>, on_disk: bool) -> Headless {
    let library = dir.join("library");
    std::fs::create_dir_all(&library).unwrap();
    let mut session = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: library, catalog, files: Box::new(MemStore::new()), on_disk };
    session.open_library_in(stores, false).unwrap();
    let mut session = session.with_fs();
    session.execute("metadata.savePreset", &json!({"name": "Place", "fields": {"countryCode": "FR"}})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 1400.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.join("card").to_string_lossy()]}}), T);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens");
    let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("the review is open") };
    opts.new_album = Some("Holiday".into());
    h
}

/// Confirm the review and wait for the import: what it says at the end.
fn import(h: &mut Headless) -> String {
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = std::time::Instant::now();
    while h.app.import.is_some() && t0.elapsed() < IMPORT_TIMEOUT {
        h.step();
    }
    assert!(h.app.import.is_none(), "the import finished");
    h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default()
}

#[test]
fn a_refused_import_says_why_and_leaves_no_album() {
    // (a copy is refused before it starts; photos added in place, when they are added)
    for copy in [false, true] {
        let dir = card(&format!("refused-{copy}"), 2);
        let mut h = review(&dir, older(), copy);
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            // (a country code needs the upgrade)
            opts.metadata_preset = "Place".into();
            opts.copy = copy;
            opts.destination = dir.join("copies").to_string_lossy().into_owned();
        }
        // (one of the photos is damaged after the review listed it)
        std::fs::write(dir.join("card").join("photo01.png"), b"damaged").unwrap();
        let toast = import(&mut h);
        assert!(toast.contains("disk full"), "copy {copy}: {toast}");
        // (a copy stops before it reads the photos)
        assert_eq!(toast.contains("1 not readable"), !copy, "copy {copy}: {toast}");
        assert_eq!(toast.contains("Adding 1 photo to the library failed"), !copy, "copy {copy}: {toast}");
        assert_eq!(h.app.session.catalog.len(), 0);
        assert_eq!(h.app.session.catalog.albums().count(), 0, "copy {copy}: no empty album stays");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A copy into a library that can't be saved ends before any file is copied, with its review open again as it was, and
/// goes through once the library can be saved.
#[test]
fn a_copy_into_a_library_that_cannot_be_saved_copies_nothing() {
    let dir = card("copy-unsaved", 2);
    let copies = dir.join("copies");
    let full = Arc::new(AtomicBool::new(false));
    let mut h = review(&dir, Box::new(Full(MemStore::new(), full.clone())), true);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.copy = true;
        opts.destination = copies.to_string_lossy().into_owned();
    }
    full.store(true, Ordering::Relaxed);
    let toast = import(&mut h);
    assert!(toast.contains("disk full"), "{toast}");
    assert!(!copies.exists());
    assert!(h.step_until(SETTLE, |h| h.app.ui.dialog.is_some()), "the review is back");
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the review is back") };
    assert_eq!((opts.new_album.as_deref(), opts.copy), (Some("Holiday"), true));
    assert_eq!((h.app.session.catalog.len(), h.app.session.catalog.albums().count()), (0, 0));
    assert_eq!(h.app.session.unsaved(), None, "nothing is left to save");
    full.store(false, Ordering::Relaxed);
    let toast = import(&mut h);
    assert!(toast.contains("Imported 2 photos"), "{toast}");
    assert!(copies.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library folder on a drive that is slow to answer whether it takes writes: the answer is the test's.
struct Stalled(MemStore, Arc<Mutex<Option<Answer>>>);
type Answer = std::sync::mpsc::Sender<std::io::Result<()>>;

impl Store for Stalled {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.0.truncate(name, len)
    }
    fn check_writes(&mut self) -> WriteCheck {
        let (answer, check) = WriteCheck::new();
        *self.1.lock().unwrap() = Some(answer);
        check
    }
    fn describe(&self) -> String {
        "stalled".into()
    }
}

/// While the library's drive hasn't answered, the window goes on, no file is copied, and the import can be cancelled, also
/// when the answer comes in the same frame as the cancel.
#[test]
fn a_copy_waits_for_a_stalled_drive_without_holding_the_window() {
    for (cancel, answered) in [(true, false), (true, true), (false, true)] {
        let dir = card(&format!("copy-stalled-{cancel}-{answered}"), 2);
        let copies = dir.join("copies");
        let answer = Arc::new(Mutex::new(None));
        let mut h = review(&dir, Box::new(Stalled(MemStore::new(), answer.clone())), true);
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = true;
            opts.destination = copies.to_string_lossy().into_owned();
        }
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.import.is_some() && !copies.exists());
        let rows = h.app.session.activity.list();
        let row = rows.iter().find(|t| t.kind == "import").expect("the import is in the activity list");
        if cancel {
            h.app.session.activity.cancel(row.id).unwrap();
        }
        if answered {
            answer.lock().unwrap().take().unwrap().send(Ok(())).unwrap();
        }
        assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "the import ends");
        assert_eq!((copies.exists(), h.app.session.catalog.len()), if cancel { (false, 0) } else { (true, 2) });
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Photos the library has taken but can't write to disk yet are added, and those after them join the same new album.
#[test]
fn an_import_that_cannot_be_saved_yet_keeps_its_photos_in_one_album() {
    let count = u8::try_from(lightcraft_engine::import::batch_size() * 2 + 1).unwrap();
    let dir = card("unsaved", count);
    let full = Arc::new(AtomicBool::new(false));
    let mut h = review(&dir, Box::new(Full(MemStore::new(), full.clone())), false);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.copy = false;
    }
    full.store(true, Ordering::Relaxed);
    let toast = import(&mut h);
    assert!(toast.contains(&format!("Imported {count} photos")) && toast.contains("disk full"), "{toast}");
    assert!(!toast.contains("not readable") && !toast.contains("to the library failed"), "{toast}");
    let catalog = &h.app.session.catalog;
    assert_eq!(catalog.len(), usize::from(count));
    let albums: Vec<usize> = catalog.albums().map(|a| a.photos.len()).collect();
    assert_eq!(albums, [usize::from(count)], "every photo is in the one album");
    let _ = std::fs::remove_dir_all(&dir);
}
