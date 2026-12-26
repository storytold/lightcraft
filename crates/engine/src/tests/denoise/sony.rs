//! Optional large-file checks: the original is read only; all products live in the test directory.
use super::*;
use lightcraft_denoise::product::{self, Window};

#[test]
#[ignore = "set LC_SONY_DENOISE_RAW to a supported Sony Bayer raw"]
fn sony_denoised_export_refreshes_old_catalog_geometry_without_reload() {
    let file = std::env::var("LC_SONY_DENOISE_RAW").expect("LC_SONY_DENOISE_RAW");
    let mut x = setup("sony-export-old-catalog", true);
    x.s.execute("library.import", &json!({"paths": [file]})).unwrap();
    let id = x.s.catalog.photos().find(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path == &file)).unwrap().id;
    let profile = x.s.catalog.photo(id).unwrap().embedded_lens.as_deref().copied().expect("file profile");
    assert!(profile.sensor_ca);
    let mut settings = (*x.s.catalog.photo(id).unwrap().develop).clone();
    settings.enhance.denoise = 100.0;
    settings.optics.lens_profile = true;
    x.s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: Arc::new(settings.clone()), label: "test".into(), edited: None }).unwrap();
    let correct_key = x.s.denoise_for_export(id, &settings).unwrap().unwrap().0.key;
    x.s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: None }).unwrap();
    let stale = x.s.export_job(id, 320, 320, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8).unwrap().run();
    let old = stale.rendered.as_ref().expect("first denoised export must discover the file geometry");
    assert!(stale.loaded.as_ref().unwrap().denoised.is_some());
    assert!(stale.loaded.as_ref().unwrap().info.as_ref().unwrap().sensor_ca_applied);
    x.s.accept(&stale);
    assert_eq!(x.s.catalog.photo(id).unwrap().embedded_lens.as_deref(), Some(&profile));
    assert_eq!(x.s.denoise_for_export(id, &settings).unwrap().unwrap().0.key, correct_key);
    let tiles = x.runs.load(Ordering::Relaxed);
    let fresh = x.s.export_job(id, 320, 320, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8).unwrap().run();
    assert_eq!(old.image.data, fresh.rendered.unwrap().image.data);
    assert_eq!(x.runs.load(Ordering::Relaxed), tiles, "the corrected cache product must be reused");
    assert_eq!(*x.s.catalog.photo(id).unwrap().develop, settings);
    eprintln!("Sony first denoised export: {} pixels equal, {tiles} model tiles, product reused", old.image.data.len());
    let _ = std::fs::remove_dir_all(x.dir);
}

#[test]
#[ignore = "set LC_SONY_DENOISE_RAW to a supported Sony Bayer raw"]
fn sony_sample_denoises_corrected_samples_and_develops_a_matching_pair() {
    let file = std::env::var("LC_SONY_DENOISE_RAW").expect("LC_SONY_DENOISE_RAW");
    let bytes = std::fs::read(&file).unwrap();
    let raw = lightcraft_raw::decode(&bytes).unwrap();
    let info = raw.info();
    assert_eq!(info.cpp, 1);
    let ca = lightcraft_raw::sony_ca::SonyCa::from_info(&info).expect("supported Sony CA");
    let mut n = raw.normalized().unwrap();
    drop(raw);
    let mask = ca.apply_masked(&mut n, 0.99).unwrap();
    let (w, h) = (n.width, n.height);
    // Independent cell arithmetic for a model returning half the input. Only compare cells
    // clearly outside the soft protection ramp, including protected cells where available.
    let mut expected = Vec::new();
    let mut protected = 0;
    for y in (8..h - 8).step_by(128) {
        for x in (8..w - 8).step_by(128) {
            let mut peak = 0.0f32;
            for yy in y - 2..y + 4 {
                for xx in x - 2..x + 4 {
                    let i = yy * w + xx;
                    peak = peak.max(if mask[i] != 0 { 0.99 } else { n.data[i] });
                }
            }
            let scale = if peak >= 0.99 {
                protected += 1;
                1.0
            } else if peak < 0.96 {
                0.5
            } else {
                continue;
            };
            let i = y * w + x;
            let rgb = [n.data[i], 0.5 * (n.data[i + 1] + n.data[i + w]), n.data[i + w + 1]].map(|v| v * scale);
            expected.push((x, y, rgb));
        }
    }
    assert!(expected.len() > 100);
    drop(n);
    drop(mask);
    let dir = temp_dir("sony-ca-denoise-sample");
    let runs = Arc::new(AtomicUsize::new(0));
    let job = crate::denoise::JobSpec {
        path: file,
        read: None,
        product: dir.join("corrected.lcdn"),
        key: "sony-ca-test-v1".into(),
        sony_ca: true,
        manifest: manifest("stand-in"),
        onnx: dir.join("unused.onnx"),
        model: Default::default(),
        loader: dim_loader(&runs),
        warm_model: Default::default(),
        parallel: 2,
        run_on: RunOn::Cpu,
        hot_pixels: None,
    };
    assert_eq!(crate::denoise::make_product(&job, None), Ok(true));
    assert_eq!(crate::denoise::make_product(&job, None), Ok(false));
    let cached = product::read(&job.product, &job.key, 1).unwrap();
    assert_eq!((cached.width, cached.height), (w, h));
    let mut worst = 0.0f32;
    for (x, y, want) in &expected {
        for (a, b) in cached.data[y * w + x].into_iter().zip(want) {
            // Cache stores half floats; permit only its quantization plus tile arithmetic.
            let error = (a - b).abs();
            worst = worst.max(error);
            assert!(error < 0.001 * b.abs().max(0.05), "at {x},{y}: {a} != {b}");
        }
    }
    drop(cached);
    let spec = crate::media::DenoiseSpec { product: job.product.clone(), key: job.key.clone(), sony_ca: true, make: None, prepare: None };
    {
        let with = crate::media::RawDecode { sony_ca: true, ..Default::default() };
        let (plain, twin, source) = crate::files::load_vec_pair(bytes.clone(), 900, &spec, with).unwrap();
        assert!(source.sensor_ca_applied);
        let twin = twin.unwrap();
        assert_eq!((plain.width, plain.height), (twin.width, twin.height));
        assert!(twin.data.iter().flatten().all(|v| v.is_finite()));
        assert!(plain.data.iter().zip(&twin.data).any(|(a, b)| (a[1] - b[1]).abs() > 1e-3));
        let (ordinary, _) = crate::files::load_bytes_decoded(&bytes, 900, with).unwrap();
        assert_eq!(plain.data, ordinary.data, "loading a denoised twin must not apply CA twice to the plain development");
    }
    let (_, wrong, _) = crate::files::load_vec_pair(bytes, 300, &spec, Default::default()).unwrap();
    assert!(wrong.is_none(), "a corrected product cannot stand in for an uncorrected render");
    // Exercise a window read as well as the full read used for numerical comparison.
    assert!(product::read_window(&job.product, &job.key, Some(Window { x: 12, y: 12, width: 32, height: 32 }), 2, None).is_ok());
    eprintln!(
        "Sony denoise: {} cells checked, {protected} protected, max camera-RGB error {worst}, {} tiles",
        expected.len(),
        runs.load(Ordering::Relaxed)
    );
    let _ = std::fs::remove_dir_all(dir);
}
