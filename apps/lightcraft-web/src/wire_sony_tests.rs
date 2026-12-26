use super::*;

fn job() -> WireJob {
    let mut session = lightcraft_engine::Session::with_demo();
    let id = session.visible_cloned()[0];
    let mut job = WireJob::from_job(&session.thumb_job(id, 256).unwrap(), false, "Sony");
    job.origin = Source::File { path: "web/test.arw".into() };
    job.lens = None;
    job.thumb = None;
    let optics = &mut Arc::make_mut(&mut job.settings).optics;
    (optics.lens_profile, optics.remove_ca) = (true, true);
    job
}

#[test]
fn stale_catalog_does_not_hide_worker_decode_requests_and_vignetting_is_the_renders() {
    let mut job = job();
    assert!(job.wants_sony_ca());
    let full = job.source_key();
    // profile vignetting (Sony's remaining gain included) is applied by the render, not the decode
    Arc::make_mut(&mut job.settings).optics.profile_vignetting = 50.0;
    assert_eq!(job.source_key(), full);
    job.lens = Some(EmbeddedLens { sensor_ca: true, ..Default::default() });
    assert_eq!(job.source_key(), full, "capabilities must come from the file, not the catalog");
    // the file's CA map follows Remove Chromatic Aberration and the Optics section
    Arc::make_mut(&mut job.settings).optics.remove_ca = false;
    assert!(!job.wants_sony_ca());
    assert_ne!(job.source_key(), full);
    Arc::make_mut(&mut job.settings).optics.remove_ca = true;
    Arc::make_mut(&mut job.settings).set_section_enabled("optics", false);
    assert!(!job.wants_sony_ca());
    assert_ne!(job.source_key(), full);
}

#[test]
fn conditional_ca_request_does_not_reject_non_sony_worker_previews_with_denoise() {
    let mut job = job();
    Arc::make_mut(&mut job.settings).enhance.denoise = 50.0;
    let mut worker = WorkerCore::default();
    assert!(worker.render(&job, Some(&crate::store::png_bytes(64, 48))).is_ok());
}

#[test]
fn worker_lens_reply_is_optional_bounded_and_file_only() {
    let lens = EmbeddedLens { sensor_ca: true, ..Default::default() };
    let text = serde_json::to_string(&lens).unwrap();
    assert_eq!(file_lens_reply(Some(&text), false, true), Some(FileLensFact::Profile(Box::new(lens))));
    assert!(file_lens_reply(Some(&text), false, false).is_none());
    assert!(file_lens_reply(None, false, true).is_none());
    assert!(file_lens_reply(Some("broken json"), false, true).is_none());
    assert!(file_lens_reply(Some(&" ".repeat(16385)), false, true).is_none());
    let db = EmbeddedLens { source: lightcraft_engine::develop::LensSource::Database, ..lens };
    assert!(file_lens_reply(Some(&serde_json::to_string(&db).unwrap()), false, true).is_none());
    let mixed = EmbeddedLens {
        source: lightcraft_engine::develop::LensSource::FileWithDatabaseShading,
        vignette: Some(Default::default()),
        vignette_render_only: true,
        ..lens
    };
    assert_eq!(file_lens_reply(Some(&serde_json::to_string(&mixed).unwrap()), false, true), Some(FileLensFact::Profile(Box::new(lens))));
    let geometry = EmbeddedLens {
        source: lightcraft_engine::develop::LensSource::FileWithDatabaseGeometry,
        warp: Some(Default::default()),
        sensor_ca: true,
        ..lens
    };
    assert_eq!(file_lens_reply(Some(&serde_json::to_string(&geometry).unwrap()), false, true), Some(FileLensFact::Profile(Box::new(lens))));
    // no profile, but the camera corrected the vignetting itself
    assert_eq!(file_lens_reply(None, true, true), Some(FileLensFact::SonyCaptureShading));
    assert!(file_lens_reply(None, true, false).is_none());
}

#[test]
fn rendered_file_cannot_echo_catalog_lens_as_decoder_evidence() {
    let mut job = job();
    job.lens = Some(EmbeddedLens { sensor_ca: true, ..Default::default() });
    let mut worker = WorkerCore::default();
    let (_, lens) = worker.render_with_file_lens(&job, Some(&crate::store::png_bytes(64, 48))).unwrap();
    assert!(lens.is_none());
    assert!(worker.render_with_file_lens(&job, None).unwrap().1.is_none());
}

#[test]
#[ignore = "set LC_SONY_WORKER_RAW to a supported Sony raw with CA or shading"]
fn sony_worker_file_lens_round_trip_refreshes_an_old_catalog_without_transferring_pixels() {
    use lightcraft_engine::catalog::{MediaKind, Op, Photo, PhotoId};
    use lightcraft_engine::media::RenderResult;
    let path = std::env::var("LC_SONY_WORKER_RAW").expect("LC_SONY_WORKER_RAW");
    let bytes = std::fs::read(path).unwrap();
    let hash = crate::store::content_hash(&bytes);
    let name = crate::store::original_path(&hash, "sample.arw");
    let header = lightcraft_engine::files::probe_bytes(&name, &bytes).unwrap();
    let expected = header.embedded_lens.unwrap();
    assert!(expected.sensor_ca || expected.vignette.is_some());
    let store = crate::store::Originals::default();
    store.insert(&hash, Arc::from(bytes.clone()));
    let mut session = lightcraft_engine::Session::new();
    store.install(&mut session);
    let id = PhotoId(1);
    let mut photo = Photo::new(id, Source::File { path: name }, "sample.arw", "ARW", header.width, header.height, "");
    photo.kind = MediaKind::Raw;
    let optics = &mut Arc::make_mut(&mut photo.develop).optics;
    (optics.lens_profile, optics.remove_ca) = (true, true);
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let settings = session.catalog.photo(id).unwrap().develop.clone();
    let job = session.render_job(id, 256, 256, false, true).unwrap();
    let wire: WireJob = serde_json::from_str(&serde_json::to_string(&WireJob::from_job(&job, false, "Sony")).unwrap()).unwrap();
    let mut worker = WorkerCore::default();
    let (rendered, lens) = worker.render_with_file_lens(&wire, Some(&bytes)).unwrap();
    assert_eq!(lens, Some(FileLensFact::Profile(Box::new(expected))));
    assert_eq!(worker.render_with_file_lens(&wire, None).unwrap().1, lens, "cached decoded originals retain their facts");
    let reply = serde_json::to_string(&expected).unwrap();
    let result = RenderResult {
        request_id: job.request_id,
        source_key: job.source_key,
        photo: id,
        level: job.level,
        key: job.key,
        rendered: Ok(rendered),
        gpu_fallback: None,
        loaded: None,
        file_lens: file_lens_reply(Some(&reply), false, true),
        quick: None,
        display: None,
        frame: None,
        slide_photo: None,
    };
    session.accept(&result);
    assert_eq!(session.catalog.photo(id).unwrap().embedded_lens.as_deref(), Some(&expected));
    assert_eq!(session.catalog.photo(id).unwrap().develop, settings);
    assert!(!session.media.has_source(id, job.level));
    assert_ne!(session.render_job(id, 256, 256, false, true).unwrap().key, job.key, "the UI must repaint with the newly learned capabilities");
}

#[test]
#[ignore = "set LC_SONY_WORKER_RAW to a supported Sony raw with CA or shading"]
fn sony_worker_without_catalog_profile_matches_native_decode_and_reuses_matching_sources() {
    let path = std::env::var("LC_SONY_WORKER_RAW").expect("LC_SONY_WORKER_RAW");
    let bytes = std::fs::read(&path).unwrap();
    let mut job = job();
    let mut worker = WorkerCore::default();
    let mut applied_ca = false;
    for amount in [100.0, 50.0, 0.0] {
        Arc::make_mut(&mut job.settings).optics.profile_vignetting = amount;
        let with = lightcraft_engine::media::RawDecode { sony_ca: true, outliers: job.settings.removes_hot_pixels(), ..Default::default() };
        let (image, info) = lightcraft_engine::files::load_bytes_decoded(&bytes, job.max_edge, with).unwrap();
        applied_ca |= info.sensor_ca_applied;
        assert!(info.lens.is_some_and(|l| l.sensor_ca || l.vignette.is_some()));
        let source = DecodedSource::new(Arc::new(image), Some(info));
        let expected = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info()), &job.settings, &job.request());
        let actual = worker.render(&job, Some(&bytes)).unwrap();
        assert_eq!(actual.image.data, expected.image.data, "amount {amount}");
        assert_eq!(worker.render(&job, None).unwrap().image.data, actual.image.data, "reuse source at {amount}");
    }
    Arc::make_mut(&mut job.settings).optics.profile_vignetting = 100.0;
    let optics = &mut Arc::make_mut(&mut job.settings).optics;
    (optics.lens_profile, optics.remove_ca) = (false, false);
    let with = lightcraft_engine::media::RawDecode { outliers: job.settings.removes_hot_pixels(), ..Default::default() };
    let (image, info) = lightcraft_engine::files::load_bytes_decoded(&bytes, job.max_edge, with).unwrap();
    let source = DecodedSource::new(Arc::new(image), Some(info));
    let expected = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info()), &job.settings, &job.request());
    assert_eq!(worker.render(&job, Some(&bytes)).unwrap().image.data, expected.image.data);
    let optics = &mut Arc::make_mut(&mut job.settings).optics;
    (optics.lens_profile, optics.remove_ca) = (true, true);
    Arc::make_mut(&mut job.settings).enhance.denoise = 50.0;
    let with_denoise = worker.render(&job, None);
    if applied_ca {
        assert!(with_denoise.err().unwrap().contains("unavailable in browser previews"));
    } else {
        assert!(with_denoise.is_ok(), "a conditional CA request must not reject a file without CA");
    }
}
