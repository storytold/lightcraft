//! Issue #7049: a photo whose file is another shape than its stored size is cropped to the wrong shape, and says so.

use serde_json::json;

use super::TestDir;
use crate::Session;

fn png(w: usize, h: usize) -> Vec<u8> {
    let image = lightcraft_raster::Rgba8 { width: w, height: h, data: (0..w * h).map(|i| [(i % 251) as u8, 90, 160, 255]).collect() };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

/// A landscape picture takes the place of a portrait photo: once it is decoded, cropping warns, and after Reload from
/// Disk the crop has the shape asked for. A photo that is as stored never warns, turned in the app or shown small.
#[test]
fn cropping_a_photo_whose_file_has_another_shape_warns_until_it_is_reloaded() {
    let dir = TestDir::new("crop-wrong-size");
    let file = dir.join("DSC_0023.png");
    std::fs::write(&file, png(400, 601)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    let crop = |s: &mut Session| s.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap()["warning"].as_str().map(str::to_owned);
    // whether the view of the whole photo is kept, for a later session to show without decoding the file
    let kept = |s: &mut Session| {
        let job = s.loupe_job(id, 800, 800, false).unwrap();
        let (cache, key) = job.view_cache.clone().unwrap();
        assert!(job.run().rendered.is_ok());
        cache.get(key).is_some()
    };
    for edge in [64, 800] {
        s.render_now(id, edge, edge).unwrap();
        assert_eq!(crop(&mut s), None, "as stored, {edge} px");
    }
    assert!(kept(&mut s));
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.render_now(id, 800, 800).unwrap();
    assert_eq!(crop(&mut s), None, "turned in the app");
    s.execute("photo.rotateLeft", &json!({})).unwrap();

    std::fs::write(&file, png(601, 400)).unwrap();
    s.media.forget(id);
    s.media.rendered.clear();
    assert!(!kept(&mut s), "a later session decodes it again");
    s.render_now(id, 800, 800).unwrap();
    assert!(crop(&mut s).is_some_and(|w| w.contains("photo.reload")), "another picture took its place");

    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    s.execute("crop.reset", &json!({})).unwrap();
    s.render_now(id, 800, 800).unwrap();
    assert_eq!(crop(&mut s), None, "reloaded");
    assert!(kept(&mut s));
    let shown = s.render_now(id, 300, 300).unwrap().image;
    assert!((shown.width as f64 / shown.height as f64 - 1.5).abs() < 0.03, "{} × {}", shown.width, shown.height);
}

/// A camera that was turned writes its pixels sideways and says so in the Exif orientation: such a photo is as stored,
/// and so is a generated demo photo.
#[test]
fn a_photo_its_exif_turns_is_not_taken_for_another_shape() {
    use lightcraft_meta::Orientation;
    let dir = TestDir::new("crop-exif-turned");
    let mut s = Session::with_demo().with_fs();
    let mut ids = vec![s.catalog.photos().next().unwrap().id];
    for (name, orientation) in [("upright.jpg", Orientation::Normal), ("turned.jpg", Orientation::Rotate90)] {
        let file = dir.join(name);
        crate::tests_xmp::write_oriented_jpeg(&file, orientation, None);
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        ids.push(lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap()));
    }
    let size = |s: &Session, id| s.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (upright, turned) = (size(&s, ids[1]), size(&s, ids[2]));
    assert!(upright.0 != upright.1 && turned == (upright.1, upright.0), "{upright:?} {turned:?}");
    for id in ids {
        let job = s.loupe_job(id, 400, 400, false).unwrap();
        let (cache, key) = job.view_cache.clone().unwrap();
        let done = job.run();
        assert!(done.rendered.is_ok());
        s.accept(&done);
        assert!(!s.stored_shape_is_wrong(id) && cache.get(key).is_some(), "{:?}", size(&s, id));
    }
}
