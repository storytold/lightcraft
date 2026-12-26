//! Assisted Culling reads every photo it is given, which left the window not responding until the
//! last one was read (issue #1251): the photos are read on worker threads under a row of the
//! activity stack, and nothing changes until all of them are.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lightcraft_catalog::{Flag, Op, Photo, PhotoId, Source};
use lightcraft_raster::Rgb32f;
use serde_json::json;

use crate::cull_task::LABEL;
use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);
const PHOTOS: u64 = 12;
/// A read waits at most this long for the drive, so a regression fails instead of hanging.
const GUARD: Duration = Duration::from_secs(20);
const FRAMES: Duration = Duration::from_secs(15);

struct Drive {
    open: Arc<AtomicBool>,
    on_ui: Arc<AtomicUsize>,
}

/// One burst of look-alikes on a drive that answers no read until it is `open`.
fn app_on_a_slow_drive() -> (Headless, Drive) {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    for i in 0..PHOTOS {
        let path = format!("/drive/IMG_{i:04}.arw");
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:04}.arw"), "ARW", 64, 64, "2026-01-01T00:00:00");
        // culling groups a burst by when its photos were taken
        p.captured = Some("2026-01-01T00:00:00".into());
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let drive = Drive { open: Arc::new(AtomicBool::new(false)), on_ui: Arc::new(AtomicUsize::new(0)) };
    let (ui, open, on_ui) = (std::thread::current().id(), drive.open.clone(), drive.on_ui.clone());
    let deadline = Instant::now() + GUARD;
    app.session.media.file_loader = Some(Arc::new(move |_: &str, _, _| {
        if std::thread::current().id() == ui {
            on_ui.fetch_add(1, Ordering::SeqCst);
        }
        while !open.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok((Rgb32f::from_fn(64, 64, |x, _| [x as f32 / 64.0; 3]), Default::default()))
    }));
    (Headless::new(app, [1200.0, 800.0], 1.0), drive)
}

fn ids() -> Vec<u64> {
    (1..=PHOTOS).collect()
}

fn rows(h: &Headless) -> Vec<lightcraft_engine::activity::TaskInfo> {
    h.app.session.activity.list().into_iter().filter(|r| r.kind == lightcraft_engine::cmd::cull::KIND).collect()
}

fn until_done(h: &mut Headless) {
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()), "culling never ended");
}

fn picks(h: &Headless) -> usize {
    h.app.session.catalog.photos().filter(|p| p.flag == Flag::Pick).count()
}

fn scored(h: &Headless) -> usize {
    h.app.session.catalog.photos().filter(|p| p.analysis.is_some()).count()
}

#[test]
fn culling_reads_off_the_ui_thread_and_the_window_goes_on() {
    let (mut h, drive) = app_on_a_slow_drive();
    let t0 = Instant::now();
    let r = h.app.run("photo.analyze", json!({"ids": ids(), "pickBest": true})).unwrap();
    assert_eq!(r, json!({"background": true, "count": PHOTOS}));
    for _ in 0..3 {
        h.step();
    }
    assert!(t0.elapsed() < FRAMES, "the window waited for the files: {:?}", t0.elapsed());
    assert_eq!(scored(&h), 0, "nothing changes before the files are read");
    let row = &rows(&h)[0];
    assert_eq!(row.label, LABEL);
    assert!(row.cancellable);
    assert!(h.app.run("photo.analyze", json!({"ids": ids()})).is_err(), "one at a time");

    drive.open.store(true, Ordering::SeqCst);
    until_done(&mut h);
    assert_eq!(drive.on_ui.load(Ordering::SeqCst), 0, "a file was read on the UI thread");
    assert_eq!((scored(&h), picks(&h)), (PHOTOS as usize, 1));
    assert!(rows(&h).is_empty());
    // one undo step takes the scores and the pick back
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!((scored(&h), picks(&h)), (0, 0));
}

#[test]
fn a_stopped_run_changes_nothing_and_culling_can_start_again() {
    let (mut h, drive) = app_on_a_slow_drive();
    h.app.run("photo.analyze", json!({"ids": ids(), "pickBest": true})).unwrap();
    let row = rows(&h)[0].id;
    h.app.session.activity.cancel(row).unwrap();
    drive.open.store(true, Ordering::SeqCst);
    until_done(&mut h);
    assert_eq!((scored(&h), picks(&h)), (0, 0));
    h.app.run("photo.analyze", json!({"ids": ids(), "pickBest": true})).unwrap();
    until_done(&mut h);
    assert_eq!((scored(&h), picks(&h)), (PHOTOS as usize, 1));
}

/// What changed while the photos were read: a removed photo is left out, and a flag set by hand stays.
#[test]
fn changes_made_while_culling_are_kept() {
    let (mut h, drive) = app_on_a_slow_drive();
    h.app.run("photo.analyze", json!({"ids": ids(), "pickBest": true, "rejectBelow": 0.0})).unwrap();
    h.app.session.catalog.apply(Op::RemovePhoto { id: PhotoId(12) }).unwrap();
    for id in 1..12 {
        h.app.session.catalog.apply(Op::SetFlag { id: PhotoId(id), flag: Flag::Reject }).unwrap();
    }
    drive.open.store(true, Ordering::SeqCst);
    until_done(&mut h);
    assert_eq!((scored(&h), picks(&h)), (11, 0));
}

/// An agent's request gets the command's full answer when culling ends.
#[test]
fn a_control_request_is_answered_when_culling_ends() {
    let (mut h, drive) = app_on_a_slow_drive();
    let rx = h.send("engine.execute", json!({"command": "photo.analyze", "params": {"ids": ids(), "pickBest": true}})).unwrap();
    h.step();
    assert!(rx.try_recv().is_err(), "no answer before the files are read");
    drive.open.store(true, Ordering::SeqCst);
    until_done(&mut h);
    let answer = rx.recv_timeout(T).unwrap();
    assert_eq!(answer["result"]["photos"].as_array().unwrap().len(), PHOTOS as usize, "{answer}");
    assert_eq!(answer["result"]["picked"], 1);
}
