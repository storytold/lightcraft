//! Issue #7396: photos with the same stored content share their kept thumbnails, and the file of one was replaced by
//! another picture without a reload.

use lightcraft_catalog::PhotoId;
use lightcraft_raster::Rgba8;
use serde_json::json;

use super::TestDir;
use crate::Session;

const OWN: [u8; 4] = [40, 90, 200, 255];
const OTHER: [u8; 4] = [200, 90, 40, 255];

fn of_colour(w: usize, h: usize, colour: [u8; 4]) -> Rgba8 {
    Rgba8 { width: w, height: h, data: vec![colour; w * h] }
}

fn png(image: &Rgba8) -> Vec<u8> {
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(image), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

/// Two photos with the same stored content, each in a file of its own.
fn sharing(s: &mut Session, files: &[std::path::PathBuf; 2], content: &[u8], first: &[u8]) -> [PhotoId; 2] {
    std::fs::write(&files[0], content).unwrap();
    std::fs::write(&files[1], first).unwrap();
    let r = s.execute("library.import", &json!({"paths": files.each_ref().map(|f| f.to_string_lossy())})).unwrap();
    let ids = [0, 1].map(|i| PhotoId(r["imported"][i].as_u64().unwrap()));
    // (an import leaves a file with content it knows out; a reload doesn't)
    std::fs::write(&files[1], content).unwrap();
    s.execute("photo.reload", &json!({"ids": [ids[1].0]})).unwrap();
    let [a, b] = ids.map(|id| s.catalog.photo(id).unwrap().content_hash.clone());
    assert!(a.is_some() && a == b);
    ids
}

/// Only what is on disk is left of the session's pictures, and nothing is known of the files.
fn later_session(s: &mut Session, cache: &std::path::Path) {
    s.media.attach_disk_cache(cache, 1 << 30, None);
    s.media.clear_sources();
}

/// Whether the picture is the one that took the file's place.
fn is_other(image: &Rgba8) -> bool {
    let [red, _, blue, _] = image.data[image.data.len() / 2];
    red > blue
}

fn shows_other(s: &mut Session, id: PhotoId) -> bool {
    let r = s.thumb_job(id, 64).unwrap().run();
    s.accept(&r);
    is_other(&r.rendered.unwrap().image)
}

/// Whichever render finds the other picture, and whether or not a thumbnail was kept before: the replaced photo shows the
/// new picture, and the photo whose file is unchanged its own, in a later session too. Once the second file was replaced as
/// well, the thumbnail of the picture neither has any more is not shown for either, now or later.
#[test]
fn a_replaced_file_changes_only_its_own_photos_thumbnail() {
    let dir = TestDir::new("shared-thumbnail");
    let (own, other) = (png(&of_colour(400, 600, OWN)), png(&of_colour(600, 400, OTHER)));
    for (found_by, kept_before) in [("thumbnail", false), ("build", false), ("build", true), ("loupe", false), ("loupe", true)] {
        let what = format!("{found_by}, kept before: {kept_before}");
        let name = format!("{found_by}-{kept_before}");
        let files = ["replaced", "unchanged"].map(|f| dir.join(format!("{name} {f}.png")));
        let cache = dir.join(format!("{name} cache"));
        let mut s = Session::new().with_fs();
        let [replaced, unchanged] = sharing(&mut s, &files, &own, &png(&of_colour(300, 500, OWN)));
        later_session(&mut s, &cache);
        if kept_before {
            assert!(!shows_other(&mut s, replaced) && !shows_other(&mut s, unchanged), "{what}: as stored");
        }
        let find = |s: &mut Session, id: PhotoId| {
            s.media.clear_sources();
            match found_by {
                "build" => {
                    let params = json!({"size": "standard", "edge": 300, "ids": [id.0], "wait": true, "force": true});
                    let r = s.execute("library.buildPreviews", &params).unwrap();
                    assert!(r["failed"] == 0 && r["wrongSize"] == json!([id.0]), "{what}: {r}");
                }
                "loupe" => {
                    let r = s.loupe_job(id, 300, 300, true).unwrap().run();
                    s.accept(&r);
                }
                _ => assert!(shows_other(s, id), "{what}: the thumbnail that finds it"),
            }
            assert!(s.stored_shape_is_wrong(id), "{what}");
        };

        std::fs::write(&files[0], &other).unwrap();
        find(&mut s, replaced);
        assert!(shows_other(&mut s, replaced), "{what}: the replaced photo");
        assert!(!shows_other(&mut s, unchanged), "{what}: the unchanged photo");
        later_session(&mut s, &cache);
        assert!(!shows_other(&mut s, unchanged), "{what}: the unchanged photo, later");

        std::fs::write(&files[1], &other).unwrap();
        let r = s.loupe_job(replaced, 300, 300, true).unwrap().run();
        s.accept(&r);
        let r = s.loupe_job(unchanged, 300, 300, true).unwrap().run();
        s.accept(&r);
        for session in ["now", "later"] {
            assert!([replaced, unchanged].into_iter().all(|id| shows_other(&mut s, id)), "{what}: both replaced, {session}");
            later_session(&mut s, &cache);
        }
    }
}

/// The thumbnail of a file that is another than stored is still kept, for that file: a later session shows it without
/// reading the file. Two photos whose files are as stored share theirs.
#[test]
fn thumbnails_are_kept_for_a_replaced_file_and_shared_by_unchanged_ones() {
    let dir = TestDir::new("shared-thumbnail-kept");
    let files = ["a.png", "b.png"].map(|f| dir.join(f));
    let cache = dir.join("cache");
    let mut s = Session::new().with_fs();
    let [a, b] = sharing(&mut s, &files, &png(&of_colour(400, 600, OWN)), &png(&of_colour(300, 500, OWN)));
    later_session(&mut s, &cache);
    assert!(!shows_other(&mut s, a));
    std::fs::remove_file(&files[1]).unwrap();
    assert!(!shows_other(&mut s, b), "from the thumbnail of the same content");

    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: b }).unwrap();
    std::fs::write(&files[0], png(&of_colour(600, 400, OTHER))).unwrap();
    s.media.clear_sources();
    let r = s.loupe_job(a, 300, 300, true).unwrap().run();
    s.accept(&r);
    assert!(shows_other(&mut s, a));
    std::fs::remove_file(&files[0]).unwrap();
    later_session(&mut s, &cache);
    assert!(shows_other(&mut s, a), "later");
}

/// The same for the camera's own preview, which is the thumbnail of an unedited raw. One of another shape than stored may
/// also be trimmed by the camera, so it is kept as well: the file is not read for it again.
#[test]
fn a_replaced_raws_camera_preview_is_not_shown_for_the_unchanged_one() {
    use std::sync::{Arc, Mutex};
    let dir = TestDir::new("shared-camera-preview");
    let files = ["replaced.dng", "unchanged.dng"].map(|f| dir.join(f));
    let cache = dir.join("cache");
    let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut s = Session::new().with_fs();
    let first = [dng.as_slice(), &[0; 16]].concat();
    let [replaced, unchanged] = sharing(&mut s, &files, &dng, &first);
    let p = s.catalog.photo(replaced).unwrap();
    let (w, h) = (p.width as usize, p.height as usize);
    let reads = Arc::new(Mutex::new(Vec::new()));
    s.media.preview_loader = Some(Arc::new({
        let reads = reads.clone();
        move |path: &str, _| {
            reads.lock().unwrap().push(path.to_owned());
            Some(if path.ends_with("unchanged.dng") { of_colour(w, h, OWN) } else { of_colour(w, h * 3, OTHER) })
        }
    }));
    let quick = |s: &mut Session, id: PhotoId| {
        let job = s.thumb_job(id, 64).unwrap();
        let r = s.quick_thumb_job(&job).unwrap().run();
        assert_eq!(r.quick, Some(crate::media::QuickSource::Embedded));
        is_other(&r.rendered.unwrap().image)
    };
    later_session(&mut s, &cache);
    assert!(quick(&mut s, replaced) && quick(&mut s, replaced));
    assert_eq!(reads.lock().unwrap().len(), 1, "kept");
    assert!(!quick(&mut s, unchanged), "the unchanged photo");

    // (the raw itself decodes to another shape)
    let picture = Arc::new(lightcraft_raster::Rgb32f::filled(w, h * 3, [0.2; 3]));
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    s.media.insert_with_info(replaced, crate::media::SourceLevel::Preview, picture, info);
    assert!(s.stored_shape_is_wrong(replaced));
    assert!(quick(&mut s, replaced), "the replaced photo, once that is known");
    assert!(!quick(&mut s, unchanged));
}
