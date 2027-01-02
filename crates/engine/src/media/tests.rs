use super::*;
use std::time::Duration;

#[test]
fn releasing_cold_sources_keeps_the_pinned_and_in_use_photos() {
    let mut media = MediaCache::default();
    media.set_budget(1 << 20);
    media.set_full_capacity(3);
    let (pinned, active, cold) = (PhotoId(1), PhotoId(2), PhotoId(3));
    let levels = [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full];
    for id in [pinned, active, cold] {
        for level in levels {
            media.insert(id, level, Arc::new(Rgb32f::new(8, 8)));
        }
    }
    media.need_full_source(pinned);
    media.finish_full_source_frame(true);
    let key = Hash128(1);
    let generation = media.rendered.generation();
    assert!(media.rendered.put_at(generation, key, Arc::new(Rgba8::new(8, 8))));
    let before = media.held();
    let budget = media.budget();

    media.release_cold_sources(|id| id == active);

    for level in levels {
        assert!(media.has_source(pinned, level));
        assert!(media.has_source(active, level));
        assert!(!media.has_source(cold, level));
    }
    assert!(media.held() < before);
    assert!(media.rendered.get_at(generation, key).is_some());
    assert_eq!(media.budget(), budget);
}

/// Decoded raws hold the colours of the camera profile they were developed with: once the profiles are others, none is
/// reused (issue #6670), and one whose decode began before is not kept. Other files have no camera profile.
#[test]
fn new_camera_profiles_leave_no_raw_decoded_with_the_old_ones() {
    let mut media = MediaCache::default();
    let (raw, jpeg, late) = (PhotoId(1), PhotoId(2), PhotoId(3));
    let levels = [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full];
    media.set_full_capacity(3);
    let now = crate::camera_profiles::profiles_key();
    let decoded = |raw: bool, profiles: u64| {
        let info = SourceInfo { raw, ..Default::default() };
        DecodedSource { profiles, ..DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(info)) }
    };
    for level in levels {
        media.insert_source(raw, level, decoded(true, now));
        media.insert_source(jpeg, level, decoded(false, now));
        media.insert_source(late, level, decoded(true, !now));
    }
    let held = |media: &MediaCache, id| levels.map(|level| media.has_source(id, level));
    assert_eq!([raw, jpeg, late].map(|id| held(&media, id)), [[true; 3], [true; 3], [false; 3]], "the decode of `late` began with others");
    media.follow_profiles(!now);
    assert_eq!([raw, jpeg].map(|id| held(&media, id)), [[false; 3], [true; 3]], "other profiles");
}

/// A loupe job with a display fit returns its image shrunk to the drawn size, aspect kept;
/// a draft, and a render no larger than the drawn size, are left as rendered.
#[test]
fn a_display_fit_shrinks_the_loupe_render_to_the_drawn_size() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let plain = s.loupe_job(id, 1024, 1024, true).unwrap().run().rendered.unwrap().image;
    let long = plain.width.max(plain.height);
    assert!(long >= 600, "the demo renders at least 600 px at 1024: {long}");
    let fitted = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400).run().rendered.unwrap().image;
    assert_eq!(fitted.width.max(fitted.height), 400, "{}x{}", fitted.width, fitted.height);
    let aspect = |i: &Rgba8| i.width as f32 / i.height as f32;
    assert!((aspect(&fitted) - aspect(&plain)).abs() < 0.02, "aspect kept");
    let draft = s.loupe_job(id, 1024, 1024, true).unwrap().draft().with_display_fit(400, 400).run().rendered.unwrap().image;
    assert_eq!(draft.width.max(draft.height), long, "a draft is not shrunk");
    let same = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(plain.width, plain.height).run().rendered.unwrap().image;
    assert_eq!((same.width, same.height), (plain.width, plain.height), "no larger than drawn: left as rendered");
    let a = s.loupe_job(id, 1024, 1024, true).unwrap();
    let b = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400);
    assert_ne!(a.key, b.key, "the fit is part of the result key");
}

/// An explicit source edge (the user's Preview size): a cached view that covers the drawn size but
/// is smaller than that edge is not the render (a 2560 px view for a 3840 px request drawn at
/// 1920 px); a view that reaches the edge still is.
#[test]
fn a_cached_view_below_an_explicit_source_edge_is_not_used() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let job = s.loupe_job(id, 3840, 3840, true).unwrap().with_display_fit(1920, 1920);
    let (cache, key) = job.view_cache.clone().expect("the loupe keeps its view");
    assert!(cache.put_at(job.cache_generation, key, Arc::new(Rgba8::from_fn(2560, 1707, |_, _| [128, 128, 128, 255]))));
    assert!(job.cached_view().is_some(), "without an explicit edge, covering the display fit is enough");
    let explicit = job.clone().with_source_edge(3840);
    assert!(job.has_cached_view() && !explicit.has_cached_view(), "the same, told from its size");
    assert!(explicit.cached_view().is_none(), "a 2560 px view must not satisfy an explicit 3840 px edge through the display fit");
    assert!(cache.put_at(job.cache_generation, key, Arc::new(Rgba8::from_fn(3840, 2560, |_, _| [128, 128, 128, 255]))));
    assert!(explicit.cached_view().is_some(), "a view that reaches the explicit edge is reused");
}

#[test]
fn renders_know_the_original_size_whichever_level_they_come_from() {
    // issue #960: noise reduction works in the original's pixels, so a grid cell drawn from the
    // 512-px thumbnail level denoises like a scaled-down export
    let p = Photo::new(PhotoId(1), Source::File { path: "/photos/a.ARW".into() }, "a.ARW", "ARW", 6000, 4000, "");
    assert_eq!(source_info(&p).native_long, Some(6000));
    assert_eq!(source_info(&p).native_size, Some((6000, 4000)));
    let decoded = SourceInfo { raw: true, as_shot_temp: 4800.0, ..Default::default() };
    let thumb = DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(decoded.clone()));
    let info = thumb.info_or(source_info(&p));
    assert_eq!(info, SourceInfo { native_long: Some(6000), native_size: Some((6000, 4000)), ..decoded }, "the decoder's facts, the catalog's size");
    let unknown = Photo::new(PhotoId(2), Source::File { path: "/photos/b.jpg".into() }, "b.jpg", "JPEG", 0, 0, "");
    assert_eq!(source_info(&unknown).native_long, None);
    assert_eq!(source_info(&unknown).native_size, None);
    assert_eq!(source_info(&Photo::new(PhotoId(3), Source::Demo { scene: 0 }, "d", "ARW", 600, 400, "")).native_long, None);
}

#[test]
fn denoise_mix_is_reserved_before_the_source_enters_the_cache() {
    let mut plain = Rgb32f::new(8, 8);
    plain.data.fill([1.0; 3]);
    let mut source = DecodedSource::new(Arc::new(plain), None);
    source.denoised = Some(Arc::new(Twin::new(Arc::new(Rgb32f::new(8, 8)))));
    let reserved = source.bytes();
    assert!(reserved >= 3 * 8 * 8 * 12);
    assert_eq!(source.image_for(0.5).data[0], [0.5; 3]);
    assert_eq!(source.bytes(), reserved, "creating a mix cannot evade the LRU's recorded cost");
    let _ = source.image_for(0.25);
    assert_eq!(source.bytes(), reserved, "changing Amount replaces the reserved mix");
}

/// A source whose pixels vary, with a clearly brighter denoised twin.
fn twinned_source() -> DecodedSource {
    let plain = Rgb32f::from_fn(16, 8, |x, _| [x as f32 / 64.0; 3]);
    let denoised = Rgb32f::from_fn(16, 8, |x, _| [x as f32 / 64.0 + 0.5; 3]);
    let mut source = DecodedSource::new(Arc::new(plain), None);
    source.denoised = Some(Arc::new(Twin::new(Arc::new(denoised))));
    source
}

#[test]
fn a_new_denoise_amount_reuses_the_unused_mix_buffer() {
    let source = twinned_source();
    let first = source.image_for(0.5);
    let pixels = first.data.as_ptr();
    let old = Arc::downgrade(&first);
    drop(first);
    let next = source.image_for(0.25);
    assert_eq!(next.data.as_ptr(), pixels, "the old mix is gone before the new one needs a buffer");
    assert!(old.upgrade().is_none());
    assert!(!old.ptr_eq(&Arc::downgrade(&next)), "a stage cache must not take the new mix for the old one");
    assert_eq!(next.data[0], [0.125; 3], "blended from the plain picture, not the old mix");
    assert!(Arc::ptr_eq(&next, &source.image_for(0.25)));
}

#[test]
fn a_held_denoise_mix_keeps_its_pixels_when_the_amount_changes() {
    let source = twinned_source();
    let held = source.image_for(0.5);
    let next = source.image_for(0.25);
    assert_eq!(held.data[0], [0.25; 3]);
    assert_eq!(next.data[0], [0.125; 3]);
}

#[test]
fn stages_cached_for_one_denoise_amount_are_not_served_for_another() {
    use lightcraft_pipeline::render_cached;
    let source = twinned_source();
    let (info, settings, req) = (SourceInfo::default(), DevelopSettings::default(), RenderRequest::fit(16, 8));
    let cache = StageCache::default();
    let first = render_cached(&source.image_for(0.75), &info, &settings, &req, &cache).image;
    let then = source.image_for(0.25);
    let cached = render_cached(&then, &info, &settings, &req, &cache).image;
    assert!(cached == render_cached(&then, &info, &settings, &req, &StageCache::default()).image);
    assert!(cached != first);
}

fn camera_color_with_spare_tables() -> lightcraft_pipeline::CameraColor {
    let table = || lightcraft_raw::profile::HsvTable {
        hue_divisions: 1,
        sat_divisions: 2,
        val_divisions: 1,
        data: {
            let mut data = Vec::with_capacity(128);
            data.extend([[0.0, 1.0, 1.0]; 2]);
            data
        },
        srgb_value: false,
    };
    let mut tags = lightcraft_raw::ColorData::default();
    tags.profile.hue_sat_map = [Some(table()), Some(table())];
    tags.profile.look_table = Some(table());
    lightcraft_pipeline::CameraColor { tags, developed_for: lightcraft_color::D65 }
}

#[test]
fn retained_camera_color_counts_spare_table_capacity() {
    let mut color = camera_color_with_spare_tables();
    let mut points = Vec::with_capacity(64);
    points.extend([[0.0, 0.0], [1.0, 1.0]]);
    color.tags.profile.tone_curve = Some(lightcraft_raw::profile::ToneCurve { points });
    color.tags.kelvin_presets =
        lightcraft_raw::kelvin_presets::KelvinPresets::new([(2500.0, [1.0, 1.0, 3.0]), (4500.0, [2.0, 1.0, 2.0]), (6500.0, [3.0, 1.0, 1.0])]);
    assert!(color.tags.kelvin_presets.is_some());
    let mut source = DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(SourceInfo::default()));
    let before = source.bytes();
    source.info.as_mut().unwrap().camera_color = Some(Arc::new(color));
    let retained = 3 * 128 * std::mem::size_of::<[f32; 3]>()
        + 64 * std::mem::size_of::<[f32; 2]>()
        + 3 * std::mem::size_of::<(f32, [f32; 3])>()
        + std::mem::size_of::<lightcraft_pipeline::CameraColor>();
    assert!(source.bytes() >= before + retained, "retained capacity must count even when only two entries are used");
}

#[test]
fn retained_camera_color_and_local_tone_count_gain_capacity() {
    use lightcraft_raw::gaintable::{GainTableMap, SourcePlacement};
    let map = || {
        let mut gains = Vec::with_capacity(128);
        gains.extend([1.0; 2]);
        GainTableMap {
            points_v: 1,
            points_h: 1,
            points_n: 2,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [0.0, 0.0, 0.0, 1.0, 0.0],
            gamma: 1.0,
            gains,
        }
    };
    let mut color = lightcraft_pipeline::CameraColor { tags: lightcraft_raw::ColorData::default(), developed_for: lightcraft_color::D65 };
    color.tags.profile.gain_table_map = Some(map());
    let mut source = DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(SourceInfo::default()));
    let before = source.bytes();
    let info = source.info.as_mut().unwrap();
    info.camera_color = Some(Arc::new(color));
    info.local_tone = Some(Arc::new(lightcraft_pipeline::local_tone::LocalTone {
        map: map(),
        placement: SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal },
    }));
    let retained = 2 * 128 * std::mem::size_of::<f32>() + std::mem::size_of::<lightcraft_pipeline::CameraColor>();
    assert_eq!(source.bytes(), before + retained, "both retained gain maps include spare capacity");
}

#[test]
fn retained_camera_color_evicts_the_oldest_thumbnail_source() {
    let color = Arc::new(camera_color_with_spare_tables());
    let source = || {
        let info = SourceInfo { camera_color: Some(color.clone()), ..Default::default() };
        DecodedSource::new(Arc::new(Rgb32f::new(1, 1)), Some(info))
    };
    let mut cache = MediaCache::default();
    cache.set_budget(8 << 10);
    cache.insert_source(PhotoId(1), SourceLevel::Thumb, source());
    assert!(cache.has_source(PhotoId(1), SourceLevel::Thumb), "one camera model fits");
    cache.insert_source(PhotoId(2), SourceLevel::Thumb, source());
    assert!(!cache.has_source(PhotoId(1), SourceLevel::Thumb), "shared models are charged to each source conservatively");
    assert!(cache.has_source(PhotoId(2), SourceLevel::Thumb), "the newest source fits after eviction");
    assert!(cache.held() <= cache.budget());
}

#[test]
fn preview_without_masks_renders_the_global_edits_and_cannot_replace_the_saved_preview() {
    use serde_json::json;
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0}})).unwrap();
    let global = s.loupe_job(id, 128, 128, true).unwrap();
    for kind in ["radial", "linear"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
        s.execute("mask.adjust", &json!({"values": {"exposure": -2}})).unwrap();
    }
    let edited = s.loupe_job(id, 128, 128, true).unwrap();
    let preview = edited.clone().without_masks();
    assert_eq!(preview.settings, global.settings);
    assert_ne!(preview.key, edited.key);
    assert!(preview.view_cache.is_none() && preview.cache.is_none());
    let light = |job: RenderJob| job.run().rendered.unwrap().image.data.iter().map(|p| u64::from(p[1])).sum::<u64>();
    assert!(light(preview) > light(edited.clone()), "the darkening masks no longer affect the photo");
    let restored = s.loupe_job(id, 128, 128, true).unwrap();
    assert_eq!(restored.key, edited.key);
    assert_eq!(restored.settings, edited.settings);
}

#[test]
fn preview_without_masks_preserves_the_lens_blur_focus_selection() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &serde_json::json!({"kind":"linear"})).unwrap();
    s.execute("mask.adjust", &serde_json::json!({"values":{"exposure":-2}})).unwrap();
    let mut settings = (*s.develop_of(id).unwrap()).clone();
    settings.lens_blur.enabled = true;
    settings.lens_blur.amount = 90.0;
    settings.lens_blur.focus_mask = s.active_mask;
    s.set_develop(id, settings, "Focus on the gradient").unwrap();
    let render = |job: RenderJob| job.run().rendered.unwrap().image.data;
    let edited = s.loupe_job(id, 256, 256, true).unwrap();
    let preview = render(edited.clone().without_masks());
    assert!(preview != render(edited), "the local exposure must disappear");

    // Hide the adjustment by hand. The gradient should still define what stays sharp.
    s.execute("mask.visible", &serde_json::json!({"visible":false})).unwrap();
    let global = render(s.loupe_job(id, 256, 256, true).unwrap());
    assert!(preview == global, "hiding adjustments must keep Lens Blur focused on the same pixels");
}

#[test]
fn hidden_grading_wheels_render_neutral_without_touching_the_photo() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &serde_json::json!({"values": {"grading.shadows.sat": 60, "grading.highlights.sat": 40}})).unwrap();
    let job = s.loupe_job(id, 64, 64, true).unwrap();
    let same = job.clone().with_hidden_grading([false; 4]);
    assert_eq!(same.key, job.key, "nothing hidden: the job is unchanged");
    assert!(same.view_cache.is_some());
    let hidden = job.clone().with_hidden_grading([true, false, false, false]);
    assert_eq!(hidden.settings.grading.shadows.sat, 0.0);
    assert_eq!(hidden.settings.grading.highlights.sat, 40.0);
    assert_ne!(hidden.key, job.key, "a hidden wheel gets its own result key");
    assert!(hidden.view_cache.is_none() && hidden.cache.is_none(), "never cached as the photo's preview");
    assert_eq!(s.catalog.photo(id).unwrap().develop.grading.shadows.sat, 60.0, "the edit is untouched");

    s.execute("develop.set", &serde_json::json!({"values": {"grading.global.sat": 30}})).unwrap();
    let job = s.loupe_job(id, 64, 64, true).unwrap();
    let global = job.clone().with_hidden_grading([false, false, false, true]);
    let mut expected = (*job.settings).clone();
    expected.grading.global = Default::default();
    assert_eq!(*global.settings, expected, "only the global wheel is neutral");
    assert_ne!(global.key, job.key);
    assert_ne!(global.key, job.clone().with_hidden_grading([true, false, false, false]).key, "each wheel has its own key");

    let tonal = job.clone().with_hidden_grading([true, false, true, false]);
    let all = job.clone().with_hidden_grading([true, false, true, true]);
    let mut expected = (*job.settings).clone();
    expected.grading.shadows = Default::default();
    expected.grading.highlights = Default::default();
    expected.grading.global = Default::default();
    assert_eq!(*all.settings, expected, "the global wheel hides together with tonal wheels");
    assert_eq!(all.settings.grading.midtones, job.settings.grading.midtones);
    assert_ne!(all.key, tonal.key, "the global wheel adds its own bit to the key");
    assert_ne!(all.key, global.key);
    assert!(all.view_cache.is_none() && all.cache.is_none());
}

#[test]
fn blending_preview_saturates_only_visible_coloured_wheels_and_bypasses_the_photo_caches() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute(
        "develop.set",
        &serde_json::json!({"values": {
            "grading.shadows.hue": 220, "grading.shadows.lum": -10, "grading.shadows.sat": 20,
            "grading.midtones.hue": 60, "grading.midtones.lum": 5,
            "grading.highlights.hue": 30, "grading.highlights.sat": 35,
            "grading.global.hue": 150, "grading.global.sat": 15,
            "grading.blending": 75, "grading.balance": -20,
        }}),
    )
    .unwrap();
    let job = s.loupe_job(id, 64, 64, true).unwrap();
    let thumb = s.thumb_job(id, 64).unwrap();
    let mut expected = (*job.settings).clone();
    expected.grading.shadows.sat = 100.0;
    expected.grading.highlights.sat = 100.0;
    expected.grading.global.sat = 100.0;

    let preview = job.clone().with_saturated_grading();
    assert_eq!(*preview.settings, expected, "keep hue, luminance, Blending, Balance and the zero-saturation wheel");
    assert_ne!(preview.key, job.key);
    assert!(job.view_cache.is_some() && preview.view_cache.is_none());
    assert!(thumb.cache.is_some() && thumb.with_saturated_grading().cache.is_none());
    assert_eq!(s.catalog.photo(id).unwrap().develop, job.settings);

    let hidden = job.clone().with_hidden_grading([true, false, false, false]).with_saturated_grading();
    expected.grading.shadows = Default::default();
    assert_eq!(*hidden.settings, expected, "the preview respects wheel visibility");
    assert_ne!(hidden.key, preview.key);

    let no_tints = job.with_hidden_grading([true, false, true, true]);
    assert_eq!(no_tints.clone().with_saturated_grading().key, no_tints.key);
}

#[test]
fn a_measurement_can_leave_out_the_edit_an_overlay_preview_leaves_out() {
    use lightcraft_pipeline::Overlay;
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &serde_json::json!({"values": {"mixer.orange.hue": 40, "mixer.blue.sat": 30}})).unwrap();
    let job = s.render_job(id, 64, 64, false, true).unwrap();
    // an overlay that leaves nothing out, or a band that does not exist, leaves the job as it is
    assert_eq!(job.clone().without_overlay_edits(Overlay::None).key, job.key);
    assert_eq!(job.clone().without_overlay_edits(Overlay::MixerBand { band: 8, sat: false }).key, job.key);
    let orange = job.clone().without_overlay_edits(Overlay::MixerBand { band: 1, sat: false });
    assert_eq!(orange.settings.mixer.orange, lightcraft_develop::Hsl::default(), "the dragged band's edit is left out");
    assert_eq!(orange.settings.mixer.blue, job.settings.mixer.blue, "the others stay");
    assert_ne!(orange.key, job.key, "its own result key");
    assert!(orange.view_cache.is_none() && orange.cache.is_none(), "never cached as the photo's preview");
    assert_eq!(orange.request.overlay, Overlay::None, "nothing is drawn");
    assert_eq!(s.catalog.photo(id).unwrap().develop.mixer.orange.hue, 40.0, "the edit is untouched");
}

#[test]
fn decoder_info_survives_render_jobs_cache_and_eviction() {
    let tone = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.01 * (i + 1) as f32;
        [x, (x * 2.0).min(0.9)]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(tone), ..Default::default() };
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let mut job = s.render_job(id, 64, 64, false, true).unwrap();
    let loaded_info = info.clone();
    job.source = SourceRef::File {
        path: "synthetic.arw".into(),
        max_edge: 64,
        loader: Some(Arc::new(move |_, _, _| {
            let mut image = Rgb32f::new(64, 64);
            image.data.fill([0.1; 3]);
            Ok((image, loaded_info.clone()))
        })),
        fallback: None,
        denoise: None,
        camera_profile: None,
        outliers: false,
        infrared: false,
        lens: None,
        reduced: None,
    };
    job.info = SourceInfo::default(); // Header facts cannot override decoder facts.
    job.settings = Arc::new(DevelopSettings::default());
    let r = job.clone().run();
    assert_eq!(r.loaded.as_ref().unwrap().info.as_ref(), Some(&info));
    let expected = lightcraft_pipeline::render(&r.loaded.as_ref().unwrap().image, &info, &job.settings, &job.request);
    assert_eq!(r.rendered.as_ref().unwrap().image.data, expected.image.data);
    s.accept(&r);
    job.source = s.media.source_ref(s.catalog.photo(id).unwrap(), job.level);
    let again = job.run();
    assert!(again.loaded.is_none());
    assert_eq!(r.rendered.unwrap().image.data, again.rendered.unwrap().image.data);
    s.media.forget(id);
    assert!(s.media.get_source(id, r.level).is_none());
}

/// A read-only render (`photo.vectorscope`) of a raw whose as-shot white the catalog has wrong changes nothing and
/// keeps no source, so the next ordinary render chooses to decode the file again and learns it; once the catalog is
/// right, a read keeps the source it decoded and the next render reuses it.
#[test]
fn a_read_leaves_the_as_shot_white_to_the_next_render() {
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/photos/DSC00002.ARW".into() }, "DSC00002.ARW", "ARW", 64, 64, "2026-01-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M3".into();
    p.as_shot_wb = Some((6500.0, 0.0));
    p.develop = Arc::new(lightcraft_develop::DevelopSettings::for_raw(6500.0, 0.0));
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let decoded = SourceInfo { raw: true, as_shot_temp: 4986.0, as_shot_tint: -2.0, ..Default::default() };
    // each render picks its own source; a file it chose to decode is read through a stand-in decoder
    let render = |s: &mut crate::Session| {
        let mut job = s.render_job(id, 64, 64, false, true).unwrap();
        let info = decoded.clone();
        let SourceRef::File { loader, .. } = &mut job.source else {
            return (false, job.run());
        };
        *loader = Some(Arc::new(move |_, _, _| Ok((Rgb32f::new(64, 64), info.clone()))));
        (true, job.run())
    };
    let (decoded_first, read) = render(&mut s);
    assert!(decoded_first, "the read decodes the file");
    s.cache_source_read_only(&read);
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((6500.0, 0.0)), "a read writes nothing");
    let (decoded_again, shown) = render(&mut s);
    assert!(decoded_again, "the next render finds no kept source and decodes the file");
    s.accept(&shown);
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((4986.0, -2.0)), "and learns the as-shot white");
    s.media.clear_sources();
    let (_, again) = render(&mut s);
    s.cache_source_read_only(&again);
    let (decoded_again, _) = render(&mut s);
    assert!(!decoded_again, "with nothing left to learn, a read keeps its source and the next render reuses it");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_offline_smart_preview_cannot_overwrite_the_originals_as_shot_white() {
    let dir = crate::tests::TestDir::new("proxy-as-shot-white");
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let original = dir.join("offline.ARW");
    let mut p = Photo::new(id, Source::File { path: original.to_string_lossy().into_owned() }, "offline.ARW", "ARW", 64, 64, "");
    let corrected = (4986.0, -2.0);
    p.kind = MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M3".into();
    p.as_shot_wb = Some(corrected);
    p.develop = Arc::new(DevelopSettings::for_raw(corrected.0, corrected.1));
    let smart_dir = dir.join("smart");
    let path = crate::smart::sharded_file_path(&smart_dir, &p);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.media.smart_dir = Some(smart_dir);
    let stale = SourceInfo { raw: true, ..Default::default() };
    let pixels = Rgb32f::from_fn(64, 64, |x, _| [0.1 + 0.7 * x as f32 / 63.0; 3]);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, crate::smart::encode(&pixels, Some(&stale)).unwrap()).unwrap();

    let render = s.render_job(id, 64, 64, false, true).unwrap().run();
    assert!(render.rendered.is_ok());
    assert!(render.loaded.as_ref().is_some_and(|src| src.from_proxy));
    s.cache_source_read_only(&render);
    assert!(s.media.has_source(id, render.level), "a read-only render keeps the proxy");
    s.accept(&render);

    s.media.clear_sources();
    let (_, facts) = s.wb_source_now(id, false).unwrap();
    assert_eq!(facts.as_shot_temp, stale.as_shot_temp, "the selector reads the proxy's stored white balance");
    assert!(s.media.has_source(id, SourceLevel::Preview), "a read-only selector load keeps the proxy");
    s.wb_source_now(id, true).unwrap();
    s.media.clear_sources();
    let loaded = s.wb_load_job(id).unwrap().load();
    s.wb_finish_load(loaded).unwrap();
    assert!(s.wb_source_cached(id).is_some());

    s.source_now(id, SourceLevel::Preview).unwrap();
    assert!(s.sources_with(&[(id, None)], SourceLevel::Preview)[0].1.is_ok());
    s.execute("develop.negative", &serde_json::json!({"photos": [id.0], "measure": true})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some(corrected));
    assert!(!s.pending_log.iter().any(|op| matches!(op, Op::SetAsShotWb { .. })));
}

/// Issue #730: an ILCE-7M3 ARW from an older catalog (white balance relative to the as-shot look, 6500 / 0 as
/// its as-shot white, a Custom value on that scale) renders pixel for pixel as it did once the camera's matrices
/// give it a Kelvin scale; the decode teaches the catalog the real as-shot white (bookkeeping, not an undo step),
/// and the panel then reads As Shot in Kelvin while the stored settings keep their look.
#[test]
fn old_relative_white_balance_on_a_kelvin_camera_keeps_its_look_and_learns_the_as_shot_white() {
    use lightcraft_develop::{WbMode, WbScale};
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/photos/DSC00001.ARW".into() }, "DSC00001.ARW", "ARW", 64, 64, "2026-01-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M3".into();
    p.as_shot_wb = Some((6500.0, 0.0));
    let mut d = lightcraft_develop::DevelopSettings::for_raw(6500.0, 0.0);
    (d.wb.mode, d.wb.temp, d.wb.tint) = (WbMode::Custom, 5800.0, 3.0);
    assert_eq!(d.wb.scale, WbScale::Legacy);
    p.develop = Arc::new(d.clone());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.selection.ids = vec![id];
    s.selection.active = Some(id);
    // the catalog's view of the source before the file is read: Kelvin scale, as-shot white not yet known
    let header = s.source_info(id);
    assert!(header.raw && !header.relative_wb && header.legacy_relative_wb);
    assert_eq!((header.as_shot_temp, header.as_shot_tint), (6500.0, 0.0));
    // the decode: what `files::load_bytes` reports for this camera (the as-shot white through its matrices)
    let decoded = SourceInfo { raw: true, legacy_relative_wb: true, as_shot_temp: 4986.0, as_shot_tint: -2.0, ..Default::default() };
    let mut pixels = Rgb32f::new(64, 64);
    for (i, px) in pixels.data.iter_mut().enumerate() {
        let v = (i % 64) as f32 / 64.0;
        *px = [0.05 + 0.6 * v, 0.04 + 0.4 * v, 0.03 + 0.3 * v];
    }
    let mut job = s.render_job(id, 64, 64, false, true).unwrap();
    let (loaded_info, loaded_pixels) = (decoded.clone(), pixels.clone());
    job.source = SourceRef::File {
        path: "/photos/DSC00001.ARW".into(),
        max_edge: 64,
        loader: Some(Arc::new(move |_, _, _| Ok((loaded_pixels.clone(), loaded_info.clone())))),
        fallback: None,
        denoise: None,
        camera_profile: None,
        outliers: false,
        infrared: false,
        lens: None,
        reduced: None,
    };
    let undo_before = s.undo.len();
    let request = job.request;
    let mut concurrent = job.clone();
    concurrent.level = SourceLevel::Full;
    let concurrent = concurrent.run();
    let r = job.run();
    let new = r.rendered.as_ref().unwrap().image.data.clone();
    // the old pipeline: the same settings against the relative-scale source facts of an older build
    let old_info = SourceInfo { raw: true, relative_wb: true, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
    let old = lightcraft_pipeline::render(&pixels, &old_info, &d, &request).image.data;
    assert_eq!(new, old, "the look of an existing edit changed");
    assert_ne!(new, lightcraft_pipeline::render(&pixels, &decoded, &lightcraft_develop::DevelopSettings::for_raw(4986.0, -2.0), &request).image.data);
    // accepting the result records the as-shot white, journaled but not undoable, and the settings are untouched
    s.accept(&r);
    s.accept(&concurrent);
    assert!(s.media.has_source(id, SourceLevel::Full), "learning as-shot WB leaves a concurrent decode current");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.as_shot_wb, Some((4986.0, -2.0)));
    assert_eq!(*p.develop, d);
    assert_eq!(s.undo.len(), undo_before);
    assert!(s.pending_log.iter().any(|op| matches!(op, Op::SetAsShotWb { id: i, wb: Some((4986.0, -2.0)) } if *i == id)));
    assert!(!p.is_edited() || p.develop.wb.mode == WbMode::Custom);
    // the panel reads the white balance in effect in Kelvin: the value the relative edit renders as
    let info = s.source_info(id);
    assert_eq!((info.as_shot_temp, info.as_shot_tint), (4986.0, -2.0));
    let shown = lightcraft_pipeline::local::effective_wb(&info, &d);
    assert_eq!(shown, lightcraft_pipeline::local::legacy_to_kelvin(5800.0, 3.0, (4986.0, -2.0)));
    assert!(shown.0 < 4986.0 && shown.0 > 4000.0, "{shown:?}");
    // accepting again changes nothing more
    let log = s.pending_log.len();
    s.accept(&r);
    assert_eq!(s.pending_log.len(), log);
    // a catalog-only (proxy) render of the same settings before the decode gave the same pixels too
    let proxy = lightcraft_pipeline::render(&pixels, &header, &d, &request).image.data;
    assert_eq!(proxy, old, "a smart preview of an existing edit changed");
}

/// A loupe job with both caches whose original can't be read, so it renders from the Smart Preview in `dir`.
#[cfg(not(target_arch = "wasm32"))]
fn fallback_job(dir: &std::path::Path) -> RenderJob {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let path = crate::smart::PreviewPath::new(dir, s.catalog.photo(id).unwrap());
    std::fs::create_dir_all(path.write_path().parent().unwrap()).unwrap();
    let image = Rgb32f::new(64, 64);
    std::fs::write(path.write_path(), crate::smart::encode(&image, None).unwrap()).unwrap();
    let mut job = s.loupe_job(id, 64, 64, true).unwrap();
    job.cache = s.thumb_job(id, 64).unwrap().cache;
    job.source = SourceRef::File {
        path: dir.join("offline.raw").to_string_lossy().into(),
        max_edge: 64,
        loader: None,
        fallback: Some(path),
        denoise: None,
        camera_profile: None,
        outliers: false,
        infrared: false,
        lens: None,
        reduced: None,
    };
    job
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_smart_preview_fallback_does_not_replace_the_original_render_cache() {
    let dir = crate::tests::TestDir::new("proxy-fallback-cache");
    let job = fallback_job(&dir);
    let (thumb_cache, thumb_key) = job.cache.clone().unwrap();
    let (view_cache, view_key) = job.view_cache.clone().unwrap();
    let result = job.run();
    assert!(result.rendered.is_ok());
    assert!(result.loaded.unwrap().from_proxy);
    assert!(thumb_cache.get(thumb_key).is_none());
    assert!(view_cache.get(view_key).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_build_from_a_smart_preview_fallback_keeps_nothing() {
    let dir = crate::tests::TestDir::new("proxy-fallback-build");
    let job = fallback_job(&dir);
    let (thumb_cache, thumb_key) = job.cache.clone().unwrap();
    let (view_cache, view_key) = job.view_cache.clone().unwrap();
    assert!(!crate::cmd::previews::run_photo(vec![job], false));
    assert!(thumb_cache.get(thumb_key).is_none());
    assert!(view_cache.get(view_key).is_none());
}

#[test]
fn budget_evicts_least_recently_used_across_caches() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(30 * mb);
    // 3 previews of 12 MB (1000² × 12 B) don't fit 30 MB: the least recently used goes
    m.insert(PhotoId(1), SourceLevel::Preview, img(1000));
    m.insert(PhotoId(2), SourceLevel::Preview, img(1000));
    assert!(m.get(PhotoId(1), SourceLevel::Preview).is_some()); // 1 is now more recent than 2
    m.insert(PhotoId(3), SourceLevel::Preview, img(1000));
    assert!(m.get(PhotoId(2), SourceLevel::Preview).is_none());
    assert!(m.get(PhotoId(1), SourceLevel::Preview).is_some() && m.get(PhotoId(3), SourceLevel::Preview).is_some());
    // a thumbnail source and a rendered preview compete in the same budget
    m.insert(PhotoId(4), SourceLevel::Thumb, img(500));
    m.rendered.put(Hash128(7), Arc::new(lightcraft_raster::Rgba8::new(1000, 1000)));
    assert!(m.held() <= 30 * mb, "{}", m.held());
    // the newest preview (the one on screen) is never evicted, even alone over budget
    m.set_budget(mb);
    assert!(m.get(PhotoId(3), SourceLevel::Preview).is_some());
    assert_eq!(m.usage().1.count, 1);
    assert_eq!(m.usage().0.count, 0);
    assert_eq!(m.rendered.mem_usage().0, 0);
}

// Given Compare zoomed to 1:1 (two photos' originals), both stay decoded; back to one view,
// the least recently used goes, and the budget still evicts them like any source
#[test]
fn full_size_originals_are_kept_up_to_the_capacity() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(100 * mb);
    m.insert(PhotoId(1), SourceLevel::Full, img(1000));
    m.insert(PhotoId(2), SourceLevel::Full, img(1000));
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full), "one original by default");
    m.set_full_capacity(2);
    m.insert(PhotoId(1), SourceLevel::Full, img(1000));
    assert!(m.has_source(PhotoId(1), SourceLevel::Full) && m.has_source(PhotoId(2), SourceLevel::Full));
    assert_eq!(m.usage().2.count, 2);
    // re-inserting a held photo replaces it instead of taking a second place
    m.insert(PhotoId(2), SourceLevel::Full, img(1000));
    assert_eq!(m.usage().2.count, 2);
    // 1 is the least recently used now
    m.set_full_capacity(1);
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full) && m.has_source(PhotoId(2), SourceLevel::Full));
    m.set_full_capacity(0);
    assert_eq!(m.usage().2.count, 1, "never less than one");
    m.set_full_capacity(2);
    m.insert(PhotoId(3), SourceLevel::Full, img(1000));
    m.set_budget(15 * mb);
    assert_eq!(m.usage().2.count, 1, "the budget evicts the older original");
    assert!(m.has_source(PhotoId(3), SourceLevel::Full));
}

// Given the on-screen original alone over the budget, the photo's other sources and its neighbour's stay
// (counted, it evicted them all: each edit decoded the raw again for the thumbnail and the whole-frame render)
#[test]
fn needed_originals_do_not_evict_the_other_sources() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(20 * mb);
    m.need_full_source(PhotoId(1));
    m.need_full_source(PhotoId(2));
    m.finish_full_source_frame(true);
    m.insert(PhotoId(1), SourceLevel::Preview, img(500));
    m.insert(PhotoId(1), SourceLevel::Thumb, img(200));
    m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
    m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
    m.insert(PhotoId(2), SourceLevel::Full, img(1500));
    for (id, level) in [(1, SourceLevel::Preview), (1, SourceLevel::Thumb), (1, SourceLevel::Full), (2, SourceLevel::Preview), (2, SourceLevel::Full)]
    {
        assert!(m.has_source(PhotoId(id), level), "{id} {level:?}");
    }
}

// A 64 MP original (797 MB as linear float) is bigger than the default cache share (768 MiB):
// evicted on insert, every pan of a zoomed view decoded the raw again. The original of the photo
// on screen stays, whatever is decoded after it (prefetched neighbours), until another is shown.
#[test]
fn the_needed_original_stays_even_over_budget() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(20 * mb);
    m.need_full_source(PhotoId(1));
    m.finish_full_source_frame(true);
    m.insert(PhotoId(1), SourceLevel::Preview, img(500));
    m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
    m.insert(PhotoId(3), SourceLevel::Thumb, img(100));
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    m.finish_full_source_frame(true);
    let grace = m.expire_full_sources(Duration::ZERO).expect("Fit schedules expiry even over budget");
    m.enforce_budget();
    assert!(m.has_source(PhotoId(1), SourceLevel::Full), "a quick reversal still has the original");
    m.need_full_source(PhotoId(1));
    m.finish_full_source_frame(true);
    assert_eq!(m.expire_full_sources(grace / 2), None);
    m.need_full_source(PhotoId(2));
    m.finish_full_source_frame(true);
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(m.held() <= 20 * mb, "{}", m.held());
}

#[test]
fn an_unused_original_expires_after_grace_without_invalidating_a_reader() {
    let mut media = MediaCache::default();
    let id = PhotoId(1);
    let image = Arc::new(Rgb32f::new(8, 8));
    media.need_full_source(id);
    media.insert(id, SourceLevel::Full, image.clone());
    media.finish_full_source_frame(true);
    assert!(media.held() < media.budget());
    assert_eq!(media.expire_full_sources(Duration::ZERO), None, "a view still needs the source");

    media.finish_full_source_frame(true);
    let grace = media.expire_full_sources(Duration::ZERO).expect("wake when the original can expire");
    let reversal = grace / 2;
    assert_eq!(media.expire_full_sources(reversal), Some(grace - reversal));
    let reader = media.get(id, SourceLevel::Full).expect("a quick reversal reuses the original");
    media.need_full_source(id);
    media.finish_full_source_frame(true);
    assert_eq!(media.expire_full_sources(reversal), None, "zooming back cancels expiry");
    assert_eq!(media.expire_full_sources(grace), None);

    media.finish_full_source_frame(true);
    assert_eq!(media.expire_full_sources(grace), Some(grace));
    assert_eq!(media.expire_full_sources(grace * 2), None);
    assert!(!media.has_source(id, SourceLevel::Full));
    assert!(Arc::ptr_eq(&reader, &image));
    assert_eq!(reader.data.len(), 64);
}

#[test]
fn reversal_grace_outlasts_capacity_trimming_and_further_drops_in_demand() {
    let mut media = MediaCache::default();
    let (a, b) = (PhotoId(1), PhotoId(2));
    for id in [a, b] {
        media.need_full_source(id);
    }
    media.finish_full_source_frame(true);
    for id in [a, b] {
        media.insert(id, SourceLevel::Full, Arc::new(Rgb32f::new(8, 8)));
    }

    // one view lets go of B while another still needs A: over capacity, B is in its grace
    media.need_full_source(a);
    media.finish_full_source_frame(true);
    assert!(media.has_source(b, SourceLevel::Full), "capacity trimming keeps a protected original");

    // then A is let go too, within B's grace
    media.finish_full_source_frame(true);
    assert!(media.has_source(a, SourceLevel::Full));
    assert!(media.has_source(b, SourceLevel::Full), "protection survives a second drop in demand");

    let grace = media.expire_full_sources(Duration::ZERO).expect("both are cold");
    assert_eq!(media.expire_full_sources(grace), None);
    assert!(!media.has_source(a, SourceLevel::Full) && !media.has_source(b, SourceLevel::Full));
}

#[test]
fn a_late_decode_does_not_restore_demand_or_extend_grace() {
    let mut media = MediaCache::default();
    let id = PhotoId(1);
    media.need_full_source(id);
    media.finish_full_source_frame(true);
    media.finish_full_source_frame(true);

    media.insert(id, SourceLevel::Full, Arc::new(Rgb32f::new(8, 8)));
    let grace = media.expire_full_sources(Duration::ZERO).expect("a late decode is cold");
    media.insert(id, SourceLevel::Full, Arc::new(Rgb32f::new(8, 8)));
    assert_eq!(media.expire_full_sources(grace), None);
    assert!(!media.has_source(id, SourceLevel::Full));
}

#[test]
fn work_gate_waits_for_room() {
    use crate::memory::WorkGate;
    let g = Arc::new(WorkGate::new(100));
    let a = g.acquire(80);
    // more than fits waits until `a` is released; urgent work never waits
    let urgent = g.acquire_urgent(500);
    assert_eq!(g.usage().0, 580);
    drop(urgent);
    let g2 = g.clone();
    let t = std::thread::spawn(move || {
        let _b = g2.acquire(50);
        g2.usage().0
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(g.usage().0, 80, "the second holder is still waiting");
    drop(a);
    assert_eq!(t.join().unwrap(), 50);
    assert_eq!(g.usage().0, 0);
    // a single holder may exceed the limit
    drop(g.acquire(1000));
}

/// Issue #2576: work weighed with saturating maths can ask for `usize::MAX` bytes. Adding to
/// that overflowed (a panic with the gate's mutex held in a debug build, a wrapped count that
/// let everything in for a release one). The count is now exact past `usize::MAX`: later work
/// waits, whichever permit is released first, and even on a gate whose limit is `usize::MAX`.
#[test]
fn work_gate_counts_past_usize_max_instead_of_overflowing() {
    use crate::memory::WorkGate;
    // a holder of one byte, on its own thread; still waiting 50 ms later
    let waiting = |g: &Arc<WorkGate>| {
        let g2 = g.clone();
        let t = std::thread::spawn(move || {
            let _b = g2.acquire(1);
            g2.usage().0
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!t.is_finished(), "the next holder waits");
        t
    };

    // the huge permit released first: the urgent one is still counted
    let g = Arc::new(WorkGate::new(100));
    let huge = g.acquire(usize::MAX);
    let urgent = g.acquire_urgent(101);
    assert_eq!(g.usage().0, usize::MAX, "reported saturated");
    drop(huge);
    assert_eq!(g.usage().0, 101);
    let t = waiting(&g);
    drop(urgent);
    assert_eq!(t.join().unwrap(), 1);
    assert_eq!(g.usage().0, 0);

    // the urgent permit released first
    let huge = g.acquire(usize::MAX);
    drop(g.acquire_urgent(1));
    assert_eq!(g.usage().0, usize::MAX);
    let t = waiting(&g);
    drop(huge);
    assert_eq!(t.join().unwrap(), 1);
    assert_eq!(g.usage().0, 0);

    // a gate without a practical limit is still full when it holds usize::MAX
    let g = Arc::new(WorkGate::new(usize::MAX));
    let huge = g.acquire(usize::MAX);
    let t = waiting(&g);
    drop(huge);
    assert_eq!(t.join().unwrap(), 1);
}

#[test]
fn levels_cover_sizes_and_large_exports_use_the_original() {
    assert_eq!(SourceLevel::for_size(256), SourceLevel::Thumb);
    assert_eq!(SourceLevel::for_size(2560), SourceLevel::Preview);
    assert_eq!(SourceLevel::for_size(2561), SourceLevel::Full);
    let mut s = crate::Session::with_demo();
    let p = s.catalog.photos().next().unwrap().clone();
    let long = p.width.max(p.height) as usize;
    assert!(long > 2560, "demo photos are camera-sized");
    // a full-size export reads the source at its native size, not an upscaled preview
    let job = s.render_job(p.id, long, long, false, true).unwrap();
    assert_eq!(job.level, SourceLevel::Full);
    match &job.source {
        SourceRef::Demo { max_edge, .. } => assert_eq!(*max_edge, long),
        _ => panic!("demo source expected"),
    }
    let loupe = s.render_job(p.id, 1600, 1600, false, true).unwrap();
    assert_eq!(loupe.level, SourceLevel::Preview);
    assert_ne!(loupe.key, s.render_job(p.id, 1600, 1600, false, true).unwrap().draft().key);
    // two photos with identical settings and size never share a result key
    let plain: Vec<_> = s.catalog.photos().filter(|p| !p.is_edited()).map(|p| p.id).take(2).collect();
    let (a, b) = (s.render_job(plain[0], 1600, 1600, false, true).unwrap(), s.render_job(plain[1], 1600, 1600, false, true).unwrap());
    assert_ne!(a.key, b.key);
}

// Issue #323: a window of a 1:1 view is its own job: the window's pixels, at the zoom scale,
// from the original, with a key of its own
#[test]
fn region_jobs_render_a_window_of_the_zoomed_frame() {
    use lightcraft_pipeline::PixelWindow;
    let mut s = crate::Session::with_demo();
    let p = s.catalog.photos().next().unwrap().clone();
    let (w, h) = (p.width as usize, p.height as usize);
    assert!(w.max(h) > 2560, "demo photos are camera-sized");
    let win = PixelWindow { x: w / 3, y: h / 3, w: 300, h: 200 };
    let job = s.region_job(p.id, w, h, win, true).unwrap();
    assert_eq!(job.level, SourceLevel::Full, "a 1:1 window reads the original");
    let img = job.run().rendered.unwrap().image;
    assert_eq!((img.width, img.height), (300, 200));
    // other windows, and the whole-frame job, never share a key
    let other = s.region_job(p.id, w, h, PixelWindow { x: win.x + 64, ..win }, true).unwrap();
    let whole = s.render_job(p.id, w, h, false, true).unwrap();
    let again = s.region_job(p.id, w, h, win, true).unwrap();
    assert_ne!(other.key, again.key);
    assert_ne!(whole.key, again.key);
    assert_eq!(s.region_job(p.id, w, h, win, true).unwrap().key, again.key, "the same window keeps its key");
    // a window never writes the photo's view preview or the thumbnail cache
    assert!(again.view_cache.is_none() && again.cache.is_none());
}

// Issue #323: a tight crop shown at its own pixels needs the original, not the 2560 px preview
#[test]
fn a_tight_crop_reads_the_source_level_its_pixels_need() {
    let mut s = crate::Session::with_demo();
    let p = s.catalog.photos().next().unwrap().clone();
    let long = p.width.max(p.height) as usize;
    assert!(long > 2560);
    let id = p.id;
    let mut d = (*s.develop_of(id).unwrap()).clone();
    // the uncropped photo at 1600 px: the preview is plenty
    assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Preview);
    // a crop to 30 % of each side shown 1600 px long needs 1600 / 0.3 px of the source
    d.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.5, y1: 0.5 };
    s.set_develop(id, d, "Crop").unwrap();
    assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Full);
    // …but with the crop tool open (the whole photo shown) it does not
    assert_eq!(s.render_job(id, 1600, 1600, false, false).unwrap().level, SourceLevel::Preview);
    // and a crop shown small enough still reads the preview
    assert_eq!(s.render_job(id, 600, 600, false, true).unwrap().level, SourceLevel::Preview);
}

// Issue #2555: a turned crop reaching far past the photo (from a sidecar or an agent) is rendered
// bounded to the turned photo, so its source is sized from that bounded crop: shown 1600 px long it
// needs the preview, not the 512 px thumbnail its rect of 1000 photos across asked for
#[test]
fn a_crop_far_past_the_photo_reads_the_source_its_bounded_frame_needs() {
    let mut s = crate::Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let wild = lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(0.0, 0.0, 1000.0, 1000.0), angle: 5.0 };
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.geometry = wild;
    s.set_develop(id, d, "Crop").unwrap();
    assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Preview);
    // bounded in the frame the render bounds it in: the photo's own, or turned a quarter
    let p = s.catalog.photo(id).unwrap().clone();
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    assert_ne!(w, h, "a square photo can't tell the two frames apart");
    for orientation in [lightcraft_geom::Orientation::Normal, lightcraft_geom::Orientation::Rotate90] {
        let (ow, oh) = if orientation.swaps_axes() { (h, w) } else { (w, h) };
        let mut d = lightcraft_develop::DevelopSettings { orientation, ..Default::default() };
        d.crop.geometry = wild;
        let r = wild.bounded(ow, oh).rect;
        let expected = (1600.0 * w.max(h) / (r.width() * ow).max(r.height() * oh)) as usize;
        assert_eq!(super::source::source_edge_needed(&p, &d, true, 1600), expected, "{orientation:?}");
    }
}

// …while every crop the crop tools make, turned or not, on a photo shown upright or turned a
// quarter, still asks for exactly the source its own rect needs
#[test]
fn crops_on_the_photo_keep_the_source_size_they_need() {
    use lightcraft_geom::{Orientation, crop_fit_angle};
    let s = crate::Session::with_demo();
    let p = s.catalog.photos().next().unwrap().clone();
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    for orientation in [Orientation::Normal, Orientation::Rotate90] {
        let (ow, oh) = if orientation.swaps_axes() { (h, w) } else { (w, h) };
        for angle in [-45.0, -12.5, 0.0, 7.0, 45.0] {
            for aspect in [None, Some(1.0), Some(3.0), Some(0.25)] {
                let mut d = lightcraft_develop::DevelopSettings { orientation, ..Default::default() };
                d.crop.geometry = crop_fit_angle(ow, oh, angle, aspect);
                // the rect is in the photo as shown, so its pixels are counted in the turned size
                let r = d.crop.geometry.rect;
                let expected = (1600.0 * w.max(h) / (r.width() * ow).max(r.height() * oh)) as usize;
                assert_eq!(super::source::source_edge_needed(&p, &d, true, 1600), expected, "{orientation:?} {angle} {aspect:?}");
            }
        }
    }
    // a square crop of the photo turned a quarter is the photo's short side across: shown 2000 px
    // long it needs more than the 2560 px preview (counted in the unturned size, it asked for 2000)
    let mut d = lightcraft_develop::DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    d.crop.geometry = crop_fit_angle(h, w, 0.0, Some(1.0));
    let needed = super::source::source_edge_needed(&p, &d, true, 2000);
    assert_eq!(needed, (2000.0 * w.max(h) / w.min(h)) as usize);
    assert_eq!(SourceLevel::for_size(needed), SourceLevel::Full, "{needed}");
}

// a window whose spot reads from further away than a render can hold is refused
#[test]
fn a_region_job_is_refused_when_a_spot_reads_beyond_what_fits() {
    use lightcraft_pipeline::PixelWindow;
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    let (w, h) = (p.width as usize * 8, p.height as usize * 8);
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots.push(lightcraft_develop::Spot {
        points: vec![lightcraft_geom::Point::new(0.2, 0.5)],
        size: 0.01,
        source_offset: Some(lightcraft_geom::Point::new(0.6, 0.0)),
        ..Default::default()
    });
    s.set_develop(id, d, "Spot").unwrap();
    let win = PixelWindow { x: (w as f64 * 0.2) as usize - 100, y: h / 2 - 100, w: 400, h: 300 };
    assert!(s.region_job(id, w, h, win, true).is_none());
    // a window elsewhere is fine
    assert!(s.region_job(id, w, h, PixelWindow { x: 5000, y: 5000, w: 400, h: 300 }, true).is_some());
}

// Issue #323: the Before side of a Before/After view at 1:1 is a window too, of the photo
// without its edits (the crop is kept), with a key of its own
#[test]
fn a_before_window_shows_the_unedited_look() {
    use lightcraft_pipeline::PixelWindow;
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    let (w, h) = (p.width as usize, p.height as usize);
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.light.exposure = 2.0;
    s.set_develop(id, d, "Exposure").unwrap();
    let win = PixelWindow { x: w / 3, y: h / 3, w: 200, h: 150 };
    let after = s.region_job(id, w, h, win, true).unwrap();
    let before = s.region_job_before(id, w, h, win, true).unwrap();
    assert_ne!(after.key, before.key);
    let (a, b) = (after.run().rendered.unwrap().image, before.run().rendered.unwrap().image);
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mean = |i: &Rgba8| i.data.iter().map(|p| p[1] as f64).sum::<f64>() / i.data.len() as f64;
    assert!(mean(&a) > mean(&b) + 10.0, "two stops brighter after: {} vs {}", mean(&a), mean(&b));
}

// LR-VIEW-ZOOM: what the loupe shows at 1:1 is what an export at full size writes. A window of
// the zoomed frame (the photo's own pixels) is pixel-for-pixel the export, at the centre and
// at a corner, with tone, colour and detail edits on a camera-sized photo
#[test]
fn one_to_one_window_pixels_are_export_pixels() {
    use lightcraft_pipeline::{OutputDepth, OutputSpace, PixelWindow};
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    let (w, h) = (p.width as usize, p.height as usize);
    assert!(w.max(h) > 2560, "larger than the preview cap: {w}×{h}");
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.light.exposure = 0.7;
    d.light.contrast = 25.0;
    d.color.saturation = 20.0;
    s.set_develop(id, d, "Edits").unwrap();
    let export = s.render_export(id, w, h, OutputSpace::Srgb, OutputDepth::U8).unwrap().image;
    assert_eq!((export.width, export.height), (w, h), "a full-size export");
    for win in [PixelWindow { x: w / 2 - 256, y: h / 2 - 256, w: 512, h: 384 }, PixelWindow { x: 0, y: h - 300, w: 400, h: 300 }] {
        let tile = s.region_job(id, w, h, win, true).unwrap().run().rendered.unwrap().image;
        assert_eq!((tile.width, tile.height), (win.w, win.h));
        let mut worst = 0u8;
        for y in 0..win.h {
            for x in 0..win.w {
                let (a, b) = (tile.data[y * win.w + x], export.data[(win.y + y) * w + win.x + x]);
                for k in 0..3 {
                    worst = worst.max(a[k].abs_diff(b[k]));
                }
            }
        }
        assert!(worst <= 1, "window {win:?}: the 1:1 view differs from the export by up to {worst} levels");
    }
}

/// Fine detail stays in a thumbnail drawn from a Smart Preview or a built preview, as in one cut from the original.
#[test]
fn a_thumbnail_from_a_smart_or_built_preview_is_as_sharp_as_the_originals() {
    let dir = std::env::temp_dir().join(format!("lc-sharp-thumbs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.JPG".into() }, "a.JPG", "JPEG", 2560, 320, "");
    let stripes = Rgb32f::from_fn(2560, 320, |x, _| [if x / 12 % 2 == 0 { 0.7 } else { 0.05 }; 3]);
    let proxy = crate::smart::sharded_file_path(&dir, &p);
    std::fs::create_dir_all(proxy.parent().unwrap()).unwrap();
    std::fs::write(&proxy, crate::smart::encode(&stripes, None).unwrap()).unwrap();
    let session = |found: bool| {
        let mut s = crate::Session::new();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        s.media.smart_dir = Some(dir.clone());
        s.media.availability.set_probe(Arc::new(move |_: &str| found));
        s
    };
    let contrast = |s: &mut crate::Session| {
        let r = s.thumb_job(p.id, 512).unwrap().run();
        let img = r.rendered.unwrap().image;
        assert_eq!(img.width, 512);
        let row: Vec<f64> = (32..480).map(|x| f64::from(img.data[img.height / 2 * img.width + x][1])).collect();
        let mean = row.iter().sum::<f64>() / row.len() as f64;
        (row.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / row.len() as f64).sqrt()
    };
    let mut online = session(true);
    online.media.insert(p.id, SourceLevel::Preview, Arc::new(stripes.clone()));
    let sharp = contrast(&mut online) * 0.95;

    let mut offline = session(false);
    assert!(matches!(offline.thumb_job(p.id, 512).unwrap().source, SourceRef::Smart { .. }));
    assert!(contrast(&mut offline) > sharp, "known to be offline");

    let mut unreadable = session(true);
    assert!(matches!(unreadable.thumb_job(p.id, 512).unwrap().source, SourceRef::File { .. }));
    assert!(contrast(&mut unreadable) > sharp, "found offline while it is read");

    let mut built = session(false);
    let jobs = crate::cmd::previews::jobs_for(&mut built, p.id, Some(2048));
    assert!(crate::cmd::previews::run_photo(jobs, false));
    assert!(contrast(&mut built) > sharp, "built with the view's preview");

    let mut cropped = session(false);
    let mut quarter = (*cropped.develop_of(p.id).unwrap()).clone();
    quarter.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 0.25, 1.0);
    cropped.set_develop(p.id, quarter, "Crop").unwrap();
    assert!(contrast(&mut cropped) > sharp, "a tight crop keeps the preview's own pixels");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The thumbnail of a photo whose preview-level source is decoded is cut from it: the file (here
/// one nothing can decode) is not read again.
#[test]
fn a_thumbnail_is_cut_from_the_decoded_preview() {
    let mut s = crate::Session::new();
    let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.ARW".into() }, "a.ARW", "ARW", 2400, 1600, "");
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
    s.media.insert(p.id, SourceLevel::Preview, Arc::new(Rgb32f::from_fn(2400, 1600, |x, _| [x as f32 / 2400.0, 0.5, 0.25])));
    let job = s.thumb_job(p.id, 512).unwrap();
    assert!(matches!(job.source, SourceRef::Fit { .. }));
    let r = job.run();
    let thumb = r.rendered.as_ref().unwrap();
    assert_eq!((thumb.image.width, thumb.image.height), (512, 341));
    s.accept(&r);
    let cached = s.media.get(p.id, SourceLevel::Thumb).unwrap();
    assert_eq!((cached.width, cached.height), (512, 341), "a thumbnail-sized source is kept, not the preview");
}

#[test]
fn has_source_follows_what_the_session_accepted() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    let long = p.width.max(p.height) as usize;
    assert!(!s.media.has_source(id, SourceLevel::Full));
    let r = s.render_job(id, long, long, false, true).unwrap().run();
    s.accept(&r);
    assert!(s.media.has_source(id, SourceLevel::Full));
    assert!(!s.media.has_source(id, SourceLevel::Preview));
    assert!(!s.media.has_source(PhotoId(id.0 + 1), SourceLevel::Full));
}

#[test]
fn variant_jobs_have_their_own_keys_and_hit_the_cache() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let mine = (*s.develop_of(id).unwrap()).clone();
    let with = |pid: &str| {
        let mut d = mine.clone();
        d.profile.id = pid.into();
        d
    };
    let (a, b) = (with("lc.vivid"), with("lc.bw.sepia"));
    let ja = s.variant_job(id, &a, 128).unwrap();
    let jb = s.variant_job(id, &b, 128).unwrap();
    assert_ne!(ja.key, jb.key, "keys differ per settings");
    assert_eq!(ja.key, s.variant_job(id, &a, 128).unwrap().key, "stable");
    assert_ne!(ja.key, s.variant_job(id, &a, 256).unwrap().key, "and per size");
    assert_ne!(ja.key, s.thumb_job(id, 128).unwrap().key, "not the photo's own thumbnail");
    assert_eq!(ja.level, SourceLevel::Thumb);
    let (cache, ck) = ja.cache.clone().unwrap();
    assert!(cache.get(ck).is_none());
    let r = ja.run();
    s.accept(&r);
    let first = r.rendered.unwrap().image;
    assert!(first.width.max(first.height) <= 128);
    assert!(cache.get(ck).is_some(), "rendered variants are cached");
    assert!(cache.get(jb.cache.as_ref().unwrap().1).is_none());
    // a second job for the same variant is served from the cache, pixel for pixel
    let again = s.variant_job(id, &a, 128).unwrap().run();
    assert!(again.loaded.is_none());
    assert_eq!(again.rendered.unwrap().image.as_bytes(), first.as_bytes());
    let other = jb.run().rendered.unwrap().image;
    assert_ne!(other.as_bytes(), first.as_bytes());
    // the photo's own settings never changed
    assert_eq!(*s.develop_of(id).unwrap(), mine);
    // hover previews: a loupe-sized job with other settings, its own key
    let pv = s.preview_job(id, 800, 600, true, &a).unwrap();
    assert_ne!(pv.key, s.render_job(id, 800, 600, false, true).unwrap().key);
    assert_eq!(*pv.settings, a);
}

/// An export develops from a source at least twice its long edge (a 2000 px export of a 6000 px
/// photo from the original, not the 2560 px preview, which for a raw is binned and box-reduced),
/// while on-screen views keep the cheap preview.
#[test]
fn an_export_develops_from_a_source_twice_its_size() {
    use lightcraft_pipeline::{OutputDepth, OutputSpace};
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.width.max(p.height) >= 6000, "a camera-sized demo: {}×{}", p.width, p.height);
    let job = s.export_job(id, 2000, 2000, OutputSpace::Srgb, OutputDepth::U8).unwrap();
    assert_eq!(job.level, SourceLevel::Full, "2000 px export");
    for edge in [200, 600, 1280, 1281, 2560] {
        let job = s.export_job(id, edge, edge, OutputSpace::Srgb, OutputDepth::U8).unwrap();
        assert!(job.level.max_edge() >= 2 * edge, "{edge} px export from {:?}", job.level);
    }
    assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Preview, "a view keeps the preview");
}

#[test]
fn a_thumbnail_is_cut_from_the_decoded_full_source() {
    let mut s = crate::Session::new();
    let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.ARW".into() }, "a.ARW", "ARW", 2400, 1600, "");
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
    s.media.insert(p.id, SourceLevel::Full, Arc::new(Rgb32f::from_fn(2400, 1600, |x, _| [x as f32 / 2400.0, 0.5, 0.25])));
    let job = s.thumb_job(p.id, 512).unwrap();
    assert!(matches!(job.source, SourceRef::Fit { .. }));
    let r = job.run();
    let thumb = r.rendered.as_ref().unwrap();
    assert_eq!((thumb.image.width, thumb.image.height), (512, 341));
    s.accept(&r);
    let cached = s.media.get(p.id, SourceLevel::Thumb).unwrap();
    assert_eq!((cached.width, cached.height), (512, 341), "a thumbnail-sized source is kept, not the full source");
}

/// Issue #5986: offline thumbnails (and quick views) rendered from a raw's smart preview get a new
/// cache key and fresh pixels when the smart preview file is rebuilt — including after an accepted
/// offline render retained the old decoded proxy, and for relative-WB RAWs.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rebuilt_smart_preview_gets_a_new_offline_render_cache_key() {
    let dir = crate::tests::TestDir::new("smart-preview-cache-key");
    let smart_dir = dir.join("smart");
    let mean_luma = |r: &Rendered| {
        let sum: u64 = r.image.data.iter().map(|px| u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2])).sum();
        sum / (r.image.data.len() as u64 * 3)
    };

    for relative_wb in [false, true] {
        let mut s = crate::Session::new();
        s.media.smart_dir = Some(smart_dir.clone());
        let name = if relative_wb { "offline.SR2" } else { "offline.DNG" };
        let format = if relative_wb { "SR2" } else { "DNG" };
        let original = dir.join(name);
        let mut p = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, name, format, 64, 64, "");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        if relative_wb {
            p.source_relative_wb = Some(true);
            assert!(p.relative_wb(), "test photo must use relative white balance");
        } else {
            p.as_shot_wb = Some((5500.0, 0.0));
        }
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();

        let preview = crate::smart::PreviewPath::new(&smart_dir, &p);
        let path = preview.write_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let facts = lightcraft_pipeline::SourceInfo { raw: true, relative_wb, as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
        std::fs::write(path, crate::smart::encode(&Rgb32f::filled(16, 16, [0.2; 3]), Some(&facts)).unwrap()).unwrap();

        let job1 = s.thumb_job(p.id, 64).unwrap();
        let (cache, key1) = job1.cache.clone().unwrap();
        let quick1 = s.quick_view_job(p.id, 64, true).unwrap().key;
        let r1 = job1.run();
        let first_luma = mean_luma(r1.rendered.as_ref().unwrap());
        s.accept(&r1);
        assert!(cache.get(key1).is_some(), "first offline thumbnail is cached ({format})");
        assert_eq!(s.thumb_job(p.id, 64).unwrap().cache.unwrap().1, key1, "unchanged preview reuses its cache key ({format})");

        // Rebuild the smart preview with different dimensions, brighter pixels, and updated facts.
        let updated_facts = lightcraft_pipeline::SourceInfo { raw: true, relative_wb, as_shot_temp: 6500.0, as_shot_tint: 5.0, ..Default::default() };
        std::fs::write(path, crate::smart::encode(&Rgb32f::filled(24, 24, [0.6; 3]), Some(&updated_facts)).unwrap()).unwrap();
        s.media.smart_availability.invalidate(&[path.to_path_buf()]);

        let job2 = s.thumb_job(p.id, 64).unwrap();
        let key2 = job2.cache.clone().unwrap().1;
        let quick2 = s.quick_view_job(p.id, 64, true).unwrap().key;
        assert_ne!(key1, key2, "rebuilt smart preview must not reuse the old offline thumbnail key ({format})");
        assert_ne!(quick1, quick2, "rebuilt smart preview must not reuse the old offline quick-view key ({format})");
        assert!(cache.get(key2).is_none(), "no stale thumbnail is cached under the new key ({format})");
        let r2 = job2.run();
        let second_luma = mean_luma(r2.rendered.as_ref().unwrap());
        assert!(second_luma > first_luma, "next offline render must use rebuilt proxy pixels ({format}: {second_luma} <= {first_luma})");
        assert!(cache.get(key2).is_some(), "rebuilt offline thumbnail is cached under the new key ({format})");
        assert_eq!(s.thumb_job(p.id, 64).unwrap().cache.unwrap().1, key2, "new key stays stable until rebuilt again ({format})");

        // Online relative-WB RAWs leave the proxy key salt at zero.
        if relative_wb {
            std::fs::write(&original, b"online").unwrap();
            let online_job = s.thumb_job(p.id, 64).unwrap();
            let online_key = online_job.cache.clone().unwrap().1;
            let mut online_s = crate::Session::new();
            online_s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
            assert_eq!(online_s.thumb_job(p.id, 64).unwrap().cache.unwrap().1, online_key, "online relative-WB RAW keeps unsalted key");
        }
    }
}

/// Issue #5986: a Fit thumbnail source cut from an accepted preview-level smart preview must not
/// reuse old decoded pixels after the proxy file is rebuilt.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rebuilt_smart_preview_invalidates_fit_source_pixels() {
    let dir = crate::tests::TestDir::new("smart-preview-fit-cache-key");
    let smart_dir = dir.join("smart");
    let original = dir.join("offline-fit.DNG");
    let mut s = crate::Session::new();
    s.media.smart_dir = Some(smart_dir.clone());
    let mut p = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, "offline-fit.DNG", "DNG", 64, 64, "");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.as_shot_wb = Some((5500.0, 0.0));
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();

    let preview = crate::smart::PreviewPath::new(&smart_dir, &p);
    let path = preview.write_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    std::fs::write(path, crate::smart::encode(&Rgb32f::filled(24, 24, [0.2; 3]), Some(&facts)).unwrap()).unwrap();

    let preview_job = s.render_job(p.id, 1024, 1024, false, true).unwrap();
    let preview_r = preview_job.run();
    assert!(preview_r.rendered.is_ok());
    s.accept(&preview_r);

    let fit_job = s.thumb_job(p.id, 64).unwrap();
    assert!(matches!(fit_job.source, SourceRef::Fit { .. }));
    let (_, key1) = fit_job.cache.clone().unwrap();
    let r1 = fit_job.run();
    let mean = |r: &Rendered| r.image.data.iter().map(|px| u64::from(px[1])).sum::<u64>() / r.image.data.len() as u64;
    let first_luma = mean(r1.rendered.as_ref().unwrap());

    std::fs::write(path, crate::smart::encode(&Rgb32f::filled(32, 32, [0.6; 3]), Some(&facts)).unwrap()).unwrap();
    s.media.smart_availability.invalidate(&[path.to_path_buf()]);

    let job2 = s.thumb_job(p.id, 64).unwrap();
    assert!(!matches!(job2.source, SourceRef::Fit { .. } | SourceRef::Loaded(_)));
    let key2 = job2.cache.clone().unwrap().1;
    assert_ne!(key1, key2);
    let r2 = job2.run();
    let second_luma = mean(r2.rendered.as_ref().unwrap());
    assert!(second_luma > first_luma, "rebuilt proxy must replace Fit source pixels ({second_luma} <= {first_luma})");
}

/// With a shared Smart Previews folder, a synchronous session must revalidate its retained proxy
/// when another session replaces the file without invalidating the first session's cache.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shared_smart_preview_rebuild_invalidates_other_sync_session_cache() {
    let dir = crate::tests::TestDir::new("smart-preview-shared-sync-session");
    let smart_dir = dir.join("smart");
    let original = dir.join("offline-shared.DNG");
    let mut p = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, "offline-shared.DNG", "DNG", 64, 64, "");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.as_shot_wb = Some((5500.0, 0.0));

    let mut s1 = crate::Session::new();
    s1.media.smart_dir = Some(smart_dir.clone());
    s1.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();

    let mut s2 = crate::Session::new();
    s2.media.smart_dir = Some(smart_dir.clone());
    s2.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();

    let preview = crate::smart::PreviewPath::new(&smart_dir, &p);
    let path = preview.write_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    std::fs::write(path, crate::smart::encode(&Rgb32f::filled(24, 24, [0.2; 3]), Some(&facts)).unwrap()).unwrap();

    let mean = |r: &Rendered| r.image.data.iter().map(|px| u64::from(px[1])).sum::<u64>() / r.image.data.len() as u64;
    let job1 = s1.thumb_job(p.id, 64).unwrap();
    let key1 = job1.cache.clone().unwrap().1;
    let r1 = job1.run();
    let first_luma = mean(r1.rendered.as_ref().unwrap());
    s1.accept(&r1);

    // Session 2 replaces the shared proxy and invalidates only its own availability cache.
    std::fs::write(path, crate::smart::encode(&Rgb32f::filled(32, 32, [0.6; 3]), Some(&facts)).unwrap()).unwrap();
    s2.media.smart_availability.invalidate(&[path.to_path_buf()]);

    let job2 = s1.thumb_job(p.id, 64).unwrap();
    assert!(!matches!(job2.source, SourceRef::Fit { .. } | SourceRef::Loaded(_)));
    let key2 = job2.cache.clone().unwrap().1;
    assert_ne!(key1, key2, "synchronous session must notice the rebuilt shared proxy");
    let r2 = job2.run();
    let second_luma = mean(r2.rendered.as_ref().unwrap());
    assert!(second_luma > first_luma, "rebuilt shared proxy must replace cached pixels ({second_luma} <= {first_luma})");
}
