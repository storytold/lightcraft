//! Issue #345: the activity stack — one place, top-left, for every long-running task, with ✕ to cancel.

use std::time::Duration;

use lightcraft_engine::activity::{Cancel, TaskInfo, Unit};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::activity::{WIDTH, count_text};
use crate::{LightcraftApp, Services};

// generous: merges and renders run on worker threads that a busy machine (a full workspace test run) slows a lot
const T: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_secs(120);

/// Build a headless instance with the procedural demo library loaded.
fn demo() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // let the first renders finish: a render still running when the test binary exits can crash in the
    // GPU driver's teardown (the preview pool doesn't join its workers)
    h.settle(T);
    h
}

/// Tests that start their own activity tasks do not need a catalog or initial photo renders.
fn activity_only() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.step_until(T, |h| h.app.fonts_ready), "the activity fixture accepts input");
    h
}

/// Check whether a widget with the given identifier is registered.
fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Count the number of activity row widgets registered.
fn rows(h: &Headless) -> usize {
    h.app.widgets.iter().filter(|(w, _)| w.starts_with("activity:row:")).count()
}

/// Return the bounding rectangle of the registered widget with `id`.
fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

/// Rows show once their task is half a second old.
fn wait_visible(h: &mut Headless) {
    std::thread::sleep(Duration::from_millis(600));
    h.step();
    h.step();
}

/// Click a widget and let the synthetic events (move, press, release) play out.
fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    for _ in 0..4 {
        h.step();
    }
}

#[test]
fn task_transitions_wake_an_idle_window_but_progress_does_not() {
    let h = activity_only();
    let ctx = &h.view.ctx;
    let (wake, requests) = std::sync::mpsc::channel();
    ctx.set_request_repaint_callback(move |info| {
        if info.viewport_id == egui::ViewportId::ROOT && info.delay.is_zero() {
            let _ = wake.send(());
        }
    });
    let settle = || {
        for _ in 0..3 {
            let _ = ctx.run_logic(&egui::RawInput::default(), |_| {});
        }
        requests.try_iter().for_each(drop);
    };
    settle();
    let task = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    assert!(requests.try_recv().is_ok(), "start");
    settle();
    task.progress(1, 10);
    task.detail("first file");
    assert!(requests.try_recv().is_err(), "counts and details wait for the next progress frame");
    h.app.session.activity.cancel(task.id()).unwrap();
    assert!(requests.try_recv().is_ok(), "cancel");
    settle();
    std::thread::spawn(move || drop(task)).join().unwrap();
    assert!(requests.try_recv().is_ok(), "the worker finished");
}

#[test]
fn an_unknown_total_does_not_speed_up_the_activity_stack() {
    let mut h = activity_only();
    let task = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let ctx = h.view.ctx.clone();
    let mut time = h.time();
    let mut delay = |app: &mut LightcraftApp| {
        let mut after = Duration::ZERO;
        // Let the area settle before looking at what it schedules.
        for _ in 0..5 {
            time += 1.0;
            let raw = egui::RawInput { time: Some(time), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| crate::panels::activity::show(app, ui.ctx()));
            out.textures_delta.clear();
            after = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        }
        after
    };
    let sweeping = delay(&mut h.app);
    task.progress(1, 5);
    let counted = delay(&mut h.app);
    assert!(!counted.is_zero() && counted < Duration::MAX, "progress asks for a future frame");
    assert!(sweeping >= counted, "the sweeping bar woke the window earlier: {sweeping:?} vs {counted:?}");
}

#[test]
fn rows_appear_after_half_a_second_and_cancel_by_click() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    g.progress(2, 5);
    h.step();
    // a frame on a loaded machine can outlast the half second: only judge a task still young after it
    if h.app.session.activity.list()[0].age_ms < crate::panels::activity::SHOW_AFTER_MS {
        assert!(!has(&h, &format!("activity:row:{}", g.id())), "not before 0.5 s");
    }
    wait_visible(&mut h);
    assert!(has(&h, &format!("activity:row:{}", g.id())));
    click(&mut h, &format!("activity:cancel:{}", g.id()));
    assert!(g.is_cancelled());
    let inspect = h.request("ui.inspect", json!({}), T);
    assert_eq!(inspect["result"]["activity"][0]["cancelling"], true, "{}", inspect["result"]["activity"]);
}

#[test]
fn more_than_three_rows_overflow_and_expand() {
    let mut h = activity_only();
    let guards: Vec<_> = (0..5).map(|i| h.app.session.activity.start("export", &format!("Task {i}"), Cancel::Yes)).collect();
    wait_visible(&mut h);
    assert_eq!(rows(&h), 3);
    assert!(has(&h, "activity:more"));
    click(&mut h, "activity:more");
    assert_eq!(rows(&h), 5);
    // expanded, the stack grows to show them all
    let stack = h.view.ctx.memory(|m| m.area_rect(egui::Id::unique("activity-stack"))).expect("the stack is drawn");
    for g in &guards {
        let r = rect(&h, &format!("activity:row:{}", g.id()));
        assert!(stack.contains_rect(r), "row {} at {r:?} is cut off by the stack at {stack:?}", g.id());
    }
    drop(guards);
    h.step();
    assert_eq!(rows(&h), 0);
}

#[test]
fn not_cancellable_rows_have_no_cross() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("faces", "Finding faces", Cancel::No);
    wait_visible(&mut h);
    assert!(has(&h, &format!("activity:row:{}", g.id())));
    assert!(!has(&h, &format!("activity:cancel:{}", g.id())));
}

#[test]
fn count_text_by_unit() {
    let mut t = TaskInfo {
        id: 1,
        kind: "export",
        label: "Exporting".into(),
        done: 3,
        total: 25,
        unit: Unit::Count,
        detail: String::new(),
        cancellable: true,
        cancelling: false,
        age_ms: 600,
        waiting: false,
        place: 0,
        lane: None,
    };
    assert_eq!(count_text(&t), "3 of 25");
    (t.done, t.total, t.unit) = (12 * 1_048_576, 340 * 1_048_576, Unit::Bytes);
    assert_eq!(count_text(&t), "12 of 340 MB");
    (t.done, t.total, t.unit) = (400, 1000, Unit::Percent);
    assert_eq!(count_text(&t), "40 %");
    t.total = 0;
    assert_eq!(count_text(&t), "");
}

#[test]
fn stale_cancel_is_harmless() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let id = g.id();
    drop(g);
    let r = h.request("engine.execute", json!({"command": "activity.cancel", "params": {"id": id}}), T);
    assert_eq!(r["ok"], false, "an error result, not a panic: {r}");
    h.step();
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
    // the same through the row's ✕ (clicked in the frame the task ended): no message in the status bar either
    h.app.ui.status = "Ready".into();
    crate::panels::activity::cancel(&mut h.app, id);
    h.step();
    assert_eq!(h.app.ui.status, "Ready");
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
}

#[test]
fn long_detail_stays_inside_the_stack() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exportieren", Cancel::Yes);
    g.detail(&"IMG_".repeat(75));
    wait_visible(&mut h);
    let row = rect(&h, &format!("activity:row:{}", g.id()));
    assert!(row.width() <= WIDTH + 1.0, "{row:?}");
}

#[test]
fn cross_sits_at_the_right_edge_of_its_row() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let row = rect(&h, &format!("activity:row:{}", g.id()));
    let cross = rect(&h, &format!("activity:cancel:{}", g.id()));
    assert!(cross.right() >= row.right() - 2.0, "the cross is at the right, not after the label: {cross:?} in {row:?}");
}

#[test]
fn quit_with_a_running_task_asks_and_quit_anyway_cancels() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "{:?}", h.app.quit_prompt);
    h.step();
    assert!(!has(&h, "button:quitRetry"));
    click(&mut h, "button:quitAnyway");
    assert!(g.is_cancelled() && h.quit_requested());
}

/// Files waiting for a running import or Synchronize Folder (issue #2779) make quitting ask, and
/// Quit Anyway gives them up instead of asking about them again and again.
#[test]
fn quit_anyway_gives_up_files_waiting_to_be_imported() {
    let dir = std::env::temp_dir().join(format!("lightcraft-quit-waiting-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..1000u32 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[(i % 251) as u8, (i / 251) as u8, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("{i}.png")), png).unwrap();
    }
    let mut h = demo();
    // the file waits behind an import that is still running
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    h.app.waiting_import.files = vec![dir.join("0.png").to_string_lossy().to_string()];
    wait_visible(&mut h);
    assert!(h.app.import.is_some() && !h.app.waiting_import.files.is_empty(), "still waiting");
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "{:?}", h.app.quit_prompt);
    h.step();
    assert!(h.app.import.is_some() && !h.app.waiting_import.files.is_empty(), "still waiting at the click");
    click(&mut h, "button:quitAnyway");
    assert!(h.app.quit_prompt.is_none(), "not asked again: {:?}", h.app.quit_prompt);
    assert!(h.quit_requested());
    assert!(h.app.waiting_import.files.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quit_cancel_keeps_the_task_running() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("import", "Importing", Cancel::Yes);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    click(&mut h, "button:quitCancel");
    assert!(!g.is_cancelled() && h.app.quit_prompt.is_none() && !h.app.quit_confirmed);
}

#[test]
fn cancelling_task_does_not_block_quit() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.app.session.activity.cancel(g.id()).unwrap();
    let _f = h.app.session.activity.start("faces", "Finding faces", Cancel::No);
    assert!(crate::panels::notices::may_close(&mut h.app));
}

/// A slow disk: every file takes `ms` to write (the UI must not wait for it).
fn slow_writer(ms: u64) -> crate::SharedWrite {
    std::sync::Arc::new(move |_: &str, _: &[u8]| {
        std::thread::sleep(Duration::from_millis(ms));
        Ok(())
    })
}

/// Export the first `n` photos in view through the Export dialog (small JPEGs, a made-up folder).
fn start_export(h: &mut Headless, n: usize) {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(n).map(|p| p.0).collect();
    assert_eq!(ids.len(), n, "the demo library has {n} photos");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), T);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(crate::state::Dialog::Export { full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(64);
        *dir = "/lc-test-out".into();
    }
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn export_shows_a_row_and_stops_on_activity_cancel() {
    let mut h = demo();
    h.app.services.write_shared = Some(slow_writer(200));
    start_export(&mut h, 5);
    assert!(h.app.export.is_some(), "running in the background");
    let tasks = h.request("ui.inspect", json!({}), T)["result"]["activity"].clone();
    assert_eq!(tasks[0]["kind"], "export", "{tasks}");
    assert_eq!(tasks[0]["total"], 5, "{tasks}");
    let id = tasks[0]["id"].as_u64().unwrap();
    assert_eq!(h.request("engine.execute", json!({"command": "activity.cancel", "params": {"id": id}}), T)["ok"], true);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    assert!(h.app.last_export_result.as_ref().is_some_and(|r| r["cancelled"] == true), "{:?}", h.app.last_export_result);
    assert!(!has(&h, "button:exportCancel"), "the old window is gone");
}

#[test]
fn dead_export_worker_leaves_no_row() {
    let mut h = demo();
    h.app.services.write_shared = Some(std::sync::Arc::new(|_: &str, _: &[u8]| -> Result<(), String> { panic!("synthetic writer panic") }));
    start_export(&mut h, 2);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    assert!(h.app.session.activity.list().is_empty());
}

/// A folder of `n` stand-in JPEGs and an app whose file probe takes 100 ms each (a slow drive).
fn slow_import(tag: &str, n: usize) -> (Headless, std::path::PathBuf) {
    gated_import(tag, n, None)
}

/// Like `slow_import`, and while `gate` is false the probe holds every file after the first batch
/// (`batch_size()` files, which join the catalog together), so a test can act mid-import without
/// racing the 100 ms-per-file clock. The hold gives up after 60 s, so a failed test never leaves
/// the import thread spinning.
fn gated_import(tag: &str, n: usize, gate: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-activity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..n {
        std::fs::write(dir.join(format!("IMG_{i:03}.jpg")), format!("not really a jpeg {i}")).unwrap();
    }
    let mut s = lightcraft_engine::Session::new();
    s.media.file_probe = Some(std::sync::Arc::new(move |p: &str| {
        std::thread::sleep(Duration::from_millis(100));
        let index = p.rsplit_once("IMG_").and_then(|(_, n)| n.strip_suffix(".jpg")).and_then(|n| n.parse::<usize>().ok());
        if let (Some(gate), Some(index)) = (&gate, index)
            && index >= lightcraft_engine::import::batch_size()
        {
            let t0 = std::time::Instant::now();
            while !gate.load(std::sync::atomic::Ordering::Acquire) && t0.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(lightcraft_engine::media::ProbeInfo {
            width: 60,
            height: 40,
            format: "JPEG".into(),
            content_hash: Some(p.to_string()),
            ..Default::default()
        })
    }));
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, dir)
}

#[test]
fn import_cancelled_by_command_reports_cancelled() {
    let n = 40;
    let (mut h, dir) = slow_import("cancel", n);
    let undo0 = h.app.session.undo.len();
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.as_ref().is_some_and(|t| t.imported >= 2)));
    let tasks = h.app.session.activity.list();
    assert_eq!(tasks.first().map(|t| t.kind), Some("import"), "{tasks:?}");
    h.app.session.activity.cancel(tasks[0].id).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.starts_with("Import cancelled")), "{:?}", h.app.ui.toast);
    assert!(h.app.session.catalog.len() < n, "stopped part-way");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo chosen while an import runs stays the active one when the import ends: the import
/// selects its first photo only if nobody picked something else meanwhile (issue #1446).
#[test]
fn a_photo_chosen_during_an_import_stays_selected() {
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (mut h, dir) = gated_import("chosen", 20, Some(gate.clone()));
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.as_ref().is_some_and(|t| t.imported >= 2)));
    // the newest photo so far, never the import's first
    let chosen = h.app.session.catalog.photos().map(|p| p.id).max().expect("photos arrived");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [chosen.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // held at the gate until now, so the import cannot have ended however slowly the frames ran
    assert!(h.app.import.is_some(), "still importing");
    gate.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.is_none()));
    assert_eq!(h.app.session.catalog.len(), 20, "all imported");
    assert_eq!(h.app.session.selection.active, Some(chosen));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scan_shows_a_row_and_cancel_closes_it() {
    let (mut h, dir) = slow_import("scan", 120);
    crate::import::open(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    h.step();
    let tasks = h.app.session.activity.list();
    assert_eq!(tasks.first().map(|t| t.kind), Some("scan"), "{tasks:?}");
    assert!(tasks[0].cancellable);
    h.app.session.activity.cancel(tasks[0].id).unwrap();
    // like the old Cancel: the scan is dropped at once, without waiting for the file being read
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.scan.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    for _ in 0..3 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "no review opened");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library of three bracketed DNGs (−2, 0, +2 EV) on disk, all selected.
fn bracket(tag: &str) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-activity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for (i, bytes) in lightcraft_merge::synth::bracket_dngs(1600, 1200, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, dir)
}

#[test]
fn final_merge_shows_a_row_and_cancels() {
    let (mut h, dir) = bracket("merge");
    let before = h.app.session.catalog.len();
    crate::merge::start_last(&mut h.app, "merge.hdr").unwrap();
    h.step();
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].unit), ("merge", "Merging", Unit::Percent));
    assert!(rows[0].cancellable);
    assert_eq!(rows[0].total, 1000);
    h.app.session.activity.cancel(rows[0].id).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    assert!(h.app.merge.last_result.is_none(), "nothing merged");
    assert_eq!(h.app.session.catalog.len(), before, "no photo added");
    assert!(h.app.session.activity.list().is_empty());
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert_eq!(toast, "HDR merge cancelled");
    let _ = std::fs::remove_dir_all(dir);
}

/// Merging other photos while the dialog is open ("with Last Settings", or the next set of an HDR batch) drops the
/// dialog's preview of the photos it had: the preview is kept while its options match, and the dialog went on
/// describing the old photos (their count and omitted files) for the new ones.
#[test]
fn merging_other_photos_drops_the_dialogs_preview() {
    let (mut h, dir) = bracket("merge-ids");
    let all = h.app.session.selected();
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some()), "the dialog previews the three photos");
    let ev = |h: &Headless| h.app.merge.preview.as_ref().and_then(|p| p.3["ev"].as_array().map(Vec::len));
    assert_eq!(ev(&h), Some(3));
    h.app.session.execute("library.select", &json!({"ids": &all[..2]})).unwrap();
    crate::merge::start_last(&mut h.app, "merge.hdr").unwrap();
    assert_eq!(h.app.merge.ids, all[..2].to_vec());
    assert!(h.app.merge.preview.is_none() && h.app.merge.preview_pixels.is_none(), "no preview of the three photos left");
    let rows = h.app.session.activity.list();
    let merging = rows.iter().find(|r| r.kind == "merge").map(|r| r.id).unwrap();
    h.app.session.activity.cancel(merging).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none() && h.app.merge.preview.is_some()));
    assert_eq!(ev(&h), Some(2), "the dialog previews the photos it now merges");
    let _ = std::fs::remove_dir_all(dir);
}

/// PR #2492 review: the final merge registers the full-size photos again, so it can leave out other photos than the
/// preview did. The completion names the final result's omitted files (to a screen reader too, announced where the
/// user is), waits for a dialog the user has open, and a panorama that left nothing out shows no list.
#[test]
fn a_finished_panorama_names_the_photos_it_left_out() {
    let mut h = demo();
    let ctx = h.view.ctx.clone();
    // the preview left out another photo than the final merge does
    let tex = ctx.load_texture("t", egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]), Default::default());
    let preview_info = json!({"used": [1, 3], "omitted": [{"id": 2, "path": "/photos/Preview-only.png"}]});
    h.app.merge.preview = Some((tex, [1, 1], crate::merge::MergeDialog::for_command("merge.panorama"), preview_info));
    // a dialog the user has open is not replaced
    h.app.ui.dialog = Some(crate::state::Dialog::About);
    let final_info = json!({"id": 9, "used": [1, 2], "omitted": [{"id": 3, "path": "/photos/Final-only.png"}]});
    crate::merge::finished(&mut h.app, &ctx, "Panorama", final_info);
    h.step();
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::About));
    h.app.ui.dialog = None;
    h.step();
    h.step();
    let painted = h.painted_text().join("\n");
    assert!(painted.contains("Final-only.png"), "the final omitted name is listed");
    assert!(!painted.contains("Preview-only.png"), "not the preview's");
    // what a screen reader gets: a dialog, the name, a polite live region, and a button to close it
    ctx.enable_accesskit();
    let raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, Vec::new());
    let app = &mut h.app;
    let mut out = ctx.run_ui(raw, |ui| {
        app.logic(ui.ctx());
        app.ui(ui);
    });
    let tree = out.platform_output.accesskit_update.take().expect("an accessibility tree");
    let nodes: Vec<_> = tree.nodes.iter().map(|(_, n)| n).collect();
    let named =
        |role: egui::accesskit::Role, text: &str| nodes.iter().any(|n| n.role() == role && n.label().or(n.value()).is_some_and(|l| l.contains(text)));
    let title = nodes.iter().find(|n| n.role() == egui::accesskit::Role::Dialog).and_then(|n| n.label()).expect("a dialog node");
    assert!(painted.contains(title), "the dialog is named by its visible title");
    assert!(named(egui::accesskit::Role::Label, "Final-only.png"));
    assert!(nodes.iter().any(|n| n.live() == Some(egui::accesskit::Live::Polite)), "the result is announced");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:dialogOk"), "it closes from a button");
    // a panorama that left nothing out: the message only
    h.app.ui.dialog = None;
    crate::merge::finished(&mut h.app, &ctx, "Panorama", json!({"id": 10, "used": [1, 2], "omitted": []}));
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    assert!(!h.painted_text().iter().any(|t| t.contains("Final-only.png")));
}

/// The merge dialog opens with the options of the last merge of its kind (per kind), and "with Last
/// Settings" uses them; a kind never merged opens with the defaults.
#[test]
fn merge_dialog_remembers_the_last_settings_per_kind() {
    let (mut h, dir) = bracket("merge-last");
    let opts = crate::merge::MergeDialog {
        align: false,
        deghost: "high".into(),
        auto_settings: false,
        ..crate::merge::MergeDialog::for_command("merge.hdr")
    };
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    h.app.ui.dialog = None;
    crate::merge::start_final(&mut h.app, &opts).unwrap();
    let row = h.app.session.activity.list()[0].id;
    h.app.session.activity.cancel(row).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    let Some(crate::state::Dialog::Merge { opts: shown }) = &h.app.ui.dialog else { panic!("no merge dialog") };
    assert_eq!(shown, &opts);
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    let Some(crate::state::Dialog::Merge { opts: shown }) = &h.app.ui.dialog else { panic!("no merge dialog") };
    assert_eq!(shown, &crate::merge::MergeDialog::for_command("merge.panorama"));
    h.app.ui.dialog = None;
    // older or hand-edited preferences: missing fields take their defaults, junk is ignored
    h.app.session.last_merge.insert("merge.panorama".into(), json!({"projection": "cylindrical", "command": "merge.hdr"}));
    h.app.session.last_merge.insert("merge.hdrPanorama".into(), json!("junk"));
    let pano = crate::merge::last_options(&h.app, "merge.panorama");
    assert_eq!((pano.command.as_str(), pano.projection.as_str(), pano.auto_crop), ("merge.panorama", "cylindrical", true));
    assert_eq!(crate::merge::last_options(&h.app, "merge.hdrPanorama"), crate::merge::MergeDialog::for_command("merge.hdrPanorama"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #2708: a preview that failed (a photo's file missing) is tried again when the dialog opens again; it used to
/// show neither a preview nor an error until an option changed.
#[test]
fn merge_dialog_retries_a_failed_preview_when_it_opens_again() {
    let (mut h, dir) = bracket("merge-retry");
    let (file, away) = (dir.join("IMG_1.dng"), dir.join("IMG_1.away"));
    std::fs::rename(&file, &away).unwrap();
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    h.step();
    assert!(h.step_until(SETTLE, |h| h.app.merge.preview_task.is_none()));
    assert!(h.app.merge.error.is_some(), "the preview failed");
    h.app.ui.dialog = None;
    h.step();
    // the file is back (a drive reconnected); the same photos and options again
    std::fs::rename(&away, &file).unwrap();
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    h.step();
    assert!(
        h.app.merge.preview.is_some() || h.app.merge.preview_task.is_some() || h.app.merge.error.is_some(),
        "the dialog shows a preview, one being made, or why not"
    );
    assert!(h.step_until(SETTLE, |h| h.app.merge.preview_task.is_none()));
    assert!(h.app.merge.preview.is_some(), "{:?}", h.app.merge.error);
    h.app.ui.dialog = None;
    h.step();
    let _ = std::fs::remove_dir_all(dir);
}

/// HDR for Each Bracket Set runs the merges one after the other, each with its activity row; cancelling one stops the
/// rest.
#[test]
fn batch_merge_runs_each_set_in_turn() {
    let dir = std::env::temp_dir().join(format!("lc-activity-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    // one `bracket_dngs` call renders the procedural scene once for all nine inputs (three calls
    // would render it three times); the exposures stay different, or the import would take one
    // set for duplicates of another
    let evs = [-2.0, 0.0, 2.0, -1.5, 0.5, 2.5, -1.0, 1.0, 3.0];
    let sets = ["A", "A", "A", "B", "B", "B", "C", "C", "C"];
    for (i, (set, bytes)) in sets.into_iter().zip(lightcraft_merge::synth::bracket_dngs(1600, 1200, &evs).unwrap()).enumerate() {
        let p = dir.join(format!("{set}_{}.dng", i % 3));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 9);
    for set in ids.chunks(3) {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // the merge ordering does not need the grid's nine thumbnails; one Detail render is enough
    let r = h.request("ui.set", json!({"view": "detail", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(T), "the imported photos and the active preview settle");
    let r = crate::menus::run_ui_command(&mut h.app, "merge.hdrBatch", &json!({})).unwrap().unwrap();
    assert_eq!(r["sets"], 3);
    assert_eq!(h.app.merge.batch.len(), 2, "one running, two queued");
    assert!(crate::panels::settings::can_switch_library(&h.app).is_err());
    let rows = h.app.session.activity.list();
    assert_eq!((rows.len(), rows.first().map(|r| r.kind)), (1, Some("merge")));
    // the first merge finishes and the second starts by itself
    assert!(h.step_until(SETTLE, |h| h.app.merge.batch.len() == 1 && h.app.merge.final_task.is_some()));
    assert_eq!(h.app.session.catalog.len(), 10);
    assert!(crate::panels::settings::can_switch_library(&h.app).is_err());
    // cancelling the second drops the third
    let rows = h.app.session.activity.list();
    h.app.session.activity.cancel(rows[0].id).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    assert!(h.app.merge.batch.is_empty());
    assert_eq!(h.app.session.catalog.len(), 10, "nothing more merged");
    assert!(h.app.session.activity.list().is_empty());
    assert!(crate::panels::settings::can_switch_library(&h.app).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

/// A bracket set that can't be merged is reported, and the sets after it are merged (not left waiting for the end of
/// another merge).
#[test]
fn batch_merge_goes_on_after_a_set_it_refuses() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=4 {
        let mut photo = Photo::new(PhotoId(id), Source::File { path: format!("/none/{id}.nef") }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    // (grouping needs a selection)
    session.execute("library.select", &json!({"ids": [1]})).unwrap();
    for set in [[1, 2], [3, 4]] {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut infrared_then_batch = |ids: [u64; 2]| {
        app.session.execute("library.select", &json!({"ids": ids})).unwrap();
        app.session.execute("develop.infrared", &json!({"enabled": true})).unwrap();
        app.merge.final_task = None;
        app.ui.toast = None;
        let r = crate::menus::run_ui_command(&mut app, "merge.hdrBatch", &json!({"ids": [1, 2, 3, 4]})).unwrap();
        assert!(app.merge.batch.is_empty() && app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Infrared camera look")));
        (r, app.merge.final_task.as_ref().map(|t| t.ids.clone()))
    };
    let (r, running) = infrared_then_batch([1, 2]);
    let r = r.unwrap();
    assert_eq!((&r["sets"], &r["failed"][0]["photos"]), (&json!(1), &json!([1, 2])), "{r}");
    assert_eq!(running, Some(vec![PhotoId(3), PhotoId(4)]));
    let (r, running) = infrared_then_batch([3, 4]);
    assert!(r.is_err() && running.is_none(), "nothing is left to merge");
    // the commands without a dialog say why too: no menu shows their error
    app.ui.toast = None;
    assert!(crate::menus::run_ui_command(&mut app, "merge.hdrLast", &json!({})).unwrap().is_err());
    assert!(app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Infrared camera look")));
}

/// Several sets refused are told in one message (a toast shows one at a time): at the start of a batch, whether another
/// set goes on or none does, and after a merge that ended, whose message stays in front.
#[test]
fn batch_merge_tells_every_set_it_refuses_in_one_message() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=6 {
        let mut photo = Photo::new(PhotoId(id), Source::File { path: format!("/none/{id}.nef") }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1]})).unwrap();
    for set in [[1, 2], [3, 4], [5, 6]] {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    for set in [[1, 2], [3, 4]] {
        session.execute("library.select", &json!({"ids": set})).unwrap();
        session.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    }
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let toast = |app: &LightcraftApp| app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    // two refused, the third starts
    app.ui.toast = None;
    let r = crate::menus::run_ui_command(&mut app, "merge.hdrBatch", &json!({"ids": [1, 2, 3, 4, 5, 6]})).unwrap().unwrap();
    assert_eq!((&r["sets"], r["failed"].as_array().map(Vec::len)), (&json!(1), Some(2)), "{r}");
    assert!(toast(&app).starts_with("2 bracket sets were not merged: ") && toast(&app).contains("Infrared camera look"), "{}", toast(&app));
    // all refused
    app.merge.final_task = None;
    app.ui.toast = None;
    let e = crate::menus::run_ui_command(&mut app, "merge.hdrBatch", &json!({"ids": [1, 2, 3, 4]})).unwrap().unwrap_err();
    assert!(e.starts_with("2 bracket sets were not merged: "), "{e}");
    assert_eq!(toast(&app), e);
    // the message of a merge that ended stays in front of the refusals
    let failed = vec![json!({"photos": [1, 2], "error": "first"}), json!({"photos": [3, 4], "error": "second"})];
    assert_eq!(
        crate::dialogs::merge::refusal_message(&failed, Some("HDR merge added"), true),
        "HDR merge added. 2 bracket sets were not merged: first"
    );
    assert_eq!(crate::dialogs::merge::refusal_message(&failed[..1], Some("HDR merge added"), true), "HDR merge added. HDR merge failed: first");
    assert_eq!(crate::dialogs::merge::refusal_message(&failed[..1], None, false), "first");
}

/// A set refused in a batch is still told after the later merges of the batch end, cancelled or not, whether it was
/// refused at the start or after a merge. A merge after the batch doesn't tell it.
#[test]
fn batch_merge_tells_a_refused_set_again_after_each_later_merge() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=6 {
        let mut photo = Photo::new(PhotoId(id), Source::File { path: format!("/none/{id}.nef") }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1]})).unwrap();
    for set in [[1, 2], [3, 4], [5, 6]] {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    session.execute("library.select", &json!({"ids": [3, 4]})).unwrap();
    session.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let ctx = egui::Context::default();
    let toast = |app: &LightcraftApp| app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    // the running merge ends (its files are missing, so it fails unless cancelled), and the message after it
    let end = |app: &mut LightcraftApp, cancel: bool| {
        let task = app.merge.final_task.as_ref().unwrap();
        let ids = task.ids.clone();
        task.cancel.store(cancel, std::sync::atomic::Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        while app.merge.final_task.as_ref().is_some_and(|t| t.ids == ids) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the merge of {ids:?} doesn't end");
            crate::merge::poll(app, &ctx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        toast(app)
    };
    let run = |app: &mut LightcraftApp, ids: &[u64]| {
        crate::menus::run_ui_command(app, "merge.hdrBatch", &json!({"ids": ids})).unwrap().unwrap();
    };
    // refused after the first merge: told then, and again after the last one, however that ends
    for cancel in [false, true] {
        run(&mut app, &[1, 2, 3, 4, 5, 6]);
        let first = end(&mut app, false);
        assert!(first.contains("Infrared camera look"), "{first}");
        assert_eq!(app.merge.final_task.as_ref().map(|t| t.ids.clone()), Some(vec![PhotoId(5), PhotoId(6)]));
        let last = end(&mut app, cancel);
        assert!(last.contains("Infrared camera look") && last.contains(if cancel { "cancelled" } else { "failed" }), "{last}");
        assert!(app.merge.final_task.is_none() && app.merge.refused.is_empty());
    }
    // refused at the start, and still told after the merge that started
    run(&mut app, &[3, 4, 5, 6]);
    let last = end(&mut app, true);
    assert!(last.starts_with("HDR merge cancelled. ") && last.contains("Infrared camera look"), "{last}");
    // a batch cancelled with sets still queued tells the sets refused before
    run(&mut app, &[3, 4, 5, 6, 1, 2]);
    let last = end(&mut app, true);
    assert!(last.contains("Infrared camera look") && app.merge.final_task.is_none() && app.merge.batch.is_empty(), "{last}");
    // a batch dropped without ending leaves nothing for a merge of its own
    run(&mut app, &[3, 4, 5, 6]);
    app.merge.final_task = None;
    app.merge.batch.clear();
    app.session.execute("library.select", &json!({"ids": [1, 2]})).unwrap();
    crate::merge::start_last(&mut app, "merge.hdr").unwrap();
    let last = end(&mut app, false);
    assert!(!last.contains("Infrared camera look"), "{last}");
}

/// A virtual copy selected with its photo is counted as one file, but its infrared look still stops the merge: the
/// dialog and Last Settings merges plan from the selection as it is.
#[test]
fn a_merge_refuses_the_infrared_look_of_a_virtual_copy_selected_with_its_photo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=3 {
        let path = if id == 3 { "/none/1.nef".to_string() } else { format!("/none/{id}.nef") };
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        if id == 3 {
            photo.copy_of = Some(PhotoId(1));
            photo.copy_name = Some("Warm".into());
        }
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [3]})).unwrap();
    session.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    session.execute("library.select", &json!({"ids": [1, 3, 2]})).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    // Last Settings
    app.ui.toast = None;
    let e = crate::merge::start_last(&mut app, "merge.hdr").unwrap_err();
    assert!(e.contains("Infrared camera look") && e.contains("Warm"), "{e}");
    assert!(app.merge.final_task.is_none() && app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Warm")));
    // the dialog counts two photos, and its merge is refused
    crate::merge::open(&mut app, "merge.hdr").unwrap();
    assert_eq!(app.merge.ids, vec![PhotoId(1), PhotoId(2)]);
    let opts = crate::merge::last_options(&app, "merge.hdr");
    let e = crate::merge::start_final(&mut app, &opts).unwrap_err();
    assert!(e.contains("Infrared camera look") && e.contains("Warm"), "{e}");
    assert!(app.merge.final_task.is_none());
}

/// A preview refused for a virtual copy in the selection is forgotten when the selection changes to one without it,
/// though the photos merged stay the same; with the same selection it is kept.
#[test]
fn a_failed_preview_is_forgotten_when_the_photos_asked_for_change() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=3 {
        let path = if id == 3 { "/none/1.nef".to_string() } else { format!("/none/{id}.nef") };
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        if id == 3 {
            photo.copy_of = Some(PhotoId(1));
        }
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1, 3, 2]})).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    crate::merge::open(&mut app, "merge.hdr").unwrap();
    let fail = |app: &mut LightcraftApp| {
        app.merge.error = Some("refused".into());
        app.merge.failed_options = Some((app.merge.ids.clone(), crate::merge::last_options(app, "merge.hdr")));
    };
    fail(&mut app);
    // the same photos asked for again: nothing changed
    app.session.execute("library.select", &json!({"ids": [1, 3, 2]})).unwrap();
    let _ = crate::merge::start_last(&mut app, "merge.hdr");
    assert!(app.merge.failed_options.is_some() && app.merge.error.is_some());
    // the copy is gone from the selection: the same two photos are merged, but not the ones it was refused for
    app.merge.final_task = None;
    app.session.execute("library.select", &json!({"ids": [1, 2]})).unwrap();
    let _ = crate::merge::start_last(&mut app, "merge.hdr");
    assert_eq!(app.merge.ids, vec![PhotoId(1), PhotoId(2)]);
    assert!(app.merge.failed_options.is_none() && app.merge.error.is_none());
}

/// A bracket set keeps one photo per file, but a virtual copy asked for in its photo's place still counts: its infrared
/// look refuses the set, the copy is named, and the next set goes on.
#[test]
fn batch_merge_refuses_the_infrared_look_of_a_virtual_copy_asked_for_with_its_photo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=5 {
        let path = if id == 5 { "/none/1.nef".to_string() } else { format!("/none/{id}.nef") };
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        if id == 5 {
            photo.copy_of = Some(PhotoId(1));
            photo.copy_name = Some("Warm".into());
        }
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1]})).unwrap();
    for set in [[1, 2], [3, 4]] {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    session.execute("library.select", &json!({"ids": [5]})).unwrap();
    session.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let r = crate::menus::run_ui_command(&mut app, "merge.hdrBatch", &json!({"ids": [1, 2, 3, 4, 5]})).unwrap().unwrap();
    assert_eq!((&r["sets"], &r["failed"][0]["photos"]), (&json!(1), &json!([1, 2])), "{r}");
    let e = r["failed"][0]["error"].as_str().unwrap();
    assert!(e.contains("Infrared camera look") && e.contains("Warm") && e.contains("photo 5"), "{e}");
    assert_eq!(app.merge.final_task.as_ref().map(|t| t.ids.clone()), Some(vec![PhotoId(3), PhotoId(4)]));
}

#[test]
fn find_missing_shows_an_indeterminate_row() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-activity-findmissing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // run directly, not through a request (which runs frames): the search of an empty folder is over at once, but its
    // result is applied between frames, and the row is there until then
    let r = crate::menus::run_ui_command(&mut h.app, "file.findMissing", &json!({"folder": dir.to_string_lossy()})).unwrap().unwrap();
    assert_eq!(r["background"], true, "{r}");
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].kind, rows[0].label.as_str()), ("findMissing", "Find Missing Photos"));
    assert_eq!((rows[0].total, rows[0].cancellable), (0, true), "indeterminate, with ✕");
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()));
    assert!(h.app.session.activity.list().is_empty(), "the row goes with the task");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn auto_import_listing_has_no_row() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-activity-autoimport-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.import_defaults.auto_folder = Some(dir.to_string_lossy().to_string());
    // the watched folder is listed every few seconds, quietly
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.tasks.is_running("Auto Import")));
    assert!(h.app.session.activity.list().is_empty(), "{:?}", h.app.session.activity.list());
    h.app.session.import_defaults.auto_folder = None;
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rows_added_later_grow_the_stack() {
    let mut h = activity_only();
    let a = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    a.progress(1, 24);
    a.detail("LC01347.jpg");
    wait_visible(&mut h);
    // two more tasks while the stack already shows one row: it grows to show them, nothing is cut off
    let b = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let c = h.app.session.activity.start("lightroom", "Reading Lightroom catalog", Cancel::Yes);
    wait_visible(&mut h);
    for _ in 0..5 {
        h.step();
    }
    let stack = h.view.ctx.memory(|m| m.area_rect(egui::Id::unique("activity-stack"))).expect("the stack is drawn");
    for g in [&a, &b, &c] {
        let r = rect(&h, &format!("activity:row:{}", g.id()));
        assert!(stack.contains_rect(r), "row {} at {r:?} is cut off by the stack at {stack:?}", g.id());
    }
}

/// Verify that dragging the activity stack moves the panel across frames and respects viewport constraints.
#[test]
fn activity_stack_area_is_movable() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let id = egui::Id::unique("activity-stack");
    let initial_rect = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!(initial_rect.min.x >= 7.0 && initial_rect.min.x <= 9.0, "default pos at x=8: {initial_rect:?}");

    // Hover cancel cross -> PointingHand
    let cancel_id = format!("activity:cancel:{}", g.id());
    let r = h.request("ui.hoverWidget", json!({"id": cancel_id}), T);
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    assert_eq!(h.last_cursor, egui::CursorIcon::PointingHand, "cancel cross shows pointing hand");

    // Hover frame padding -> Grab
    let r = h.request("ui.move", json!({"x": initial_rect.min.x + 4.0, "y": initial_rect.min.y + 4.0}), T);
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    assert_eq!(h.last_cursor, egui::CursorIcon::Grab, "frame padding hover shows grab cursor");

    // Drag the activity stack from non-interactive frame padding, verifying Grabbing cursor mid-drag
    let start_pos = initial_rect.min + egui::vec2(4.0, 4.0);
    let target_pos = start_pos + egui::vec2(100.0, 60.0);
    let modifiers = egui::Modifiers::NONE;
    h.app.synthetic.push(egui::Event::PointerMoved(start_pos));
    h.app.synthetic.push(egui::Event::PointerButton { pos: start_pos, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for i in 1..=4 {
        h.app.synthetic.push(egui::Event::PointerMoved(start_pos + (target_pos - start_pos) * (i as f32 / 4.0)));
        h.step();
    }
    assert_eq!(h.last_cursor, egui::CursorIcon::Grabbing, "cursor is Grabbing mid-drag");
    h.app.synthetic.push(egui::Event::PointerButton { pos: target_pos, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.step();
    let updated_rect = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!((updated_rect.min.x - (initial_rect.min.x + 100.0)).abs() < 5.0, "stack moved in x: {updated_rect:?}");
    assert!((updated_rect.min.y - (initial_rect.min.y + 60.0)).abs() < 5.0, "stack moved in y: {updated_rect:?}");
    assert!(!g.is_cancelled(), "dragging the stack does not cancel the task");

    // Dragging beyond the right and bottom viewport edges moves toward edges and is constrained on screen
    let content = h.view.ctx.content_rect();
    let before_rb = updated_rect;
    let r = h.request(
        "ui.drag",
        json!({"x": updated_rect.min.x + 4.0, "y": updated_rect.min.y + 4.0, "toX": content.max.x + 500.0, "toY": content.max.y + 500.0, "steps": 6}),
        T,
    );
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    let constrained_rb = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!(constrained_rb.min.x > before_rb.min.x, "stack moved right toward edge: {constrained_rb:?} vs {before_rb:?}");
    assert!(constrained_rb.min.y > before_rb.min.y, "stack moved down toward edge: {constrained_rb:?} vs {before_rb:?}");
    assert!(constrained_rb.max.x <= content.max.x + 1.0, "constrained in right: {constrained_rb:?} vs {content:?}");
    assert!(constrained_rb.max.y <= content.max.y + 1.0, "constrained in bottom: {constrained_rb:?} vs {content:?}");

    // Dragging past the left and top edges moves toward top-left and is constrained
    let before_lt = constrained_rb;
    let r = h.request(
        "ui.drag",
        json!({"x": constrained_rb.min.x + 4.0, "y": constrained_rb.min.y + 4.0, "toX": content.min.x - 500.0, "toY": content.min.y - 500.0, "steps": 6}),
        T,
    );
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    let constrained_lt = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!(constrained_lt.min.x < before_lt.min.x, "stack moved left toward edge: {constrained_lt:?} vs {before_lt:?}");
    assert!(constrained_lt.min.y < before_lt.min.y, "stack moved up toward edge: {constrained_lt:?} vs {before_lt:?}");
    assert!(constrained_lt.min.x >= content.min.x - 1.0, "constrained in left: {constrained_lt:?} vs {content:?}");
    assert!(constrained_lt.min.y >= content.min.y - 1.0, "constrained in top: {constrained_lt:?} vs {content:?}");
}

/// Verify that dragging the stack near the bottom in a short viewport keeps controls reachable and within bounds.
#[test]
fn activity_stack_short_viewport_near_bottom_keeps_controls_reachable() {
    // 300 pt tall viewport exercises the height-budget path.
    // Do NOT use h.settle(T): demo renders asynchronously and blocks 60 s.
    // Two steps suffice for a pure-UI / height-constraint test.
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [600.0, 300.0], 1.0);
    h.step();
    h.step();
    let guards: Vec<_> = (0..5).map(|i| h.app.session.activity.start("export", &format!("Task {i}"), Cancel::Yes)).collect();
    wait_visible(&mut h);

    let content = h.view.ctx.content_rect();
    let id = egui::Id::unique("activity-stack");

    // At the default position the cancel and "+more" controls are within the viewport.
    let cancel_id = format!("activity:cancel:{}", guards[0].id());
    assert!(has(&h, &cancel_id), "cancel button is present at default position");
    assert!(content.contains_rect(rect(&h, &cancel_id)), "cancel button within viewport at default position");
    assert!(has(&h, "activity:more"), "+more button is present at default position");
    assert!(content.contains_rect(rect(&h, "activity:more")), "+more button within viewport at default position");

    // Cancel task 0 while controls are reachable at the default position.
    click(&mut h, &cancel_id);
    assert!(guards[0].is_cancelled(), "cancel button was clickable and worked");

    // Drag the stack to 40 pt above the bottom edge.  When only 40 pt remain the
    // height-budget path clamps available_h to footer_reserve, so rows disappear —
    // that is expected.  What must hold is that the stack does not exceed the
    // viewport: its max.y must stay at or below content.bottom().
    let initial_rect = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    let r = h.request(
        "ui.drag",
        json!({"x": initial_rect.min.x + 4.0, "y": initial_rect.min.y + 4.0, "toX": initial_rect.min.x + 4.0, "toY": content.bottom() - 40.0, "steps": 6}),
        T,
    );
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    let dragged_rect = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!(dragged_rect.max.y <= content.bottom() + 1.0, "stack stays within viewport after near-bottom drag: {dragged_rect:?} vs {content:?}");
}

/// The grip at the top of the stack sits outside the task list: dragging it moves the stack even when the list
/// overflows (a drag over the rows would scroll the list instead).
#[test]
fn the_grip_moves_the_stack_when_the_list_overflows() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [600.0, 300.0], 1.0);
    h.step();
    h.step();
    let _guards: Vec<_> = (0..8).map(|i| h.app.session.activity.start("export", &format!("Task {i}"), Cancel::Yes)).collect();
    wait_visible(&mut h);
    click(&mut h, "activity:more");
    assert!(h.app.activity_expanded, "the stack shows every task");
    let grip = rect(&h, "activity:handle");
    let first_row = h.app.widgets.iter().filter(|(w, _)| w.starts_with("activity:row:")).map(|(_, r)| r.min.y).fold(f32::MAX, f32::min);
    assert!(grip.max.y <= first_row, "the grip is above the list: {grip:?} vs first row at {first_row}");
    let id = egui::Id::unique("activity-stack");
    let before = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    let from = grip.center();
    let r = h.request("ui.drag", json!({"x": from.x, "y": from.y, "toX": from.x + 120.0, "toY": from.y, "steps": 6}), T);
    assert_eq!(r["ok"], true, "{r:?}");
    h.step();
    h.step();
    let after = h.view.ctx.memory(|m| m.area_rect(id)).expect("the stack is drawn");
    assert!((after.min.x - (before.min.x + 120.0)).abs() < 5.0, "the grip moved the stack: {before:?} -> {after:?}");
}

#[test]
fn immediate_library_commands_and_auto_sync_show_completion() {
    let mut h = demo();
    assert!(h.app.run("library.clearPreviews", json!({})).is_ok());
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("✓ Discard Preview Cache"));

    assert_eq!(h.app.run("develop.autoSync", json!({"on": true})).unwrap()["on"], true);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Auto Sync: On"));

    assert_eq!(h.app.run("develop.autoSync", json!({"on": false})).unwrap()["on"], false);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Auto Sync: Off"));

    // This demo has no on-disk library to optimize. A failed command must not
    // report completion (or accidentally keep its preceding success toast).
    h.app.ui.toast = None;
    assert!(h.app.run("library.compact", json!({})).is_err());
    assert!(h.app.ui.toast.is_none());
}

/// What `services.keep_awake` was told, in order.
type Told = std::rc::Rc<std::cell::RefCell<Vec<Option<String>>>>;

fn demo_keeping_awake() -> (Headless, Told) {
    let (h, told, _) = demo_with_a_host_that_can_fail();
    (h, told)
}

/// [`demo_keeping_awake`] with a switch: while it is set, the host answers that it could not take a hold.
fn demo_with_a_host_that_can_fail() -> (Headless, Told, std::rc::Rc<std::cell::Cell<bool>>) {
    let told = Told::default();
    let sink = told.clone();
    let fails = std::rc::Rc::new(std::cell::Cell::new(false));
    let failing = fails.clone();
    let keep_awake: crate::KeepAwakeFn = Box::new(move |reason| {
        sink.borrow_mut().push(reason.map(str::to_owned));
        reason.is_none() || !failing.get()
    });
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, keep_awake: Some(keep_awake), ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(T);
    told.borrow_mut().clear();
    (h, told, fails)
}

#[test]
fn a_hold_the_host_could_not_take_is_asked_for_again_until_it_is() {
    let (mut h, told, fails) = demo_with_a_host_that_can_fail();
    let asked = Some("Exporting".to_string());
    fails.set(true);
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.step();
    h.step();
    assert_eq!(*told.borrow(), std::slice::from_ref(&asked), "not asked again on the very next frame");

    // a second of frames later: asked again, but far less often than once a frame
    for _ in 0..90 {
        h.step();
    }
    let tries = told.borrow().len();
    assert!((2..10).contains(&tries), "{tries} tries");

    fails.set(false);
    for _ in 0..90 {
        h.step();
    }
    let taken = told.borrow().len();
    assert_eq!(taken, tries + 1, "asked until it is taken, then no more");

    drop(g);
    h.step();
    assert_eq!(told.borrow().len(), taken + 1);
    assert_eq!(told.borrow().last(), Some(&None));
}

#[test]
fn a_job_that_ends_before_its_hold_is_taken_leaves_nothing_to_release() {
    let (mut h, told, fails) = demo_with_a_host_that_can_fail();
    fails.set(true);
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.step();
    drop(g);
    for _ in 0..90 {
        h.step();
    }
    assert_eq!(*told.borrow(), [Some("Exporting".to_string())]);
}

#[test]
fn a_new_reason_the_host_could_not_take_still_releases_the_old_hold() {
    let (mut h, told, fails) = demo_with_a_host_that_can_fail();
    let a = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.step();
    fails.set(true);
    let b = h.app.session.activity.start("import", "Importing", Cancel::Yes);
    h.step();
    drop(a);
    drop(b);
    h.step();
    let expected = ["Exporting", "Exporting + 1 more"].map(|r| Some(r.to_string()));
    assert_eq!(told.borrow()[..2], expected);
    assert_eq!(told.borrow()[2..], [None], "the hold the host still has is let go");
}

#[test]
fn a_running_job_is_told_to_the_host_once_and_its_end_too() {
    let (mut h, told) = demo_keeping_awake();
    for _ in 0..3 {
        h.step();
    }
    assert!(told.borrow().is_empty(), "nothing runs: the host hears nothing");

    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(*told.borrow(), [Some("Exporting".to_string())], "told once, not on every frame");

    drop(g);
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(*told.borrow(), [Some("Exporting".to_string()), None]);
}

#[test]
fn a_cancelled_job_is_released_before_it_stops() {
    let (mut h, told) = demo_keeping_awake();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.step();
    h.app.session.activity.cancel(g.id()).unwrap();
    h.step();
    assert_eq!(*told.borrow(), [Some("Exporting".to_string()), None]);
}

#[test]
fn a_window_with_no_host_service_ignores_jobs() {
    let mut h = demo();
    let _g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.step();
    assert_eq!(h.app.awake_told, None);
}

#[test]
fn a_stopped_preview_build_reports_progress_and_failures() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::{Arc, atomic::Ordering};

    let mut h = activity_only();
    let ctx = h.view.ctx.clone();
    for (what, background, failed) in [("", false, 1), ("smart previews", false, 1), ("", true, 0)] {
        let mut build = PreviewBuild::default();
        build.total = 7;
        build.what = what;
        build.background = background;
        build.done.store(3, Ordering::Relaxed);
        build.failed.store(failed, Ordering::Relaxed);
        let build = Arc::new(build);
        h.app.session.preview_build = Some(build.clone());

        h.app.session.execute("library.cancelPreviews", &json!({})).unwrap();
        build.finished.store(true, Ordering::Release);
        h.app.tick_preview_builds(&ctx);

        let toast = h.app.ui.toast.take().expect("a stopped explicit build reports its progress").0;
        let label = if what.is_empty() { "previews" } else { what };
        assert!(toast.starts_with(&format!("Stopped ({label}): 3 photos processed")), "{toast}");
        assert_eq!(toast.contains("1 couldn't be rendered"), failed > 0);
    }
}

/// Given a preview build running and another waiting in line behind it, then the stack shows the running build only,
/// and the waiting one starts by itself, in a frame, when the build ahead of it ends.
#[test]
fn a_task_waiting_in_line_has_no_row_and_starts_when_the_lane_frees() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let build = std::sync::Arc::new(PreviewBuild::default());
    h.app.session.preview_build = Some(build.clone());
    let running = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    let queued = h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    let waiting = queued["queued"].as_u64().expect("it waits");
    assert_eq!(h.app.session.activity.list().len(), 2);
    wait_visible(&mut h);
    assert!(has(&h, &format!("activity:row:{}", running.id())));
    assert!(!has(&h, &format!("activity:row:{waiting}")) && rows(&h) == 1, "a waiting task draws no row");
    // the lane frees with no command asked: the frame loop starts it
    build.finished.store(true, Ordering::Release);
    drop(running);
    let t0 = std::time::Instant::now();
    while h.app.session.activity.list().iter().any(|t| t.id == waiting && t.label == "Building previews")
        && t0.elapsed() < crate::headless::test_wait(T)
    {
        h.step();
        let started = h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &build));
        if started {
            break;
        }
    }
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &build)), "the waiting build started");
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}

/// Given a build that ended and a build waiting behind it, when a command starts the waiting one before the frame that
/// announces the first, then the first one's end is still announced, and once.
#[test]
fn a_build_replaced_by_the_one_waiting_behind_it_is_still_announced() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let first = std::sync::Arc::new(PreviewBuild::default());
    first.done.store(2, Ordering::Relaxed);
    h.app.session.preview_build = Some(first.clone());
    let row = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    first.finished.store(true, Ordering::Release);
    drop(row);
    // a command in the same frame, before the app looks at the finished build
    h.app.session.execute("activity.list", &json!({})).unwrap();
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &first)), "the waiting build replaced it");
    h.step();
    assert!(first.reported.load(Ordering::Relaxed), "its end was announced");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Previews ready for 2 photos"), "{toast}");
    assert!(h.app.session.take_unreported_builds().is_empty());
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}

/// Given a build that ended and a build waiting behind it, when the frame starts the waiting one, then the same frame
/// asks to be drawn again to see how it goes: nothing else repaints an idle window (the list is closed, or Full Screen
/// Preview hides it).
#[test]
fn the_frame_that_starts_a_waiting_build_asks_for_the_next_one() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let first = std::sync::Arc::new(PreviewBuild::default());
    h.app.session.preview_build = Some(first.clone());
    let row = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    first.finished.store(true, Ordering::Release);
    drop(row);
    let ctx = egui::Context::default();
    // (a few empty passes let the context's own first-frame requests go by)
    for _ in 0..4 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }
    assert!(!ctx.has_requested_repaint(), "an idle context asks for nothing");
    h.app.tick_preview_builds(&ctx);
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &first)), "the waiting build started");
    assert!(ctx.has_requested_repaint(), "and the frame asked to look at it again");
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}
