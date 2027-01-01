//! Synchronize Folder in the app (see `lightcraft_engine::sync`).
//!
//! Scenarios, in the words of someone whose folder changed outside LightCraft:
//!
//! * Right-click a folder in the sidebar's Folders section ▸ Synchronize Folder…: a dialog opens
//!   at once and scans the folder without holding up the app, then says how many photos are new,
//!   missing, or have metadata updates.
//! * Right-click a folder in the sidebar's Local section: Synchronize Folder… works when the
//!   folder holds library photos (or has a folder with some inside), and is grayed out when it
//!   holds none.
//! * Synchronize with the defaults imports the new photos and leaves missing ones alone.
//! * Ticking "Remove missing photos" also moves those to Recently Deleted.
//! * Cancel leaves the library as it was.
//! * A folder that has nothing to bring in only says so: the dialog has one Close and no
//!   choices, and closing it starts nothing.
//! * Synchronize hands the work to the background at once: the dialog closes, the app keeps
//!   answering, and the photos arrive over the next frames under a row in the activity stack, as one undo
//!   step.
//! * A synchronize that was stopped says "Stopped" only when work was left undone; a Cancel that
//!   came after the last piece was handed over says it finished like any other run.
//! * Synchronize doesn't wait for the scan: the choices and the button work while it runs, by keyboard too, and photos
//!   arrive while the rest of the folder is read, as one undo step. A choice keeps the focus when the scan ends.
//! * While the folder is listed (minutes, on a network share), the scan's row says how many
//!   folders and files it has listed, with a bar that moves on its own, not "0 of 64085"; then it
//!   counts the files and photos checked.
//! * An agent's `folder.scanChanges` or `folder.synchronize` doesn't hold up the window either: it is answered when
//!   the work is done, and stopping its row answers it with an error (issue #6688). One that was refused, or that
//!   another library cut short, is answered with an error too.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-sync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    /// The path as the folder tree writes it (forward slashes; widget ids carry it).
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().replace('\\', "/")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_png(path: &str, seed: u8) {
    let (w, h) = (24usize, 16usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9) as u8, (i / w * 13) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The app with `trip/a.png` and `trip/b.png` imported, then `c.png` added and `b.png` deleted
/// on disk behind its back.
fn changed_folder(dir: &Scratch) -> Headless {
    imported_folder(dir, || {
        write_png(&dir.path("trip/c.png"), 3);
        std::fs::remove_file(dir.path("trip/b.png")).unwrap();
    })
}

/// The app with `trip/a.png` and `trip/b.png` imported, and `then` done on disk after.
fn imported_folder(dir: &Scratch, then: impl FnOnce()) -> Headless {
    write_png(&dir.path("trip/a.png"), 1);
    write_png(&dir.path("trip/b.png"), 2);
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [dir.path("trip")]})).unwrap();
    then();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // The sidebar looks for the photos' files on a worker thread that `Headless::busy` does not count, and the
    // Missing Photos row it adds above Folders moves every row below it down when the answer lands. Wait for that
    // row, so a row's place read after this is still right when it is right-clicked (a loaded machine took longer
    // than the quiet frames `settle` waits for).
    assert!(h.step_until(T, Headless::file_checks_done));
    let gone = h.app.session.catalog.photos().any(|p| p.library_file().is_some_and(|f| !std::path::Path::new(f).exists()));
    if gone {
        assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(w, _)| w == "source:missing")), "the Missing Photos row is drawn");
        assert!(h.settle(SETTLE), "the sidebar did not settle after the Missing Photos row was drawn");
    }
    h
}

fn in_library(h: &Headless) -> Vec<String> {
    let mut v: Vec<String> = h.app.session.catalog.photos().filter(|p| p.in_library()).map(|p| p.file_name.clone()).collect();
    v.sort();
    v
}

/// Open the dialog from the folder's menu and wait for the scan.
fn open_and_scan(h: &mut Headless, folder: &str) {
    // the rows above it hold one folder each and open by themselves
    let row = format!("source:libfolder:{folder}");
    assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(w, _)| *w == row)), "no row {row}");
    let before = h.app.widgets.iter().find(|(w, _)| *w == row).map(|(_, r)| *r).unwrap_or_else(|| panic!("no row {row}"));
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:left_panel").map(|(_, r)| *r).expect("left panel");
    // Off-screen rows are registered too. Preserve the default layout when this row is already visible.
    let before_visible = before.intersect(panel);
    let before_drawn = h.app.widgets.iter().any(|(w, _)| *w == format!("label:libfolder:{folder}"));
    if !before_drawn || !before_visible.is_positive() || before_visible.height() < before.height() - 0.5 {
        crate::tests_panels::scroll_sidebar(h, panel.center().y - before.center().y);
    }
    let rect = h.app.widgets.iter().find(|(w, _)| *w == row).map(|(_, r)| *r).unwrap_or_else(|| panic!("no row {row}"));
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:left_panel").map(|(_, r)| *r).expect("left panel");
    let visible = rect.intersect(panel);
    let c = visible.center();
    let drawn = h.app.widgets.iter().any(|(w, _)| *w == format!("label:libfolder:{folder}"));
    let clips: Vec<_> = h.view.shapes.iter().filter(|s| s.shape.visual_bounding_rect().intersects(rect)).map(|s| s.clip_rect).collect();
    assert!(
        drawn && visible.is_positive() && visible.height() >= rect.height() - 0.5,
        "folder row must be drawn and vertically in view: before={before:?} row={rect:?} panel={panel:?} visible={visible:?} click={c:?} drawn={drawn} paint_clips={clips:?}"
    );
    let r = h.request("ui.click", json!({"x": c.x, "y": c.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "folderSynchronize"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { .. })), "the dialog opens at once");
    let scanned = h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(Dialog::SynchronizeFolder { counts: Some(_), .. })));
    assert!(scanned, "the scan finished: {:?}", h.app.ui.dialog);
}

/// Synchronize: the dialog closes and the work goes to the background at once (nothing has
/// changed yet when the confirm returns); then wait for it.
fn synchronize(h: &mut Headless) {
    let before = in_library(h);
    // the dialog's confirm itself, between frames: it only hands the work over
    let dlg = h.app.ui.dialog.take().expect("the dialog is open");
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
    assert!(r.is_ok(), "{r:?}");
    assert!(h.app.sync_run.is_some(), "the work runs in the background");
    assert_eq!(in_library(h), before, "nothing was done on the UI thread");
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "the work finishes");
}

/// Tick "Remove missing photos" and wait until the click has landed. A click is queued input:
/// on a loaded machine the dialog can still be settling into place when it arrives, so it is
/// clicked again (at the box's current place) until it lands.
fn tick_remove_missing(h: &mut Headless) {
    let ticked = |h: &Headless| matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { remove_missing: true, .. }));
    for _ in 0..5 {
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "syncRemoveMissing"}), T);
        assert_eq!(r["ok"], true, "{r}");
        if h.step_until(Duration::from_secs(3), ticked) {
            return;
        }
    }
    panic!("the box never ticked: {:?}", h.app.ui.dialog);
}

/// A folder with a photo gone from disk: the fixture returns once the Missing Photos row is drawn. The
/// row comes from the background checks of the files and moves every row below it down when it lands, so a
/// test that read a folder row's place before it, and right-clicked there after, hit the row above or below.
#[test]
fn a_folder_with_a_photo_gone_is_handed_over_with_the_missing_photos_row_drawn() {
    let dir = Scratch::new("missing-row");
    let h = changed_folder(&dir);
    assert!(h.app.widgets.iter().any(|(w, _)| w == "source:missing"), "the Missing Photos row is not drawn yet");
}

fn counts(h: &Headless) -> crate::state::SyncCounts {
    match &h.app.ui.dialog {
        Some(Dialog::SynchronizeFolder { counts: Some(c), .. }) => c.clone(),
        d => panic!("no scanned dialog: {d:?}"),
    }
}

#[test]
fn the_dialog_keeps_its_changed_paths_when_automation_rescans_the_same_folder() {
    let dir = Scratch::new("changed-paths");
    let (a, b) = (dir.path("trip/a.png"), dir.path("trip/b.png"));
    let mut h = imported_folder(&dir, || std::fs::write(&a, b"replacement A").unwrap());
    open_and_scan(&mut h, &dir.path("trip"));
    write_png(&a, 1);
    std::fs::write(&b, b"replacement B").unwrap();
    let later = h.app.session.execute("folder.scanChanges", &json!({"path":dir.path("trip")})).unwrap();
    assert_eq!(std::path::Path::new(later["changed"][0]["path"].as_str().unwrap()), std::path::Path::new(&b));
    h.step();
    let text = h.painted_text();
    let displays = |path: &str| text.iter().any(|label| std::path::Path::new(label) == std::path::Path::new(path));
    assert!(displays(&a) && !displays(&b), "{text:?}");
}

#[test]
fn switching_to_fast_sync_rescans_and_remembers_the_choice() {
    use lightcraft_engine::sync::SyncMode;
    let dir = Scratch::new("fast-mode");
    let folder = dir.path("trip");
    let mut h = changed_folder(&dir);
    h.view.ctx.enable_accesskit();
    std::fs::write(dir.path("trip/a.png"), b"replacement").unwrap();
    std::fs::write(dir.path("trip/a.xmp"), b"contents not needed").unwrap();
    open_and_scan(&mut h, &folder);
    h.settle(SETTLE);
    assert_eq!(counts(&h).changed, 1);
    assert!(h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.label().is_some_and(|s| s.starts_with("Scan mode"))));
    for (method, p) in [("ui.clickWidget", json!({"id":"combo:syncMode"})), ("ui.key", json!({"key":"End"})), ("ui.key", json!({"key":"Enter"}))] {
        let response = h.request(method, p, T);
        assert_eq!(response["ok"], true, "{response}");
    }
    assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog,Some(Dialog::SynchronizeFolder{counts:Some(c),..}) if c.mode==SyncMode::Fast)));
    let c = counts(&h);
    assert_eq!((c.changed, c.sidecars, c.missing, c.new), (0, 1, 1, 1));
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "syncReadMetadata"));
    synchronize(&mut h);
    assert_eq!(in_library(&h), ["a.png", "b.png", "c.png"]);
    open_and_scan(&mut h, &folder);
    assert_eq!(counts(&h).mode, SyncMode::Fast);
}

#[test]
fn the_dialog_says_what_changed_in_the_folder() {
    let dir = Scratch::new("counts");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    let c = counts(&h);
    assert_eq!((c.new, c.missing, c.metadata), (1, 1, 0), "{c:?}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"], "scanning changed nothing");
}

#[test]
fn synchronizing_with_the_defaults_imports_the_new_photos_only() {
    let dir = Scratch::new("defaults");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    synchronize(&mut h);
    assert_eq!(in_library(&h), vec!["a.png", "b.png", "c.png"], "c came in; the missing b stays");
}

#[test]
fn ticking_remove_missing_also_removes_the_missing_photos() {
    let dir = Scratch::new("remove");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    tick_remove_missing(&mut h);
    synchronize(&mut h);
    assert_eq!(in_library(&h), vec!["a.png", "c.png"], "b went to Recently Deleted");
    let r = h.request("engine.execute", json!({"command": "edit.undo", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"], "one undo step");
}

#[test]
fn cancel_leaves_the_library_as_it_was() {
    let dir = Scratch::new("cancel");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    h.request("ui.key", json!({"key": "escape"}), T);
    h.step();
    h.step();
    assert!(h.app.ui.dialog.is_none());
    assert_eq!(in_library(&h), vec!["a.png", "b.png"]);
    assert!(h.app.sync_changes.is_none(), "the scan is let go");
}

fn shown(h: &Headless, widget: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == widget)
}

#[test]
fn a_folder_with_nothing_to_bring_in_is_only_reported() {
    let dir = Scratch::new("uptodate");
    let mut h = imported_folder(&dir, || {});
    open_and_scan(&mut h, &dir.path("trip"));
    h.step();
    assert!(shown(&h, "button:dialogOk"), "one button, to close it");
    for gone in ["button:dialogCancel", "syncImportNew", "syncRelinkMoved", "syncRemoveMissing", "syncReadMetadata"] {
        assert!(!shown(&h, gone), "nothing to choose: {gone}");
    }
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.ui.dialog.is_none()), "the button closes it");
    assert!(h.app.sync_run.is_none() && h.app.session.activity.list().is_empty(), "and starts nothing");
    assert!(h.app.sync_changes.is_none(), "the scan is let go");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"]);
}

#[test]
fn confirming_a_folder_with_nothing_to_bring_in_starts_nothing() {
    let dir = Scratch::new("uptodate-agent");
    let mut h = imported_folder(&dir, || {});
    open_and_scan(&mut h, &dir.path("trip"));
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["upToDate"], true, "{r}");
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.sync_run.is_none() && h.app.session.activity.list().is_empty(), "no job that does nothing");
    h.step();
    assert!(h.app.sync_changes.is_none(), "the scan is let go");
}

#[test]
fn an_agents_scan_is_kept_between_frames() {
    let dir = Scratch::new("agent");
    let mut h = changed_folder(&dir);
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": {"path": dir.path("trip")}}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.session.folder_changes.is_some(), "the app doesn't drop a scan it didn't make");
}

#[test]
fn a_scan_gone_stale_in_the_dialog_is_made_again_in_the_background() {
    let dir = Scratch::new("restale");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    tick_remove_missing(&mut h);
    // a photo of the folder changes while the dialog is open
    let a = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    let r = h.request("engine.execute", json!({"command": "photo.rate", "params": {"ids": [a.0], "rating": 3}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "not done on a stale scan: {r}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"]);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { .. })), "the dialog stays open");
    let rescanned = h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(Dialog::SynchronizeFolder { counts: Some(_), .. })));
    assert!(rescanned, "and scans again");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { remove_missing: true, .. })), "keeping what was ticked");
    synchronize(&mut h);
    assert_eq!(in_library(&h), vec!["a.png", "c.png"], "c came in, the missing b went");
}

/// Scan the changed folder and confirm the synchronize with its worker held where it reads the new
/// file (it grew after the scan, so the work reads it again): the worker can't get past that until
/// the returned gate is opened, so a Cancel made first is always seen before the file is done.
/// (The gate gives up after 30 s so a failing test can't hang.)
fn confirm_with_worker_held_at_its_file(h: &mut Headless, dir: &Scratch) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    use std::sync::atomic::Ordering::Relaxed;
    open_and_scan(h, &dir.path("trip"));
    let mut file = std::fs::OpenOptions::new().append(true).open(dir.path("trip/c.png")).unwrap();
    std::io::Write::write_all(&mut file, b"\0").unwrap();
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held = gate.clone();
    h.app.session.media.file_probe = Some(std::sync::Arc::new(move |_: &str| {
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while !held.load(Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    let dlg = h.app.ui.dialog.take().expect("the dialog is open");
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_ok());
    gate
}

#[test]
fn a_cancelled_synchronize_says_it_was_stopped_and_stays_at_most_one_step() {
    let dir = Scratch::new("stop");
    let mut h = changed_folder(&dir);
    let steps = h.app.session.undo.len();
    let gate = confirm_with_worker_held_at_its_file(&mut h, &dir);
    // Cancel (what the row's ✕ does) while the worker is still reading the new file
    h.app.sync_run.as_mut().expect("running").cancel();
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Stopped") && !toast.contains("by an error"), "stopped by the Cancel, not by a crashed worker: {toast:?}");
    assert!(h.app.session.undo.len() <= steps + 1, "what was done by then is at most one step");
}

/// A synchronize whose worker did `counts` of its work and ended: what its toast says when the
/// row's ✕ was pressed first (`cancel`) or not.
fn toast_of_run_that_ended(h: &mut Headless, counts: (usize, usize), cancel: bool) -> String {
    let worker = crate::sync::ending_run(&mut h.app, "trip", counts);
    if cancel {
        let rows = h.app.session.activity.list();
        assert_eq!(rows.len(), 1, "{rows:?}");
        h.app.session.activity.cancel(rows[0].id).unwrap();
    }
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

#[test]
fn a_synchronize_stopped_with_work_left_says_it_was_stopped() {
    let dir = Scratch::new("stopped-left");
    let mut h = changed_folder(&dir);
    let toast = toast_of_run_that_ended(&mut h, (2, 3), true);
    assert!(toast.contains("Stopped"), "one piece of three was left: {toast:?}");
}

#[test]
fn a_cancel_after_the_last_piece_was_handed_over_says_it_finished() {
    let dir = Scratch::new("stopped-late");
    let mut h = changed_folder(&dir);
    let finished = toast_of_run_that_ended(&mut h, (3, 3), false);
    assert!(!finished.contains("Stopped"), "{finished:?}");
    let cancelled_late = toast_of_run_that_ended(&mut h, (3, 3), true);
    assert_eq!(cancelled_late, finished, "nothing was left undone: the same words as a run nobody cancelled");
}

#[test]
fn a_synchronize_and_an_import_never_run_at_once() {
    let dir = Scratch::new("exclusive");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    let dlg = h.app.ui.dialog.take().expect("the dialog is open");
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_ok());
    // dropping the same folder on the window while the run works would add its files twice
    let r = crate::import::start_paths(&mut h.app, vec![dir.path("trip")]);
    assert!(r.is_err(), "no import while synchronizing: {r:?}");
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()));
    // and the other way round: an import is running (no frame has run since it started)
    let r = crate::import::start_paths(&mut h.app, vec![dir.path("trip/a.png")]);
    assert!(r.is_ok(), "{r:?}");
    assert!(h.app.import.is_some());
    let d = Dialog::SynchronizeFolder {
        path: dir.path("trip"),
        name: "trip".into(),
        disk: false,
        counts: Some(crate::state::SyncCounts { new: 1, ..Default::default() }),
        import_new: true,
        relink_moved: true,
        remove_missing: false,
        read_metadata: false,
    };
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &d);
    assert!(r.is_err() && h.app.sync_run.is_none(), "no synchronize while importing: {r:?}");
}

#[test]
fn a_synchronize_shows_a_row_and_its_cross_stops_it() {
    let dir = Scratch::new("row");
    let mut h = changed_folder(&dir);
    let gate = confirm_with_worker_held_at_its_file(&mut h, &dir);
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].kind, rows[0].label.as_str()), ("sync", "Synchronizing folder"));
    assert!(rows[0].detail.ends_with("trip"), "the folder as the dialog named it: {:?}", rows[0].detail);
    assert!(rows[0].cancellable);
    // the row's ✕ (as `activity.cancel`) while the worker is still reading the new file: what was done stays, and the end says it was stopped
    h.app.session.activity.cancel(rows[0].id).unwrap();
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Stopped") && !toast.contains("by an error"), "stopped by the Cancel, not by a crashed worker: {toast:?}");
    assert!(h.app.session.activity.list().is_empty(), "the row goes with the run");
}

#[test]
fn the_folders_scan_shows_a_row_and_its_cross_closes_the_dialog() {
    let dir = Scratch::new("scanrow");
    let mut h = changed_folder(&dir);
    // a scan that can't finish until the test lets it: reading the new file waits on a flag
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let g = gate.clone();
    h.app.session.media.file_probe = Some(std::sync::Arc::new(move |_: &str| {
        // bounded, so a test that fails before opening the gate doesn't leave the scan spinning
        let end = std::time::Instant::now() + Duration::from_secs(60);
        while !g.load(std::sync::atomic::Ordering::Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    crate::sync::open(&mut h.app, &dir.path("trip"), "trip", false).unwrap();
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].detail.as_str()), ("sync", "Looking for changes", "trip"));
    assert!(rows[0].cancellable);
    h.app.session.activity.cancel(rows[0].id).unwrap();
    h.step();
    assert!(h.app.sync.is_none(), "✕ stops the scan");
    assert!(h.app.ui.dialog.is_none(), "and closes its dialog: there is nothing to show");
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(h.app.session.activity.list().is_empty());
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "a stopped scan opens nothing later");
}

#[test]
fn the_dialog_shows_no_scan_of_a_library_that_was_closed() {
    let dir = Scratch::new("scan-other-library");
    let mut h = changed_folder(&dir);
    crate::sync::open(&mut h.app, &dir.path("trip"), "trip", false).unwrap();
    h.app.session.open_library(dir.0.join("Other"), false).unwrap();
    assert!(h.step_until(T, |h| h.app.sync.is_none()));
    assert!(h.app.ui.dialog.is_none(), "{:?}", h.app.ui.dialog);
}

/// Ask the changed folder's app for `command`, with every read of a photo held, and wait for the first of them: the
/// answer to come, and the gate that lets the reads go on. A read on this thread, which draws the window, fails at once.
fn ask_with_reads_held(h: &mut Headless, command: &str, params: serde_json::Value) -> (Receiver<serde_json::Value>, Arc<AtomicBool>) {
    let (gate, reading) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (held, reads, window) = (gate.clone(), reading.clone(), std::thread::current().id());
    h.app.session.media.file_probe = Some(Arc::new(move |_: &str| {
        assert_ne!(std::thread::current().id(), window, "a file is read on the window's thread");
        reads.store(true, Ordering::Relaxed);
        // (bounded, so a failing test can't hang)
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while !held.load(Ordering::Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    let answer = h.send("engine.execute", json!({"command": command, "params": params})).unwrap();
    // (work that isn't there yet could end, when it is cancelled, without a trace of it in the window)
    assert!(h.step_until(T, |_| reading.load(Ordering::Relaxed)), "{command}: no file is read");
    for _ in 0..3 {
        h.step();
    }
    assert!(answer.try_recv().is_err(), "{command}: answered when it is done, and the window goes on until then");
    (answer, gate)
}

fn answered(h: &mut Headless, answer: &Receiver<serde_json::Value>) -> serde_json::Value {
    let t0 = std::time::Instant::now();
    loop {
        h.step();
        if let Ok(v) = answer.try_recv() {
            return v;
        }
        assert!(t0.elapsed() < crate::headless::test_wait(T), "never answered");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn an_agents_scan_and_synchronize_leave_the_window_going() {
    let dir = Scratch::new("agent-worker");
    let mut h = changed_folder(&dir);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.scanChanges", json!({"path": dir.path("trip")}));
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().any(|r| r.total > 0)), "its row says how much there is to check");
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!((r["result"]["new"].as_array().map(Vec::len), r["result"]["missing"].as_array().map(Vec::len)), (Some(1), Some(1)), "{r}");
    // a change to the folder's photos since: the synchronize scans again before it acts
    let a = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    h.app.run("photo.rate", json!({"ids": [a.0], "rating": 3})).unwrap();
    let steps = h.app.session.undo.len();
    write_png(&dir.path("trip/d.png"), 4);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip"), "removeMissing": true}));
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!((&r["result"]["imported"], &r["result"]["removed"]), (&json!(2), &json!(1)), "{r}");
    assert_eq!(in_library(&h), vec!["a.png", "c.png", "d.png"]);
    assert_eq!(h.app.session.undo.len(), steps + 1, "one undo step");
    let journal = h.app.session.execute("journal.list", &json!({"limit": 1})).unwrap();
    assert_eq!(journal, json!([{"command": "folder.synchronize", "params": {"path": dir.path("trip"), "removeMissing": true}}]));
}

/// A synchronize right after a scan does what the scan found, not what came since.
#[test]
fn an_agents_synchronize_acts_on_its_scan() {
    let dir = Scratch::new("agent-known");
    let mut h = changed_folder(&dir);
    let ask = |h: &mut Headless, command: &str| h.request("engine.execute", json!({"command": command, "params": {"path": dir.path("trip")}}), T);
    let r = ask(&mut h, "folder.scanChanges");
    assert_eq!(r["ok"], true, "{r}");
    write_png(&dir.path("trip/d.png"), 4);
    let r = ask(&mut h, "folder.synchronize");
    assert_eq!(r["result"]["imported"], 1, "{r}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png", "c.png"], "d came after the scan");
}

/// The window goes on while an agent's synchronize scans: a photo rated meanwhile doesn't make it fail, the folder is
/// scanned again. The rating stays, whatever the photo's sidecar says, and so does a scan another agent made for itself.
#[test]
fn an_agents_synchronize_scans_again_when_a_photo_changed_meanwhile() {
    let dir = Scratch::new("agent-again");
    let mut h = changed_folder(&dir);
    h.app.run("library.xmpPreferences", json!({"autoWrite": false})).unwrap();
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(dir.path("trip/a.xmp"), xmp).unwrap();
    let saved = std::time::SystemTime::now() + Duration::from_secs(60);
    std::fs::File::options().write(true).open(dir.path("trip/a.xmp")).unwrap().set_modified(saved).unwrap();
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip"), "readMetadata": true}));
    let a = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    h.app.run("photo.rate", json!({"ids": [a.0], "rating": 3})).unwrap();
    let read = |_: &str| Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() });
    h.app.session.media.file_probe = Some(Arc::new(read));
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": {"path": dir.path("trip")}}), T);
    assert_eq!(r["result"]["metadata"].as_array().map(Vec::len), Some(1), "{r}");
    write_png(&dir.path("trip/d.png"), 4);
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!(r["result"]["imported"], 2, "by a scan of its own: {r}");
    assert!(h.app.session.folder_changes.is_some(), "the other agent's is still there");
    assert_eq!(h.app.session.catalog.photo(a).unwrap().rating, 3);
    assert_eq!((&r["result"]["read"], r["result"]["failed"].as_array().map(Vec::len)), (&json!(0), Some(1)), "{r}");
}

/// Callers that gave up leave their scans behind.
#[test]
fn an_agents_scans_do_not_pile_up() {
    let dir = Scratch::new("agent-pile");
    let mut h = changed_folder(&dir);
    let params = json!({"path": dir.path("trip")});
    let (first, gate) = ask_with_reads_held(&mut h, "folder.scanChanges", params.clone());
    let ask = json!({"command": "folder.scanChanges", "params": params});
    let mut asked = vec![first];
    let refused = loop {
        let answer = h.send("engine.execute", ask.clone()).unwrap();
        for _ in 0..3 {
            h.step();
        }
        match answer.try_recv() {
            Ok(r) => break r,
            Err(_) => asked.push(answer),
        }
        assert!(asked.len() < 50, "no end to them");
    };
    assert!(refused["error"].to_string().contains("being scanned already"), "{refused}");
    gate.store(true, Ordering::Relaxed);
    for answer in &asked {
        answered(&mut h, answer);
    }
    let r = h.request("engine.execute", ask, T);
    assert_eq!(r["ok"], true, "one can be asked for again: {r}");
}

#[test]
fn an_agents_synchronize_stopped_in_the_activity_stack_is_answered_with_an_error() {
    let dir = Scratch::new("agent-stop");
    let mut h = changed_folder(&dir);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip"), "removeMissing": true}));
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    h.app.session.activity.cancel(rows[0].id).unwrap();
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"], "nothing was brought in or removed");
}

#[test]
fn an_agents_folder_command_that_names_an_ended_interaction_starts_nothing() {
    let dir = Scratch::new("agent-interaction");
    let mut h = changed_folder(&dir);
    for command in ["folder.scanChanges", "folder.synchronize"] {
        let r = h.request("engine.execute", json!({"command": command, "params": {"path": dir.path("trip"), "interaction": 99}}), T);
        assert!(r["ok"] == false && r["error"].to_string().contains("interaction"), "{command}: {r}");
    }
    assert!(h.app.session.folder_changes.is_none());
    assert_eq!(in_library(&h), vec!["a.png", "b.png"]);
}

#[test]
fn closing_the_dialog_keeps_the_scan_an_agent_made_meanwhile() {
    let dir = Scratch::new("agent-owns");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": {"path": dir.path("trip")}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.dialog = None;
    h.step();
    h.step();
    assert!(h.app.session.folder_changes.is_some(), "the agent's scan is still there for its folder.synchronize");
}

/// What the person sees is what they get, whatever an agent found in the folder since.
#[test]
fn the_dialog_does_what_it_shows_after_an_agent_scanned_the_folder_again() {
    let dir = Scratch::new("agent-dialog");
    let mut h = changed_folder(&dir);
    open_and_scan(&mut h, &dir.path("trip"));
    write_png(&dir.path("trip/d.png"), 4);
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": {"path": dir.path("trip")}}), T);
    assert_eq!(r["result"]["new"].as_array().map(Vec::len), Some(2), "{r}");
    synchronize(&mut h);
    assert_eq!(in_library(&h), vec!["a.png", "b.png", "c.png"], "the dialog showed one new photo");
}

/// Two scans of a folder overlap, and the one that began first ends last: the other one's changes stay the ones a
/// synchronize acts on.
#[test]
fn an_agents_older_scan_does_not_replace_a_newer_one() {
    let dir = Scratch::new("agent-overlap");
    let mut h = changed_folder(&dir);
    let params = json!({"path": dir.path("trip")});
    let (older, gate) = ask_with_reads_held(&mut h, "folder.scanChanges", params.clone());
    write_png(&dir.path("trip/d.png"), 4);
    let read = |_: &str| Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() });
    h.app.session.media.file_probe = Some(Arc::new(read));
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": params}), T);
    assert_eq!(r["result"]["new"].as_array().map(Vec::len), Some(2), "{r}");
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &older);
    assert!(r["ok"] == false && r["error"].to_string().contains("newer scan"), "{r}");
    let params = json!({"path": dir.path("trip"), "scanned": true});
    let r = h.request("engine.execute", json!({"command": "folder.synchronize", "params": params}), T);
    assert_eq!(r["result"]["imported"], 2, "{r}");
}

/// A synchronize that has to wait for its scan can be refused after it. Nobody was shown what that scan found, so a
/// later `scanned: true` must not act on it.
#[test]
fn an_agents_refused_synchronize_leaves_no_scan_to_confirm() {
    let dir = Scratch::new("agent-refused");
    let mut h = changed_folder(&dir);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip"), "removeMissing": true}));
    let other = crate::sync::stall_run(&mut h.app, "other");
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!(r["ok"], false, "another one started meanwhile: {r}");
    h.app.sync_run = None;
    drop(other);
    let params = json!({"path": dir.path("trip"), "removeMissing": true, "scanned": true});
    let r = h.request("engine.execute", json!({"command": "folder.synchronize", "params": params}), T);
    assert_eq!(r["ok"], false, "no scan was shown to anyone: {r}");
    assert_eq!(in_library(&h), vec!["a.png", "b.png"], "nothing was brought in or removed");
}

/// Settings of a sidecar that the photo can't take are told in the window, next to the count that calls it read.
#[test]
fn a_synchronize_says_what_the_sidecars_held_that_was_left_out() {
    use lightcraft_engine::import::{ImportWarning, ImportWarningCode};
    let dir = Scratch::new("warnings");
    let mut h = imported_folder(&dir, || {});
    let photo = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().clone();
    let path = photo.library_file().unwrap().to_string();
    let left_out =
        ImportWarning { path: path.clone(), code: ImportWarningCode::UnmappedXmp, profile: None, mode: None, fields: vec!["CropAngle".into()] };
    let read = lightcraft_engine::sidecar::SidecarData { rating: Some(3), warnings: vec![left_out], ..Default::default() };
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(lightcraft_engine::sync::SyncStep::Sidecars(vec![(photo.id, path, None, Ok(read))])).unwrap();
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Metadata read 1"), "{toast:?}");
    assert!(toast.contains("CropAngle") && toast.contains("a.png"), "{toast:?}");
}

/// An app whose library's catalog can be unplugged, holding one photo `a.png` (its id and path with it).
fn app_with_unpluggable_library(dir: &Scratch) -> (Headless, super::quit_unsaved::Unplugged, lightcraft_catalog::PhotoId, String) {
    use lightcraft_catalog::{Op, Photo, Source};
    let store = super::quit_unsaved::Unplugged::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: dir.0.join("lib"),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let path = dir.path("trip/a.png");
    let id = session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: path.clone() }, "a.png", "PNG", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let h = Headless::new(app, [1400.0, 900.0], 1.0);
    assert!(h.app.session.unsaved().is_none());
    (h, store, id, path)
}

/// What a worker hands over for `a.png`: a rating, and a setting of its sidecar that was left out.
fn sidecar_step(id: lightcraft_catalog::PhotoId, path: &str) -> lightcraft_engine::sync::SyncStep {
    use lightcraft_engine::import::{ImportWarning, ImportWarningCode};
    let left_out =
        ImportWarning { path: path.to_string(), code: ImportWarningCode::UnmappedXmp, profile: None, mode: None, fields: vec!["CropAngle".into()] };
    let read = lightcraft_engine::sidecar::SidecarData { rating: Some(3), warnings: vec![left_out], ..Default::default() };
    lightcraft_engine::sync::SyncStep::Sidecars(vec![(id, path.to_string(), None, Ok(read))])
}

fn toast_text(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// The first change of a run that can't be saved is the last one: the window's notice of the failing save, which runs
/// later in the same frame, leaves the message with the warnings up, and keeps what it said of them once saving works.
#[test]
fn a_synchronize_whose_last_batch_is_not_saved_keeps_the_sidecar_warnings_in_its_message() {
    let dir = Scratch::new("warnings-not-saved");
    let (mut h, store, id, path) = app_with_unpluggable_library(&dir);
    store.unplug();
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(sidecar_step(id, &path)).unwrap();
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    // (`step_until` ran the frame that ended the run to its end: its `save_status` had its say)
    assert!(h.app.session.unsaved().is_some());
    let toast = toast_text(&h);
    assert!(toast.contains("Not saved") && toast.contains("drive unplugged"), "{toast:?}");
    assert!(toast.contains("Metadata read 1") && toast.contains("CropAngle") && toast.contains("a.png"), "{toast:?}");
    assert!(!toast.contains("1 change saved in memory"), "the window's own notice of the save did not replace it: {toast:?}");
    // once saving works again, the message goes on with what is not about saving
    store.plug();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_none()), "saving works again");
    h.step(); // (the window's notice of it comes in the frame after the save)
    let toast = toast_text(&h);
    assert!(toast.contains("Metadata read 1") && toast.contains("CropAngle"), "{toast:?}");
    assert!(!toast.contains("Not saved") && !toast.contains("Library saved"), "{toast:?}");
}

/// A batch could not be saved while the run went on, and saving works again `frames_after` frames before the run ends:
/// the message says what the run did and left out, not that it was not saved.
fn the_toast_of_a_run_saved_again_before_its_end(tag: &str, frames_after: usize) -> String {
    let dir = Scratch::new(tag);
    let (mut h, store, id, path) = app_with_unpluggable_library(&dir);
    store.unplug();
    // the run is still going when the first batch fails to save: the window's notice of it comes
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(sidecar_step(id, &path)).unwrap();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_some() && h.app.ui.unsaved_seen), "the save failed");
    assert!(h.app.sync_run.is_some(), "the run goes on");
    store.plug();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_none()), "saving works again");
    // (the window's notice of it, "Library saved", comes in the frame after the save)
    for _ in 0..frames_after {
        h.step();
    }
    assert!(h.app.sync_run.is_some(), "the run goes on");
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    h.step();
    h.step();
    toast_text(&h)
}

#[test]
fn a_synchronize_saved_again_by_its_end_does_not_say_it_was_not_saved() {
    for (tag, frames_after) in [("warnings-saved-again", 0), ("warnings-saved-again-later", 4)] {
        let toast = the_toast_of_a_run_saved_again_before_its_end(tag, frames_after);
        assert!(toast.contains("Metadata read 1") && toast.contains("CropAngle"), "{frames_after} frames: {toast:?}");
        assert!(!toast.contains("Not saved") && !toast.contains("Library saved"), "{frames_after} frames: {toast:?}");
    }
}

/// The log's own thread takes the last records and says only after the run's message came up that it can't write them:
/// the message takes that in and keeps the warnings, also once saving works again.
#[test]
fn a_save_that_fails_after_a_synchronize_ended_leaves_its_warnings_up() {
    let dir = Scratch::new("warnings-late-failure");
    let (mut h, store, id, path) = app_with_unpluggable_library(&dir);
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(sidecar_step(id, &path)).unwrap();
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    assert!(h.app.session.unsaved().is_none(), "saved so far");
    let warned = |toast: &str| toast.contains("Metadata read 1") && toast.contains("CropAngle") && toast.contains("a.png");
    store.unplug_with_records_held();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_some() && h.app.ui.unsaved_seen), "the save failed");
    let toast = toast_text(&h);
    assert!(warned(&toast) && toast.contains("not written to disk") && toast.contains("drive unplugged"), "{toast:?}");
    store.plug();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_none() && !h.app.ui.unsaved_seen), "saving works again");
    let toast = toast_text(&h);
    assert!(warned(&toast) && !toast.contains("not written to disk") && !toast.contains("Library saved"), "{toast:?}");
}

/// The log's own thread fails to write while the run goes on, and the window's notice of it is up already: the run's
/// message, which takes its place, says so too.
#[test]
fn a_synchronize_that_ends_while_a_save_fails_says_so() {
    let dir = Scratch::new("ends-while-failing");
    let (mut h, store, id, path) = app_with_unpluggable_library(&dir);
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(sidecar_step(id, &path)).unwrap();
    assert!(h.step_until(T, |h| h.app.session.catalog.photo(id).unwrap().rating == 3), "it is in the library");
    assert!(h.app.session.unsaved().is_none(), "saved so far");
    store.unplug_with_records_held();
    assert!(h.step_until(T, |h| h.app.ui.unsaved_seen), "the window's notice came");
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    assert!(h.app.session.unsaved().is_some(), "still not saved");
    let toast = toast_text(&h);
    assert!(toast.contains("Not saved") && toast.contains("drive unplugged") && toast.contains("CropAngle"), "{toast:?}");
}

/// A settings file that can't be written is not a photo that wasn't saved: the window told of it when it came up, and the
/// run's message, with all its photos on disk, has the counts and the warnings without "Not saved".
#[test]
fn a_synchronize_does_not_say_not_saved_when_only_a_settings_file_cannot_be_written() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = Scratch::new("settings-not-saved");
    let files = super::quit_unsaved::Unplugged::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: dir.0.join("lib"),
        catalog: Box::new(lightcraft_catalog::MemStore::new()),
        files: Box::new(files.clone()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let path = dir.path("trip/a.png");
    let id = session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: path.clone() }, "a.png", "PNG", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    // presets.json can't be written: unsaved, and the window says so once
    files.unplug();
    h.app.run("library.select", json!({"ids": [id], "active": id})).unwrap();
    h.app.run("preset.create", json!({"name": "Mine"})).unwrap();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_some() && h.app.ui.unsaved_seen), "the window's notice came");
    assert!(h.app.session.unsaved_catalog().is_none(), "the catalog is saved");
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    worker.send(sidecar_step(id, &path)).unwrap();
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it ends");
    assert!(h.app.session.unsaved().is_some(), "the preset is still not saved");
    let toast = toast_text(&h);
    assert!(toast.contains("Metadata read 1") && toast.contains("CropAngle") && toast.contains("a.png"), "{toast:?}");
    assert!(!toast.contains("Not saved"), "{toast:?}");
}

/// An agent is answered once, so a save that failed on the way stays in its answer: the retry may not be on disk yet.
#[test]
fn an_agents_synchronize_tells_of_a_failed_save_that_was_retried() {
    let dir = Scratch::new("agent-retried");
    let (mut h, store, id, path) = app_with_unpluggable_library(&dir);
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 1));
    let (reply, answer) = std::sync::mpsc::channel();
    crate::sync::answer_when_done(&mut h.app, crate::sync::Asked { params: json!({}), reply });
    store.unplug();
    worker.send(sidecar_step(id, &path)).unwrap();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_some()), "the save failed");
    store.plug();
    assert!(h.step_until(T, |h| h.app.session.unsaved().is_none()), "it was retried");
    drop(worker);
    let r = answered(&mut h, &answer);
    assert!(r["ok"] == false && r["error"].to_string().contains("drive unplugged"), "{r}");
}

/// A step that ended in an error of its own is no failed save: the run says so although nothing is left unsaved.
#[test]
fn a_synchronize_whose_commit_failed_never_reports_success() {
    let dir = Scratch::new("commit-failed");
    let (mut h, _, id, path) = app_with_unpluggable_library(&dir);
    let failure = lightcraft_engine::EngineError::Other("the batch broke".into());
    let r = answer_to_run(&mut h, |app| crate::sync::step_ended_in(app, &failure), sidecar_step(id, &path));
    assert!(h.app.session.unsaved().is_none(), "nothing is left unsaved");
    assert!(r["ok"] == false && r["error"].to_string().contains("the batch broke"), "{r}");
    let toast = toast_text(&h);
    assert!(toast.contains("the batch broke") && toast.contains("CropAngle"), "{toast:?}");
}

/// The answer an agent gets for a run whose worker hands over `step` and ends with one of two pieces of work done, with
/// `before` done to the app first.
fn answer_to_run(h: &mut Headless, before: impl FnOnce(&mut LightcraftApp), step: lightcraft_engine::sync::SyncStep) -> serde_json::Value {
    let worker = crate::sync::ending_run(&mut h.app, "trip", (1, 2));
    let (reply, answer) = std::sync::mpsc::channel();
    crate::sync::answer_when_done(&mut h.app, crate::sync::Asked { params: json!({}), reply });
    before(&mut h.app);
    worker.send(step).unwrap();
    drop(worker);
    answered(h, &answer)
}

#[test]
fn an_agents_synchronize_stopped_at_work_says_what_it_did_until_then() {
    let dir = Scratch::new("agent-stop-run");
    let mut h = changed_folder(&dir);
    let b = h.app.session.catalog.photos().find(|p| p.file_name == "b.png").unwrap();
    let gone = lightcraft_engine::sync::FolderPhoto { id: b.id.0, path: b.library_file().unwrap().to_string() };
    let stop = |app: &mut LightcraftApp| {
        let rows = app.session.activity.list();
        assert_eq!(rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Synchronizing folder"]);
        app.session.activity.cancel(rows[0].id).unwrap();
    };
    let r = answer_to_run(&mut h, stop, lightcraft_engine::sync::SyncStep::Remove(vec![gone]));
    let why = r["error"].to_string();
    assert!(r["ok"] == false && why.contains("stopped") && why.contains("removed"), "{r}");
    assert_eq!(in_library(&h), vec!["a.png"], "what was handed over is done");
}

#[test]
fn an_agents_synchronize_cut_short_by_another_library_is_answered_with_an_error() {
    let dir = Scratch::new("agent-library");
    let mut h = changed_folder(&dir);
    let open = |app: &mut LightcraftApp| {
        app.session.open_library(dir.0.join("Other"), false).unwrap();
    };
    let r = answer_to_run(&mut h, open, lightcraft_engine::sync::SyncStep::Remove(Vec::new()));
    assert!(r["ok"] == false && r["error"].to_string().contains("library"), "{r}");
}

#[test]
fn an_agents_synchronize_says_how_many_photos_kept_their_own_profile() {
    use lightcraft_engine::sidecar::{DevelopPatch, SidecarData};
    let dir = Scratch::new("agent-kept");
    let mut h = imported_folder(&dir, || {});
    let profile = dir.path("s1.xmp");
    std::fs::write(&profile, super::kept_profile::made_for("Synthetic S1")).unwrap();
    let r = h.app.session.execute("profile.import", &json!({"paths": [profile]})).unwrap();
    // a photo of another camera than the profile's
    let other = lightcraft_meta::Metadata { make: Some("Testmaker".into()), model: Some("Synthetic X2".into()), ..Default::default() };
    let exif = lightcraft_meta::write_exif(&other);
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    let img = lightcraft_raster::Rgba8 { width: 24, height: 16, data: vec![[90, 90, 90, 255]; 24 * 16] };
    std::fs::write(dir.path("x2.png"), lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &meta).unwrap()).unwrap();
    h.app.session.execute("library.import", &json!({"paths": [dir.path("x2.png")]})).unwrap();
    let photo = h.app.session.catalog.photos().find(|p| p.file_name == "x2.png").unwrap().clone();
    let mut named = (*photo.develop).clone();
    named.profile.id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let read = SidecarData { rating: Some(3), develop: Some(DevelopPatch::Full(Box::new(named))), ..Default::default() };
    let step = lightcraft_engine::sync::SyncStep::Sidecars(vec![(photo.id, photo.library_file().unwrap().to_string(), None, Ok(read))]);
    let r = answer_to_run(&mut h, |_| (), step);
    assert_eq!((&r["result"]["read"], &r["result"]["keptOwnProfile"]), (&json!(1), &json!(1)), "{r}");
}

/// An import readies its files against the library as it was, and so does a synchronize: both at once would add the
/// same file twice.
#[test]
fn an_agents_import_is_refused_while_its_synchronize_runs() {
    let dir = Scratch::new("agent-import");
    let mut h = changed_folder(&dir);
    let r = h.request("engine.execute", json!({"command": "folder.scanChanges", "params": {"path": dir.path("trip")}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the file grew since the scan, so the run reads it again, and is held there
    let mut file = std::fs::OpenOptions::new().append(true).open(dir.path("trip/c.png")).unwrap();
    std::io::Write::write_all(&mut file, b"\0").unwrap();
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip")}));
    for (command, params) in [("library.import", json!({"paths": [dir.path("trip/c.png")]})), ("library.autoImportScan", json!({}))] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert!(r["ok"] == false && r["error"].to_string().contains("synchronized"), "{command}: {r}");
    }
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!(r["result"]["imported"], 1, "{r}");
    assert_eq!(in_library(&h), ["a.png", "b.png", "c.png"]);
}

#[test]
fn an_agents_synchronize_that_takes_a_mask_away_forgets_its_hidden_overlay() {
    use lightcraft_engine::sidecar::{DevelopPatch, SidecarData};
    let dir = Scratch::new("agent-overlay");
    let mut h = imported_folder(&dir, || {});
    let photo = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    h.app.session.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    h.app.session.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let with = h.app.session.catalog.photo(photo).unwrap().clone();
    h.app.ui.mask_overlay_hidden.push((photo, with.develop.masks[0].id));
    let read = SidecarData { develop: Some(DevelopPatch::Full(Default::default())), ..Default::default() };
    let step = lightcraft_engine::sync::SyncStep::Sidecars(vec![(photo, with.library_file().unwrap().to_string(), None, Ok(read))]);
    let r = answer_to_run(&mut h, |_| (), step);
    assert_eq!(r["result"]["read"], 1, "{r}");
    assert!(h.app.ui.mask_overlay_hidden.is_empty(), "the next new mask takes the id: it must not start hidden");
}

/// Nothing more is read of the folder of a library that was closed: the work stops then, not when it would have ended.
#[test]
fn opening_another_library_stops_an_agents_scan_and_synchronize() {
    for command in ["folder.scanChanges", "folder.synchronize"] {
        let dir = Scratch::new(&format!("agent-closed-{command}"));
        let mut h = changed_folder(&dir);
        let (answer, gate) = ask_with_reads_held(&mut h, command, json!({"path": dir.path("trip")}));
        h.app.session.open_library(dir.0.join("Other"), false).unwrap();
        h.step();
        h.step();
        let rows = h.app.session.activity.list();
        assert!(!rows.is_empty() && rows.iter().all(|r| r.cancelling), "{command}: {rows:?}");
        gate.store(true, Ordering::Relaxed);
        let r = answered(&mut h, &answer);
        assert!(r["ok"] == false && r["error"].to_string().contains("another library"), "{command}: {r}");
    }
}

/// An import of the watched folder's new files would have the synchronize refused once its scan is over.
#[test]
fn auto_import_waits_for_an_agents_scan() {
    let dir = Scratch::new("agent-auto");
    let mut h = changed_folder(&dir);
    write_png(&dir.path("watch/w.png"), 5);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.synchronize", json!({"path": dir.path("trip")}));
    h.app.session.import_defaults.auto_folder = Some(dir.path("watch"));
    // a listing of the watched folder is overdue
    h.app.ui.auto_import_at = f64::NEG_INFINITY;
    for _ in 0..5 {
        h.step();
        assert!(!h.app.tasks.is_running("Auto Import") && h.app.import.is_none());
    }
    gate.store(true, Ordering::Relaxed);
    let r = answered(&mut h, &answer);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| in_library(h).contains(&"w.png".to_string())), "and imports once that is over");
    h.app.session.import_defaults.auto_folder = None;
}

/// A read on a share that stopped answering can take minutes to return: what waits for the closed library's scan or
/// synchronize must not hold up the library that is open.
#[test]
fn work_of_a_closed_library_holds_up_nothing_in_the_open_one() {
    let dir = Scratch::new("closed-hung");
    let mut h = changed_folder(&dir);
    let (answer, gate) = ask_with_reads_held(&mut h, "folder.scanChanges", json!({"path": dir.path("trip")}));
    assert!(crate::sync::scanning_for_request(&h.app));
    h.app.session.open_library(dir.0.join("Other"), false).unwrap();
    assert!(!crate::sync::scanning_for_request(&h.app), "Auto Import does not wait for it");
    gate.store(true, Ordering::Relaxed);
    answered(&mut h, &answer);

    // a worker that hands over nothing more and does not end
    let _worker = crate::sync::ending_run(&mut h.app, "trip", (1, 2));
    h.app.session.open_library(dir.0.join("Third"), false).unwrap();
    h.step();
    assert!(h.app.sync_run.is_none() && h.app.session.activity.list().is_empty(), "the run is over at once");
}

/// A browse and a synchronize each ready their files against the library as it was: the browsed folder's new files join
/// once the synchronize is over, as an undo step of their own.
#[test]
fn a_folder_browsed_while_it_is_synchronized_joins_the_view_afterwards() {
    let dir = Scratch::new("browse-sync");
    let mut h = changed_folder(&dir);
    write_png(&dir.path("other/o.png"), 7);
    let worker = crate::sync::ending_run(&mut h.app, "trip", (0, 1));
    crate::import::browse(&mut h.app, &dir.path("other"), None).unwrap();
    assert!(h.step_until(T, |h| h.app.scan.is_none() && h.app.import.is_some()));
    for _ in 0..5 {
        h.step();
    }
    let known = |h: &Headless| h.app.session.catalog.photos().any(|p| p.file_name == "o.png");
    assert!(h.app.import.is_some() && !known(&h), "nothing is added while the synchronize runs");
    let undo = h.app.session.undo.len();
    h.app.session.execute("album.create", &json!({"name": "Meanwhile"})).unwrap();
    drop(worker);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none() && h.app.import.is_none()));
    assert!(known(&h), "and it joins once that is over");
    assert_eq!(h.app.session.undo.len(), undo + 2, "what was done meanwhile is not merged into the browse's step");
}

/// Right-click the Local row of `folder`, opening its menu.
fn open_local_menu(h: &mut Headless, folder: &str) {
    let row = format!("source:local:{folder}");
    assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(w, _)| *w == row)), "no row {row}");
    let rect = h.app.widgets.iter().find(|(w, _)| *w == row).map(|(_, r)| *r).unwrap();
    let c = rect.center();
    let r = h.request("ui.click", json!({"x": c.x, "y": c.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// Right-click the Local row of `folder` and click its Synchronize Folder… row (it is always
/// listed); whether its dialog opened.
fn local_menu_synchronizes(h: &mut Headless, folder: &str) -> bool {
    open_local_menu(h, folder);
    let r = h.request("ui.clickWidget", json!({"id": "folderSynchronize"}), T);
    assert_eq!(r["ok"], true, "the row is listed: {r}");
    h.step();
    matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { .. }))
}

#[test]
fn a_local_folder_with_library_photos_offers_synchronize() {
    let dir = Scratch::new("local-menu");
    let mut h = changed_folder(&dir);
    std::fs::create_dir_all(dir.path("empty")).unwrap();
    // Local writes paths the way the OS does
    let native = |f: &str| dir.0.join(f).to_string_lossy().to_string();
    for f in ["trip", "empty"] {
        let r = h.request("engine.execute", json!({"command": "local.addRoot", "params": {"path": native(f)}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.step();
    assert!(!local_menu_synchronizes(&mut h, &native("empty")), "no library photos in it: grayed out, nothing to synchronize");
    // close that menu, then open the other folder's
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(local_menu_synchronizes(&mut h, &native("trip")), "the folder holds library photos: the dialog opens at once");
    assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(Dialog::SynchronizeFolder { counts: Some(_), .. }))));
}

/// Photos moved to another folder outside LightCraft: right-click that folder in Local ▸ Find Missing Photos Here
/// relinks them to their files there, with no folder to choose.
#[test]
fn a_local_folders_menu_finds_the_missing_photos_moved_into_it() {
    let dir = Scratch::new("find-here");
    let mut h = imported_folder(&dir, || {
        std::fs::create_dir_all(dir.path("moved")).unwrap();
        for f in ["a.png", "b.png"] {
            std::fs::rename(dir.0.join("trip").join(f), dir.0.join("moved").join(f)).unwrap();
        }
    });
    let moved = dir.0.join("moved").to_string_lossy().to_string();
    let r = h.request("engine.execute", json!({"command": "local.addRoot", "params": {"path": moved}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    open_local_menu(&mut h, &moved);
    let r = h.request("ui.clickWidget", json!({"id": "folderFindMissingHere"}), T);
    assert_eq!(r["ok"], true, "the folder's menu offers it: {r}");
    assert!(h.step_until(T, |h| h.app.ui.last_find_missing.is_some()), "the search finished");
    let found = h.app.ui.last_find_missing.as_ref().map(|v| v["found"].as_array().map_or(0, Vec::len));
    assert_eq!(found, Some(2));
    let files: Vec<String> = h
        .app
        .session
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert!(files.iter().all(|f| std::path::Path::new(f).starts_with(&moved)), "every photo is relinked there: {files:?}");
}

/// The folder is looked for on the search's thread, not at the click: on a
/// share that doesn't answer, that look would freeze the window.
#[test]
fn find_missing_photos_here_looks_for_a_folder_that_is_gone_off_the_ui_thread() {
    let dir = Scratch::new("find-here-gone");
    let mut h = changed_folder(&dir);
    let gone = dir.0.join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    let path = gone.to_string_lossy().to_string();
    let r = h.request("engine.execute", json!({"command": "local.addRoot", "params": {"path": path}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    open_local_menu(&mut h, &path);
    std::fs::remove_dir(&gone).unwrap();
    let r = h.request("ui.clickWidget", json!({"id": "folderFindMissingHere"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.ui.last_find_missing_result.is_some()), "the click started no search");
    let r = h.app.ui.last_find_missing_result.clone();
    assert_eq!(r, Some(Err("This folder is not on disk".to_string())));
    let toast = h.app.ui.toast.as_ref().map(|(t, _, _)| t.clone());
    assert_eq!(toast.as_deref(), Some("This folder is not on disk"));
}

/// Gives a folder its permissions back when dropped, also when an assertion fails (a
/// folder left at mode 000 can't be removed).
#[cfg(unix)]
struct Unlock(std::path::PathBuf);

#[cfg(unix)]
impl Drop for Unlock {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// A search that couldn't see a subfolder says so with what it found.
#[cfg(unix)]
#[test]
fn find_missing_photos_says_when_part_of_the_folder_couldnt_be_searched() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("find-part-locked");
    let mut h = changed_folder(&dir);
    let locked = dir.0.join("elsewhere/locked");
    std::fs::create_dir_all(&locked).unwrap();
    let p = json!({"command": "file.findMissing", "params": {"folder": dir.path("elsewhere"), "wait": true}});
    let said = |h: &mut Headless| {
        let r = h.request("engine.execute", p.clone(), T);
        assert_eq!(r["ok"], true, "{r}");
        h.app.ui.toast.as_ref().map(|(t, _, _)| t.clone()).unwrap_or_default().contains("Part of the folder couldn't be searched")
    };
    assert!(!said(&mut h), "all of it was searched");
    let _unlock = Unlock(locked.clone());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        lightcraft_testkit::skip!(System, "a folder with no permissions can still be read (running as root)");
        return;
    }
    assert!(said(&mut h));
}

/// A look that fails without saying the folder is gone (here a parent folder it may not read, or the folder itself; a
/// share that timed out is the same) isn't "not on disk", nor a search that found nothing.
#[cfg(unix)]
#[test]
fn find_missing_photos_here_says_when_the_folder_couldnt_be_checked() {
    use std::os::unix::fs::PermissionsExt;
    for lock_parent in [true, false] {
        let dir = Scratch::new("find-here-locked");
        let mut h = changed_folder(&dir);
        let parent = dir.0.join("locked");
        let inside = parent.join("inside");
        std::fs::create_dir_all(&inside).unwrap();
        let path = inside.to_string_lossy().to_string();
        let r = h.request("engine.execute", json!({"command": "local.addRoot", "params": {"path": path}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        open_local_menu(&mut h, &path);
        let locked = if lock_parent { &parent } else { &inside };
        let _unlock = Unlock(locked.clone());
        std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&inside).is_ok() {
            // running as root (some CI containers): the mode bits don't stop it
            lightcraft_testkit::skip!(System, "a folder with no permissions can still be read (running as root)");
            return;
        }
        let r = h.request("ui.clickWidget", json!({"id": "folderFindMissingHere"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.step_until(T, |h| h.app.ui.last_find_missing_result.is_some()), "the click started no search");
        let toast = h.app.ui.toast.as_ref().map(|(t, _, _)| t.clone()).unwrap_or_default();
        assert!(toast.starts_with("This folder couldn't be checked:"), "{lock_parent}: {toast}");
    }
}

#[test]
fn while_the_folder_is_listed_its_row_says_what_was_listed_and_its_bar_moves_on_its_own() {
    use std::sync::atomic::Ordering::Relaxed;
    let p = lightcraft_engine::sync::SyncProgress::default();
    p.to_check.store(64085, Relaxed);
    p.folders_listed.store(312, Relaxed);
    p.files_listed.store(18402, Relaxed);
    let (done, total, detail) = crate::sync::scan_row(&p, "photos/Various");
    assert_eq!((done, total), (0, 0), "a bar that moves on its own, not 0 of 64085");
    assert_eq!(detail, "Listing folders — folders: 312, files: 18402 · photos/Various");
    // the listing is over: the files and photos checked, of how many
    p.listed.store(true, Relaxed);
    p.checked.store(10, Relaxed);
    assert_eq!(crate::sync::scan_row(&p, "photos/Various"), (10, 64085, "photos/Various".to_string()));
}

/// Opens the dialog for `trip`, which has gained `trip/new/00.png`… (`n` of them), on a drive that has answered only as
/// many reads as the returned number says (none so far).
fn dialog_of_a_slow_scan(dir: &Scratch, n: usize) -> (Headless, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let mut h = imported_folder(dir, || {
        for i in 0..n {
            write_png(&dir.path(&format!("trip/new/{i:02}.png")), 10 + u8::try_from(i).unwrap());
        }
        std::fs::remove_file(dir.path("trip/b.png")).unwrap();
    });
    let (answers, asked) = (std::sync::Arc::new(AtomicUsize::new(0)), AtomicUsize::new(0));
    let allowed = answers.clone();
    let probe = h.app.session.media.file_probe.clone().expect("files are read");
    h.app.session.media.file_probe = Some(std::sync::Arc::new(move |p: &str| {
        let nth = asked.fetch_add(1, Relaxed);
        // bounded, so a test that fails before it lets them go doesn't leave the scan waiting
        let end = std::time::Instant::now() + Duration::from_secs(60);
        while nth >= allowed.load(Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        probe(p)
    }));
    crate::sync::open(&mut h.app, &dir.path("trip"), "trip", false).unwrap();
    h.step();
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { counts: None, .. })), "the scan runs");
    (h, answers)
}

#[test]
fn synchronize_during_the_scan_brings_photos_in_while_the_rest_is_read() {
    let dir = Scratch::new("early");
    let n = 3 * lightcraft_engine::import::batch_size();
    let (mut h, answers) = dialog_of_a_slow_scan(&dir, n);
    let undo0 = h.app.session.undo.len();
    tick_remove_missing(&mut h);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.sync_run.is_some()), "it starts at once");
    assert!(h.app.ui.dialog.is_none() && h.app.sync.is_none());
    // all but the last few files can be read
    answers.store(n - 4, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| in_library(h).len() > 2), "photos arrive meanwhile");
    assert!(h.app.sync_run.is_some() && in_library(&h).len() < n, "the rest is still to be read");
    assert!(in_library(&h).contains(&"b.png".to_string()), "what is missing is not decided yet");
    answers.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()), "it finishes");
    let names = in_library(&h);
    assert!(names.len() == n + 1 && !names.contains(&"b.png".to_string()), "{names:?}");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
}

#[test]
fn a_synchronize_started_during_the_scan_and_stopped_says_so() {
    let dir = Scratch::new("early-stop");
    let n = 3 * lightcraft_engine::import::batch_size();
    let (mut h, answers) = dialog_of_a_slow_scan(&dir, n);
    let dlg = h.app.ui.dialog.take().unwrap();
    crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).unwrap();
    let row = h.app.session.activity.list().into_iter().find(|t| t.kind == "sync").expect("its row");
    h.app.session.activity.cancel(row.id).unwrap();
    answers.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.sync_run.is_none()));
    assert!(in_library(&h).len() < n, "the rest was left");
    let toast = h.app.ui.toast.clone().expect("a word on how it ended").0;
    assert!(toast.contains("Stopped"), "{toast}");
}

/// The scan's worker fails after the last frame looked at it, and Synchronize is pressed: the dialog must not stay
/// "Scanning…" with nothing scanning.
#[test]
fn synchronize_pressed_after_the_scan_failed_does_not_leave_the_dialog_scanning() {
    let dir = Scratch::new("early-failed");
    let mut h = imported_folder(&dir, || write_png(&dir.path("trip/new.png"), 10));
    h.app.session.media.file_probe = Some(std::sync::Arc::new(|_: &str| panic!("a read that fails the scan")));
    crate::sync::open(&mut h.app, &dir.path("trip"), "trip", false).unwrap();
    let end = std::time::Instant::now() + T;
    while !crate::sync::scan_worker_ended(&h.app) && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(crate::sync::scan_worker_ended(&h.app));
    let dlg = h.app.ui.dialog.clone().expect("the dialog");
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_err(), "it says the scan failed");
    // (it looked again, which fails again: that one is seen by a frame, which closes the dialog)
    assert!(h.step_until(T, |h| h.app.sync.is_none() && h.app.ui.dialog.is_none()), "{:?}", h.app.ui.dialog);
}

/// Reached with Tab while the folder is scanned, a choice is ticked with Space, and has the focus still when the scan
/// ends and the counts appear.
#[test]
fn a_choice_works_by_keyboard_during_the_scan_and_keeps_the_focus_when_it_ends() {
    let dir = Scratch::new("early-keys");
    let (mut h, answers) = dialog_of_a_slow_scan(&dir, 2);
    let focused = |h: &Headless| {
        let id = h.view.ctx.memory(|m| m.focused())?;
        let rect = h.view.ctx.read_response(id)?.rect;
        h.app.widgets.iter().find(|(_, r)| *r == rect).map(|(name, _)| name.clone())
    };
    let key = |h: &mut Headless, key: &str| {
        let r = h.request("ui.key", json!({"key": key}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
    };
    let mut reached = false;
    for _ in 0..12 {
        key(&mut h, "Tab");
        if focused(&h).as_deref() == Some("syncRemoveMissing") {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab reaches the choice; it has {:?}", focused(&h));
    key(&mut h, "Space");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { remove_missing: true, counts: None, .. })), "{:?}", h.app.ui.dialog);
    let box_ = h.view.ctx.memory(|m| m.focused());
    answers.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { counts: Some(_), .. }))));
    // (the dialog takes the counts' width first: the box is where it was last drawn only then)
    assert!(
        h.step_until(T, |h| focused(h).as_deref() == Some("syncRemoveMissing")),
        "the focus stays: it was on {box_:?}, is on {:?}",
        h.view.ctx.memory(|m| m.focused())
    );
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SynchronizeFolder { remove_missing: true, .. })), "and so does the choice");
}
