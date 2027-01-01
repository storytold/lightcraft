//! `.cube` LUT profiles across the paths a photo renders through (issue #1001 regression pass):
//! preview, thumbnail, profile-browser variant and export all render the look; deleting the
//! profile removes only the library's own copy and leaves its photos' cached renders behind (their
//! keys change); an export prepared before a library switch keeps the look in every frame; the
//! library's copy edited on disk re-keys its photos' renders, and an unchanged copy keeps its keys
//! across a restart.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::TestDir;
use crate::Session;
use lightcraft_catalog::PhotoId;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-cube-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A warm `.cube` look of `n` points per axis: red up by `red`, blue down to `blue`.
pub(super) fn warm_cube(n: usize, red: f32, blue: f32) -> String {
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
pub(super) fn import_on_first_photo(s: &mut Session, src: &Path, cube: &str) -> (String, PhotoId) {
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

/// A new library with the warm look imported and on its first photo: the source folder and the library's (gone with the
/// test), the session, the profile's id and the photo.
pub(super) fn library_with_warm_look(tag: &str) -> (TestDir, TestDir, Session, String, PhotoId) {
    let (src, lib) = (TestDir::new(&format!("{tag}-src")), TestDir::new(&format!("{tag}-lib")));
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, true).unwrap();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(5, 1.3, 0.6));
    (src, lib, s, id, photo)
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
    // the photo moves to Color (#6347); back in History it names the deleted profile again
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, "lc.color");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id, "Undo gives the photo its deleted profile back");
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

/// Deleting a profile that user presets and photos use moves them to Color (issue #6347): a preset made here and one
/// read from XMP alike, the photos in one undo step with a History step each, Recently Deleted and Local ones too; the
/// album asked for holds the photos it can (neither of those). Older History steps keep the profile, and Undo gives
/// the photos their deleted profile back. `profile.usage` tells all of it beforehand.
#[test]
fn deleting_a_used_profile_moves_its_presets_and_photos_to_color() {
    let (_src, _lib, mut s, id, first) = library_with_warm_look("used");
    s.execute("preset.create", &json!({"name": "Warm Made Here", "groups": ["profile"]})).unwrap();
    // a preset read from XMP names the profile by its reference too
    let mut xmp = s.presets.iter().find(|p| p.name == "Warm Made Here").unwrap().clone();
    (xmp.id, xmp.name) = ("user.xmp-warm".into(), "Warm From XMP".into());
    xmp.settings["profile"]["look"] = json!({"name": "Warm Regression", "group": "Warm Regression Looks", "amount": 100.0});
    s.presets.push(xmp);
    let others: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).filter(|p| *p != first).take(3).collect();
    let (second, browsed, untouched) = (others[0], others[1], others[2]);
    for photo in [second, browsed] {
        s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
        s.execute("develop.profile", &json!({"id": id})).unwrap();
    }
    s.execute("photo.delete", &json!({"ids": [second.0]})).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::SetLocal { id: browsed, local: true }).unwrap();
    let untouched_before = s.catalog.photo(untouched).unwrap().develop.clone();
    let steps = s.catalog.photo(first).unwrap().history.len();

    let usage = s.execute("profile.usage", &json!({"id": id})).unwrap();
    assert_eq!(
        (usage["presets"].as_array().unwrap().len(), usage["photos"].as_u64(), usage["inRecentlyDeleted"].as_u64(), usage["forAlbum"].as_u64()),
        (2, Some(3), Some(1), Some(1)),
        "{usage}"
    );

    let r = s.execute("profile.deleteImported", &json!({"id": id, "album": "Warm photos"})).unwrap();
    assert_eq!((r["presets"].as_array().unwrap().len(), r["photos"].as_u64()), (2, Some(3)), "{r}");
    for photo in [first, second, browsed] {
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, "lc.color", "photo {}", photo.0);
    }
    assert_eq!(s.catalog.photo(untouched).unwrap().develop, untouched_before, "a photo that didn't use it is left alone");
    for name in ["Warm Made Here", "Warm From XMP"] {
        let p = &s.presets.iter().find(|p| p.name == name).unwrap().settings["profile"];
        assert!(p["id"] == "lc.color" && p.get("look").is_none(), "{name}: {p}");
    }
    let history = &s.catalog.photo(first).unwrap().history;
    assert_eq!(history.len(), steps + 1, "one new History step");
    assert!(history[..steps].iter().any(|h| h.settings.profile.id == id), "older steps keep the profile");
    let album = s.catalog.album(lightcraft_catalog::AlbumId(r["album"].as_u64().unwrap())).unwrap();
    assert!(album.name == "Warm photos" && album.photos == vec![first], "{:?}", album.photos);

    s.execute("edit.undo", &json!({})).unwrap();
    for photo in [first, second, browsed] {
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, id, "one undo step for all of them");
    }
}

/// Deleting a group moves what uses any of its profiles to Color, and `profile.usage` sums them; a profile nothing
/// uses is deleted as before, with no undo step.
#[test]
fn deleting_a_group_moves_what_uses_any_of_its_profiles_and_an_unused_profile_leaves_no_undo_step() {
    let (src, _lib, mut s, warm, first) = library_with_warm_look("group");
    let pack = src.join("Warm Regression Looks");
    std::fs::write(pack.join("cool.cube"), warm_cube(5, 0.8, 1.0).replacen("Warm Regression", "cool", 1)).unwrap();
    std::fs::write(pack.join("spare.cube"), warm_cube(5, 1.1, 0.9).replacen("Warm Regression", "spare", 1)).unwrap();
    s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let id_of = |s: &Session, name: &str| s.lut_profiles.iter().find(|p| p.name == name).unwrap().id.clone();
    let (cool, spare) = (id_of(&s, "cool"), id_of(&s, "spare"));
    let second = s.catalog.photos().map(|p| p.id).find(|p| *p != first).unwrap();
    s.execute("library.select", &json!({"ids": [second.0]})).unwrap();
    let own = s.catalog.photo(second).unwrap().develop.profile.id.clone();
    s.execute("develop.profile", &json!({"id": cool})).unwrap();
    s.execute("preset.create", &json!({"name": "Cool", "groups": ["profile"]})).unwrap();

    // nothing uses `spare`: deleted as before, and Undo still takes back the last edit
    s.execute("profile.moveImported", &json!({"id": spare, "group": "Spare"})).unwrap();
    let r = s.execute("profile.deleteGroup", &json!({"group": "Spare"})).unwrap();
    assert!(r["presets"] == json!([]) && r["photos"] == 0 && r.get("album").is_none(), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(second).unwrap().develop.profile.id, own, "no empty undo step came between");
    s.execute("edit.redo", &json!({})).unwrap();

    let group = s.lut_profiles.iter().find(|p| p.id == warm).unwrap().group.clone();
    let usage = s.execute("profile.usage", &json!({"group": group})).unwrap();
    assert_eq!((usage["presets"].as_array().unwrap().len(), usage["photos"].as_u64()), (1, Some(2)), "{usage}");
    let r = s.execute("profile.deleteGroup", &json!({"group": group})).unwrap();
    assert_eq!((r["presets"].as_array().unwrap().len(), r["photos"].as_u64()), (1, Some(2)), "{r}");
    for photo in [first, second] {
        assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, "lc.color");
    }
    assert_eq!(s.presets.iter().find(|p| p.name == "Cool").unwrap().settings["profile"]["id"], "lc.color");
}

/// A group is deleted whole or not at all (issue #6347): when the library's copy of one of its profiles can't be removed,
/// every profile stays, with its copy, and the presets and photos stay on theirs. The error names the profile, not a
/// path of the library's own. Once the copy can go, deleting works and leaves nothing behind.
#[test]
fn a_group_with_a_copy_that_cannot_be_deleted_stays_whole() {
    let (src, lib, mut s, warm, photo) = library_with_warm_look("stuck");
    s.execute("preset.create", &json!({"name": "Warm", "groups": ["profile"]})).unwrap();
    let pack = src.join("Warm Regression Looks");
    std::fs::write(pack.join("stuck.cube"), warm_cube(5, 0.8, 1.0).replacen("Warm Regression", "stuck", 1)).unwrap();
    s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    s.execute("profile.favorite", &json!({"id": warm})).unwrap();
    let copy_of = |s: &Session, name: &str| PathBuf::from(&s.lut_profiles.iter().find(|p| p.name == name).unwrap().file);
    let (good, stuck) = (copy_of(&s, "Warm Regression"), copy_of(&s, "stuck"));
    // a folder in the copy's place: removing it as a file fails (as a file in use does)
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir_all(&stuck).unwrap();
    let (profiles, favorites) = (s.lut_profiles.clone(), s.profile_favorites.clone());
    let group = profiles[0].group.clone();

    let said = s.execute("profile.deleteGroup", &json!({"group": group, "album": "Not made"})).unwrap_err().to_string();
    assert!(said.contains("stuck") && !said.contains(&*lib.to_string_lossy()), "{said}");
    assert!(good.is_file(), "the copy that could go is back");
    assert!(s.lut_profiles == profiles && s.profile_favorites == favorites, "all of them stayed");
    assert_eq!(s.catalog.photo(photo).unwrap().develop.profile.id, warm);
    assert_eq!(s.presets.iter().find(|p| p.name == "Warm").unwrap().settings["profile"]["id"], json!(warm));
    assert!(s.catalog.albums().all(|a| a.name != "Not made"));
    // the saved list has them too
    let mut again = Session::new().with_fs();
    drop(s);
    again.open_library(&*lib, false).unwrap();
    assert_eq!(again.lut_profiles, profiles);

    std::fs::remove_dir_all(&stuck).unwrap();
    again.execute("profile.deleteGroup", &json!({"group": group})).unwrap();
    assert!(again.lut_profiles.is_empty());
    assert_eq!(std::fs::read_dir(good.parent().unwrap()).unwrap().count(), 0, "no copy is left");
}

/// A copy whose name is as long as a file system takes (libraries from before ids were capped hold such) can be deleted.
#[test]
fn a_profile_whose_copy_has_the_longest_name_can_be_deleted() {
    let (_src, _lib, mut s, id, _) = library_with_warm_look("long");
    let copy = PathBuf::from(&s.lut_profiles[0].file);
    let long = copy.with_file_name(format!("{}.cube", "w".repeat(250)));
    std::fs::rename(&copy, &long).unwrap();
    s.lut_profiles[0].file = long.to_string_lossy().into_owned();
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(s.lut_profiles.is_empty());
    assert_eq!(std::fs::read_dir(copy.parent().unwrap()).unwrap().count(), 0, "no copy is left");
}

/// Opening a library finishes a deletion that was cut short: a copy set aside goes when no profile needs it, and gets its
/// name back when its profile is still listed. Any other file stays.
#[test]
fn opening_a_library_tidies_copies_a_deletion_left_aside() {
    let (_src, lib, mut s, id, _) = library_with_warm_look("aside");
    let copy = PathBuf::from(&s.lut_profiles[0].file);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let hash = lightcraft_denoise_core::hash::sha256_hex(copy.file_name().unwrap().to_str().unwrap().as_bytes());
    let aside = copy.with_file_name(format!("{}.deleted", &hash[..16]));
    std::fs::rename(&copy, &aside).unwrap();
    let left = copy.with_file_name("0123456789abcdef.deleted");
    // (a file of someone else's may have any name, one like ours too)
    let theirs = [copy.with_file_name("notes.deleted"), copy.with_file_name("fedcba9876543210.deleted"), lib.join("outside.deleted")];
    for f in theirs.iter().chain([&left]) {
        std::fs::write(f, b"left").unwrap();
    }
    // the deletion noted what it was about to remove; names it can't have noted are left alone
    let prefs = lib.join("prefs.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&prefs).unwrap()).unwrap();
    saved["profileCopiesGoing"] = json!(["0123456789abcdef.deleted", "notes.deleted", "../outside.deleted"]);
    let good = serde_json::to_vec(&saved).unwrap();
    // damaged prefs don't tell which copies are still needed: nothing goes
    std::fs::write(&prefs, b"{").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    assert!(aside.exists() && left.exists());
    s.close_library().unwrap();
    drop(s);
    std::fs::write(&prefs, good).unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&*lib, false).unwrap();
    assert!(copy.is_file() && !s.profile_is_missing(&id), "the listed profile has its copy again");
    assert!(!left.exists() && theirs.iter().all(|f| f.exists()));
}

/// Adds a copy of `photo` as a default preset with its profile leaves it, as imported on that profile, and selects it.
fn photo_imported_on_the_profile_of(s: &mut Session, photo: PhotoId) -> PhotoId {
    let mut p = (**s.catalog.photo(photo).unwrap()).clone();
    std::sync::Arc::make_mut(&mut p.develop).light.contrast = 20.0;
    p.import_look = Some(p.develop.clone());
    p.id = s.catalog.alloc_photo_id();
    let photo = p.id;
    s.commit("Import", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    photo
}

/// Preferences that can't be read leave the profile list empty, which doesn't make a profile a deleted one: Reset Edits
/// keeps the photo on it, also once new preferences are saved. A deleted one stays deleted when the library opens again.
#[test]
fn reset_keeps_the_import_profile_unless_it_was_deleted() {
    let (_src, lib, mut s, id, photo) = library_with_warm_look("unread");
    let photo = photo_imported_on_the_profile_of(&mut s, photo);
    let reopen = |mut s: Session| {
        s.close_library().unwrap();
        drop(s);
        let mut s = Session::new().with_fs();
        s.open_library(&*lib, false).unwrap();
        s
    };
    let after_reset = |s: &mut Session| {
        s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"light": {"contrast": 50.0}}})).unwrap();
        s.execute("develop.reset", &json!({})).unwrap();
        let now = s.develop_of(photo).unwrap();
        assert_eq!(now.light.contrast, 20.0, "back to the import settings");
        now.profile.id.clone()
    };
    let prefs = lib.join("prefs.json");
    s.persist().unwrap();
    let good = std::fs::read(&prefs).unwrap();
    s.close_library().unwrap();
    std::fs::write(&prefs, b"{").unwrap();
    s.open_library(&*lib, false).unwrap();
    assert!(s.lut_profiles.is_empty(), "the list is lost");
    assert_eq!(after_reset(&mut s), id);
    s.save_prefs().unwrap();
    let mut s = reopen(s);
    assert_eq!(after_reset(&mut s), id, "with new preferences saved");

    s.close_library().unwrap();
    std::fs::write(&prefs, good).unwrap();
    s.open_library(&*lib, false).unwrap();
    assert!(s.develop_of(photo).unwrap().profile.id == id && !s.profile_is_missing(&id), "the photo has its profile again");
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert_eq!(after_reset(&mut reopen(s)), "lc.color", "deleted, also after opening again");
}

/// Reset Edits, a preset below 100 % and Before go back to the settings a default preset gave the photo on import, but
/// not to a profile deleted since (issue #6347): that is Color then.
#[test]
fn going_back_to_the_import_settings_does_not_bring_a_deleted_profile_back() {
    let src = TestDir::new("reset-src");
    let mut s = Session::with_demo().with_fs();
    let (id, photo) = import_on_first_photo(&mut s, &src, &warm_cube(5, 1.3, 0.6));
    let photo = photo_imported_on_the_profile_of(&mut s, photo);
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().profile.id, id, "while it exists, Reset goes back to it");

    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"light": {"contrast": 50.0}}})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    let now = s.develop_of(photo).unwrap();
    assert_eq!((now.profile.id.as_str(), now.light.contrast), ("lc.color", 20.0), "the rest of the import settings is back");
    let preset = lightcraft_develop::Preset {
        id: "user.half".into(),
        name: "Half".into(),
        group: "User Presets".into(),
        settings: json!({"profile": {"id": "lc.vivid", "amount": 100.0}}),
        favorite: false,
        builtin: false,
    };
    assert_ne!(s.preset_composed(photo, &preset, 0.0).unwrap().profile.id, id);
    assert_eq!(s.before_settings(&s.catalog.photo(photo).unwrap().clone()).profile.id, "lc.color");
}

/// A photo gone back in its History keeps the later steps when its profile is deleted (issue #6347): the new step goes
/// after them, with the settings of the step the photo was at on Color, and Undo puts the photo back at that step.
#[test]
fn deleting_a_profile_keeps_the_later_history_steps_of_a_photo_gone_back() {
    let (_src, _lib, mut s, id, photo) = library_with_warm_look("back");
    for ev in [0.5, 1.0] {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": ev})).unwrap();
    }
    for _ in 0..2 {
        s.execute("history.previous", &json!({})).unwrap();
    }
    let before = s.catalog.photo(photo).unwrap().clone();
    let at = before.history_index().unwrap();
    assert!(before.develop.profile.id == id && at + 1 < before.history.len(), "gone back to a step with the profile");

    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    let after = s.catalog.photo(photo).unwrap().clone();
    assert_eq!(after.history[..before.history.len()], before.history[..], "every step is still there, the later ones too");
    assert_eq!((after.history.len(), after.history_index()), (before.history.len() + 1, Some(before.history.len())), "at the new step");
    let mut expected = (*before.develop).clone();
    expected.profile = lightcraft_develop::Profile { camera_local_tone: expected.profile.camera_local_tone, ..Default::default() };
    assert_eq!(*after.develop, expected, "the look it had, on Color");

    s.execute("edit.undo", &json!({})).unwrap();
    let undone = s.catalog.photo(photo).unwrap();
    assert!(undone.history == before.history && undone.history_index() == Some(at) && undone.develop == before.develop);
}
