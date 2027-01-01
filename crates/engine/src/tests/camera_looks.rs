//! Measured camera looks across a photo's life: import, sidecars, DNG conversion, and editing and exporting from a
//! smart preview while the original is offline.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_pipeline::SourceInfo;
use lightcraft_pipeline::looks::CameraRgb;
use lightcraft_raster::{Rgb32f, Rgba8};
use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions, export_photo};

const VELVIA: &str = "look:x-t4/velvia";

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-camera-looks-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_png(p: &Path, seed: u8) {
    // (3:2, as the raws the loaders give for them)
    let img = Rgba8::from_fn(18, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
    std::fs::write(p, crate::export::encode_image(&img, &png_export()).unwrap()).unwrap();
}

/// A session whose files probe as the photos their names say: `xt4` and `xt3` raws, an X-T4 raw converted to `dng`,
/// and an X-T4 `jpeg` (the pixels stay the PNG's).
fn session() -> Session {
    let mut s = Session::new().with_fs();
    let real = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(Arc::new(move |path: &str| {
        let mut info = real(path)?;
        let name = Path::new(path).file_stem().unwrap_or_default().to_string_lossy().to_string();
        let (kind, format, camera) = match name.as_str() {
            "xt4" => (MediaKind::Raw, "RAF", "FUJIFILM X-T4"),
            "xt3" => (MediaKind::Raw, "RAF", "FUJIFILM X-T3"),
            "dng" => (MediaKind::Raw, "DNG", "FUJIFILM X-T4"),
            _ => (MediaKind::Image, "JPEG", "FUJIFILM X-T4"),
        };
        (info.kind, info.format, info.meta.camera) = (kind, format.into(), camera.into());
        Ok(info)
    }));
    s
}

/// A preset with a look and an exposure change, added to `s`.
fn look_preset(s: &mut Session) -> String {
    let added = s.add_presets(vec![lightcraft_develop::Preset {
        id: "user.velvia".into(),
        name: "Velvia, brighter".into(),
        group: "User".into(),
        settings: json!({"profile": {"id": VELVIA, "amount": 80.0}, "light": {"exposure": 0.5}}),
        builtin: false,
        favorite: false,
    }]);
    assert_eq!(added.len(), 1);
    added[0].clone()
}

/// Import gives a preset's look to a raw that renders it. A photo that can't (another camera's raw, a DNG, a JPEG) keeps
/// its own profile and still takes the preset's exposure, from the default raw preset and from one chosen for the import.
#[test]
fn an_imported_preset_gives_its_look_only_to_photos_that_render_it() {
    for default_preset in [true, false] {
        let src = temp_dir(if default_preset { "import-default" } else { "import-chosen" });
        let mut s = session();
        let preset = look_preset(&mut s);
        let mut params = json!({"paths": [src.to_string_lossy()]});
        if default_preset {
            s.import_defaults.raw_preset = Some(preset);
        } else {
            params["preset"] = json!(preset);
        }
        for (i, name) in ["xt4", "xt3", "dng", "jpeg"].into_iter().enumerate() {
            write_png(&src.join(format!("{name}.png")), i as u8);
        }
        let r = s.execute("library.import", &params).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 4, "{r}");
        for p in s.catalog.photos() {
            let what = format!("{} {}, default preset {default_preset}", p.format, p.meta.camera);
            let own = p.camera_defaults();
            let renders = p.file_name.starts_with("xt4");
            let takes_preset = !default_preset || p.kind == MediaKind::Raw;
            assert_eq!(p.develop.profile.id, if renders { VELVIA } else { own.profile.id.as_str() }, "{what}");
            assert_eq!(p.develop.light.exposure, if takes_preset { 0.5 } else { own.light.exposure }, "{what}");
            if !renders {
                assert_eq!(p.develop.profile, own.profile, "{what}: the whole profile is its own");
            }
            // what Reset returns to, and the History step, hold the same
            assert_eq!(p.import_look.is_some(), default_preset && takes_preset, "{what}");
            let kept = p.import_look.iter().map(|d| &**d).chain(p.history.iter().map(|h| &*h.settings));
            assert!(kept.into_iter().all(|d| d.profile == p.develop.profile), "{what}");
        }
        let _ = std::fs::remove_dir_all(&src);
    }
}

fn photo(id: u64, file: &str, format: &str) -> Photo {
    let mut p = Photo::new(PhotoId(id), Source::File { path: file.into() }, file, format, 6240, 4160, "2026-12-22");
    p.kind = MediaKind::Raw;
    p.meta.camera = "FUJIFILM X-T4".into();
    p
}

/// A sidecar that holds a look, written for a camera raw, gives the DNG made from it the other settings only.
#[test]
fn a_sidecar_gives_its_look_only_to_a_photo_that_renders_it() {
    let mut raw = photo(1, "a.RAF", "RAF");
    let mut d = (*raw.develop).clone();
    d.profile.id = VELVIA.into();
    d.light.exposure = 0.5;
    raw.develop = Arc::new(d);
    let packet = crate::sidecar::sidecar_packet(&raw, &lightcraft_catalog::Catalog::new());
    let sidecar = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::RawAbsolute).unwrap();
    for (format, profile) in [("RAF", VELVIA), ("DNG", "lc.color")] {
        let mut p = photo(2, "b", format);
        assert_eq!(p.develop.profile.id, "lc.color");
        let merged = crate::sidecar::merge_into(&mut p, &sidecar, &[], "now");
        assert!(merged.develop);
        assert_eq!(merged.kept_own_profile, format == "DNG");
        assert_eq!((p.develop.profile.id.as_str(), p.develop.light.exposure), (profile, 0.5), "{format}");
    }
}

/// Convert to DNG leaves a photo with a look alone and says why, rather than relinking it to a file that can't render
/// the look; so it does when only a virtual copy, which follows the photo to the DNG, has one.
#[test]
fn a_photo_with_a_look_is_not_converted_to_dng() {
    for on_copy in [false, true] {
        let mut s = Session::new();
        let mut copy = photo(2, "a.RAF", "RAF");
        copy.copy_of = Some(PhotoId(1));
        for p in [photo(1, "a.RAF", "RAF"), copy] {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        s.execute("library.select", &json!({"ids": [if on_copy { 2 } else { 1 }]})).unwrap();
        s.execute("develop.profile", &json!({"id": VELVIA})).unwrap();
        let r = s.execute("photo.convertToDng", &json!({"ids": [1]})).unwrap();
        assert_eq!(r["converted"], json!([]), "{r}");
        assert!(r["skipped"][0][1].as_str().unwrap().contains("doesn't render on a DNG"), "{r}");
        assert!(s.catalog.photos().all(|p| p.format == "RAF"));
    }
}

/// A virtual copy relinked to a raw of its own stays on that raw, so its look doesn't hold the original back. (There is
/// no file to convert here: the conversion gets as far as reading it.)
#[test]
fn a_look_on_a_relinked_copy_does_not_stop_the_original_from_converting() {
    let mut s = Session::new();
    let mut copy = photo(2, "b.RAF", "RAF");
    copy.copy_of = Some(PhotoId(1));
    for p in [photo(1, "a.RAF", "RAF"), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.execute("library.select", &json!({"ids": [2]})).unwrap();
    s.execute("develop.profile", &json!({"id": VELVIA})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({"ids": [1]})).map_or_else(|e| e.to_string(), |r| r.to_string());
    assert!(!r.contains("doesn't render on a DNG"), "{r}");
}

/// The camera colour a decoder records for an X-T4 raw (our own matrix, close to the camera's; a table that turns hues),
/// and a picture of rising greys and colours, some outside Rec.2020, as the decode for a look has it.
fn x_t4_raw() -> (Rgb32f, SourceInfo) {
    let matrix = [[1.08, 0.02, 0.02], [0.03, 1.36, -0.39], [0.01, -0.40, 1.39]];
    let table = lightcraft_raw::profile::HsvTable {
        hue_divisions: 6,
        sat_divisions: 2,
        val_divisions: 1,
        data: [[0.0, 1.0, 1.0], [6.0, 1.1, 1.0]].repeat(6),
        srgb_value: false,
    };
    let picture = Rgb32f::from_fn(96, 64, |x, y| {
        let t = (x as f32 + 0.5) / 96.0 * 0.8;
        let c = match y / 16 {
            0 => [t, t, t],
            1 => [0.7 * t, 0.45 * t, 0.3 * t],
            2 => [0.3 * t, 0.6 * t, 0.35 * t],
            _ => [0.10 * t, 0.35 * t, 0.08 * t],
        };
        std::array::from_fn(|i| (0..3).map(|k| matrix[i][k] * c[k]).sum())
    });
    let camera = CameraRgb { model: "X-T4".into(), matrix, hue_sat: Some(Arc::new(table)), deferred: true, exposure: 1.0 };
    (picture, SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 8.0, camera_rgb: Some(Arc::new(camera)), ..Default::default() })
}

/// [`x_t4_raw`] as a plain decode has it.
fn x_t4_raw_plain() -> (Rgb32f, SourceInfo) {
    let (mut picture, info) = x_t4_raw();
    let camera = info.camera_rgb.as_deref().unwrap();
    camera.apply_starting_colour(&mut picture);
    let camera = CameraRgb { deferred: false, ..camera.clone() };
    (picture, SourceInfo { camera_rgb: Some(Arc::new(camera)), ..info })
}

fn mean_difference(a: &Rgba8, b: &Rgba8) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let sum: f64 = a.data.iter().flatten().zip(b.data.iter().flatten()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum();
    sum / (a.data.len() * 3) as f64
}

/// A library with one X-T4 raw whose profile is a look and which has a smart preview. The folder of its original is
/// returned, to take away.
fn library_with_a_look(tag: &str) -> (Session, PhotoId, PathBuf, PathBuf) {
    let (src, lib) = (temp_dir(&format!("{tag}-src")), temp_dir(&format!("{tag}-lib")));
    write_png(&src.join("xt4.png"), 3);
    let mut s = session();
    s.open_library(&lib, false).unwrap();
    let reads = |path: &str| Path::new(path).exists().then_some(()).ok_or_else(|| format!("{path}: not found"));
    s.media.file_loader = Some(Arc::new(move |path: &str, _, _| reads(path).map(|()| x_t4_raw_plain())));
    s.media.look_loader = Some(Arc::new(move |path: &str, _, _| reads(path).map(|()| x_t4_raw())));
    s.execute("library.import", &json!({"paths": [src.join("xt4.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("develop.profile", &json!({"id": VELVIA})).unwrap();
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    (s, id, src, lib)
}

/// A hovered profile or look, and a browser's tile of one, render from the photo's own decode: accepting the result
/// leaves it in the source cache, so the photo's next render doesn't read the raw again. In either direction, a look
/// hovered on a photo without one and a profile hovered on a photo with one.
#[test]
fn a_hover_preview_keeps_the_photos_own_decode() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (own, hovered) in [("lc.color", VELVIA), (VELVIA, "lc.color")] {
        let (src, lib) = (temp_dir("hover-src"), temp_dir("hover-lib"));
        write_png(&src.join("xt4.png"), 3);
        let mut s = session();
        s.open_library(&lib, false).unwrap();
        let (plain_reads, look_reads) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let counter = plain_reads.clone();
        s.media.file_loader = Some(Arc::new(move |_: &str, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(x_t4_raw_plain())
        }));
        let counter = look_reads.clone();
        s.media.look_loader = Some(Arc::new(move |_: &str, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(x_t4_raw())
        }));
        s.execute("library.import", &json!({"paths": [src.join("xt4.png").to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        s.execute("develop.profile", &json!({"id": own})).unwrap();
        forget(&mut s, id);
        s.render_now(id, 96, 64).unwrap();
        let reads = || (plain_reads.load(Ordering::SeqCst), look_reads.load(Ordering::SeqCst));
        let first = reads();
        assert_eq!(first.0 + first.1, 1, "{own}: the photo's own decode, once");

        let mut settings = (*s.catalog.photo(id).unwrap().develop).clone();
        settings.profile.id = hovered.into();
        // (and the Before side, which develops with settings of its own)
        let jobs = [
            s.preview_job(id, 96, 64, true, &settings).unwrap(),
            s.variant_job(id, &settings, 64).unwrap(),
            s.render_job(id, 96, 64, true, true).unwrap(),
        ];
        for job in jobs {
            let r = job.run();
            assert!(r.rendered.is_ok());
            s.accept(&r);
        }
        s.media.rendered.clear();
        s.render_now(id, 96, 64).unwrap();
        assert_eq!(reads(), first, "{own}: previewing {hovered} didn't decode the raw again");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

fn proxy_path(s: &Session, id: PhotoId) -> PathBuf {
    crate::smart::file_path(s.media.smart_dir.as_deref().unwrap(), s.catalog.photo(id).unwrap())
}

/// Forget everything decoded and rendered, so the next render reads the photo again.
fn forget(s: &mut Session, id: PhotoId) {
    s.media.rendered.clear();
    s.media.clear_sources();
    s.media.forget(id);
}

fn png_export() -> ExportOptions {
    ExportOptions { format: ExportFormat::Png, ..Default::default() }
}

/// With the original offline, a photo with a look is shown and exported with it, from its smart preview.
#[test]
fn a_look_renders_and_exports_from_a_smart_preview() {
    let (mut s, id, src, lib) = library_with_a_look("offline");
    forget(&mut s, id);
    let online = s.render_now(id, 96, 64).unwrap().image;
    let exported = |s: &mut Session| {
        let e = export_photo(s, id, &png_export(), 1).unwrap();
        let img = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap().image;
        Rgba8 {
            width: img.width,
            height: img.height,
            data: img.data.iter().map(|p| [p[0], p[1], p[2], 1.0].map(|v| (v * 255.0).round() as u8)).collect(),
        }
    };
    let online_export = exported(&mut s);
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    let starting = s.render_now(id, 96, 64).unwrap().image;
    s.execute("edit.undo", &json!({})).unwrap();

    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    forget(&mut s, id);
    let offline = s.render_now(id, 96, 64).unwrap().image;
    let (near, far) = (mean_difference(&online, &offline), mean_difference(&online, &starting));
    assert!(near < 2.0 && far > 5.0 * near, "from the smart preview {near} levels away, the starting look {far}");
    assert_eq!(s.missing_look(id), None);
    let near = mean_difference(&online_export, &exported(&mut s));
    assert!(near < 2.0, "exported from the smart preview {near} levels away");
    let _ = std::fs::remove_dir_all(src.with_extension("offline"));
    let _ = std::fs::remove_dir_all(&lib);
}

/// Take the photo's original away and leave it a smart preview made before they kept the camera's colour.
fn leave_an_older_smart_preview(s: &mut Session, id: PhotoId, src: &Path) {
    let (plain, info) = x_t4_raw_plain();
    let path = proxy_path(s, id);
    std::fs::write(&path, crate::smart::encode(&plain, Some(&SourceInfo { camera_rgb: None, ..info })).unwrap()).unwrap();
    std::fs::rename(src, src.with_extension("offline")).unwrap();
    forget(s, id);
}

/// Build Previews doesn't keep such a photo without its look as its preview, and counts it as failed. Once the original
/// is back, the photo is built.
#[test]
fn a_preview_build_never_keeps_a_photo_without_its_look() {
    use crate::cmd::previews::{already_built, jobs_for};
    let (mut s, id, src, lib) = library_with_a_look("build");
    leave_an_older_smart_preview(&mut s, id, &src);
    let build = |s: &mut Session, force: bool| {
        let r = s.execute("library.buildPreviews", &json!({"ids": [id.0], "edge": 256, "wait": true, "force": force})).unwrap();
        r["failed"].as_u64().unwrap()
    };
    for force in [false, true] {
        assert_eq!(build(&mut s, force), 1, "force: {force}");
        for job in jobs_for(&mut s, id, Some(256)) {
            assert!(job.view_reads().chain(job.cache_reads()).all(|(cache, key)| cache.get(key).is_none()), "force: {force}");
        }
    }
    std::fs::rename(src.with_extension("offline"), &src).unwrap();
    forget(&mut s, id);
    assert_eq!(build(&mut s, false), 0);
    assert!(already_built(&jobs_for(&mut s, id, Some(256))));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A smart preview made before they kept the camera's colour can't render a look. The photo is shown with its starting
/// look and says so, that render is not kept as the photo's, and an export fails instead of coming out without the look.
/// Another profile exports as usual.
#[test]
fn an_older_smart_preview_never_drops_a_look_silently() {
    let (mut s, id, src, lib) = library_with_a_look("older");
    leave_an_older_smart_preview(&mut s, id, &src);

    assert!(s.render_now(id, 96, 64).is_ok(), "the photo still shows");
    let why = s.missing_look(id).expect("and says what is missing").to_string();
    assert!(why.contains("Vivid") && why.contains("offline"), "{why}");
    assert_eq!(s.execute("profiles.menu", &json!({})).unwrap()["notice"], json!(why));
    let thumb = s.thumb_job(id, 128).unwrap();
    let (kept, key) = thumb.cache.clone().expect("thumbnails are kept");
    assert!(thumb.run().rendered.is_ok());
    assert!(kept.get(key).is_none(), "a thumbnail without the look isn't kept as the photo's");

    let e = export_photo(&mut s, id, &png_export(), 1).map(|_| ()).unwrap_err();
    assert!(e.contains(&why), "{e}");
    s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
    assert_eq!(s.missing_look(id), None);
    assert!(export_photo(&mut s, id, &png_export(), 1).is_ok(), "another profile exports");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.render_now(id, 96, 64).is_ok() && s.missing_look(id).is_some());
    // the original is back: the look renders from it, not from the preview still in memory
    std::fs::rename(src.with_extension("offline"), &src).unwrap();
    assert!(s.render_now(id, 96, 64).is_ok());
    assert_eq!(s.missing_look(id), None);
    assert!(export_photo(&mut s, id, &png_export(), 1).is_ok());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A smart preview holds the plain decode whatever the photo's profile was when it was built, so every profile and
/// every copy of the photo renders from it alike.
#[test]
fn a_smart_preview_of_a_photo_with_a_look_holds_the_plain_decode() {
    let ((for_look, look_info), (plain, plain_info)) = (x_t4_raw(), x_t4_raw_plain());
    let a = crate::smart::encode(&for_look, Some(&look_info)).unwrap();
    let b = crate::smart::encode(&plain, Some(&plain_info)).unwrap();
    assert!(a == b, "the same file");
    let (_, _, info) = crate::smart::decode(&a).unwrap();
    assert_eq!(info.unwrap().camera_rgb, plain_info.camera_rgb);
    // a table cut short is not used
    let mut broken = (*plain_info.camera_rgb.clone().unwrap()).clone();
    let mut table = (*broken.hue_sat.clone().unwrap()).clone();
    table.data.pop();
    broken.hue_sat = Some(Arc::new(table));
    let bytes = crate::smart::encode(&plain, Some(&SourceInfo { camera_rgb: Some(Arc::new(broken)), ..plain_info })).unwrap();
    assert_eq!(crate::smart::decode(&bytes).unwrap().2.unwrap().camera_rgb, None);
}
