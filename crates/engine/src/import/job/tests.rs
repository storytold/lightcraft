//! Import previews must cover the tile when possible, retaining camera JPEGs as a safe fallback.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::{ImportClaim, Prepared, PreparedItem, ReadyFile};
use crate::Session;
use crate::import::{ImportCandidate, ImportJob, ImportMode, ImportOptions};
use crate::media::{ProbeInfo, QuickSource};

#[test]
fn one_cleanup_pass_reads_the_catalog_paths_once_for_all_its_copies() {
    let dir = std::env::temp_dir().join(format!("lc-import-cleanup-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let session = Session::new();
    let claims = session.import_claims.clone();
    let mut items = Vec::new();
    for n in 0..5 {
        let path = dir.join(format!("copy-{n}.jpg"));
        std::fs::write(&path, b"copy").unwrap();
        items.push(PreparedItem::Ready(Box::new(ReadyFile {
            path: path.to_string_lossy().into_owned(),
            stored: path.to_string_lossy().into_owned(),
            info: ProbeInfo::default(),
            sidecar: None,
            placed: None,
            copied: true,
            backup: None,
            created_backups: Vec::new(),
            restores: None,
        })));
    }
    let batch = Prepared { scanned: items.len(), items, claims: Some(ImportClaim::new(claims)), ..Default::default() };

    super::reset_catalog_path_scans();
    batch.discard_uncommitted(&session);

    assert_eq!(super::catalog_path_scans(), 1, "one cleanup pass must reuse one catalog path set");
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "all unclaimed copies are removed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn revalidation_reprepares_a_staged_file_whose_duplicate_disappeared() {
    let dir = std::env::temp_dir().join(format!("lc-import-stale-duplicate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let staging = dir.join("staging");
    let destination = dir.join("Originals");
    std::fs::create_dir_all(&staging).unwrap();
    let source = staging.join("STALE.JPG");
    let bytes = b"the staged download";
    std::fs::write(&source, bytes).unwrap();

    let mut session = Session::new().with_fs();
    session.media.file_probe = Some(Arc::new(|path: &str| {
        Ok(ProbeInfo {
            format: "JPG".into(),
            file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            content_hash: Some("same-content".into()),
            captured: Some("2026-01-02T03:04:05".into()),
            ..Default::default()
        })
    }));
    let existing_id = session.catalog.alloc_photo_id();
    let mut existing = lightcraft_catalog::Photo::new(
        existing_id,
        lightcraft_catalog::Source::File { path: dir.join("existing.jpg").to_string_lossy().into_owned() },
        "existing.jpg",
        "JPG",
        1,
        1,
        "now",
    );
    existing.content_hash = Some("same-content".into());
    session.commit("existing", lightcraft_catalog::Op::AddPhoto { photo: Box::new(existing) }).unwrap();

    let mut job = ImportJob::new(
        &mut session,
        ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(destination.to_string_lossy().into_owned()),
            organize: crate::import::Organize::Flat,
            ..Default::default()
        },
    )
    .unwrap();
    let mut batch = job.prepare_files(vec![source.to_string_lossy().into_owned()], &AtomicBool::new(false));
    assert!(matches!(batch.items.first(), Some(PreparedItem::Duplicate { existing: Some(id), .. }) if *id == existing_id));

    let remove = session.catalog.delete_photos_permanently_ops(&[existing_id]);
    session.commit("remove the stale duplicate", remove).unwrap();
    assert!(session.catalog.photo(existing_id).is_none());
    batch.revalidate_for_commit(&session);
    assert!(matches!(batch.items.first(), Some(PreparedItem::Ready(_))), "the staged download is prepared again: {:?}", batch.items);

    let report = crate::import::commit_prepared(&mut session, &job.opts, job.now(), batch).unwrap();
    assert_eq!(report.imported.len(), 1, "{report:?}");
    let imported = session.catalog.photo(lightcraft_catalog::PhotoId(report.imported[0])).unwrap();
    let lightcraft_catalog::Source::File { path } = &imported.source else { panic!("not a file") };
    let stored = std::path::Path::new(path);
    assert!(stored.starts_with(&destination), "{} is not in {destination:?}", stored.display());
    assert_eq!(std::fs::read(stored).unwrap(), bytes);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cleanup_holds_the_claims_lock_from_its_final_check_through_unlink() {
    let dir = std::env::temp_dir().join(format!("lc-import-cleanup-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("copy.jpg");
    std::fs::write(&path, b"copy").unwrap();
    let session = Session::new();
    let claims = session.import_claims.clone();
    let observed = Arc::new(AtomicBool::new(false));
    let (seen, probe) = (observed.clone(), claims.clone());
    super::on_before_unlink(move |_| {
        seen.store(matches!(probe.inner.try_lock(), Err(std::sync::TryLockError::WouldBlock)), Ordering::SeqCst);
    });
    let batch = Prepared {
        scanned: 1,
        items: vec![PreparedItem::Ready(Box::new(ReadyFile {
            path: path.to_string_lossy().into_owned(),
            stored: path.to_string_lossy().into_owned(),
            info: ProbeInfo::default(),
            sidecar: None,
            placed: None,
            copied: true,
            backup: None,
            created_backups: Vec::new(),
            restores: None,
        }))],
        claims: Some(ImportClaim::new(claims)),
        ..Default::default()
    };
    batch.discard_uncommitted(&session);
    super::clear_before_unlink();

    assert!(!path.exists(), "the unclaimed copy is removed");
    assert!(observed.load(Ordering::SeqCst), "another import must not be able to claim the path between the final check and unlink");
    let _ = std::fs::remove_dir_all(&dir);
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
