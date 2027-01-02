//! Issue #7310: exports that wait their turn come back over a restart, held until File → Start Waiting Exports. Every
//! library here is on disk, and "restart" is a new app over the same one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_engine::Session;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

/// Hang guards, not speed checks.
const T: Duration = Duration::from_secs(20);
const DONE: Duration = Duration::from_secs(90);

/// A temp folder with a library and two small JPEG originals, and a writer that records the paths it is given instead
/// of writing. An export to the folder `gated` stays in its first file until `gate` is opened.
struct Place {
    dir: tempfile::TempDir,
    written: Arc<Mutex<Vec<PathBuf>>>,
    gate: Arc<AtomicBool>,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        for name in ["photos", "gated", "out"] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        let place = Place { dir, written: Arc::default(), gate: Arc::default() };
        let mut paths = Vec::new();
        for (i, name) in ["A.jpg", "B.jpg"].into_iter().enumerate() {
            let image = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90 * i as u8, 255]);
            let path = place.at("photos").join(name);
            std::fs::write(&path, lightcraft_engine::export::encode_image(&image, &Default::default()).unwrap()).unwrap();
            paths.push(path.to_string_lossy().into_owned());
        }
        let mut s = place.session();
        s.execute("library.import", &json!({"paths": paths})).unwrap();
        s.close_library().unwrap();
        place
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn session(&self) -> Session {
        let mut s = Session::new().with_fs();
        s.open_library(self.at("lib"), false).unwrap();
        s
    }

    /// Start the app over the library.
    fn start(&self) -> Headless {
        let (written, gate, gated) = (self.written.clone(), self.gate.clone(), self.at("gated"));
        let write = move |path: &str, _: &[u8]| {
            let t0 = std::time::Instant::now();
            while Path::new(path).starts_with(&gated) && !gate.load(Ordering::SeqCst) && t0.elapsed() < DONE {
                std::thread::sleep(Duration::from_millis(5));
            }
            written.lock().unwrap().push(PathBuf::from(path));
            Ok(())
        };
        let services = Services { png: None, write_shared: Some(Arc::new(write)), ..Default::default() };
        let mut h = Headless::new(LightcraftApp::new(self.session(), services), [1200.0, 800.0], 1.0);
        h.view.ctx.enable_accesskit();
        // (the first frame only readies the fonts; the next draws the window and names its library)
        h.step();
        h.step();
        assert!(h.app.shown_library.is_some());
        h
    }

    fn written_to(&self, name: &str) -> usize {
        let folder = self.at(name);
        self.written.lock().unwrap().iter().filter(|p| p.starts_with(&folder)).count()
    }

    /// Export `photos` of the library's photos to the folder `to`, as the Export dialog does.
    fn export(&self, h: &mut Headless, photos: usize, to: &str) -> Value {
        let ids: Vec<u64> = h.app.session.catalog.photos().take(photos).map(|p| p.id.0).collect();
        assert_eq!(ids.len(), photos);
        h.app.run("app.export", json!({"ids": ids, "dir": self.at(to).to_string_lossy(), "longEdge": 16, "background": true})).unwrap()
    }

    /// One export held at the gate and two behind it, which are kept: of both photos, then of one.
    fn queue_two(&self, h: &mut Headless) {
        assert!(self.export(h, 1, "gated").get("queued").is_none(), "the first runs");
        for photos in [2, 1] {
            let reply = self.export(h, photos, "out");
            assert_eq!((&reply["kept"], reply["queued"].is_u64()), (&json!(true), true), "{reply}");
        }
    }

    /// Leave two held exports in the library, and nothing written. Returns their ids, oldest first.
    fn leave_two_held(&self) -> [u64; 2] {
        let mut h = self.start();
        self.queue_two(&mut h);
        h.app.session.cancel_tasks_for_quit();
        self.gate.store(true, Ordering::SeqCst);
        assert!(h.step_until(DONE, |h| !h.exporting()));
        self.gate.store(false, Ordering::SeqCst);
        let ids = kept(&mut h).iter().map(|b| b.0).collect::<Vec<_>>().try_into().unwrap();
        drop(h);
        self.written.lock().unwrap().clear();
        ids
    }
}

/// Each kept export's `(id, state, photos)`, oldest first.
fn kept(h: &mut Headless) -> Vec<(u64, String, u64)> {
    let reply = h.app.session.execute("export.queue", &json!({})).unwrap();
    let batch = |b: &Value| (b["id"].as_u64().unwrap(), b["state"].as_str().unwrap().to_string(), b["photos"].as_u64().unwrap());
    reply["batches"].as_array().unwrap().iter().map(batch).collect()
}

fn held(h: &mut Headless) -> Vec<u64> {
    kept(h).into_iter().filter(|b| b.1 == "held").map(|b| b.0).collect()
}

fn inspect(h: &Headless) -> Value {
    crate::control::inspect(&h.app, &h.view.ctx)["export"].clone()
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// Whether the two File menu items can be chosen: start, discard.
fn menu(h: &Headless) -> [bool; 2] {
    let entries = crate::menus::menu_entries(&h.app);
    ["app.exportWaiting", "export.queue.clear"].map(|id| {
        let entry = entries.iter().find(|e| e.id == id).unwrap();
        assert_eq!(entry.menu, ["File"]);
        entry.enabled
    })
}

fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

/// Given an export running and two waiting, When the app goes away without a quit and starts again, Then the two are
/// listed as they were and said, and none of them starts by itself.
#[test]
fn a_restart_shows_the_same_queue_and_runs_nothing() {
    let place = Place::new();
    let mut h = place.start();
    assert_eq!(menu(&h), [false, false], "nothing is kept yet");
    assert!(toast(&h).is_empty(), "{}", toast(&h));
    place.queue_two(&mut h);
    let before = kept(&mut h);
    assert_eq!(before.iter().map(|b| (b.1.as_str(), b.2)).collect::<Vec<_>>(), [("waiting", 2), ("waiting", 1)]);
    assert_eq!((&inspect(&h)["queued"], &inspect(&h)["held"]), (&json!(2), &json!(0)));
    assert_eq!(menu(&h), [false, true], "what waits can be discarded, and starts in its turn");
    drop(h);
    // (the running export's thread outlives its app: let it end, then forget what it wrote)
    place.gate.store(true, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    while place.written_to("gated") == 0 {
        assert!(t0.elapsed() < DONE, "the export of the app that went away ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    place.written.lock().unwrap().clear();

    let mut h = place.start();
    let as_held: Vec<_> = before.into_iter().map(|(id, _, photos)| (id, "held".to_string(), photos)).collect();
    assert_eq!(kept(&mut h), as_held);
    let said = toast(&h);
    assert!(said.contains('2') && said.contains("Start Waiting Exports"), "{said}");
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    let live = Some(egui::accesskit::Live::Polite);
    assert!(tree.nodes.iter().any(|(_, n)| n.live() == live && n.value() == Some(said.as_str())), "the toast is announced");
    for _ in 0..30 {
        h.step();
        assert!(!h.exporting());
    }
    assert_eq!((&inspect(&h)["queued"], &inspect(&h)["held"]), (&json!(0), &json!(2)));
    assert_eq!(menu(&h), [true, true]);
    assert!(place.written.lock().unwrap().is_empty(), "the writer was never called");

    // discarded from the menu: said, and gone for good
    crate::menubar::run_item(&mut h.app, "export.queue.clear", Value::Null).unwrap();
    assert!(toast(&h).contains('2') && toast(&h) != said, "{}", toast(&h));
    assert_eq!(menu(&h), [false, false]);
    drop(h);
    let mut h = place.start();
    assert!(kept(&mut h).is_empty() && toast(&h).is_empty());
}

/// Given two held exports, When they are started, Then the first runs and the second waits behind it under the id it
/// had, both are written, and nothing is left for the next start.
#[test]
fn start_waiting_exports_runs_them_in_order() {
    let place = Place::new();
    let [first, second] = place.leave_two_held();
    let mut h = place.start();
    let reply = h.app.run("app.exportWaiting", json!({})).unwrap();
    let states: Vec<_> = reply["batches"].as_array().unwrap().iter().map(|b| (b["id"].as_u64().unwrap(), b["state"].as_str().unwrap())).collect();
    assert_eq!(states, [(first, "started"), (second, "waiting")], "{reply}");
    assert_eq!(kept(&mut h), [(second, "waiting".to_string(), 1)], "the one that runs is no longer kept");
    assert!(h.step_until(DONE, |h| !h.exporting()));
    assert_eq!(place.written_to("out"), 3);
    assert!(kept(&mut h).is_empty());
    assert_eq!(h.app.run("app.exportWaiting", json!({})).unwrap()["batches"], json!([]), "nothing is held now");
    drop(h);
    assert!(kept(&mut place.start()).is_empty());
}

/// Only the batch named starts, and a mistyped call starts nothing. Behind a running export it waits as the batch it was.
#[test]
fn one_held_export_can_be_started_alone() {
    let place = Place::new();
    let [first, second] = place.leave_two_held();
    let mut h = place.start();
    for p in [json!({"id": second + 1000}), json!({"id": "first"}), json!({"ids": [first]}), json!({"anyway": 1})] {
        assert!(h.app.run("app.exportWaiting", p.clone()).is_err(), "{p}");
    }
    assert!(!h.exporting());
    assert!(place.export(&mut h, 1, "gated").get("queued").is_none(), "another export runs");
    let reply = h.app.run("app.exportWaiting", json!({"id": second})).unwrap();
    assert_eq!((&reply["batches"][0]["id"], &reply["batches"][0]["state"]), (&json!(second), &json!("waiting")), "{reply}");
    assert!(h.app.run("app.exportWaiting", json!({"id": second})).is_err(), "it isn't held now");
    place.gate.store(true, Ordering::SeqCst);
    assert!(h.step_until(DONE, |h| !h.exporting()));
    assert_eq!(place.written_to("out"), 1);
    assert_eq!(held(&mut h), [first]);
}

/// Given an export running and two waiting, When the window is closed and Quit Anyway chosen, Then the prompt says the
/// waiting ones are kept and they are, although the app drops them from its line; the one that ran isn't.
#[test]
fn quit_anyway_keeps_the_waiting_exports() {
    let place = Place::new();
    let mut h = place.start();
    place.queue_two(&mut h);
    let waiting: Vec<u64> = kept(&mut h).iter().map(|b| b.0).collect();
    assert!(!crate::panels::notices::may_close(&mut h.app));
    let Some(crate::QuitPrompt::Tasks(text)) = h.app.quit_prompt.clone() else { panic!("{:?}", h.app.quit_prompt) };
    assert!(text.contains(&format!("{} waiting exports are kept", waiting.len())), "{text}");
    click(&mut h, "button:quitAnyway");
    place.gate.store(true, Ordering::SeqCst);
    assert!(h.step_until(DONE, |h| h.quit_requested() && !h.exporting()), "the line is empty");
    assert_eq!(place.written_to("out"), 0, "none of them ran");
    drop(h);
    assert_eq!(held(&mut place.start()), waiting);
}

/// ✕ on a waiting row takes its export out of the library's queue too, and no other.
#[test]
fn cancelling_a_waiting_row_forgets_its_export() {
    let place = Place::new();
    let mut h = place.start();
    place.queue_two(&mut h);
    let before = kept(&mut h);
    let row = h.app.session.activity.list().iter().filter(|r| r.label == "Waiting to export").map(|r| r.id).next_back().unwrap();
    h.app.run("activity.cancel", json!({"id": row})).unwrap();
    h.step();
    assert_eq!(kept(&mut h), before[..1]);
    drop(h);
    place.gate.store(true, Ordering::SeqCst);
    assert_eq!(held(&mut place.start()), [before[0].0]);
}

/// Given a held export whose folder is gone, Then starting it says so and leaves it held, and `anyway` starts it.
#[test]
fn a_missing_folder_blocks_a_held_export_until_told_otherwise() {
    let place = Place::new();
    let held_ids = place.leave_two_held();
    std::fs::remove_dir_all(place.at("out")).unwrap();
    let mut h = place.start();
    let reply = h.app.run("app.exportWaiting", json!({})).unwrap();
    for batch in reply["batches"].as_array().unwrap() {
        assert_eq!((&batch["state"], &batch["problems"][0]["kind"]), (&json!("blocked"), &json!("destinationMissing")), "{reply}");
    }
    let said = toast(&h);
    assert!(said.contains('2') && said.contains(&*place.at("out").to_string_lossy()), "{said}");
    assert!(!h.exporting());
    assert_eq!(held(&mut h), held_ids);
    let reply = h.app.run("app.exportWaiting", json!({"id": held_ids[0], "anyway": true})).unwrap();
    assert_eq!(reply["batches"][0]["state"], "started", "{reply}");
    assert!(h.step_until(DONE, |h| !h.exporting()));
    assert_eq!(place.written_to("out"), 2);
    assert_eq!(held(&mut h), held_ids[1..]);
}

/// An export the library can't keep still waits and runs, and says that it isn't kept: in its reply, and where a library
/// on disk is open, so that it was to be expected, to the person too.
#[test]
fn an_export_that_is_not_kept_says_so_and_still_runs() {
    let place = Place::new();
    let mut h = place.start();
    place.export(&mut h, 1, "gated");
    // a folder with something in it can't be replaced by a file
    std::fs::create_dir_all(place.at("lib").join("export-queue.json").join("in the way")).unwrap();
    let reply = place.export(&mut h, 1, "out");
    let why = reply["notKept"].as_str().unwrap_or_default();
    assert!(reply["kept"] == false && !why.is_empty(), "{reply}");
    assert!(toast(&h).contains(why), "{}", toast(&h));
    place.gate.store(true, Ordering::SeqCst);
    assert!(h.step_until(DONE, |h| !h.exporting()));
    assert_eq!(place.written_to("out"), 1);

    // no library: nothing is ever kept, and only automation is told
    place.gate.store(false, Ordering::SeqCst);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [place.at("photos/A.jpg").to_string_lossy()]})).unwrap();
    h.app.session = s;
    h.app.ui.toast = None;
    place.export(&mut h, 1, "gated");
    let reply = place.export(&mut h, 1, "out");
    assert!(reply["kept"] == false && reply["notKept"].is_string() && reply["queued"] == 1, "{reply}");
    assert!(toast(&h).is_empty(), "{}", toast(&h));
    place.gate.store(true, Ordering::SeqCst);
    assert!(h.step_until(DONE, |h| !h.exporting()));
    assert_eq!(place.written_to("out"), 2);
}
