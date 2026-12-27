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
            changed.color.illuminant[0] = 10;
            assert!(!matches(&source, &write_dng(&changed, &Default::default()).unwrap()), "{what}: changed tag");
            // the file's own colour matrices don't come from the estimate: they must match too
            if !fitted {
                let mut changed = decode(&old).unwrap();
                changed.color.color_matrix[0].as_mut().unwrap().0[0][0] += 1e-3;
                assert!(!matches(&source, &write_dng(&changed, &Default::default()).unwrap()), "{what}: changed colour matrix");
            }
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

/// A Bayer raw of `format` with no colour matrices, of a scene of coloured patches (`scene` picks the patches), and its
/// file's bytes: a minimal TIFF holding the camera JPEG, the scene balanced, more saturated and on a tone curve, as
/// real ERFs, MEFs and CRWs carry one. The colour fit then gives a look with a hue/saturation table and a tone curve.
fn raw_with_camera_jpeg(format: lightcraft_raw::RawFormat, gains: [f32; 3], scene: u32) -> (lightcraft_raw::RawImage, Vec<u8>) {
    use craft_tiff::{IfdBuilder, TiffWriter, Value};
    let (w, h, patch) = (256usize, 176usize, 16usize);
    // the scene's linear colour, white balanced: a hue per patch column, a saturation and level per patch row
    let colour = |x: usize, y: usize| {
        let (px, py) = (x / patch, y / patch);
        let hue = (px as f32 * 0.61 + scene as f32 * 1.7) % std::f32::consts::TAU;
        let sat = 0.15 + 0.07 * (py % 8) as f32;
        let level = 0.08 + 0.05 * ((px * 3 + py * 5 + scene as usize) % 9) as f32;
        [0.0, 2.1, 4.2].map(|o| level * (1.0 + sat * (hue + o).cos()))
    };
    let true_gains = [2.05f32, 1.0, 1.55];
    let cfa = [[0usize, 1], [1, 2]];
    let data: Vec<u16> =
        (0..w * h).map(|i| (256.0 + colour(i % w, i / w)[cfa[(i / w) % 2][i % 2]] / true_gains[cfa[(i / w) % 2][i % 2]] * 15000.0) as u16).collect();
    let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default())).unwrap();
    raw.format = format;
    raw.color = lightcraft_raw::ColorData { baseline_sharpness: Some(1.25), ..Default::default() };
    raw.wb_multipliers = Some(gains);
    raw.color.wb_estimated = true;
    raw.metadata = lightcraft_meta::Metadata { make: Some("Synthetic".into()), model: Some("Uncalibrated".into()), ..Default::default() };
    // the camera's rendering: more saturation, a tone curve, sRGB
    let srgb = |v: f32| if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let pixels: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let c = colour(i % w, i / w);
            let mean = (c[0] + c[1] + c[2]) / 3.0;
            c.map(|v| (srgb((1.0 - (-2.5 * (mean + 1.4 * (v - mean))).exp()).clamp(0.0, 1.0)) * 255.0).round() as u8)
        })
        .collect();
    let image = lightcraft_codecs::EncodeImage::new(w as u32, h as u32, 3, lightcraft_codecs::Samples::U8(&pixels));
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 98, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    let mut ifd = IfdBuilder::new();
    ifd.set(0x0201, Value::Long(vec![0]));
    ifd.set(0x0202, Value::Long(vec![jpeg.len() as u32]));
    let offset = TiffWriter::default().write(&[ifd.clone()]).unwrap().len();
    ifd.set(0x0201, Value::Long(vec![offset as u32]));
    let mut file = TiffWriter::default().write(&[ifd]).unwrap();
    file.extend(jpeg);
    (raw, file)
}

/// Copy as DNG of `source`, whose file is `bytes`.
fn copy_as_dng(source: &lightcraft_raw::RawImage, bytes: &[u8]) -> Vec<u8> {
    let mut source = source.clone();
    crate::camera_preview::with_starting_colour(&mut source, bytes);
    lightcraft_raw::write_dng(&source, &Default::default()).unwrap()
}

/// Real ERFs and MEFs carry no colour matrices and a camera JPEG, so a copy holds colour tags (matrices, baseline
/// exposure, a hue/saturation table and a tone curve) fitted at the estimate it was written with, which the raw
/// doesn't record. Such a copy restores when everything else is exactly this raw's, whatever its older estimate was.
#[test]
fn restore_takes_the_colour_of_older_matrixless_erf_and_mef_copies_with_a_camera_jpeg() {
    use lightcraft_raw::{RawFormat, decode, write_dng};
    let matches = |source: &lightcraft_raw::RawImage, bytes: &[u8], dng: &[u8]| super::legacy_dng_matches(source.clone(), bytes.to_vec(), dng);
    for format in [RawFormat::Erf, RawFormat::Mef] {
        let (source, bytes) = raw_with_camera_jpeg(format, [2.0, 1.0, 1.5], 0);
        let current = copy_as_dng(&source, &bytes);
        let written = decode(&current).unwrap();
        // an ERF's colour is fitted to its camera JPEG, with a table and a tone curve; an MEF gets no look from it
        let look = crate::camera_preview::file_local_look(format);
        let tables = |c: &lightcraft_raw::ColorData| (c.profile.hue_sat_map[0].is_some(), c.profile.tone_curve.is_some());
        assert_eq!(tables(&written.color), (look, look), "{format:?}: the fixture's camera JPEG gives a look");
        assert!(matches(&source, &bytes, &current), "{format:?}: current copy");
        let mut older_copies = Vec::new();
        for r in 0..4 {
            for b in 0..3 {
                let gains = [1.45 + 0.37 * r as f32, 1.0, 0.95 + 0.41 * b as f32];
                let what = format!("{format:?} {gains:?}");
                let mut older = source.clone();
                older.wb_multipliers = Some(gains);
                let old = copy_as_dng(&older, &bytes);
                let stored = decode(&old).unwrap();
                assert!(stored.color != written.color, "{what}: other colour");
                assert!(look || tables(&stored.color) == (false, false), "{what}: no look");
                assert!(matches(&source, &bytes, &old), "{what}: copy written with an older estimate");
                older_copies.push((what, stored));
            }
        }
        // the older estimates gave tables, and at the farthest the fit kept none: the copy restores either way
        if look {
            assert!(older_copies.iter().any(|(_, c)| tables(&c.color) == (true, true)), "{format:?}: older copies with tables");
            assert!(older_copies.iter().any(|(_, c)| tables(&c.color) == (false, true)), "{format:?}: an older copy without its table");
        }
        // Everything that doesn't come from the white balance must still be this raw's; a few older copies changed.
        for (what, stored) in older_copies.iter().filter(|(_, c)| tables(&c.color) == (look, look)).step_by(4) {
            let refused = |change: &str, dng: Vec<u8>| assert!(!matches(&source, &bytes, &dng), "{what}: {change}");
            let changed = |change: &dyn Fn(&mut lightcraft_raw::RawImage)| {
                let mut dng = stored.clone();
                change(&mut dng);
                write_dng(&dng, &Default::default()).unwrap()
            };
            refused(
                "one changed sample",
                changed(&|dng| {
                    let lightcraft_raw::RawData::U16(samples) = &mut dng.data else { panic!("integer fixture") };
                    samples[1000] ^= 1;
                }),
            );
            let (picture, picture_bytes) = raw_with_camera_jpeg(format, [2.0, 1.0, 1.5], 1);
            let mut picture_older = picture.clone();
            picture_older.wb_multipliers = stored.color.as_shot_neutral.and_then(super::gains_of);
            refused("another picture of the same camera", copy_as_dng(&picture_older, &picture_bytes));
            refused("another crop", changed(&|dng| dng.crop = lightcraft_raw::Rect::new(2, 2, dng.width - 4, dng.height - 4)));
            refused("another black level", changed(&|dng| dng.black = lightcraft_raw::BlackLevel::uniform(257.0)));
            refused("another orientation", changed(&|dng| dng.orientation = lightcraft_geom::Orientation::Rotate90));
            refused("another baseline sharpness", changed(&|dng| dng.color.baseline_sharpness = Some(1.5)));
            refused("another illuminant", changed(&|dng| dng.color.illuminant[0] = 17));
            // tags this app never writes for such a raw stay ours, though they are colour tags
            refused("an added AnalogBalance", changed(&|dng| dng.color.analog_balance = Some([0.9, 1.0, 1.1])));
            refused(
                "an added CameraCalibration",
                changed(&|dng| dng.color.camera_calibration[0] = Some(lightcraft_raw::Mat3([[1.05, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.95]]))),
            );
            refused(
                "a neutral with no channel at 1",
                changed(&|dng| dng.color.as_shot_neutral = dng.color.as_shot_neutral.map(|n| n.map(|v| v * 0.9))),
            );
            refused("a neutral above 1", changed(&|dng| dng.color.as_shot_neutral = Some([0.6, 1.0, 1.25])));
            if look {
                refused("a missing hue/saturation table", changed(&|dng| dng.color.profile.hue_sat_map[0] = None));
                refused("a missing tone curve", changed(&|dng| dng.color.profile.tone_curve = None));
            } else {
                let curve = lightcraft_raw::profile::ToneCurve::from_tag(&[0.0, 0.0, 0.5, 0.6, 1.0, 1.0]);
                refused("a tone curve the app doesn't write", changed(&|dng| dng.color.profile.tone_curve = curve.clone()));
            }
        }

        // Recorded gains are this raw's own: the copy must be exactly the one made with them.
        let mut recorded = source.clone();
        recorded.color.wb_estimated = false;
        assert!(matches(&recorded, &bytes, &copy_as_dng(&recorded, &bytes)), "{format:?}: recorded gains, current copy");
        for (what, stored) in &older_copies {
            assert!(!matches(&recorded, &bytes, &write_dng(stored, &Default::default()).unwrap()), "{what}: recorded gains");
        }
        let mut off = decode(&copy_as_dng(&recorded, &bytes)).unwrap();
        off.color.baseline_exposure += 1e-4;
        assert!(!matches(&recorded, &bytes, &write_dng(&off, &Default::default()).unwrap()), "{format:?}: recorded gains, colour off");
    }
}

/// A CRW with a camera JPEG and no colour matrices, whose copy was written before its gains were estimated, restores
/// whatever the estimate is now: its reference is fitted again without gains, so nothing is read back from the copy,
/// and the copy's colour must match exactly.
#[test]
fn restore_verifies_older_matrixless_crw_copies_with_a_camera_jpeg_exactly() {
    use lightcraft_raw::{RawFormat, decode, write_dng};
    let matches = |source: &lightcraft_raw::RawImage, bytes: &[u8], dng: &[u8]| super::legacy_dng_matches(source.clone(), bytes.to_vec(), dng);
    let (crw, bytes) = raw_with_camera_jpeg(RawFormat::Crw, [2.0, 1.0, 1.5], 0);
    let mut before = crw.clone();
    before.wb_multipliers = None;
    before.color.wb_estimated = false;
    let old = copy_as_dng(&before, &bytes);
    let stored = decode(&old).unwrap();
    assert!(stored.color.profile.hue_sat_map[0].is_some() && stored.color.profile.tone_curve.is_some(), "the camera JPEG gives a look");
    for r in 0..4 {
        for b in 0..3 {
            let mut source = crw.clone();
            source.wb_multipliers = Some([1.45 + 0.37 * r as f32, 1.0, 0.95 + 0.41 * b as f32]);
            let what = format!("{:?}", source.wb_multipliers);
            assert!(matches(&source, &bytes, &copy_as_dng(&source, &bytes)), "{what}: current copy");
            assert!(matches(&source, &bytes, &old), "{what}: copy written before the estimate");
        }
    }
    let changed = |change: &dyn Fn(&mut lightcraft_raw::RawImage)| {
        let mut dng = stored.clone();
        change(&mut dng);
        write_dng(&dng, &Default::default()).unwrap()
    };
    for (what, dng) in [
        ("colour off", changed(&|dng| dng.color.baseline_exposure += 1e-4)),
        ("a missing table", changed(&|dng| dng.color.profile.hue_sat_map[0] = None)),
        ("another black level", changed(&|dng| dng.black = lightcraft_raw::BlackLevel::uniform(257.0))),
        (
            "one changed sample",
            changed(&|dng| {
                let lightcraft_raw::RawData::U16(samples) = &mut dng.data else { panic!("integer fixture") };
                samples[1000] ^= 1;
            }),
        ),
    ] {
        assert!(!matches(&crw, &bytes, &dng), "{what}");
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
