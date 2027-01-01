//! An import the library refuses: the message says that adding the photos failed and why, not that the files were not
//! readable, and an album named for the import is not left behind empty (#6873). One the library takes but can't save
//! yet counts as added.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_catalog::{Catalog, MemStore, Op, Photo, Source, Store, WriteCheck};
use lightcraft_engine::EngineError;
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

/// A library in an older format that takes other writes at once, while its snapshot, and the copies kept before one, are
/// only written on the snapshot's own thread, once the test lets them: from the window's thread they are refused.
#[derive(Clone)]
struct HeldUpgrade {
    files: MemStore,
    background: bool,
    fails: Arc<AtomicBool>,
    /// A snapshot waits for `released`.
    waits: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    /// The log's replacement after it waits for `log_released`.
    log_waits: Arc<AtomicBool>,
    log_released: Arc<AtomicBool>,
    /// That replacement fails then.
    log_fails: Arc<AtomicBool>,
    /// The question whether the folder takes writes is answered with an error.
    refuses: Arc<AtomicBool>,
}

impl HeldUpgrade {
    /// Holding an empty library in an older format, and what its snapshot file holds.
    fn new(fails: bool) -> (HeldUpgrade, Vec<u8>) {
        let flag = |on: bool| Arc::new(AtomicBool::new(on));
        let files = MemStore::new();
        let old = format!(r#"{{"format":"lightcraft-catalog","version":26,"seq":0,"catalog":{}}}"#, Catalog::new().to_snapshot()).into_bytes();
        files.set("catalog.snap", old.clone());
        let (waits, released, log_waits, log_released) = (flag(false), flag(false), flag(false), flag(false));
        let (log_fails, refuses) = (flag(false), flag(false));
        (HeldUpgrade { files, background: false, fails: flag(fails), waits, released, log_waits, log_released, log_fails, refuses }, old)
    }

    /// Say so in `waits`, and wait for `released`.
    fn hold(waits: &AtomicBool, released: &AtomicBool) -> std::io::Result<()> {
        waits.store(true, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        while !released.load(Ordering::SeqCst) {
            if t0.elapsed() > T {
                return Err(std::io::Error::other("never released"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

impl Store for HeldUpgrade {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name.starts_with("catalog.snap") {
            if !self.background {
                return Err(std::io::Error::other("written on the window's thread"));
            }
            if self.fails.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("disk full"));
            }
            Self::hold(&self.waits, &self.released)?;
        } else if name == "catalog.log" && !self.background && !self.log_released.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("replaced on the window's thread"));
        } else if name == "catalog.log" && self.log_fails.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("log not writable"));
        }
        self.files.write_atomic(name, data)
    }
    fn write_atomic_later(&mut self, name: &str, data: &[u8]) -> std::sync::mpsc::Receiver<std::io::Result<()>> {
        let (tx, done) = std::sync::mpsc::channel();
        let (mut later, name, data) = (HeldUpgrade { background: true, ..self.clone() }, name.to_owned(), data.to_vec());
        std::thread::spawn(move || {
            let _ = tx.send(Self::hold(&later.log_waits, &later.log_released).and_then(|()| later.write_atomic(&name, &data)));
        });
        done
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn check_writes(&mut self) -> WriteCheck {
        let (answer, check) = WriteCheck::new();
        let refuses = self.refuses.load(Ordering::SeqCst);
        answer.send(if refuses { Err(std::io::Error::other("disk full")) } else { Ok(()) }).unwrap();
        check
    }
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        Some(Box::new(HeldUpgrade { background: true, ..self.clone() }))
    }
    fn describe(&self) -> String {
        "held upgrade".into()
    }
}

/// A copy that a library in an older format can't hold yet (a DNG's origin, a preset's country code) upgrades it first,
/// without holding the window when the drive takes a small write but not the snapshot. An upgrade that fails says why and
/// brings the review back, and the next try goes through (review of #6905).
#[test]
fn a_copy_that_needs_a_newer_library_format_upgrades_it_without_holding_the_window() {
    for dng in [true, false] {
        let dir = card(&format!("copy-upgrade-{dng}"), 2);
        let copies = dir.join("copies");
        let (store, old) = HeldUpgrade::new(true);
        let mut h = review(&dir, Box::new(store.clone()), true);
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = true;
            opts.destination = copies.to_string_lossy().into_owned();
            opts.dng = dng;
            if !dng {
                opts.metadata_preset = "Place".into();
            }
        }
        let toast = import(&mut h);
        assert!(toast.contains("disk full"), "dng {dng}: {toast}");
        assert!(h.step_until(SETTLE, |h| h.app.ui.dialog.is_some()), "dng {dng}: the review is back");
        assert!(!copies.exists());
        store.fails.store(false, Ordering::SeqCst);
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.step_until(T, |_| store.waits.load(Ordering::SeqCst)), "dng {dng}: the upgrade is under way");
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.import.is_some() && !copies.exists(), "dng {dng}: the import waits for it");
        store.released.store(true, Ordering::SeqCst);
        assert!(h.step_until(T, |_| store.log_waits.load(Ordering::SeqCst)), "dng {dng}: the log is being reset");
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.import.is_some() && !copies.exists(), "dng {dng}: the import waits for that too");
        store.log_released.store(true, Ordering::SeqCst);
        assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "dng {dng}: the import ends");
        assert_eq!((copies.exists(), h.app.session.catalog.len()), (true, 2), "dng {dng}");
        assert_eq!(store.files.get("catalog.snap.v26-0"), Some(old), "dng {dng}: the way back is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An import cancelled while it upgrades the library stays in the activity list until the upgrade is done, and another
/// library is not opened before that: closing this one would hold the window until the drive answers (review of #6905).
#[test]
fn a_cancelled_import_keeps_its_upgrade_in_the_list_and_the_library_open() {
    for log in [false, true] {
        let dir = card(&format!("copy-upgrade-cancelled-{log}"), 2);
        let (store, _) = HeldUpgrade::new(false);
        let mut h = review(&dir, Box::new(store.clone()), true);
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = true;
            opts.destination = dir.join("copies").to_string_lossy().into_owned();
            opts.dng = true;
        }
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        store.released.store(log, Ordering::SeqCst);
        let held = if log { store.log_waits.clone() } else { store.waits.clone() };
        assert!(h.step_until(T, |_| held.load(Ordering::SeqCst)), "log {log}: the upgrade is under way");
        let import_row = |h: &Headless| h.app.session.activity.list().into_iter().find(|t| t.kind == "import");
        let row = import_row(&h).expect("the import is in the activity list");
        h.app.session.activity.cancel(row.id).unwrap();
        for _ in 0..5 {
            h.step();
        }
        let row = import_row(&h).expect("the upgrade is in the activity list");
        assert!(!row.cancellable && row.label.contains("library"), "log {log}: {row:?}");
        let open = json!({"command": "app.openLibrary", "params": {"path": dir.join("other").to_string_lossy()}});
        let r = h.request("engine.execute", open.clone(), T);
        assert!(r["error"].to_string().contains("before switching libraries"), "log {log}: {r}");
        assert!(!store.log_released.load(Ordering::SeqCst) && h.app.import.is_some(), "log {log}: nothing waited for the drive");
        store.released.store(true, Ordering::SeqCst);
        store.log_released.store(true, Ordering::SeqCst);
        assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "log {log}: the import ends");
        assert_eq!((dir.join("copies").exists(), h.app.session.catalog.len()), (false, 0), "log {log}");
        let r = h.request("engine.execute", open, T);
        assert_eq!(r["ok"], true, "log {log}: {r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// While an import upgrades the library, a command that needs the same upgrade doesn't wait for it on the window's thread:
/// one that asks first is refused, and an edit the older format can't hold whole is saved once the upgrade is done. The
/// frames go on, and the import can be cancelled (review of #6905).
#[test]
fn a_command_that_needs_the_upgrade_under_way_does_not_wait_for_it() {
    let dir = card("copy-upgrade-edited", 2);
    let (store, _) = HeldUpgrade::new(false);
    let mut h = review(&dir, Box::new(store.clone()), true);
    let id = h.app.session.catalog.alloc_photo_id();
    let source = Source::File { path: dir.join("old.png").to_string_lossy().into_owned() };
    h.app.session.commit("Add", Op::AddPhoto { photo: Box::new(Photo::new(id, source, "old.png", "PNG", 4, 3, "")) }).unwrap();
    h.app.session.persist().unwrap();
    h.app.session.selection = lightcraft_engine::Selection::single(id);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.copy = true;
        opts.destination = dir.join("copies").to_string_lossy().into_owned();
        opts.dng = true;
    }
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |_| store.waits.load(Ordering::SeqCst)), "the upgrade is under way");
    let code = json!({"command": "photo.setMeta", "params": {"ids": [id.0], "countryCode": "FR"}});
    let compact = json!({"command": "library.compact", "params": {}});
    for command in [&code, &compact] {
        let r = h.request("engine.execute", command.clone(), T);
        assert!(r["error"].to_string().contains("try again in a moment"), "{r}");
    }
    let edited = h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0}));
    assert!(matches!(edited, Err(EngineError::NotSaved(_))), "{edited:?}");
    assert!(h.app.session.unsaved().is_some(), "the edit waits to be saved");
    assert!(h.app.session.upgrade_under_way(), "nothing waited for the drive");
    let import_row = |h: &Headless| h.app.session.activity.list().into_iter().find(|t| t.kind == "import");
    let row = import_row(&h).expect("the import is in the activity list");
    h.app.session.activity.cancel(row.id).unwrap();
    for _ in 0..5 {
        h.step();
    }
    assert!(import_row(&h).is_some_and(|row| !row.cancellable), "the cancel is taken");
    assert!(h.app.session.upgrade_under_way() && !store.log_waits.load(Ordering::SeqCst), "still nothing waited");
    // (once the snapshot is written the library is in the current format, though its log is still to be reset)
    store.released.store(true, Ordering::SeqCst);
    assert!(h.step_until(T, |_| store.log_waits.load(Ordering::SeqCst)), "the log is being reset");
    let r = h.request("engine.execute", code, T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.unsaved(), None, "the edit is saved too");
    let r = h.request("engine.execute", compact, T);
    assert!(r["error"].to_string().contains("try again in a moment"), "{r}");
    store.log_released.store(true, Ordering::SeqCst);
    assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "the import ends");
    assert_eq!((dir.join("copies").exists(), h.app.session.catalog.len()), (false, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An upgrade whose snapshot is written, but whose log can't be reset after it, stops the copy with that reason: the drive
/// may have stopped taking writes. The next try goes through (review of #6905).
#[test]
fn a_copy_is_refused_when_the_log_cannot_be_reset_after_the_upgrade() {
    let dir = card("copy-upgrade-reset", 2);
    let copies = dir.join("copies");
    let (store, old) = HeldUpgrade::new(false);
    for flag in [&store.released, &store.log_released, &store.log_fails] {
        flag.store(true, Ordering::SeqCst);
    }
    let mut h = review(&dir, Box::new(store.clone()), true);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.copy = true;
        opts.destination = copies.to_string_lossy().into_owned();
        opts.dng = true;
    }
    let toast = import(&mut h);
    assert!(toast.contains("log not writable"), "{toast}");
    assert_ne!(store.files.get("catalog.snap"), Some(old), "the snapshot was written");
    assert!(h.step_until(SETTLE, |h| h.app.ui.dialog.is_some()), "the review is back");
    assert_eq!((copies.exists(), h.app.session.catalog.len()), (false, 0));
    store.log_fails.store(false, Ordering::SeqCst);
    let toast = import(&mut h);
    assert_eq!((copies.exists(), h.app.session.catalog.len()), (true, 2), "{toast}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same when something else started that upgrade, and its snapshot is written by the time the copy is asked for: the
/// library is in the new format then, but the copy waits until the log is reset too (review of #6905).
#[test]
fn a_copy_waits_for_the_reset_of_an_upgrade_that_it_did_not_start() {
    for fails in [true, false] {
        let dir = card(&format!("copy-upgrade-joined-{fails}"), 2);
        let copies = dir.join("copies");
        let (store, old) = HeldUpgrade::new(false);
        store.released.store(true, Ordering::SeqCst);
        let mut h = review(&dir, Box::new(store.clone()), true);
        if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = true;
            opts.destination = copies.to_string_lossy().into_owned();
            opts.dng = true;
        }
        h.app.session.compact_soon();
        assert!(h.step_until(T, |_| store.log_waits.load(Ordering::SeqCst)), "the log is being reset");
        assert_ne!(store.files.get("catalog.snap"), Some(old), "the snapshot is written");
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        // (long enough for the drive's answer, after which the copy would go ahead)
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(500) {
            h.step();
        }
        assert!(h.app.import.is_some() && !copies.exists(), "the copy waits");
        store.log_fails.store(fails, Ordering::SeqCst);
        store.log_released.store(true, Ordering::SeqCst);
        assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "the import ends");
        let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert_eq!((copies.exists(), h.app.session.catalog.len()), if fails { (false, 0) } else { (true, 2) }, "{toast}");
        if fails {
            assert!(toast.contains("log not writable"), "{toast}");
            assert!(h.step_until(SETTLE, |h| h.app.ui.dialog.is_some()), "the review is back");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A copy refused while the library is still being upgraded says so once that is done: until then its row stays and no
/// other library is opened, which would hold the window until the drive answers (review of #6905).
#[test]
fn a_refused_copy_keeps_the_upgrade_under_way_in_the_list_and_the_library_open() {
    let dir = card("copy-upgrade-refused", 2);
    let (store, _) = HeldUpgrade::new(false);
    store.released.store(true, Ordering::SeqCst);
    let mut h = review(&dir, Box::new(store.clone()), true);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.copy = true;
        opts.destination = dir.join("copies").to_string_lossy().into_owned();
        opts.dng = true;
    }
    h.app.session.compact_soon();
    assert!(h.step_until(T, |_| store.log_waits.load(Ordering::SeqCst)), "the log is being reset");
    store.refuses.store(true, Ordering::SeqCst);
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..5 {
        h.step();
    }
    let row = h.app.session.activity.list().into_iter().find(|t| t.kind == "import").expect("the upgrade is in the activity list");
    assert!(!row.cancellable && row.label.contains("library"), "{row:?}");
    let open = json!({"command": "app.openLibrary", "params": {"path": dir.join("other").to_string_lossy()}});
    let r = h.request("engine.execute", open, T);
    assert!(r["error"].to_string().contains("before switching libraries"), "{r}");
    assert!(h.app.ui.dialog.is_none(), "the review isn't back yet");
    store.log_released.store(true, Ordering::SeqCst);
    assert!(h.step_until(SETTLE, |h| h.app.ui.dialog.is_some()), "the review is back");
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("disk full"), "{toast}");
    assert_eq!((h.app.import.is_some(), dir.join("copies").exists(), h.app.session.catalog.len()), (false, false, 0));
    let _ = std::fs::remove_dir_all(&dir);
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
    assert!(toast.contains("could not be saved") && !toast.contains("A step of the import failed"), "{toast}");
    let catalog = &h.app.session.catalog;
    assert_eq!(catalog.len(), usize::from(count));
    let albums: Vec<usize> = catalog.albums().map(|a| a.photos.len()).collect();
    assert_eq!(albums, [usize::from(count)], "every photo is in the one album");
    let _ = std::fs::remove_dir_all(&dir);
}
