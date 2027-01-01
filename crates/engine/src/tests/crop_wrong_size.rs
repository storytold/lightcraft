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

/// Once a render or a command finds another picture in the photo's file, whichever it is, the loupe no longer shows a view
/// kept of the earlier one: neither the photo's, for a later session too, nor that of settings an undo brings back. A
/// build that is given the photo twice lists it once.
#[test]
fn the_view_of_the_earlier_file_is_dropped() {
    let dir = TestDir::new("crop-earlier-view");
    for found_by in ["loupe", "whole view", "thumbnail", "build", "command"] {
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
        // (as Auto Straighten reads the photo)
        let decode = |s: &mut Session| s.source_now(id, crate::media::SourceLevel::Preview).unwrap();
        decode(&mut s);
        assert!(cache.get(key).is_some(), "{found_by}: as stored");

        std::fs::write(&file, png(1800, 1200)).unwrap();
        s.media.forget(id);
        if found_by == "build" {
            let params = json!({"size": "standard", "edge": 1200, "ids": [id.0, id.0], "wait": true, "force": true});
            assert_eq!(s.execute("library.buildPreviews", &params).unwrap()["wrongSize"], json!([id.0]));
            assert!(cache.get(key).is_none(), "{found_by}");
            continue;
        }
        if found_by == "command" {
            decode(&mut s);
        } else {
            let job = match found_by {
                "loupe" => s.loupe_job(id, 1200, 1200, true),
                "whole view" => s.loupe_job(id, 1200, 1200, false),
                _ => s.thumb_job(id, 64),
            };
            let r = job.unwrap().run();
            assert!(r.rendered.is_ok(), "{found_by}");
            s.accept(&r);
        }
        assert!(cache.get(key).is_none(), "{found_by}");
        s.execute("edit.undo", &json!({})).unwrap();
        let before = s.loupe_job(id, 400, 400, true).unwrap();
        let (cache, key) = before.view_cache.clone().unwrap();
        assert!(cache.get(key).is_some() && before.cached_view().is_none(), "{found_by}");
        let shown = before.run();
        s.accept(&shown);
        let shown = shown.rendered.unwrap().image;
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

/// A session with one photo imported from `file`, a portrait picture.
fn with_portrait(file: &std::path::Path) -> (Session, lightcraft_catalog::PhotoId) {
    std::fs::write(file, png(1200, 1800)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    (s, id)
}

/// A render that read the file before another picture took its place, and ends after a render that found the new one,
/// is not kept and doesn't take the warning back; nor is a later render from the pixels it brought. After a reload,
/// renders are kept again.
#[test]
fn a_late_render_of_the_earlier_file_is_not_kept() {
    let dir = TestDir::new("crop-late-render");
    for late in ["loupe", "whole view", "thumbnail"] {
        let file = dir.join(format!("{late}.png"));
        let (mut s, id) = with_portrait(&file);
        let job = |s: &mut Session, what: &str| {
            let job = match what {
                "loupe" => s.loupe_job(id, 1200, 1200, true),
                "whole view" => s.loupe_job(id, 1200, 1200, false),
                _ => s.thumb_job(id, 64),
            };
            let job = job.unwrap();
            let (cache, key) = job.view_cache.clone().or(job.cache.clone()).unwrap();
            (job, cache, key)
        };
        let (earlier, cache, key) = job(&mut s, late);
        let earlier = earlier.run_staged(&mut |_| {
            // (its file is read, its picture not yet made)
            std::fs::write(&file, png(1800, 1200)).unwrap();
            let (first, ..) = job(&mut s, if late == "thumbnail" { "loupe" } else { "thumbnail" });
            s.accept(&first.run());
            assert!(s.stored_shape_is_wrong(id));
            Ok(false)
        });
        let shown = &earlier.rendered.as_ref().unwrap().image;
        assert!(shown.width < shown.height, "{late}: the earlier file");
        assert!(cache.get(key).is_none(), "{late}");
        s.accept(&earlier);
        assert!(s.stored_shape_is_wrong(id), "{late}");
        let again = job(&mut s, late).0.run();
        assert!(again.rendered.is_ok() && cache.get(key).is_none(), "{late}: from memory");
        s.accept(&again);
        assert!(s.stored_shape_is_wrong(id), "{late}: from memory");

        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert!(!s.stored_shape_is_wrong(id), "{late}: reloaded");
        let (now, cache, key) = job(&mut s, late);
        let now = now.run();
        s.accept(&now);
        let shown = now.rendered.unwrap().image;
        assert!(shown.width > shown.height && cache.get(key).is_some(), "{late}: reloaded");
        assert!(!s.stored_shape_is_wrong(id), "{late}: reloaded");
    }
}

/// A build whose jobs still hold the earlier picture keeps nothing of it once a render has found another in the file,
/// and lists the photo. That is no failure.
#[test]
fn a_build_from_the_earlier_picture_keeps_nothing() {
    let dir = TestDir::new("crop-late-build");
    let file = dir.join("DSC_0026.png");
    let (mut s, id) = with_portrait(&file);
    let thumbnail = s.thumb_job(id, 64).unwrap();
    s.render_now(id, 1200, 1200).unwrap();
    let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(1200));
    let slots: Vec<_> = jobs.iter().filter_map(|j| j.view_cache.clone().or(j.cache.clone())).collect();
    assert_eq!(slots.len(), 2, "the view and the thumbnail");

    std::fs::write(&file, png(1800, 1200)).unwrap();
    s.accept(&thumbnail.run());
    assert!(s.stored_shape_is_wrong(id));
    for force in [false, true] {
        let build = crate::cmd::previews::PreviewBuild::default();
        assert_eq!(crate::cmd::previews::run_photo_cancellable(jobs.clone(), Some(&build), force), Some(true), "force: {force}");
        assert_eq!(build.json()["wrongSize"], json!([id.0]), "force: {force}");
        assert!(slots.iter().all(|(cache, key)| cache.get(*key).is_none()), "force: {force}");
    }
}

/// The photo's own file put back in its place is only believed after a reload, which finds nothing to change in the
/// catalog. A virtual copy shows the file again too.
#[test]
fn a_reload_of_the_file_put_back_takes_the_warning_back() {
    let dir = TestDir::new("crop-put-back");
    let file = dir.join("DSC_0027.png");
    let (mut s, id) = with_portrait(&file);
    let own = std::fs::read(&file).unwrap();
    // (made now, so that it reads the file and not the picture in memory)
    let thumbnail = s.thumb_job(id, 64).unwrap();
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    let r = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
    std::fs::write(&file, png(1800, 1200)).unwrap();
    s.render_now(id, 1200, 1200).unwrap();
    s.render_now(copy, 1200, 1200).unwrap();
    std::fs::write(&file, own).unwrap();
    s.accept(&thumbnail.run());
    assert!(s.stored_shape_is_wrong(id));
    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    for photo in [id, copy] {
        assert!(!s.stored_shape_is_wrong(photo));
        let shown = s.render_now(photo, 1200, 1200).unwrap().image;
        assert!(shown.width < shown.height && !s.stored_shape_is_wrong(photo));
    }
}

/// A read of the file that a later one has overtaken only fills in missing facts: what was found of the picture that
/// took the file's place since then stays known, for the photo and its virtual copy.
#[test]
fn a_read_that_a_later_one_overtook_leaves_the_warning() {
    use crate::cmd::{recheck, reload};
    let dir = TestDir::new("crop-overtaken-read");
    for rechecked in [true, false] {
        let file = dir.join(format!("{rechecked}.png"));
        let (mut s, id) = with_portrait(&file);
        s.render_now(id, 64, 64).unwrap();
        let r = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
        let copy = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
        let older = reload::plan(&mut s, &json!({"ids": [id.0]})).unwrap();
        let mut old = reload::file_probe(&s).unwrap()(&file.to_string_lossy()).unwrap();
        old.meta.camera = "Old probe".into();
        s.execute("photo.reload", &json!({"ids": [copy.0]})).unwrap();

        std::fs::write(&file, png(1800, 1200)).unwrap();
        s.media.forget_pixels(copy);
        s.render_now(copy, 1200, 1200).unwrap();
        assert!([id, copy].into_iter().all(|photo| s.stored_shape_is_wrong(photo)));
        if rechecked {
            recheck::apply(&mut s, older.into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap();
        } else {
            reload::apply(&mut s, older, vec![Ok(old)]).unwrap();
        }
        assert_eq!(s.catalog.photo(id).unwrap().meta.camera, "Old probe", "rechecked: {rechecked}");
        for photo in [id, copy] {
            assert!(s.stored_shape_is_wrong(photo), "rechecked: {rechecked}, copy: {}", photo == copy);
        }
    }
}

/// What was read of the picture in the photo's place counts for nothing once the photo's own file was put back and
/// reloaded, or the photo relinked to a copy of it elsewhere, whether a render, the White Balance Selector or a build
/// brings it, and whether the warning was there before: the catalog has the same content as then, so only the reload or
/// relink tells them apart. A render under way meanwhile keeps nothing.
#[test]
fn a_decode_from_before_the_reload_does_not_bring_the_warning_back() {
    let dir = TestDir::new("crop-late-after-reload");
    for (warned, moved) in [(true, false), (false, false), (true, true), (false, true)] {
        let file = dir.join(format!("{warned} {moved}.png"));
        let (mut s, id) = with_portrait(&file);
        let own = std::fs::read(&file).unwrap();
        std::fs::write(&file, png(1800, 1200)).unwrap();
        let [first, late] = [(); 2].map(|_| s.loupe_job(id, 1200, 1200, true).unwrap().run());
        let selector = s.wb_load_job(id).unwrap().load();
        let shape = late.loaded.as_ref().and_then(|l| l.shape()).unwrap();
        if warned {
            s.accept(&first);
            assert!(s.stored_shape_is_wrong(id));
        }

        let paused = s.thumb_job(id, 64).unwrap();
        let (cache, key) = paused.cache.clone().unwrap();
        let paused = paused.run_staged(&mut |_| {
            // (the file is read, its picture not yet made)
            if moved {
                let found = dir.join(format!("{warned} found.png"));
                std::fs::write(&found, &own).unwrap();
                s.execute("photo.relink", &json!({"id": id.0, "path": found.to_string_lossy()})).unwrap();
            } else {
                std::fs::write(&file, &own).unwrap();
                s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
            }
            Ok(false)
        });
        assert!(paused.rendered.is_ok() && cache.get(key).is_none(), "warned: {warned}, moved: {moved}");
        let view = s.loupe_job(id, 1200, 1200, true).unwrap();
        assert_eq!(view.source_key, late.source_key, "the catalog has the same content");
        s.accept(&view.run());
        let still_right = |s: &mut Session, what: &str| {
            let what = format!("{what}, warned: {warned}, moved: {moved}");
            assert!(!s.stored_shape_is_wrong(id), "{what}");
            assert!(s.loupe_job(id, 1200, 1200, true).unwrap().cached_view().is_some(), "{what}");
            let shown = s.render_now(id, 800, 800).unwrap().image;
            assert!(shown.width < shown.height, "{what}: {} × {}", shown.width, shown.height);
        };
        still_right(&mut s, "reloaded or relinked");
        for (r, what) in [(&late, "a render"), (&paused, "a render under way")] {
            s.accept(r);
            still_right(&mut s, what);
        }
        s.wb_finish_load(selector).unwrap();
        still_right(&mut s, "the selector");
        s.media.built_shapes.lock().unwrap().push((id, late.source_key, late.last_read, shape));
        s.learn_built_shapes();
        still_right(&mut s, "a build");
    }
}

/// A picture of one colour that tells the photo's own file (`own`) from the one in its place.
fn plain_png(w: usize, h: usize, own: bool) -> Vec<u8> {
    let image = lightcraft_raster::Rgba8 { width: w, height: h, data: vec![if own { [40, 90, 200, 255] } else { [200, 90, 40, 255] }; w * h] };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

/// The thumbnail and the view that photo `id` gets next show its own file, as [`plain_png`] made it.
fn shows_its_own_file(s: &mut Session, id: lightcraft_catalog::PhotoId, what: &str) {
    for job in [s.thumb_job(id, 64), s.loupe_job(id, 300, 300, true)] {
        let shown = job.unwrap().run().rendered.unwrap().image;
        assert!(shown.width < shown.height, "{what}: {} × {}", shown.width, shown.height);
        let [red, _, blue, _] = shown.data[shown.data.len() / 2];
        assert!(red < blue, "{what}: the picture that was in its place");
    }
}

/// A render that decoded the picture in the photo's place, and ends after the photo's own file was put back and reloaded,
/// leaves nothing for the next request: the photo's cache keys are the same as before. Neither does a thumbnail that was
/// kept before the reload, whether the session took it in before or after.
#[test]
fn a_reload_leaves_nothing_kept_of_the_picture_in_the_photos_place() {
    let dir = TestDir::new("crop-late-kept");
    for (kind, same_shape) in [("thumbnail", true), ("thumbnail", false), ("loupe", true), ("loupe", false)] {
        let what = format!("{kind}-{same_shape}");
        let file = dir.join(format!("{what}.png"));
        let own = plain_png(400, 600, true);
        std::fs::write(&file, &own).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.rendered.clear();
        s.media.forget(id);
        let replace = || std::fs::write(&file, if same_shape { plain_png(400, 600, false) } else { plain_png(600, 400, false) }).unwrap();
        let put_back = |s: &mut Session| {
            std::fs::write(&file, &own).unwrap();
            s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        };
        let job = |s: &mut Session| if kind == "thumbnail" { s.thumb_job(id, 64) } else { s.loupe_job(id, 300, 300, true) }.unwrap();
        replace();
        let late = job(&mut s).run_staged(&mut |_| {
            // (the file is read, its picture not yet made)
            put_back(&mut s);
            Ok(false)
        });
        assert!(late.rendered.is_ok(), "{what}");
        s.accept(&late);
        shows_its_own_file(&mut s, id, &what);
        // (another picture of the same shape, all done before the reload, is not told apart)
        for accepted_before in [true, false].into_iter().filter(|_| !same_shape) {
            s.media.rendered.clear();
            s.media.forget(id);
            replace();
            let done = job(&mut s).run();
            if accepted_before {
                s.accept(&done);
            }
            put_back(&mut s);
            s.accept(&done);
            shows_its_own_file(&mut s, id, &format!("{what}, done before the reload, accepted before: {accepted_before}"));
        }
    }
}

/// Nor does the camera's own preview of a raw, for its thumbnail or the loupe's first picture: neither one that was being
/// read during the reload, nor an earlier one of another shape than the photo's.
#[test]
fn a_reload_leaves_no_camera_preview_of_the_file_in_the_photos_place() {
    use lightcraft_raster::Rgba8;
    use std::sync::{Arc, Barrier, Mutex};
    let dir = TestDir::new("crop-camera-preview");
    let file = dir.join("DSC_0029.dng");
    std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let photo = s.catalog.photo(id).unwrap();
    let own = (photo.width as usize, photo.height as usize);
    let of_colour = |w: usize, h: usize, colour| Rgba8 { width: w, height: h, data: vec![colour; w * h] };
    let own_file = of_colour(own.0, own.1, [40, 90, 200, 255]);
    // (what the file's preview is now, and whether its reader waits for the reload)
    let now = Arc::new(Mutex::new((own_file.clone(), false)));
    let reload = Arc::new(Barrier::new(2));
    s.media.preview_loader = Some(Arc::new({
        let (now, reload) = (now.clone(), reload.clone());
        move |_: &str, _| {
            let (image, waits) = now.lock().unwrap().clone();
            if waits {
                reload.wait();
                reload.wait();
            }
            Some(image)
        }
    }));
    for thumbnail in [true, false] {
        for (during, same_shape) in [(true, true), (true, false), (false, false)] {
            s.media.rendered.clear();
            let job = |s: &mut Session| {
                if thumbnail {
                    let job = s.thumb_job(id, 64).unwrap();
                    s.quick_thumb_job(&job).unwrap()
                } else {
                    s.quick_view_job(id, 300, true).unwrap()
                }
            };
            let (w, h) = if same_shape { (own.0, own.1) } else { (own.0, own.1 * 3) };
            *now.lock().unwrap() = (of_colour(w, h, [200, 90, 40, 255]), during);
            let quick = job(&mut s);
            let running = std::thread::spawn(move || quick.run());
            if during {
                reload.wait();
            } else {
                while !running.is_finished() {
                    std::thread::yield_now();
                }
            }
            s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
            if during {
                reload.wait();
            }
            assert_eq!(running.join().unwrap().quick, Some(crate::media::QuickSource::Embedded));
            *now.lock().unwrap() = (own_file.clone(), false);
            let shown = job(&mut s).run().rendered.unwrap().image;
            let [red, _, blue, _] = shown.data[0];
            assert!(red < blue, "the file that was in its place: thumbnail {thumbnail}, during {during}, same shape {same_shape}");
        }
    }
}

/// The same for a build, which counts the photo as not built; the next build builds it. Its size is not said to be wrong:
/// it was read again.
#[test]
fn a_build_keeps_nothing_it_read_before_a_reload() {
    use std::sync::{Arc, mpsc};
    let dir = TestDir::new("crop-build-reloaded");
    for (force, same_shape) in [(false, true), (false, false), (true, true), (true, false)] {
        let what = format!("{force}-{same_shape}");
        let file = dir.join(format!("{what}.png"));
        std::fs::write(&file, plain_png(400, 600, true)).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.rendered.clear();
        s.media.forget(id);
        let (loader, reduced) = (s.media.file_loader.clone(), s.media.reduced_loader.take());
        let (reading, started) = mpsc::channel();
        let (go_on, wait) = mpsc::channel::<()>();
        let (reading, wait) = (std::sync::Mutex::new(reading), std::sync::Mutex::new(wait));
        s.media.file_loader = Some(Arc::new(move |_, _, _| {
            let _ = reading.lock().unwrap().send(());
            let _ = wait.lock().unwrap().recv();
            let (w, h) = if same_shape { (400, 600) } else { (600, 400) };
            Ok((lightcraft_raster::Rgb32f::filled(w, h, [0.6, 0.1, 0.02]), Default::default()))
        }));
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        let slots: Vec<_> = jobs.iter().filter_map(|j| j.view_cache.clone().or(j.cache.clone())).collect();
        let build = Arc::new(crate::cmd::previews::PreviewBuild { shapes: s.media.built_shapes.clone(), ..Default::default() });
        let running = build.clone();
        let worker = std::thread::spawn(move || crate::cmd::previews::run_photo_cancellable(jobs, Some(&running), force));
        started.recv().unwrap();
        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        drop(go_on);
        assert_eq!(worker.join().unwrap(), Some(false), "{what}: the photo isn't built");
        assert_eq!(build.json()["wrongSize"], json!([]), "{what}");
        assert!(!slots.is_empty() && slots.iter().all(|(cache, key)| cache.get(*key).is_none()), "{what}");
        (s.media.file_loader, s.media.reduced_loader) = (loader, reduced);
        // (planned before a reload, but started after it)
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert!(crate::cmd::previews::run_photo(jobs, force), "{what}");
        assert!(slots.iter().all(|(cache, key)| cache.get(*key).is_some()), "{what}");
        shows_its_own_file(&mut s, id, &what);
    }
}

/// A build whose jobs were made before a reload doesn't call the stored size wrong, as the reload corrected it: a photo
/// whose jobs are for another size isn't built, and the next build builds it. When the reload found the photo's own file
/// put back, the jobs are as good as new, also when the picture in its place was known as they were made.
#[test]
fn a_build_planned_before_a_reload_does_not_call_the_size_wrong() {
    let dir = TestDir::new("crop-build-planned");
    for (force, put_back) in [(false, false), (true, false), (false, true), (true, true)] {
        let what = format!("force {force}, put back {put_back}");
        let file = dir.join(format!("{what}.png"));
        let own = png(400, 600);
        std::fs::write(&file, &own).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.forget(id);
        std::fs::write(&file, png(600, 400)).unwrap();
        if put_back {
            s.render_now(id, 300, 300).unwrap();
            assert!(s.stored_shape_is_wrong(id), "{what}");
            s.media.forget_pixels(id);
        }
        s.media.rendered.clear();
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        let slots: Vec<_> = jobs.iter().filter_map(|j| j.view_cache.clone().or(j.cache.clone())).collect();
        assert_eq!(slots.len(), 2, "{what}: the view and the thumbnail");
        if put_back {
            std::fs::write(&file, &own).unwrap();
        }
        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();

        let build = crate::cmd::previews::PreviewBuild { shapes: s.media.built_shapes.clone(), ..Default::default() };
        assert_eq!(crate::cmd::previews::run_photo_cancellable(jobs, Some(&build), force), Some(put_back), "{what}");
        assert_eq!(build.json()["wrongSize"], json!([]), "{what}");
        assert!(slots.iter().all(|(cache, key)| cache.get(*key).is_some() == put_back), "{what}");

        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        assert!(crate::cmd::previews::run_photo(jobs, force), "{what}: the next build");
        let view = s.loupe_job(id, 300, 300, true).unwrap().cached_view().unwrap();
        assert_eq!(view.width < view.height, put_back, "{what}: {} × {}", view.width, view.height);
        assert!(!s.stored_shape_is_wrong(id), "{what}");
    }
}

/// The same when the photo gets the other size by a Redo, which reads nothing: the job was made for the size before it.
#[test]
fn a_build_planned_before_a_redo_does_not_call_the_size_wrong() {
    let dir = TestDir::new("crop-build-redo");
    let file = dir.join("a.png");
    std::fs::write(&file, png(400, 600)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    std::fs::write(&file, png(600, 400)).unwrap();
    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().width, 400);
    s.media.rendered.clear();
    let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().width, 600);

    let build = crate::cmd::previews::PreviewBuild::default();
    assert_eq!(crate::cmd::previews::run_photo_cancellable(jobs, Some(&build), false), Some(false));
    assert_eq!(build.json()["wrongSize"], json!([]));

    // and when the Redo comes while a picture is being written
    s.execute("edit.undo", &json!({})).unwrap();
    let job = crate::cmd::previews::jobs_for(&mut s, id, Some(300)).remove(0);
    let (cache, key) = job.view_cache.clone().or(job.cache.clone()).unwrap();
    let image = std::sync::Arc::new(lightcraft_raster::Rgba8 { width: 2, height: 3, data: vec![[1, 2, 3, 255]; 6] });
    let kept = job.shapes.keep(true, &cache, cache.generation(), key, |since| {
        cache.put_since(since, cache.generation(), key, image);
        s.execute("edit.redo", &json!({})).unwrap();
    });
    assert_eq!(s.catalog.photo(id).unwrap().width, 600);
    assert!(kept.is_none() && cache.get(key).is_none());
}

/// A Reload clears what was learnt of the file until then, not what is learnt after it: a picture that was in the photo's
/// place since, and may be again, still counts when a build that was planned before the Reload starts. Also when the build
/// was planned with such a picture known, and when the Reload notes in the catalog that this version read the file.
#[test]
fn a_mismatch_learnt_after_a_reload_counts_for_a_build_planned_before_it() {
    let dir = TestDir::new("crop-build-learnt");
    for (known, noted) in [(false, false), (true, false), (true, true)] {
        let what = format!("known {known}, noted {noted}");
        let file = dir.join(format!("{what}.png"));
        let own = png(400, 600);
        std::fs::write(&file, &own).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.forget(id);
        let find_another = |s: &mut Session| {
            std::fs::write(&file, png(600, 400)).unwrap();
            s.media.forget_pixels(id);
            s.render_now(id, 300, 300).unwrap();
            assert!(s.stored_shape_is_wrong(id), "{what}");
            std::fs::write(&file, &own).unwrap();
        };
        if known {
            find_another(&mut s);
            s.media.forget_pixels(id);
        }
        if noted {
            let p = s.catalog.photo(id).unwrap().clone();
            let (width, height, file_size) = (p.width, p.height, p.file_size);
            let (content_hash, preview_only) = (p.content_hash.clone(), p.preview_only.clone());
            let preview_checked = "0.0.1".to_owned();
            s.catalog
                .apply(lightcraft_catalog::Op::SetContent {
                    id,
                    width,
                    height,
                    file_size,
                    content_hash,
                    preview_only,
                    preview_checked,
                    duration: None,
                })
                .unwrap();
        }
        s.media.rendered.clear();
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        assert!(jobs.iter().all(|j| matches!(j.source, crate::media::SourceRef::File { .. })), "{what}: the jobs read the file");
        let slots: Vec<_> = jobs.iter().filter_map(|j| j.view_cache.clone()).collect();
        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert_ne!(s.catalog.photo(id).unwrap().preview_checked, "0.0.1", "{what}");
        assert!(!s.stored_shape_is_wrong(id), "{what}: reloaded");
        find_another(&mut s);

        let build = crate::cmd::previews::PreviewBuild::default();
        crate::cmd::previews::run_photo_cancellable(jobs, Some(&build), false);
        assert_eq!(build.json()["wrongSize"], json!([id.0]), "{what}");
        assert!(!slots.is_empty() && slots.iter().all(|(cache, key)| cache.get(*key).is_none()), "{what}");
        assert!(s.stored_shape_is_wrong(id), "{what}");
    }
}

/// A relink while a build's thumbnail of the picture in the photo's place is being written to the cache, past the look at
/// whether the file was read again: that one is never there, and one kept under the same key meanwhile stays.
#[test]
fn a_relink_while_a_thumbnail_is_written_keeps_only_a_newer_one() {
    use std::sync::{Arc, Mutex, mpsc};
    let dir = TestDir::new("crop-relink-in-write");
    for (same_shape, newer) in [(true, false), (true, true), (false, false), (false, true)] {
        let what = format!("{same_shape}-{newer}");
        let file = dir.join(format!("{what}.png"));
        let own = plain_png(400, 600, true);
        std::fs::write(&file, &own).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.forget(id);
        let (writing, started) = mpsc::channel();
        let (go_on, wait) = mpsc::channel::<()>();
        let (writing, wait) = (Mutex::new(writing), Mutex::new(wait));
        // (the cache asks this as a write begins: the build's waits here until `go_on` is dropped)
        let gate = move || {
            if std::thread::current().name() == Some("lc-test-build") {
                let _ = writing.lock().unwrap().send(());
                let _ = wait.lock().unwrap().recv();
            }
            true
        };
        s.media.attach_disk_cache(&dir.join(format!("{what} cache")), 1 << 30, Some(Arc::new(gate)));

        std::fs::write(&file, if same_shape { plain_png(400, 600, false) } else { plain_png(600, 400, false) }).unwrap();
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        let (cache, key) = jobs[0].cache.clone().unwrap();
        let build = std::thread::Builder::new().name("lc-test-build".into());
        let build = build.spawn(move || crate::cmd::previews::run_photo(jobs, true)).unwrap();
        started.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        let found = dir.join(format!("{what} found.png"));
        std::fs::write(&found, &own).unwrap();
        s.execute("photo.relink", &json!({"id": id.0, "path": found.to_string_lossy()})).unwrap();
        assert!(cache.get(key).is_none(), "{what}");
        if newer {
            let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
            assert_eq!(jobs[0].cache.as_ref().unwrap().1, key, "{what}: the catalog has the same content");
            assert!(crate::cmd::previews::run_photo(jobs, true), "{what}");
        }
        drop(go_on);
        assert!(!build.join().unwrap(), "{what}: the photo isn't built");
        for kept in [cache.get_memory(key), cache.disk().unwrap().get(key).map(Arc::new)] {
            assert_eq!(kept.is_some(), newer, "{what}");
            if let Some(kept) = kept {
                let [red, _, blue, _] = kept.data[kept.data.len() / 2];
                assert!(red < blue, "{what}: the picture that was in its place");
            }
        }
        shows_its_own_file(&mut s, id, &what);
    }
}

/// The same while a build is about to write a thumbnail that is only in memory, as its first write failed: the relink clears
/// it there when its shape tells it is another, and the build's copy of it is not written.
#[test]
fn a_relink_before_a_thumbnail_is_written_again_keeps_only_a_newer_one() {
    use std::sync::{Arc, atomic::AtomicBool, atomic::Ordering, mpsc};
    let dir = TestDir::new("crop-relink-before-write");
    for (same_shape, newer) in [(true, false), (false, false), (false, true)] {
        let what = format!("{same_shape}-{newer}");
        let file = dir.join(format!("{what}.png"));
        let own = plain_png(400, 600, true);
        std::fs::write(&file, &own).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.media.forget(id);
        let writable = Arc::new(AtomicBool::new(false));
        let gate = writable.clone();
        s.media.attach_disk_cache(&dir.join(format!("{what} cache")), 1 << 30, Some(Arc::new(move || gate.load(Ordering::SeqCst))));

        std::fs::write(&file, if same_shape { plain_png(400, 600, false) } else { plain_png(600, 400, false) }).unwrap();
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        let (cache, key) = jobs[0].cache.clone().unwrap();
        assert!(!crate::cmd::previews::run_photo(jobs, false), "{what}: the disk takes no write");
        assert!(cache.get_memory(key).is_some() && cache.disk().unwrap().get(key).is_none(), "{what}: only in memory");
        writable.store(true, Ordering::SeqCst);

        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
        assert_eq!(jobs[0].cache.as_ref().unwrap().1, key, "{what}");
        let (taken, started) = mpsc::channel();
        let (go_on, wait) = mpsc::channel::<()>();
        let build = std::thread::spawn(move || {
            crate::media::BEFORE_WRITING_CACHED.set(Some(Box::new(move || {
                let _ = taken.send(());
                let _ = wait.recv();
            })));
            crate::cmd::previews::run_photo(jobs, false)
        });
        started.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        let found = dir.join(format!("{what} found.png"));
        std::fs::write(&found, &own).unwrap();
        s.execute("photo.relink", &json!({"id": id.0, "path": found.to_string_lossy()})).unwrap();
        assert!(same_shape || cache.get(key).is_none(), "{what}");
        if newer {
            let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(300));
            assert!(crate::cmd::previews::run_photo(jobs, true), "{what}");
        }
        drop(go_on);
        assert!(!build.join().unwrap(), "{what}: the photo isn't built");
        if same_shape {
            // (nothing tells that the one in memory is another picture, but it goes no further)
            assert!(cache.disk().unwrap().get(key).is_none(), "{what}");
            continue;
        }
        for kept in [cache.get_memory(key), cache.disk().unwrap().get(key).map(Arc::new)] {
            assert_eq!(kept.is_some(), newer, "{what}");
            if let Some(kept) = kept {
                let [red, _, blue, _] = kept.data[kept.data.len() / 2];
                assert!(red < blue, "{what}: the picture that was in its place");
            }
        }
        shows_its_own_file(&mut s, id, &what);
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

    let build = crate::cmd::previews::PreviewBuild { shapes: s.media.built_shapes.clone(), ..Default::default() };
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
    s.learn_built_shapes();
    assert!(cache.get(key).is_none());
}

/// Two photos of the same picture, each in a file of its own, share the views kept of it. When the file of one turns out
/// to be another by now, that photo no longer shows them, but the other one, offline, still does; an undo changes
/// neither. Once the other's file was replaced too, nothing needs them and they go. A virtual copy of the replaced photo
/// is of the same file: it doesn't show the view kept of its own edit either.
#[test]
fn a_view_that_another_photo_shares_stays_for_that_photo() {
    let dir = TestDir::new("crop-shared-view");
    for found_by in ["loupe", "whole view", "thumbnail", "build", "late render"] {
        let files = ["replaced", "offline"].map(|name| dir.join(format!("{found_by} {name}.png")));
        std::fs::write(&files[0], png(1200, 1800)).unwrap();
        std::fs::write(&files[1], png(1000, 1500)).unwrap();
        let mut s = Session::new().with_fs();
        let paths = files.each_ref().map(|f| f.to_string_lossy());
        let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
        let [replaced, offline] = [0, 1].map(|i| lightcraft_catalog::PhotoId(r["imported"][i].as_u64().unwrap()));
        // (an import leaves a file with content it knows out; a reload doesn't)
        std::fs::copy(&files[0], &files[1]).unwrap();
        s.execute("photo.reload", &json!({"ids": [offline.0]})).unwrap();
        let mut shared = Vec::new();
        for apply_crop in [true, false] {
            let view = s.loupe_job(offline, 400, 400, apply_crop).unwrap();
            shared.push(view.view_cache.clone().unwrap());
            assert!(view.run().rendered.is_ok());
            let own = s.loupe_job(replaced, 400, 400, apply_crop).unwrap();
            assert!(own.view_cache.as_ref().unwrap().1 == shared.last().unwrap().1 && own.cached_view().is_some(), "{found_by}");
        }
        let virtual_copy = |s: &mut Session| {
            s.selection = crate::Selection { ids: vec![replaced], active: Some(replaced) };
            let r = s.execute("photo.virtualCopy", &json!({"ids": [replaced.0]})).unwrap();
            lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap())
        };
        let copy = virtual_copy(&mut s);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
        let view = s.loupe_job(copy, 400, 400, true).unwrap();
        let copied = view.view_cache.clone().unwrap();
        assert!(view.run().rendered.is_ok() && copied.1 != shared[0].1, "{found_by}: a view of its own");
        assert!(s.loupe_job(copy, 400, 400, true).unwrap().cached_view().is_some(), "{found_by}");
        let still_shown = |s: &mut Session, what: &str| {
            assert!(s.loupe_job(copy, 400, 400, true).unwrap().cached_view().is_none(), "{found_by}, {what}: the copy");
            assert!(s.stored_shape_is_wrong(copy), "{found_by}, {what}: the copy");
            for apply_crop in [true, false] {
                assert!(s.loupe_job(replaced, 400, 400, apply_crop).unwrap().cached_view().is_none(), "{found_by}, {what}");
                let shown = s.loupe_job(offline, 400, 400, apply_crop).unwrap().run().rendered.unwrap().image;
                assert!(shown.width < shown.height, "{found_by}, {what}: {} × {}", shown.width, shown.height);
            }
            assert!(s.stored_shape_is_wrong(replaced) && !s.stored_shape_is_wrong(offline), "{found_by}, {what}");
        };

        let find = |s: &mut Session, id, found_by| match found_by {
            "build" => {
                let params = json!({"size": "standard", "edge": 1200, "ids": [id], "wait": true, "force": true});
                assert_eq!(s.execute("library.buildPreviews", &params).unwrap()["wrongSize"], json!([id]));
            }
            _ => {
                let id = lightcraft_catalog::PhotoId(id);
                let job = match found_by {
                    "loupe" | "late render" => s.loupe_job(id, 1200, 1200, true),
                    "whole view" => s.loupe_job(id, 1200, 1200, false),
                    _ => s.thumb_job(id, 64),
                };
                let r = job.unwrap().run();
                assert!(r.rendered.is_ok(), "{found_by}");
                s.accept(&r);
            }
        };
        std::fs::remove_file(&files[1]).unwrap();
        s.media.forget(offline);
        if found_by == "late render" {
            // (it read the file before the other picture took its place)
            let earlier = s.loupe_job(replaced, 1200, 1200, true).unwrap().run_staged(&mut |_| {
                std::fs::write(&files[0], png(1800, 1200)).unwrap();
                find(&mut s, replaced.0, found_by);
                Ok(false)
            });
            s.accept(&earlier);
        } else {
            std::fs::write(&files[0], png(1800, 1200)).unwrap();
            s.media.forget(replaced);
            find(&mut s, replaced.0, found_by);
        }
        still_shown(&mut s, "found");
        s.selection = crate::Selection { ids: vec![replaced], active: Some(replaced) };
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        still_shown(&mut s, "undone");
        let later = virtual_copy(&mut s);
        assert!(s.stored_shape_is_wrong(later), "{found_by}: a copy made since");

        std::fs::write(&files[1], png(1800, 1200)).unwrap();
        s.media.forget(offline);
        // (the thumbnail made of the other photo's new file is kept for this one too, and says nothing about its file)
        find(&mut s, offline.0, if found_by == "thumbnail" { "loupe" } else { found_by });
        assert!(shared.iter().chain([&copied]).all(|(cache, key)| cache.get(*key).is_none()), "{found_by}: both replaced");
    }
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
            let info = lightcraft_pipeline::SourceInfo { raw: developed, embedded_preview: !developed, ..Default::default() };
            Ok((lightcraft_raster::Rgb32f::filled(600, 338, [0.2; 3]), info))
        }));
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.selection = crate::Selection { ids: vec![id], active: Some(id) };
        s.media.reduced_loader = Some(Arc::new(move |_, _, _| {
            let info = lightcraft_pipeline::SourceInfo { raw: developed, embedded_preview: !developed, ..Default::default() };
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

/// Choosing a lens for a raw, or taking that back, drops its pixels, and so does Discard Preview Cache; its file is still
/// the same one. A crop made before the file is decoded again warns all the same, until the photo is reloaded.
#[test]
fn the_warning_outlives_a_lens_choice_its_undo_and_the_pixels() {
    use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering};
    const LENS: &str = "Testcam 50mm f/1.8";
    let db = lightcraft_lensdb::LensDb::parse(
        r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let dir = TestDir::new("crop-lens-choice");
    let file = dir.join("DSC_0030.dng");
    std::fs::write(&file, [1; 16]).unwrap();
    let mut s = Session::new().with_fs();
    let meta = lightcraft_catalog::Meta { make: "Testcam".into(), camera: "Testcam TC-1".into(), focal_mm: Some(50.0), ..Default::default() };
    let (kind, format) = (lightcraft_catalog::MediaKind::Raw, String::from("DNG"));
    let probed = crate::media::ProbeInfo { kind, format, width: 600, height: 400, meta, ..Default::default() };
    s.media.file_probe = Some(Arc::new(move |_| Ok(probed.clone())));
    let decodes = Arc::new(AtomicUsize::new(0));
    let count = decodes.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        count.fetch_add(1, Ordering::Relaxed);
        let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        Ok((lightcraft_raster::Rgb32f::filled(600, 338, [0.2; 3]), info))
    }));
    s.media.reduced_loader = None;
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    s.render_now(id, 800, 800).unwrap();
    let decoded = decodes.load(Ordering::Relaxed);
    assert!(decoded > 0 && s.stored_shape_is_wrong(id));
    let choose = |s: &mut Session| {
        let r = crate::cmd::lens_choice::choose_from(s, &db, LENS, &[id]).unwrap();
        assert_eq!(r["chosen"], json!([id.0]), "{r}");
    };
    let crop = |s: &mut Session| s.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap()["warning"].is_string();

    choose(&mut s);
    assert!(s.stored_shape_is_wrong(id), "a lens was chosen");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().embedded_lens.is_none());
    assert!(crop(&mut s), "the choice was undone");
    choose(&mut s);
    assert!(crop(&mut s), "a lens was chosen again");
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert!(crop(&mut s), "the pixels were dropped");
    assert_eq!(decodes.load(Ordering::Relaxed), decoded, "none of it decoded the file");

    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert!(!crop(&mut s), "reloaded");
}

/// A picture that is no raw, in the place of one, is not the raw's embedded preview: its shape counts, and no view of it
/// is kept as the raw's.
#[test]
fn a_picture_in_the_place_of_a_raw_is_taken_for_another_shape() {
    let dir = TestDir::new("crop-raw-replaced");
    let file = dir.join("DSC_0028.dng");
    std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert!(s.catalog.photo(id).unwrap().develops_raw());
    for replaced in [false, true] {
        if replaced {
            std::fs::write(&file, png(400, 601)).unwrap();
            s.media.forget(id);
            s.media.rendered.clear();
        }
        let job = s.loupe_job(id, 800, 800, true).unwrap();
        let (cache, key) = job.view_cache.clone().unwrap();
        let done = job.run();
        assert!(done.rendered.is_ok());
        assert_eq!(cache.get(key).is_none(), replaced);
        s.accept(&done);
        assert_eq!(s.stored_shape_is_wrong(id), replaced);
    }
}

/// Recheck Preview-Only Raws reads the file as Reload does: the raw put back in its place takes the warning back, though
/// nothing in the catalog changes.
#[test]
fn a_recheck_of_the_file_put_back_takes_the_warning_back() {
    let dir = TestDir::new("crop-recheck-put-back");
    let file = dir.join("DSC_0029.orf");
    std::fs::write(&file, crate::files::tests::sensor_orf()).unwrap();
    let own = std::fs::read(&file).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let stored = s.catalog.photo(id).unwrap().clone();
    std::fs::write(&file, png(200, 901)).unwrap();
    s.render_now(id, 800, 800).unwrap();
    assert!(s.stored_shape_is_wrong(id), "{} × {}", stored.width, stored.height);
    std::fs::write(&file, own).unwrap();
    let r = s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert_eq!((&r["checked"], &r["updated"]), (&json!(1), &json!([])));
    assert_eq!(s.catalog.photo(id).unwrap(), &stored);
    assert!(!s.stored_shape_is_wrong(id));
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
