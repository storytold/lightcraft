//! Apple Photos sync against a stand-in Photos library: which photos get a copy, when a copy is out of date, what a
//! run adds, replaces and deletes, what is remembered beside the library, and when an automatic run starts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::Session;
use crate::photos_sync::{Access, LEAVE_SECS, Library, PhotosError, RECORD_FILE, Replacement, SETTLE_SECS, Status, look_now, status};

#[derive(Default)]
struct Photos {
    allowed: bool,
    /// macOS's question was put to the user this many times.
    asked: usize,
    /// Looking for the copies fails for good, though the permission reads as given.
    broken: bool,
    /// "Don't Allow" is the answer to a deletion.
    refuse_deletion: bool,
    /// No picture can be added.
    full: bool,
    /// Each picture's content, by id.
    pictures: BTreeMap<String, Vec<u8>>,
    /// The file name each picture was added under.
    names: BTreeMap<String, String>,
    /// Albums: id, title, the pictures in it.
    albums: Vec<(String, String, Vec<String>)>,
    made: usize,
    /// How many times a picture was handed over to be added.
    tried: usize,
}

struct Fake(Mutex<Photos>);

impl Fake {
    fn new(allowed: bool) -> Arc<Fake> {
        Arc::new(Fake(Mutex::new(Photos { allowed, ..Default::default() })))
    }
    fn look<R>(&self, f: impl FnOnce(&mut Photos) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }
}

impl Library for Fake {
    fn access(&self, ask: bool) -> Result<Access, PhotosError> {
        self.look(|p| {
            p.asked += usize::from(ask);
            Ok(if p.allowed { Access::Allowed } else { Access::Denied })
        })
    }
    fn present(&self, ids: &[String]) -> Result<Vec<bool>, PhotosError> {
        self.look(|p| {
            if p.broken {
                return Err(PhotosError::NoAccess(Access::Denied));
            }
            Ok(ids.iter().map(|id| p.pictures.contains_key(id)).collect())
        })
    }
    fn album(&self, known: Option<&str>, title: &str) -> Result<String, PhotosError> {
        self.look(|p| {
            if let Some(a) = p.albums.iter().find(|a| Some(a.0.as_str()) == known || a.1 == title) {
                return Ok(a.0.clone());
            }
            let id = format!("album-{}", p.albums.len() + 1);
            p.albums.push((id.clone(), title.to_string(), Vec::new()));
            Ok(id)
        })
    }
    fn add(&self, file: &Path, album: Option<&str>) -> Result<String, PhotosError> {
        let bytes = std::fs::read(file).map_err(|e| PhotosError::File(e.to_string()))?;
        self.look(|p| {
            p.tried += 1;
            if p.full {
                return Err(PhotosError::Photos("no room".into()));
            }
            p.made += 1;
            let id = format!("picture-{}", p.made);
            p.pictures.insert(id.clone(), bytes);
            p.names.insert(id.clone(), file.file_name().unwrap().to_string_lossy().into_owned());
            if let Some(a) = p.albums.iter_mut().find(|a| Some(a.0.as_str()) == album) {
                a.2.push(id.clone());
            }
            Ok(id)
        })
    }
    fn replace(&self, items: &[Replacement]) -> Result<(), PhotosError> {
        let read: Vec<Vec<u8>> =
            items.iter().map(|i| std::fs::read(&i.file).map_err(|e| PhotosError::File(e.to_string()))).collect::<Result<_, _>>()?;
        self.look(|p| {
            if let Some(gone) = items.iter().find(|i| !p.pictures.contains_key(&i.id)) {
                return Err(PhotosError::Gone(gone.id.clone()));
            }
            for (item, bytes) in items.iter().zip(read) {
                p.pictures.insert(item.id.clone(), bytes);
            }
            Ok(())
        })
    }
    fn delete(&self, ids: &[String]) -> Result<(), PhotosError> {
        self.look(|p| {
            if p.refuse_deletion {
                return Err(PhotosError::Refused);
            }
            for id in ids {
                p.pictures.remove(id);
            }
            Ok(())
        })
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-photos-sync-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// A library on disk with the demo photos, a stand-in Photos library, and a clock the test moves.
struct Fixture {
    s: Session,
    photos: Arc<Fake>,
    clock: Arc<Mutex<chrono::NaiveDateTime>>,
    dir: PathBuf,
}

fn open(dir: &Path, photos: &Arc<Fake>, clock: &Arc<Mutex<chrono::NaiveDateTime>>) -> Session {
    let mut s = Session::new();
    let now = clock.clone();
    s.clock = Box::new(move || now.lock().unwrap().format("%Y-%m-%dT%H:%M:%S").to_string());
    s.photos_library = Some(photos.clone());
    s.open_library(dir, true).unwrap();
    s
}

fn fixture(tag: &str, allowed: bool) -> Fixture {
    let dir = temp_dir(tag);
    let photos = Fake::new(allowed);
    let start = chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap().and_hms_opt(10, 0, 0).unwrap();
    let clock = Arc::new(Mutex::new(start));
    let s = open(&dir, &photos, &clock);
    Fixture { s, photos, clock, dir }
}

impl Fixture {
    /// Two of the demo photos that no rule picks as they come: without a flag or a rating.
    fn two(&self) -> (PhotoId, PhotoId) {
        let mut ids = self.s.catalog.photos().filter(|p| p.flag == lightcraft_catalog::Flag::None && p.rating == 0).map(|p| p.id);
        (ids.next().unwrap(), ids.next().unwrap())
    }
    fn run(&mut self, command: &str, params: Value) -> Value {
        self.s.execute(command, &params).unwrap()
    }
    fn edit(&mut self, id: PhotoId, exposure: f64) {
        self.run("library.select", json!({"ids": [id.0]}));
        self.run("develop.set", json!({"control": "light.exposure", "value": exposure}));
    }
    fn later(&mut self, seconds: i64) {
        *self.clock.lock().unwrap() += chrono::Duration::seconds(seconds);
    }
    fn status(&mut self, id: PhotoId) -> Status {
        status(&mut self.s, id)
    }
    fn pictures(&self) -> usize {
        self.photos.look(|p| p.pictures.len())
    }
    /// Pump until no run goes on; the last pump's answer.
    fn settle(&mut self) -> Value {
        let started = Instant::now();
        loop {
            let v = self.run("applePhotos.pump", json!({}));
            if v["active"] == false {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "the run never ended: {v}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A chosen photo gets a copy in the album; an edit makes the copy out of date, and the next run replaces that same
/// picture instead of adding another. Rating the photo does not: Photos reads metadata only when a picture is added.
#[test]
fn a_kept_photo_gets_a_copy_that_follows_its_edits() {
    let mut f = fixture("follow", true);
    let (a, b) = f.two();
    assert_eq!(f.status(a), Status::None);
    let r = f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    assert_eq!((r["queued"].as_u64(), r["last"]["added"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!((f.status(a), f.status(b)), (Status::Current, Status::None));
    let (id, first) = f.photos.look(|p| {
        assert_eq!(p.albums.len(), 1, "one album");
        assert_eq!((p.albums[0].1.as_str(), p.albums[0].2.len()), ("LightCraft", 1));
        let (id, bytes) = p.pictures.iter().next().unwrap();
        (id.clone(), bytes.clone())
    });
    assert!(first.starts_with(&[0xff, 0xd8]), "a JPEG");

    f.run("photo.rate", json!({"ids": [a.0], "rating": 4}));
    assert_eq!(f.status(a), Status::Current, "a rating is not part of the picture");
    f.edit(a, 1.0);
    assert_eq!(f.status(a), Status::Outdated);
    let r = f.run("applePhotos.sync", json!({"wait": true}));
    assert_eq!((r["last"]["updated"].as_u64(), r["last"]["added"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(f.status(a), Status::Current);
    f.photos.look(|p| {
        assert_eq!(p.pictures.len(), 1, "replaced, not added again");
        assert_ne!(p.pictures[&id], first, "the same picture with the edited content");
    });
    // nothing is left to send
    assert_eq!(f.run("applePhotos.sync", json!({"wait": true}))["queued"], 0);
}

/// The rule picks the photos; a removed photo's copy is deleted and the rule no longer adds it, until it is chosen again.
#[test]
fn the_rule_adds_photos_and_a_removed_one_stays_out() {
    let mut f = fixture("rule", true);
    let (a, b) = f.two();
    f.run("applePhotos.settings", json!({"add": "picked"}));
    // (the demo's own picks)
    f.run("applePhotos.sync", json!({"wait": true}));
    let before = f.pictures();
    f.run("photo.flag", json!({"ids": [a.0], "flag": "pick"}));
    assert_eq!((f.status(a), f.status(b)), (Status::Waiting, Status::None));
    f.run("applePhotos.sync", json!({"wait": true}));
    assert_eq!((f.status(a), f.pictures()), (Status::Current, before + 1));

    let r = f.run("applePhotos.remove", json!({"ids": [a.0], "wait": true}));
    assert_eq!(r["last"]["removed"], 1, "{r}");
    assert_eq!((f.status(a), f.pictures()), (Status::None, before));
    assert_eq!(f.run("applePhotos.sync", json!({"wait": true}))["queued"], 0, "the rule leaves a removed photo out");

    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    assert_eq!((f.status(a), f.pictures()), (Status::Current, before + 1));
}

/// "Don't Allow" on macOS's question about a deletion leaves the copy, and the photo part of the sync.
#[test]
fn a_deletion_that_is_not_allowed_changes_nothing() {
    let mut f = fixture("refused", true);
    let (a, _) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    f.photos.look(|p| p.refuse_deletion = true);
    let r = f.run("applePhotos.remove", json!({"ids": [a.0], "wait": true}));
    assert_eq!((r["last"]["removed"].as_u64(), r["last"]["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!((f.status(a), f.pictures()), (Status::Current, 1));
}

/// Without the Photos library a run stops and says why; nothing is recorded as sent.
#[test]
fn a_run_without_access_stops_and_says_why() {
    let mut f = fixture("denied", false);
    let (a, _) = f.two();
    let r = f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    assert!(r["last"]["stopped"].as_str().is_some_and(|why| why.contains("Photos")), "{r}");
    assert_eq!((f.status(a), f.pictures()), (Status::Waiting, 0));
}

/// A copy deleted in Photos is made again by the next sync, as a new picture, though nothing else is due and the
/// photo was not edited. While Photos can't take it, the photo keeps its record and says it failed.
#[test]
fn a_copy_deleted_in_photos_is_made_again() {
    let mut f = fixture("gone", true);
    let (a, b) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0, b.0], "wait": true}));
    let first = f.photos.look(|p| {
        let id = p.pictures.keys().next().unwrap().clone();
        p.pictures.remove(&id);
        p.full = true;
        id
    });
    let r = f.run("applePhotos.sync", json!({"wait": true}));
    assert_eq!((r["last"]["added"].as_u64(), r["last"]["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!(f.run("applePhotos.status", json!({}))["copies"], 2, "the record is kept until the copy is made again");

    f.photos.look(|p| p.full = false);
    let r = f.run("applePhotos.sync", json!({"wait": true}));
    assert_eq!((r["last"]["added"].as_u64(), r["last"]["updated"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!((f.status(a), f.status(b)), (Status::Current, Status::Current));
    f.photos.look(|p| assert!(p.pictures.len() == 2 && !p.pictures.contains_key(&first)));
    // with every copy in place, a sync adds nothing
    let r = f.run("applePhotos.sync", json!({"wait": true}));
    assert_eq!((r["last"]["added"].as_u64(), f.pictures()), (Some(0), 2), "{r}");
}

/// The copies are remembered beside the library: after reopening it, a synced photo is still up to date and is not
/// sent again; so are the settings.
#[test]
fn the_copies_and_the_settings_are_remembered_with_the_library() {
    let mut f = fixture("reopen", true);
    let (a, _) = f.two();
    f.run("applePhotos.settings", json!({"album": "Trip", "quality": 80, "longEdge": 1024}));
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    assert!(f.dir.join(RECORD_FILE).is_file());
    let Fixture { s, photos, clock, dir } = f;
    drop(s);

    let mut s = open(&dir, &photos, &clock);
    assert_eq!(status(&mut s, a), Status::Current);
    assert_eq!(s.execute("applePhotos.sync", &json!({"wait": true})).unwrap()["queued"], 0);
    let settings = s.execute("applePhotos.settings", &json!({})).unwrap();
    assert_eq!(
        (settings["album"].as_str(), settings["quality"].as_u64(), settings["longEdge"].as_u64()),
        (Some("Trip"), Some(80), Some(1024)),
        "{settings}"
    );
    photos.look(|p| assert_eq!((p.pictures.len(), p.albums[0].1.as_str()), (1, "Trip")));
}

/// A smaller copy is asked for: the picture sent is smaller, and every copy made before is out of date.
#[test]
fn the_render_settings_decide_the_picture_and_date_the_copies() {
    let mut f = fixture("settings", true);
    let (a, _) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    let full = f.photos.look(|p| p.pictures.values().next().unwrap().len());
    f.run("applePhotos.settings", json!({"longEdge": 256}));
    assert_eq!(f.status(a), Status::Outdated);
    f.run("applePhotos.sync", json!({"wait": true}));
    let small = f.photos.look(|p| p.pictures.values().next().unwrap().len());
    assert!(small < full, "{small} bytes at 256 px, {full} at full size");
    assert_eq!(f.status(a), Status::Current);
}

/// With Automatic on, the pump sends an edited photo by itself, once its last edit has settled, and never puts macOS's
/// question to the user: only a run the user started does.
#[test]
fn an_automatic_run_waits_for_the_edit_to_settle_and_never_asks() {
    let mut f = fixture("auto", true);
    let (a, _) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    let asked = f.photos.look(|p| p.asked);
    f.run("applePhotos.settings", json!({"automatic": true}));
    f.edit(a, 0.5);
    f.settle();
    assert_eq!(f.status(a), Status::Outdated, "still being worked on");

    f.later(SETTLE_SECS + 1);
    look_now(&mut f.s);
    let v = f.settle();
    assert_eq!((f.status(a), f.pictures()), (Status::Current, 1));
    assert_eq!((v["last"]["automatic"].as_bool(), v["last"]["updated"].as_u64()), (Some(true), Some(1)), "{v}");
    assert_eq!(f.photos.look(|p| p.asked), asked);

    // not allowed yet: an automatic run does not start, so nothing is asked
    let mut f = fixture("auto-denied", false);
    let (a, _) = f.two();
    f.run("applePhotos.settings", json!({"automatic": true, "add": "picked"}));
    f.run("photo.flag", json!({"ids": [a.0], "flag": "pick"}));
    look_now(&mut f.s);
    let v = f.settle();
    assert_eq!(v["last"], Value::Null, "no run: {v}");
    assert_eq!((f.status(a), f.photos.look(|p| p.asked)), (Status::Waiting, 0));
}

/// A photo Photos would not take is not tried again by an automatic run while it is as it was: only when the user
/// asks, or once the photo has changed.
#[test]
fn an_automatic_run_does_not_repeat_a_failure() {
    let mut f = fixture("auto-failed", true);
    let (a, _) = f.two();
    f.photos.look(|p| p.full = true);
    f.run("applePhotos.settings", json!({"automatic": true}));
    let r = f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    assert_eq!((r["last"]["failed"].as_u64(), f.status(a)), (Some(1), Status::Failed), "{r}");
    let tried = f.photos.look(|p| p.tried);

    f.later(SETTLE_SECS + 1);
    look_now(&mut f.s);
    f.settle();
    assert_eq!(f.photos.look(|p| p.tried), tried, "not tried again by itself");

    f.edit(a, 0.4);
    f.later(SETTLE_SECS + 1);
    look_now(&mut f.s);
    f.settle();
    assert!(f.photos.look(|p| p.tried) > tried, "tried again once the photo changed");
    // and when asked
    let tried = f.photos.look(|p| p.tried);
    f.run("applePhotos.sync", json!({"wait": true}));
    assert!(f.photos.look(|p| p.tried) > tried);
}

/// A session without a Photos library (another platform, a script) refuses instead of pretending.
#[test]
fn a_session_without_photos_refuses() {
    let mut f = fixture("none", true);
    f.s.photos_library = None;
    let (a, _) = f.two();
    let e = f.s.execute("applePhotos.keep", &json!({"ids": [a.0]})).unwrap_err().to_string();
    assert!(e.contains("Apple Photos"), "{e}");
    assert_eq!(f.run("applePhotos.status", json!({}))["available"], false);
}

impl Fixture {
    /// Pump as the app does with `open` on screen, until no run goes on.
    fn pump_on(&mut self, open: Option<PhotoId>) {
        look_now(&mut self.s);
        let started = Instant::now();
        while self.run("applePhotos.pump", json!({"open": open.map(|id| id.0)}))["active"] == true {
            assert!(started.elapsed() < Duration::from_secs(60), "the run never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The photo open for editing is sent once the user leaves it, or once its last change has settled while they stay:
/// not while they are working on it, and not after waiting out the settle time when they have moved on.
#[test]
fn a_copy_updates_when_the_photo_is_left_or_has_settled() {
    let mut f = fixture("leave", true);
    let (a, _) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    f.pump_on(Some(a));
    f.edit(a, 0.5);
    f.pump_on(Some(a));
    f.later(LEAVE_SECS + 1);
    f.pump_on(Some(a));
    assert_eq!(f.status(a), Status::Outdated, "still open");
    f.pump_on(None);
    assert_eq!(f.status(a), Status::Current, "left");

    f.pump_on(Some(a));
    f.edit(a, 0.7);
    f.pump_on(Some(a));
    f.later(SETTLE_SECS + 1);
    f.pump_on(Some(a));
    assert_eq!(f.status(a), Status::Current, "settled while open");
    // going back to an earlier state is a change too, though its edit time is an old one
    f.run("edit.undo", json!({}));
    f.pump_on(Some(a));
    assert_eq!(f.status(a), Status::Outdated);
}

/// An edit made just before quitting is sent when the library is next opened, without a setting to tick first.
#[test]
fn what_was_left_over_is_sent_at_the_next_start() {
    let mut f = fixture("leftover", true);
    let (a, _) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0], "wait": true}));
    f.edit(a, 0.5);
    f.later(1);
    let Fixture { s, photos, clock, dir } = f;
    drop(s);

    let s = open(&dir, &photos, &clock);
    let mut f = Fixture { s, photos, clock, dir };
    f.pump_on(Some(a));
    assert_eq!(f.status(a), Status::Current);
    // turned off, nothing goes by itself
    f.run("applePhotos.settings", json!({"automatic": false}));
    f.edit(a, 0.9);
    f.later(SETTLE_SECS + 1);
    f.pump_on(None);
    assert_eq!(f.status(a), Status::Outdated);
}

/// A run the user stops with ✕ does not start again by itself; neither does one that could not go on.
#[test]
fn a_stopped_automatic_run_is_not_started_again() {
    let mut f = fixture("stopped", true);
    let (a, b) = f.two();
    f.run("applePhotos.keep", json!({"ids": [a.0, b.0], "wait": true}));
    f.edit(a, 0.5);
    f.later(LEAVE_SECS + 1);
    look_now(&mut f.s);
    assert_eq!(f.run("applePhotos.pump", json!({}))["active"], true);
    assert_eq!(f.s.activity.cancel_all(), 1);
    f.pump_on(None);
    f.pump_on(None);
    assert_eq!(f.status(a), Status::Outdated, "stopped by the user");

    f.photos.look(|p| p.broken = true);
    f.edit(b, 0.5);
    f.later(LEAVE_SECS + 1);
    f.pump_on(None);
    let finished = f.run("applePhotos.pump", json!({}))["finished"].clone();
    f.edit(b, 0.8);
    f.later(LEAVE_SECS + 1);
    f.pump_on(None);
    assert_eq!(f.run("applePhotos.pump", json!({}))["finished"], finished, "no run after one that could not go on");
    // a sync the user asks for starts them again
    f.photos.look(|p| p.broken = false);
    f.run("applePhotos.sync", json!({"wait": true}));
    f.edit(b, 0.2);
    f.later(LEAVE_SECS + 1);
    f.pump_on(None);
    assert_eq!(f.status(b), Status::Current);
}
