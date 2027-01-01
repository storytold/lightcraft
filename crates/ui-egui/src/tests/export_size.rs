//! The file size at the top of the Export dialog.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);

fn dialog() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h
}

fn bytes(h: &mut Headless) -> u64 {
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some()), "no size");
    h.app.export_size.shown().unwrap().as_ref().unwrap().bytes
}

fn set(h: &mut Headless, change: impl FnOnce(&mut lightcraft_engine::export::ExportOptions)) {
    let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog else { panic!("the dialog closed") };
    change(opts);
    h.step();
}

/// The size follows the settings that change it: the old one goes at once, so it is never shown for other settings, and
/// the file's name and place leave it alone.
#[test]
fn the_size_follows_the_settings_that_change_it() {
    let mut h = dialog();
    let first = bytes(&mut h);
    assert!(crate::control::widget_rect(&h.app, "label:exportFileSize").is_some());
    set(&mut h, |o| o.naming = "{name}-web".into());
    assert!(h.app.export_size.shown().is_some(), "a name doesn't change the size");
    set(&mut h, |o| o.quality = 20);
    assert!(h.app.export_size.shown().is_none(), "the size of the old quality is gone");
    assert!(bytes(&mut h) < first);
}

/// An estimate there was no memory for is tried again, and its size takes the place of the refusal.
#[test]
fn a_retry_replaces_the_refusal_with_a_size() {
    let mut h = dialog();
    let first = bytes(&mut h);
    h.app.export_size.refuse();
    h.step();
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_ok)), "the refusal stays");
    assert_eq!(bytes(&mut h), first);
}

/// Memory that doesn't come free is not waited for forever.
#[test]
fn an_estimate_there_is_never_memory_for_stops_being_tried() {
    let mut h = dialog();
    bytes(&mut h);
    h.app.export_size.refuse();
    assert!(h.app.export_size.retries_pending());
    for _ in 0..20 {
        h.app.export_size.refuse();
    }
    assert!(!h.app.export_size.retries_pending());
}

/// A raw that has only its embedded JPEG is exported once the dialog's checkbox allows it, and has a size from then on.
#[test]
fn a_preview_only_raw_has_a_size_once_its_export_is_allowed() {
    let mut h = dialog();
    bytes(&mut h);
    let id = h.app.session.active().unwrap();
    let only_preview = only_preview(h.app.session.catalog.photo(id).unwrap());
    h.app.session.catalog.apply(only_preview).unwrap();
    h.step();
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_err)), "nothing would be written");
    set(&mut h, |o| o.allow_preview_only = true);
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_ok)), "no size: {:?}", h.app.export_size.shown());
}

/// One photo of a large batch can refuse the whole export, also one that isn't rendered for the estimate.
#[test]
fn an_estimate_starts_over_when_any_photo_turns_out_to_have_only_a_preview() {
    use lightcraft_engine::export::{ExportFormat, ExportOptions, sampled_photos, size_inputs};
    let mut s = lightcraft_engine::Session::with_demo();
    let ids = s.visible().to_vec();
    let id = *ids.iter().find(|id| sampled_photos(&ids).all(|sampled| sampled != **id)).unwrap();
    let (rendered, copied) = (ExportOptions::default(), ExportOptions { format: ExportFormat::Original, ..Default::default() });
    let before = [&rendered, &copied].map(|o| size_inputs(&s, &ids, o));
    let mut found = only_preview(s.catalog.photo(id).unwrap());
    s.catalog.apply(found.clone()).unwrap();
    let now = size_inputs(&s, &ids, &rendered);
    assert_ne!(now, before[0]);
    // another such file at its place, of the same size
    if let lightcraft_catalog::Op::SetContent { content_hash, .. } = &mut found {
        *content_hash = Some("b".into());
    }
    s.catalog.apply(found).unwrap();
    assert_ne!(size_inputs(&s, &ids, &rendered), now);
    assert_eq!(size_inputs(&s, &ids, &copied), before[1], "a copy asks for nothing");
}

/// The photo turns out to be a raw with only its embedded JPEG.
fn only_preview(p: &lightcraft_catalog::Photo) -> lightcraft_catalog::Op {
    lightcraft_catalog::Op::SetContent {
        id: p.id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: Some("a".into()),
        preview_only: Some("Nikon High Efficiency NEF".into()),
        preview_checked: lightcraft_catalog::APP_VERSION.into(),
    }
}

/// Changes to other photos, such as background work makes all the time, leave the size alone.
#[test]
fn only_a_change_to_the_exported_photos_starts_over() {
    let mut h = dialog();
    bytes(&mut h);
    let exported = h.app.session.active().unwrap();
    let other = h.app.session.visible().iter().copied().find(|id| *id != exported).unwrap();
    h.app.session.catalog.apply(lightcraft_catalog::Op::SetRating { id: other, rating: 4 }).unwrap();
    h.step();
    assert!(h.app.export_size.shown().is_some(), "another photo's rating");
    h.app.session.catalog.apply(lightcraft_catalog::Op::SetRating { id: exported, rating: 4 }).unwrap();
    h.step();
    assert!(h.app.export_size.shown().is_none(), "the rating is written into this file");
}

/// The Export dialog on two photos whose originals are `one.jpg` and `two.jpg` in `dir`, with only those `on_disk`
/// there. Returns the dialog and the bytes of an original.
fn two_originals(dir: &std::path::Path, on_disk: &[&str], online_only: fn(&std::path::Path) -> bool) -> (Headless, Vec<u8>) {
    std::fs::create_dir_all(dir).unwrap();
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    session.media.online_only = online_only;
    let ids: Vec<lightcraft_catalog::PhotoId> = session.visible().iter().copied().take(2).collect();
    let jpeg = lightcraft_engine::export::export_photo(&mut session, ids[0], &Default::default(), 1).unwrap().bytes;
    for name in on_disk {
        std::fs::write(dir.join(name), &jpeg).unwrap();
    }
    for (id, name) in ids.iter().zip(["one.jpg", "two.jpg"]) {
        session
            .catalog
            .apply(lightcraft_catalog::Op::Relink {
                id: *id,
                file_name: name.into(),
                source: lightcraft_catalog::Source::File { path: dir.join(name).to_string_lossy().into_owned() },
                format: None,
                kind: None,
            })
            .unwrap();
    }
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(T);
    h.app.run("library.select", json!({"ids": ids.iter().map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    h.app.run("dialog.export", json!({})).unwrap();
    (h, jpeg)
}

/// An original that comes back, as when a drive is plugged in again, gets its size without any change to the photo,
/// the second of a batch as much as the first.
#[test]
fn a_reconnected_original_gets_its_size() {
    let dir = std::env::temp_dir().join(format!("lc-export-size-{}", std::process::id()));
    let (mut h, jpeg) = two_originals(&dir, &["one.jpg"], |_| false);
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_err)), "no file, no size");
    std::fs::write(dir.join("two.jpg"), jpeg).unwrap();
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_ok)), "the refusal stays");
    let _ = std::fs::remove_dir_all(dir);
}

/// An online-only original that is downloaded keeps its path and stays there, so only asking again finds out.
#[test]
fn a_downloaded_original_gets_its_size() {
    let dir = std::env::temp_dir().join(format!("lc-export-cloud-{}", std::process::id()));
    // (both there from the start: a file that turns up would start the estimate over)
    let (mut h, _) = two_originals(&dir, &["one.jpg", "two.jpg"], |file| file.with_extension("cloud").is_file());
    std::fs::write(dir.join("one.cloud"), []).unwrap();
    std::fs::write(dir.join("two.cloud"), []).unwrap();
    let measured = |h: &Headless| h.app.export_size.shown().and_then(|size| size.as_ref().ok()).map(|size| size.sampled);
    assert!(h.step_until(T, |h| h.app.export_size.shown().is_some_and(Result::is_err)), "online only, no size");
    std::fs::remove_file(dir.join("one.cloud")).unwrap();
    assert!(h.step_until(T, |h| measured(h) == Some(1)), "the refusal stays");
    // the second is still left out of a size that is shown
    std::fs::remove_file(dir.join("two.cloud")).unwrap();
    assert!(h.step_until(T, |h| measured(h) == Some(2)), "the second photo is left out");
    let _ = std::fs::remove_dir_all(dir);
}

/// A render can't be stopped once begun, so the next estimate waits for it rather than encode beside it.
#[test]
fn an_estimate_waits_for_the_stopped_one() {
    let mut h = dialog();
    bytes(&mut h);
    let stopped = h.app.export_size.occupy();
    set(&mut h, |o| o.quality = 20);
    let beside = h.step_until(Duration::from_secs(3), |h| h.app.export_size.shown().is_some());
    assert!(!beside, "rendered beside the stopped one");
    drop(stopped);
    bytes(&mut h);
}

/// A screen reader gets the reason the tooltip gives.
#[test]
fn the_reason_is_read_with_the_size() {
    let mut h = dialog();
    set(&mut h, |o| o.format = lightcraft_engine::export::ExportFormat::Original);
    bytes(&mut h);
    h.view.ctx.enable_accesskit();
    h.step();
    let tree = h.view.accesskit.as_ref().expect("an accessibility tree");
    let read = |n: &egui::accesskit::Node| n.value().is_some_and(|v| v.contains("1 photo · about") && v.contains("XMP sidecars"));
    assert!(tree.nodes.iter().any(|(_, n)| read(n)));
}

/// A size the MB figure would round up to 1024 reads in GB.
#[test]
fn no_size_reads_as_1024_mb() {
    for bytes in [(1 << 30) - 1, (1 << 30) - 40_000] {
        assert!(crate::panels::right::human_size(bytes).ends_with(" GB"), "{bytes}");
    }
}

/// Closing the dialog drops the estimate with its render, in the full-screen preview too.
#[test]
fn closing_the_dialog_drops_the_estimate() {
    for full_screen in [false, true] {
        let mut h = dialog();
        bytes(&mut h);
        if full_screen {
            h.app.run("view.fullScreenPreview", json!({})).unwrap();
        }
        h.app.ui.dialog = None;
        h.step();
        h.step();
        assert!(h.app.export_size.shown().is_none(), "full screen: {full_screen}");
    }
}

/// The Export dialog on three photos in `dir`, in a grid sorted by file name. They are small: a demo photo is generated at
/// its full size for an export, which takes minutes of a small machine's time for each that no other test uses.
fn batch(dir: &std::path::Path) -> Headless {
    let files = ["a.png", "b.png", "c.png"].map(|name| dir.join(name));
    for (file, shade) in files.iter().zip([40, 120, 200]) {
        let image = lightcraft_raster::Rgba8::filled(60, 40, [shade, 90, 90, 255]);
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
        std::fs::write(file, png).unwrap();
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": files})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(T);
    h.app.run("library.sort", json!({"key": "fileName", "ascending": true})).unwrap();
    let ids: Vec<u64> = h.app.session.visible().iter().map(|id| id.0).collect();
    assert_eq!(ids.len(), 3);
    h.app.run("library.select", json!({"ids": ids})).unwrap();
    h.app.run("dialog.export", json!({})).unwrap();
    h
}

/// Ordering a batch takes a pass over the whole grid, so a frame that changes nothing keeps the order, and a sort drops
/// it. One photo has none to work out.
#[test]
fn the_order_of_a_batch_is_kept_until_the_grid_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = batch(dir.path());
    bytes(&mut h);
    let first = h.app.export_size.order().expect("an order");
    h.step();
    assert!(std::sync::Arc::ptr_eq(&first, &h.app.export_size.order().unwrap()), "ordered again");
    h.app.run("library.sort", json!({"key": "fileName", "ascending": false})).unwrap();
    h.step();
    let sorted = h.app.export_size.order().unwrap();
    assert!(sorted.iter().eq(first.iter().rev()), "{sorted:?} after {first:?}");
    let mut h = dialog();
    bytes(&mut h);
    assert!(h.app.export_size.order().is_none(), "one photo was ordered");
}

/// A batch is projected from its first photo, so sorting the grid while the dialog is open starts over.
#[test]
fn sorting_the_grid_starts_a_batch_over() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = batch(dir.path());
    bytes(&mut h);
    h.app.run("library.sort", json!({"key": "fileName", "ascending": false})).unwrap();
    h.step();
    assert!(h.app.export_size.shown().is_none(), "the size projected from the old first photo is gone");
    bytes(&mut h);
}
