//! Import previews must cover the tile when possible, retaining camera JPEGs as a safe fallback.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::Session;
use crate::import::ImportCandidate;
use crate::media::QuickSource;

#[test]
fn camera_creator_cancellation_drops_only_the_unfinished_promotion() {
    use super::{ImportJob, PhotoId, Prepared, PreparedItem, ProbeInfo};
    let mut s = Session::new();
    let mut job = ImportJob::new(&mut s, Default::default()).unwrap();
    let (ready, pending) = (PhotoId(1), PhotoId(2));
    let mut batch = Prepared { scanned: 2, ..Default::default() };
    batch.items.push(job.promote_browsed("credited.jpg".into(), ready, None));
    batch.items.push(job.promote_browsed("pending.jpg".into(), pending, None));
    let checked = [(pending, ("pending.jpg".to_owned(), ProbeInfo::default()))].into_iter().collect();
    let stems = crate::sidecar::ImportStems::against(&Default::default(), std::iter::empty());
    let cancel = std::sync::atomic::AtomicBool::new(true);
    job.check_local_sidecars(&mut batch, &stems, checked, &cancel);
    assert!(batch.cut_short);
    assert!(matches!(batch.items.as_slice(),[PreparedItem::Promote(id, ..)] if *id==ready));
}

#[test]
fn camera_creator_cancellation_releases_only_duplicates_of_unfinished_promotions() {
    use super::{ImportJob, PhotoId, Prepared, PreparedItem, ProbeInfo};
    let mut s = Session::new();
    let mut job = ImportJob::new(&mut s, Default::default()).unwrap();
    let (ready, pending) = (PhotoId(1), PhotoId(2));
    let mut batch = Prepared { scanned: 4, ..Default::default() };
    for (name, id, hash) in
        [("ready.jpg", ready, "ready"), ("pending.jpg", pending, "later"), ("retry.jpg", PhotoId(3), "later"), ("known.jpg", PhotoId(4), "ready")]
    {
        batch.items.push(job.promote_browsed(name.into(), id, Some(hash.into())));
    }
    let checked = [(pending, ("pending.jpg".to_owned(), ProbeInfo::default()))].into_iter().collect();
    let stems = crate::sidecar::ImportStems::against(&Default::default(), std::iter::empty());
    job.check_local_sidecars(&mut batch, &stems, checked, &std::sync::atomic::AtomicBool::new(true));
    let duplicates: Vec<_> = batch
        .items
        .iter()
        .filter_map(|item| match item {
            PreparedItem::Duplicate { path, existing, .. } => Some((path.as_str(), *existing)),
            _ => None,
        })
        .collect();
    assert_eq!(duplicates, [("known.jpg", Some(ready))]);
    assert!(matches!(job.promote_browsed("retry.jpg".into(), PhotoId(3), Some("later".into())), PreparedItem::Promote(..)));
}

/// Synthetic raw, bounded decoder and camera JPEG, with reads counted independently of pixels.
fn fixture(preview_edge: Option<usize>, renderable: bool, preview_only: bool) -> (Session, ImportCandidate, Arc<AtomicUsize>) {
    let mut session = Session::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    session.media.file_loader = Some(Arc::new(move |_, edge, _| {
        count.fetch_add(1, Ordering::SeqCst);
        if !renderable {
            return Err("synthetic raw cannot be rendered".into());
        }
        let width = edge.min(1024);
        let height = width * 3 / 4;
        Ok((lightcraft_raster::Rgb32f { width, height, data: vec![[0.1, 0.2, 0.3]; width * height] }, Default::default()))
    }));
    session.media.preview_loader = Some(Arc::new(move |_, requested| {
        let width = preview_edge?.min(requested);
        Some(lightcraft_raster::Rgba8 { width, height: width * 3 / 4, data: vec![[30, 60, 90, 255]; width * (width * 3 / 4)] })
    }));
    let candidate = ImportCandidate {
        path: "synthetic-import.nef".into(),
        name: "synthetic-import.nef".into(),
        format: "NEF".into(),
        kind: lightcraft_catalog::MediaKind::Raw,
        width: 1024,
        height: 768,
        preview_only: preview_only.then(|| "unsupported synthetic raw variant".into()),
        ..Default::default()
    };
    (session, candidate, reads)
}

#[test]
/// A renderable raw fills the requested tile when its embedded JPEG is too small.
fn import_preview_renders_when_the_camera_jpeg_cannot_cover_the_tile() {
    let (mut session, candidate, reads) = fixture(Some(64), true, false);
    let mut job = session.candidate_thumb_job(&candidate, 768, 0).unwrap();
    job.request_id = 42;
    let key = job.key;
    let result = job.run();
    assert_eq!(result.quick, Some(QuickSource::Small));
    let image = result.rendered.unwrap().image;
    assert_eq!((image.width, image.height), (768, 576));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!((result.request_id, result.key), (42, key));
}

#[test]
/// A sufficient camera JPEG avoids decoding the raw, retaining the fast path.
fn import_preview_keeps_a_camera_jpeg_that_already_covers_the_tile() {
    let (mut session, candidate, reads) = fixture(Some(1024), true, false);
    let result = session.candidate_thumb_job(&candidate, 768, 0).unwrap().run();
    assert_eq!(result.quick, Some(QuickSource::Embedded));
    assert_eq!(result.rendered.unwrap().image.width, 768);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[test]
/// Preview-only raws never waste a render attempt behind their available camera JPEG.
fn import_preview_only_raw_uses_the_available_camera_jpeg_without_a_render() {
    let (mut session, candidate, reads) = fixture(Some(64), false, true);
    let result = session.candidate_thumb_job(&candidate, 768, 0).unwrap().run();
    assert_eq!(result.quick, Some(QuickSource::Embedded));
    assert_eq!(result.rendered.unwrap().image.width, 64);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[test]
/// A failed or absent render never discards the usable, if undersized, camera JPEG.
fn import_preview_retains_the_camera_jpeg_if_the_render_fails_or_is_absent() {
    for no_render in [false, true] {
        let (mut session, candidate, reads) = fixture(Some(64), false, false);
        let mut job = session.candidate_thumb_job(&candidate, 768, 0).unwrap();
        if no_render {
            job.small = None;
        }
        let result = job.run();
        assert_eq!(result.quick, Some(QuickSource::Embedded));
        assert_eq!(result.rendered.unwrap().image.width, 64);
        assert_eq!(reads.load(Ordering::SeqCst), usize::from(!no_render));
    }
}
