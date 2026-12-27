//! The import review's file list is shared, not copied, from frame to frame: the dialog host clones and compares the
//! whole dialog every frame, and a review can list tens of thousands of files (issue #5354).

use lightcraft_engine::import::ImportCandidate;

use crate::dialogs::import::ImportDialog;
use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

fn listed(h: &Headless) -> std::sync::Arc<Vec<ImportCandidate>> {
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the review closed: {:?}", h.app.ui.dialog) };
    std::sync::Arc::clone(&opts.candidates)
}

#[test]
fn a_frame_of_the_import_review_keeps_its_file_list_in_place() {
    let candidates: Vec<ImportCandidate> =
        (0..200).map(|i| ImportCandidate { path: format!("card/IMG_{i:04}.jpg"), format: "JPEG".into(), ..Default::default() }).collect();
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(ImportDialog::new(candidates)) });
    h.step();
    let before = listed(&h);
    h.step();
    h.step();
    // `before` keeps the first list alive, so a copy made by a later frame cannot reuse its address.
    assert!(std::sync::Arc::ptr_eq(&listed(&h), &before), "a frame made a new copy of the file list");
}
