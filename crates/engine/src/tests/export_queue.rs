//! Issue #7310: exports that wait their turn are kept in the library's `export-queue.json` over a restart. They come
//! back held, in order and with the look they were queued with, and nothing starts by itself.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::Session;
use crate::export::queue::{FILE, KeptBatch, MAX_BATCH_PHOTOS, MAX_FILE_BYTES, MAX_HELD_BATCHES};
use crate::export::{Destination, DestinationMode, Disk, ExportFormat, ExportOptions, PreparedExport, prepare_batch, run_batch_with_history};
use crate::tests_xmp::temp_dir;

/// A library on disk with two JPEG originals beside it, and a folder to export to.
struct Place {
    root: PathBuf,
    ids: Vec<PhotoId>,
}

impl Place {
    fn new(tag: &str) -> (Place, Session) {
        let root = temp_dir(&format!("export-queue-{tag}"));
        for dir in ["photos", "out"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let paths: Vec<String> = ["A.jpg", "B.jpg"].iter().map(|n| root.join("photos").join(n).to_string_lossy().into_owned()).collect();
        for (i, path) in paths.iter().enumerate() {
            let img = lightcraft_raster::Rgba8::from_fn(64, 48, |x, y| [(x * 3) as u8, (y * 4) as u8, 60 * i as u8, 255]);
            std::fs::write(path, crate::export::encode_image(&img, &ExportOptions::default()).unwrap()).unwrap();
        }
        let mut place = Place { root, ids: Vec::new() };
        let mut s = place.open();
        s.execute("library.import", &json!({"paths": paths})).unwrap();
        let id = |name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        place.ids = vec![id("A.jpg"), id("B.jpg")];
        (place, s)
    }
    fn library(&self) -> PathBuf {
        self.root.join("lib")
    }
    fn file(&self) -> PathBuf {
        self.library().join(FILE)
    }
    fn open(&self) -> Session {
        let mut s = Session::new().with_fs();
        s.open_library(self.library(), false).unwrap();
        s
    }
    /// Quit and start again.
    fn reopen(&self, mut s: Session) -> Session {
        s.close_library().unwrap();
        drop(s);
        self.open()
    }
    fn to(&self, name: &str) -> Destination {
        Destination { dir: self.root.join(name).to_string_lossy().into_owned(), exact: None }
    }
    /// Names and bytes of what was exported.
    fn exported(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.root.join("out")).unwrap().map(|e| e.unwrap().path()).collect()
    }
    /// Copies of the file that were set aside.
    fn set_aside(&self) -> Vec<Vec<u8>> {
        let copies = std::fs::read_dir(self.library()).unwrap().map(|e| e.unwrap().path());
        copies.filter(|p| name_of(p).starts_with(&format!("{FILE}.corrupt-"))).map(|p| std::fs::read(p).unwrap()).collect()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn small_png() -> ExportOptions {
    ExportOptions::from_json(&json!({"format": "png", "longEdge": 32, "naming": "{name}-{seq}"}))
}

fn hold(s: &mut Session, ids: &[PhotoId], o: &ExportOptions, to: &Destination) -> (u64, Arc<AtomicBool>) {
    let items = prepare_batch(s, ids, o).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    (s.hold_export(&items, o, to, None, cancel.clone()).unwrap(), cancel)
}

fn expose(s: &mut Session, id: PhotoId, value: f64) {
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": value})).unwrap();
}

fn queue(s: &mut Session) -> Vec<Value> {
    s.execute("export.queue", &json!({})).unwrap()["batches"].as_array().unwrap().clone()
}

/// Each listed batch's `(id, state)`.
fn states(s: &mut Session) -> Vec<(u64, String)> {
    queue(s).iter().map(|b| (b["id"].as_u64().unwrap(), b["state"].as_str().unwrap().to_string())).collect()
}

fn records(s: &Session) -> Vec<KeptBatch> {
    s.export_queue().batches().map(|(b, _)| (**b).clone()).collect()
}

fn run(items: Vec<PreparedExport>) -> Vec<(String, Vec<u8>)> {
    items.into_iter().map(|i| i.run().unwrap()).map(|e| (e.file_name, e.bytes)).collect()
}

#[test]
fn a_queue_comes_back_held_in_order_and_starts_nothing() {
    let (place, mut s) = Place::new("reopen");
    let (a, b) = (place.ids[0], place.ids[1]);
    expose(&mut s, a, 0.7);
    let (first, _) = hold(&mut s, &[b, a], &small_png(), &place.to("out"));
    let exact = Destination { dir: String::new(), exact: Some(place.root.join("out/one.tif").to_string_lossy().into_owned()) };
    let tiff = ExportOptions { format: ExportFormat::Tiff, ..ExportOptions::default() };
    let (second, _) = hold(&mut s, &[a], &tiff, &exact);
    assert_eq!(states(&mut s), [(first, "waiting".into()), (second, "waiting".into())]);
    let kept = records(&s);
    assert_eq!(kept[0].photos.iter().map(|p| p.photo).collect::<Vec<_>>(), [b, a]);
    assert_eq!(kept[0].photos[1].settings.as_ref(), s.catalog.photo(a).map(|p| &p.develop));
    assert_eq!((&kept[0].options, &kept[1].options, &kept[1].exact), (&small_png(), &tiff, &exact.exact));

    let written = std::fs::read(place.file()).unwrap();
    let mut s = place.reopen(s);
    assert_eq!(records(&s), kept);
    assert_eq!(states(&mut s), [(first, "held".into()), (second, "held".into())]);
    s.start_waiting();
    assert!(place.exported().is_empty(), "nothing was exported");
    assert_eq!(std::fs::read(place.file()).unwrap(), written, "reading it writes nothing");
    assert!(s.take_library_warnings().is_empty());
    // an id is never given twice, also not after its batch is gone
    s.execute("export.queue.clear", &json!({})).unwrap();
    let mut s = place.reopen(s);
    assert!(hold(&mut s, &[a], &small_png(), &place.to("out")).0 > second);
}

#[test]
fn a_hostile_file_costs_only_what_is_wrong_with_it() {
    let (place, mut s) = Place::new("hostile");
    s.execute("map.location.add", &json!({"name": "Home", "lat": 1.0, "lon": 2.0})).unwrap();
    s.execute("library.preferences", &json!({"cacheMb": 300})).unwrap();
    for id in [place.ids[0], place.ids[1], place.ids[0]] {
        hold(&mut s, &[id], &small_png(), &place.to("out"));
    }
    let good = records(&s);
    let mut s = place.reopen(s);
    let whole = std::fs::read(place.file()).unwrap();
    let edited = |change: &dyn Fn(&mut Value)| {
        let mut v: Value = serde_json::from_slice(&whole).unwrap();
        change(&mut v);
        serde_json::to_vec(&v).unwrap()
    };
    // one bad batch between two good ones
    let bad: [&dyn Fn(&mut Value); 10] = [
        &|v| v["batches"][1] = json!("not a batch"),
        &|v| v["batches"][1]["photos"] = json!([]),
        &|v| v["batches"][1]["id"] = v["batches"][0]["id"].clone(),
        &|v| v["batches"][1]["queuedAt"] = json!("yesterday"),
        &|v| v["batches"][1]["photos"][0]["fileName"] = json!("../../elsewhere.png"),
        &|v| v["batches"][1]["photos"][0]["fileName"] = json!("C:evil.png"),
        // (values `app.export` refuses)
        &|v| v["batches"][1]["options"]["quality"] = json!(0),
        &|v| v["batches"][1]["options"]["ppi"] = json!(0),
        &|v| v["batches"][1]["photos"][0]["settings"] = json!({"light": "bright"}),
        &|v| v["batches"][1]["photos"][0]["photo"] = json!(-1),
    ];
    let mut too_long = whole.clone();
    too_long.resize(MAX_FILE_BYTES + 1, b' ');
    let none = Vec::new();
    let ends = vec![good[0].clone(), good[2].clone()];
    // (content, what is listed, whether the file must stay as it is)
    let mut cases = vec![
        (b"\xff\x00 not json".to_vec(), &none, false),
        (b"[1, 2]".to_vec(), &none, false),
        (whole[..whole.len() / 2].to_vec(), &none, false),
        (edited(&|v| v["batches"] = json!({"0": 1})), &none, false),
        (too_long, &none, true),
        (edited(&|v| v["version"] = json!(99)), &none, true),
    ];
    cases.extend(bad.iter().map(|change| (edited(*change), &ends, false)));
    let catalog = s.catalog.to_snapshot();
    let prefs = std::fs::read(place.library().join("prefs.json")).unwrap();
    let locations = std::fs::read(place.library().join("locations.json")).unwrap();
    for (i, (content, listed, untouched)) in cases.into_iter().enumerate() {
        s.close_library().unwrap();
        drop(s);
        std::fs::write(place.file(), &content).unwrap();
        s = place.open();
        assert_eq!(&records(&s), listed, "case {i}");
        assert!(s.take_library_warnings().iter().any(|w| w.contains(FILE)), "case {i} is said");
        assert_eq!(s.catalog.to_snapshot(), catalog, "case {i}");
        assert_eq!(std::fs::read(place.library().join("prefs.json")).unwrap(), prefs, "case {i}");
        assert_eq!(std::fs::read(place.library().join("locations.json")).unwrap(), locations, "case {i}");
        // a new waiting export is kept, or says why not and leaves the file alone
        let items = prepare_batch(&mut s, &place.ids, &small_png()).unwrap();
        let held = s.hold_export(&items, &small_png(), &place.to("out"), None, Arc::default());
        let reply = s.execute("export.queue", &json!({})).unwrap();
        if untouched {
            assert!(held.is_err() && reply["notRead"].is_string(), "case {i}: {reply}");
            assert_eq!(std::fs::read(place.file()).unwrap(), content, "case {i}: not overwritten");
        } else {
            assert!(held.is_ok() && reply.get("notRead").is_none(), "case {i}: {held:?} {reply}");
            assert!(place.set_aside().contains(&content), "case {i}: what was replaced is kept");
        }
    }
}

#[test]
fn what_stands_in_the_way_is_reported_and_the_batch_stays() {
    let (place, mut s) = Place::new("problems");
    let (a, b) = (place.ids[0], place.ids[1]);
    std::fs::create_dir_all(place.root.join("usb")).unwrap();
    let (fine, _) = hold(&mut s, &[b], &small_png(), &place.to("out"));
    // (an export makes a folder that isn't there: nothing is missing)
    let (new_folder, _) = hold(&mut s, &[b], &small_png(), &place.to("made-later"));
    let (original, _) = hold(&mut s, &[a, b], &small_png(), &place.to("out"));
    let (folder, _) = hold(&mut s, &[b], &small_png(), &place.to("usb"));
    std::fs::remove_file(place.root.join("photos/A.jpg")).unwrap();
    std::fs::remove_dir(place.root.join("usb")).unwrap();
    let mut s = place.reopen(s);
    let problems = |s: &mut Session, id: u64| -> Vec<(String, Option<u64>)> {
        let batch = queue(s).into_iter().find(|b| b["id"] == id).expect("still listed");
        batch["problems"].as_array().unwrap().iter().map(|p| (p["kind"].as_str().unwrap().into(), p["photo"].as_u64())).collect()
    };
    assert_eq!(problems(&mut s, fine), []);
    assert_eq!(problems(&mut s, new_folder), []);
    assert_eq!(problems(&mut s, original), [("originalMissing".into(), Some(a.0))]);
    assert_eq!(problems(&mut s, folder), [("destinationMissing".into(), None)]);

    // a photo that left the library: reported, and alone in failing when the batch is started all the same
    s.execute("photo.delete", &json!({"ids": [a.0]})).unwrap();
    assert!(problems(&mut s, original).contains(&("photoGone".into(), Some(a.0))));
    let batch = s.held_exports().into_iter().find(|h| h.id == original).unwrap();
    let started: Vec<bool> = s.prepare_held_export(&batch).unwrap().into_iter().map(|i| i.run().is_ok()).collect();
    assert_eq!(started, [false, true]);

    // next to the originals: their folder is the destination
    let beside = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, ..small_png() };
    let (beside, _) = hold(&mut s, &[b], &beside, &place.to(""));
    assert_eq!(problems(&mut s, beside), []);
    std::fs::remove_dir_all(place.root.join("photos")).unwrap();
    assert!(problems(&mut s, beside).contains(&("destinationMissing".into(), None)));
    assert_eq!(states(&mut s).len(), 5, "every batch is still there");
}

#[test]
fn clearing_removes_one_or_all_for_good() {
    let (place, mut s) = Place::new("clear");
    let queued: Vec<_> = (0..3).map(|_| hold(&mut s, &place.ids, &small_png(), &place.to("out"))).collect();
    let (one, cancel) = &queued[1];
    assert_eq!(s.execute("export.queue.clear", &json!({"id": one})).unwrap()["cleared"], 1);
    assert!(cancel.load(Ordering::Relaxed), "the export behind it is taken out of the line");
    assert!(!queued[0].1.load(Ordering::Relaxed) && !queued[2].1.load(Ordering::Relaxed));
    let error = s.execute("export.queue.clear", &json!({"id": one})).unwrap_err().to_string();
    assert!(error.contains(&one.to_string()), "{error}");
    assert!(s.execute("export.queue.clear", &json!({"ids": [queued[0].0]})).is_err(), "a mistyped id clears nothing");
    let left = [(queued[0].0, "held".to_string()), (queued[2].0, "held".to_string())];
    let mut s = place.reopen(s);
    assert_eq!(states(&mut s), left);
    assert_eq!(s.execute("export.queue.clear", &json!({})).unwrap()["cleared"], left.len());
    let mut s = place.reopen(s);
    assert!(states(&mut s).is_empty());
}

/// The look is the one queued, whatever was edited since: also where the photo's own source is now read at another size
/// (the crop).
#[test]
fn a_held_batch_exports_the_look_it_was_queued_with() {
    let (place, mut s) = Place::new("as-queued");
    let (a, b) = (place.ids[0], place.ids[1]);
    expose(&mut s, a, 0.5);
    let now = |s: &mut Session| run(prepare_batch(s, &place.ids, &small_png()).unwrap());
    let before = now(&mut s);
    let (id, _) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.25, 0.25, 0.5, 0.75]})).unwrap();
    expose(&mut s, a, 2.0);
    let after = now(&mut s);
    assert!(before[0] != after[0] && before[1] == after[1], "only A was edited");

    let mut s = place.reopen(s);
    let edited = s.catalog.photo(a).unwrap().develop.clone();
    let batch = s.held_exports().remove(0);
    let items = s.prepare_held_export(&batch).unwrap();
    assert!(run(items) == before, "the files as they were queued");
    assert_eq!(s.catalog.photo(a).unwrap().develop, edited, "the photo keeps its edit");
    assert!(now(&mut s) == after, "and is exported with it otherwise");
    // the look a photo no longer has marks no step of its History as exported; the one it has does
    let marks = |s: &mut Session, items| {
        let (o, mut write) = (small_png(), crate::export::write_file);
        let done = run_batch_with_history(items, &o, &place.to("out"), &mut write, Disk::native(), true, &mut |_, _| true);
        done.files.unwrap();
        s.record_history_exports(done.history).unwrap();
        s.catalog.photo(a).unwrap().history_exports.len()
    };
    let queued = s.prepare_held_export(&batch).unwrap();
    let unmarked = marks(&mut s, queued);
    let current = prepare_batch(&mut s, &place.ids, &small_png()).unwrap();
    assert_eq!(unmarked, 0);
    assert!(marks(&mut s, current) > unmarked);
    assert_eq!(s.catalog.photo(b).unwrap().develop, batch.photos[1].settings.clone().unwrap());

    assert_eq!(states(&mut s).len(), 1, "preparing it keeps it");
    assert_eq!(s.take_held_export(id).map(|t| t.id), Some(id));
    assert!(s.take_held_export(id).is_none());
    assert!(states(&mut place.reopen(s)).is_empty(), "started: no longer kept");
}

fn small_update() -> ExportOptions {
    ExportOptions::from_json(&json!({"format": "png", "longEdge": 32, "metadata": "none", "conflict": "update"}))
}

/// Write `items` with [`small_update`] to the folder `out`: the results, and how many photos were made.
fn publish(place: &Place, items: Vec<PreparedExport>) -> (Vec<Value>, usize) {
    let (o, mut write) = (small_update(), crate::export::write_file);
    let done = run_batch_with_history(items, &o, &place.to("out"), &mut write, Disk::native(), false, &mut |_, _| true);
    (done.files.unwrap(), done.recorded)
}

/// The library's record of exports says which look a held batch wrote, not which one the photo had by then: Update then
/// replaces the file for the photo as it is, and leaves it once the photo has the queued look again.
#[test]
fn update_knows_the_look_a_held_batch_wrote() {
    let (place, mut s) = Place::new("update-look");
    let ids = &place.ids[..1];
    let fresh = |s: &mut Session| prepare_batch(s, ids, &small_update()).unwrap();
    let pixels = |s: &mut Session| run(fresh(s)).remove(0).1;
    expose(&mut s, ids[0], 0.5);
    let queued = pixels(&mut s);
    hold(&mut s, ids, &small_update(), &place.to("out"));
    expose(&mut s, ids[0], 2.0);
    let edited = pixels(&mut s);
    assert!(queued != edited);

    let mut s = place.reopen(s);
    let batch = s.held_exports().remove(0);
    let write_held = |s: &mut Session| {
        let (files, _) = publish(&place, s.prepare_held_export(&batch).unwrap());
        let path = files[0]["path"].as_str().unwrap_or_else(|| panic!("{files:?}")).to_owned();
        assert!(std::fs::read(&path).unwrap() == queued, "the look it was queued with");
        path
    };
    let path = write_held(&mut s);
    let (files, _) = publish(&place, fresh(&mut s));
    assert_eq!(files[0]["path"].as_str(), Some(path.as_str()), "out of date: {files:?}");
    assert!(std::fs::read(&path).unwrap() == edited);

    // (Update, held too, goes over the file of the other look)
    assert_eq!(write_held(&mut s), path);
    expose(&mut s, ids[0], 0.5);
    let (files, made) = publish(&place, fresh(&mut s));
    assert_eq!((files[0]["reason"].as_str(), made), (Some("upToDate"), 0), "{files:?}");
}

/// What a held batch wrote is in the library's own record, also after another restart.
#[test]
fn a_held_batch_is_recorded_like_any_other_export() {
    let (place, mut s) = Place::new("update-recorded");
    hold(&mut s, &place.ids, &small_update(), &place.to("out"));
    let mut s = place.reopen(s);
    let batch = s.held_exports().remove(0);
    let (files, made) = publish(&place, s.prepare_held_export(&batch).unwrap());
    assert_eq!(made, place.ids.len(), "{files:?}");
    let contents = || place.exported().into_iter().map(|p| (std::fs::read(&p).unwrap(), p)).collect::<Vec<_>>();
    let written = contents();

    let mut s = place.reopen(s);
    let (files, made) = publish(&place, prepare_batch(&mut s, &place.ids, &small_update()).unwrap());
    assert!(files.iter().all(|f| f["reason"] == "upToDate") && made == 0, "{files:?}");
    assert!(contents() == written);
}

#[test]
fn past_a_cap_an_export_is_not_kept_and_nothing_changes() {
    let (place, mut s) = Place::new("caps");
    let (o, to) = (small_png(), place.to("out"));
    // (photos that aren't in the library cost nothing to prepare)
    let ids: Vec<PhotoId> = place.ids.iter().copied().chain((0..MAX_BATCH_PHOTOS as u64 - 1).map(|i| PhotoId(1_000_000 + i))).collect();
    let items = prepare_batch(&mut s, &ids, &o).unwrap();
    assert!(items.len() == MAX_BATCH_PHOTOS + 1);
    let refused = |s: &mut Session, items: &[PreparedExport]| {
        let (kept, file) = (records(s), std::fs::read(place.file()).ok());
        let why = s.hold_export(items, &o, &to, None, Arc::default()).unwrap_err();
        assert!(records(s) == kept && std::fs::read(place.file()).ok() == file, "{why}");
        why
    };
    assert!(refused(&mut s, &items).contains(&MAX_BATCH_PHOTOS.to_string()));
    s.hold_export(&items[1..], &o, &to, None, Arc::default()).expect("as many as fit");

    let one = prepare_batch(&mut s, &place.ids[..1], &o).unwrap();
    // options that reading the file would refuse aren't written to it
    assert!(s.hold_export(&one, &ExportOptions { ppi: 0, ..small_png() }, &to, None, Arc::default()).is_err());
    for _ in 1..MAX_HELD_BATCHES {
        s.hold_export(&one, &o, &to, None, Arc::default()).unwrap();
    }
    assert!(refused(&mut s, &one).contains(&MAX_HELD_BATCHES.to_string()));
    assert_eq!(records(&place.reopen(s)).len(), MAX_HELD_BATCHES, "what was kept is read again");

    // a session without a library has nowhere to keep it
    let mut s = Session::with_demo();
    let active = s.active().unwrap();
    let items = prepare_batch(&mut s, &[active], &o).unwrap();
    assert!(s.hold_export(&items, &o, &to, None, Arc::default()).is_err());
    assert!(states(&mut s).is_empty());
}

/// Quitting stops every task, and the app then drops the exports that were waiting: their records stay.
#[test]
fn quitting_keeps_the_exports_that_wait() {
    let (place, mut s) = Place::new("quit");
    let (id, cancel) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    let _row = s.activity.start("export", "Waiting to export", crate::activity::Cancel::Flag(cancel.clone()));
    s.cancel_tasks_for_quit();
    assert!(cancel.load(Ordering::Relaxed));
    s.release_export(id);
    assert_eq!(states(&mut s), [(id, "held".into())]);
    let mut s = place.reopen(s);
    assert_eq!(states(&mut s), [(id, "held".into())]);

    // started while another export runs, it waits again as the batch it was, and quitting holds it again
    let kept = records(&s);
    let again = Arc::new(AtomicBool::new(false));
    assert!(s.resume_held_export(id, again.clone()));
    assert_eq!((states(&mut s), records(&s)), (vec![(id, "waiting".into())], kept));
    assert!(!s.resume_held_export(id, Arc::default()), "it isn't held now");
    assert!(s.take_held_export(id).is_none());
    s.cancel_tasks_for_quit();
    s.release_export(id);
    assert_eq!(states(&mut s), [(id, "held".into())]);
    // once it leaves the line its record goes
    assert!(s.resume_held_export(id, again));
    s.release_export(id);
    assert!(states(&mut place.reopen(s)).is_empty());
}

/// An export goes on waiting when another library is opened. One that starts meanwhile leaves its own library's
/// queue when that is opened again, and nobody else's.
#[test]
fn a_batch_that_starts_while_its_library_is_closed_is_gone_when_it_opens_again() {
    let (place, mut s) = Place::new("switch");
    let (other, mut closed) = Place::new("switch-other");
    closed.close_library().unwrap();
    drop(closed);
    let (started, _) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    let (waits, cancel) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    s.switch_library(other.library()).unwrap();
    let (theirs, _) = hold(&mut s, &other.ids, &small_png(), &other.to("out"));
    assert_eq!(states(&mut s), [(theirs, "waiting".into())]);
    s.release_export(started);
    assert_eq!(states(&mut s), [(theirs, "waiting".into())]);
    s.switch_library(place.library()).unwrap();
    assert_eq!(states(&mut s), [(waits, "waiting".into())]);
    s.execute("export.queue.clear", &json!({"id": waits})).unwrap();
    assert!(cancel.load(Ordering::Relaxed), "the same export stands behind it");
    assert!(states(&mut place.reopen(s)).is_empty());
}

/// A failed write: an export that starts waiting isn't kept, and one that left the line is written out later.
#[test]
fn a_failed_write_keeps_nothing_new_and_is_tried_again() {
    let (place, mut s) = Place::new("unwritable");
    let (first, _) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    let (second, _) = hold(&mut s, &place.ids, &small_png(), &place.to("out"));
    // a folder with something in it can't be replaced by a file
    std::fs::remove_file(place.file()).unwrap();
    std::fs::create_dir_all(place.file().join("in the way")).unwrap();
    let items = prepare_batch(&mut s, &place.ids, &small_png()).unwrap();
    assert!(s.hold_export(&items, &small_png(), &place.to("out"), None, Arc::default()).is_err());
    assert!(s.unsaved().is_none(), "the export that isn't kept isn't pending either");
    s.release_export(first);
    assert_eq!(states(&mut s), [(second, "waiting".into())]);
    assert!(s.unsaved().is_some());
    std::fs::remove_dir_all(place.file()).unwrap();
    s.execute("library.info", &json!({})).unwrap();
    assert!(s.unsaved().is_none());
    assert_eq!(states(&mut place.reopen(s)), [(second, "held".into())]);
}
