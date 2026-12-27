//! Import previews must cover the tile when possible, retaining camera JPEGs as a safe fallback.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::Session;
use crate::import::ImportCandidate;
use crate::media::QuickSource;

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
    let (dng, _, _) = crate::cmd::convert::write_dng_with(None, &raw.to_string_lossy(), None).unwrap();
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
            let reference = decode(&super::restore_reference(&mut raw.clone(), &[], bytes).unwrap()).unwrap();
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
fn restore_verifies_a_crw_copied_as_dng_before_its_gains_were_estimated() {
    use crate::camera_preview::with_starting_colour;
    use lightcraft_raw::{RawFormat, decode, write_dng};

    let mut crw = decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    crw.format = RawFormat::Crw;
    crw.color.as_shot_neutral = None;
    crw.color.as_shot_white_xy = None;
    crw.wb_multipliers = Some([2.0, 1.0, 1.5]);
    crw.color.wb_estimated = true;
    let copy_of = |source: &lightcraft_raw::RawImage| {
        let mut source = source.clone();
        with_starting_colour(&mut source, &[]);
        write_dng(&source, &Default::default()).unwrap()
    };
    let mut older = crw.clone();
    older.wb_multipliers = None;
    older.color.wb_estimated = false;
    let (old, current) = (copy_of(&older), copy_of(&crw));
    assert_ne!(decode(&old).unwrap().info(), decode(&current).unwrap().info(), "the estimate changes the written colour tags");
    let matches = |source: &lightcraft_raw::RawImage, dng: &[u8]| super::legacy_dng_matches(source.clone(), Vec::new(), dng);
    assert!(matches(&crw, &current), "current copy");
    assert!(matches(&crw, &old), "copy written before the estimate");
    // Unit gains are written as a tag, so they too differ from the older copy's none.
    let mut unit = crw.clone();
    unit.wb_multipliers = Some([1.0; 3]);
    assert_ne!(decode(&copy_of(&unit)).unwrap().info(), decode(&old).unwrap().info());
    assert!(matches(&unit, &old), "a unit estimate and a copy written before it");

    // Only an estimate the older copy could not have had is set aside: recorded gains, and other formats
    // whose gains were estimated before, still need the copy written with them.
    let mut recorded = crw.clone();
    recorded.color.wb_estimated = false;
    assert!(!matches(&recorded, &old), "recorded gains");
    let mut erf = crw.clone();
    erf.format = RawFormat::Erf;
    assert!(!matches(&erf, &old), "an earlier estimate");
    // Samples and tags still have to match the older reference exactly.
    let mut changed = decode(&old).unwrap();
    changed.color.baseline_exposure += 1.0;
    assert!(!matches(&crw, &write_dng(&changed, &Default::default()).unwrap()), "changed colour");
    let mut other = older.clone();
    let lightcraft_raw::RawData::U16(samples) = &mut other.data else { panic!("integer fixture") };
    samples[0] ^= 1;
    assert!(!matches(&crw, &copy_of(&other)), "changed samples");
}

#[test]
fn restore_verifies_an_erf_or_mef_copied_as_dng_with_an_older_estimate() {
    use crate::camera_preview::with_starting_colour;
    use lightcraft_raw::{RawFormat, decode, write_dng};

    let copy_of = |source: &lightcraft_raw::RawImage| {
        let mut source = source.clone();
        with_starting_colour(&mut source, &[]);
        write_dng(&source, &Default::default()).unwrap()
    };
    let matches = |source: &lightcraft_raw::RawImage, dng: &[u8]| super::legacy_dng_matches(source.clone(), Vec::new(), dng);
    let base = decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    // with the file's colour matrices, and without them: then the colour tags are fitted to the gains
    for fitted in [false, true] {
        for format in [RawFormat::Erf, RawFormat::Mef] {
            let what = format!("{format:?}, fitted colour {fitted}");
            let mut source = base.clone();
            source.format = format;
            source.color.as_shot_neutral = None;
            source.color.as_shot_white_xy = None;
            if fitted {
                source.color.color_matrix = [None, None];
                source.color.forward_matrix = [None, None];
                source.color.camera_calibration = [None, None];
            }
            source.wb_multipliers = Some([2.0, 1.0, 1.5]);
            source.color.wb_estimated = true;
            let mut older = source.clone();
            older.wb_multipliers = Some([1.7, 1.0, 1.9]);
            let (old, current) = (copy_of(&older), copy_of(&source));
            assert_ne!(decode(&old).unwrap().info(), decode(&current).unwrap().info(), "{what}: the estimates differ");
            assert!(lightcraft_raw::color::has_matrix(&decode(&old).unwrap().color), "{what}: colour tags written");
            assert!(matches(&source, &current), "{what}: current copy");
            assert!(matches(&source, &old), "{what}: copy written with an older estimate");

            // Only an estimate is replaced by the copy's: recorded gains need the copy written with them.
            let mut recorded = source.clone();
            recorded.color.wb_estimated = false;
            assert!(!matches(&recorded, &old), "{what}: recorded gains");
            // Every other tag and every sample still has to match exactly.
            let mut changed = decode(&old).unwrap();
            changed.color.baseline_exposure += 1.0;
            assert!(!matches(&source, &write_dng(&changed, &Default::default()).unwrap()), "{what}: changed tag");
            let mut other = older.clone();
            let lightcraft_raw::RawData::U16(samples) = &mut other.data else { panic!("integer fixture") };
            samples[0] ^= 1;
            assert!(!matches(&source, &copy_of(&other)), "{what}: changed samples");
            // No other format takes the copy's white balance, an estimated CRW included.
            for format in [RawFormat::Crw, RawFormat::Nef] {
                let mut source = source.clone();
                source.format = format;
                let mut older = older.clone();
                older.format = format;
                assert!(!matches(&source, &copy_of(&older)), "{what}: {format:?} with another white balance");
            }
        }
    }
}

/// Real ERFs and MEFs carry no colour matrices, so their copies hold colour tags fitted to the gains, and the
/// gains read back from the rounded `AsShotNeutral` aren't quite the ones the copy was written with.
#[test]
fn restore_verifies_older_matrixless_erf_and_mef_copies_over_a_grid_of_estimates() {
    use crate::camera_preview::with_starting_colour;
    use lightcraft_raw::{RawFormat, decode, write_dng};

    let copy_of = |source: &lightcraft_raw::RawImage| {
        let mut source = source.clone();
        with_starting_colour(&mut source, &[]);
        write_dng(&source, &Default::default()).unwrap()
    };
    let matches = |source: &lightcraft_raw::RawImage, dng: &[u8]| super::legacy_dng_matches(source.clone(), Vec::new(), dng);
    let base = decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    for format in [RawFormat::Erf, RawFormat::Mef] {
        let mut source = base.clone();
        source.format = format;
        source.color =
            lightcraft_raw::ColorData { baseline_exposure: source.color.baseline_exposure, baseline_sharpness: Some(1.25), ..Default::default() };
        source.wb_multipliers = Some([2.0, 1.0, 1.5]);
        source.color.wb_estimated = true;
        let (mut not_round_tripped, mut colour_differs) = (0, 0);
        // a grid of estimates, and estimates whose neutral lies almost half a written step off in both channels,
        // the most the rounding can do
        let grid = (0..8).flat_map(|r| (0..5).map(move |b| [1.1 + 0.19 * r as f32, 1.0, 0.9 + 0.29 * b as f32]));
        let half_step_off = (0..4).flat_map(|r| {
            (0..3).flat_map(move |b| {
                [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)].map(|(sr, sb)| {
                    let (nr, nb) = (0.4 + 0.13 * f64::from(r) + sr * 0.49e-6, 0.45 + 0.17 * f64::from(b) + sb * 0.49e-6);
                    [(1.0 / nr) as f32, 1.0, (1.0 / nb) as f32]
                })
            })
        });
        for gains in grid.chain(half_step_off) {
            let what = format!("{format:?} {gains:?}");
            let mut older = source.clone();
            older.wb_multipliers = Some(gains);
            let old = copy_of(&older);
            let stored = decode(&old).unwrap();
            let read_back = super::gains_of(stored.color.as_shot_neutral.unwrap()).unwrap();
            if read_back != gains {
                not_round_tripped += 1;
                let mut exact = older.clone();
                exact.wb_multipliers = Some(read_back);
                if decode(&copy_of(&exact)).unwrap().color != stored.color {
                    colour_differs += 1;
                }
            }
            assert!(matches(&source, &old), "{what}: copy written with an older estimate");

            // colour off by more than the rounding can cause is refused, and a tag the fit doesn't move off by one written
            // step
            let mut off = stored.clone();
            let m = off.color.color_matrix[0].as_mut().unwrap();
            m.0[0][0] += 1e-5;
            assert!(!matches(&source, &write_dng(&off, &Default::default()).unwrap()), "{what}: colour matrix off");
            let mut off = stored.clone();
            off.color.illuminant[0] = 17;
            assert!(!matches(&source, &write_dng(&off, &Default::default()).unwrap()), "{what}: illuminant changed");
            let mut off = stored.clone();
            off.color.baseline_sharpness = Some(1.250001);
            assert!(!matches(&source, &write_dng(&off, &Default::default()).unwrap()), "{what}: baseline sharpness off");
        }
        // the grid holds the case this is about: gains the stored neutral doesn't give back, with other colour tags
        assert!(
            not_round_tripped > 10 && colour_differs > 0,
            "{format:?}: {not_round_tripped} not round-tripped, {colour_differs} with other colour"
        );
    }
}
