//! Which masks a photo's renders apply, as the commands report it (issue #6206).

use lightcraft_catalog::{Op, Photo, Source};
use lightcraft_pipeline::{frame_for, geometry::Frame, masks};
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

use crate::Session;

/// A photo so large that it has room for few masks.
const LARGE: (u32, u32) = (16_000, 9_000);

#[test]
fn the_commands_report_the_masks_the_preview_and_the_export_apply() {
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let file = Source::File { path: "/photos/large.png".into() };
    let photo = Photo::new(id, file, "large.png", "PNG", LARGE.0, LARGE.1, "2026-01-01T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.selection = crate::Selection::single(id);

    // what the pipeline evaluates, for a preview made from a small copy and for the full-size export
    let rendered = |s: &Session| {
        let d = s.develop_of(id).unwrap();
        let preview = frame_for(&Rgb32f::new(160, 90), &s.source_info(id), &d, true);
        let export = Frame::new(LARGE.0 as usize, LARGE.1 as usize, &d, true);
        let ids = |frame: &Frame, w, h| masks::evaluated(&d.masks, frame, w, h).map(|m| m.id).collect::<Vec<_>>();
        let (preview, export) = (ids(&preview, 160, 90), ids(&export, LARGE.0 as usize, LARGE.1 as usize));
        assert_eq!(preview, export);
        json!(export)
    };
    let inspect = |s: &mut Session| s.execute("photo.inspect", &json!({"id": id.0})).unwrap();
    let max = inspect(&mut s)["maxMasks"].as_u64().unwrap();
    let mut last = Value::Null;
    for _ in 0..=max {
        last = s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        assert_eq!(last["appliedMasks"], rendered(&s));
    }
    // the last one added is past the limit
    let extra = last["activeMask"].clone();
    let applied = |v: &Value| v["appliedMasks"].as_array().unwrap().clone();
    assert_eq!((applied(&last).len() as u64, applied(&last).contains(&extra)), (max, false), "{last}");
    assert_eq!(s.masks_past_limit(id), [extra.as_u64().unwrap() as u32]);

    // a hidden mask takes no room, and is not one the limit leaves out
    let first = applied(&last)[0].clone();
    let r = s.execute("mask.visible", &json!({"id": first, "visible": false})).unwrap();
    assert_eq!(r["appliedMasks"], rendered(&s));
    assert!(applied(&r).contains(&extra) && !applied(&r).contains(&first), "{r}");
    assert!(s.masks_past_limit(id).is_empty());
    assert_eq!(inspect(&mut s)["appliedMasks"], r["appliedMasks"]);
}
