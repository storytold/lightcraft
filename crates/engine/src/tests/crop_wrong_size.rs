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
    // the same after Build Previews
    let built = |s: &mut Session| {
        s.media.rendered.clear();
        let r = s.execute("library.buildPreviews", &json!({"size": "standard", "edge": 800, "ids": [id.0], "wait": true, "force": true})).unwrap();
        assert_eq!(r["failed"], json!(0), "{r}");
        // (a build keeps the cropped view, and says when it doesn't)
        let (cache, key) = s.loupe_job(id, 800, 800, true).unwrap().view_cache.unwrap();
        let kept = cache.get(key).is_some();
        assert_eq!(r["wrongSize"], if kept { json!([]) } else { json!([id.0]) }, "{r}");
        kept
    };
    assert!(built(&mut s), "as stored");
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
    assert!(!built(&mut s), "also after Build Previews");
    s.render_now(id, 800, 800).unwrap();
    assert!(!built(&mut s), "and from the picture in memory");
    assert!(crop(&mut s).is_some_and(|w| w.contains("photo.reload")), "another picture took its place");
    let picture = std::sync::Arc::new(lightcraft_raster::Rgb32f::filled(60, 40, [0.2; 3]));
    for other in 1..9 {
        s.media.insert(lightcraft_catalog::PhotoId(id.0 + other), crate::media::SourceLevel::Preview, picture.clone());
    }
    assert!(crop(&mut s).is_some(), "still, once other photos took its place in memory");

    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    s.execute("crop.reset", &json!({})).unwrap();
    s.render_now(id, 800, 800).unwrap();
    assert_eq!(crop(&mut s), None, "reloaded");
    assert!(kept(&mut s) && built(&mut s));
    let shown = s.render_now(id, 300, 300).unwrap().image;
    assert!((shown.width as f64 / shown.height as f64 - 1.5).abs() < 0.03, "{} × {}", shown.width, shown.height);
}

/// Once a render finds another picture in the photo's file, whichever render that is, the loupe no longer shows a view
/// kept of the earlier one: neither the photo's, for a later session too, nor that of settings an undo brings back. A
/// build that is given the photo twice lists it once.
#[test]
fn the_view_of_the_earlier_file_is_dropped() {
    let dir = TestDir::new("crop-earlier-view");
    for found_by in ["loupe", "whole view", "thumbnail", "build"] {
        let file = dir.join(format!("{found_by}.png"));
        std::fs::write(&file, png(1200, 1800)).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.selection = crate::Selection { ids: vec![id], active: Some(id) };
        let keep = |s: &mut Session| {
            let small = s.loupe_job(id, 400, 400, true).unwrap();
            let (cache, key) = small.view_cache.clone().unwrap();
            assert!(small.run().rendered.is_ok() && cache.get(key).is_some(), "{found_by}");
            (cache, key)
        };
        keep(&mut s);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
        let (cache, key) = keep(&mut s);

        std::fs::write(&file, png(1800, 1200)).unwrap();
        s.media.forget(id);
        if found_by == "build" {
            let params = json!({"size": "standard", "edge": 1200, "ids": [id.0, id.0], "wait": true, "force": true});
            assert_eq!(s.execute("library.buildPreviews", &params).unwrap()["wrongSize"], json!([id.0]));
            assert!(cache.get(key).is_none(), "{found_by}");
            continue;
        }
        let job = match found_by {
            "loupe" => s.loupe_job(id, 1200, 1200, true),
            "whole view" => s.loupe_job(id, 1200, 1200, false),
            _ => s.thumb_job(id, 64),
        };
        let r = job.unwrap().run();
        assert!(r.rendered.is_ok(), "{found_by}");
        s.accept(&r);
        assert!(cache.get(key).is_none(), "{found_by}");
        s.execute("edit.undo", &json!({})).unwrap();
        let before = s.loupe_job(id, 400, 400, true).unwrap();
        let (cache, key) = before.view_cache.clone().unwrap();
        assert!(cache.get(key).is_some() && before.cached_view().is_none(), "{found_by}");
        let shown = before.run().rendered.unwrap().image;
        assert!(shown.width > shown.height && cache.get(key).is_none(), "{found_by}");
    }
}

/// What only a build found, on its own threads or while it is waited for, the session knows as well: a crop warns, and
/// no view kept of the earlier file is shown for settings an undo brings back. Nothing of it holds after a reload.
#[test]
fn what_a_build_finds_counts_for_crops_and_undo() {
    let dir = TestDir::new("crop-build-found");
    for wait in [true, false] {
        let file = dir.join(format!("{wait}.png"));
        std::fs::write(&file, png(1200, 1800)).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.selection = crate::Selection { ids: vec![id], active: Some(id) };
        let earlier = s.loupe_job(id, 400, 400, true).unwrap();
        let (cache, key) = earlier.view_cache.clone().unwrap();
        assert!(earlier.run().rendered.is_ok() && cache.get(key).is_some());
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();

        std::fs::write(&file, png(1800, 1200)).unwrap();
        s.media.forget(id);
        s.execute("library.buildPreviews", &json!({"size": "standard", "edge": 1200, "ids": [id.0], "wait": wait, "force": true})).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while s.preview_build.as_ref().is_some_and(|b| b.running()) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let crop = |s: &mut Session| s.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap()["warning"].is_string();
        assert!(crop(&mut s), "waited for: {wait}");
        for _ in 0..2 {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        let before = s.loupe_job(id, 400, 400, true).unwrap();
        assert_eq!(before.view_cache.as_ref().unwrap().1, key, "the settings of the earlier view");
        assert!(cache.get(key).is_some() && before.cached_view().is_none(), "waited for: {wait}");

        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert!(!crop(&mut s), "reloaded, waited for: {wait}");
    }
}

/// A build that renders the thumbnail first and is cancelled before the view still lists the photo, and drops the view.
#[test]
fn a_build_cancelled_after_the_thumbnail_still_lists_the_photo() {
    use std::sync::Arc;
    let dir = TestDir::new("crop-cancelled-build");
    let file = dir.join("DSC_0025.png");
    std::fs::write(&file, png(400, 600)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let view = s.loupe_job(id, 200, 200, true).unwrap();
    let (cache, key) = view.view_cache.clone().unwrap();
    assert!(view.run().rendered.is_ok() && cache.get(key).is_some());

    let build = crate::cmd::previews::PreviewBuild::default();
    let cancel = build.cancel.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok((lightcraft_raster::Rgb32f::filled(600, 400, [0.2; 3]), Default::default()))
    }));
    s.media.reduced_loader = None;
    s.media.forget(id);
    let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(200));
    assert!(jobs.len() == 2 && jobs[0].view_cache.is_none(), "the thumbnail comes first");
    assert_eq!(crate::cmd::previews::run_photo_cancellable(jobs, Some(&build), true), None);
    assert_eq!(build.json()["wrongSize"], json!([id.0]));
    assert!(cache.get(key).is_none());
}

/// A picture only a little off the stored shape is told by its own size: a thumbnail made after the preview, too small
/// to show the difference, doesn't take the warning back, and one made first already gives it.
#[test]
fn a_small_thumbnail_does_not_hide_a_slightly_wrong_size() {
    let dir = TestDir::new("crop-slightly-wrong-size");
    let file = dir.join("DSC_0024.png");
    std::fs::write(&file, png(2400, 1600)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    // (off by just more than is let pass at this size, and by less than that at half of it)
    std::fs::write(&file, png(2400, 1521)).unwrap();
    for thumbnail_first in [false, true] {
        s.media.forget(id);
        s.media.rendered.clear();
        for thumbnail in [thumbnail_first, !thumbnail_first] {
            let job = if thumbnail { s.thumb_job(id, 64) } else { s.loupe_job(id, 800, 800, true) };
            let r = job.unwrap().run();
            assert!(r.rendered.is_ok());
            s.accept(&r);
            assert!(s.stored_shape_is_wrong(id), "thumbnail: {thumbnail}, made first: {thumbnail_first}");
        }
    }
}

/// A raw that turns out not to decode is shown from its embedded preview, which may be trimmed: that says nothing about
/// the stored size. Its raw data in another shape does, also when only a smaller copy of it was read for a thumbnail.
#[test]
fn a_raw_shown_from_its_embedded_preview_is_not_taken_for_another_shape() {
    use std::sync::Arc;
    let dir = TestDir::new("crop-raw-fallback");
    for developed in [false, true] {
        let file = dir.join(if developed { "developed.dng" } else { "fallback.dng" });
        std::fs::write(&file, [u8::from(developed); 16]).unwrap();
        let mut s = Session::new().with_fs();
        let (kind, format) = (lightcraft_catalog::MediaKind::Raw, String::from("DNG"));
        let probed = crate::media::ProbeInfo { kind, format, width: 600, height: 400, ..Default::default() };
        s.media.file_probe = Some(Arc::new(move |_| Ok(probed.clone())));
        s.media.file_loader = Some(Arc::new(move |_, _, _| {
            let info = lightcraft_pipeline::SourceInfo { raw: developed, ..Default::default() };
            Ok((lightcraft_raster::Rgb32f::filled(600, 338, [0.2; 3]), info))
        }));
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.selection = crate::Selection { ids: vec![id], active: Some(id) };
        s.media.reduced_loader = Some(Arc::new(move |_, _, _| {
            let info = lightcraft_pipeline::SourceInfo { raw: developed, ..Default::default() };
            Ok((lightcraft_raster::Rgb32f::filled(300, 169, [0.2; 3]), info, true))
        }));
        let thumbnail = s.thumb_job(id, 64).unwrap().run();
        assert!(thumbnail.loaded.as_ref().is_some_and(|l| l.reduced));
        s.accept(&thumbnail);
        assert_eq!(s.stored_shape_is_wrong(id), developed, "from the smaller copy");
        s.media.forget(id);
        s.render_now(id, 800, 800).unwrap();
        assert_eq!(s.stored_shape_is_wrong(id), developed);
        // (a plain grey picture has no lines to level)
        let r = s.execute("crop.autoStraighten", &json!({})).unwrap();
        assert_eq!((r["changed"].as_bool(), r["warning"].is_string()), (Some(false), developed), "{r}");
    }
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
