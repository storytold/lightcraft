//! AI Defringe through the session: installing a model, the switch, the background correction and exports
//! (docs/ai-defringe.md). The model is a synthetic network that asks for the same change everywhere.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;
use crate::aidefringe::{CONTRACT, MANIFEST, PhotoState};
use crate::export::{ExportOptions, export_photo, prepare_export};
use crate::tests_xmp::{synthetic_dng_of, temp_dir};

/// A raw whose left part is bright, with a 4 px magenta stripe on its edge, then mid grey.
fn stripe_dng(w: usize, h: usize) -> Vec<u8> {
    let data: Vec<u16> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let green = (x + y) % 2 == 1;
            match x {
                0..96 => 3600,
                96..100 if green => 500,
                96..100 => 3400,
                _ => 1100,
            }
        })
        .collect();
    synthetic_dng_of(w, h, "RGGB", data, None, Default::default())
}

/// A synthetic defringe model and its manifest in a folder of their own → the model file.
fn model_files(dir: &Path, out: [f32; 3]) -> PathBuf {
    let src = dir.join("model-src");
    std::fs::create_dir_all(&src).unwrap();
    let bytes = lightcraft_denoise::synthetic::defringe_onnx(out);
    let sha = lightcraft_denoise_core::hash::sha256_hex(&bytes);
    std::fs::write(src.join("defringe.onnx"), &bytes).unwrap();
    let m = json!({"id": "push", "name": "Push toward green-yellow", "version": "1", "licence": "MIT", "file": "defringe.onnx", "sha256": sha, "contract": CONTRACT, "notice": "a test network"});
    std::fs::write(src.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
    src.join("defringe.onnx")
}

struct Setup {
    dir: PathBuf,
    s: Session,
}

fn setup(tag: &str) -> Setup {
    setup_with_dng(tag, stripe_dng(320, 288))
}

/// [`setup`] with the raw file `dng`.
fn setup_with_dng(tag: &str, dng: Vec<u8>) -> Setup {
    let dir = temp_dir(tag);
    let originals = dir.join("originals");
    std::fs::create_dir_all(&originals).unwrap();
    std::fs::write(originals.join("stripe.dng"), dng).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    s.execute("library.import", &json!({"paths": [originals.join("stripe.dng").to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.set_aidefringe_models_dir(Some(dir.join("defringe-models")));
    Setup { dir, s }
}

fn photo(s: &Session) -> lightcraft_catalog::PhotoId {
    s.catalog.photos().next().unwrap().id
}

/// Writes a `w × h` smart preview for photo `id` into the session's smart-preview folder.
fn write_smart_preview(s: &Session, id: lightcraft_catalog::PhotoId, w: usize, h: usize) {
    let p = s.catalog.photo(id).unwrap().clone();
    let dir = s.media.smart_dir.clone().expect("smart previews folder");
    let path = crate::smart::PreviewPath::new(&dir, &p);
    let write = path.write_path().to_path_buf();
    std::fs::create_dir_all(write.parent().unwrap()).unwrap();
    let info = crate::media::source_info(&p);
    // a bright edge with a magenta fringe, so the defringe model changes pixels in the proxy
    let image = lightcraft_raster::Rgb32f::from_fn(w, h, |x, _| {
        let edge = (x * 96 / 320).max(1);
        if x < edge {
            [0.6, 0.6, 0.6]
        } else if x < edge + 3 {
            [0.45, 0.08, 0.60]
        } else {
            [0.18, 0.18, 0.18]
        }
    });
    std::fs::write(write, crate::smart::encode(&image, Some(&info)).unwrap()).unwrap();
}

/// The original file path of photo `id`.
fn original_path(s: &Session, id: lightcraft_catalog::PhotoId) -> PathBuf {
    if let lightcraft_catalog::Source::File { path } = &s.catalog.photo(id).unwrap().source {
        PathBuf::from(path)
    } else {
        panic!("a test photo should be backed by a file");
    }
}

/// Install the model at `path` as the app does: inspect it, then install what was inspected, acknowledged.
fn install_path(s: &mut Session, path: &Path) -> crate::Result<Value> {
    let model = s.execute("aiDefringe.models.inspect", &json!({"path": path.to_string_lossy()}))?;
    s.execute("aiDefringe.models.install", &json!({"path": path.to_string_lossy(), "model": model, "acknowledged": true}))
}

fn install_with(x: &mut Setup, out: [f32; 3]) -> Value {
    let path = model_files(&x.dir, out);
    install_path(&mut x.s, &path).unwrap()
}

fn install(x: &mut Setup) -> Value {
    install_with(x, [-3.0, 3.0, 10.0])
}

#[test]
fn a_model_is_installed_only_when_acknowledged_and_intact() {
    let mut x = setup("adf-install");
    let path = model_files(&x.dir, [-3.0, 3.0, 10.0]);
    let inspected = x.s.execute("aiDefringe.models.inspect", &json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(inspected["notice"], "a test network");
    assert!(x.s.execute("aiDefringe.models.install", &json!({"path": path.to_string_lossy(), "model": inspected})).is_err(), "not acknowledged");
    assert!(x.s.execute("aiDefringe.models.install", &json!({"path": path.to_string_lossy(), "acknowledged": true})).is_err(), "nothing accepted");
    // the manifest changed after the user accepted it: its licence was not the one shown
    let manifest = path.with_file_name(MANIFEST);
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("\"MIT\"", "\"Non-commercial\"")).unwrap();
    let r = x.s.execute("aiDefringe.models.install", &json!({"path": path.to_string_lossy(), "model": inspected, "acknowledged": true}));
    assert!(r.unwrap_err().to_string().contains("changed after you accepted it"));
    std::fs::write(&manifest, text).unwrap();
    // a file that isn't the one its manifest names
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"something else").unwrap();
    assert!(install_path(&mut x.s, &path).is_err());
    std::fs::write(&path, good).unwrap();
    assert_eq!(x.s.execute("aiDefringe.status", &json!({})).unwrap()["model"], Value::Null);
    let r = install(&mut x);
    assert_eq!(r["model"]["id"], "push");
    assert_eq!(x.s.execute("aiDefringe.status", &json!({})).unwrap()["model"]["name"], "Push toward green-yellow");
    assert_eq!(x.s.execute("aiDefringe.models.remove", &json!({})).unwrap()["removed"], true);
    assert_eq!(x.s.execute("aiDefringe.status", &json!({})).unwrap()["model"], Value::Null);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn the_switch_needs_a_model_and_the_correction_is_made_in_the_background() {
    let mut x = setup("adf-switch");
    let id = photo(&x.s);
    assert!(x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).is_err(), "no model yet");
    install(&mut x);
    let r = x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    assert_eq!((r["enabled"].as_bool(), r["amount"].as_f64()), (Some(true), Some(100.0)));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        x.s.execute("aiDefringe.pump", &json!({})).unwrap();
        match x.s.aidefringe_state(id) {
            PhotoState::Ready { changed } => {
                assert!(changed > 0);
                break;
            }
            PhotoState::Failed { error } => panic!("{error}"),
            _ => {}
        }
        assert!(std::time::Instant::now() < deadline, "the correction never came");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_dir(x.dir.join("library").join("ai-defringe")).unwrap().flatten().count(), 1);
    // switched off and on again: the Amount is kept and the correction is still there
    x.s.execute("aiDefringe.toggle", &json!({"enabled": false})).unwrap();
    assert_eq!(x.s.aidefringe_state(id), PhotoState::Off);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    assert!(matches!(x.s.aidefringe_state(id), PhotoState::Ready { .. }));
    // a new session finds it on disk
    let Setup { dir, s } = x;
    drop(s);
    let mut s2 = Session::new().with_fs();
    s2.open_library(dir.join("library"), false).unwrap();
    s2.set_aidefringe_models_dir(Some(dir.join("defringe-models")));
    assert!(matches!(s2.aidefringe_state(id), PhotoState::Ready { .. }));
    assert_eq!(s2.execute("aiDefringe.clear", &json!({})).unwrap()["deleted"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The corrected picture is made per render and only weakly memoised: the view's stage cache has to keep it, or every
/// render re-corrects into a new picture and misses the stages.
#[test]
fn a_defringed_views_stages_outlive_each_render() {
    let mut x = setup("adf-stages");
    let id = photo(&x.s);
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        x.s.execute("aiDefringe.pump", &json!({})).unwrap();
        match x.s.aidefringe_state(id) {
            PhotoState::Ready { .. } => break,
            PhotoState::Failed { error } => panic!("{error}"),
            _ => {}
        }
        assert!(std::time::Instant::now() < deadline, "the correction never came");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let stages = std::sync::Arc::new(lightcraft_pipeline::StageCache::default());
    for _ in 0..2 {
        let job = x.s.render_job(id, 256, 256, false, true).unwrap().with_stages(stages.clone());
        assert!(job.run().rendered.is_ok());
        assert!(
            stages.bytes() + crate::gpu::stage_bytes(&stages) > 0,
            "the corrected picture's stages died with the render, so the next one re-corrects and misses them"
        );
    }
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// Review of #4545: a correction is made for the lens database's profile pinned to the photo. When that profile is
/// refreshed (same file, same model), the correction made before is not used again; switching back to the old
/// profile finds it again.
#[test]
fn a_refreshed_lens_profile_does_not_reuse_the_old_correction() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, LensSource};
    let mut x = setup("adf-lens");
    let id = photo(&x.s);
    install(&mut x);
    let lens = |k: f64| EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() }),
        source: LensSource::Database,
        ..Default::default()
    };
    x.s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.02))) }).unwrap();
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let ready = |s: &mut Session| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            s.execute("aiDefringe.pump", &json!({})).unwrap();
            match s.aidefringe_state(id) {
                PhotoState::Ready { .. } => break,
                PhotoState::Failed { error } => panic!("{error}"),
                _ => {}
            }
            assert!(std::time::Instant::now() < deadline, "the correction never came");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    ready(&mut x.s);
    // the database refreshes the profile: same bytes, same model, but the old correction no longer fits
    x.s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(0.03))) }).unwrap();
    assert!(!matches!(x.s.aidefringe_state(id), PhotoState::Ready { .. }), "the correction for the old profile isn't reused");
    ready(&mut x.s);
    assert_eq!(std::fs::read_dir(x.dir.join("library").join("ai-defringe")).unwrap().flatten().count(), 2, "one per profile");
    // the old profile back: its correction is found again
    x.s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.02))) }).unwrap();
    assert!(matches!(x.s.aidefringe_state(id), PhotoState::Ready { .. }));
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn switching_off_and_quickly_on_again_does_not_count_as_cancelling() {
    let mut x = setup("adf-offon");
    let id = photo(&x.s);
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    x.s.execute("aiDefringe.pump", &json!({})).unwrap();
    // off: the pump stops the job; on again before it has returned
    x.s.execute("aiDefringe.toggle", &json!({"enabled": false})).unwrap();
    x.s.execute("aiDefringe.pump", &json!({})).unwrap();
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        x.s.execute("aiDefringe.pump", &json!({})).unwrap();
        match x.s.aidefringe_state(id) {
            PhotoState::Ready { .. } => break,
            PhotoState::Failed { error } => panic!("{error}"),
            _ => {}
        }
        // taken for the user's cancel, it would wait for ever
        assert!(std::time::Instant::now() < deadline, "the correction never came");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn an_export_makes_the_correction_when_it_is_missing_and_never_comes_out_without_it() {
    let mut x = setup("adf-export");
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 320, "height": 320}));
    let decode = |bytes: &[u8]| lightcraft_codecs::decode(bytes, lightcraft_codecs::DecodeOptions::fit(320, 320)).unwrap().to_working();
    let plain = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    // no pump: the export makes the correction itself
    let fixed = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert_eq!((plain.width, plain.height), (fixed.width, fixed.height));
    let differs: Vec<usize> = (0..plain.data.len())
        // more than one 8-bit step: a step of rounding may flip anywhere
        .filter(|&i| plain.data[i].iter().zip(&fixed.data[i]).any(|(a, b)| (a - b).abs() > 1.5 / 255.0))
        .map(|i| i % plain.width)
        .collect();
    assert!(!differs.is_empty(), "the export has no correction");
    let edge = plain.width * 96 / 320;
    assert!(
        differs.iter().all(|&x| x.abs_diff(edge) < 12),
        "pixels away from the stripe changed: {:?}",
        differs.iter().filter(|&&x| x.abs_diff(edge) >= 12).take(20).collect::<Vec<_>>()
    );
    assert_eq!(std::fs::read_dir(x.dir.join("library").join("ai-defringe")).unwrap().flatten().count(), 1);
    // without a model it fails rather than export without the correction
    x.s.execute("aiDefringe.models.remove", &json!({})).unwrap();
    assert!(export_photo(&mut x.s, id, &o, 1).is_err());
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn an_export_reserves_ai_defringe_make_and_ready_work() {
    let mut x = setup("adf-export-weight");
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 320, "height": 320}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let making = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(making > baseline, "making the correction reserves the full-size decode and model tiles");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        x.s.execute("aiDefringe.pump", &json!({})).unwrap();
        match x.s.aidefringe_state(id) {
            PhotoState::Ready { .. } => break,
            PhotoState::Failed { error } => panic!("{error}"),
            _ => {}
        }
        assert!(std::time::Instant::now() < deadline, "the correction never came");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let ready = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(ready > baseline, "a ready correction reserves its corrected copy");
    assert!(ready < making, "a ready correction reserves less than making it");
    assert_eq!(ready - baseline, 320 * 288 * 12, "the full-size correction grid matches the export source: only the 12 B/px clone is charged");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// An offline original loads its smart preview: AI Defringe Make sizes from the proxy grid, and
/// the correction made from it matches the proxy export source so Ready charges only the clone.
#[test]
fn ai_defringe_export_weights_an_offline_smart_preview_by_its_own_size() {
    let mut x = setup_with_dng("adf-smart-offline", stripe_dng(1200, 960));
    let id = photo(&x.s);
    let original = original_path(&x.s, id);
    write_smart_preview(&x.s, id, 300, 240);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 600, "height": 480}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let online_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    std::fs::remove_file(&original).unwrap();
    let p = x.s.catalog.photo(id).unwrap().clone();
    let source = x.s.media.source_ref_uncached(&p, crate::media::SourceLevel::Full);
    assert!(matches!(source, crate::media::SourceRef::Smart { .. }), "the deleted original uses the smart-preview route");
    assert_eq!(source.expected_dimensions((1200, 960), p.file_size), Some((300, 240)), "the proxy header gives its dimensions");
    let offline_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert!(offline_make < online_make, "an offline smart preview's make charge follows the proxy grid, not the photo size");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the offline proxy export makes the correction and renders");
    let ready = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert_eq!(ready, 300 * 240 * 12, "a proxy-grid correction matches the proxy source: only the 12 B/px clone is charged");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// An original that exists but cannot be decoded falls back to its smart preview: Make uses the
/// proxy grid and Ready matches it, so an unreadable original does not charge the full-size work.
#[test]
fn ai_defringe_export_weights_an_unreadable_original_fallback_by_its_proxy_size() {
    let mut x = setup_with_dng("adf-smart-fallback", stripe_dng(1200, 960));
    let id = photo(&x.s);
    let original = original_path(&x.s, id);
    write_smart_preview(&x.s, id, 300, 240);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 600, "height": 480}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let online_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    std::fs::write(&original, b"not an image or raw file").unwrap();
    let fallback_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert!(fallback_make < online_make, "an unreadable original's fallback make follows the proxy grid");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the fallback export makes the correction and renders from the proxy");
    let ready = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert_eq!(ready, 300 * 240 * 12, "a correction made from the fallback proxy matches the proxy source");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// An original whose header is valid but whose body is truncated fails the loader and falls back
/// to its smart preview: Make and Ready use the proxy size, not the full photo dimensions.
#[test]
fn ai_defringe_export_weights_a_truncated_original_body_by_its_proxy_size() {
    let mut x = setup_with_dng("adf-smart-truncated", stripe_dng(1200, 960));
    let id = photo(&x.s);
    let original = original_path(&x.s, id);
    write_smart_preview(&x.s, id, 300, 240);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 600, "height": 480}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let online_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    let bytes = std::fs::read(&original).unwrap();
    std::fs::write(&original, &bytes[..bytes.len() * 3 / 4]).unwrap();
    let fallback_make = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert!(fallback_make < online_make, "a truncated recognized original falls back to the proxy grid");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the fallback export makes the correction and renders from the proxy");
    let ready = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test() - baseline;
    assert_eq!(ready, 300 * 240 * 12, "a correction made from the truncated original's proxy matches the proxy source");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// An online original with a smart preview built beside it is not decoded during export
/// preparation: the source dimensions check reads only metadata and a short header prefix.
#[test]
fn online_defringe_preparation_does_not_decode_the_original() {
    let mut x = setup_with_dng("adf-no-prep-decode", stripe_dng(1200, 960));
    let id = photo(&x.s);
    write_smart_preview(&x.s, id, 300, 240);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 600, "height": 480}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install(&mut x);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let decode_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = decode_calls.clone();
    x.s.media.file_loader = Some(std::sync::Arc::new(move |_, _, _| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err("the decoder ran during export preparation".into())
    }));
    let prepared = prepare_export(&mut x.s, id, &o, 1).unwrap();
    assert_eq!(decode_calls.load(std::sync::atomic::Ordering::Relaxed), 0, "preparation must not decode the original raw");
    assert!(prepared.weight_for_test() > baseline, "the missing correction's make work is still reserved");
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A ready correction whose model changed no pixel returns the source unchanged when applied, so
/// it adds no corrected copy or gain workspace to the export weight and hard RAM check.
#[test]
fn an_empty_ready_correction_adds_no_export_weight() {
    let mut x = setup("adf-empty-weight");
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 320, "height": 320}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    install_with(&mut x, [0.0, 0.0, 0.0]);
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        x.s.execute("aiDefringe.pump", &json!({})).unwrap();
        match x.s.aidefringe_state(id) {
            PhotoState::Ready { changed } => {
                assert_eq!(changed, 0, "the no-op model changes no pixel");
                break;
            }
            PhotoState::Failed { error } => panic!("{error}"),
            _ => {}
        }
        assert!(std::time::Instant::now() < deadline, "the correction never came");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let ready = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(ready, baseline, "an empty ready correction reserves no corrected copy");
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn any_defringe_shaped_onnx_installs_without_a_manifest_and_anything_else_is_refused() {
    let mut x = setup("adf-bare");
    let bare = x.dir.join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    // a denoiser (the wrong shape) is refused when it is run, and nothing is installed
    let wrong = bare.join("smoothing.onnx");
    std::fs::write(&wrong, lightcraft_denoise::synthetic::smoothing_onnx()).unwrap();
    assert!(install_path(&mut x.s, &wrong).is_err());
    assert_eq!(x.s.execute("aiDefringe.status", &json!({})).unwrap()["model"], Value::Null);
    // a defringe network on its own: named after its file, its licence unknown
    let path = bare.join("My Defringe v2.onnx");
    std::fs::write(&path, lightcraft_denoise::synthetic::defringe_onnx([-3.0, 3.0, 10.0])).unwrap();
    let m = x.s.execute("aiDefringe.models.inspect", &json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!((m["name"].as_str(), m["licence"].as_str()), (Some("My Defringe v2"), Some("Not stated")));
    assert!(m["notice"].as_str().unwrap().contains("doesn't know who made it"));
    install_path(&mut x.s, &path).unwrap();
    assert_eq!(x.s.execute("aiDefringe.status", &json!({})).unwrap()["model"]["id"], "My-Defringe-v2");
    x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    assert!(x.s.execute("aiDefringe.make", &json!({})).unwrap()["changed"].as_u64().unwrap() > 0);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn the_models_folder_keeps_the_users_own_files() {
    let mut x = setup("adf-own-files");
    // the user pointed the models folder at one that holds their own files
    let models = x.dir.join("defringe-models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("mine.onnx"), b"the user's").unwrap();
    // with the names an install used to use for its work beside its own folder
    for name in [".installed-previous", &format!(".installing-{}", std::process::id())] {
        std::fs::create_dir_all(models.join(name)).unwrap();
        std::fs::write(models.join(name).join("keep"), b"the user's").unwrap();
    }
    install(&mut x);
    install(&mut x);
    assert_eq!(std::fs::read(models.join("mine.onnx")).unwrap(), b"the user's", "installing twice");
    for name in [".installed-previous", &format!(".installing-{}", std::process::id())] {
        assert_eq!(std::fs::read(models.join(name).join("keep")).unwrap(), b"the user's", "{name}");
    }
    let mut names: Vec<String> = std::fs::read_dir(&models).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, [".installed-previous".to_string(), format!(".installing-{}", std::process::id()), "installed".into(), "mine.onnx".into()]);
    x.s.execute("aiDefringe.models.remove", &json!({})).unwrap();
    assert_eq!(std::fs::read(models.join("mine.onnx")).unwrap(), b"the user's", "removing");
    assert_eq!(x.s.execute("aiDefringe.models.remove", &json!({})).unwrap()["removed"], false);
    assert!(models.join("mine.onnx").exists());
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn the_switch_starts_at_100_even_after_switching_off_an_untouched_photo_and_stays_out_of_auto_sync() {
    let mut x = setup("adf-switch-default");
    let originals = x.dir.join("originals");
    std::fs::write(originals.join("second.dng"), stripe_dng(336, 288)).unwrap();
    x.s.execute("library.import", &json!({"paths": [originals.join("second.dng").to_string_lossy()]})).unwrap();
    install(&mut x);
    let ids: Vec<_> = x.s.catalog.photos().map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    x.s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    let r = x.s.execute("aiDefringe.toggle", &json!({"enabled": false})).unwrap();
    assert_eq!(r["enabled"], false);
    assert_eq!(x.s.develop_of(a).unwrap().optics.ai_defringe_on, None, "nothing to switch off");
    let r = x.s.execute("aiDefringe.toggle", &json!({"enabled": true})).unwrap();
    assert_eq!(r["amount"], 100.0);
    // Auto Sync with both selected: an AI Defringe change stays on the photo it was made on
    x.s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    x.s.auto_sync = true;
    x.s.execute("develop.set", &json!({"values": {"optics.aiDefringe": 40.0, "optics.vignetting": 10.0}})).unwrap();
    let (da, db) = (x.s.develop_of(a).unwrap(), x.s.develop_of(b).unwrap());
    assert_eq!((da.optics.ai_defringe, da.optics.vignetting), (40.0, 10.0));
    assert_eq!(db.optics.vignetting, 10.0, "the rest of the edit syncs");
    assert_eq!((db.optics.ai_defringe, db.optics.ai_defringe_on), (0.0, None), "AI Defringe does not");
    let _ = std::fs::remove_dir_all(&x.dir);
}
