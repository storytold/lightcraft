//! A failed save is an error, not a silent success: a command whose journal append fails returns
//! [`EngineError::NotSaved`], its change stays applied and queued, and the next save writes it.
//! (Edit In, and a Trash command reporting erased or lost files, say so in the result instead, as `notSaved`.)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Flag, MemStore, Op, Photo, SnapshotPolicy, Source, Store};
use serde_json::json;

use crate::library::{LibraryStores, LibraryWarningKind};
use crate::{EngineError, Session};

/// A store whose writes fail while `fail` is set (a full or unplugged disk).
#[derive(Clone, Default)]
struct Flaky {
    files: MemStore,
    fail: Arc<AtomicBool>,
    /// Only snapshots fail (appends work).
    snapshots_only: bool,
    /// Only appends fail (a dead log handle; fresh files can still be written).
    appends_only: bool,
    /// Simulate running out of space just after the upgrade snapshot.
    full_after_snapshot: bool,
    /// `flush` times out, with nothing held that `unwritten` could name.
    flush_times_out: Arc<AtomicBool>,
    /// The next `write_atomic` fails, the ones after it don't.
    fail_once: Arc<AtomicBool>,
}

impl Flaky {
    fn failing(&self) -> bool {
        self.fail.load(Ordering::SeqCst)
    }
    fn set_failing(&self, on: bool) {
        self.fail.store(on, Ordering::SeqCst);
    }
    /// The files as a crash at this moment would leave them.
    fn crash_copy(&self) -> Flaky {
        let m = MemStore::new();
        *m.files.lock().unwrap() = self.files.files.lock().unwrap().clone();
        Flaky { files: m, ..Default::default() }
    }
}

impl Store for Flaky {
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        self.files.background_writer()
    }
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.fail_once.swap(false, Ordering::SeqCst) || (self.failing() && !self.appends_only) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)?;
        if self.full_after_snapshot && name == "catalog.log" && data.is_empty() {
            self.set_failing(true);
        }
        Ok(())
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.failing() && !self.snapshots_only {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if self.flush_times_out.load(Ordering::SeqCst) {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the log was not flushed (test)"));
        }
        Ok(())
    }
    fn describe(&self) -> String {
        "flaky".into()
    }
}

fn open(store: &Flaky, seed: bool) -> Session {
    open_with(store, Box::new(MemStore::new()), seed)
}

/// `files`: where the preferences go.
fn open_with(store: &Flaky, files: Box<dyn Store>, seed: bool) -> Session {
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files, on_disk: false };
    s.open_library_in(stores, seed).unwrap();
    s
}

/// Library files (prefs.json, presets.json) that can't be written, and how often that was tried.
#[derive(Clone, Default)]
struct NoFiles(Arc<std::sync::atomic::AtomicUsize>);

impl Store for NoFiles {
    fn read(&mut self, _: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn write_atomic(&mut self, _: &str, _: &[u8]) -> std::io::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other("disk full"))
    }
    fn append(&mut self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    }
    fn truncate(&mut self, _: &str, _: u64) -> std::io::Result<()> {
        Ok(())
    }
    fn describe(&self) -> String {
        "no files".into()
    }
}

/// Asking whether the catalog can be saved, as a copy import does on the window's thread, hands over the queued catalog
/// changes and tries nothing else that is due: each would be a wait for the drive.
#[test]
fn asking_whether_the_catalog_saves_retries_no_other_file() {
    let (store, files) = (Flaky::default(), NoFiles::default());
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let id = s.selection.active.unwrap();
    assert!(s.save_prefs().is_err());
    store.set_failing(true);
    assert!(s.execute("photo.rate", &json!({"rating": 4})).is_err());
    store.set_failing(false);
    s.gps_unconfirmed.insert(id);
    let tried = files.0.load(Ordering::SeqCst);
    assert!(tried > 0);
    let check = s.check_catalog_saves().unwrap().expect("a library is open");
    assert!(matches!(check.poll(), Some(Ok(()))));
    assert!(s.pending_log.is_empty(), "the queued change is handed over");
    assert_eq!(files.0.load(Ordering::SeqCst), tried, "no other file was tried again");
    assert!(s.gps_unconfirmed.contains(&id), "whose GPS it is waits for the next save");
}

/// A queued change that needs a format upgrade is a snapshot of the whole catalog: asking whether the catalog can be
/// saved never writes it on the caller's thread, whether it failed before (and is due again) or wasn't tried yet. It says
/// why the change isn't saved, and leaves it to the next save (review of #6905).
#[test]
fn asking_whether_the_catalog_saves_writes_no_format_upgrade() {
    use lightcraft_catalog::{Catalog, MediaKind, Op, Photo, Source};

    for tried in [true, false] {
        let mut catalog = Catalog::new();
        let id = catalog.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: "old.png".into() }, "old.png", "PNG", 4, 3, "");
        catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let store = Flaky { snapshots_only: true, ..Default::default() };
        let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":15,"seq":0,"catalog":{}}}"#, catalog.to_snapshot());
        store.files.set("catalog.snap", snapshot.clone().into_bytes());
        store.set_failing(true);
        let mut s = open(&store, false);
        let source = Source::File { path: "new.dng".into() };
        let classify = Op::Relink { id, file_name: "new.dng".into(), source, format: Some("DNG".into()), kind: Some(MediaKind::Raw) };
        s.commit("Refresh classification", classify).unwrap();
        if tried {
            assert!(s.persist().is_err());
            // (the delay after the failure is over)
            s.library.as_mut().unwrap().snapshot_retry_at = Some(web_time::Instant::now());
        }
        // (the upgrade would go through now, on a drive that may take any time for it)
        store.set_failing(false);
        let Err(EngineError::NotSaved(why)) = s.check_catalog_saves() else { panic!("tried {tried}: a change is still waiting") };
        assert!(!why.is_empty() && (!tried || why.contains("disk full")), "tried {tried}: {why}");
        assert_eq!(store.files.get("catalog.snap"), Some(snapshot.into_bytes()), "tried {tried}: no snapshot was written");
        assert!(!s.pending_log.is_empty(), "tried {tried}: the change still waits");
        s.persist().unwrap();
        let check = s.check_catalog_saves().unwrap().expect("a library is open");
        assert!(matches!(check.poll(), Some(Ok(()))), "tried {tried}");
        assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().kind, MediaKind::Raw, "tried {tried}");
    }
}

/// The first change of a session opens the log on the caller's thread (with `on_caller` the whole append is there, where
/// the test can hold it): asking whether the catalog can be saved leaves it to the next save. A library with nothing to
/// save is asked all the same (review of #6905).
#[test]
fn asking_whether_the_catalog_saves_makes_no_first_append() {
    use lightcraft_catalog::{Op, Photo, Source, fault};
    use std::time::{Duration, Instant};

    let limit = Duration::from_secs(20);
    let answer = |s: &mut Session| {
        let check = s.check_catalog_saves().unwrap().expect("a library is open");
        let t0 = Instant::now();
        loop {
            if let Some(answer) = check.poll() {
                return answer;
            }
            assert!(t0.elapsed() < limit, "the drive answers");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for on_caller in [true, false] {
        let dir = super::TestDir::new("first-append");
        let mut s = Session::new();
        s.open_library(&*dir, false).unwrap();
        fault::write_on_caller(&dir, on_caller);
        answer(&mut s).unwrap();
        let id = s.catalog.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: "a.png".into() }, "a.png", "PNG", 4, 3, "");
        s.commit("Import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let (held, reached) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (h, r) = (held.clone(), reached.clone());
        fault::install(
            &dir,
            Arc::new(move |_| {
                r.store(true, Ordering::SeqCst);
                let t0 = Instant::now();
                while h.load(Ordering::SeqCst) && t0.elapsed() < limit {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            }),
        );
        assert!(matches!(s.check_catalog_saves(), Err(EngineError::NotSaved(_))), "on_caller {on_caller}");
        assert!(!reached.load(Ordering::SeqCst), "on_caller {on_caller}: nothing was written");
        assert!(!s.pending_log.is_empty(), "on_caller {on_caller}: the change still waits");
        held.store(false, Ordering::SeqCst);
        s.persist_if_dirty();
        assert!(s.pending_log.is_empty(), "on_caller {on_caller}: the next save takes it");
        answer(&mut s).unwrap();
        fault::remove(&dir);
        fault::write_on_caller(&dir, false);
        drop(s);
        let mut again = Session::new();
        again.open_library(&*dir, false).unwrap();
        assert!(again.catalog.photo(id).is_some(), "on_caller {on_caller}");
    }
}

/// A store whose news of a failed write reaches no one before the next append: as when the log's thread publishes it
/// just after [`Session::check_catalog_saves`] looked.
struct LateNews(lightcraft_catalog::FsStore);

impl Store for LateNews {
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
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

/// An append that the log's thread refuses, because a write failed just after the question whether the catalog can be
/// saved looked, is not followed by a cut of the log: nothing was taken, and the thread, held by the drive, would keep
/// the caller waiting. The change stays queued and is saved later (review of #6905).
#[test]
fn an_append_refused_by_the_log_thread_waits_for_nothing() {
    use lightcraft_catalog::{Album, AlbumId, Op, fault};
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    let limit = Duration::from_secs(20);
    let dir = super::TestDir::new("refused-append");
    let mut s = Session::new();
    let catalog = Box::new(LateNews(lightcraft_catalog::FsStore::open(&*dir).unwrap()));
    s.open_library_in(LibraryStores { dir: "late".into(), catalog, files: Box::new(MemStore::new()), on_disk: false }, false).unwrap();
    let add = |s: &mut Session, id: u64| s.commit("New Album", Op::AddAlbum { album: Album::new(AlbumId(id), format!("Album {id}")) }).unwrap();
    // (the first append starts the log's thread)
    add(&mut s, 1);
    s.persist().unwrap();
    s.flush_log().unwrap();
    // the next write fails, and its retry is held by the drive
    let (held, tries) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let (h, t) = (held.clone(), tries.clone());
    fault::install(
        &dir,
        Arc::new(move |_| {
            if t.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(std::io::Error::other("the drive is gone (test)"));
            }
            let t0 = Instant::now();
            while h.load(Ordering::SeqCst) && t0.elapsed() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }),
    );
    add(&mut s, 2);
    s.persist().unwrap();
    let t0 = Instant::now();
    while tries.load(Ordering::SeqCst) < 2 {
        assert!(t0.elapsed() < limit, "the failed write is retried");
        std::thread::sleep(Duration::from_millis(5));
    }
    add(&mut s, 3);
    let t0 = Instant::now();
    let Err(EngineError::NotSaved(why)) = s.check_catalog_saves() else { panic!("the append is refused") };
    assert!(why.contains("the drive is gone"), "{why}");
    // (the next save is refused the same way)
    assert!(matches!(s.persist(), Err(EngineError::NotSaved(_))));
    assert!(t0.elapsed() < limit / 2, "the drive was waited for: {:?}", t0.elapsed());
    assert!(!s.pending_log.is_empty(), "the change still waits");
    held.store(false, Ordering::SeqCst);
    let t0 = Instant::now();
    while s.persist().is_err() {
        assert!(t0.elapsed() < limit, "saved once the drive answers");
        std::thread::sleep(Duration::from_millis(5));
    }
    s.flush_log().unwrap();
    fault::remove(&dir);
    drop(s);
    let mut again = Session::new();
    again.open_library(&*dir, false).unwrap();
    let mut albums: Vec<u64> = again.catalog.albums().map(|a| a.id.0).collect();
    albums.sort_unstable();
    assert_eq!(albums, [1, 2, 3]);
}

/// A boundary that is only held in memory is not reported as saved by a second export of the same look.
#[test]
fn a_re_export_does_not_report_an_unsaved_history_boundary_as_saved() {
    use crate::export::{Destination, Disk, ExportOptions, PublishedBatch, prepare_batch, run_batch_with_history, write_file};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1})).unwrap();
    let dir = super::TestDir::new("history-export-unsaved");
    let to = Destination { dir: String::new(), exact: Some(dir.join("look.png").to_string_lossy().into_owned()) };
    let options = ExportOptions::from_json(&json!({"format": "png", "longEdge": 32, "conflict": "overwrite"}));
    let export = |s: &mut Session| {
        let items = prepare_batch(s, &[id], &options).unwrap();
        let PublishedBatch { files, history, .. } =
            run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), true, &mut |_, _| true);
        files.unwrap();
        s.record_history_exports(history)
    };
    store.set_failing(true);
    assert!(matches!(export(&mut s), Err(EngineError::NotSaved(_))));
    assert!(!s.catalog.photo(id).unwrap().history_exports.is_empty(), "applied in memory");
    assert!(matches!(export(&mut s), Err(EngineError::NotSaved(_))), "the same look is not saved yet");
    store.set_failing(false);
    export(&mut s).unwrap();
    assert_eq!(s.unsaved(), None);
}

/// A drag of several controls is committed by preparing the export but reserves no History look: the commit is still saved
/// (or reported unsaved) by the export.
#[test]
fn an_export_saves_the_drag_it_committed_even_without_a_history_look() {
    use crate::export::{Destination, Disk, ExportOptions, PublishedBatch, prepare_batch, run_batch_with_history, write_file};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let dir = super::TestDir::new("history-export-mixed-drag");
    let to = Destination { dir: String::new(), exact: Some(dir.join("mixed.png").to_string_lossy().into_owned()) };
    let options = ExportOptions::from_json(&json!({"format": "png", "longEdge": 32, "conflict": "overwrite"}));
    s.execute("develop.beginInteraction", &json!({"label": "Tone"})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1, "light.contrast": 10}})).unwrap();
    store.set_failing(true);
    let items = prepare_batch(&mut s, &[id], &options).unwrap();
    assert!(s.interaction.is_none(), "preparing committed the drag");
    let PublishedBatch { files, history, .. } = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), true, &mut |_, _| true);
    files.unwrap();
    assert!(history.is_empty(), "a drag of several controls reserves no look");
    assert!(matches!(s.record_history_exports(history), Err(EngineError::NotSaved(_))), "the committed drag is not saved yet");
    store.set_failing(false);
    s.record_history_exports(Vec::new()).unwrap();
    assert_eq!(s.unsaved(), None);
}

/// An export that leaves no History boundary unsaved is not failed by an older change that could not be written.
#[test]
fn an_export_without_a_history_boundary_does_not_report_an_older_unsaved_change() {
    use crate::export::{Destination, Disk, ExportOptions, PublishedBatch, prepare_batch, run_batch_with_history, write_file};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let dir = super::TestDir::new("history-export-older-unsaved");
    let to = Destination { dir: String::new(), exact: Some(dir.join("plain.png").to_string_lossy().into_owned()) };
    let options = ExportOptions::from_json(&json!({"format": "png", "longEdge": 32, "conflict": "overwrite"}));
    // a boundary that was saved since does not count against the changes that fail later
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1})).unwrap();
    store.set_failing(true);
    let items = prepare_batch(&mut s, &[id], &options).unwrap();
    let PublishedBatch { files, history, .. } = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), true, &mut |_, _| true);
    files.unwrap();
    assert!(s.record_history_exports(history).is_err());
    store.set_failing(false);
    s.persist().unwrap();

    let other = s.catalog.photos().find(|p| p.id != id).unwrap().id;
    store.set_failing(true);
    assert!(s.execute("photo.rate", &json!({"rating": 4})).is_err());
    let items = prepare_batch(&mut s, &[other], &options).unwrap();
    let PublishedBatch { files, history, .. } = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), true, &mut |_, _| true);
    files.unwrap();
    assert!(history.is_empty(), "an unedited photo reserves no look");
    s.record_history_exports(history).unwrap();
    let path = dir.join("sheet.pdf").to_string_lossy().into_owned();
    let reply = s.execute("export.contactSheet", &json!({"path": path, "ids": [other.0]})).unwrap();
    assert!(reply.get("notSaved").is_none(), "{reply}");
    assert!(s.unsaved().is_some(), "the older change stays queued");
}

/// The sheet is on disk: a library that can't save its History boundary says so beside the reply, not as an error.
#[test]
fn a_contact_sheet_that_cannot_save_its_boundary_still_replies() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1})).unwrap();
    let dir = super::TestDir::new("contact-sheet-unsaved");
    let path = dir.join("sheet.pdf").to_string_lossy().into_owned();
    store.set_failing(true);
    let reply = s.execute("export.contactSheet", &json!({"path": path})).unwrap();
    assert!(reply["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{reply}");
    assert_eq!(reply["path"], json!(path));
    assert!(std::path::Path::new(&path).is_file());
    assert!(s.unsaved().is_some(), "the boundary stays queued");
    // the same sheet again adds no record, but the boundary is still not saved
    let again = s.execute("export.contactSheet", &json!({"path": path})).unwrap();
    assert!(again["notSaved"].is_string(), "{again}");
    store.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(s.unsaved(), None);
}

#[test]
fn failed_append_fails_the_command_and_is_retried() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    store.set_failing(true);

    let e = s.execute("photo.rate", &json!({"rating": 4})).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    let msg = e.to_string();
    assert!(
        msg.starts_with("saved in memory but not written to disk: ") && msg.contains("disk full") && msg.ends_with("LightCraft will retry"),
        "{msg}"
    );
    // applied in memory, undoable, queued
    assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
    assert!(!s.undo.is_empty());
    assert_eq!(s.unsaved().map(|u| u.0), Some(1));
    // queries and commands that change nothing are unaffected (they retry the queue, but report
    // their own result)
    let info = s.execute("library.info", &json!({})).unwrap();
    assert_eq!(info["unsavedOps"], 1, "{info}");
    assert!(info["unsavedError"].as_str().unwrap().contains("disk full"), "{info}");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    // a second change fails too; both stay queued, in order
    let e = s.execute("photo.flag", &json!({"flag": "pick"})).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)));
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    // the frame loop backs off instead of retrying every frame
    s.persist_if_dirty();
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    // a crash now loses only the unsaved changes; the earlier ones are on disk
    assert_eq!(open(&store.crash_copy(), true).catalog.photo(id).unwrap().rating, 1);

    // the disk comes back: the next save writes the whole queue
    store.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.library.as_ref().unwrap().last_error.is_none());
    let expect = s.catalog.to_snapshot();
    drop(s); // no close: like a crash
    let s2 = open(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.flag), (4, Flag::Pick));
}

/// Effect presets imported on a full disk (#7125): the effects are in the list, so both imports still say what they
/// brought, with the save's error, and the next save writes them.
#[test]
fn imported_effects_are_told_even_when_they_cannot_be_saved() {
    let dir = super::TestDir::new("effects-unsaved");
    let file = |name: &str| {
        let path = dir.join(format!("{name}.lceffect"));
        std::fs::write(&path, json!([{"name": name, "adjust": {"exposure": 0.5}}]).to_string()).unwrap();
        path.to_string_lossy().into_owned()
    };
    let (glow, haze) = (file("Glow"), file("Haze"));
    let (store, prefs) = (Flaky::default(), Flaky::default());
    let mut s = open_with(&store, Box::new(prefs.clone()), true).with_fs();
    prefs.set_failing(true);

    let direct = s.execute("mask.importEffects", &json!({"path": glow})).expect("the effect is told");
    assert_eq!(direct["imported"][0]["name"], "Glow", "{direct}");
    let mixed = s.execute("preset.import", &json!({"paths": [haze]})).expect("the effect is told");
    assert_eq!(mixed["effects"][0]["name"], "Haze", "{mixed}");
    for r in [&direct, &mixed] {
        assert!(r["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{r}");
    }
    assert!(s.unsaved().is_some(), "still to be written");

    // a write that fails once is made again as the command ends: nothing is unsaved then
    prefs.set_failing(false);
    prefs.fail_once.store(true, Ordering::SeqCst);
    let retried = s.execute("mask.importEffects", &json!({"path": glow})).unwrap();
    assert!(!prefs.fail_once.load(Ordering::SeqCst) && s.unsaved().is_none(), "{retried}");
    assert_eq!((&retried["imported"][0]["name"], retried.get("notSaved")), (&json!("Glow"), None), "{retried}");
    prefs.set_failing(true);
    s.execute("mask.importEffects", &json!({"path": haze})).unwrap();

    prefs.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(s.unsaved(), None);
    drop(s); // no close: like a crash
    let names: Vec<String> = open_with(&store, Box::new(prefs), true).mask_effects.iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["Glow", "Haze"]);
}

/// Edit In on a full disk: one photo got its copy, the next failed, and then the catalog could not be saved either
/// (#6116). The copy made and the photo without one are still told, with the save's error; the change stays queued.
#[test]
fn an_edit_copy_is_told_even_when_the_catalog_cannot_be_saved() {
    let dir = super::TestDir::new("edit-copy-unsaved");
    let src = dir.join("a.png");
    super::import_move::write_png(&src, 7);
    let store = Flaky::default();
    let mut s = open(&store, true).with_fs();
    let demo = s.catalog.photos().next().unwrap().id.0;
    let imported = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let file = imported["imported"][0].as_u64().unwrap();
    store.set_failing(true);

    // (a demo photo has no folder for its copy)
    let r = s.execute("photo.editExternal", &json!({"ids": [file, demo]})).expect("the copy is told");
    assert!(std::path::Path::new(r["copies"][0]["path"].as_str().unwrap()).is_file(), "{r}");
    assert_eq!(r["notMade"][0]["id"], demo, "{r}");
    assert!(r["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{r}");
    assert!(s.unsaved().is_some(), "queued");
    let copy = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    // the next command's failed save is its error as ever
    assert!(matches!(s.execute("photo.rate", &json!({"rating": 4})), Err(EngineError::NotSaved(_))));

    store.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(s.unsaved(), None);
    drop(s); // no close: like a crash
    assert!(open(&store, true).catalog.photo(copy).is_some());
}

/// A disk without a Trash, where a file can only be erased.
struct NoTrashBin;

impl crate::trash::Bin for NoTrashBin {
    fn trash(&self, _path: &std::path::Path) -> Result<Option<std::path::PathBuf>, crate::trash::BinError> {
        Err(crate::trash::BinError::NoTrash)
    }
    fn trash_here(&self, _folder: &std::path::Path) -> crate::trash::TrashHere {
        crate::trash::TrashHere::No
    }
}

/// Files erased for good, then the catalog could not be saved (#6624): the report of them is still the result.
#[test]
fn erased_files_are_told_even_when_the_catalog_cannot_be_saved() {
    let dir = super::TestDir::new("erase-unsaved");
    let src = dir.canonicalize().unwrap().join("a.png");
    super::import_move::write_png(&src, 7);
    let store = Flaky::default();
    let mut s = open(&store, true).with_fs();
    s.trash = Arc::new(NoTrashBin);
    let imported = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = imported["imported"][0].as_u64().unwrap();
    store.set_failing(true);

    let r = s.execute("photo.trashFiles", &json!({"ids": [id], "noTrash": "delete"})).expect("the erased file is told");
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(!std::path::Path::new(&src).exists());
    assert!(r["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{r}");
    assert!(s.unsaved().is_some(), "queued");
}

/// The system can take a file without returning a verified location for it.
struct LosingTrashBin(&'static str);

impl crate::trash::Bin for LosingTrashBin {
    fn trash(&self, path: &std::path::Path) -> Result<Option<std::path::PathBuf>, crate::trash::BinError> {
        use crate::trash::BinError;
        if path.file_name().is_some_and(|name| name == self.0) {
            std::fs::remove_file(path).map_err(|e| BinError::Failed(e.to_string()))?;
            return Err(BinError::Lost("Look for it in the Recycle Bin".into()));
        }
        let at = path.parent().unwrap().join("bin").join(path.file_name().unwrap());
        std::fs::rename(path, &at).map_err(|e| BinError::Failed(e.to_string()))?;
        Ok(Some(at))
    }
}

#[test]
fn a_lost_original_or_sidecar_is_reported_when_the_catalog_cannot_be_saved() {
    for lost_sidecar in [false, true] {
        let dir = super::TestDir::new("lost-trash-unsaved");
        let root = dir.canonicalize().unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let path = root.join("goes.png");
        let lost_name = if lost_sidecar { "goes.xmp" } else { "lost.png" };
        let lost = root.join(lost_name);
        super::import_move::write_png(&path, 1);
        let store = Flaky::default();
        let mut s = open(&store, true).with_fs();
        s.trash = Arc::new(LosingTrashBin(lost_name));
        let id = s.execute("library.import", &json!({"paths": [path]})).unwrap()["imported"][0].as_u64().unwrap();
        let lost_id = if lost_sidecar {
            std::fs::write(&lost, "<xmp/>").unwrap();
            None
        } else {
            super::import_move::write_png(&lost, 2);
            let other = s.execute("library.import", &json!({"paths": [lost]})).unwrap()["imported"][0].as_u64().unwrap();
            s.execute("photo.delete", &json!({"ids": [id, other]})).unwrap();
            Some(other)
        };
        store.set_failing(true);

        let result = match lost_id {
            Some(_) => s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash"})),
            None => s.execute("photo.trashFiles", &json!({"id": id})),
        }
        .expect("the lost file and save error are both reported");
        assert_eq!(result["removed"], 1, "{result}");
        assert_eq!(result["erased"], 0, "{result}");
        let warning = if let Some(other) = lost_id {
            assert_eq!(result["deleted"], 1, "{result}");
            assert_eq!(result["failed"][0]["id"], other, "{result}");
            assert!(s.catalog.photo(lightcraft_catalog::PhotoId(other)).unwrap().deleted);
            &result["failed"][0]
        } else {
            &result["sidecarsLost"][0]
        };
        assert_eq!(warning["path"], json!(lost), "{result}");
        assert_eq!(warning["why"], "Look for it in the Recycle Bin", "{result}");
        assert!(result["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{result}");
        assert!(!lost.exists() && bin.join("goes.png").is_file());
        assert!(s.unsaved().is_some(), "queued");

        store.set_failing(false);
        s.execute("library.info", &json!({})).unwrap();
        assert!(s.unsaved().is_none());
    }
}

#[test]
fn undo_and_redo_report_a_lost_file_when_the_catalog_cannot_be_saved() {
    let dir = super::TestDir::new("trash-replay-unsaved");
    let root = dir.canonicalize().unwrap();
    std::fs::create_dir(root.join("bin")).unwrap();
    let path = root.join("photo.png");
    super::import_move::write_png(&path, 1);
    let store = Flaky::default();
    let mut s = open(&store, true).with_fs();
    s.trash = Arc::new(LosingTrashBin("other.png"));
    let id = s.execute("library.import", &json!({"paths": [path]})).unwrap()["imported"][0].as_u64().unwrap();
    s.execute("photo.trashFiles", &json!({"id": id})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(path.is_file());

    s.trash = Arc::new(LosingTrashBin("photo.png"));
    store.set_failing(true);
    for (command, field) in [("edit.redo", "redone"), ("edit.undo", "undone")] {
        let result = s.execute(command, &json!({})).unwrap();
        assert!(result[field].as_str().is_some_and(|note| note.contains("Look for it in the Recycle Bin")), "{result}");
        assert!(result["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{result}");
        assert!(!path.exists());
    }
}

/// Takes every file but one named `stays`, as on a disk that has no Trash.
struct PartTrashBin;

impl crate::trash::Bin for PartTrashBin {
    fn trash(&self, path: &std::path::Path) -> Result<Option<std::path::PathBuf>, crate::trash::BinError> {
        if path.file_stem().is_some_and(|name| name == "stays") {
            return Err(crate::trash::BinError::NoTrash);
        }
        std::fs::remove_file(path).map_err(|e| crate::trash::BinError::Failed(e.to_string()))?;
        Ok(None)
    }
}

/// Background work is finished after its files moved: a failed save must not lose the report.
#[test]
fn a_background_trash_job_is_told_even_when_the_catalog_cannot_be_saved() {
    let dir = super::TestDir::new("trash-unsaved");
    let root = dir.canonicalize().unwrap();
    let paths = [root.join("a/goes.png"), root.join("b/stays.png")];
    for (seed, path) in (1u8..).zip(&paths) {
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        super::import_move::write_png(path, seed);
    }
    let store = Flaky::default();
    let mut s = open(&store, true).with_fs();
    s.trash = Arc::new(PartTrashBin);
    let ids: Vec<_> = paths
        .iter()
        .map(|path| s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap())
        .map(lightcraft_catalog::PhotoId)
        .collect();
    let never = AtomicBool::new(false);
    let plan = crate::trash_job::TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    store.set_failing(true);

    let r = s.finish_trash(work, "photo.trashFiles").expect("the moved file is told");
    assert_eq!((r["removed"].as_u64(), r["noTrash"].as_array().map(Vec::len)), (Some(1), Some(1)), "{r}");
    assert!(r["retryOf"].is_string(), "{r}");
    assert!(r["notSaved"].as_str().is_some_and(|e| e.contains("disk full")), "{r}");
}

#[test]
fn switching_libraries_retries_the_queue_and_preserves_it_if_the_save_fails() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let generation = s.library_generation();
    store.set_failing(true);
    assert!(matches!(s.execute("photo.rate", &json!({"rating": 4})), Err(EngineError::NotSaved(_))));
    let other = MemStore::new();
    let other_stores = || LibraryStores { dir: "other".into(), catalog: Box::new(other.clone()), files: Box::new(MemStore::new()), on_disk: false };
    assert!(matches!(s.open_library_in(other_stores(), false), Err(EngineError::NotSaved(_))));
    assert_eq!(s.library_generation(), generation);
    assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
    assert_eq!(s.unsaved().map(|(count, _)| count), Some(1));
    assert!(other.get("catalog.snap").is_none());
    store.set_failing(false);
    s.open_library_in(other_stores(), false).unwrap();
    assert_ne!(s.library_generation(), generation);
    assert!(s.catalog.is_empty());
    assert_eq!(open(&store, false).catalog.photo(id).unwrap().rating, 4);
}

/// An old catalog can still append ratings even when the upgrade snapshot
/// fails. A new condition must neither block that log nor leak into prefs.
#[test]
fn a_missing_filter_waits_for_the_upgrade_without_blocking_older_edits() {
    use lightcraft_catalog::{AlbumId, Catalog, Op, Photo, Source};

    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "old.png".into() }, "old.png", "PNG", 4, 3, "");
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":19,\"seq\":0,\"catalog\":{}}}\n", catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    let created = s.execute("album.createSmart", &json!({"name":"Rated","rules":{"rating":3}})).unwrap();
    let album = AlbumId(created["id"].as_u64().unwrap());
    let edit = json!({"id":album.0,"name":"Uncaptioned","rules":{"missing":"caption"}});
    let count = s.catalog.albums().count();
    assert!(s.execute("album.setRules", &edit).is_err());
    assert_eq!(s.catalog.album(album).unwrap().name, "Rated", "a refused edit must not rename the album");
    s.execute("library.filter", &json!({"missing":"caption"})).unwrap();
    assert!(s.execute("album.createSmart", &json!({"name":"Still blank"})).is_err());
    assert_eq!(s.catalog.albums().count(), count);
    assert!(s.unsaved().is_none());
    s.execute("photo.rate", &json!({"ids":[id],"rating":4})).unwrap();
    assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().rating, 4);
    store.set_failing(false);
    s.execute("album.setRules", &edit).unwrap();
    let reopened = open(&store.crash_copy(), false);
    let saved = reopened.catalog.album(album).unwrap();
    assert_eq!(saved.name, "Uncaptioned");
    assert_eq!(saved.smart.as_deref().unwrap().missing.as_deref(), Some("caption"));
}

#[test]
fn a_missing_preset_cannot_be_read_without_its_condition_by_an_older_build() {
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let snapshot =
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":19,\"seq\":0,\"catalog\":{}}}\n", lightcraft_catalog::Catalog::new().to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    let preset = json!({"name":"Review"});
    s.execute("library.filter", &json!({"rating":3})).unwrap();
    s.execute("filter.savePreset", &preset).unwrap();
    s.execute("library.filter", &json!({"missing":"caption"})).unwrap();
    assert!(s.execute("filter.savePreset", &preset).is_err());
    assert!(s.filter_presets[0].filter.missing.is_none(), "the previous preset survives");
    store.set_failing(false);
    s.execute("filter.savePreset", &preset).unwrap();
    assert_eq!(s.filter_presets[0].filter.missing.as_deref(), Some("caption"));
    let (_, _, report) = lightcraft_catalog::Journal::open(Box::new(store.crash_copy())).unwrap();
    assert!(report.upgraded_from.is_none(), "the snapshot must already be current when the preset is written");
}

#[test]
fn jpeg_album_creation_waits_for_the_snapshot_upgrade() {
    for version in [25, 27, 28] {
        let store = Flaky { snapshots_only: true, ..Default::default() };
        let empty = lightcraft_catalog::Catalog::new().to_snapshot();
        let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":0,\"catalog\":{empty}}}\n");
        store.files.set("catalog.snap", snapshot.into_bytes());
        store.set_failing(true);
        let mut s = open(&store, false);
        let args = json!({"name":"JPEG", "rules":{"jpegOnly":true}});
        let before = s.catalog.albums().count();
        assert!(s.execute("album.createSmart", &args).is_err(), "format {version}");
        assert_eq!(s.catalog.albums().count(), before);
        assert!(s.unsaved().is_none());
        assert_eq!(open(&store.crash_copy(), false).catalog.albums().count(), before);

        store.set_failing(false);
        let added = s.execute("album.createSmart", &args).unwrap();
        let id = lightcraft_catalog::AlbumId(added["id"].as_u64().unwrap());
        let reopened = open(&store.crash_copy(), false);
        assert!(reopened.catalog.album(id).unwrap().smart.as_deref().unwrap().jpeg_only);
    }
}

#[test]
fn a_jpeg_album_write_after_flushing_older_changes_reports_failure() {
    use lightcraft_catalog::{Album, Catalog, Op};
    let store = Flaky { full_after_snapshot: true, ..Default::default() };
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":21,\"seq\":0,\"catalog\":{}}}\n", Catalog::new().to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    // The next command can flush this older change and upgrade the snapshot, but its own append fails.
    let first = Album::new(s.catalog.alloc_album_id(), "Earlier");
    s.commit("Earlier", Op::AddAlbum { album: first }).unwrap();
    store.set_failing(false);
    let result = s.execute("album.createSmart", &json!({"name":"JPEG", "rules":{"jpegOnly":true}}));
    assert!(s.unsaved().is_some(), "the new album is still waiting for the log: {result:?}");
    assert!(matches!(result, Err(EngineError::NotSaved(_))), "{result:?}");
    store.set_failing(false);
    s.persist().unwrap();
    assert_eq!(open(&store.crash_copy(), false).catalog.to_snapshot(), s.catalog.to_snapshot());
}

#[test]
fn a_jpeg_preset_waits_for_a_snapshot_that_preserves_the_file_type() {
    // v21 knows the missing-metadata filter but would drop the JPEG condition.
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let snapshot =
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":21,\"seq\":0,\"catalog\":{}}}\n", lightcraft_catalog::Catalog::new().to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    let preset = json!({"name":"Export picks"});
    s.execute("library.filter", &json!({"rating":3})).unwrap();
    s.execute("filter.savePreset", &preset).unwrap();
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    assert!(s.execute("filter.savePreset", &preset).is_err(), "a v21 reader would include other file types");
    s.execute("filter.applyPreset", &preset).unwrap();
    assert!(!s.filter.jpeg_only, "the previous preset survives the failed upgrade");

    store.set_failing(false);
    s.execute("library.filter", &json!({"jpegOnly":true})).unwrap();
    s.execute("filter.savePreset", &preset).unwrap();
    let (_, _, report) = lightcraft_catalog::Journal::open(Box::new(store.crash_copy())).unwrap();
    assert!(report.upgraded_from.is_none(), "saving the preset must first upgrade the catalog");
    s.execute("library.filter", &json!({"jpegOnly":false})).unwrap();
    s.execute("filter.applyPreset", &preset).unwrap();
    assert!(s.filter.jpeg_only);
}

#[test]
fn deferred_dng_upgrade_does_not_block_a_rating() {
    use lightcraft_catalog::{Catalog, MediaKind, Op, Photo, Source};

    let dir = super::TestDir::new("deferred-dng");
    let file = dir.join("source.orf");
    std::fs::write(&file, crate::files::tests::sensor_orf()).unwrap();
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: file.to_string_lossy().into() }, "source.orf", "ORF", 8, 8, "");
    photo.kind = MediaKind::Raw;
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let jpeg = catalog.alloc_photo_id();
    let rendered = Photo::new(jpeg, Source::File { path: "other.jpg".into() }, "other.jpg", "JPEG", 8, 8, "");
    catalog.apply(Op::AddPhoto { photo: Box::new(rendered) }).unwrap();
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":22,"seq":0,"catalog":{}}}"#, catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false).with_fs();
    let result = s.execute("photo.convertToDng", &json!({"ids":[jpeg]})).unwrap();
    assert_eq!(result["skipped"][0][0], jpeg.0);
    assert!(s.execute("photo.convertToDng", &json!({"ids":[id]})).is_err());
    assert!(!file.with_extension("dng").exists() && s.unsaved().is_none());
    s.execute("photo.rate", &json!({"ids":[id],"rating":4})).unwrap();
    assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().rating, 4);

    // Copy as DNG records the same origin (#6822); a plain copy doesn't need the upgrade
    // (only a library on disk copies files)
    s.library.as_mut().unwrap().on_disk = true;
    std::fs::copy(&file, dir.join("new.orf")).unwrap();
    let import = |to: &str, dng: bool| json!({"paths":[dir.join("new.orf").to_string_lossy()], "mode":"copy", "destination":dir.join(to).to_string_lossy(), "dng":dng});
    assert!(s.execute("library.import", &import("refused", true)).is_err());
    assert!(!dir.join("refused").exists() && s.unsaved().is_none(), "nothing was copied or left waiting");
    s.execute("library.import", &import("plain", false)).unwrap();
    s.execute("photo.rate", &json!({"ids":[id],"rating":5})).unwrap();
    let saved = open(&store.crash_copy(), false);
    assert_eq!((saved.catalog.photo(id).unwrap().rating, saved.catalog.photos().count()), (5, 3));
}

/// Adding a raw again restores its deleted DNG, and records the origin that an older library didn't have. While the
/// upgrade for it can't be written, that is refused too, and other edits keep saving (#6822). The refusal comes with the
/// report of what was tried: a file that was replaced is a failure there, and not a photo that was refused.
#[test]
fn a_restored_legacy_dng_waits_for_the_upgrade() {
    use lightcraft_catalog::{Catalog, Op};

    let dir = super::TestDir::new("deferred-dng-restore");
    let raw = dir.join("source.orf");
    std::fs::write(&raw, crate::files::tests::sensor_orf()).unwrap();
    let mut made = crate::Session::new().with_fs();
    let copy = json!({"paths":[raw.to_string_lossy()], "mode":"copy", "destination":dir.join("copies").to_string_lossy(), "dng":true});
    made.execute("library.import", &copy).unwrap();
    // as an older version recorded it: the raw's hash, and no origin
    let mut legacy = (**made.catalog.photos().next().unwrap()).clone();
    assert_eq!(legacy.format, "DNG");
    legacy.content_hash = legacy.dng_origin.take().map(|origin| origin.0);
    legacy.file_size = std::fs::metadata(&raw).unwrap().len();
    legacy.deleted = true;
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    legacy.id = id;
    catalog.apply(Op::AddPhoto { photo: Box::new(legacy) }).unwrap();

    let store = Flaky { snapshots_only: true, ..Default::default() };
    let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":22,"seq":0,"catalog":{}}}"#, catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false).with_fs();
    let add = json!({"paths":[raw.to_string_lossy()]});
    assert!(s.execute("library.import", &add).is_err());
    let lightcraft_catalog::Source::File { path: dng } = s.catalog.photo(id).unwrap().source.clone() else { panic!("a file") };
    let raw_path = raw.to_string_lossy().into_owned();
    // (a new photo beside them, refused as well: a country code needs an upgrade too)
    let new = dir.join("new.orf");
    std::fs::write(&new, [crate::files::tests::sensor_orf(), vec![0]].concat()).unwrap();
    s.execute("metadata.savePreset", &json!({"name":"Place","fields":{"countryCode":"FR"}})).unwrap();
    let converted = std::fs::read(&dng).unwrap();
    let mut other = lightcraft_raw::decode(&converted).unwrap();
    let lightcraft_raw::RawData::U16(samples) = &mut other.data else { panic!("integer fixture") };
    samples[0] ^= 1;
    let replacement = lightcraft_raw::write_dng(&other, &Default::default()).unwrap();
    // (Windows: a file that was verified stays open until the commit, so nothing can replace it between the two)
    let after_preparing = !cfg!(windows);
    for changed in [false, true] {
        let opts = crate::import::ImportOptions { metadata_preset: Some("Place".into()), ..Default::default() };
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let paths = [dng.clone(), raw_path.clone(), new.to_string_lossy().into_owned()];
        if changed && !after_preparing {
            std::fs::write(&dng, &replacement).unwrap();
        }
        let prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
        if changed && after_preparing {
            std::fs::write(&dng, &replacement).unwrap();
        }
        let refused = crate::import::commit_batch(&mut s, &opts, "", prepared, &mut Default::default()).unwrap_err();
        // (when it changed, neither the DNG nor its raw brings the photo back)
        let (restored, failed) = if changed { (vec![], 2) } else { (vec![id.0], 0) };
        let report = refused.report;
        assert_eq!((report.imported.len(), &report.restored, report.failed.len()), (1, &restored, failed), "changed {changed}: {report:?}");
        assert_eq!(s.catalog.photos().count(), 1, "nothing was added");
    }
    std::fs::write(&dng, converted).unwrap();
    assert!(s.catalog.photo(id).unwrap().deleted && s.unsaved().is_none(), "nothing changed or was left waiting");
    s.execute("photo.rate", &json!({"ids":[id],"rating":4})).unwrap();
    assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().rating, 4);

    store.set_failing(false);
    s.execute("library.import", &add).unwrap();
    let saved = open(&store.crash_copy(), false);
    let photo = saved.catalog.photo(id).unwrap();
    assert!(!photo.deleted && photo.dng_origin.is_some(), "restored once the upgrade is written");
}

/// A country code needs format 32. While that snapshot can't be written, whatever would give a photo a code is
/// refused, so the queue never holds one and older-format edits keep saving.
#[test]
fn a_country_code_waits_for_the_upgrade_without_blocking_older_edits() {
    use lightcraft_catalog::{Catalog, Op, Photo, Source};

    let dir = super::TestDir::new("deferred-country-code");
    let file = dir.join("new.orf");
    std::fs::write(&file, crate::files::tests::sensor_orf()).unwrap();
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "old.png".into() }, "old.png", "PNG", 4, 3, "");
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":30,"seq":0,"catalog":{}}}"#, catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false).with_fs();
    s.execute("metadata.savePreset", &json!({"name":"Place","fields":{"countryCode":"FR"}})).unwrap();
    s.execute("library.select", &json!({"ids":[id.0]})).unwrap();
    s.meta_clipboard = Some(json!({"countryCode":"FR"}));
    let import = json!({"paths":[file.to_string_lossy()], "metadataPreset":"Place"});
    for (command, params) in [
        ("photo.setMeta", json!({"ids":[id.0], "countryCode":"FR", "title":"Refused"})),
        ("photo.pasteMetadata", json!({})),
        ("metadata.applyPreset", json!({"name":"Place"})),
        ("library.import", import.clone()),
    ] {
        assert!(s.execute(command, &params).is_err(), "{command}");
        assert_eq!(s.catalog.photos().count(), 1, "{command}");
        let meta = &s.catalog.photo(id).unwrap().meta;
        assert!(meta.country_code.is_empty() && meta.title.is_empty(), "{command}");
        assert_eq!(s.unsaved(), None, "{command}");
    }
    // nothing here gives a photo a code, so the old format still takes it
    s.execute("photo.setMeta", &json!({"ids":[id.0], "countryCode":"", "title":"Saved"})).unwrap();
    s.execute("photo.rate", &json!({"ids":[id.0], "rating":4})).unwrap();
    let saved = open(&store.crash_copy(), false);
    let saved = saved.catalog.photo(id).unwrap();
    assert_eq!((saved.meta.title.as_str(), saved.rating), ("Saved", 4));

    store.set_failing(false);
    s.execute("photo.setMeta", &json!({"ids":[id.0], "countryCode":"DE"})).unwrap();
    s.execute("library.import", &import).unwrap();
    let reopened = open(&store.crash_copy(), false);
    let mut codes: Vec<&str> = reopened.catalog.photos().map(|p| p.meta.country_code.as_str()).collect();
    codes.sort_unstable();
    assert_eq!(codes, ["DE", "FR"]);
}

#[test]
fn deferred_recipe_upgrade_keeps_imports_and_edits_writable() {
    use lightcraft_catalog::{Catalog, Op, Photo, Source};

    let mut store = Flaky { snapshots_only: true, ..Default::default() };
    store.files.background = true;
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":27,\"seq\":0,\"catalog\":{}}}\n", Catalog::new().to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    let id = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "photo.jpg".into() }, "photo.jpg", "JPEG", 4, 3, "");
    photo.meta.fuji_recipe_known = true;
    s.commit("Import", Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(photo) }] }).unwrap();
    s.persist().unwrap();
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.title = "Keep this title".into();
    meta.fuji_recipe = Some(lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Eterna".into() }],
    });
    s.commit("Metadata", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    s.persist().unwrap();
    s.execute("photo.rate", &json!({"ids":[id],"rating":4})).unwrap();
    assert!(s.catalog.photo(id).unwrap().meta.fuji_recipe.is_some());

    let recovered = open(&store.crash_copy(), false);
    let saved = recovered.catalog.photo(id).unwrap();
    assert_eq!(saved.rating, 4);
    assert_eq!(saved.meta.title, "Keep this title");
    assert!(!saved.meta.fuji_recipe_known && saved.meta.fuji_recipe.is_none());

    // An edit in the tail of the upgrading snapshot must not erase its recipe on replay.
    store.set_failing(false);
    let journal = s.library.as_mut().unwrap().journal_mut();
    journal.snapshot_in_background(&s.catalog).unwrap();
    assert!(journal.snapshot_running());
    let mut edited = s.catalog.photo(id).unwrap().meta.clone();
    edited.title = "During upgrade".into();
    s.commit("Metadata", Op::SetMeta { id, meta: Box::new(edited.clone()) }).unwrap();
    s.persist().unwrap();
    s.library.as_mut().unwrap().journal_mut().wait().unwrap();
    assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().meta, edited);
}

#[test]
fn source_fact_upgrade_saves_the_committed_catalog_during_an_interaction() {
    use lightcraft_catalog::{Catalog, MediaKind, Op, Photo, Source};

    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "old.png".into() }, "old.png", "PNG", 4, 3, "");
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":15,\"seq\":0,\"catalog\":{}}}\n", catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    s.execute("library.select", &json!({ "ids": [id.0] })).unwrap();

    let original = s.develop_of(id).unwrap();
    let mut first = (*original).clone();
    first.light.exposure = 0.5;
    s.set_develop(id, first, "Exposure").unwrap();
    s.persist().unwrap();
    s.begin_interaction("Exposure").unwrap();
    s.undo_step().unwrap();
    s.persist().unwrap();
    let committed = s.catalog.photo(id).unwrap().clone();
    assert_eq!(committed.develop, original);

    let mut preview = (*original).clone();
    preview.light.exposure = 1.0;
    s.set_develop(id, preview, "Exposure").unwrap();
    assert!(s.interaction.is_some());
    let editing = s.catalog.photo(id).unwrap().clone();
    assert_ne!(editing.develop, committed.develop);

    let classify = Op::Relink {
        id,
        file_name: "new.dng".into(),
        source: Source::File { path: "new.dng".into() },
        format: Some("DNG".into()),
        kind: Some(MediaKind::Raw),
    };
    assert!(s.library.as_mut().unwrap().journal_mut().needs_snapshot_for(std::slice::from_ref(&classify)));
    store.set_failing(false);
    s.execute_fn("photo.reload", |s| {
        s.commit("Refresh classification", classify)?;
        Ok(json!({}))
    })
    .unwrap();
    assert_eq!(s.develop_of(id).unwrap(), editing.develop, "the preview stays visible");
    let reopened = open(&store.crash_copy(), false);
    let saved = reopened.catalog.photo(id).unwrap();
    assert_eq!(saved.kind, MediaKind::Raw);
    assert_eq!((&saved.develop, &saved.edited), (&committed.develop, &committed.edited), "only committed settings reached disk");

    s.end_interaction().unwrap();
    s.persist().unwrap();
    assert_eq!(open(&store.crash_copy(), false).develop_of(id).unwrap(), editing.develop);
}

/// Mask effects are newer than the library's format: with its upgrade deferred, a mask's section eye waits in the queue,
/// out of the log an older build reads, and reaches disk with the snapshot that upgrades the library.
#[test]
fn mask_effects_wait_for_a_deferred_upgrade() {
    use lightcraft_catalog::{Catalog, Op, Photo, Source};

    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "old.png".into() }, "old.png", "PNG", 4, 3, "");
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":32,\"seq\":0,\"catalog\":{}}}\n", catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    // a plain mask is nothing an older build would drop: it is logged
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();

    let e = s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": false})).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert_eq!(s.unsaved().map(|u| u.0), Some(1), "queued");
    let eyes = |s: &Session| s.develop_of(id).unwrap().masks[0].disabled_sections.clone();
    assert_eq!(eyes(&s), ["tone"], "applied in memory");
    let on_disk = open(&store.crash_copy(), false);
    assert_eq!(eyes(&on_disk), Vec::<String>::new(), "the mask is on disk without it");

    store.set_failing(false);
    s.close_library().unwrap();
    assert_eq!(s.unsaved(), None);
    assert_eq!(eyes(&open(&store.crash_copy(), false)), ["tone"]);
}

/// An automatic lens sweep must not make the save write a library upgrade it can't: while the upgrade is
/// deferred, measured shading waits, and every other change keeps saving. Once the library is upgraded the same
/// result applies and is saved.
#[test]
fn automatic_lens_shading_waits_for_a_deferred_upgrade() {
    use crate::cmd::lens_refresh::{Missing, apply};
    use crate::media::ProbeInfo;
    use lightcraft_catalog::{Catalog, MediaKind, Op, Photo, Source};
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp, LensSource, VignettePolynomial};

    let warp = EmbeddedWarp { planes: [[1.0, -0.01, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() };
    let partial = EmbeddedLens { warp: Some(warp), source: LensSource::Database, ..Default::default() };
    let shading = EmbeddedVignette { k: VignettePolynomial::Attenuation { attenuation: [-0.8, -0.3, 0.05] }, radius: 0.6, ..Default::default() };
    let complete = EmbeddedLens { vignette: Some(shading), ..partial };

    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut catalog = Catalog::new();
    let id = catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "/photos/1.cr3".into() }, "1.cr3", "CR3", 600, 400, "");
    photo.kind = MediaKind::Raw;
    photo.embedded_lens = Some(Box::new(partial));
    catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":19,\"seq\":0,\"catalog\":{}}}\n", catalog.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);

    let result = |s: &Session| {
        let path = s.catalog.photo(id).unwrap().library_file().unwrap().to_string();
        let item = Missing {
            id,
            path,
            checked: "stamp".into(),
            lookup: String::new(),
            complete_only: true,
            verify_panorama: false,
            replacement: false,
            automatic: true,
        };
        vec![(item, Ok(ProbeInfo { embedded_lens: Some(complete), ..Default::default() }))]
    };
    let results = result(&s);
    let found = apply(&mut s, results).unwrap();
    let held = s.catalog.photo(id).unwrap();
    assert!(found.is_empty(), "nothing was applied");
    assert_eq!(held.embedded_lens.as_deref(), Some(&partial), "the profile is kept");
    assert!(held.lens_checked.is_empty(), "and the photo is tried again later");
    s.persist().unwrap();
    assert_eq!(s.unsaved(), None);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    assert_eq!(s.unsaved(), None, "later changes still save");
    assert_eq!(open(&store.crash_copy(), false).catalog.photo(id).unwrap().rating, 3);

    // the library is upgraded on the next open; the same result then applies and is saved
    drop(s);
    store.set_failing(false);
    let mut s = open(&store, false);
    let results = result(&s);
    assert_eq!(apply(&mut s, results).unwrap(), [id]);
    s.persist().unwrap();
    assert_eq!(s.unsaved(), None);
    for _ in 0..2 {
        let reopened = open(&store.crash_copy(), false);
        let saved = reopened.catalog.photo(id).unwrap();
        assert_eq!(saved.embedded_lens.as_deref(), Some(&complete));
        assert_eq!(saved.rating, 3);
    }
}

#[test]
fn reload_whose_save_fails_still_supersedes_an_older_read() {
    use crate::{cmd::reload, media::ProbeInfo};
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};

    let store = Flaky::default();
    let mut s = open(&store, false);
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "image.png".into() }, "image.png", "PNG", 4, 3, "");
    s.commit("Import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.persist().unwrap();
    let older = reload::plan(&mut s, &json!({ "id": id.0 })).unwrap();
    let newer = reload::plan(&mut s, &json!({ "id": id.0 })).unwrap();
    let info = |hash: &str| ProbeInfo {
        kind: MediaKind::Image,
        format: "PNG".into(),
        width: 4,
        height: 3,
        content_hash: Some(hash.into()),
        ..Default::default()
    };

    store.set_failing(true);
    let result = s.execute_fn("photo.reload", |s| Ok(reload::apply(s, newer, vec![Ok(info("current"))])?.to_json()));
    assert!(matches!(result, Err(EngineError::NotSaved(_))), "{result:?}");
    assert_eq!(s.catalog.photo(id).unwrap().content_hash.as_deref(), Some("current"));
    let stale = reload::apply(&mut s, older, vec![Ok(info("old"))]).unwrap();
    assert!(stale.reloaded.is_empty());

    store.set_failing(false);
    s.persist().unwrap();
    assert_eq!(open(&store, false).catalog.photo(id).unwrap().content_hash.as_deref(), Some("current"));
}

/// Undo is a command like any other: a failed write of its op is reported, and retried.
#[test]
fn failed_append_of_undo_is_reported_and_retried() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let before = s.catalog.photo(id).unwrap().rating;
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    store.set_failing(true);
    assert!(matches!(s.execute("edit.undo", &json!({})), Err(EngineError::NotSaved(_))));
    assert_eq!(s.catalog.photo(id).unwrap().rating, before);
    store.set_failing(false);
    s.persist().unwrap();
    drop(s);
    assert_eq!(open(&store, true).catalog.photo(id).unwrap().rating, before);
}

/// A folder moved to another drive when the library can't be saved: on disk it still names the originals, so they stay
/// beside the copy, and Undo points the photos back at them and removes the copy.
#[test]
fn a_folder_moved_to_another_drive_unsaved_keeps_its_originals_for_undo() {
    let dir = super::TestDir::new("unsaved-folder-move");
    let Some(other) = super::move_to_share::other_device(&dir) else { return };
    let share = other.join(format!("lc-share-unsaved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let store = Flaky::default();
    let mut s = open(&store, false);
    std::fs::create_dir_all(dir.join("trip")).unwrap();
    let original = dir.join("trip/a.jpg");
    std::fs::write(&original, b"A").unwrap();
    let id = s.catalog.alloc_photo_id();
    let source = Source::File { path: original.to_string_lossy().into() };
    s.commit("Add", Op::AddPhoto { photo: Box::new(Photo::new(id, source.clone(), "a.jpg", "JPEG", 60, 40, "")) }).unwrap();
    let p = json!({"path": dir.join("trip").to_string_lossy(), "into": share.to_string_lossy()});
    let copy = crate::cmd::FolderCopy::plan(&mut s, &p).unwrap().expect("another drive");
    let mut copied = copy.run(&AtomicBool::new(false), &|_, _, _| {}).unwrap();
    store.set_failing(true);
    let mut left = None;
    let moved = s.execute_fn("folder.move", |s| {
        let (answer, originals) = copied.apply(s)?;
        left = Some(originals);
        Ok(answer)
    });
    left.expect("applied in memory").keep(&mut s);
    store.set_failing(false);
    let both = original.exists() && share.join("trip/a.jpg").exists();
    let undone = s.execute("edit.undo", &json!({}));
    let (back, copy_gone) = (s.catalog.photo(id).unwrap().source == source, !share.join("trip").exists());
    let _ = std::fs::remove_dir_all(&share);
    assert!(matches!(moved, Err(EngineError::NotSaved(_))), "{moved:?}");
    assert!(both, "the originals stay while the library on disk names them");
    assert!(undone.is_ok(), "{undone:?}");
    assert!(back && copy_gone && original.exists());
}

/// `folder.move` to another drive, its Undo and the Undo after that, each while the log takes the change but can't get it
/// onto the disk: a stop then leaves a library that names the old place, so the files stay in both, and the answer says
/// so. Saved again, the step back removes the copy.
#[test]
fn a_folder_on_another_drive_keeps_both_sides_until_the_library_is_on_disk() {
    let dir = super::TestDir::new("unflushed-folder-move");
    let Some(other) = super::move_to_share::other_device(&dir) else { return };
    let share = other.join(format!("lc-share-unflushed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let store = Flaky::default();
    let mut s = open(&store, false);
    std::fs::create_dir_all(dir.join("trip")).unwrap();
    let (original, copy) = (dir.join("trip/a.jpg"), share.join("trip/a.jpg"));
    std::fs::write(&original, b"A").unwrap();
    let id = s.catalog.alloc_photo_id();
    let source = Source::File { path: original.to_string_lossy().into() };
    s.commit("Add", Op::AddPhoto { photo: Box::new(Photo::new(id, source, "a.jpg", "JPEG", 60, 40, "")) }).unwrap();
    let there = || (original.exists(), copy.exists());
    let p = json!({"path": dir.join("trip").to_string_lossy(), "into": share.to_string_lossy()});
    let stuck = |on| store.flush_times_out.store(on, Ordering::SeqCst);
    stuck(true);
    let moved = s.execute("folder.move", &p);
    let after_move = there();
    stuck(false);
    let taken_back = s.execute("edit.undo", &json!({}));
    let after_undo = there();
    let again = s.execute("edit.redo", &json!({}));
    let after_redo = there();
    stuck(true);
    let undone = s.execute("edit.undo", &json!({}));
    let after_stuck_undo = there();
    stuck(false);
    let last = s.execute("edit.redo", &json!({}));
    let and_back = s.execute("edit.undo", &json!({}));
    let at_the_end = there();
    let _ = std::fs::remove_dir_all(&share);
    assert!(moved.unwrap()["originalKept"].is_string());
    assert!(taken_back.is_ok() && again.is_ok() && last.is_ok() && and_back.is_ok(), "{taken_back:?} {again:?} {last:?} {and_back:?}");
    assert_eq!((after_move, after_undo, after_redo), ((true, true), (true, false), (false, true)));
    assert!(undone.unwrap()["undone"].as_str().is_some_and(|said| said.contains("kept")));
    assert_eq!((after_stuck_undo, at_the_end), ((true, true), (true, false)));
}

/// A failed compaction is not a failed command: the command's own records were appended.
#[test]
fn failed_snapshot_does_not_fail_the_command() {
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut s = open(&store, false);
    s.library.as_mut().unwrap().journal_mut().policy =
        SnapshotPolicy { max_records: 1, max_bytes: u64::MAX, snapshot_share: 0, ..Default::default() };
    store.set_failing(true);
    s.execute("album.create", &json!({"name": "A"})).unwrap();
    s.execute("album.create", &json!({"name": "B"})).unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.library.as_ref().unwrap().last_error.is_some(), "the compaction failure is reported");
    drop(s);
    store.set_failing(false);
    assert_eq!(open(&store, false).catalog.albums().count(), 2);
}

/// Issue #101: quitting while the log can't be appended to still saves the queued changes in the
/// closing snapshot (a fresh file), and reports success; they are not appended again later.
#[test]
fn close_saves_queued_changes_in_the_snapshot_when_appends_fail() {
    let store = Flaky { appends_only: true, ..Default::default() };
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    store.set_failing(true);
    assert!(matches!(s.execute("photo.rate", &json!({"rating": 4})), Err(EngineError::NotSaved(_))));
    assert!(matches!(s.execute("photo.flag", &json!({"flag": "pick"})), Err(EngineError::NotSaved(_))));
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    s.close_library().unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.pending_log.is_empty());
    let expect = s.catalog.to_snapshot();
    drop(s);
    store.set_failing(false);
    let mut s2 = open(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.flag), (4, Flag::Pick));
    // later edits continue after the absorbed ops
    s2.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let expect = s2.catalog.to_snapshot();
    drop(s2);
    assert_eq!(open(&store, true).catalog.to_snapshot(), expect);
}

/// When neither the log nor the snapshot can be written, closing fails with `NotSaved` and the
/// changes stay queued (a later retry can still save them).
#[test]
fn close_fails_when_nothing_can_be_saved() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    store.set_failing(true);
    assert!(s.execute("photo.rate", &json!({"rating": 4})).is_err());
    let e = s.close_library().unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert_eq!(s.unsaved().map(|u| u.0), Some(1));
    store.set_failing(false);
    s.close_library().unwrap();
    assert_eq!(s.unsaved(), None);
}

/// Issue #2266: a presets.json that can't be written isn't only logged: the preset counts as
/// unsaved (the top bar warns, the web backup refuses) until a later save writes it.
#[test]
fn a_preset_that_cannot_be_written_counts_as_unsaved_until_it_is() {
    let files = Flaky::default();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    assert!(s.unsaved().is_none());
    files.set_failing(true);
    s.execute("preset.create", &json!({"name": "Mine"})).unwrap();
    let (n, why) = s.unsaved().expect("the preset is unsaved");
    assert_eq!(n, 1);
    assert!(why.contains("presets") && why.contains("disk full"), "{why}");
    let stored = |f: &Flaky| f.files.files.lock().unwrap().get("presets.json").cloned().unwrap_or_default();
    assert!(!String::from_utf8_lossy(&stored(&files)).contains("Mine"));
    // still failing: still unsaved
    s.persist().unwrap();
    assert!(s.unsaved().is_some());
    files.set_failing(false);
    s.persist().unwrap();
    assert!(s.unsaved().is_none(), "written once the disk works again");
    assert!(String::from_utf8_lossy(&stored(&files)).contains("Mine"));
}

/// Given a library with a large catalog, when it is closed after one change, then the snapshot
/// is not rewritten for it: the change is in the log, and opening the library again shows it.
/// A small library (the default) is compacted on close as before, and closing with nothing
/// changed writes nothing.
#[test]
fn close_rewrites_a_large_snapshot_only_when_the_log_is_long() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let snap = || store.files.get("catalog.snap").unwrap();
    let log = || store.files.get("catalog.log").unwrap_or_default();

    // small: compacted on close
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    assert!(!log().is_empty());
    s.close_library().unwrap();
    assert!(log().is_empty());
    let compacted = snap();

    // nothing changed: nothing written
    let written = s.library.as_ref().unwrap().journal().stats().snapshots;
    s.close_library().unwrap();
    assert_eq!(s.library.as_ref().unwrap().journal().stats().snapshots, written);

    // "large": the snapshot is above what a close rewrites in passing
    s.library.as_mut().unwrap().journal_mut().policy.close_bytes = 0;
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.close_library().unwrap();
    assert_eq!(snap(), compacted, "the snapshot was rewritten");
    assert!(!log().is_empty());
    let expect = s.catalog.to_snapshot();
    drop(s);
    let s2 = open(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    assert_eq!(s2.catalog.photo(id).unwrap().rating, 5);
}

/// A large snapshot is rewritten on close once the log is long, whatever `close_bytes` says: after a quit the log
/// is never longer than that. The log is long here (one record) but not due for compaction in the session, since
/// one record is far smaller than the snapshot.
#[test]
fn close_compacts_a_long_log_of_a_large_snapshot() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    s.library.as_mut().unwrap().journal_mut().policy =
        SnapshotPolicy { max_records: 1, max_bytes: u64::MAX, snapshot_share: 1, log_cap_bytes: u64::MAX, close_bytes: 0 };
    let before = store.files.get("catalog.snap").unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    assert!(!store.files.get("catalog.log").unwrap_or_default().is_empty(), "not compacted in the session");
    assert_eq!(store.files.get("catalog.snap").unwrap(), before);
    s.close_library().unwrap();
    assert!(store.files.get("catalog.log").unwrap_or_default().is_empty(), "closing compacted the long log");
    assert_ne!(store.files.get("catalog.snap").unwrap(), before, "the snapshot was rewritten");
    drop(s);
    assert_eq!(open(&store, true).catalog.photo(id).unwrap().rating, 1);
}

/// A library whose upgrade could not be written when it was opened is upgraded when it is closed once the disk
/// takes writes again, however large its snapshot and short its log.
#[test]
fn close_writes_an_upgrade_that_could_not_be_written() {
    let store = Flaky::default();
    let older =
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":8,\"seq\":0,\"catalog\":{}}}\n", lightcraft_catalog::Catalog::new().to_snapshot());
    store.files.set("catalog.snap", older.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    let version = |store: &Flaky| {
        let head: serde_json::Value = serde_json::from_slice(&store.files.get("catalog.snap").unwrap()).unwrap();
        head["version"].as_u64().unwrap()
    };
    assert_eq!(version(&store), 8, "the upgrade could not be written at open");
    s.library.as_mut().unwrap().journal_mut().policy.close_bytes = 0;
    store.set_failing(false);
    s.close_library().unwrap();
    assert_eq!(version(&store), u64::from(lightcraft_catalog::journal::VERSION), "closing wrote the upgrade");
}

/// A quit whose flush of the log fails without the log's thread holding anything it can name (it timed out, or the
/// thread is gone) still writes the closing snapshot of a large catalog: the quit comes after `flush_log` failed, and
/// the snapshot is what saves the records the log may not have.
#[test]
fn a_quit_snapshots_a_large_catalog_when_the_log_cannot_be_flushed() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    s.library.as_mut().unwrap().journal_mut().policy.close_bytes = 0;
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    store.flush_times_out.store(true, Ordering::SeqCst);
    s.close_library().unwrap();
    assert!(s.snapshot_holds_everything());
}

/// New Folder makes the folder first, so it does not report success until the folder's record is on
/// disk (a stop right after would leave a folder with no row, and making it again is refused): a
/// log that cannot be flushed is reported as an error, with the folder and its row kept and queued.
#[test]
fn a_new_folder_is_not_reported_made_until_its_record_is_flushed() {
    let dir = std::env::temp_dir().join(format!("lc-persist-new-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Flaky::default();
    let mut s = open(&store, false);
    let parent = dir.to_string_lossy().to_string();
    store.flush_times_out.store(true, Ordering::SeqCst);
    let e = s.execute("folder.create", &json!({"parent": parent, "name": "fresh"})).unwrap_err();
    assert!(dir.join("fresh").is_dir(), "the folder was made");
    assert!(s.catalog.holds_made_folder(&dir.join("fresh").to_string_lossy()), "{e:?}");
    store.flush_times_out.store(false, Ordering::SeqCst);
    s.execute("folder.create", &json!({"parent": parent, "name": "second"})).unwrap();
    // a stop now: both records are in the log the store holds
    let reopened = open(&store.crash_copy(), false);
    assert!(reopened.catalog.holds_made_folder(&dir.join("second").to_string_lossy()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A prefs.json write that failed (here: which photos' GPS is LightCraft's) is retried by the next
/// save, though nothing was added to it since.
#[test]
fn a_failed_prefs_write_is_retried_until_it_lands() {
    let files = Flaky::default();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let id = s.selection.active.unwrap();
    let owned = |f: &Flaky| -> Vec<serde_json::Value> {
        let prefs = f.files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
        serde_json::from_slice::<serde_json::Value>(&prefs).ok().and_then(|v| v["gpsOwned"].as_array().cloned()).unwrap_or_default()
    };
    files.set_failing(true);
    s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).unwrap();
    assert!(owned(&files).is_empty(), "the write failed");
    // meanwhile it counts as unsaved (the quit prompt asks, a backup refuses)
    let (n, why) = s.unsaved().expect("prefs.json unsaved");
    assert!(n >= 1 && why.starts_with("prefs:"), "{n} {why}");
    files.set_failing(false);
    // any later save writes it (the set didn't change)
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(owned(&files), vec![json!(id.0)]);
    assert!(s.unsaved().is_none(), "written");
}

/// Closing the library while prefs.json can't be written is an error even though the catalog
/// snapshot landed: what it holds (which photos' GPS is LightCraft's) would be lost when another
/// library opens, so a switch stops and keeps this one open.
#[test]
fn closing_with_prefs_unwritten_is_an_error_until_they_land() {
    let files = Flaky::default();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let id = s.selection.active.unwrap();
    files.set_failing(true);
    s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).unwrap();
    let e = s.close_library().expect_err("prefs.json unwritten");
    assert!(e.to_string().contains("prefs"), "{e}");
    assert!(s.gps_edited.contains(&id), "the ownership is still held in memory");
    files.set_failing(false);
    s.close_library().unwrap();
    let prefs = files.files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    let v: serde_json::Value = serde_json::from_slice(&prefs).unwrap();
    assert_eq!(v["gpsOwned"], json!([id.0]), "written on the close that could");
}

/// A preference change whose prefs.json write failed is taken back, so nothing is left unsaved:
/// the failure isn't reported as pending (a quit would ask about a change that never happened).
#[test]
fn a_preference_taken_back_after_a_failed_write_leaves_nothing_unsaved() {
    let files = Flaky::default();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let was = s.hold_view;
    files.set_failing(true);
    assert!(s.execute("library.holdView", &json!({"on": !was})).is_err());
    assert_eq!(s.hold_view, was, "not kept");
    assert_eq!(s.unsaved(), None, "nothing changed, so nothing is unsaved");
    // a failure already pending stays pending
    s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).unwrap();
    assert!(s.unsaved().is_some_and(|(_, why)| why.starts_with("prefs:")));
    assert!(s.execute("library.holdView", &json!({"on": !was})).is_err());
    assert!(s.unsaved().is_some_and(|(_, why)| why.starts_with("prefs:")), "the GPS ownership is still unsaved");
}

/// Given a library saved by an earlier version, when it is opened, then the person is told once
/// that it was upgraded and where the library as it was is kept (the files are theirs to
/// delete), and `library.info` lists it; a library that was not upgraded says nothing.
#[test]
fn an_upgraded_library_says_where_what_it_was_is_kept() {
    let dir = std::env::temp_dir().join(format!("lightcraft-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("catalog.snap"), include_str!("../../../catalog/src/fixtures/v6-catalog.snap.json")).unwrap();
    std::fs::write(dir.join("catalog.log"), include_str!("../../../catalog/src/fixtures/v6-catalog.log.jsonl")).unwrap();
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let told = s.take_library_notices();
    assert!(
        told.iter().any(|w| w.text.contains("catalog.snap.v6-8") && w.text.contains("catalog.log.v6-8") && w.text.contains("delete")),
        "{told:?}"
    );
    // (a front end heads it by what it is about: an upgrade is not a settings-file problem, #5658)
    assert!(told.iter().filter(|w| w.text.contains("catalog.snap.v6-8")).all(|w| w.kind == LibraryWarningKind::Upgraded), "{told:?}");
    assert!(dir.join("catalog.snap.v6-8").exists() && dir.join("catalog.log.v6-8").exists());
    let info = s.execute("library.info", &serde_json::json!({})).unwrap();
    assert!(info["settingsWarnings"].to_string().contains("catalog.snap.v6-8"), "{info}");
    s.close_library().unwrap();
    s.open_library(&dir, false).unwrap();
    assert!(!s.take_library_warnings().iter().any(|w| w.contains("upgraded")));
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The v6 fixture's log with its second record replaced by garbage (a record after it is still good, so it is damage, not a torn tail).
fn damaged_v6_log() -> String {
    let log = include_str!("../../../catalog/src/fixtures/v6-catalog.log.jsonl");
    log.lines().enumerate().map(|(i, l)| if i == 1 { "not a record" } else { l }).collect::<Vec<_>>().join("\n") + "\n"
}

/// Given a library from an earlier version that has only a damaged log, when it is opened and upgraded, then the person is told
/// where the damaged log is kept (there is no kept snapshot to name it beside).
#[test]
fn an_upgraded_library_with_only_a_damaged_log_says_where_the_log_is_kept() {
    let dir = std::env::temp_dir().join(format!("lightcraft-kept-dmg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("catalog.log"), damaged_v6_log()).unwrap();
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let told = s.take_library_warnings();
    assert!(told.iter().any(|w| w.contains("upgraded") && w.contains("catalog.log.damaged-")), "{told:?}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library already in this version's format whose log was damaged was not upgraded: it is not told it was.
#[test]
fn a_current_library_with_a_damaged_log_is_not_told_it_was_upgraded() {
    let dir = std::env::temp_dir().join(format!("lightcraft-cur-dmg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new();
    s.open_library(&dir, true).unwrap();
    s.execute("photo.rate", &serde_json::json!({"rating": 3})).unwrap();
    s.execute("photo.rate", &serde_json::json!({"rating": 4})).unwrap();
    s.execute("photo.rate", &serde_json::json!({"rating": 5})).unwrap();
    drop(s);
    let log = std::fs::read_to_string(dir.join("catalog.log")).unwrap();
    let broken: Vec<&str> = log.lines().enumerate().map(|(i, l)| if i == 1 { "not a record" } else { l }).collect();
    std::fs::write(dir.join("catalog.log"), broken.join("\n") + "\n").unwrap();
    let mut s = Session::new();
    let damaged = s.open_library(&dir, false).unwrap().damaged.clone();
    assert!(damaged.is_some_and(|name| dir.join(name).exists()), "the log was found damaged and kept");
    let told = s.take_library_warnings();
    assert!(!told.iter().any(|w| w.contains("upgraded")), "{told:?}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The browser's storage: it keeps no copy of a library an upgrade replaces.
struct KeepsNothing(MemStore);

impl Store for KeepsNothing {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.write_atomic(name, data)
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
        self.0.write_new_with(name, fill)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.0.truncate(name, len)
    }
    fn keeps_replaced_formats(&self) -> bool {
        false
    }
    fn describe(&self) -> String {
        "keeps nothing".into()
    }
}

/// Given a store that keeps no replaced files (the browser's) and an older library with a damaged log, when it is opened and
/// upgraded, then the damaged log set aside is not presented as "the library as it was": there is no snapshot to go with it.
#[test]
fn a_store_that_keeps_no_files_does_not_tell_of_a_kept_damaged_log() {
    let m = MemStore::new();
    m.set("catalog.snap", include_bytes!("../../../catalog/src/fixtures/v6-catalog.snap.json").to_vec());
    m.set("catalog.log", damaged_v6_log().into_bytes());
    let mut s = Session::new();
    let stores =
        LibraryStores { dir: "browser".into(), catalog: Box::new(KeepsNothing(m.clone())), files: Box::new(MemStore::new()), on_disk: false };
    let report = s.open_library_in(stores, false).unwrap();
    assert!(report.damaged.is_some() && report.upgraded_from == Some(6), "the log was found damaged and the library upgraded: {report:?}");
    let told = s.take_library_warnings();
    assert!(!told.iter().any(|w| w.contains("upgraded") || w.contains("catalog.log.damaged-")), "{told:?}");
}

/// The same library on a store that does keep files, with no snapshot (only the damaged log): the person is told where the log is kept.
#[test]
fn a_store_that_keeps_files_tells_of_a_kept_damaged_log() {
    let m = MemStore::new();
    m.set("catalog.log", damaged_v6_log().into_bytes());
    let mut s = Session::new();
    let stores = LibraryStores { dir: "kept".into(), catalog: Box::new(m.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let told = s.take_library_warnings();
    assert!(told.iter().any(|w| w.contains("upgraded") && w.contains("catalog.log.damaged-")), "{told:?}");
}

/// An older library (format 6) that could not keep its files at open: a directory sits where the
/// first kept file goes.
fn library_that_could_not_keep_its_files(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lightcraft-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("catalog.snap.v6-8")).unwrap();
    std::fs::write(dir.join("catalog.snap.v6-8").join("in the way"), b"x").unwrap();
    std::fs::write(dir.join("catalog.snap"), include_str!("../../../catalog/src/fixtures/v6-catalog.snap.json")).unwrap();
    std::fs::write(dir.join("catalog.log"), include_str!("../../../catalog/src/fixtures/v6-catalog.log.jsonl")).unwrap();
    dir
}

/// The names of the files kept for format 6 in `dir`.
fn kept_for_v6(dir: &std::path::Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect();
    names.sort();
    names
}

/// Given an older library that could not keep its files at open, when a later compaction upgrades
/// it (the files can be kept now), then the person is told once where the library as it was is
/// kept, as when the open upgrades it, and a later compaction tells nothing more.
#[test]
fn a_later_upgrade_says_where_what_it_was_is_kept() {
    let dir = library_that_could_not_keep_its_files("kept-later");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    assert!(s.take_library_warnings().iter().all(|w| !w.contains("upgraded")), "not upgraded at open");
    assert!(s.compact_library().is_err(), "its files can't be kept yet");
    std::fs::remove_dir_all(dir.join("catalog.snap.v6-8")).unwrap();
    s.compact_library().unwrap();
    let (snap, log) = (kept_for_v6(&dir, "catalog.snap.v6-"), kept_for_v6(&dir, "catalog.log.v6-"));
    assert_eq!((snap.len(), log.len()), (1, 1), "the files as they were are kept");
    let told = s.take_library_warnings();
    assert!(told.iter().any(|w| w.contains(&snap[0]) && w.contains(&log[0]) && w.contains("delete")), "{told:?}");
    let info = s.execute("library.info", &serde_json::json!({})).unwrap();
    assert!(info["settingsWarnings"].to_string().contains(&snap[0]), "{info}");
    s.compact_library().unwrap();
    assert!(s.take_library_warnings().is_empty(), "told once");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same, when the compaction is written by the background worker: the person is told once its
/// result is taken (the frame loop's `persist`), not before.
#[test]
fn a_background_upgrade_says_where_what_it_was_is_kept() {
    let dir = library_that_could_not_keep_its_files("kept-background");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let _ = s.take_library_warnings();
    std::fs::remove_dir_all(dir.join("catalog.snap.v6-8")).unwrap();
    s.compact_soon();
    let started = std::time::Instant::now();
    let mut told = Vec::new();
    while told.is_empty() && started.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        s.persist().unwrap();
        told = s.take_library_warnings();
    }
    let (snap, log) = (kept_for_v6(&dir, "catalog.snap.v6-"), kept_for_v6(&dir, "catalog.log.v6-"));
    assert_eq!((snap.len(), log.len()), (1, 1));
    assert!(told.iter().any(|w| w.contains(&snap[0]) && w.contains(&log[0])), "{told:?}");
    s.persist().unwrap();
    assert!(s.take_library_warnings().is_empty(), "told once");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A batch that fails and whose rollback then fails halfway leaves the catalog changed. The change must reach the
/// journal (a restart finds what the session had) and the person must be able to take it back.
#[test]
fn a_batch_that_cannot_be_rolled_back_whole_is_journaled_and_undoable() {
    use lightcraft_catalog::{CatalogError, Op, PhotoId, Stack};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(2).collect();
    let stack = s.catalog.alloc_stack_id();
    s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    s.persist().unwrap();
    let before = s.catalog.to_snapshot();

    // the photo goes, then its stack, then an op fails: putting the stack back needs the photo, which comes later
    let batch =
        Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    let undo_steps = s.undo.len();
    let e = s.execute_fn("test.batch", |s| s.commit("Delete", batch).map(|()| json!({}))).unwrap_err();
    assert!(matches!(e, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{e:?}");
    assert!(e.to_string().contains("partly"), "the error says the change stayed in part: {e}");
    let torn = s.catalog.to_snapshot();
    assert_ne!(torn, before, "the rollback went only part of the way");
    assert!(s.catalog.photo(ids[0]).is_some() && s.catalog.stack(stack).is_none());

    // a restart in the middle finds what the session had
    assert_eq!(open(&store.crash_copy(), true).catalog.to_snapshot(), torn, "the journal and the memory agree");
    assert_eq!(s.undo.len(), undo_steps + 1, "what is left of the batch is one undo step");

    // undo finishes the rollback, and that too is journaled
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), before);
    assert_eq!(open(&store.crash_copy(), true).catalog.to_snapshot(), before);
}

/// An undo whose catalog step fails and cannot be rolled back whole is journaled as well, and what is left of it is a
/// step on the other stack that takes it back.
#[test]
fn an_undo_step_that_cannot_be_rolled_back_whole_is_journaled_and_can_be_taken_back() {
    use lightcraft_catalog::{CatalogError, Op, PhotoId, Stack};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(2).collect();
    let stack = s.catalog.alloc_stack_id();
    s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    s.persist().unwrap();
    let before = s.catalog.to_snapshot();
    let torn =
        Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    s.undo.push(crate::UndoEntry {
        label: "Broken".into(),
        op: torn,
        folder: None,
        retry_inverse: Vec::new(),
        retry_sidecars: Vec::new(),
        copies: None,
        stem_shares: Default::default(),
        album_selection: None,
        trash: None,
        sort: None,
        preserve_faces: None,
        leave_sidecars: false,
        masks_in_place: None,
    });
    let (undo_len, redo_len) = (s.undo.len(), s.redo.len());

    let e = s.execute("edit.undo", &json!({})).unwrap_err();
    assert!(matches!(e, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{e:?}");
    let torn_state = s.catalog.to_snapshot();
    assert_ne!(torn_state, before);
    assert_eq!((s.undo.len(), s.redo.len()), (undo_len - 1, redo_len + 1), "the step is not left to fail again");
    assert_eq!(open(&store.crash_copy(), true).catalog.to_snapshot(), torn_state, "the journal and the memory agree");

    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), before);
    assert_eq!(open(&store.crash_copy(), true).catalog.to_snapshot(), before);
}

/// A folder step whose catalog part is only partly taken back keeps the folder move in its undo step.
#[test]
fn a_partly_applied_folder_step_keeps_its_folder_move() {
    use lightcraft_catalog::{CatalogError, Op, PhotoId, Stack};

    let store = Flaky::default();
    let mut s = open(&store, true);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(2).collect();
    let stack = s.catalog.alloc_stack_id();
    s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let torn =
        || Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };

    // the folder was renamed before the commit: the step that takes the change back renames it back
    let folder = crate::FolderMove { from: "/new".into(), to: "/old".into(), on_disk: true, spelled: Vec::new() };
    let e = s.commit_with_folder("Rename Folder", torn(), folder.clone()).unwrap_err();
    assert!(matches!(e, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{e:?}");
    assert_eq!(s.undo.last().and_then(|u| u.folder.clone()), Some(folder));
    // (a failure that changed nothing leaves no step, so no folder to put on one)
    let steps = s.undo.len();
    assert!(
        s.commit_with_folder(
            "Rename Folder",
            Op::SetRating { id: PhotoId(9_999), rating: 1 },
            crate::FolderMove { from: "/a".into(), to: "/b".into(), on_disk: true, spelled: Vec::new() }
        )
        .is_err()
    );
    assert_eq!(s.undo.len(), steps);
}

/// An undo step that fails part-way keeps the inverses of the path corrections it carried: they follow what is left,
/// as when a step succeeds.
#[test]
fn a_partly_applied_undo_step_keeps_its_retry_inverses() {
    use lightcraft_catalog::{Op, PhotoId, Stack};

    let mut s = open(&Flaky::default(), true);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(2).collect();
    let fix = Op::SetRating { id: ids[1], rating: 4 };
    let stack = s.catalog.alloc_stack_id();
    s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let step =
        Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    s.undo.push(crate::UndoEntry {
        label: "Broken".into(),
        op: step,
        folder: None,
        retry_inverse: vec![fix.clone()],
        retry_sidecars: Vec::new(),
        copies: None,
        stem_shares: Default::default(),
        album_selection: None,
        trash: None,
        sort: None,
        preserve_faces: None,
        leave_sidecars: false,
        masks_in_place: None,
    });
    assert!(s.execute("edit.undo", &json!({})).is_err());
    let Some(Op::Batch { ops }) = s.redo.last().map(|r| r.op.clone()) else { panic!("the step that takes it back is a batch") };
    assert_eq!(ops.last(), Some(&fix));
}

fn open_files(files: &Flaky) -> Session {
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    s
}

/// A saved location whose `locations.json` write failed stays pending: it counts as unsaved, is
/// retried by the next save, and closing the library refuses until it lands.
#[test]
fn a_failed_locations_write_is_pending_until_it_lands() {
    let files = Flaky::default();
    let mut s = open_files(&files);
    files.set_failing(true);
    let l = s.execute("map.location.add", &json!({"name": "Home", "lat": 1.0, "lon": 2.0, "private": true})).unwrap();
    assert!(l["notSaved"].is_string(), "{l}");
    let (_, why) = s.unsaved().expect("locations.json unsaved");
    assert!(why.contains("saved locations"), "{why}");
    assert!(s.close_library().is_err(), "closing would lose it");
    files.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert!(s.unsaved().is_none(), "written by the next save");
    let saved = files.files.files.lock().unwrap().get("locations.json").cloned().unwrap_or_default();
    assert!(String::from_utf8_lossy(&saved).contains("Home"));
    s.close_library().unwrap();
}

/// Opening another library while this one's prefs.json or locations.json can't be written fails,
/// and this library stays open with what it holds.
#[test]
fn opening_another_library_over_unsaved_settings_fails_and_keeps_this_one() {
    let files = Flaky::default();
    let mut s = open_files(&files);
    let id = s.selection.active.unwrap();
    files.set_failing(true);
    s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).unwrap();
    let other = LibraryStores { dir: "other".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    let e = s.open_library_in(other, false).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert!(s.gps_edited.contains(&id), "this library's ownership is still held");
    files.set_failing(false);
    let other = LibraryStores { dir: "other".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(other, false).unwrap();
    let prefs = files.files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    assert!(String::from_utf8_lossy(&prefs).contains(&id.0.to_string()), "written before the switch");
}

/// The same for presets.json: a preset group made while it can't be written isn't dropped by
/// opening another library, which fails until it is written.
#[test]
fn opening_another_library_over_unsaved_presets_fails_and_keeps_this_one() {
    let files = Flaky::default();
    let mut s = open_files(&files);
    files.set_failing(true);
    s.execute("preset.createGroup", &json!({"name": "Clients"})).unwrap();
    let other = LibraryStores { dir: "other".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    let e = s.open_library_in(other, false).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert!(s.presets.created_groups().contains("Clients"), "this library's group is still held");
    files.set_failing(false);
    let other = LibraryStores { dir: "other".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(other, false).unwrap();
    let presets = files.files.files.lock().unwrap().get("presets.json").cloned().unwrap_or_default();
    assert!(String::from_utf8_lossy(&presets).contains("Clients"), "written before the switch");
}

/// Opening another library while this one's changes are still queued (the catalog log couldn't
/// take them) fails, and this library stays open with them queued; once the log can, they land.
#[test]
fn opening_another_library_over_queued_changes_fails_and_keeps_them() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    store.set_failing(true);
    assert!(s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).is_err(), "the change isn't on disk");
    let other = || LibraryStores { dir: "other".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    let e = s.open_library_in(other(), false).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert!(s.catalog.photo(id).is_some_and(|p| p.meta.gps.is_some()), "this library stays open");
    assert!(!s.pending_log.is_empty() && s.gps_edited.contains(&id), "its change and ownership are still held");
    store.set_failing(false);
    s.open_library_in(other(), false).unwrap();
    assert!(open(&store.crash_copy(), false).catalog.photo(id).is_some_and(|p| p.meta.gps.is_some()), "written before the switch");
}

/// GPS ownership is written only once the GPS change itself is on disk: with the catalog log
/// failing, a crash leaves no ownership for a position the catalog doesn't have.
#[test]
fn gps_ownership_waits_for_the_catalog_change() {
    let store = Flaky { appends_only: true, ..Default::default() };
    let files = MemStore::new();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    store.set_failing(true);
    assert!(s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).is_err(), "the change isn't on disk");
    let prefs = files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    let owned = serde_json::from_slice::<serde_json::Value>(&prefs).ok().and_then(|v| v["gpsOwned"].as_array().cloned()).unwrap_or_default();
    assert!(owned.is_empty(), "no ownership on disk before the change: {owned:?}");
    // another preference saved meanwhile doesn't write it either
    s.save_prefs().unwrap();
    let prefs = files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    let owned = serde_json::from_slice::<serde_json::Value>(&prefs).ok().and_then(|v| v["gpsOwned"].as_array().cloned()).unwrap_or_default();
    assert!(owned.is_empty(), "not by another preferences save: {owned:?}");
    // the log comes back: both land, the change first
    store.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    let prefs = files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    let owned = serde_json::from_slice::<serde_json::Value>(&prefs).ok().and_then(|v| v["gpsOwned"].as_array().cloned()).unwrap_or_default();
    assert_eq!(owned.len(), 1, "written once the change is");
}

/// GPS ownership still due when the library closes (the log couldn't be appended) is written once
/// the closing snapshot holds the change, not dropped.
#[test]
fn ownership_due_at_close_is_written_after_the_closing_snapshot() {
    let store = Flaky { appends_only: true, ..Default::default() };
    let files = MemStore::new();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let id = s.selection.active.unwrap();
    store.set_failing(true);
    assert!(s.execute("photo.setGps", &json!({"lat": 1.0, "lon": 2.0})).is_err());
    s.close_library().unwrap();
    let prefs = files.files.lock().unwrap().get("prefs.json").cloned().unwrap_or_default();
    let v: serde_json::Value = serde_json::from_slice(&prefs).unwrap();
    assert_eq!(v["gpsOwned"], json!([id.0]), "written after the snapshot");
}

#[test]
fn background_compaction_installs_deferred_copy_repair_before_the_next_command() {
    use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source, journal::VERSION};

    let mut store = Flaky { snapshots_only: true, ..Default::default() };
    store.files.background = true;
    let mut initial = Catalog::new();
    let original = initial.alloc_photo_id();
    let orphan = initial.alloc_photo_id();
    let mut photo = Photo::new(orphan, Source::File { path: "orphan.jpg".into() }, "orphan.jpg", "JPEG", 4, 3, "");
    photo.copy_of = Some(original);
    photo.copy_name = Some("Old copy".into());
    initial.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let version = VERSION - 1;
    let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":0,\"catalog\":{}}}\n", initial.to_snapshot());
    store.files.set("catalog.snap", snapshot.into_bytes());
    store.set_failing(true);
    let mut s = open(&store, false);
    assert_eq!(s.catalog.photo(orphan).unwrap().copy_of, Some(original));

    store.set_failing(false);
    s.compact_soon();
    s.selection.ids = vec![orphan];
    s.selection.active = Some(orphan);
    let copy = s.execute("photo.virtualCopy", &json!({"ids": [orphan], "name": "After compaction"})).unwrap();
    let named = PhotoId(copy["ids"][0].as_u64().unwrap());
    s.flush_log().unwrap();
    let reopened = open(&store.crash_copy(), false);
    for session in [&s, &reopened] {
        let promoted = session.catalog.photo(orphan).unwrap();
        assert_eq!((promoted.copy_of, promoted.copy_name.as_deref()), (None, None));
        let named = session.catalog.photo(named).unwrap();
        assert_eq!((named.copy_of, named.copy_name.as_deref()), (Some(orphan), Some("After compaction")));
    }
}

#[test]
fn undo_and_redo_restore_named_copies_after_deferred_repair() {
    use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source, journal::VERSION};

    for background in [false, true] {
        let mut store = Flaky { snapshots_only: true, ..Default::default() };
        store.files.background = background;
        let mut initial = Catalog::new();
        let missing = initial.alloc_photo_id();
        let older = initial.alloc_photo_id();
        let younger = initial.alloc_photo_id();
        for (id, name) in [(older, "Older copy"), (younger, "Younger copy")] {
            let mut photo = Photo::new(id, Source::File { path: "orphan.jpg".into() }, "orphan.jpg", "JPEG", 4, 3, "");
            photo.copy_of = Some(missing);
            photo.copy_name = Some(name.into());
            initial.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let version = VERSION - 1;
        let snapshot = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":0,\"catalog\":{}}}\n", initial.to_snapshot());
        store.files.set("catalog.snap", snapshot.into_bytes());
        store.set_failing(true);
        let mut s = open(&store, false);
        assert_eq!(s.catalog.photo(younger).unwrap().copy_of, Some(missing));
        s.execute("photo.deletePermanently", &json!({"ids": [younger]})).unwrap();
        let add = s.execute("photo.virtualCopy", &json!({"ids": [older], "name": "Redo copy"})).unwrap();
        let redone = PhotoId(add["ids"][0].as_u64().unwrap());
        assert_eq!(s.catalog.photo(redone).unwrap().copy_of, Some(missing));
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(younger).is_none() && s.catalog.photo(redone).is_none());
        assert_eq!(s.catalog.photo(older).unwrap().copy_of, Some(missing));

        store.set_failing(false);
        if background {
            s.compact_soon();
        } else {
            s.compact_library().unwrap();
        }

        let assert_family = |s: &Session, id, name| {
            let original = s.catalog.photo(older).unwrap();
            assert_eq!((original.copy_of, original.copy_name.as_deref()), (None, None));
            let copy = s.catalog.photo(id).unwrap();
            assert_eq!((copy.copy_of, copy.copy_name.as_deref()), (Some(older), Some(name)));
            assert!(s.catalog.photo(missing).is_none());
        };
        s.execute("edit.redo", &json!({})).unwrap();
        s.flush_log().unwrap();
        assert_family(&s, redone, "Redo copy");
        assert_family(&open(&store.crash_copy(), false), redone, "Redo copy");

        s.execute("edit.undo", &json!({})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        s.flush_log().unwrap();
        assert_family(&s, younger, "Younger copy");
        assert_family(&open(&store.crash_copy(), false), younger, "Younger copy");
    }
}

#[test]
fn copy_sidecar_handoff_waits_for_ownership_to_reach_disk() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};

    let store = Flaky::default();
    let mut s = open(&store, false);
    let dir = super::TestDir::new("copy-sidecar-handoff");
    let file = dir.join("shared.jpg");
    std::fs::write(&file, b"original").unwrap();
    let sidecar = file.with_extension("xmp");
    let original = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(original, Source::File { path: file.to_string_lossy().into_owned() }, "shared.jpg", "JPEG", 10, 10, "");
    photo.rating = 3;
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids": [original]})).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("photo.rate", &json!({"ids": [copy], "rating": 5})).unwrap();
    s.xmp.auto_write = true;
    s.execute("photo.deletePermanently", &json!({"ids": [original]})).unwrap();
    s.execute("photo.rate", &json!({"ids": [copy], "rating": 4})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let packet = std::fs::read(&sidecar).unwrap();
    store.flush_times_out.store(true, Ordering::SeqCst);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().copy_of, Some(original));
    assert_eq!(std::fs::read(&sidecar).unwrap(), packet);
    assert_eq!(s.unsaved_sidecars(), 1);
    assert_eq!(s.retry_unsaved_sidecars(), 0);
    assert!(s.read_sidecar_op(original).unwrap_err().to_string().contains("ownership change"));

    store.flush_times_out.store(false, Ordering::SeqCst);
    assert_eq!(s.retry_unsaved_sidecars(), 1);
    let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    assert_eq!(saved.metadata.rating, Some(3));
    assert_eq!(s.unsaved_sidecars(), 0);
}
