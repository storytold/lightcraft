use super::*;
use lightcraft_catalog::{Catalog, Op, Photo, Source};

#[test]
fn a_second_window_tile_warns_about_a_failed_edit_over_an_older_texture() {
    use crate::{headless::Headless, tests_fixtures::SyntheticLibrary};
    use serde_json::json;
    let library = SyntheticLibrary::with_photos("second-failed-edit", 2);
    let mut h = Headless::new(library.app(), [1280.0, 900.0], 1.0);
    h.app.run("view.secondWindow", json!({"view":"compare"})).unwrap();
    assert!(h.settle(std::time::Duration::from_secs(30)));
    let slot = Slot::SecondTile(0);
    let r = &mut h.app.renderer;
    // The failed edit requested the current key. An older image stays on screen.
    let texture = r.textures.get_mut(&slot).unwrap();
    let (id, current) = (texture.photo, texture.key);
    texture.key = current.wrapping_add(1);
    r.failed.insert(slot, (current, "unreadable image".into(), r.catalog_rev, id));
    let warning = |h: &Headless| h.app.widgets.iter().any(|(name, _)| name == "second:renderFailed:0");
    h.step();
    assert!(warning(&h));
    // Undoing the edit can make the displayed texture current again.
    h.app.renderer.textures.get_mut(&slot).unwrap().key = current;
    h.step();
    assert!(!warning(&h));
}

#[test]
fn render_failures_identify_the_file_for_thumbnail_and_view_slots() {
    let source = Source::File { path: "/photos/trip/IMG_0042.nef".into() };
    for slot in [Slot::Thumb(PhotoId(42)), Slot::Main, Slot::Before, Slot::Compare(1), Slot::Region] {
        let message = render_failure_message(slot, PhotoId(42), Some(&source), "unsupported compression");
        assert!(message.contains("/photos/trip/IMG_0042.nef"), "{message}");
        assert!(message.contains("PhotoId(42)"), "{message}");
        assert!(message.ends_with(": unsupported compression"), "{message}");
    }
}

#[test]
fn render_failure_paths_are_escaped_and_missing_sources_still_identified() {
    let source = Source::File { path: "line\nbreak.nef".into() };
    let message = render_failure_message(Slot::Main, PhotoId(42), Some(&source), "decode failed");
    assert!(!message.contains('\n'));
    assert!(message.contains("line\\nbreak.nef"));
    assert!(render_failure_message(Slot::Main, PhotoId(42), None, "decode failed").contains("PhotoId(42), source unavailable"));
    let demo = Source::Demo { scene: 7 };
    assert!(render_failure_message(Slot::Main, PhotoId(42), Some(&demo), "decode failed").contains("demo scene 7"));
}

/// Issue #2682: the log could not tell a file asked for 37 times from one asked once and failing
/// inside. At debug level every request is a line naming its file, and so is how it ended when it
/// drew nothing (a failure stays the warning it was).
#[test]
fn each_render_request_and_how_it_ended_is_a_debug_line_with_its_file() {
    let ends =
        |lines: &[String]| -> Vec<String> { lines.iter().map(|l| l.rsplit_once(": ").map_or(l.clone(), |(_, end)| end.to_string())).collect() };
    let (mut app, work, ctx) = fixture();
    let slot = Slot::Thumb(PhotoId(1));
    let job = |app: &mut crate::LightcraftApp, edge| app.session.render_job(PhotoId(1), edge, edge, false, true).unwrap();
    // asked once, drawn
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 10);
    let (_, j) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, j.run());
    // asked twice: the first answer comes after the second request and is dropped
    let (a, b) = (job(&mut app, 128), job(&mut app, 160));
    app.renderer.request(slot, a, 10);
    app.renderer.request(slot, b, 10);
    let (_, b) = take_job(&work);
    let (_, a) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, a.run());
    finish(&mut app, &work, &ctx, slot, b.run());
    // a stand-in that comes back after the thumbnail itself is not used
    let quick = Slot::ThumbQuick(PhotoId(1));
    let mut j = job(&mut app, 64);
    j.request_id = lightcraft_preview::next_tick();
    app.renderer.requests.insert(quick, Requested { look: None, id: j.request_id, source: Some(j.origin.clone()) });
    finish(&mut app, &work, &ctx, quick, j.run());
    // a render still running when everything is forgotten says so once, when it comes back
    let j = job(&mut app, 200);
    app.renderer.request(slot, j, 10);
    let (_, j) = take_job(&work);
    app.renderer.forget_all();
    finish(&mut app, &work, &ctx, slot, j.run());
    assert_eq!(
        ends(&app.renderer.decisions),
        [
            "requested",
            "produced in 0 ms",
            "requested",
            "requested",
            "abandoned, a newer request replaced it",
            "produced in 0 ms",
            "abandoned, the thumbnail itself came first",
            "requested",
            "abandoned, no longer wanted when it finished"
        ]
    );
    let named = |app: &crate::LightcraftApp| {
        assert!(
            app.renderer.decisions.iter().all(|l| l.starts_with("render Thumb") && l.contains(", PhotoId(1), file \"audit.jpg\": ")),
            "{:?}",
            app.renderer.decisions
        );
    };
    named(&app);

    // a file that fails asks nothing while its failure stands, and says so when it is asked again
    let (mut app, work, ctx) = fixture();
    app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("simulated decode failure".into())));
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 10);
    let (_, j) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, j.run());
    assert_eq!(app.renderer.failure_messages.len(), 1, "the failure is the warning it was");
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 10);
    app.session.catalog.apply(Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 10);
    assert_eq!(ends(&app.renderer.decisions), ["requested", "requested again after a failure"]);
    named(&app);

    // requests that end before they run: the same render moved to another priority, a newer render
    // in its place, scrolled out of view, everything forgotten
    let (mut app, _, _) = fixture();
    app.renderer.set_offload(Box::new(Blocked));
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 5);
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 10);
    let j = job(&mut app, 128);
    app.renderer.request(slot, j, 10);
    app.renderer.evict_thumbs_within(&Default::default(), 0);
    let j = job(&mut app, 64);
    app.renderer.request(slot, j, 5);
    app.renderer.forget_all();
    assert_eq!(
        ends(&app.renderer.decisions),
        [
            "requested",
            "still waiting, moved to priority 10",
            "abandoned, a newer request replaced it before it started",
            "requested",
            "abandoned, scrolled out of view before it started",
            "requested",
            "abandoned, the renderer started over (another library, or the previews were cleared)"
        ]
    );
    named(&app);

    // a stand-in still waiting that the grid moves up while it scrolls says so
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, _, _) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0); // nothing starts until run_inline
    crate::panels::grid::request_thumb(&mut app, PhotoId(1), 384, 5);
    crate::panels::grid::request_thumb(&mut app, PhotoId(1), 384, 10);
    assert_eq!(ends(&app.renderer.decisions), ["stand-in requested", "still waiting, moved to priority 11"]);
    named(&app);
    // a view shows whichever photo is open: its file names it
    let main = Requested { look: None, id: 1, source: Some(Source::File { path: "trip/IMG_1.nef".into() }) };
    assert_eq!(
        abandoned_line(Slot::Main, Some(&main), "a newer request replaced it"),
        "render Main, file \"trip/IMG_1.nef\": abandoned, a newer request replaced it"
    );
}

pub(super) struct Blocked;
impl RenderOffload for Blocked {
    fn try_start(&mut self, _: Slot, job: RenderJob) -> Option<RenderJob> {
        Some(job)
    }
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        vec![]
    }
}
fn photo() -> Arc<Photo> {
    Arc::new(Photo::new(PhotoId(1), Source::File { path: "audit.jpg".into() }, "audit.jpg", "JPEG", 6000, 4000, "2026-01-01"))
}

#[test]
fn capture_readiness_excludes_prefetch_but_keeps_photo_and_thumbnail_work() {
    let p = photo();
    let mut session = Session::new();
    session.catalog.apply(Op::AddPhoto { photo: Box::new((*p).clone()) }).unwrap();
    // Keep real requests queued without starting native workers.
    let mut renderer = Renderer { pool: JobPool::new(0), ..Default::default() };
    renderer.prefetch(Slot::Prefetch(0), session.thumb_job(p.id, 384).unwrap(), 1);
    renderer.prefetch(Slot::Prefetch(1), session.thumb_job(p.id, 384).unwrap(), 1);
    assert_eq!(renderer.in_flight(), 2);
    assert_eq!(renderer.in_flight_without_prefetch(), 0);
    for (index, slot) in [Slot::Main, Slot::Thumb(p.id), Slot::Variant(7), Slot::Preview, Slot::ThumbQuick(p.id)].into_iter().enumerate() {
        renderer.request(slot, session.thumb_job(p.id, 384).unwrap(), 10);
        assert_eq!(renderer.in_flight_without_prefetch(), index + 1);
        assert_eq!(renderer.in_flight(), index + 3);
    }
    assert_eq!(renderer.pool.run_inline(7), 7);
    // Waiting observes a completed job without swallowing the result needed by poll.
    assert!(renderer.wait_for_worker(std::time::Duration::ZERO));
    renderer.poll(&egui::Context::default(), &mut session);
    assert_eq!(renderer.in_flight_without_prefetch(), 0);
    assert_eq!(renderer.in_flight(), 0);
}
#[test]
fn snapshot_tracks_cow_edits_undo_reload_and_replacement() {
    let mut catalog = Catalog::default();
    catalog.apply(Op::AddPhoto { photo: Box::new((*photo()).clone()) }).unwrap();
    let old = catalog.photo(PhotoId(1)).unwrap().clone();
    let mut r = Renderer::default();
    r.remember_thumb(&old, 384, 77, false, 10);
    r.pending.insert(Slot::Thumb(PhotoId(1)), (77, 10));
    assert!(r.thumb_current(&old, 384, 10));
    assert!(!r.thumb_current(&old, 512, 10));
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.light.exposure = 1.0;
    let undo = catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings), label: "edit".into(), edited: None }).unwrap();
    assert!(!r.thumb_current(catalog.photo(PhotoId(1)).unwrap(), 384, 10));
    catalog.apply(undo).unwrap();
    assert!(!r.thumb_current(catalog.photo(PhotoId(1)).unwrap(), 384, 10));
    catalog
        .apply(Op::SetContent {
            id: PhotoId(1),
            width: 6000,
            height: 4000,
            file_size: 99,
            content_hash: Some("changed".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    assert!(!r.thumb_current(catalog.photo(PhotoId(1)).unwrap(), 384, 10));
    assert!(!r.thumb_current(&photo(), 384, 10));
    r.forget_all();
    assert!(r.thumb_inputs.is_empty());
}
#[test]
fn queue_promotions_running_work_and_cancellation() {
    let p = photo();
    let slot = Slot::Thumb(p.id);
    let mut session = Session::new();
    session.catalog.apply(Op::AddPhoto { photo: Box::new((*p).clone()) }).unwrap();
    let job = session.thumb_job(p.id, 384).unwrap();
    let key = job.key;
    let mut r = Renderer::default();
    r.set_offload(Box::new(Blocked));
    r.remember_thumb(&p, 384, key, false, 5);
    r.request(slot, job, 5);
    assert!(r.thumb_current(&p, 384, 5));
    assert!(!r.thumb_current(&p, 384, 10));
    r.request(slot, session.thumb_job(p.id, 384).unwrap(), 10);
    assert_eq!(r.pending.get(&slot), Some(&(key, 10)));
    r.queue.clear(); // running work: cannot reprioritize, just as Renderer::request
    assert!(r.thumb_current(&p, 384, 5));
    r.pending.clear();
    assert!(!r.thumb_current(&p, 384, 10));
    r.evict_thumbs(&Default::default());
    assert!(r.thumb_inputs.is_empty());
}
fn queued_quick_thumbnail(id: PhotoId) -> (Arc<Photo>, QuickJob) {
    let mut session = Session::new();
    session.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.id = id;
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    session.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let p = session.catalog.photo(id).unwrap().clone();
    let job = session.thumb_job(id, 384).unwrap();
    (p, session.quick_thumb_job(&job).unwrap())
}

#[test]
fn queued_standin_promotes_from_prefetch_to_visible_without_restarting() {
    let (p, quick) = queued_quick_thumbnail(PhotoId(1));
    let (_, other) = queued_quick_thumbnail(PhotoId(2));
    let slot = Slot::ThumbQuick(p.id);
    // Deterministic queue: no native worker starts.
    let mut r = Renderer { pool: JobPool::new(0), ..Default::default() };
    r.remember_thumb(&p, 384, quick.key, true, 5);
    r.request_quick(slot, quick.clone(), 6); // grid prefetch: 5 + 1
    r.request_quick(Slot::ThumbQuick(PhotoId(2)), other, 9); // filmstrip: 8 + 1
    let request_id = r.requests[&slot].id;
    assert!(r.thumb_current(&p, 384, 5));
    assert!(!r.thumb_current(&p, 384, 10));
    r.request_quick(slot, quick.clone(), 11); // visible grid: 10 + 1
    assert!(r.thumb_current(&p, 384, 10));
    r.request_quick(slot, quick.clone(), 11);
    assert_eq!(r.requests[&slot].id, request_id);
    assert_eq!(r.pool.queued(), 2);
    r.pool.run_inline(1);
    let done = r.pool.try_recv().unwrap();
    assert_eq!(done.slot, slot);
    assert_eq!(done.result.result.request_id, request_id);
    assert_eq!(done.result.result.quick, Some(QuickSource::Embedded));
    // A finished result awaiting collection also must not start another extraction.
    r.request_quick(slot, quick, 6);
    assert!(r.thumb_current(&p, 384, 5));
    assert_eq!(r.pool.queued(), 1);
}

#[test]
fn queued_standin_demotes_when_it_leaves_the_visible_grid() {
    let (p, quick) = queued_quick_thumbnail(PhotoId(1));
    let (_, other) = queued_quick_thumbnail(PhotoId(2));
    let slot = Slot::ThumbQuick(p.id);
    let mut r = Renderer { pool: JobPool::new(0), ..Default::default() };
    r.remember_thumb(&p, 384, quick.key, true, 10);
    r.request_quick(slot, quick.clone(), 11);
    r.request_quick(Slot::ThumbQuick(PhotoId(2)), other, 9);
    assert!(!r.thumb_current(&p, 384, 5));
    r.request_quick(slot, quick, 6);
    assert!(r.thumb_current(&p, 384, 5));
    r.pool.run_inline(1);
    assert_eq!(r.pool.try_recv().unwrap().slot, Slot::ThumbQuick(PhotoId(2)));
}

#[test]
fn failures_retry_after_revision_and_quick_only_is_not_final() {
    let p = photo();
    let slot = Slot::Thumb(p.id);
    let mut r = Renderer::default();
    r.remember_thumb(&p, 384, 77, false, 10);
    r.pending.insert(Slot::ThumbQuick(p.id), (77, 11));
    assert!(!r.thumb_current(&p, 384, 10));
    r.failed.insert(slot, (77, "no decoder".into(), 0, p.id));
    assert!(r.thumb_current(&p, 384, 10));
    assert_eq!(r.failure_of(slot, p.id), Some("no decoder"));
    assert_eq!(r.failure_of(slot, PhotoId(p.id.0 + 1)), None, "another photo's error");
    r.catalog_rev = 1;
    assert!(!r.thumb_current(&p, 384, 10));
}

/// A larger texture only serves a smaller bucket when it is the recorded request's picture.
/// This isolates the key guard: under a `contains_key`-only check the first assertion below
/// would return `true`.
#[test]
fn larger_texture_for_another_key_does_not_count_as_current() {
    let p = photo();
    let slot = Slot::Thumb(p.id);
    let ctx = egui::Context::default();
    let tex = |key| Tex {
        look: None,
        key,
        photo: p.id,
        tex: ctx.load_texture(format!("thumb-{key}"), egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]), Default::default()),
        size: [1, 1],
        histogram: None,
        ms: 0.0,
        quick: None,
        full_res: false,
        first_pixel: None,
        pixels: None,
        native: None,
        slide_photo: None,
    };
    let mut r = Renderer::default();
    // A completed larger bucket: the remembered request is bucket 512, key 77.
    r.remember_thumb(&p, 512, 77, false, 10);
    // Another key's pixels (for example the picture from before an edit) may still be
    // displayed, but they are not the remembered request's picture.
    r.textures.insert(slot, tex(66));
    assert!(!r.thumb_current(&p, 256, 10), "a mismatched texture key must not serve a smaller bucket");
    r.textures.insert(slot, tex(77));
    assert!(r.thumb_current(&p, 256, 10), "the recorded key's larger texture serves the smaller bucket");
}

/// Print asks for a photo's thumbnail at the size it already has (#4849), but not behind a
/// request that failed: that size would stay failed, so the print cell asks at its own.
#[test]
fn a_failed_thumbnail_gives_no_size_to_ask_at() {
    let p = photo();
    let quick = Slot::ThumbQuick(p.id);
    let mut r = Renderer::default();
    r.remember_embedded_thumb(&p, 512, 77, 10);
    r.pending.insert(quick, (77, 11));
    assert_eq!(r.thumb_bucket(p.id), Some(512), "on its way");
    r.pending.remove(&quick);
    r.failed.insert(quick, (77, "unrecognised image format".into(), r.catalog_rev, p.id));
    assert_eq!(r.thumb_bucket(p.id), None, "failed");
}

/// Another library reuses photo ids: what the camera previews of the last one were asked at
/// is forgotten with the rest.
#[test]
fn another_library_forgets_the_embedded_thumbnail_sizes() {
    let p = photo();
    let mut r = Renderer::default();
    r.remember_embedded_thumb(&p, 128, 77, 10);
    r.forget_all();
    assert!(r.embedded_thumbs.is_empty());
}

/// Issue #2682: writes to other photos in the background (faces found, metadata read) moved
/// the catalog revision on and sent every undecodable file back to the decoder, 37 times each
/// in 154 s of idle. A failure is tried again only when its own photo changes, when the
/// catalog can't say which photos did, or, at any change, when its file is known to be missing.
#[test]
fn a_failed_thumbnail_is_retried_only_when_its_photo_changes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut catalog = Catalog::default();
    let p = photo();
    let other = PhotoId(2);
    catalog.apply(Op::AddPhoto { photo: Box::new((*p).clone()) }).unwrap();
    let other_photo = Photo::new(other, Source::File { path: "other.jpg".into() }, "other.jpg", "JPEG", 60, 40, "2026-01-01");
    catalog.apply(Op::AddPhoto { photo: Box::new(other_photo) }).unwrap();
    // the files are there (an undecodable file is still a file)
    let here = Arc::new(AtomicBool::new(true));
    let mut files = lightcraft_engine::availability::Availability::default();
    let h = here.clone();
    files.set_probe(Arc::new(move |_| h.load(Ordering::SeqCst)));
    let slot = Slot::Thumb(p.id);
    let mut r = Renderer::default();
    r.follow_catalog(&catalog, &files);
    r.failed.insert(slot, (77, "unrecognised image format".into(), r.catalog_rev, p.id));
    assert!(!r.request_needed(slot, 77, 10), "a failure stands");
    // the other photo changes, op after op, as background work does
    for rating in 1..=5 {
        catalog.apply(Op::SetRating { id: other, rating }).unwrap();
        r.follow_catalog(&catalog, &files);
        assert!(!r.request_needed(slot, 77, 10), "another photo's change (rating {rating}) retries nothing");
    }
    // a change to the photo itself is a reason to try again
    catalog.apply(Op::SetRating { id: p.id, rating: 2 }).unwrap();
    r.follow_catalog(&catalog, &files);
    assert!(r.request_needed(slot, 77, 10), "its own photo changed");
    // so is a change the catalog can't attribute to photos
    r.failed.insert(slot, (77, "unrecognised image format".into(), r.catalog_rev, p.id));
    assert!(!r.request_needed(slot, 77, 10));
    let album = catalog.alloc_album_id();
    catalog.apply(Op::AddAlbum { album: lightcraft_catalog::Album::new(album, "Trip") }).unwrap();
    r.follow_catalog(&catalog, &files);
    assert!(r.request_needed(slot, 77, 10), "which photos changed is unknown");
    // a file known to be missing (its drive unplugged) is tried at every change, as before, so
    // the photo comes back with its drive
    r.failed.insert(slot, (77, "file not found".into(), r.catalog_rev, p.id));
    here.store(false, Ordering::SeqCst);
    catalog.apply(Op::SetRating { id: other, rating: 1 }).unwrap();
    r.follow_catalog(&catalog, &files);
    assert!(r.request_needed(slot, 77, 10), "a missing file is tried again");
}

/// A photo whose file is missing, shown at two sizes at once (the grid and the filmstrip, the
/// filmstrip and the loupe's look-ahead): each caller took the other's failure for another job
/// and asked again, so the file failed, and was logged, once a frame while the app was open.
#[test]
fn a_failed_thumbnail_is_asked_once_at_each_size() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    let mut asked = 0;
    for _ in 0..30 {
        for size in [256, 512] {
            crate::panels::grid::request_thumb(&mut app, id, size, 10);
            let job = work.borrow_mut().jobs.pop();
            if let Some((slot, job)) = job {
                asked += 1;
                let mut result = job.run();
                result.rendered = Err("No such file or directory (os error 2)".into());
                finish(&mut app, &work, &ctx, slot, result);
            }
        }
    }
    assert!(app.renderer.thumb_failure(id).is_some(), "the cells show the failure");
    assert!(asked <= 2, "each size is asked once: asked {asked} times in 30 frames");
    // the photo changing is still a reason to try again
    app.session.catalog.apply(Op::SetRating { id, rating: 2 }).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    assert!(app.renderer.is_pending(Slot::Thumb(id)), "asked again once its photo changed");
}

/// A failure can depend on the size (a brush budget counted at the output size) and another size can
/// still be cached, so a thumbnail that failed at 512 is still asked for at 256; once 256 has failed
/// too, neither is asked again.
#[test]
fn a_thumbnail_failed_at_one_size_is_still_asked_at_another() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    for (size, why) in [(512, "asked at the first size"), (256, "another size is asked once")] {
        crate::panels::grid::request_thumb(&mut app, id, size, 10);
        assert!(app.renderer.is_pending(Slot::Thumb(id)), "{why}");
        let jobs = std::mem::take(&mut work.borrow_mut().jobs);
        for (slot, job) in jobs {
            let mut result = job.run();
            result.rendered = Err("over the brush budget".into());
            finish(&mut app, &work, &ctx, slot, result);
        }
    }
    for size in [512, 256] {
        crate::panels::grid::request_thumb(&mut app, id, size, 10);
    }
    assert!(work.borrow().jobs.is_empty(), "both sizes failed: none is asked again");
    assert!(!app.renderer.is_pending(Slot::Thumb(id)));
}

/// A failure must not outlive the missing file: when its drive comes
/// back (found back, with no library change), the photo is asked for again at another size.
#[test]
fn a_missing_file_found_back_is_asked_again_at_another_size() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut app, work, ctx) = fixture();
    let here = Arc::new(AtomicBool::new(false));
    let probe = {
        let h = here.clone();
        move || -> lightcraft_engine::availability::ExistsProbe {
            let h = h.clone();
            Arc::new(move |_| h.load(Ordering::SeqCst))
        }
    };
    app.session.media.availability.set_probe(probe());
    let id = PhotoId(1);
    for size in [256, 512] {
        crate::panels::grid::request_thumb(&mut app, id, size, 10);
        let job = work.borrow_mut().jobs.pop();
        if let Some((slot, job)) = job {
            let mut result = job.run();
            result.rendered = Err("No such file or directory (os error 2)".into());
            finish(&mut app, &work, &ctx, slot, result);
        }
    }
    assert!(app.renderer.thumb_failure(id).is_some());
    // another file found gone or back: this one is still missing, so its failure stands
    app.session.media.availability.set_probe(probe());
    app.renderer.poll(&ctx, &mut app.session);
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    assert!(!app.renderer.is_pending(Slot::Thumb(id)), "still missing: not asked again");
    // its drive is back
    here.store(true, Ordering::SeqCst);
    app.session.media.availability.set_probe(probe());
    app.renderer.poll(&ctx, &mut app.session);
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    assert!(app.renderer.is_pending(Slot::Thumb(id)), "found back: asked again");
}

/// An unedited raw whose file is missing is edited, so the render's failure replaces its camera preview's, and the edit
/// is undone: when the drive comes back, the preview is asked for again, not held back by the note of its first try
/// with no failure left to show.
#[test]
fn a_missing_raw_edited_and_undone_asks_for_its_preview_again_when_found_back() {
    let (mut app, work, ctx) = raw_quick_fixture();
    app.renderer.pool = JobPool::new(0);
    app.session.media.preview_loader = Some(Arc::new(|_, _| None));
    app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("No such file or directory (os error 2)".into())));
    app.session.media.availability.set_probe(Arc::new(|_| false));
    let id = PhotoId(1);
    request(&mut app);
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.failure(Slot::ThumbQuick(id)).is_some(), "the camera preview failed");

    let mut edit = (*app.session.catalog.photo(id).unwrap().develop).clone();
    edit.light.exposure += 0.5;
    app.session.commit("Exposure", Op::SetDevelop { id, settings: Arc::new(edit), label: "Exposure".into(), edited: None }).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    // (an edited raw has no embedded preview: only its render is asked for)
    request(&mut app);
    let (slot, job) = take_job(&work);
    assert_eq!(slot, Slot::Thumb(id));
    finish(&mut app, &work, &ctx, slot, job.run());
    assert!(app.renderer.failure(Slot::Thumb(id)).is_some(), "the render failed too");
    assert!(app.renderer.failure(Slot::ThumbQuick(id)).is_none(), "and replaced the preview's failure");

    app.run("edit.undo", serde_json::json!({})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    app.session.media.availability.set_probe(Arc::new(|_| true));
    app.renderer.poll(&ctx, &mut app.session);
    request(&mut app);
    assert!(app.renderer.is_pending(Slot::ThumbQuick(id)), "found back: the preview is asked for again");
}

/// Compare asks for its tiles' thumbnails at 256 px, outside `grid::request_thumb`, while the
/// filmstrip under it asks at 512 px on a 2x display, first in the frame. Compare's request
/// replaces the filmstrip's, so the failure that comes back is Compare's: each size is asked once,
/// then neither again, or the two would ask again every frame.
#[test]
fn a_failed_thumbnail_in_compare_and_the_filmstrip_is_asked_once_each() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    let mut asked = 0;
    for _ in 0..30 {
        crate::panels::grid::request_thumb(&mut app, id, 512, 8);
        crate::panels::compare::request_thumb(&mut app, id);
        let jobs = std::mem::take(&mut work.borrow_mut().jobs);
        for (slot, job) in jobs {
            asked += 1;
            let mut result = job.run();
            result.rendered = Err("No such file or directory (os error 2)".into());
            finish(&mut app, &work, &ctx, slot, result);
        }
    }
    assert!(app.renderer.thumb_failure(id).is_some(), "the tiles show the failure");
    assert!(asked <= 4, "asked {asked} times in 30 frames");
}

/// A healthy photo shown by Compare (256 px) over the filmstrip (512 px on a 2x display) settles:
/// once the 256 px thumbnail has arrived the filmstrip's request is no longer held, and Compare
/// must not replace it with its own every frame.
#[test]
fn compare_and_the_filmstrip_settle_on_a_healthy_thumbnail() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    let mut asked = 0;
    for _ in 0..30 {
        crate::panels::grid::request_thumb(&mut app, id, 512, 8);
        crate::panels::compare::request_thumb(&mut app, id);
        let jobs = std::mem::take(&mut work.borrow_mut().jobs);
        for (slot, job) in jobs {
            asked += 1;
            finish(&mut app, &work, &ctx, slot, job.run());
        }
    }
    assert!(app.renderer.thumb(id).is_some(), "the tile shows a thumbnail");
    assert!(asked <= 3, "asked {asked} times in 30 frames");
}

/// An unedited raw's thumbnail is its camera preview alone (no render behind it), so a missing
/// file fails in the quick slot. Asked at two sizes, each size asks once, then neither again
/// (`missing_or_failed_larger_embedded_preview_does_not_cover_a_smaller_cell`).
#[test]
fn a_failed_camera_preview_is_asked_once_at_each_size() {
    let (mut app, _work, ctx) = raw_quick_fixture();
    app.renderer.pool = JobPool::new(0);
    app.session.media.preview_loader = Some(Arc::new(|_, _| None));
    app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("No such file or directory (os error 2)".into())));
    let id = PhotoId(1);
    let mut asked = 0;
    for _ in 0..30 {
        for size in [512, 256] {
            crate::panels::grid::request_thumb(&mut app, id, size, 10);
            asked += app.renderer.pool.run_inline(8);
            app.renderer.poll(&ctx, &mut app.session);
        }
    }
    assert!(app.renderer.failure(Slot::ThumbQuick(id)).is_some(), "the camera preview failed");
    assert!(!app.renderer.is_pending(Slot::Thumb(id)), "no render of the raw behind it");
    assert!(asked <= 2, "asked {asked} times in 30 frames");
}

/// A quick thumbnail that answered "online only" is asked for again when a library change touches its photo, not
/// only the regular thumbnail slot; another photo's change leaves it.
#[test]
fn a_library_change_asks_again_for_an_online_only_quick_thumbnail() {
    let mut catalog = Catalog::default();
    let p = photo();
    let other = PhotoId(2);
    catalog.apply(Op::AddPhoto { photo: Box::new((*p).clone()) }).unwrap();
    let other_photo = Photo::new(other, Source::File { path: "other.jpg".into() }, "other.jpg", "JPEG", 60, 40, "2026-01-01");
    catalog.apply(Op::AddPhoto { photo: Box::new(other_photo) }).unwrap();
    // the files are there (a missing file is tried at every change)
    let mut files = lightcraft_engine::availability::Availability::default();
    files.set_probe(Arc::new(|_| true));
    let slot = Slot::ThumbQuick(p.id);
    let mut r = Renderer::default();
    r.follow_catalog(&catalog, &files);
    r.failed.insert(slot, (77, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, p.id));
    r.quick_tried.insert(slot, 77);
    catalog.apply(Op::SetRating { id: other, rating: 3 }).unwrap();
    r.follow_catalog(&catalog, &files);
    assert!(r.quick_tried.contains_key(&slot), "another photo's change retries nothing");
    catalog.apply(Op::SetRating { id: p.id, rating: 2 }).unwrap();
    r.follow_catalog(&catalog, &files);
    assert!(!r.quick_tried.contains_key(&slot), "its own photo changed");
    assert!(r.failed.contains_key(&slot), "the cloud stays until the new answer");
}

/// Cells of unedited raws request only the quick thumbnail, so retrying a regular thumbnail's online-only answer
/// also frees the quick one to be asked for again.
#[test]
fn retrying_online_only_also_frees_the_quick_thumbnail() {
    let mut r = Renderer::default();
    let id = PhotoId(1);
    r.failed.insert(Slot::Thumb(id), (7, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, id));
    r.quick_tried.insert(Slot::ThumbQuick(id), 7);
    r.retry_online_only(Some(id));
    assert!(!r.quick_tried.contains_key(&Slot::ThumbQuick(id)));
}

#[test]
fn a_fast_draft_is_drawn_in_the_frame_that_asked_for_it() {
    let mut s = Session::new();
    s.media.file_loader = Some(Arc::new(|_, _, _| Ok((lightcraft_raster::Rgb32f::new(8, 8), Default::default()))));
    s.catalog.apply(Op::AddPhoto { photo: Box::new((*photo()).clone()) }).unwrap();
    let mut r = Renderer::with_worker_threads(1);
    let ctx = egui::Context::default();
    let budget = std::time::Duration::from_secs(10);
    // the last loupe render took longer than the budget (a CPU render): not waited for
    r.last_main_ms = 1e6;
    r.request(Slot::Main, s.render_job(PhotoId(1), 64, 64, false, true).unwrap(), 100);
    r.wait_for_draft(&ctx, &mut s, budget);
    assert!(r.is_pending(Slot::Main) && !r.textures.contains_key(&Slot::Main));
    // a fast one (GPU drafts): the texture is the new render when the wait returns
    r.last_main_ms = 1.0;
    r.request(Slot::Main, s.render_job(PhotoId(1), 32, 32, false, true).unwrap(), 100);
    let want = r.wanted(Slot::Main);
    r.wait_for_draft(&ctx, &mut s, budget);
    assert!(!r.is_pending(Slot::Main));
    assert_eq!(r.textures.get(&Slot::Main).map(|t| t.key), want);
}

/// While a render runs, the window is not asked for frames at 60 fps: polling asks for a late
/// safety frame only. The pool's worker asks for one soon, for the root viewport, when the render
/// finishes, and the next poll turns it into the texture.
#[test]
fn a_pending_render_lets_the_window_sleep_until_a_worker_wakes_it() {
    use std::time::Duration;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let mut s = Session::new();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        let _ = released.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(Duration::from_secs(10));
        Ok((lightcraft_raster::Rgb32f::new(8, 8), Default::default()))
    }));
    s.catalog.apply(Op::AddPhoto { photo: Box::new((*photo()).clone()) }).unwrap();
    let mut r = Renderer::with_worker_threads(1);
    let ctx = egui::Context::default();
    let asked = Arc::new(std::sync::Mutex::new(Vec::<(egui::ViewportId, Duration)>::new()));
    let seen = asked.clone();
    ctx.set_request_repaint_callback(move |info| seen.lock().unwrap_or_else(|e| e.into_inner()).push((info.viewport_id, info.delay)));
    let raw = egui::RawInput::default();
    let poll = |r: &mut Renderer, s: &mut Session| {
        let _ = ctx.run_logic(&raw, |ctx| {
            r.poll(ctx, s);
        });
    };
    r.request(Slot::Main, s.render_job(PhotoId(1), 32, 32, false, true).unwrap(), 100);
    // (the first passes of a context ask for frames at once, which would hide the renderer's)
    for _ in 0..3 {
        poll(&mut r, &mut s);
    }
    asked.lock().unwrap().clear();
    poll(&mut r, &mut s);
    assert!(r.is_pending(Slot::Main));
    let got = asked.lock().unwrap().clone();
    assert!(!got.is_empty() && got.iter().all(|(_, d)| *d > Duration::from_millis(100)), "no quick frame while it runs: {got:?}");
    // the render ends with no poll: the worker alone asks for a frame
    asked.lock().unwrap().clear();
    drop(release);
    let t0 = std::time::Instant::now();
    while !asked.lock().unwrap().iter().any(|(v, d)| *v == egui::ViewportId::ROOT && *d <= Duration::from_millis(50)) {
        assert!(t0.elapsed() < Duration::from_secs(10), "the worker never asked for a frame: {:?}", asked.lock().unwrap());
        std::thread::sleep(Duration::from_millis(2));
    }
    poll(&mut r, &mut s);
    assert!(!r.is_pending(Slot::Main) && r.textures.contains_key(&Slot::Main));
}

#[derive(Default)]
struct Work {
    jobs: Vec<(Slot, RenderJob)>,
    finished: Vec<(Slot, RenderResult, f64)>,
}
struct Manual(std::rc::Rc<std::cell::RefCell<Work>>);
impl RenderOffload for Manual {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        self.0.borrow_mut().jobs.push((slot, job));
        None
    }
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        std::mem::take(&mut self.0.borrow_mut().finished)
    }
}
fn fixture() -> (crate::LightcraftApp, std::rc::Rc<std::cell::RefCell<Work>>, egui::Context) {
    fixture_with(Session::new(), (*photo()).clone())
}
/// An unedited raw: its embedded camera preview is its final thumbnail (the grid's quick path).
fn raw_quick_fixture() -> (crate::LightcraftApp, std::rc::Rc<std::cell::RefCell<Work>>, egui::Context) {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    fixture_with(s, raw)
}
fn fixture_with(mut s: Session, photo: Photo) -> (crate::LightcraftApp, std::rc::Rc<std::cell::RefCell<Work>>, egui::Context) {
    s.media.file_loader = Some(Arc::new(|_, _, _| {
        let mut image = lightcraft_raster::Rgb32f::new(8, 8);
        image.data.fill([0.3, 0.2, 0.1]);
        Ok((image, Default::default()))
    }));
    // (`with_fs` sets the file system's thumbnail loader, which wins over `file_loader`: thumbnails use the stub too)
    s.media.reduced_loader = None;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let mut app = crate::LightcraftApp::new(s, crate::Services::default());
    app.renderer.keep_pixels = true;
    let work = std::rc::Rc::new(std::cell::RefCell::new(Work::default()));
    app.renderer.set_offload(Box::new(Manual(work.clone())));
    let ctx = egui::Context::default();
    app.renderer.poll(&ctx, &mut app.session);
    (app, work, ctx)
}
fn take_job(work: &std::rc::Rc<std::cell::RefCell<Work>>) -> (Slot, RenderJob) {
    work.borrow_mut().jobs.pop().unwrap()
}
fn finish(app: &mut crate::LightcraftApp, work: &std::rc::Rc<std::cell::RefCell<Work>>, ctx: &egui::Context, slot: Slot, result: RenderResult) {
    work.borrow_mut().finished.push((slot, result, 0.0));
    app.renderer.poll(ctx, &mut app.session);
}
fn request(app: &mut crate::LightcraftApp) {
    crate::panels::grid::request_thumb(app, PhotoId(1), 256, 10);
}

#[test]
fn thumbnail_cpu_copies_preserve_colors_and_follow_texture_lifetime() {
    let photo = PhotoId(1);
    let opaque = [[255, 80, 0, 255], [19, 37, 249, 255]];
    let translucent = [[255, 80, 0, 255], [230, 180, 20, 96]];
    for slot in [Slot::Thumb(photo), Slot::ThumbQuick(photo)] {
        let (mut app, work, ctx) = fixture();
        let upload = |app: &mut crate::LightcraftApp, keep, data: [[u8; 4]; 2]| {
            app.renderer.keep_pixels = keep;
            let mut job = app.session.render_job(photo, 64, 64, false, true).unwrap();
            job.key = lightcraft_preview::next_tick();
            app.renderer.request(slot, job, 100);
            let (_, job) = take_job(&work);
            let mut result = job.run();
            result.rendered.as_mut().unwrap().image = lightcraft_raster::Rgba8 { width: 2, height: 1, data: data.to_vec() };
            finish(app, &work, &ctx, slot, result);
            app.renderer.textures[&slot].id()
        };
        let copy_bytes = |r: &Renderer| r.memory()["textures"]["cpuCopyBytes"].as_u64().unwrap();

        let id = upload(&mut app, false, opaque);
        assert!(app.renderer.cpu_textures().is_empty());
        assert_eq!(copy_bytes(&app.renderer), 0);

        assert_eq!(upload(&mut app, true, opaque), id);
        let cpu = app.renderer.cpu_textures_for(&HashSet::from([id]));
        assert_eq!(cpu[&id].image.size, [2, 1]);
        assert_eq!(cpu[&id].image.pixels, [egui::Color32::from_rgb(255, 80, 0), egui::Color32::from_rgb(19, 37, 249)]);
        assert_eq!(copy_bytes(&app.renderer), 6);
        assert!(app.renderer.cpu_textures_for(&HashSet::from([egui::TextureId::User(1)])).is_empty());

        assert_eq!(upload(&mut app, true, translucent), id);
        let cpu = app.renderer.cpu_textures_for(&HashSet::from([id]));
        assert_eq!(cpu[&id].image.pixels, [egui::Color32::from_rgb(255, 80, 0), egui::Color32::from_rgba_unmultiplied(230, 180, 20, 96)]);
        assert_eq!(copy_bytes(&app.renderer), 8);

        assert_eq!(upload(&mut app, true, opaque), id);
        assert_eq!(copy_bytes(&app.renderer), 6);
        app.renderer.release(slot);
        assert_eq!(copy_bytes(&app.renderer), 0);
        assert!(app.renderer.cpu_textures_for(&HashSet::from([id])).is_empty());
    }
}

/// What a [`TestScreen`] was asked to show: (the id to update, the sampling).
#[cfg(not(target_arch = "wasm32"))]
type Shown = std::sync::Arc<std::sync::Mutex<Vec<(Option<egui::TextureId>, egui::TextureOptions)>>>;

/// Draws GPU-resident renders under one fixed id, and reads them back from the test's device;
/// records the ids it frees and each `show` call.
#[cfg(not(target_arch = "wasm32"))]
struct TestScreen(
    lightcraft_engine::gpu::wgpu::Device,
    lightcraft_engine::gpu::wgpu::Queue,
    std::sync::Arc<std::sync::Mutex<Vec<egui::TextureId>>>,
    Shown,
    std::rc::Rc<std::cell::Cell<usize>>,
);
#[cfg(not(target_arch = "wasm32"))]
impl ScreenTextures for TestScreen {
    fn show(
        &mut self,
        _: &lightcraft_engine::media::ScreenFrame,
        id: Option<egui::TextureId>,
        options: egui::TextureOptions,
    ) -> Option<egui::TextureId> {
        self.3.lock().unwrap().push((id, options));
        Some(egui::TextureId::User(7))
    }
    fn free(&mut self, id: egui::TextureId) {
        self.2.lock().unwrap().push(id);
    }
    fn read(&self, frame: &lightcraft_engine::media::ScreenFrame) -> Option<egui::ColorImage> {
        self.4.set(self.4.get() + 1);
        let img = lightcraft_engine::gpu::read_texture(&self.0, &self.1, &frame.texture, frame.width, frame.height).ok()?;
        Some(color_image(&img))
    }
}

/// A headless screenshot (driven by the control channel: `keep_pixels`) of a view drawn straight
/// from the GPU has its pixels. Before, a mid-drag `ui.screenshot {"headless": true}` showed the
/// photo as a white rectangle: the GPU-resident draft left no CPU copy (review of PR #1065).
/// The test fixture with a small GPU texture (5 × 3 known texels) and a [`TestScreen`] that
/// records the ids it frees; `Err` (why the test is skipped) without a GPU adapter, or when the
/// process is ending.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::type_complexity)]
fn gpu_drawn_fixture(
    freed: std::sync::Arc<std::sync::Mutex<Vec<egui::TextureId>>>,
    shown: Shown,
    reads: std::rc::Rc<std::cell::Cell<usize>>,
) -> Result<(crate::LightcraftApp, std::rc::Rc<std::cell::RefCell<Work>>, egui::Context, lightcraft_engine::media::ScreenFrame), &'static str> {
    use lightcraft_engine::gpu::wgpu;
    // The render device (created if need be, also while another test has turned GPU rendering
    // off), or, only when no render device can exist in this process (the environment switches the
    // GPU off, or creating it failed), one device of our own for the whole process, never dropped.
    // A Vulkan instance created while other tests render on the render device on other threads
    // crashed Vulkan loaders before 1.4.345 with SIGSEGV (Vulkan-Loader#1863:
    // `vkEnumeratePhysicalDevices` unloads drivers that another thread's device call is walking).
    static OWN: std::sync::OnceLock<Option<(wgpu::Device, wgpu::Queue)>> = std::sync::OnceLock::new();
    let (device, queue) = match lightcraft_gpu::shared_device() {
        Some(shared) => shared,
        // (`gpu::begin_shutdown`: a device of our own would be created during teardown)
        None if lightcraft_gpu::shutting_down() => return Err("the process is ending: no device is created any more"),
        None => OWN
            .get_or_init(|| {
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = lightcraft_engine::gpu::backend::window_backends();
                desc.backend_options = lightcraft_engine::gpu::backend::backend_options();
                let instance = wgpu::Instance::new(desc);
                let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("test window"), ..Default::default() })).ok()
            })
            .clone()
            .ok_or("no GPU adapter")?,
    };
    // (an error outside a scope on the render device stops GPU rendering for every test in the
    // process: this one's are caught here, on this thread)
    let scopes = [
        device.push_error_scope(wgpu::ErrorFilter::Validation),
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
        device.push_error_scope(wgpu::ErrorFilter::Internal),
    ];
    let (w, h) = (5usize, 3usize);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let texels: Vec<u8> = (0..w * h).flat_map(|i| [i as u8 * 10, 100, 200, 255]).collect();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &texels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w as u32 * 4), rows_per_image: Some(h as u32) },
        wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
    );
    for scope in scopes.into_iter().rev() {
        if let Some(e) = pollster::block_on(scope.pop()) {
            panic!("the test texture: {e}");
        }
    }
    let (mut app, work, ctx) = fixture();
    app.renderer.set_screen_textures(Box::new(TestScreen(device, queue, freed, shown, reads)));
    Ok((app, work, ctx, lightcraft_engine::media::ScreenFrame { texture, width: w, height: h }))
}

/// A headless screenshot (driven by the control channel: `keep_pixels`) of a view drawn straight
/// from the GPU has its pixels. Before, a mid-drag `ui.screenshot {"headless": true}` showed the
/// photo as a white rectangle: the GPU-resident draft left no CPU copy (review of PR #1065).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_headless_screenshot_reads_back_a_view_drawn_from_the_gpu() {
    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let (mut app, work, ctx, frame) = match gpu_drawn_fixture(Default::default(), Default::default(), reads.clone()) {
        Ok(fixture) => fixture,
        Err(why) => {
            lightcraft_testkit::skip!(Gpu, "{why}");
            return;
        }
    };
    let (w, h) = (frame.width, frame.height);
    assert!(app.renderer.keep_pixels);
    let job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap().draft();
    app.renderer.request(Slot::Main, job, 100);
    let (slot, job) = take_job(&work);
    let mut result = job.run();
    result.frame = Some(frame);
    finish(&mut app, &work, &ctx, slot, result);
    let t = app.renderer.textures.get(&Slot::Main).unwrap();
    let id = t.id();
    assert_eq!(id, egui::TextureId::User(7), "the draft is drawn from the GPU");
    assert!(t.pixels.is_none());
    assert!(app.renderer.cpu_textures_for(&HashSet::from([egui::TextureId::Managed(0)])).is_empty());
    assert_eq!(reads.get(), 0, "no mesh uses the GPU texture");
    let cpu = app.renderer.cpu_textures_for(&HashSet::from([id]));
    assert_eq!(reads.get(), 1, "the visible texture is read once");
    let shot = cpu.get(&id).expect("the headless screenshot has the view's pixels");
    assert_eq!(shot.image.size, [w, h]);
    assert_eq!(shot.image.pixels[4], egui::Color32::from_rgb(40, 100, 200));
}

/// Releasing a slot (a zoomed loupe leaving its window, a Compare region) lets go of its
/// GPU-resident texture too, which can be window-sized (review of PR #1065: it was kept until
/// the slot was drawn from the GPU again).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn releasing_a_slot_frees_its_gpu_texture() {
    let freed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut app, work, ctx, frame) = match gpu_drawn_fixture(freed.clone(), Default::default(), Default::default()) {
        Ok(fixture) => fixture,
        Err(why) => {
            lightcraft_testkit::skip!(Gpu, "{why}");
            return;
        }
    };
    let job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap().draft();
    app.renderer.request(Slot::Main, job, 100);
    let (slot, job) = take_job(&work);
    let mut result = job.run();
    result.frame = Some(frame);
    finish(&mut app, &work, &ctx, slot, result);
    assert_eq!(app.renderer.textures.get(&Slot::Main).map(|t| t.id()), Some(egui::TextureId::User(7)));
    assert!(freed.lock().unwrap().is_empty());
    app.renderer.release(Slot::Main);
    assert_eq!(*freed.lock().unwrap(), vec![egui::TextureId::User(7)], "the window's texture is freed");
    assert!(app.renderer.natives.is_empty() && app.renderer.native_frames.is_empty());
}

/// #2643 on the GPU path (the desktop default since #1065): a native-resolution render that stays
/// on the GPU reaches the host with nearest magnification past 100 %, and the same texture is
/// registered again with the linear sampler when the zoom goes back to Fit, without a new render.
/// Before, the host got no sampling choice and drew every GPU-resident view linear.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_gpu_drawn_native_render_reaches_the_host_with_nearest_magnification() {
    let shown: Shown = Default::default();
    let (mut app, work, ctx, frame) = match gpu_drawn_fixture(Default::default(), shown.clone(), Default::default()) {
        Ok(fixture) => fixture,
        Err(why) => {
            lightcraft_testkit::skip!(Gpu, "{why}");
            return;
        }
    };
    let (w, h) = (frame.width, frame.height);
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Percent(400.0));
    let mut job = app.session.render_job(PhotoId(1), w, w, false, true).unwrap().draft();
    let source = lightcraft_engine::media::DecodedSource::new(Arc::new(lightcraft_raster::Rgb32f::new(w, h)), None);
    job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(source));
    job.level = lightcraft_engine::SourceLevel::Full;
    job.info = Default::default();
    app.renderer.request(Slot::Main, job, 100);
    let (slot, job) = take_job(&work);
    let mut result = job.run();
    // as the GPU path hands it back: the histogram and an empty image, the pixels in `frame`
    result.rendered.as_mut().unwrap().image = lightcraft_raster::Rgba8 { width: 0, height: 0, data: Vec::new() };
    result.frame = Some(frame);
    finish(&mut app, &work, &ctx, slot, result);
    let t = app.renderer.textures.get(&Slot::Main).unwrap();
    assert_eq!(t.id(), egui::TextureId::User(7), "drawn from the GPU");
    assert!(t.full_res, "a native-resolution render, sized by its frame");
    let nearest = egui::TextureOptions { magnification: egui::TextureFilter::Nearest, ..egui::TextureOptions::LINEAR };
    assert_eq!(*shown.lock().unwrap(), vec![(None, nearest)], "registered with nearest magnification");
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Fit);
    assert_eq!(shown.lock().unwrap().last(), Some(&(Some(egui::TextureId::User(7)), egui::TextureOptions::LINEAR)), "Fit: linear again");
    // another zoom that stays linear registers nothing new
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Percent(50.0));
    assert_eq!(shown.lock().unwrap().len(), 2);
    let cpu = app.renderer.cpu_textures();
    assert_eq!(cpu[&egui::TextureId::User(7)].magnification, egui::TextureFilter::Linear);
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Percent(200.0));
    assert_eq!(shown.lock().unwrap().last(), Some(&(Some(egui::TextureId::User(7)), nearest)), "past 100 % again: nearest");
    assert_eq!(app.renderer.cpu_textures()[&egui::TextureId::User(7)].magnification, egui::TextureFilter::Nearest);
}

fn relink_destination() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("lc-render-relinked-{}-{}.nef", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::write(&path, b"replacement source").unwrap();
    path
}

#[test]
fn completed_failure_keeps_requested_source_after_relink() {
    let replacement = relink_destination();
    for slot in [Slot::Thumb(PhotoId(1)), Slot::Main, Slot::Before, Slot::Compare(1), Slot::Region] {
        let (mut app, work, ctx) = fixture();
        app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("simulated decode failure".into())));
        let job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap();
        app.renderer.request(slot, job, 100);
        let (submitted, job) = take_job(&work);
        assert_eq!(submitted, slot);
        let result = job.run();
        assert!(result.rendered.is_err(), "the old request has already failed");
        app.session.execute("photo.relink", &serde_json::json!({"id": 1, "path": replacement})).unwrap();
        assert!(
            matches!(&app.session.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path } if path.ends_with(replacement.file_name().unwrap().to_str().unwrap()))
        );
        finish(&mut app, &work, &ctx, slot, result);
        assert_eq!(app.renderer.failure(slot), Some("simulated decode failure"));
        assert!(!app.renderer.is_pending(slot));
        let message = app.renderer.failure_messages.last().expect("the collector emitted a diagnostic");
        assert!(message.contains("audit.jpg"), "{message}");
        assert!(!message.contains("lc-render-relinked-"), "the failed request did not read the replacement: {message}");
        assert!(message.ends_with(": simulated decode failure"), "{message}");
    }
    std::fs::remove_file(replacement).unwrap();
}

#[test]
fn superseded_failure_does_not_take_the_new_requests_source() {
    let replacement = relink_destination();
    let (mut app, work, ctx) = fixture();
    app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("simulated decode failure".into())));
    let slot = Slot::Main;
    let old_job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap();
    app.renderer.request(slot, old_job, 100);
    let (_, old_job) = take_job(&work);
    let old_result = old_job.run();
    app.session.execute("photo.relink", &serde_json::json!({"id": 1, "path": replacement})).unwrap();
    let new_job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap();
    app.renderer.request(slot, new_job, 100);
    let (_, new_job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, old_result);
    assert!(app.renderer.failure_messages.is_empty(), "obsolete failures stay suppressed");
    assert!(app.renderer.is_pending(slot));
    finish(&mut app, &work, &ctx, slot, new_job.run());
    let message = app.renderer.failure_messages.last().expect("new failure is reported");
    assert!(message.contains("lc-render-relinked-"), "{message}");
    assert!(!message.contains("audit.jpg"), "{message}");
    assert!(app.renderer.requests.is_empty(), "completed request identity is released");
    std::fs::remove_file(replacement).unwrap();
}

#[test]
fn grid_queued_standin_changes_priority_without_restarting() {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, work, ctx) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0); // deterministic: no quick job starts until run_inline
    let id = PhotoId(1);
    let slot = Slot::ThumbQuick(id);

    crate::panels::grid::request_thumb(&mut app, id, 384, 5);
    let request_id = app.renderer.requests[&slot].id;
    assert_eq!(app.renderer.pending[&slot].1, 6);
    assert_eq!(app.renderer.pool.queued(), 1);
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    assert_eq!(app.renderer.pending[&slot].1, 11, "the grid must promote its queued stand-in");
    assert_eq!(app.renderer.requests[&slot].id, request_id);
    assert_eq!(app.renderer.pool.queued(), 1);

    crate::panels::grid::request_thumb(&mut app, id, 384, 5);
    assert_eq!(app.renderer.pending[&slot].1, 6, "the grid must demote its queued stand-in");
    assert_eq!(app.renderer.requests[&slot].id, request_id);
    assert_eq!(app.renderer.pool.queued(), 1);
    let built = app.renderer.thumb_jobs_built;
    app.renderer.pool.run_inline(1);
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    assert_eq!(app.renderer.pending[&slot].1, 6, "completed work must not be restarted");
    assert_eq!(app.renderer.requests[&slot].id, request_id);
    assert_eq!(app.renderer.pool.queued(), 0);
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.renderer.textures[&slot].quick, Some(QuickSource::Embedded));

    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    crate::panels::grid::request_thumb(&mut app, id, 384, 5);
    assert_eq!(app.renderer.thumb_jobs_built, built);
    assert_eq!(app.renderer.pool.queued(), 0);
    assert!(!app.renderer.is_pending(Slot::Thumb(id)));
    assert!(!app.renderer.textures.contains_key(&Slot::Thumb(id)));
    assert!(work.borrow().jobs.is_empty(), "the final embedded thumbnail needs no real render");
}

#[test]
fn unchanged_ready_and_running_frames_build_no_jobs() {
    let (mut app, work, ctx) = fixture();
    request(&mut app);
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    for _ in 0..180 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    let (slot, job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, job.run());
    for _ in 0..180 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    assert!(work.borrow().jobs.is_empty());
}

#[test]
fn a_slider_drag_leaves_the_edited_photos_thumbnail_until_it_ends() {
    let (mut app, work, ctx) = fixture();
    request(&mut app);
    let (slot, job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, job.run());
    app.session.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    app.session.execute("develop.beginInteraction", &serde_json::json!({"label": "Exposure"})).unwrap();
    for v in [0.1, 0.2, 0.3] {
        app.session.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": v})).unwrap();
        app.renderer.poll(&ctx, &mut app.session);
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1, "the drag's frames render no thumbnail of the photo");
    assert!(work.borrow().jobs.is_empty());
    app.session.execute("develop.endInteraction", &serde_json::json!({})).unwrap();
    request(&mut app);
    assert_eq!(app.renderer.thumb_jobs_built, 2, "the thumbnail follows once the drag ends");
}

#[test]
fn unchanged_queued_frames_build_no_jobs() {
    let (mut app, _, _) = fixture();
    app.renderer.set_offload(Box::new(Blocked));
    request(&mut app);
    for _ in 0..180 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    assert_eq!(app.renderer.queue.len(), 1);
}

/// Issue #2682: the grid sent each video to the image decoder for a thumbnail, which failed with
/// "unrecognised image format", and asked again on every pass. A video is known by its kind, by
/// the format a Lightroom catalog gives it, or by its extension; none asks for a render, so none
/// fails and its cell keeps the plain placeholder.
#[test]
fn a_video_asks_the_decoders_for_no_thumbnail() {
    use lightcraft_catalog::MediaKind;
    let clip = |name: &str, format: &str, kind: MediaKind| {
        let mut p = Photo::new(PhotoId(1), Source::File { path: name.into() }, name, format, 1920, 1080, "2022-11-25");
        p.kind = kind;
        p
    };
    for video in [
        clip("VID_20221125_083409_527.mp4", "MP4", MediaKind::Video),
        clip("clip.MOV", "VIDEO", MediaKind::Image),
        clip("20221223_100006.mp4", "", MediaKind::Image),
    ] {
        let name = video.file_name.clone();
        let (mut app, work, ctx) = fixture_with(Session::new(), video);
        for _ in 0..30 {
            request(&mut app);
            app.renderer.poll(&ctx, &mut app.session);
        }
        assert_eq!(app.renderer.thumb_jobs_built, 0, "{name}");
        assert!(work.borrow().jobs.is_empty() && app.renderer.queue.is_empty(), "{name}: nothing is decoded");
        assert_eq!(app.renderer.failure(Slot::Thumb(PhotoId(1))), None, "{name}: nothing failed, so the cell has no \"!\"");
    }
    // a photo is still asked for
    let (mut app, _, _) = fixture();
    request(&mut app);
    assert_eq!(app.renderer.thumb_jobs_built, 1);
}

#[test]
fn resizing_the_disk_cache_keeps_textures_and_skips_rebuilds() {
    let lib = std::env::temp_dir().join(format!("lc-ui-thumb-resize-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&lib);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let (mut app, work, ctx) = fixture_with(s, (*photo()).clone());
    request(&mut app);
    let (slot, job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, job.run());
    assert!(app.renderer.thumb(PhotoId(1)).is_some());
    let cache = app.session.media.rendered.clone();
    app.session.execute("library.preferences", &serde_json::json!({"cacheMb": 300})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    // thumbnails are keyed by content: a new budget leaves them (and the cache) valid
    assert!(app.renderer.thumb(PhotoId(1)).is_some());
    assert!(Arc::ptr_eq(&cache, &app.session.media.rendered));
    for _ in 0..30 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    assert!(work.borrow().jobs.is_empty());
    // an explicit clear still drops them
    app.session.execute("library.clearPreviews", &serde_json::json!({})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.thumb(PhotoId(1)).is_none());
    drop(app);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A render that panics (a decoder bug) is a failure like any other: the slot stops waiting,
/// the error is kept (not retried every frame), and the pool's workers live on. Before, the
/// worker died without an answer and the slot stayed pending forever.
#[test]
fn a_panicking_render_is_a_failure_not_a_dead_worker() {
    let (mut app, _, ctx) = fixture_with(Session::new(), (*photo()).clone());
    app.session.media.file_loader = Some(Arc::new(|_, _, _| panic!("decoder bug")));
    app.renderer.offload = None; // the real job pool
    let slot = Slot::Thumb(PhotoId(1));
    let ask = |app: &mut crate::LightcraftApp| {
        if let Some(job) = app.session.thumb_job(PhotoId(1), 256) {
            app.renderer.request(slot, job, 30);
        }
        app.renderer.poll(&ctx, &mut app.session);
    };
    ask(&mut app);
    let t0 = std::time::Instant::now();
    while app.renderer.is_pending(slot) {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the render never answered");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    assert_eq!(app.renderer.failure(slot), Some("the render failed unexpectedly: decoder bug"));
    let workers = app.renderer.live_workers();
    assert!(workers > 0, "the worker that panicked is still there");
    let done = app.renderer.completed;
    for _ in 0..30 {
        ask(&mut app);
    }
    assert!(!app.renderer.is_pending(slot) && app.renderer.completed == done, "no retry loop");
    assert_eq!(app.renderer.live_workers(), workers);
}

/// An app built by this crate's tests renders on two workers, not the machine's six: several
/// tests run at once, and each of them used to start six (issue #3067).
#[test]
fn a_test_app_renders_on_two_workers() {
    let (mut app, _, ctx) = fixture_with(Session::new(), (*photo()).clone());
    app.renderer.offload = None; // the real job pool
    let slot = Slot::Thumb(PhotoId(1));
    let job = app.session.thumb_job(PhotoId(1), 256).unwrap();
    app.renderer.request(slot, job, 30);
    assert_eq!(app.renderer.live_workers(), TEST_WORKERS, "the pool starts all its workers with its first job");
    let t0 = std::time::Instant::now();
    while app.renderer.is_pending(slot) {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the render never answered");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    assert!(app.renderer.textures.contains_key(&slot), "{:?}", app.renderer.failure(slot));
}

#[test]
fn raw_quick_path_frames_build_no_jobs() {
    // an unedited raw: the grid shows its embedded preview (held here until released) and stops
    // there — the camera JPEG at 4 416 × 2 944 already covers a 512 px thumbnail, so decoding the
    // whole raw behind it only costs the file read (45 s a photo on a 1.2 MB/s share)
    let gate = Arc::new(std::sync::Mutex::new(()));
    let held = gate.lock().unwrap();
    let mut s = Session::new();
    let g = gate.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, _, ctx) = fixture_with(s, raw);
    app.renderer.set_offload(Box::new(Blocked));
    let quick = Slot::ThumbQuick(PhotoId(1));
    // the stand-in is running
    for _ in 0..180 {
        request(&mut app);
    }
    assert!(app.renderer.is_pending(quick));
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    drop(held);
    let t0 = std::time::Instant::now();
    while !app.renderer.textures.contains_key(&quick) {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the embedded preview never arrived");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // the embedded preview is the thumbnail: no real render is queued behind it, and the grid
    // asking every frame neither rebuilds the job nor re-requests the preview
    for _ in 0..180 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1, "an unedited raw's embedded preview is the thumbnail");
    assert!(app.renderer.queue.is_empty(), "nothing is decoded behind it");
    assert!(!app.renderer.is_pending(Slot::Thumb(PhotoId(1))));

    // an edit takes the embedded preview out of the picture: the real thumbnail is rendered then
    let mut edited = (*photo()).clone();
    edited.kind = lightcraft_catalog::MediaKind::Raw;
    edited.develop = Arc::new({
        let mut d = edited.camera_defaults();
        d.light.exposure = 0.5;
        d
    });
    let (mut app, _, _ctx) = fixture_with(Session::new(), edited);
    app.renderer.set_offload(Box::new(Blocked));
    for _ in 0..180 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    assert!(app.renderer.is_pending(Slot::Thumb(PhotoId(1))) || !app.renderer.queue.is_empty(), "an edited raw renders its thumbnail");
}

#[test]
fn closing_import_review_cancels_queued_and_running_identities() {
    let (mut app, work, ctx) = fixture();
    let job = app.session.thumb_job(PhotoId(1), 256).unwrap();
    app.renderer.request(Slot::Import(0), job.clone(), 10);
    let (slot, running) = take_job(&work);
    app.renderer.set_offload(Box::new(Blocked));
    app.renderer.request(Slot::Import(1), job, 10);
    app.renderer.forget_imports();
    assert!(!app.renderer.is_pending(Slot::Import(0)));
    assert!(!app.renderer.is_pending(Slot::Import(1)));
    assert!(app.renderer.queue.is_empty());
    work.borrow_mut().finished.push((slot, running.run(), 0.0));
    app.renderer.set_offload(Box::new(Manual(work.clone())));
    app.renderer.poll(&ctx, &mut app.session);
    assert!(!app.renderer.textures.contains_key(&slot));
    assert_eq!(app.session.media.source_usage().0, 0);
}

#[test]
fn loupe_shows_superseded_drafts_newer_than_its_pixels_during_a_drag() {
    let (mut app, work, ctx) = fixture();
    let mut jobs = Vec::new();
    for exposure in [0.0, 1.0, 2.0] {
        let mut edit = lightcraft_develop::DevelopSettings::default();
        edit.light.exposure = exposure;
        app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "drag".into(), edited: None }).unwrap();
        let job = app.session.loupe_job(PhotoId(1), 8, 8, true).unwrap().draft();
        app.renderer.request(Slot::Main, job, 100);
        jobs.push(take_job(&work).1);
    }
    let keys: Vec<u64> = jobs.iter().map(|j| j.key).collect();
    let mut jobs = jobs.into_iter();
    let (first, second, last) = (jobs.next().unwrap(), jobs.next().unwrap(), jobs.next().unwrap());
    // A decoded embedded preview can differ from the catalog's square metadata. Its
    // superseded colour-only draft must retain the identity that enables aspect correction.
    let mut first_result = first.run();
    first_result.rendered.as_mut().unwrap().image = lightcraft_raster::Rgba8::new(8, 4);
    finish(&mut app, &work, &ctx, Slot::Main, first_result);
    assert_eq!(app.renderer.textures[&Slot::Main].size, [8, 4]);
    assert_eq!(app.renderer.textures.get(&Slot::Main).map(|t| t.key), Some(keys[0]));
    assert!(app.renderer.is_pending(Slot::Main));
    assert_eq!(
        app.renderer.textures[&Slot::Main].look,
        Some((geometry_look(&lightcraft_develop::DevelopSettings::default()), true)),
        "colour-only superseded pixels retain their geometry"
    );
    let current_look = geometry_look(&last.settings);
    finish(&mut app, &work, &ctx, Slot::Main, last.run());
    assert_eq!(app.renderer.textures[&Slot::Main].look, Some((current_look, true)));
    assert_eq!(app.renderer.textures.get(&Slot::Main).map(|t| t.key), Some(keys[2]));
    // a draft older than the pixels shown never replaces them
    finish(&mut app, &work, &ctx, Slot::Main, second.run());
    assert_eq!(app.renderer.textures.get(&Slot::Main).map(|t| t.key), Some(keys[2]));
    assert!(!app.renderer.is_pending(Slot::Main));
    assert!(app.renderer.offload_looks.is_empty(), "completed offload identities are released");
}

#[test]
fn superseded_crop_keeps_its_own_geometry_instead_of_the_latest_requests() {
    let (mut app, work, ctx) = fixture();
    let old = app.session.loupe_job(PhotoId(1), 8, 8, true).unwrap().draft();
    let old_look = geometry_look(&old.settings);
    app.renderer.request(Slot::Main, old, 100);
    let (_, old) = take_job(&work);
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 0.5, 1.0);
    let new_look = geometry_look(&settings);
    app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings), label: "crop".into(), edited: None }).unwrap();
    let current = app.session.loupe_job(PhotoId(1), 8, 8, true).unwrap().draft();
    app.renderer.request(Slot::Main, current, 100);
    let (_, current) = take_job(&work);
    finish(&mut app, &work, &ctx, Slot::Main, old.run());
    assert_eq!(app.renderer.textures[&Slot::Main].look, Some((old_look, true)));
    assert_ne!(old_look, new_look);
    finish(&mut app, &work, &ctx, Slot::Main, current.run());
    assert_eq!(app.renderer.textures[&Slot::Main].look, Some((new_look, true)));
}

#[test]
fn hidden_grading_keeps_the_completed_textures_geometry_identity() {
    let (mut app, work, ctx) = fixture();
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.grading.shadows.sat = 40.0;
    settings.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.2, 0.8, 0.7);
    app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings.clone()), label: "grade".into(), edited: None }).unwrap();
    let expected = geometry_look(&settings);
    let job = app.session.loupe_job(PhotoId(1), 8, 8, true).unwrap().with_hidden_grading([true, false, false, false]);
    assert_ne!(job.settings.hash64(), settings.hash64(), "the view really hides a nonzero wheel");
    app.renderer.request(Slot::Main, job, 100);
    let (slot, job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, job.run());
    assert_eq!(app.renderer.textures[&Slot::Main].look, Some((expected, true)));
}

#[test]
fn a_drag_gets_its_live_hdr_histogram_beside_the_drafts() {
    let (mut app, work, ctx) = fixture();
    let mut jobs = Vec::new();
    for exposure in [1.0, 2.0] {
        let mut edit = lightcraft_develop::DevelopSettings::default();
        edit.hdr.enabled = true;
        edit.light.exposure = exposure;
        app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "drag".into(), edited: None }).unwrap();
        let job = app.session.render_job(PhotoId(1), 32, 32, false, true).unwrap();
        app.renderer.request(Slot::HdrHistogram, job, 95);
        jobs.push(take_job(&work).1);
    }
    let keys: Vec<u64> = jobs.iter().map(|j| j.key).collect();
    let mut jobs = jobs.into_iter();
    let (first, last) = (jobs.next().unwrap(), jobs.next().unwrap());
    // superseded while the drag goes on, it still lands: the histogram keeps moving
    finish(&mut app, &work, &ctx, Slot::HdrHistogram, first.run());
    let live = app.renderer.live_hdr_histogram.clone().expect("a live HDR histogram");
    assert_eq!((live.0, live.1), (PhotoId(1), keys[0]));
    assert!(live.2.hdr.is_some(), "HDR bins");
    finish(&mut app, &work, &ctx, Slot::HdrHistogram, last.run());
    assert_eq!(app.renderer.live_hdr_histogram.as_ref().map(|l| l.1), Some(keys[1]));
    // only the histogram is kept: no texture
    assert!(!app.renderer.textures.contains_key(&Slot::HdrHistogram));
}

#[test]
fn a_draft_asked_with_the_other_blending_preview_answer_is_not_kept() {
    let (mut app, work, ctx) = fixture();
    let mut jobs = Vec::new();
    for exposure in [1.0, 2.0, 3.0] {
        let mut edit = lightcraft_develop::DevelopSettings::default();
        edit.hdr.enabled = true;
        edit.light.exposure = exposure;
        app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "drag".into(), edited: None }).unwrap();
        let job = app.session.render_job(PhotoId(1), 32, 32, false, true).unwrap();
        // the first two are asked with Alt held, the last after it was released
        app.renderer.want_preview_state(Slot::HdrHistogram, Some(job.key), exposure < 3.0);
        app.renderer.request(Slot::HdrHistogram, job, 95);
        jobs.push(take_job(&work).1);
    }
    let mut jobs = jobs.into_iter();
    let (first, _second, last) = (jobs.next().unwrap(), jobs.next().unwrap(), jobs.next().unwrap());
    // more keys asked for later, short of the limit: the ones still running keep their answer
    for key in 0..100u64 {
        app.renderer.want_preview_state(Slot::HdrHistogram, Some(key), false);
    }
    app.renderer.want_preview_state(Slot::HdrHistogram, Some(last.key), false);
    // a saturated draft that finishes after Alt was released is dropped (the same photo, the same drag)
    finish(&mut app, &work, &ctx, Slot::HdrHistogram, first.run());
    assert!(app.renderer.live_hdr_histogram.is_none(), "a saturated draft is not shown after Alt was released");
    let last_key = last.key;
    finish(&mut app, &work, &ctx, Slot::HdrHistogram, last.run());
    assert_eq!(app.renderer.live_hdr_histogram.as_ref().map(|l| l.1), Some(last_key));
    assert!(!app.renderer.live_hdr_histogram_saturated());
    // a stored histogram of the other answer is dropped when the wanted one changes
    app.renderer.want_preview_state(Slot::HdrHistogram, Some(1_000), true);
    assert!(app.renderer.live_hdr_histogram.is_none());
}

#[test]
fn a_job_still_running_keeps_its_blending_preview_answer_however_many_keys_follow() {
    let (mut app, _work, _ctx) = fixture();
    app.renderer.want_preview_state(Slot::Main, Some(1), true);
    app.renderer.want_preview_state(Slot::Main, Some(2), true);
    app.renderer.preview_ask_done(Slot::Main, 2);
    for key in 10..10 + 400u64 {
        app.renderer.want_preview_state(Slot::Main, Some(key), false);
        // (every later job but the first has come back)
        app.renderer.preview_ask_done(Slot::Main, key);
    }
    assert!(app.renderer.preview_superseded(Slot::Main, 1), "its job has not come back: the answer is kept");
    assert!(!app.renderer.preview_superseded(Slot::Main, 2), "a job that came back is forgotten when room is needed");
    let kept = app.renderer.preview_asks[&Slot::Main].keys.len();
    assert!(kept <= PREVIEW_ASKS_KEPT, "{kept} answers kept");
}

#[test]
fn jobs_replaced_while_they_wait_do_not_crowd_out_the_answers_that_matter() {
    let (mut app, _work, _ctx) = fixture();
    // a job that runs for the whole drag, asked with Alt held
    app.renderer.want_preview_state(Slot::Region, Some(1), true);
    // then far more asks than the limit, each replaced by the next before it ran
    for key in 10..10 + 3 * PREVIEW_ASKS_LIMIT as u64 {
        app.renderer.want_preview_state(Slot::Region, Some(key), false);
        app.renderer.preview_ask_never_runs(Slot::Region, Some(key));
    }
    assert!(app.renderer.preview_superseded(Slot::Region, 1), "the running job keeps its answer");
    let kept = app.renderer.preview_asks[&Slot::Region].keys.len();
    assert!(kept <= PREVIEW_ASKS_KEPT, "{kept} answers kept");
    // the newest ask is remembered, not thrown out by the next one
    let newest = 9 + 3 * PREVIEW_ASKS_LIMIT as u64;
    app.renderer.want_preview_state(Slot::Region, Some(newest + 1), false);
    assert!(app.renderer.preview_asks[&Slot::Region].keys.iter().any(|ask| ask.key == newest));
}

#[test]
fn the_newest_request_asked_with_the_other_blending_preview_answer_is_not_shown_and_is_asked_again() {
    let (mut app, work, ctx) = fixture();
    let job = app.session.render_job(PhotoId(1), 32, 32, false, true).unwrap();
    app.renderer.want_preview_state(Slot::Main, Some(job.key), true);
    app.renderer.request(Slot::Main, job.clone(), 100);
    let (slot, queued) = take_job(&work);
    // Alt was released before the frame that collects the result
    app.renderer.want_preview_states(false);
    finish(&mut app, &work, &ctx, slot, queued.run());
    assert!(!app.renderer.textures.contains_key(&Slot::Main), "the saturated render is not shown");
    assert!(!app.renderer.is_pending(Slot::Main), "its request is over");
    app.renderer.want_preview_state(Slot::Main, Some(job.key), false);
    app.renderer.request(Slot::Main, job, 100);
    assert!(app.renderer.is_pending(Slot::Main), "the view can ask again");
}

#[test]
fn a_zoomed_tile_asked_with_the_other_blending_preview_answer_is_superseded() {
    let (mut app, _work, _ctx) = fixture();
    app.renderer.want_preview_state(Slot::Region, Some(7), true);
    assert!(!app.renderer.preview_superseded(Slot::Region, 7), "asked with what is wanted");
    app.renderer.want_preview_state(Slot::Region, Some(8), false);
    assert!(app.renderer.preview_superseded(Slot::Region, 7), "Alt released: the saturated tile is out of date");
    assert!(!app.renderer.preview_superseded(Slot::Region, 8));
    assert!(!app.renderer.preview_superseded(Slot::Region, 9), "a key never asked for is not judged");
}

#[test]
fn library_reset_rejects_old_job_even_when_photo_id_and_key_are_reused() {
    let (mut app, work, ctx) = fixture();
    request(&mut app);
    let (slot, old) = take_job(&work);
    let old_result = old.run();
    app.renderer.forget_all();
    let photo = app.session.catalog.photo(PhotoId(1)).unwrap().as_ref().clone();
    app.session = lightcraft_engine::Session::new();
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    app.session.media.file_loader = Some(Arc::new(|_, _, _| {
        let mut image = lightcraft_raster::Rgb32f::new(8, 8);
        image.data.fill([0.1, 0.2, 0.9]);
        Ok((image, Default::default()))
    }));
    app.renderer.poll(&ctx, &mut app.session);
    request(&mut app);
    let (_, new) = take_job(&work);
    assert_eq!(old_result.key, new.key);
    assert_ne!(old_result.request_id, new.request_id);
    let expected = new.clone().run().rendered.unwrap().image.as_bytes();
    finish(&mut app, &work, &ctx, slot, new.run());
    finish(&mut app, &work, &ctx, slot, old_result);
    assert_eq!(app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap().pixels.iter().flat_map(|c| c.to_array()).collect::<Vec<_>>(), expected);
}

#[test]
fn late_results_and_errors_cannot_replace_newest_pixels_or_sources() {
    for order in [0, 1, 2] {
        let (mut app, work, ctx) = fixture();
        request(&mut app);
        let (slot, old) = take_job(&work);
        let mut edit = lightcraft_develop::DevelopSettings::default();
        edit.light.exposure = 1.0;
        app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
        request(&mut app);
        let (_, new) = take_job(&work);
        let expected = new.clone().run().rendered.unwrap().image.as_bytes();
        if order != 0 {
            finish(&mut app, &work, &ctx, slot, new.run());
            // An obsolete source and error must not poison the current successful request.
            let mut stale = old.run();
            if order == 2 {
                stale.rendered = Err("old failure".into());
            }
            finish(&mut app, &work, &ctx, slot, stale);
        } else {
            finish(&mut app, &work, &ctx, slot, old.run());
            assert!(app.renderer.thumb(PhotoId(1)).is_none());
            assert_eq!(app.session.media.source_usage().0, 0);
            finish(&mut app, &work, &ctx, slot, new.run());
        }
        assert_eq!(
            app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap().pixels.iter().flat_map(|c| c.to_array()).collect::<Vec<_>>(),
            expected
        );
        assert!(app.renderer.failure(slot).is_none());
    }
}

#[test]
fn undo_to_existing_texture_supersedes_pending_edit() {
    let (mut app, work, ctx) = fixture();
    request(&mut app);
    let (slot, first) = take_job(&work);
    let key = first.key;
    finish(&mut app, &work, &ctx, slot, first.run());
    let original = app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap();
    let mut edit = lightcraft_develop::DevelopSettings::default();
    edit.light.exposure = 1.0;
    let undo = app.session.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    request(&mut app);
    let (_, edited) = take_job(&work);
    app.session.catalog.apply(undo).unwrap();
    request(&mut app);
    let (_, restored) = take_job(&work);
    assert_eq!(restored.key, key);
    finish(&mut app, &work, &ctx, slot, restored.run());
    finish(&mut app, &work, &ctx, slot, edited.run());
    assert_eq!(app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap().pixels, original.pixels);
}

/// First request: other buckets must not replace the pending job. Returns the pending key.
fn thumb_buckets_pending_request(app: &mut crate::LightcraftApp, work: &std::rc::Rc<std::cell::RefCell<Work>>, ctx: &egui::Context) -> u64 {
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    // A print page's cells show the same photo at different sizes. Before any texture arrives,
    // each frame's other bucket used to replace (and restart) the pending job.
    crate::panels::grid::request_thumb(app, id, 256, 10);
    let built = app.renderer.thumb_jobs_built;
    assert_eq!(built, 1);
    let (submitted, pending) = take_job(work);
    assert_eq!(submitted, slot);
    for _ in 0..12 {
        crate::panels::grid::request_thumb(app, id, 512, 10);
        crate::panels::grid::request_thumb(app, id, 384, 8);
        crate::panels::grid::request_thumb(app, id, 256, 10);
    }
    assert_eq!(app.renderer.thumb_jobs_built, built, "another bucket must not replace the pending thumbnail");
    assert!(work.borrow().jobs.is_empty(), "the pending render is not restarted");
    assert_eq!(app.renderer.pending[&slot].0, pending.key);
    let pending_key = pending.key;
    finish(app, work, ctx, slot, pending.run());
    assert_eq!(app.renderer.textures[&slot].key, pending_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 256, "the completed request's bucket is remembered");
    assert!(!app.renderer.is_pending(slot));
    pending_key
}

/// A larger bucket still upgrades; smaller cells wait behind it. Returns the larger key.
fn thumb_buckets_larger_upgrades(
    app: &mut crate::LightcraftApp,
    work: &std::rc::Rc<std::cell::RefCell<Work>>,
    ctx: &egui::Context,
    pending_key: u64,
) -> u64 {
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    // With a completed 256 thumbnail, the larger cell asks for its bucket once; the smaller
    // cells then wait behind it instead of replacing it back every frame.
    let built = app.renderer.thumb_jobs_built;
    crate::panels::grid::request_thumb(app, id, 512, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 1, "a larger bucket still upgrades");
    let (submitted, larger) = take_job(work);
    assert_eq!(submitted, slot);
    assert_ne!(larger.key, pending_key);
    let larger_key = app.renderer.pending[&slot].0;
    assert_eq!(larger_key, larger.key);
    for _ in 0..12 {
        crate::panels::grid::request_thumb(app, id, 512, 10);
        crate::panels::grid::request_thumb(app, id, 384, 10);
        crate::panels::grid::request_thumb(app, id, 256, 10);
    }
    assert_eq!(app.renderer.thumb_jobs_built, built + 1, "smaller cells keep the larger render in flight");
    assert!(work.borrow().jobs.is_empty(), "the larger render is not restarted");
    assert_eq!(app.renderer.pending[&slot].0, larger_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 512, "the in-flight bucket is still the larger one");
    finish(app, work, ctx, slot, larger.run());
    assert_eq!(app.renderer.textures[&slot].key, larger_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 512);
    assert!(!app.renderer.is_pending(slot));
    larger_key
}

fn thumb_buckets_largest_serves_smaller(app: &mut crate::LightcraftApp, work: &std::rc::Rc<std::cell::RefCell<Work>>, larger_key: u64) {
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    // Once the largest visible bucket is complete, every smaller cell reuses those pixels.
    // The 8x8 fixture texture cannot show its requested edge, so the remembered bucket, key
    // and photo identity are what prove no render was built. Repeated frames at all sizes
    // (the old bug alternated 256/512 forever) must settle with nothing further requested.
    let built = app.renderer.thumb_jobs_built;
    for _ in 0..24 {
        crate::panels::grid::request_thumb(app, id, 256, 10);
        crate::panels::grid::request_thumb(app, id, 384, 10);
        crate::panels::grid::request_thumb(app, id, 512, 10);
        crate::panels::grid::request_thumb(app, id, 384, 8);
    }
    assert_eq!(app.renderer.thumb_jobs_built, built, "completed larger thumbnails serve smaller cells");
    assert!(work.borrow().jobs.is_empty());
    assert!(!app.renderer.is_pending(slot));
    assert_eq!(app.renderer.textures[&slot].key, larger_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 512);
    assert_eq!(app.renderer.thumb_inputs[&id].2, larger_key);
}

fn thumb_buckets_edit_requests_again(
    app: &mut crate::LightcraftApp,
    work: &std::rc::Rc<std::cell::RefCell<Work>>,
    ctx: &egui::Context,
    larger_key: u64,
) {
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    // The renderer remembers the photo through a `Weak<Photo>` only. That is enough for
    // `Catalog`'s `Arc::make_mut` to copy the photo on edit (std: an existing weak pointer
    // forces a new allocation even with a single strong reference), so the identity below is
    // invalidated without this test holding an extra `Arc<Photo>`.
    let remembered = app.renderer.thumb_inputs[&id].0.clone();
    let remembered_ptr = remembered.as_ptr();
    assert!(remembered.upgrade().is_some(), "the remembered Weak points at the live catalog photo");
    assert_eq!(Arc::strong_count(app.session.catalog.photo(id).unwrap()), 1, "the catalog is the only strong owner; the renderer keeps just a Weak");

    // An edit is a different photo/content key: the completed larger picture must not be
    // reused for a smaller cell, and the replacement is requested as before.
    let mut edit = lightcraft_develop::DevelopSettings::default();
    edit.light.exposure = 3.0;
    app.session.catalog.apply(Op::SetDevelop { id, settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    let current = app.session.catalog.photo(id).unwrap();
    assert_ne!(Arc::as_ptr(current), remembered_ptr, "make_mut moved the edited photo to a new allocation");
    assert_eq!(remembered.strong_count(), 0, "the renderer's Weak now points at the old, unowned allocation");
    assert_eq!(Arc::strong_count(current), 1, "the edit left one strong owner; no extra Arc was needed");
    let built = app.renderer.thumb_jobs_built;
    crate::panels::grid::request_thumb(app, id, 256, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 1, "an edited photo is requested again");
    let (submitted, edited) = take_job(work);
    assert_eq!(submitted, slot);
    assert_ne!(edited.key, larger_key);
    let edited_key = edited.key;
    finish(app, work, ctx, slot, edited.run());
    assert_eq!(app.renderer.textures[&slot].key, edited_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 256);
    assert!(!app.renderer.is_pending(slot));
}

#[test]
fn cells_at_different_thumbnail_buckets_keep_one_pending_request() {
    let (mut app, work, ctx) = fixture();
    let pending_key = thumb_buckets_pending_request(&mut app, &work, &ctx);
    let larger_key = thumb_buckets_larger_upgrades(&mut app, &work, &ctx, pending_key);
    thumb_buckets_largest_serves_smaller(&mut app, &work, larger_key);
    thumb_buckets_edit_requests_again(&mut app, &work, &ctx, larger_key);
}

/// The remembered larger bucket is not a picture by itself: once its texture is evicted, a
/// smaller cell must render again rather than trust the stale record.
#[test]
fn an_evicted_larger_thumbnail_is_rebuilt_for_a_smaller_cell() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    let (submitted, larger) = take_job(&work);
    assert_eq!(submitted, slot);
    let larger_key = larger.key;
    finish(&mut app, &work, &ctx, slot, larger.run());
    assert_eq!(app.renderer.textures[&slot].key, larger_key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 512);
    assert!(!app.renderer.is_pending(slot));

    // An LRU trim drops the pixels; the remembered bucket/key must not stand in for them.
    app.renderer.textures.remove(&slot);
    let built = app.renderer.thumb_jobs_built;
    crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 1, "an evicted larger thumbnail is rebuilt");
    let (submitted, rebuilt) = take_job(&work);
    assert_eq!(submitted, slot);
    assert_ne!(rebuilt.key, larger_key);
    assert_eq!(app.renderer.pending[&slot].0, rebuilt.key);
    assert_eq!(app.renderer.thumb_inputs[&id].1, 256);
    let rebuilt_key = rebuilt.key;
    finish(&mut app, &work, &ctx, slot, rebuilt.run());
    assert_eq!(app.renderer.textures[&slot].key, rebuilt_key);
}

#[test]
fn a_coalesced_thumbnail_promotes_once_for_a_higher_priority_caller() {
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new((*photo()).clone()) }).unwrap();
    let mut app = crate::LightcraftApp::new(s, crate::Services::default());
    app.renderer.pool = JobPool::new(0); // deterministic: nothing starts
    let slot = Slot::Thumb(PhotoId(1));
    crate::panels::grid::request_thumb(&mut app, PhotoId(1), 256, 5);
    assert_eq!(app.renderer.pending[&slot].1, 5);
    let first = app.renderer.pending[&slot].0;
    // An on-screen caller at another bucket takes over the off-screen request once...
    crate::panels::grid::request_thumb(&mut app, PhotoId(1), 512, 10);
    let promoted = app.renderer.pending[&slot];
    assert_eq!(promoted.1, 10);
    assert_ne!(promoted.0, first, "the promoted bucket is the one rendered");
    assert_eq!(app.renderer.thumb_jobs_built, 2, "one promotion");
    // ...and the caller it replaced then waits behind that priority instead of replacing it
    // back. Equal priorities also keep the request in flight (the print cells' case).
    for _ in 0..6 {
        crate::panels::grid::request_thumb(&mut app, PhotoId(1), 256, 5);
        crate::panels::grid::request_thumb(&mut app, PhotoId(1), 384, 8);
        crate::panels::grid::request_thumb(&mut app, PhotoId(1), 512, 10);
    }
    assert_eq!(app.renderer.pending[&slot], promoted);
    assert_eq!(app.renderer.pool.queued(), 1);
    assert_eq!(app.renderer.thumb_jobs_built, 2, "a promoted request is not replaced in turn");
}

#[test]
fn a_stale_texture_does_not_disable_cross_bucket_coalescing() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    let slot = Slot::Thumb(id);
    crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    let (_, first) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, first.run());
    let old_key = app.renderer.textures[&slot].key;

    // The edit leaves the old texture displayed until the replacement renders.
    let mut edit = lightcraft_develop::DevelopSettings::default();
    edit.light.exposure = 2.0;
    app.session.catalog.apply(Op::SetDevelop { id, settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    let built = app.renderer.thumb_jobs_built;
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 1);
    let (_, edited) = take_job(&work);
    let new_key = app.renderer.pending[&slot].0;
    assert_ne!(new_key, old_key);
    assert_eq!(app.renderer.textures[&slot].key, old_key, "the old picture stays until the replacement arrives");

    // The stale texture is not the recorded request's picture: other buckets must still keep
    // the replacement in flight rather than restarting it every frame.
    for _ in 0..12 {
        crate::panels::grid::request_thumb(&mut app, id, 256, 10);
        crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    }
    assert_eq!(app.renderer.thumb_jobs_built, built + 1, "a stale texture must not disable coalescing");
    assert_eq!(app.renderer.pending[&slot].0, new_key);
    assert!(work.borrow().jobs.is_empty());

    // Once the recorded key has arrived, smaller cells reuse it; a larger cell upgrades.
    finish(&mut app, &work, &ctx, slot, edited.run());
    assert_eq!(app.renderer.textures[&slot].key, new_key);
    crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 1);
    assert!(!app.renderer.is_pending(slot));
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    assert_eq!(app.renderer.thumb_jobs_built, built + 2);
    assert_ne!(app.renderer.pending[&slot].0, new_key, "the larger bucket is requested once");
}

#[test]
fn raw_quick_preview_coalesces_across_buckets_without_priority_ping_pong() {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, work, ctx) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0); // deterministic quick renders via run_inline
    let id = PhotoId(1);
    let quick = Slot::ThumbQuick(id);
    let full = Slot::Thumb(id);

    crate::panels::grid::request_thumb(&mut app, id, 384, 5);
    assert_eq!(app.renderer.pending[&quick].1, 6);
    let first = app.renderer.pending[&quick].0;
    assert!(work.borrow().jobs.is_empty(), "the stand-in renders before the real thumbnail");

    // The on-screen caller at another bucket promotes the queued stand-in once.
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    let promoted = app.renderer.pending[&quick];
    assert_eq!(promoted.1, 11);
    assert_ne!(promoted.0, first);
    assert_eq!(app.renderer.thumb_jobs_built, 2);

    // The replaced caller waits for it; neither bucket rebuilds the queued stand-in.
    for _ in 0..6 {
        crate::panels::grid::request_thumb(&mut app, id, 384, 5);
        crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    }
    assert_eq!(app.renderer.pending[&quick], promoted);
    assert_eq!(app.renderer.pool.queued(), 1);
    assert_eq!(app.renderer.thumb_jobs_built, 2);

    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.renderer.textures[&quick].key, promoted.0);
    assert!(!app.renderer.is_pending(quick));

    // An unedited raw's embedded preview is final. Repeating its bucket must not queue
    // a full sensor render behind it, and a smaller cell reuses a preview that arrived
    // at a larger bucket instead of asking for another one every frame.
    let built = app.renderer.thumb_jobs_built;
    crate::panels::grid::request_thumb(&mut app, id, 512, 10);
    assert!(!app.renderer.is_pending(full));
    assert!(work.borrow().jobs.is_empty());
    assert_eq!(app.renderer.thumb_jobs_built, built);
    for _ in 0..6 {
        crate::panels::grid::request_thumb(&mut app, id, 384, 10);
        crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    }
    assert!(!app.renderer.is_pending(full));
    assert!(!app.renderer.is_pending(quick));
    assert!(work.borrow().jobs.is_empty(), "the embedded preview is not rebuilt for a smaller cell");
    assert_eq!(app.renderer.thumb_jobs_built, built);
    assert_eq!(app.renderer.textures[&quick].key, promoted.0);
    assert_eq!(app.renderer.embedded_thumbs[&id].1, 512, "the embedded preview's bucket is remembered");
}

/// The embedded preview is final only at the bucket whose pixels actually arrived. A larger
/// preview that was evicted, or whose job failed at that key, must not make a smaller cell
/// believe it is covered: that cell asks for its own quick render.
#[test]
fn missing_or_failed_larger_embedded_preview_does_not_cover_a_smaller_cell() {
    for failed_larger in [false, true] {
        let (mut app, _work, ctx) = raw_quick_fixture();
        app.renderer.pool = JobPool::new(0); // deterministic quick renders via run_inline
        let id = PhotoId(1);
        let quick = Slot::ThumbQuick(id);
        crate::panels::grid::request_thumb(&mut app, id, 512, 10);
        assert_eq!(app.renderer.pool.run_inline(1), 1);
        app.renderer.poll(&ctx, &mut app.session);
        assert!(app.renderer.textures.contains_key(&quick));
        assert_eq!(app.renderer.embedded_thumbs[&id].1, 512);
        let key = app.renderer.embedded_thumbs[&id].2;
        assert_eq!(app.renderer.textures[&quick].key, key);

        // The larger picture is gone: evicted, or its job failed at that key.
        app.renderer.textures.remove(&quick);
        if failed_larger {
            app.renderer.failed.insert(quick, (key, "no embedded preview".into(), app.renderer.catalog_rev, id));
        }
        let built = app.renderer.thumb_jobs_built;
        crate::panels::grid::request_thumb(&mut app, id, 256, 10);
        assert_eq!(app.renderer.thumb_jobs_built, built + 1, "a smaller cell must request its own quick render");
        let smaller_key = app.renderer.pending[&quick].0;
        assert_ne!(smaller_key, key);
        assert_eq!(app.renderer.pool.run_inline(1), 1);
        app.renderer.poll(&ctx, &mut app.session);
        assert_eq!(app.renderer.textures[&quick].key, smaller_key);
    }
}

#[test]
fn explicit_clear_repairs_same_key_bad_pixels_and_rejects_old_same_key_job() {
    let (mut app, work, ctx) = fixture();
    let job = app.session.thumb_job(PhotoId(1), 256).unwrap();
    let expected = job.clone().run().rendered.unwrap().image;
    let (cache, key) = job.cache.clone().unwrap();
    let mut bad = expected.clone();
    bad.data.fill([255, 0, 255, 255]);
    cache.put(key, Arc::new(bad.clone()));
    request(&mut app);
    let (slot, corrupt) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, corrupt.run());
    assert_eq!(app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap().pixels[0].to_array(), [255, 0, 255, 255]);
    // An old job can have the SAME render key and stale decoded pixels.
    let mut old = job.clone();
    old.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(lightcraft_engine::media::DecodedSource::new(
        Arc::new(lightcraft_raster::Rgb32f::new(8, 8)),
        None,
    )));
    app.renderer.textures.clear();
    app.renderer.request(slot, old, 10);
    let (_, old) = take_job(&work);
    app.session.execute("library.clearPreviews", &serde_json::json!({})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.thumb(PhotoId(1)).is_none());
    request(&mut app);
    let (_, repaired) = take_job(&work);
    assert_eq!(repaired.key, job.key);
    finish(&mut app, &work, &ctx, slot, repaired.run());
    finish(&mut app, &work, &ctx, slot, old.run());
    assert_eq!(cache.get(key).unwrap().as_bytes(), expected.as_bytes());
    assert_eq!(
        app.renderer.thumb(PhotoId(1)).unwrap().cpu_image().unwrap().pixels.iter().flat_map(|c| c.to_array()).collect::<Vec<_>>(),
        expected.as_bytes()
    );
}

#[test]
fn undo_to_embedded_thumb_rejects_late_full_render() {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, work, ctx) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0);
    let id = PhotoId(1);
    let quick_slot = Slot::ThumbQuick(id);
    let full_slot = Slot::Thumb(id);
    let settings_a = app.session.catalog.photo(id).unwrap().develop.clone();

    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    let (key_a, pixels_a) = {
        let shown = app.renderer.thumb(id).unwrap();
        assert_eq!(shown.quick, Some(QuickSource::Embedded));
        (shown.key, shown.cpu_image().unwrap().pixels.clone())
    };
    assert!(app.renderer.textures.contains_key(&quick_slot));
    assert!(!app.renderer.textures.contains_key(&full_slot));
    assert!(work.borrow().jobs.is_empty());

    let mut settings_b = (*settings_a).clone();
    settings_b.light.exposure += 0.5;
    app.session.commit("Exposure", Op::SetDevelop { id, settings: Arc::new(settings_b), label: "Exposure".into(), edited: None }).unwrap();
    assert!(!app.session.embedded_thumb_is_final(app.session.catalog.photo(id).unwrap()));
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    // Manual owns dispatched jobs: hold B until the real Undo command restores A.
    let (slot, held_b) = take_job(&work);
    assert_eq!(slot, full_slot);
    let key_b = held_b.key;
    assert_ne!(key_b, key_a);
    assert!(app.renderer.is_pending(full_slot));

    app.run("edit.undo", serde_json::json!({})).unwrap();
    assert_eq!(app.session.catalog.photo(id).unwrap().develop.as_ref(), settings_a.as_ref());
    assert!(app.session.embedded_thumb_is_final(app.session.catalog.photo(id).unwrap()));
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    {
        let restored = app.renderer.thumb(id).unwrap();
        assert_eq!(restored.key, key_a);
        assert_eq!(restored.cpu_image().unwrap().pixels, pixels_a);
        assert_eq!(restored.quick, Some(QuickSource::Embedded));
    }
    assert!(work.borrow().jobs.is_empty(), "restoring embedded-final A needs no full render");
    assert_eq!(app.renderer.pool.queued(), 0);

    let result_b = held_b.run();
    assert_eq!(result_b.key, key_b);
    let rendered_b = result_b.rendered.as_ref().expect("held edited thumbnail must render before the stale-result oracle");
    assert_ne!(color_image(&rendered_b.image).pixels, pixels_a, "the held result must be distinguishable from A");
    finish(&mut app, &work, &ctx, slot, result_b);

    let shown = app.renderer.thumb(id).unwrap();
    assert_eq!(shown.key, key_a, "late edited Thumb(B) must not replace restored embedded ThumbQuick(A)");
    assert_eq!(shown.cpu_image().unwrap().pixels, pixels_a);
    assert_eq!(shown.quick, Some(QuickSource::Embedded));
    let quick = app.renderer.textures.get(&quick_slot).expect("the correct embedded thumbnail must remain installed");
    assert_eq!(quick.key, key_a);
    assert_eq!(quick.quick, Some(QuickSource::Embedded));
    assert_eq!(quick.cpu_image().unwrap().pixels, pixels_a);
    assert!(!app.renderer.is_pending(full_slot));
}

#[test]
fn curve_input_rejects_late_edits_photos_channels_and_library_results() {
    use lightcraft_engine::pipeline::curve_input::CurveInput;
    let (mut app, work, ctx) = fixture();
    let mut other = (*photo()).clone();
    other.id = PhotoId(2);
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(other) }).unwrap();
    let slot = Slot::CurveHistogram;
    let mut jobs = Vec::new();
    for (id, exposure, input) in [
        (PhotoId(1), 0.0, CurveInput::Master),
        (PhotoId(1), 1.0, CurveInput::Master),
        (PhotoId(2), 1.0, CurveInput::Master),
        (PhotoId(2), 1.0, CurveInput::Red),
    ] {
        let mut settings = lightcraft_develop::DevelopSettings::default();
        settings.light.exposure = exposure;
        app.session.catalog.apply(Op::SetDevelop { id, settings: Arc::new(settings), label: "input".into(), edited: None }).unwrap();
        let job = app.session.thumb_job(id, 32).unwrap().with_curve_input(input);
        app.renderer.request(slot, job, 90);
        jobs.push(take_job(&work).1);
    }
    let last = jobs.pop().unwrap();
    let key = last.key;
    let oldest = jobs.remove(0);
    finish(&mut app, &work, &ctx, slot, oldest.run());
    assert!(app.renderer.curve_histogram.is_none(), "even a newer-than-shown result must match the current request");
    finish(&mut app, &work, &ctx, slot, last.run());
    let current = app.renderer.curve_histogram.clone().unwrap();
    assert_eq!((current.0, current.1), (PhotoId(2), key));
    for late in jobs {
        finish(&mut app, &work, &ctx, slot, late.run());
    }
    assert_eq!(app.renderer.curve_histogram.as_ref(), Some(&current));
    assert!(!app.renderer.textures.contains_key(&slot), "diagnostics never replace a photo texture");
    let job = app.session.thumb_job(PhotoId(1), 32).unwrap().with_curve_input(CurveInput::Blue);
    app.renderer.request(slot, job, 90);
    let old_library = take_job(&work).1;
    app.renderer.forget_all();
    finish(&mut app, &work, &ctx, slot, old_library.run());
    assert!(app.renderer.curve_histogram.is_none());
    assert!(app.renderer.curve_input_request.is_none());
}

#[test]
fn curve_input_cache_generation_discards_pending_work_and_recovers() {
    use lightcraft_engine::pipeline::curve_input::CurveInput;
    let (mut app, work, ctx) = fixture();
    let slot = Slot::CurveHistogram;
    let job = app.session.thumb_job(PhotoId(1), 32).unwrap();
    let job = app.renderer.curve_input_job(job, CurveInput::Master);
    app.renderer.request(slot, job, 90);
    let (_, obsolete) = take_job(&work);
    app.session.media.rendered.clear();
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.curve_input_request.is_none());
    assert!(!app.renderer.requests.contains_key(&slot));
    finish(&mut app, &work, &ctx, slot, obsolete.run());
    assert!(app.renderer.curve_histogram.is_none());
    let job = app.session.thumb_job(PhotoId(1), 32).unwrap();
    let job = app.renderer.curve_input_job(job, CurveInput::Master);
    let key = job.key;
    app.renderer.request(slot, job, 90);
    let (_, current) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, current.run());
    assert_eq!(app.renderer.curve_histogram.as_ref().map(|h| (h.0, h.1)), Some((PhotoId(1), key)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn curve_input_native_worker_keeps_request_identity_through_failure_and_recovery() {
    use lightcraft_engine::pipeline::curve_input::CurveInput;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    let (mut app, _, ctx) = fixture();
    app.renderer.offload = None;
    app.renderer.pool = JobPool::new(1);
    let slot = Slot::CurveHistogram;
    let timeout = Duration::from_secs(10);
    let (entered, started) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let held = Mutex::new(held);
    app.session.media.file_loader = Some(Arc::new(move |path, _, _| {
        entered.send(path.to_string()).unwrap();
        held.lock().unwrap().recv_timeout(timeout).unwrap();
        Err("controlled curve input failure".into())
    }));
    let ask = |app: &mut crate::LightcraftApp| {
        let job = app.session.thumb_job(PhotoId(1), 32).unwrap().with_curve_input(CurveInput::Master);
        let key = job.key;
        app.renderer.request(slot, job, 90);
        key
    };
    ask(&mut app);
    assert_eq!(started.recv_timeout(timeout).unwrap(), "audit.jpg");
    let replacement = relink_destination();
    app.session.execute("photo.relink", &serde_json::json!({"id": 1, "path": replacement})).unwrap();
    ask(&mut app);
    let current_id = app.renderer.requests[&slot].id;
    release.send(()).unwrap();
    assert!(app.renderer.pool.wait(timeout));
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.failure_messages.is_empty(), "obsolete failures cannot take the current request's identity");
    assert_eq!(app.renderer.requests[&slot].id, current_id);
    assert!(app.renderer.curve_histogram.is_none());
    assert_eq!(started.recv_timeout(timeout).unwrap(), replacement.to_str().unwrap());
    let later = relink_destination();
    app.session.execute("photo.relink", &serde_json::json!({"id": 1, "path": later})).unwrap();
    release.send(()).unwrap();
    assert!(app.renderer.pool.wait(timeout));
    app.renderer.poll(&ctx, &mut app.session);
    let message = app.renderer.failure_messages.last().unwrap();
    assert!(message.contains(&format!("{:?}", replacement.to_str().unwrap())), "{message}");
    assert!(!message.contains(&format!("{:?}", later.to_str().unwrap())), "the catalog changed after submission: {message}");
    assert!(!app.renderer.requests.contains_key(&slot));
    assert!(!app.renderer.is_pending(slot));
    app.session.media.file_loader =
        Some(Arc::new(|_, _, _| Ok((lightcraft_raster::Rgb32f::from_fn(32, 16, |x, _| [0.02 + x as f32 / 100.0; 3]), Default::default()))));
    let key = ask(&mut app);
    assert!(app.renderer.pool.wait(timeout));
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.renderer.curve_histogram.as_ref().map(|h| (h.0, h.1)), Some((PhotoId(1), key)));
    assert!(app.renderer.failure_of(slot, PhotoId(1)).is_none());
    assert!(app.renderer.live_workers() > 0);
    assert!(!app.renderer.textures.contains_key(&slot));
    std::fs::remove_file(replacement).unwrap();
    std::fs::remove_file(later).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn curve_input_relink_retries_current_file_with_retained_content_hash() {
    use lightcraft_engine::media::SourceRef;
    use lightcraft_engine::pipeline::curve_input::CurveInput;
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!("lc-curve-relink-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::create_dir(&dir).unwrap();
    let original = dir.join("original.png");
    let replacement = dir.join("moved.png");
    let pixels = lightcraft_raster::Rgba8 { width: 8, height: 4, data: vec![[90, 120, 160, 255]; 32] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&pixels), &Default::default()).unwrap();
    std::fs::write(&original, bytes).unwrap();
    let mut session = Session::new().with_fs();
    let imported = session.execute("library.import", &serde_json::json!({"paths": [original]})).unwrap();
    let id = PhotoId(imported["imported"][0].as_u64().unwrap());
    let hash = session.catalog.photo(id).unwrap().content_hash.clone();
    assert!(hash.is_some(), "the real file probe must record content identity");
    std::fs::rename(&original, &replacement).unwrap();

    // Record the actual filesystem loader path, including failed attempts. Keep the same
    // loader across relinking so recovery depends on the new job's source.
    let (loaded, paths) = std::sync::mpsc::channel();
    let loader = session.media.file_loader.clone().unwrap();
    session.media.file_loader = Some(Arc::new(move |path, edge, profile| {
        loaded.send(path.to_owned()).unwrap();
        loader(path, edge, profile)
    }));
    session.media.reduced_loader = None;
    let mut app = crate::LightcraftApp::new(session, crate::Services::default());
    app.renderer.pool = JobPool::new(1);
    let ctx = egui::Context::default();
    let slot = Slot::CurveHistogram;
    let timeout = Duration::from_secs(10);
    app.renderer.poll(&ctx, &mut app.session);
    let incoming = app.session.thumb_job(id, 256).unwrap();
    let old = incoming.clone();
    let job = app.renderer.curve_input_job(incoming, CurveInput::Master);
    let key = job.key;
    app.renderer.request(slot, job, 90);
    assert!(app.renderer.pool.wait(timeout));
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(paths.recv_timeout(timeout).unwrap(), original.to_str().unwrap());
    assert!(app.renderer.failure_of(slot, id).is_some());
    assert!(app.renderer.failure_messages.last().unwrap().contains(&format!("{:?}", original.to_str().unwrap())));
    assert!(app.renderer.curve_histogram.is_none());

    app.session.execute("photo.relink", &serde_json::json!({"id": id.0, "path": replacement})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.session.catalog.photo(id).unwrap().content_hash, hash);
    let incoming = app.session.thumb_job(id, 256).unwrap();
    assert_eq!(incoming.key, old.key, "same content retains the render key");
    assert_eq!(incoming.source_key, old.source_key);
    assert_ne!(incoming.origin, old.origin, "the command changed the source location");
    let current = incoming.clone();
    let job = app.renderer.curve_input_job(incoming, CurveInput::Master);
    let prepared = job.clone();
    app.renderer.request(slot, job, 90);
    assert!(app.renderer.pool.wait(timeout));
    app.renderer.poll(&ctx, &mut app.session);
    let retried_path = paths.recv_timeout(timeout).unwrap();
    eprintln!(
        "relink: incoming keys equal={}, origin changed={}, loader={retried_path:?}, failure={:?}, histogram={}",
        current.key == old.key,
        current.origin != old.origin,
        app.renderer.failure_of(slot, id),
        app.renderer.curve_histogram.is_some()
    );
    assert_eq!(retried_path, replacement.to_str().unwrap(), "the retry must load the relinked file");
    assert_eq!(prepared.origin, current.origin);
    assert_eq!(prepared.source_key, current.source_key);
    assert_eq!(prepared.info, current.info);
    assert!(matches!(&prepared.source, SourceRef::File { path, .. } if path == replacement.to_str().unwrap()));
    assert_eq!(app.renderer.curve_histogram.as_ref().map(|h| (h.0, h.1)), Some((id, key)));
    assert!(app.renderer.failure_of(slot, id).is_none());
    assert!(app.session.media.has_source(id, current.level), "the current decoded source was accepted");
    assert!(!app.renderer.textures.contains_key(&slot));

    // Moving identical content again needs a new prepared source, but a completed
    // histogram remains valid and must not trigger another decode.
    let completed = app.renderer.completed;
    let histogram = app.renderer.curve_histogram.clone();
    std::fs::rename(&replacement, &original).unwrap();
    app.session.execute("photo.relink", &serde_json::json!({"id": id.0, "path": original})).unwrap();
    app.renderer.poll(&ctx, &mut app.session);
    let incoming = app.session.thumb_job(id, 256).unwrap();
    let job = app.renderer.curve_input_job(incoming, CurveInput::Master);
    assert_eq!(job.origin, old.origin);
    app.renderer.request(slot, job, 90);
    assert!(!app.renderer.is_pending(slot));
    assert_eq!(app.renderer.completed, completed);
    assert_eq!(app.renderer.curve_histogram, histogram);
    assert!(paths.try_recv().is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

/// PERF-CULL-2: the loupe's stand-ins made ahead are taken over at the step (no job, the texture
/// at once), a photo still wanted keeps its slot as the photos shift, and a step to a photo whose
/// stand-in is still being made shows it when it arrives.
#[test]
fn a_step_takes_over_the_camera_preview_made_ahead() {
    let gate = Arc::new(std::sync::Mutex::new(()));
    let mut s = Session::new();
    let g = gate.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=4 {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    let job = |app: &mut crate::LightcraftApp, id: u64| app.session.quick_view_job(PhotoId(id), 64, true).unwrap();
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&Renderer) -> bool| {
        let t0 = std::time::Instant::now();
        while !done(&app.renderer) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the stand-ins never arrived");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let ahead_of = |r: &Renderer, id: u64| r.textures.iter().any(|(s, t)| matches!(s, Slot::QuickAhead(_)) && t.photo == PhotoId(id));
    let jobs = vec![job(&mut app, 2), job(&mut app, 3)];
    app.renderer.look_ahead_uncosted(jobs, 96);
    wait(&mut app, &|r| ahead_of(r, 2) && ahead_of(r, 3));
    // the step to photo 2: its stand-in is the loupe's at once, nothing is made again
    let q = job(&mut app, 2);
    app.renderer.request_quick(Slot::Preview, q, 110);
    assert!(!app.renderer.is_pending(Slot::Preview));
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.photo), Some(PhotoId(2)));
    assert!(!ahead_of(&app.renderer, 2));
    // the next look-ahead (3 and 4): 3 keeps its slot and is not made again
    let held = gate.lock().unwrap();
    let jobs = vec![job(&mut app, 3), job(&mut app, 4)];
    app.renderer.look_ahead_uncosted(jobs, 96);
    assert!(ahead_of(&app.renderer, 3), "a photo still wanted keeps what was made for it");
    let pending_ahead: Vec<Slot> = app.renderer.pending.keys().copied().filter(|s| matches!(s, Slot::QuickAhead(_))).collect();
    assert_eq!(pending_ahead.len(), 1, "only photo 4 is being made: {pending_ahead:?}");
    // the step to photo 4 while its stand-in is still being made: shown when it arrives
    let q = job(&mut app, 4);
    app.renderer.request_quick(Slot::Preview, q, 110);
    drop(held);
    wait(&mut app, &|r| r.textures.get(&Slot::Preview).is_some_and(|t| t.photo == PhotoId(4)) && !r.is_pending(Slot::Preview));
    wait(&mut app, &|r| !r.pending.keys().any(|s| matches!(s, Slot::QuickAhead(_) | Slot::Preview)));
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.photo), Some(PhotoId(4)));
}

/// A loupe with unedited raws 1..=n whose camera previews are read at once, on a renderer
/// that runs nothing until asked (`run_inline`).
fn raw_loupe(n: u64) -> (crate::LightcraftApp, egui::Context) {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=n {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    app.renderer.pool = JobPool::new(0);
    (app, ctx)
}

/// The look-ahead with every photo allowed (the default preparation settings).
const ALL: crate::panels::detail::Prepare = crate::panels::detail::Prepare::of(5, lightcraft_engine::prep::Scope::All);

fn quick(app: &mut crate::LightcraftApp, id: u64, edge: usize) -> QuickJob {
    app.session.quick_view_job(PhotoId(id), edge, true).unwrap()
}

/// The loupe's stand-ins ahead follow Settings ▸ Performance: none when the mode prepares only the photo on
/// screen (or none ahead), and the ones still queued are dropped then; only marked photos in the marked scope
/// (CodeRabbit on #3077).
#[test]
fn the_look_ahead_prepares_only_what_the_preparation_settings_allow() {
    use crate::panels::detail::{Prepare, look_ahead};
    use lightcraft_engine::prep::Scope;
    let (mut app, _ctx) = raw_loupe(4);
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    // (asked for: queued, running or made)
    let ahead = |r: &Renderer| r.ahead_tried().len();
    look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(5, Scope::All));
    assert_eq!(ahead(&app.renderer), 3, "photos 2 to 4 are made ahead");
    // the photo on screen only: nothing ahead, and what was queued goes
    look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(0, Scope::OnScreen));
    assert_eq!(ahead(&app.renderer), 0, "nothing is made ahead for the photo on screen only");
    look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(0, Scope::All));
    assert_eq!(ahead(&app.renderer), 0, "nor with no photos ahead");
    // picks, rated and labelled: only those
    app.session.execute("library.select", &serde_json::json!({"ids": [3]})).unwrap();
    app.session.execute("photo.rate", &serde_json::json!({"rating": 2})).unwrap();
    look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(5, Scope::Marked));
    let k3 = quick(&mut app, 3, 64).key;
    let queued: Vec<u64> = app.renderer.ahead_tried().into_iter().map(|(_, k)| k).collect();
    assert_eq!(queued, vec![k3], "only the rated photo is made ahead");
}

#[test]
fn look_ahead_backs_off_and_recovers_around_the_same_photo() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use lightcraft_engine::prep::Scope;
    use std::collections::HashSet;
    let (mut app, _ctx) = raw_loupe(9);
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    let id = PhotoId(2);
    let prepare = Prepare::of(8, Scope::All);
    let foreground = quick(&mut app, id.0, 64);
    let foreground_key = foreground.key;
    app.renderer.request_quick(Slot::Preview, foreground, 110);
    update_look_ahead(&mut app, id, 64, true, prepare, 384 << 20);
    let wanted = |r: &Renderer| r.ahead_tried().into_iter().map(|(_, k)| k).collect::<HashSet<_>>();
    let healthy = wanted(&app.renderer);
    assert_eq!(healthy.len(), usize::from(AHEAD_SLOTS), "five forward and one behind");
    assert!(healthy.contains(&quick(&mut app, 1, 64).key));
    let reduced = Prepare::of(1, Scope::All);
    update_look_ahead(&mut app, id, 64, true, reduced, 384 << 20);
    assert_eq!(wanted(&app.renderer).len(), 2, "one forward and one behind");

    update_look_ahead(&mut app, id, 64, true, prepare, 0);
    assert!(wanted(&app.renderer).is_empty());
    assert_eq!(app.renderer.pool.queued(), 1, "only the foreground stand-in is queued");
    assert_eq!(app.renderer.wanted(Slot::Preview), Some(foreground_key));
    update_look_ahead(&mut app, id, 64, true, prepare, 384 << 20);
    assert_eq!(wanted(&app.renderer), healthy);
    assert_eq!(app.renderer.wanted(Slot::Preview), Some(foreground_key));
}

// Given the loupe's stand-ins and prepared decodes still queued, when another view is shown, then
// they leave the queue at once: that view's own work doesn't wait behind photos nobody steps to (#6792)
#[test]
fn leaving_the_loupe_drops_its_queued_look_ahead() {
    let (mut app, _ctx) = raw_loupe(9);
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    let ahead = |r: &Renderer| r.pending.keys().filter(|s| matches!(s, Slot::QuickAhead(_) | Slot::Prefetch(_))).count();
    assert!(ahead(&app.renderer) > 0 && app.renderer.pool.queued() > 0, "the look-ahead queued work");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert_eq!((ahead(&app.renderer), app.renderer.pool.queued()), (0, 0), "nothing of it is left to run");
}

#[test]
fn shrinking_look_ahead_drops_only_neighbour_owned_requests() {
    let (mut app, _) = raw_loupe(3);
    let current = PhotoId(1);
    let neighbour = PhotoId(2);
    let job = app.session.loupe_job(current, 64, 64, true).unwrap();
    let key = job.key;
    app.renderer.request(Slot::Main, job, 100);
    let decode = app.session.loupe_job(neighbour, 64, 64, true).unwrap();
    let decode_key = decode.key;
    app.renderer.prefetch(Slot::Prefetch(2), decode, 4);
    assert!(app.renderer.retain_prefetches(&[]));
    assert!(!app.renderer.is_pending(Slot::Prefetch(2)));
    assert!(!app.renderer.prefetch_asked(Slot::Prefetch(2), decode_key), "cancelled work can be scheduled again");

    for id in [neighbour, PhotoId(3)] {
        let existing = app.renderer.existing_thumbnails(id);
        crate::panels::grid::request_thumb(&mut app, id, 256, 88);
        app.renderer.remember_ahead_thumbnails(id, existing, 0);
        assert!(app.renderer.is_pending(Slot::ThumbQuick(id)));
    }
    app.renderer.thumb_asked(neighbour);
    app.renderer.retain_ahead_thumbnails(&[]);
    assert!(app.renderer.is_pending(Slot::ThumbQuick(neighbour)), "a thumbnail requested by a view still belongs to it");
    assert!(!app.renderer.is_pending(Slot::ThumbQuick(PhotoId(3))));
    assert_eq!(app.renderer.wanted(Slot::Main), Some(key));
}

#[test]
fn the_look_ahead_leaves_a_views_thumbnail_request_in_flight() {
    use crate::panels::detail::look_ahead;
    let (mut app, _) = raw_loupe(3);
    let neighbour = PhotoId(2);
    // a view (the filmstrip) asks for the neighbour's thumbnail, at a lower priority than the look-ahead's
    crate::panels::grid::request_thumb(&mut app, neighbour, 1024, 40);
    let held = [Slot::Thumb(neighbour), Slot::ThumbQuick(neighbour)].map(|s| app.renderer.requests.get(&s).map(|r| r.id));
    assert!(held.iter().any(Option::is_some));
    look_ahead(&mut app, PhotoId(1), 64, true, ALL);
    app.renderer.retain_ahead_thumbnails(&[]);
    let after = [Slot::Thumb(neighbour), Slot::ThumbQuick(neighbour)].map(|s| app.renderer.requests.get(&s).map(|r| r.id));
    assert_eq!(after, held, "the view's request was not replaced or cancelled");
    // the view lets go of it (scrolled away): the look-ahead asks for that thumbnail itself, on the same photo
    app.renderer.forget(Slot::Thumb(neighbour));
    app.renderer.forget(Slot::ThumbQuick(neighbour));
    look_ahead(&mut app, PhotoId(1), 64, true, ALL);
    assert!(
        app.renderer.is_pending(Slot::ThumbQuick(neighbour)) || app.renderer.is_pending(Slot::Thumb(neighbour)),
        "the neighbour's thumbnail is asked for once the view has dropped it"
    );
    assert!(!app.renderer.thumbnail_held_by_view(neighbour), "and it is the look-ahead's own request");
}

/// A renderer reset (`forget_all`: a library switch, a colour-management change) drops the stand-ins asked
/// for ahead; the same photo asks for them again (CodeRabbit on #3577: the look-ahead took them for made).
#[test]
fn the_look_ahead_asks_again_after_a_renderer_reset() {
    use crate::panels::detail::look_ahead;
    let (mut app, _ctx) = raw_loupe(4);
    let ahead = |r: &Renderer| r.ahead_tried().len();
    look_ahead(&mut app, PhotoId(1), 64, true, ALL);
    let asked = ahead(&app.renderer);
    assert!(asked > 0);
    app.renderer.forget_all();
    assert_eq!(ahead(&app.renderer), 0);
    look_ahead(&mut app, PhotoId(1), 64, true, ALL);
    assert_eq!(ahead(&app.renderer), asked, "asked for again");
}

/// A stand-in still queued ahead whose photo moves up in the order (the user stepped) is
/// queued at its new place, not left behind photos now further away (CodeRabbit on #3055).
#[test]
fn a_kept_ahead_job_moves_to_its_new_place_in_the_order() {
    let (mut app, _ctx) = raw_loupe(3);
    let jobs = vec![quick(&mut app, 2, 64), quick(&mut app, 3, 64)];
    let (k2, k3) = (jobs[0].key, jobs[1].key);
    app.renderer.look_ahead_uncosted(jobs, 96);
    let priority_of = |r: &Renderer, key: u64| {
        let slot = r.ahead_tried().into_iter().find(|&(_, k)| k == key).map(|(s, _)| s).unwrap();
        r.pending[&slot].1
    };
    assert_eq!((priority_of(&app.renderer, k2), priority_of(&app.renderer, k3)), (96, 95));
    let jobs = vec![quick(&mut app, 3, 64), quick(&mut app, 2, 64)];
    app.renderer.look_ahead_uncosted(jobs, 96);
    assert_eq!((priority_of(&app.renderer, k3), priority_of(&app.renderer, k2)), (96, 95));
    assert_eq!(app.renderer.pool.queued(), 2, "nothing is queued twice");
}

/// A stand-in made ahead that is no longer wanted while it is being made is thrown away when it
/// arrives, not kept as a hidden texture (CodeRabbit on #3077); one the loupe waits for is kept.
#[test]
fn an_ahead_stand_in_no_longer_wanted_is_dropped_when_it_arrives() {
    let gate = Arc::new(std::sync::Mutex::new(()));
    let mut s = Session::new();
    let g = gate.clone();
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(2)) }).unwrap();
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&Renderer) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(&app.renderer) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let any_ahead = |r: &Renderer| r.textures.keys().any(|s| matches!(s, Slot::QuickAhead(_)));
    let held = gate.lock().unwrap();
    let job = quick(&mut app, 2, 64);
    app.renderer.look_ahead_uncosted(vec![job], 96);
    wait(&mut app, &|r| r.pool.queued() == 0, "the stand-in never started");
    // not wanted any more (the user went elsewhere) while it is being made
    app.renderer.look_ahead_uncosted(Vec::new(), 96);
    assert!(!app.renderer.pending.keys().any(|s| matches!(s, Slot::QuickAhead(_))));
    let done = app.renderer.completed;
    drop(held);
    wait(&mut app, &|r| r.completed > done, "the stand-in never finished");
    assert!(!any_ahead(&app.renderer), "a stand-in nobody wants is left as a hidden texture");
    // the step to photo 2 while its stand-in is being made: the loupe takes it when it arrives
    let held = gate.lock().unwrap();
    let job = quick(&mut app, 2, 32);
    app.renderer.look_ahead_uncosted(vec![job], 96);
    wait(&mut app, &|r| r.pool.queued() == 0, "the stand-in never started");
    let job = quick(&mut app, 2, 32);
    app.renderer.request_quick(Slot::Preview, job, 110);
    app.renderer.look_ahead_uncosted(Vec::new(), 96);
    drop(held);
    wait(&mut app, &|r| r.textures.get(&Slot::Preview).is_some_and(|t| t.photo == PhotoId(2)), "the loupe never got its stand-in");
}

/// A stand-in running when a replan drops it goes on holding its memory: the look-ahead makes no
/// replacement in the freed slot until that worker is done, and makes it then.
#[test]
fn a_dropped_running_stand_in_still_counts_against_the_look_ahead_room() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let gate = Arc::new(std::sync::Mutex::new(()));
    let started = Arc::new(AtomicUsize::new(0));
    let mut s = Session::new();
    let (g, n) = (gate.clone(), started.clone());
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        n.fetch_add(1, Ordering::SeqCst);
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=4 {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&Renderer) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(&app.renderer) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    // room for one stand-in and not for a second
    let one = {
        let photo = app.session.catalog.photo(PhotoId(2)).unwrap();
        let embedded = app.session.embedded_thumb_is_final(photo);
        lightcraft_engine::prep::NeighbourCost::of(photo, embedded, Some(64)).quick(!embedded)
    };
    let room = one + one / 2;
    let prepare = Prepare::of(3, lightcraft_engine::prep::Scope::All);
    let ahead = |r: &Renderer| r.pending.keys().filter(|s| matches!(s, Slot::QuickAhead(_))).count();
    let held = gate.lock().unwrap();
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, room);
    assert_eq!(ahead(&app.renderer), 1, "photo 2's stand-in is made ahead");
    wait(&mut app, &|_| started.load(Ordering::SeqCst) == 1, "the stand-in never started");
    // the step to photo 3: photo 2's stand-in is not wanted, and it is running
    update_look_ahead(&mut app, PhotoId(3), 64, true, prepare, room);
    assert!(app.renderer.ahead_orphaned() >= one, "the running stand-in's memory stays counted");
    assert_eq!(ahead(&app.renderer), 0, "nothing new is made while that memory is held");
    assert!(app.renderer.neighbours_pending(), "the look-ahead is told to come back");
    // the worker is done: its room is free again, and photo 4's stand-in is made
    drop(held);
    wait(&mut app, &|r| r.ahead_orphaned() == 0, "the stand-in never finished");
    update_look_ahead(&mut app, PhotoId(3), 64, true, prepare, room);
    assert!(!app.renderer.ahead_tried().is_empty(), "photo 4's stand-in is asked for once there is room");
}

/// A look-ahead thumbnail made without the render to fall back to, whose camera preview can't be
/// read, leaves no failure behind: a view that shows the photo asks again, with the fallback.
#[test]
fn an_unreadable_preview_without_the_fallback_is_no_failure_of_the_thumbnail() {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, _| None));
    let mut raw = Photo::new(PhotoId(1), Source::File { path: "r1.cr3".into() }, "r1.cr3", "CR3", 6000, 4000, "2026-01-01");
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, _, ctx) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0);
    let id = PhotoId(1);
    crate::panels::grid::request_thumb_with(&mut app, id, 256, 88, false);
    assert!(app.renderer.is_pending(Slot::ThumbQuick(id)));
    assert!(!app.renderer.is_pending(Slot::Thumb(id)), "no render is queued behind the camera preview");
    app.renderer.pool.run_inline(4);
    app.renderer.poll(&ctx, &mut app.session);
    assert!(!app.renderer.is_pending(Slot::ThumbQuick(id)));
    assert!(app.renderer.thumb_failure(id).is_none(), "nothing stands as failed");
    // a view asks: the ordinary request, which develops the original when the preview can't be read
    crate::panels::grid::request_thumb(&mut app, id, 256, 10);
    assert!(app.renderer.is_pending(Slot::ThumbQuick(id)));
}

/// A loupe of unedited raws 1..=3 whose camera previews (and sources) are read only once the
/// gate is let go, with the counts of the previews and sources started so far.
struct Gated {
    app: crate::LightcraftApp,
    ctx: egui::Context,
    gate: Arc<std::sync::Mutex<()>>,
    previews: Arc<std::sync::atomic::AtomicUsize>,
    sources: Arc<std::sync::atomic::AtomicUsize>,
}

fn gated_loupe() -> Gated {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let gate = Arc::new(std::sync::Mutex::new(()));
    let (previews, sources) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mut s = Session::new();
    let (g, n) = (gate.clone(), previews.clone());
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        n.fetch_add(1, Ordering::SeqCst);
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=3 {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    let (g, n) = (gate.clone(), sources.clone());
    app.session.media.file_loader = Some(Arc::new(move |_, _, _| {
        n.fetch_add(1, Ordering::SeqCst);
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let mut image = lightcraft_raster::Rgb32f::new(8, 8);
        image.data.fill([0.3, 0.2, 0.1]);
        Ok((image, Default::default()))
    }));
    Gated { app, ctx, gate, previews, sources }
}

/// A running look-ahead thumbnail that was asked for with the render to fall back to keeps holding
/// it when a later plan has no room for that render: nothing new is admitted over it.
#[test]
fn a_running_thumbnail_keeps_its_render_counted_when_a_later_plan_leaves_it_out() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, previews, .. } = gated_loupe();
    let prepare = Prepare::of(1, lightcraft_engine::prep::Scope::All);
    let photo = app.session.catalog.photo(PhotoId(2)).unwrap();
    let render = lightcraft_engine::prep::NeighbourCost::of(photo, true, None).thumbnail_held(true);
    let held = gate.lock().unwrap();
    // room for everything: the thumbnails are asked for with the render to fall back to (no crop: a stand-in has none)
    update_look_ahead(&mut app, PhotoId(1), 64, false, prepare, 4 << 30);
    let t0 = std::time::Instant::now();
    while previews.load(Ordering::SeqCst) < 2 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the jobs never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // less room: the same photos are kept, now without that render; what runs still holds it
    update_look_ahead(&mut app, PhotoId(1), 64, false, prepare, 100 << 20);
    let held_by_running = app.renderer.ahead_orphaned() + app.renderer.ahead_thumbnail_excess(&[(PhotoId(2), 0)]);
    assert!(held_by_running >= render, "the render the thumbnails can still run is counted: {held_by_running} < {render}");
    drop(held);
    let t0 = std::time::Instant::now();
    while app.renderer.ahead_orphaned() > 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the jobs never finished");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
}

/// A prepared-ahead decode the plan drops while it runs is counted before the plan's stand-ins
/// are asked for: the room it holds is not given to them.
#[test]
fn obsolete_running_work_is_counted_before_replacements_are_asked_for() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, sources, .. } = gated_loupe();
    let held = gate.lock().unwrap();
    let job = app.session.neighbour_job(PhotoId(3), 64, 64, true, true).unwrap();
    app.renderer.prefetch(Slot::Prefetch(0), job, 4);
    app.renderer.note_ahead_cost(Slot::Prefetch(0), 3 << 20);
    let t0 = std::time::Instant::now();
    while sources.load(Ordering::SeqCst) == 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the decode never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // room for one stand-in, and not for that and the decode the plan has no place for
    update_look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(1, lightcraft_engine::prep::Scope::All), 4 << 20);
    assert_eq!(app.renderer.ahead_orphaned(), 3 << 20, "the running decode is counted");
    assert!(!app.renderer.decisions.iter().any(|line| line.contains("QuickAhead") && line.contains("requested")), "no stand-in was asked for");
    drop(held);
    let t0 = std::time::Instant::now();
    while app.renderer.ahead_orphaned() > 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the decode never finished");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // its room is free again: the stand-in is asked for
    update_look_ahead(&mut app, PhotoId(1), 64, true, Prepare::of(1, lightcraft_engine::prep::Scope::All), 4 << 20);
    assert!(!app.renderer.ahead_tried().is_empty());
}

/// A stand-in kept after the loupe got smaller still holds what its larger size asked for.
#[test]
fn a_kept_running_stand_in_is_charged_at_what_it_holds() {
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, previews, .. } = gated_loupe();
    let held = gate.lock().unwrap();
    let job = quick(&mut app, 2, 256);
    let key = job.key;
    app.renderer.look_ahead(vec![(job, 100)], 96);
    let t0 = std::time::Instant::now();
    while previews.load(Ordering::SeqCst) == 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the stand-in never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // the same stand-in asked for at a smaller size, which costs less
    let job = quick(&mut app, 2, 64);
    assert_eq!(job.key, key, "the same job");
    assert_eq!(app.renderer.settle_ahead(&[(job, 10)]), 90);
    drop(held);
}

/// A running look-ahead thumbnail that a view's ask replaces keeps its memory counted (the
/// look-ahead's own ask notes the photo as shown too, which must not forget what its old request held).
#[test]
fn a_replaced_running_thumbnail_worker_stays_counted() {
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, previews, .. } = gated_loupe();
    let held = gate.lock().unwrap();
    let id = PhotoId(2);
    let existing = app.renderer.existing_thumbnails(id);
    crate::panels::grid::request_thumb_with(&mut app, id, 256, 88, true);
    app.renderer.remember_ahead_thumbnails(id, existing, 1000);
    let t0 = std::time::Instant::now();
    while previews.load(Ordering::SeqCst) == 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the thumbnail never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // asked for again at another size (an edit moved its key): the new request replaces the one that runs
    let existing = app.renderer.existing_thumbnails(id);
    crate::panels::grid::request_thumb_with(&mut app, id, 1024, 200, true);
    app.renderer.remember_ahead_thumbnails(id, existing, 400);
    assert_eq!(app.renderer.ahead_orphaned(), 1000, "the running worker's memory is counted");
    drop(held);
}

/// A running look-ahead thumbnail that a view's own ask replaces (at a higher priority and another
/// size, which takes a request in flight over) keeps its memory counted until its worker is done.
#[test]
fn a_running_look_ahead_thumbnail_a_view_replaces_stays_counted() {
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, previews, .. } = gated_loupe();
    let held = gate.lock().unwrap();
    let id = PhotoId(2);
    let existing = app.renderer.existing_thumbnails(id);
    crate::panels::grid::request_thumb_with(&mut app, id, 256, 88, true);
    app.renderer.remember_ahead_thumbnails(id, existing, 1000);
    let t0 = std::time::Instant::now();
    while previews.load(Ordering::SeqCst) == 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the thumbnail never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
    // the filmstrip asks, not the look-ahead
    crate::panels::grid::request_thumb(&mut app, id, 1024, 200);
    assert_eq!(app.renderer.ahead_orphaned(), 1000, "the running worker's memory is counted");
    drop(held);
    let t0 = std::time::Instant::now();
    while app.renderer.ahead_orphaned() > 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the worker never finished");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.renderer.poll(&ctx, &mut app.session);
    }
}

/// The same ask over a look-ahead thumbnail that still waits for a worker drops it: it never runs, and
/// holds nothing.
#[test]
fn a_queued_look_ahead_thumbnail_a_view_replaces_holds_nothing() {
    let (mut app, _) = raw_loupe(3);
    let id = PhotoId(2);
    let existing = app.renderer.existing_thumbnails(id);
    crate::panels::grid::request_thumb_with(&mut app, id, 256, 88, true);
    app.renderer.remember_ahead_thumbnails(id, existing, 1000);
    assert!(app.renderer.pool.is_queued(Slot::ThumbQuick(id)));
    crate::panels::grid::request_thumb(&mut app, id, 1024, 200);
    assert_eq!(app.renderer.ahead_orphaned(), 0);
}

/// A prepared-ahead decode and a look-ahead thumbnail that a replan drops while they run keep their
/// memory counted, as a stand-in does, until their workers are done; a queued one holds nothing.
#[test]
fn dropped_running_decodes_and_thumbnails_keep_counting_until_they_finish() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let gate = Arc::new(std::sync::Mutex::new(()));
    let (decoding, reading) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mut s = Session::new();
    let (g, n) = (gate.clone(), reading.clone());
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        n.fetch_add(1, Ordering::SeqCst);
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=3 {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    let (g, n) = (gate.clone(), decoding.clone());
    app.session.media.file_loader = Some(Arc::new(move |_, _, _| {
        n.fetch_add(1, Ordering::SeqCst);
        drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let mut image = lightcraft_raster::Rgb32f::new(8, 8);
        image.data.fill([0.3, 0.2, 0.1]);
        Ok((image, Default::default()))
    }));
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&Renderer) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(&app.renderer) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let held = gate.lock().unwrap();
    let job = app.session.neighbour_job(PhotoId(2), 64, 64, true, true).unwrap();
    app.renderer.prefetch(Slot::Prefetch(0), job, 4);
    app.renderer.note_ahead_cost(Slot::Prefetch(0), 1000);
    let existing = app.renderer.existing_thumbnails(PhotoId(3));
    crate::panels::grid::request_thumb(&mut app, PhotoId(3), 256, 88);
    app.renderer.remember_ahead_thumbnails(PhotoId(3), existing, 500);
    wait(&mut app, &|_| decoding.load(Ordering::SeqCst) > 0 && reading.load(Ordering::SeqCst) > 0, "the jobs never started");
    assert_eq!(app.renderer.ahead_orphaned(), 0, "wanted work is the plan's to count");
    // the plan drops both while they run
    assert!(!app.renderer.retain_prefetches(&[]), "a running decode is left to finish");
    app.renderer.retain_ahead_thumbnails(&[]);
    assert_eq!(app.renderer.ahead_orphaned(), 1500, "their memory is still spent");
    // the same photo wanted again takes its memory back into the plan
    app.renderer.retain_prefetches(&[(Slot::Prefetch(0), PhotoId(2))]);
    assert_eq!(app.renderer.ahead_orphaned(), 500);
    app.renderer.retain_prefetches(&[]);
    assert_eq!(app.renderer.ahead_orphaned(), 1500, "and dropped once more it is counted once");
    drop(held);
    wait(&mut app, &|r| r.ahead_orphaned() == 0, "the jobs never finished");
}

/// The loupe waits for a stand-in made ahead that is still being made when the next look-ahead
/// brings new photos: its slot stays reserved, so the result still reaches the loupe (CodeRabbit
/// on #3055 and #3080).
#[test]
fn a_running_stand_in_the_loupe_waits_for_keeps_its_slot() {
    // the first camera preview read (photo 2's, made ahead) waits for `first`, every later one
    // for `later`
    let first = Arc::new(std::sync::Mutex::new(()));
    let later = Arc::new(std::sync::Mutex::new(()));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = Session::new();
    let (f, l, c) = (first.clone(), later.clone(), calls.clone());
    s.media.preview_loader = Some(Arc::new(move |_: &str, _| {
        let gate = if c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { &f } else { &l };
        drop(gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let raw = |id: u64| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("r{id}.cr3") }, &format!("r{id}.cr3"), "CR3", 6000, 4000, "2026-01-01");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        p
    };
    let (mut app, _, ctx) = fixture_with(s, raw(1));
    for id in 2..=3 {
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    app.renderer.pool = JobPool::new(4);
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&Renderer) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(&app.renderer) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let held_first = first.lock().unwrap();
    let held_later = later.lock().unwrap();
    let job = quick(&mut app, 2, 64);
    app.renderer.look_ahead_uncosted(vec![job], 96);
    wait(&mut app, &|r| r.pool.queued() == 0, "photo 2's stand-in never started");
    wait(&mut app, &|_| calls.load(std::sync::atomic::Ordering::SeqCst) == 1, "photo 2's preview was never read");
    // the step to photo 2, then the next look-ahead, for photos 3 and 1
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(app.renderer.is_pending(Slot::Preview));
    let jobs = vec![quick(&mut app, 3, 64), quick(&mut app, 1, 64)];
    app.renderer.look_ahead_uncosted(jobs, 96);
    let done = app.renderer.completed;
    drop(held_first);
    wait(&mut app, &|r| r.completed > done, "photo 2's stand-in never finished");
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.photo), Some(PhotoId(2)), "the loupe lost the stand-in it waited for");
    drop(held_later);
    wait(&mut app, &|r| r.pool.queued() == 0 && !r.pending.keys().any(|s| matches!(s, Slot::QuickAhead(_))), "the look-ahead never finished");
}

/// The stand-in made ahead still shows when the loupe's own request for it failed first
/// (CodeRabbit on #3055).
#[test]
fn a_stand_in_made_ahead_shows_after_the_loupes_own_request_failed() {
    let (mut app, ctx) = raw_loupe(2);
    let job = quick(&mut app, 2, 64);
    let key = job.key;
    app.renderer.look_ahead_uncosted(vec![job], 96);
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(app.renderer.is_pending(Slot::Preview));
    // the loupe's request fails (its job never runs)
    assert!(app.renderer.drop_queued(Slot::Preview));
    app.renderer.failed.insert(Slot::Preview, (key, "unreadable".into(), 0, PhotoId(2)));
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.photo), Some(PhotoId(2)));
    assert!(!app.renderer.failed.contains_key(&Slot::Preview));
    // the user has stepped on to photo 3 when photo 2's stand-in arrives: 3's request stays
    let (mut app, ctx) = raw_loupe(3);
    let job = quick(&mut app, 2, 64);
    let key = job.key;
    app.renderer.look_ahead_uncosted(vec![job], 96);
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(app.renderer.drop_queued(Slot::Preview));
    app.renderer.failed.insert(Slot::Preview, (key, "unreadable".into(), 0, PhotoId(2)));
    let job = quick(&mut app, 3, 64);
    let key3 = job.key;
    // (queued behind the stand-in made ahead, so that one arrives first)
    app.renderer.request_quick(Slot::Preview, job, 50);
    let ahead = app.renderer.pool.run_inline(1);
    assert_eq!(ahead, 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.textures.get(&Slot::Preview).is_none_or(|t| t.photo != PhotoId(2)), "photo 2 took photo 3's place");
    assert_eq!(app.renderer.pending.get(&Slot::Preview).map(|p| p.0), Some(key3), "photo 3's request is kept");
}

// Given the loupe's look-ahead with one stand-in finished and others still queued, when another
// view is shown, then the queued ones leave the queue but the finished one stays, so a quick return
// and a step to that neighbour shows it at once (#6792)
#[test]
fn leaving_the_loupe_keeps_its_finished_stand_ins() {
    let (mut app, ctx) = raw_loupe(9);
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    let finished = |r: &Renderer| r.textures.iter().filter(|(s, _)| matches!(s, Slot::QuickAhead(_))).map(|(s, t)| (*s, t.key)).collect::<Vec<_>>();
    // (run the queue one job at a time until the first stand-in is made; the rest stays queued)
    while finished(&app.renderer).is_empty() && app.renderer.pool.run_inline(1) == 1 {
        app.renderer.poll(&ctx, &mut app.session);
    }
    assert!(app.renderer.pool.queued() > 0, "some of the look-ahead is still queued");
    let before = finished(&app.renderer);
    assert!(!before.is_empty(), "a stand-in is finished");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert_eq!(app.renderer.pool.queued(), 0, "nothing queued is left to run");
    assert_eq!(finished(&app.renderer), before, "the finished stand-ins stay");
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    for (slot, key) in &before {
        assert_eq!(app.renderer.textures.get(slot).map(|t| t.key), Some(*key), "back in Detail, the stand-in is kept, not made again");
        assert!(!app.renderer.pending.contains_key(slot), "and not asked for again");
    }
}

/// A stand-in made ahead for a smaller loupe isn't taken over when the loupe has grown: the
/// larger one is made (CodeRabbit on #3077).
#[test]
fn a_stand_in_made_ahead_for_a_smaller_loupe_is_not_taken_over() {
    let (mut app, ctx) = raw_loupe(2);
    let small = quick(&mut app, 2, 32);
    let large = quick(&mut app, 2, 64);
    assert_eq!(small.key, large.key, "the same stand-in, at another size");
    app.renderer.look_ahead_uncosted(vec![small], 96);
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.textures.keys().any(|s| matches!(s, Slot::QuickAhead(_))));
    app.renderer.request_quick(Slot::Preview, large, 110);
    assert!(app.renderer.is_pending(Slot::Preview), "the larger stand-in is made");
    assert!(!app.renderer.textures.contains_key(&Slot::Preview));
    // the same size is taken over at once
    let (mut app, ctx) = raw_loupe(2);
    let job = quick(&mut app, 2, 64);
    app.renderer.look_ahead_uncosted(vec![job], 96);
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(!app.renderer.is_pending(Slot::Preview));
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.photo), Some(PhotoId(2)));
}

/// The benchmark's thumbnail count is per photo: a render replacing a photo's stand-in isn't
/// counted again (CodeRabbit on #3055).
#[test]
fn a_thumbnail_replacing_its_stand_in_is_not_counted_again() {
    let mut s = Session::new();
    s.media.preview_loader = Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })));
    let mut raw = (*photo()).clone();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    raw.develop = Arc::new(raw.camera_defaults());
    let (mut app, work, ctx) = fixture_with(s, raw);
    app.renderer.pool = JobPool::new(0);
    let id = PhotoId(1);
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    assert_eq!(app.renderer.pool.run_inline(1), 1);
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.textures.contains_key(&Slot::ThumbQuick(id)));
    assert_eq!(app.renderer.thumbs_made, 1);
    let mut edited = (*app.session.catalog.photo(id).unwrap().develop).clone();
    edited.light.exposure += 0.5;
    app.session.commit("Exposure", Op::SetDevelop { id, settings: Arc::new(edited), label: "Exposure".into(), edited: None }).unwrap();
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    let (slot, job) = take_job(&work);
    assert_eq!(slot, Slot::Thumb(id));
    finish(&mut app, &work, &ctx, slot, job.run());
    assert!(app.renderer.textures.contains_key(&Slot::Thumb(id)), "the render replaced the stand-in");
    assert_eq!(app.renderer.thumbs_made, 1, "still one photo");
    // evicted and made again (scrolled away and back): the same photo (CodeRabbit on #3055)
    // (two frames that don't ask for it: the trim keeps what was asked in this frame or the last)
    app.renderer.frame_drawn();
    app.renderer.frame_drawn();
    app.renderer.evict_thumbs_within(&Default::default(), 0);
    assert!(!app.renderer.textures.contains_key(&Slot::Thumb(id)), "evicted");
    crate::panels::grid::request_thumb(&mut app, id, 384, 10);
    let (slot, job) = take_job(&work);
    finish(&mut app, &work, &ctx, slot, job.run());
    assert!(app.renderer.textures.contains_key(&slot), "made again");
    assert_eq!(app.renderer.thumbs_made, 1, "an evicted photo made again is not counted again");
}

/// The loupe's look-ahead asks again when only the crop changes (its stand-ins' keys include the
/// crop), instead of keeping stand-ins the loupe can no longer use (CodeRabbit on #3077).
#[test]
fn the_look_ahead_asks_again_when_only_the_crop_changes() {
    let (mut app, _ctx) = raw_loupe(3);
    let ahead_keys = |r: &Renderer| r.ahead_tried().into_iter().map(|(_, k)| k).collect::<Vec<u64>>();
    crate::panels::detail::look_ahead(&mut app, PhotoId(1), 64, true, ALL);
    let cropped = app.session.quick_view_job(PhotoId(2), 64, true).unwrap().key;
    assert!(ahead_keys(&app.renderer).contains(&cropped));
    crate::panels::detail::look_ahead(&mut app, PhotoId(1), 64, false, ALL);
    let uncropped = app.session.quick_view_job(PhotoId(2), 64, false).unwrap().key;
    assert_ne!(cropped, uncropped);
    assert!(ahead_keys(&app.renderer).contains(&uncropped), "the stand-ins are made again without the crop");
}

/// The loupe's look-ahead asks again when the view's order changes around the same photo (a new
/// sort, filter or source changes its neighbours without an edit; CodeRabbit on #3055).
#[test]
fn the_look_ahead_follows_a_new_order_around_the_same_photo() {
    let (mut app, _ctx) = raw_loupe(5);
    let ahead_keys = |r: &Renderer| r.ahead_tried().into_iter().map(|(_, k)| k).collect::<Vec<u64>>();
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    crate::panels::detail::look_ahead(&mut app, PhotoId(3), 64, true, ALL);
    let one = quick(&mut app, 1, 64).key;
    assert!(!ahead_keys(&app.renderer).contains(&one), "r1 is two behind: not prepared");
    // reversed: r1 is two ahead now
    app.session.sort.ascending = false;
    crate::panels::detail::look_ahead(&mut app, PhotoId(3), 64, true, ALL);
    assert!(ahead_keys(&app.renderer).contains(&one), "the new neighbours are prepared");
}

/// Stepping fast (an arrow held down), the raw renders still queued for the photo left behind are
/// dropped, the Before view's too (CodeRabbit on #3055); the whole-frame render on screen stays.
#[test]
fn stepping_fast_drops_the_queued_before_render() {
    let (mut app, _work, ctx) = fixture();
    app.renderer.set_offload(Box::new(Blocked));
    for slot in [Slot::Main, Slot::Before, Slot::Region, Slot::RegionBefore] {
        let job = app.session.render_job(PhotoId(1), 64, 64, false, true).unwrap();
        app.renderer.request(slot, job, 100);
    }
    app.renderer.poll(&ctx, &mut app.session);
    assert!(app.renderer.is_pending(Slot::Before), "queued behind the blocked worker");
    crate::panels::detail::drop_unsettled(&mut app.renderer, PhotoId(2));
    for slot in [Slot::Main, Slot::Before, Slot::Region, Slot::RegionBefore] {
        assert!(!app.renderer.is_pending(slot), "{slot:?} still queued");
    }
}

#[test]
fn thumb_failure_reports_only_a_thumbnail_that_will_not_arrive() {
    let id = PhotoId(5);
    let mut r = Renderer::default();
    assert_eq!(r.thumb_failure(id), None, "nothing failed");
    // An unedited raw asks only for the embedded preview: its failure is final.
    r.failed.insert(Slot::ThumbQuick(id), (1, "no embedded preview".into(), 0, id));
    assert_eq!(r.thumb_failure(id), Some("no embedded preview"));
    // While the full render is still on its way, the cell is loading, not unreadable.
    r.pending.insert(Slot::Thumb(id), (2, 10));
    assert_eq!(r.thumb_failure(id), None, "a pending thumbnail may still arrive");
    r.failed.insert(Slot::Thumb(id), (2, "decode failed".into(), 0, id));
    assert_eq!(r.thumb_failure(id), Some("decode failed"));
}

#[test]
fn thumb_failure_waits_for_a_new_quick_request_but_not_for_a_retry_of_the_failed_one() {
    let id = PhotoId(6);
    let mut r = Renderer::default();
    r.failed.insert(Slot::ThumbQuick(id), (1, "no embedded preview".into(), 0, id));
    // the size changed: a new embedded-preview request (another key) is on its way, so the cell is loading
    r.pending.insert(Slot::ThumbQuick(id), (3, 10));
    assert_eq!(r.thumb_failure(id), None, "a replacement of the failed quick render is pending");
    // the very request that failed is asked for again (after an eviction): until it answers the failure stands
    r.pending.insert(Slot::ThumbQuick(id), (1, 10));
    assert_eq!(r.thumb_failure(id), Some("no embedded preview"));
}

#[test]
fn thumb_failure_waits_for_a_new_full_request_but_not_for_a_retry_of_the_failed_one() {
    let id = PhotoId(7);
    let mut r = Renderer::default();
    r.failed.insert(Slot::Thumb(id), (1, "decode failed".into(), 0, id));
    // the size changed or the file was relinked: a replacement with another key is on its way, so the cell is loading
    r.pending.insert(Slot::Thumb(id), (3, 10));
    assert_eq!(r.thumb_failure(id), None, "a replacement of the failed full render is pending");
    // the very request that failed is asked for again: until it answers the failure stands
    r.pending.insert(Slot::Thumb(id), (1, 10));
    assert_eq!(r.thumb_failure(id), Some("decode failed"));
}

#[test]
fn thumb_failure_waits_for_a_new_quick_request_after_a_full_failure_but_not_for_a_retry_of_the_failed_one() {
    let id = PhotoId(8);
    let mut r = Renderer::default();
    // an edited raw's full render failed; its edit was undone, so only the embedded preview is asked for
    r.failed.insert(Slot::Thumb(id), (1, "decode failed".into(), 0, id));
    r.pending.insert(Slot::ThumbQuick(id), (3, 10));
    assert_eq!(r.thumb_failure(id), None, "a quick request with another key is on its way: the cell is loading");
    // the very request that failed is asked for again: until it answers the failure stands
    r.pending.insert(Slot::ThumbQuick(id), (1, 10));
    assert_eq!(r.thumb_failure(id), Some("decode failed"));
    // nothing is on its way
    r.pending.clear();
    assert_eq!(r.thumb_failure(id), Some("decode failed"));
}

#[test]
fn fractional_native_crops_use_nearest_only_at_the_native_render_size() {
    let (mut app, _, _) = fixture();
    for (w, h, native) in [(125, 100, (101, 81)), (100, 125, (81, 101))] {
        let mut settings = lightcraft_develop::DevelopSettings::default();
        settings.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 0.8049, 0.8049);
        let frame = lightcraft_pipeline::geometry::Frame::new(w, h, &settings, true);
        let (nw, nh) = frame.native_size();
        assert!((nw.min(nh) - 80.49).abs() < 1e-9);
        assert!((nw.max(nh) - 100.6125).abs() < 1e-9);
        for edge in [100, 101, 102] {
            let dims = if w > h { (edge, (edge as f32 / 1.25).round() as usize) } else { ((edge as f32 / 1.25).round() as usize, edge) };
            assert_eq!(frame.fit(dims.0, dims.1), dims);
            for window in [None, Some(lightcraft_pipeline::PixelWindow { x: 2, y: 3, w: 10, h: 9 })] {
                let mut job = app.session.render_job(PhotoId(1), dims.0, dims.1, false, true).unwrap();
                job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(lightcraft_engine::media::DecodedSource::new(
                    Arc::new(lightcraft_raster::Rgb32f::new(w, h)),
                    Some(Default::default()),
                )));
                job.settings = Arc::new(settings.clone());
                job.level = lightcraft_engine::SourceLevel::Full;
                job.info = lightcraft_pipeline::SourceInfo { native_long: Some(w.max(h)), ..Default::default() };
                job.request.window = window;
                let sampling = PhotoSampling::new(&job);
                let result = job.run();
                let image = &result.rendered.as_ref().unwrap().image;
                let expected = window.map_or(dims, |win| (win.w, win.h));
                assert_eq!((image.width, image.height), expected);
                assert_eq!(sampling.full_res(&result), dims == native, "source {w}x{h}, request {dims:?}, window {window:?}");
            }
        }
    }
}

// Stand-ins and reduced renders stay smooth, even when replacing native pixels in the same slot.
#[test]
fn only_native_photo_pixels_use_nearest_magnification() {
    let (mut app, work, ctx) = fixture();
    for level in [lightcraft_engine::SourceLevel::Thumb, lightcraft_engine::SourceLevel::Preview, lightcraft_engine::SourceLevel::Full] {
        for native_long in [None, Some(8), Some(16)] {
            for slot in
                [Slot::Main, Slot::Before, Slot::Region, Slot::RegionBefore, Slot::Hover, Slot::Compare(0), Slot::CompareRegion(0), Slot::Second]
            {
                for (edge, window, display_fit, proxy, quick, nearest) in [
                    (8, None, None, false, None, true),
                    (4, None, None, false, None, false),
                    (8, Some(lightcraft_pipeline::PixelWindow { x: 2, y: 2, w: 3, h: 3 }), None, false, None, true),
                    (4, Some(lightcraft_pipeline::PixelWindow { x: 0, y: 0, w: 3, h: 3 }), None, false, None, false),
                    (8, None, Some((4, 4)), false, None, false),
                    (8, None, None, true, None, false),
                    (8, None, None, false, Some(QuickSource::Cached), false),
                ] {
                    let mut job = app.session.render_job(PhotoId(1), edge, edge, false, true).unwrap();
                    // Decoder facts must retain the catalog's original size, including when a cached
                    // source was reduced before this job requested an otherwise 1:1 render.
                    let mut source =
                        lightcraft_engine::media::DecodedSource::new(Arc::new(lightcraft_raster::Rgb32f::new(8, 8)), Some(Default::default()));
                    source.from_proxy = proxy;
                    job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(source));
                    job.level = level;
                    job.info = lightcraft_pipeline::SourceInfo { native_long, ..Default::default() };
                    job.request.window = window;
                    job.display_fit = display_fit;
                    job.key = lightcraft_preview::next_tick();
                    app.renderer.set_texture_zoom(slot, crate::state::Zoom::Percent(200.0));
                    app.renderer.request(slot, job, 100);
                    let (_, job) = take_job(&work);
                    let mut result = job.run();
                    result.quick = quick;
                    finish(&mut app, &work, &ctx, slot, result);
                    let t = &app.renderer.textures[&slot];
                    let nearest = nearest && native_long != Some(16) && (level == lightcraft_engine::SourceLevel::Full || native_long == Some(8));
                    assert_eq!(
                        t.full_res, nearest,
                        "{slot:?}, {level:?}, native {native_long:?}, edge {edge}, window {window:?}, display fit {display_fit:?}, proxy {proxy}, quick {quick:?}"
                    );
                    let mut delta = ctx.tex_manager().write().take_delta();
                    let options = delta.set.get(&t.tex.id()).and_then(|updates| updates.last()).unwrap().options;
                    delta.clear();
                    assert_eq!(options.magnification, if nearest { egui::TextureFilter::Nearest } else { egui::TextureFilter::Linear });
                    assert_eq!(options.minification, egui::TextureFilter::Linear);
                    let cpu = app.renderer.cpu_textures();
                    assert_eq!(cpu[&t.tex.id()].magnification, options.magnification);
                }
            }
        }
    }
}

// The curve diagnostic is a histogram-only slot: even when its render is native-size it makes no
// texture, and it must not change the sampler of the photo view beside it.
#[test]
fn a_native_size_curve_histogram_leaves_the_photo_views_sampler_alone() {
    use lightcraft_engine::pipeline::curve_input::CurveInput;
    let (mut app, work, ctx) = fixture();
    let native_job = |app: &mut crate::LightcraftApp| {
        let mut job = app.session.render_job(PhotoId(1), 8, 8, false, true).unwrap();
        job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(lightcraft_engine::media::DecodedSource::new(
            Arc::new(lightcraft_raster::Rgb32f::new(8, 8)),
            Some(Default::default()),
        )));
        job.level = lightcraft_engine::SourceLevel::Full;
        job.info = lightcraft_pipeline::SourceInfo { native_long: Some(8), ..Default::default() };
        job.key = lightcraft_preview::next_tick();
        job
    };
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Percent(200.0));
    let job = native_job(&mut app);
    app.renderer.request(Slot::Main, job, 100);
    let (_, job) = take_job(&work);
    finish(&mut app, &work, &ctx, Slot::Main, job.run());
    assert!(app.renderer.textures[&Slot::Main].full_res);
    let main_id = app.renderer.textures[&Slot::Main].tex.id();
    let main_key = app.renderer.textures[&Slot::Main].key;
    ctx.tex_manager().write().take_delta().clear();

    let job = native_job(&mut app).with_curve_input(CurveInput::Master);
    let key = job.key;
    app.renderer.request(Slot::CurveHistogram, job, 90);
    let (_, job) = take_job(&work);
    finish(&mut app, &work, &ctx, Slot::CurveHistogram, job.run());

    assert_eq!(app.renderer.curve_histogram.as_ref().map(|h| h.1), Some(key), "the diagnostic keeps its result");
    assert!(!app.renderer.textures.contains_key(&Slot::CurveHistogram), "a histogram-only slot shows no texture");
    let main = &app.renderer.textures[&Slot::Main];
    assert_eq!((main.key, main.full_res), (main_key, true), "the photo view is untouched");
    let delta = ctx.tex_manager().write().take_delta();
    assert!(!delta.set.contains_key(&main_id), "the photo view's texture and sampler were not rewritten");
    assert_eq!(app.renderer.cpu_textures()[&main_id].magnification, egui::TextureFilter::Nearest);
}

/// A small original can fill its Thumb cache entry without reduction, but a scaled grid or
/// filmstrip still needs smooth magnification. Check texture creation and same-slot updates,
/// including the CPU mirrors used by the software painter.
#[test]
fn thumbnail_slots_stay_linear_for_native_small_originals() {
    for slot in [Slot::Thumb(PhotoId(1)), Slot::ThumbQuick(PhotoId(1)), Slot::Preview, Slot::Variant(1), Slot::Import(0), Slot::SlidePreview] {
        let (mut app, work, ctx) = fixture();
        for _ in 0..2 {
            let mut job = app.session.render_job(PhotoId(1), 512, 512, false, true).unwrap();
            job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(lightcraft_engine::media::DecodedSource::new(
                Arc::new(lightcraft_raster::Rgb32f::new(512, 512)),
                Some(Default::default()),
            )));
            job.level = lightcraft_engine::SourceLevel::Thumb;
            job.info = lightcraft_pipeline::SourceInfo { native_long: Some(512), ..Default::default() };
            job.key = lightcraft_preview::next_tick();
            app.renderer.request(slot, job, 100);
            let (_, job) = take_job(&work);
            finish(&mut app, &work, &ctx, slot, job.run());
            let t = &app.renderer.textures[&slot];
            assert!(t.full_res, "the 512px original really is native in {slot:?}");
            let mut delta = ctx.tex_manager().write().take_delta();
            let options = delta.set.get(&t.tex.id()).and_then(|updates| updates.last()).unwrap().options;
            delta.clear();
            assert_eq!(options, egui::TextureOptions::LINEAR, "GPU thumbnail {slot:?}");
            let cpu = app.renderer.cpu_textures();
            assert_eq!(cpu[&t.tex.id()].magnification, egui::TextureFilter::Linear, "CPU thumbnail {slot:?}");
            assert_eq!(cpu[&t.tex.id()].minification, egui::TextureFilter::Linear);
        }
    }
}

#[test]
fn native_small_main_stays_linear_in_fit() {
    let (mut app, work, ctx) = fixture();
    let mut job = app.session.render_job(PhotoId(1), 512, 512, false, true).unwrap();
    job.source = lightcraft_engine::media::SourceRef::Loaded(Box::new(lightcraft_engine::media::DecodedSource::new(
        Arc::new(lightcraft_raster::Rgb32f::new(512, 512)),
        Some(Default::default()),
    )));
    job.level = lightcraft_engine::SourceLevel::Full;
    job.info = lightcraft_pipeline::SourceInfo { native_long: Some(512), ..Default::default() };
    app.renderer.request(Slot::Main, job, 100);
    let (_, job) = take_job(&work);
    finish(&mut app, &work, &ctx, Slot::Main, job.run());
    let t = &app.renderer.textures[&Slot::Main];
    assert!(t.full_res);
    let mut delta = ctx.tex_manager().write().take_delta();
    let options = delta.set[&t.tex.id()].last().unwrap().options;
    delta.clear();
    assert_eq!(options, egui::TextureOptions::LINEAR, "native small Main in Fit");
    let id = t.tex.id();
    let key = t.key;
    let pixels = t.cpu_image().unwrap();
    assert_eq!(app.renderer.cpu_textures()[&id].magnification, egui::TextureFilter::Linear);
    // No render finishes during these switches: exercise the retained SizeHold texture.
    for (zoom, filter, changed) in [
        (crate::state::Zoom::Percent(200.0), egui::TextureFilter::Nearest, true),
        (crate::state::Zoom::Percent(400.0), egui::TextureFilter::Nearest, false),
        (crate::state::Zoom::Fit, egui::TextureFilter::Linear, true),
        (crate::state::Zoom::Fill, egui::TextureFilter::Linear, false),
        (crate::state::Zoom::Percent(100.0), egui::TextureFilter::Linear, false),
        (crate::state::Zoom::Percent(200.0), egui::TextureFilter::Nearest, true),
        (crate::state::Zoom::Percent(50.0), egui::TextureFilter::Linear, true),
    ] {
        app.renderer.set_texture_zoom(Slot::Main, zoom);
        let t = &app.renderer.textures[&Slot::Main];
        assert_eq!(t.tex.id(), id);
        assert_eq!(t.tex.size(), [512, 512]);
        assert_eq!(t.key, key);
        assert!(Arc::ptr_eq(&t.cpu_image().unwrap(), &pixels));
        let mut delta = ctx.tex_manager().write().take_delta();
        if changed {
            let updates = &delta.set[&id];
            assert_eq!(updates.len(), 1);
            let update = &updates[0];
            assert_eq!(update.pos, Some([0, 0]));
            assert_eq!(update.image.size(), [1, 1], "never re-upload the whole texture");
            assert_eq!(update.options.magnification, filter);
            assert_eq!(update.options.minification, egui::TextureFilter::Linear);
            let egui::ImageData::Color(image) = &update.image;
            assert_eq!(image.pixels, vec![pixels.pixels[0]], "rewrite the same texel");
        } else {
            assert!(delta.set.is_empty(), "unchanged filtering must not upload anything");
        }
        delta.clear();
        let cpu = app.renderer.cpu_textures();
        assert!(app.renderer.main_for_fit(PhotoId(1), [256.0, 256.0]).is_some(), "minifying Main is safe in either zoom mode");
        assert_eq!(app.renderer.main_for_fit(PhotoId(1), [768.0, 768.0]).is_some(), filter == egui::TextureFilter::Linear);
        assert!(app.renderer.main_for_fit(PhotoId(2), [256.0, 256.0]).is_none());
        assert_eq!(cpu[&id].magnification, filter);
        assert_eq!(cpu[&id].minification, egui::TextureFilter::Linear);
    }
    // The normal GPU path does not retain the full CPU image.
    app.renderer.textures.get_mut(&Slot::Main).unwrap().pixels = None;
    app.renderer.set_texture_zoom(Slot::Main, crate::state::Zoom::Percent(200.0));
    let mut delta = ctx.tex_manager().write().take_delta();
    assert_eq!(delta.set[&id].last().unwrap().options.magnification, egui::TextureFilter::Nearest);
    delta.clear();
}

/// A cell that failed only because its original is online only is asked again after a build of previews (which fills
/// the thumbnail cache without touching the catalog); a cell that failed for another reason is not.
#[test]
fn only_an_online_only_failure_is_asked_again() {
    let mut r = Renderer::default();
    let (cloud, broken) = (Slot::Thumb(PhotoId(1)), Slot::Thumb(PhotoId(2)));
    r.failed.insert(cloud, (7, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, PhotoId(1)));
    r.failed.insert(broken, (8, "bad header".into(), r.catalog_rev, PhotoId(2)));
    r.quick_tried.insert(cloud, 7);
    assert!(!r.request_needed(cloud, 7, 5));
    r.retry_online_only(None);
    assert!(r.request_needed(cloud, 7, 5), "asked again");
    assert!(!r.quick_tried.contains_key(&cloud));
    assert!(!r.request_needed(broken, 8, 5), "a real failure stays");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_visibility_deferred_build_refreshes_thumbnails_and_reports_completion_or_failures() {
    use crate::{headless::test_wait, tests_fixtures::SyntheticLibrary};
    use lightcraft_engine::prep::{Mode, STEPS_BEFORE_BUILD};
    use serde_json::json;
    use std::sync::{Mutex, atomic::Ordering, mpsc};
    use std::time::{Duration, Instant};

    let photos = SyntheticLibrary::with_photos("deferred-build-results", 4);
    let timeout = test_wait(Duration::from_secs(10));
    for (single_photo, decode_fails, build_error) in
        [(false, false, None), (false, true, None), (false, true, Some("preview worker unavailable")), (true, false, None)]
    {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(dir.path(), false).unwrap();
        session.execute("library.import", &json!({"paths": photos.paths()})).unwrap();
        session.execute("denoise.pump", &json!({"pace": "pause"})).unwrap();
        let ids = session.visible().to_vec();
        let id = ids[0];
        if single_photo {
            session.execute("photo.rate", &json!({"ids": [id.0], "rating": 1})).unwrap();
            session.execute("prefs.setBackgroundPrep", &json!({"library": true, "settings": {"library": {"scope": "marked"}}})).unwrap();
        }

        let (entered, decoding) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let load = session.media.file_loader.take().unwrap();
        session.media.reduced_loader = None;
        session.media.file_loader = Some(Arc::new(move |path, edge, raw| {
            let _ = entered.send(());
            // Dropping the sender also unblocks the worker if an assertion fails.
            let _ = gate.lock().unwrap().recv();
            if decode_fails { Err("unreadable photo".into()) } else { load(path, edge, raw) }
        }));

        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        for &at in &ids[..STEPS_BEFORE_BUILD] {
            app.session.prep_tick(Mode::Library, Some(at), false);
        }
        let build = app.session.preview_build.clone().expect("automatic preview preparation started");
        decoding.recv_timeout(timeout).expect("an admitted photo began decoding");
        app.session.defer_prep(Mode::Library);
        assert!(build.deferred_for_visibility());
        if let Some(error) = build_error {
            *build.error.lock().unwrap() = Some(error.into());
        }

        let cloud = lightcraft_engine::media::ONLINE_ONLY;
        app.renderer.failed.insert(Slot::Thumb(id), (7, cloud.into(), app.renderer.catalog_rev, id));
        let ctx = egui::Context::default();
        app.tick_preview_builds(&ctx);
        assert_eq!(app.renderer.thumb_failure(id), Some(cloud), "the build is still draining");

        drop(release);
        let start = Instant::now();
        while !build.finished.load(Ordering::Acquire) {
            assert!(start.elapsed() < timeout, "the deferred build did not drain");
            std::thread::sleep(Duration::from_millis(2));
        }
        let done = build.done.load(Ordering::Relaxed);
        if single_photo {
            assert_eq!((done, build.total), (1, 1), "the last photo finished while hidden");
        } else {
            assert!((1..build.total).contains(&done), "hiding interrupted the build after some work");
        }
        app.tick_preview_builds(&ctx);
        assert!(app.renderer.thumb_failure(id).is_none(), "the cell can check the thumbnail cache again");
        let toast = app.ui.toast.take().map(|t| t.0);
        if decode_fails {
            let toast = toast.expect("the failures were reported");
            let failed = build.failed.load(Ordering::Relaxed);
            assert!(failed > 0);
            if let Some(error) = build_error {
                assert!(toast.contains(&format!("{error} · {failed} couldn't be rendered")), "{toast}");
                assert!(!toast.contains("Previews ready"), "{toast}");
            } else {
                let plural = crate::i18n::plural_s(failed);
                assert_eq!(toast, format!("Couldn't render previews for {failed} photo{plural}"));
            }
        } else if single_photo {
            assert_eq!(toast.as_deref(), Some("Previews ready for 1 photo"));
        } else {
            assert!(toast.is_none(), "the interrupted build has no success toast");
        }
        let retried_at = app.renderer.online_only_retried_at;
        app.tick_preview_builds(&ctx);
        assert_eq!(app.renderer.online_only_retried_at, retried_at, "the thumbnail retry runs once");
        assert!(app.ui.toast.is_none(), "the same result is only reported once");
    }
}

/// Opening a photo downloads it, so only that photo's online-only cell is asked again, not every other one's.
#[test]
fn opening_a_photo_asks_again_for_its_own_online_only_cell_only() {
    let mut r = Renderer::default();
    let (opened, other) = (Slot::Thumb(PhotoId(1)), Slot::Thumb(PhotoId(2)));
    for (slot, id) in [(opened, 1), (other, 2)] {
        r.failed.insert(slot, (7, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, PhotoId(id)));
    }
    r.retry_online_only(Some(PhotoId(1)));
    assert!(r.request_needed(opened, 7, 5), "asked again");
    assert!(!r.request_needed(other, 7, 5), "another photo's cell stays");
}

/// A quick thumbnail's online-only answer still in flight when its photo opens (and downloads it) is stale, even
/// though no failure was remembered yet to retry; another photo's answer is not.
#[test]
fn a_late_online_only_answer_before_the_photo_opened_is_stale() {
    let mut r = Renderer::default();
    let asked = lightcraft_preview::next_tick();
    r.retry_online_only(Some(PhotoId(1)));
    assert!(r.online_only_is_stale(PhotoId(1), asked), "asked before the photo opened");
    assert!(!r.online_only_is_stale(PhotoId(2), asked), "another photo's request is unaffected");
    assert!(!r.online_only_is_stale(PhotoId(1), lightcraft_preview::next_tick()), "asked after it opened");
}

/// A current online-only answer of the quick thumbnail shows the cloud even when the regular thumbnail's older
/// error is still remembered.
#[test]
fn the_online_only_answer_wins_over_an_older_thumbnail_error() {
    let mut r = Renderer::default();
    let id = PhotoId(1);
    r.failed.insert(Slot::Thumb(id), (6, "bad header".into(), r.catalog_rev, id));
    r.failed.insert(Slot::ThumbQuick(id), (7, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, id));
    assert_eq!(r.thumb_failure(id), Some(lightcraft_engine::media::ONLINE_ONLY));
}

/// An unedited raw is asked only for its quick thumbnail, so that is where "online only" is remembered: the cell still
/// shows its cloud, and a quick thumbnail's other failure, with nothing else on its way, is the cell's failure.
#[test]
fn a_cell_shows_the_online_only_answer_of_its_quick_thumbnail() {
    let mut r = Renderer::default();
    let (cloud, broken) = (PhotoId(1), PhotoId(2));
    r.failed.insert(Slot::ThumbQuick(cloud), (7, lightcraft_engine::media::ONLINE_ONLY.into(), r.catalog_rev, cloud));
    r.failed.insert(Slot::ThumbQuick(broken), (8, "no quick preview".into(), r.catalog_rev, broken));
    assert_eq!(r.thumb_failure(cloud), Some(lightcraft_engine::media::ONLINE_ONLY));
    assert_eq!(r.thumb_failure(broken), Some("no quick preview"));
}

/// A regular thumbnail error that arrives after the quick thumbnail's online-only answer is the newer one (the
/// original became local, then the render failed): the cell shows it, not the cloud.
#[test]
fn a_thumbnail_error_after_an_online_only_quick_answer_replaces_it() {
    let (mut app, work, ctx) = fixture();
    let id = PhotoId(1);
    request(&mut app);
    let (slot, job) = take_job(&work);
    let catalog_rev = app.renderer.catalog_rev;
    app.renderer.failed.insert(Slot::ThumbQuick(id), (7, lightcraft_engine::media::ONLINE_ONLY.into(), catalog_rev, id));
    assert_eq!(app.renderer.thumb_failure(id), Some(lightcraft_engine::media::ONLINE_ONLY));
    let mut result = job.run();
    result.rendered = Err("bad header".into());
    finish(&mut app, &work, &ctx, slot, result);
    assert_eq!(app.renderer.thumb_failure(id), Some("bad header"));
}

/// A profile imported again keeps the photo's `Arc` (only the session's profiles change), which is how a thumbnail
/// record knows its photo: a profile whose content changed makes the records of the photos that use it stale, so the
/// grid and filmstrip ask for their thumbnails again, while one imported again unchanged, or another profile
/// changing, keeps them (and their cached pictures).
#[test]
fn a_profile_reimported_with_other_content_refreshes_its_photos_thumbnails() {
    use lightcraft_pipeline::imported::{ImportedProfiles, Registration};
    let look = |contrast: f64| {
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.light.contrast = contrast;
        Registration { look: Some(lightcraft_pipeline::profiles::Look::new(&d, true)), ..Default::default() }
    };
    let mut catalog = Catalog::default();
    let mut p = (*photo()).clone();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lut:thumb-refresh".into();
    p.develop = Arc::new(d);
    catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ph = catalog.photo(PhotoId(1)).unwrap().clone();
    let mut profiles = ImportedProfiles::default();
    profiles.set("lut:thumb-refresh", look(20.0));
    profiles.set("lut:thumb-other", look(10.0));
    let mut r = Renderer::default();
    r.follow_profiles(&profiles, &HashMap::new());
    let remember = |r: &mut Renderer| {
        r.remember_thumb(&ph, 384, 77, false, 10);
        r.pending.insert(Slot::Thumb(PhotoId(1)), (77, 10));
    };
    remember(&mut r);
    assert!(r.thumb_current(&ph, 384, 10));
    // imported again unchanged (a new registration, the same content): still current
    let mut again = profiles.clone();
    again.set("lut:thumb-refresh", look(20.0));
    r.follow_profiles(&again, &HashMap::new());
    assert!(r.thumb_current(&ph, 384, 10), "an unchanged import keeps the thumbnail");
    // another profile's content changed: still current
    again.set("lut:thumb-other", look(-30.0));
    r.follow_profiles(&again, &HashMap::new());
    assert!(r.thumb_current(&ph, 384, 10), "another profile's change keeps it");
    // this photo's profile changed: asked for again
    again.set("lut:thumb-refresh", look(60.0));
    r.follow_profiles(&again, &HashMap::new());
    assert!(!r.thumb_current(&ph, 384, 10), "the photo's profile changed: its thumbnail is stale");
    // and once asked for again, it is current until the next change
    remember(&mut r);
    r.follow_profiles(&again, &HashMap::new());
    assert!(r.thumb_current(&ph, 384, 10));
    // deleted: stale too
    again.remove("lut:thumb-refresh");
    r.follow_profiles(&again, &HashMap::new());
    assert!(!r.thumb_current(&ph, 384, 10), "the photo's profile was deleted");
}

/// A camera profile whose file was missing when the library opened renders its photos without it; once its file is
/// restored and imported again it is loaded, and the photos that use it render otherwise: their thumbnail records are
/// stale. Loaded again from the same bytes, they stay; loaded from other bytes, they go too.
#[test]
fn a_camera_profile_loaded_since_refreshes_its_photos_thumbnails() {
    use lightcraft_engine::media::{DcpProfile, LoadedCameraProfile};
    let loaded = |fingerprint: u64| LoadedCameraProfile {
        profile: Arc::new(DcpProfile { name: String::new(), camera_model: String::new(), color: Default::default(), default_black_render: 0 }),
        fingerprint,
    };
    let mut catalog = Catalog::default();
    let mut p = (*photo()).clone();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "dcp:thumb-restored".into();
    p.develop = Arc::new(d);
    catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ph = catalog.photo(PhotoId(1)).unwrap().clone();
    let profiles = lightcraft_pipeline::imported::ImportedProfiles::default();
    let mut cameras = HashMap::new();
    let mut r = Renderer::default();
    r.follow_profiles(&profiles, &cameras);
    let remember = |r: &mut Renderer| {
        r.remember_thumb(&ph, 384, 77, false, 10);
        r.pending.insert(Slot::Thumb(PhotoId(1)), (77, 10));
    };
    remember(&mut r);
    // another camera profile loaded: still current
    cameras.insert("dcp:thumb-other".to_string(), loaded(3));
    r.follow_profiles(&profiles, &cameras);
    assert!(r.thumb_current(&ph, 384, 10), "another camera profile's change keeps it");
    // the photo's camera profile loaded (its file restored): asked for again
    cameras.insert("dcp:thumb-restored".to_string(), loaded(5));
    r.follow_profiles(&profiles, &cameras);
    assert!(!r.thumb_current(&ph, 384, 10), "the photo's camera profile was loaded: its thumbnail is stale");
    remember(&mut r);
    cameras.insert("dcp:thumb-restored".to_string(), loaded(5));
    r.follow_profiles(&profiles, &cameras);
    assert!(r.thumb_current(&ph, 384, 10), "loaded again from the same bytes keeps the thumbnail");
    cameras.insert("dcp:thumb-restored".to_string(), loaded(7));
    r.follow_profiles(&profiles, &cameras);
    assert!(!r.thumb_current(&ph, 384, 10), "loaded from other bytes: its thumbnail is stale");
}

/// A thumbnail that failed (a passing read error) under a profile's old content is asked for again once the profile is
/// imported again with other content: its failure goes with its record, so Compare and Survey, which skip a thumbnail
/// that failed as is, ask again too (issue #5772). Imported again unchanged, the failure stands. Before, only the
/// record went and Compare kept the old failure.
#[test]
fn a_profile_reimported_with_other_content_drops_its_photos_thumbnail_failures() {
    use lightcraft_pipeline::imported::{ImportedProfiles, Registration};
    let look = |contrast: f64| {
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.light.contrast = contrast;
        Registration { look: Some(lightcraft_pipeline::profiles::Look::new(&d, true)), ..Default::default() }
    };
    let mut catalog = Catalog::default();
    let mut p = (*photo()).clone();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lut:thumb-failed".into();
    p.develop = Arc::new(d);
    catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ph = catalog.photo(PhotoId(1)).unwrap().clone();
    let mut profiles = ImportedProfiles::default();
    profiles.set("lut:thumb-failed", look(20.0));
    let mut r = Renderer::default();
    r.follow_profiles(&profiles, &HashMap::new());
    r.remember_thumb(&ph, 256, 77, false, 10);
    r.note_thumb_failure(Slot::Thumb(PhotoId(1)), 77, "read error");
    r.failed.insert(Slot::Thumb(PhotoId(1)), (77, "read error".into(), r.catalog_rev, PhotoId(1)));
    // (left by a stand-in whose failure the thumbnail's replaced)
    r.quick_tried.insert(Slot::ThumbQuick(PhotoId(1)), 77);
    assert!(r.thumb_failed_as_is(&ph, 256));
    let mut again = profiles.clone();
    again.set("lut:thumb-failed", look(20.0));
    r.follow_profiles(&again, &HashMap::new());
    assert!(r.thumb_failed_as_is(&ph, 256), "an unchanged import keeps the failure");
    again.set("lut:thumb-failed", look(60.0));
    r.follow_profiles(&again, &HashMap::new());
    assert!(!r.thumb_failed_as_is(&ph, 256), "the photo's profile changed: its thumbnail is asked for again");
    assert!(!r.failed.contains_key(&Slot::Thumb(PhotoId(1))));
    assert!(!r.quick_asked(Slot::ThumbQuick(PhotoId(1))), "its stand-in can be asked for again");
}

/// A profile imported again with only its camera restriction changed renders otherwise for the photos it now fits or
/// no longer fits: their thumbnail records are stale, as their render keys changed; imported again unchanged, they
/// stay. (Before, the catalogues compared equal, so the grid kept the old thumbnails under the old keys.)
#[test]
fn a_profile_reimported_with_only_another_camera_refreshes_its_photos_thumbnails() {
    use lightcraft_pipeline::imported::{ImportedProfiles, Registration};
    let made_for = |camera: &str| Registration {
        look: Some(lightcraft_pipeline::profiles::Look::new(&lightcraft_develop::DevelopSettings::default(), true)),
        camera: Some(camera.to_string()),
        ..Default::default()
    };
    let mut catalog = Catalog::default();
    let mut p = (*photo()).clone();
    p.meta.camera = "Synthetic S1".into();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lut:thumb-recamera".into();
    p.develop = Arc::new(d);
    catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ph = catalog.photo(PhotoId(1)).unwrap().clone();
    let mut profiles = ImportedProfiles::default();
    profiles.set("lut:thumb-recamera", made_for("Synthetic X2"));
    let mut r = Renderer::default();
    r.follow_profiles(&profiles, &HashMap::new());
    let remember = |r: &mut Renderer| {
        r.remember_thumb(&ph, 384, 77, false, 10);
        r.pending.insert(Slot::Thumb(PhotoId(1)), (77, 10));
    };
    remember(&mut r);
    let mut again = profiles.clone();
    again.set("lut:thumb-recamera", made_for("Synthetic X2"));
    r.follow_profiles(&again, &HashMap::new());
    assert!(r.thumb_current(&ph, 384, 10), "an unchanged import keeps the thumbnail");
    // now made for this photo's camera: it renders with it from here on
    again.set("lut:thumb-recamera", made_for("Synthetic S1"));
    r.follow_profiles(&again, &HashMap::new());
    assert!(!r.thumb_current(&ph, 384, 10), "the profile now fits this photo: its thumbnail is stale");
    remember(&mut r);
    // and back to another camera: it renders without it again
    again.set("lut:thumb-recamera", made_for("Synthetic X2"));
    r.follow_profiles(&again, &HashMap::new());
    assert!(!r.thumb_current(&ph, 384, 10), "the profile no longer fits this photo");
}

/// The grid (and filmstrip, which asks the same way) after a profile is imported again: unchanged, the thumbnail it
/// shows stays and no job is built; with other content, it is asked for again under a new key.
#[test]
fn the_grid_asks_again_only_when_its_photos_profile_content_changes() {
    use lightcraft_pipeline::imported::Registration;
    let look = |contrast: f64| {
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.light.contrast = contrast;
        Registration { look: Some(lightcraft_pipeline::profiles::Look::new(&d, true)), ..Default::default() }
    };
    let mut s = Session::new();
    s.media.imported_profiles.set("lut:grid-refresh", look(20.0));
    let mut p = (*photo()).clone();
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lut:grid-refresh".into();
    p.develop = Arc::new(d);
    let (mut app, work, ctx) = fixture_with(s, p);
    request(&mut app);
    let (slot, job) = take_job(&work);
    let first = job.key;
    finish(&mut app, &work, &ctx, slot, job.run());
    request(&mut app);
    assert_eq!(app.renderer.thumb_jobs_built, 1);
    // imported again, the same content
    app.session.media.imported_profiles.set("lut:grid-refresh", look(20.0));
    app.renderer.poll(&ctx, &mut app.session);
    for _ in 0..10 {
        request(&mut app);
    }
    assert_eq!(app.renderer.thumb_jobs_built, 1, "an unchanged import keeps the thumbnail");
    assert!(work.borrow().jobs.is_empty());
    // imported again with other content
    app.session.media.imported_profiles.set("lut:grid-refresh", look(60.0));
    app.renderer.poll(&ctx, &mut app.session);
    request(&mut app);
    assert_eq!(app.renderer.thumb_jobs_built, 2, "the changed profile's thumbnail is asked for again");
    let (_, job) = take_job(&work);
    assert_ne!(job.key, first, "under the new content's key");
}

/// Leaving Detail drops the loupe's stand-ins still queued (they would run before the grid's
/// thumbnails) and lets them be asked for again on return, but keeps what other views queued:
/// the second window's view and the grid's thumbnails (review of #7034).
#[test]
fn leaving_detail_drops_the_loupes_queued_stand_ins_and_asks_again_on_return() {
    let (mut app, _ctx) = raw_loupe(2);
    for (slot, priority) in [(Slot::Preview, 110), (Slot::QuickFull, 98)] {
        let job = quick(&mut app, 2, 64);
        app.renderer.request_quick(slot, job, priority);
        assert!(app.renderer.is_pending(slot) && app.renderer.quick_asked(slot), "{slot:?} waits");
    }
    let second = app.session.loupe_job(PhotoId(1), 64, 64, true).expect("the second window's view");
    app.renderer.request(Slot::Second, second, 95);
    let thumb = quick(&mut app, 1, 64);
    app.renderer.request_quick(Slot::ThumbQuick(PhotoId(1)), thumb, 30);
    crate::panels::detail::leave(&mut app);
    for slot in [Slot::Preview, Slot::QuickFull] {
        assert!(!app.renderer.is_pending(slot), "{slot:?}'s queued stand-in is dropped outside Detail");
        assert!(!app.renderer.quick_asked(slot), "and no longer counts as asked for");
    }
    assert!(app.renderer.is_pending(Slot::Second), "the second window keeps its queued view");
    assert!(app.renderer.is_pending(Slot::ThumbQuick(PhotoId(1))), "the grid keeps its queued thumbnail");
    // back in Detail, the loupe asks for its stand-in again and gets it
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(app.renderer.is_pending(Slot::Preview), "the stand-in is asked for again on return");
}

/// A stand-in the loupe already has stays when Detail is left, so going back shows it at once with
/// nothing asked for again (review of #7034).
#[test]
fn leaving_detail_keeps_the_loupes_finished_stand_in() {
    let (mut app, ctx) = raw_loupe(2);
    let job = quick(&mut app, 2, 64);
    let key = job.key;
    app.renderer.request_quick(Slot::Preview, job, 110);
    while app.renderer.pool.run_inline(1) > 0 {}
    app.renderer.poll(&ctx, &mut app.session);
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.key), Some(key), "the stand-in is made");
    crate::panels::detail::leave(&mut app);
    assert_eq!(app.renderer.textures.get(&Slot::Preview).map(|t| t.key), Some(key), "its picture stays outside Detail");
    let job = quick(&mut app, 2, 64);
    app.renderer.request_quick(Slot::Preview, job, 110);
    assert!(!app.renderer.is_pending(Slot::Preview), "and it is not made again on return");
}

// Given a look-ahead plan that did not settle (its passes queued stand-ins and thumbnails, then left
// no plan behind), when another view is shown, then that work still leaves the queue; and a plan
// that did settle is met again on return, so what was dropped is asked for again (review of #7034)
#[test]
fn leaving_the_loupe_after_a_plan_that_did_not_settle_drops_its_queued_look_ahead() {
    let (mut app, _ctx) = raw_loupe(9);
    let stand_ins = |r: &Renderer| r.pending.keys().filter(|s| matches!(s, Slot::QuickAhead(_))).count();
    let thumbnails = |r: &Renderer| r.ahead_thumbnail_slots().iter().filter(|s| r.pending.contains_key(s)).count();
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    app.look_ahead.unsettle();
    assert!(stand_ins(&app.renderer) > 0 && thumbnails(&app.renderer) > 0, "the passes queued stand-ins and thumbnails");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert_eq!((stand_ins(&app.renderer), thumbnails(&app.renderer), app.renderer.pool.queued()), (0, 0, 0), "nothing of it is left to run");
    // a settled plan: left, and made again on return
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    let asked = stand_ins(&app.renderer);
    assert!(asked > 0, "the look-ahead asks again");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert_eq!(stand_ins(&app.renderer), 0);
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, 384 << 20);
    assert_eq!(stand_ins(&app.renderer), asked, "back in Detail, the dropped stand-ins are asked for again");
}

// Given a neighbour whose stand-in failed and whose camera preview couldn't be read, when Detail is left
// and shown again, then no look-ahead work at all is asked for it (only queued or running work leaves the
// record), until its file changes: then it is (review of #7034)
#[test]
fn a_neighbour_stand_in_that_failed_is_not_made_again_on_return() {
    let (mut app, ctx) = raw_loupe(4);
    // (photo 3's camera preview can't be read, and its file isn't there to render)
    app.session.media.preview_loader = Some(Arc::new(|path: &str, _| {
        (path != "r3.cr3").then(|| lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    let tried = |r: &Renderer, key: u64| r.ahead_tried().into_iter().find(|&(_, k)| k == key).map(|(s, _)| s);
    let look = |app: &mut crate::LightcraftApp| crate::panels::detail::update_look_ahead(app, PhotoId(2), 64, true, ALL, 384 << 20);
    app.ui.view = crate::state::ViewMode::Detail;
    look(&mut app);
    let k3 = quick(&mut app, 3, 64).key;
    let slot = tried(&app.renderer, k3).expect("photo 3 is made ahead");
    while app.renderer.pool.run_inline(1) > 0 {
        app.renderer.poll(&ctx, &mut app.session);
    }
    assert!(!app.renderer.textures.contains_key(&slot) && !app.renderer.is_pending(slot), "photo 3's stand-in failed");
    assert!(app.renderer.textures.keys().any(|s| matches!(s, Slot::QuickAhead(_))), "the others were made");
    for _ in 0..2 {
        app.ui.view = crate::state::ViewMode::PhotoGrid;
        crate::panels::compare::prepare(&mut app);
        app.ui.view = crate::state::ViewMode::Detail;
        look(&mut app);
        assert_eq!(tried(&app.renderer, k3), Some(slot), "the failed attempt keeps its place");
        let asked = ahead_asked(&app);
        assert!(asked.is_empty(), "no look-ahead work is asked for again on return: {asked:?}");
    }
    // the file changed (Reload): its stand-in is another one, asked for
    let op = Op::SetContent {
        id: PhotoId(3),
        width: 6000,
        height: 4000,
        file_size: 7,
        content_hash: Some("changed".into()),
        preview_only: None,
        preview_checked: String::new(),
    };
    app.session.catalog.apply(op).unwrap();
    let changed = quick(&mut app, 3, 64).key;
    assert_ne!(changed, k3);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    app.ui.view = crate::state::ViewMode::Detail;
    look(&mut app);
    assert!(tried(&app.renderer, k3).is_none(), "the old attempt is let go");
    let slot = tried(&app.renderer, changed).expect("the changed file's stand-in is asked for");
    assert!(app.renderer.is_pending(slot));
    assert!(ahead_asked(&app).contains(&("thumbnail", 3)), "and so is its thumbnail, under its new key");
}

/// The look-ahead's jobs queued or running: what (a stand-in, a decode, a thumbnail) and for which photo.
fn ahead_asked(app: &crate::LightcraftApp) -> std::collections::BTreeSet<(&'static str, u64)> {
    let r = &app.renderer;
    r.pending
        .keys()
        .filter_map(|&s| match s {
            Slot::QuickAhead(_) => r.ahead.at(s).map(|a| ("stand-in", a.photo.0)),
            Slot::Prefetch(_) => r.ahead.at(s).map(|a| ("decode", a.photo.0)),
            Slot::Thumb(id) | Slot::ThumbQuick(id) => Some(("thumbnail", id.0)),
            _ => None,
        })
        .collect()
}

/// Run every queued job and collect its result.
fn run_all(app: &mut crate::LightcraftApp, ctx: &egui::Context) {
    while app.renderer.pool.run_inline(1) > 0 {
        app.renderer.poll(ctx, &mut app.session);
    }
    app.renderer.poll(ctx, &mut app.session);
}

/// Room for the look-ahead to prepare the photos ahead, not all of them with the render to fall back to.
const ROOMY: u64 = 384 << 20;

/// Another view is shown (Detail is left), then Detail again on photo `id`.
fn leave_and_return(app: &mut crate::LightcraftApp, id: u64) {
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(app);
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(app, PhotoId(id), 64, true, ALL, ROOMY);
}

// Each outcome of a look-ahead attempt (queued, done, failed, camera preview unreadable) against each
// way the plan is met again (leave and return, a step, a reload, an edit, a library switch): a return
// asks for exactly what did not finish; a step, a reload or an edit asks for what changed or is new to
// the plan, and for a camera preview that couldn't be read, as any view would (review of #7034)
#[test]
fn the_look_ahead_asks_again_only_for_what_did_not_finish_or_changed() {
    use std::collections::BTreeSet;
    let (mut app, ctx) = raw_loupe(9);
    // (photo 3's camera preview can't be read, and its file isn't there to render)
    app.session.media.preview_loader = Some(Arc::new(|path: &str, _| {
        (path != "r3.cr3").then(|| lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] })
    }));
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    let look = |app: &mut crate::LightcraftApp, id: u64| crate::panels::detail::update_look_ahead(app, PhotoId(id), 64, true, ALL, ROOMY);
    let photos = |asked: &BTreeSet<(&'static str, u64)>| asked.iter().map(|&(_, p)| p).collect::<BTreeSet<u64>>();
    let none = BTreeSet::new();
    app.ui.view = crate::state::ViewMode::Detail;
    // queued: the return asks for exactly what leaving dropped
    look(&mut app, 1);
    let first = ahead_asked(&app);
    assert!(first.contains(&("stand-in", 3)) && first.contains(&("thumbnail", 3)), "photo 3 is prepared ahead: {first:?}");
    assert_eq!(photos(&first), (2..=6).collect(), "the five photos ahead");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert_eq!(ahead_asked(&app), none, "leaving drops every queued job");
    assert_eq!(app.renderer.pool.queued(), 0);
    app.ui.view = crate::state::ViewMode::Detail;
    look(&mut app, 1);
    assert_eq!(ahead_asked(&app), first, "the return asks for exactly those again");
    // done (photos 2, 4, 5, 6), failed (photo 3's stand-in), unreadable (photo 3's thumbnail)
    run_all(&mut app, &ctx);
    look(&mut app, 1);
    assert_eq!(ahead_asked(&app), none, "nothing is left to ask for in Detail");
    for round in 0..2 {
        leave_and_return(&mut app, 1);
        assert_eq!(ahead_asked(&app), none, "round {round}: a return asks for nothing that finished");
    }
    // a step: the photos new to the plan (7 ahead, 1 behind) are asked for; photo 3, still in it, only
    // where the step makes its stand-in another job (one now allowed the render to fall back to), and
    // its thumbnail, whose camera preview a step reads again as any view does
    look(&mut app, 2);
    let step = ahead_asked(&app);
    let r = &app.renderer;
    let again: Vec<Slot> =
        r.ahead_tried().into_iter().map(|(s, _)| s).filter(|&s| r.is_pending(s) && r.ahead.at(s).is_some_and(|a| a.photo == PhotoId(3))).collect();
    assert!(again.iter().all(|s| r.ahead_fallback.contains(s)), "photo 3's failed stand-in is not asked again as it was");
    assert!(step.contains(&("thumbnail", 3)), "a step asks for the unreadable camera preview again: {step:?}");
    let new: BTreeSet<_> = step.iter().copied().filter(|&(_, p)| p != 3).collect();
    assert_eq!(photos(&new), [1, 7].into(), "{step:?}");
    leave_and_return(&mut app, 2);
    assert_eq!(ahead_asked(&app), step, "left while those were queued: the return asks for exactly them again");
    // photo 3's thumbnail ends (unreadable) while other work is still queued: a return asks for that
    // work, not for photo 3's camera preview again
    let three = |app: &crate::LightcraftApp| ahead_asked(app).contains(&("thumbnail", 3));
    let first = |s: &Slot, p: u32| Some(if matches!(s, Slot::Thumb(PhotoId(3)) | Slot::ThumbQuick(PhotoId(3))) { u32::MAX } else { p });
    let _ = app.renderer.pool.reprioritize(first);
    while three(&app) && app.renderer.pool.run_inline(1) > 0 {
        app.renderer.poll(&ctx, &mut app.session);
    }
    let rest = ahead_asked(&app);
    assert!(!rest.is_empty() && !three(&app), "{rest:?}");
    leave_and_return(&mut app, 2);
    assert_eq!(ahead_asked(&app), rest, "the return asks for what was still queued, and not for photo 3's camera preview");
    run_all(&mut app, &ctx);
    for round in 0..2 {
        leave_and_return(&mut app, 2);
        assert_eq!(ahead_asked(&app), none, "round {round}: photo 3's unreadable camera preview isn't read again on a return");
    }
    // a reload (the file changed): photo 3's key changes, so it alone is asked for again
    let op = Op::SetContent {
        id: PhotoId(3),
        width: 6000,
        height: 4000,
        file_size: 7,
        content_hash: Some("changed".into()),
        preview_only: None,
        preview_checked: String::new(),
    };
    app.session.catalog.apply(op).unwrap();
    look(&mut app, 2);
    let reload = ahead_asked(&app);
    assert_eq!(reload, [("stand-in", 3), ("thumbnail", 3)].into(), "the reloaded photo, and nothing else");
    run_all(&mut app, &ctx);
    leave_and_return(&mut app, 2);
    assert_eq!(ahead_asked(&app), none, "its new attempts finished: not asked again");
    // an edit: photo 3's key changes again; what it can be asked for now is asked, nothing else
    let mut edit = (*app.session.catalog.photo(PhotoId(3)).unwrap().develop).clone();
    edit.light.exposure += 1.0;
    app.session.catalog.apply(Op::SetDevelop { id: PhotoId(3), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    look(&mut app, 2);
    let edited = ahead_asked(&app);
    assert_eq!(photos(&edited), [3].into(), "the edited photo, and nothing else: {edited:?}");
    // a library switch (the renderer starts over): everything the plan wants is asked for again
    app.renderer.forget_all();
    look(&mut app, 2);
    let again = ahead_asked(&app);
    assert_eq!(photos(&again), [1, 3, 4, 5, 6, 7].into(), "{again:?}");
}

// Given a neighbour whose camera preview couldn't be read when Detail planned, when the renderer's
// own retry signal fires (its file found back, or a build of previews filled the online-only cache)
// and the loupe steps on, then the look-ahead asks for that thumbnail again and it arrives, as on
// main: the look-ahead keeps no failure record of its own past those signals (review of #7034)
#[test]
fn a_retry_signal_brings_back_a_neighbours_unreadable_camera_preview_on_the_next_step() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for signal in ["files found back", "online-only retry"] {
        let (mut app, ctx) = raw_loupe(9);
        let readable = Arc::new(AtomicBool::new(false));
        let here = Arc::new(AtomicBool::new(signal != "files found back"));
        let r = readable.clone();
        app.session.media.preview_loader = Some(Arc::new(move |path: &str, _| {
            (path != "r3.cr3" || r.load(Ordering::SeqCst)).then(|| lightcraft_raster::Rgba8 {
                width: 4,
                height: 4,
                data: vec![[200, 100, 50, 255]; 16],
            })
        }));
        let h = here.clone();
        app.session.media.availability.set_probe(Arc::new(move |p: &str| p != "r3.cr3" || h.load(Ordering::SeqCst)));
        app.session.sort.key = lightcraft_catalog::SortKey::FileName;
        app.session.sort.ascending = true;
        app.ui.view = crate::state::ViewMode::Detail;
        crate::panels::detail::update_look_ahead(&mut app, PhotoId(1), 64, true, ALL, ROOMY);
        assert!(ahead_asked(&app).contains(&("thumbnail", 3)), "{signal}: photo 3's thumbnail is asked for");
        run_all(&mut app, &ctx);
        assert!(app.renderer.thumb(PhotoId(3)).is_none(), "{signal}: its camera preview couldn't be read");
        readable.store(true, Ordering::SeqCst);
        if signal == "files found back" {
            let h = here.clone();
            h.store(true, Ordering::SeqCst);
            app.session.media.availability.set_probe(Arc::new(move |p: &str| p != "r3.cr3" || h.load(Ordering::SeqCst)));
            app.renderer.poll(&ctx, &mut app.session);
        } else {
            app.renderer.retry_online_only(None);
        }
        crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, ROOMY);
        assert!(ahead_asked(&app).contains(&("thumbnail", 3)), "{signal}: the step asks for it again: {:?}", ahead_asked(&app));
        run_all(&mut app, &ctx);
        assert!(app.renderer.thumb(PhotoId(3)).is_some(), "{signal}: and it arrives");
    }
}

// Given a neighbour's thumbnail running when Detail is left, whose camera preview turns out unreadable
// while another view is shown, then the return to Detail does not read it again: the job was let go,
// not dropped (it ran on and its result was used), so only a step asks for it again (review of #7034)
#[test]
fn a_thumbnail_running_when_detail_is_left_is_not_asked_again_on_return() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let Gated { mut app, ctx, gate, .. } = gated_loupe();
    // (photo 2's camera preview, read for its thumbnail, waits for the gate and can't be read; its
    // file can't be rendered either, so the thumbnail fails)
    let reads = Arc::new(AtomicUsize::new(0));
    let (g, n) = (gate.clone(), reads.clone());
    app.session.media.preview_loader = Some(Arc::new(move |path: &str, edge| {
        if path != "r2.cr3" {
            return Some(lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[200, 100, 50, 255]; 16] });
        }
        if edge >= 200 {
            n.fetch_add(1, Ordering::SeqCst);
            drop(g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        }
        None
    }));
    app.session.media.file_loader = Some(Arc::new(|_, _, _| Err("No such file or directory (os error 2)".into())));
    let prepare = Prepare::of(1, lightcraft_engine::prep::Scope::All);
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&crate::LightcraftApp) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(app) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let thumbs = [Slot::Thumb(PhotoId(2)), Slot::ThumbQuick(PhotoId(2))];
    let running = |a: &crate::LightcraftApp| thumbs.iter().any(|&s| a.renderer.is_pending(s) && !a.renderer.is_queued(s));
    let held = gate.lock().unwrap();
    app.ui.view = crate::state::ViewMode::Detail;
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, 384 << 20);
    assert!(ahead_asked(&app).contains(&("thumbnail", 2)), "photo 2's thumbnail is asked for ahead");
    wait(&mut app, &|a| reads.load(Ordering::SeqCst) >= 1 && running(a), "the thumbnail never started");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert!(running(&app), "a running thumbnail can't be stopped: it runs on");
    drop(held);
    wait(&mut app, &|a| !thumbs.iter().any(|&s| a.renderer.is_pending(s)), "the thumbnail never ended");
    assert!(app.renderer.thumb(PhotoId(2)).is_none(), "its camera preview couldn't be read");
    let read = reads.load(Ordering::SeqCst);
    app.ui.view = crate::state::ViewMode::Detail;
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, 384 << 20);
    assert!(!ahead_asked(&app).contains(&("thumbnail", 2)), "the return doesn't ask for it again: {:?}", ahead_asked(&app));
    assert!(!thumbs.iter().any(|&s| app.renderer.is_pending(s)), "nothing reads its camera preview again");
    wait(&mut app, &|a| !a.renderer.neighbours_pending(), "the look-ahead never settled");
    assert_eq!(reads.load(Ordering::SeqCst), read, "its camera preview isn't read again on the return");
}

// Given a neighbour's stand-in running when Detail is left, then its memory stays counted until its
// worker ends and nothing replaces it over that memory; its result, which arrives outside Detail, is
// thrown away, and the look-ahead asks for it again (review of #7034)
#[test]
fn a_stand_in_running_when_detail_is_left_keeps_its_memory_counted_until_it_ends() {
    use crate::panels::detail::{Prepare, update_look_ahead};
    use std::sync::atomic::Ordering;
    let Gated { mut app, ctx, gate, previews, .. } = gated_loupe();
    let one = {
        let photo = app.session.catalog.photo(PhotoId(2)).unwrap();
        let embedded = app.session.embedded_thumb_is_final(photo);
        lightcraft_engine::prep::NeighbourCost::of(photo, embedded, Some(64)).quick(!embedded)
    };
    let prepare = Prepare::of(1, lightcraft_engine::prep::Scope::All);
    let wait = |app: &mut crate::LightcraftApp, done: &dyn Fn(&crate::LightcraftApp) -> bool, what: &str| {
        let t0 = std::time::Instant::now();
        while !done(app) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.renderer.poll(&ctx, &mut app.session);
        }
    };
    let held = gate.lock().unwrap();
    app.ui.view = crate::state::ViewMode::Detail;
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, 384 << 20);
    assert!(ahead_asked(&app).contains(&("stand-in", 2)), "photo 2's stand-in is made ahead");
    let running =
        |a: &crate::LightcraftApp| a.renderer.ahead_tried().into_iter().find(|&(s, _)| a.renderer.is_pending(s) && !a.renderer.is_queued(s));
    wait(&mut app, &|a| previews.load(Ordering::SeqCst) >= 1 && running(a).is_some(), "the stand-in never started");
    let (slot, _) = running(&app).expect("photo 2's stand-in is running");
    let request = app.renderer.request_id(slot).expect("its request");
    assert!(app.renderer.ahead.held_for(request) >= one, "the plan counts its memory");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::panels::compare::prepare(&mut app);
    assert!(!ahead_asked(&app).contains(&("stand-in", 2)), "the running stand-in is no longer the look-ahead's");
    assert!(app.renderer.ahead.held_for(request) >= one, "its memory stays counted while it runs");
    assert!(app.renderer.ahead_orphaned() >= one);
    app.ui.view = crate::state::ViewMode::Detail;
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, one + one / 2);
    assert!(!ahead_asked(&app).contains(&("stand-in", 2)), "no second stand-in over the memory still held");
    drop(held);
    wait(&mut app, &|a| a.renderer.ahead.held_for(request) == 0, "the stand-in never finished");
    assert!(!app.renderer.textures.contains_key(&slot), "its result, no longer wanted, is thrown away");
    update_look_ahead(&mut app, PhotoId(1), 64, true, prepare, one + one / 2);
    let again = ahead_asked(&app).contains(&("stand-in", 2)) || app.renderer.textures.keys().any(|s| matches!(s, Slot::QuickAhead(_)));
    assert!(again, "then it is asked for again");
}

// Given a look-ahead plan that did not settle (its passes queued work, then left no plan behind), when
// Detail shows no photo, then that work leaves the queue too, whatever the last plan did (review of #7034)
#[test]
fn detail_with_no_photo_drops_the_work_of_a_plan_that_did_not_settle() {
    let (mut app, _ctx) = raw_loupe(9);
    app.session.sort.key = lightcraft_catalog::SortKey::FileName;
    app.session.sort.ascending = true;
    app.ui.view = crate::state::ViewMode::Detail;
    crate::panels::detail::update_look_ahead(&mut app, PhotoId(2), 64, true, ALL, ROOMY);
    app.look_ahead.unsettle();
    assert!(!ahead_asked(&app).is_empty(), "the passes queued work");
    crate::panels::detail::clear_look_ahead(&mut app);
    assert_eq!(ahead_asked(&app), Default::default(), "none of it is left");
    assert_eq!(app.renderer.pool.queued(), 0);
}
