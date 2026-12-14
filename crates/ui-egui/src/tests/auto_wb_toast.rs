//! A command that keeps an Auto white balance because a photo's pixels did not load says so in a toast
//! (a live region), not only in the log.

use std::sync::Arc;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_develop::WbMode;
use lightcraft_engine::Session;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

#[test]
fn a_kept_auto_white_balance_is_toasted() {
    let mut s = Session::new();
    let p = Photo::new(
        PhotoId(1),
        Source::File { path: "/lightcraft-no-such-dir/IMG_001.jpg".into() },
        "IMG_001.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut d = (*s.develop_of(PhotoId(1)).unwrap()).clone();
    d.wb.mode = WbMode::Auto;
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "x".into(), edited: None }).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.ui.toast = None;
    let r = h.app.run("develop.set", json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert!(r.get("autoWbKept").is_none(), "{r}");
    assert!(h.app.ui.toast.is_none(), "nothing kept, nothing said");
    let r = h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    assert_eq!(r["autoWbKept"], json!([1]), "{r}");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Auto white balance kept on 1 photo:"), "{toast}");
}
