//! Import previews must cover the tile when possible, retaining camera JPEGs as a safe fallback.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::PreparedItem;
use crate::Session;
use crate::import::{ImportCandidate, ImportJob, ImportMode, ImportOptions};
use crate::media::{ProbeInfo, QuickSource};

#[cfg(unix)]
#[test]
fn restore_rechecks_a_known_name_replaced_by_a_symlink_between_chunks() {
    let dir = crate::tests::TestDir::new("restore-alias-chunk");
    let known = dir.join("known");
    let incoming = dir.join("incoming");
    std::fs::write(&known, b"old").unwrap();
    std::fs::write(&incoming, b"new").unwrap();
    // Make the directory change visible even on coarse timestamp filesystems.
    std::fs::File::open(&*dir).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    let mut index = super::RestorePaths::default();
    index.add(known.to_string_lossy().into_owned());
    let index = Arc::new(index);
    assert!(!super::RestorePaths::for_batch(index.clone()).contains(&incoming.to_string_lossy()));
    std::fs::remove_file(&known).unwrap();
    std::os::unix::fs::symlink(&incoming, &known).unwrap();
    assert!(super::RestorePaths::for_batch(index).contains(&incoming.to_string_lossy()));
}

#[cfg(unix)]
#[test]
fn restore_tracks_a_changed_intermediate_link_in_another_directory() {
    use std::os::unix::fs::symlink;
    let dir = crate::tests::TestDir::new("restore-link-chain");
    let folder = dir.join("catalog");
    std::fs::create_dir(&folder).unwrap();
    let (known, bridge, old, new) = (folder.join("known"), dir.join("bridge"), dir.join("old"), dir.join("new"));
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    symlink(&old, &bridge).unwrap();
    symlink(&bridge, &known).unwrap();
    let mut index = super::RestorePaths::default();
    index.add(known.to_string_lossy().into_owned());
    std::fs::remove_file(&bridge).unwrap();
    symlink(&new, &bridge).unwrap();
    assert!(super::RestorePaths::for_batch(Arc::new(index)).contains(&new.to_string_lossy()));
}

#[test]
fn cancel_during_local_verification_keeps_only_the_completed_conversion() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, commit_prepared, import_with};
    use std::sync::atomic::AtomicBool;
    let dir = crate::tests::TestDir::new("cancel-local-verification");
    let raw = dir.join("source.nef");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let (dng, _, _) = crate::cmd::convert::write_dng_with(None, &raw.to_string_lossy(), None, false, &|_| false).unwrap();
    let mut s = Session::new().with_fs();
    let local = import_with(&mut s, std::slice::from_ref(&dng), &ImportOptions { local: true, ..Default::default() }).unwrap();
    let id = lightcraft_catalog::PhotoId(local.imported[0]);
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dir.join("copies").to_string_lossy().into()),
        convert_dng: true,
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
    let twin = dir.join("twin.dng");
    std::fs::copy(&dng, &twin).unwrap();
    let mut prepared = job.prepare_files(vec![dng, twin.to_string_lossy().into(), raw.to_string_lossy().into()], &AtomicBool::new(false));
    // Replay the point between finishing the copy and checking the promotion.
    assert!(prepared.restore_checks.remove(&id).is_some());
    job.verify_promotion_owners(&mut prepared, &AtomicBool::new(true));
    assert!(prepared.cut_short);
    let result = commit_prepared(&mut s, &opts, job.now(), prepared).unwrap();
    assert!(s.catalog.photo(id).unwrap().local);
    assert_eq!(result.imported.len(), 1);
    assert!(result.failed.is_empty(), "{result:?}");
    assert_eq!(result.duplicates.len(), 1);
    assert_eq!(result.duplicates[0].existing, Some(result.imported[0]));
}

#[test]
fn queued_in_place_originals_reserve_their_names_and_are_rechecked_at_commit() {
    use super::super::commit::{How, Plan, Slot, Transfer};
    use super::{ImportJob, ImportMode, ImportOptions, PreparedItem, commit_prepared};
    use std::sync::atomic::AtomicBool;

    for replace in [false, true] {
        let dir = crate::tests::TestDir::new("queued-in-place");
        let original = dir.join("a.dng");
        let incoming = dir.join("inbox/a.dng");
        let mut bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        std::fs::write(&original, &bytes).unwrap();
        bytes.push(0);
        std::fs::create_dir_all(dir.join("inbox")).unwrap();
        std::fs::write(&incoming, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        let opts = ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(dir.to_string_lossy().into()),
            organize: crate::import::Organize::Flat,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
        let mut prepared = job.prepare_files(vec![original.to_string_lossy().into()], &cancel);
        let item = prepared.items.pop().unwrap();
        assert!(matches!(&item, PreparedItem::Ready(r) if r.path == r.stored));

        // Replay the queued slot before the job records any completed transfers.
        job.stored_paths = Default::default();
        let path = incoming.to_string_lossy().into_owned();
        let info = s.media.file_probe.as_ref().unwrap()(&path).unwrap();
        let mut plan = Plan {
            slots: vec![Slot::Item(item), Slot::Transfer],
            transfers: vec![Transfer {
                path,
                info,
                sidecar: None,
                root: (*dir).to_path_buf(),
                dir: (*dir).to_path_buf(),
                how: How::Copy { name: None },
                dng: super::AsDng::No,
                backup: None,
            }],
            ..Default::default()
        };
        let size = std::fs::metadata(&original).unwrap().len() as usize;
        std::fs::rename(&original, dir.join("displaced-original.dng")).unwrap();
        job.run_plan(&mut plan, &mut prepared, &cancel);
        assert!(!original.exists(), "the queued path stayed reserved");
        assert_eq!(std::fs::read(dir.join("a-1.dng")).unwrap(), bytes);
        if replace {
            // A replacement of the same length cannot pass revalidation on file size alone.
            std::fs::write(&original, vec![0; size]).unwrap();
        }
        let report = commit_prepared(&mut s, &opts, job.now(), prepared).unwrap();
        assert_eq!(report.imported.len(), 1, "{report:?}");
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert_eq!(report.failed[0].0, original.to_string_lossy());
    }
}

#[test]
fn transfer_duplicate_is_retryable_if_its_in_place_owner_disappears() {
    use super::{ImportJob, ImportMode, ImportOptions, commit_prepared};
    use std::sync::atomic::AtomicBool;

    for mode in [ImportMode::Copy, ImportMode::Move] {
        for split in [false, true] {
            let dir = crate::tests::TestDir::new("missing-transfer-owner");
            let destination = dir.join("destination");
            let owner = destination.join("a.dng");
            let twin = dir.join("b.dng");
            let bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
            std::fs::create_dir_all(&destination).unwrap();
            for path in [&owner, &twin] {
                std::fs::write(path, &bytes).unwrap();
            }
            let mut s = Session::new().with_fs();
            let opts = ImportOptions {
                mode,
                destination: Some(destination.to_string_lossy().into()),
                organize: crate::import::Organize::Flat,
                ..Default::default()
            };
            let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
            let cancel = AtomicBool::new(false);
            let mut paths = vec![owner.to_string_lossy().into_owned()];
            let arrival = twin.to_string_lossy().into_owned();
            if !split {
                paths.push(arrival.clone());
            }
            let prepared = job.prepare_files(paths, &cancel);
            std::fs::rename(&owner, dir.join("displaced-owner.dng")).unwrap();
            let result = commit_prepared(&mut s, &opts, job.now(), prepared).unwrap();
            assert!(result.imported.is_empty() && result.duplicates.is_empty(), "{result:?}");
            let result = if split {
                assert_eq!(result.failed.len(), 1, "{result:?}");
                let prepared = job.prepare_files(vec![arrival.clone()], &cancel);
                commit_prepared(&mut s, &opts, job.now(), prepared).unwrap()
            } else {
                result
            };
            assert!(result.duplicates.is_empty(), "{result:?}");
            assert!(result.failed.iter().any(|(path, why)| *path == arrival && why.contains("try again")), "{result:?}");
            assert_eq!(std::fs::read(&twin).unwrap(), bytes);
            let retried = crate::import::import_with(&mut s, &[arrival], &opts).unwrap();
            assert_eq!(retried.imported.len(), 1, "{retried:?}");
        }
    }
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

#[test]
fn restore_verifies_both_sony_dng_generations_and_rejects_changed_colour() {
    use crate::camera_preview::with_starting_colour;
    use crate::cmd::convert::same_dng_image;
    use lightcraft_raw::{ColorData, RawData, RawFormat, decode, spectral, write_dng};

    let analog_balance = [2.25, 1.0, 1.625];
    let mut raw = decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    raw.format = RawFormat::Arw;
    raw.metadata.make = Some("Sony".into());
    raw.cfa = None;
    raw.cpp = 3;
    raw.data = RawData::U16(vec![1024; raw.width * raw.height * 3]);
    raw.wb_multipliers = Some([1.0; 3]);
    raw.color = ColorData { as_shot_neutral: Some([1.0; 3]), analog_balance: Some(analog_balance), ..Default::default() };

    for model in ["ILCE-7M4", "ILCE-7RM5", "ILCE-7CM2"] {
        raw.metadata.model = Some(model.into());
        let camera = spectral::find(raw.metadata.make.as_deref(), model).unwrap();
        let mut legacy = raw.clone();
        legacy.color.analog_balance = None;
        let [mut legacy, current] = [legacy, raw.clone()].map(|mut source| {
            with_starting_colour(&mut source, &[]);
            assert_eq!(source.color.color_matrix, camera.color_matrix.map(Some));
            source
        });
        let old = write_dng(&legacy, &Default::default()).unwrap();
        let current = write_dng(&current, &Default::default()).unwrap();
        assert_eq!(decode(&current).unwrap().color.analog_balance, Some(analog_balance));
        let matches = |bytes: &[u8]| {
            let reference = super::restore_reference(raw.clone(), Vec::new(), bytes).unwrap();
            same_dng_image(&reference, &decode(bytes).unwrap())
        };
        assert!(matches(&old), "{model}: legacy DNG");
        assert!(matches(&current), "{model}: current DNG");

        // A zero gain leaves the tag present but undecodable. Its absence alone permits the legacy fit.
        legacy.color.analog_balance = Some([1.0, 0.0, 1.0]);
        let malformed = write_dng(&legacy, &Default::default()).unwrap();
        let decoded = decode(&malformed).unwrap();
        assert_eq!(decoded.color.analog_balance, None);
        let mut changed = decode(&old).unwrap();
        assert_eq!(changed.color.analog_balance, None);
        assert!(same_dng_image(&changed, &decoded), "{model}: malformed DNG matches the decoded legacy DNG");
        assert!(!matches(&malformed), "{model}: malformed AnalogBalance");

        changed.color.baseline_exposure += 1.0;
        assert!(!matches(&write_dng(&changed, &Default::default()).unwrap()), "{model}: changed colour");
    }
}

#[test]
fn a_staged_file_is_prepared_again_whose_duplicate_disappeared() {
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
    batch.reprepare_vanished_duplicates(&mut session, &job.opts).unwrap();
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
