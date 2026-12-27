//! The White Balance Selector's reading (`develop.wbSample`) and sample size.

use std::sync::Arc;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

use crate::media::SourceLevel;
use crate::{Selection, Session};

/// A library of one rendered photo whose preview-level source in memory is `image`.
fn session(image: Rgb32f) -> (Session, PhotoId) {
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let (w, h) = (image.width as u32, image.height as u32);
    let p = Photo::new(id, Source::File { path: "/photos/a.png".into() }, "a.png", "PNG", w, h, "2026-01-01T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.selection = Selection::single(id);
    s.media.insert(id, SourceLevel::Preview, Arc::new(image));
    (s, id)
}

/// How far apart the three channels of a reading are, in percent.
fn spread(r: &Value) -> f64 {
    let v: Vec<f64> = r["rgb"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min)
}

#[test]
fn a_picked_spot_reads_neutral() {
    let (mut s, _) = session(Rgb32f::filled(640, 480, [0.24, 0.22, 0.19]));
    let at = json!({"x": 0.5, "y": 0.5});
    let before = spread(&s.execute("develop.wbSample", &at).unwrap());
    assert!(before > 1.0, "the spot has a colour before the pick: {before}");
    s.execute("develop.wbPick", &at).unwrap();
    let after = spread(&s.execute("develop.wbSample", &at).unwrap());
    assert!(after < before / 4.0, "the picked spot reads equal channels: {before} then {after}");
}

#[test]
fn a_small_sample_of_a_neutral_patch_is_not_the_large_samples_pick() {
    let image = Rgb32f::from_fn(1280, 128, |x, y| if x.abs_diff(640) < 8 && y.abs_diff(64) < 8 { [0.2, 0.2, 0.2] } else { [0.4, 0.18, 0.06] });
    let (mut s, _) = session(image);
    let mut pick = |size: u32| {
        let r = s.execute("develop.wbPick", &json!({"x": 0.5, "y": 0.5, "size": size})).unwrap();
        let _ = s.execute("edit.undo", &json!({}));
        (r["temp"].as_f64().unwrap(), r["tint"].as_f64().unwrap())
    };
    let (small, large) = (pick(11), pick(101));
    assert!((small.0 - large.0).abs() > 1.0 || (small.1 - large.1).abs() > 1.0, "{small:?} {large:?}");
}

#[test]
fn a_size_that_cannot_be_read_is_refused_and_changes_nothing() {
    let (mut s, id) = session(Rgb32f::filled(64, 48, [0.3, 0.2, 0.1]));
    let before = s.develop_of(id).unwrap();
    let steps = s.undo.len();
    for size in [json!(3), json!(24), json!(103), json!(-5), json!(25.5), json!("25")] {
        for command in ["develop.wbPick", "develop.wbSample"] {
            assert!(s.execute(command, &json!({"x": 0.5, "y": 0.5, "size": size})).is_err(), "{command} {size}");
        }
    }
    assert_eq!(s.develop_of(id).unwrap(), before);
    assert_eq!(s.undo.len(), steps);
}
