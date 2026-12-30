use super::*;

fn session() -> crate::Session {
    let mut s = crate::Session::new();
    let p = Photo::new(PhotoId(1), Source::File { path: "hash-fixture.jpg".into() }, "fixture.jpg", "JPEG", 6000, 4000, "2026-01-01");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s
}
/// PERF-CULL: an unedited raw's camera JPEG is read once for the loupe and kept in memory for a
/// step back; the full-size one (zoomed in) is made at the size asked for and kept nowhere; an
/// edited raw or another file has none.
#[test]
fn camera_previews_are_kept_for_a_revisit_and_full_size_ones_are_not() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = crate::Session::new();
    let r = reads.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, edge: usize| {
        r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })
    }));
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let jpeg = Photo::new(PhotoId(2), Source::File { path: "b.jpg".into() }, "b.jpg", "JPEG", 600, 400, "2026-01-01");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(jpeg) }).unwrap();
    for _ in 0..3 {
        let q = s.quick_view_job(PhotoId(1), 48, true).unwrap();
        let r = q.run();
        assert_eq!(r.quick, Some(QuickSource::Embedded));
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "read once, then from memory");
    let full = s.embedded_full_job(PhotoId(1), 8192, None).unwrap();
    assert!(full.embedded_cache.is_none() && full.cached.is_empty() && full.small.is_none());
    assert_eq!(full.embedded.as_ref().map(|e| e.2), Some(8192));
    assert_ne!(full.key, s.quick_view_job(PhotoId(1), 48, true).unwrap().key);
    assert_eq!(full.run().quick, Some(QuickSource::Embedded));
    // issue #5629: asked to match LightCraft's render, with none kept, the camera's own look stays off screen
    let matched = s.embedded_full_job(PhotoId(1), 8192, Some(true)).unwrap();
    assert_ne!(matched.key, s.embedded_full_job(PhotoId(1), 8192, None).unwrap().key, "a matched JPEG replaces the camera's");
    assert!(matched.run().rendered.is_err(), "nothing to match it to");
    assert!(s.embedded_full_job(PhotoId(2), 8192, None).is_none(), "not a raw");
    let mut edited = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
    edited.light.exposure = 1.0;
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edited), label: "edit".into(), edited: None }).unwrap();
    assert!(s.embedded_full_job(PhotoId(1), 8192, None).is_none(), "an edit is shown rendered");
}

#[test]
fn an_inactive_denoiser_choice_keeps_the_embedded_raw_preview() {
    use lightcraft_develop::DenoiseModelPin;

    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(Rgba8::new(16, 16))));
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    let mut picked = raw.camera_defaults();
    picked.enhance.denoise_model = Some(DenoiseModelPin { id: "example".into(), version: "1".into(), sha256: None });
    raw.develop = Arc::new(picked.clone());
    let id = raw.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw.clone()) }).unwrap();
    assert!(s.embedded_thumb_is_final(&raw));
    assert_eq!(s.embedded_full_job(id, 8192, None).unwrap().run().quick, Some(QuickSource::Embedded));

    let mut preset = picked.clone();
    preset.light.exposure = 0.5;
    raw.import_look = Some(Arc::new(preset.clone()));
    raw.develop = Arc::new(preset);
    assert!(!raw.is_edited());
    assert!(!s.embedded_thumb_is_final(&raw), "the camera preview does not include the preset");

    picked.enhance.denoise = 60.0;
    s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(picked), label: "AI Denoise".into(), edited: None }).unwrap();
    assert!(s.embedded_full_job(id, 8192, None).is_none(), "active denoising requires a render");
}

/// Issue #4255: a raw imported before Remove Hot Pixels existed has the box off, and one imported since
/// has it on: either way its camera JPEG is the picture as imported, so the grid shows it and doesn't
/// decode the raw for a thumbnail.
#[test]
fn remove_hot_pixels_on_or_off_keeps_the_camera_thumbnail() {
    let mut s = crate::Session::new();
    s.media.preview_loader =
        Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })));
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.arw".into() }, "a.arw", "ARW", 6000, 4000, "2026-10-01");
    raw.kind = MediaKind::Raw;
    let imported_now = raw.camera_defaults();
    assert!(imported_now.detail.nr_outliers, "a raw imported now has the box on");
    let mut imported_before = imported_now.clone();
    imported_before.detail.nr_outliers = false;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    for (settings, what) in [(imported_before, "imported before the box"), (imported_now, "imported now")] {
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings.clone()), label: "set".into(), edited: None }).unwrap();
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert!(crate::import::has_import_look(p), "{what}");
        assert!(s.embedded_thumb_is_final(p), "{what}");
        assert!(s.embedded_full_job(PhotoId(1), 8192, None).is_some(), "{what}: the loupe's camera JPEG");
        let mut edited = settings;
        edited.light.exposure = 1.0;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edited), label: "edit".into(), edited: None }).unwrap();
        assert!(!s.embedded_thumb_is_final(s.catalog.photo(PhotoId(1)).unwrap()), "{what}: an edit is still rendered");
    }
}

/// A virtual copy shares its master's file and, unedited, its settings; its loupe stand-ins
/// are its own all the same (CodeRabbit on #3080).
#[test]
fn a_virtual_copy_has_its_own_stand_in_keys() {
    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, _: usize| None::<Rgba8>));
    for id in [1, 2] {
        let mut raw = Photo::new(PhotoId(id), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.develop = Arc::new(raw.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    }
    let quick = |s: &mut crate::Session, id: u64| s.quick_view_job(PhotoId(id), 48, true).unwrap().key;
    assert_ne!(quick(&mut s, 1), quick(&mut s, 2));
    let full = |s: &mut crate::Session, id: u64| s.embedded_full_job(PhotoId(id), 8192, None).unwrap().key;
    assert_ne!(full(&mut s, 1), full(&mut s, 2));
}

/// Settings saved by a newer LightCraft (a process number this build doesn't know) render with
/// this build's latest process, and a build that resolved the number to an older process
/// cached other pixels under the same settings hash: the persistent keys (thumbnails, the
/// loupe's view render, variants) name the process the settings render with, so those are
/// never served (review of 5a7016c8: a catalog saved with a newer process kept main's V2 thumbnails).
#[test]
fn persistent_keys_name_the_process_the_settings_render_with() {
    use lightcraft_develop::ProcessVersion;
    let mut s = session();
    let newer = DevelopSettings { process: ProcessVersion(ProcessVersion::LATEST.0 + 1), ..DevelopSettings::default() };
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(newer.clone()), label: "newer".into(), edited: None }).unwrap();
    let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let unnamed = |kind: Option<&str>, size: u64| {
        let mut h = Hasher128::new();
        h.str(&content_key(&p));
        if let Some(k) = kind {
            h.str(k);
        }
        h.u64(newer.hash64()).u64(size).u64(RENDER_CACHE_VERSION).u64(crate::camera_profiles::cache_key()).finish()
    };
    let named = |kind: Option<&str>, size: u64, process: u64| {
        let mut h = Hasher128::new();
        h.str(&content_key(&p));
        if let Some(k) = kind {
            h.str(k);
        }
        h.u64(newer.hash64()).u64(size).u64(RENDER_CACHE_VERSION).u64(process).u64(crate::camera_profiles::cache_key()).finish()
    };
    let resolved = u64::from(lightcraft_develop::Process::LATEST.version().0);
    let keys = [
        (s.thumb_job(PhotoId(1), 256).unwrap().cache.unwrap().1, None, 256),
        (s.view_key(&p, true), Some("view"), 1),
        (crate::Session::variant_key(&p, &newer, 256, 0), Some("variant"), 256),
    ];
    for (key, kind, size) in keys {
        assert_ne!(key, unnamed(kind, size), "old builds did not name their resolved process");
        assert_eq!(key, named(kind, size, resolved), "the key names the process used for rendering");
        assert_ne!(key, named(kind, size, u64::from(newer.process.0)), "the saved future number is not the resolved process");
    }
}

/// Photos on V1 and V2 keep the persistent keys builds before process V3 gave them (no process
/// in them), so their cached thumbnails, view renders and variants stay valid after upgrading
/// (review of 26cd2df1: every V1/V2 photo rendered again, and offline ones without smart
/// previews lost their thumbnails); V3 and later name their process.
#[test]
fn v1_and_v2_photos_keep_the_render_cache_keys_they_had() {
    use lightcraft_develop::Process;
    let mut s = session();
    for process in [Process::V1, Process::V2, Process::V3] {
        let settings = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings.clone()), label: "p".into(), edited: None }).unwrap();
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        let before_v3 = |kind: Option<&str>, size: u64| {
            let mut h = Hasher128::new();
            h.str(&content_key(&p));
            if let Some(k) = kind {
                h.str(k);
            }
            h.u64(settings.hash64()).u64(size).u64(RENDER_CACHE_VERSION).u64(crate::camera_profiles::cache_key()).finish()
        };
        let keys = [
            s.thumb_job(PhotoId(1), 256).unwrap().cache.unwrap().1 == before_v3(None, 256),
            s.view_key(&p, true) == before_v3(Some("view"), 1),
            crate::Session::variant_key(&p, &settings, 256, 0) == before_v3(Some("variant"), 256),
        ];
        let old = process <= Process::V2;
        assert_eq!(keys, [old; 3], "{process:?}: thumbnail, view and variant keys");
    }
}

#[test]
fn hashes_match_uncached_keys_and_are_not_recomputed_for_sizes_metadata_or_before() {
    let mut s = session();
    for edge in [256, 384, 512, 256] {
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        let b = thumb_bucket(edge);
        // Independent original formula: never asks the new hash cache for expected values.
        let settings = p.develop.hash64();
        let content = Hasher128::new().str(&content_key(&p)).finish().0 as u64;
        let expected = settings ^ ((b as u64) << 40) ^ ((b as u64) << 20) ^ 1 ^ p.id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ content.rotate_left(17);
        let disk = Hasher128::new()
            .str(&content_key(&p))
            .u64(settings)
            .u64(b as u64)
            .u64(RENDER_CACHE_VERSION)
            .u64(u64::from(p.develop.process.process().version().0))
            .u64(crate::camera_profiles::cache_key())
            .finish();
        let job = s.thumb_job(p.id, edge).unwrap();
        assert_eq!(job.key, expected);
        assert_eq!(job.cache.unwrap().1, disk);
    }
    s.catalog.apply(Op::SetRating { id: PhotoId(1), rating: 4 }).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.render_job(PhotoId(1), 256, 256, true, true).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 1);
    let mut edit = DevelopSettings::default();
    edit.light.exposure = 1.0;
    let undo = s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.thumb_job(PhotoId(1), 384).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 2);
    s.catalog.apply(undo).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 3);
}
#[test]
fn hash_cache_is_bounded_weak_and_shared_settings_remain_independent() {
    let mut hashes = SettingsHashes::default();
    let shared = Arc::new(DevelopSettings::default());
    for id in 1..=SETTINGS_HASH_ENTRIES as u64 * 3 {
        assert_eq!(hashes.get(PhotoId(id), &shared), shared.hash64());
    }
    assert_eq!(hashes.entries.len(), SETTINGS_HASH_ENTRIES);
    assert_eq!(hashes.order.len(), SETTINGS_HASH_ENTRIES);
    assert_eq!(Arc::strong_count(&shared), 1);
    let mut edit = (*shared).clone();
    edit.light.exposure = 1.0;
    let edit = Arc::new(edit);
    let a = PhotoId(10000);
    let b = PhotoId(10001);
    let initial = hashes.get(a, &shared);
    assert_eq!(hashes.get(b, &shared), initial);
    assert_ne!(hashes.get(a, &edit), initial);
    assert_eq!(hashes.get(b, &shared), initial);
    let mut s = session();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.media.clear_sources();
    assert!(s.media.settings_hashes.entries.is_empty());
    assert!(s.media.settings_hashes.order.is_empty());
}
/// A photo whose profile is a measured look is decoded by the look loader, its thumbnails too (not by the reduced
/// loader), and a decoded source serves only the kind of profile it was decoded for: switching to or from a look
/// decodes the photo again, other edits don't.
#[test]
fn a_photo_with_a_look_is_decoded_for_it() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let table =
        lightcraft_raw::profile::HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; 2], srgb_value: false };
    let info = move |deferred| SourceInfo {
        raw: true,
        camera_rgb: Some(Arc::new(lightcraft_pipeline::looks::CameraRgb {
            model: "X-T4".into(),
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            hue_sat: Some(Arc::new(table.clone())),
            deferred,
            exposure: 1.0,
        })),
        ..Default::default()
    };
    let mut s = session();
    let (plain, looks) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (p, r, l, i1, i3, i2) = (plain.clone(), plain.clone(), looks.clone(), info.clone(), info.clone(), info);
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        p.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i1(false)))
    }));
    // what grid thumbnails load with: a plain decode (no reduced copy in this file)
    s.media.reduced_loader = Some(Arc::new(move |_, _, _| {
        r.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i3(false), false))
    }));
    s.media.look_loader = Some(Arc::new(move |_, _, _| {
        l.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i2(true)))
    }));
    let render = |s: &mut crate::Session| {
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
    };
    let set = |s: &mut crate::Session, id: &str, exposure: f64| {
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.profile.id = id.into();
        d.light.exposure = exposure;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
    };
    let calls = || (plain.load(SeqCst), looks.load(SeqCst));
    render(&mut s);
    assert_eq!(calls(), (1, 0));
    set(&mut s, "look:x-t4/velvia", 0.0);
    render(&mut s);
    assert_eq!(calls(), (1, 1), "a look decodes the photo for it");
    set(&mut s, "look:x-t4/provia", 0.5);
    render(&mut s);
    assert_eq!(calls(), (1, 1), "another look or edit keeps that decode");
    set(&mut s, "lc.vivid", 0.0);
    render(&mut s);
    assert_eq!(calls(), (2, 1), "leaving the looks decodes it plainly again");
    // without a look loader (the web build) a look renders from the plain decode
    s.media.look_loader = None;
    set(&mut s, "look:x-t4/velvia", 0.0);
    render(&mut s);
    assert_eq!(calls(), (2, 1));
}

/// A photo with a denoised picture is decoded plainly (with its twin) even when its profile is a look, and that decode
/// keeps serving it: asking for the look decode would miss the cache on every render.
#[test]
fn a_denoised_photo_with_a_look_keeps_its_plain_decode() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let table =
        lightcraft_raw::profile::HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; 2], srgb_value: false };
    let info = SourceInfo {
        raw: true,
        camera_rgb: Some(Arc::new(lightcraft_pipeline::looks::CameraRgb {
            model: "X-T4".into(),
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            hue_sat: Some(Arc::new(table)),
            deferred: false,
            exposure: 1.0,
        })),
        ..Default::default()
    };
    let mut s = session();
    let (pairs, looks) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (p, l, i1, i2) = (pairs.clone(), looks.clone(), info.clone(), info);
    s.media.file_loader = Some(Arc::new(|_, _, _| Err("the pair loader decodes this photo".into())));
    s.media.look_loader = Some(Arc::new(move |_, _, _| {
        l.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i1.clone()))
    }));
    s.media.denoise.loader = Some(Arc::new(move |_, _, _, _| {
        p.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), Some(Rgb32f::new(8, 8)), i2.clone()))
    }));
    s.media.denoise.set(PhotoId(1), DenoiseSpec { product: "denoised.bin".into(), key: "k".into(), make: None });
    // a look, then slider moves: each render needs the source again
    for i in 0..3 {
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.profile.id = "look:x-t4/velvia".into();
        d.light.exposure = 0.1 * i as f64;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
    }
    assert_eq!((pairs.load(SeqCst), looks.load(SeqCst)), (1, 0), "one plain decode, kept");
}

/// A smart preview keeps the file's own colour: a photo whose profile is a measured look is decoded plainly for one,
/// and its look decode in memory doesn't stand in (a smart preview keeps no camera RGB, so the hue/saturation table
/// that decode leaves to the finishing stage would never be applied).
#[test]
fn a_smart_preview_of_a_photo_with_a_look_is_decoded_plainly() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let table =
        lightcraft_raw::profile::HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; 2], srgb_value: false };
    let info = move |deferred| SourceInfo {
        raw: true,
        camera_rgb: Some(Arc::new(lightcraft_pipeline::looks::CameraRgb {
            model: "X-T4".into(),
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            hue_sat: Some(Arc::new(table.clone())),
            deferred,
            exposure: 1.0,
        })),
        ..Default::default()
    };
    let mut s = session();
    let (plain, looks) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (p, l, i1, i2) = (plain.clone(), looks.clone(), info.clone(), info.clone());
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        p.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i1(false)))
    }));
    s.media.look_loader = Some(Arc::new(move |_, _, _| {
        l.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), i2(true)))
    }));
    let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
    d.profile.id = "look:x-t4/velvia".into();
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
    let photo = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
    // the loupe's source, decoded for the look
    s.media.insert_source(PhotoId(1), SourceLevel::Preview, DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(info(true))));
    assert!(matches!(s.media.source_ref(&photo, SourceLevel::Preview), SourceRef::Loaded(_)), "it serves the photo's renders");
    let smart = s.media.source_ref_without_profile(&photo, SourceLevel::Preview);
    assert!(!matches!(smart, SourceRef::Loaded(_)), "it doesn't stand in for a smart preview");
    let decoded = smart.load_source().unwrap();
    assert_eq!((plain.load(SeqCst), looks.load(SeqCst)), (1, 0), "decoded plainly");
    assert!(decoded.info.and_then(|i| i.camera_rgb.clone()).is_some_and(|c| !c.deferred), "with the table applied");
}
#[test]
fn source_from_before_content_reload_is_not_accepted() {
    let mut s = session();
    s.media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::new(8, 8), SourceInfo::default()))));
    let old = s.thumb_job(PhotoId(1), 256).unwrap().run();
    assert!(old.loaded.is_some());
    s.catalog
        .apply(Op::SetContent {
            id: PhotoId(1),
            width: 6000,
            height: 4000,
            file_size: 99,
            content_hash: Some("replacement".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    s.media.forget(PhotoId(1));
    s.accept(&old);
    assert_eq!(s.media.source_usage().0, 0);
}
/// A decode that started before the photo's database lens profile changed (a lens database arriving, looked up again
/// by `cmd::lens_refresh`, which drops the photo's sources) never puts its source back in the cache: the source's
/// colour was fitted through the old profile.
#[test]
fn source_from_before_a_lens_profile_change_is_not_accepted() {
    let mut s = session();
    s.media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::new(8, 8), SourceInfo::default()))));
    let old = s.thumb_job(PhotoId(1), 256).unwrap().run();
    assert!(old.loaded.is_some());
    let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(lens)) }).unwrap();
    s.media.forget(PhotoId(1));
    s.accept(&old);
    assert_eq!(s.media.source_usage().0, 0, "the old decode is dropped");
    // a decode made with the new profile is kept
    let new = s.thumb_job(PhotoId(1), 256).unwrap().run();
    s.accept(&new);
    assert_ne!(s.media.source_usage().0, 0);
}
/// A lens profile chosen by hand changes what the selector's source is decoded with, so a load made before the
/// choice is not the one the loupe waits for.
#[test]
fn the_selector_source_key_follows_a_chosen_lens_profile() {
    let mut s = session();
    let before = s.wb_source_key(PhotoId(1)).unwrap();
    let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Chosen, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(lens)) }).unwrap();
    assert!(s.wb_source_key(PhotoId(1)).unwrap() != before, "a chosen lens starts a new load");
}

/// A photo switched to a measured look is decoded for it, so the selector neither shows nor picks from the plain
/// decode still in memory, at preview size or full size, and a load made before the switch is not the one it waits for.
#[test]
fn the_selector_reads_the_decode_a_look_needs() {
    let id = PhotoId(1);
    let info = |deferred| SourceInfo {
        raw: true,
        camera_rgb: Some(Arc::new(lightcraft_pipeline::looks::CameraRgb {
            model: "X-T4".into(),
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            hue_sat: None,
            deferred,
            exposure: 1.0,
        })),
        ..Default::default()
    };
    let mut s = session();
    let made = Arc::new(Rgb32f::new(8, 8));
    let (pixels, look_info) = ((*made).clone(), info(true));
    s.media.look_loader = Some(Arc::new(move |_, _, _| Ok((pixels.clone(), look_info.clone()))));
    for level in [SourceLevel::Preview, SourceLevel::Full] {
        s.media.insert_source(id, level, source::DecodedSource::new(made.clone(), Some(info(false))));
    }
    let before = s.wb_source_key(id).unwrap();
    assert!(s.wb_source_cached(id).is_some(), "the plain decode serves a photo without a look");
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.profile.id = "look:x-t4/velvia".into();
    s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
    assert!(s.wb_source_cached(id).is_none(), "the loupe waits for the look's decode");
    assert!(s.wb_source_key(id).unwrap() != before, "which is a new load");
    let deferred = |info: SourceInfo| info.camera_rgb.is_some_and(|c| c.deferred);
    let (_, picked) = s.wb_source_now(id, true).unwrap();
    assert!(deferred(picked), "the pick reads the look's decode");
    let (_, shown) = s.wb_source_cached(id).unwrap();
    assert!(deferred(shown), "and so does the loupe");
}

/// A selector load without the denoised picture the photo has on record is not a source renders stand on, but the
/// loupe still reads its pixels (it did load); another photo's or a forgotten source is not read.
#[test]
fn the_selector_reads_a_loaded_source_the_preview_cache_refuses() {
    let id = PhotoId(1);
    let mut s = session();
    s.media.denoise.set(id, source::DenoiseSpec { product: "none.lcdn".into(), key: "k".into(), make: None });
    let key = s.wb_source_key(id).unwrap();
    let src = source::DecodedSource::new(Arc::new(Rgb32f::new(64, 64)), Some(SourceInfo::default()));
    s.wb_finish_load(crate::wb_sample::WbLoaded { id, key, result: Ok(src) }).unwrap();
    assert!(s.media.standing_source(s.catalog.photo(id).unwrap(), SourceLevel::Preview).is_none(), "no render stands on it");
    assert!(s.wb_source_cached(id).is_some(), "the loupe reads what loaded");
    s.media.forget(id);
    assert!(s.wb_source_cached(id).is_none());
}

/// When the preview-level source cannot be loaded, a thumbnail-level one in memory stands in for the pick, the sample
/// and (once its load failed) the loupe; with none in memory the load's error stands.
#[test]
fn a_pick_falls_back_to_a_thumbnail_in_memory_when_the_preview_cannot_be_loaded() {
    let id = PhotoId(1);
    let mut s = session();
    s.media.file_loader =
        Some(Arc::new(
            |_, edge, _: crate::media::RawDecode<'_>| {
                if edge > 600 { Err("the original is gone".to_string()) } else { Ok((Rgb32f::new(8, 8), SourceInfo::default())) }
            },
        ));
    assert!(s.wb_source_now(id, true).is_err(), "nothing in memory: the load's error");
    let thumb = s.source_now(id, SourceLevel::Thumb).unwrap();
    let (read, _) = s.wb_source_now(id, true).unwrap();
    assert!(Arc::ptr_eq(&read, &thumb), "the pick reads the thumbnail");
    assert!(!s.media.has_source(id, SourceLevel::Preview), "and keeps it nowhere else");
    assert!(s.wb_source_cached(id).is_none(), "the loupe tries the load first");
    let job = s.wb_load_job(id).unwrap();
    assert!(s.wb_finish_load(job.load()).is_err(), "the load's own error");
    let (shown, _) = s.wb_source_cached(id).unwrap();
    assert!(Arc::ptr_eq(&shown, &thumb), "the loupe reads what the pick reads");
}

/// A pick and a sample read the pixels the loupe shows from the held source (not another load), the held source is
/// counted in the memory report, and it goes when the photo's decode changes.
#[test]
fn a_pick_reads_the_held_source_and_a_changed_decode_releases_it() {
    let id = PhotoId(1);
    let mut s = session();
    s.media.denoise.set(id, source::DenoiseSpec { product: "none.lcdn".into(), key: "k".into(), make: None });
    let key = s.wb_source_key(id).unwrap();
    let image = Arc::new(Rgb32f::new(64, 64));
    let src = source::DecodedSource::new(image.clone(), Some(SourceInfo::default()));
    s.wb_finish_load(crate::wb_sample::WbLoaded { id, key, result: Ok(src) }).unwrap();
    assert!(s.media.usage().1.bytes > 0, "the held source is counted");
    let (read, _) = s.wb_source_now(id, true).unwrap();
    assert!(Arc::ptr_eq(&read, &image), "the pick reads the held pixels");
    s.media.denoise.set(id, source::DenoiseSpec { product: "none.lcdn".into(), key: "other".into(), make: None });
    assert!(s.wb_source_cached(id).is_none(), "another decode");
    assert_eq!(s.media.usage().1.bytes, 0, "released");
}

#[test]
fn infrared_jobs_use_the_requested_raw_source() {
    let mut s = crate::Session::new();
    let id = PhotoId(1);
    let mut photo = Photo::new(id, Source::File { path: "infrared.arw".into() }, "infrared.arw", "ARW", 32, 24, "");
    photo.kind = MediaKind::Raw;
    let stock = photo.camera_defaults();
    photo.develop = Arc::new(stock.clone());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_loader = Some(Arc::new(|_, _, with: crate::media::RawDecode<'_>| {
        let value = if with.infrared { [0.4, 0.2, 0.1] } else { [0.2; 3] };
        Ok((Rgb32f::filled(32, 24, value), SourceInfo { raw: true, relative_wb: true, ..Default::default() }))
    }));
    s.media.preview_loader = Some(Arc::new(|_, _| Some(Rgba8::new(16, 16))));
    let mut infrared = stock.clone();
    infrared.infrared = true;

    let stock_job = s.render_job(id, 1024, 1024, false, true).unwrap();
    let stock_result = stock_job.run();
    assert!(stock_result.rendered.is_ok());
    s.accept(&stock_result);
    let stock_tile = s.variant_job(id, &stock, 256).unwrap();
    assert!(matches!(stock_tile.source, SourceRef::Fit { .. }));
    let stock_key = stock_tile.key;

    let infrared_tile = s.variant_job(id, &infrared, 256).unwrap();
    assert_ne!(infrared_tile.key, stock_key);
    assert_ne!(infrared_tile.source_key, stock_tile.source_key);
    let tinted = infrared_tile.source.load_source().unwrap();
    assert!(tinted.infrared && tinted.image.data[0][0] > tinted.image.data[0][2]);
    let hover = s.preview_job(id, 1024, 1024, true, &infrared).unwrap();
    assert_eq!(hover.source_key, infrared_tile.source_key);
    assert!(hover.source.load_source().unwrap().infrared);

    let stock_wb = s.wb_source_key(id).unwrap();
    s.set_develop_keeping_wb(id, infrared, "Infrared").unwrap();
    assert!(s.wb_source_key(id).unwrap() != stock_wb, "the selector must reload after switching infrared mode");
    let infrared_job = s.render_job(id, 1024, 1024, false, true).unwrap();
    assert_eq!(infrared_job.source_key, infrared_tile.source_key);
    let infrared_result = infrared_job.run();
    assert!(infrared_result.rendered.is_ok());
    s.accept(&infrared_result);
    s.accept(&stock_result);
    let live = s.render_job(id, 1024, 1024, false, true).unwrap();
    assert!(matches!(live.source, SourceRef::Loaded(ref src) if src.infrared), "a delayed stock decode cannot replace the cached IR source");
    let before = s.render_job(id, 1024, 1024, true, true).unwrap();
    assert_eq!(before.source_key, stock_tile.source_key);
    assert!(!before.source.load_source().unwrap().infrared);
    assert!(s.quick_view_job(id, 512, true).unwrap().embedded.is_none());
    let export = s.export_job(id, 1800, 1800, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8).unwrap();
    assert_eq!(export.level, SourceLevel::Full);
    assert!(export.source.load_source().unwrap().infrared);

    s.undo_step().unwrap();
    let undone = s.render_job(id, 1024, 1024, false, true).unwrap();
    assert_eq!(undone.source_key, stock_tile.source_key);
    let undone = undone.run();
    s.accept(&undone);
    s.accept(&infrared_result);
    let live = s.render_job(id, 1024, 1024, false, true).unwrap();
    assert!(matches!(live.source, SourceRef::Loaded(ref src) if !src.infrared), "a delayed IR decode cannot replace a stock source after Undo");
}

/// The loupe's hover preview (a preset or profile under the pointer) is cached by its key, so a database lens
/// profile looked up again gives it a new key and the hover renders afresh instead of showing the old correction.
#[test]
fn a_hover_preview_key_follows_the_lens_profile() {
    let mut s = session();
    let settings = s.catalog.photo(PhotoId(1)).unwrap().develop.clone();
    let before = s.preview_job(PhotoId(1), 640, 480, true, &settings).unwrap().key;
    let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(lens)) }).unwrap();
    let after = s.preview_job(PhotoId(1), 640, 480, true, &settings).unwrap().key;
    assert_ne!(before, after);
    // one database profile looked up again as another (a newer database): the key follows the profile's contents,
    // not only whether there is one
    let gain = [-0.3, 0.0, 0.0, 0.0, 0.0];
    let vignette = lightcraft_develop::EmbeddedVignette { k: gain.into(), radius: 1.0, ..Default::default() };
    assert_eq!(format!("{:?}", vignette.k), format!("{gain:?}"), "unchanged gain profiles keep their pre-upgrade lens key");
    let other = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, vignette: Some(vignette), ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(other)) }).unwrap();
    let again = s.preview_job(PhotoId(1), 640, 480, true, &settings).unwrap().key;
    assert_ne!(after, again, "a different database profile");
}
/// The loupe asks for a hover preview only when the one it holds has another key, and draws only the one made for the
/// photo it shows: a look hovered on one photo and then on another with the same file, size and settings (a virtual
/// copy) needs a key of its own, or the second photo gets no preview at all.
#[test]
fn a_hover_preview_key_is_the_photos_own() {
    let mut s = session();
    let copy = Photo::new(PhotoId(2), Source::File { path: "hash-fixture.jpg".into() }, "fixture.jpg", "JPEG", 6000, 4000, "2026-01-01");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    let settings = s.catalog.photo(PhotoId(1)).unwrap().develop.clone();
    let key = |s: &mut crate::Session, id: u64| s.preview_job(PhotoId(id), 640, 480, true, &settings).unwrap().key;
    assert_ne!(key(&mut s, 1), key(&mut s, 2));
    // …and a file that changed on disk is another picture of the same photo
    let before = key(&mut s, 1);
    s.catalog
        .apply(Op::SetContent {
            id: PhotoId(1),
            width: 6000,
            height: 4000,
            file_size: 99,
            content_hash: Some("replacement".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    assert_ne!(before, key(&mut s, 1));
}
/// A panic while rendering (here in the decoder) used to end the pool's worker thread without
/// an answer, so the view that asked showed "Rendering…" forever. It is the job's failure now,
/// for renders and for stand-ins, answering the request it came from.
#[test]
fn a_render_that_panics_fails_instead_of_never_answering() {
    let mut s = session();
    s.media.file_loader = Some(Arc::new(|_, _, _| panic!("decoder bug")));
    let mut job = s.thumb_job(PhotoId(1), 256).unwrap();
    job.request_id = 42;
    let (key, level, source_key) = (job.key, job.level, job.source_key);
    let r = job.run();
    assert_eq!((r.request_id, r.photo, r.key, r.level, r.source_key), (42, PhotoId(1), key, level, source_key));
    assert_eq!(r.rendered.err().as_deref(), Some("the render failed unexpectedly: decoder bug"));
    let quick = QuickJob {
        request_id: 7,
        photo: PhotoId(1),
        key: 9,
        cached: Vec::new(),
        embedded: Some(("x.arw".into(), Arc::new(|_: &str, _: usize| -> Option<Rgba8> { panic!("preview reader bug") }), 256)),
        embedded_cache: None,
        embedded_on_disk: false,
        minimum_embedded_edge: None,
        small: None,
        cache_only: None,
        tone_reference: None,
    };
    let r = quick.run();
    assert_eq!((r.request_id, r.key), (7, 9));
    assert_eq!(r.rendered.err().as_deref(), Some("the render failed unexpectedly: preview reader bug"));
}

/// A raw photo's smart preview has no mosaic left: it stands in with the box on or off, so an offline raw keeps
/// reusing the decoded proxy instead of reading the file again for every render.
#[test]
fn a_smart_preview_fits_either_hot_pixel_setting() {
    let raw = SourceInfo { raw: true, ..Default::default() };
    let decoded = DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(raw));
    assert!(decoded.fits_outliers(false) && !decoded.fits_outliers(true), "a raw decode must match the box");
    let proxy = DecodedSource { from_proxy: true, ..decoded };
    assert!(proxy.fits_outliers(false) && proxy.fits_outliers(true));
}

/// The Remove Hot Pixels box decides how a raw is decoded (#1345): the loader is told, and a source decoded with
/// the other setting is not reused. A rendered file has no mosaic, so its source stays.
#[test]
fn hot_pixel_box_decodes_the_raw_again() {
    let mut s = session();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let raw = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let is_raw = raw.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, with: crate::media::RawDecode<'_>| {
        log.lock().unwrap().push(with.outliers);
        Ok((Rgb32f::new(8, 8), SourceInfo { raw: is_raw.load(std::sync::atomic::Ordering::Relaxed), ..Default::default() }))
    }));
    let set = |s: &mut crate::Session, on: bool| {
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.detail.nr_outliers = on;
        // a new edit each time, so a render cached for earlier settings is not simply shown again
        d.light.exposure += 0.1;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "box".into(), edited: None }).unwrap();
    };
    let render = |s: &mut crate::Session| {
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
    };
    render(&mut s);
    render(&mut s);
    assert_eq!(*asked.lock().unwrap(), [false], "decoded once, then cached");
    set(&mut s, true);
    render(&mut s);
    render(&mut s);
    assert_eq!(*asked.lock().unwrap(), [false, true], "switched on: decoded again with the filter, then cached");
    set(&mut s, false);
    render(&mut s);
    assert_eq!(*asked.lock().unwrap(), [false, true, false]);
    // not a raw: the box changes nothing, the cached source is kept
    raw.store(false, std::sync::atomic::Ordering::Relaxed);
    s.media.forget(PhotoId(1));
    set(&mut s, false);
    render(&mut s);
    set(&mut s, true);
    render(&mut s);
    assert_eq!(*asked.lock().unwrap(), [false, true, false, false]);
}

/// With the Detail section's eye off, Remove Hot Pixels contributes nothing either: the raw is decoded without it.
#[test]
fn detail_eye_off_decodes_the_raw_without_hot_pixel_removal() {
    let mut s = session();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, with: crate::media::RawDecode<'_>| {
        log.lock().unwrap().push(with.outliers);
        Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, ..Default::default() }))
    }));
    for eye in [true, false] {
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.detail.nr_outliers = true;
        d.set_section_enabled("detail", eye);
        d.light.exposure += 0.1;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "eye".into(), edited: None }).unwrap();
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
    }
    assert_eq!(*asked.lock().unwrap(), [true, false]);
}

/// CodeRabbit on #3544: a stand-in job decoding a camera JPEG when Discard Preview Cache clears the
/// cache doesn't put the picture back: it writes for the generation it was made in (memory and
/// disk alike), as render jobs do.
#[test]
fn a_camera_jpeg_decoded_across_a_cache_clear_is_not_kept() {
    for on_disk in [false, true] {
        let cache = Arc::new(PreviewCache::memory(64 << 20));
        let made_in = cache.generation();
        let key = Hash128(5);
        let quick = QuickJob {
            request_id: 1,
            photo: PhotoId(1),
            key: 2,
            cached: Vec::new(),
            embedded: Some(("x.arw".into(), Arc::new(|_: &str, _: usize| Some(Rgba8::new(16, 16))), 256)),
            embedded_cache: Some((cache.clone(), key, made_in)),
            embedded_on_disk: on_disk,
            minimum_embedded_edge: None,
            small: None,
            cache_only: None,
            tone_reference: None,
        };
        // the user discards the cache while the job is on its way
        cache.clear();
        assert!(quick.run().rendered.is_ok(), "the stand-in is still shown");
        assert!(cache.get_memory(key).is_none(), "on disk {on_disk}: nothing kept in the cleared cache");
        // a job made after the clear keeps it as before
        let quick = QuickJob {
            request_id: 1,
            photo: PhotoId(1),
            key: 2,
            cached: Vec::new(),
            embedded: Some(("x.arw".into(), Arc::new(|_: &str, _: usize| Some(Rgba8::new(16, 16))), 256)),
            embedded_cache: Some((cache.clone(), key, cache.generation())),
            embedded_on_disk: on_disk,
            minimum_embedded_edge: None,
            small: None,
            cache_only: None,
            tone_reference: None,
        };
        assert!(quick.run().rendered.is_ok());
        assert!(cache.get_memory(key).is_some(), "on disk {on_disk}: kept when made after the clear");
    }
}

/// A raw imported on the relative white balance scale (6500 / 0 meaning as shot) before its camera was edited in
/// Kelvin still looks as the camera rendered it, whether or not its as-shot white has been read since: the numbers
/// As Shot stores don't change how it renders. Its thumbnail is the camera's JPEG, not a decode of the whole raw.
#[test]
fn as_shot_on_the_old_relative_scale_keeps_the_camera_thumbnail() {
    let mut s = crate::Session::new();
    s.media.preview_loader =
        Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })));
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "IMG_1370.CR3".into() }, "IMG_1370.CR3", "CR3", 6000, 4000, "2026-10-01");
    raw.kind = MediaKind::Raw;
    raw.meta.camera = "Canon Canon EOS R8".into();
    assert!(!raw.relative_wb(), "the R8 is edited in Kelvin");
    assert_eq!(raw.camera_defaults().wb.scale, lightcraft_develop::WbScale::Kelvin, "its defaults are on the Kelvin scale");
    raw.develop = Arc::new(lightcraft_develop::DevelopSettings::for_raw(6500.0, 0.0));
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    for as_shot in [None, Some((3109.0, 2.0))] {
        s.catalog.apply(Op::SetAsShotWb { id: PhotoId(1), wb: as_shot }).unwrap();
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert!(crate::import::has_import_look(p), "as-shot white {as_shot:?}");
        assert!(s.embedded_thumb_is_final(p), "as-shot white {as_shot:?}");
    }
    let mut custom = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
    custom.wb.mode = lightcraft_develop::WbMode::Custom;
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(custom), label: "wb".into(), edited: None }).unwrap();
    assert!(!s.embedded_thumb_is_final(s.catalog.photo(PhotoId(1)).unwrap()), "a white balance of one's own is rendered");
}

/// A grid thumbnail never reads an online-only original: reading it makes the cloud client download the file, and a
/// grid scrolled through a synced library would download it photo by photo. Such a photo shows the thumbnail kept
/// for it (a Lightroom preview, an earlier render) or none, while a file on this computer is read as before, and a
/// preview build asked for still renders the online-only one.
#[test]
fn a_grid_thumbnail_never_reads_an_online_only_original() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let reads = Arc::new(AtomicUsize::new(0));
    let mut s = crate::Session::new();
    let r = reads.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        r.fetch_add(1, SeqCst);
        Ok((Rgb32f::new(8, 8), SourceInfo::default()))
    }));
    let r = reads.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, edge: usize| {
        r.fetch_add(1, SeqCst);
        Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })
    }));
    s.media.online_only = |p| p.starts_with("cloud");
    for (id, path) in [(1, "cloud/a.cr3"), (2, "local/b.cr3")] {
        let mut raw = Photo::new(PhotoId(id), Source::File { path: path.into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.develop = Arc::new(raw.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    }
    // the online-only photo: neither its camera preview nor its raw is read
    let job = s.thumb_job(PhotoId(1), 256).unwrap();
    let quick = s.quick_thumb_job(&job).unwrap();
    assert!(quick.run().rendered.is_err());
    assert!(job.clone().run().rendered.is_err());
    assert_eq!(reads.load(SeqCst), 0, "the file is never opened");
    // …but the thumbnail kept for it is shown
    let (cache, key) = job.cache.clone().unwrap();
    cache.put(key, Arc::new(Rgba8 { width: 4, height: 2, data: vec![[1, 2, 3, 255]; 8] }));
    assert!(s.quick_thumb_job(&job).unwrap().run().rendered.is_ok());
    assert!(s.thumb_job(PhotoId(1), 256).unwrap().run().rendered.is_ok());
    assert_eq!(reads.load(SeqCst), 0);
    // the file on this computer is read as before
    let local = s.thumb_job(PhotoId(2), 256).unwrap();
    assert!(s.quick_thumb_job(&local).unwrap().run().rendered.is_ok());
    assert!(reads.load(SeqCst) > 0);
    // a build asked for renders the online-only photo
    assert!(crate::cmd::previews::jobs_for(&mut s, PhotoId(1), Some(256)).iter().all(|j| j.cache_only.is_none()));
}

/// Whether an original is online only decides what a thumbnail job reads, not which source it was built with: an
/// original that became online-only while its decoded source stayed in the media cache is still not read (its
/// camera preview neither) when no thumbnail is kept.
#[test]
fn a_grid_thumbnail_of_an_online_only_original_with_a_decoded_source_reads_nothing() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let reads = Arc::new(AtomicUsize::new(0));
    let mut s = crate::Session::new();
    let r = reads.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        r.fetch_add(1, SeqCst);
        None
    }));
    s.media.online_only = |p| p.starts_with("cloud");
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "cloud/a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let mut job = s.thumb_job(PhotoId(1), 256).unwrap();
    job.source = super::source::SourceRef::Loaded(Box::new(DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), None)));
    let quick = s.quick_thumb_job(&job).unwrap();
    assert!(quick.run().rendered.is_err());
    assert_eq!(job.run().rendered.err().as_deref(), Some(super::ONLINE_ONLY));
    assert_eq!(reads.load(SeqCst), 0, "nothing is read");
}

/// Build Previews keeps the largest thumbnail size: a grid job for a smaller size of an online-only original shows it
/// shrunk, rather than the cloud, and still reads nothing.
#[test]
fn a_smaller_grid_thumbnail_of_an_online_only_original_shows_the_larger_one_kept() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let reads = Arc::new(AtomicUsize::new(0));
    let mut s = crate::Session::new();
    let r = reads.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        r.fetch_add(1, SeqCst);
        None
    }));
    s.media.online_only = |p| p.starts_with("cloud");
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "cloud/a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let job = s.thumb_job(PhotoId(1), 256).unwrap();
    let largest = s.thumb_job(PhotoId(1), 512).unwrap();
    assert!(largest.cache_only.as_ref().is_some_and(|c| c.larger.is_none()), "nothing larger than the largest");
    let (cache, _) = job.cache.clone().unwrap();
    let (_, kept) = largest.cache.clone().unwrap();
    cache.put(kept, Arc::new(Rgba8 { width: 512, height: 340, data: vec![[1, 2, 3, 255]; 512 * 340] }));
    for image in [s.quick_thumb_job(&job).unwrap().run().rendered.unwrap().image, job.clone().run().rendered.unwrap().image] {
        assert!(image.width.max(image.height) <= 256, "shrunk to the size asked for");
    }
    assert_eq!(reads.load(SeqCst), 0, "nothing is read");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_grid_upgrade_can_show_the_previous_thumbnail_without_opening_the_original() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    let path = "cloud/upgrade.cr3";
    let id = PhotoId(1);
    let mut s = crate::Session::new();
    let mut raw = Photo::new(id, Source::File { path: path.into() }, "upgrade.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let prior = |version| {
        let mut hash = Hasher128::new();
        hash.str(&content_key(&raw)).u64(raw.develop.hash64() ^ crate::files::hot_pixel_key(&raw.develop)).u64(512).u64(version);
        super::settings_hash::with_process(&mut hash, &raw.develop).u64(crate::camera_profiles::cache_key()).finish()
    };
    let previous = prior(RENDER_CACHE_VERSION - 1);
    let earlier = prior(RENDER_CACHE_VERSION - 2);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.media.online_only = |_| true;
    let reads = Arc::new(AtomicUsize::new(0));
    let calls = reads.clone();
    s.media.preview_loader = Some(Arc::new(move |_, _| {
        calls.fetch_add(1, SeqCst);
        None
    }));
    let calls = reads.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        calls.fetch_add(1, SeqCst);
        Err("original read".into())
    }));

    let dir = std::env::temp_dir().join(format!("thumb-upgrade-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::create_dir(&dir).unwrap();
    let disk = || PreviewCache::with_disk(4 << 20, &dir, 32 << 20);
    disk().put(earlier, Arc::new(Rgba8 { width: 512, height: 340, data: vec![[200, 30, 30, 255]; 512 * 340] }));
    s.media.rendered = Arc::new(disk());
    let opened = crate::read_file::count_opens(std::path::Path::new(path), || {
        for edge in [256, 512] {
            let job = s.grid_thumb_job(id, edge).unwrap();
            let (cache, current) = job.cache.clone().unwrap();
            for r in [s.quick_thumb_job(&job).unwrap().run(), job.run()] {
                assert_eq!(r.quick, Some(QuickSource::Previous));
                let image = r.rendered.unwrap().image;
                assert_eq!(image.width, edge);
                assert!(image.data[0][0] > image.data[0][2]);
            }
            assert!(cache.get(current).is_none());
            assert_eq!(s.thumb_job(id, edge).unwrap().run().rendered.err().as_deref(), Some(ONLINE_ONLY));
        }
        // A more recent provisional image takes priority over an older one.
        s.media.rendered.put(previous, Arc::new(Rgba8 { width: 512, height: 340, data: vec![[20, 200, 30, 255]; 512 * 340] }));
        let job = s.grid_thumb_job(id, 256).unwrap();
        for r in [s.quick_thumb_job(&job).unwrap().run(), job.run()] {
            assert_eq!(r.quick, Some(QuickSource::Previous));
            let pixel = r.rendered.unwrap().image.data[0];
            assert!(pixel[1] > pixel[0] && pixel[1] > pixel[2]);
        }
        // An up-to-date Build Previews image beats the matching old tile.
        let current = s.thumb_job(id, 512).unwrap().cache.unwrap().1;
        s.media.rendered.put(current, Arc::new(Rgba8 { width: 512, height: 340, data: vec![[20, 30, 200, 255]; 512 * 340] }));
        let job = s.grid_thumb_job(id, 256).unwrap();
        for r in [s.quick_thumb_job(&job).unwrap().run(), job.run()] {
            let pixel = r.rendered.unwrap().image.data[0];
            assert!(pixel[2] > pixel[0]);
        }
        let undo = s
            .catalog
            .apply(Op::SetContent {
                id,
                width: 6000,
                height: 4000,
                file_size: 100,
                content_hash: Some("changed".into()),
                preview_only: None,
                preview_checked: String::new(),
            })
            .unwrap();
        assert_eq!(s.grid_thumb_job(id, 256).unwrap().run().rendered.err().as_deref(), Some(ONLINE_ONLY));
        s.catalog.apply(undo).unwrap();
    });
    assert_eq!(opened, 0);
    assert_eq!(reads.load(SeqCst), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The quick thumbnail asks whether the original is online only only when no kept picture answers: a kept camera
/// preview is shown without looking at the file.
#[test]
fn a_kept_embedded_thumbnail_is_shown_without_asking_whether_the_original_is_online_only() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, _| None));
    s.media.online_only = |_| {
        ASKED.fetch_add(1, SeqCst);
        true
    };
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "cloud/a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let job = s.thumb_job(PhotoId(1), 256).unwrap();
    let (cache, key) = job.cache.clone().unwrap();
    cache.put(super::quick::embedded_thumb_key(key), Arc::new(Rgba8 { width: 4, height: 2, data: vec![[1, 2, 3, 255]; 8] }));
    assert!(s.quick_thumb_job(&job).unwrap().run().rendered.is_ok());
    assert_eq!(ASKED.load(SeqCst), 0, "the file was not looked at");
}

/// Issue #7278: a raw developed from its sensor data with the camera's local tone mapping on has another
/// interpretation (so other thumbnail, loupe and variant keys) than before; every other photo keeps its own.
#[test]
fn the_camera_local_tone_changes_the_keys_of_a_developed_raw_only() {
    use super::session::render_interpretation;
    let off = DevelopSettings::default();
    let mut on = off.clone();
    on.profile.camera_local_tone = true;
    let photo = |format: &str, kind: MediaKind, preview_only: Option<&str>| {
        let mut p = Photo::new(PhotoId(1), Source::File { path: format!("a.{format}") }, format, format, 6000, 4000, "2026-01-01");
        p.kind = kind;
        p.preview_only = preview_only.map(str::to_string);
        p
    };
    // (a raw with a decoder of its own, ORF, and one without)
    for format in ["DNG", "ORF"] {
        let raw = photo(format, MediaKind::Raw, None);
        assert_ne!(render_interpretation(&raw, &on), render_interpretation(&raw, &off), "{format}: developed from the sensor");
        let embedded = photo(format, MediaKind::Raw, Some("a preview"));
        assert_eq!(render_interpretation(&embedded, &on), render_interpretation(&embedded, &off), "{format}: shown from its preview");
    }
    let jpeg = photo("JPEG", MediaKind::Image, None);
    assert_eq!(render_interpretation(&jpeg, &on), render_interpretation(&jpeg, &off), "a rendered image");
    assert_eq!(render_interpretation(&jpeg, &off), 0, "other photos keep their keys");
}

/// Issue #7278: the camera's own JPEG of an unedited raw never went through the sensor render, so the one kept before
/// stays its thumbnail, shown for an online-only original without reading it; only the renders are made again.
#[test]
fn a_kept_camera_jpeg_of_a_raw_with_the_camera_local_tone_keeps_its_key() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    static READ: AtomicUsize = AtomicUsize::new(0);
    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, _| {
        READ.fetch_add(1, SeqCst);
        None
    }));
    s.media.online_only = |_| true;
    for (id, local_tone) in [(1, true), (2, false)] {
        let mut raw = Photo::new(PhotoId(id), Source::File { path: "cloud/a.dng".into() }, "a.dng", "DNG", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.proraw_local_tone = local_tone;
        raw.develop = Arc::new(raw.camera_defaults());
        assert_eq!(raw.develop.profile.camera_local_tone, local_tone);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    }
    let without = s.thumb_job(PhotoId(2), 256).unwrap();
    assert_eq!(without.original_keys.embedded, None, "without it the keys are the render's");
    let job = s.thumb_job(PhotoId(1), 256).unwrap();
    let kept = job.original_keys.embedded.expect("the camera JPEG has a key of its own");
    assert_ne!(Some(kept), job.cache.as_ref().map(|c| c.1), "the render's key has the local tone mapping in it");
    let (cache, _) = job.cache.clone().unwrap();
    cache.put(super::quick::embedded_thumb_key(kept), Arc::new(Rgba8 { width: 4, height: 2, data: vec![[1, 2, 3, 255]; 8] }));
    assert!(s.quick_thumb_job(&job).unwrap().run().rendered.is_ok(), "the kept camera JPEG answers");
    assert_eq!(READ.load(SeqCst), 0, "the original was not read");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn previous_camera_jpeg_answers_only_the_quick_grid_job() {
    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| panic!("the cloud original must not be opened")));
    s.media.online_only = |_| true;
    let id = PhotoId(1);
    let mut raw = Photo::new(id, Source::File { path: "cloud/old.dng".into() }, "old.dng", "DNG", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.proraw_local_tone = true;
    raw.develop = Arc::new(raw.camera_defaults());
    // The camera JPEG predates the local tone correction (#7278). Its key never included the sensor's new salt.
    let mut hash = Hasher128::new();
    hash.str(&content_key(&raw)).u64(raw.develop.hash64() ^ crate::files::hot_pixel_key(&raw.develop)).u64(512).u64(RENDER_CACHE_VERSION - 1);
    let old = super::settings_hash::with_process(&mut hash, &raw.develop).u64(crate::camera_profiles::cache_key()).finish();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let cache = s.media.rendered.clone();
    let tile = Arc::new(Rgba8::new(512, 340));
    cache.put(super::quick::embedded_thumb_key(old), tile.clone());
    for edge in [256, 512] {
        let grid = s.grid_thumb_job(id, edge).unwrap();
        let quick = s.quick_thumb_job(&grid).unwrap();
        let current = quick.embedded_cache.as_ref().unwrap().1;
        let result = quick.run();
        assert_eq!(result.quick, Some(QuickSource::Previous));
        assert_eq!(result.rendered.unwrap().image.width, edge);
        assert!(cache.get(current).is_none());
        assert_eq!(grid.run().rendered.err().as_deref(), Some(ONLINE_ONLY));
    }
    let job = s.thumb_job(id, 512).unwrap();
    assert_eq!(s.quick_thumb_job(&job).unwrap().run().rendered.err().as_deref(), Some(ONLINE_ONLY));
    let small = s.grid_thumb_job(id, 256).unwrap();
    for (edge, colour) in [(384, [20, 200, 30, 255]), (512, [20, 30, 200, 255])] {
        let large = s.grid_thumb_job(id, edge).unwrap();
        let current = s.quick_thumb_job(&large).unwrap().embedded_cache.unwrap().1;
        cache.put(current, Arc::new(Rgba8 { width: edge, height: edge / 2, data: vec![colour; edge * (edge / 2)] }));
        let answer = s.quick_thumb_job(&small).unwrap().run();
        assert_eq!(answer.quick, Some(QuickSource::Embedded));
        let image = answer.rendered.unwrap().image;
        assert_eq!(image.width, 256);
        assert_eq!(image.data[0], colour);
    }
    assert_eq!(small.run().rendered.err().as_deref(), Some(ONLINE_ONLY), "the sensor job cannot use a camera JPEG");
    cache.put(old, tile);
    assert_eq!(s.grid_thumb_job(id, 512).unwrap().run().rendered.err().as_deref(), Some(ONLINE_ONLY), "the old sensor render stays invalid");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn previous_original_survives_a_smart_preview_route_to_a_returned_placeholder() {
    let dir = crate::tests::TestDir::new("returned-placeholder");
    let file = dir.join("old.dng");
    let path = file.to_string_lossy().into_owned();
    let id = PhotoId(1);
    let mut raw = Photo::new(id, Source::File { path: path.clone() }, "old.dng", "DNG", 6000, 4000, "2026-01-01");
    raw.kind = MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let mut s = crate::Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| panic!("the placeholder was opened")));
    s.media.online_only = |path| path.is_file();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let original = s.grid_thumb_job(id, 512).unwrap();
    let old = original.cache_only.unwrap().previous.unwrap()[0].0;
    let proxies = dir.join("previews");
    let proxy = crate::smart::PreviewPath::new(&proxies, s.catalog.photo(id).unwrap());
    std::fs::create_dir_all(proxy.write_path().parent().unwrap()).unwrap();
    let bytes = crate::smart::encode(&lightcraft_raster::Rgb32f::new(2, 2), Some(&SourceInfo { raw: true, ..Default::default() })).unwrap();
    std::fs::write(proxy.write_path(), bytes).unwrap();
    s.media.smart_dir = Some(proxies);
    let job = s.grid_thumb_job(id, 256).unwrap();
    assert!(job.original_keys.cache.is_some(), "the job was prepared with the proxy's WB");
    std::fs::write(&file, []).unwrap();
    let tile = |colour| Arc::new(Rgba8 { width: 512, height: 340, data: vec![colour; 512 * 340] });
    s.media.rendered.put(old, tile([220, 0, 0, 255]));
    for r in [s.quick_thumb_job(&job).unwrap().run(), job.clone().run()] {
        assert_eq!(r.quick, Some(QuickSource::Previous));
        assert_eq!(r.rendered.unwrap().image.width, 256);
    }
    let salted = job.cache_only.as_ref().unwrap().previous.unwrap()[0].1.unwrap();
    s.media.rendered.put(salted, tile([0, 220, 0, 255]));
    let pixel = job.clone().run().rendered.unwrap().image.data[0];
    assert!(pixel[1] > pixel[0], "the proxy's own previous render wins");

    s.media.rendered.put(original.cache.unwrap().1, tile([0, 0, 220, 255]));
    for r in [s.quick_thumb_job(&job).unwrap().run(), job.run()] {
        assert_ne!(r.quick, Some(QuickSource::Previous));
        let image = r.rendered.unwrap().image;
        assert_eq!(image.width, 256);
        assert_eq!(image.data[0], [0, 0, 220, 255]);
    }
}
