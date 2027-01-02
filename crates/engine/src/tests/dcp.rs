//! Imported camera profiles (`.dcp`): import, choosing one for a raw photo, decoding with it, the
//! source cache, persistence and deletion. Profiles are built in memory (no profile file is committed).

use std::path::PathBuf;

use lightcraft_catalog::PhotoId;
use lightcraft_raw::dcp::{DcpProfile, write_dcp};
use lightcraft_raw::{ColorData, Mat3};
use serde_json::json;

use crate::Session;
use crate::media::SourceRef;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-dcp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A profile whose matrix swaps the camera's red and blue (our own numbers): photos developed with it
/// come out with red and blue exchanged, which is easy to see in a test.
fn swapping_profile(name: &str) -> DcpProfile {
    let m = Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
    let xyz_to_cam = m.mul(&Mat3([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]]));
    DcpProfile {
        name: name.into(),
        camera_model: "LightCraft Test Camera".into(),
        color: ColorData { illuminant: [21, 0], color_matrix: [Some(xyz_to_cam), None], ..Default::default() },
        default_black_render: 0,
    }
}

fn mean_rgb(img: &lightcraft_raster::Rgb32f) -> [f32; 3] {
    let n = img.data.len().max(1) as f32;
    let s = img.data.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
    [s[0] / n, s[1] / n, s[2] / n]
}

#[test]
fn a_camera_profile_replaces_the_raw_colour_model_when_decoding() {
    let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let (plain, plain_info) = crate::files::load_bytes(&dng, 64).unwrap();
    let p = swapping_profile("Swap");
    let (with, info) = crate::files::load_bytes_with(&dng, 64, Some(&p)).unwrap();
    let (a, b) = (mean_rgb(&plain), mean_rgb(&with));
    assert!((a[0] - b[0]).abs() > 1e-3 || (a[2] - b[2]).abs() > 1e-3, "the profile changes the colour: {a:?} vs {b:?}");
    // white balance at render time works from the profile's matrices
    let tags = &info.camera_color.as_ref().expect("a matrix colour model").tags;
    assert_eq!(tags.color_matrix, p.color.color_matrix);
    assert_ne!(plain_info.camera_color.as_ref().map(|c| c.tags.color_matrix), Some(p.color.color_matrix));
}

#[test]
fn a_profile_without_a_tone_curve_keeps_the_photos_contrast() {
    use lightcraft_raw::profile::ToneCurve;
    // a DNG with a tone curve of its own (our numbers: 18 % grey → 30 %)
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    raw.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.3, 1.0, 1.0]);
    let dng = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    // a chart-style profile (no curve) keeps the file's curve
    let (_, info) = crate::files::load_bytes_with(&dng, 64, Some(&swapping_profile("Swap"))).unwrap();
    let tone = info.camera_tone.expect("the file's tone curve stays");
    assert!((tone.apply(0.18) - 0.3).abs() < 0.01, "{}", tone.apply(0.18));
    // a profile with a curve of its own uses that one (18 % → 45 %)
    let mut curved = swapping_profile("Curved");
    curved.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.45, 1.0, 1.0]);
    let (_, info) = crate::files::load_bytes_with(&dng, 64, Some(&curved)).unwrap();
    let tone = info.camera_tone.expect("the profile's tone curve");
    assert!((tone.apply(0.18) - 0.45).abs() < 0.01, "{}", tone.apply(0.18));
}

/// A file reached through several of the given paths (its folder, an enclosing folder, itself, another
/// spelling of itself) is one profile: one row in `imported` (#5728).
#[test]
fn a_file_given_more_than_once_is_listed_once() {
    let dir = temp_dir("twice");
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let file = sub.join("Swap.dcp");
    std::fs::write(&file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let paths = [dir.clone(), sub.clone(), file.clone(), sub.join("..").join("sub").join("Swap.dcp")];
    let mut s = Session::new().with_fs();
    let r = s.execute("profile.import", &json!({"paths": paths.map(|p| p.to_string_lossy().to_string())})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Process V22 (`lightcraft_pipeline::default_tone`): a profile without a tone curve marks the source for the fitted
/// default curve, at the camera's exposure offset; a profile with a curve, or no profile, does not. Up to V19 the base
/// tone stays the file's own.
#[test]
fn a_profile_without_a_tone_curve_gets_the_default_curve_from_v22() {
    use lightcraft_develop::{DevelopSettings, Process};
    use lightcraft_raw::profile::ToneCurve;
    let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let (_, plain) = crate::files::load_bytes(&dng, 64).unwrap();
    assert_eq!(plain.default_tone, None);
    let (_, info) = crate::files::load_bytes_with(&dng, 64, Some(&swapping_profile("Swap"))).unwrap();
    let ev = info.default_tone.expect("a profile without a tone curve marks the source");
    let mut curved = swapping_profile("Curved");
    curved.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.45, 1.0, 1.0]);
    assert_eq!(crate::files::load_bytes_with(&dng, 64, Some(&curved)).unwrap().1.default_tone, None);
    let on = |p: Process| DevelopSettings { process: p.version(), ..Default::default() };
    let (v19, v22) = (
        lightcraft_pipeline::finish::base_tone(&on(Process::V19), &info, 1.0),
        lightcraft_pipeline::finish::base_tone(&on(Process::V22), &info, 1.0),
    );
    let lr = lightcraft_pipeline::default_tone::curve(ev).unwrap();
    assert!((v22.apply(0.18) - lr.apply(0.18)).abs() < 0.01, "{} vs {}", v22.apply(0.18), lr.apply(0.18));
    assert!((v19.apply(0.18) - lr.apply(0.18)).abs() > 0.01, "V19 keeps the file's own tone: {}", v19.apply(0.18));
}

#[test]
fn import_choose_cache_persist_and_delete() {
    let dir = temp_dir("session");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(files.join("profiles")).unwrap();
    let raw = files.join("IMG_0001.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    std::fs::write(files.join("profiles").join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    std::fs::write(files.join("profiles").join("Broken.dcp"), b"IIRC\x08\0\0\0junk").unwrap();
    let id;
    let dcp_id;
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        id = PhotoId(r["imported"][0].as_u64().unwrap());
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        // a folder: the good profile comes in, the broken one is reported
        let r = s.execute("profile.import", &json!({"paths": [files.join("profiles").to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
        dcp_id = r["imported"][0]["id"].as_str().unwrap().to_string();
        assert!(dcp_id.starts_with("dcp:"));
        assert_eq!(r["imported"][0]["cameraModel"], "LightCraft Test Camera");
        // importing it again adds nothing
        let again = s.execute("profile.import", &json!({"paths": [files.join("profiles").join("Swap.dcp").to_string_lossy()]})).unwrap();
        assert_eq!(again["imported"][0]["existing"], true);
        // a single .dcp file is a camera profile only, not also a LUT that "couldn't be read"
        assert_eq!(again["failed"], json!([]), "{again}");
        assert_eq!(s.dcp_profiles.len(), 1);
        // the library keeps its own copy
        assert!(std::path::Path::new(&s.dcp_profiles[0].file).starts_with(&lib));
        // listed in the profile menu under Camera Profiles
        let menu = s.profile_menu();
        let group = menu["groups"].as_array().unwrap().iter().find(|g| g["name"] == "Camera Profiles").expect("a Camera Profiles group");
        assert_eq!(group["profiles"][0]["id"], dcp_id.as_str());
        // develop the photo with it: a decode made without it doesn't stand in
        let before = s.render_job(id, 48, 48, false, true).unwrap().run();
        let loaded = before.loaded.clone().expect("decoded from the file");
        assert!(loaded.camera_profile.is_none());
        s.media.insert(id, before.level, loaded.image.clone());
        assert!(matches!(s.render_job(id, 48, 48, false, true).unwrap().source, SourceRef::Loaded(_)), "cached while nothing changed");
        s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
        let job = s.render_job(id, 48, 48, false, true).unwrap();
        match &job.source {
            SourceRef::File { camera_profile: Some((pid, _)), .. } => assert!(pid.starts_with(&format!("{dcp_id}#")), "{pid}"),
            _ => panic!("the photo is decoded again with its camera profile"),
        }
        let after = job.run();
        assert_eq!(
            after.loaded.as_ref().and_then(|l| l.camera_profile.clone()),
            s.media.camera_profile_of(s.catalog.photo(id).unwrap()).map(|c| c.0)
        );
        assert!(after.rendered.is_ok());
        assert_ne!(mean_rgb(&before.loaded.unwrap().image), mean_rgb(&after.loaded.unwrap().image));
        s.persist().unwrap();
        s.close_library().unwrap();
    }
    // reopened: the profile is there and decodes again
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.dcp_profiles.len(), 1);
    assert!(s.media.camera_profiles.contains_key(&dcp_id));
    assert_eq!(s.catalog.photo(id).unwrap().develop.profile.id, dcp_id);
    assert_eq!(s.profile_info(&dcp_id).map(|(_, g)| g), Some("Camera Profiles"));
    // renamed: the id, so photos keep the profile
    s.execute("profile.renameImported", &json!({"id": dcp_id, "name": "My D750"})).unwrap();
    assert_eq!(s.profile_info(&dcp_id).map(|(n, _)| n), Some("My D750"));
    assert_eq!(s.catalog.photo(id).unwrap().develop.profile.id, dcp_id);
    // renamed to the name it has: nothing to refuse (camera profiles of other bodies may share a name, presets
    // look names up among the LUT profiles only)
    s.execute("profile.renameImported", &json!({"id": dcp_id, "name": "My D750"})).unwrap();
    // deleted: photos using it develop with their file's own colour, the library's copy goes
    let file = s.dcp_profiles[0].file.clone();
    s.execute("profile.deleteImported", &json!({"id": dcp_id})).unwrap();
    assert!(s.dcp_profiles.is_empty() && !std::path::Path::new(&file).exists());
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(s.media.camera_profile_of(&p).is_none());
    assert!(s.execute("develop.profile", &json!({"id": dcp_id})).is_err(), "no longer a known profile");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A camera profile renamed since is found again when its file is imported again: no second entry or copy.
#[test]
fn a_renamed_camera_profile_imported_again_is_the_profile_there_is() {
    let dir = temp_dir("renamed");
    let (lib, file) = (dir.join("lib"), dir.join("Swap.dcp"));
    std::fs::write(&file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = import(&mut s)["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("profile.renameImported", &json!({"id": id, "name": "My Swap"})).unwrap();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(again["imported"][0]["existing"], true, "{again}");
    assert_eq!(s.dcp_profiles.len(), 1);
    assert_eq!(s.profile_info(&id).map(|(n, _)| n), Some("My Swap"), "the name the user gave it stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A camera profile whose copy was missing when the library opened (so it isn't loaded), restored since: importing
/// it again is the profile there is, not a second one.
#[test]
fn a_camera_profile_missing_at_open_and_restored_imported_again_is_the_profile_there_is() {
    let dir = temp_dir("restored");
    let (lib, file) = (dir.join("lib"), dir.join("Swap.dcp"));
    std::fs::write(&file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = import(&mut s)["imported"][0]["id"].as_str().unwrap().to_string();
    let copy = std::path::PathBuf::from(&s.dcp_profiles[0].file);
    let aside = dir.join("aside.dcp");
    s.close_library().unwrap();
    drop(s);
    std::fs::rename(&copy, &aside).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(!s.media.camera_profiles.contains_key(&id), "missing at open: not loaded");
    std::fs::rename(&aside, &copy).unwrap();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(s.dcp_profiles.len(), 1, "{:?}", s.dcp_profiles);
    assert!(s.media.camera_profiles.contains_key(&id), "usable again without reopening the library");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The library's copy of a camera profile changed since it was loaded: a file with the copy's bytes, imported, is
/// that profile (not a second one), and what renders from then on is what the copy holds now.
#[test]
fn a_camera_profile_whose_copy_changed_since_it_was_loaded_imported_again_is_the_profile_there_is() {
    let dir = temp_dir("changed-copy");
    let (lib, first, changed) = (dir.join("lib"), dir.join("Swap.dcp"), dir.join("Changed.dcp"));
    std::fs::write(&first, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let new_bytes = write_dcp(&swapping_profile("Changed")).unwrap();
    std::fs::write(&changed, &new_bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut Session, f: &std::path::Path| s.execute("profile.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    let id = import(&mut s, &first)["imported"][0]["id"].as_str().unwrap().to_string();
    let before = s.media.camera_profiles[&id].fingerprint;
    std::fs::write(&s.dcp_profiles[0].file, &new_bytes).unwrap();
    let again = import(&mut s, &changed);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(s.dcp_profiles.len(), 1, "{:?}", s.dcp_profiles);
    let now = s.media.camera_profiles[&id].fingerprint;
    assert_ne!(now, before, "renders with what its copy holds now");
    assert_eq!(now, crate::media::LoadedCameraProfile::parse(&new_bytes).unwrap().fingerprint);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no library on disk an entry points at the user's own file. Another profile written there and imported is a
/// profile of its own: the one loaded before stays as it is, for the photos that use it.
#[test]
fn a_camera_profile_file_overwritten_without_a_library_is_a_new_profile_when_imported() {
    let dir = temp_dir("overwritten");
    let file = dir.join("Swap.dcp");
    std::fs::write(&file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let first = import(&mut s)["imported"][0]["id"].as_str().unwrap().to_string();
    let before = s.media.camera_profiles[&first].fingerprint;
    std::fs::write(&file, write_dcp(&swapping_profile("Changed")).unwrap()).unwrap();
    let changed = import(&mut s);
    assert_ne!(changed["imported"][0]["existing"], true, "{changed}");
    assert_ne!(changed["imported"][0]["id"], first.as_str(), "{changed}");
    assert_eq!(s.media.camera_profiles[&first].fingerprint, before, "the first profile renders as before");
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], changed["imported"][0]["id"], "{again}");
    assert_eq!(s.dcp_profiles.len(), 2, "{:?}", s.dcp_profiles);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hovering a camera profile (the loupe's preview, the browser's thumbnails) develops the photo with
/// it, and hovering a built-in profile while one is applied develops without it. Before, both used
/// the photo's own decode: a camera profile's colour never showed in a hover.
#[test]
fn hover_previews_and_browser_thumbnails_decode_with_the_hovered_camera_profile() {
    let dir = temp_dir("hover");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let raw = files.join("IMG_0002.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let dcp_file = files.join("Swap.dcp");
    std::fs::write(&dcp_file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let dcp_id =
        s.execute("profile.import", &json!({"paths": [dcp_file.to_string_lossy()]})).unwrap()["imported"][0]["id"].as_str().unwrap().to_string();
    let mean = |j: crate::media::RenderJob| {
        let img = j.run().rendered.unwrap().image;
        let n = img.data.len().max(1) as f64;
        img.data.iter().fold([0.0f64; 3], |a, p| [a[0] + f64::from(p[0]) / n, a[1] + f64::from(p[1]) / n, a[2] + f64::from(p[2]) / n])
    };
    let differ = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).any(|(x, y)| (x - y).abs() > 2.0);
    let close = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.6);
    let own = (*s.develop_of(id).unwrap()).clone();
    let mut hovered = own.clone();
    hovered.profile.id = dcp_id.clone();
    let builtin = mean(s.render_job(id, 64, 64, false, true).unwrap());
    let hover = mean(s.preview_job(id, 64, 64, true, &hovered).unwrap());
    assert!(differ(hover, builtin), "the hover shows the camera profile: {hover:?} vs {builtin:?}");
    // the browser's thumbnail too, under its own cache key
    let (va, vb) = (s.variant_job(id, &own, 64).unwrap(), s.variant_job(id, &hovered, 64).unwrap());
    assert_ne!(va.cache.as_ref().unwrap().1, vb.cache.as_ref().unwrap().1);
    assert!(matches!(&vb.source, SourceRef::File { camera_profile: Some(_), .. }), "decoded with the camera profile");
    assert!(differ(mean(va), mean(vb)));
    // selected: the same picture as the hover; hovering the built-in profile then: without it
    s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
    let selected = mean(s.render_job(id, 64, 64, false, true).unwrap());
    assert!(close(hover, selected), "{hover:?} vs {selected:?}");
    let back = mean(s.preview_job(id, 64, 64, true, &own).unwrap());
    assert!(close(back, builtin), "{back:?} vs {builtin:?}");
    // the profile's file replaced under the same id: the hover's key changes with it, so the old picture isn't
    // taken for current (CodeRabbit on #1063)
    let before = s.preview_job(id, 64, 64, true, &hovered).unwrap().key;
    s.media.camera_profiles.get_mut(&dcp_id).unwrap().fingerprint ^= 0x10;
    assert_ne!(s.preview_job(id, 64, 64, true, &hovered).unwrap().key, before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library with one raw photo and the `Swap` profile imported from `files/<sub>/Swap.dcp` and selected for it.
fn library_with_profile(dir: &std::path::Path) -> (Session, PhotoId, String) {
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(files.join("a")).unwrap();
    let raw = files.join("IMG_0003.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    std::fs::write(files.join("a").join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [files.join("a").join("Swap.dcp").to_string_lossy()]})).unwrap();
    let dcp_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
    (s, id, dcp_id)
}

/// The thumbnail, browser-thumbnail and loupe cache keys of photo `id` (as it is now), and its source tag.
fn render_keys(s: &mut Session, id: PhotoId) -> [lightcraft_preview::Hash128; 3] {
    let settings = (*s.develop_of(id).unwrap()).clone();
    [
        s.thumb_job(id, 256).unwrap().cache.unwrap().1,
        s.variant_job(id, &settings, 64).unwrap().cache.unwrap().1,
        s.loupe_job(id, 200, 200, true).unwrap().view_cache.unwrap().1,
    ]
}

/// A preset preview remembered for a photo is worked out again when an imported camera profile changes under the
/// same id: the catalog and the settings stay as they were, but the profile decodes to other colour.
#[test]
fn a_remembered_preset_preview_is_dropped_when_its_camera_profile_is_replaced() {
    let dir = temp_dir("preview-replace");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let mut preset = s.presets[0].clone();
    preset.settings = json!({"negative": {"enabled": true}, "profile": {"id": dcp_id}});
    s.preset_applied(id, &preset, 1.0).unwrap();
    assert_eq!(s.auto_wb_memo.len(), 1, "worked out and remembered");
    s.auto_wb_memo[0].2.light.exposure = 3.0;
    assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().light.exposure, 3.0, "remembered while nothing changes");
    s.execute("profile.deleteImported", &json!({"id": dcp_id})).unwrap();
    let other_dir = dir.join("files").join("b");
    std::fs::create_dir_all(&other_dir).unwrap();
    let mut other = swapping_profile("Swap");
    other.color.color_matrix = [Some(Mat3([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]])), None];
    std::fs::write(other_dir.join("Swap.dcp"), write_dcp(&other).unwrap()).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [other_dir.join("Swap.dcp").to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], dcp_id.as_str(), "{r}");
    assert_eq!(s.auto_wb_memo_at, s.catalog.revision, "the catalog did not change, so only the profile can drop the memo");
    assert_ne!(s.preset_applied(id, &preset, 1.0).unwrap().light.exposure, 3.0, "worked out again with the new profile");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A camera profile deleted, or replaced by a different file under the same id, never has renders or decoded
/// sources made with the old one stand in: before, the cache keys followed only the profile id, which the photo keeps.
#[test]
fn a_deleted_or_replaced_camera_profile_never_reuses_renders_made_with_it() {
    let dir = temp_dir("replace");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    let with = render_keys(&mut s, id);
    let level = s.render_job(id, 48, 48, false, true).unwrap().level;
    let old_tag = s.media.camera_profile_of(s.catalog.photo(id).unwrap()).map(|c| c.0);
    assert!(old_tag.is_some());
    // deleted: the photo keeps the id, renders without the profile, under other keys
    s.execute("profile.deleteImported", &json!({"id": dcp_id})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop.profile.id, dcp_id);
    let without = render_keys(&mut s, id);
    for (a, b) in with.iter().zip(&without) {
        assert_ne!(a, b, "a render made with the deleted profile would stand in");
    }
    // another profile under the same file name gets the same id back, and other keys again
    let other_dir = dir.join("files").join("b");
    std::fs::create_dir_all(&other_dir).unwrap();
    let mut other = swapping_profile("Swap");
    other.color.color_matrix = [Some(Mat3([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]])), None];
    std::fs::write(other_dir.join("Swap.dcp"), write_dcp(&other).unwrap()).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [other_dir.join("Swap.dcp").to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], dcp_id.as_str(), "{r}");
    let replaced = render_keys(&mut s, id);
    for ((a, b), c) in with.iter().zip(&without).zip(&replaced) {
        assert_ne!(a, c, "a render made with the replaced profile would stand in");
        assert_ne!(b, c);
    }
    // nor does a source decoded with the old file
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(4, 4));
    s.media.insert_source(id, level, crate::media::DecodedSource { camera_profile: old_tag, ..crate::media::DecodedSource::new(img, None) });
    assert!(!matches!(s.render_job(id, 48, 48, false, true).unwrap().source, SourceRef::Loaded(_)), "decoded again with the new file");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A grid thumbnail is cut from the photo's decoded preview only when that preview was decoded with the camera profile
/// the photo uses now; before, one made with another profile (or none) was fitted and cached under the new key.
#[test]
fn a_thumbnail_is_not_cut_from_a_preview_decoded_with_another_camera_profile() {
    let dir = temp_dir("fit");
    let (mut s, id, _) = library_with_profile(&dir);
    let p = (**s.catalog.photo(id).unwrap()).clone();
    let tag = s.media.camera_profile_of(&p).map(|c| c.0);
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(1600, 1000));
    let preview = |camera_profile| crate::media::DecodedSource { camera_profile, ..crate::media::DecodedSource::new(img.clone(), None) };
    use crate::media::SourceLevel;
    s.media.insert_source(id, SourceLevel::Preview, preview(None));
    assert!(!matches!(s.media.source_ref(&p, SourceLevel::Thumb), SourceRef::Fit { .. }), "decoded without the profile");
    s.media.insert_source(id, SourceLevel::Preview, preview(tag));
    assert!(matches!(s.media.source_ref(&p, SourceLevel::Thumb), SourceRef::Fit { .. }), "decoded with it: still cut from it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library moved (or restored) elsewhere finds its camera profiles in its own `Profiles/` folder, and a camera
/// profile can be a favourite, which survives reopening like the recent list.
#[test]
fn a_moved_library_keeps_its_camera_profiles_and_their_favourites() {
    let dir = temp_dir("moved");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    assert_eq!(s.execute("profile.favorite", &json!({"id": dcp_id})).unwrap()["favorite"], true);
    assert!(s.profile_recent.contains(&dcp_id));
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let moved = dir.join("moved");
    std::fs::rename(dir.join("lib"), &moved).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&moved, false).unwrap();
    assert!(s.media.camera_profiles.contains_key(&dcp_id), "the profile is found in the moved library");
    assert!(std::path::Path::new(&s.dcp_profiles[0].file).starts_with(&moved), "{}", s.dcp_profiles[0].file);
    assert!(s.media.camera_profile_of(s.catalog.photo(id).unwrap()).is_some());
    assert!(s.profile_favorites.contains(&dcp_id) && s.profile_recent.contains(&dcp_id));
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).abs()).sum()
}

/// A smart preview keeps the file's own colour: Build Smart Previews never develops it with the photo's imported
/// camera profile, nor takes a cached source decoded with it. Before, only the stale-proxy refresh left the profile out.
#[test]
fn smart_previews_are_built_without_the_imported_camera_profile() {
    use crate::media::{DecodedSource, SourceLevel};
    let dir = temp_dir("smart");
    let (mut s, id, _) = library_with_profile(&dir);
    let p = (**s.catalog.photo(id).unwrap()).clone();
    s.execute("library.smartPreviews", &json!({"ids": [id.0], "discard": true})).unwrap();
    // a cached preview decoded with the profile (flat magenta, so it shows if the proxy is cut from it)
    let tag = s.media.camera_profile_of(&p).map(|c| c.0);
    let mut magenta = lightcraft_raster::Rgb32f::new(8, 8);
    magenta.data.iter_mut().for_each(|px| *px = [1.0, 0.0, 1.0]);
    s.media.insert_source(id, SourceLevel::Preview, DecodedSource { camera_profile: tag, ..DecodedSource::new(std::sync::Arc::new(magenta), None) });
    let r = s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap();
    assert_eq!((r["built"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(0)), "{r}");
    let smart_dir = s.media.smart_dir.clone().unwrap();
    let proxy = crate::smart::load(&crate::smart::existing_file_path(&smart_dir, crate::smart::sharded_file_path(&smart_dir, &p))).unwrap();
    let got = mean_rgb(&proxy.image);
    let dng = std::fs::read(dir.join("files").join("IMG_0003.dng")).unwrap();
    let edge = SourceLevel::Preview.max_edge();
    let plain = mean_rgb(&crate::files::load_bytes(&dng, edge).unwrap().0);
    let with = mean_rgb(&crate::files::load_bytes_with(&dng, edge, Some(&swapping_profile("Swap"))).unwrap().0);
    assert!(distance(got, plain) < distance(got, with), "the proxy has the file's own colour: {got:?}, plain {plain:?}, profiled {with:?}");
    // nor from the file developed with the profile
    s.media.forget(id);
    s.execute("library.smartPreviews", &json!({"ids": [id.0], "discard": true})).unwrap();
    s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap();
    let proxy = crate::smart::load(&crate::smart::existing_file_path(&smart_dir, crate::smart::sharded_file_path(&smart_dir, &p))).unwrap();
    let got = mean_rgb(&proxy.image);
    assert!(distance(got, plain) < distance(got, with), "the proxy has the file's own colour: {got:?}, plain {plain:?}, profiled {with:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read made with settings that change the camera profile isn't served from a smart preview, which keeps the file's
/// own colour: its pixels aren't what the profile gives. A read with the photo's profile or none still is.
#[test]
fn a_read_with_another_camera_profile_is_not_served_from_a_smart_preview() {
    use crate::media::SourceLevel;
    let dir = temp_dir("proxy-profile-read");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    let plain = lightcraft_develop::DevelopSettings::default().profile.id;
    s.execute("develop.profile", &json!({"id": plain})).unwrap();
    s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap();
    let files = dir.join("files");
    std::fs::rename(&files, dir.join("files-offline")).unwrap();
    s.media.forget(id);
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["originalOnline"], false);
    let own = s.develop_of(id).unwrap();
    let mut profiled = (*own).clone();
    profiled.profile.id = dcp_id;
    let mut read = |d: &std::sync::Arc<lightcraft_develop::DevelopSettings>| s.sources_with(&[(id, Some(d.clone()))], SourceLevel::Thumb).remove(0).1;
    let err = read(&std::sync::Arc::new(profiled)).expect_err("the proxy can't give the profile");
    assert!(err.contains("smart preview"), "{err}");
    let mut other = (*own).clone();
    other.light.exposure = 1.0;
    assert!(read(&std::sync::Arc::new(other)).is_ok(), "an edit that keeps the profile reads from the proxy");
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the original is offline, a cached smart preview stands in for a photo developed with an imported camera
/// profile: it has no profile and decoding it again gives the same picture. Before, it was decoded again for every
/// render. Once the original is back, the photo is decoded from it with its profile.
#[test]
fn a_cached_smart_preview_stands_in_while_the_original_is_offline() {
    use crate::media::{DecodedSource, SourceLevel, SourceRef};
    let dir = temp_dir("proxy-offline");
    let (mut s, id, _) = library_with_profile(&dir);
    let p = (**s.catalog.photo(id).unwrap()).clone();
    assert!(s.media.camera_profile_of(&p).is_some());
    let proxy = DecodedSource { from_proxy: true, ..DecodedSource::new(std::sync::Arc::new(lightcraft_raster::Rgb32f::new(8, 8)), None) };
    s.media.insert_source(id, SourceLevel::Preview, proxy);
    let offline = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let probe_offline = offline.clone();
    s.media.availability.set_probe(std::sync::Arc::new(move |path: &str| {
        !(path.ends_with("IMG_0003.dng") && probe_offline.load(std::sync::atomic::Ordering::Relaxed)) && std::path::Path::new(path).exists()
    }));
    assert!(matches!(s.media.source_ref(&p, SourceLevel::Preview), SourceRef::Loaded(a) if a.from_proxy), "the proxy stands in");
    assert!(matches!(s.media.source_ref(&p, SourceLevel::Thumb), SourceRef::Fit { .. }), "the thumbnail is cut from it");
    offline.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(!matches!(s.media.source_ref(&p, SourceLevel::Preview), SourceRef::Loaded(_)), "the original is back: decoded with the profile");
    assert!(!matches!(s.media.source_ref(&p, SourceLevel::Thumb), SourceRef::Fit { .. }));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The decoder facts reported for a photo come from a cached source developed with the camera profile it uses now;
/// before, a thumbnail decoded with another profile (or none) answered first.
#[test]
fn source_facts_come_from_a_source_developed_with_the_current_camera_profile() {
    use crate::media::{DecodedSource, SourceLevel};
    let dir = temp_dir("facts");
    let (mut s, id, _) = library_with_profile(&dir);
    let tag = s.media.camera_profile_of(s.catalog.photo(id).unwrap()).map(|c| c.0);
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(4, 4));
    let facts = |temp: f64, camera_profile| DecodedSource {
        camera_profile,
        ..DecodedSource::new(img.clone(), Some(lightcraft_pipeline::SourceInfo { as_shot_temp: temp, ..Default::default() }))
    };
    s.media.insert_source(id, SourceLevel::Thumb, facts(3100.0, None));
    s.media.insert_source(id, SourceLevel::Preview, facts(6200.0, tag));
    assert_eq!(s.source_info(id).as_shot_temp, 6200.0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Before side (and its region renders) decodes with the Before settings' camera profile — here none, the
/// import defaults — not with the edit's: before, it reused or decoded a source developed with the edit's profile.
#[test]
fn the_before_side_decodes_with_its_own_camera_profile() {
    use crate::media::{DecodedSource, SourceLevel};
    let dir = temp_dir("before");
    let (mut s, id, _) = library_with_profile(&dir);
    let camera = |job: &crate::media::RenderJob| match &job.source {
        SourceRef::File { camera_profile, .. } => camera_profile.as_ref().map(|c| c.0.clone()),
        SourceRef::Loaded(a) => a.camera_profile.clone(),
        _ => None,
    };
    s.media.forget(id);
    let after = s.render_job(id, 256, 256, false, true).unwrap();
    let tag = camera(&after);
    assert!(tag.is_some(), "the edit develops with the imported profile");
    let before = s.render_job(id, 256, 256, true, true).unwrap();
    assert_eq!(camera(&before), None, "the Before side develops with the file's own colour");
    // nor does a cached source developed with the edit's profile stand in for it
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(4, 4));
        s.media.insert_source(id, level, DecodedSource { camera_profile: tag.clone(), ..DecodedSource::new(img, None) });
    }
    let before = s.render_job(id, 256, 256, true, true).unwrap();
    assert!(!matches!(before.source, SourceRef::Loaded(_)), "the Before side is decoded afresh");
    assert_eq!(camera(&before), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A profile whose copy into the library fails is reported as failed on its own: the profiles imported with
/// it stay imported (and are saved), and the command does not fail.
#[test]
fn a_profile_that_cannot_be_copied_fails_on_its_own() {
    let dir = temp_dir("copy-fails");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    for name in ["A", "B"] {
        std::fs::write(files.join(format!("{name}.dcp")), write_dcp(&swapping_profile(name)).unwrap()).unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // a folder where B's copy goes: writing it fails
    let blocked = lib.join("Profiles").join(format!("{}.dcp", crate::presets::slug("LightCraft Test Camera-B")));
    std::fs::create_dir_all(&blocked).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [files.to_string_lossy()]})).unwrap();
    let imported: Vec<&str> = r["imported"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(imported, ["A"], "{r}");
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{r}");
    assert!(failed[0][0].as_str().is_some_and(|f| f.ends_with("B.dcp")), "{r}");
    assert_eq!(s.dcp_profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["A"]);
    assert!(blocked.is_dir(), "the folder in the way is left alone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that is neither a `.cube`, a `.dcp`, an `.xmp` nor a `.zip` is reported as failed instead of being passed over.
#[test]
fn importing_an_unsupported_profile_file_reports_it() {
    let dir = temp_dir("unsupported");
    let notes = dir.join("notes.txt");
    std::fs::write(&notes, "not a profile").unwrap();
    let mut s = Session::new();
    let r = s.execute("profile.import", &json!({"paths": [notes.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(r["failed"], json!([["notes", "not a .cube, .dcp, .xmp or .zip file"]]), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library copy that can't be removed after `prefs.json` saves does not undo the deletion: the profile is forgotten
/// and saved as deleted, and the copy that stayed behind is reported in `failed` as `[file, reason]` (matching
/// `profile.deleteImported` for LUT profiles, #7164). A copy already gone (`NotFound`) reports no failure.
#[test]
fn a_profile_whose_copy_cannot_be_deleted_is_forgotten_and_reported() {
    for cmd in ["profile.deleteCamera", "profile.deleteImported"] {
        let dir = temp_dir(&format!("delete-fails-{}", cmd.replace('.', "-")));
        let (mut s, _, dcp_id) = library_with_profile(&dir);
        s.execute("profile.favorite", &json!({"id": dcp_id})).unwrap();
        let file = s.dcp_profiles.iter().find(|p| p.id == dcp_id).map(|p| PathBuf::from(&p.file)).unwrap();
        // a folder in the copy's place: removing it as a file fails (as a file in use does)
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(&file).unwrap();
        let r = s.execute(cmd, &json!({"id": dcp_id})).unwrap();
        assert_eq!(r["deleted"], dcp_id.as_str(), "{cmd}: {r}");
        let failed = r["failed"].as_array().expect("failed array");
        assert_eq!(failed.len(), 1, "{cmd}: {r}");
        assert_eq!(failed[0][0], file.display().to_string(), "{cmd}: {r}");
        assert!(failed[0][1].as_str().is_some_and(|m| !m.is_empty()), "{cmd}: {r}");
        assert!(s.dcp_profiles.iter().all(|p| p.id != dcp_id), "{cmd}: forgotten");
        assert!(!s.media.camera_profiles.contains_key(&dcp_id), "{cmd}: unloaded");
        assert!(!s.profile_favorites.contains(&dcp_id), "{cmd}: dropped from favourites");
        assert!(!s.profile_recent.contains(&dcp_id), "{cmd}: dropped from recent");
        assert!(file.is_dir(), "{cmd}: unremovable entry stayed");
        s.close_library().unwrap();
        drop(s);
        // Reopening confirms the deletion was saved in `prefs.json`.
        let mut s = Session::new().with_fs();
        s.open_library(dir.join("lib"), false).unwrap();
        assert!(s.dcp_profiles.is_empty(), "{cmd}: stays deleted after reopen");
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // gone already: deleting forgets it with an empty `failed` list
    let dir = temp_dir("delete-already-gone");
    let (mut s, _, dcp_id) = library_with_profile(&dir);
    let file = s.dcp_profiles.iter().find(|p| p.id == dcp_id).map(|p| PathBuf::from(&p.file)).unwrap();
    std::fs::remove_file(&file).unwrap();
    let r = s.execute("profile.deleteCamera", &json!({"id": dcp_id})).unwrap();
    assert_eq!(r["deleted"], dcp_id.as_str(), "{r}");
    assert_eq!(r["failed"], json!([]), "{r}");
    assert!(s.dcp_profiles.iter().all(|p| p.id != dcp_id));
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A listed path that climbs out of the profiles folder with `..` is not the library's copy: deleting the profile
/// leaves that file alone (CodeRabbit on #1063).
#[test]
fn deleting_a_profile_never_follows_dot_dot_out_of_the_profiles_folder() {
    let dir = temp_dir("delete-dotdot");
    let (mut s, _, dcp_id) = library_with_profile(&dir);
    let entry = s.dcp_profiles.iter_mut().find(|p| p.id == dcp_id).unwrap();
    let profiles = PathBuf::from(&entry.file).parent().unwrap().to_path_buf();
    let outside = profiles.parent().unwrap().join("keep.txt");
    std::fs::write(&outside, b"the user's").unwrap();
    entry.file = profiles.join("..").join("keep.txt").to_string_lossy().into_owned();
    s.execute("profile.deleteCamera", &json!({"id": dcp_id})).unwrap();
    assert!(s.dcp_profiles.iter().all(|p| p.id != dcp_id), "forgotten");
    assert!(outside.exists(), "the file outside the profiles folder stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// CodeRabbit on #1063: a camera profile whose library copy is missing or damaged when the library opens stayed in the
/// profile browser and `develop.profile` accepted it, and the photo then silently developed with the raw's own
/// colour. It is no longer offered or accepted; its entry stays, and once the file is back it is offered again.
#[test]
fn a_damaged_camera_profile_is_not_offered_until_its_file_is_back() {
    let dir = temp_dir("damaged");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    // whether automation reports the photo's profile as missing (it keeps the id and renders without it)
    let missing = |s: &mut Session| s.execute("develop.get", &json!({"id": id.0})).unwrap()["profile"].get("missing").is_some();
    let file = std::path::PathBuf::from(&s.dcp_profiles[0].file);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"not a profile").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    assert_eq!(s.dcp_profiles.len(), 1, "the entry stays");
    assert!(!s.imported_profiles().iter().any(|p| p.0 == dcp_id), "not offered");
    let menu = s.profile_menu().to_string();
    assert!(!menu.contains(&dcp_id), "not in the profile menu: {menu}");
    assert!(s.execute("develop.profile", &json!({"id": dcp_id})).is_err(), "not accepted");
    assert!(missing(&mut s), "the photo that uses it reports it missing");
    s.close_library().unwrap();
    drop(s);
    std::fs::write(&file, good).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    assert!(s.imported_profiles().iter().any(|p| p.0 == dcp_id), "offered again");
    assert!(!missing(&mut s), "and no longer missing");
    s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// CodeRabbit on #1063: a LUT profile group named like the camera profiles' ("Camera Profiles") that doesn't sort last
/// made the profile menu list that group twice, each with the same profiles. It is one group, last.
#[test]
fn a_lut_group_named_camera_profiles_joins_the_camera_profiles_group() {
    let dir = temp_dir("group");
    let (mut s, _id, dcp_id) = library_with_profile(&dir);
    for (id, group) in [("lut:a", crate::cmd::dcp_profiles::DCP_GROUP), ("lut:z", "Zebra")] {
        s.lut_profiles.push(crate::cmd::lut_profiles::LutProfile {
            id: id.into(),
            name: id.into(),
            group: group.into(),
            file: String::new(),
            look: None,
            imported_as: None,
        });
    }
    let menu = s.profile_menu();
    let groups: Vec<&str> = menu["groups"].as_array().unwrap().iter().filter_map(|g| g["name"].as_str()).collect();
    assert_eq!(groups.iter().filter(|g| **g == crate::cmd::dcp_profiles::DCP_GROUP).count(), 1, "{groups:?}");
    assert_eq!(groups.last(), Some(&crate::cmd::dcp_profiles::DCP_GROUP), "{groups:?}");
    let ids: Vec<&str> = menu["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["name"] == crate::cmd::dcp_profiles::DCP_GROUP)
        .flat_map(|g| g["profiles"].as_array().unwrap().iter().filter_map(|p| p["id"].as_str()))
        .collect();
    assert!(ids.contains(&"lut:a") && ids.contains(&dcp_id.as_str()), "{ids:?}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `.dcp` file larger than the parser accepts is refused while it is read, before the whole file is loaded into
/// memory (CodeRabbit on #1063): the import reports it as failed with its own reason.
#[test]
fn an_oversized_camera_profile_is_refused_while_it_is_read() {
    let dir = temp_dir("oversized");
    let big = dir.join("Big.dcp");
    let mut bytes = write_dcp(&swapping_profile("Big")).unwrap();
    bytes.truncate(4);
    std::fs::write(&big, &bytes).unwrap();
    std::fs::OpenOptions::new().write(true).open(&big).unwrap().set_len(lightcraft_raw::dcp::MAX_DCP_BYTES + 1).unwrap();
    let mut s = Session::new();
    let r = s.execute("profile.import", &json!({"paths": [big.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    assert_eq!(r["failed"][0][1], json!("the camera profile is larger than 64 MiB"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A saved or named profile outside the automation roots counts as missing, and the same one loads without roots.
#[test]
fn a_profile_outside_the_roots_counts_as_missing() {
    use crate::cmd::dcp_profiles::{DcpEntry, import_files, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("outside-roots");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let file = outside.join("Swap.dcp");
    std::fs::write(&file, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let shown = file.to_string_lossy().to_string();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let mut s = Session::new().with_fs();
    s.dcp_profiles.push(DcpEntry {
        id: "dcp:swap".into(),
        name: "Swap".into(),
        camera_model: "LightCraft Test Camera".into(),
        file: shown.clone(),
        group: String::new(),
    });
    confine(Some(&roots), || register_all(&mut s, None));
    assert!(s.media.camera_profiles.is_empty());
    register_all(&mut s, None);
    assert_eq!(s.media.camera_profiles.len(), 1);

    let mut s = Session::new().with_fs();
    let (imported, failed) = confine(Some(&roots), || import_files(&mut s, std::slice::from_ref(&shown))).unwrap();
    assert!(imported.is_empty(), "{imported:?}");
    assert_eq!(failed.len(), 1, "{failed:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A link standing in the library's `Profiles` folder is not written through to a file outside the roots.
#[cfg(unix)]
#[test]
fn an_import_does_not_write_through_a_link_in_the_profiles_folder() {
    use crate::cmd::dcp_profiles::import_files;
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("profiles-link");
    let (root, outside) = (base.join("root"), base.join("outside"));
    let lib = root.join("lib");
    std::fs::create_dir_all(lib.join("Profiles")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let source = root.join("Swap.dcp");
    std::fs::write(&source, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let secret = outside.join("secret.dcp");
    std::fs::write(&secret, b"kept").unwrap();
    let slug = crate::presets::slug("LightCraft Test Camera-Swap");
    std::os::unix::fs::symlink(&secret, lib.join("Profiles").join(format!("{slug}.dcp"))).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let paths = [source.to_string_lossy().to_string()];
    let (imported, failed) = confine(Some(&roots), || import_files(&mut s, &paths)).unwrap();
    assert!(imported.is_empty(), "{imported:?}");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(std::fs::read(&secret).unwrap(), b"kept");
    let _ = std::fs::remove_dir_all(&base);
}

/// The library is the operator's choice: outside the automation roots its own profile copies still work, but a link
/// standing in its `Profiles` folder is judged like any other path.
#[cfg(unix)]
#[test]
fn a_library_outside_the_roots_keeps_its_own_profiles() {
    use crate::cmd::dcp_profiles::{DcpEntry, import_files, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("library-outside");
    let (root, lib, outside) = (base.join("root"), base.join("lib"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let source = root.join("Swap.dcp");
    let bytes = write_dcp(&swapping_profile("Swap")).unwrap();
    std::fs::write(&source, &bytes).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let paths = [source.to_string_lossy().to_string()];
    let (imported, failed) = confine(Some(&roots), || import_files(&mut s, &paths)).unwrap();
    assert_eq!(imported.len(), 1, "{failed:?}");
    let profiles = lib.join("Profiles");
    let copy = std::path::Path::new(&s.dcp_profiles[0].file).to_path_buf();
    assert_eq!(copy.parent(), Some(profiles.as_path()));
    s.media.camera_profiles.clear();
    confine(Some(&roots), || register_all(&mut s, Some(&profiles)));
    assert_eq!(s.media.camera_profiles.len(), 1);
    let id = s.dcp_profiles[0].id.clone();
    confine(Some(&roots), || s.execute("profile.deleteCamera", &json!({"id": id}))).unwrap();
    assert!(!copy.exists());

    let secret = outside.join("secret.dcp");
    std::fs::write(&secret, &bytes).unwrap();
    let link = profiles.join("link.dcp");
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    s.dcp_profiles = vec![DcpEntry {
        id: "dcp:link".into(),
        name: "Link".into(),
        camera_model: String::new(),
        file: link.to_string_lossy().to_string(),
        group: String::new(),
    }];
    confine(Some(&roots), || register_all(&mut s, Some(&profiles)));
    assert!(s.media.camera_profiles.is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// Importing over a hard-linked library profile replaces its name without truncating the other name.
#[cfg(unix)]
#[test]
fn importing_over_a_hard_linked_library_profile_preserves_the_other_name() {
    use crate::cmd::dcp_profiles::import_files;
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("profile-hard-link");
    let (root, lib, outside) = (base.join("root"), base.join("lib"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let source = root.join("Swap.dcp");
    let bytes = write_dcp(&swapping_profile("Swap")).unwrap();
    std::fs::write(&source, &bytes).unwrap();
    let secret = outside.join("secret.dcp");
    std::fs::write(&secret, b"preserve this linked file").unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let paths = [source.to_string_lossy().to_string()];
    let (first, failed) = confine(Some(&roots), || import_files(&mut s, &paths)).unwrap();
    assert_eq!(first.len(), 1, "{failed:?}");
    let profile = PathBuf::from(&s.dcp_profiles[0].file);
    std::fs::remove_file(&profile).unwrap();
    std::fs::hard_link(&secret, &profile).unwrap();
    s.dcp_profiles.clear();
    let (again, failed) = confine(Some(&roots), || import_files(&mut s, &paths)).unwrap();
    assert_eq!(again.len(), 1, "{failed:?}");
    assert_eq!(std::fs::read(&secret).unwrap(), b"preserve this linked file");
    assert_eq!(std::fs::read(&profile).unwrap(), bytes);
    let _ = std::fs::remove_dir_all(&base);
}

/// A `Profiles` folder that is a link out of the automation roots: deleting a profile leaves the file it leads to alone.
#[cfg(unix)]
#[test]
fn a_delete_does_not_follow_a_profiles_folder_link_out_of_the_roots() {
    use crate::cmd::dcp_profiles::DcpEntry;
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("profiles-folder-link");
    let (root, outside) = (base.join("root"), base.join("outside"));
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.dcp");
    std::fs::write(&secret, b"kept").unwrap();
    std::os::unix::fs::symlink(&outside, lib.join("Profiles")).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.dcp_profiles.push(DcpEntry {
        id: "dcp:secret".into(),
        name: "Secret".into(),
        camera_model: String::new(),
        file: lib.join("Profiles").join("secret.dcp").to_string_lossy().to_string(),
        group: String::new(),
    });
    assert!(confine(Some(&roots), || s.execute("profile.deleteCamera", &json!({"id": "dcp:secret"}))).is_err());
    assert!(secret.exists());
    assert_eq!(s.dcp_profiles.len(), 1, "a profile that can't be removed stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// A small identity `.cube`.
fn identity_cube() -> String {
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{r} {g} {b}\n"));
            }
        }
    }
    cube
}

/// `.cube` profiles under automation roots: a saved one outside them counts as missing, a library outside them keeps its
/// own, and a `Profiles` folder that is a link out of them is neither written to nor deleted from.
#[cfg(unix)]
#[test]
fn lut_profiles_stay_inside_the_roots() {
    use crate::cmd::lut_profiles::{LutProfile, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("lut-roots");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let entry = |id: &str, file: &std::path::Path| LutProfile {
        id: id.into(),
        name: id.into(),
        group: "Imported".into(),
        file: file.to_string_lossy().to_string(),
        look: None,
        imported_as: None,
    };

    // a saved profile outside the roots, then the library's own copy with the library outside them
    let secret = outside.join("secret.cube");
    std::fs::write(&secret, identity_cube()).unwrap();
    let mut s = Session::new().with_fs();
    s.lut_profiles.push(entry("lut:roots-outside", &secret));
    confine(Some(&roots), || register_all(&mut s, None));
    assert!(s.media.imported_profiles.lut("lut:roots-outside").is_none());
    confine(Some(&roots), || register_all(&mut s, secret.parent()));
    assert!(s.media.imported_profiles.lut("lut:roots-outside").is_some());

    // a `Profiles` folder that leads out of the roots
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::os::unix::fs::symlink(&outside, lib.join("Profiles")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let source = root.join("look.cube");
    std::fs::write(&source, identity_cube()).unwrap();
    let r = confine(Some(&roots), || s.execute("profile.import", &json!({"paths": [source.to_string_lossy()]}))).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "nothing new outside");
    // XMP look copies must also go through the write-root check.
    let look = root.join("look.xmp");
    std::fs::write(
        &look,
        concat!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" "#,
            r#"crs:PresetType="Look" crs:UUID="0123456789ABCDEF0123456789ABCDEF" crs:SupportsAmount="True" crs:HasSettings="True" crs:Exposure2012="+0.5">"#,
            r#"<crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Rooted Look</rdf:li></rdf:Alt></crs:Name>"#,
            r#"</rdf:Description></rdf:RDF></x:xmpmeta>"#,
        ),
    )
    .unwrap();
    let r = confine(Some(&roots), || s.execute("profile.import", &json!({"paths": [look.to_string_lossy()]}))).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "no XMP copy written outside");
    s.lut_profiles.push(entry("lut:roots-linked", &lib.join("Profiles").join("secret.cube")));
    assert!(confine(Some(&roots), || s.execute("profile.deleteImported", &json!({"id": "lut:roots-linked"}))).is_err());
    assert!(secret.exists());
    assert_eq!(s.lut_profiles.len(), 1, "a profile that can't be removed stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// Removing the library's own copy of a profile that has another name drops this name only: the
/// other name keeps its bytes, and the profile is gone from the library.
#[cfg(unix)]
#[test]
fn deleting_a_hard_linked_library_profile_keeps_the_other_name() {
    use crate::cmd::dcp_profiles::import_files;
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("profile-hard-link-delete");
    let (root, lib, outside) = (base.join("root"), base.join("lib"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let source = root.join("Swap.dcp");
    std::fs::write(&source, write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let paths = [source.to_string_lossy().to_string()];
    let (first, failed) = confine(Some(&roots), || import_files(&mut s, &paths)).unwrap();
    assert_eq!(first.len(), 1, "{failed:?}");
    let (profile, id) = (PathBuf::from(&s.dcp_profiles[0].file), s.dcp_profiles[0].id.clone());
    let secret = outside.join("secret.dcp");
    std::fs::write(&secret, b"keep this file").unwrap();
    std::fs::remove_file(&profile).unwrap();
    std::fs::hard_link(&secret, &profile).unwrap();
    confine(Some(&roots), || s.execute("profile.deleteCamera", &json!({"id": id}))).unwrap();
    assert!(!profile.exists() && s.dcp_profiles.is_empty(), "the library's name is gone");
    assert_eq!(std::fs::read(&secret).unwrap(), b"keep this file");
    let _ = std::fs::remove_dir_all(&base);
}

/// A LUT profile that the roots refuse is not found by the session that was refused, though another session registered a
/// LUT under the same id: that session keeps its own.
#[test]
fn a_denied_lut_does_not_resolve_another_librarys_registration() {
    use crate::cmd::lut_profiles::{LutProfile, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("lut-stale");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let (good, secret) = (root.join("good.cube"), outside.join("secret.cube"));
    std::fs::write(&good, identity_cube()).unwrap();
    std::fs::write(&secret, identity_cube()).unwrap();
    let id = "lut:stale-from-another-library";
    let profile = |file: &std::path::Path| LutProfile {
        id: id.into(),
        name: id.into(),
        group: "Imported".into(),
        file: file.to_string_lossy().to_string(),
        look: None,
        imported_as: None,
    };
    let (mut other, mut s) = (Session::new().with_fs(), Session::new().with_fs());
    other.lut_profiles.push(profile(&good));
    s.lut_profiles.push(profile(&secret));
    confine(Some(&roots), || register_all(&mut other, None));
    confine(Some(&roots), || register_all(&mut s, None));
    assert!(s.media.imported_profiles.lut(id).is_none(), "the refused session does not find it");
    assert!(other.media.imported_profiles.lut(id).is_some(), "the session that registered it still does");
    let _ = std::fs::remove_dir_all(&base);
}

/// A session whose own LUT is refused must not unregister the same id when another session registered it.
#[test]
fn a_denied_lut_leaves_a_registration_that_another_session_made() {
    use crate::cmd::lut_profiles::{LutProfile, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("lut-owner");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let (good, secret) = (root.join("good.cube"), outside.join("secret.cube"));
    std::fs::write(&good, identity_cube()).unwrap();
    std::fs::write(&secret, identity_cube()).unwrap();
    let id = "lut:shared-between-sessions";
    let profile = |file: &std::path::Path| LutProfile {
        id: id.into(),
        name: id.into(),
        group: "Imported".into(),
        file: file.to_string_lossy().to_string(),
        look: None,
        imported_as: None,
    };
    let (mut first, mut second) = (Session::new().with_fs(), Session::new().with_fs());
    first.lut_profiles.push(profile(&good));
    second.lut_profiles.push(profile(&secret));
    confine(Some(&roots), || register_all(&mut first, None));
    assert!(first.media.imported_profiles.lut(id).is_some(), "the first session registered it");
    confine(Some(&roots), || register_all(&mut second, None));
    assert!(first.media.imported_profiles.lut(id).is_some(), "the second session's refusal left the first one's LUT");
    assert!(second.media.imported_profiles.lut(id).is_none(), "and only the first session finds it");
    confine(Some(&roots), || register_all(&mut first, None));
    first.lut_profiles[0].file = secret.to_string_lossy().to_string();
    confine(Some(&roots), || register_all(&mut first, None));
    assert!(first.media.imported_profiles.lut(id).is_none(), "the owner's own refusal takes it out");
    let _ = std::fs::remove_dir_all(&base);
}

/// Importing a LUT records its session, so another session's refusal of the same id leaves it standing.
#[test]
fn an_imported_lut_belongs_to_the_session_that_imported_it() {
    use crate::cmd::lut_profiles::{LutProfile, register_all};
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("lut-import-owner");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let (cube, secret) = (root.join("Imported").join("keep.cube"), outside.join("secret.cube"));
    std::fs::create_dir_all(cube.parent().unwrap()).unwrap();
    std::fs::write(&cube, identity_cube()).unwrap();
    std::fs::write(&secret, identity_cube()).unwrap();
    let mut first = Session::new().with_fs();
    confine(Some(&roots), || first.execute("profile.import", &json!({"paths": [cube.to_string_lossy()]}))).unwrap();
    let Some(id) = first.lut_profiles.first().map(|p| p.id.clone()) else { panic!("the import kept no profile") };
    let mut second = Session::new().with_fs();
    second.lut_profiles.push(LutProfile {
        id: id.clone(),
        name: id.clone(),
        group: "Imported".into(),
        file: secret.to_string_lossy().to_string(),
        look: None,
        imported_as: None,
    });
    confine(Some(&roots), || register_all(&mut second, None));
    assert!(first.media.imported_profiles.lut(&id).is_some(), "the importing session's LUT stands");
    assert!(second.media.imported_profiles.lut(&id).is_none(), "and only it finds it");
    let _ = std::fs::remove_dir_all(&base);
}

/// The library's own exemption ends when its folder is swapped for a link to another place while it is open.
#[cfg(unix)]
#[test]
fn a_library_folder_swapped_for_a_link_is_no_longer_the_librarys_own() {
    use crate::cmd::dcp_profiles::library_owned;
    let base = std::env::temp_dir().join(format!("lc-dcp-swap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (lib, elsewhere) = (base.join("lib"), base.join("elsewhere"));
    std::fs::create_dir_all(elsewhere.join("Profiles")).unwrap();
    std::fs::create_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let (dir, file) = (lib.join("Profiles"), lib.join("Profiles").join("a.dcp"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(library_owned(&s, Some(&dir), &file), "the folder that was opened");
    std::fs::rename(&lib, base.join("moved")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &lib).unwrap();
    assert!(!library_owned(&s, Some(&dir), &file), "a link to somewhere else now stands at its name");
    let _ = std::fs::remove_dir_all(&base);
}

/// Camera profiles imported from a folder are listed in a group named after it, as LUT profiles are; one imported on
/// its own stays in Camera Profiles until it is imported again from a folder, and the group is kept with the library.
#[test]
fn camera_profiles_from_a_folder_are_grouped_by_its_name() {
    let dir = temp_dir("folder-group");
    let (lib, looks) = (dir.join("lib"), dir.join("Film Looks"));
    std::fs::create_dir_all(&looks).unwrap();
    std::fs::write(looks.join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let group_of = |s: &Session, id: &str| -> Option<String> {
        let menu = s.profile_menu();
        menu["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["profiles"].as_array().unwrap().iter().any(|p| p["id"] == id))
            .and_then(|g| g["name"].as_str().map(str::to_string))
    };
    let id;
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("profile.import", &json!({"paths": [looks.join("Swap.dcp").to_string_lossy()]})).unwrap();
        id = r["imported"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(group_of(&s, &id).as_deref(), Some(crate::cmd::dcp_profiles::DCP_GROUP));
        let r = s.execute("profile.import", &json!({"paths": [looks.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"][0]["id"], id.as_str(), "the same profile, not a second copy: {r}");
        assert_eq!(group_of(&s, &id).as_deref(), Some("Film Looks"));
        assert_eq!(s.profile_info(&id).map(|(_, g)| g), Some("Film Looks"));
        // a folder named only for what it holds adds no group of its own
        let camera_raw = dir.join("CameraRaw");
        for (folder, name) in [(dir.join("Lightroom Camera Profiles"), "Other"), (camera_raw.join("CameraProfiles"), "RawStd")] {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(format!("{name}.dcp")), write_dcp(&swapping_profile(name)).unwrap()).unwrap();
            let r = s.execute("profile.import", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
            let other_id = r["imported"][0]["id"].as_str().unwrap().to_string();
            assert_eq!(group_of(&s, &other_id).as_deref(), Some(crate::cmd::dcp_profiles::DCP_GROUP), "{folder:?}: {r}");
            if folder.starts_with(&camera_raw) {
                let r = s.execute("profile.import", &json!({"paths": [camera_raw.to_string_lossy()]})).unwrap();
                assert_eq!(r["imported"][0]["id"], other_id.as_str(), "the same profile from its parent folder: {r}");
                assert_eq!(group_of(&s, &other_id).as_deref(), Some(crate::cmd::dcp_profiles::DCP_GROUP), "{camera_raw:?}: {r}");
            }
            s.execute("profile.deleteImported", &json!({"id": other_id})).unwrap();
        }
        // listing a file before its containing folder in one request still takes the folder's group
        let extra = looks.join("Extra.dcp");
        std::fs::write(&extra, write_dcp(&swapping_profile("Extra")).unwrap()).unwrap();
        let r = s.execute("profile.import", &json!({"paths": [extra.to_string_lossy(), looks.to_string_lossy()]})).unwrap();
        let extra_id = r["imported"].as_array().unwrap().iter().find(|p| p["name"] == "Extra").and_then(|p| p["id"].as_str()).unwrap().to_string();
        assert_eq!(group_of(&s, &extra_id).as_deref(), Some("Film Looks"), "file before folder in one request: {r}");
        s.execute("profile.deleteImported", &json!({"id": extra_id})).unwrap();
        // a pack whose .dcp sits in a generic subfolder (`Acme Pack/DCP/Nested.dcp`) takes the pack's name
        let pack = dir.join("Acme Pack");
        let nested_dir = pack.join("DCP");
        std::fs::create_dir_all(&nested_dir).unwrap();
        std::fs::write(nested_dir.join("Nested.dcp"), write_dcp(&swapping_profile("Nested")).unwrap()).unwrap();
        let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
        let nested_id = r["imported"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(group_of(&s, &nested_id).as_deref(), Some("Acme Pack"), "generic subfolder falls back to parent pack: {r}");
        s.execute("profile.deleteImported", &json!({"id": nested_id})).unwrap();
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(group_of(&s, &id).as_deref(), Some("Film Looks"), "kept with the library");
    let menu = s.profile_menu();
    let groups: Vec<&str> = menu["groups"].as_array().unwrap().iter().filter_map(|g| g["name"].as_str()).collect();
    assert!(!groups.contains(&crate::cmd::dcp_profiles::DCP_GROUP), "no empty Camera Profiles group: {groups:?}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn camera_profile_group_keeps_a_literal_backslash_in_the_folder_name() {
    let dir = temp_dir("backslash-group");
    let (pack_name, generic_name, bundle_name) = if std::path::is_separator('\\') {
        ("Film Pack", "Lightroom Classic", "Look Pack.lmp")
    } else {
        (r"Film\Pack", r"Lightroom\Classic", r"Look\Pack.lmp")
    };
    let pack = dir.join(pack_name);
    for (folder, name) in [(&pack, "Film"), (&pack.join(generic_name), "Classic"), (&pack.join(bundle_name), "Bundle")] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(format!("{name}.dcp")), write_dcp(&swapping_profile(name)).unwrap()).unwrap();
    }

    let mut s = Session::new().with_fs();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let imported = r["imported"].as_array().unwrap();
    assert_eq!(imported.len(), 3, "{r}");
    for profile in imported {
        assert_eq!(profile["group"], pack_name, "{profile}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Importing a parent folder that contains the open on-disk library skips the library's own `Profiles/` copies so
/// reimporting never overwrites saved groups with the library's folder name.
#[test]
fn importing_a_folder_containing_the_open_library_keeps_saved_groups() {
    let dir = temp_dir("library-inside-import");
    let packs = dir.join("Packs");
    let lib = packs.join("ZLibrary");
    let looks = packs.join("Film Looks");
    let outside = dir.join("Outside Pack");
    std::fs::create_dir_all(&looks).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(looks.join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    std::fs::write(outside.join("External.dcp"), write_dcp(&swapping_profile("External")).unwrap()).unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let ext_r = s.execute("profile.import", &json!({"paths": [outside.to_string_lossy()]})).unwrap();
    let ext_id = ext_r["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(s.profile_info(&ext_id).map(|(_, g)| g), Some("Outside Pack"));
    s.execute("profile.renameGroup", &json!({"group": "Outside Pack", "name": "My Camera Looks"})).unwrap();

    let first = s.execute("profile.import", &json!({"paths": [packs.to_string_lossy()]})).unwrap();
    let swap_id = first["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(s.profile_info(&swap_id).map(|(_, g)| g), Some("Film Looks"));

    let second = s.execute("profile.import", &json!({"paths": [packs.to_string_lossy()]})).unwrap();
    assert_eq!(second["imported"].as_array().unwrap().len(), 1, "library copy skipped: {second}");
    assert_eq!(second["imported"][0]["id"], swap_id.as_str(), "{second}");
    assert_eq!(s.profile_info(&swap_id).map(|(_, g)| g), Some("Film Looks"), "source group preserved");
    assert_eq!(s.profile_info(&ext_id).map(|(_, g)| g), Some("My Camera Looks"), "manually renamed group preserved");

    s.close_library().unwrap();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.profile_info(&swap_id).map(|(_, g)| g), Some("Film Looks"), "source group persisted");
    assert_eq!(s.profile_info(&ext_id).map(|(_, g)| g), Some("My Camera Looks"), "manually renamed group persisted");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Importing a folder through a path ending in `..` (or `.`) still resolves its folder name for grouping, and
/// byte-identical copies in two different folders in one import report one row with the final group.
#[test]
fn dot_dot_folder_keeps_its_group_and_duplicate_copies_report_one_final_group() {
    let dir = temp_dir("dotdot-and-dupes");
    let film = dir.join("Film Looks");
    let sub = film.join("Sub");
    let pack_a = dir.join("Pack A");
    let pack_b = dir.join("Pack B");
    for d in [&sub, &pack_a, &pack_b] {
        std::fs::create_dir_all(d).unwrap();
    }
    let swap = write_dcp(&swapping_profile("Swap")).unwrap();
    std::fs::write(film.join("Swap.dcp"), &swap).unwrap();
    let twin = write_dcp(&swapping_profile("Twin")).unwrap();
    std::fs::write(pack_a.join("Twin.dcp"), &twin).unwrap();
    std::fs::write(pack_b.join("Twin.dcp"), &twin).unwrap();

    let mut s = Session::new().with_fs();
    // 1. Named path and `Sub/..` path both resolve to "Film Looks".
    let r1 = s.execute("profile.import", &json!({"paths": [film.to_string_lossy()]})).unwrap();
    let id = r1["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(s.profile_info(&id).map(|(_, g)| g), Some("Film Looks"));
    let via_parent = sub.join("..");
    let r2 = s.execute("profile.import", &json!({"paths": [via_parent.to_string_lossy()]})).unwrap();
    assert_eq!(r2["imported"][0]["id"], id.as_str(), "{r2}");
    assert_eq!(r2["imported"][0]["group"], json!("Film Looks"), "path ending in .. keeps group: {r2}");
    assert_eq!(s.profile_info(&id).map(|(_, g)| g), Some("Film Looks"));

    // A selected generic folder must not inherit a group from above the selection.
    let generic = film.join("DCP");
    let child = generic.join("Child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(generic.join("Swap.dcp"), &swap).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [child.join("..").to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id.as_str(), "{r}");
    assert_eq!(r["imported"][0]["group"], crate::cmd::dcp_profiles::DCP_GROUP, "{r}");

    // 2. Identical copies in two folders in one batch produce one row with the final group and no `existing` flag.
    let r3 = s.execute("profile.import", &json!({"paths": [pack_a.to_string_lossy(), pack_b.to_string_lossy()]})).unwrap();
    let rows = r3["imported"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one row per profile id: {r3}");
    assert_eq!(rows[0]["group"], json!("Pack B"), "{r3}");
    assert!(rows[0].get("existing").is_none(), "newly imported in this batch: {r3}");
    let twin_id = rows[0]["id"].as_str().unwrap();
    assert_eq!(s.profile_info(twin_id).map(|(_, g)| g), Some("Pack B"));

    let retry = s.execute("profile.import", &json!({"paths": [pack_b.to_string_lossy(), pack_a.to_string_lossy()]})).unwrap();
    let rows = retry["imported"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one row per profile id on retry: {retry}");
    assert_eq!(rows[0]["id"], twin_id, "{retry}");
    assert_eq!(rows[0]["group"], "Pack A", "{retry}");
    assert_eq!(rows[0]["existing"], true, "already imported before this batch: {retry}");
    assert_eq!(s.profile_info(twin_id).map(|(_, g)| g), Some("Pack A"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// Renaming and deleting an imported profile group also moves and deletes folder-grouped camera profiles (both
/// DCP-only groups and mixed LUT + DCP groups), leaving ungrouped profiles in Camera Profiles alone.
#[test]
fn rename_and_delete_group_include_folder_grouped_camera_profiles() {
    let dir = temp_dir("dcp-group-ops");
    let (lib, looks) = (dir.join("lib"), dir.join("Film Looks"));
    std::fs::create_dir_all(&looks).unwrap();
    let ungrouped = dir.join("Solo.dcp");
    std::fs::write(&ungrouped, write_dcp(&swapping_profile("Solo")).unwrap()).unwrap();
    std::fs::write(looks.join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    std::fs::write(looks.join("Warm.cube"), "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // 1. DCP-only group: import only the .dcp from Film Looks by removing the LUT afterwards, or import separately.
    let solo_r = s.execute("profile.import", &json!({"paths": [ungrouped.to_string_lossy()]})).unwrap();
    let solo_id = solo_r["imported"][0]["id"].as_str().unwrap().to_string();
    let dcp_only = dir.join("Camera Pack");
    std::fs::create_dir_all(&dcp_only).unwrap();
    std::fs::write(dcp_only.join("Pack.dcp"), write_dcp(&swapping_profile("Pack")).unwrap()).unwrap();
    let pack_r = s.execute("profile.import", &json!({"paths": [dcp_only.to_string_lossy()]})).unwrap();
    let pack_id = pack_r["imported"][0]["id"].as_str().unwrap().to_string();
    let pack_copy = std::path::PathBuf::from(&s.dcp_profiles.iter().find(|p| p.id == pack_id).unwrap().file);
    assert!(pack_copy.is_file());

    let renamed = s.execute("profile.renameGroup", &json!({"group": "Camera Pack", "name": "Renamed Pack"})).unwrap();
    assert_eq!(renamed["renamed"], json!(1), "{renamed}");
    assert_eq!(s.profile_info(&pack_id).map(|(_, g)| g), Some("Renamed Pack"));
    assert_eq!(s.profile_info(&solo_id).map(|(_, g)| g), Some(crate::cmd::dcp_profiles::DCP_GROUP));

    let deleted = s.execute("profile.deleteGroup", &json!({"group": "Renamed Pack"})).unwrap();
    assert_eq!(deleted["deleted"], json!([pack_id]), "{deleted}");
    assert_eq!(deleted["failed"], json!([]), "{deleted}");
    assert!(!pack_copy.exists(), "library copy removed");
    assert!(s.profile_info(&solo_id).is_some(), "ungrouped camera profile untouched");

    // 2. Mixed LUT + DCP group: rename moves both, delete removes both; a standalone DCP's empty group must not
    // let renameGroup or moveImported accept an empty group name.
    let mixed_r = s.execute("profile.import", &json!({"paths": [looks.to_string_lossy()]})).unwrap();
    assert_eq!(mixed_r["imported"].as_array().unwrap().len(), 2, "{mixed_r}");
    let lut_id = s.lut_profiles[0].id.clone();
    assert!(s.execute("profile.renameGroup", &json!({"group": "Film Looks", "name": ""})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": lut_id, "group": ""})).is_err());
    let renamed = s.execute("profile.renameGroup", &json!({"group": "Film Looks", "name": "Cinema"})).unwrap();
    assert_eq!(renamed["renamed"], json!(2), "{renamed}");
    assert!(s.lut_profiles.iter().any(|p| p.group == "Cinema"));
    assert!(s.dcp_profiles.iter().any(|p| p.group == "Cinema"));

    let deleted = s.execute("profile.deleteGroup", &json!({"group": "Cinema"})).unwrap();
    assert_eq!(deleted["deleted"].as_array().unwrap().len(), 2, "{deleted}");
    assert_eq!(deleted["failed"], json!([]), "{deleted}");
    assert!(s.lut_profiles.is_empty());
    assert_eq!(s.dcp_profiles.len(), 1, "only the ungrouped Solo profile remains");

    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `.dcp` whose camera model gives no slug (non-ASCII) and whose file is named for a Windows device (`NUL.dcp`):
/// its id is `dcp:nul`, and its copy in Profiles/ is not named `nul.dcp` (on Windows that writes to the null device,
/// and the profile is missing the next time the library opens). Every kind of profile names its copy through the one
/// function that steers clear of those names.
#[test]
fn a_copy_never_takes_a_windows_device_name() {
    let dir = temp_dir("devicename");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let mut p = swapping_profile("");
    p.camera_model = "日本".into();
    let f = files.join("NUL.dcp");
    std::fs::write(&f, write_dcp(&p).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    let copy = std::path::Path::new(&s.dcp_profiles[0].file).to_path_buf();
    assert!(copy.is_file() && copy.starts_with(&lib), "{}", copy.display());
    let stem = copy.file_stem().unwrap().to_string_lossy().to_ascii_lowercase();
    let base = stem.split('.').next().unwrap().to_string();
    let reserved = ["con", "prn", "aux", "nul"].contains(&base.as_str())
        || (base.len() == 4 && (base.starts_with("com") || base.starts_with("lpt")) && base.ends_with(|c: char| c.is_ascii_digit()));
    assert!(!reserved, "{}", copy.display());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library whose Profiles folder can't be made (a file stands where it goes): each `.cube`, XMP and `.dcp` file is
/// a `failed` row of its own, as a copy that can't be written is, and the command still succeeds. Before, the `.cube`
/// and `.dcp` halves failed the whole command.
#[test]
fn a_profiles_folder_that_cant_be_made_fails_each_file() {
    let dir = temp_dir("nofolder");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("cam.dcp"), write_dcp(&swapping_profile("Cam")).unwrap()).unwrap();
    std::fs::write(files.join("warm.cube"), "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let look = crate::tests::look_profiles::look_xmp("No Folder", Some("No Folder Pack"), "AB12", r#"crs:Contrast2012="+30""#, None);
    std::fs::write(files.join("look.xmp"), look).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let profiles = lib.join("Profiles");
    let _ = std::fs::remove_dir_all(&profiles);
    std::fs::write(&profiles, b"in the way").unwrap();
    let r = s.execute("profile.import", &json!({"paths": [files.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"].as_array().unwrap().len(), 3, "one row per file: {r}");
    assert_eq!(r["imported"], json!([]), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge that turns the conversion on and chooses an imported camera profile works the Auto white balance out on the
/// positive of the photo developed with that profile, as choosing the profile first and then converting does.
#[test]
fn a_merge_choosing_a_profile_and_converting_reads_the_new_profile() {
    let dir = temp_dir("merge-profile");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    let wb = |s: &Session| {
        let d = s.develop_of(id).unwrap();
        (d.wb.temp, d.wb.tint)
    };
    let convert = json!({"negative": {"enabled": true}});
    // the photo's colour with the profile, converted
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.merge", &json!({"settings": convert})).unwrap();
    let with = wb(&s);
    // the same in one merge, the photo not having the profile yet
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.merge", &json!({"settings": convert})).unwrap();
    let without = wb(&s);
    assert_ne!(with, without, "the profile changes the Auto result, or the test shows nothing");
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "profile": {"id": dcp_id}}})).unwrap();
    assert_eq!(wb(&s), with);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A command that could not work an Auto white balance out (the pixels did not load) still succeeds, keeps the
/// white balance, and names the photo in its result.
#[test]
fn a_command_names_the_photos_whose_auto_white_balance_was_kept() {
    let dir = temp_dir("kept");
    let (mut s, id, _) = library_with_profile(&dir);
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let before = s.develop_of(id).unwrap().wb;
    let fine = s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert!(fine.get("autoWbKept").is_none(), "{fine}");
    s.media.forget(id);
    std::fs::remove_file(dir.join("files").join("IMG_0003.dng")).unwrap();
    let r = s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    assert_eq!(r["autoWbKept"], json!([id.0]), "{r}");
    assert!(s.develop_of(id).unwrap().negative.enabled);
    assert_eq!(s.develop_of(id).unwrap().wb, before);
    let r = s.execute("develop.negative", &json!({"on": false})).unwrap();
    assert!(r.get("autoWbKept").is_some(), "{r}");
    // the next command starts clean
    let r = s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    assert!(r.get("autoWbKept").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read of the photo as an edit would leave it (a hover preview, a refresh of Auto white balance) with a camera
/// profile the photo doesn't have records no as-shot white balance: that is outside Undo, and it is the profile's
/// reading, not the file's.
#[test]
fn a_read_with_another_camera_profile_does_not_record_the_as_shot_white() {
    use crate::media::SourceLevel;
    let dir = temp_dir("as-shot-substitute");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    let sentinel = Some((4000.0, 3.0));
    s.apply_system(lightcraft_catalog::Op::SetAsShotWb { id, wb: sentinel }).unwrap();
    let mut with = (*s.develop_of(id).unwrap()).clone();
    with.profile.id = dcp_id;
    s.media.forget(id);
    let read = s.sources_with(&[(id, Some(std::sync::Arc::new(with)))], SourceLevel::Thumb);
    assert!(read[0].1.is_ok());
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, sentinel, "the substituted read teaches the catalog nothing");
    // the photo as it is does
    s.media.forget(id);
    s.sources_with(&[(id, None)], SourceLevel::Thumb);
    assert_ne!(s.catalog.photo(id).unwrap().as_shot_wb, sentinel);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read of the photo with a camera profile it doesn't have (a preset's preview) doesn't take the place of the decode
/// the photo itself uses: when the original is gone, a read of the photo as it is still gets its pixels.
#[test]
fn a_read_with_another_camera_profile_leaves_the_photos_cached_decode() {
    use crate::media::SourceLevel;
    let dir = temp_dir("substitute-cache");
    let (mut s, id, _) = library_with_profile(&dir);
    assert!(s.sources_with(&[(id, None)], SourceLevel::Preview)[0].1.is_ok());
    let mut with = (*s.develop_of(id).unwrap()).clone();
    with.profile.id = "lc.color".into();
    assert!(s.sources_with(&[(id, Some(std::sync::Arc::new(with)))], SourceLevel::Preview)[0].1.is_ok());
    std::fs::remove_file(dir.join("files").join("IMG_0003.dng")).unwrap();
    let again = s.sources_with(&[(id, None)], SourceLevel::Preview);
    assert!(again[0].1.is_ok(), "{:?}", again[0].1.as_ref().err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge that changes the camera profile and the balance choice measures the scan as the new
/// profile decodes it, as choosing the profile first and then the choice does.
#[test]
fn a_merge_changing_profile_and_balance_choice_measures_the_new_profile() {
    let dir = temp_dir("merge-choice");
    let (mut s, id, dcp_id) = library_with_profile(&dir);
    let measured = |s: &Session| s.develop_of(id).unwrap().negative.measured;
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    s.execute("develop.negative", &json!({"balance": "neutral"})).unwrap();
    let old = measured(&s);
    // the profile first, then the choice
    s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
    s.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    let step_by_step = measured(&s);
    assert_ne!(step_by_step, old, "the profile changes the measurement, or the test shows nothing");
    // both in one merge, from the same start
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    s.execute("develop.negative", &json!({"balance": "neutral", "measure": true})).unwrap();
    assert_eq!(measured(&s), old);
    s.execute("develop.merge", &json!({"settings": {"profile": {"id": dcp_id}, "negative": {"measure_neutral": false}}})).unwrap();
    assert_eq!(measured(&s), step_by_step);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library with the camera profile `Swap` imported and a raw in `files`.
fn library_with_profile_and_raw(dir: &std::path::Path) -> (Session, PathBuf, String) {
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let raw = files.join("IMG_0007.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    std::fs::write(files.join("Swap.dcp"), write_dcp(&swapping_profile("Swap")).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [files.join("Swap.dcp").to_string_lossy()]})).unwrap();
    let dcp_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    (s, raw, dcp_id)
}

fn auto_preset(id: &str, temp: f64, tint: f64, profile: &str) -> lightcraft_develop::Preset {
    lightcraft_develop::Preset {
        id: id.into(),
        name: id.into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": temp, "tint": tint, "scale": "kelvin"}, "profile": {"id": profile}}),
        favorite: false,
        builtin: false,
    }
}

/// Import `raw` with `preset` (a session that has the presets and profiles).
fn import_raw_with(s: &mut Session, raw: &std::path::Path, preset: Option<lightcraft_develop::Preset>) -> std::sync::Arc<lightcraft_catalog::Photo> {
    let mut job = crate::import::ImportJob::new(s, crate::import::ImportOptions { preset, ..Default::default() }).unwrap();
    let prepared = job.prepare(&[raw.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    crate::import::commit_prepared(s, &job.opts, job.now(), prepared).unwrap();
    s.catalog.photos().next().unwrap().clone()
}

/// A preset that names Auto and an imported camera profile gives the photo the Auto of its pixels developed with that
/// profile: the one `preset.apply` gives it.
#[test]
fn an_auto_preset_with_a_camera_profile_gets_the_auto_of_the_profiles_pixels() {
    let dir = temp_dir("auto-preset-profile");
    let (mut s, raw, dcp_id) = library_with_profile_and_raw(&dir);
    let preset = auto_preset("user.0.auto-dcp", 3000.0, 40.0, &dcp_id);
    s.presets.push(preset.clone());
    let p = import_raw_with(&mut s, &raw, Some(preset));
    assert_eq!(p.develop.profile.id, dcp_id);
    let imported = p.develop.wb;
    s.execute("library.select", &json!({"ids": [p.id.0], "active": p.id.0})).unwrap();
    s.execute("preset.apply", &json!({"id": "user.0.auto-dcp"})).unwrap();
    let own = s.develop_of(p.id).unwrap().wb;
    assert_ne!((own.temp, own.tint), (3000.0, 40.0), "the photo's own Auto must differ from the preset's numbers");
    assert_eq!((imported.temp, imported.tint), (own.temp, own.tint));
}

/// The Auto `settings` give photo `id`, worked out on a thumbnail read with the camera profile `settings` name.
pub(crate) fn own_auto_with(
    s: &mut Session,
    id: lightcraft_catalog::PhotoId,
    settings: &lightcraft_develop::DevelopSettings,
) -> lightcraft_develop::WhiteBalance {
    let (src, info) = s.sources_with(&[(id, Some(std::sync::Arc::new(settings.clone())))], crate::media::SourceLevel::Thumb).remove(0).1.unwrap();
    let mut d = settings.clone();
    crate::work_out_auto_wb(&src, &info, &mut d);
    d.wb
}

/// A camera profile that changes between the import's reads and the commit (deleted, replaced, or added where the settings
/// name one that was missing): the Auto read with the old one is of pixels the photo no longer develops from, so it is not
/// stored, neither for a plain raw nor for a converted negative. A profile the settings don't name changes nothing.
#[test]
fn an_auto_read_with_a_camera_profile_that_changed_since_is_not_used() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let dir = temp_dir("auto-stale-profile");
    let numbers = |wb: &lightcraft_develop::WhiteBalance| (wb.temp, wb.tint);
    let import = |negative: bool, missing_first: bool, change: &dyn Fn(&mut Session, &str)| {
        let _ = std::fs::remove_dir_all(&dir);
        let (mut s, raw, id) = library_with_profile_and_raw(&dir);
        let mut preset = auto_preset("user.0.stale", 3000.0, 40.0, &id);
        if negative {
            preset.settings["negative"] = json!({"enabled": true});
        }
        let profile = s.media.camera_profiles.get(&id).map(|p| (p.profile.clone(), p.fingerprint)).unwrap();
        if missing_first {
            s.media.camera_profiles.remove(&id);
        }
        let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(preset), ..Default::default() }).unwrap();
        let prepared = job.prepare(&[raw.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        if missing_first {
            s.media.camera_profiles.insert(id.clone(), crate::media::LoadedCameraProfile { profile: profile.0, fingerprint: profile.1 });
        }
        change(&mut s, &id);
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        (numbers(&s.catalog.photos().next().unwrap().develop.wb), report.not_measured.len())
    };
    let replace = |s: &mut Session, id: &str| {
        let profile = std::sync::Arc::new(swapping_profile("Other"));
        s.media.camera_profiles.insert(id.into(), crate::media::LoadedCameraProfile { profile, fingerprint: 77 });
    };
    let presets = (3000.0, 40.0);
    for negative in [false, true] {
        let (own, unmeasured) = import(negative, false, &|_, _| {});
        assert_ne!(own, presets, "negative {negative}: the photo's own Auto");
        assert_eq!(unmeasured, 0);
        assert_eq!(import(negative, false, &|s, _| replace(s, "dcp:unrelated")), (own, 0), "negative {negative}: another profile added");
        let stale = (presets, usize::from(negative));
        assert_eq!(import(negative, false, &|s, id| drop(s.media.camera_profiles.remove(id))), stale, "negative {negative}: deleted");
        assert_eq!(import(negative, false, &replace), stale, "negative {negative}: replaced");
        assert_eq!(import(negative, true, &|_, _| {}), stale, "negative {negative}: added since");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The import look (a default preset's) may name another camera profile than the photo's settings do: it is measured
/// on a read made with its own profile, not on the settings' read and not left on the preset's numbers.
#[test]
fn an_import_look_with_another_camera_profile_does_not_use_the_settings_read() {
    let dir = temp_dir("auto-look-profile");
    let (mut s, raw, dcp_id) = library_with_profile_and_raw(&dir);
    s.presets.push(auto_preset("user.1.look", 3000.0, 40.0, &dcp_id));
    s.import_defaults.raw_preset = Some("user.1.look".into());
    let p = import_raw_with(&mut s, &raw, Some(auto_preset("user.2.own", 2500.0, -10.0, "lc.vivid")));
    assert_eq!(p.develop.profile.id, "lc.vivid");
    let look = p.import_look.as_ref().expect("the default preset's look");
    assert_eq!(look.profile.id, dcp_id);
    let (own_look, own_settings) = (own_auto_with(&mut s, p.id, look), own_auto_with(&mut s, p.id, &p.develop));
    assert_eq!((look.wb.temp, look.wb.tint), (own_look.temp, own_look.tint), "the Auto on a read made with the look's profile");
    assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (own_settings.temp, own_settings.tint), "the Auto on the settings' profile");
    assert_ne!((look.wb.temp, look.wb.tint), (p.develop.wb.temp, p.develop.wb.tint), "the profiles differ: so do the Autos");
    assert_ne!((p.develop.wb.temp, p.develop.wb.tint), (2500.0, -10.0), "the settings' own Auto");
}

/// A disk store whose `prefs.json` writes can be made to fail (full disk / read-only folder), while keeping real
/// files on disk for `Profiles/` and reopen checks.
struct DiskPrefsFail {
    files: lightcraft_catalog::FsStore,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl lightcraft_catalog::Store for DiskPrefsFail {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name == "prefs.json" && self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "disk-prefs-fail".into()
    }
}

/// Deleting an imported camera profile when `prefs.json` cannot be saved leaves both the profile and its library copy
/// intact, so reopening the library still loads and uses it (#7164).
#[test]
fn a_failed_prefs_save_keeps_the_camera_profile_and_its_file() {
    let dir = temp_dir("delete-prefs-fail");
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let raw = files.join("IMG_0008.dng");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let dcp_bytes = write_dcp(&swapping_profile("Swap")).unwrap();
    std::fs::write(files.join("Swap.dcp"), &dcp_bytes).unwrap();

    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stores = crate::library::LibraryStores {
        dir: lib.clone(),
        catalog: Box::new(lightcraft_catalog::FsStore::open(&lib).unwrap()),
        files: Box::new(DiskPrefsFail { files: lightcraft_catalog::FsStore::open(&lib).unwrap(), fail: fail.clone() }),
        on_disk: true,
    };
    let mut s = Session::new().with_fs();
    s.open_library_in(stores, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [files.join("Swap.dcp").to_string_lossy()]})).unwrap();
    let dcp_id = r["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("develop.profile", &json!({"id": dcp_id})).unwrap();
    s.execute("profile.favorite", &json!({"id": dcp_id})).unwrap();
    s.persist().unwrap();

    let copy = PathBuf::from(&s.dcp_profiles[0].file);
    assert!(copy.starts_with(lib.join("Profiles")) && copy.is_file(), "{}", copy.display());
    assert!(s.unsaved().is_none());

    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    for cmd in ["profile.deleteCamera", "profile.deleteImported"] {
        let err = s.execute(cmd, &json!({"id": dcp_id})).expect_err("a failing prefs save must fail the delete");
        assert!(err.to_string().contains("disk full"), "{cmd}: {err}");
        assert!(copy.is_file(), "{cmd}: the library copy must stay on disk when prefs save fails");
        assert_eq!(std::fs::read(&copy).unwrap(), dcp_bytes, "{cmd}: the library copy bytes must stay intact");
        assert!(s.dcp_profiles.iter().any(|p| p.id == dcp_id), "{cmd}: the profile entry must stay");
        assert!(s.media.camera_profiles.contains_key(&dcp_id), "{cmd}: the loaded profile must stay");
        assert!(s.media.camera_profile_of(s.catalog.photo(id).unwrap()).is_some(), "{cmd}: the photo still decodes with it");
        assert!(s.profile_favorites.contains(&dcp_id), "{cmd}: favourite stays");
        assert!(s.profile_recent.contains(&dcp_id), "{cmd}: recent stays");
        assert!(s.unsaved().is_none(), "{cmd}: rolled-back delete must not leave unsaved prefs error");
    }
    drop(s);

    // Reopen the library from disk: the profile and its copy are still intact and usable.
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.dcp_profiles.len(), 1);
    assert!(s.media.camera_profiles.contains_key(&dcp_id), "loaded again on reopen");
    assert!(s.imported_profiles().iter().any(|p| p.0 == dcp_id), "still offered on reopen");
    assert!(s.execute("develop.get", &json!({"id": id.0})).unwrap()["profile"].get("missing").is_none());

    // Once saves work again, deleting forgets the profile and removes its copy.
    let r = s.execute("profile.deleteCamera", &json!({"id": dcp_id})).unwrap();
    assert_eq!(r["deleted"], dcp_id.as_str(), "{r}");
    assert_eq!(r["failed"], json!([]), "{r}");
    assert!(s.dcp_profiles.is_empty() && !s.media.camera_profiles.contains_key(&dcp_id) && !copy.exists());
    s.close_library().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.dcp_profiles.is_empty());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// If two camera profile entries point to the same library copy, deleting one leaves the shared file on disk for the
/// remaining entry, and deleting the last one removes the file.
#[test]
fn deleting_a_camera_profile_keeps_a_copy_still_named_by_another_entry() {
    let dir = temp_dir("delete-shared-copy");
    let (mut s, _, dcp_id) = library_with_profile(&dir);
    let first = s.dcp_profiles[0].clone();
    let copy = PathBuf::from(&first.file);
    let second_id = format!("{dcp_id}-alias");
    s.dcp_profiles.push(crate::cmd::dcp_profiles::DcpEntry {
        id: second_id.clone(),
        name: "Alias".into(),
        camera_model: first.camera_model,
        file: first.file,
        group: first.group,
    });
    s.save_prefs().unwrap();

    let r = s.execute("profile.deleteCamera", &json!({"id": dcp_id})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    assert!(copy.is_file(), "still referenced by the remaining entry");

    let r = s.execute("profile.deleteCamera", &json!({"id": second_id})).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    assert!(!copy.exists(), "removed once no entry references it");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
