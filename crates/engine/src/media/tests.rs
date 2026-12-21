use super::*;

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
    assert!(explicit.cached_view().is_none(), "a 2560 px view must not satisfy an explicit 3840 px edge through the display fit");
    assert!(cache.put_at(job.cache_generation, key, Arc::new(Rgba8::from_fn(3840, 2560, |_, _| [128, 128, 128, 255]))));
    assert!(explicit.cached_view().is_some(), "a view that reaches the explicit edge is reused");
}

#[test]
fn full_sources_revisit_region_jobs_without_decoding_and_keep_decoder_facts() {
    use lightcraft_pipeline::PixelWindow;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let info = SourceInfo { raw: true, relative_wb: true, ..Default::default() };
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let decoded_info = info.clone();
    let mut s = crate::Session::new();
    s.media.set_budget(1 << 20);
    s.media.denoise.loader = Some(Arc::new(move |path, edge, _, _| {
        assert_eq!(edge, usize::MAX);
        counted.fetch_add(1, Ordering::Relaxed);
        let mut image = Rgb32f::new(3000, 2);
        image.data.fill(if path == "a.arw" { [0.1, 0.2, 0.3] } else { [0.3, 0.2, 0.1] });
        Ok((image, Some(Rgb32f::new(3000, 2)), decoded_info.clone()))
    }));
    for (id, path) in [(PhotoId(1), "a.arw"), (PhotoId(2), "b.arw")] {
        let mut p = Photo::new(id, Source::File { path: path.into() }, path, "ARW", 3000, 2, "2026-01-01");
        let mut settings = DevelopSettings::default();
        settings.enhance.denoise = 50.0;
        p.develop = Arc::new(settings);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.media.denoise.set(id, DenoiseSpec { product: format!("{path}.lcdn").into(), key: path.into(), make: None });
    }
    let window = PixelWindow { x: 1000, y: 0, w: 16, h: 2 };
    // This job already owns an uncached decode request before either original is accepted.
    let late = s.region_job(PhotoId(1), 3000, 2, window, true).unwrap();
    let mut pixels = Vec::new();
    let mut twins = Vec::new();
    for id in [PhotoId(1), PhotoId(2), PhotoId(1), PhotoId(2)] {
        s.selection.active = Some(id);
        let job = s.region_job(id, 3000, 2, window, true).unwrap();
        assert_eq!(job.level, SourceLevel::Full);
        let result = job.run();
        assert_eq!(result.loaded.is_some(), pixels.len() < 2);
        s.accept(&result);
        assert_eq!(s.source_info(id), SourceInfo { native_long: Some(3000), native_size: Some((3000, 2)), ..info.clone() });
        let cached = s.media.get_source(id, SourceLevel::Full).unwrap();
        let twin = cached.denoised.as_ref().unwrap();
        if pixels.len() < 2 {
            twins.push(twin.clone());
        } else {
            assert!(Arc::ptr_eq(twin, &twins[pixels.len() - 2]), "the cached denoised twin survives revisits");
        }
        assert!(cached.bytes() >= 3 * 3000 * 2 * 12, "the twin and lazy mix stay within the shared accounting");
        pixels.push(result.rendered.unwrap().image.data.clone());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(pixels[0], pixels[2]);
    assert_eq!(pixels[1], pixels[3]);
    assert_ne!(pixels[0], pixels[1]);
    assert_eq!(s.media.usage().2.count, 2);
    s.media.set_budget(0);
    assert!(s.media.has_source(PhotoId(2), SourceLevel::Full));
    assert!(!s.media.has_source(PhotoId(1), SourceLevel::Full));
    let late = late.run();
    assert!(late.loaded.is_some());
    s.accept(&late);
    assert!(s.media.has_source(PhotoId(2), SourceLevel::Full), "a late neighbour decode cannot evict the foreground");
    assert!(!s.media.has_source(PhotoId(1), SourceLevel::Full));
    let foreground = s.region_job(PhotoId(2), 3000, 2, window, true).unwrap().run();
    assert!(foreground.loaded.is_none());
    assert_eq!(foreground.rendered.unwrap().image.data, pixels[1]);
}

#[test]
fn full_prefetch_serves_native_region_jobs_only_when_budget_allows() {
    use lightcraft_pipeline::PixelWindow;
    let edges = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = edges.clone();
    let mut s = crate::Session::new();
    for id in [PhotoId(1), PhotoId(2)] {
        let p = Photo::new(id, Source::File { path: format!("prefetch-{}.arw", id.0) }, "prefetch.arw", "ARW", 3000, 40, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.selection.active = Some(PhotoId(1));
    s.media.file_loader = Some(Arc::new(move |_, edge, _| {
        observed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(edge);
        // Native and preview decodes agree with the catalog's actual 3000 x 40 source size.
        let width = 3000.min(edge);
        let height = (40.0 * width as f64 / 3000.0).round().max(1.0) as usize;
        let mut image = Rgb32f::new(width, height);
        for (i, pixel) in image.data.iter_mut().enumerate() {
            *pixel = [0.1 + (i % width) as f32 / (2 * width) as f32, 0.2, 0.3];
        }
        Ok((image, SourceInfo { raw: true, relative_wb: true, ..Default::default() }))
    }));
    let b = PhotoId(2);
    let window = PixelWindow { x: 1000, y: 10, w: 16, h: 12 };
    let direct = s.region_job(b, 3000, 40, window, true).unwrap().run().rendered.unwrap().image;
    assert_eq!(*edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner), vec![usize::MAX]);
    edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    s.media.set_budget(2 << 30);
    let preview_key = s.loupe_job(b, 800, 800, true).unwrap().key;
    let warm = s.prefetch_job(b, 800, 800, true, true, None).unwrap();
    assert_eq!((warm.request.max_w, warm.request.max_h), (800, 800));
    assert_eq!(warm.level, SourceLevel::Full);
    assert_eq!(warm.key, preview_key ^ (((SourceLevel::Preview as u64) ^ (SourceLevel::Full as u64)) << 60));
    let warm = warm.run();
    assert!(warm.rendered.as_ref().unwrap().image.width.max(warm.rendered.as_ref().unwrap().image.height) <= 800);
    assert_eq!((warm.loaded.as_ref().unwrap().image.width, warm.loaded.as_ref().unwrap().image.height), (3000, 40));
    s.accept(&warm);
    assert_eq!(*edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner), vec![usize::MAX]);
    let region = s.region_job(b, 3000, 40, window, true).unwrap().run();
    assert!(region.loaded.is_none());
    assert_eq!(region.rendered.unwrap().image.data, direct.data);
    assert_eq!(*edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner), vec![usize::MAX]);
    // Keep the published 800 x 800 request: low budgets and Fit prefetch load previews.
    for (budget, warm_full) in [(64 << 20, true), (2 << 30, false)] {
        s.media.clear_sources();
        // A rendered view from the previous case is a valid hit that bypasses decoding.
        s.media.rendered.clear();
        s.media.set_budget(budget);
        edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        let preview = s.prefetch_job(b, 800, 800, true, warm_full, None).unwrap();
        assert_eq!((preview.request.max_w, preview.request.max_h), (800, 800));
        assert_eq!(preview.level, SourceLevel::Preview);
        assert_eq!(preview.key, preview_key);
        let preview = preview.run();
        assert!(preview.rendered.as_ref().unwrap().image.width.max(preview.rendered.as_ref().unwrap().image.height) <= 800);
        assert_eq!(preview.loaded.as_ref().unwrap().image.width, SourceLevel::Preview.max_edge());
        s.accept(&preview);
        assert_eq!(*edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner), vec![SourceLevel::Preview.max_edge()]);
        let native = s.region_job(b, 3000, 40, window, true).unwrap().run();
        assert!(native.loaded.is_some());
        assert_eq!(native.rendered.unwrap().image.data, direct.data);
        assert_eq!(*edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner), vec![SourceLevel::Preview.max_edge(), usize::MAX]);
    }
}

#[test]
fn prefetch_full_sources_remain_budget_qualified_for_tight_crops_and_large_requests() {
    let mut s = crate::Session::new();
    let id = PhotoId(1);
    let mut p = Photo::new(id, Source::File { path: "cropped.arw".into() }, "cropped.arw", "ARW", 6000, 4000, "2026-01-01");
    let mut settings = DevelopSettings::default();
    settings.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.4 };
    p.develop = Arc::new(settings);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.selection.active = Some(id);
    assert_eq!(s.loupe_job(id, 800, 800, true).unwrap().level, SourceLevel::Full);
    for (budget, warm_full) in [(64 << 20, true), (2 << 30, false)] {
        s.media.set_budget(budget);
        for edge in [800, 6000] {
            let job = s.prefetch_job(id, edge, edge, true, warm_full, None).unwrap();
            assert_eq!(job.level, SourceLevel::Preview);
            assert!(job.view_cache.is_none(), "a soft stand-in is never saved as the view preview");
            assert_eq!((job.request.max_w, job.request.max_h), (edge.min(2560), edge.min(2560)));
            match job.source {
                SourceRef::File { max_edge, .. } => assert_eq!(max_edge, SourceLevel::Preview.max_edge()),
                _ => panic!("uncached file source expected"),
            }
        }
    }
    s.media.set_budget(2 << 30);
    assert_eq!(s.prefetch_job(id, 800, 800, true, true, None).unwrap().level, SourceLevel::Full);
    s.media.denoise.set(id, DenoiseSpec { product: "cropped.lcdn".into(), key: "twin".into(), make: None });
    assert_eq!(s.prefetch_job(id, 800, 800, true, true, None).unwrap().level, SourceLevel::Preview, "native estimates reserve the twin and lazy mix");
}

#[test]
fn prefetched_full_source_from_before_content_reload_is_not_accepted() {
    let mut s = crate::Session::new();
    let id = PhotoId(1);
    let mut p = Photo::new(id, Source::File { path: "reload.arw".into() }, "reload.arw", "ARW", 3000, 2, "2026-01-01");
    p.kind = MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M3".into();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.selection.active = Some(id);
    s.media.set_budget(2 << 30);
    s.media.file_loader = Some(Arc::new(|_, edge, _| {
        assert_eq!(edge, usize::MAX);
        Ok((Rgb32f::new(3000, 2), SourceInfo { raw: true, as_shot_temp: 4986.0, as_shot_tint: -2.0, ..Default::default() }))
    }));
    let old = s.prefetch_job(id, 800, 800, true, true, None).unwrap().run();
    assert!(old.loaded.is_some());
    s.catalog
        .apply(Op::SetContent {
            id,
            width: 3000,
            height: 2,
            file_size: 99,
            content_hash: Some("replacement".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    s.media.forget(id);
    let wb = s.catalog.photo(id).unwrap().as_shot_wb;
    let log = s.pending_log.len();
    s.accept(&old);
    assert!(!s.media.has_source(id, SourceLevel::Full));
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, wb);
    assert_eq!(s.pending_log.len(), log, "stale decoder facts cannot update the replacement's metadata");
    let current = s.prefetch_job(id, 800, 800, true, true, None).unwrap().run();
    s.accept(&current);
    assert!(s.media.has_source(id, SourceLevel::Full));
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((4986.0, -2.0)), "current decoder facts still teach the catalog");
}

#[test]
fn a_foreground_at_fit_releases_the_previous_original() {
    let image = Arc::new(Rgb32f::new(8, 8));
    let mut m = MediaCache::default();
    m.set_budget(0);
    m.set_on_screen(Some(PhotoId(1)));
    m.insert(PhotoId(1), SourceLevel::Full, image.clone());
    // stepping on at 1:1: the next photo's window asks for its original, the fallback stays
    m.set_on_screen(Some(PhotoId(2)));
    m.foreground_needs_full(PhotoId(2));
    m.foreground_fits(PhotoId(2));
    assert!(m.has_source(PhotoId(1), SourceLevel::Full), "kept while the foreground's decode is pending");
    // stepping on at Fit: nothing asks for the next original, so the earlier one is not pinned
    m.set_on_screen(Some(PhotoId(3)));
    m.foreground_fits(PhotoId(3));
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full), "browsing at Fit releases the earlier original");
    m.foreground_fits(PhotoId(4));
    m.foreground_needs_full(PhotoId(4));
    assert_eq!(m.on_screen_full, Some(false), "other photos don't change the foreground's state");
}

#[test]
fn a_preview_is_cut_from_a_decoded_original_and_quiet_lookups_keep_recency() {
    let mut m = MediaCache::default();
    let p = Photo::new(PhotoId(1), Source::File { path: "a.arw".into() }, "a.arw", "ARW", 6000, 4000, "2026-01-01");
    m.insert(PhotoId(1), SourceLevel::Full, Arc::new(Rgb32f::new(6000, 4)));
    let tick = m.full[0].2;
    m.quiet = true;
    match m.source_ref(&p, SourceLevel::Preview) {
        SourceRef::Fit { max_edge, .. } => assert_eq!(max_edge, SourceLevel::Preview.max_edge()),
        _ => panic!("the preview is cut from the decoded original"),
    }
    assert_eq!(m.full[0].2, tick, "a quiet lookup leaves the original's recency as it was");
    m.quiet = false;
    let _ = m.get(PhotoId(1), SourceLevel::Full);
    assert_ne!(m.full[0].2, tick);
    m.full[0].1.from_proxy = true;
    m.availability.set_probe(Arc::new(|_| false));
    assert!(matches!(m.source_ref(&p, SourceLevel::Preview), SourceRef::Fit { .. }), "offline: use the cached proxy");
    m.availability.set_probe(Arc::new(|_| true));
    assert!(matches!(m.source_ref(&p, SourceLevel::Preview), SourceRef::File { .. }), "the original is back online");
    m.full[0].1.from_proxy = false;
    m.full[0].1.camera_profile = Some("old-profile".into());
    assert!(matches!(m.source_ref(&p, SourceLevel::Preview), SourceRef::File { .. }), "the profile changed");
    m.full[0].1.camera_profile = None;
    m.denoise.set(PhotoId(1), DenoiseSpec { product: "a.lcdn".into(), key: "a".into(), make: None });
    assert!(!matches!(m.source_ref(&p, SourceLevel::Preview), SourceRef::Fit { .. }), "a denoised twin is not cut away");
}

#[test]
fn estimated_bytes_match_the_decoded_cost_and_refuse_unknown_sizes() {
    let image = Arc::new(Rgb32f::new(30, 20));
    let plain = DecodedSource::new(image.clone(), None);
    assert_eq!(DecodedSource::estimated_bytes(30, 20, false), Some(plain.bytes()));
    let twin = DecodedSource { denoised: Some(Arc::new(Twin::new(image))), ..plain };
    assert_eq!(DecodedSource::estimated_bytes(30, 20, true), Some(twin.bytes()));
    assert_eq!(DecodedSource::estimated_bytes(0, 20, false), None);
    assert_eq!(DecodedSource::estimated_bytes(30, 0, true), None);
    assert_eq!(DecodedSource::estimated_bytes(u32::MAX, u32::MAX, true), None);
}

#[test]
fn prefetch_warms_only_beside_known_neighbour_sizes() {
    let mut s = crate::Session::new();
    s.media.set_budget(2 << 30);
    for (id, w, h) in [(1, 6000, 4000), (2, 6000, 4000), (3, 0, 0), (4, 16000, 12000)] {
        let p = Photo::new(PhotoId(id), Source::File { path: format!("{id}.arw") }, "n.arw", "ARW", w, h, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.selection.active = Some(PhotoId(1));
    assert_eq!(s.prefetch_job(PhotoId(2), 800, 800, true, true, None).unwrap().level, SourceLevel::Full);
    assert_eq!(s.prefetch_job(PhotoId(2), 800, 800, true, true, Some(PhotoId(3))).unwrap().level, SourceLevel::Preview, "size not known yet");
    assert_eq!(
        s.prefetch_job(PhotoId(2), 800, 800, true, true, Some(PhotoId(4))).unwrap().level,
        SourceLevel::Preview,
        "a 192 MP neighbour on the other side does not fit beside it"
    );
}

#[test]
fn full_sources_protect_foreground_and_retain_one_oversized_fallback() {
    let image = Arc::new(Rgb32f::new(8, 8));
    let cost = DecodedSource::new(image.clone(), None).bytes();
    let mut m = MediaCache::default();
    m.set_budget(0);
    m.set_on_screen(Some(PhotoId(1)));
    m.insert(PhotoId(1), SourceLevel::Full, image.clone());
    m.insert(PhotoId(2), SourceLevel::Full, image.clone());
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(!m.has_source(PhotoId(2), SourceLevel::Full), "background completion cannot replace the foreground");
    assert_eq!(m.usage().2.bytes, cost);
    m.set_on_screen(Some(PhotoId(3)));
    m.insert(PhotoId(2), SourceLevel::Full, image.clone());
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(m.has_source(PhotoId(2), SourceLevel::Full), "an absent foreground retains only the newest original");
    m.insert(PhotoId(3), SourceLevel::Full, image.clone());
    assert!(!m.has_source(PhotoId(2), SourceLevel::Full));
    assert!(m.has_source(PhotoId(3), SourceLevel::Full));
    m.set_on_screen(None);
    m.insert(PhotoId(4), SourceLevel::Full, image);
    assert!(!m.has_source(PhotoId(3), SourceLevel::Full));
    assert!(!m.has_source(PhotoId(4), SourceLevel::Full), "leaving Detail releases originals that cannot fit the budget");
    assert_eq!(m.usage().2.bytes, 0);
}

#[test]
fn protected_fallback_preserves_affordable_previews_thumbnails_and_rendered_views() {
    for denoised in [false, true] {
        let mut m = MediaCache::default();
        let (a, b) = (PhotoId(1), PhotoId(2));
        m.set_budget(1 << 20);
        m.set_on_screen(Some(a));
        let original = Arc::new(Rgb32f::new(512, 512));
        let mut source = DecodedSource::new(original.clone(), None);
        if denoised {
            source.denoised = Some(Arc::new(Twin::new(original.clone())));
        }
        let pinned = source.bytes();
        m.insert_source(a, SourceLevel::Full, source);
        m.insert(a, SourceLevel::Preview, Arc::new(Rgb32f::new(128, 128)));
        m.insert(b, SourceLevel::Preview, Arc::new(Rgb32f::new(128, 128)));
        m.insert(b, SourceLevel::Thumb, Arc::new(Rgb32f::new(64, 64)));
        let key = Hash128(1);
        m.rendered.put(key, Arc::new(Rgba8::new(128, 128)));
        assert!(m.held().saturating_sub(pinned) < m.budget());
        m.set_on_screen(Some(b));
        assert!(m.has_source(a, SourceLevel::Full), "keep the previous original until a native replacement arrives");
        assert!(m.has_source(a, SourceLevel::Preview));
        assert!(m.has_source(b, SourceLevel::Preview));
        assert!(m.has_source(b, SourceLevel::Thumb));
        assert!(m.rendered.get(key).is_some(), "affordable rendered views stay reusable");
        m.insert(b, SourceLevel::Thumb, Arc::new(Rgb32f::new(64, 64)));
        assert!(m.has_source(b, SourceLevel::Thumb), "reloading a thumbnail must not immediately evict it");
        m.insert(b, SourceLevel::Full, original);
        assert!(!m.has_source(a, SourceLevel::Full), "only the real foreground stays pinned once it arrives");
        assert!(m.has_source(b, SourceLevel::Full));
        assert!(m.has_source(b, SourceLevel::Thumb));
        assert!(m.has_source(b, SourceLevel::Preview));
        m.set_on_screen(None);
        assert!(!m.has_source(b, SourceLevel::Full), "leaving Detail releases oversized originals");
        assert!(m.held() <= m.budget());
    }
}

#[test]
fn full_source_replacement_forgetting_and_clearing_account_for_twins() {
    let image = Arc::new(Rgb32f::new(8, 8));
    let info = SourceInfo { raw: true, relative_wb: true, ..Default::default() };
    let source = DecodedSource::new(image.clone(), Some(info.clone()));
    let cost = source.bytes();
    let mut m = MediaCache::default();
    m.set_budget(1 << 20);
    m.insert_source(PhotoId(1), SourceLevel::Full, source.clone());
    m.insert_source(PhotoId(2), SourceLevel::Full, source.clone());
    m.set_on_screen(Some(PhotoId(1)));
    let twin = Arc::new(Twin::new(image));
    let replacement = DecodedSource { denoised: Some(twin.clone()), ..source };
    let replacement_cost = replacement.bytes();
    m.insert_source(PhotoId(1), SourceLevel::Full, replacement);
    assert_eq!(m.usage().2.count, 2);
    assert_eq!(m.usage().2.bytes, cost + replacement_cost);
    let cached = m.get_source(PhotoId(1), SourceLevel::Full).unwrap();
    assert_eq!(cached.info, Some(info));
    assert!(Arc::ptr_eq(cached.denoised.as_ref().unwrap(), &twin));
    m.set_budget(cost.saturating_sub(1));
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(!m.has_source(PhotoId(2), SourceLevel::Full));
    assert_eq!(m.usage().2.bytes, replacement_cost);
    m.forget(PhotoId(1));
    assert_eq!(m.usage().2.count, 0);
    assert_eq!(m.usage().2.bytes, 0);
    m.insert(PhotoId(2), SourceLevel::Full, cached.image);
    m.clear_sources();
    assert_eq!(m.usage().2.count, 0);
    assert_eq!(m.usage().2.bytes, 0);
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
    let same = job.clone().with_hidden_grading([false; 3]);
    assert_eq!(same.key, job.key, "nothing hidden: the job is unchanged");
    assert!(same.view_cache.is_some());
    let hidden = job.clone().with_hidden_grading([true, false, false]);
    assert_eq!(hidden.settings.grading.shadows.sat, 0.0);
    assert_eq!(hidden.settings.grading.highlights.sat, 40.0);
    assert_ne!(hidden.key, job.key, "a hidden wheel gets its own result key");
    assert!(hidden.view_cache.is_none() && hidden.cache.is_none(), "never cached as the photo's preview");
    assert_eq!(s.catalog.photo(id).unwrap().develop.grading.shadows.sat, 60.0, "the edit is untouched");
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
    assert!(!crate::cmd::previews::run_photo(vec![job]));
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

#[test]
fn full_sources_share_recency_and_budget_with_other_sources() {
    let image = Arc::new(Rgb32f::new(8, 8));
    let cost = DecodedSource::new(image.clone(), None).bytes();
    let mut m = MediaCache::default();
    m.set_budget(3 * cost);
    m.insert(PhotoId(1), SourceLevel::Full, image.clone());
    m.insert(PhotoId(2), SourceLevel::Thumb, image.clone());
    m.insert(PhotoId(3), SourceLevel::Full, image.clone());
    assert!(m.get(PhotoId(1), SourceLevel::Full).is_some());
    m.insert(PhotoId(4), SourceLevel::Full, image);
    assert!(!m.has_source(PhotoId(2), SourceLevel::Thumb), "the oldest entry across caches goes first");
    assert_eq!(m.usage().2.count, 3, "the byte budget, not a count cap, retains originals");
    m.set_budget(2 * cost);
    assert!(!m.has_source(PhotoId(3), SourceLevel::Full), "full-source reads refresh recency");
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(m.has_source(PhotoId(4), SourceLevel::Full));
    assert_eq!(m.held(), 2 * cost);
}

// Given the on-screen original alone over the budget, the photo's other sources and its neighbour's stay
// (counted, it evicted them all: each edit decoded the raw again for the thumbnail and the whole-frame render)
#[test]
fn the_on_screen_original_does_not_evict_the_other_sources() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(20 * mb);
    m.set_on_screen(Some(PhotoId(1)));
    m.insert(PhotoId(1), SourceLevel::Preview, img(500));
    m.insert(PhotoId(1), SourceLevel::Thumb, img(200));
    m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
    m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
    for (id, level) in [(1, SourceLevel::Preview), (1, SourceLevel::Thumb), (1, SourceLevel::Full), (2, SourceLevel::Preview)] {
        assert!(m.has_source(PhotoId(id), level), "{id} {level:?}");
    }
}

// An oversized foreground original survives preview preparation, then a newly foreground
// original replaces it when keeping both would exceed the standby-source budget.
#[test]
fn the_original_on_screen_stays_even_over_budget() {
    let img = |w: usize| Arc::new(Rgb32f::new(w, w));
    let mut m = MediaCache::default();
    let mb = 1 << 20;
    m.set_budget(20 * mb);
    m.set_on_screen(Some(PhotoId(1)));
    m.insert(PhotoId(1), SourceLevel::Preview, img(500));
    m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
    m.insert(PhotoId(3), SourceLevel::Thumb, img(100));
    assert!(m.has_source(PhotoId(1), SourceLevel::Full));
    m.set_on_screen(Some(PhotoId(2)));
    let next = img(1500);
    let next_cost = DecodedSource::new(next.clone(), None).bytes();
    m.insert(PhotoId(2), SourceLevel::Full, next);
    assert!(!m.has_source(PhotoId(1), SourceLevel::Full));
    assert!(m.has_source(PhotoId(2), SourceLevel::Full));
    assert!(m.held() <= 20 * mb + next_cost, "{}", m.held());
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
