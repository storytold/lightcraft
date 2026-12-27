//! Issue #903: changing the thumbnail cache folder looks at the folders on a worker. The window
//! keeps drawing frames while a write to the old folder (on a sleeping share, say) is in flight, and
//! what the check finds reaches the control caller, or the person when nobody waits for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const C: &str = "library.thumbnailCacheLocation";
const T: Duration = Duration::from_secs(60);

/// Frames until `rx` answers (at most `T`).
fn answer(h: &mut Headless, rx: &std::sync::mpsc::Receiver<Value>) -> Value {
    let t0 = Instant::now();
    loop {
        h.step();
        if let Ok(v) = rx.try_recv() {
            return v;
        }
        assert!(t0.elapsed() < T, "no answer");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_window_runs_while_the_old_thumbnail_folder_holds_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, away) = (dir.path().join("lib"), dir.path().join("away"));
    std::fs::create_dir_all(&away).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let chosen = away.join("thumbs");
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    // a write into the chosen folder that does not end until it is let go (or 30 s pass)
    let open = Arc::new(AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    let entered = std::sync::Mutex::new(entered);
    let until = Instant::now() + Duration::from_secs(30);
    let gate_open = open.clone();
    s.media.rendered.disk().unwrap().set_gate(Arc::new(move || {
        let _ = entered.lock().unwrap().send(());
        while !gate_open.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }));
    let cache = s.media.rendered.clone();
    let generation = cache.generation();
    let img = Arc::new(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] });
    let writer = std::thread::spawn(move || cache.put_at(generation, lightcraft_preview::hash_bytes(b"held"), img));
    inside.recv().unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);

    // back to the library's folder: frames run and the change is answered while the write is held
    let rx = h.send("engine.execute", json!({"command": C, "params": {"reset": true, "existing": "leave"}})).unwrap();
    let reply = answer(&mut h, &rx);
    assert!(!writer.is_finished(), "the window waited for the write to the old folder: {reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["custom"], false, "{reply}");
    assert_eq!(h.app.session.thumb_cache_dir(), Some(lib.join("thumbs")));
    open.store(true, Ordering::SeqCst);
    assert!(writer.join().unwrap());

    // what the check finds reaches the caller
    let inside_library = lib.join("Originals");
    let r = h.request("engine.execute", json!({"command": C, "params": {"path": inside_library.to_string_lossy(), "existing": "leave"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("library")), "{r}");
    // and the person, when the caller stopped waiting
    h.app.ui.toast = None;
    let rx = h.send("engine.execute", json!({"command": C, "params": {"path": inside_library.to_string_lossy(), "existing": "leave"}})).unwrap();
    drop(rx);
    let t0 = Instant::now();
    while h.app.ui.toast.is_none() {
        assert!(t0.elapsed() < T, "the refusal was never shown");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    let said = h.app.ui.toast.take().map(|t| t.0).unwrap_or_default();
    assert!(said.contains("library"), "{said}");
    assert_eq!(h.app.session.thumb_cache_dir(), Some(lib.join("thumbs")), "nothing changed");
}

/// A gate (or hold) that holds every call until `open` (or 30 s pass), and tells `entered` it did.
fn held_until(open: &Arc<AtomicBool>, entered: std::sync::mpsc::Sender<()>) -> impl Fn() + Send + Sync + 'static {
    let (open, entered) = (open.clone(), std::sync::Mutex::new(entered));
    let until = Instant::now() + Duration::from_secs(30);
    move || {
        let _ = entered.lock().unwrap().send(());
        while !open.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Frames, each of which must return within 5 s, while `rx` must not answer.
fn frames_without_answer(h: &mut Headless, rx: &std::sync::mpsc::Receiver<Value>, n: usize) {
    for _ in 0..n {
        let t0 = Instant::now();
        h.step();
        assert!(t0.elapsed() < Duration::from_secs(5), "a frame waited {:?}", t0.elapsed());
        assert!(rx.try_recv().is_err(), "answered before the move ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Settings ▸ Performance keeps drawing frames while the cache in use is counted (its folder on a
/// sleeping share) and while a write into it is held: the "In use" row never waits on either.
#[test]
fn settings_draws_while_the_thumbnail_cache_in_use_is_counted_or_written() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, away) = (dir.path().join("lib"), dir.path().join("away"));
    std::fs::create_dir_all(&away).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let chosen = away.join("thumbs");
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let open = Arc::new(AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    let hold = held_until(&open, entered);
    s.media.rendered.disk().unwrap().set_hold(Arc::new(move |_| hold()));
    // a write held inside the cache in use (it counts the new folder first, with its lock held)
    let cache = s.media.rendered.clone();
    let generation = cache.generation();
    let img = Arc::new(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] });
    let writer = std::thread::spawn(move || cache.put_at(generation, lightcraft_preview::hash_bytes(b"held"), img));
    inside.recv_timeout(T).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "performance".into() });
    // the probe of the Settings row counts the cache too: held as well
    let (_never, rx) = std::sync::mpsc::channel::<Value>();
    let t0 = Instant::now();
    while inside.try_recv().is_err() {
        assert!(t0.elapsed() < T, "the probe's count never started");
        frames_without_answer(&mut h, &rx, 1);
    }
    frames_without_answer(&mut h, &rx, 20);
    assert!(!writer.is_finished(), "the write was let go early");
    open.store(true, Ordering::SeqCst);
    assert!(writer.join().unwrap());
    let disk = h.app.session.media.rendered.disk().unwrap();
    let t0 = Instant::now();
    while disk.known_size().is_none() {
        assert!(t0.elapsed() < T, "never counted");
        std::thread::sleep(Duration::from_millis(5));
    }
    let word = lightcraft_preview::disk::owner_word(&chosen).unwrap().unwrap();
    assert_eq!(disk.known_size(), Some(lightcraft_preview::DiskCache::chosen(&chosen, 1 << 30, &word).size()));
}

/// A change asked to `wait` over the control channel runs its move on a worker: the window keeps
/// drawing frames while the move waits for a write to the old folder in flight, and the caller is
/// answered when the move ends, with what it did.
#[test]
fn a_waited_thumbnail_move_runs_off_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, away) = (dir.path().join("lib"), dir.path().join("away"));
    std::fs::create_dir_all(&away).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let chosen = away.join("thumbs");
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let img = Arc::new(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] });
    let disk = s.media.rendered.disk().unwrap();
    assert!(disk.put(lightcraft_preview::hash_bytes(b"there"), &img));
    // then a write into the chosen folder that does not end until it is let go
    let open = Arc::new(AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    let hold = held_until(&open, entered);
    disk.set_gate(Arc::new(move || {
        hold();
        true
    }));
    let cache = s.media.rendered.clone();
    let generation = cache.generation();
    let writer = std::thread::spawn(move || cache.put_at(generation, lightcraft_preview::hash_bytes(b"held"), img));
    inside.recv_timeout(T).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);

    let rx = h.send("engine.execute", json!({"command": C, "params": {"reset": true, "existing": "move", "wait": true}})).unwrap();
    // (the change is made once the check's worker has ended: waited for, with a bound)
    let t0 = Instant::now();
    while h.app.session.thumb_cache_dir() != Some(lib.join("thumbs")) {
        assert!(t0.elapsed() < T, "the new folder was never put in use");
        frames_without_answer(&mut h, &rx, 1);
    }
    frames_without_answer(&mut h, &rx, 20);
    assert!(!writer.is_finished(), "the window waited for the write to the old folder");
    open.store(true, Ordering::SeqCst);
    let reply = answer(&mut h, &rx);
    assert!(writer.join().unwrap());
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["result"]["handled"].as_u64().is_some_and(|n| n >= 1), "{reply}");
    assert!(reply["result"]["stopped"].is_null(), "{reply}");
    assert_eq!(reply["result"]["job"]["running"], false, "{reply}");
}

/// With the chosen thumbnail folder's drive unplugged, Settings ▸ Performance says on its "In use"
/// row that the folder is not available, whether its size was known or not (it is never counted
/// while away: "Counting…" stayed for as long as the drive was away), and Clear Cache says that the
/// folder's thumbnails were not deleted instead of reporting success (issue #903).
#[test]
fn settings_says_when_the_chosen_thumbnail_folder_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, chosen, aside) = (dir.path().join("lib"), dir.path().join("thumbs"), dir.path().join("aside"));
    std::fs::create_dir_all(&chosen).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] };
    assert!(s.media.rendered.disk().unwrap().put(lightcraft_preview::hash_bytes(b"kept"), &img));
    std::fs::rename(&chosen, &aside).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 900.0], 1.0);
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "performance".into() });
    let says_away = |h: &Headless| h.painted_text().iter().any(|t| t.contains("folder not available"));
    for known in [true, false] {
        assert_eq!(h.app.session.media.rendered.disk().unwrap().known_size().is_some(), known);
        assert!(h.step_until(T, says_away), "In use (size known: {known}): {:?}", h.painted_text());
        h.app.session.media.rendered.disk().unwrap().forget_size();
        h.step();
    }
    assert!(!h.painted_text().iter().any(|t| t.contains("Counting")), "{:?}", h.painted_text());
    // (the folder is emptied on a worker: said when that ends)
    let r = h.app.run("library.clearPreviews", json!({}));
    assert!(r.is_ok(), "{r:?}");
    let toast = |h: &Headless| h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(h.step_until(T, |h| toast(h).contains("not available")), "{}", toast(&h));
    assert!(!toast(&h).starts_with('✓'), "{}", toast(&h));
}

/// Discard Preview Cache with a chosen thumbnail folder, from the control channel, discards the
/// previews in memory at once and deletes the folder's thumbnails on a worker: the window keeps
/// drawing while a write into the folder (a sleeping share) is held, and the caller is answered when
/// the thumbnails are gone, the held one too. Library Info answers meanwhile without counting the
/// folder (issue #903).
#[test]
fn discarding_previews_in_a_chosen_folder_runs_off_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, chosen) = (dir.path().join("lib"), dir.path().join("thumbs"));
    std::fs::create_dir_all(&chosen).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let img = Arc::new(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] });
    let key = lightcraft_preview::hash_bytes(b"there");
    assert!(s.media.rendered.disk().unwrap().put(key, &img));
    assert!(s.media.rendered.get(key).is_some(), "held in memory too");
    // a write into the folder that does not end until it is let go
    let open = Arc::new(AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    let hold = held_until(&open, entered);
    s.media.rendered.disk().unwrap().set_gate(Arc::new(move || {
        hold();
        true
    }));
    let cache = s.media.rendered.clone();
    let generation = cache.generation();
    let writer = std::thread::spawn(move || cache.put_at(generation, lightcraft_preview::hash_bytes(b"held"), img));
    inside.recv_timeout(T).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    let rx = h.send("engine.execute", json!({"command": "library.clearPreviews", "params": {}})).unwrap();
    frames_without_answer(&mut h, &rx, 20);
    assert_eq!(h.app.session.media.rendered.mem_usage().0, 0, "the previews in memory are discarded at once");
    let info = h.request("engine.execute", json!({"command": "library.info", "params": {}}), T);
    assert!(info["result"]["cache"]["disk"]["bytes"].is_null(), "not counted on the window: {info}");
    frames_without_answer(&mut h, &rx, 5);
    assert!(!writer.is_finished(), "the write was let go early");
    open.store(true, Ordering::SeqCst);
    let reply = answer(&mut h, &rx);
    assert!(writer.join().unwrap());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(lightcraft_preview::disk::stats(&chosen, lightcraft_preview::disk::Place::Chosen).0, 0, "the held write too: {reply}");
}

/// A request over the control channel that only asks where the thumbnail cache folder is runs its
/// look at the folder (a sleeping share, say) on a worker, as a change does, and is answered when
/// that ends: the window does no file system work for it (issue #903). The folder is away while the
/// frames run and back, with a thumbnail, only while the worker's look is held: an answer that says
/// it is there and holds a thumbnail is the worker's, whatever a frame would have found of it, and a
/// frame that looks through the cache waits on the held look.
#[test]
fn a_thumbnail_folder_status_request_looks_at_the_folder_on_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, chosen, aside) = (dir.path().join("lib"), dir.path().join("thumbs"), dir.path().join("aside"));
    std::fs::create_dir_all(&chosen).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] };
    assert!(s.media.rendered.disk().unwrap().put(lightcraft_preview::hash_bytes(b"there"), &img));
    assert!(s.media.rendered.disk().unwrap().known_size().is_some());
    std::fs::rename(&chosen, &aside).unwrap();
    // the look at the folder does not end until it is let go (or 30 s pass): a sleeping share
    let open = Arc::new(AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    let entered = std::sync::Mutex::new(entered);
    let (gate_open, until) = (open.clone(), Instant::now() + Duration::from_secs(30));
    s.media.rendered.disk().unwrap().set_hold(Arc::new(move |at| {
        if at == "look" {
            let _ = entered.lock().unwrap().send(std::thread::current().id());
            while !gate_open.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    // (not run by the frame as any command: answered later, by the task that looks)
    let (tx, rx) = std::sync::mpsc::channel();
    let started = crate::thumbs_folder::ask(&mut h.app, &json!({}), tx);
    assert!(matches!(started, Some(crate::control::Outcome::Later)), "the frame looks at the folder itself");
    let looker = inside.recv_timeout(T).expect("the folder was looked at");
    assert_ne!(looker, std::thread::current().id(), "the frame looked at the folder");
    // frames run, unanswered, while the look is held; a second request waits for the same look
    let (tx2, rx2) = std::sync::mpsc::channel();
    assert!(matches!(crate::thumbs_folder::ask(&mut h.app, &json!({}), tx2), Some(crate::control::Outcome::Later)));
    frames_without_answer(&mut h, &rx, 20);
    assert!(rx2.try_recv().is_err());
    assert_eq!(h.app.tasks.labels().iter().filter(|l| l.contains("Thumbnail Cache Status")).count(), 1, "{:?}", h.app.tasks.labels());
    assert!(inside.try_recv().is_err(), "the folder was looked at again while the first look ran");
    // the size counted before the requests is no longer known: the answer says it as it is now
    h.app.session.media.rendered.disk().unwrap().forget_size();
    std::fs::rename(&aside, &chosen).unwrap();
    open.store(true, Ordering::SeqCst);
    let reply = answer(&mut h, &rx);
    assert_eq!(reply, answer(&mut h, &rx2), "one look answers both");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["path"], chosen.to_string_lossy().as_ref(), "{reply}");
    assert_eq!((reply["result"]["available"].clone(), reply["result"]["thumbnails"].clone()), (json!(true), json!(true)), "{reply}");
    assert!(reply["result"]["bytes"].is_null(), "the status of when the first request came: {reply}");
    // and over the control channel
    let r = h.request("engine.execute", json!({"command": C, "params": {}}), T);
    assert_eq!(r["result"]["available"], true, "{r}");
}

/// After the window changes the folder, the new cache's first look runs off the window and opens its
/// reads: the thumbnails a folder of the library's already holds are read at once, without a write
/// first (each would otherwise be rendered again; issue #903).
#[test]
fn thumbnails_in_a_folder_chosen_from_the_window_are_read_without_a_write_first() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, chosen) = (dir.path().join("lib"), dir.path().join("thumbs"));
    std::fs::create_dir_all(&chosen).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute(C, &json!({"path": chosen.to_string_lossy(), "existing": "leave"})).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[1, 2, 3, 255]; 16] };
    let key = lightcraft_preview::hash_bytes(b"kept there");
    assert!(s.media.rendered.disk().unwrap().put(key, &img));
    s.execute(C, &json!({"reset": true, "existing": "leave"})).unwrap();
    // (the low-disk alert was given this session: no free-space read looks at the folder after the change)
    assert!(s.note_disk_space(lightcraft_engine::disk_space::DiskSpace { available: 1, total: 1 << 40 }));
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    let r = h.request("engine.execute", json!({"command": C, "params": {"path": chosen.to_string_lossy(), "existing": "leave"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = Instant::now();
    while h.app.session.media.rendered.disk().unwrap().get(key).is_none() {
        assert!(t0.elapsed() < Duration::from_secs(20), "the chosen folder's thumbnail was never read");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}
