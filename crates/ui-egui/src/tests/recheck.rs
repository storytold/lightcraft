//! Issue #662: opening a library rechecks its preview-only raws in the background.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::json;

use crate::LightcraftApp;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An app on a library at `dir/lib` with one photo whose preview-only flag an older version set.
fn app_with_stale_photo(dir: &Path) -> (LightcraftApp, PhotoId) {
    app_with_stale_file(dir, false)
}

fn app_with_stale_raw(dir: &Path) -> (LightcraftApp, PhotoId) {
    app_with_stale_file(dir, true)
}

fn app_with_stale_file(dir: &Path, raw: bool) -> (LightcraftApp, PhotoId) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("files")).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, 50, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    let file = dir.join(if raw { "files/one.dng" } else { "files/one.png" });
    let bytes = if raw {
        // Our procedural pixels, written as a real, developable linear DNG.
        let rgb: Vec<_> = img.data.iter().flat_map(|pixel| pixel[..3].iter().map(|v| f32::from(*v) / 255.0)).collect();
        lightcraft_raw::write_rendered_dng(16, 12, &rgb, &lightcraft_color::SRGB, &Default::default(), None).unwrap()
    } else {
        lightcraft_engine::export::encode_image(&img, &o).unwrap()
    };
    std::fs::write(&file, bytes).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(dir.join("lib"), false).unwrap();
    let r = session.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let p = session.catalog.photo(id).unwrap().clone();
    session
        .catalog
        .apply(Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("Cr3 files are not decoded yet".into()),
            preview_checked: "0.5.0".into(),
            duration: None,
        })
        .unwrap();
    (LightcraftApp::new(session, Default::default()), id)
}

#[test]
fn opening_a_library_rechecks_stale_preview_only_raws_in_the_background() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-recheck-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    let ctx = egui::Context::default();
    crate::recheck::tick(&mut app);
    // it shows in the activity stack while it runs
    let rows = app.session.activity.list();
    assert!(rows.iter().any(|r| r.kind == "recheck" && r.label == crate::recheck::LABEL), "{rows:?}");
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.session.activity.list().iter().all(|r| r.kind != "recheck"), "the row goes with the task");
    let p = app.session.catalog.photo(id).unwrap();
    assert_eq!(p.preview_only, None);
    assert!(p.develops_raw());
    assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t == "1 raw can now be developed from its raw data"), "{:?}", app.ui.toast);
    // once per opened library
    app.ui.toast = None;
    crate::recheck::tick(&mut app);
    assert!(app.tasks.is_empty());
}

/// A failed preview upgrade leaves the old interpretation usable and explains why no recovery was announced.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn recheck_reports_a_deferred_orf_preview_upgrade() {
    use lightcraft_engine::smart;
    use std::sync::Arc;
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-recheck-offline-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    let s = &mut app.session;
    let photo = s.catalog.photo(id).unwrap().clone();
    s.catalog
        .apply(Op::Relink { id, source: photo.source.clone(), file_name: photo.file_name.clone(), format: Some("ORF".into()), kind: None })
        .unwrap();
    let path = smart::sharded_file_path(s.media.smart_dir.as_ref().unwrap(), s.catalog.photo(id).unwrap());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let proxy = smart::encode(&lightcraft_raster::Rgb32f::filled(16, 12, [0.2; 3]), Some(&Default::default())).unwrap();
    std::fs::write(&path, &proxy).unwrap();
    // Another stale raw in the same pass can be upgraded without replacing a proxy.
    let mut second = (*photo).clone();
    second.id = s.catalog.alloc_photo_id();
    second.file_name = "two.dng".into();
    let other = dir.0.join("files/two.dng");
    std::fs::copy(dir.0.join("files/one.dng"), &other).unwrap();
    second.source = lightcraft_catalog::Source::File { path: other.to_string_lossy().into_owned() };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(second) }).unwrap();
    let native = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(Arc::new(move |path| {
        let mut info = native(path)?;
        if path.ends_with("one.dng") {
            info.format = "ORF".into();
        }
        Ok(info)
    }));
    s.media.file_loader = Some(Arc::new(|_, _, _| Err("original disconnected".into())));
    let ctx = egui::Context::default();
    crate::recheck::tick(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t.contains("Smart Previews")), "{:?}", app.ui.toast);
    assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t.contains("1 raw can now be developed")), "{:?}", app.ui.toast);
    assert!(app.session.catalog.photo(id).unwrap().preview_only_stale());
    assert_eq!(std::fs::read(path).unwrap(), proxy);
}

/// A result for a library that was closed meanwhile is dropped, not applied to the new one.
#[test]
fn recheck_result_is_dropped_after_switching_libraries() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-recheck-switch-{}", std::process::id())));
    let (mut app, id) = app_with_stale_photo(&dir.0);
    let ctx = egui::Context::default();
    crate::recheck::tick(&mut app);
    app.run("app.openLibrary", json!({"path": dir.0.join("other").to_string_lossy()})).unwrap();
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.ui.toast.is_none(), "{:?}", app.ui.toast);
    assert!(app.session.catalog.photo(id).is_none(), "the other library is untouched");
}

/// The notice's Reload from Disk re-reads the file in the background (a row in the activity stack,
/// the window not waiting for the decode) and says what came of it.
#[test]
fn notice_reload_button_rereads_the_file() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-recheck-reload-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    let ctx = egui::Context::default();
    crate::panels::edit::reload_preview_only(&mut app, &ctx, id);
    let rows = app.session.activity.list();
    let row = rows.iter().find(|r| r.kind == "reload").unwrap_or_else(|| panic!("no reload row: {rows:?}"));
    assert_eq!(row.label, crate::reload::LABEL);
    assert!(row.cancellable);
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.session.activity.list().iter().all(|r| r.kind != "reload"), "the row goes with the task");
    assert_eq!(app.session.catalog.photo(id).unwrap().preview_only, None);
    assert!(app.session.catalog.photo(id).unwrap().develops_raw());
    assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t == "This raw is now developed from its raw data"), "{:?}", app.ui.toast);
    // one undo step
    assert_eq!(app.session.undo.last().map(|u| u.label.as_str()), Some("Reload Changed Files"));
}

#[test]
fn review_grouped_reload_reports_a_cleared_preview_only_copy() {
    for relink in [false, true] {
        let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-grouped-{relink}-{}", std::process::id())));
        let (mut app, id) = app_with_stale_raw(&dir.0);
        let r = app.session.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
        let copy = PhotoId(r["ids"][0].as_u64().unwrap());
        let p = app.session.catalog.photo(id).unwrap().clone();
        app.session
            .catalog
            .apply(Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: None,
                preview_checked: String::new(),
                duration: None,
            })
            .unwrap();
        let ctx = egui::Context::default();
        assert_eq!(app.run("photo.reload", json!({"ids": [id.0, copy.0]})).unwrap()["count"], 1);
        if relink {
            let lightcraft_catalog::Source::File { path } = app.session.catalog.photo(copy).unwrap().source.clone() else { panic!("file photo") };
            app.session.execute("photo.relink", &json!({"id": copy.0, "path": path})).unwrap();
        }
        assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
        assert!(app.session.catalog.photo(copy).unwrap().preview_only.is_none());
        assert!(app.session.catalog.photo(copy).unwrap().develops_raw());
        if relink {
            assert!(app.ui.toast.is_none(), "Reload must not claim a recovery performed by Relink: {:?}", app.ui.toast);
        } else {
            assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t == "This raw is now developed from its raw data"), "{:?}", app.ui.toast);
        }
    }
}

#[test]
fn a_negative_reload_notice_requires_an_accepted_probe_even_when_unchanged() {
    for case in ["unchanged", "relinked", "unreadable"] {
        let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-negative-{case}-{}", std::process::id())));
        let (mut app, id) = app_with_stale_raw(&dir.0);
        let file = dir.0.join("files/preview.dng");
        std::fs::copy(dir.0.join("files/one.dng"), &file).unwrap();
        let native = app.session.media.file_probe.clone().unwrap();
        app.session.media.file_probe = Some(std::sync::Arc::new(move |path| {
            let mut info = native(path)?;
            // Simulate a decoder that can only use this raw's embedded preview.
            if path.ends_with("preview.dng") {
                info.preview_only = Some("unsupported raw variant".into());
            }
            Ok(info)
        }));
        let relink = json!({"id": id.0, "path": file.to_string_lossy()});
        if case != "relinked" {
            app.session.execute("photo.relink", &relink).unwrap();
        }
        if case == "unreadable" {
            std::fs::remove_file(&file).unwrap();
        }
        app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
        if case == "relinked" {
            app.session.execute("photo.relink", &relink).unwrap();
        }
        let before = app.session.catalog.photo(id).unwrap().clone();
        let undo = app.session.undo.len();
        let ctx = egui::Context::default();
        app.install_framework(&ctx);
        ctx.enable_accesskit();
        let frame = ctx.run_pass(Default::default(), |ctx| {
            assert!(crate::tasks::wait(&mut app, ctx, Duration::from_secs(10)));
        });
        assert_eq!(app.session.catalog.photo(id).unwrap(), &before);
        assert_eq!(app.session.undo.len(), undo, "none of these Reloads changes the catalog");
        let notice = app.ui.toast.as_ref().map(|(text, _, _)| text.as_str());
        match case {
            "unreadable" => {
                assert!(notice.is_some_and(|text| text.starts_with("Could not read this photo.") && text.contains("preview.dng")), "{notice:?}");
                assert_eq!(live_toast_nodes(&mut app, &ctx), 1, "one live node announces the failure");
            }
            "unchanged" => assert_eq!(notice, Some("This raw variant still can't be decoded")),
            _ => assert_eq!(notice, None, "{case}"),
        }
        frame.drop_without_applying_deltas();
    }
}

/// Reload from Disk on a selection returns at once and reads the files on a worker thread; `wait`
/// runs it in place; a cancelled reload changes nothing it didn't read.
#[test]
fn reload_of_a_selection_runs_in_the_background() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-sel-{}", std::process::id())));
    let (mut app, id) = app_with_stale_photo(&dir.0);
    let ctx = egui::Context::default();
    app.session.selection = lightcraft_engine::Selection { ids: vec![id], active: Some(id) };
    let r = app.run("photo.reload", json!({})).unwrap();
    assert_eq!(r, json!({"background": true, "count": 1}));
    assert!(app.tasks.is_running(crate::reload::LABEL));
    assert!(app.session.activity.list().iter().any(|r| r.kind == "reload"));
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert_eq!(app.session.catalog.photo(id).unwrap().preview_only, None);

    // agents can wait for the result: the engine's reply, nothing left running
    let r = app.run("photo.reload", json!({"ids": [id.0], "wait": true})).unwrap();
    assert!(r.get("reloaded").is_some(), "{r}");
    assert!(app.tasks.is_empty());

    // cancelled before any file is read: nothing changes
    let p = app.session.catalog.photo(id).unwrap().clone();
    app.session
        .catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("Cr3 files are not decoded yet".into()),
            preview_checked: "0.5.0".into(),
            duration: None,
        })
        .unwrap();
    let items = lightcraft_engine::cmd::reload::plan(&mut app.session, &json!({"ids": [id.0]})).unwrap();
    let probe = lightcraft_engine::cmd::reload::file_probe(&app.session);
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    let results = lightcraft_engine::cmd::reload::probe(probe.as_ref(), &items, &cancelled, &|_| {});
    assert!(lightcraft_engine::cmd::reload::apply(&mut app.session, items, results).unwrap().reloaded.is_empty());
    assert!(app.session.catalog.photo(id).unwrap().preview_only.is_some());
}

/// With no photo selected the command is refused at once, as before (no task, no row).
#[test]
fn reload_with_nothing_selected_starts_nothing() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-none-{}", std::process::id())));
    let (mut app, _) = app_with_stale_photo(&dir.0);
    app.session.selection = lightcraft_engine::Selection::default();
    let _ = app.run("photo.reload", json!({}));
    assert!(app.tasks.is_empty());
    assert!(app.session.activity.list().iter().all(|r| r.kind != "reload"));
}

/// Two Reloads of the same photo overlap: the first is held after reading the original file, the
/// file is replaced and a second Reload finishes. The first one finishing afterwards must not put
/// back the old dimensions and content hash.
#[test]
fn an_older_reload_does_not_replace_a_newer_one() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-order-{}", std::process::id())));
    let (mut app, id) = app_with_stale_photo(&dir.0);
    let ctx = egui::Context::default();
    let native = app.session.media.file_probe.clone().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    // (the first probe has read its file, the first probe may return)
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let (worker_gate, worker_calls) = (gate.clone(), calls.clone());
    app.session.media.file_probe = Some(Arc::new(move |path| {
        let info = native(path);
        if worker_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let mut state = worker_gate.0.lock().unwrap();
            state.0 = true;
            worker_gate.1.notify_all();
            let _ = worker_gate.1.wait_timeout_while(state, Duration::from_secs(10), |s| !s.1).unwrap();
        }
        info
    }));
    app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
    let (state, _) = gate.1.wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(5), |s| !s.0).unwrap();
    assert!(state.0, "the first reload read the original file");
    drop(state);

    // an external editor saves new pixels and the user reloads again
    let image = lightcraft_raster::Rgba8::from_fn(40, 20, |x, y| [(x * 3) as u8, (y * 5) as u8, 90, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(dir.0.join("files/one.png"), lightcraft_engine::export::encode_image(&image, &o).unwrap()).unwrap();
    app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.session.catalog.photo(id).is_some_and(|p| (p.width, p.height) != (40, 20)) {
        crate::tasks::poll(&mut app, &ctx);
        assert!(std::time::Instant::now() < deadline, "the second reload finishes while the first is held");
        std::thread::sleep(Duration::from_millis(5));
    }
    let newer_hash = app.session.catalog.photo(id).unwrap().content_hash.clone();

    // the first reload finishes last
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    let after = app.session.catalog.photo(id).unwrap();
    assert_eq!((after.width, after.height), (40, 20), "the older reload put back the old dimensions");
    assert_eq!(after.content_hash, newer_hash);
}

/// A background Reload commits like the command: with automatic XMP writing on, metadata the file
/// newly gives (here GPS) reaches the sidecar too.
#[test]
fn a_background_reload_writes_the_sidecar_with_auto_write_on() {
    use std::sync::Arc;
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-xmp-{}", std::process::id())));
    let (mut app, id) = app_with_stale_photo(&dir.0);
    let ctx = egui::Context::default();
    app.run("library.xmpPreferences", json!({"autoWrite": true})).unwrap();
    app.run("photo.rate", json!({"ids": [id.0], "rating": 1})).unwrap();
    let sidecar = dir.0.join("files/one.xmp");
    assert!(!std::fs::read_to_string(&sidecar).unwrap().contains("GPSLatitude"));
    let native = app.session.media.file_probe.clone().unwrap();
    app.session.media.file_probe = Some(Arc::new(move |path| {
        let mut info = native(path)?;
        // GPS the catalog doesn't have yet (as for a photo catalogued by an older version)
        info.meta.gps = Some((41.0, 2.0));
        Ok(info)
    }));
    let r = app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["background"], true);
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert_eq!(app.session.catalog.photo(id).unwrap().meta.gps, Some((41.0, 2.0)));
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("GPSLatitude"), "the sidecar was not written");
}

/// Bad `ids` are refused naming the command once, as the engine's own reply does (`wait: true`).
#[test]
fn reload_with_bad_ids_names_the_command() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-bad-{}", std::process::id())));
    let (mut app, _) = app_with_stale_photo(&dir.0);
    let background = app.run("photo.reload", json!({"ids": "x"})).unwrap_err();
    let waited = app.run("photo.reload", json!({"ids": "x", "wait": true})).unwrap_err();
    assert_eq!(background, waited);
    assert!(background.contains("`photo.reload`"), "{background}");
    assert!(!background.contains("``") && !background.starts_with("photo.reload:"), "{background}");
}

/// A Reload stopped from the activity stack before its file was read says nothing (the raw wasn't
/// tried again); one stopped after the file was read still says what came of it.
#[test]
fn a_cancelled_reload_reports_only_what_it_did() {
    use std::sync::{Arc, Condvar, Mutex};
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-cancel-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    let ctx = egui::Context::default();
    let native = app.session.media.file_probe.clone().unwrap();
    for read in [false, true] {
        // (the probe has started, the probe may return)
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let worker_gate = gate.clone();
        let native = native.clone();
        app.session.media.file_probe = Some(Arc::new(move |path| {
            let mut state = worker_gate.0.lock().unwrap();
            state.0 = true;
            worker_gate.1.notify_all();
            let _ = worker_gate.1.wait_timeout_while(state, Duration::from_secs(10), |s| !s.1).unwrap();
            // a read the cancel stopped comes back as an error, as a file not reached does
            if read { native(path) } else { Err(format!("{path}: cancelled")) }
        }));
        app.ui.toast = None;
        app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
        let (state, _) = gate.1.wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(5), |s| !s.0).unwrap();
        assert!(state.0, "the reload started reading");
        drop(state);
        let row = app.session.activity.list().into_iter().find(|r| r.kind == "reload").unwrap();
        app.session.activity.cancel(row.id).unwrap();
        gate.0.lock().unwrap().1 = true;
        gate.1.notify_all();
        assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
        if read {
            assert_eq!(app.session.catalog.photo(id).unwrap().preview_only, None);
            assert!(app.session.catalog.photo(id).unwrap().develops_raw());
            assert!(app.ui.toast.as_ref().is_some_and(|(t, _, _)| t == "This raw is now developed from its raw data"), "{:?}", app.ui.toast);
        } else {
            assert!(app.session.catalog.photo(id).unwrap().preview_only.is_some());
            assert!(app.ui.toast.is_none(), "a cancelled reload reported {:?}", app.ui.toast);
        }
    }
}

/// Show the current toast for a frame and count the polite live nodes in the tree that carry its text.
fn live_toast_nodes(app: &mut LightcraftApp, ctx: &egui::Context) -> usize {
    let text = app.ui.toast.as_ref().map(|(text, _, _)| text.clone()).expect("a toast is showing");
    app.canvas_rect = Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0)));
    let mut frame = ctx.run_pass(Default::default(), |ctx| crate::panels::toast(app, ctx));
    let tree = frame.platform_output.accesskit_update.take().expect("AccessKit is on");
    frame.drop_without_applying_deltas();
    tree.nodes.iter().filter(|(_, node)| node.live() == Some(egui::accesskit::Live::Polite) && node.value() == Some(text.as_str())).count()
}

/// Reload from Disk says which files it couldn't read, however many photos it was asked for.
#[test]
fn reload_reports_the_photos_it_could_not_read() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-failed-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    let r = app.session.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    std::fs::remove_file(dir.0.join("files/one.dng")).unwrap();
    app.run("photo.reload", json!({"ids": [id.0, copy.0]})).unwrap();
    let ctx = egui::Context::default();
    app.install_framework(&ctx);
    ctx.enable_accesskit();
    let frame = ctx.run_pass(Default::default(), |ctx| {
        assert!(crate::tasks::wait(&mut app, ctx, Duration::from_secs(10)));
    });
    let notice = app.ui.toast.as_ref().map(|(text, _, _)| text.as_str());
    assert!(notice.is_some_and(|text| text.starts_with("Could not read 2 photos.") && text.contains("one.dng")), "{notice:?}");
    assert_eq!(live_toast_nodes(&mut app, &ctx), 1, "one live node announces the failure");
    frame.drop_without_applying_deltas();
}

#[test]
fn returning_from_the_external_editor_reports_a_file_it_could_not_read() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-reload-external-{}", std::process::id())));
    let (mut app, id) = app_with_stale_raw(&dir.0);
    app.ui.external_edits = vec![id.0];
    let file = dir.0.join("files/one.dng");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let ctx = egui::Context::default();
    app.install_framework(&ctx);
    // one return to the window → the toast it raised
    let mut return_to_app = || {
        app.ui.toast = None;
        app.ui.was_focused = false;
        let input = egui::RawInput { focused: true, ..Default::default() };
        ctx.run_pass(input, |ctx| app.check_external_editor(ctx)).drop_without_applying_deltas();
        app.ui.toast.as_ref().map(|(text, _, _)| text.clone())
    };
    let reported = |notice: &Option<String>| notice.as_ref().is_some_and(|text| text.starts_with("Could not read this photo."));
    let notice = return_to_app();
    assert!(reported(&notice), "{notice:?}");
    let notice = return_to_app();
    assert!(notice.is_none(), "reported again: {notice:?}");
    std::fs::write(&file, bytes).unwrap();
    let notice = return_to_app();
    assert!(!notice.as_ref().is_some_and(|text| text.starts_with("Could not read")), "{notice:?}");
    std::fs::remove_file(&file).unwrap();
    let notice = return_to_app();
    assert!(reported(&notice), "{notice:?}");
}

#[test]
fn a_rendered_replacement_gets_no_raw_recovery_notice() {
    for (reload, raw) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = Dir(std::env::temp_dir().join(format!("lc-ui-recheck-rendered-{reload}-{raw}-{}", std::process::id())));
        let (mut app, id) = app_with_stale_file(&dir.0, raw);
        if raw {
            let photo = app.session.catalog.photo(id).unwrap();
            assert_eq!(photo.kind, lightcraft_catalog::MediaKind::Raw);
            let img = lightcraft_raster::Rgba8::from_fn(16, 12, |_, _| [12, 34, 56, 255]);
            let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
            let png = lightcraft_engine::export::encode_image(&img, &o).unwrap();
            std::fs::write(dir.0.join("files/one.dng"), png).unwrap();
        }
        let ctx = egui::Context::default();
        if reload {
            crate::panels::edit::reload_preview_only(&mut app, &ctx, id);
        } else {
            crate::recheck::tick(&mut app);
        }
        assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
        let photo = app.session.catalog.photo(id).unwrap();
        assert_eq!(photo.kind, lightcraft_catalog::MediaKind::Image);
        assert!(photo.preview_only.is_none() && !photo.develops_raw());
        assert!(app.ui.toast.is_none(), "{reload}/{raw}: {:?}", app.ui.toast);
    }
}

/// Several raws that stay as they were for different reasons: the notice tells each one's own, and a shared one once.
#[test]
fn the_notice_of_raws_that_stay_preview_only_tells_every_reason() {
    let text = |second: &str| crate::app::still_preview_only(&[("one.dng".into(), "disk full".into()), ("two.dng".into(), second.into())]);
    let differs = text("read interrupted");
    assert!(differs.contains("one.dng: disk full") && differs.contains("two.dng: read interrupted"), "{differs:?}");
    let shared = text("disk full");
    assert_eq!(shared.matches("disk full").count(), 1, "{shared:?}");
}

/// Locate relinks a raw even when it, or a copy of it already at that file, can't be switched to its raw data yet: the
/// window names the one that stays as it was, and why (issue #7342). A copy can be there under another path, where a
/// reload of the located photo leaves it alone.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn locating_a_raw_names_the_photo_that_stays_preview_only() {
    use std::sync::Arc;
    for of_copy in [false, true] {
        let dir = Dir(std::env::temp_dir().join(format!("lc-ui-relink-held-{of_copy}-{}", std::process::id())));
        let (mut app, id) = app_with_stale_raw(&dir.0);
        let s = &mut app.session;
        let stale = s.catalog.photo(id).unwrap().clone();
        let copy = of_copy.then(|| {
            let r = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
            // the photo itself is developed already
            let (width, height, file_size, content_hash) = (stale.width, stale.height, stale.file_size, stale.content_hash.clone());
            let ready =
                Op::SetContent { id, width, height, file_size, content_hash, preview_only: None, preview_checked: String::new(), duration: None };
            s.catalog.apply(ready).unwrap();
            PhotoId(r["ids"][0].as_u64().unwrap())
        });
        // the raw's own Smart Preview is damaged, and the original can't be read to replace it
        let mut sensor = (*stale).clone();
        sensor.preview_only = None;
        let proxy = lightcraft_engine::smart::sharded_file_path(s.media.smart_dir.as_ref().unwrap(), &sensor);
        std::fs::create_dir_all(proxy.parent().unwrap()).unwrap();
        std::fs::write(&proxy, "damaged").unwrap();
        // (a relink reads a film recipe for the copies at its file too)
        let native = s.media.file_probe.clone().unwrap();
        s.media.file_probe = Some(Arc::new(move |path| {
            let mut info = native(path)?;
            info.meta.fuji_recipe_known = true;
            let row = lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Provia".into() };
            info.meta.fuji_recipe = Some(lightcraft_meta::FujiRecipe { rows: vec![row] });
            Ok(info)
        }));
        let loader = s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
        let linked = dir.0.join("files/two.dng");
        std::fs::hard_link(dir.0.join("files/one.dng"), &linked).unwrap();

        app.run("photo.relink", json!({"id": id.0, "path": linked.to_string_lossy()})).unwrap();
        let held = app.session.catalog.photo(copy.unwrap_or(id)).unwrap().clone();
        assert!(held.preview_only.is_some());
        let toast = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
        let name = held.copy_name.as_ref().map_or_else(|| "two.dng ".to_string(), |copy| format!("one.dng ({copy}) "));
        assert!(toast.starts_with(&name) && toast.contains("sensor read interrupted"), "{of_copy}: {toast:?}");

        // the photo it names is the one a reload switches, once the original can be read
        app.session.media.file_loader = loader;
        app.run("photo.reload", json!({"ids": [held.id.0], "wait": true})).unwrap();
        assert!(app.session.catalog.photo(held.id).unwrap().develops_raw(), "{of_copy}");
        app.run("photo.relink", json!({"id": id.0, "path": linked.to_string_lossy()})).unwrap();
        assert!(app.ui.toast.take().is_none_or(|t| !t.0.contains("not yet developed")), "{of_copy}");
    }
}
