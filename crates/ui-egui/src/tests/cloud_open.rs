//! Folders in cloud storage (#4857): a photo listed from its file-system metadata (an online-only
//! file, catalogued with no size in pixels) is read when it is opened in the loupe, as Reload from
//! Disk reads it, so it gets its size and shows without the user reloading it by hand.

use std::time::Duration;

use lightcraft_catalog::Op;

use crate::headless::Headless;
use crate::tests_fixtures::SyntheticLibrary;

#[test]
fn opening_a_photo_listed_without_a_size_reads_it() {
    let files = SyntheticLibrary::new("cloud-open");
    let mut app = files.app();
    let id = app.session.visible_cloned()[0];
    let p = app.session.catalog.photo(id).unwrap().clone();
    // as a folder walk lists an online-only file: no size in pixels, no content hash
    app.session
        .catalog
        .apply(Op::SetContent {
            id,
            width: 0,
            height: 0,
            file_size: p.file_size,
            content_hash: None,
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        })
        .unwrap();
    let mut h = Headless::new(app, [900.0, 650.0], 1.0);
    let t = Duration::from_secs(20);
    assert_eq!(h.request("ui.set", serde_json::json!({"view": "detail"}), t)["ok"], true);
    let sized = h.step_until(Duration::from_secs(30), |h| h.app.session.catalog.photo(id).is_some_and(|p| p.width > 0 && p.height > 0));
    let p = h.app.session.catalog.photo(id).unwrap();
    assert!(sized, "the loupe read the photo's file and learnt its size: {}×{}", p.width, p.height);
}

/// A read that failed (the file couldn't be fetched: offline) is tried again the next time the photo
/// is opened, and not at every frame while it stays open.
#[test]
fn a_failed_read_on_open_is_tried_again_at_the_next_opening() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let files = SyntheticLibrary::with_photos("cloud-open-retry", 2);
    let mut app = files.app();
    let ids = app.session.visible_cloned();
    let (sizeless, other) = (ids[0], ids[1]);
    let p = app.session.catalog.photo(sizeless).unwrap().clone();
    app.session
        .catalog
        .apply(Op::SetContent {
            id: sizeless,
            width: 0,
            height: 0,
            file_size: p.file_size,
            content_hash: None,
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        })
        .unwrap();
    // every read of the photo's file fails, as when the sync client can't fetch it
    let path = match &p.source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => String::new(),
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let native = app.session.media.file_probe.clone().unwrap();
    let counted = reads.clone();
    app.session.media.file_probe = Some(Arc::new(move |p: &str| {
        if p == path {
            counted.fetch_add(1, Ordering::SeqCst);
            return Err(format!("{p}: offline"));
        }
        native(p)
    }));
    let mut h = Headless::new(app, [900.0, 650.0], 1.0);
    let t = Duration::from_secs(20);
    let select = |h: &mut Headless, id: lightcraft_catalog::PhotoId| {
        let r = h.request("engine.execute", serde_json::json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
        assert_eq!(r["ok"], true, "{r}");
    };
    select(&mut h, sizeless);
    assert_eq!(h.request("ui.set", serde_json::json!({"view": "detail"}), t)["ok"], true);
    assert!(h.step_until(t, |_| reads.load(Ordering::SeqCst) > 0), "the opening read the file");
    // (the reload's activity ends; then nothing more reads it while the photo stays open)
    for _ in 0..40 {
        h.step();
    }
    let after_opening = reads.load(Ordering::SeqCst);
    for _ in 0..20 {
        h.step();
    }
    assert_eq!(reads.load(Ordering::SeqCst), after_opening, "not again while the photo stays open");
    select(&mut h, other);
    h.step();
    select(&mut h, sizeless);
    assert!(h.step_until(t, |_| reads.load(Ordering::SeqCst) > after_opening), "opened again: read again, the first read failed");
}
