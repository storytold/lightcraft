use super::*;
use crate::media::{DecodedSource, SourceLevel};
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;

fn fixture(stored: Option<EmbeddedLens>, read: Option<EmbeddedLens>) -> (Session, PhotoId) {
    let mut s = Session::new();
    let id = PhotoId(1);
    // the file's CA map is requested by Remove Chromatic Aberration
    let mut photo = with_lens(raw(1, "50mm F1.4", true), stored, true);
    Arc::make_mut(&mut photo.develop).optics.remove_ca = true;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_loader =
        Some(Arc::new(move |_, _, _| Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, relative_wb: true, lens: read, ..Default::default() }))));
    (s, id)
}

fn file_lens() -> EmbeddedLens {
    EmbeddedLens { source: LensSource::File, sensor_ca: true, ..lens(-0.02) }
}

#[test]
fn decoded_file_profile_replaces_stale_catalog_without_changing_edits() {
    let read = file_lens();
    for stored in [None, Some(lens(-0.1)), Some(EmbeddedLens { sensor_ca: false, ..read })] {
        let (mut s, id) = fixture(stored, Some(read));
        let before = s.catalog.photo(id).unwrap().clone();
        let job = s.render_job(id, 8, 8, false, true).unwrap();
        let result = job.run();
        assert!(result.rendered.is_ok());
        s.accept(&result);
        let after = s.catalog.photo(id).unwrap();
        assert_eq!(after.embedded_lens.as_deref().copied(), Some(read), "decoder facts must drive the Optics panel");
        assert_eq!(after.develop, before.develop);
        assert_eq!(after.edited, before.edited);
        assert!(s.undo.is_empty());
        assert_eq!(s.pending_log.iter().filter(|op| matches!(op, Op::SetEmbeddedLens { .. })).count(), 1);
        let log_len = s.pending_log.len();
        s.accept(&result);
        assert_eq!(s.pending_log.len(), log_len, "no repeated system writes");
    }
}

#[test]
fn sony_baked_shading_retires_old_database_vignetting_on_decode() {
    let database = EmbeddedLens {
        vignette: Some(lightcraft_develop::EmbeddedVignette { k: [0.2, 0.0, 0.0, 0.0, 0.0].into(), ..Default::default() }),
        ..lens(-0.1)
    };
    for stored in [database, EmbeddedLens { warp: None, ..database }] {
        let (mut s, id) = fixture(Some(stored), None);
        s.media.file_loader = Some(Arc::new(|_, _, _| {
            Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, relative_wb: true, sony_baked_shading: true, ..Default::default() }))
        }));
        let before = s.catalog.photo(id).unwrap().develop.clone();
        let job = s.render_job(id, 8, 8, false, true).unwrap();
        let header = job.info.clone();
        let result = job.run();
        assert!(result.rendered.is_ok());
        let expected = stored.warp.map(|_| EmbeddedLens { vignette: None, ..stored });
        assert_eq!(result.loaded.as_ref().unwrap().info_or(header).lens, expected);
        s.accept(&result);
        assert_eq!(lens_of(&s, id), expected);
        assert_eq!(s.catalog.photo(id).unwrap().develop, before);
        assert!(s.undo.is_empty());
    }
}

#[test]
fn remote_decoded_lens_updates_catalog_without_a_local_pixel_cache_or_edit() {
    for stored in [None, Some(lens(-0.1)), Some(EmbeddedLens { sensor_ca: false, ..file_lens() })] {
        let (mut s, id) = fixture(stored, Some(file_lens()));
        let before = s.catalog.photo(id).unwrap().clone();
        let mut result = s.render_job(id, 8, 8, false, true).unwrap().run();
        result.file_lens = Some(crate::media::FileLensFact::Profile(Box::new(file_lens())));
        result.loaded = None;
        s.accept(&result);
        let after = s.catalog.photo(id).unwrap();
        assert_eq!(after.embedded_lens.as_deref().copied(), Some(file_lens()));
        assert_eq!(after.develop, before.develop);
        assert_eq!(after.edited, before.edited);
        assert!(s.undo.is_empty());
        assert!(!s.media.has_source(id, SourceLevel::Thumb), "metadata must not fabricate a decoded source");
        let count = s.pending_log.len();
        s.accept(&result);
        assert_eq!(s.pending_log.len(), count);
    }
}

#[test]
fn remote_lens_rejects_failed_unidentified_quick_database_and_stale_results() {
    for change in 0..5 {
        let (mut s, id) = fixture(None, Some(file_lens()));
        let mut result = s.render_job(id, 8, 8, false, true).unwrap().run();
        result.file_lens = Some(crate::media::FileLensFact::Profile(Box::new(file_lens())));
        result.loaded = None;
        match change {
            0 => result.rendered = Err("worker failed".into()),
            1 => result.source_key = None,
            2 => result.quick = Some(crate::media::QuickSource::Cached),
            3 => result.file_lens = Some(crate::media::FileLensFact::Profile(Box::new(lens(-0.2)))),
            _ => {
                s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.3))) }).unwrap();
            }
        }
        let before = lens_of(&s, id);
        s.accept(&result);
        assert_eq!(lens_of(&s, id), before, "change {change}");
    }
}

#[test]
fn synchronous_and_batch_sources_learn_file_profiles_even_when_optics_is_off() {
    for batch in [false, true] {
        let (mut s, id) = fixture(None, Some(file_lens()));
        let mut settings = (*s.catalog.photo(id).unwrap().develop).clone();
        settings.optics.lens_profile = false;
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(settings.clone()), label: "test".into(), edited: None }).unwrap();
        if batch {
            assert!(s.sources_with(&[(id, None)], SourceLevel::Thumb)[0].1.is_ok());
        } else {
            s.source_now(id, SourceLevel::Thumb).unwrap();
        }
        assert_eq!(lens_of(&s, id), Some(file_lens()));
        assert_eq!(*s.catalog.photo(id).unwrap().develop, settings, "learning must not enable corrections");
    }
}

#[test]
fn missing_database_proxy_and_stale_results_cannot_replace_file_facts() {
    for read in [None, Some(lens(-0.2))] {
        let (mut s, id) = fixture(Some(file_lens()), read);
        s.source_now(id, SourceLevel::Thumb).unwrap();
        assert_eq!(lens_of(&s, id), Some(file_lens()));
        assert!(s.pending_log.is_empty());
    }
    let (mut s, id) = fixture(None, Some(file_lens()));
    let mut result = s.render_job(id, 8, 8, false, true).unwrap().run();
    let loaded = result.loaded.as_mut().unwrap();
    loaded.from_proxy = true;
    s.accept(&result);
    assert_eq!(lens_of(&s, id), None, "offline proxies cannot establish current original-file facts");
    result.loaded = Some(DecodedSource { from_proxy: false, ..result.loaded.take().unwrap() });
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.3))) }).unwrap();
    s.accept(&result);
    assert_eq!(lens_of(&s, id), Some(lens(-0.3)), "a result for an obsolete source identity is ignored");
}

#[test]
fn learning_sensor_stages_changes_every_display_cache_key() {
    let (mut s, id) = fixture(None, Some(file_lens()));
    let keys = |s: &mut Session| {
        let render = s.render_job(id, 800, 600, false, true).unwrap().key;
        let thumb = s.thumb_job(id, 256).unwrap().cache.unwrap().1;
        let p = s.catalog.photo(id).unwrap().clone();
        (render, thumb, Session::variant_key(&p, &p.develop, 128, 0), s.view_key(&p, true))
    };
    let before = keys(&mut s);
    s.source_now(id, SourceLevel::Thumb).unwrap();
    let after = keys(&mut s);
    assert_ne!(before.0, after.0, "render");
    assert_ne!(before.1, after.1, "thumbnail");
    assert_ne!(before.2, after.2, "variant");
    assert_ne!(before.3, after.3, "view");
}

#[test]
fn first_export_requests_profile_stages_even_with_old_import_facts() {
    let (mut s, id) = fixture(None, Some(file_lens()));
    s.media.file_loader = Some(Arc::new(|_, _, with| {
        assert!(with.sony_ca, "the decoder, not stale catalog metadata, decides support");
        Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, relative_wb: true, lens: Some(file_lens()), sensor_ca_applied: true, ..Default::default() }))
    }));
    let job = s.export_job(id, 8, 8, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8).unwrap();
    assert!(job.run().rendered.is_ok());
}

#[test]
fn requested_stages_do_not_reload_sources_without_those_capabilities() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (mut s, id) = fixture(None, None);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, relative_wb: true, ..Default::default() }))
    }));
    s.source_now(id, SourceLevel::Thumb).unwrap();
    s.source_now(id, SourceLevel::Thumb).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn conditional_ca_request_keeps_an_ordinary_denoise_product() {
    let (mut s, id) = fixture(None, None);
    let mut job = s.render_job(id, 8, 8, false, true).unwrap();
    let crate::media::SourceRef::File { denoise, .. } = &mut job.source else { panic!("file source") };
    let spec = crate::media::DenoiseSpec {
        product: "unused-product".into(),
        key: "test".into(),
        sony_ca: false,
        make: Some(Arc::new(|| Ok(true))),
        prepare: None,
    };
    *denoise = Some((
        Box::new(spec),
        Arc::new(|_, _, _, with| {
            assert!(with.sony_ca, "requested, but not supported on this file");
            Ok((Rgb32f::new(8, 8), Some(Rgb32f::new(8, 8)), SourceInfo { raw: true, ..Default::default() }))
        }),
    ));
    let result = job.run();
    assert!(result.rendered.is_ok(), "{:?}", result.rendered.as_ref().err());
    let loaded = result.loaded.unwrap();
    assert!(loaded.denoised.is_some());
    assert!(loaded.fits_sony_ca(true));
}

#[test]
fn changed_denoise_geometry_is_rejected_with_a_retry_explanation() {
    let (mut s, id) = fixture(None, Some(file_lens()));
    let mut job = s.render_job(id, 8, 8, false, true).unwrap();
    let crate::media::SourceRef::File { denoise, .. } = &mut job.source else { panic!("file source") };
    let spec = crate::media::DenoiseSpec {
        product: "unused-product".into(),
        key: "old-catalog".into(),
        sony_ca: false,
        make: Some(Arc::new(|| Ok(true))),
        prepare: None,
    };
    *denoise = Some((
        Box::new(spec),
        Arc::new(|_, _, _, _| {
            Ok((Rgb32f::new(8, 8), None, SourceInfo { raw: true, sensor_ca_applied: true, lens: Some(file_lens()), ..Default::default() }))
        }),
    ));
    let result = job.run();
    let error = result.rendered.as_ref().err().expect("must not silently export without denoise");
    assert!(error.contains("Sony CA geometry changed"), "{error}");
}

/// An export that reads a raw's own lens data for the first time denoises another picture than the library's older facts
/// asked for. That source is not kept for the views, but what it says about the file is.
#[test]
fn a_source_with_another_denoised_picture_still_teaches_the_files_profile() {
    let (mut s, id) = fixture(None, Some(file_lens()));
    let mut result = s.render_job(id, 8, 8, false, true).unwrap().run();
    let loaded = result.loaded.as_mut().unwrap();
    loaded.denoised = Some(Arc::new(crate::media::Twin::new(Arc::new(Rgb32f::new(8, 8)))));
    s.accept(&result);
    assert_eq!(lens_of(&s, id), Some(file_lens()));
    assert!(!s.media.has_source(id, SourceLevel::Thumb), "its denoised picture is not the one the photo's views use");
}

#[test]
fn a_remote_decode_can_report_shading_the_camera_already_corrected() {
    let vignette = lightcraft_develop::EmbeddedVignette { k: [0.2, 0.0, 0.0, 0.0, 0.0].into(), ..Default::default() };
    let database = EmbeddedLens { vignette: Some(vignette), ..lens(-0.1) };
    let (mut s, id) = fixture(Some(database), None);
    let mut result = s.render_job(id, 8, 8, false, true).unwrap().run();
    result.file_lens = Some(crate::media::FileLensFact::SonyCaptureShading);
    result.loaded = None;
    s.accept(&result);
    assert_eq!(lens_of(&s, id), Some(EmbeddedLens { vignette: None, ..database }));
}

/// A profile chosen by hand (issue #1049) stays over the file's own correction, but not on top of what the decode
/// already did: with the file's CA map applied it gives its geometry without its colour offsets.
#[test]
fn a_chosen_profile_stays_and_does_not_repeat_the_files_ca() {
    let mut chosen = EmbeddedLens { source: LensSource::Chosen, ..lens(-0.1) };
    if let Some(warp) = &mut chosen.warp {
        warp.planes[0][0] = 1.01;
    }
    let (mut s, id) = fixture(Some(chosen), None);
    s.media.file_loader = Some(Arc::new(|_, _, with| {
        let info = SourceInfo { raw: true, relative_wb: true, lens: Some(file_lens()), sensor_ca_applied: with.sony_ca, ..Default::default() };
        Ok((Rgb32f::new(8, 8), info))
    }));
    let lens_with = |s: &mut Session, ca: bool| {
        let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
        d.optics.remove_ca = ca;
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(d), label: "test".into(), edited: None }).unwrap();
        let job = s.render_job(id, 8, 8, false, true).unwrap();
        let header = job.info.clone();
        let result = job.run();
        s.accept(&result);
        result.loaded.unwrap().info_or(header).lens.unwrap()
    };
    let green = chosen.warp.unwrap().planes[1];
    let on = lens_with(&mut s, true);
    assert_eq!((on.source, on.warp.unwrap().planes), (LensSource::Chosen, [green; 3]));
    let kept = lens_of(&s, id).unwrap();
    assert_eq!(kept, EmbeddedLens { sensor_ca: true, ..chosen }, "the choice stays, and says the file has a CA map");
    let off = lens_with(&mut s, false);
    assert_eq!(off.warp, chosen.warp, "without the file's map the profile's own colour offsets apply");
}

/// The White Balance Selector loads photos on a path of its own: what its decode finds in the file is recorded there too,
/// and pixels with the file's CA map applied don't stand in once Remove Chromatic Aberration is off.
#[test]
fn the_white_balance_selector_learns_the_files_profile_and_follows_its_ca_switch() {
    for loupe in [false, true] {
        let (mut s, id) = fixture(None, Some(file_lens()));
        s.media.file_loader = Some(Arc::new(|_, _, with| {
            let info = SourceInfo { raw: true, relative_wb: true, lens: Some(file_lens()), sensor_ca_applied: with.sony_ca, ..Default::default() };
            Ok((Rgb32f::new(8, 8), info))
        }));
        s.wb_source_now(id, false).unwrap();
        assert!(lens_of(&s, id).is_none() && !s.media.has_source(id, SourceLevel::Preview), "a query records nothing and keeps nothing");
        if loupe {
            let job = s.wb_load_job(id).unwrap();
            s.wb_finish_load(job.load()).unwrap();
        } else {
            s.wb_source_now(id, true).unwrap();
        }
        assert_eq!(lens_of(&s, id), Some(file_lens()));
        assert!(s.wb_source_cached(id).is_some(), "the pick and the loupe read what loaded");
        let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
        d.optics.remove_ca = false;
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(d), label: "test".into(), edited: None }).unwrap();
        assert!(s.wb_source_cached(id).is_none(), "another decode");
    }
}
