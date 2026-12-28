//! Import from Folder… without waiting for the scan.
//!
//! * A dialog is open while the folder is scanned. Its Import adds the new photos at once, without the review, into
//!   the album whose menu it came from: they arrive while the rest is still being read, as one undo step, and no
//!   file is read twice.
//! * A photo in Recently Deleted is restored, as confirming the untouched review would.
//! * Import pressed just as the scan ends still imports.
//! * Cancel, or ✕ on the scan's row, ends the dialog and the scan, and no review opens later.
//! * Who waits gets the review in the dialog's place.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);

/// A drive that answers only as many reads as the test allows, and counts them.
#[derive(Default)]
struct Drive {
    state: Mutex<(usize, HashMap<String, usize>)>,
    allowed: Condvar,
}

impl Drive {
    fn read(&self, path: &str) {
        let state = self.state.lock().unwrap();
        // (a failed test never leaves the reading threads behind)
        let (mut state, _) = self.allowed.wait_timeout_while(state, T, |s| s.0 == 0).unwrap();
        state.0 = state.0.saturating_sub(1);
        *state.1.entry(path.to_string()).or_default() += 1;
    }
    fn allow(&self, n: usize) {
        let mut state = self.state.lock().unwrap();
        state.0 = state.0.saturating_add(n);
        self.allowed.notify_all();
    }
    fn reads(&self) -> usize {
        self.state.lock().unwrap().1.values().sum()
    }
}

struct Folder {
    dir: PathBuf,
    drive: Arc<Drive>,
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.drive.allow(usize::MAX);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A folder of `n` photos on a [`Drive`], and Import from Folder… chosen for it (into `album`).
fn scanning(tag: &str, n: usize, album: bool) -> (Headless, Folder, Option<u64>) {
    let dir = std::env::temp_dir().join(format!("lc-ui-early-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..n {
        std::fs::write(dir.join(format!("IMG_{i:03}.jpg")), format!("photo {i}")).unwrap();
    }
    let folder = Folder { dir, drive: Arc::default() };
    let mut s = lightcraft_engine::Session::new();
    let drive = folder.drive.clone();
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        drive.read(p);
        Ok(lightcraft_engine::media::ProbeInfo {
            width: 60,
            height: 40,
            format: "JPEG".into(),
            file_size: std::fs::metadata(p).map_or(0, |m| m.len()),
            // (the file's real hash: restoring a deleted photo checks the file itself against it)
            content_hash: std::fs::read(p).ok().map(|bytes| lightcraft_preview::hash_bytes(&bytes).to_string()),
            ..Default::default()
        })
    }));
    let album = album.then(|| s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap());
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": folder.dir.to_string_lossy(), "album": album}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(waiting(&h), "a dialog is open while the folder is scanned: {:?}", h.app.ui.dialog);
    (h, folder, album)
}

fn waiting(h: &Headless) -> bool {
    matches!(h.app.ui.dialog, Some(Dialog::ImportScan { .. }))
}

#[test]
fn import_during_the_scan_brings_photos_in_while_the_rest_is_read() {
    let n = 80;
    let (mut h, folder, album) = scanning("arrive", n, true);
    let undo0 = h.app.session.undo.len();
    folder.drive.allow(3);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.import.is_some()), "the import runs at once");
    assert!(h.app.ui.dialog.is_none() && h.app.scan.is_none(), "the dialog and the scan's row are gone");
    // half the folder can be read: photos are in the library although the rest was not read yet
    folder.drive.allow(n / 2);
    assert!(h.step_until(T, |h| !h.app.session.catalog.is_empty()), "photos arrive meanwhile");
    assert!(h.app.import.is_some() && folder.drive.reads() < n, "the rest is still to be read");
    folder.drive.allow(usize::MAX);
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    assert_eq!(h.app.session.catalog.len(), n);
    assert_eq!(folder.drive.reads(), n, "no file was read twice");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    let album = h.app.session.catalog.album(lightcraft_catalog::AlbumId(album.unwrap())).unwrap();
    assert_eq!(album.photos.len(), n, "in the album whose menu it was chosen from");
    assert!(h.app.ui.dialog.is_none(), "no review opened");
}

#[test]
fn a_photo_in_recently_deleted_is_restored() {
    let (mut h, folder, _) = scanning("deleted", 4, false);
    // one of the folder's photos is in the library, deleted, while the folder is being scanned
    folder.drive.allow(usize::MAX);
    let gone = folder.dir.join("IMG_001.jpg").to_string_lossy().to_string();
    h.app.session.execute("library.import", &json!({"paths": [gone]})).unwrap();
    let id = h.app.session.catalog.photos().next().unwrap().id;
    h.app.session.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    assert!(h.app.session.catalog.photo(id).unwrap().deleted && waiting(&h), "deleted, with the dialog still open");

    crate::import::import_now(&mut h.app).unwrap();
    h.app.ui.dialog = None;
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    assert!(!h.app.session.catalog.photo(id).unwrap().deleted, "it was restored");
    assert_eq!(h.app.session.catalog.len(), 4, "not imported a second time beside the other three");
}

#[test]
fn import_pressed_as_the_scan_ends_still_imports() {
    let (mut h, folder, _) = scanning("ended", 5, false);
    folder.drive.allow(usize::MAX);
    // the worker is over, and no frame has collected what it found
    let t0 = std::time::Instant::now();
    while !crate::import::worker_ended(&h.app) && t0.elapsed() < T {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(crate::import::worker_ended(&h.app), "else this tests the other way in");
    crate::import::import_now(&mut h.app).unwrap();
    h.app.ui.dialog = None;
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    assert_eq!((h.app.session.catalog.len(), folder.drive.reads()), (5, 5));
}

#[test]
fn cancel_or_the_rows_x_ends_the_dialog_and_the_scan() {
    for by_row in [false, true] {
        let (mut h, folder, _) = scanning(if by_row { "x" } else { "cancel" }, 40, false);
        if by_row {
            let row = h.app.session.activity.list().into_iter().find(|t| t.kind == "scan").expect("the scan's row");
            h.app.session.activity.cancel(row.id).unwrap();
        } else {
            assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T)["ok"], true);
        }
        assert!(h.step_until(T, |h| h.app.scan.is_none() && h.app.ui.dialog.is_none()), "both end, by row: {by_row}");
        folder.drive.allow(usize::MAX);
        // the worker ends and hands its probes back; nothing opens for them
        assert!(h.step_until(T, |h| h.app.scans_stopping.is_empty()));
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.ui.dialog.is_none() && h.app.review_pending.is_none(), "no review opens later");
        assert!(folder.drive.reads() < 40, "the scan stopped");
        assert_eq!(h.app.session.catalog.len(), 0);
    }
}

/// A script replaces the scan's dialog and closes the replacement before the next frame: that is not Cancel, and the
/// scan goes on under its row.
#[test]
fn closing_a_dialog_that_took_its_place_does_not_stop_the_scan() {
    let (mut h, folder, _) = scanning("replaced", 4, false);
    let first = h.send("engine.execute", json!({"command": "app.settings"})).unwrap();
    let second = h.send("ui.dialog.cancel", json!({})).unwrap();
    h.step();
    h.step();
    assert_eq!(first.try_recv().unwrap()["ok"], true);
    assert_eq!(second.try_recv().unwrap()["ok"], true);
    assert!(h.app.ui.dialog.is_none() && h.app.scan.is_some(), "{:?}", h.app.ui.dialog);
    folder.drive.allow(usize::MAX);
    assert!(h.step_until(T, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "its review opens");
}

/// A read that fails part-way through an early Import: the summary says so, not only how many came in.
#[test]
fn an_import_that_fails_part_way_says_so() {
    // (more photos than are read at once, so the last is left for the import to read)
    let (mut h, folder, _) = scanning("broken", 40, false);
    let probe = h.app.session.media.file_probe.clone().unwrap();
    // (set before Import: the job takes the session's probe then)
    h.app.session.media.file_probe = Some(Arc::new(move |p: &str| {
        assert!(!p.ends_with("IMG_039.jpg"), "a read that fails the import");
        probe(p)
    }));
    crate::import::import_now(&mut h.app).unwrap();
    h.app.ui.dialog = None;
    folder.drive.allow(usize::MAX);
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    let toast = h.app.ui.toast.clone().expect("a word on how it ended").0;
    assert!(toast.contains("Stopped by an error"), "{toast}");
}

#[test]
fn who_waits_gets_the_review_with_the_album_chosen() {
    let (mut h, folder, album) = scanning("wait", 6, true);
    folder.drive.allow(usize::MAX);
    assert!(h.step_until(T, |h| !waiting(h) && h.app.ui.dialog.is_some()));
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no review: {:?}", h.app.ui.dialog) };
    assert_eq!((opts.selected_paths().len(), opts.album), (6, album));
    assert_eq!(h.app.session.catalog.len(), 0, "nothing is imported before the review is confirmed");
}

/// A camera's staging folder chosen by hand: nothing there can be added in place, so no Import is offered before the
/// review.
#[test]
fn a_camera_staging_folder_waits_for_the_review() {
    let dir = lightcraft_engine::camera_import::staging_dir(&format!("early-test-{}", std::process::id())).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("IMG_000.jpg"), "photo").unwrap();
    let folder = Folder { dir, drive: Arc::default() };
    // (the read is held, so the scan is still going when the dialog is looked at)
    let mut s = lightcraft_engine::Session::new();
    let drive = folder.drive.clone();
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        drive.read(p);
        Ok(lightcraft_engine::media::ProbeInfo { width: 60, height: 40, format: "JPEG".into(), ..Default::default() })
    }));
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": folder.dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.scan.is_some() && h.app.ui.dialog.is_none(), "{:?}", h.app.ui.dialog);
    folder.drive.allow(usize::MAX);
    assert!(h.step_until(T, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "its review opens");
}

/// The polite live region that says how far the scan is, with its node.
fn scan_status(h: &Headless) -> Option<(egui::accesskit::NodeId, String)> {
    h.view.accesskit.as_ref()?.nodes.iter().filter(|(_, n)| n.live() == Some(egui::accesskit::Live::Polite)).find_map(|(id, n)| {
        let text = n.value().or_else(|| n.label())?;
        text.starts_with("Scanning…").then(|| (*id, text.to_string()))
    })
}

/// The scan's count changes away from the focus, so a screen reader is told of it, on one node.
#[test]
fn the_scans_progress_is_announced() {
    let (mut h, folder, _) = scanning("announced", 40, false);
    h.view.ctx.enable_accesskit();
    assert!(h.step_until(T, |h| scan_status(h).is_some_and(|(_, text)| text.ends_with(" 0 / 40"))), "{:?}", scan_status(&h));
    let node = scan_status(&h).map(|(id, _)| id);
    folder.drive.allow(3);
    assert!(h.step_until(T, |h| scan_status(h).is_some_and(|(_, text)| text.ends_with(" 3 / 40"))), "{:?}", scan_status(&h));
    assert_eq!(scan_status(&h).map(|(id, _)| id), node, "the same live node");
}
