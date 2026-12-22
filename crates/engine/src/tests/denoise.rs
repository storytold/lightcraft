//! AI denoise through the engine: installing a model, making a photo's denoised picture in the background and for an
//! export, the Amount slider mixing it in, and the cache. A tiny stand-in model (it halves every sample) takes the
//! place of a real one, which is enough to see what the machinery does with its answer; how well real models denoise is
//! measured separately (`crates/denoise/tests/it/real_model.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lightcraft_denoise::manifest::{DenoiserManifest, Domain, Gain};
use lightcraft_denoise::run::TileRunner;
use serde_json::{Value, json};
use web_time::Duration;

use crate::Session;
use crate::denoise::{Loader, Model, PhotoState, RunOn};
use crate::export::{ExportOptions, export_photo, prepare_export};
use crate::tests_xmp::{synthetic_dng_of, synthetic_dng_with_cfa, temp_dir};

/// A model that makes every output pixel half of its cell's colour: a picture that is plainly not the plain one.
struct Dim {
    runs: Arc<AtomicUsize>,
}

impl TileRunner for Dim {
    fn run(&self, input: &[f32]) -> Result<Vec<f32>, lightcraft_denoise::Error> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let t = ((input.len() / 4) as f64).sqrt() as usize;
        let side = 2 * t;
        let mut out = vec![0f32; 3 * side * side];
        for y in 0..side {
            for x in 0..side {
                let i = (y / 2) * t + x / 2;
                let (r, g, b) = (input[i], (input[t * t + i] + input[2 * t * t + i]) / 2.0, input[3 * t * t + i]);
                out[y * side + x] = r * 0.5;
                out[side * side + y * side + x] = g * 0.5;
                out[2 * side * side + y * side + x] = b * 0.5;
            }
        }
        Ok(out)
    }
}

impl Model for Dim {
    fn runner(&self, _: RunOn, threads: usize) -> (&dyn TileRunner, usize) {
        (self, threads)
    }

    fn self_test(&self, _: RunOn) -> Result<Value, String> {
        Ok(json!({"ok": true}))
    }
}

fn dim_loader(runs: &Arc<AtomicUsize>) -> Loader {
    let runs = runs.clone();
    Arc::new(move |_, _| Ok(Arc::new(Dim { runs: runs.clone() }) as Arc<dyn Model>))
}

pub(crate) fn manifest(id: &str) -> DenoiserManifest {
    DenoiserManifest {
        id: id.into(),
        name: "Stand-in".into(),
        version: "1".into(),
        licence: Default::default(),
        source: None,
        sha256: None,
        size_bytes: None,
        provenance: "made up for a test".into(),
        domain: Domain::BayerToRgb,
        tile: 64,
        overlap: 16,
        gain: Gain::None,
    }
}

/// The model's `.onnx` (not a real one: the stand-in loader never reads it) with its manifest beside it.
fn model_files(dir: &Path, id: &str) -> PathBuf {
    let src = dir.join(format!("src-{id}"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("denoise-model.json"), serde_json::to_vec(&manifest(id)).unwrap()).unwrap();
    std::fs::write(src.join("model.onnx"), format!("not an onnx file, only a stand-in for {id}")).unwrap();
    src.join("model.onnx")
}

#[test]
fn model_installation_keeps_the_frame_pump_responsive_and_reuses_the_loaded_model() {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    // How long either side waits for the other: an upper bound only (a passing run takes milliseconds), long
    // enough for the install thread to be scheduled on a machine running every test binary at once (#4502)
    const WAIT: Duration = Duration::from_secs(30);
    let mut x = setup("background-install", false);
    let path = model_files(&x.dir, "stand-in");
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let runs = x.runs.clone();
    let loads = Arc::new(AtomicUsize::new(0));
    let worker_loads = loads.clone();
    x.s.denoise.loader = Arc::new(move |_, _| {
        worker_loads.fetch_add(1, Ordering::Relaxed);
        entered_tx.send(()).map_err(|e| e.to_string())?;
        release_rx.lock().unwrap().recv_timeout(WAIT).map_err(|e| e.to_string())?;
        Ok(Arc::new(Dim { runs: runs.clone() }))
    });
    let info = x.s.execute("denoise.models.inspect", &json!({"path": path})).unwrap();
    assert_eq!(info["model"]["id"], "stand-in");
    assert_eq!(loads.load(Ordering::Relaxed), 0, "showing terms never executes the model");
    let r = x.s.execute("denoise.models.install", &json!({"path": path, "acknowledged": true, "background": true})).unwrap();
    assert_eq!(r["started"], "local-install");
    entered_rx.recv_timeout(WAIT).unwrap();
    // The loader is blocked: the frame pump must still return, reporting installation in progress.
    let state = x.s.execute("denoise.models.downloads", &json!({})).unwrap();
    assert_eq!(state["downloads"][0]["state"], "installing");
    // the built-in denoiser is in use meanwhile
    assert_eq!(x.s.execute("denoise.status", &json!({})).unwrap()["model"]["id"], "builtin");
    assert!(x.s.execute("denoise.models.install", &json!({"path": path, "acknowledged": true, "background": true})).is_err());
    release_tx.send(()).unwrap();
    let deadline = std::time::Instant::now() + WAIT;
    while std::time::Instant::now() < deadline {
        let v = x.s.execute("denoise.models.downloads", &json!({})).unwrap();
        if v["downloads"][0]["state"] == "installed" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(x.s.execute("denoise.models.downloads", &json!({})).unwrap()["downloads"][0]["state"], "installed");
    let a = x.s.denoise.active.as_ref().unwrap();
    assert!(a.model.lock().unwrap().is_some(), "the worker's tested model is reused");
    assert_eq!(loads.load(Ordering::Relaxed), 1);
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

fn select_during_download_install(tag: &str, initial: Option<&str>, selection: Option<&str>, expected: &str) {
    use crate::model_download::State;

    let mut x = setup(tag, true);
    let select = |s: &mut Session, id: Option<&str>| {
        let reply = s.execute("denoise.models.select", &json!({"id": id})).unwrap();
        assert_eq!(reply["model"], json!(id));
    };
    select(&mut x.s, initial);
    let path = model_files(&x.dir, "downloaded");
    let approved = approved_download(&path, "downloaded");
    x.s.denoise.downloads.set_outcome("downloaded", State::Done { path, approved });
    let started = x.s.execute("denoise.models.downloads", &json!({})).unwrap();
    assert_eq!(started["downloads"][0]["state"], "installing");

    // Only the next pump can process the worker's result, so the selection changes first.
    select(&mut x.s, selection);
    let done = wait_for_download_install(&mut x.s);
    assert_eq!(done["state"], "installed", "{done}");
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["model"], expected);

    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

fn approved_download(path: &Path, id: &str) -> Arc<crate::model_download::ApprovedDownload> {
    let bytes = std::fs::read(path).unwrap();
    Arc::new(crate::model_download::approved_fixture(id, &bytes))
}

#[test]
fn the_download_worker_uses_the_approved_manifest_even_with_a_sidecar() {
    use crate::model_download::State;

    let mut x = setup("approved-download", false);
    let path = model_files(&x.dir, "local-import-only");
    let approved = approved_download(&path, "approved");
    let expected = approved.clone();
    let loader = x.s.denoise.loader.clone();
    x.s.denoise.loader = Arc::new(move |path, manifest| {
        assert_eq!(manifest, &expected.manifest);
        loader(path, manifest)
    });
    x.s.denoise.downloads.set_outcome("approved", State::Done { path, approved: approved.clone() });
    let done = wait_for_download_install(&mut x.s);
    assert_eq!(done["state"], "installed", "{done}");
    let result = x.s.execute("denoise.models.list", &json!({})).unwrap();
    let installed = result["models"].as_array().unwrap().iter().find(|row| row["installed"] == true).unwrap();
    assert_eq!(installed["id"], approved.manifest.id);
    assert_eq!(installed["licence"], json!(approved.manifest.licence));
    assert_eq!(installed["accepted"]["sha256"], approved.spec.sha256);
    assert!(!x.dir.join("denoise-models/local-import-only").exists());
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn the_download_worker_rejects_replaced_bytes_or_a_different_id_before_loading() {
    use crate::model_download::State;

    for (job_id, changed, expected) in [("approved", true, "SHA-256"), ("other-id", false, "model ID")] {
        let mut x = setup(job_id, true);
        let path = model_files(&x.dir, "local-import-only");
        let approved = approved_download(&path, "approved");
        if changed {
            let mut bytes = std::fs::read(&path).unwrap();
            bytes[0] ^= 1;
            std::fs::write(&path, bytes).unwrap();
        }
        let loads = Arc::new(AtomicUsize::new(0));
        let worker_loads = loads.clone();
        x.s.denoise.loader = Arc::new(move |_, _| {
            worker_loads.fetch_add(1, Ordering::Relaxed);
            Err("the worker loaded a rejected file".into())
        });
        x.s.denoise.downloads.set_outcome(job_id, State::Done { path, approved });
        let done = wait_for_download_install(&mut x.s);
        assert_eq!(done["state"], "failed", "{done}");
        assert!(done.to_string().contains(expected), "{done}");
        assert_eq!(loads.load(Ordering::Relaxed), 0);
        assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["model"], "stand-in");
        for id in ["approved", "local-import-only", "other-id"] {
            assert!(!x.dir.join("denoise-models").join(id).exists());
        }
        drop(x.s);
        let _ = std::fs::remove_dir_all(x.dir);
    }
}

fn wait_for_download_install(s: &mut Session) -> Value {
    let deadline = std::time::Instant::now() + denoise_ready_timeout();
    loop {
        let status = s.execute("denoise.models.downloads", &json!({})).unwrap();
        let download = &status["downloads"][0];
        match download["state"].as_str() {
            Some("installed" | "failed") => return download.clone(),
            Some("installing") if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => panic!("download did not finish installation: {status}"),
        }
    }
}

#[test]
fn download_activation_keeps_a_default_selected_during_installation() {
    select_during_download_install("select-during-download", None, Some("stand-in"), "stand-in");
}

#[test]
fn download_activation_chooses_the_download_when_the_default_is_cleared_during_installation() {
    select_during_download_install("clear-during-download", Some("stand-in"), None, "downloaded");
}

#[test]
fn failed_model_replacement_preserves_the_installed_model() {
    let mut x = setup("replacement", true);
    let installed = x.dir.join("denoise-models/stand-in/model.onnx");
    let original = std::fs::read(&installed).unwrap();
    let source = model_files(&x.dir, "stand-in");
    std::fs::write(&source, "a different broken model").unwrap();
    assert!(x.s.execute("denoise.models.install", &json!({"path": source, "acknowledged": true})).is_err());
    assert_eq!(std::fs::read(installed).unwrap(), original);
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["model"], "stand-in");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A Bayer DNG that is a smooth ramp, big enough for a 64-cell tile and a second one.
fn ramp_dng(w: usize, h: usize, cfa: &str) -> Vec<u8> {
    let data: Vec<u16> = (0..w * h).map(|i| 600 + ((i % w) * 30 + (i / w) * 35) as u16).collect();
    synthetic_dng_of(w, h, cfa, data, None, Default::default())
}

/// An X-Trans DNG: the plain renderer supports it, while AI Denoise only handles Bayer raws.
fn xtrans_dng(w: usize, h: usize) -> Vec<u8> {
    let data: Vec<u16> = (0..w * h).map(|i| 600 + ((i % w) * 30 + (i / w) * 35) as u16).collect();
    synthetic_dng_with_cfa(w, h, lightcraft_raw::Cfa::xtrans(), data, None, Default::default())
}

/// One-IFD Bayer DNG with the given compression and a 32×16 tile of filler bytes.
fn tiled_coding_dng(compression: u16, pattern: [u8; 4]) -> Vec<u8> {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut ifd = IfdBuilder::new();
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![32]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![16]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
    ifd.set(t::COMPRESSION, Value::Short(vec![compression]));
    ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    ifd.set(t::CFA_PATTERN_EP, Value::Byte(pattern.to_vec()));
    ifd.set_image(ImageData::Tiles { tile_width: 32, tile_height: 16, tiles: vec![vec![0x5au8; 400]] });
    TiffWriter::default().write(&[ifd]).unwrap()
}

/// A Bayer DNG whose active area is `w` × `h` while its default crop is `crop_w` × `crop_h`.
fn cropped_active_dng(w: usize, h: usize, crop_w: usize, crop_h: usize) -> Vec<u8> {
    use lightcraft_raw::*;
    let data: Vec<u16> = (0..w * h).map(|i| 600 + ((i % w) * 30 + (i / w) * 35) as u16).collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, crop_w, crop_h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [
                Some(lightcraft_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                Some(lightcraft_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
            ],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    write_dng(&raw, &DngWriteOptions::default()).unwrap()
}

/// Write a small smart preview for photo `id` into the session's smart-preview folder.
fn write_smart_preview(s: &Session, id: lightcraft_catalog::PhotoId, w: usize, h: usize) {
    let p = s.catalog.photo(id).unwrap().clone();
    let dir = s.media.smart_dir.clone().expect("smart previews folder");
    let path = crate::smart::PreviewPath::new(&dir, &p);
    let write = path.write_path().to_path_buf();
    std::fs::create_dir_all(write.parent().unwrap()).unwrap();
    let image = lightcraft_raster::Rgb32f::from_fn(w, h, |x, y| {
        let v = 0.2 + 0.4 * ((x + y) % 17) as f32 / 17.0;
        [v, v, v]
    });
    std::fs::write(write, crate::smart::encode(&image, Some(&crate::media::source_info(&p))).unwrap()).unwrap();
}

struct Setup {
    dir: PathBuf,
    s: Session,
    runs: Arc<AtomicUsize>,
}

/// A session with a library on disk holding one raw photo, and the stand-in model installed and chosen.
fn setup(tag: &str, with_model: bool) -> Setup {
    setup_with(tag, with_model, ramp_dng(192, 160, "RGGB"))
}

/// [`setup`] with the raw file `dng`.
fn setup_with(tag: &str, with_model: bool, dng: Vec<u8>) -> Setup {
    let dir = temp_dir(tag);
    let originals = dir.join("originals");
    std::fs::create_dir_all(&originals).unwrap();
    std::fs::write(originals.join("ramp.dng"), dng).unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    s.execute("library.import", &json!({"paths": [originals.join("ramp.dng").to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.set_denoise_models_dir(Some(dir.join("denoise-models")));
    s.denoise.loader = dim_loader(&runs);
    if with_model {
        let onnx = model_files(&dir, "stand-in");
        s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap();
    }
    Setup { dir, s, runs }
}

fn photo(s: &Session) -> lightcraft_catalog::PhotoId {
    s.catalog.photos().next().unwrap().id
}

/// Pump until `n` photos are ready (the job runs on its own thread).
fn denoise_ready_timeout_for_instrumentation(instrumented: bool) -> Duration {
    Duration::from_secs(if instrumented { 600 } else { 30 })
}

fn denoise_ready_timeout() -> Duration {
    denoise_ready_timeout_for_instrumentation(std::env::var_os("LLVM_PROFILE_FILE").is_some())
}

#[test]
fn denoise_pump_budget_only_expands_for_llvm_coverage_runs() {
    assert_eq!(denoise_ready_timeout_for_instrumentation(false), Duration::from_secs(30));
    assert_eq!(denoise_ready_timeout_for_instrumentation(true), Duration::from_secs(600));
}

fn pump_until_ready(s: &mut Session, n: u64) -> Value {
    let deadline = std::time::Instant::now() + denoise_ready_timeout();
    while std::time::Instant::now() < deadline {
        let r = s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
        if r["ready"].as_u64() >= Some(n) {
            return r;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("not ready: {}", s.execute("denoise.status", &json!({})).unwrap());
}

fn mean(img: &lightcraft_raster::Rgba8) -> f64 {
    let sum: u64 = img.data.iter().map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2])).sum();
    sum as f64 / (img.data.len() * 3) as f64
}

fn rendered_mean(s: &mut Session, id: lightcraft_catalog::PhotoId) -> f64 {
    mean(&s.render_now(id, 160, 160).unwrap().image)
}

fn set_amount(s: &mut Session, amount: f64) {
    s.execute("develop.set", &json!({"control": "enhance.denoise", "value": amount})).unwrap();
}

#[test]
fn capturing_the_legacy_model_leaves_unreadable_settings_intact() {
    let dir = temp_dir("denoise-invalid-settings");
    let path = dir.join("settings.json");
    let check_error = || {
        let error = crate::denoise::capture_legacy_pin(Some(&dir)).unwrap_err();
        assert!(error.contains(path.to_string_lossy().as_ref()), "{error}");
        assert!(error.contains("backup") && error.contains("rename") && error.contains("built-in denoiser"), "{error}");
    };
    for bytes in [b"{broken".to_vec(), b"{\"model\":7}".to_vec(), vec![b' '; 4097]] {
        std::fs::write(&path, &bytes).unwrap();
        check_error();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    // A directory in place of the file causes an I/O error even when the test runs as root.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    check_error();
    assert!(path.is_dir());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn before_and_hover_render_their_own_denoiser_without_replacing_the_live_source() {
    let mut x = setup("denoise-before", true);
    let id = photo(&x.s);
    x.s.execute("denoise.settings", &json!({"runOn": "cpu"})).unwrap();
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    let original = x.s.render_now(id, 160, 160).unwrap().image;
    let saved = x.s.develop_of(id).unwrap();
    x.s.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();

    x.s.execute("denoise.photo.model", &json!({"model": "builtin"})).unwrap();
    x.s.execute("denoise.clear", &json!({})).unwrap();
    pump_until_ready(&mut x.s, 1);
    let current = x.s.render_now(id, 160, 160).unwrap().image;
    assert_ne!(original.data, current.data);
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    let missing_variant = x.s.variant_job(id, &saved, 160).unwrap();
    let missing_key = missing_variant.key;
    assert_ne!(missing_variant.run().rendered.unwrap().image.data, original.data);
    x.s.execute("denoise.settings", &json!({"auto": true})).unwrap();
    let runs = x.runs.load(Ordering::Relaxed);
    let before = x.s.render_job(id, 160, 160, true, true).unwrap().run();
    assert!(x.runs.load(Ordering::Relaxed) > runs, "the historical model remade its missing product");
    assert_eq!(before.rendered.as_ref().unwrap().image.data, original.data);
    x.s.accept(&before);
    let hover = x.s.preview_job(id, 160, 160, true, &saved).unwrap().run();
    assert_eq!(hover.rendered.as_ref().unwrap().image.data, original.data);
    x.s.accept(&hover);
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    let variant = x.s.variant_job(id, &saved, 160).unwrap();
    assert_ne!(variant.key, missing_key, "a plain placeholder cannot stand in for the finished version thumbnail");
    assert_eq!(variant.run().rendered.unwrap().image.data, original.data);
    assert_eq!(x.s.render_now(id, 160, 160).unwrap().image.data, current.data);
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_late_render_cannot_restore_an_evicted_historical_product() {
    let mut x = setup("denoise-late-product", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    let saved = x.s.develop_of(id).unwrap();
    let product = x.s.media.denoise.spec(id).unwrap().product.clone();
    let late = x.s.render_job(id, 160, 160, false, true).unwrap().run();
    assert!(late.loaded.as_ref().unwrap().denoised.is_some());
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    x.s.execute("denoise.photo.model", &json!({"model": "builtin"})).unwrap();
    let ready = x.s.variant_job(id, &saved, 160).unwrap().key;
    x.s.denoise_evict_to(0, None);
    let missing = x.s.variant_job(id, &saved, 160).unwrap().key;
    assert_ne!(missing, ready);

    x.s.accept(&late);
    assert_eq!(x.s.variant_job(id, &saved, 160).unwrap().key, missing, "accept cannot resurrect an evicted product");
    std::fs::write(&product, b"incomplete product").unwrap();
    x.s.accept(&late);
    assert_eq!(x.s.variant_job(id, &saved, 160).unwrap().key, missing, "the file must match its product key");
    assert!(x.s.media.denoise.spec(id).is_none());
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_pending_variant_cannot_cache_plain_pixels_as_denoised() {
    let mut x = setup("denoise-pending-variant", true);
    let id = photo(&x.s);
    let plain = x.s.develop_of(id).unwrap();
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    let saved = x.s.develop_of(id).unwrap();
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    x.s.execute("denoise.photo.model", &json!({"model": "builtin"})).unwrap();
    let plain_key = x.s.variant_job(id, &plain, 160).unwrap().key;
    let expected = x.s.preview_job(id, 160, 160, true, &saved).unwrap().run().rendered.unwrap().image;
    let pending = x.s.variant_job(id, &saved, 160).unwrap();
    let old_texture = pending.key;
    let (cache, key) = pending.cache.clone().unwrap();
    let generation = pending.cache_generation;
    assert_eq!(x.s.execute("denoise.clear", &json!({})).unwrap()["deleted"], 1);

    let fallback = pending.run();
    assert!(fallback.loaded.unwrap().denoised.is_none());
    assert_ne!(fallback.rendered.unwrap().image.data, expected.data);
    assert!(cache.get_at(generation, key).is_none(), "the plain fallback must not occupy the denoised thumbnail's key");

    x.s.execute("denoise.settings", &json!({"auto": true})).unwrap();
    let made = x.s.preview_job(id, 160, 160, true, &saved).unwrap().run();
    x.s.accept(&made);
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    let restored = x.s.variant_job(id, &saved, 160).unwrap();
    assert_ne!(restored.key, old_texture, "the frontend must request a new texture after the product is remade");
    assert_eq!(restored.cache.as_ref().unwrap().1, key, "the disk thumbnail still identifies the same pixels");
    assert_eq!(restored.run().rendered.unwrap().image.data, expected.data);
    assert_eq!(x.s.variant_job(id, &plain, 160).unwrap().key, plain_key);
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_model_is_installed_chosen_and_removed_with_the_terms_accepted() {
    let mut x = setup("model", false);
    let onnx = model_files(&x.dir, "stand-in");
    // the terms come first
    let e = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("licence has not been accepted"), "{e}");
    let r = x.s.execute("denoise.models.list", &json!({})).unwrap();
    assert_eq!(r["model"], Value::Null);
    assert_eq!(r["runtime"], cfg!(feature = "denoise"));
    for known in lightcraft_denoise::known::all() {
        let model = r["models"].as_array().unwrap().iter().find(|m| m["id"] == known.manifest.id.as_str());
        if let Some(download) = known.download {
            let model = model.unwrap();
            assert_eq!(model["sizeBytes"].as_u64(), known.manifest.size_bytes);
            assert_eq!(model["downloadSizeBytes"], json!(download.size_bytes));
        } else {
            assert!(model.is_none(), "a local-only model is listed only when installed");
        }
    }
    // a file with no manifest is not guessed at
    let stray = x.dir.join("stray.onnx");
    std::fs::write(&stray, b"who knows").unwrap();
    let e = x.s.execute("denoise.models.install", &json!({"path": stray.to_string_lossy(), "acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("No denoise-model.json beside"), "{e}");
    // installed, it is the model in use
    let r = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap();
    assert_eq!((r["installed"]["id"].clone(), r["model"].clone()), (json!("stand-in"), json!("stand-in")), "{r}");
    assert_eq!(r["installed"].get("downloadSizeBytes"), Some(&Value::Null));
    assert!(r["installed"]["accepted"]["sha256"].as_str().is_some_and(|h| h.len() == 64), "the file's hash is recorded: {r}");
    assert!(x.s.denoise.active.is_some());
    assert_eq!(x.s.execute("denoise.status", &json!({})).unwrap()["model"]["id"], "stand-in");
    // it can be checked again, switched off and on, and removed
    assert_eq!(x.s.execute("denoise.models.test", &json!({"id": "stand-in"})).unwrap()["ok"], true);
    assert_eq!(x.s.execute("denoise.models.select", &json!({"id": null})).unwrap()["model"], Value::Null);
    assert_eq!(x.s.denoise.active.as_ref().map(|a| a.id.as_str()), Some("builtin"), "without a model the built-in denoiser runs");
    assert!(x.s.execute("denoise.models.select", &json!({"id": "nothing"})).is_err());
    x.s.execute("denoise.models.select", &json!({"id": "stand-in"})).unwrap();
    assert!(x.s.denoise.active.is_some());
    let r = x.s.execute("denoise.models.remove", &json!({"id": "stand-in"})).unwrap();
    assert_eq!(r["model"], Value::Null);
    assert_eq!(x.s.denoise.active.as_ref().map(|a| a.id.as_str()), Some("builtin"));
    assert!(!x.dir.join("denoise-models").join("stand-in").exists());
    // ids that are not folder names, and folders that are not models, are never touched
    for bad in ["../library", "", "a/b", "settings.json"] {
        assert!(x.s.execute("denoise.models.remove", &json!({"id": bad})).is_err(), "{bad}");
    }
    assert!(x.dir.join("library").is_dir());
    // a model that fails its self-test is not left installed
    x.s.denoise.loader = Arc::new(|_, _| Err("it does not load".into()));
    let e = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("it does not load"), "{e}");
    assert!(!x.dir.join("denoise-models").join("stand-in").exists());
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn the_accepted_file_description_must_match_the_inspected_model() {
    let mut x = setup("inspected-model", false);
    let path = model_files(&x.dir, "original");
    let inspect = |s: &mut Session| s.execute("denoise.models.inspect", &json!({"path": path})).unwrap()["model"].clone();
    let displayed = inspect(&mut x.s);
    let mut changed = manifest("different");
    changed.licence.name = "Different terms".into();
    changed.sha256 = Some(lightcraft_denoise::hash::sha256_file(&path).unwrap());
    std::fs::write(path.with_file_name("denoise-model.json"), serde_json::to_vec(&changed).unwrap()).unwrap();

    let accepted =
        |s: &mut Session, model: &Value| s.execute("denoise.models.install", &json!({"path": path, "acknowledged": true, "inspectedModel": model}));
    let error = accepted(&mut x.s, &displayed).unwrap_err().to_string();
    assert!(error.contains("description changed"), "{error}");
    let listing = x.s.execute("denoise.models.list", &json!({})).unwrap();
    assert!(listing["model"].is_null());
    assert!(listing["models"].as_array().unwrap().iter().all(|m| m["installed"] == false));

    let displayed = inspect(&mut x.s);
    let installed = accepted(&mut x.s, &displayed).unwrap()["installed"].clone();
    assert_eq!(installed["id"], displayed["id"]);
    assert_eq!(installed["licence"], displayed["licence"]);
    assert_eq!(installed["accepted"]["licence"], displayed["licence"]["name"]);
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_manifest_that_does_not_validate_or_name_the_file_is_refused() {
    let mut x = setup("manifest", false);
    let onnx = model_files(&x.dir, "stand-in");
    let json_path = onnx.with_file_name("denoise-model.json");
    // a tile the model cannot run on
    let mut m = manifest("stand-in");
    m.tile = 50;
    std::fs::write(&json_path, serde_json::to_vec(&m).unwrap()).unwrap();
    let e = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("tile"), "{e}");
    // a hash that is not the file's
    let mut m = manifest("stand-in");
    m.sha256 = Some("0".repeat(64));
    std::fs::write(&json_path, serde_json::to_vec(&m).unwrap()).unwrap();
    let e = x.s.execute("denoise.models.inspect", &json!({"path": onnx})).unwrap_err().to_string();
    assert!(e.contains("SHA-256"), "the mismatch must be caught before consent: {e}");
    let e = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("SHA-256"), "{e}");
    assert!(!x.dir.join("denoise-models").join("stand-in").join("model.onnx").exists(), "nothing half-installed is left");
    // an id that would leave the folder
    let mut m = manifest("../escape");
    m.id = "../escape".into();
    std::fs::write(&json_path, serde_json::to_vec(&m).unwrap()).unwrap();
    assert!(x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).is_err());
    assert!(!x.dir.join("escape").exists());
    // garbage instead of a manifest
    std::fs::write(&json_path, b"{ not json").unwrap();
    assert!(x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).is_err());
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// Another app's model folder (#1381): an `.onnx` with no manifest, then with that app's `model.json` beside it, then
/// with the `model.json` renamed. Each refusal says what is wrong and where LightCraft's manifest is described.
#[test]
fn inspecting_another_apps_model_folder_says_what_is_missing() {
    let dir = temp_dir("denoise-foreign");
    let mut s = Session::new().with_fs();
    s.set_denoise_models_dir(Some(dir.join("denoise-models")));
    let src = dir.join("rawdenoise");
    std::fs::create_dir_all(&src).unwrap();
    let onnx = src.join("rawdenoise.onnx");
    std::fs::write(&onnx, b"not an onnx file").unwrap();
    let mut inspect = || s.execute("denoise.models.inspect", &json!({"path": onnx.to_string_lossy()})).unwrap_err().to_string();
    let e = inspect();
    assert!(e.contains("No denoise-model.json beside") && e.contains("docs/denoise.md") && !e.contains("model.json there"), "{e}");
    std::fs::write(src.join("model.json"), json!({"name": "rawdenoise", "input": {"channels": 4}, "scale": 2}).to_string()).unwrap();
    let e = inspect();
    assert!(e.contains("No denoise-model.json beside") && e.contains("The model.json there") && e.contains("docs/denoise.md"), "{e}");
    std::fs::rename(src.join("model.json"), src.join("denoise-model.json")).unwrap();
    let e = inspect();
    assert!(e.contains("not a denoise-model manifest") && e.contains("docs/denoise.md"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_photo_is_denoised_in_the_background_and_the_amount_mixes_it_in() {
    let mut x = setup("background", true);
    let id = photo(&x.s);
    // nothing is made until a photo has an amount
    let r = x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert_eq!((r["queued"].clone(), r["running"].clone(), r["ready"].clone()), (json!(0), Value::Null, json!(0)), "{r}");
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    let plain = rendered_mean(&mut x.s, id);
    let key_before = x.s.render_job(id, 160, 160, false, true).unwrap().key;

    set_amount(&mut x.s, 100.0);
    // the photo being edited is picked up by itself, and made on another thread
    let r = pump_until_ready(&mut x.s, 1);
    assert_eq!(r["queued"], 0, "{r}");
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    assert!(x.runs.load(Ordering::Relaxed) >= 4, "a 192 × 160 mosaic is four 64-cell tiles: {}", x.runs.load(Ordering::Relaxed));
    let products: Vec<_> = std::fs::read_dir(x.dir.join("library").join("denoise")).unwrap().flatten().collect();
    assert_eq!(products.len(), 1, "one cached picture, no DNG or anything else in the library");
    assert!(products[0].path().extension().is_some_and(|e| e == "lcdn"));
    let originals: Vec<_> = std::fs::read_dir(x.dir.join("originals")).unwrap().flatten().collect();
    assert_eq!(originals.len(), 1, "the original is untouched and alone");

    // the render now comes from the denoised picture: darker at 100, in between at 50, the plain one at 0
    let full = rendered_mean(&mut x.s, id);
    assert!(full < plain - 3.0, "denoised {full} vs plain {plain}");
    set_amount(&mut x.s, 50.0);
    let half = rendered_mean(&mut x.s, id);
    assert!(half < plain - 1.0 && half > full + 1.0, "{full} < {half} < {plain}");
    set_amount(&mut x.s, 0.0);
    assert!((rendered_mean(&mut x.s, id) - plain).abs() < 0.01, "amount 0 is the plain picture again");
    // …and a render that uses it has another identity than one that does not
    assert_ne!(key_before, {
        set_amount(&mut x.s, 100.0);
        x.s.render_job(id, 160, 160, false, true).unwrap().key
    });
    // switching the Detail section off switches the denoise off with it
    set_amount(&mut x.s, 100.0);
    x.s.execute("develop.sectionEnabled", &json!({"section": "detail", "enabled": false})).unwrap();
    assert!((rendered_mean(&mut x.s, id) - plain).abs() < 0.01);
    assert_eq!(x.s.media.denoise_salt(id, &x.s.catalog.photo(id).unwrap().develop), 0);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn what_was_made_is_found_again_by_a_new_session_and_a_new_model_starts_over() {
    let mut x = setup("again", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    let made = x.runs.load(Ordering::Relaxed);
    x.s.close_library().unwrap();
    drop(x.s);

    // reopened: ready without running the model again
    let mut s2 = Session::new().with_fs();
    s2.set_denoise_models_dir(Some(x.dir.join("denoise-models")));
    s2.denoise.loader = dim_loader(&x.runs);
    s2.open_library(x.dir.join("library"), false).unwrap();
    s2.denoise_pump(crate::denoise::Pace::Full);
    assert_eq!(s2.denoise_photo_state(id), PhotoState::Ready);
    assert_eq!(x.runs.load(Ordering::Relaxed), made, "nothing was made again");

    // Installing another default preserves the assigned photo's picture.
    let onnx = model_files(&x.dir, "other");
    s2.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap();
    s2.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(s2.denoise_photo_state(id), PhotoState::Ready);
    s2.execute("denoise.photo.model", &json!({"id":id.0,"model":"other"})).unwrap();
    s2.denoise_pump(crate::denoise::Pace::Pause);
    assert!(matches!(s2.denoise_photo_state(id), PhotoState::Queued { .. }));
    // Choosing the original per-photo model finds its product again.
    s2.execute("denoise.photo.model", &json!({"id":id.0,"model": "stand-in"})).unwrap();
    s2.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(s2.denoise_photo_state(id), PhotoState::Ready);
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// A flat grey Bayer DNG with deterministic noise (σ ≈ 30 counts) and one red photosite far above its neighbours at
/// (`x`, `y`): a hot pixel Remove Hot Pixels replaces.
fn hot_pixel_dng(w: usize, h: usize, (x, y): (usize, usize)) -> Vec<u8> {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut noise = || {
        (0..4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
            })
            .sum::<f64>()
            * 1.732
    };
    let mut data: Vec<u16> = (0..w * h).map(|_| (256.0 + 2000.0 + 30.0 * noise()).round() as u16).collect();
    data[y * w + x] = 14000;
    synthetic_dng_of(w, h, "RGGB", data, None, Default::default())
}

#[test]
fn the_denoised_picture_leaves_out_the_hot_pixels_remove_hot_pixels_replaces() {
    // (a red photosite of the RGGB mosaic, away from the edges and the tile seams)
    let hot = (96, 80);
    let mut x = setup_with("hot-pixels", true, hot_pixel_dng(192, 160, hot));
    let id = photo(&x.s);
    assert!(x.s.develop_of(id).unwrap().removes_hot_pixels(), "on for a newly imported raw");
    set_amount(&mut x.s, 100.0);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 192, "height": 160}));
    // how far the brightest channel of the 5 × 5 pixels around the hot photosite stands above the median of its
    // surroundings, and the brightness of the whole picture
    let measure = |bytes: &[u8]| {
        let w = lightcraft_codecs::decode(bytes, lightcraft_codecs::DecodeOptions::fit(192, 160)).unwrap().to_working();
        assert_eq!((w.width, w.height), (192, 160), "exported at full size");
        let at = |px: usize, py: usize, c: usize| w.data[py * w.width + px][c];
        let dot = (0..3)
            .map(|c| {
                let mut ring: Vec<f32> = (hot.1 - 8..=hot.1 + 8)
                    .flat_map(|py| (hot.0 - 8..=hot.0 + 8).map(move |px| (px, py)))
                    .filter(|&(px, py)| px.abs_diff(hot.0) > 3 || py.abs_diff(hot.1) > 3)
                    .map(|(px, py)| at(px, py, c))
                    .collect();
                ring.sort_by(f32::total_cmp);
                let core = (hot.1 - 2..=hot.1 + 2).flat_map(|py| (hot.0 - 2..=hot.0 + 2).map(move |px| (px, py))).map(|(px, py)| at(px, py, c));
                core.fold(f32::MIN, f32::max) - ring[ring.len() / 2]
            })
            .fold(f32::MIN, f32::max);
        (dot, w.data.iter().map(|p| f64::from(p[0] + p[1] + p[2])).sum::<f64>() / w.data.len() as f64)
    };
    pump_until_ready(&mut x.s, 1);
    let (removed, _) = measure(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    // with Remove Hot Pixels off the photo has a picture of its own, made from the mosaic as it is; the one made with
    // the box on stops standing in for it at once, not at the next look at the cache
    let with_box = x.s.media.denoise.spec(id).unwrap().key.clone();
    x.s.execute("develop.merge", &json!({"settings": {"detail": {"nr_outliers": false}}})).unwrap();
    assert!(x.s.media.denoise.spec(id).is_none_or(|s| s.key != with_box), "the picture made with Remove Hot Pixels still stands in");
    let products = x.dir.join("library").join("denoise");
    let pictures = || std::fs::read_dir(&products).unwrap().flatten().count();
    let before = pictures();
    let (kept, denoised) = measure(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert!(pictures() > before, "the export made a picture of its own");
    // (the stand-in model halves every colour: without denoise the picture is brighter)
    set_amount(&mut x.s, 0.0);
    let (_, plain) = measure(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert!(denoised < plain * 0.9, "the export used the denoised picture: {denoised} vs {plain} without denoise");
    assert!(kept > 0.1, "the hot photosite shows in the denoised picture made without Remove Hot Pixels: {kept}");
    assert!(removed * 5.0 < kept, "Remove Hot Pixels on: {removed}, off: {kept}");
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_photo_asked_for_is_still_made_after_remove_hot_pixels_changes() {
    use std::sync::{Mutex, mpsc};
    let timeout = denoise_ready_timeout();
    let mut x = setup("hot-pixels-queue", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    let remove_hot_pixels = |s: &mut Session, on: bool| s.execute("develop.merge", &json!({"settings": {"detail": {"nr_outliers": on}}})).unwrap();
    // waiting for its turn: it keeps its place
    x.s.execute("denoise.queue", &json!({"ids": [id.0]})).unwrap();
    remove_hot_pixels(&mut x.s, false);
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert!(matches!(x.s.denoise_photo_state(id), PhotoState::Queued { .. }), "{:?}", x.s.denoise_photo_state(id));
    // being made (the job waits in the loader until it is released): the job stops and the photo is made again
    *x.s.denoise.active.as_ref().unwrap().model.lock().unwrap() = None;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let runs = x.runs.clone();
    x.s.denoise.loader = Arc::new(move |_, _| {
        entered_tx.send(()).map_err(|e| e.to_string())?;
        release_rx.lock().unwrap().recv_timeout(timeout).map_err(|e| e.to_string())?;
        Ok(Arc::new(Dim { runs: runs.clone() }) as Arc<dyn Model>)
    });
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    entered_rx.recv_timeout(timeout).unwrap();
    let (_, without_box) = x.s.denoise_running_product().unwrap();
    remove_hot_pixels(&mut x.s, true);
    // (the stopped job's load, and the one of the job that follows if the model is loaded again)
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
    pump_until_ready(&mut x.s, 1);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    assert_ne!(x.s.media.denoise.spec(id).unwrap().key, without_box, "the picture is the one made with Remove Hot Pixels on");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_photo_asked_for_is_made_after_remove_hot_pixels_is_switched_and_switched_back_under_its_job() {
    use std::sync::{Mutex, mpsc};
    let timeout = denoise_ready_timeout();
    let mut x = setup("hot-pixels-back", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    let remove_hot_pixels = |s: &mut Session, on: bool| s.execute("develop.merge", &json!({"settings": {"detail": {"nr_outliers": on}}})).unwrap();
    // the picture with the box on is made; the one with it off is being made (the job waits in the loader)
    x.s.execute("denoise.queue", &json!({"ids": [id.0]})).unwrap();
    pump_until_ready(&mut x.s, 1);
    let with_box = x.s.media.denoise.spec(id).unwrap().key.clone();
    remove_hot_pixels(&mut x.s, false);
    *x.s.denoise.active.as_ref().unwrap().model.lock().unwrap() = None;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let runs = x.runs.clone();
    x.s.denoise.loader = Arc::new(move |_, _| {
        entered_tx.send(()).map_err(|e| e.to_string())?;
        release_rx.lock().unwrap().recv_timeout(timeout).map_err(|e| e.to_string())?;
        Ok(Arc::new(Dim { runs: runs.clone() }) as Arc<dyn Model>)
    });
    x.s.execute("denoise.queue", &json!({"ids": [id.0]})).unwrap();
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    entered_rx.recv_timeout(timeout).unwrap();
    // on (that picture is there: nothing to make) and off again before the stopped job is taken
    remove_hot_pixels(&mut x.s, true);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    remove_hot_pixels(&mut x.s, false);
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
    pump_until_ready(&mut x.s, 1);
    assert_ne!(x.s.media.denoise.spec(id).unwrap().key, with_box, "the picture is the one made with Remove Hot Pixels off");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_hovered_preset_that_switches_remove_hot_pixels_does_not_run_the_model() {
    let mut x = setup("hot-pixels-hover", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    assert!(x.s.denoise_auto());
    let denoised = x.s.render_now(id, 160, 160).unwrap().image;
    let mut preset = (*x.s.develop_of(id).unwrap()).clone();
    preset.detail.nr_outliers = !preset.detail.nr_outliers;
    let runs = x.runs.load(Ordering::Relaxed);
    let hover = x.s.preview_job(id, 160, 160, true, &preset).unwrap().run();
    let thumbnail = x.s.variant_job(id, &preset, 160).unwrap().run();
    assert_eq!(x.runs.load(Ordering::Relaxed), runs, "a temporary preview ran the denoiser");
    // (the stand-in model halves every colour: the picture made for the other setting does not stand in)
    assert!(mean(&hover.rendered.unwrap().image) > mean(&denoised) * 1.1, "the hover used the photo's own denoised picture");
    assert!(mean(&thumbnail.rendered.unwrap().image) > mean(&denoised) * 1.1, "the thumbnail used the photo's own denoised picture");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn an_export_makes_its_picture_when_the_queue_has_not_and_never_comes_out_without_it() {
    let mut x = setup("export", true);
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let decode = |bytes: &[u8]| {
        let d = lightcraft_codecs::decode(bytes, lightcraft_codecs::DecodeOptions::fit(160, 160)).unwrap();
        let w = d.to_working();
        w.data.iter().map(|p| f64::from(p[0] + p[1] + p[2])).sum::<f64>() / (w.data.len() * 3) as f64
    };
    let plain = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert_eq!(x.runs.load(Ordering::Relaxed), 0, "no amount, no denoise");
    set_amount(&mut x.s, 100.0);
    // no pump: the export makes the picture itself
    let denoised = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert!(x.runs.load(Ordering::Relaxed) >= 4);
    assert!(denoised < plain * 0.9, "denoised {denoised} vs plain {plain}");
    let products = std::fs::read_dir(x.dir.join("library").join("denoise")).unwrap().flatten().count();
    assert_eq!(products, 1);
    // a second export finds it
    let runs = x.runs.load(Ordering::Relaxed);
    let again = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert_eq!(x.runs.load(Ordering::Relaxed), runs);
    assert!((again - denoised).abs() < 1e-6);
    // the pump takes in what the export made
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);

    // A default change preserves the existing edit and its product.
    x.s.execute("denoise.models.select", &json!({"id": null})).unwrap();
    assert_eq!(decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes), again);
    // An explicit photo edit switches to BM3D.
    x.s.execute("denoise.photo.model", &json!({"id":id.0,"model":"builtin"})).unwrap();
    let runs = x.runs.load(Ordering::Relaxed);
    let builtin = decode(&export_photo(&mut x.s, id, &o, 1).unwrap().bytes);
    assert_eq!(x.runs.load(Ordering::Relaxed), runs);
    assert!(builtin.is_finite());
    assert_eq!(std::fs::read_dir(x.dir.join("library").join("denoise")).unwrap().flatten().count(), 2, "its picture is its own");
    set_amount(&mut x.s, 0.0);
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "without an amount nothing is asked of the model");
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn an_export_charges_a_cached_denoise_twin_only_at_positive_amount() {
    let mut x = setup("export-weight-twin", true);
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 100.0);
    let pending = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(pending > baseline, "a pending make plan reserves the twin it will create");
    export_photo(&mut x.s, id, &o, 1).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    set_amount(&mut x.s, 100.0);
    let full = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(full > baseline && full == pending, "a positive amount with a cached product reserves the same twin as a pending make");
    set_amount(&mut x.s, 60.0);
    let partial = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(partial > full, "a partial amount also reserves the lazy mix");
    set_amount(&mut x.s, 0.0);
    let at_zero = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(at_zero, baseline, "amount 0 does not attach or reserve the cached twin");
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A pending export make on an on-disk library is deterministic even though the library attaches
/// its smart-preview fallback to file sources: a plan with a make step never uses that fallback,
/// so its twin and lazy mix stay in the hard RAM refusal.
#[test]
fn export_preparation_keeps_a_pending_denoise_make_in_the_hard_refusal() {
    let mut x = setup("export-weight-pending-refusal", true);
    let id = photo(&x.s);
    let p = x.s.catalog.photo(id).unwrap().clone();
    assert_eq!(p.raw_denoise_supported, Some(true), "the import probe cached that this raw can be denoised");
    let raw_active_dims = p.raw_active_size.map(|(width, height)| (width as usize, height as usize));
    assert!(raw_active_dims.is_some(), "the import probe cached the raw active area");
    let options = ExportOptions::from_json(&json!({"format": "png", "width": 1000, "height": 800, "dontEnlarge": false}));
    let plain = prepare_export(&mut x.s, id, &options, 1).unwrap();
    set_amount(&mut x.s, 60.0);
    let job = x.s.export_job(id, 1000, 800, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8).unwrap();
    match &job.source {
        crate::media::SourceRef::File { fallback, denoise, .. } => {
            assert!(fallback.is_some(), "an on-disk library attaches its smart-preview fallback to a file source");
            assert!(denoise.as_ref().is_some_and(|(spec, _)| spec.make.is_some()), "the pending export plan carries a make step");
        }
        _ => panic!("an export is file-backed"),
    }
    assert_eq!(
        job.source.denoise_charge_for(raw_active_dims, p.file_size, p.raw_denoise_supported),
        crate::media::DenoiseCharge::Certain,
        "a pending make with cached support and active dimensions is deterministic even with the fallback field set"
    );
    let pending = prepare_export(&mut x.s, id, &options, 1).unwrap();
    let plain_refusal = plain.refusal_weight_for_test();
    let pending_refusal = pending.refusal_weight_for_test();
    assert!(pending_refusal > plain_refusal, "the pending make twin and lazy mix stay in the hard refusal");
    let ram_between = plain_refusal + (pending_refusal - plain_refusal) / 2;
    let (output_width, output_height) = crate::export::output_size(&p, &options);
    let native_px = (p.width as usize).saturating_mul(p.height as usize);
    assert_eq!(plain.hard_refusal_for_test((output_width, output_height), native_px, Some(ram_between)), None, "the plain CPU path fits");
    assert!(
        pending.hard_refusal_for_test((output_width, output_height), native_px, Some(ram_between)).is_some(),
        "the pending make twin and lazy mix push the enlarged export over known RAM"
    );
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A header-Bayer raw whose full coding the decoder rejects (GoPro VC-5 DNG and a general TIFF
/// compression code) falls back to plain at the worker's make; preparation must not charge for a
/// denoise twin it will not load.
#[test]
fn an_export_of_a_decode_unsupported_bayer_raw_does_not_charge_for_a_denoise_twin() {
    for (tag, compression, pattern) in [("export-weight-vc5", 9u16, [0, 1, 1, 2]), ("export-weight-comp6", 6, [0, 1, 1, 2])] {
        let mut x = setup_with(tag, true, tiled_coding_dng(compression, pattern));
        let id = photo(&x.s);
        let o = ExportOptions::from_json(&json!({"format": "png", "width": 16, "height": 16}));
        let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
        set_amount(&mut x.s, 60.0);
        let denoised = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
        assert_eq!(denoised, baseline, "a header-Bayer raw with unsupported coding {compression} exports plain, so no twin or mix is charged");
        let _ = std::fs::remove_dir_all(x.dir);
    }
}

/// A 2×2 CFA with one red, two greens and one blue that is not the Bayer checkerboard (red and blue
/// on the same diagonal) still passes `Cfa::is_bayer`, but the denoise worker's layout rejects it;
/// it must export plain and charge no twin.
#[test]
fn an_export_of_a_non_checkerboard_bayer_cfa_does_not_charge_for_a_denoise_twin() {
    let (w, h) = (192, 160);
    let data: Vec<u16> = (0..w * h).map(|i| 600 + ((i % w) * 30 + (i / w) * 35) as u16).collect();
    let cfa = lightcraft_raw::Cfa { width: 2, height: 2, pattern: vec![0, 2, 1, 1], origin_x: 0, origin_y: 0 };
    assert!(cfa.is_bayer(), "the header check sees red, two greens and blue");
    let dng = synthetic_dng_with_cfa(w, h, cfa, data, None, Default::default());
    let mut x = setup_with("export-weight-cfa-layout", true, dng);
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 60.0);
    let denoised = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(denoised, baseline, "a non-checkerboard CFA exports plain, so no denoise twin or mix is charged");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the plain renderer still exports the photo");
    assert_eq!(x.runs.load(Ordering::Relaxed), 0, "the model is never run on a layout it cannot denoise");
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn an_export_of_a_non_bayer_raw_does_not_charge_for_a_denoise_twin() {
    let mut x = setup_with("export-weight-xtrans", true, xtrans_dng(192, 162));
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 60.0);
    let denoised = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(denoised, baseline, "a non-Bayer raw exports plain, so no denoise twin or mix is charged");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the plain renderer still exports the photo");
    assert_eq!(x.runs.load(Ordering::Relaxed), 0, "the model is never run on a layout it cannot denoise");
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A cached denoise product is written at the raw active-area dimensions; the catalog's photo
/// dimensions come from the default crop (and pixel aspect/orientation). The export weight must
/// still find and reserve that cached twin when the active area differs from the catalog crop.
#[test]
fn an_export_charges_a_cached_product_by_the_raw_active_area_not_the_catalog_crop() {
    let mut x = setup_with("export-weight-crop", true, cropped_active_dng(192, 160, 180, 150));
    let id = photo(&x.s);
    let p = x.s.catalog.photo(id).unwrap();
    assert_eq!((p.width, p.height), (180, 150), "catalog dimensions follow the default crop");
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 100.0);
    export_photo(&mut x.s, id, &o, 1).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    set_amount(&mut x.s, 60.0);
    let partial = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(
        partial > baseline,
        "the cached product stores the 192×160 active area while the catalog crop is 180×150, and its twin and mix are charged"
    );
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A render at zero effective Amount keeps the plain source without a denoise twin and still
/// caches that source (and learns as-shot white balance); turning Amount positive reloads with
/// the indexed plan instead of serving the plain cached source without its twin.
#[test]
fn a_zero_amount_render_caches_its_plain_source_and_turning_denoise_on_reloads_the_twin() {
    let mut x = setup("denoise-zero-caches-plain", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    set_amount(&mut x.s, 0.0);
    x.s.media.forget(id);
    let plain_job = x.s.render_job(id, 160, 160, false, true).unwrap();
    let level = plain_job.level;
    let plain = plain_job.run();
    assert!(plain.loaded.as_ref().unwrap().denoised.is_none(), "zero amount renders the plain source");
    x.s.accept(&plain);
    assert!(x.s.media.has_source(id, level), "the zero-amount plain source is cached");
    set_amount(&mut x.s, 60.0);
    let denoised_job = x.s.render_job(id, 160, 160, false, true).unwrap();
    let denoised = denoised_job.run();
    assert!(denoised.loaded.as_ref().unwrap().denoised.is_some(), "positive amount reloads the cached twin");
    x.s.accept(&denoised);
    assert!(x.s.media.has_source(id, level));
    let _ = std::fs::remove_dir_all(x.dir);
}

/// Export preparation matches a cached denoise product against the active-area dimensions the
/// import probe stored with the photo; it must not read or probe the original raw again on the
/// UI thread. An empty original after the product is cached proves the weight still charges the
/// product grid from the cached probe.
#[test]
fn export_preparation_uses_the_probed_active_area_without_rereading_the_original() {
    let mut x = setup_with("export-weight-cached-active", true, cropped_active_dng(192, 160, 180, 150));
    let id = photo(&x.s);
    let p = x.s.catalog.photo(id).unwrap();
    assert_eq!(p.raw_active_size, Some((192, 160)), "import caches the raw active-area dimensions");
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 100.0);
    export_photo(&mut x.s, id, &o, 1).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    set_amount(&mut x.s, 60.0);
    std::fs::write(x.dir.join("originals").join("ramp.dng"), b"").unwrap();
    let partial = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert!(partial > baseline, "the cached active area matches the cached product grid without reading the empty original");
    let _ = std::fs::remove_dir_all(x.dir);
}

/// With a cached product but zero effective Amount (Amount 0 or Detail hidden) on a raw whose
/// original is gone while a smart preview exists, the export renders the plain proxy and reserves
/// no full-size denoise twin.
#[test]
fn a_cached_denoise_product_does_not_charge_when_the_unreadable_original_uses_the_smart_preview() {
    let mut x = setup("export-weight-smart-fallback", true);
    let id = photo(&x.s);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    let baseline = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    set_amount(&mut x.s, 100.0);
    export_photo(&mut x.s, id, &o, 1).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    write_smart_preview(&x.s, id, 160, 134);
    let original = match &x.s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => PathBuf::from(path),
        other => panic!("expected a file source, got {other:?}"),
    };
    std::fs::remove_file(&original).unwrap();
    set_amount(&mut x.s, 0.0);
    let at_zero = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(at_zero, baseline, "amount 0 with a proxy fallback reserves no denoise twin");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the plain proxy export succeeds");
    set_amount(&mut x.s, 60.0);
    x.s.execute("develop.sectionEnabled", &json!({"section": "detail", "enabled": false})).unwrap();
    let detail_off = prepare_export(&mut x.s, id, &o, 1).unwrap().weight_for_test();
    assert_eq!(detail_off, baseline, "Detail hidden with a proxy fallback reserves no denoise twin");
    assert!(export_photo(&mut x.s, id, &o, 1).is_ok(), "the plain proxy export succeeds with Detail hidden");
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn a_model_that_fails_fails_the_export_and_is_not_retried_by_the_queue() {
    let mut x = setup("fails", true);
    let id = photo(&x.s);
    x.s.denoise.loader = Arc::new(|_, _| Err("the model went away".into()));
    // Simulate loss of the in-memory model; successful installation now retains its tested instance.
    *x.s.denoise.active.as_ref().unwrap().model.lock().unwrap() = None;
    set_amount(&mut x.s, 80.0);
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 100, "height": 100}));
    let e = export_photo(&mut x.s, id, &o, 1).err().unwrap();
    assert!(e.contains("ramp.dng") && e.contains("the model went away"), "{e}");
    // the background job fails too, says why once and does not try again every frame
    for _ in 0..200 {
        x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
        if matches!(x.s.denoise_photo_state(id), PhotoState::Failed { .. }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    match x.s.denoise_photo_state(id) {
        PhotoState::Failed { why, unsupported } => assert!(why.contains("the model went away") && !unsupported, "{why}"),
        other => panic!("{other:?}"),
    }
    let r = x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert_eq!((r["queued"].clone(), r["running"].clone()), (json!(0), Value::Null), "{r}");
    // asking again by hand does retry
    x.s.denoise.loader = dim_loader(&x.runs);
    let r = x.s.execute("denoise.queue", &json!({"retry": true})).unwrap();
    assert_eq!(r["added"], 1, "{r}");
    pump_until_ready(&mut x.s, 1);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_corrupt_cache_with_a_current_header_never_silently_exports_the_plain_photo() {
    let mut x = setup("corrupt-export", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    let options = ExportOptions::from_json(&json!({"format": "png", "width": 160, "height": 160}));
    export_photo(&mut x.s, id, &options, 1).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    let spec = x.s.media.denoise.spec(id).unwrap().clone();
    let mut bytes = std::fs::read(&spec.product).unwrap();
    for byte in bytes.iter_mut().rev().take(64) {
        *byte ^= 0xff;
    }
    std::fs::write(&spec.product, bytes).unwrap();
    assert!(lightcraft_denoise::product::is_current(&spec.product, &spec.key), "header/length still look current");
    x.s.media.forget(id);
    let error = export_photo(&mut x.s, id, &options, 1).err().unwrap();
    assert!(error.contains("AI Denoise picture could not be read"), "{error}");
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn only_raw_photos_on_disk_are_denoised_and_nothing_is_queued_without_a_model() {
    let dir = temp_dir("eligible");
    let mut demo = Session::with_demo();
    demo.set_denoise_models_dir(Some(dir.join("models")));
    let id = demo.active().unwrap();
    assert_eq!(demo.denoise_photo_state(id), PhotoState::NotApplicable, "a generated photo has no sensor data");
    let e = demo.execute("denoise.queue", &json!({})).unwrap_err().to_string();
    assert!(e.contains("open a library on disk first"), "no model is needed, a place for the pictures is: {e}");
    // no models folder at all (the web build): the commands say so, nothing panics
    let mut web = Session::with_demo();
    for cmd in ["denoise.models.install", "denoise.models.select", "denoise.models.remove", "denoise.settings"] {
        assert!(web.execute(cmd, &json!({"path": "x", "acknowledged": true, "id": "x"})).is_err(), "{cmd}");
    }
    assert_eq!(web.execute("denoise.status", &json!({})).unwrap()["model"]["id"], "builtin");
    // no library open: nowhere to keep pictures, and the queue says so
    let x = setup("eligible2", true);
    let mut bare = Session::new().with_fs();
    bare.set_denoise_models_dir(Some(x.dir.join("denoise-models")));
    assert!(bare.denoise_products_dir().is_none());
    let e = bare.execute("denoise.queue", &json!({})).unwrap_err().to_string();
    assert!(e.contains("open a library on disk first"), "{e}");
    assert_eq!(bare.execute("denoise.pump", &json!({})).unwrap()["queued"], 0);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn files_that_cannot_be_denoised_fail_with_a_reason_and_never_a_panic() {
    let dir = temp_dir("makefails");
    let spec = |path: &Path| crate::denoise::JobSpec {
        path: path.to_string_lossy().into_owned(),
        read: None,
        product: dir.join("p.lcdn"),
        key: "k".into(),
        manifest: manifest("stand-in"),
        onnx: dir.join("model.onnx"),
        model: Default::default(),
        warm_model: Default::default(),
        loader: dim_loader(&Arc::new(AtomicUsize::new(0))),
        parallel: 2,
        run_on: RunOn::Auto,
        hot_pixels: None,
    };
    use crate::denoise::{MakeError, make_product};
    // not a file
    assert!(matches!(make_product(&spec(&dir.join("missing.dng")), None), Err(MakeError::Failed(_))));
    // not a raw
    let junk = dir.join("junk.dng");
    std::fs::write(&junk, b"this is not a raw file at all").unwrap();
    assert!(matches!(make_product(&spec(&junk), None), Err(MakeError::Unsupported(_))));
    // a raw cut short
    let whole = ramp_dng(192, 160, "RGGB");
    let cut = dir.join("cut.dng");
    std::fs::write(&cut, &whole[..whole.len() / 3]).unwrap();
    assert!(make_product(&spec(&cut), None).is_err());
    // a model that gives the wrong number of values is an error from the model, not a crash
    struct Wrong;
    impl TileRunner for Wrong {
        fn run(&self, _: &[f32]) -> Result<Vec<f32>, lightcraft_denoise::Error> {
            Ok(vec![0.0; 7])
        }
    }
    impl Model for Wrong {
        fn runner(&self, _: RunOn, threads: usize) -> (&dyn TileRunner, usize) {
            (self, threads)
        }
        fn self_test(&self, _: RunOn) -> Result<Value, String> {
            Err("no".into())
        }
    }
    let good = dir.join("good.dng");
    std::fs::write(&good, &whole).unwrap();
    let mut s = spec(&good);
    s.loader = Arc::new(|_, _| Ok(Arc::new(Wrong) as Arc<dyn Model>));
    match make_product(&s, None) {
        Err(MakeError::Failed(why)) => assert!(why.contains("7 numbers"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(!dir.join("p.lcdn").exists(), "a failed job leaves no product");
    // a job told to stop stops before doing anything
    let progress = crate::denoise::Progress::default();
    progress.cancel_now();
    assert_eq!(make_product(&spec(&good), Some(&progress)), Err(MakeError::Cancelled));
    // a Bayer layout of the other kinds is denoised too, and a product that exists is not made again
    for cfa in ["BGGR", "GRBG", "GBRG"] {
        let f = dir.join(format!("{cfa}.dng"));
        std::fs::write(&f, ramp_dng(192, 160, cfa)).unwrap();
        let mut s = spec(&f);
        s.product = dir.join(format!("{cfa}.lcdn"));
        assert_eq!(make_product(&s, None), Ok(true), "{cfa}");
        assert_eq!(make_product(&s, None), Ok(false), "{cfa} is already there");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_threads_making_the_same_picture_make_it_once() {
    let dir = temp_dir("twice");
    let f = dir.join("a.dng");
    std::fs::write(&f, ramp_dng(192, 160, "RGGB")).unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let spec = crate::denoise::JobSpec {
        path: f.to_string_lossy().into_owned(),
        read: None,
        product: dir.join("p.lcdn"),
        key: "k".into(),
        manifest: manifest("stand-in"),
        onnx: dir.join("model.onnx"),
        model: Default::default(),
        warm_model: Default::default(),
        loader: dim_loader(&runs),
        parallel: 2,
        run_on: RunOn::Auto,
        hot_pixels: None,
    };
    let made: Vec<bool> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..4).map(|_| sc.spawn(|| crate::denoise::make_product(&spec, None).unwrap())).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(made.iter().filter(|m| **m).count(), 1, "{made:?}");
    assert_eq!(runs.load(Ordering::Relaxed), 4, "one photo's four tiles, once");
    assert!(lightcraft_denoise::product::is_current(&spec.product, "k"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cache_is_kept_within_its_limit_and_what_photos_use_goes_last() {
    let mut x = setup("evict", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    let used = x.dir.join("library").join("denoise");
    // two older pictures nobody uses
    for (i, name) in ["aaaa", "bbbb"].iter().enumerate() {
        let f = used.join(format!("{name}.lcdn"));
        std::fs::write(&f, vec![7u8; 1000]).unwrap();
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(1000 - i as u64);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(t).unwrap();
    }
    let size_of = |p: &Path| std::fs::metadata(p).unwrap().len();
    let mine: PathBuf = std::fs::read_dir(&used).unwrap().flatten().map(|e| e.path()).find(|p| p.file_stem().is_some_and(|s| s.len() == 32)).unwrap();
    // room for the photo's own picture and one stray: the oldest stray goes, then the other
    x.s.denoise_evict_to(size_of(&mine) + 1500, None);
    assert!(!used.join("aaaa.lcdn").exists() && used.join("bbbb.lcdn").exists() && mine.exists());
    x.s.denoise_evict_to(size_of(&mine) + 10, None);
    assert!(!used.join("bbbb.lcdn").exists() && mine.exists());
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    // too small for even that: the photo's own picture is the last thing to go, and the photo knows
    x.s.denoise_evict_to(10, None);
    assert!(!mine.exists());
    assert_ne!(x.s.denoise_photo_state(id), PhotoState::Ready);
    // …and it is made again, because the photo still has its amount
    pump_until_ready(&mut x.s, 1);
    assert!(mine.exists());
    // clearing deletes it all
    let r = x.s.execute("denoise.clear", &json!({})).unwrap();
    assert_eq!(r["deleted"], 1, "{r}");
    assert_eq!(std::fs::read_dir(&used).unwrap().flatten().count(), 0);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn settings_are_checked_saved_and_a_paused_pump_starts_nothing() {
    let mut x = setup("settings", true);
    let r = x.s.execute("denoise.settings", &json!({"auto": false, "cacheGb": 5, "threads": 3})).unwrap();
    assert_eq!((r["auto"].clone(), r["cacheGb"].clone(), r["threads"].clone()), (json!(false), json!(5), json!(3)), "{r}");
    for bad in [
        json!({"cacheGb": 0}),
        json!({"cacheGb": "big"}),
        json!({"threads": 0}),
        json!({"threads": 1000}),
        json!({"auto": "yes"}),
        json!({"runOn": "fastest"}),
        json!({"runOn": true}),
    ] {
        assert!(x.s.execute("denoise.settings", &bad).is_err(), "{bad}");
    }
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["cacheGb"], 5, "a refused change changes nothing");
    // the faster of the card and the processor unless the user says otherwise, and the interface can read the choice back
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["runOn"], "auto");
    assert_eq!(x.s.execute("denoise.settings", &json!({"runOn": "cpu"})).unwrap()["runOn"], "cpu");
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["runOn"], "cpu");
    let status = x.s.execute("denoise.status", &json!({})).unwrap();
    assert_eq!((status["runOn"].clone(), status["device"]["kind"].clone()), (json!("cpu"), json!("none")), "no model is loaded yet: {status}");
    // the setting before `runOn` still reads as what it meant
    let models = x.s.denoise.models_dir.clone().unwrap();
    let mut st = crate::denoise::read_settings(&models);
    (st.run_on, st.gpu) = (None, Some(false));
    crate::denoise::write_settings(&models, &st).unwrap();
    assert_eq!(x.s.execute("denoise.models.list", &json!({})).unwrap()["runOn"], "cpu");
    // choosing where it runs lets the card be tried again after a set-up that closed LightCraft
    let onnx = crate::denoise::installed_models(&models).first().unwrap().onnx.clone();
    let marker = onnx.with_file_name(crate::denoise::GPU_SETUP_MARKER);
    std::fs::write(&marker, "setting up").unwrap();
    assert_eq!(x.s.execute("denoise.settings", &json!({"runOn": "auto"})).unwrap()["runOn"], "auto");
    assert!(!marker.exists(), "the crash is forgotten");
    assert_eq!(crate::denoise::read_settings(&models).gpu, None, "the old setting is not kept beside the new one");
    // with auto off nothing is started by itself, and the photo is made when asked
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    for _ in 0..3 {
        x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    }
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    x.s.execute("denoise.settings", &json!({"auto": true})).unwrap();
    // paused: it is queued but nothing starts
    for _ in 0..3 {
        let r = x.s.execute("denoise.pump", &json!({"pace": "pause"})).unwrap();
        assert_eq!(r["running"], Value::Null);
    }
    assert!(matches!(x.s.denoise_photo_state(id), PhotoState::Queued { .. }), "{:?}", x.s.denoise_photo_state(id));
    // …and cancelling forgets it
    assert_eq!(x.s.execute("denoise.cancel", &json!({})).unwrap()["cancelled"], 1);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    // when the pace allows, it is made
    x.s.execute("denoise.queue", &json!({"scope": "withAmount"})).unwrap();
    pump_until_ready(&mut x.s, 1);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_photo_whose_file_changed_has_no_picture_until_it_is_made_again() {
    let mut x = setup("changed", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    pump_until_ready(&mut x.s, 1);
    // the photo's content is something else now (a replaced file): its old picture is not its picture
    let p = x.s.catalog.photo(id).unwrap().clone();
    x.s.commit(
        "test",
        lightcraft_catalog::Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: p.file_size + 1,
            content_hash: Some("ffffffffffffffffffffffffffffffff".into()),
            preview_only: None,
            preview_checked: String::new(),
            raw_active_size: None,
            raw_denoise_supported: None,
        },
    )
    .unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert_ne!(x.s.denoise_photo_state(id), PhotoState::Ready);
    // the old picture is not used by a render either
    assert_eq!(x.s.media.denoise_salt(id, &x.s.catalog.photo(id).unwrap().develop), 0);
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_photo_waits_for_its_turn_unless_pictures_are_not_made_on_their_own_or_have_nowhere_to_go() {
    let mut x = setup("waits", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    // automatic off: the open photo is left alone until it is asked for
    x.s.execute("denoise.settings", &json!({"auto": false})).unwrap();
    assert!(!x.s.denoise_auto());
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    assert!(!x.s.denoise_busy());
    x.s.execute("denoise.queue", &json!({"ids": [id.0]})).unwrap();
    assert!(x.s.denoise_busy(), "queued with a model: the headless runs wait for it");
    pump_until_ready(&mut x.s, 1);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    assert!(!x.s.denoise_busy());
    // a session whose library is not on disk has nowhere to keep it: the photo says so instead of waiting for ever
    x.s.denoise.settings.auto = Some(true);
    if let Some(l) = x.s.library.as_mut() {
        l.on_disk = false;
    }
    match x.s.denoise_photo_state(id) {
        PhotoState::Failed { why, unsupported } => assert!(unsupported && why.contains("library folder"), "{why}"),
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_picture_that_appears_while_its_job_runs_is_ready_only_when_the_job_reports() {
    // #719: the worker saves the picture, then tears down its thread pool before it reports. A pump in that window
    // used to find the file and mark the photo Ready while the session still counted the job as running: Ready and
    // busy at once, and the activity row stayed up for a photo that said it was done.
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    let mut x = setup("ready-while-running", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    // the job loads the model afresh and waits in the loader until it is released: a worker that is at work
    *x.s.denoise.active.as_ref().unwrap().model.lock().unwrap() = None;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let runs = x.runs.clone();
    x.s.denoise.loader = Arc::new(move |_, _| {
        entered_tx.send(()).map_err(|e| e.to_string())?;
        release_rx.lock().unwrap().recv_timeout(Duration::from_secs(10)).map_err(|e| e.to_string())?;
        Ok(Arc::new(Dim { runs: runs.clone() }) as Arc<dyn Model>)
    });
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(x.s.denoise_photo_state(id), PhotoState::Running { .. }));
    assert!(x.s.denoise_busy());
    // the picture lands on disk before the worker says so (as it does between its save and its report)
    let (product, key) = x.s.denoise_running_product().unwrap();
    let mut rgb = lightcraft_raster::Rgb32f::new(192, 160);
    rgb.data.fill([0.25, 0.25, 0.25]);
    lightcraft_denoise::product::write(&product, &rgb, &key).unwrap();
    assert!(lightcraft_denoise::product::is_current(&product, &key));
    x.s.denoise.touch(); // the index is also rebuilt from the folder in this window
    let r = x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert!(matches!(x.s.denoise_photo_state(id), PhotoState::Running { .. }), "the job reports its own picture");
    assert_eq!(r["ready"], 0, "{r}");
    assert!(x.s.denoise_busy());
    // the worker reports: ready and idle in the same pump
    release_tx.send(()).unwrap();
    let r = pump_until_ready(&mut x.s, 1);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    assert_eq!(r["running"], Value::Null, "{r}");
    assert!(!x.s.denoise_busy());
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A lossless conversion keeps the raw data under a new content identity: the photo keeps the denoised picture its
/// model made instead of asking the model again.
#[test]
fn convert_to_dng_keeps_the_denoised_picture() {
    use lightcraft_catalog::Op;
    let mut x = setup("denoise-convert", true);
    let id = photo(&x.s);
    let raw = x.dir.join("nef/ramp.nef");
    std::fs::create_dir_all(raw.parent().unwrap()).unwrap();
    std::fs::copy(x.dir.join("originals/ramp.dng"), &raw).unwrap();
    let mut original = (*x.s.catalog.photo(id).unwrap().clone()).clone();
    original.format = "NEF".into();
    original.file_name = "ramp.nef".into();
    original.source = lightcraft_catalog::Source::File { path: raw.to_string_lossy().into() };
    x.s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    x.s.catalog.apply(Op::AddPhoto { photo: Box::new(original) }).unwrap();
    x.s.denoise_photo_changed(id, false);
    set_amount(&mut x.s, 80.0);
    pump_until_ready(&mut x.s, 1);
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    let runs = x.runs.load(Ordering::Relaxed);
    let before = x.s.catalog.photo(id).unwrap().clone();

    x.s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
    let after = x.s.catalog.photo(id).unwrap().clone();
    assert_ne!(after.content_hash, before.content_hash, "the generated file has its own identity");
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready, "the picture follows the photo to the DNG");
    assert_eq!(x.runs.load(Ordering::Relaxed), runs, "the model was not run again");
    x.s.execute("edit.undo", &json!({})).unwrap();
    x.s.denoise.touch();
    x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready, "the old picture stays for Undo");
    assert_eq!(x.runs.load(Ordering::Relaxed), runs, "Undo does not run the model again either");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn the_denoise_switch_validates_arguments_and_accepts_explicit_targets_without_selection() {
    let mut x = setup("toggle", false);
    let id = photo(&x.s);
    for params in [json!({"id": "bad"}), json!({"id": u64::MAX}), json!({"id": id.0, "enabled": "yes"})] {
        assert!(x.s.execute("denoise.toggle", &params).is_err());
    }
    let model = model_files(&x.dir, "toggle-model");
    x.s.execute("denoise.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
    x.s.selection = Default::default();
    let undo = x.s.undo.len();
    let r = x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": true})).unwrap();
    assert_eq!(r["amount"], 50.0);
    assert_eq!(x.s.undo.len(), undo + 1);
    x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": false})).unwrap();
    assert_eq!(x.s.develop_of(id).unwrap().denoise_amount(), 0.0);
    // the switch is its own setting: flipping it keeps the Amount (so it compares with and without), and an Amount of 0
    // does not switch it off
    x.s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": true})).unwrap();
    x.s.execute("develop.set", &json!({"control": "enhance.denoise", "value": 80.0})).unwrap();
    let off = x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": false})).unwrap();
    assert_eq!(off["amount"], 80.0);
    let d = x.s.develop_of(id).unwrap();
    assert!(!d.enhance.denoise_enabled() && d.denoise_amount() == 0.0);
    assert_eq!(x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": true})).unwrap()["amount"], 80.0);
    assert!((x.s.develop_of(id).unwrap().denoise_amount() - 0.8).abs() < 1e-6);
    x.s.execute("develop.set", &json!({"control": "enhance.denoise", "value": 0.0})).unwrap();
    assert!(x.s.develop_of(id).unwrap().enhance.denoise_enabled(), "sliding to 0 leaves it on");
    assert_eq!(x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": true})).unwrap()["amount"], 0.0);
    // with no `enabled`, the toggle flips what the switch says
    assert_eq!(x.s.execute("denoise.toggle", &json!({"id": id.0})).unwrap()["enabled"], false);
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn denoise_row_while_queue_is_busy() {
    let mut x = setup("activity", true);
    let rows = |s: &Session| s.activity.list().into_iter().filter(|t| t.kind == "denoise").collect::<Vec<_>>();
    let r = x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
    assert!(rows(&x.s).is_empty(), "nothing to make, no row: {r}");
    set_amount(&mut x.s, 100.0);
    let mut shown = false;
    for _ in 0..600 {
        let r = x.s.execute("denoise.pump", &json!({"pace": "full"})).unwrap();
        let rows = rows(&x.s);
        // (what the pump left running or queued is what the row reflects until the next pump)
        if x.s.denoise_busy() {
            assert_eq!(rows.len(), 1, "{r}");
            assert_eq!((rows[0].label.as_str(), rows[0].cancellable, rows[0].unit), ("AI Denoise", false, crate::activity::Unit::Percent), "{r}");
            if !r["running"].is_null() {
                assert_eq!(rows[0].detail, "ramp.dng", "{r}");
            }
            shown = true;
        } else {
            assert!(rows.is_empty(), "{r}");
        }
        if r["ready"].as_u64() >= Some(1) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(shown, "the photo never showed a row");
    assert!(rows(&x.s).is_empty(), "the row goes once the photo is made");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// With no model installed, turning denoise on makes the picture with the built-in denoiser alone; it is not an
/// installed model, and no model can take its id.
#[test]
fn without_a_model_the_built_in_denoiser_makes_the_picture_by_itself() {
    let mut x = setup("builtin", false);
    let id = photo(&x.s);
    assert!(x.s.denoise.active.is_none(), "nothing is looked at before it is needed");
    let r = x.s.execute("denoise.toggle", &json!({"id": id.0, "enabled": true})).unwrap();
    assert_eq!(r["amount"], 50.0);
    assert_eq!(x.s.denoise.active.as_ref().map(|a| a.id.as_str()), Some("builtin"));
    let r = pump_until_ready(&mut x.s, 1);
    assert_eq!(r["queued"], 0, "{r}");
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Ready);
    assert_eq!(x.runs.load(Ordering::Relaxed), 0, "no model was involved");
    assert_eq!(x.s.execute("denoise.status", &json!({})).unwrap()["model"]["name"], "Built-in");
    assert!(x.s.execute("denoise.models.test", &json!({"id": "builtin"})).is_err(), "it is not an installed model");
    // a model cannot take its id
    let onnx = model_files(&x.dir, "builtin");
    let e = x.s.execute("denoise.models.install", &json!({"path": onnx.to_string_lossy(), "acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("builtin"), "{e}");
    let _ = std::fs::remove_dir_all(&x.dir);
}

/// A build with no models folder still makes products with the built-in denoiser, so its cache obeys the default limit.
#[test]
fn without_a_models_folder_the_cache_still_obeys_the_default_limit() {
    let mut x = setup("builtin-evict", false);
    x.s.execute("denoise.toggle", &json!({"id": photo(&x.s).0, "enabled": true})).unwrap();
    pump_until_ready(&mut x.s, 1);
    x.s.set_denoise_models_dir(None);
    let limit = u64::from(crate::denoise::DEFAULT_CACHE_GB) << 30;
    assert_eq!(x.s.denoise_cache_limit(), limit);
    // sparse files are cheap on Unix only: elsewhere a file that size may reserve its space
    #[cfg(unix)]
    {
        let stray = x.dir.join("library").join("denoise").join("aaaa.lcdn");
        let f = std::fs::File::create(&stray).unwrap();
        f.set_len(limit + 1).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(1000)).unwrap();
        drop(f);
        x.s.denoise_evict(None);
        assert!(!stray.exists(), "the stray picture goes");
        assert_eq!(x.s.denoise_photo_state(photo(&x.s)), PhotoState::Ready, "the photo's own picture stays");
    }
    let _ = std::fs::remove_dir_all(&x.dir);
}

#[test]
fn a_preset_enabling_denoise_at_zero_remembers_the_current_model() {
    let mut x = setup("preset-denoise-at-zero", true);
    let id = photo(&x.s);
    let preset = x.dir.join("enabled.lcpreset");
    let settings = json!({"id":"enabled", "name":"Enabled", "group":"Test", "settings":{"enhance":{"denoise_on":true,"denoise":0}}});
    std::fs::write(&preset, settings.to_string()).unwrap();
    x.s.execute("preset.import", &json!({"paths":[preset]})).unwrap();
    x.s.execute("preset.apply", &json!({"id":"enabled","ids":[id.0]})).unwrap();

    let edit = x.s.develop_of(id).unwrap();
    assert!(edit.enhance.denoise_enabled() && edit.denoise_amount() == 0.0);
    x.s.execute("denoise.models.select", &json!({"id":null})).unwrap();
    x.s.execute("develop.set", &json!({"control":"enhance.denoise","value":20,"ids":[id.0]})).unwrap();
    let info = x.s.execute("denoise.photo.info", &json!({"id":id.0})).unwrap();
    assert_eq!(info["model"]["id"], "stand-in", "raising the amount uses the model chosen when the preset enabled denoise");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn changing_the_default_keeps_an_edited_photos_export() {
    let mut x = setup("pinned-export", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 100.0);
    let opts = ExportOptions::default();
    let original = export_photo(&mut x.s, id, &opts, 1).unwrap().bytes;
    x.s.execute("denoise.models.select", &json!({"id": null})).unwrap();
    let after = export_photo(&mut x.s, id, &opts, 1).unwrap().bytes;
    assert!(original == after, "changing the default changed a previous edit's export");
    drop(x.s);
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn photo_model_choice_is_undoable_and_default_changes_do_not_reinterpret_it() {
    let mut x = setup("per-photo-choice", true);
    let id = photo(&x.s);
    let info = x.s.execute("denoise.photo.info", &json!({"id":id.0})).unwrap();
    assert_eq!(info["assigned"], false);
    assert!(info["models"].as_array().unwrap().iter().any(|m| m["id"] == "builtin" && m["available"] == true));
    let chosen = x.s.execute("denoise.photo.model", &json!({"id":id.0,"model":"stand-in"})).unwrap();
    assert_eq!(chosen["assigned"], true);
    assert_eq!(chosen["model"]["sha256"].as_str().unwrap().len(), 64);
    assert!(!x.s.develop_of(id).unwrap().enhance.denoise_enabled(), "choosing does not enable");
    x.s.execute("denoise.models.select", &json!({"id":null})).unwrap();
    assert_eq!(x.s.execute("denoise.photo.info", &json!({"id":id.0})).unwrap()["model"]["id"], "stand-in");
    x.s.undo_step().unwrap();
    assert!(x.s.develop_of(id).unwrap().enhance.denoise_model.is_none());
    x.s.redo_step().unwrap();
    x.s.execute("denoise.toggle", &json!({"id":id.0,"enabled":true})).unwrap();
    assert_eq!(x.s.develop_of(id).unwrap().enhance.denoise_model.as_ref().unwrap().id, "stand-in");
    let snapshot = (*x.s.develop_of(id).unwrap()).clone();
    x.s.execute("denoise.photo.model", &json!({"id":id.0,"model":"builtin"})).unwrap();
    let (old, _) = x.s.denoise_for_export(id, &snapshot).unwrap().unwrap();
    let current = (*x.s.develop_of(id).unwrap()).clone();
    let (new, _) = x.s.denoise_for_export(id, &current).unwrap().unwrap();
    assert_ne!(old.key, new.key, "export resolves supplied snapshot, not current photo");
    x.s.execute("denoise.models.remove", &json!({"id":"stand-in"})).unwrap();
    assert!(matches!(x.s.denoise_for_export(id,&snapshot),Err(e) if e.contains("unavailable")));
    assert!(x.s.denoise_for_export(id, &current).is_ok(), "an available per-photo model survives unavailable global default");
    x.s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn mixed_queue_uses_each_photos_pin_and_changed_versions_never_fall_back() {
    let mut x = setup("per-photo-mixed", true);
    let first = photo(&x.s);
    x.s.execute("denoise.toggle", &json!({"id":first.0,"enabled":true})).unwrap();
    let next = x.dir.join("originals/second.dng");
    std::fs::write(&next, ramp_dng(194, 160, "RGGB")).unwrap();
    x.s.execute("library.import", &json!({"paths":[next]})).unwrap();
    let second = x.s.catalog.photos().find(|p| p.id != first).unwrap().id;
    let model = model_files(&x.dir, "other-model");
    x.s.execute("denoise.models.install", &json!({"path":model,"acknowledged":true})).unwrap();
    x.s.execute("denoise.toggle", &json!({"id":second.0,"enabled":true})).unwrap();
    assert_eq!(x.s.develop_of(first).unwrap().enhance.denoise_model.as_ref().unwrap().id, "stand-in");
    assert_eq!(x.s.develop_of(second).unwrap().enhance.denoise_model.as_ref().unwrap().id, "other-model");
    x.s.execute("denoise.queue", &json!({"ids":[first.0,second.0]})).unwrap();
    pump_until_ready(&mut x.s, 2);
    assert_ne!(x.s.media.denoise.spec(first).unwrap().key, x.s.media.denoise.spec(second).unwrap().key);
    let snapshot = (*x.s.develop_of(first).unwrap()).clone();
    let path = x.dir.join("denoise-models/stand-in/denoise-model.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["version"] = json!("2");
    std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    x.s.denoise_refresh_active(true);
    assert_eq!(x.s.execute("denoise.photo.info", &json!({"id":first.0})).unwrap()["model"]["available"], false);
    assert!(matches!(x.s.denoise_photo_state(first), PhotoState::Failed { unsupported: false, .. }));
    assert!(x.s.denoise_for_export(first, &snapshot).is_err());
    assert_eq!(x.s.denoise_photo_state(second), PhotoState::Ready);
    x.s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(x.dir);
}

fn watch_next_denoise_outcome(s: &mut Session) -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    s.denoise.next_outcome_ready = Some(tx);
    rx
}

#[test]
fn changing_photo_pin_rejects_a_previous_model_job_in_flight() {
    use std::sync::{Mutex, mpsc};
    let timeout = denoise_ready_timeout();
    let mut x = setup("per-photo-inflight", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    x.s.execute("denoise.settings", &json!({"auto":false})).unwrap();
    *x.s.denoise.active.as_ref().unwrap().model.lock().unwrap() = None;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let runs = x.runs.clone();
    x.s.denoise.loader = Arc::new(move |_, _| {
        entered_tx.send(()).map_err(|e| e.to_string())?;
        release_rx.lock().unwrap().recv_timeout(timeout).map_err(|e| e.to_string())?;
        Ok(Arc::new(Dim { runs: runs.clone() }) as Arc<dyn Model>)
    });
    let finished = watch_next_denoise_outcome(&mut x.s);
    x.s.execute("denoise.queue", &json!({"ids":[id.0]})).unwrap();
    x.s.execute("denoise.pump", &json!({"pace":"full"})).unwrap();
    entered_rx.recv_timeout(timeout).unwrap();
    let (product, oldkey) = x.s.denoise_running_product().unwrap();
    x.s.execute("denoise.photo.model", &json!({"id":id.0,"model":"builtin"})).unwrap();
    release_tx.send(()).unwrap();
    finished.recv_timeout(timeout).expect("cancelled worker did not report its outcome");
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert!(x.s.denoise_running_json().is_null());
    assert!(!lightcraft_denoise::product::is_current(&product, &oldkey), "cancellation during loading must prevent the old product write");
    assert_ne!(x.s.media.denoise.spec(id).map(|s| s.key.as_str()), Some(oldkey.as_str()));
    assert_eq!(x.s.denoise_made(), 0, "old model result cannot count as the new photo edit");
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    x.s.undo_step().unwrap();
    assert_eq!(x.s.develop_of(id).unwrap().enhance.denoise_model.as_ref().unwrap().id, "stand-in");
    x.s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn changing_photo_pin_discards_a_finished_result_before_the_next_pump() {
    let mut x = setup("per-photo-unpolled", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 80.0);
    x.s.execute("denoise.settings", &json!({"auto":false})).unwrap();
    let finished = watch_next_denoise_outcome(&mut x.s);
    x.s.execute("denoise.queue", &json!({"ids":[id.0]})).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Full);
    let (product, oldkey) = x.s.denoise_running_product().unwrap();
    finished.recv_timeout(denoise_ready_timeout()).expect("worker did not report its outcome");
    assert!(lightcraft_denoise::product::is_current(&product, &oldkey), "the old model successfully wrote a real product");
    x.s.execute("denoise.photo.model", &json!({"id":id.0,"model":"builtin"})).unwrap();
    x.s.denoise_pump(crate::denoise::Pace::Pause);
    assert!(x.s.denoise_running_json().is_null());
    assert_eq!(x.s.denoise_made(), 0, "a completed result for the old model must be discarded");
    assert_eq!(x.s.denoise_photo_state(id), PhotoState::Idle);
    assert_ne!(x.s.media.denoise.spec(id).map(|s| s.key.as_str()), Some(oldkey.as_str()));
    x.s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
fn changed_installed_bytes_fail_sha_verification_instead_of_using_another_model() {
    let mut x = setup("per-photo-sha", true);
    let id = photo(&x.s);
    set_amount(&mut x.s, 70.0);
    let snapshot = (*x.s.develop_of(id).unwrap()).clone();
    let path = x.dir.join("denoise-models/stand-in/model.onnx");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(path, bytes).unwrap();
    x.s.denoise_refresh_active(true);
    let (spec, _) = x.s.denoise_for_export(id, &snapshot).unwrap().unwrap();
    assert!(matches!((spec.make.unwrap())(),Err(e) if e.contains("SHA-256")));
    x.s.execute("denoise.models.select", &json!({"id":null})).unwrap();
    let (spec, _) = x.s.denoise_for_export(id, &snapshot).unwrap().unwrap();
    assert!(matches!((spec.make.unwrap())(),Err(e) if e.contains("SHA-256")), "an available BM3D default cannot replace this model");
    x.s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(x.dir);
}

/// A prepared view whose photo has a denoised picture, opened again: until the first pump has indexed the library's
/// denoised pictures, no render counts the picture, so the view's keys would look changed. The background
/// preparation waits for the index instead of building the whole view again and keeping a marker of it; once the
/// index is there, the view is recognised as prepared (spot-checked) and nothing starts.
#[test]
fn a_prepared_view_waits_for_the_denoise_index_after_reopening_and_builds_nothing() {
    let x = setup("prep-denoise-index", true);
    let (dir, mut s, runs) = (x.dir.clone(), x.s, x.runs.clone());
    // two more raw photos, so the user can step through three
    let originals = dir.join("originals");
    let more: Vec<String> = [(176, "ramp-2.dng"), (160, "ramp-3.dng")]
        .into_iter()
        .map(|(w, name)| {
            std::fs::write(originals.join(name), ramp_dng(w, 160, "RGGB")).unwrap();
            originals.join(name).to_string_lossy().to_string()
        })
        .collect();
    s.execute("library.import", &json!({"paths": more})).unwrap();
    let mut ids: Vec<(String, lightcraft_catalog::PhotoId)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id)).collect();
    ids.sort();
    let ids: Vec<lightcraft_catalog::PhotoId> = ids.into_iter().map(|(_, id)| id).collect();
    // the first photo's denoised picture made
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    set_amount(&mut s, 80.0);
    pump_until_ready(&mut s, 1);
    let denoised = |s: &Session| s.media.denoise_salt(ids[0], &s.catalog.photo(ids[0]).unwrap().develop);
    assert_ne!(denoised(&s), 0, "renders use the denoised picture");
    // the view prepared and remembered
    let b = super::preview_prep::prepare_view(&mut s, &ids);
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    let kept = s.prep.prepared.first().copied().expect("remembered");
    s.close_library().unwrap();
    drop(s);

    // opened again: the denoised pictures aren't indexed yet
    let mut s = Session::new().with_fs();
    s.set_denoise_models_dir(Some(dir.join("denoise-models")));
    s.denoise.loader = dim_loader(&runs);
    s.open_library(dir.join("library"), false).unwrap();
    assert!(s.denoise_index_pending(), "just opened");
    assert_eq!(denoised(&s), 0, "not counted by a render yet");
    let mode = crate::prep::Mode::Library;
    crate::prep::SPOT_CHECKED.with(|c| c.borrow_mut().clear());
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    assert!(s.preview_build.is_none(), "no build while the index waits");
    assert_eq!(s.prep.prepared, [kept], "nor another marker");
    assert!(crate::prep::SPOT_CHECKED.with(|c| c.borrow().is_empty()), "nothing looked at yet");

    // indexed by the pump: the same denoised picture counts again, and the view is the prepared one
    s.denoise_pump(crate::denoise::Pace::Pause);
    assert!(!s.denoise_index_pending());
    assert_ne!(denoised(&s), 0, "renders use the denoised picture again");
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(s.preview_build.is_none(), "prepared: nothing to build");
    assert_eq!(s.prep.prepared, [kept]);
    assert!(!crate::prep::SPOT_CHECKED.with(|c| c.borrow().is_empty()), "recognised as prepared and spot-checked");
    s.close_library().unwrap();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}
