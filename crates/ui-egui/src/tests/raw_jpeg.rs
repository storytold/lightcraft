//! Deleting a stacked RAW+JPEG pair, and the JPEGs of pairs, asks first when the setting says so.

use std::time::Duration;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// Two demo photos as a raw and its JPEG, the raw selected.
fn with_pair() -> (Headless, PhotoId, PhotoId) {
    let mut s = lightcraft_engine::Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    for (id, name, kind) in [(ids[0], "DSC_1.NEF", MediaKind::Raw), (ids[1], "DSC_1.JPG", MediaKind::Image)] {
        let mut p = Photo::clone(s.catalog.photo(id).unwrap());
        p.kind = kind;
        p.file_name = name.into();
        p.source = Source::File { path: format!("/shoot/{name}") };
        s.catalog.apply(Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut h = Headless::new(LightcraftApp::new(s, Services::default()), [1200.0, 900.0], 1.0);
    h.settle(T);
    h.app.ui.settings.confirm_delete = true;
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    (h, ids[0], ids[1])
}

fn gone(h: &Headless, id: PhotoId) -> bool {
    h.app.session.catalog.photo(id).unwrap().deleted
}

#[test]
fn deleting_the_jpegs_of_pairs_asks_first() {
    let (mut h, raw, jpg) = with_pair();
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    assert!(!gone(&h, jpg));
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(gone(&h, jpg) && !gone(&h, raw));
}

/// The answer is about the photos asked about: a JPEG stacked with the raw while the question is open stays.
#[test]
fn a_photo_stacked_while_the_question_is_open_is_not_deleted() {
    let (mut h, raw, jpg) = with_pair();
    crate::menubar::run_item(&mut h.app, "photo.delete", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    h.app.run("stack.rawJpegPairs", json!({"all": true})).unwrap();
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(gone(&h, raw) && !gone(&h, jpg));
}
