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
