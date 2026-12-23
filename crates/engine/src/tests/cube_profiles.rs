//! `.cube` LUT profiles across the paths a photo renders through (issue #1001 regression pass):
//! preview, thumbnail, profile-browser variant and export all render the look; deleting the
//! profile removes only the library's own copy and leaves its photos' cached renders behind (their
//! keys change); an export prepared before a library switch keeps the look in every frame; the
//! library's copy edited on disk re-keys its photos' renders, and an unchanged copy keeps its keys
//! across a restart.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::Session;
use lightcraft_catalog::PhotoId;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-cube-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A warm `.cube` look of `n` points per axis: red up by `red`, blue down to `blue`.
fn warm_cube(n: usize, red: f32, blue: f32) -> String {
    let mut cube = format!("TITLE \"Warm Regression\"\nLUT_3D_SIZE {n}\n");
    let f = |v: usize| v as f32 / (n - 1) as f32;
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                cube.push_str(&format!("{} {} {}\n", (f(r) * red).min(1.0), f(g), f(b) * blue));
            }
        }
    }
    cube
}

/// `cube` imported from `src/Warm Regression Looks/warm.cube` into `s`, on its first photo at
/// 100 %: the profile's id and the photo.
fn import_on_first_photo(s: &mut Session, src: &Path, cube: &str) -> (String, PhotoId) {
    let pack = src.join("Warm Regression Looks");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("warm.cube"), cube).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    (id, photo)
}

fn mean(img: &lightcraft_raster::Rgba8, k: usize) -> f64 {
    img.data.iter().map(|p| f64::from(p[k])).sum::<f64>() / img.data.len().max(1) as f64
}

/// `looked` is `plain` with the warm look: redder and less blue.
fn assert_warmer(what: &str, plain: &lightcraft_raster::Rgba8, looked: &lightcraft_raster::Rgba8) {
    assert!(
        mean(looked, 0) > mean(plain, 0) + 1.0 && mean(looked, 2) + 1.0 < mean(plain, 2),
        "{what}: R {} → {}, B {} → {}",
        mean(plain, 0),
        mean(looked, 0),
        mean(plain, 2),
        mean(looked, 2)
    );
}

/// Photo `photo`'s cached-render keys in `s`: its thumbnail's, its loupe view's and its profile
/// browser variant's (with its own settings).
fn keys(s: &mut Session, photo: PhotoId) -> (lightcraft_preview::Hash128, lightcraft_preview::Hash128, lightcraft_preview::Hash128) {
    let p = s.catalog.photo(photo).unwrap().clone();
    let thumb = s.thumb_job(photo, 64).unwrap().cache.unwrap().1;
    let variant = s.variant_job(photo, &p.develop, 64).unwrap().cache.unwrap().1;
    (thumb, s.view_key(&p, true), variant)
}

/// The settings of photo `photo` with its profile at Amount `amount`.
fn at_amount(s: &Session, photo: PhotoId, amount: f64) -> lightcraft_develop::DevelopSettings {
    let mut d = (*s.catalog.photo(photo).unwrap().develop).clone();
    d.profile.amount = amount;
    d
}

/// An imported `.cube` renders its look in the preview, the thumbnail, the profile browser's
/// variant thumbnail and the export (Amount 0: the photo as it was in each).
#[test]
fn a_cube_profile_renders_in_preview_thumbnail_variant_and_export() {
    let (src, lib) = (temp_dir("paths-src"), temp_dir("paths-lib"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(9, 1.3, 0.6));
    let (space, depth) = (lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8);
    let looked = (
        s.render_now(photo, 48, 32).unwrap().image,
        s.thumb_job(photo, 64).unwrap().run().rendered.unwrap().image,
        s.variant_job(photo, &at_amount(&s, photo, 100.0), 64).unwrap().run().rendered.unwrap().image,
        s.render_export(photo, 48, 32, space, depth).unwrap().image,
    );
    let plain_variant = s.variant_job(photo, &at_amount(&s, photo, 0.0), 64).unwrap().run().rendered.unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    let plain = (
        s.render_now(photo, 48, 32).unwrap().image,
        s.thumb_job(photo, 64).unwrap().run().rendered.unwrap().image,
        s.render_export(photo, 48, 32, space, depth).unwrap().image,
    );
    assert_warmer("preview", &plain.0, &looked.0);
    assert_warmer("thumbnail", &plain.1, &looked.1);
    assert_warmer("profile browser variant", &plain_variant, &looked.2);
    assert_warmer("export", &plain.2, &looked.3);
    for d in [&src, &lib] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Deleting an imported `.cube` profile removes the library's own copy (only a file inside its
/// `Profiles/` folder: an entry pointing elsewhere keeps its file), and a photo that still names
/// it renders as with no profile, under new cache keys (its cached renders with the look are not
/// shown again).
#[test]
fn deleting_a_cube_profile_removes_only_its_library_copy_and_rekeys_its_photos() {
    let (src, lib) = (temp_dir("delete-src"), temp_dir("delete-lib"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(5, 1.3, 0.6));
    let copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == id).unwrap().file);
    assert!(copy.starts_with(lib.join("Profiles")) && copy.exists(), "{}", copy.display());
    let looked = s.render_now(photo, 48, 32).unwrap().image;
    let before = keys(&mut s, photo);
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    let plain = s.render_now(photo, 48, 32).unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    // the profile setting as develop.get and photo.inspect report it
    let reported = |s: &mut Session| {
        [
            ("develop.get", s.execute("develop.get", &json!({"id": photo.0})).unwrap()["profile"].clone()),
            ("photo.inspect", s.execute("photo.inspect", &json!({"id": photo.0})).unwrap()["develop"]["profile"].clone()),
        ]
    };
    for (what, p) in reported(&mut s) {
        assert!(p.get("missing").is_none(), "{what}: {p}");
    }
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(!copy.exists(), "the library's copy is removed");
    assert!(s.profile_info(&id).is_none(), "nothing names it any more");
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id, "the photo keeps its setting");
    // automation says the profile is missing, beside the id it keeps
    for (what, p) in reported(&mut s) {
        assert!(p["id"] == id.as_str() && p["missing"] == true, "{what}: {p}");
    }
    let after = s.render_now(photo, 48, 32).unwrap().image;
    assert_ne!(after.data, looked.data);
    assert_eq!(after.data, plain.data, "it renders as with no profile");
    let now = keys(&mut s, photo);
    assert!(now.0 != before.0 && now.1 != before.1 && now.2 != before.2, "the renders with the look are not reused: {before:?} → {now:?}");

    // an entry whose file lies outside the library's Profiles folder: deleting it leaves that file
    let (id2, _) = import_on_first_photo(&mut s, &src.join("again"), &warm_cube(5, 1.2, 0.7));
    let outside = src.join("outside.cube");
    std::fs::write(&outside, warm_cube(5, 1.2, 0.7)).unwrap();
    s.lut_profiles.iter_mut().find(|p| p.id == id2).unwrap().file = outside.to_string_lossy().to_string();
    s.execute("profile.deleteImported", &json!({"id": id2})).unwrap();
    assert!(outside.exists(), "a file outside Profiles/ is never deleted");
    assert!(s.lut_profiles.is_empty());
    for d in [&src, &lib] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Export frames prepared before another library opens keep the `.cube` look they were prepared
/// with, every one of them.
#[test]
fn export_frames_keep_their_cube_profile_across_a_library_switch() {
    let src = temp_dir("switch-src");
    let (a, b) = (temp_dir("switch-a"), temp_dir("switch-b"));
    let mut s = Session::new().with_fs();
    s.open_library(&a, true).unwrap();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(5, 1.3, 0.6));
    let (space, depth) = (lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8);
    let frames: Vec<_> = [(48, 32), (40, 40), (32, 48)].iter().map(|&(w, h)| s.export_job(photo, w, h, space, depth).unwrap()).collect();
    let with_look: Vec<_> = [(48, 32), (40, 40), (32, 48)].iter().map(|&(w, h)| s.render_export(photo, w, h, space, depth).unwrap().image).collect();
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    let plain = s.render_export(photo, 48, 32, space, depth).unwrap().image;
    assert_warmer("export", &plain, &with_look[0]);
    s.persist().unwrap();
    s.close_library().unwrap();
    s.open_library(&b, true).unwrap();
    for (i, job) in frames.into_iter().enumerate() {
        assert_eq!(job.run().rendered.unwrap().image.data, with_look[i].data, "frame {i} renders with the look it was prepared with");
    }
    for d in [&src, &a, &b] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// An unchanged `.cube` keeps its photos' cache keys across a restart (nothing renders again);
/// the library's copy edited on disk gives them new keys and the new look on the next open.
#[test]
fn a_cube_keeps_its_keys_across_a_restart_until_its_copy_changes() {
    let (src, lib) = (temp_dir("restart-src"), temp_dir("restart-lib"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(5, 1.3, 0.6));
    let first = keys(&mut s, photo);
    let looked = s.render_now(photo, 48, 32).unwrap().image;
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);

    // a new process, the library unchanged: the same keys and pixels
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(keys(&mut s, photo), first, "an unchanged .cube keeps its keys across a restart");
    assert_eq!(s.render_now(photo, 48, 32).unwrap().image.data, looked.data);
    let copy = PathBuf::from(&s.lut_profiles.iter().find(|p| p.id == id).unwrap().file);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);

    // the library's copy edited: new keys, the new look
    std::fs::write(&copy, warm_cube(5, 1.0, 0.2)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let edited = keys(&mut s, photo);
    assert!(edited.0 != first.0 && edited.1 != first.1 && edited.2 != first.2, "the edited copy re-keys: {first:?} → {edited:?}");
    assert_ne!(s.render_now(photo, 48, 32).unwrap().image.data, looked.data, "and renders its new look");
    drop(s);
    for d in [&src, &lib] {
        let _ = std::fs::remove_dir_all(d);
    }
}
